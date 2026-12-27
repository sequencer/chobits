import { memo, useState } from 'react';
import {
  Button, InlineNotification, Layer, Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { Edit, EventSchedule } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { sameIdentity } from '../../api/studioPermissions';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread } from '../../types/models';
import { ThreadParticipants } from './ThreadParticipants';
import './workbench.scss';
import '../cronjobs/cronjobs.scss';
import '../../styles/carbon-form-controls.scss';

export interface ThreadInfoSidebarProps { thread: Thread }

export const ThreadInfoSidebar = memo(function ThreadInfoSidebar({ thread }: ThreadInfoSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const tcron = useSliceT(CRONJOB_MESSAGES);
  const actions = useStudioActions();
  const viewer = useStudioSelector((s) => s.viewer);
  const { canRead, canTalk } = useStudioSelector((s) => s.getThreadAccess(thread), shallowEqual);
  const threadCronjobs = useStudioSelector(
    (s) => s.cronjobs.filter((j) => j.targetMode === 'existing_thread' && j.threadId === thread.id),
    shallowEqual,
  );

  const [updating, setUpdating] = useState(false);
  const [error, setError] = useState('');
  const setSubscribed = async (subscribed: boolean) => {
    setUpdating(true);
    const result = await actions.setViewerThreadSubscribed(thread.id, subscribed);
    setError(result.error ?? '');
    setUpdating(false);
  };
  const viewerIsSubscribed = thread.viewerSubscribed ?? thread.participants.some((p) => sameIdentity(p.address, viewer) && p.subscribed);

  return (
    <div className="cb-wb-stack">
      <ThreadParticipants thread={thread} />

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head"><span className="cb-wb-card-title">{t('notificationsTitle')}</span></div>
        <Toggle
          id={`thread-notif-toggle-${thread.id}`} size="sm" labelText={t('replyNotifications')}
          labelA={t('mentionOnly')} labelB={t('allReplies')} toggled={viewerIsSubscribed}
          disabled={updating || !canRead} onToggle={(checked) => void setSubscribed(checked)}
        />
        {error && <InlineNotification kind="error" lowContrast title={error} onCloseButtonClick={() => setError('')} />}
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{tcron('threadSidebarSectionTitle', { count: threadCronjobs.length })}</span>
          <Button kind="ghost" size="sm" onClick={actions.openCronjobsPage}>{tcron('threadSidebarManageBtn')}</Button>
        </div>

        {threadCronjobs.length > 0 ? (
          <Layer withBackground>
            <ul className="cb-cron-sidebar-list">
              {threadCronjobs.map((job) => (
                <li key={job.id} className="cb-cron-sidebar-item">
                  <div className="cb-cron-sidebar-item-info">
                    <span className="cb-cron-sidebar-item-name">{job.name}</span>
                    <span className="cb-cron-sidebar-item-sub">{job.triggerKind === 'url_poll' ? `${job.intervalSecs}s · ${job.pollUrl}` : `${job.cronExpr} (${job.timezone})`}</span>
                  </div>
                  <div className="cb-inline-flex">
                    <IconIndicator kind={job.running ? 'in-progress' : !job.enabled ? 'not-started' : job.lastStatus === 'error' ? 'failed' : 'succeeded'} label={job.enabled ? tc('enabled') : tcron('statusPaused')} />
                    <IconButton kind="ghost" size="sm" label={tcron('editBtn')} onClick={() => actions.openCronjobModal({ editJob: job })}><Edit size={16} /></IconButton>
                  </div>
                </li>
              ))}
            </ul>
          </Layer>
        ) : <p className="cb-wb-helper">{tcron('threadSidebarEmpty')}</p>}

        {canTalk && thread.status === 'open' && <Button kind="tertiary" size="sm" renderIcon={EventSchedule} onClick={() => actions.openCronjobModal({ defaultThreadId: thread.id })}>{tcron('threadSidebarAddBtn')}</Button>}
      </Tile>
    </div>
  );
});

export default ThreadInfoSidebar;
