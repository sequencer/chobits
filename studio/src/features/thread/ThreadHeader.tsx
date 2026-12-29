import { memo, useEffect, useRef, useState } from 'react';
import { Breadcrumb, BreadcrumbItem, InlineNotification, MenuItem, Modal, OverflowMenu, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { Locked, Pin, PinFilled, Unlocked } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRoleLabel } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { isRemoteThread } from '../../lib/studioRouter';
import { UNCATEGORIZED_PROJECT_ID, type Thread } from '../../types/models';
import { MoveThreadModal } from '../modals/ThreadActionModal';
import './thread.scss';
import '../../styles/carbon-overflow-menu.scss';
import '../../styles/carbon-breadcrumb.scss';
import '../../styles/carbon-modal.scss';

export interface ThreadHeaderProps {
  thread: Thread;
}

function MoveThreadMenu({ thread }: ThreadHeaderProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const [pendingMove, setPendingMove] = useState<string | null>();
  const projects = useStudioSelector((s) => s.projects);
  const canMove = useStudioSelector((s) => s.canMoveThreadToProject);
  const destinations = projects.filter((project) => canMove(thread, project.id));
  const canMoveOut = canMove(thread, null);
  if (!canMoveOut && !destinations.length) return null;

  return (
    <>
      <OverflowMenu size="sm" menuAlignment="bottom-end" label={tp('moveToProject')}>
        {destinations.map((project) => (
          <MenuItem key={project.id} label={t('moveToDestination', { project: project.name })}
            onClick={() => setPendingMove(project.id)} />
        ))}
        {canMoveOut && <MenuItem label={t('moveToDestination', { project: tp('noProjectOpen') })}
          onClick={() => setPendingMove(null)} />}
      </OverflowMenu>
      {pendingMove !== undefined && (
        <MoveThreadModal thread={thread} projectId={pendingMove} onClose={() => setPendingMove(undefined)} />
      )}
    </>
  );
}

function CloseThreadButton({ thread, onStatusChange }: ThreadHeaderProps & { onStatusChange: (status: Thread['status']) => Promise<void> }) {
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const launcher = useRef<HTMLButtonElement>(null);

  return (
    <>
      <IconButton ref={launcher} kind="ghost" size="sm" label={t('closeThread')} aria-haspopup="dialog" onClick={() => setConfirmOpen(true)}>
        <Locked size={16} />
      </IconButton>
      <Modal
        open={confirmOpen}
        danger
        alert
        size="sm"
        launcherButtonRef={launcher}
        modalHeading={t('closeThreadConfirmTitle', { iid: thread.iid })}
        closeButtonLabel={tc('cancel')}
        primaryButtonText={t('closeThread')}
        secondaryButtonText={tc('cancel')}
        onRequestClose={() => setConfirmOpen(false)}
        onRequestSubmit={() => {
          setConfirmOpen(false);
          void onStatusChange('closed');
        }}
      >
        <p>{t('closeThreadConfirmBody', { title: thread.title })}</p>
      </Modal>
    </>
  );
}

