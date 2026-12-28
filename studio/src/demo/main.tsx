import { lazy, StrictMode, Suspense, useCallback, useState, type JSX } from 'react';
import { createRoot } from 'react-dom/client';
import '../styles.scss';
import { StudioFeatureFlags } from '../components/StudioFeatureFlags';
import { buildStudioUrl, parseStudioLocation } from '../lib/studioRouter';
import type { DemoScenarioCopy } from './demoMessages';

// Code-split Promo Landing from the full Studio workbench so each entry loads only its own bundle.
const PromoLandingPage = lazy(() =>
  import('./PromoLandingPage').then((m) => ({ default: m.PromoLandingPage })),
);
const DemoStudioRuntime = lazy(() =>
  import('./DemoStudioRuntime').then((m) => ({ default: m.DemoStudioRuntime })),
);

const VIEW_MODE_KEY = 'chobits.studio.demo.view_mode.v1';

function setStoredViewMode(mode: 'promo' | 'studio'): void {
  try { sessionStorage.setItem(VIEW_MODE_KEY, mode); } catch { /* ignore */ }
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
    params.has('demo_scenario') ||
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
  const [pendingPersona, setPendingPersona] = useState<string | null>(null);
  const isEmbedded =
    typeof window !== 'undefined' &&
    (new URLSearchParams(window.location.search).get('embed') === '1' || window.self !== window.top);

  const handleLaunchStudio = useCallback(
    (options?: { scenarioId?: DemoScenarioCopy['id']; persona?: string }) => {
      setPendingPersona(options?.persona ?? null);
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
    setPendingPersona(null);
    setMode('promo');
  }, []);

  if (mode === 'promo') {
    return (
      <Suspense fallback={<div className="cb-route-loading" aria-busy="true" />}>
        <PromoLandingPage onLaunchFullscreenStudio={handleLaunchStudio} />
      </Suspense>
    );
  }

  return (
    <Suspense fallback={<div className="cb-route-loading" aria-busy="true" />}>
      <DemoStudioRuntime
        pendingScenario={pendingScenario}
        pendingPersona={pendingPersona}
        isEmbedded={isEmbedded}
        onBackToPromo={handleBackToPromo}
      />
    </Suspense>
  );
}


createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <StudioFeatureFlags>
      <DemoAppRoot />
    </StudioFeatureFlags>
  </StrictMode>,
);
