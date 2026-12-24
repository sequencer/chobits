import { useEffect, type JSX } from 'react';
import App from '../App';
import type { DemoScenarioCopy } from './demoMessages';
import { DemoOverlay } from './DemoOverlay';
import { preloadDemoWebPrior } from './demoWordPredictor';
import { installDemoTransport } from './installDemoTransport';
import { DemoVirtualServer } from './virtualServer';

let sharedServer: DemoVirtualServer | null = null;

function ensureDemoServer(): DemoVirtualServer {
  if (sharedServer) return sharedServer;
  const server = new DemoVirtualServer();
  installDemoTransport(server);
  if (typeof window !== 'undefined') {
    const personaParam = new URLSearchParams(window.location.search).get('demo_persona');
    if (personaParam === 'onboarding') server.enterOnboardingMode();
    else if (personaParam) server.setPersona(personaParam);
  }
  sharedServer = server;
  return server;
}

export interface DemoStudioRuntimeProps {
  pendingScenario: DemoScenarioCopy['id'] | null;
  pendingPersona: string | null;
  isEmbedded: boolean;
  onBackToPromo?: () => void;
}

export function DemoStudioRuntime({
  pendingScenario,
  pendingPersona,
  isEmbedded,
  onBackToPromo,
}: DemoStudioRuntimeProps): JSX.Element {
  const server = ensureDemoServer();

  useEffect(() => {
    if (pendingPersona) server.setPersona(pendingPersona);
  }, [pendingPersona, server]);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    // Defer 564 KB web-prior download & decode until the user actually focuses a composer.
    const onComposerFocus = () => {
      preloadDemoWebPrior();
      window.removeEventListener('chobits:composer-focus', onComposerFocus);
    };
    window.addEventListener('chobits:composer-focus', onComposerFocus, { passive: true });
    return () => window.removeEventListener('chobits:composer-focus', onComposerFocus);
  }, []);

  return (
    <>
      <App />
      <DemoOverlay
        server={server}
        initialScenarioId={pendingScenario}
        onBackToPromo={isEmbedded ? undefined : onBackToPromo}
      />
    </>
  );
}
