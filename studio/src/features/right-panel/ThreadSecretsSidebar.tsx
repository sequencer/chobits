import { memo, useEffect, useState } from 'react';
import { Button, InlineNotification, Tile } from '@carbon/react';
import { Locked } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { apiSetSecretGrantSites, fetchThreadSecretGrants } from '../../api/httpClient';
import { errMessage } from '../../api/studioHelpers';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import type { Thread, ThreadSecretGrant } from '../../types/models';
import './workbench.scss';

export interface ThreadSecretsSidebarProps { thread: Thread }

export const ThreadSecretsSidebar = memo(function ThreadSecretsSidebar({ thread }: ThreadSecretsSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const { tc } = useI18n();
  const { revokeSecretLease } = useStudioActions();
  const { connected, secrets, canRead } = useStudioSelector((s) => ({
    connected: s.backendConnected,
    secrets: s.secrets,
    canRead: s.getThreadAccess(thread).canRead,
  }), shallowEqual);
  const [grants, setGrants] = useState<ThreadSecretGrant[] | undefined>(() => (connected ? undefined : []));
  const [revision, setRevision] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [approval, setApproval] = useState<{ id: string; site: string; version: number }>();
  const refresh = () => setRevision((n) => n + 1);

  useEffect(() => {
    if (!connected || !canRead) return;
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
  }, [connected, canRead, thread.id, thread.revision, thread.updatedAt, thread.status, secrets, revision]);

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

  if (!canRead) return null;

  return (
    <div className="cb-wb-stack" data-testid="thread-secrets-sidebar">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">
            <Locked size={16} aria-hidden="true" />
            <span>{t('secretGrants')}</span>
          </span>
          <Button kind="ghost" size="sm" disabled={busy || !connected} onClick={refresh}>{t('refreshBtn')}</Button>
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
    </div>
  );
});

export default ThreadSecretsSidebar;
