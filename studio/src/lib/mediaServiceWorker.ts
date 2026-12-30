import { registerSessionCleanup } from '../api/sessionCleanup';

export type MediaStreamDescriptor =
  | { source: 'blob'; threadId: string; sha256: string }
  | { source: 'ws'; threadId: string; path: string; version?: string };

export interface MediaStreamGrant {
  grant: string;
  origin: string;
  expiresAtMs: number;
}

export interface MediaGrantRequest {
  kind: 'blob' | 'ws';
  threadId: string;
  target: string;
  forceRefresh: boolean;
}

export type MediaGrantResolver = (req: MediaGrantRequest) => Promise<MediaStreamGrant>;

const BASE_PREFIX = (import.meta.env.BASE_URL || '/').replace(/\/+$/, '');
const MEDIA_SW_URL = `${BASE_PREFIX}/media-sw.js`;
const MEDIA_SW_SCOPE = `${BASE_PREFIX}/`;
const MEDIA_PREFIX = `${BASE_PREFIX}/_studio_media/`;

let initialized = false;
let disabledCount = 0;
let activeRegistration: ServiceWorkerRegistration | null = null;
let activeSession: { resolve: MediaGrantResolver } | null = null;
const swListeners = new Set<() => void>();

function notifySwListeners(): void {
  for (const listener of swListeners) {
    try {
      listener();
    } catch {
      /* ignore listener errors */
    }
  }
}

function isDemoBuild(): boolean {
  return import.meta.env.MODE === 'demo';
}

function extractErrorStatus(err: unknown): number {
  if (err && typeof err === 'object' && 'status' in err) {
    const status = (err as { status?: unknown }).status;
    if (typeof status === 'number' && Number.isFinite(status)) return status;
  }
  return 503;
}

// Registration survives account changes. Grant requests belong to one session only.
export function startMediaSession(resolve: MediaGrantResolver): () => void {
  const session = { resolve };
  activeSession = session;
  ensureMediaServiceWorker();
  notifySwListeners();
  return () => {
    if (activeSession !== session) return;
    activeSession = null;
    releaseClientMediaGrants();
    notifySwListeners();
  };
}

/**
 * Temporarily disable Service Worker media streaming (used by static demo transport where
 * `window.fetch` is intercepted in-tab).
 */
export function acquireMediaServiceWorkerDisable(): () => void {
  disabledCount += 1;
  notifySwListeners();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    disabledCount = Math.max(0, disabledCount - 1);
    notifySwListeners();
  };
}

export function isMediaServiceWorkerReady(): boolean {
  if (!activeSession || disabledCount > 0 || isDemoBuild()) return false;
  if (typeof window === 'undefined' || typeof navigator === 'undefined') return false;
  if (!('serviceWorker' in navigator)) return false;
  const controller = navigator.serviceWorker?.controller;
  if (!controller) return false;
  try {
    return new URL(controller.scriptURL, window.location.origin).pathname === MEDIA_SW_URL;
  } catch {
    return false;
  }
}

export function subscribeMediaServiceWorker(listener: () => void): () => void {
  swListeners.add(listener);
  return () => {
    swListeners.delete(listener);
  };
}

function encodePathSegments(relPath: string): string {
  return relPath
    .split('/')
    .map((segment) => encodeURIComponent(segment))
    .join('/');
}

/**
 * Build a token-free local `/_studio_media/*` URL intercepted by `/media-sw.js`.
 */
export function buildMediaStreamUrl(descriptor: MediaStreamDescriptor, mimeType: string): string {
  const params = new URLSearchParams({ mime: mimeType });
  if (descriptor.source === 'blob') {
    const sha = descriptor.sha256.trim().toLowerCase();
    return `${MEDIA_PREFIX}blob/${encodeURIComponent(descriptor.threadId)}/${sha}?${params.toString()}`;
  }
  if (descriptor.version) {
    params.set('v', descriptor.version);
  }
  return `${MEDIA_PREFIX}ws/${encodeURIComponent(descriptor.threadId)}/${encodePathSegments(descriptor.path)}?${params.toString()}`;
}

function postToMediaServiceWorker(msg: Record<string, unknown>): void {
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return;
  try {
    navigator.serviceWorker?.controller?.postMessage(msg);
  } catch {
    /* ignore */
  }
  try {
    if (activeRegistration?.active && activeRegistration.active !== navigator.serviceWorker?.controller) {
      activeRegistration.active.postMessage(msg);
    }
  } catch {
    /* ignore */
  }
}

export function clearMediaServiceWorkerGrants(): void {
  postToMediaServiceWorker({ type: 'CHOBITS_CLEAR_MEDIA_GRANTS' });
}

export function releaseClientMediaGrants(): void {
  postToMediaServiceWorker({ type: 'CHOBITS_RELEASE_CLIENT_GRANTS' });
}

registerSessionCleanup(() => {
  activeSession = null;
  clearMediaServiceWorkerGrants();
  notifySwListeners();
});

interface SwGrantRequestMessage {
  type?: unknown;
  kind?: unknown;
  threadId?: unknown;
  target?: unknown;
  forceRefresh?: unknown;
}

export async function handleMediaServiceWorkerMessage(event: MessageEvent<unknown>): Promise<void> {
  const data = event.data as SwGrantRequestMessage | null;
  if (!data || data.type !== 'CHOBITS_REQUEST_MEDIA_GRANT') return;
  const replyPort = event.ports?.[0];
  if (!replyPort) return;

  const kind = data.kind === 'blob' || data.kind === 'ws' ? data.kind : null;
  const threadId = typeof data.threadId === 'string' ? data.threadId : '';
  const target = typeof data.target === 'string' ? data.target : '';
  const forceRefresh = Boolean(data.forceRefresh);

  if (!kind || !threadId || !target) {
    replyPort.postMessage({ ok: false, status: 400, error: 'Invalid media grant request' });
    return;
  }

  const session = activeSession;
  if (!session) {
    replyPort.postMessage({ ok: false, status: 503, error: 'Media grant resolver is not configured' });
    return;
  }

  try {
    const granted = await session.resolve({ kind, threadId, target, forceRefresh });
    if (session !== activeSession) {
      replyPort.postMessage({ ok: false, status: 401, error: 'Media session ended' });
      return;
    }
    replyPort.postMessage({
      ok: true,
      grant: granted.grant,
      origin: granted.origin,
      expiresAtMs: granted.expiresAtMs,
    });
  } catch (err) {
    const status = extractErrorStatus(err);
    const message = err instanceof Error ? err.message : String(err);
    replyPort.postMessage({ ok: false, status, error: message });
  }
}

/**
 * Register `/media-sw.js` once per page lifecycle in connected Studio builds (skipped in demo/SSR/test).
 */
function ensureMediaServiceWorker(): void {
  if (initialized || disabledCount > 0 || isDemoBuild() || import.meta.env.MODE === 'test') return;
  if (typeof window === 'undefined' || typeof navigator === 'undefined') return;
  if (!('serviceWorker' in navigator) || !window.isSecureContext) return;

  initialized = true;
  const sw = navigator.serviceWorker;
  sw.addEventListener('message', (event) => {
    void handleMediaServiceWorkerMessage(event as MessageEvent<unknown>);
  });
  sw.addEventListener('controllerchange', notifySwListeners);
  window.addEventListener('pagehide', releaseClientMediaGrants);

  void sw
    .register(MEDIA_SW_URL, { scope: MEDIA_SW_SCOPE })
    .then((reg) => {
      activeRegistration = reg;
      notifySwListeners();
    })
    .catch(() => {
      /* gracefully fall back to fetch -> blob: object URLs */
    });
}
