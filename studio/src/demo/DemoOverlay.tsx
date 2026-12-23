import { useCallback, useEffect, useState, type JSX } from 'react';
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
  Tag,
  Theme,
  Tile,
} from '@carbon/react';
import {
  ArrowLeft,
  ArrowRight,
  ChevronDown,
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

const VALID_SCENARIO_IDS = new Set<DemoScenarioCopy['id']>([
  'fanout',
  'mail-gate',
  'live-runs',
  'monaco-diff',
  'account-pool',
  'wiki-governance',
]);

function readInitialScenarioFromUrl(): DemoScenarioCopy['id'] | null {
  if (typeof window === 'undefined') return null;
  const raw = new URLSearchParams(window.location.search).get('demo_scenario');
  if (raw && VALID_SCENARIO_IDS.has(raw as DemoScenarioCopy['id'])) {
    return raw as DemoScenarioCopy['id'];
  }
  return null;
}

function setDirectoryTearsheetOpen(
  wantOpen: boolean,
  options?: { selectWorkerPoolTab?: boolean },
): void {
  if (typeof document === 'undefined') return;
  window.requestAnimationFrame(() => {
    const isVisible = Boolean(document.querySelector('.c4p--tearsheet.is-visible'));
    const firstGlobalBtn = document.querySelector<HTMLButtonElement>(
      '.cds--header__global button.cds--header__action',
    );
    const isBtnActive = Boolean(
      firstGlobalBtn?.classList.contains('cds--header__action--active') ||
        firstGlobalBtn?.classList.contains('cds--btn--selected'),
    );
    const currentlyOpen = isVisible || isBtnActive;
    if (wantOpen && !currentlyOpen) {
      firstGlobalBtn?.click();
    } else if (!wantOpen && currentlyOpen) {
      firstGlobalBtn?.click();
    }
    if (wantOpen && options?.selectWorkerPoolTab) {
      window.setTimeout(() => {
        const tabs = document.querySelectorAll<HTMLButtonElement>(
          '.c4p--tearsheet button[role="tab"]',
        );
        tabs[2]?.click();
      }, 60);
    }
  });
}

function scrollPendingHoldCardIntoView(): void {
  if (typeof document === 'undefined') return;
  let attempts = 0;
  const tryScroll = () => {
    attempts += 1;
    const holdCard = document.querySelector<HTMLElement>(
      '.gl-scroll .cb-hold-card.status-pending',
    );
    const scroller = document.querySelector<HTMLElement>('.gl-scroll');
    if (holdCard && scroller) {
      const cardRect = holdCard.getBoundingClientRect();
      const scrollerRect = scroller.getBoundingClientRect();
      const offsetWithinScroller = cardRect.top - scrollerRect.top + scroller.scrollTop;
      const targetScrollTop = Math.max(
        0,
        offsetWithinScroller - Math.max(24, (scroller.clientHeight - cardRect.height) * 0.35),
      );
      scroller.scrollTo({ top: targetScrollTop, behavior: 'auto' });
      return;
    }
    if (attempts < 12) {
      window.setTimeout(tryScroll, 80);
    }
  };
  window.setTimeout(tryScroll, 80);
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

      if (scenarioId !== 'account-pool') {
        setDirectoryTearsheetOpen(false);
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
              scrollPostSeq: 7,
            }),
          );
          scrollPendingHoldCardIntoView();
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
          setDirectoryTearsheetOpen(true, { selectWorkerPoolTab: true });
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
    const targetScenario = initialScenarioId ?? readInitialScenarioFromUrl();
    if (!targetScenario) return undefined;
    if (typeof document === 'undefined') {
      activateScenario(targetScenario);
      return undefined;
    }
    let cancelled = false;
    let attempts = 0;
    const triggerWhenSettled = () => {
      if (cancelled) return;
      attempts += 1;
      const settled = document.querySelector('[data-studio-settled="true"]');
      if (settled || attempts >= 15) {
        activateScenario(targetScenario);
        return;
      }
      window.setTimeout(triggerWhenSettled, 60);
    };
    triggerWhenSettled();
    return () => {
      cancelled = true;
    };
    // Run once on initial mount when launched from PromoLandingPage or ?demo_scenario=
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
    setDirectoryTearsheetOpen(false);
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

  const handlePrevScenario = useCallback(() => {
    const prevIdx = (activeScenarioIdx - 1 + scenarios.length) % scenarios.length;
    activateScenario(scenarios[prevIdx]!.id);
  }, [activateScenario, activeScenarioIdx, scenarios]);

  const handleNextScenario = useCallback(() => {
    const nextIdx = (activeScenarioIdx + 1) % scenarios.length;
    activateScenario(scenarios[nextIdx]!.id);
  }, [activateScenario, activeScenarioIdx, scenarios]);

  if (hidden) {
    return null;
  }

  const sceneStepCounter = `${String(activeScenarioIdx + 1).padStart(2, '0')} / ${String(
    scenarios.length,
  ).padStart(2, '0')}`;

  return (
    <>
      <Theme theme="g100">
        <aside
          className={`cb-demo-dock${expanded ? '' : ' cb-demo-dock--collapsed'}`}
          aria-label={copy.pillGuideBtn}
        >
          <div className="cb-demo-bar">
            <div className="cb-demo-bar-left">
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
            </div>

            <div className="cb-demo-bar-actions">
              <Button
                kind="ghost"
                size="sm"
                className="cb-demo-lang-btn"
                onClick={() => setLocale((prev) => (prev === 'zh-CN' ? 'en' : 'zh-CN'))}
              >
                {copy.pillLangToggle}
              </Button>
              <IconButton
                kind="ghost"
                size="sm"
                align="top"
                label={copy.pillSimulateBtn}
                onClick={handleSimulateLiveActivity}
              >
                <Play size={16} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                align="top"
                label={copy.pillResetBtn}
                onClick={handleReset}
              >
                <Renew size={16} />
              </IconButton>
              <span className="cb-demo-bar-divider" aria-hidden="true" />
              <IconButton
                kind="ghost"
                size="sm"
                align="top-end"
                label={expanded ? copy.pillCollapseAria : copy.pillExpandAria}
                onClick={() => setExpanded((prev) => !prev)}
              >
                {expanded ? <ChevronDown size={16} /> : <ChevronUp size={16} />}
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                align="top-end"
                label={copy.pillHideAria}
                onClick={() => setHidden(true)}
              >
                <ViewOff size={16} />
              </IconButton>
            </div>
          </div>

          {expanded && (
            <div className="cb-demo-panel">
              <div className="cb-demo-scene">
                <div className="cb-demo-scene-meta">
                  <span className="cb-demo-scene-counter">{sceneStepCounter}</span>
                  <Tag size="sm" type={activeScenario.badgeType}>
                    {activeScenario.badge}
                  </Tag>
                </div>
                <p className="cb-demo-scene-title">{activeScenario.title}</p>
                <p className="cb-demo-scene-summary">{activeScenario.summary}</p>
                <p className="cb-demo-scene-try">
                  <strong>{copy.scenarioTryLabel}</strong> {activeScenario.tryHint}
                </p>
              </div>

              <div className="cb-demo-scene-nav">
                <Button
                  kind="secondary"
                  size="2xl"
                  renderIcon={ArrowLeft}
                  className="cb-demo-scene-btn"
                  aria-label={copy.pillPrevStepAria}
                  onClick={handlePrevScenario}
                >
                  {copy.pillPrevSceneBtn}
                </Button>
                <Button
                  kind="primary"
                  size="2xl"
                  renderIcon={ArrowRight}
                  className="cb-demo-scene-btn"
                  aria-label={copy.pillNextStepAria}
                  onClick={handleNextScenario}
                >
                  {copy.pillNextSceneBtn}
                </Button>
              </div>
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
