import { memo, useEffect, useMemo, useState, type ReactNode } from 'react';
import { Button, InlineNotification, Layer, Select, SelectItem, TextArea, TextInput, Tile } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { ArrowLeft, ArrowRight, Book, Close, ColorPalette, Document, Edit, TrashCan, UserFollow } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIconBadge, ProjectIconStylePicker } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import type { CommonKey } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatMentionHandle, formatVisibleAddress, prettifyComposerText } from '../../lib/identityPrettifier';
import { formatLocalDate } from '../../lib/localTime';
import { InlineMentionText } from '../../lib/inlineMention';
import type { Project, ProjectPermission, ProjectWikiPage } from '../../types/models';
import './workbench.scss';
import '../../styles/carbon-form-controls.scss';

export interface ProjectMembersSidebarProps { project: Project }

type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray' | 'cool-gray' | 'gray';
const EMPTY_WIKI_PAGES: ProjectWikiPage[] = [];
const PERM_META: Record<ProjectPermission, { tagType: CarbonTagType; commonKey: CommonKey; descKey: keyof (typeof PANEL_MESSAGES)['en'] }> = {
  admin: { tagType: 'purple', commonKey: 'permAdmin', descKey: 'permAdminOptionDesc' },
  talk: { tagType: 'teal', commonKey: 'permTalk', descKey: 'permTalkOptionDesc' },
  read: { tagType: 'warm-gray', commonKey: 'permRead', descKey: 'permReadOptionDesc' },
};
const PERM_LIST: readonly ProjectPermission[] = ['admin', 'talk', 'read'];

function MemberRow({ address, meta, right }: { address: string; meta: string; right: ReactNode }) {
  return (
    <li className="cb-wb-member-row">
      <div className="cb-wb-member-id">
        <Avatar address={address} size="sm" />
        <div className="cb-wb-member-text">
          <div className="cb-wb-member-addr"><IdentityBadge address={address} /></div>
          <div className="cb-wb-member-meta">{meta}</div>
        </div>
      </div>
      {right}
    </li>
  );
}