export const ThreadHeader = memo(function ThreadHeader({ thread }: ThreadHeaderProps) {
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const [actionError, setActionError] = useState<string | null>(null);
  const [prevThreadId, setPrevThreadId] = useState(thread.id);
  const activeThreadIdRef = useRef(thread.id);

  if (prevThreadId !== thread.id) {
    setPrevThreadId(thread.id);
    setActionError(null);
  }

  useEffect(() => {
    activeThreadIdRef.current = thread.id;
  }, [thread.id]);

  const handleSetStatus = async (status: Thread['status']) => {
    const reqThreadId = thread.id;
    setActionError(null);
    const res = await actions.setThreadStatus(reqThreadId, status);
    if (activeThreadIdRef.current === reqThreadId && res.error) {
      setActionError(res.error);
    }
  };
  const { canRead, canTalk, canAdmin, roleLabel, project, canPin, isSidebarPinned } =
    useStudioSelector((s) => {
      const access = s.getThreadAccess(thread);
      return {
        canRead: access.canRead,
        canTalk: access.canTalk,
        canAdmin: access.canAdmin,
        roleLabel: access.roleLabel,
        project: thread.projectId !== null ? (access.project ?? s.getProject(thread.projectId)) : null,
        canPin: s.canPinThread(thread),
        isSidebarPinned: s.isThreadUserPinned(thread.id),
      };
    }, shallowEqual);

  const isRemote = isRemoteThread(thread);
  const isProjectPinned = !isRemote && thread.projectId !== null && Boolean(thread.pinned);
  const crumbId = thread.projectId !== null && project ? project.id : UNCATEGORIZED_PROJECT_ID;
  const crumbName = thread.projectId !== null && project ? project.name : ts('sidebarDefaultFolderName');

  return (
    <header className="cb-thread-header">
      <div className="cb-thread-eyebrow-row">
        <div className="cb-thread-breadcrumb">
          <Breadcrumb noTrailingSlash>
            {!isRemote && (
              <BreadcrumbItem
                href={`#project-${crumbId}`}
                onClick={(e) => { e.preventDefault(); actions.openProjectDashboard(crumbId); }}
                title={t('openProjectDashboard', { name: crumbName })}
              >
                {crumbName}
              </BreadcrumbItem>
            )}
            <BreadcrumbItem isCurrentPage><span className="mono">#{thread.iid}</span></BreadcrumbItem>
          </Breadcrumb>
          {isRemote && <Tag type="blue" size="sm">{t('remoteHomeSiteBadge', { site: thread.hostSite })}</Tag>}
          {isRemote && typeof thread.revision === 'number' && <Tag type="gray" size="sm">r{thread.revision}</Tag>}
        </div>

        <div className="cb-thread-actions">
          {canRead && thread.status === 'open' && (
            <IconButton kind="ghost" size="sm" className={isSidebarPinned ? 'is-toggled' : undefined} aria-pressed={isSidebarPinned} label={isSidebarPinned ? t('unpinSidebarThread') : t('pinSidebarThread')} onClick={() => actions.toggleUserThreadPinned(thread.id)}>
              {isSidebarPinned ? <PinFilled size={16} /> : <Pin size={16} />}
            </IconButton>
          )}
          {!isRemote && thread.projectId !== null && canPin && (
            <IconButton kind="ghost" size="sm" className={isProjectPinned ? 'is-toggled' : undefined} aria-pressed={isProjectPinned} label={isProjectPinned ? t('unpinProjectThread') : t('pinProjectThread')} onClick={() => actions.toggleThreadPinned(thread.id)}>
              {isProjectPinned ? <PinFilled size={16} /> : <Pin size={16} />}
            </IconButton>
          )}
          {!isRemote && canAdmin && <MoveThreadMenu key={`move-${thread.id}`} thread={thread} />}
          {canAdmin && (thread.status === 'open' ? (
            <CloseThreadButton key={thread.id} thread={thread} onStatusChange={handleSetStatus} />
          ) : (
            <IconButton kind="ghost" size="sm" label={t('reopenThread')} onClick={() => void handleSetStatus('open')}>
              <Unlocked size={16} />
            </IconButton>
          ))}
        </div>
      </div>

      {actionError && (
        <InlineNotification
          kind="error"
          lowContrast
          title={tc('errorTitle')}
          subtitle={actionError}
          onCloseButtonClick={() => setActionError(null)}
        />
      )}

      {thread.syncStatus === 'stale' && (
        <InlineNotification kind="warning" lowContrast hideCloseButton title={t('remoteSyncStaleBanner')} />
      )}
      {thread.syncStatus === 'syncing' && (
        <InlineNotification kind="info" lowContrast hideCloseButton title={t('remoteSyncSyncingBanner', { site: thread.hostSite })} />
      )}
      {thread.syncStatus === 'revoked' && (
        <InlineNotification kind="error" lowContrast hideCloseButton title={t('remoteSyncRevokedBanner')} />
      )}

      <h1 className="cb-thread-title">{thread.title}</h1>

      <div className="cb-thread-meta-row">
        <IconIndicator kind={thread.status === 'open' ? 'succeeded' : 'not-started'} label={thread.status === 'open' ? tc('statusOpen') : tc('statusClosed')} />
        <span className="cb-thread-meta-sep" aria-hidden="true">&middot;</span>
        <span className="cb-thread-starter-byline">
          {t('startedByBefore') ? <span>{t('startedByBefore')}</span> : null}
          <span className="cb-thread-author-inline">
            <Avatar address={thread.starter} size="xs" />
            <IdentityBadge address={thread.starter} />
          </span>
          {t('startedByAfter') ? <span>{t('startedByAfter')}</span> : null}
        </span>
        {!canTalk && (
          <>
            <span className="cb-thread-meta-sep" aria-hidden="true">&middot;</span>
            <span className="cb-thread-readonly-role">{translateRoleLabel(roleLabel, tc)}</span>
          </>
        )}
      </div>
    </header>
  );
});
