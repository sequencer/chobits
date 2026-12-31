import { lazy, memo, Suspense, useMemo, useState, type JSX, type ReactNode } from 'react';
import {
  Button, InlineNotification, Search,
  Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTabs, FastTag as Tag } from './FastCarbon';
import { Tearsheet } from '@carbon/ibm-products';
import '../lib/carbonSetup';
import { Chat } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { translateIdentityStatus, translateSiteStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { Identity, SiteInfo } from '../types/models';
import { ScopedErrorBoundary } from './AppErrorBoundary';
import { Avatar } from './Avatar';
import { IdentityBadge } from './IdentityBadge';
import { WorkerUsage } from './WorkerUsage';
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


const SITE_KIND: Record<SiteInfo['status'], 'succeeded' | 'caution-minor' | 'failed' | 'unknown'> = {
  online: 'succeeded', degraded: 'caution-minor', offline: 'failed', unknown: 'unknown',
};
const IDENTITY_KIND: Record<Identity['status'], 'succeeded' | 'caution-minor' | 'failed' | 'informative' | 'not-started'> = {
  online: 'succeeded', idle: 'caution-minor', archived: 'failed', offline: 'not-started', busy: 'informative', reserved: 'not-started',
};

function SiteSection({ title, count, tagType = 'cool-gray', emptyText, children }: {
  title: string; count: number; tagType?: 'cool-gray' | 'purple'; emptyText: string; children: ReactNode;
}): JSX.Element {
  return (
    <section className="cb-site-section">
      <div className="cb-site-section-head">
        <h3 className="cb-site-section-title">{title}</h3>
        <Tag size="sm" type={tagType}>{count}</Tag>
      </div>
      {count > 0 ? <ul className="cb-site-grid">{children}</ul> : <div className="cb-modal-helper">{emptyText}</div>}
    </section>
  );
}

const SiteConsoleModalBody = memo(function SiteConsoleModalBody(): JSX.Element {
  const actions = useStudioActions();
  const {
    backendConnected, isSiteAdmin, sites, identities, workerAccountCount, teamCount, activeThread,
    centerView, executionGatePolicy, getThreadAccess,
  } = useStudioSelector(
    (s) => ({
      backendConnected: s.backendConnected, isSiteAdmin: s.isSiteAdmin, sites: s.sites, identities: s.identities,
      workerAccountCount: s.workerAccounts.length, teamCount: s.teams.length,
      activeThread: s.threads.find((th) => th.id === s.activeThreadId) ?? null,
      centerView: s.centerView, executionGatePolicy: s.executionGatePolicy,
      getThreadAccess: s.getThreadAccess,
    }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [activeTab, setActiveTab] = useState(0);
  const [query, setQuery] = useState('');
  const [policyError, setPolicyError] = useState<string | null>(null);
  const [loginModalReq, setLoginModalReq] = useState<OpenWorkerLoginRequest | null>(null);

  const normQ = query.trim().toLowerCase();
  const filteredSites = useMemo(
    () => !normQ ? sites : sites.filter((s) => `${s.id} ${s.label} ${s.trustDomain} ${s.subnet} ${s.transport} ${s.status}`.toLowerCase().includes(normQ)),
    [sites, normQ],
  );
  const humans = useMemo(
    () =>
      identities.filter((id) => {
        if (id.kind !== 'human') return false;
        if (!normQ) return true;
        return `${id.address} ${id.name} ${id.site} ${id.displayName} ${id.role} ${id.status}`.toLowerCase().includes(normQ);
      }),
    [identities, normQ],
  );

  const canTalkInThread = activeThread?.status === 'open' && getThreadAccess(activeThread).canTalk;
  const isViewingThread = centerView === 'thread' && activeThread !== null;
  const usageThread = isViewingThread ? activeThread.id : undefined;

  const openAndFocusComposer = (mentionAddress?: string): void => {
    if (!activeThread || !canTalkInThread) return;
    if (!isViewingThread) actions.openThread(activeThread.id);
    actions.setSiteConsoleOpen(false);
    if (mentionAddress) {
      actions.insertTextIntoComposer(activeThread.id, `${formatMentionHandle(mentionAddress)} `);
    } else {
      actions.requestComposerFocus(activeThread.id);
    }
  };

  const renderHumanCard = (id: Identity): JSX.Element => (
    <li key={id.address} className="cb-site-grid-item">
      <Tile className="cb-site-card">
        <div className="cb-site-card-head">
          <div className="cb-site-card-identity">
            <Avatar address={id.address} size="lg" />
            <div className="cb-site-card-identity-meta">
              <IdentityBadge address={id.address} alwaysFull disablePopover />
              <div className="cb-site-tag-row">
                <Tag size="sm" type="cool-gray">{tc('kindHuman')}</Tag>
                <IconIndicator kind={IDENTITY_KIND[id.status] ?? 'informative'} label={translateIdentityStatus(id.status, tc)} />
              </div>
            </div>
          </div>
        </div>

        <div className="cb-site-card-subtitle">
          <div><strong>{id.displayName}</strong>{id.role && <> &mdash; {id.role}</>}</div>
        </div>

        {canTalkInThread && activeThread && (
          <div className="cb-site-card-footer">
            <span />
            <Button kind="primary" size="sm" renderIcon={Chat} onClick={() => openAndFocusComposer(id.address)}>
              {isViewingThread ? t('insertMentionButton') : t('insertMentionInThreadButton', { iid: activeThread.iid })}
            </Button>
          </div>
        )}
      </Tile>
    </li>
  );

  return (
    <>
      <Tearsheet
        open onClose={() => (loginModalReq ? false : (actions.setSiteConsoleOpen(false), true))}
        selectorsFloatingMenus={['.cb-stacked-modal', '.cb-identity-popover']}
        hasCloseIcon closeIconDescription={tc('close')} label={t('siteConsoleAriaLabel')} title={t('siteConsoleTitle')}
        description={`${sites.length} ${t('sitesHeading')} · ${workerAccountCount} ${t('workerAccountsHeading')} · ${teamCount} ${t('teamsHeading')} · ${humans.length} ${t('humansHeading')}`}
        headerActions={isViewingThread && canTalkInThread ? <Button kind="tertiary" size="sm" renderIcon={Chat} onClick={() => openAndFocusComposer()}>{t('openComposer')}</Button> : undefined}
        navigation={
          <FastTabs
            selectedIndex={activeTab}
            onChange={({ selectedIndex }) => setActiveTab(selectedIndex)}
            ariaLabel={t('siteConsoleAriaLabel')}
            tabs={[
              t('siteConsoleOverviewTab'),
              `${t('sitesHeading')} (${sites.length})`,
              `${t('workerAccountsHeading')} (${workerAccountCount})`,
              `${t('teamsHeading')} (${teamCount})`,
              `${t('humansHeading')} (${humans.length})`,
            ]}
          />
        }
      >
        <div className="cb-site-body">
          <div className="cb-site-search-bar">
            <div className="cb-site-search-field">
              <Search id="cb-site-global-search" size="md" labelText={t('searchAriaLabel')} placeholder={t('searchPlaceholder')} value={query} onChange={(e) => setQuery(e.target.value)} onClear={() => setQuery('')} />
            </div>
          </div>
          {backendConnected && (activeTab === 0 || activeTab === 2) && (
            <WorkerUsage key={usageThread} thread={usageThread} query={query} />
          )}
          {(activeTab === 0 || activeTab === 2) && <WorkerAccountsSection query={query} onOpenLogin={setLoginModalReq} />}
          {(activeTab === 0 || activeTab === 3) && <TeamsSection query={query} />}
          {(activeTab === 0 || activeTab === 1) && (
            <>
              {isSiteAdmin && (
                <div className="cb-site-gate-policy">
                  {policyError && (
                    <InlineNotification
                      kind="error"
                      lowContrast
                      title={tc('errorTitle')}
                      subtitle={policyError}
                      onCloseButtonClick={() => setPolicyError(null)}
                    />
                  )}
                  <Toggle
                    id="cb-site-gate-cross-harness"
                    size="sm"
                    labelText={t('gateCrossSiteLabel')}
                    labelA={tc('statusClosed')}
                    labelB={tc('enabled')}
                    toggled={executionGatePolicy.gateCrossHarness !== false}
                    onToggle={(checked) => {
                      setPolicyError(null);
                      void actions.updateExecutionGatePolicy({ gateCrossHarness: checked }).then((res) => {
                        if (res.error) setPolicyError(res.error);
                      });
                    }}
                  />
                  <div className="cb-modal-helper">{t('gateCrossSiteDesc')}</div>
                </div>
              )}
              <SiteSection title={t('sitesHeading')} count={filteredSites.length} emptyText={t('noMatchingSites')}>
                {filteredSites.map((s) => (
                  <li key={s.id} className="cb-site-grid-item">
                    <Tile className="cb-site-card">
                      <div className="cb-site-card-head">
                        <span className="cb-site-card-title cb-modal-mono">{s.id}</span>
                        <IconIndicator kind={SITE_KIND[s.status] ?? 'failed'} label={translateSiteStatus(s.status, tc)} />
                      </div>
                      <div className="cb-site-card-title">{s.label}</div>
                      <div className="cb-site-card-subtitle">{t('subnetLabel')}: {[s.endpoint ?? s.subnet, s.transport].filter(Boolean).join(' · ')}</div>
                      {s.trustDomain && <div className="cb-modal-mono cb-modal-helper">{t('trustDomainLabel')}: {s.trustDomain}</div>}
                    </Tile>
                  </li>
                ))}
              </SiteSection>
            </>
          )}
          {(activeTab === 0 || activeTab === 4) && (
            <SiteSection title={t('humansHeading')} count={humans.length} emptyText={t('noMatchingHumans')}>{humans.map(renderHumanCard)}</SiteSection>
          )}
        </div>
      </Tearsheet>

      {loginModalReq && (
        <ScopedErrorBoundary onDismiss={() => setLoginModalReq(null)}>
          <Suspense fallback={null}>
            <WebCliLoginModal workerAddress={loginModalReq.workerAddress} harness={loginModalReq.harness} initialLabel={loginModalReq.label} reloginSlotId={loginModalReq.reloginSlotId} onClose={() => setLoginModalReq(null)} />
          </Suspense>
        </ScopedErrorBoundary>
      )}
    </>
  );
});

export const SiteConsoleModal = memo(function SiteConsoleModal(): JSX.Element | null {
  return useStudioSelector((s) => s.siteConsoleOpen) ? <SiteConsoleModalBody /> : null;
});
