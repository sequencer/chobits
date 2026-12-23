import {
  Breadcrumb,
  BreadcrumbItem,
  Button,
  Tag,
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
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import type { Thread, ThreadAccessInfo } from '../../types/models';
import './thread.scss';

export interface ThreadHeaderProps {
  thread: Thread;
}

type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray' | 'red' | 'cool-gray';

function roleTagType(roleLabel: ThreadAccessInfo['roleLabel']): CarbonTagType {
  switch (roleLabel) {
    case 'Creator':
      return 'blue';
    case 'Admin':
      return 'purple';
    case 'Member · Talk':
    case 'Public · Talk':
      return 'teal';
    case 'Member · Read-only':
      return 'warm-gray';
    case 'No access':
      return 'red';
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
  const project =
    thread.projectId !== null ? (access.project ?? getProject(thread.projectId)) : null;

  return (
    <header className="cb-thread-header">
      {thread.projectId !== null && project && (
        <div className="cb-thread-breadcrumb">
          <Breadcrumb noTrailingSlash>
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
            <BreadcrumbItem isCurrentPage>
              {t('threadWord')} #{thread.iid}
            </BreadcrumbItem>
          </Breadcrumb>
        </div>
      )}

      <div className="cb-thread-title-row">
        <h1 className="cb-thread-title">{thread.title}</h1>

        <div className="cb-thread-actions">
          {access.canRead && (
            <Button
              kind={isSidebarPinned ? 'tertiary' : 'ghost'}
              size="sm"
              renderIcon={isSidebarPinned ? PinFilled : Pin}
              onClick={() => toggleUserThreadPinned(thread.id)}
              title={isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')}
            >
              {isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')}
            </Button>
          )}
          {thread.projectId !== null && canPin && (
            <Button
              kind={isProjectPinned ? 'tertiary' : 'ghost'}
              size="sm"
              renderIcon={isProjectPinned ? PinFilled : Pin}
              onClick={() => toggleThreadPinned(thread.id)}
              title={isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')}
            >
              {isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')}
            </Button>
          )}
          {access.canRead && (
            <Button
              kind={isSidebarArchived ? 'tertiary' : 'ghost'}
              size="sm"
              renderIcon={isSidebarArchived ? Reset : Archive}
              onClick={() => toggleUserThreadArchived(thread.id)}
              title={isSidebarArchived ? t('unarchiveThread') : t('archiveThread')}
            >
              {isSidebarArchived ? t('unarchiveThread') : t('archiveThread')}
            </Button>
          )}
          {access.canTalk && (
            <Button
              kind="secondary"
              size="sm"
              renderIcon={thread.status === 'open' ? Locked : Unlocked}
              onClick={() => toggleThreadStatus(thread.id)}
            >
              {thread.status === 'open' ? t('closeThread') : t('reopenThread')}
            </Button>
          )}
        </div>
      </div>

      <div className="cb-thread-meta-row">
        <IconIndicator
          kind={thread.status === 'open' ? 'succeeded' : 'not-started'}
          label={thread.status === 'open' ? tc('statusOpen') : tc('statusClosed')}
        />

        {isProjectPinned && (
          <Tag type="cyan" size="sm" renderIcon={PinFilled}>
            {t('projectPinnedBadge')}
          </Tag>
        )}

        <Tag type={roleTagType(access.roleLabel)} size="sm">
          {translateRoleLabel(access.roleLabel, tc)}
        </Tag>

        <span>
          {t('threadWord')} <strong className="mono">#{thread.iid}</strong>{' '}
          {t('startedByBefore')}
        </span>

        <span className="cb-thread-author-inline">
          <Avatar address={thread.starter} size="xs" />
          <IdentityBadge address={thread.starter} />
        </span>

        {t('startedByAfter') ? <span>{t('startedByAfter')}</span> : null}

        <span className="cb-thread-meta-sep" aria-hidden="true">
          &middot;
        </span>
        <span className="cb-thread-id-code mono">{thread.id}</span>
      </div>
    </header>
  );
}
