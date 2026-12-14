import { FolderKanban, MessageSquare } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import type { Project } from '../../types/models';
import { MailGateHoldCard } from '../thread/MailGateHoldCard';

function formatMentionSnippet(body: string): string {
  const lines = body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith('>') && !line.startsWith('```'));
  const raw = lines.length > 0 ? lines.join(' ') : body;
  return prettifyPlainTextMentions(
    raw
      .replace(/`([^`]+)`/g, '$1')
      .replace(/\*\*([^*]+)\*\*/g, '$1'),
    { mode: 'name-only' },
  )
    .replace(/\s+/g, ' ')
    .trim();
}

function getProjectViewerBadge(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; cls: string } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), cls: 'blue' };
  }
  const membership = project.members.find((m) => m.address === viewer);
  if (membership?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), cls: 'purple' };
  }
  if (membership?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), cls: 'open' };
  }
  return { label: translateRoleLabel('Member · Read-only', tc), cls: 'warn' };
}

export function InboxDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    threads,
    centerView,
    openThread,
    openProjectDashboard,
    openNewThreadModal,
    setNewProjectModalOpen,
    markMentionHandled,
    markAllMentionsHandled,
    markThreadRead,
    markAllThreadsRead,
    setViewerThreadSubscribed,
    getProject,
    getThreadAccess,
    getVisibleProjects,
    getVisiblePendingMailHolds,
    getUnreadCountForThread,
    getUnhandledMentionsForViewer,
    getSubscribedUpdatesForViewer,
  } = useStudio();

  if (centerView !== 'dashboard') return null;

  const pendingMailHolds = getVisiblePendingMailHolds();
  const unhandledMentions = getUnhandledMentionsForViewer();
  const subscribedUpdates = getSubscribedUpdatesForViewer();
  const visibleProjects = getVisibleProjects();
  const hasUnreadSubscribed = subscribedUpdates.some((u) => u.unreadCount > 0);

  return (
    <main className="gl-dashboard">
      <div className="gl-dash-container">
        <div className="gl-dash-head">
          <h1>{t('inboxTitle')}</h1>

          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
            {unhandledMentions.length > 0 && (
              <button
                type="button"
                className="btn-sm"
                onClick={markAllMentionsHandled}
              >
                {t('inboxMarkAllHandled')}
              </button>
            )}
            {hasUnreadSubscribed && (
              <button
                type="button"
                className="btn-sm"
                onClick={markAllThreadsRead}
              >
                {t('inboxMarkAllRead')}
              </button>
            )}
            <button
              type="button"
              className="btn-confirm btn-sm"
              onClick={() => openNewThreadModal()}
            >
              {t('inboxNewThread')}
            </button>
          </div>
        </div>

        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('inboxMailGatesHeading')}</span>
              <span className="gl-badge">{pendingMailHolds.length}</span>
            </div>
          </div>

          {pendingMailHolds.length > 0 ? (
            pendingMailHolds.map(({ hold, thread: holdThread }) => (
              <MailGateHoldCard
                key={hold.id}
                hold={hold}
                thread={holdThread}
                canDecide={getThreadAccess(holdThread).canTalk}
                variant="dashboard"
              />
            ))
          ) : (
            <div className="gl-dash-empty">{t('inboxMailGatesZero')}</div>
          )}
        </section>

        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('inboxUnhandledMentions')}</span>
              <span className="gl-badge blue">{unhandledMentions.length}</span>
            </div>
          </div>

          {unhandledMentions.length > 0 ? (
            unhandledMentions.map(({ thread, post }) => {
              const proj = getProject(thread.projectId);
              const unread = getUnreadCountForThread(thread);
              const unreadLabel =
                unread === 1
                  ? t('inboxNewMsgOne', { count: unread })
                  : t('inboxNewMsgMany', { count: unread });
              const mentionSnippet = formatMentionSnippet(post.body);

              return (
                <div key={`${thread.id}:${post.id}`} className="gl-dash-row">
                  <div
                    className="gl-dash-row-main clickable"
                    role="button"
                    tabIndex={0}
                    onClick={() => openThread(thread.id, post.seq)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        openThread(thread.id, post.seq);
                      }
                    }}
                  >
                    <div className="gl-dash-row-content">
                      <div className="gl-dash-mention-brief" title={mentionSnippet}>
                        <span className="gl-dash-mention-who">
                          <IdentityBadge address={post.author} alwaysFull />
                          <span className="gl-dash-mention-verb">{t('inboxMentionedYou')}</span>
                        </span>
                        <span className="gl-dash-mention-text">{mentionSnippet}</span>
                      </div>

                      <div className="gl-dash-mention-source">
                        <a
                          href={`/threads/${encodeURIComponent(thread.id)}#post-${post.seq}`}
                          className="gl-dash-mention-thread"
                          onClick={(e) => e.preventDefault()}
                        >
                          <span className="gl-dash-mention-iid">#{thread.iid}</span>
                          <span>{thread.title}</span>
                        </a>

                        {thread.projectId !== null && proj && (
                          <button
                            type="button"
                            className="gl-project-pill is-clickable is-subtle"
                            title={t('inboxOpenProjectTitle', { name: proj.name })}
                            onClick={(e) => {
                              e.stopPropagation();
                              openProjectDashboard(proj.id);
                            }}
                          >
                            <FolderKanban size={11} aria-hidden="true" />
                            <span>{proj.name}</span>
                          </button>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="gl-dash-actions">
                    {unread > 0 && (
                      <span
                        className="gl-msg-count is-new"
                        title={unreadLabel}
                        aria-label={unreadLabel}
                      >
                        <MessageSquare size={13} aria-hidden="true" />
                        <span>{unread}</span>
                      </span>
                    )}
                    <button
                      type="button"
                      className="btn-sm"
                      onClick={(e) => {
                        e.stopPropagation();
                        markMentionHandled(thread.id, post.seq);
                      }}
                    >
                      {t('inboxMarkHandled')}
                    </button>
                  </div>
                </div>
              );
            })
          ) : (
            <div className="gl-dash-empty">
              {t('inboxAllMentionsHandledBefore')} <IdentityBadge address={viewer} />{' '}
              {t('inboxAllMentionsHandledAfter')}
            </div>
          )}
        </section>

        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('inboxSubscribedActivity')}</span>
              <span className={`gl-badge ${subscribedUpdates.length > 0 ? 'open' : ''}`}>
                {subscribedUpdates.length}
              </span>
            </div>
          </div>

          {subscribedUpdates.length > 0 ? (
            subscribedUpdates.map(({ thread, unreadCount }) => {
              const proj = getProject(thread.projectId);
              const unreadLabel =
                unreadCount === 1
                  ? t('inboxNewMsgOne', { count: unreadCount })
                  : t('inboxNewMsgMany', { count: unreadCount });

              return (
                <div key={thread.id} className="gl-dash-row">
                  <div
                    className="gl-dash-row-main clickable"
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
                    <div className="gl-dash-row-content">
                      <div className="gl-dash-hero-row">
                        <a
                          href={`/threads/${encodeURIComponent(thread.id)}`}
                          className="gl-dash-hero-title"
                          onClick={(e) => e.preventDefault()}
                        >
                          <span className="gl-dash-iid">#{thread.iid}</span>
                          {thread.title}
                        </a>

                        {thread.projectId !== null && proj && (
                          <button
                            type="button"
                            className="gl-project-pill is-clickable"
                            title={t('inboxOpenProjectTitle', { name: proj.name })}
                            onClick={(e) => {
                              e.stopPropagation();
                              openProjectDashboard(proj.id);
                            }}
                          >
                            <FolderKanban size={12} aria-hidden="true" />
                            <span>{proj.name}</span>
                          </button>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="gl-dash-actions">
                    {unreadCount > 0 && (
                      <span
                        className="gl-msg-count is-new"
                        title={unreadLabel}
                        aria-label={unreadLabel}
                      >
                        <MessageSquare size={13} aria-hidden="true" />
                        <span>{unreadCount}</span>
                      </span>
                    )}
                    {unreadCount > 0 && (
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={(e) => {
                          e.stopPropagation();
                          markThreadRead(thread.id);
                        }}
                      >
                        {t('inboxMarkRead')}
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn-sm"
                      onClick={(e) => {
                        e.stopPropagation();
                        setViewerThreadSubscribed(thread.id, false);
                      }}
                    >
                      {t('inboxUnsubscribe')}
                    </button>
                  </div>
                </div>
              );
            })
          ) : (
            <div className="gl-dash-empty">
              {t('inboxNoSubActivityBefore')} <IdentityBadge address={viewer} />{' '}
              {t('inboxNoSubActivityAfter')}
            </div>
          )}
        </section>

        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('inboxProjectsOverview')}</span>
              <span className="gl-badge">{visibleProjects.length}</span>
            </div>
            <button
              type="button"
              className="btn-sm"
              onClick={() => setNewProjectModalOpen(true)}
            >
              {t('inboxNewProject')}
            </button>
          </div>

          {visibleProjects.length > 0 ? (
            <div className="gl-proj-list" style={{ border: 'none', borderRadius: 0 }}>
              {visibleProjects.map((proj) => {
                const badge = getProjectViewerBadge(proj, viewer, tc);
                const memberCount = new Set([
                  proj.creator,
                  ...proj.members.map((m) => m.address),
                ]).size;
                const threadCount = threads.filter((t) => t.projectId === proj.id).length;

                return (
                  <div
                    key={proj.id}
                    className="gl-proj-summary-card"
                    role="button"
                    tabIndex={0}
                    onClick={() => openProjectDashboard(proj.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        openProjectDashboard(proj.id);
                      }
                    }}
                  >
                    <div className="gl-proj-summary-main">
                      <div className="gl-dash-hero-row">
                        <span className="gl-dash-hero-title">{proj.name}</span>
                        <span className={`gl-badge ${badge.cls}`}>{badge.label}</span>
                      </div>
                      <div className="gl-proj-summary-desc">
                        {proj.description
                          ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' })
                          : t('sharedProjectWorkspace')}
                      </div>
                    </div>

                    <div className="gl-proj-summary-stats">
                      <span>
                        {memberCount === 1
                          ? t('memberCountOne', { count: memberCount })
                          : t('memberCountMany', { count: memberCount })}
                      </span>
                      <span style={{ color: 'var(--border)' }}>·</span>
                      <span>
                        {threadCount === 1
                          ? t('threadCountOne', { count: threadCount })
                          : t('threadCountMany', { count: threadCount })}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="gl-dash-empty">
              {t('inboxNoProjectsBefore')} <IdentityBadge address={viewer} />{' '}
              {t('inboxNoProjectsAfter')}
            </div>
          )}
        </section>
      </div>
    </main>
  );
}
