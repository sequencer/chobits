import { lazy, memo, Suspense, useMemo, useState, type JSX, type ReactNode } from 'react';
import {
  Button, DismissibleTag, InlineLoading, Layer, Search, Select, SelectItem,
  Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTabs, FastTag as Tag } from './FastCarbon';
import { Tearsheet } from '@carbon/ibm-products';
import '../lib/carbonSetup';
import { Chat, Share } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { useStudioDom } from '../api/studioDomContext';
import { getSameSiteShareTargetsHelper } from '../api/studioStore';
import { isAgentReadyToMention, parseIdentityAddress } from '../api/wakePlan';
import { formatMentionHandle, formatVisibleAddress } from '../lib/identityPrettifier';
import { translateIdentityStatus, translateSiteStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { Identity, SiteInfo } from '../types/models';
import { Avatar } from './Avatar';
import { IdentityBadge } from './IdentityBadge';
import { TeamsSection } from './TeamsSection';
const WebCliLoginModal = lazy(() =>
  import('./WebCliLoginModal').then((m) => ({ default: m.WebCliLoginModal })),
);
import { WorkerAccountsSection, type OpenWorkerLoginRequest } from './WorkerAccountsSection';
import '../styles/carbon-form-controls.scss';
import '../styles/carbon-tabs.scss';
import '../styles/carbon-tearsheet.scss';
import '../styles/carbon-tooltip.scss';
import '../features/modals/modals.scss';


const SITE_KIND: Record<SiteInfo['status'], 'succeeded' | 'caution-minor' | 'failed'> = {
  online: 'succeeded', degraded: 'caution-minor', offline: 'failed',
};
const IDENTITY_KIND: Record<Identity['status'], 'succeeded' | 'caution-minor' | 'failed' | 'informative' | 'not-started'> = {
  online: 'succeeded', idle: 'caution-minor', archived: 'failed', offline: 'not-started', busy: 'informative',
};

function DirSection({ title, count, tagType = 'cool-gray', emptyText, children }: {
  title: string; count: number; tagType?: 'cool-gray' | 'purple'; emptyText: string; children: ReactNode;
}): JSX.Element {
  return (
    <section className="cb-dir-section">
      <div className="cb-dir-section-head">
        <h3 className="cb-dir-section-title">{title}</h3>
        <Tag size="sm" type={tagType}>{count}</Tag>
      </div>
      {count > 0 ? <ul className="cb-dir-grid">{children}</ul> : <div className="cb-modal-helper">{emptyText}</div>}
    </section>
  );
}

const DirectoryModalBody = memo(function DirectoryModalBody(): JSX.Element {
  const actions = useStudioActions();
  const {
    viewer, isSiteAdmin, sites, identities, workerAccountCount, teamCount, activeThread,
    centerView, mailGatePolicy, resourceShares, getThreadAccess,
  } = useStudioSelector(
    (s) => ({
      viewer: s.viewer, isSiteAdmin: s.isSiteAdmin, sites: s.sites, identities: s.identities,
      workerAccountCount: s.workerAccounts.length, teamCount: s.teams.length,
      activeThread: s.threads.find((th) => th.id === s.activeThreadId) ?? null,
      centerView: s.centerView, mailGatePolicy: s.mailGatePolicy,
      resourceShares: s.resourceShares, getThreadAccess: s.getThreadAccess,
    }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [activeTab, setActiveTab] = useState(0);
  const [query, setQuery] = useState('');
  const [shareTargetByResource, setShareTargetByResource] = useState<Record<string, string>>({});
  const [loginModalReq, setLoginModalReq] = useState<OpenWorkerLoginRequest | null>(null);

  const normQ = query.trim().toLowerCase();
  const filteredSites = useMemo(
    () => !normQ ? sites : sites.filter((s) => `${s.id} ${s.label} ${s.trustDomain} ${s.subnet} ${s.transport} ${s.status}`.toLowerCase().includes(normQ)),
    [sites, normQ],
  );
  const { humans, agents } = useMemo(() => {
    const h: Identity[] = [];
    const a: Identity[] = [];
    for (const id of identities) {
      if (normQ && !`${id.address} ${id.name} ${id.site} ${id.kind} ${id.displayName} ${id.role} ${id.harness ?? ''} ${id.model ?? ''} ${id.status}`.toLowerCase().includes(normQ)) continue;
      (id.kind === 'human' ? h : a).push(id);
    }
    return { humans: h, agents: a };
  }, [identities, normQ]);

  const sameSiteTargets = useMemo(() => getSameSiteShareTargetsHelper(identities, viewer), [identities, viewer]);
  const { composerTextareaRef } = useStudioDom();
  const canTalkInThread = activeThread !== null && Boolean(getThreadAccess(activeThread).canTalk);
  const isViewingThread = centerView === 'thread' && activeThread !== null;

  const openAndFocusComposer = (mentionAddress?: string): void => {
    if (!activeThread || !canTalkInThread) return;
    if (mentionAddress) actions.insertTextIntoComposer(activeThread.id, `${formatMentionHandle(mentionAddress)} `);
    if (!isViewingThread) actions.openThread(activeThread.id);
    actions.setDirectoryOpen(false);
    if (typeof window !== 'undefined') {
      window.requestAnimationFrame(() => {
        const el = composerTextareaRef.current;
        el?.scrollIntoView({ behavior: 'smooth', block: 'center' });
        el?.focus();
      });
    }
  };

  const renderIdentityCard = (id: Identity): JSX.Element => {
    const isAgent = id.kind === 'agent';
    const cardShares = isAgent ? resourceShares.filter((s) => s.resourceAddress === id.address) : [];
    const availableTargets = isAgent ? sameSiteTargets.filter((x) => !cardShares.some((s) => s.granteeAddress === x.address)) : [];
    const stored = shareTargetByResource[id.address];
    const selectedGrantee = availableTargets.some((x) => x.address === stored) ? (stored ?? '') : (availableTargets[0]?.address ?? '');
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
                  <Tag size="sm" type={isAgent ? 'purple' : 'cool-gray'}>{isAgent ? tc('kindAgent') : tc('kindHuman')}</Tag>
                  <IconIndicator kind={IDENTITY_KIND[id.status] ?? 'informative'} label={translateIdentityStatus(id.status, tc)} />
                </div>
              </div>
            </div>
          </div>

          <div className="cb-dir-card-subtitle">
            {isAgent ? (
              <div className="cb-modal-stack-sm">
                {id.readinessState === 'loading' ? (
                  <InlineLoading description={id.readinessReason || t('agentInfoLoading')} />
                ) : (
                  <>
                    <div>
                      {t('cardHarnessLabel')} <code className="cb-modal-mono">{id.harness ?? t('unknownValue')}</code>
                      {' · '}{t('cardModelLabel')} <code className="cb-modal-mono">{id.model ?? t('unknownValue')}</code>
                      {id.reasoningEffort ? <> · <code className="cb-modal-mono">{id.reasoningEffort}</code></> : null}
                      {id.slotRemainingPct !== undefined ? <> · {t('workerAccountsRemainingPct', { pct: Math.max(0, Math.min(100, Math.round(id.slotRemainingPct))) })}</> : null}
                    </div>
                    {id.readinessState === 'unavailable' && (
                      <div className="cb-modal-helper">
                        <IconIndicator kind="failed" label={t('agentUnavailableLabel')} /> {id.readinessReason}
                      </div>
                    )}
                  </>
                )}
                <div>{id.role}</div>
              </div>
            ) : <div><strong>{id.displayName}</strong> &mdash; {id.role}</div>}
          </div>

          {isAgent && (
            <div className="cb-dir-divider">
              <span className="cb-wa-sublabel">{t('shareOnMySiteLabel')}</span>
              {sameSiteTargets.length > 0 ? (
                <Layer>
                  <div className="cb-dir-inline-form">
                    <div className="cb-dir-inline-field">
                      <Select
                        id={`cb-dir-share-select-${safeDomId}`} size="sm" hideLabel
                        labelText={t('shareTargetAriaLabel', { addr: formatVisibleAddress(id.address) })}
                        value={selectedGrantee} disabled={availableTargets.length === 0}
                        onChange={(e) => setShareTargetByResource((p) => ({ ...p, [id.address]: e.target.value }))}
                      >
                        {availableTargets.length > 0
                          ? availableTargets.map((target) => <SelectItem key={target.address} value={target.address} text={`${target.displayName} (@${parseIdentityAddress(target.address).shortAtSite})`} />)
                          : <SelectItem value="" text={t('allSameSiteShared')} />}
                      </Select>
                    </div>
                    <Button kind="tertiary" size="sm" renderIcon={Share} disabled={!selectedGrantee || availableTargets.length === 0} onClick={() => selectedGrantee && actions.grantResourceShare(id.address, selectedGrantee)}>
                      {t('shareButton')}
                    </Button>
                  </div>
                </Layer>
              ) : <div className="cb-modal-helper">{t('noSameSiteTargets')}</div>}

              {cardShares.length > 0 && (
                <div className="cb-dir-tag-row">
                  {cardShares.map((share) => {
                    const visible = formatVisibleAddress(share.granteeAddress);
                    return (
                      <DismissibleTag key={share.id} size="sm" type="blue" text={`@${visible} (${share.policy})`} title={t('revokeShareTitle')} dismissTooltipLabel={t('revokeShareAriaLabel', { addr: visible })} onClose={() => actions.revokeResourceShare(share.id)} />
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {(isAgent || (canTalkInThread && activeThread)) && (
            <div className="cb-dir-card-footer">
              {isAgent ? (
                <div className="cb-dir-toggle-group">
                  <Toggle id={`cb-dir-pause-out-${safeDomId}`} size="sm" labelText={t('pauseOutboundBtn')} labelA={t('pauseOutboundBtn')} labelB={t('outboundPausedBtn')} toggled={Boolean(mailGatePolicy.pausedSenders[id.address]?.paused)} onToggle={(c) => actions.setSenderPaused(id.address, c)} />
                  <Toggle id={`cb-dir-hold-in-${safeDomId}`} size="sm" labelText={t('holdInboundBtn')} labelA={t('holdInboundBtn')} labelB={t('inboundHeldBtn')} toggled={Boolean(mailGatePolicy.inboundHoldTargets[id.address])} onToggle={(c) => actions.setTargetInboundHold(id.address, c)} />
                </div>
              ) : <span />}

              {canTalkInThread && activeThread && !(isAgent && (id.archived || id.status === 'archived')) && (
                <Button kind="primary" size="sm" renderIcon={Chat} disabled={isAgent && !isAgentReadyToMention(id)} title={isAgent && !isAgentReadyToMention(id) ? id.readinessReason : undefined} onClick={() => openAndFocusComposer(id.address)}>
                  {isViewingThread ? t('insertMentionButton') : t('insertMentionInThreadButton', { iid: activeThread.iid })}
                </Button>
              )}
            </div>
          )}
        </Tile>
      </li>
    );
  };

  return (
    <>
      <Tearsheet
        open onClose={() => (loginModalReq ? false : (actions.setDirectoryOpen(false), true))}
        selectorsFloatingMenus={['.cb-stacked-modal', '.cb-identity-popover']}
        hasCloseIcon closeIconDescription={tc('close')} label={t('directoryAriaLabel')} title={t('directoryTitle')}
        description={`${sites.length} ${t('sitesHeading')} · ${workerAccountCount} ${t('workerAccountsHeading')} · ${teamCount} ${t('teamsHeading')} · ${identities.length} ${t('humansHeading')} / ${t('agentsHeading')}`}
        headerActions={isViewingThread && canTalkInThread ? <Button kind="tertiary" size="sm" renderIcon={Chat} onClick={() => openAndFocusComposer()}>{t('openComposer')}</Button> : undefined}
        navigation={
          <FastTabs
            selectedIndex={activeTab}
            onChange={({ selectedIndex }) => setActiveTab(selectedIndex)}
            ariaLabel={t('directoryAriaLabel')}
            tabs={[
              `${t('directoryAriaLabel')} (${identities.length})`,
              `${t('sitesHeading')} (${sites.length})`,
              `${t('workerAccountsHeading')} (${workerAccountCount})`,
              `${t('teamsHeading')} (${teamCount})`,
              `${t('humansHeading')} & ${t('agentsHeading')}`,
            ]}
          />
        }
      >
        <div className="cb-dir-body">
          <div className="cb-dir-search-bar">
            <div className="cb-dir-search-field">
              <Search id="cb-dir-global-search" size="md" labelText={t('searchAriaLabel')} placeholder={t('searchPlaceholder')} value={query} onChange={(e) => setQuery(e.target.value)} onClear={() => setQuery('')} />
            </div>
          </div>
          {(activeTab === 0 || activeTab === 2) && <WorkerAccountsSection query={query} onOpenLogin={setLoginModalReq} />}
          {(activeTab === 0 || activeTab === 3) && <TeamsSection query={query} />}
          {(activeTab === 0 || activeTab === 1) && (
            <>
              {isSiteAdmin && (
                <div className="cb-dir-gate-policy">
                  <Toggle
                    id="cb-dir-gate-cross-site"
                    size="sm"
                    labelText={t('gateCrossSiteLabel')}
                    labelA={tc('statusClosed')}
                    labelB={tc('enabled')}
                    toggled={mailGatePolicy.gateCrossSite !== false}
                    onToggle={(checked) => actions.setGateCrossSite(checked)}
                  />
                  <div className="cb-modal-helper">{t('gateCrossSiteDesc')}</div>
                </div>
              )}
              <DirSection title={t('sitesHeading')} count={filteredSites.length} emptyText={t('noMatchingSites')}>
                {filteredSites.map((s) => (
                  <li key={s.id} className="cb-dir-grid-item">
                    <Tile className="cb-dir-card">
                      <div className="cb-dir-card-head">
                        <span className="cb-dir-card-title cb-modal-mono">{s.id}</span>
                        <IconIndicator kind={SITE_KIND[s.status] ?? 'failed'} label={translateSiteStatus(s.status, tc)} />
                      </div>
                      <div className="cb-dir-card-title">{s.label}</div>
                      <div className="cb-dir-card-subtitle">{t('subnetLabel')}: {s.endpoint ?? s.subnet} &middot; {s.transport}</div>
                      <div className="cb-modal-mono cb-modal-helper">{t('trustDomainLabel')}: {s.trustDomain}</div>
                    </Tile>
                  </li>
                ))}
              </DirSection>
            </>
          )}
          {(activeTab === 0 || activeTab === 4) && (
            <>
              <DirSection title={t('humansHeading')} count={humans.length} emptyText={t('noMatchingHumans')}>{humans.map(renderIdentityCard)}</DirSection>
              <DirSection title={t('agentsHeading')} count={agents.length} tagType="purple" emptyText={t('noMatchingAgents')}>{agents.map(renderIdentityCard)}</DirSection>
            </>
          )}
        </div>
      </Tearsheet>

      {loginModalReq && (
        <Suspense fallback={null}>
          <WebCliLoginModal workerAddress={loginModalReq.workerAddress} harness={loginModalReq.harness} initialLabel={loginModalReq.label} reloginSlotId={loginModalReq.reloginSlotId} onClose={() => setLoginModalReq(null)} />
        </Suspense>
      )}
    </>
  );
});

export const DirectoryModal = memo(function DirectoryModal(): JSX.Element | null {
  return useStudioSelector((s) => s.directoryOpen) ? <DirectoryModalBody /> : null;
});
