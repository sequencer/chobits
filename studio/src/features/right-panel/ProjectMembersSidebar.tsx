import { useEffect, useState } from 'react';
import {
  Button,
  IconButton,
  Layer,
  Select,
  SelectItem,
  Tag,
  TextArea,
  Tile,
} from '@carbon/react';
import {
  ArrowLeft,
  ArrowRight,
  Book,
  Close,
  Document,
  Edit,
  UserFollow,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import type { CommonKey } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  formatMentionHandle,
  formatVisibleAddress,
  prettifyComposerText,
} from '../../lib/identityPrettifier';
import { formatLocalDate } from '../../lib/localTime';
import { InlineMentionText } from '../../lib/markdownLite';
import type { Project, ProjectPermission } from '../../types/models';
import './workbench.scss';

export interface ProjectMembersSidebarProps {
  project: Project;
}

type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray' | 'cool-gray' | 'gray';

function getViewerProjectRoleMeta(
  isCreator: boolean,
  permission: ProjectPermission | undefined,
  tc: (key: CommonKey) => string,
): { label: string; tagType: CarbonTagType } {
  if (isCreator) return { label: tc('roleCreator'), tagType: 'blue' };
  if (permission === 'admin') return { label: tc('roleAdmin'), tagType: 'purple' };
  if (permission === 'talk') return { label: tc('permTalk'), tagType: 'teal' };
  if (permission === 'read') return { label: tc('permRead'), tagType: 'warm-gray' };
  return { label: tc('roleNoAccess'), tagType: 'gray' };
}

function getPermissionTagType(permission: ProjectPermission): CarbonTagType {
  if (permission === 'admin') return 'purple';
  if (permission === 'talk') return 'teal';
  return 'warm-gray';
}

/**
 * Persistent project-level description, Wiki entry, and member access sidebar.
 */
