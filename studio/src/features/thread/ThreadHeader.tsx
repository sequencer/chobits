import {
  Breadcrumb,
  BreadcrumbItem,
  IconButton,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Archive,
  Locked,
  Pin,
  PinFilled,
  Reset,
  Unlocked,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRoleLabel } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { UNCATEGORIZED_PROJECT_ID, type Thread } from '../../types/models';
import './thread.scss';

export interface ThreadHeaderProps {
  thread: Thread;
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
  const ts = useSliceT(SHELL_MESSAGES);

  const access = getThreadAccess(thread);
  const canPin = canPinThread(thread);
  const isProjectPinned = thread.projectId !== null && Boolean(thread.pinned);
  const isSidebarPinned = isThreadUserPinned(thread.id);
  const isSidebarArchived = isThreadUserArchived(thread.id);
  const project =
    thread.projectId !== null ? (access.project ?? getProject(thread.projectId)) : null;

  return (
    <header className="cb-thread-header">
      <div className="cb-thread-eyebrow-row">
        <div className="cb-thread-breadcrumb">
          <Breadcrumb noTrailingSlash>
            {thread.projectId !== null && project ? (
              <BreadcrumbItem
                href={`#project-${project.id}`}
                onClick={(e) => {
                  e.preventDefault();
                  openProjectDashboard(project.id);
                }}
                title={t('openProjectDashboard', { name: project.name })}
              >
                {project.name}
              </BreadcrumbItem>
            ) : (
              <BreadcrumbItem
                href={`#project-${UNCATEGORIZED_PROJECT_ID}`}
                onClick={(e) => {
                  e.preventDefault();
                  openProjectDashboard(UNCATEGORIZED_PROJECT_ID);
                }}
                title={t('openProjectDashboard', { name: ts('sidebarDefaultFolderName') })}
              >
                {ts('sidebarDefaultFolderName')}
              </BreadcrumbItem>
            )}
            <BreadcrumbItem isCurrentPage>
              <span className="mono">#{thread.iid}</span>
            </BreadcrumbItem>
          </Breadcrumb>
        </div>

        <div className="cb-thread-actions">
          {access.canRead && (
            <IconButton
              kind="ghost"
              size="sm"
              className={isSidebarPinned ? 'is-toggled' : undefined}
              aria-pressed={isSidebarPinned}
              label={isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')}
              onClick={() => toggleUserThreadPinned(thread.id)}
            >
              {isSidebarPinned ? <PinFilled size={16} /> : <Pin size={16} />}
            </IconButton>
          )}
          {thread.projectId !== null && canPin && (
            <IconButton
              kind="ghost"
              size="sm"
              className={isProjectPinned ? 'is-toggled' : undefined}
              aria-pressed={isProjectPinned}
              label={isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')}
              onClick={() => toggleThreadPinned(thread.id)}
            >
              {isProjectPinned ? <PinFilled size={16} /> : <Pin size={16} />}
            </IconButton>
          )}
          {access.canRead && (
            <IconButton
              kind="ghost"
              size="sm"
              className={isSidebarArchived ? 'is-toggled' : undefined}
              aria-pressed={isSidebarArchived}
              label={isSidebarArchived ? t('unarchiveThread') : t('archiveThread')}
              onClick={() => toggleUserThreadArchived(thread.id)}
            >
              {isSidebarArchived ? <Reset size={16} /> : <Archive size={16} />}
            </IconButton>
          )}
          {access.canTalk && (
            <IconButton
              kind="ghost"
              size="sm"
              label={thread.status === 'open' ? t('closeThread') : t('reopenThread')}
              onClick={() => toggleThreadStatus(thread.id)}
            >
              {thread.status === 'open' ? <Locked size={16} /> : <Unlocked size={16} />}
            </IconButton>
          )}
        </div>
      </div>

      <h1 className="cb-thread-title">{thread.title}</h1>

      <div className="cb-thread-meta-row">
        <IconIndicator
          kind={thread.status === 'open' ? 'succeeded' : 'not-started'}
          label={thread.status === 'open' ? tc('statusOpen') : tc('statusClosed')}
        />

        <span className="cb-thread-meta-sep" aria-hidden="true">
          &middot;
        </span>

        <span className="cb-thread-starter-byline">
          {t('startedByBefore') ? <span>{t('startedByBefore')}</span> : null}
          <span className="cb-thread-author-inline">
            <Avatar address={thread.starter} size="xs" />
            <IdentityBadge address={thread.starter} />
          </span>
          {t('startedByAfter') ? <span>{t('startedByAfter')}</span> : null}
        </span>

        {!access.canTalk && (
          <>
            <span className="cb-thread-meta-sep" aria-hidden="true">
              &middot;
            </span>
            <span className="cb-thread-readonly-role">
              {translateRoleLabel(access.roleLabel, tc)}
            </span>
          </>
        )}
      </div>
    </header>
  );
}
