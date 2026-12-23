import { useCallback, useEffect, useMemo, useState, type JSX } from 'react';
import {
  Button,
  Column,
  ComposedModal,
  Grid,
  IconButton,
  InlineNotification,
  Layer,
  ModalBody,
  ModalFooter,
  ModalHeader,
  Select,
  SelectItem,
  Tag,
  Theme,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  ArrowLeft,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Compass,
  Launch,
  Play,
  Renew,
  ViewOff,
} from '@carbon/icons-react';
import { buildStudioUrl, parseStudioLocation } from '../lib/studioRouter';
import {
  DEMO_CATALOG,
  type DemoLocale,
  type DemoScenarioCopy,
} from './demoMessages';
import { PROMO_CATALOG } from './promoMessages';
import type { DemoEmbedCommand } from './PromoLandingPage';
import type { DemoInspectorSnapshot, DemoVirtualServer } from './virtualServer';
import './demo.scss';

const TOUR_SEEN_KEY = 'chobits.studio.demo.tour_seen.v1';
const ONBOARDING_VALUE = '__onboarding__';

export interface DemoOverlayProps {
  server: DemoVirtualServer;
  initialScenarioId?: DemoScenarioCopy['id'] | null;
  onBackToPromo?: () => void;
}

function readDocumentTheme(): 'white' | 'g100' {
  if (typeof document === 'undefined') return 'white';
  return document.documentElement.dataset.theme === 'dark' ? 'g100' : 'white';
}

function readDocumentLocale(): DemoLocale {
  if (typeof document === 'undefined') return 'zh-CN';
  return document.documentElement.lang === 'en' ? 'en' : 'zh-CN';
}

function shouldHideOverlayInitially(): boolean {
  if (typeof window === 'undefined') return false;
  const params = new URLSearchParams(window.location.search);
  return params.get('demo_ui') === '0' || params.get('embed') === '1';
}

function shouldOpenTourInitially(): boolean {
  if (typeof window === 'undefined') return false;
  const params = new URLSearchParams(window.location.search);
  if (
    params.get('demo_ui') === '0' ||
    params.get('demo_tour') === '0' ||
    params.get('embed') === '1'
  ) {
    return false;
  }
  if (params.get('demo_tour') === '1') {
    return true;
  }
  try {
    return sessionStorage.getItem(TOUR_SEEN_KEY) !== '1';
  } catch {
    return false;
  }
}

function markTourSeen(): void {
  if (typeof sessionStorage === 'undefined') return;
  try {
    sessionStorage.setItem(TOUR_SEEN_KEY, '1');
  } catch {
    // Ignore storage errors
  }
}

