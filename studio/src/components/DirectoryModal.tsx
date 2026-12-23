import { useEffect, useMemo, useState } from 'react';
import type { FormEvent, JSX, MouseEvent } from 'react';
import { useStudio } from '../api/studioContext';
import { getSameSiteShareTargetsHelper } from '../api/studioStore';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatMentionHandle, formatVisibleAddress } from '../lib/identityPrettifier';
import { formatLocalDateTime } from '../lib/localTime';
import { translateIdentityStatus, translateSiteStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { Identity, PeerPairingRequest, SiteInfo } from '../types/models';
import { Avatar } from './Avatar';
import { IdentityBadge } from './IdentityBadge';
import { TeamsSection } from './TeamsSection';
import { WebCliLoginModal } from './WebCliLoginModal';
import { WorkerAccountsSection, type OpenWorkerLoginRequest } from './WorkerAccountsSection';

function peerStatusBadgeClass(status: PeerPairingRequest['status']): string {
  if (status === 'approved') return 'ok';
  if (status === 'rejected') return 'err';
  return 'warn';
}

function siteStatusBadgeClass(status: SiteInfo['status']): string {
  if (status === 'online') return 'ok';
  if (status === 'degraded') return 'warn';
  return 'err';
}

function identityStatusBadgeClass(status: Identity['status']): string {
  if (status === 'online') return 'open';
  if (status === 'idle') return 'warn';
  if (status === 'archived') return 'err';
  return 'blue';
}

function focusComposerSoon(): void {
  if (typeof window === 'undefined') return;
  window.requestAnimationFrame(() => {
    const textarea = document.querySelector<HTMLTextAreaElement>('.gl-editor-body textarea');
    if (textarea) {
      textarea.scrollIntoView({ behavior: 'smooth', block: 'center' });
      textarea.focus();
    }
  });
}

export function DirectoryModal(): JSX.Element | null {
  const {
    directoryOpen,
    setDirectoryOpen,
    viewer,
    peeringEnabled,
    isSiteAdmin,
    sites,
    identities,
    threads,
    activeThreadId,
    centerView,
    mailGatePolicy,
    resourceShares,
    peerRequests,
    getThreadAccess,
    insertTextIntoComposer,
    openThread,
    setSenderPaused,
    setTargetInboundHold,
    grantResourceShare,
    revokeResourceShare,
    requestPeerPairing,
    decidePeerRequest,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [query, setQuery] = useState('');
  const [shareTargetByResource, setShareTargetByResource] = useState<Record<string, string>>({});
  const [pairEndpoint, setPairEndpoint] = useState('');
  const [pairSiteId, setPairSiteId] = useState('');
  const [loginModalReq, setLoginModalReq] = useState<OpenWorkerLoginRequest | null>(null);

  useEffect(() => {
    if (!directoryOpen) {
      setQuery('');
      setPairEndpoint('');
      setPairSiteId('');
      setLoginModalReq(null);
      return;
    }
    const handleKeyDown = (e: KeyboardEvent): void => {
      if (e.key === 'Escape' && !loginModalReq) {
        e.preventDefault();
        e.stopPropagation();
        setDirectoryOpen(false);
      }
    };
    document.addEventListener('keydown', handleKeyDown, true);
    return () => {
      document.removeEventListener('keydown', handleKeyDown, true);
    };
  }, [directoryOpen, loginModalReq, setDirectoryOpen]);

  const normalizedQuery = query.trim().toLowerCase();

  const filteredSites = useMemo(() => {
    if (!normalizedQuery) return sites;
    return sites.filter((s) =>
      [s.id, s.label, s.trustDomain, s.subnet, s.transport, s.status]
        .join(' ')
        .toLowerCase()
        .includes(normalizedQuery),
    );
  }, [sites, normalizedQuery]);

  const { humans, agents } = useMemo(() => {
    const matches = (id: Identity): boolean => {
      if (!normalizedQuery) return true;
      return [
        id.address,
        id.name,
        id.site,
        id.kind,
        id.displayName,
        id.role,
        id.harness ?? '',
        id.model ?? '',
        id.status,
      ]
        .join(' ')
        .toLowerCase()
        .includes(normalizedQuery);
    };
    const filtered = identities.filter(matches);
    return {
      humans: filtered.filter((id) => id.kind === 'human'),
      agents: filtered.filter((id) => id.kind === 'agent'),
    };
  }, [identities, normalizedQuery]);

  const sameSiteTargets = useMemo(
    () => getSameSiteShareTargetsHelper(identities, viewer),
    [identities, viewer],
  );

  if (!directoryOpen) return null;

  const activeThread = threads.find((t) => t.id === activeThreadId) ?? null;
  const threadAccess = activeThread ? getThreadAccess(activeThread) : null;
  const canTalkInThread = activeThread !== null && Boolean(threadAccess?.canTalk);
  const isViewingThread = centerView === 'thread' && activeThread !== null;

  const handleBackdropClick = (e: MouseEvent<HTMLDivElement>): void => {
    if (e.target === e.currentTarget) {
      setDirectoryOpen(false);
    }
  };

  const handlePairSubmit = (e: FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    const cleanEndpoint = pairEndpoint.trim();
    if (!cleanEndpoint) return;
    requestPeerPairing(cleanEndpoint, pairSiteId.trim() || undefined);
    setPairEndpoint('');
    setPairSiteId('');
  };

  const handleMention = (address: string): void => {
    if (!activeThread || !canTalkInThread) return;
    insertTextIntoComposer(activeThread.id, `${formatMentionHandle(address)} `);
    if (!isViewingThread) {
      openThread(activeThread.id);
    }
    setDirectoryOpen(false);
    focusComposerSoon();
  };

  const handleOpenComposer = (): void => {
    if (!activeThread || !canTalkInThread) return;
    if (!isViewingThread) {
      openThread(activeThread.id);
    }
    setDirectoryOpen(false);
    focusComposerSoon();
  };

  const renderIdentityCard = (id: Identity): JSX.Element => {
    const cardShares =
      id.kind === 'agent'
        ? resourceShares.filter((s) => s.resourceAddress === id.address)
        : [];
    const availableShareTargets =
      id.kind === 'agent'
        ? sameSiteTargets.filter(
            (target) => !cardShares.some((s) => s.granteeAddress === target.address),
          )
        : [];
    const firstAvailableTarget = availableShareTargets[0]?.address ?? '';
    const storedSelection = shareTargetByResource[id.address];
    const selectedGrantee = availableShareTargets.some((tItem) => tItem.address === storedSelection)
      ? (storedSelection ?? firstAvailableTarget)
      : firstAvailableTarget;

    return (
      <div key={id.address} className="dir-card">
        <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
          <Avatar address={id.address} size="lg" />
          <div style={{ minWidth: 0, flex: 1 }}>
            <div className="gl-sub-addr">
              <IdentityBadge address={id.address} alwaysFull disablePopover />
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: '5px', flexWrap: 'wrap', marginTop: '3px' }}>
              <span className={`gl-badge ${id.kind === 'agent' ? 'purple' : ''}`}>
                {id.kind === 'agent' ? tc('kindAgent') : tc('kindHuman')}
              </span>
              <span
                className={`gl-badge ${identityStatusBadgeClass(id.status)}`}
                style={{ padding: '0 6px', fontSize: '11px' }}
              >
                {translateIdentityStatus(id.status, tc)}
              </span>
            </div>
          </div>
        </div>

        <div style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
          {id.kind === 'agent' ? (
            <>
              <div>
                {t('cardHarnessLabel')}{' '}
                <code className="mono">{id.harness ?? t('unknownValue')}</code> &middot;{' '}
                {t('cardModelLabel')}{' '}
                <code className="mono">{id.model ?? t('unknownValue')}</code>
              </div>
              <div style={{ marginTop: '2px' }}>{id.role}</div>
            </>
          ) : (
            <div>
              <strong>{id.displayName}</strong> &mdash; {id.role}
            </div>
          )}
        </div>

        {id.kind === 'agent' && (
          <div
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: '5px',
              paddingTop: '6px',
              borderTop: '1px solid var(--border-subtle)',
            }}
          >
            <div style={{ fontSize: '11px', fontWeight: 600, color: 'var(--text-muted)' }}>
              {t('shareOnMySiteLabel')}
            </div>
            {sameSiteTargets.length > 0 ? (
              <div style={{ display: 'flex', alignItems: 'center', gap: '4px' }}>
                <select
                  value={selectedGrantee}
                  onChange={(e) =>
                    setShareTargetByResource((prev) => ({
                      ...prev,
                      [id.address]: e.target.value,
                    }))
                  }
                  aria-label={t('shareTargetAriaLabel', { addr: formatVisibleAddress(id.address) })}
                  disabled={availableShareTargets.length === 0}
                  style={{
                    flex: 1,
                    minWidth: 0,
                    fontSize: '11.5px',
                    padding: '2px 6px',
                  }}
                >
                  {availableShareTargets.length > 0 ? (
                    availableShareTargets.map((target) => (
                      <option key={target.address} value={target.address}>
                        {target.displayName} (@{parseIdentityAddress(target.address).shortAtSite})
                      </option>
                    ))
                  ) : (
                    <option value="">{t('allSameSiteShared')}</option>
                  )}
                </select>
                <button
                  type="button"
                  className="gl-gate-mini-btn"
                  disabled={!selectedGrantee || availableShareTargets.length === 0}
                  onClick={() => {
                    if (selectedGrantee) {
                      grantResourceShare(id.address, selectedGrantee);
                    }
                  }}
                >
                  {t('shareButton')}
                </button>
              </div>
            ) : (
              <div style={{ fontSize: '11px', color: 'var(--text-muted)' }}>
                {t('noSameSiteTargets')}
              </div>
            )}
            {cardShares.length > 0 ? (
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px' }}>
                {cardShares.map((share) => (
                  <span
                    key={share.id}
                    className="gl-badge"
                    style={{ padding: '1px 6px', fontSize: '11px', gap: '4px' }}
                  >
                    <IdentityBadge address={share.granteeAddress} disablePopover />
                    <span className="mono" style={{ fontSize: '10px', color: 'var(--text-muted)' }}>
                      {share.policy}
                    </span>
                    <button
                      type="button"
                      aria-label={t('revokeShareAriaLabel', { addr: formatVisibleAddress(share.granteeAddress) })}
                      title={t('revokeShareTitle')}
                      onClick={() => revokeResourceShare(share.id)}
                      style={{
                        border: 'none',
                        background: 'transparent',
                        padding: '0 2px',
                        fontSize: '12px',
                        lineHeight: 1,
                        color: 'var(--text-muted)',
                      }}
                    >
                      &times;
                    </button>
                  </span>
                ))}
              </div>
            ) : null}
          </div>
        )}

        {(id.kind === 'agent' || (canTalkInThread && activeThread)) && (
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: '6px',
              flexWrap: 'wrap',
              marginTop: 'auto',
            }}
          >
            {id.kind === 'agent' ? (
              <div style={{ display: 'inline-flex', gap: '4px', flexWrap: 'wrap' }}>
                <button
                  type="button"
                  className={`gl-gate-mini-btn${
                    mailGatePolicy.pausedSenders[id.address]?.paused ? ' active-warn' : ''
                  }`}
                  onClick={() =>
                    setSenderPaused(
                      id.address,
                      !mailGatePolicy.pausedSenders[id.address]?.paused,
                    )
                  }
                >
                  {mailGatePolicy.pausedSenders[id.address]?.paused
                    ? t('outboundPausedBtn')
                    : t('pauseOutboundBtn')}
                </button>
                <button
                  type="button"
                  className={`gl-gate-mini-btn${
                    mailGatePolicy.inboundHoldTargets[id.address] ? ' active-warn' : ''
                  }`}
                  onClick={() =>
                    setTargetInboundHold(
                      id.address,
                      !mailGatePolicy.inboundHoldTargets[id.address],
                    )
                  }
                >
                  {mailGatePolicy.inboundHoldTargets[id.address]
                    ? t('inboundHeldBtn')
                    : t('holdInboundBtn')}
                </button>
              </div>
            ) : (
              <span />
            )}

            {canTalkInThread &&
            activeThread &&
            !(id.kind === 'agent' && (id.archived || id.status === 'archived')) ? (
              <button
                type="button"
                className="btn-sm btn-confirm"
                onClick={() => handleMention(id.address)}
              >
                {isViewingThread
                  ? t('insertMentionButton')
                  : t('insertMentionInThreadButton', { iid: activeThread.iid })}
              </button>
            ) : null}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="overlay center" onClick={handleBackdropClick}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={t('directoryAriaLabel')}>
        <div className="modal-head">
          <strong>{t('directoryTitle')}</strong>
          <button type="button" className="btn-sm" onClick={() => setDirectoryOpen(false)}>
            {tc('close')}
          </button>
        </div>

        <div className="modal-body">
          <div style={{ display: 'flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap' }}>
            <div className="gl-left-search-wrap" style={{ flex: 1, minWidth: '200px' }}>
              <input
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t('searchPlaceholder')}
                style={{ paddingLeft: '10px' }}
                aria-label={t('searchAriaLabel')}
              />
              {query ? (
                <button
                  type="button"
                  className="gl-left-search-clear"
                  aria-label={t('clearSearchAriaLabel')}
                  onClick={() => setQuery('')}
                >
                  &times;
                </button>
              ) : null}
            </div>
            {isViewingThread && canTalkInThread ? (
              <button type="button" className="btn-sm" onClick={handleOpenComposer}>
                {t('openComposer')}
              </button>
            ) : null}
          </div>

          <WorkerAccountsSection query={query} onOpenLogin={setLoginModalReq} />

          <TeamsSection query={query} />

          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: '6px', fontSize: '12px', fontWeight: 600, marginBottom: '8px' }}>
              <span>{t('sitesHeading')}</span>
              <span className="gl-badge">{filteredSites.length}</span>
            </div>
            {filteredSites.length > 0 ? (
              <div className="dir-grid">
                {filteredSites.map((s) => (
                  <div key={s.id} className="dir-card">
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: '8px' }}>
                      <strong className="mono">{s.id}</strong>
                      <span className={`gl-badge ${siteStatusBadgeClass(s.status)}`}>
                        {translateSiteStatus(s.status, tc)}
                      </span>
                    </div>
                    <div style={{ fontSize: '12.5px', fontWeight: 600 }}>{s.label}</div>
                    <div style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
                      {t('subnetLabel')}: {s.subnet} &middot; {s.transport}
                    </div>
                    <div className="mono" style={{ fontSize: '11px', color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
                      {t('trustDomainLabel')}: {s.trustDomain}
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>{t('noMatchingSites')}</div>
            )}
          </div>

          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: '6px', fontSize: '12px', fontWeight: 600, marginBottom: '8px' }}>
              <span>{t('humansHeading')}</span>
              <span className="gl-badge">{humans.length}</span>
            </div>
            {humans.length > 0 ? (
              <div className="dir-grid">{humans.map(renderIdentityCard)}</div>
            ) : (
              <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>{t('noMatchingHumans')}</div>
            )}
          </div>

          <div>
            <div style={{ display: 'flex', alignItems: 'center', gap: '6px', fontSize: '12px', fontWeight: 600, marginBottom: '8px' }}>
              <span>{t('agentsHeading')}</span>
              <span className="gl-badge purple">{agents.length}</span>
            </div>
            {agents.length > 0 ? (
              <div className="dir-grid">{agents.map(renderIdentityCard)}</div>
            ) : (
              <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>{t('noMatchingAgents')}</div>
            )}
          </div>

          {peeringEnabled ? (
            <div>
              <div style={{ display: 'flex', alignItems: 'center', gap: '6px', fontSize: '12px', fontWeight: 600, marginBottom: '8px' }}>
                <span>{t('peerPairingHeading')}</span>
                <span className="gl-badge">{peerRequests.length}</span>
              </div>

              <form
                onSubmit={handlePairSubmit}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: '6px',
                  flexWrap: 'wrap',
                  marginBottom: '10px',
                }}
              >
                <input
                  type="text"
                  value={pairEndpoint}
                  onChange={(e) => setPairEndpoint(e.target.value)}
                  placeholder={t('pairEndpointPlaceholder')}
                  aria-label={t('pairEndpointAriaLabel')}
                  style={{ flex: 2, minWidth: '200px', padding: '4px 8px', fontSize: '12px' }}
                />
                <input
                  type="text"
                  value={pairSiteId}
                  onChange={(e) => setPairSiteId(e.target.value)}
                  placeholder={t('pairSiteIdPlaceholder')}
                  aria-label={t('pairSiteIdAriaLabel')}
                  style={{ flex: 1, minWidth: '120px', padding: '4px 8px', fontSize: '12px' }}
                />
                <button
                  type="submit"
                  className="btn-sm btn-confirm"
                  disabled={!pairEndpoint.trim()}
                >
                  {t('pairSubmitButton')}
                </button>
              </form>

              {peerRequests.length > 0 ? (
                <div className="dir-grid">
                  {peerRequests.map((req) => (
                    <div key={req.id} className="dir-card">
                      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: '6px', flexWrap: 'wrap' }}>
                        <strong className="mono">{req.peerSiteId}</strong>
                        <div style={{ display: 'inline-flex', gap: '4px', flexWrap: 'wrap' }}>
                          <span className="gl-badge">
                            {req.direction === 'inbound'
                              ? t('pairDirectionInbound')
                              : t('pairDirectionOutbound')}
                          </span>
                          <span className={`gl-badge ${peerStatusBadgeClass(req.status)}`}>
                            {req.status === 'approved'
                              ? t('pairStatusApproved')
                              : req.status === 'rejected'
                                ? t('pairStatusRejected')
                                : t('pairStatusPending')}
                          </span>
                        </div>
                      </div>
                      {req.peerDescription ? (
                        <div style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
                          {req.peerDescription}
                        </div>
                      ) : null}
                      <div className="mono" style={{ fontSize: '11.5px', color: 'var(--text-secondary)', overflowWrap: 'anywhere' }}>
                        {req.peerEndpoint}
                      </div>
                      {req.peerSpiffeId ? (
                        <div className="mono" style={{ fontSize: '11px', color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
                          {req.peerSpiffeId}
                        </div>
                      ) : null}
                      {req.peerPublicKeyB64 ? (
                        <div className="mono" style={{ fontSize: '10.5px', color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
                          {`pk:${req.peerPublicKeyB64.slice(0, 16)}...`}
                        </div>
                      ) : null}
                      {req.status === 'pending' ? (
                        isSiteAdmin ? (
                          <div style={{ display: 'inline-flex', gap: '6px', marginTop: 'auto' }}>
                            <button
                              type="button"
                              className="gl-gate-mini-btn"
                              onClick={() => decidePeerRequest(req.id, 'approve')}
                            >
                              {t('pairApproveBtn')}
                            </button>
                            <button
                              type="button"
                              className="gl-gate-mini-btn active-warn"
                              onClick={() => decidePeerRequest(req.id, 'reject')}
                            >
                              {t('pairRejectBtn')}
                            </button>
                          </div>
                        ) : (
                          <div style={{ fontSize: '11px', color: 'var(--text-muted)', marginTop: 'auto' }}>
                            {t('pairAdminOnlyHint')}
                          </div>
                        )
                      ) : req.decidedBy ? (
                        <div style={{ fontSize: '11px', color: 'var(--text-muted)', marginTop: 'auto' }}>
                          {t('pairDecidedBy', { actor: formatVisibleAddress(req.decidedBy) })}
                          {req.decidedAt ? ` · ${formatLocalDateTime(req.decidedAt)}` : ''}
                        </div>
                      ) : null}
                    </div>
                  ))}
                </div>
              ) : (
                <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>{t('noPeerRequests')}</div>
              )}
            </div>
          ) : null}
        </div>
      </div>

      {loginModalReq ? (
        <WebCliLoginModal
          workerAddress={loginModalReq.workerAddress}
          harness={loginModalReq.harness}
          initialLabel={loginModalReq.label}
          reloginSlotId={loginModalReq.reloginSlotId}
          onClose={() => setLoginModalReq(null)}
        />
      ) : null}
    </div>
  );
}
