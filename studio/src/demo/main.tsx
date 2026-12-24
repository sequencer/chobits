import '../lib/carbonSetup';
import { StrictMode, useCallback, useEffect, useState, type JSX } from 'react';
import { createRoot } from 'react-dom/client';
import '../styles.scss';
import 'streamdown/styles.css';
import App from '../App';
import { buildStudioUrl, parseStudioLocation } from '../lib/studioRouter';
import type { DemoScenarioCopy } from './demoMessages';
import { DemoOverlay } from './DemoOverlay';
import { preloadDemoWebPrior } from './demoWordPredictor';
import { installDemoTransport } from './installDemoTransport';
import { PromoLandingPage } from './PromoLandingPage';
import { DemoVirtualServer } from './virtualServer';

const VIEW_MODE_KEY = 'chobits.studio.demo.view_mode.v1';
const demoServer = new DemoVirtualServer();
installDemoTransport(demoServer);

function setStoredViewMode(mode: 'promo' | 'studio'): void {
  try { sessionStorage.setItem(VIEW_MODE_KEY, mode); } catch { /* ignore */ }
}

if (typeof window !== 'undefined') {
  const personaParam = new URLSearchParams(window.location.search).get('demo_persona');
  if (personaParam === 'onboarding') demoServer.enterOnboardingMode();
  else if (personaParam) demoServer.setPersona(personaParam);
}

function resolveInitialDemoMode(): 'promo' | 'studio' {
  if (typeof window === 'undefined') return 'promo';
  const params = new URLSearchParams(window.location.search);
  if (params.get('landing') === '1' || params.get('promo') === '1') {
    setStoredViewMode('promo');
    return 'promo';
  }
  if (
    params.get('studio') === '1' ||
    params.get('embed') === '1' ||
    params.get('demo_persona') !== null ||
    window.self !== window.top ||
    parseStudioLocation(window.location).centerView !== 'dashboard'
  ) {
    return 'studio';
  }
  try {
    if (sessionStorage.getItem(VIEW_MODE_KEY) === 'studio') return 'studio';
  } catch { /* ignore */ }
  return 'promo';
}

function DemoAppRoot(): JSX.Element {
  const [mode, setMode] = useState<'promo' | 'studio'>(resolveInitialDemoMode);
  const [pendingScenario, setPendingScenario] = useState<DemoScenarioCopy['id'] | null>(null);
  const isEmbedded =
    typeof window !== 'undefined' &&
    (new URLSearchParams(window.location.search).get('embed') === '1' || window.self !== window.top);

  useEffect(() => {
    if (mode !== 'studio' || typeof window === 'undefined') return undefined;
    const ric = (window as Window & { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number; cancelIdleCallback?: (id: number) => void });
    if (typeof ric.requestIdleCallback === 'function') {
      const id = ric.requestIdleCallback(() => preloadDemoWebPrior(), { timeout: 2500 });
      return () => ric.cancelIdleCallback?.(id);
    }
    const id = window.setTimeout(() => preloadDemoWebPrior(), 1500);
    return () => window.clearTimeout(id);
  }, [mode]);

  const handleLaunchStudio = useCallback(
    (options?: { scenarioId?: DemoScenarioCopy['id']; persona?: string }) => {
      if (options?.persona) demoServer.setPersona(options.persona);
      setPendingScenario(options?.scenarioId ?? null);
      setStoredViewMode('studio');
      setMode('studio');
    },
    [],
  );

  const handleBackToPromo = useCallback(() => {
    setStoredViewMode('promo');
    if (typeof window !== 'undefined') {
      window.history.replaceState(
        null,
        '',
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
    }
    setPendingScenario(null);
    setMode('promo');
  }, []);

  if (mode === 'promo') {
    return <PromoLandingPage onLaunchFullscreenStudio={handleLaunchStudio} />;
  }

  return (
    <>
      <App />
      <DemoOverlay
        server={demoServer}
        initialScenarioId={pendingScenario}
        onBackToPromo={isEmbedded ? undefined : handleBackToPromo}
      />
    </>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <DemoAppRoot />
  </StrictMode>,
);
