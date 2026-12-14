import {
  BookOpen,
  CheckCircle2,
  Clock,
  Flame,
  MessageSquare,
  Paperclip,
  Pin,
  ShieldAlert,
  Users,
} from 'lucide-react';
import { useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { Project, ThreadPostItem } from '../../types/models';

type FeedSortMode = 'hot' | 'new' | 'open' | 'closed';

function getViewerProjectRole(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; cls: string; canTalk: boolean } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), cls: 'blue', canTalk: true };
  }
  const member = project.members.find((m) => m.address === viewer);
  if (member?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), cls: 'purple', canTalk: true };
  }
  if (member?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), cls: 'open', canTalk: true };
  }
  return { label: translateRoleLabel('Member · Read-only', tc), cls: 'warn', canTalk: false };
}

function getExcerptFromThread(thread: { items: { type: string; body?: string }[]; summary: string }): string {
  const firstPost = thread.items.find((i): i is ThreadPostItem => i.type === 'post');
  const raw = firstPost?.body || thread.summary || '';
  const cleaned = prettifyPlainTextMentions(raw, { mode: 'name-only' })
    .replace(/\s+/g, ' ')
    .trim();
  if (cleaned.length <= 160) return cleaned;
  return `${cleaned.slice(0, 158)}…`;
}

/**
 * Reddit-community-style project feed listing pinned and active discussions.
 */