export const ProjectMembersSidebar = memo(function ProjectMembersSidebar({ project }: ProjectMembersSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const actions = useStudioActions();
  const {
    viewer, centerView, identities, wikiPages, totalThreads, openThreads, getIdentity, canManageProject, canDeleteProject,
  } = useStudioSelector(
    (s) => {
      let total = 0;
      let open = 0;
      for (const th of s.threads) if (th.projectId === project.id) { total += 1; if (th.status === 'open') open += 1; }
      return {
        viewer: s.viewer, centerView: s.centerView, identities: s.identities,
        wikiPages: s.wikiByProject[project.id] ?? EMPTY_WIKI_PAGES, totalThreads: total, openThreads: open,
        getIdentity: s.getIdentity, canManageProject: s.canManageProject, canDeleteProject: s.canDeleteProject,
      };
    },
    shallowEqual,
  );

  const [expanded, setExpanded] = useState(false);
  const [selectedCandidate, setSelectedCandidate] = useState('');
  const [selectedPerm, setSelectedPerm] = useState<ProjectPermission>('talk');
  const [editingMode, setEditingMode] = useState<'none' | 'rename' | 'icon'>('none');
  const [editingDesc, setEditingDesc] = useState(false);
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const [nameDraft, setNameDraft] = useState(project.name);
  const [descDraft, setDescDraft] = useState(project.description);

  useEffect(() => {
    setEditingMode('none'); setEditingDesc(false); setConfirmingDelete(false);
    setNameDraft(project.name); setDescDraft(project.description);
  }, [project.id, project.name, project.description]);

  const canManage = canManageProject(project);
  const canDelete = canDeleteProject(project);
  const memberList = useMemo(() => project.members.filter((m) => m.address !== project.creator), [project.creator, project.members]);
  const viewerPerm = memberList.find((m) => m.address === viewer)?.permission;
  const roleBadge: { label: string; tagType: CarbonTagType } = project.creator === viewer
    ? { label: tc('roleCreator'), tagType: 'blue' }
    : viewerPerm === 'admin' ? { label: tc('roleAdmin'), tagType: 'purple' }
      : viewerPerm ? { label: tc(PERM_META[viewerPerm].commonKey), tagType: PERM_META[viewerPerm].tagType }
        : { label: tc('roleNoAccess'), tagType: 'gray' };

  const allMemberAddrs = useMemo(() => [project.creator, ...memberList.map((m) => m.address)], [memberList, project.creator]);
  const adminCount = memberList.filter((m) => m.permission === 'admin').length;
  const talkCount = memberList.filter((m) => m.permission === 'talk').length;
  const readCount = memberList.length - adminCount - talkCount;
  const creatorInfo = getIdentity(project.creator);

  const candidates = useMemo(
    () => identities.filter((id) => id.kind === 'human' && id.address !== project.creator && !memberList.some((m) => m.address === id.address)),
    [identities, memberList, project.creator],
  );
  const effectiveCandidate = candidates.some((c) => c.address === selectedCandidate) ? selectedCandidate : (candidates[0]?.address ?? '');

  return (
    <div className="cb-wb-stack">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <ProjectIconBadge project={project} size="sm" />
            <span className="cb-wb-card-title-truncate" title={project.name}>{project.name}</span>
          </div>
          {canManage && (
            <div className="cb-wb-inline-group">
              <IconButton kind="ghost" size="sm" label={t('projectCustomizeIconBtn')} data-project-customize-icon-btn={project.id} onClick={() => setEditingMode((m) => (m === 'icon' ? 'none' : 'icon'))}><ColorPalette size={16} /></IconButton>
              <IconButton kind="ghost" size="sm" label={t('projectRenameBtn')} data-project-rename-btn={project.id} onClick={() => { setNameDraft(project.name); setEditingMode((m) => (m === 'rename' ? 'none' : 'rename')); }}><Edit size={16} /></IconButton>
            </div>
          )}
        </div>

        {canManage && editingMode === 'icon' && (
          <Layer withBackground>
            <ProjectIconStylePicker dataPickerId={`project-settings-${project.id}`} icon={project.icon} color={project.color} iconLabel={t('projectIconLabel')} colorLabel={t('projectColorLabel')} defaultColorLabel={t('projectColorDefault')} onSelectIcon={(icon) => actions.updateProjectStyle(project.id, { icon })} onSelectColor={(color) => actions.updateProjectStyle(project.id, { color })} />
          </Layer>
        )}

        {canManage && editingMode === 'rename' && (
          <Layer withBackground>
            <form className="cb-wb-stack" onSubmit={(e) => { e.preventDefault(); if (!nameDraft.trim()) return; actions.renameProject(project.id, nameDraft); setEditingMode('none'); }}>
              <TextInput id={`project-name-input-${project.id}`} size="sm" labelText={t('projectNameLabel')} placeholder={t('projectNamePlaceholder')} value={nameDraft} autoFocus onChange={(e) => setNameDraft(e.target.value)} onKeyDown={(e) => { if (e.key === 'Escape') { e.preventDefault(); setNameDraft(project.name); setEditingMode('none'); } }} />
              <div className="cb-wb-actions-end">
                <Button kind="secondary" size="sm" onClick={() => { setNameDraft(project.name); setEditingMode('none'); }}>{tc('cancel')}</Button>
                <Button type="submit" kind="primary" size="sm" disabled={!nameDraft.trim()}>{tc('save')}</Button>
              </div>
            </form>
          </Layer>
        )}

        <div className="cb-wb-section-head">
          <span className="cb-wb-section-label">{t('projectDescTitle')}</span>
          {canManage && !editingDesc && <Button kind="ghost" size="sm" renderIcon={Edit} onClick={() => { setDescDraft(prettifyComposerText(project.description)); setEditingDesc(true); }}>{t('projectDescEditBtn')}</Button>}
        </div>

        {editingDesc ? (
          <Layer withBackground>
            <div className="cb-wb-stack">
              <TextArea id={`project-desc-input-${project.id}`} labelText={t('projectDescTitle')} hideLabel rows={3} value={descDraft} placeholder={t('projectDescPlaceholder')} onChange={(e) => setDescDraft(prettifyComposerText(e.target.value))} />
              <div className="cb-wb-actions-end">
                <Button kind="secondary" size="sm" onClick={() => { setDescDraft(prettifyComposerText(project.description)); setEditingDesc(false); }}>{tc('cancel')}</Button>
                <Button kind="primary" size="sm" onClick={() => { actions.updateProjectDescription(project.id, descDraft); setEditingDesc(false); }}>{tc('save')}</Button>
              </div>
            </div>
          </Layer>
        ) : <p className="cb-wb-body">{project.description.trim() ? <InlineMentionText text={project.description.trim()} /> : t('projectDescEmpty')}</p>}
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title"><Book size={16} aria-hidden="true" /><span>{t('projectWikiTitle')}</span></div>
          <Tag type="cool-gray" size="sm">{wikiPages.length}</Tag>
        </div>
        <p className="cb-wb-body">{t('projectWikiDesc', { count: wikiPages.length })}</p>
        {wikiPages.length > 0 && (
          <ul className="cb-wb-list">
            {wikiPages.slice(0, 4).map((page) => <li key={page.slug}><Button kind="ghost" size="sm" renderIcon={Document} className="cb-wb-wiki-link-btn" onClick={() => actions.openProjectWiki(project.id, page.slug)}>{page.title}</Button></li>)}
          </ul>
        )}
        <Button kind="tertiary" size="sm" renderIcon={centerView === 'project-wiki' ? ArrowLeft : ArrowRight} className="cb-wb-full-btn" onClick={() => (centerView === 'project-wiki' ? actions.openProjectDashboard(project.id) : actions.openProjectWiki(project.id))}>
          {(centerView === 'project-wiki' ? t('projectWikiBackThreadsBtn') : t('projectWikiOpenBtn')).replace(/^[←→]\s*/, '').replace(/\s*[←→]$/, '')}
        </Button>
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{t('projectAccessTitle')}</span>
          <Tag type={roleBadge.tagType} size="sm">{roleBadge.label}</Tag>
        </div>
        <div className="cb-wb-stack">
          <p className="cb-wb-body">{t('projectCreatorPrefix')} <IdentityBadge address={project.creator} /> · {t('projectCreatedAt', { date: formatLocalDate(project.createdAt) })}</p>
          <p className="cb-wb-body">{t(totalThreads === 1 ? 'projectThreadStatsOne' : 'projectThreadStatsOther', { total: totalThreads, open: openThreads, closed: totalThreads - openThreads })}</p>
          <p className="cb-wb-body">{t(allMemberAddrs.length === 1 ? 'projectMemberStatsOne' : 'projectMemberStatsOther', { total: allMemberAddrs.length, admin: adminCount, talk: talkCount, read: readCount })}</p>
          <p className="cb-wb-helper">{t('projectCascadeHint')}</p>
        </div>
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{t(allMemberAddrs.length === 1 ? 'memberCountOne' : 'memberCountOther', { count: allMemberAddrs.length })}</span>
          <Button kind="ghost" size="sm" aria-expanded={expanded} onClick={() => setExpanded((p) => !p)}>{expanded ? t('collapse') : canManage ? t('manage') : t('view')}</Button>
        </div>
        <div className="cb-wb-row-wrap">
          <span className="avatar-stack">{allMemberAddrs.slice(0, 6).map((addr) => <Avatar key={addr} address={addr} size="sm" />)}</span>
          {allMemberAddrs.length > 6 && <Tag type="cool-gray" size="sm">+{allMemberAddrs.length - 6}</Tag>}
        </div>
        <p className="cb-wb-helper">{t('memberRoleSummary', { admin: adminCount, talk: talkCount, read: readCount })}</p>

        {expanded && (
          <Layer withBackground>
            <div className="cb-wb-stack">
              <div className="cb-wb-section-head">
                <span className="cb-wb-section-label">{t('membersHeadingCount', { count: allMemberAddrs.length })}</span>
                <span className="cb-wb-helper">{t('accessColumnHeader')}</span>
              </div>
              <ul className="cb-wb-list">
                <MemberRow address={project.creator} meta={creatorInfo ? `${creatorInfo.displayName} · ${creatorInfo.role}` : tc('roleCreator')} right={<Tag type="blue" size="sm">{tc('roleCreator')}</Tag>} />
                {memberList.map((member) => {
                  const info = getIdentity(member.address);
                  const visibleAddr = formatVisibleAddress(member.address);
                  return (
                    <MemberRow
                      key={member.address} address={member.address} meta={info ? `${info.displayName} · ${info.role}` : tc('kindHuman')}
                      right={
                        canManage ? (
                          <div className="cb-wb-member-controls">
                            <Select id={`member-perm-${project.id}-${member.address}`} size="sm" hideLabel labelText={t('memberPermissionAria', { address: visibleAddr })} value={member.permission} onChange={(e) => actions.updateProjectMemberPermission(project.id, member.address, e.target.value as ProjectPermission)}>
                              {PERM_LIST.map((p) => <SelectItem key={p} value={p} text={tc(PERM_META[p].commonKey)} />)}
                            </Select>
                            <IconButton kind="ghost" size="sm" label={t('removeMemberTitle', { address: visibleAddr })} onClick={() => actions.removeProjectMember(project.id, member.address)}><Close size={16} /></IconButton>
                          </div>
                        ) : <Tag type={PERM_META[member.permission].tagType} size="sm">{tc(PERM_META[member.permission].commonKey)}</Tag>
                      }
                    />
                  );
                })}
              </ul>

              {canManage && (candidates.length > 0 ? (
                <div className="cb-wb-stack">
                  <div className="cb-wb-section-head"><span className="cb-wb-section-label">{t('addMemberTitle')}</span></div>
                  <Select id={`add-member-candidate-${project.id}`} size="sm" labelText={t('selectHumanAria')} value={effectiveCandidate} onChange={(e) => setSelectedCandidate(e.target.value)}>
                    {candidates.map((c) => <SelectItem key={c.address} value={c.address} text={`${formatMentionHandle(c.address)} (${c.displayName})`} />)}
                  </Select>
                  <div className="cb-wb-form-row">
                    <div className="cb-wb-form-grow">
                      <Select id={`add-member-perm-${project.id}`} size="sm" labelText={t('selectPermissionAria')} value={selectedPerm} onChange={(e) => setSelectedPerm(e.target.value as ProjectPermission)}>
                        {PERM_LIST.map((p) => <SelectItem key={p} value={p} text={t(PERM_META[p].descKey)} />)}
                      </Select>
                    </div>
                    <Button kind="primary" size="sm" renderIcon={UserFollow} disabled={!effectiveCandidate} onClick={() => effectiveCandidate && actions.addProjectMember(project.id, effectiveCandidate, selectedPerm)}>{t('addButton')}</Button>
                  </div>
                </div>
              ) : <p className="cb-wb-helper">{t('allHumansAlreadyMembers')}</p>)}
            </div>
          </Layer>
        )}
      </Tile>

      {canDelete && centerView === 'project' && (
        <Tile className="cb-wb-card" data-project-danger-zone={project.id}>
          <div className="cb-wb-card-head"><span className="cb-wb-card-title">{t('deleteProjectTitle')}</span></div>
          <p className="cb-wb-helper">{t('deleteProjectDesc')}</p>
          {confirmingDelete ? (
            <Layer withBackground>
              <div className="cb-wb-stack">
                <InlineNotification kind="warning" lowContrast hideCloseButton title={t('deleteProjectConfirmPrompt', { name: project.name })} />
                <div className="cb-wb-actions-end">
                  <Button kind="secondary" size="sm" onClick={() => setConfirmingDelete(false)}>{tc('cancel')}</Button>
                  <Button kind="danger" size="sm" renderIcon={TrashCan} onClick={() => { setConfirmingDelete(false); actions.deleteProject(project.id); }}>{t('deleteProjectConfirmBtn')}</Button>
                </div>
              </div>
            </Layer>
          ) : <Button kind="danger--tertiary" size="sm" renderIcon={TrashCan} className="cb-wb-full-btn" onClick={() => setConfirmingDelete(true)}>{t('deleteProjectBtn')}</Button>}
        </Tile>
      )}
    </div>
  );
});

export default ProjectMembersSidebar;
