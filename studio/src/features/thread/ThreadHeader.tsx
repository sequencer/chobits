import { Archive, ArchiveRestore, Folder, Pin } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRoleLabel } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import type { Thread, ThreadAccessInfo } from '../../types/models';

export interface ThreadHeaderProps {
  thread: Thread;
}

function roleBadgeClass(roleLabel: ThreadAccessInfo['roleLabel']): string {
  switch (roleLabel) {
    case 'Creator':
      return 'blue';
    case 'Admin':
      return 'purple';
    case 'Member · Talk':
    case 'Public · Talk':
      return 'open';
    case 'Member · Read-only':
      return 'warn';
    case 'No access':
      return 'err';
  }
}

export function ThreadHeader({ thread }: ThreadHeaderProps) {
  const {
    getThreadAccess,
    getProject,
    canPinThread,
    isThreadUserPinned,
    isThreadUserArchived,
    toggleThreadPinned,
    toggleUserThreadPinned,
    toggleUserThreadArchived,
    toggleThreadStatus,
    openProjectDashboard,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const access = getThreadAccess(thread);
  const canPin = canPinThread(thread);
  const isProjectPinned = thread.projectId !== null && Boolean(thread.pinned);
  const isSidebarPinned = isThreadUserPinned(thread.id);
  const isSidebarArchived = isThreadUserArchived(thread.id);
  const project = thread.projectId !== null ? (access.project ?? getProject(thread.projectId)) : null;

  return (
    <div className="gl-issue-header">
      <div className="gl-issue-title-row">
        <h1>{thread.title}</h1>
        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
          {access.canRead && (
            <button
              type="button"
              className={isSidebarPinned ? 'btn-confirm btn-sm' : 'btn-sm'}
              onClick={() => toggleUserThreadPinned(thread.id)}
              title={isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')}
            >
              <Pin size={13} aria-hidden="true" />
              <span>{isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')}</span>
            </button>
          )}
          {thread.projectId !== null && canPin && (
            <button
              type="button"
              className={isProjectPinned ? 'btn-confirm btn-sm' : 'btn-sm'}
              onClick={() => toggleThreadPinned(thread.id)}
              title={isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')}
            >
              <Pin size={13} aria-hidden="true" />
              <span>{isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')}</span>
            </button>
          )}
          {access.canRead && (
            <button
              type="button"
              className={isSidebarArchived ? 'btn-confirm btn-sm' : 'btn-sm'}
              onClick={() => toggleUserThreadArchived(thread.id)}
              title={isSidebarArchived ? t('unarchiveThread') : t('archiveThread')}
            >
              {isSidebarArchived ? (
                <ArchiveRestore size={13} aria-hidden="true" />
              ) : (
                <Archive size={13} aria-hidden="true" />
              )}
              <span>{isSidebarArchived ? t('unarchiveThread') : t('archiveThread')}</span>
            </button>
          )}
          {access.canTalk && (
            <button type="button" onClick={() => toggleThreadStatus(thread.id)}>
              {thread.status === 'open' ? t('closeThread') : t('reopenThread')}
            </button>
          )}
        </div>
      </div>
      <div className="gl-issue-meta-row">
        {isProjectPinned && (
          <span className="gl-badge open" style={{ gap: 4 }}>
            <Pin size={11} aria-hidden="true" />
            <span>{t('projectPinnedBadge')}</span>
          </span>
        )}
        <span className={`gl-badge ${thread.status === 'open' ? 'open' : 'closed'}`}>
          {thread.status === 'open' ? tc('statusOpen') : tc('statusClosed')}
        </span>
        {thread.projectId !== null && project && (
          <button
            type="button"
            className="gl-project-pill is-clickable"
            onClick={() => openProjectDashboard(project.id)}
            title={t('openProjectDashboard', { name: project.name })}
          >
            <Folder size={12} aria-hidden="true" />
            <span>{project.name}</span>
          </button>
        )}
        <span className={`gl-badge ${roleBadgeClass(access.roleLabel)}`}>
          {translateRoleLabel(access.roleLabel, tc)}
        </span>
        <span>
          {t('threadWord')} <strong className="mono">#{thread.iid}</strong> {t('startedByBefore')}
        </span>
        <span className="gl-author-inline">
          <Avatar address={thread.starter} size="xs" />
          <IdentityBadge address={thread.starter} />
        </span>
        {t('startedByAfter') ? <span>{t('startedByAfter')}</span> : null}
        <span className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {thread.id}
        </span>
      </div>
    </div>
  );
}