export function ProjectDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    threads,
    wikiByProject,
    centerView,
    activeProjectId,
    openDashboard,
    openProjectWiki,
    openThread,
    openNewThreadModal,
    canManageProject,
    canPinThread,
    toggleThreadPinned,
    getPendingMailHoldsForThread,
    getProject,
    canViewProject,
    getUnreadCountForThread,
  } = useStudio();

  const [sortMode, setSortMode] = useState<FeedSortMode>('hot');

  const activeProject = getProject(activeProjectId);
  if (centerView !== 'project' || !activeProject || !canViewProject(activeProject)) {
    return null;
  }

  const role = getViewerProjectRole(activeProject, viewer, tc);
  const canManage = canManageProject(activeProject);
  const wikiPages = wikiByProject[activeProject.id] ?? [];

  const allProjectThreads = threads.filter((item) => item.projectId === activeProject.id);
  const filteredThreads = allProjectThreads
    .filter((item) => {
      if (sortMode === 'open') return item.status === 'open';
      if (sortMode === 'closed') return item.status === 'closed';
      return true;
    })
    .slice()
    .sort((a, b) => {
      // Pinned threads stay at the top; closed threads always sort to the bottom
      const closedDiff = Number(a.status === 'closed') - Number(b.status === 'closed');
      if (closedDiff !== 0) return closedDiff;
      const pinDiff = Number(Boolean(b.pinned)) - Number(Boolean(a.pinned));
      if (pinDiff !== 0) return pinDiff;
      if (sortMode === 'new') {
        return b.updatedAt.localeCompare(a.updatedAt) || b.iid - a.iid;
      }
      // Hot: prioritize unread activity, open status, pending gates, then recency
      const aScore =
        getUnreadCountForThread(a) * 10 +
        getPendingMailHoldsForThread(a.id).length * 8 +
        (a.status === 'open' ? 4 : 0);
      const bScore =
        getUnreadCountForThread(b) * 10 +
        getPendingMailHoldsForThread(b.id).length * 8 +
        (b.status === 'open' ? 4 : 0);
      if (bScore !== aScore) return bScore - aScore;
      return b.updatedAt.localeCompare(a.updatedAt) || b.iid - a.iid;
    });

  const memberCount = new Set([
    activeProject.creator,
    ...activeProject.members.map((m) => m.address),
  ]).size;

  return (
    <main className="gl-dashboard">
      <div className="gl-dash-container">
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 8,
            flexWrap: 'wrap',
          }}
        >
          <button type="button" className="btn-subtle" onClick={openDashboard}>
            {t('projectBackDashboard')}
          </button>
          <button
            type="button"
            className="btn-sm"
            onClick={() => openProjectWiki(activeProject.id)}
          >
            <BookOpen size={13} aria-hidden="true" />
            <span>{t('redditOpenWikiBtn', { count: wikiPages.length })}</span>
          </button>
        </div>

        {/* Project Banner Header */}
        <header className="gl-project-banner">
          <Avatar
            address={`project:${activeProject.id}`}
            size="xl"
            disablePopover
            alt={activeProject.name}
            title={activeProject.name}
            className="gl-project-avatar"
          />

          <div className="gl-project-banner-meta">
            <div className="gl-project-banner-title-row">
              <h1>{activeProject.name}</h1>
              <span className="gl-project-banner-id mono">{activeProject.id}</span>
              <span
                className={`gl-badge ${activeProject.status === 'active' ? 'open' : ''}`}
              >
                {activeProject.status === 'active' ? tc('statusActive') : tc('statusArchived')}
              </span>
              <span className={`gl-badge ${role.cls}`}>{role.label}</span>
            </div>
            <div className="gl-project-banner-sub">
              <span>
                {memberCount === 1
                  ? t('memberCountOne', { count: memberCount })
                  : t('memberCountMany', { count: memberCount })}
              </span>
              <span>·</span>
              <span>
                {allProjectThreads.length === 1
                  ? t('threadCountOne', { count: allProjectThreads.length })
                  : t('threadCountMany', { count: allProjectThreads.length })}
              </span>
              <span>·</span>
              <span>
                {t('projectCreator')} <IdentityBadge address={activeProject.creator} />
              </span>
            </div>
          </div>

          <div className="gl-project-banner-actions">
            {!role.canTalk && (
              <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                {t('projectReadOnlyNotice')}
              </span>
            )}
            <button
              type="button"
              className="btn-sm btn-confirm"
              disabled={!role.canTalk}
              title={role.canTalk ? t('projectNewThreadTitle') : t('projectReadOnlyNotice')}
              onClick={() => openNewThreadModal(activeProject.id)}
            >
              {t('projectNewThreadBtn')}
            </button>
          </div>
        </header>

        {/* Project Feed Sort Bar */}
        <div className="gl-proj-sort-bar" role="tablist" aria-label={t('projectThreadsTitle')}>
          <button
            type="button"
            role="tab"
            aria-selected={sortMode === 'hot'}
            className={`gl-proj-sort-btn${sortMode === 'hot' ? ' active' : ''}`}
            onClick={() => setSortMode('hot')}
          >
            <Flame size={13} aria-hidden="true" />
            <span>{t('redditSortHot')}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={sortMode === 'new'}
            className={`gl-proj-sort-btn${sortMode === 'new' ? ' active' : ''}`}
            onClick={() => setSortMode('new')}
          >
            <Clock size={13} aria-hidden="true" />
            <span>{t('redditSortNew')}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={sortMode === 'open'}
            className={`gl-proj-sort-btn${sortMode === 'open' ? ' active' : ''}`}
            onClick={() => setSortMode('open')}
          >
            <CheckCircle2 size={13} aria-hidden="true" />
            <span>{t('redditSortOpen')}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={sortMode === 'closed'}
            className={`gl-proj-sort-btn${sortMode === 'closed' ? ' active' : ''}`}
            onClick={() => setSortMode('closed')}
          >
            <span>{t('redditSortClosed')}</span>
          </button>
        </div>

        {/* Project Feed Thread Cards */}
        <div className="gl-proj-feed">
          {filteredThreads.length > 0 ? (
            filteredThreads.map((thread) => {
              const unread = getUnreadCountForThread(thread);
              const posts = thread.items.filter((i): i is ThreadPostItem => i.type === 'post');
              const postCount = posts.length;
              const attachmentCount = posts.reduce((acc, p) => acc + p.attachments.length, 0);
              const runningCount = thread.items.filter(
                (i) => i.type === 'run' && i.status === 'running',
              ).length;
              const participantCount = thread.participants.filter((p) => p.subscribed).length;
              const pendingGates = getPendingMailHoldsForThread(thread.id);
              const excerpt = getExcerptFromThread(thread);
              const allowPin = canManage && canPinThread(thread);
              const isClosed = thread.status === 'closed';

              return (
                <article
                  key={thread.id}
                  data-thread-status={thread.status}
                  className={`gl-proj-post-card${thread.pinned ? ' is-pinned' : ''}${
                    isClosed ? ' is-closed' : ''
                  }`}
                >
                  {/* Left Engagement Column */}
                  <div className="gl-proj-post-rail">
                    <span className={`gl-proj-rail-score${unread > 0 ? ' is-unread' : ''}`}>
                      <MessageSquare size={isClosed ? 12 : 14} aria-hidden="true" />
                      <strong>{unread > 0 ? unread : postCount}</strong>
                    </span>
                    {!isClosed && thread.pinned && (
                      <span className="gl-proj-rail-pin" title={t('pinnedBadge')}>
                        <Pin size={12} aria-hidden="true" />
                      </span>
                    )}
                  </div>

                  {/* Card Main Content */}
                  <div
                    className="gl-proj-post-main"
                    role="button"
                    tabIndex={0}
                    onClick={() => openThread(thread.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        openThread(thread.id);
                      }
                    }}
                  >
                    {isClosed ? (
                      <div className="gl-proj-closed-row">
                        <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', flexShrink: 0 }}>
                          #{thread.iid}
                        </span>
                        <h2 className="gl-proj-post-title">{thread.title}</h2>
                        <div className="gl-proj-closed-right">
                          {unread > 0 && (
                            <span className="gl-msg-count is-new" style={{ padding: '0 5px', fontSize: 10.5 }}>
                              +{unread}
                            </span>
                          )}
                          <span className="gl-badge closed gl-closed-silent-badge">
                            {tc('statusClosed')}
                          </span>
                          <span className="gl-proj-action-stat">
                            <MessageSquare size={12} aria-hidden="true" />
                            <span>{postCount}</span>
                          </span>
                          {allowPin && (
                            <button
                              type="button"
                              className={`gl-proj-pin-btn${thread.pinned ? ' is-pinned' : ''}`}
                              onClick={(e) => {
                                e.stopPropagation();
                                toggleThreadPinned(thread.id);
                              }}
                            >
                              <Pin size={12} aria-hidden="true" />
                              <span>{thread.pinned ? t('unpinThreadBtn') : t('pinThreadBtn')}</span>
                            </button>
                          )}
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="gl-proj-post-meta">
                          {thread.pinned && (
                            <span className="gl-proj-pinned-pill">
                              <Pin size={11} aria-hidden="true" />
                              <span>{t('pinnedBadge')}</span>
                            </span>
                          )}
                          <Avatar address={thread.starter} size="xs" />
                          <span>{t('redditPostedBy')}</span>
                          <IdentityBadge address={thread.starter} />
                          <span>·</span>
                          <span className="mono">#{thread.iid}</span>
                          <span>·</span>
                          <span>{t('updatedAt', { time: formatLocalDateTime(thread.updatedAt) })}</span>
                        </div>

                        <h2 className="gl-proj-post-title">{thread.title}</h2>

                        <div className="gl-proj-post-flairs">
                          <span
                            className="gl-badge open"
                            style={{ fontSize: 11, padding: '1px 7px' }}
                          >
                            {tc('statusOpen')}
                          </span>
                          {thread.labels.map((label) => (
                            <span key={label} className="gl-proj-flair">
                              {label}
                            </span>
                          ))}
                          {pendingGates.length > 0 && (
                            <span className="gl-badge purple" style={{ fontSize: 11, padding: '1px 7px' }}>
                              <ShieldAlert size={11} aria-hidden="true" />
                              <span>{t('redditPendingGateFlair', { count: pendingGates.length })}</span>
                            </span>
                          )}
                          {runningCount > 0 && (
                            <span className="gl-badge warn" style={{ fontSize: 11, padding: '1px 7px' }}>
                              <span className="gl-spinner" />
                              <span>{t('projectRunningCount', { count: runningCount })}</span>
                            </span>
                          )}
                        </div>

                        {excerpt && <p className="gl-proj-post-excerpt">{excerpt}</p>}

                        <div className="gl-proj-post-actions">
                          <span className="gl-proj-action-stat">
                            <MessageSquare size={13} aria-hidden="true" />
                            <span>{t('redditCommentsCount', { count: postCount })}</span>
                            {unread > 0 && (
                              <span className="gl-msg-count is-new" style={{ padding: '0 5px', fontSize: 10.5 }}>
                                +{unread}
                              </span>
                            )}
                          </span>

                          <span className="gl-proj-action-stat">
                            <Users size={13} aria-hidden="true" />
                            <span>
                              {participantCount === 1
                                ? t('participantCountOne', { count: participantCount })
                                : t('participantCountMany', { count: participantCount })}
                            </span>
                          </span>

                          {attachmentCount > 0 && (
                            <span className="gl-proj-action-stat">
                              <Paperclip size={13} aria-hidden="true" />
                              <span>{t('redditAttachmentsCount', { count: attachmentCount })}</span>
                            </span>
                          )}

                          {allowPin && (
                            <button
                              type="button"
                              className={`gl-proj-pin-btn${thread.pinned ? ' is-pinned' : ''}`}
                              onClick={(e) => {
                                e.stopPropagation();
                                toggleThreadPinned(thread.id);
                              }}
                            >
                              <Pin size={12} aria-hidden="true" />
                              <span>{thread.pinned ? t('unpinThreadBtn') : t('pinThreadBtn')}</span>
                            </button>
                          )}
                        </div>
                      </>
                    )}
                  </div>
                </article>
              );
            })
          ) : (
            <div className="gl-dash-empty" style={{ border: '1px solid var(--border)', borderRadius: 6 }}>
              {t('projectEmptyThreads')}
            </div>
          )}
        </div>
      </div>
    </main>
  );
}
