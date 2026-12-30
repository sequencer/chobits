import { memo, useEffect, useState } from 'react';
import {
  Button, InlineNotification, Layer, Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { Edit, EventSchedule } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { apiSetSecretGrantSites, fetchThreadSecretGrants } from '../../api/httpClient';
import { errMessage } from '../../api/studioHelpers';
import { formatLocalDateTime } from '../../lib/localTime';
import { isViewerSubscribed } from '../../api/studioPermissions';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread, ThreadSecretGrant } from '../../types/models';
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
  const viewerIsSubscribed = isViewerSubscribed(thread, viewer);

  return (
    <div className="cb-wb-stack">
      <ThreadParticipants thread={thread} />
      {canRead && <ThreadSecrets key={thread.id} thread={thread} />}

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

function ThreadSecrets({ thread }: ThreadInfoSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const { tc } = useI18n();
  const { revokeSecretLease } = useStudioActions();
  const connected = useStudioSelector((s) => s.backendConnected);
  const secrets = useStudioSelector((s) => s.secrets);
  const [grants, setGrants] = useState<ThreadSecretGrant[]>();
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [approval, setApproval] = useState<{ id: string; site: string; version: number }>();
  const refresh = () => setRevision((n) => n + 1);
  useEffect(() => {
    if (!connected) return;
    let current = true;
    void fetchThreadSecretGrants(thread.id).then((items) => {
      if (current) {
        setGrants(items);
        setError('');
      }
    }).catch((err) => {
      if (current) {
        setError(errMessage(err));
        setGrants(undefined);
      }
    });
    return () => { current = false; };
  }, [connected, thread.id, thread.revision, thread.updatedAt, thread.status, secrets, revision]);

  const update = async (id: string, sites?: { next: string[]; expected: string[]; version: number }) => {
    setBusy(true);
    setApproval(undefined);
    try {
      if (sites) await apiSetSecretGrantSites(id, sites.next, sites.expected, sites.version);
      else {
        const result = await revokeSecretLease(id);
        if (result.error) throw new Error(result.error);
      }
      refresh();
    } catch (err) {
      setError(errMessage(err));
    } finally {
      setBusy(false);
    }
  };

  if (!connected) return null;
  return (
    <Tile className="cb-wb-card">
      <div className="cb-wb-card-head">
        <span className="cb-wb-card-title">{t('secretGrants')}</span>
        <Button kind="ghost" size="sm" disabled={busy} onClick={refresh}>{t('refreshBtn')}</Button>
      </div>
      {error && <InlineNotification kind="error" lowContrast title={error} hideCloseButton />}
      {thread.status === 'closed' && <p className="cb-wb-body">{t('secretGrantsClosed')}</p>}
      {!error && thread.status === 'open' && !grants?.length && (
        <p className="cb-wb-helper">{t(grants ? 'secretGrantsEmpty' : 'secretGrantsLoading')}</p>
      )}
      {grants?.map(({ leaseId, secretVersion, secretName, ownerAddress, postSeq, siteId, allowedSites, eligibleSites = [], usedCount, maxUses, expiresAt }) => (
        <section className="cb-thread-secret" key={`${siteId}/${ownerAddress}/${secretName}/${postSeq}`}>
          <div className="cb-wb-section-head">
            <strong className="cb-wb-mono">${secretName}@{siteId} · v{secretVersion}</strong>
            {leaseId && (
              <Button kind="danger--ghost" size="sm" disabled={busy} aria-label={t('secretGrantRevokeLabel', { name: secretName })}
                onClick={() => void update(leaseId)}>{t('secretGrantRevoke')}</Button>
            )}
          </div>
          <p className="cb-wb-body">{t('secretGrantBy', { owner: ownerAddress, seq: postSeq })}</p>
          <p className="cb-wb-body">{t('secretGrantUsage', { used: usedCount, max: maxUses, time: formatLocalDateTime(expiresAt) })}</p>
          <p className="cb-wb-body">{t('secretGrantSites', { sites: [siteId, ...allowedSites].join(', ') })}</p>
          {allowedSites.length > 0 && <code className="cb-wb-mono">erza secret {secretName}@{siteId}</code>}
          {leaseId && (eligibleSites.length > 0 || allowedSites.length > 0) && (
            <div className="cb-wb-row-wrap">
              {allowedSites.map((site) => (
                <Button key={site} size="sm" kind="danger--ghost" disabled={busy}
                  onClick={() => void update(leaseId, { next: allowedSites.filter((s) => s !== site), expected: allowedSites, version: secretVersion })}>{t('secretGrantUnshare', { site })}</Button>
              ))}
              {eligibleSites.filter((site) => thread.status === 'open' && !allowedSites.includes(site)).map((site) => (
                approval?.id === leaseId && approval.site === site && approval.version === secretVersion ? (
                  <div className="cb-wb-row-wrap" key={site}>
                    <p className="cb-wb-body" role="alert">{t('secretGrantWarn', { site, name: secretName })}</p>
                    <Button size="sm" kind="ghost" onClick={() => setApproval(undefined)}>{tc('cancel')}</Button>
                    <Button size="sm" kind="primary" disabled={busy}
                      onClick={() => void update(leaseId, { next: [...allowedSites, site], expected: allowedSites, version: secretVersion })}>{t('secretGrantConfirm')}</Button>
                  </div>
                ) : (
                  <Button key={site} size="sm" kind="ghost" disabled={busy}
                    onClick={() => setApproval({ id: leaseId, site, version: secretVersion })}>{t('secretGrantAllow', { site })}</Button>
                )
              ))}
            </div>
          )}
        </section>
      ))}
    </Tile>
  );
}

export default ThreadInfoSidebar;
