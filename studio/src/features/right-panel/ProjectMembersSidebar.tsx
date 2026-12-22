import { BookOpen, Edit3 } from 'lucide-react';
import { useEffect, useState } from 'react';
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

export interface ProjectMembersSidebarProps {
  project: Project;
}

function getViewerProjectRoleMeta(
  isCreator: boolean,
  permission: ProjectPermission | undefined,
  tc: (key: CommonKey) => string,
): { label: string; cls: string } {
  if (isCreator) return { label: tc('roleCreator'), cls: 'blue' };
  if (permission === 'admin') return { label: tc('roleAdmin'), cls: 'purple' };
  if (permission === 'talk') return { label: tc('permTalk'), cls: 'open' };
  if (permission === 'read') return { label: tc('permRead'), cls: 'warn' };
  return { label: tc('roleNoAccess'), cls: 'err' };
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
    backendConnected,
    setProjectPeerTrust,
    addProjectMember,
    updateProjectMemberPermission,
    removeProjectMember,
  } = useStudio();

  const [expanded, setExpanded] = useState(false);
  const [selectedCandidate, setSelectedCandidate] = useState('');
  const [selectedPerm, setSelectedPerm] = useState<ProjectPermission>('talk');
  const [savingTrust, setSavingTrust] = useState(false);
  const [trustError, setTrustError] = useState(false);
  const [editingDesc, setEditingDesc] = useState(false);
  const [descDraft, setDescDraft] = useState(project.description);

  useEffect(() => {
    setEditingDesc(false);
    setTrustError(false);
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
    <>
      {isCreator && backendConnected && typeof project.trustLocalPeers === 'boolean' && (
        <div className="gl-side-block">
          <label className="gl-side-head">
            <span>{t('peerTrustTitle')}</span>
            <input
              type="checkbox"
              checked={project.trustLocalPeers}
              disabled={savingTrust}
              onChange={async (event) => {
                setSavingTrust(true);
                setTrustError(false);
                try {
                  await setProjectPeerTrust(project.id, event.target.checked);
                } catch {
                  setTrustError(true);
                } finally {
                  setSavingTrust(false);
                }
              }}
            />
          </label>
          <p className="gl-side-desc-body">{t('peerTrustScope')}</p>
          {trustError && <p role="alert">{t('peerTrustError')}</p>}
        </div>
      )}
      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('projectDescTitle')}</span>
          {canManage && !editingDesc && (
            <button
              type="button"
              className="btn-subtle"
              onClick={() => {
                setDescDraft(prettifyComposerText(project.description));
                setEditingDesc(true);
              }}
            >
              <Edit3 size={12} aria-hidden="true" />
              <span>{t('projectDescEditBtn')}</span>
            </button>
          )}
        </div>
        {editingDesc ? (
          <div className="gl-side-desc-edit">
            <textarea
              className="gl-side-desc-textarea"
              rows={3}
              value={descDraft}
              placeholder={t('projectDescPlaceholder')}
              onChange={(e) => setDescDraft(prettifyComposerText(e.target.value))}
            />
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '6px' }}>
              <button
                type="button"
                className="btn-sm"
                onClick={() => {
                  setDescDraft(prettifyComposerText(project.description));
                  setEditingDesc(false);
                }}
              >
                {tc('cancel')}
              </button>
              <button
                type="button"
                className="btn-sm btn-confirm"
                onClick={() => {
                  updateProjectDescription(project.id, descDraft);
                  setEditingDesc(false);
                }}
              >
                {tc('save')}
              </button>
            </div>
          </div>
        ) : (
          <p className="gl-side-desc-body">
            {project.description.trim() ? (
              <InlineMentionText text={project.description.trim()} />
            ) : (
              t('projectDescEmpty')
            )}
          </p>
        )}
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: '5px' }}>
            <BookOpen size={13} aria-hidden="true" />
            <span>{t('projectWikiTitle')}</span>
          </span>
          <span className="gl-badge neutral">{wikiPages.length}</span>
        </div>
        <p className="gl-side-desc-body" style={{ marginBottom: '8px' }}>
          {t('projectWikiDesc', { count: wikiPages.length })}
        </p>
        {wikiPages.length > 0 && (
          <div className="gl-side-wiki-links">
            {wikiPages.slice(0, 4).map((page) => (
              <button
                key={page.slug}
                type="button"
                className="gl-side-wiki-link"
                onClick={() => openProjectWiki(project.id, page.slug)}
              >
                {page.title}
              </button>
            ))}
          </div>
        )}
        <button
          type="button"
          className="btn-sm btn-primary gl-side-wiki-cta"
          onClick={() =>
            centerView === 'project-wiki'
              ? openProjectDashboard(project.id)
              : openProjectWiki(project.id)
          }
        >
          {centerView === 'project-wiki'
            ? t('projectWikiBackThreadsBtn')
            : t('projectWikiOpenBtn')}
        </button>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('projectAccessTitle')}</span>
          <span className={`gl-badge ${roleBadge.cls}`}>{roleBadge.label}</span>
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: '5px', fontSize: '12px' }}>
          <div style={{ color: 'var(--text-secondary)' }}>
            {t('projectCreatorPrefix')} <IdentityBadge address={project.creator} /> ·{' '}
            {t('projectCreatedAt', { date: formatLocalDate(project.createdAt) })}
          </div>
          <div style={{ color: 'var(--text-secondary)' }}>
            {t(
              projThreads.length === 1 ? 'projectThreadStatsOne' : 'projectThreadStatsOther',
              { total: projThreads.length, open: openCount, closed: closedCount },
            )}
          </div>
          <div style={{ color: 'var(--text-secondary)' }}>
            {t(
              allMemberAddrs.length === 1 ? 'projectMemberStatsOne' : 'projectMemberStatsOther',
              {
                total: allMemberAddrs.length,
                admin: adminCount,
                talk: talkCount,
                read: readCount,
              },
            )}
          </div>
          <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
            {t('projectCascadeHint')}
          </div>
        </div>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>
            {t(allMemberAddrs.length === 1 ? 'memberCountOne' : 'memberCountOther', {
              count: allMemberAddrs.length,
            })}
          </span>
          <button
            type="button"
            className="btn-subtle"
            aria-expanded={expanded}
            onClick={() => setExpanded((prev) => !prev)}
          >
            {expanded ? t('collapse') : canManage ? t('manage') : t('view')}
          </button>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: '6px', flexWrap: 'wrap' }}>
          <span className="avatar-stack">
            {allMemberAddrs.slice(0, 6).map((addr) => (
              <Avatar key={addr} address={addr} size="sm" />
            ))}
          </span>
          {allMemberAddrs.length > 6 && (
            <span style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
              +{allMemberAddrs.length - 6}
            </span>
          )}
        </div>

        <div className="gl-participants-summary">
          {t('memberRoleSummary', { admin: adminCount, talk: talkCount, read: readCount })}
        </div>

        {expanded && (
          <div className="gl-participants-drawer">
            <div className="gl-sub-section">
              <div className="gl-sub-section-head">
                <span>{t('membersHeadingCount', { count: allMemberAddrs.length })}</span>
                <span
                  style={{
                    fontWeight: 400,
                    textTransform: 'none',
                    letterSpacing: 0,
                    color: 'var(--text-muted)',
                  }}
                >
                  {t('accessColumnHeader')}
                </span>
              </div>

              <div className="gl-sub-row">
                <div className="gl-sub-id">
                  <Avatar address={project.creator} size="sm" />
                  <div className="gl-sub-text">
                    <div className="gl-sub-addr">
                      <IdentityBadge address={project.creator} />
                    </div>
                    <div className="gl-sub-meta">
                      {creatorInfo
                        ? `${creatorInfo.displayName} · ${creatorInfo.role}`
                        : tc('roleCreator')}
                    </div>
                  </div>
                </div>
                <span className="gl-badge blue">{tc('roleCreator')}</span>
              </div>

              {memberList.map((member) => {
                const info = getIdentity(member.address);
                const permBadgeCls =
                  member.permission === 'admin'
                    ? 'purple'
                    : member.permission === 'talk'
                      ? 'open'
                      : 'warn';
                const permLabel =
                  member.permission === 'admin'
                    ? tc('permAdmin')
                    : member.permission === 'talk'
                      ? tc('permTalk')
                      : tc('permRead');
                return (
                  <div key={member.address} className="gl-sub-row">
                    <div className="gl-sub-id">
                      <Avatar address={member.address} size="sm" />
                      <div className="gl-sub-text">
                        <div className="gl-sub-addr">
                          <IdentityBadge address={member.address} />
                        </div>
                        <div className="gl-sub-meta">
                          {info ? `${info.displayName} · ${info.role}` : tc('kindHuman')}
                        </div>
                      </div>
                    </div>

                    {canManage ? (
                      <div
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: '4px',
                          flexShrink: 0,
                        }}
                      >
                        <select
                          className="gl-policy-select"
                          aria-label={t('memberPermissionAria', {
                            address: formatVisibleAddress(member.address),
                          })}
                          value={member.permission}
                          onChange={(e) =>
                            updateProjectMemberPermission(
                              project.id,
                              member.address,
                              e.target.value as ProjectPermission,
                            )
                          }
                        >
                          <option value="admin">{tc('permAdmin')}</option>
                          <option value="talk">{tc('permTalk')}</option>
                          <option value="read">{tc('permRead')}</option>
                        </select>
                        <button
                          type="button"
                          className="btn-subtle"
                          style={{ padding: '2px 6px', fontSize: '13px', lineHeight: 1 }}
                          title={t('removeMemberTitle', {
                            address: formatVisibleAddress(member.address),
                          })}
                          aria-label={t('removeMemberTitle', {
                            address: formatVisibleAddress(member.address),
                          })}
                          onClick={() => removeProjectMember(project.id, member.address)}
                        >
                          &times;
                        </button>
                      </div>
                    ) : (
                      <span className={`gl-badge ${permBadgeCls}`}>{permLabel}</span>
                    )}
                  </div>
                );
              })}
            </div>

            {canManage && (
              <div className="gl-sub-section">
                {candidates.length > 0 ? (
                  <>
                    <div className="gl-sub-section-head">
                      <span>{t('addMemberTitle')}</span>
                    </div>
                    <div style={{ display: 'flex', flexDirection: 'column', gap: '6px' }}>
                      <select
                        aria-label={t('selectHumanAria')}
                        value={effectiveCandidate}
                        onChange={(e) => setSelectedCandidate(e.target.value)}
                        style={{ width: '100%', padding: '4px 6px', fontSize: '12px' }}
                      >
                        {candidates.map((c) => (
                          <option key={c.address} value={c.address}>
                            {formatMentionHandle(c.address)} ({c.displayName})
                          </option>
                        ))}
                      </select>
                      <div style={{ display: 'flex', gap: '6px' }}>
                        <select
                          aria-label={t('selectPermissionAria')}
                          value={selectedPerm}
                          onChange={(e) => setSelectedPerm(e.target.value as ProjectPermission)}
                          style={{ flex: 1, minWidth: 0, padding: '4px 6px', fontSize: '12px' }}
                        >
                          <option value="admin">{t('permAdminOptionDesc')}</option>
                          <option value="talk">{t('permTalkOptionDesc')}</option>
                          <option value="read">{t('permReadOptionDesc')}</option>
                        </select>
                        <button
                          type="button"
                          className="btn-sm btn-confirm"
                          disabled={!effectiveCandidate}
                          onClick={() => {
                            if (!effectiveCandidate) return;
                            addProjectMember(project.id, effectiveCandidate, selectedPerm);
                          }}
                        >
                          {t('addButton')}
                        </button>
                      </div>
                    </div>
                  </>
                ) : (
                  <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
                    {t('allHumansAlreadyMembers')}
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </>
  );
}

export default ProjectMembersSidebar;
