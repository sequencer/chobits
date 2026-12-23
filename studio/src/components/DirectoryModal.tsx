import { useEffect, useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import {
  Button,
  DismissibleTag,
  Layer,
  Search,
  Select,
  SelectItem,
  Tab,
  TabList,
  Tabs,
  Tag,
  TextInput,
  Tile,
  Toggle,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { Tearsheet } from '@carbon/ibm-products';
import { Chat, Checkmark, Close, Link as LinkIcon, Share } from '@carbon/icons-react';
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
import '../features/modals/modals.scss';

function peerStatusIndicatorKind(
  status: PeerPairingRequest['status'],
): 'succeeded' | 'failed' | 'pending' {
  if (status === 'approved') return 'succeeded';
  if (status === 'rejected') return 'failed';
  return 'pending';
}

function siteStatusIndicatorKind(
  status: SiteInfo['status'],
): 'succeeded' | 'caution-minor' | 'failed' {
  if (status === 'online') return 'succeeded';
  if (status === 'degraded') return 'caution-minor';
  return 'failed';
}

function identityStatusIndicatorKind(
  status: Identity['status'],
): 'succeeded' | 'caution-minor' | 'failed' | 'informative' {
  if (status === 'online') return 'succeeded';
  if (status === 'idle') return 'caution-minor';
  if (status === 'archived') return 'failed';
  return 'informative';
}

function focusComposerSoon(): void {
  if (typeof window === 'undefined') return;
  window.requestAnimationFrame(() => {
    const textarea = document.querySelector<HTMLTextAreaElement>(
      '.gl-editor-body textarea, textarea[data-composer-input]',
    );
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
    workerAccounts,
    teams,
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

  const [activeTab, setActiveTab] = useState(0);
  const [query, setQuery] = useState('');
  const [shareTargetByResource, setShareTargetByResource] = useState<Record<string, string>>({});
  const [pairEndpoint, setPairEndpoint] = useState('');
  const [pairSiteId, setPairSiteId] = useState('');
  const [loginModalReq, setLoginModalReq] = useState<OpenWorkerLoginRequest | null>(null);

  useEffect(() => {
    if (!directoryOpen) {
      setActiveTab(0);
      setQuery('');
      setPairEndpoint('');
      setPairSiteId('');
      setLoginModalReq(null);
    }
  }, [directoryOpen]);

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

  const activeThread = threads.find((th) => th.id === activeThreadId) ?? null;
  const threadAccess = activeThread ? getThreadAccess(activeThread) : null;
  const canTalkInThread = activeThread !== null && Boolean(threadAccess?.canTalk);
  const isViewingThread = centerView === 'thread' && activeThread !== null;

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

    const isOutboundPaused = Boolean(mailGatePolicy.pausedSenders[id.address]?.paused);
    const isInboundHeld = Boolean(mailGatePolicy.inboundHoldTargets[id.address]);
    const safeDomId = id.address.replace(/[^a-zA-Z0-9_-]/g, '_');

    return (
      <li key={id.address} className="cb-dir-grid-item">
        <Tile className="cb-dir-card">
            <div className="cb-dir-card-head">
              <div className="cb-dir-card-identity">
                <Avatar address={id.address} size="lg" />
                <div className="cb-dir-card-identity-meta">
                  <IdentityBadge address={id.address} alwaysFull disablePopover />
                  <div className="cb-dir-tag-row">
                    <Tag size="sm" type={id.kind === 'agent' ? 'purple' : 'cool-gray'}>
                      {id.kind === 'agent' ? tc('kindAgent') : tc('kindHuman')}
                    </Tag>
                    <IconIndicator
                      kind={identityStatusIndicatorKind(id.status)}
                      label={translateIdentityStatus(id.status, tc)}
                    />
                  </div>
                </div>
              </div>
            </div>

            <div className="cb-dir-card-subtitle">
              {id.kind === 'agent' ? (
                <div className="cb-modal-stack-sm">
                  <div>
                    {t('cardHarnessLabel')}{' '}
                    <code className="cb-modal-mono">{id.harness ?? t('unknownValue')}</code>
                    {' · '}
                    {t('cardModelLabel')}{' '}
                    <code className="cb-modal-mono">{id.model ?? t('unknownValue')}</code>
                  </div>
                  <div>{id.role}</div>
                </div>
              ) : (
                <div>
                  <strong>{id.displayName}</strong> &mdash; {id.role}
                </div>
              )}
            </div>

            {id.kind === 'agent' ? (
              <div className="cb-dir-divider">
                <span className="cb-wa-sublabel">{t('shareOnMySiteLabel')}</span>
                {sameSiteTargets.length > 0 ? (
                  <Layer>
                    <div className="cb-dir-inline-form">
                      <div className="cb-dir-inline-field">
                        <Select
                          id={`cb-dir-share-select-${safeDomId}`}
                          size="sm"
                          hideLabel
                          labelText={t('shareTargetAriaLabel', {
                            addr: formatVisibleAddress(id.address),
                          })}
                          value={selectedGrantee}
                          disabled={availableShareTargets.length === 0}
                          onChange={(e) =>
                            setShareTargetByResource((prev) => ({
                              ...prev,
                              [id.address]: e.target.value,
                            }))
                          }
                        >
                          {availableShareTargets.length > 0 ? (
                            availableShareTargets.map((target) => (
                              <SelectItem
                                key={target.address}
                                value={target.address}
                                text={`${target.displayName} (@${parseIdentityAddress(target.address).shortAtSite})`}
                              />
                            ))
                          ) : (
                            <SelectItem value="" text={t('allSameSiteShared')} />
                          )}
                        </Select>
                      </div>
                      <Button
                        kind="tertiary"
                        size="sm"
                        renderIcon={Share}
                        disabled={!selectedGrantee || availableShareTargets.length === 0}
                        onClick={() => {
                          if (selectedGrantee) {
                            grantResourceShare(id.address, selectedGrantee);
                          }
                        }}
                      >
                        {t('shareButton')}
                      </Button>
                    </div>
                  </Layer>
                ) : (
                  <div className="cb-modal-helper">{t('noSameSiteTargets')}</div>
                )}

                {cardShares.length > 0 ? (
                  <div className="cb-dir-tag-row">
                    {cardShares.map((share) => {
                      const visible = formatVisibleAddress(share.granteeAddress);
                      return (
                        <DismissibleTag
                          key={share.id}
                          size="sm"
                          type="blue"
                          text={`@${visible} (${share.policy})`}
                          title={t('revokeShareTitle')}
                          dismissTooltipLabel={t('revokeShareAriaLabel', { addr: visible })}
                          onClose={() => revokeResourceShare(share.id)}
                        />
                      );
                    })}
                  </div>
                ) : null}
              </div>
            ) : null}

            {id.kind === 'agent' || (canTalkInThread && activeThread) ? (
              <div className="cb-dir-card-footer">
                {id.kind === 'agent' ? (
                  <div className="cb-dir-toggle-group">
                    <Toggle
                      id={`cb-dir-pause-out-${safeDomId}`}
                      size="sm"
                      labelText={t('pauseOutboundBtn')}
                      labelA={t('pauseOutboundBtn')}
                      labelB={t('outboundPausedBtn')}
                      toggled={isOutboundPaused}
                      onToggle={(checked) => setSenderPaused(id.address, checked)}
                    />
                    <Toggle
                      id={`cb-dir-hold-in-${safeDomId}`}
                      size="sm"
                      labelText={t('holdInboundBtn')}
                      labelA={t('holdInboundBtn')}
                      labelB={t('inboundHeldBtn')}
                      toggled={isInboundHeld}
                      onToggle={(checked) => setTargetInboundHold(id.address, checked)}
                    />
                  </div>
                ) : (
                  <span />
                )}

                {canTalkInThread &&
                activeThread &&
                !(id.kind === 'agent' && (id.archived || id.status === 'archived')) ? (
                  <Button
                    kind="primary"
                    size="sm"
                    renderIcon={Chat}
                    onClick={() => handleMention(id.address)}
                  >
                    {isViewingThread
                      ? t('insertMentionButton')
                      : t('insertMentionInThreadButton', { iid: activeThread.iid })}
                  </Button>
                ) : null}
              </div>
            ) : null}
          </Tile>
      </li>
    );
  };

  const renderSitesSection = () => (
    <section className="cb-dir-section">
      <div className="cb-dir-section-head">
        <h3 className="cb-dir-section-title">{t('sitesHeading')}</h3>
        <Tag size="sm" type="cool-gray">
          {filteredSites.length}
        </Tag>
      </div>
      {filteredSites.length > 0 ? (
        <ul className="cb-dir-grid">
          {filteredSites.map((s) => (
            <li key={s.id} className="cb-dir-grid-item">
              <Tile className="cb-dir-card">
                <div className="cb-dir-card-head">
                  <span className="cb-dir-card-title cb-modal-mono">{s.id}</span>
                  <IconIndicator
                    kind={siteStatusIndicatorKind(s.status)}
                    label={translateSiteStatus(s.status, tc)}
                  />
                </div>
                <div className="cb-dir-card-title">{s.label}</div>
                <div className="cb-dir-card-subtitle">
                  {t('subnetLabel')}: {s.subnet} &middot; {s.transport}
                </div>
                <div className="cb-modal-mono cb-modal-helper">
                  {t('trustDomainLabel')}: {s.trustDomain}
                </div>
              </Tile>
            </li>
          ))}
        </ul>
      ) : (
        <div className="cb-modal-helper">{t('noMatchingSites')}</div>
      )}
    </section>
  );

  const renderPeerPairingSection = () => {
    if (!peeringEnabled) return null;
    return (
      <section className="cb-dir-section">
        <div className="cb-dir-section-head">
          <h3 className="cb-dir-section-title">{t('peerPairingHeading')}</h3>
          <Tag size="sm" type="cool-gray">
            {peerRequests.length}
          </Tag>
        </div>

        <Layer>
          <form onSubmit={handlePairSubmit} className="cb-wa-toolbar">
            <div className="cb-dir-inline-field-wide">
              <TextInput
                id="cb-dir-pair-endpoint"
                size="sm"
                hideLabel
                labelText={t('pairEndpointAriaLabel')}
                placeholder={t('pairEndpointPlaceholder')}
                value={pairEndpoint}
                onChange={(e) => setPairEndpoint(e.target.value)}
              />
            </div>
            <div className="cb-dir-inline-field">
              <TextInput
                id="cb-dir-pair-site-id"
                size="sm"
                hideLabel
                labelText={t('pairSiteIdAriaLabel')}
                placeholder={t('pairSiteIdPlaceholder')}
                value={pairSiteId}
                onChange={(e) => setPairSiteId(e.target.value)}
              />
            </div>
            <Button
              type="submit"
              kind="primary"
              size="sm"
              renderIcon={LinkIcon}
              disabled={!pairEndpoint.trim()}
            >
              {t('pairSubmitButton')}
            </Button>
          </form>
        </Layer>

        {peerRequests.length > 0 ? (
          <ul className="cb-dir-grid">
            {peerRequests.map((req) => (
              <li key={req.id} className="cb-dir-grid-item">
                <Tile className="cb-dir-card">
                    <div className="cb-dir-card-head">
                      <span className="cb-dir-card-title cb-modal-mono">
                        {req.peerSiteId}
                      </span>
                      <div className="cb-dir-tag-row">
                        <Tag size="sm" type="cool-gray">
                          {req.direction === 'inbound'
                            ? t('pairDirectionInbound')
                            : t('pairDirectionOutbound')}
                        </Tag>
                        <IconIndicator
                          kind={peerStatusIndicatorKind(req.status)}
                          label={
                            req.status === 'approved'
                              ? t('pairStatusApproved')
                              : req.status === 'rejected'
                                ? t('pairStatusRejected')
                                : t('pairStatusPending')
                          }
                        />
                      </div>
                    </div>

                    {req.peerDescription ? (
                      <div className="cb-dir-card-subtitle">{req.peerDescription}</div>
                    ) : null}

                    <div className="cb-modal-mono cb-dir-card-subtitle">
                      {req.peerEndpoint}
                    </div>

                    {req.peerSpiffeId ? (
                      <div className="cb-modal-mono cb-modal-helper">
                        {req.peerSpiffeId}
                      </div>
                    ) : null}

                    {req.peerPublicKeyB64 ? (
                      <div className="cb-modal-mono cb-modal-helper">
                        {`pk:${req.peerPublicKeyB64.slice(0, 16)}...`}
                      </div>
                    ) : null}

                    {req.status === 'pending' ? (
                      isSiteAdmin ? (
                        <div className="cb-dir-card-footer-end">
                          <Button
                            kind="primary"
                            size="sm"
                            renderIcon={Checkmark}
                            onClick={() => decidePeerRequest(req.id, 'approve')}
                          >
                            {t('pairApproveBtn')}
                          </Button>
                          <Button
                            kind="danger--tertiary"
                            size="sm"
                            renderIcon={Close}
                            onClick={() => decidePeerRequest(req.id, 'reject')}
                          >
                            {t('pairRejectBtn')}
                          </Button>
                        </div>
                      ) : (
                        <div className="cb-modal-helper">{t('pairAdminOnlyHint')}</div>
                      )
                    ) : req.decidedBy ? (
                      <div className="cb-modal-helper">
                        {t('pairDecidedBy', { actor: formatVisibleAddress(req.decidedBy) })}
                        {req.decidedAt ? ` · ${formatLocalDateTime(req.decidedAt)}` : ''}
                      </div>
                    ) : null}
                  </Tile>
              </li>
            ))}
          </ul>
        ) : (
          <div className="cb-modal-helper">{t('noPeerRequests')}</div>
        )}
      </section>
    );
  };

  const renderCollaboratorsAndAgentsSection = () => (
    <>
      <section className="cb-dir-section">
        <div className="cb-dir-section-head">
          <h3 className="cb-dir-section-title">{t('humansHeading')}</h3>
          <Tag size="sm" type="cool-gray">
            {humans.length}
          </Tag>
        </div>
        {humans.length > 0 ? (
          <ul className="cb-dir-grid">{humans.map(renderIdentityCard)}</ul>
        ) : (
          <div className="cb-modal-helper">{t('noMatchingHumans')}</div>
        )}
      </section>

      <section className="cb-dir-section">
        <div className="cb-dir-section-head">
          <h3 className="cb-dir-section-title">{t('agentsHeading')}</h3>
          <Tag size="sm" type="purple">
            {agents.length}
          </Tag>
        </div>
        {agents.length > 0 ? (
          <ul className="cb-dir-grid">{agents.map(renderIdentityCard)}</ul>
        ) : (
          <div className="cb-modal-helper">{t('noMatchingAgents')}</div>
        )}
      </section>
    </>
  );

  const summaryDescription = `${sites.length} ${t('sitesHeading')} · ${workerAccounts.length} ${t('workerAccountsHeading')} · ${teams.length} ${t('teamsHeading')} · ${identities.length} ${t('humansHeading')} / ${t('agentsHeading')}`;

  return (
    <>
      <Tearsheet
        open={directoryOpen}
        onClose={() => {
          if (!loginModalReq) {
            setDirectoryOpen(false);
          }
        }}
        hasCloseIcon
        closeIconDescription={tc('close')}
        label={t('directoryAriaLabel')}
        title={t('directoryTitle')}
        description={summaryDescription}
        headerActions={
          isViewingThread && canTalkInThread ? (
            <Button
              kind="tertiary"
              size="sm"
              renderIcon={Chat}
              onClick={handleOpenComposer}
            >
              {t('openComposer')}
            </Button>
          ) : undefined
        }
        navigation={
          <Tabs
            selectedIndex={activeTab}
            onChange={({ selectedIndex }) => setActiveTab(selectedIndex)}
          >
            <TabList aria-label={t('directoryAriaLabel')}>
              <Tab>{`${t('directoryAriaLabel')} (${identities.length})`}</Tab>
              <Tab>{`${t('sitesHeading')} (${sites.length})`}</Tab>
              <Tab>{`${t('workerAccountsHeading')} (${workerAccounts.length})`}</Tab>
              <Tab>{`${t('teamsHeading')} (${teams.length})`}</Tab>
              <Tab>{`${t('humansHeading')} & ${t('agentsHeading')}`}</Tab>
            </TabList>
          </Tabs>
        }
      >
        <div className="cb-dir-body">
          <div className="cb-dir-search-bar">
            <div className="cb-dir-search-field">
              <Search
                id="cb-dir-global-search"
                size="md"
                labelText={t('searchAriaLabel')}
                placeholder={t('searchPlaceholder')}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                onClear={() => setQuery('')}
              />
            </div>
          </div>

          {activeTab === 0 ? (
            <>
              <WorkerAccountsSection query={query} onOpenLogin={setLoginModalReq} />
              <TeamsSection query={query} />
              {renderSitesSection()}
              {renderCollaboratorsAndAgentsSection()}
              {renderPeerPairingSection()}
            </>
          ) : null}

          {activeTab === 1 ? (
            <>
              {renderSitesSection()}
              {renderPeerPairingSection()}
            </>
          ) : null}

          {activeTab === 2 ? (
            <WorkerAccountsSection query={query} onOpenLogin={setLoginModalReq} />
          ) : null}

          {activeTab === 3 ? <TeamsSection query={query} /> : null}

          {activeTab === 4 ? renderCollaboratorsAndAgentsSection() : null}
        </div>
      </Tearsheet>

      {loginModalReq ? (
        <WebCliLoginModal
          workerAddress={loginModalReq.workerAddress}
          harness={loginModalReq.harness}
          initialLabel={loginModalReq.label}
          reloginSlotId={loginModalReq.reloginSlotId}
          onClose={() => setLoginModalReq(null)}
        />
      ) : null}
    </>
  );
}
