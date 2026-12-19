export interface HarnessConfig {
  paused: boolean;
  model: string | null;
  effort: string | null;
  permissionCap: string | null;
  concurrency: number | null;
  warmSessions: number | null;
  idleSeconds: number | null;
  agyAgent: string | null;
  profile: string | null;
  credential: string | null;
}

export interface Harness {
  kind: 'codex' | 'agy' | 'claude' | 'meka';
  harness: string;
  worker: string;
  auth: 'signedOut' | 'ready' | 'environment' | 'error' | 'anonymous' | 'missingCredential';
  online: boolean;
  busy: boolean;
  active: number;
  applied: number | null;
  revision: number;
  aliases: string[];
  defaults: { concurrency: number; warmSessions: number; idleSeconds: number } | null;
  settings: HarnessConfig;
  job: null | {
    phase: 'queued' | 'starting' | 'waiting' | 'submitted' | 'done' | 'failed' | 'expired';
    id: string;
    op: string;
    url: string | null;
    deviceCode: string | null;
  };
}

export type HarnessAction =
  | { op: 'login' | 'console' | 'logout' | 'refresh' }
  | { op: 'cancel'; id: string }
  | { op: 'submit'; id: string; code: string }
  | { op: 'save'; settings: HarnessConfig; revision: number };

// Deliberately outside Studio's network recorder. Neither request nor response
// may enter the generic HTTP trace, error reports or browser caches.
async function request<T>(suffix: string, action?: HarnessAction): Promise<T> {
  const response = await fetch('/fed/v1/studio/harnesses' + suffix, {
    method: action ? 'POST' : 'GET',
    cache: 'no-store',
    mode: 'same-origin',
    credentials: 'same-origin',
    redirect: 'error',
    headers: { 'Content-Type': 'application/json', 'X-Studio-Action': '1' },
    body: action && JSON.stringify(action),
    signal: AbortSignal.timeout(10000),
  });
  if (!response.ok) throw new Error(String(response.status));
  return response.json();
}

export const listHarnesses = () => request<{ items: Harness[] }>('');
export const updateHarness = (name: string, action: HarnessAction) =>
  request<Harness>('/' + encodeURIComponent(name), action);