export function ProjectMembersSidebar({ project }: ProjectMembersSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const {
    viewer,
    centerView,
    identities,
    threads,
    wikiByProject,
    getIdentity,
    canManageProject,
    openProjectWiki,
    openProjectDashboard,
    updateProjectDescription,
    addProjectMember,
    updateProjectMemberPermission,
    removeProjectMember,
  } = useStudio();

  const [expanded, setExpanded] = useState(false);
  const [selectedCandidate, setSelectedCandidate] = useState('');
  const [selectedPerm, setSelectedPerm] = useState<ProjectPermission>('talk');
  const [editingDesc, setEditingDesc] = useState(false);
  const [descDraft, setDescDraft] = useState(project.description);

  useEffect(() => {
    setEditingDesc(false);
    setDescDraft(project.description);
  }, [project.id, project.description]);

  const isCreator = project.creator === viewer;
  const canManage = canManageProject(project);
  const memberList = project.members.filter((m) => m.address !== project.creator);
  const viewerMember = memberList.find((m) => m.address === viewer);
  const roleBadge = getViewerProjectRoleMeta(isCreator, viewerMember?.permission, tc);

  const allMemberAddrs = [project.creator, ...memberList.map((m) => m.address)];
  const adminCount = memberList.filter((m) => m.permission === 'admin').length;
  const talkCount = memberList.filter((m) => m.permission === 'talk').length;
  const readCount = memberList.length - adminCount - talkCount;

  const wikiPages = wikiByProject[project.id] ?? [];

  const projThreads = threads.filter((tItem) => tItem.projectId === project.id);
  const openCount = projThreads.filter((tItem) => tItem.status === 'open').length;
  const closedCount = projThreads.length - openCount;

  const creatorInfo = getIdentity(project.creator);

  const candidates = identities.filter(
    (identity) =>
      identity.kind === 'human' &&
      identity.address !== project.creator &&
      !memberList.some((m) => m.address === identity.address),
  );
  const firstCandidate = candidates[0];
  const effectiveCandidate = candidates.some((c) => c.address === selectedCandidate)
    ? selectedCandidate
    : firstCandidate
      ? firstCandidate.address
      : '';

  return (
    <div className="cb-wb-stack">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{t('projectDescTitle')}</span>
          {canManage && !editingDesc && (
            <Button
              kind="ghost"
              size="sm"
              renderIcon={Edit}
              onClick={() => {
                setDescDraft(prettifyComposerText(project.description));
                setEditingDesc(true);
              }}
            >
              {t('projectDescEditBtn')}
            </Button>
          )}
        </div>

        {editingDesc ? (
          <Layer withBackground>
            <div className="cb-wb-stack">
              <TextArea
                id={`project-desc-input-${project.id}`}
                labelText={t('projectDescTitle')}
                hideLabel
                rows={3}
                value={descDraft}
                placeholder={t('projectDescPlaceholder')}
                onChange={(e) => setDescDraft(prettifyComposerText(e.target.value))}
              />
              <div className="cb-wb-actions-end">
                <Button
                  kind="secondary"
                  size="sm"
                  onClick={() => {
                    setDescDraft(prettifyComposerText(project.description));
                    setEditingDesc(false);
                  }}
                >
                  {tc('cancel')}
                </Button>
                <Button
                  kind="primary"
                  size="sm"
                  onClick={() => {
                    updateProjectDescription(project.id, descDraft);
                    setEditingDesc(false);
                  }}
                >
                  {tc('save')}
                </Button>
              </div>
            </div>
          </Layer>
        ) : (
          <p className="cb-wb-body">
            {project.description.trim() ? (
              <InlineMentionText text={project.description.trim()} />
            ) : (
              t('projectDescEmpty')
            )}
          </p>
        )}
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <Book size={16} aria-hidden="true" />
            <span>{t('projectWikiTitle')}</span>
          </div>
          <Tag type="cool-gray" size="sm">
            {wikiPages.length}
          </Tag>
        </div>

        <p className="cb-wb-body">{t('projectWikiDesc', { count: wikiPages.length })}</p>

        {wikiPages.length > 0 && (
          <ul className="cb-wb-list">
            {wikiPages.slice(0, 4).map((page) => (
              <li key={page.slug}>
                <Button
                  kind="ghost"
                  size="sm"
                  renderIcon={Document}
                  className="cb-wb-wiki-link-btn"
                  onClick={() => openProjectWiki(project.id, page.slug)}
                >
                  {page.title}
                </Button>
              </li>
            ))}
          </ul>
        )}

        <Button
          kind="tertiary"
          size="sm"
          renderIcon={centerView === 'project-wiki' ? ArrowLeft : ArrowRight}
          className="cb-wb-full-btn"
          onClick={() =>
            centerView === 'project-wiki'
              ? openProjectDashboard(project.id)
              : openProjectWiki(project.id)
          }
        >
          {(centerView === 'project-wiki'
            ? t('projectWikiBackThreadsBtn')
            : t('projectWikiOpenBtn')
          )
            .replace(/^[←→]\s*/, '')
            .replace(/\s*[←→]$/, '')}
        </Button>
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{t('projectAccessTitle')}</span>
          <Tag type={roleBadge.tagType} size="sm">
            {roleBadge.label}
          </Tag>
        </div>

        <div className="cb-wb-stack">
          <p className="cb-wb-body">
            {t('projectCreatorPrefix')} <IdentityBadge address={project.creator} /> ·{' '}
            {t('projectCreatedAt', { date: formatLocalDate(project.createdAt) })}
          </p>
          <p className="cb-wb-body">
            {t(
              projThreads.length === 1 ? 'projectThreadStatsOne' : 'projectThreadStatsOther',
              { total: projThreads.length, open: openCount, closed: closedCount },
            )}
          </p>
          <p className="cb-wb-body">
            {t(
              allMemberAddrs.length === 1 ? 'projectMemberStatsOne' : 'projectMemberStatsOther',
              {
                total: allMemberAddrs.length,
                admin: adminCount,
                talk: talkCount,
                read: readCount,
              },
            )}
          </p>
          <p className="cb-wb-helper">{t('projectCascadeHint')}</p>
        </div>
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">
            {t(allMemberAddrs.length === 1 ? 'memberCountOne' : 'memberCountOther', {
              count: allMemberAddrs.length,
            })}
          </span>
          <Button
            kind="ghost"
            size="sm"
            aria-expanded={expanded}
            onClick={() => setExpanded((prev) => !prev)}
          >
            {expanded ? t('collapse') : canManage ? t('manage') : t('view')}
          </Button>
        </div>

        <div className="cb-wb-row-wrap">
          <span className="avatar-stack">
            {allMemberAddrs.slice(0, 6).map((addr) => (
              <Avatar key={addr} address={addr} size="sm" />
            ))}
          </span>
          {allMemberAddrs.length > 6 && (
            <Tag type="cool-gray" size="sm">
              +{allMemberAddrs.length - 6}
            </Tag>
          )}
        </div>

        <p className="cb-wb-helper">
          {t('memberRoleSummary', { admin: adminCount, talk: talkCount, read: readCount })}
        </p>

        {expanded && (
          <Layer withBackground>
            <div className="cb-wb-stack">
              <div className="cb-wb-section-head">
                <span className="cb-wb-section-label">
                  {t('membersHeadingCount', { count: allMemberAddrs.length })}
                </span>
                <span className="cb-wb-helper">{t('accessColumnHeader')}</span>
              </div>

              <ul className="cb-wb-list">
                <li className="cb-wb-member-row">
                  <div className="cb-wb-member-id">
                    <Avatar address={project.creator} size="sm" />
                    <div className="cb-wb-member-text">
                      <div className="cb-wb-member-addr">
                        <IdentityBadge address={project.creator} />
                      </div>
                      <div className="cb-wb-member-meta">
                        {creatorInfo
                          ? `${creatorInfo.displayName} · ${creatorInfo.role}`
                          : tc('roleCreator')}
                      </div>
                    </div>
                  </div>
                  <Tag type="blue" size="sm">
                    {tc('roleCreator')}
                  </Tag>
                </li>

                {memberList.map((member) => {
                  const info = getIdentity(member.address);
                  const visibleAddr = formatVisibleAddress(member.address);
                  const permLabel =
                    member.permission === 'admin'
                      ? tc('permAdmin')
                      : member.permission === 'talk'
                        ? tc('permTalk')
                        : tc('permRead');

                  return (
                    <li key={member.address} className="cb-wb-member-row">
                      <div className="cb-wb-member-id">
                        <Avatar address={member.address} size="sm" />
                        <div className="cb-wb-member-text">
                          <div className="cb-wb-member-addr">
                            <IdentityBadge address={member.address} />
                          </div>
                          <div className="cb-wb-member-meta">
                            {info ? `${info.displayName} · ${info.role}` : tc('kindHuman')}
                          </div>
                        </div>
                      </div>

                      {canManage ? (
                        <div className="cb-wb-member-controls">
                          <Select
                            id={`member-perm-${project.id}-${member.address}`}
                            size="sm"
                            labelText={t('memberPermissionAria', { address: visibleAddr })}
                            hideLabel
                            value={member.permission}
                            onChange={(e) =>
                              updateProjectMemberPermission(
                                project.id,
                                member.address,
                                e.target.value as ProjectPermission,
                              )
                            }
                          >
                            <SelectItem value="admin" text={tc('permAdmin')} />
                            <SelectItem value="talk" text={tc('permTalk')} />
                            <SelectItem value="read" text={tc('permRead')} />
                          </Select>
                          <IconButton
                            kind="ghost"
                            size="sm"
                            label={t('removeMemberTitle', { address: visibleAddr })}
                            onClick={() => removeProjectMember(project.id, member.address)}
                          >
                            <Close size={16} />
                          </IconButton>
                        </div>
                      ) : (
                        <Tag type={getPermissionTagType(member.permission)} size="sm">
                          {permLabel}
                        </Tag>
                      )}
                    </li>
                  );
                })}
              </ul>

              {canManage && (
                <div className="cb-wb-stack">
                  {candidates.length > 0 ? (
                    <>
                      <div className="cb-wb-section-head">
                        <span className="cb-wb-section-label">{t('addMemberTitle')}</span>
                      </div>
                      <Select
                        id={`add-member-candidate-${project.id}`}
                        size="sm"
                        labelText={t('selectHumanAria')}
                        value={effectiveCandidate}
                        onChange={(e) => setSelectedCandidate(e.target.value)}
                      >
                        {candidates.map((c) => (
                          <SelectItem
                            key={c.address}
                            value={c.address}
                            text={`${formatMentionHandle(c.address)} (${c.displayName})`}
                          />
                        ))}
                      </Select>
                      <div className="cb-wb-form-row">
                        <div className="cb-wb-form-grow">
                          <Select
                            id={`add-member-perm-${project.id}`}
                            size="sm"
                            labelText={t('selectPermissionAria')}
                            value={selectedPerm}
                            onChange={(e) => setSelectedPerm(e.target.value as ProjectPermission)}
                          >
                            <SelectItem value="admin" text={t('permAdminOptionDesc')} />
                            <SelectItem value="talk" text={t('permTalkOptionDesc')} />
                            <SelectItem value="read" text={t('permReadOptionDesc')} />
                          </Select>
                        </div>
                        <Button
                          kind="primary"
                          size="sm"
                          renderIcon={UserFollow}
                          disabled={!effectiveCandidate}
                          onClick={() => {
                            if (!effectiveCandidate) return;
                            addProjectMember(project.id, effectiveCandidate, selectedPerm);
                          }}
                        >
                          {t('addButton')}
                        </Button>
                      </div>
                    </>
                  ) : (
                    <p className="cb-wb-helper">{t('allHumansAlreadyMembers')}</p>
                  )}
                </div>
              )}
            </div>
          </Layer>
        )}
      </Tile>
    </div>
  );
}

export default ProjectMembersSidebar;
