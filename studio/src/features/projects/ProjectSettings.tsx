import { memo, useMemo, useState, type ReactNode } from 'react';
import { Button, InlineNotification, Layer, Tile } from '@carbon/react';
import { DropdownField } from '../../components/DropdownField';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { Close, TrashCan, UserFollow } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { sameIdentity } from '../../api/studioPermissions';
import { RepositorySettings } from './RepositorySettings';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatMentionHandle, formatVisibleAddress } from '../../lib/identityPrettifier';
import { formatLocalDate } from '../../lib/localTime';
import type { Identity, Project, ProjectPermission } from '../../types/models';
import '../right-panel/workbench.scss';
import '../../styles/carbon-form-controls.scss';

export interface ProjectSettingsProps { project: Project }

type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray' | 'cool-gray' | 'gray';
const PERM_META: Record<ProjectPermission, { tagType: CarbonTagType; commonKey: CommonKey; descKey: keyof (typeof PANEL_MESSAGES)['en'] }> = {
  admin: { tagType: 'purple', commonKey: 'permAdmin', descKey: 'permAdminOptionDesc' },
  talk: { tagType: 'teal', commonKey: 'permTalk', descKey: 'permTalkOptionDesc' },
  read: { tagType: 'warm-gray', commonKey: 'permRead', descKey: 'permReadOptionDesc' },
};
const PERM_LIST: readonly ProjectPermission[] = ['admin', 'talk', 'read'];

function memberDetails(identity: Identity | undefined, fallback: string) {
  return [identity?.displayName, identity?.role].filter(Boolean).join(' · ') || fallback;
}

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