function navigateStudioUrl(targetUrl: string): void {
  if (typeof window === 'undefined') return;
  window.history.pushState(null, '', targetUrl);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

function openDirectoryTearsheetIfClosed(): void {
  if (typeof document === 'undefined') return;
  window.requestAnimationFrame(() => {
    const firstGlobalBtn = document.querySelector<HTMLButtonElement>(
      '.cds--header__global button.cds--header__action',
    );
    if (firstGlobalBtn && !firstGlobalBtn.classList.contains('cds--btn--selected')) {
      firstGlobalBtn.click();
    }
  });
}

function isDemoEmbedCommand(data: unknown): data is DemoEmbedCommand {
  if (!data || typeof data !== 'object') return false;
  const t = (data as { type?: unknown }).type;
  return typeof t === 'string' && t.startsWith('chobits-demo:');
}

export function DemoOverlay({
  server,
  initialScenarioId,
  onBackToPromo,
}: DemoOverlayProps): JSX.Element | null {
  const [snap, setSnap] = useState<DemoInspectorSnapshot>(() => server.getInspectorSnapshot());
  const [hostTheme, setHostTheme] = useState<'white' | 'g100'>(readDocumentTheme);
  const [locale, setLocale] = useState<DemoLocale>(readDocumentLocale);
  const [hidden, setHidden] = useState<boolean>(shouldHideOverlayInitially);
  const [expanded, setExpanded] = useState<boolean>(true);
  const [tourOpen, setTourOpen] = useState<boolean>(shouldOpenTourInitially);
  const [activeScenarioIdx, setActiveScenarioIdx] = useState<number>(0);

  useEffect(() => server.subscribeState(setSnap), [server]);

  useEffect(() => {
    if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') {
      return undefined;
    }
    const observer = new MutationObserver(() => {
      setHostTheme(readDocumentTheme());
      setLocale(readDocumentLocale());
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme', 'lang'],
    });
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.altKey && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        setHidden((prev) => !prev);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const copy = DEMO_CATALOG[locale];
  const promoCopy = PROMO_CATALOG[locale];
  const scenarios = copy.scenarios;
  const activeScenario = scenarios[activeScenarioIdx] ?? scenarios[0]!;

  const closeTour = useCallback(() => {
    markTourSeen();
    setTourOpen(false);
  }, []);

  const activateScenario = useCallback(
    (scenarioId: DemoScenarioCopy['id']) => {
      const idx = scenarios.findIndex((s) => s.id === scenarioId);
      if (idx >= 0) {
        setActiveScenarioIdx(idx);
      }
      markTourSeen();
      setTourOpen(false);

      if (snap.authMode.kind !== 'ok') {
        server.setPersona('alice@laptop');
        if (typeof window !== 'undefined') {
          window.location.reload();
          return;
        }
      }

      switch (scenarioId) {
        case 'mail-gate': {
          server.setPersona('alice@laptop');
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'thread',
              threadId: 'th-42',
              projectId: null,
              wikiSlug: null,
              rightPanelOpen: true,
              rightPanelMode: 'info',
              fileBrowserOpen: false,
              scrollPostSeq: 6,
            }),
          );
          break;
        }
        case 'fanout': {
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'thread',
              threadId: 'th-58',
              projectId: null,
              wikiSlug: null,
              rightPanelOpen: true,
              rightPanelMode: 'info',
              fileBrowserOpen: false,
              scrollPostSeq: 2,
            }),
          );
          break;
        }
        case 'live-runs': {
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'thread',
              threadId: 'th-42',
              projectId: null,
              wikiSlug: null,
              rightPanelOpen: true,
              rightPanelMode: 'runs',
              fileBrowserOpen: false,
            }),
          );
          break;
        }
        case 'monaco-diff': {
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'thread',
              threadId: 'th-42',
              projectId: null,
              wikiSlug: null,
              rightPanelOpen: true,
              rightPanelMode: 'editor',
              fileBrowserOpen: true,
              activeEditorFile: 'rtl/cache_ctrl.sv',
            }),
          );
          break;
        }
        case 'account-pool': {
          server.setPersona('alice@laptop');
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'settings',
              settingsSection: 'resources',
              threadId: null,
              projectId: null,
              wikiSlug: null,
              rightPanelOpen: false,
              rightPanelMode: 'info',
              fileBrowserOpen: false,
            }),
          );
          openDirectoryTearsheetIfClosed();
          break;
        }
        case 'wiki-governance': {
          navigateStudioUrl(
            buildStudioUrl({
              centerView: 'project-wiki',
              threadId: null,
              projectId: 'proj-axi',
              wikiSlug: null,
              rightPanelOpen: true,
              rightPanelMode: 'info',
              fileBrowserOpen: false,
            }),
          );
          break;
        }
      }
    },
    [scenarios, server, snap.authMode.kind],
  );

  useEffect(() => {
    if (initialScenarioId) {
      activateScenario(initialScenarioId);
    }
    // Run once on initial mount when launched from PromoLandingPage
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handlePersonaChange = useCallback(
    (value: string) => {
      if (value === ONBOARDING_VALUE) {
        server.enterOnboardingMode();
        if (typeof window !== 'undefined') {
          window.location.reload();
        }
        return;
      }
      const wasUnmapped = snap.authMode.kind !== 'ok';
      server.setPersona(value);
      if (wasUnmapped && typeof window !== 'undefined') {
        window.location.reload();
      }
    },
    [server, snap.authMode.kind],
  );

  const handleSimulateLiveActivity = useCallback(() => {
    const currentRoute =
      typeof window !== 'undefined' ? parseStudioLocation(window.location) : null;
    const preferredThreadId =
      currentRoute?.centerView === 'thread' && currentRoute.threadRef
        ? currentRoute.threadRef
        : 'th-42';
    const targetThreadId = server.triggerLiveActivity(preferredThreadId);
    navigateStudioUrl(
      buildStudioUrl({
        centerView: 'thread',
        threadId: targetThreadId,
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'runs',
        fileBrowserOpen: false,
      }),
    );
  }, [server]);

  const handleReset = useCallback(() => {
    const wasUnmapped = snap.authMode.kind !== 'ok';
    server.resetWorld();
    if (wasUnmapped && typeof window !== 'undefined') {
      window.location.reload();
      return;
    }
    navigateStudioUrl(
      buildStudioUrl({
        centerView: 'dashboard',
        threadId: null,
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      }),
    );
  }, [server, snap.authMode.kind]);

  // Listen to same-origin commands from PromoLandingPage embedded playground
  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onMessage = (event: MessageEvent<unknown>) => {
      if (event.origin !== window.location.origin) return;
      if (!isDemoEmbedCommand(event.data)) return;
      const cmd = event.data;
      switch (cmd.type) {
        case 'chobits-demo:scenario':
          activateScenario(cmd.scenarioId);
          break;
        case 'chobits-demo:persona':
          handlePersonaChange(cmd.persona);
          break;
        case 'chobits-demo:simulate':
          handleSimulateLiveActivity();
          break;
        case 'chobits-demo:reset':
          handleReset();
          break;
        case 'chobits-demo:theme':
          void server
            .handleRequest('PATCH', '/fed/v1/me/preferences', { theme: cmd.theme })
            .then(() => server.setPersona(server.getInspectorSnapshot().viewer));
          break;
        case 'chobits-demo:locale':
          if (typeof document !== 'undefined') {
            document.documentElement.lang = cmd.locale;
          }
          setLocale(cmd.locale);
          break;
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [
    activateScenario,
    handlePersonaChange,
    handleReset,
    handleSimulateLiveActivity,
    server,
  ]);

  const selectedPersonaValue = useMemo(
    () => (snap.authMode.kind === 'unmapped' ? ONBOARDING_VALUE : snap.viewer),
    [snap.authMode.kind, snap.viewer],
  );

  if (hidden) {
    return null;
  }

  return (
    <>
      <Theme theme="g100">
        <aside
          className={`cb-demo-dock${expanded ? '' : ' cb-demo-dock--collapsed'}`}
          aria-label={copy.demoBadge}
        >
          <div className="cb-demo-bar">
            <div className="cb-demo-bar-left">
              <Tag size="sm" type="purple">
                {copy.demoBadge}
              </Tag>
              <span className="cb-demo-viewer-chip" title={selectedPersonaValue}>
                {snap.authMode.kind === 'unmapped' ? 'onboarding' : `@${snap.viewer}`}
              </span>
            </div>

            <div className="cb-demo-bar-actions">
              {onBackToPromo && (
                <Button
                  kind="ghost"
                  size="sm"
                  renderIcon={ArrowLeft}
                  onClick={onBackToPromo}
                >
                  {promoCopy.pillBackToPromoBtn}
                </Button>
              )}
              <Button
                kind="ghost"
                size="sm"
                renderIcon={Compass}
                onClick={() => setTourOpen(true)}
              >
                {copy.pillGuideBtn}
              </Button>
              <IconButton
                kind="ghost"
                size="sm"
                label={expanded ? copy.pillCollapseAria : copy.pillExpandAria}
                onClick={() => setExpanded((prev) => !prev)}
              >
                {expanded ? <ChevronDown size={16} /> : <ChevronUp size={16} />}
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                label={copy.pillHideAria}
                onClick={() => setHidden(true)}
              >
                <ViewOff size={16} />
              </IconButton>
            </div>
          </div>

          {expanded && (
            <div className="cb-demo-panel">
              <div className="cb-demo-status-row">
                <div className="cb-demo-indicators">
                  <IconIndicator
                    kind={snap.activeRunCount > 0 ? 'in-progress' : 'succeeded'}
                    label={`${snap.activeRunCount} ${copy.pillActiveRuns}`}
                  />
                  <IconIndicator
                    kind={snap.pendingHoldCount > 0 ? 'caution-minor' : 'succeeded'}
                    label={`${snap.pendingHoldCount} ${copy.pillPendingHolds}`}
                  />
                </div>
                <Button
                  kind="ghost"
                  size="sm"
                  onClick={() => setLocale((prev) => (prev === 'zh-CN' ? 'en' : 'zh-CN'))}
                >
                  {copy.pillLangToggle}
                </Button>
              </div>

              <div className="cb-demo-step-card">
                <div className="cb-demo-step-header">
                  <p className="cb-demo-step-title">{activeScenario.title}</p>
                  <div className="cb-demo-step-nav">
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={copy.pillPrevStepAria}
                      onClick={() => {
                        const prevIdx =
                          (activeScenarioIdx - 1 + scenarios.length) % scenarios.length;
                        activateScenario(scenarios[prevIdx]!.id);
                      }}
                    >
                      <ChevronLeft size={16} />
                    </IconButton>
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={copy.pillNextStepAria}
                      onClick={() => {
                        const nextIdx = (activeScenarioIdx + 1) % scenarios.length;
                        activateScenario(scenarios[nextIdx]!.id);
                      }}
                    >
                      <ChevronRight size={16} />
                    </IconButton>
                  </div>
                </div>
                <p className="cb-demo-step-hint">
                  <strong>{copy.scenarioTryLabel}</strong> {activeScenario.tryHint}
                </p>
              </div>

              <Layer>
                <div className="cb-demo-controls-stack">
                  <Select
                    id="cb-demo-scenario-select"
                    size="sm"
                    labelText={copy.pillScenarioLabel}
                    value={activeScenario.id}
                    onChange={(e) =>
                      activateScenario(e.target.value as DemoScenarioCopy['id'])
                    }
                  >
                    {scenarios.map((s) => (
                      <SelectItem key={s.id} value={s.id} text={s.title} />
                    ))}
                  </Select>

                  <Select
                    id="cb-demo-persona-select"
                    size="sm"
                    labelText={copy.pillPersonaLabel}
                    value={selectedPersonaValue}
                    onChange={(e) => handlePersonaChange(e.target.value)}
                  >
                    {snap.identities.map((id) => (
                      <SelectItem
                        key={id.address}
                        value={id.address}
                        text={`${id.displayName} (@${id.address}) · ${id.role}`}
                      />
                    ))}
                    <SelectItem
                      value={ONBOARDING_VALUE}
                      text={copy.pillOnboardingOption}
                    />
                  </Select>
                </div>
              </Layer>

              <div className="cb-demo-btn-row">
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={Play}
                  onClick={handleSimulateLiveActivity}
                >
                  {copy.pillSimulateBtn}
                </Button>
                <Button
                  kind="secondary"
                  size="sm"
                  renderIcon={Renew}
                  onClick={handleReset}
                >
                  {copy.pillResetBtn}
                </Button>
              </div>

              <p className="cb-demo-shortcut-note">{copy.pillShortcutHint}</p>
            </div>
          )}
        </aside>
      </Theme>

      <Theme theme={hostTheme}>
        <ComposedModal
          open={tourOpen}
          size="lg"
          onClose={closeTour}
        >
          <ModalHeader
            label={copy.modalLabel}
            title={copy.modalTitle}
            closeModal={closeTour}
          />
          <ModalBody>
            <div className="cb-demo-tour-body">
              <div className="cb-demo-tour-lead">
                <p className="cb-demo-tour-subtitle">{copy.modalSubtitle}</p>
                <div className="cb-demo-tour-tags">
                  <Tag type="purple">{copy.modalTagZeroSetup}</Tag>
                  <Tag type="blue">{copy.modalTagTopology}</Tag>
                  <Tag type="teal">{copy.modalTagHarnesses}</Tag>
                  <Button
                    kind="ghost"
                    size="sm"
                    onClick={() => setLocale((prev) => (prev === 'zh-CN' ? 'en' : 'zh-CN'))}
                  >
                    {copy.pillLangToggle}
                  </Button>
                </div>
              </div>

              <div className="cb-demo-section-block">
                <h3 className="cb-demo-section-heading">{copy.pillarsHeading}</h3>
                <Grid narrow>
                  <Column sm={4} md={8} lg={5} className="cb-demo-grid-col">
                    <Layer withBackground>
                      <Tile className="cb-demo-pillar-tile">
                        <h4 className="cb-demo-pillar-title">{copy.pillar1Title}</h4>
                        <p className="cb-demo-pillar-text">{copy.pillar1Body}</p>
                      </Tile>
                    </Layer>
                  </Column>
                  <Column sm={4} md={8} lg={5} className="cb-demo-grid-col">
                    <Layer withBackground>
                      <Tile className="cb-demo-pillar-tile">
                        <h4 className="cb-demo-pillar-title">{copy.pillar2Title}</h4>
                        <p className="cb-demo-pillar-text">{copy.pillar2Body}</p>
                      </Tile>
                    </Layer>
                  </Column>
                  <Column sm={4} md={8} lg={6} className="cb-demo-grid-col">
                    <Layer withBackground>
                      <Tile className="cb-demo-pillar-tile">
                        <h4 className="cb-demo-pillar-title">{copy.pillar3Title}</h4>
                        <p className="cb-demo-pillar-text">{copy.pillar3Body}</p>
                      </Tile>
                    </Layer>
                  </Column>
                </Grid>
              </div>

              <div className="cb-demo-section-block">
                <h3 className="cb-demo-section-heading">{copy.scenariosHeading}</h3>
                <p className="cb-demo-section-sub">{copy.scenariosSubheading}</p>
                <Grid narrow>
                  {scenarios.map((scenario) => (
                    <Column
                      key={scenario.id}
                      sm={4}
                      md={4}
                      lg={8}
                      className="cb-demo-grid-col"
                    >
                      <Layer withBackground>
                        <Tile className="cb-demo-scenario-tile">
                          <div className="cb-demo-scenario-top">
                            <div className="cb-demo-scenario-head">
                              <h4 className="cb-demo-scenario-title">{scenario.title}</h4>
                              <Tag size="sm" type={scenario.badgeType}>
                                {scenario.badge}
                              </Tag>
                            </div>
                            <p className="cb-demo-scenario-desc">{scenario.summary}</p>
                            <p className="cb-demo-scenario-try">
                              <strong>{copy.scenarioTryLabel}</strong> {scenario.tryHint}
                            </p>
                          </div>
                          <div className="cb-demo-scenario-footer">
                            <Button
                              kind="tertiary"
                              size="sm"
                              renderIcon={Launch}
                              onClick={() => activateScenario(scenario.id)}
                            >
                              {copy.scenarioLaunchBtn}
                            </Button>
                          </div>
                        </Tile>
                      </Layer>
                    </Column>
                  ))}
                </Grid>
              </div>

              <InlineNotification
                kind="info"
                lowContrast
                hideCloseButton
                title={copy.designerNoteTitle}
                subtitle={copy.designerNoteBody}
              />
            </div>
          </ModalBody>
          <ModalFooter>
            <Button kind="secondary" onClick={closeTour}>
              {copy.modalCloseBtn}
            </Button>
            <Button
              kind="primary"
              data-modal-primary-focus
              renderIcon={Play}
              onClick={() => activateScenario(scenarios[0]!.id)}
            >
              {copy.modalStartTourBtn}
            </Button>
          </ModalFooter>
        </ComposedModal>
      </Theme>
    </>
  );
}
