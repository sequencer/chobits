import { useCallback, useEffect, useState, type JSX } from 'react';
import {
  Button, Column, ComposedModal, Grid, InlineNotification, Layer, ModalBody,
  ModalFooter, ModalHeader, Theme, Tile,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../components/FastCarbon';
import { ArrowLeft, ArrowRight, ChevronDown, ChevronUp, Compass, Launch, Play, Renew, ViewOff } from '@carbon/icons-react';
import { buildStudioUrl, parseStudioLocation, type StudioUrlState } from '../lib/studioRouter';
import { DEMO_CATALOG, type DemoLocale, type DemoScenarioCopy } from './demoMessages';
import type { DemoInspectorSnapshot, DemoVirtualServer } from './virtualServer';
import './demo.scss';

export type DemoEmbedCommand =
  | { type: 'chobits-demo:scenario'; scenarioId: DemoScenarioCopy['id'] }
  | { type: 'chobits-demo:persona'; persona: string }
  | { type: 'chobits-demo:simulate' }
  | { type: 'chobits-demo:reset' }
  | { type: 'chobits-demo:theme'; theme: 'light' | 'dark' }
  | { type: 'chobits-demo:locale'; locale: DemoLocale };

const TOUR_SEEN_KEY = 'chobits.studio.demo.tour_seen.v1';
const ONBOARDING_VALUE = '__onboarding__';

export interface DemoOverlayProps {
  server: DemoVirtualServer;
  initialScenarioId?: DemoScenarioCopy['id'] | null;
  onBackToPromo?: () => void;
}

const SCENARIO_ROUTES: Record<DemoScenarioCopy['id'], Partial<StudioUrlState> & Pick<StudioUrlState, 'centerView'>> = {
  'mail-gate': { centerView: 'thread', threadId: 'th-42', scrollPostSeq: 7 },
  fanout: { centerView: 'thread', threadId: 'th-58', scrollPostSeq: 2 },
  'live-runs': { centerView: 'thread', threadId: 'th-42', rightPanelMode: 'runs' },
  'monaco-diff': { centerView: 'thread', threadId: 'th-42', rightPanelMode: 'editor', fileBrowserOpen: true, activeEditorFile: 'rtl/cache_ctrl.sv' },
  'account-pool': { centerView: 'settings', settingsSection: 'resources', rightPanelOpen: false },
  'wiki-governance': { centerView: 'project-wiki', projectId: 'proj-axi' },
};

const readDocTheme = (): 'white' | 'g100' =>
  typeof document !== 'undefined' && document.documentElement.dataset.theme === 'dark' ? 'g100' : 'white';
const readDocLocale = (): DemoLocale =>
  typeof document !== 'undefined' && document.documentElement.lang === 'en' ? 'en' : 'zh-CN';
const getParams = (): URLSearchParams | null =>
  typeof window === 'undefined' ? null : new URLSearchParams(window.location.search);

function shouldOpenTourInitially(): boolean {
  const p = getParams();
  if (!p || p.get('demo_ui') === '0' || p.get('demo_tour') === '0' || p.get('embed') === '1') return false;
  if (p.get('demo_tour') === '1') return true;
  try { return sessionStorage.getItem(TOUR_SEEN_KEY) !== '1'; } catch { return false; }
}

function markTourSeen(): void {
  try { sessionStorage.setItem(TOUR_SEEN_KEY, '1'); } catch { /* ignore */ }
}

function studioNav(patch: Partial<StudioUrlState> & Pick<StudioUrlState, 'centerView'>): void {
  if (typeof window === 'undefined') return;
  const url = buildStudioUrl({
    threadId: null, projectId: null, wikiSlug: null, rightPanelOpen: true, rightPanelMode: 'info', fileBrowserOpen: false, ...patch,
  });
  window.history.pushState(null, '', url);
  window.dispatchEvent(new PopStateEvent('popstate'));
}

function setDirectoryTearsheetOpen(wantOpen: boolean, selectWorkerPoolTab = false): void {
  if (typeof document === 'undefined') return;
  window.requestAnimationFrame(() => {
    const firstBtn = document.querySelector<HTMLButtonElement>('.cds--header__global button.cds--header__action');
    const isOpen = Boolean(
      document.querySelector('.c4p--tearsheet.is-visible') ||
        firstBtn?.classList.contains('cds--header__action--active') ||
        firstBtn?.classList.contains('cds--btn--selected'),
    );
    if (wantOpen !== isOpen) firstBtn?.click();
    if (wantOpen && selectWorkerPoolTab) {
      window.setTimeout(() => document.querySelectorAll<HTMLButtonElement>('.c4p--tearsheet button[role="tab"]')[2]?.click(), 60);
    }
  });
}

function scrollPendingHoldCardIntoView(): void {
  if (typeof document === 'undefined') return;
  let attempts = 0;
  const tryScroll = () => {
    attempts += 1;
    const holdCard = document.querySelector<HTMLElement>('.gl-scroll .cb-hold-card.status-pending');
    const scroller = document.querySelector<HTMLElement>('.gl-scroll');
    if (holdCard && scroller) {
      const cardRect = holdCard.getBoundingClientRect();
      const scrollerRect = scroller.getBoundingClientRect();
      const offset = cardRect.top - scrollerRect.top + scroller.scrollTop;
      scroller.scrollTo({ top: Math.max(0, offset - Math.max(24, (scroller.clientHeight - cardRect.height) * 0.35)), behavior: 'auto' });
      return;
    }
    if (attempts < 12) window.setTimeout(tryScroll, 80);
  };
  window.setTimeout(tryScroll, 80);
}

function isDemoEmbedCommand(data: unknown): data is DemoEmbedCommand {
  return typeof data === 'object' && data !== null && 'type' in data && typeof data.type === 'string' && data.type.startsWith('chobits-demo:');
}

export function DemoOverlay({ server, initialScenarioId, onBackToPromo }: DemoOverlayProps): JSX.Element | null {
  const [snap, setSnap] = useState<DemoInspectorSnapshot>(() => server.getInspectorSnapshot());
  const [hostTheme, setHostTheme] = useState<'white' | 'g100'>(readDocTheme);
  const [locale, setLocale] = useState<DemoLocale>(readDocLocale);
  const [hidden, setHidden] = useState(() => {
    const p = getParams();
    return Boolean(p && (p.get('demo_ui') === '0' || p.get('embed') === '1'));
  });
  const [expanded, setExpanded] = useState(true);
  const [tourOpen, setTourOpen] = useState(shouldOpenTourInitially);
  const [activeScenarioIdx, setActiveScenarioIdx] = useState(0);

  useEffect(() => server.subscribeState(setSnap), [server]);

  useEffect(() => {
    if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') return undefined;
    const obs = new MutationObserver(() => { setHostTheme(readDocTheme()); setLocale(readDocLocale()); });
    obs.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'lang'] });
    return () => obs.disconnect();
  }, []);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.altKey && e.shiftKey && e.key.toLowerCase() === 'd') { e.preventDefault(); setHidden((prev) => !prev); }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const copy = DEMO_CATALOG[locale];
  const backToPromoLabel = locale === 'zh-CN' ? '产品主页' : 'Overview';
  const { scenarios } = copy;
  const activeScenario = scenarios[activeScenarioIdx] ?? scenarios[0]!;
  const toggleLocale = useCallback(() => setLocale((prev) => (prev === 'zh-CN' ? 'en' : 'zh-CN')), []);
  const closeTour = useCallback(() => { markTourSeen(); setTourOpen(false); }, []);

  const activateScenario = useCallback(
    (scenarioId: DemoScenarioCopy['id']) => {
      const idx = scenarios.findIndex((s) => s.id === scenarioId);
      if (idx >= 0) setActiveScenarioIdx(idx);
      markTourSeen();
      setTourOpen(false);
      if (snap.authMode.kind !== 'ok') {
        server.setPersona('alice@laptop');
        if (typeof window !== 'undefined') { window.location.reload(); return; }
      }
      if (scenarioId === 'mail-gate' || scenarioId === 'account-pool') server.setPersona('alice@laptop');
      studioNav(SCENARIO_ROUTES[scenarioId]);
      setDirectoryTearsheetOpen(scenarioId === 'account-pool', scenarioId === 'account-pool');
      if (scenarioId === 'mail-gate') scrollPendingHoldCardIntoView();
    },
    [scenarios, server, snap.authMode.kind],
  );

  useEffect(() => {
    const raw = getParams()?.get('demo_scenario');
    const target = initialScenarioId ?? (raw && raw in SCENARIO_ROUTES ? (raw as DemoScenarioCopy['id']) : null);
    if (!target) return undefined;
    if (typeof document === 'undefined') { activateScenario(target); return undefined; }
    let cancelled = false;
    let attempts = 0;
    const poll = () => {
      if (cancelled) return;
      if (document.querySelector('[data-studio-settled="true"]') || ++attempts >= 15) { activateScenario(target); return; }
      window.setTimeout(poll, 60);
    };
    poll();
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handlePersonaChange = useCallback(
    (value: string) => {
      if (value === ONBOARDING_VALUE) {
        server.enterOnboardingMode();
        if (typeof window !== 'undefined') window.location.reload();
        return;
      }
      const wasUnmapped = snap.authMode.kind !== 'ok';
      server.setPersona(value);
      if (wasUnmapped && typeof window !== 'undefined') window.location.reload();
    },
    [server, snap.authMode.kind],
  );

  const handleSimulateLiveActivity = useCallback(() => {
    const route = typeof window !== 'undefined' ? parseStudioLocation(window.location) : null;
    const targetThreadId = server.triggerLiveActivity(route?.centerView === 'thread' && route.threadRef ? route.threadRef : 'th-42');
    studioNav({ centerView: 'thread', threadId: targetThreadId, rightPanelMode: 'runs' });
  }, [server]);

  const handleReset = useCallback(() => {
    const wasUnmapped = snap.authMode.kind !== 'ok';
    setDirectoryTearsheetOpen(false);
    server.resetWorld();
    if (wasUnmapped && typeof window !== 'undefined') { window.location.reload(); return; }
    studioNav({ centerView: 'dashboard' });
  }, [server, snap.authMode.kind]);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onMessage = (event: MessageEvent<unknown>) => {
      if (event.origin !== window.location.origin || !isDemoEmbedCommand(event.data)) return;
      const cmd = event.data;
      if (cmd.type === 'chobits-demo:scenario') activateScenario(cmd.scenarioId);
      else if (cmd.type === 'chobits-demo:persona') handlePersonaChange(cmd.persona);
      else if (cmd.type === 'chobits-demo:simulate') handleSimulateLiveActivity();
      else if (cmd.type === 'chobits-demo:reset') handleReset();
      else if (cmd.type === 'chobits-demo:theme') {
        void server.handleRequest('PATCH', '/fed/v1/me/preferences', { theme: cmd.theme })
          .then(() => server.setPersona(server.getInspectorSnapshot().viewer));
      } else if (cmd.type === 'chobits-demo:locale') {
        if (typeof document !== 'undefined') document.documentElement.lang = cmd.locale;
        setLocale(cmd.locale);
      }
    };
    window.addEventListener('message', onMessage);
    return () => window.removeEventListener('message', onMessage);
  }, [activateScenario, handlePersonaChange, handleReset, handleSimulateLiveActivity, server]);

  const stepScenario = useCallback(
    (delta: number) => activateScenario(scenarios[(activeScenarioIdx + delta + scenarios.length) % scenarios.length]!.id),
    [activateScenario, activeScenarioIdx, scenarios],
  );

  if (hidden) return null;

  const sceneStepCounter = `${String(activeScenarioIdx + 1).padStart(2, '0')} / ${String(scenarios.length).padStart(2, '0')}`;
  const pillars: [number, string, string][] = [
    [5, copy.pillar1Title, copy.pillar1Body],
    [5, copy.pillar2Title, copy.pillar2Body],
    [6, copy.pillar3Title, copy.pillar3Body],
  ];

  return (
    <>
      <Theme theme="g100">
        <aside className={`cb-demo-dock${expanded ? '' : ' cb-demo-dock--collapsed'}`} aria-label={copy.pillGuideBtn}>
          <div className="cb-demo-bar">
            <div className="cb-demo-bar-left">
              {onBackToPromo && (
                <Button kind="ghost" size="sm" renderIcon={ArrowLeft} onClick={onBackToPromo}>{backToPromoLabel}</Button>

              )}
              <Button kind="ghost" size="sm" renderIcon={Compass} onClick={() => setTourOpen(true)}>{copy.pillGuideBtn}</Button>
            </div>
            <div className="cb-demo-bar-actions">
              <Button kind="ghost" size="sm" className="cb-demo-lang-btn" onClick={toggleLocale}>{copy.pillLangToggle}</Button>
              <IconButton kind="ghost" size="sm" align="top" label={copy.pillSimulateBtn} onClick={handleSimulateLiveActivity}><Play size={16} /></IconButton>
              <IconButton kind="ghost" size="sm" align="top" label={copy.pillResetBtn} onClick={handleReset}><Renew size={16} /></IconButton>
              <span className="cb-demo-bar-divider" aria-hidden="true" />
              <IconButton kind="ghost" size="sm" align="top-end" label={expanded ? copy.pillCollapseAria : copy.pillExpandAria} onClick={() => setExpanded((p) => !p)}>
                {expanded ? <ChevronDown size={16} /> : <ChevronUp size={16} />}
              </IconButton>
              <IconButton kind="ghost" size="sm" align="top-end" label={copy.pillHideAria} onClick={() => setHidden(true)}><ViewOff size={16} /></IconButton>
            </div>
          </div>

          {expanded && (
            <div className="cb-demo-panel">
              <div className="cb-demo-scene">
                <div className="cb-demo-scene-meta">
                  <span className="cb-demo-scene-counter">{sceneStepCounter}</span>
                  <Tag size="sm" type={activeScenario.badgeType}>{activeScenario.badge}</Tag>
                </div>
                <p className="cb-demo-scene-title">{activeScenario.title}</p>
                <p className="cb-demo-scene-summary">{activeScenario.summary}</p>
                <p className="cb-demo-scene-try"><strong>{copy.scenarioTryLabel}</strong> {activeScenario.tryHint}</p>
              </div>
              <div className="cb-demo-scene-nav">
                <Button kind="secondary" size="2xl" renderIcon={ArrowLeft} className="cb-demo-scene-btn" aria-label={copy.pillPrevStepAria} onClick={() => stepScenario(-1)}>
                  {copy.pillPrevSceneBtn}
                </Button>
                <Button kind="primary" size="2xl" renderIcon={ArrowRight} className="cb-demo-scene-btn" aria-label={copy.pillNextStepAria} onClick={() => stepScenario(1)}>
                  {copy.pillNextSceneBtn}
                </Button>
              </div>
            </div>
          )}
        </aside>
      </Theme>

      {tourOpen && (
        <Theme theme={hostTheme}>
          <ComposedModal open size="lg" onClose={closeTour}>
            <ModalHeader label={copy.modalLabel} title={copy.modalTitle} closeModal={closeTour} />
          <ModalBody>
            <div className="cb-demo-tour-body">
              <div className="cb-demo-tour-lead">
                <p className="cb-demo-tour-subtitle">{copy.modalSubtitle}</p>
                <div className="cb-demo-tour-tags">
                  <Tag type="purple">{copy.modalTagZeroSetup}</Tag>
                  <Tag type="blue">{copy.modalTagTopology}</Tag>
                  <Tag type="teal">{copy.modalTagHarnesses}</Tag>
                  <Button kind="ghost" size="sm" onClick={toggleLocale}>{copy.pillLangToggle}</Button>
                </div>
              </div>

              <div className="cb-demo-section-block">
                <h3 className="cb-demo-section-heading">{copy.pillarsHeading}</h3>
                <Grid narrow>
                  {pillars.map(([lg, title, body]) => (
                    <Column key={title} sm={4} md={8} lg={lg} className="cb-demo-grid-col">
                      <Layer withBackground>
                        <Tile className="cb-demo-pillar-tile">
                          <h4 className="cb-demo-pillar-title">{title}</h4>
                          <p className="cb-demo-pillar-text">{body}</p>
                        </Tile>
                      </Layer>
                    </Column>
                  ))}
                </Grid>
              </div>

              <div className="cb-demo-section-block">
                <h3 className="cb-demo-section-heading">{copy.scenariosHeading}</h3>
                <p className="cb-demo-section-sub">{copy.scenariosSubheading}</p>
                <Grid narrow>
                  {scenarios.map((scenario) => (
                    <Column key={scenario.id} sm={4} md={4} lg={8} className="cb-demo-grid-col">
                      <Layer withBackground>
                        <Tile className="cb-demo-scenario-tile">
                          <div className="cb-demo-scenario-top">
                            <div className="cb-demo-scenario-head">
                              <h4 className="cb-demo-scenario-title">{scenario.title}</h4>
                              <Tag size="sm" type={scenario.badgeType}>{scenario.badge}</Tag>
                            </div>
                            <p className="cb-demo-scenario-desc">{scenario.summary}</p>
                            <p className="cb-demo-scenario-try"><strong>{copy.scenarioTryLabel}</strong> {scenario.tryHint}</p>
                          </div>
                          <div className="cb-demo-scenario-footer">
                            <Button kind="tertiary" size="sm" renderIcon={Launch} onClick={() => activateScenario(scenario.id)}>
                              {copy.scenarioLaunchBtn}
                            </Button>
                          </div>
                        </Tile>
                      </Layer>
                    </Column>
                  ))}
                </Grid>
              </div>

              <InlineNotification kind="info" lowContrast hideCloseButton title={copy.designerNoteTitle} subtitle={copy.designerNoteBody} />
            </div>
          </ModalBody>
            <ModalFooter>
              <Button kind="secondary" onClick={closeTour}>{copy.modalCloseBtn}</Button>
              <Button kind="primary" data-modal-primary-focus renderIcon={Play} onClick={() => activateScenario(scenarios[0]!.id)}>
                {copy.modalStartTourBtn}
              </Button>
            </ModalFooter>
          </ComposedModal>
        </Theme>
      )}
    </>
  );
}

