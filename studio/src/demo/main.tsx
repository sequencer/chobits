import '../lib/carbonSetup';
import { StrictMode, useCallback, useEffect, useState, type JSX } from 'react';
import { createRoot } from 'react-dom/client';
import '../styles.scss';
import '@carbon/charts-react/styles.css';
import 'katex/dist/katex.min.css';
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

// Support initial deep-link query shortcuts (`?demo_persona=bob@laptop` or `?demo_persona=onboarding`)
if (typeof window !== 'undefined') {
  const params = new URLSearchParams(window.location.search);
  const personaParam = params.get('demo_persona');
  if (personaParam === 'onboarding') {
    demoServer.enterOnboardingMode();
  } else if (personaParam) {
    demoServer.setPersona(personaParam);
  }
}

function resolveInitialDemoMode(): 'promo' | 'studio' {
  if (typeof window === 'undefined') return 'promo';
  const params = new URLSearchParams(window.location.search);
  if (params.get('landing') === '1' || params.get('promo') === '1') {
    try {
      sessionStorage.setItem(VIEW_MODE_KEY, 'promo');
    } catch {
      // Ignore storage errors
    }
    return 'promo';
  }
  if (
    params.get('studio') === '1' ||
    params.get('embed') === '1' ||
    params.get('demo_persona') !== null ||
    window.self !== window.top
  ) {
    return 'studio';
  }
  // Deep links (`/threads/...`, `/projects/...`, `/wiki`, `/settings`) open directly in Full-Screen Studio
  const parsed = parseStudioLocation(window.location);
  if (parsed.centerView !== 'dashboard') {
    return 'studio';
  }
  try {
    if (sessionStorage.getItem(VIEW_MODE_KEY) === 'studio') {
      return 'studio';
    }
  } catch {
    // Ignore storage errors
  }
  return 'promo';
}

function DemoAppRoot(): JSX.Element {
  const [mode, setMode] = useState<'promo' | 'studio'>(resolveInitialDemoMode);
  const [pendingScenario, setPendingScenario] =
    useState<DemoScenarioCopy['id'] | null>(null);
  const isEmbedded =
    typeof window !== 'undefined' &&
    (new URLSearchParams(window.location.search).get('embed') === '1' ||
      window.self !== window.top);

  useEffect(() => {
    if (mode !== 'studio') return;
    preloadDemoWebPrior();
  }, [mode]);

  const handleLaunchStudio = useCallback(
    (options?: { scenarioId?: DemoScenarioCopy['id']; persona?: string }) => {
      if (options?.persona) {
        demoServer.setPersona(options.persona);
      }
      setPendingScenario(options?.scenarioId ?? null);
      try {
        sessionStorage.setItem(VIEW_MODE_KEY, 'studio');
      } catch {
        // Ignore storage errors
      }
      setMode('studio');
    },
    [],
  );

  const handleBackToPromo = useCallback(() => {
    try {
      sessionStorage.setItem(VIEW_MODE_KEY, 'promo');
    } catch {
      // Ignore storage errors
    }
    if (typeof window !== 'undefined') {
      const rootUrl = buildStudioUrl({
        centerView: 'dashboard',
        threadId: null,
        projectId: null,
        wikiSlug: null,
        rightPanelOpen: true,
        rightPanelMode: 'info',
        fileBrowserOpen: false,
      });
      window.history.replaceState(null, '', rootUrl);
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