export const ProjectSettings = memo(function ProjectSettings({ project }: ProjectSettingsProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const actions = useStudioActions();
  const { identities, getIdentity, canManageProject, getProjectRole, canDeleteProject } = useStudioSelector(
    (s) => ({
      identities: s.identities, getIdentity: s.getIdentity, canManageProject: s.canManageProject,
      getProjectRole: s.getProjectRole, canDeleteProject: s.canDeleteProject,
    }), shallowEqual,
  );

  const [selectedCandidate, setSelectedCandidate] = useState('');
  const [selectedPerm, setSelectedPerm] = useState<ProjectPermission>('talk');
  const [confirmingDeleteFor, setConfirmingDeleteFor] = useState<string | null>(null);
  const [memberBusyFor, setMemberBusyFor] = useState<string | null>(null);
  const [memberErrorState, setMemberErrorState] = useState<{ projectId: string; message: string } | null>(null);
  const [deletingFor, setDeletingFor] = useState<string | null>(null);
  const [deleteErrorState, setDeleteErrorState] = useState<{ projectId: string; message: string } | null>(null);

  const confirmingDelete = confirmingDeleteFor === project.id;
  const memberBusy = memberBusyFor === project.id;
  const deleting = deletingFor === project.id;
  const memberError = memberErrorState?.projectId === project.id ? memberErrorState.message : null;
  const deleteError = deleteErrorState?.projectId === project.id ? deleteErrorState.message : null;

  const live = useStudioSelector((s) => s.isLiveSession);
  const canManage = canManageProject(project);
  const canDelete = canDeleteProject(project);
  const memberList = useMemo(() => project.members.filter((m) => !sameIdentity(m.address, project.creator)), [project.creator, project.members]);
  const pr = getProjectRole(project);
  const roleBadge: { label: string; tagType: CarbonTagType } = { label: translateRoleLabel(pr.roleLabel, tc), tagType: pr.tagType };

  const allMemberAddrs = useMemo(() => [project.creator, ...memberList.map((m) => m.address)], [memberList, project.creator]);
  const adminCount = memberList.filter((m) => m.permission === 'admin').length;
  const talkCount = memberList.filter((m) => m.permission === 'talk').length;
  const readCount = memberList.length - adminCount - talkCount;
  const creatorInfo = getIdentity(project.creator);

  const candidates = useMemo(
    () => identities.filter((id) => id.kind === 'human' && !id.archived && id.status !== 'archived' && !sameIdentity(id.address, project.creator) && !memberList.some((m) => sameIdentity(m.address, id.address))),
    [identities, memberList, project.creator],
  );
  const effectiveCandidate = candidates.some((c) => c.address === selectedCandidate) ? selectedCandidate : (candidates[0]?.address ?? '');

  const handleAddMember = async () => {
    if (!effectiveCandidate || memberBusy) return;
    const pid = project.id;
    setMemberBusyFor(pid);
    setMemberErrorState(null);
    const res = await actions.addProjectMember(pid, effectiveCandidate, selectedPerm);
    setMemberBusyFor((cur) => (cur === pid ? null : cur));
    if (res.error) setMemberErrorState({ projectId: pid, message: res.error });
  };

  const handleUpdateMemberPerm = async (address: string, permission: ProjectPermission) => {
    if (memberBusy) return;
    const pid = project.id;
    setMemberBusyFor(pid);
    setMemberErrorState(null);
    const res = await actions.updateProjectMemberPermission(pid, address, permission);
    setMemberBusyFor((cur) => (cur === pid ? null : cur));
    if (res.error) setMemberErrorState({ projectId: pid, message: res.error });
  };

  const handleRemoveMember = async (address: string) => {
    if (memberBusy) return;
    const pid = project.id;
    setMemberBusyFor(pid);
    setMemberErrorState(null);
    const res = await actions.removeProjectMember(pid, address);
    setMemberBusyFor((cur) => (cur === pid ? null : cur));
    if (res.error) setMemberErrorState({ projectId: pid, message: res.error });
  };

  const handleDeleteProject = async () => {
    if (deleting) return;
    const pid = project.id;
    setDeletingFor(pid);
    setDeleteErrorState(null);
    const res = await actions.deleteProject(pid);
    setDeletingFor((cur) => (cur === pid ? null : cur));
    if (res.error) {
      setDeleteErrorState({ projectId: pid, message: res.error });
      return;
    }
    setConfirmingDeleteFor((cur) => (cur === pid ? null : cur));
  };

  return (
    <div className="cb-project-settings">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <h2 className="cb-wb-card-title">{t('projectAccessTitle')}</h2>
          <Tag type={roleBadge.tagType} size="sm">{roleBadge.label}</Tag>
        </div>
        <div className="cb-wb-stack">
          <p className="cb-wb-body">{t('projectCreatorPrefix')} <IdentityBadge address={project.creator} /> · {t('projectCreatedAt', { date: formatLocalDate(project.createdAt) })}</p>
          <p className="cb-wb-body">{t(allMemberAddrs.length === 1 ? 'projectMemberStatsOne' : 'projectMemberStatsOther', { total: allMemberAddrs.length, admin: adminCount, talk: talkCount, read: readCount })}</p>
          <p className="cb-wb-helper">{t('projectCascadeHint')}</p>
        </div>
      </Tile>

      {canManage && live && <RepositorySettings key={project.id} project={project.id} />}

      <Tile className="cb-wb-card cb-project-members">
        <Layer withBackground>
          <div className="cb-wb-section-head">
            <h2 className="cb-wb-card-title">{t('membersHeadingCount', { count: allMemberAddrs.length })}</h2>
            <span className="cb-wb-helper">{t('accessColumnHeader')}</span>
          </div>
          {memberError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={tc('errorTitle')}
              subtitle={memberError}
              onCloseButtonClick={() => setMemberErrorState(null)}
            />
          )}
          <ul className="cb-wb-list">
            <MemberRow address={project.creator} meta={memberDetails(creatorInfo, tc('roleCreator'))} right={<Tag type="blue" size="sm">{tc('roleCreator')}</Tag>} />
            {memberList.map((member) => {
              const info = getIdentity(member.address);
              const visibleAddr = formatVisibleAddress(member.address);
              return (
                <MemberRow
                  key={member.address} address={member.address} meta={memberDetails(info, tc('kindHuman'))}
                  right={
                    canManage ? (
                      <div className="cb-wb-member-controls">
                        <DropdownField
                          className="cb-project-member-permission"
                          id={`member-perm-${project.id}-${member.address}`}
                          size="sm" hideLabel label={t('memberPermissionAria', { address: visibleAddr })}
                          value={member.permission}
                          disabled={memberBusy}
                          onChange={(value) => { void handleUpdateMemberPerm(member.address, value); }}
                          options={PERM_LIST.map((p) => [p, tc(PERM_META[p].commonKey)])}
                        />
                        <IconButton kind="ghost" size="sm" disabled={memberBusy} label={t('removeMemberTitle', { address: visibleAddr })} onClick={() => { void handleRemoveMember(member.address); }}><Close size={16} /></IconButton>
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
              <DropdownField id={`add-member-candidate-${project.id}`} size="sm" label={t('selectHumanAria')} value={effectiveCandidate} disabled={memberBusy} onChange={setSelectedCandidate}
                options={candidates.map((c) => [c.address, `${formatMentionHandle(c.address)} (${c.displayName})`])}
              />
              <div className="cb-wb-form-row">
                <div className="cb-wb-form-grow">
                  <DropdownField id={`add-member-perm-${project.id}`} size="sm" label={t('selectPermissionAria')} value={selectedPerm} disabled={memberBusy} onChange={setSelectedPerm}
                    options={PERM_LIST.map((p) => [p, t(PERM_META[p].descKey)])}
                  />
                </div>
                <Button kind="primary" size="sm" renderIcon={UserFollow} disabled={!effectiveCandidate || memberBusy} onClick={() => { void handleAddMember(); }}>{t('addButton')}</Button>
              </div>
            </div>
          ) : <p className="cb-wb-helper">{t('allHumansAlreadyMembers')}</p>)}
        </Layer>
      </Tile>
      {canDelete && (
        <Tile className="cb-wb-card" data-project-danger-zone={project.id}>
          <div className="cb-wb-card-head"><h2 className="cb-wb-card-title">{t('deleteProjectTitle')}</h2></div>
          <p className="cb-wb-helper">{t('deleteProjectDesc')}</p>
          {confirmingDelete ? (
            <Layer withBackground>
              <div className="cb-wb-stack">
                <InlineNotification kind="warning" lowContrast hideCloseButton title={t('deleteProjectConfirmPrompt', { name: project.name })} />
                {deleteError && (
                  <InlineNotification
                    kind="error"
                    lowContrast
                    title={tc('errorTitle')}
                    subtitle={deleteError}
                    onCloseButtonClick={() => setDeleteErrorState(null)}
                  />
                )}
                <div className="cb-wb-actions-end">
                  <Button kind="secondary" size="sm" disabled={deleting} onClick={() => { setDeleteErrorState(null); setConfirmingDeleteFor(null); }}>{tc('cancel')}</Button>
                  <Button kind="danger" size="sm" renderIcon={TrashCan} disabled={deleting} onClick={() => { void handleDeleteProject(); }}>{t('deleteProjectConfirmBtn')}</Button>
                </div>
              </div>
            </Layer>
          ) : <Button kind="danger--tertiary" size="sm" renderIcon={TrashCan} className="cb-project-delete" onClick={() => { setDeleteErrorState(null); setConfirmingDeleteFor(project.id); }}>{t('deleteProjectBtn')}</Button>}
        </Tile>
      )}
    </div>
  );
});
