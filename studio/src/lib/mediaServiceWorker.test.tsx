// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { runInNewContext } from 'node:vm';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import * as httpClient from '../api/httpClient';
import { studioMediaGrantResolver } from '../api/mediaStreaming';
import { runSessionCleanups } from '../api/sessionCleanup';
import { AUTO_INLINE_MEDIA_MAX_BYTES, listAllowlistedStreamMimes, useMediaObjectUrl } from './mediaPreview';
import {
  acquireMediaServiceWorkerDisable,
  buildMediaStreamUrl,
  handleMediaServiceWorkerMessage,
  isMediaServiceWorkerReady,
  startMediaSession,
} from './mediaServiceWorker';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SW_SOURCE = readFileSync(resolve(process.cwd(), 'public/media-sw.js'), 'utf8');
const ORIGINAL_SW_DESC = Object.getOwnPropertyDescriptor(navigator, 'serviceWorker');

function stubNavigatorServiceWorker(scriptURL: string | null) {
  const controllerPostMessage = vi.fn();
  Object.defineProperty(navigator, 'serviceWorker', {
    configurable: true,
    value: {
      controller: scriptURL ? { scriptURL, postMessage: controllerPostMessage } : null,
      addEventListener: vi.fn(),
      register: vi.fn(),
    },
  });
  return { controllerPostMessage };
}

function restoreNavigatorServiceWorker() {
  if (ORIGINAL_SW_DESC) {
    Object.defineProperty(navigator, 'serviceWorker', ORIGINAL_SW_DESC);
  } else {
    delete (navigator as unknown as Record<string, unknown>).serviceWorker;
  }
}

function createSwHarness(options: {
  onTabMessage: (clientId: string, msg: Record<string, unknown>, port: MessagePort) => void;
  upstreamFetch: (url: string, init: RequestInit) => Promise<Response>;
}) {
  const listeners = new Map<string, Array<(ev: unknown) => void>>();
  const makeClient = (id: string) => ({
    id,
    postMessage: (msg: Record<string, unknown>, transfer?: Transferable[]) => {
      const port = transfer?.[0] as MessagePort | undefined;
      if (port) options.onTabMessage(id, msg, port);
    },
  });
  const client1 = makeClient('client-1');
  const client2 = makeClient('client-2');
  const clientsById = new Map<string, ReturnType<typeof makeClient>>([
    ['client-1', client1],
    ['client-2', client2],
  ]);

  const mockSelf = {
    location: new URL('https://studio.example.org/media-sw.js'),
    registration: { scope: 'https://studio.example.org/' },
    skipWaiting: vi.fn().mockResolvedValue(undefined),
    clients: {
      claim: vi.fn().mockResolvedValue(undefined),
      get: vi.fn(async (id: string) => clientsById.get(id)),
      matchAll: vi.fn(async () => [client1]),
    },
    fetch: vi.fn((url: string, init: RequestInit) => options.upstreamFetch(url, init)),
    addEventListener: (type: string, fn: (ev: unknown) => void) => {
      const list = listeners.get(type) ?? [];
      list.push(fn);
      listeners.set(type, list);
    },
  };

  runInNewContext(SW_SOURCE, {
    self: mockSelf,
    URL,
    Headers,
    Response,
    Request,
    MessageChannel,
    setTimeout,
    clearTimeout,
  });

  const dispatchFetch = (req: Request, clientId = 'client-1'): Promise<Response> | null => {
    let responded: Promise<Response> | Response | null = null;
    const ev = {
      request: req,
      clientId,
      respondWith: (p: Promise<Response> | Response) => {
        responded = p;
      },
    };
    for (const fn of listeners.get('fetch') ?? []) fn(ev);
    return responded ? Promise.resolve(responded) : null;
  };

  const dispatchMessage = (data: Record<string, unknown>, sourceId?: string) => {
    const source = sourceId ? { id: sourceId } : undefined;
    for (const fn of listeners.get('message') ?? []) fn({ data, source });
  };

  return { mockSelf, dispatchFetch, dispatchMessage };
}

afterEach(() => {
  runSessionCleanups();
  restoreNavigatorServiceWorker();
  vi.restoreAllMocks();
});

describe('Studio media Service Worker (/media-sw.js) and client bridge', () => {
  it('enforces exact MIME allowlist parity between mediaTypes.ts and public/media-sw.js', async () => {
    const expectedMimes = listAllowlistedStreamMimes();
    const swMimesMatch = SW_SOURCE.match(/const ALLOWED_STREAM_MIMES = new Set\(\[([\s\S]*?)\]\);/);
    expect(swMimesMatch).toBeTruthy();
    const swMimes = [...(swMimesMatch![1]!.matchAll(/'([^']+)'/g))].map((m) => m[1]!).sort();
    expect(swMimes).toEqual(expectedMimes);
  });

  it('isolates grants per clientId, deduplicates concurrent same-client grants, handles upstream network errors, and streams 206 Range responses', async () => {
    const sha = 'a'.repeat(64);
    let grantCounter = 0;
    let failUpstream = false;
    const tabRequests: Array<{ clientId: string; msg: Record<string, unknown> }> = [];

    const upstreamFetch = vi.fn(async (_url: string, init: RequestInit) => {
      if (failUpstream) throw new TypeError('Failed to fetch');
      const headers = new Headers(init.headers);
      const auth = headers.get('Authorization');
      const range = headers.get('Range');
      if (auth === 'Bearer expired-grant') {
        return new Response('expired', { status: 401 });
      }
      if (range === 'bytes=0-1') {
        return new Response(new Uint8Array([1, 2]), {
          status: 206,
          headers: {
            'Content-Type': 'application/octet-stream',
            'Content-Range': 'bytes 0-1/100',
            'Content-Length': '2',
            'Accept-Ranges': 'bytes',
          },
        });
      }
      return new Response(new Uint8Array([3, 4, 5]), {
        status: 206,
        headers: {
          'Content-Type': 'application/octet-stream',
          'Content-Range': 'bytes 2-4/100',
          'Content-Length': '3',
          'Accept-Ranges': 'bytes',
        },
      });
    });

    const { mockSelf, dispatchFetch, dispatchMessage } = createSwHarness({
      onTabMessage: (clientId, msg, port) => {
        tabRequests.push({ clientId, msg });
        const token = msg.forceRefresh
          ? `${clientId}-fresh-${++grantCounter}`
          : `${clientId}-grant-${++grantCounter}`;
        setTimeout(() => {
          port.postMessage({
            ok: true,
            grant: token,
            origin: msg.kind === 'ws' ? 'https://ws.example.org' : 'https://share.example.org',
            expiresAtMs: Date.now() + 60_000,
          });
        }, 5);
      },
      upstreamFetch,
    });

    // 1. Non-media URLs must be ignored synchronously (no respondWith).
    expect(dispatchFetch(new Request('https://studio.example.org/fed/v1/studio/bootstrap'))).toBeNull();
    expect(dispatchFetch(new Request('https://studio.example.org/threads/th-42'))).toBeNull();

    // 2. Top-level navigations and disallowed MIME types (including SVG) must return 403.
    const svgRes = await dispatchFetch(
      new Request(`https://studio.example.org/_studio_media/blob/th-42/${sha}?mime=${encodeURIComponent('image/svg+xml')}`),
    );
    expect(svgRes?.status).toBe(403);

    const htmlRes = await dispatchFetch(
      new Request(`https://studio.example.org/_studio_media/blob/th-42/${sha}?mime=${encodeURIComponent('text/html')}`),
    );
    expect(htmlRes?.status).toBe(403);

    const navReq = {
      url: `https://studio.example.org/_studio_media/blob/th-42/${sha}?mime=video%2Fmp4`,
      method: 'GET',
      mode: 'navigate',
      destination: 'document',
      headers: new Headers(),
    } as unknown as Request;
    const navRes = await dispatchFetch(navReq);
    expect(navRes?.status).toBe(403);

    // 3. Concurrent Range requests for the same client (including empty clientId resolving to client-1)
    // share ONE tab MessageChannel grant request!
    const blobUrl = `https://studio.example.org${buildMediaStreamUrl({ source: 'blob', threadId: 'th-42', sha256: sha }, 'video/mp4')}`;
    const [res1, resConcurrent] = await Promise.all([
      dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=0-1' } }), ''),
      dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=2-4' } }), 'client-1'),
    ]);
    expect(tabRequests).toHaveLength(1);
    expect(res1?.status).toBe(206);
    expect(resConcurrent?.status).toBe(206);
    expect(res1?.headers.get('Content-Type')).toBe('video/mp4');
    expect(res1?.headers.get('Content-Disposition')).toBe('inline');
    expect(res1?.headers.get('Content-Range')).toBe('bytes 0-1/100');
    expect(res1?.headers.get('Accept-Ranges')).toBe('bytes');
    expect(res1?.headers.get('Content-Security-Policy')).toBe("sandbox; default-src 'none'");
    expect(new Uint8Array(await res1!.arrayBuffer())).toEqual(new Uint8Array([1, 2]));
    expect(new Uint8Array(await resConcurrent!.arrayBuffer())).toEqual(new Uint8Array([3, 4, 5]));
    expect(mockSelf.clients.matchAll).toHaveBeenCalledTimes(1);
    expect(upstreamFetch).toHaveBeenLastCalledWith(
      `https://share.example.org/fed/v1/blobs/${sha}`,
      expect.objectContaining({ credentials: 'omit' }),
    );

    // 4. Subsequent Range scrub by client-1 reuses its cached grant without re-messaging tab.
    const res2 = await dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=2-4' } }), 'client-1');
    expect(res2?.status).toBe(206);
    expect(tabRequests).toHaveLength(1);

    // 5. Cross-navigation / second document (client-2) CANNOT reuse client-1's cached grant!
    const resClient2 = await dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=0-1' } }), 'client-2');
    expect(resClient2?.status).toBe(206);
    expect(tabRequests).toHaveLength(2);
    expect(tabRequests[1]?.clientId).toBe('client-2');

    // 6. Releasing client-1 on pagehide purges client-1's grant while preserving client-2's cached grant.
    dispatchMessage({ type: 'CHOBITS_RELEASE_CLIENT_GRANTS' }, 'client-1');
    await dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=0-1' } }), 'client-2');
    expect(tabRequests).toHaveLength(2);
    await dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=0-1' } }), 'client-1');
    expect(tabRequests).toHaveLength(3);

    // 7. Workspace media stream forwards Accept: application/octet-stream + Range.
    const wsUrl = `https://studio.example.org${buildMediaStreamUrl({ source: 'ws', threadId: 'th-42', path: 'video/clip.mp4', version: '"e1"' }, 'video/mp4')}`;
    const wsRes = await dispatchFetch(new Request(wsUrl, { headers: { Range: 'bytes=0-1' } }), 'client-1');
    expect(wsRes?.status).toBe(206);
    const lastWsCall = upstreamFetch.mock.calls.at(-1)!;
    expect(lastWsCall[0]).toBe('https://ws.example.org/fed/v1/threads/th-42/files/video/clip.mp4');
    expect(new Headers(lastWsCall[1].headers).get('Accept')).toBe('application/octet-stream');
    expect(new Headers(lastWsCall[1].headers).get('Range')).toBe('bytes=0-1');

    // 8. Upstream network failures return clean 502 Bad Gateway (no unhandled SW rejection).
    failUpstream = true;
    const errRes = await dispatchFetch(new Request(wsUrl, { headers: { Range: 'bytes=0-1' } }), 'client-1');
    expect(errRes?.status).toBe(502);
    failUpstream = false;

    // 9. Clearing all grants forces a fresh tab request on next fetch.
    dispatchMessage({ type: 'CHOBITS_CLEAR_MEDIA_GRANTS' });
    await dispatchFetch(new Request(blobUrl, { headers: { Range: 'bytes=0-1' } }), 'client-2');
    expect(tabRequests).toHaveLength(5);
  });

  it('rejects late grants across sessions even when the worker and resolver are reused', async () => {
    const { controllerPostMessage } = stubNavigatorServiceWorker(`${window.location.origin}/media-sw.js`);
    const resolve = vi.fn(async () => ({
      grant: 'previous-session',
      origin: 'https://share.example.org',
      expiresAtMs: Date.now() + 60_000,
    }));
    const postMessage = vi.fn();
    const request = {
      data: { type: 'CHOBITS_REQUEST_MEDIA_GRANT', kind: 'blob', threadId: 'th-42', target: 'a'.repeat(64) },
      ports: [{ postMessage }],
    } as unknown as MessageEvent;

    expect(isMediaServiceWorkerReady()).toBe(false);
    const stopFirst = startMediaSession(resolve);
    expect(isMediaServiceWorkerReady()).toBe(true);
    const pending = handleMediaServiceWorkerMessage(request);
    runSessionCleanups();
    expect(isMediaServiceWorkerReady()).toBe(false);
    expect(controllerPostMessage).toHaveBeenCalledWith({ type: 'CHOBITS_CLEAR_MEDIA_GRANTS' });
    const signedOut = handleMediaServiceWorkerMessage(request);
    expect(resolve).toHaveBeenCalledTimes(1);
    expect(postMessage).toHaveBeenCalledWith(expect.objectContaining({ ok: false }));

    const stopSecond = startMediaSession(resolve);
    stopFirst();
    await Promise.all([signedOut, pending]);
    expect(postMessage).toHaveBeenCalledWith(expect.objectContaining({ ok: false, status: 401 }));
    expect(postMessage).not.toHaveBeenCalledWith(expect.objectContaining({ ok: true }));
    expect(isMediaServiceWorkerReady()).toBe(true);
    stopSecond();
    expect(isMediaServiceWorkerReady()).toBe(false);
    expect(controllerPostMessage).toHaveBeenCalledWith({ type: 'CHOBITS_RELEASE_CLIENT_GRANTS' });
  });

  it('wires studioMediaGrantResolver, preserves 32 MiB OOM guard on SW error fallback, and auto-falls back for normal media', async () => {
    const sha = 'b'.repeat(64);
    const blobGrantSpy = vi.spyOn(httpClient, 'requestBlobReadGrant').mockResolvedValue({
      grant: 'share-grant-1',
      origin: 'https://share.example.org',
      expiresAtMs: Date.now() + 60_000,
    });
    const wsGrantSpy = vi.spyOn(httpClient, 'getWorkspaceReadGrant').mockResolvedValue({
      grant: 'ws-grant-1',
      origin: 'https://ws.example.org',
      expiresAtMs: Date.now() + 60_000,
    });

    startMediaSession(studioMediaGrantResolver);

    const ch1 = new MessageChannel();
    const reply1 = new Promise<Record<string, unknown>>((resolvePromise) => {
      ch1.port1.onmessage = (ev) => resolvePromise(ev.data as Record<string, unknown>);
    });
    await handleMediaServiceWorkerMessage({
      data: { type: 'CHOBITS_REQUEST_MEDIA_GRANT', kind: 'blob', threadId: 'th-42', target: sha },
      ports: [ch1.port2],
    } as unknown as MessageEvent);
    expect(await reply1).toMatchObject({ ok: true, grant: 'share-grant-1', origin: 'https://share.example.org' });
    expect(blobGrantSpy).toHaveBeenCalledWith(sha, 'th-42');

    const ch2 = new MessageChannel();
    const reply2 = new Promise<Record<string, unknown>>((resolvePromise) => {
      ch2.port1.onmessage = (ev) => resolvePromise(ev.data as Record<string, unknown>);
    });
    await handleMediaServiceWorkerMessage({
      data: { type: 'CHOBITS_REQUEST_MEDIA_GRANT', kind: 'ws', threadId: 'th-42', target: 'video/clip.mp4', forceRefresh: true },
      ports: [ch2.port2],
    } as unknown as MessageEvent);
    expect(await reply2).toMatchObject({ ok: true, grant: 'ws-grant-1', origin: 'https://ws.example.org' });
    expect(wsGrantSpy).toHaveBeenCalledWith('th-42', true);

    // Standard W3C controller detection + demo disable guard.
    const { controllerPostMessage } = stubNavigatorServiceWorker(`${window.location.origin}/media-sw.js`);
    expect(isMediaServiceWorkerReady()).toBe(true);
    const releaseDisable = acquireMediaServiceWorkerDisable();
    expect(isMediaServiceWorkerReady()).toBe(false);
    releaseDisable();
    expect(isMediaServiceWorkerReady()).toBe(true);

    // Hook behavior across oversized video (> 32 MiB), normal audio (<= 32 MiB), and SVG:
    const bigVideoLoader = vi.fn(async () => new Blob(['big-vid'], { type: 'video/mp4' }));
    const smallAudioLoader = vi.fn(async () => new Blob(['aud'], { type: 'audio/mpeg' }));
    const svgLoader = vi.fn(async () => new Blob(['<svg/>'], { type: 'image/svg+xml' }));
    let objSeq = 0;
    vi.spyOn(URL, 'createObjectURL').mockImplementation(() => `blob:fallback-${++objSeq}`);
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

    let latestBigVideo: { url: string | null; status: string; onMediaError: () => void; loadNow: () => void } | null = null;
    let latestSmallAudio: { url: string | null; status: string; onMediaError: () => void } | null = null;
    let latestSvgUrl: string | null = null;

    function Probe() {
      const bigVid = useMediaObjectUrl({
        cacheKey: `blob:th-42:${sha}:video/mp4`,
        mimeType: 'video/mp4',
        enabled: true,
        fallbackUrl: null,
        sizeBytes: AUTO_INLINE_MEDIA_MAX_BYTES * 4,
        stream: { source: 'blob', threadId: 'th-42', sha256: sha },
        loader: bigVideoLoader,
      });
      const smallAud = useMediaObjectUrl({
        cacheKey: `blob:th-42:${sha}:audio/mpeg`,
        mimeType: 'audio/mpeg',
        enabled: true,
        fallbackUrl: null,
        sizeBytes: 128 * 1024,
        stream: { source: 'blob', threadId: 'th-42', sha256: sha },
        loader: smallAudioLoader,
      });
      const svg = useMediaObjectUrl({
        cacheKey: `blob:th-42:${sha}:image/svg+xml`,
        mimeType: 'image/svg+xml',
        enabled: true,
        fallbackUrl: null,
        sizeBytes: 1024,
        stream: { source: 'blob', threadId: 'th-42', sha256: sha },
        loader: svgLoader,
      });
      latestBigVideo = bigVid;
      latestSmallAudio = smallAud;
      latestSvgUrl = svg.url;
      return null;
    }

    const el = document.createElement('div');
    document.body.appendChild(el);
    const root = createRoot(el);
    await act(async () => root.render(<Probe />));

    expect(latestBigVideo!.status).toBe('ready');
    expect(latestBigVideo!.url).toBe(`/_studio_media/blob/th-42/${sha}?mime=video%2Fmp4`);
    expect(bigVideoLoader).not.toHaveBeenCalled();

    expect(latestSmallAudio!.status).toBe('ready');
    expect(latestSmallAudio!.url).toBe(`/_studio_media/blob/th-42/${sha}?mime=audio%2Fmpeg`);
    expect(smallAudioLoader).not.toHaveBeenCalled();

    await vi.waitFor(() => {
      expect(latestSvgUrl).toMatch(/^blob:fallback-/);
    });
    expect(svgLoader).toHaveBeenCalledTimes(1);

    // 1. Oversized (> 32 MiB) SW error transitions to 'deferred' (MUST NOT buffer 128 MiB in RAM automatically).
    await act(async () => {
      latestBigVideo!.onMediaError();
    });
    expect(latestBigVideo!.status).toBe('deferred');
    expect(latestBigVideo!.url).toBeNull();
    expect(bigVideoLoader).not.toHaveBeenCalled();

    // Explicit user click (`loadNow`) loads the deferred blob.
    await act(async () => {
      latestBigVideo!.loadNow();
    });
    await vi.waitFor(() => {
      expect(latestBigVideo!.url).toMatch(/^blob:fallback-/);
    });
    expect(bigVideoLoader).toHaveBeenCalledTimes(1);

    // 2. Normal-sized (<= 32 MiB) SW error automatically falls back to direct blob loader.
    await act(async () => {
      latestSmallAudio!.onMediaError();
    });
    await vi.waitFor(() => {
      expect(latestSmallAudio!.url).toMatch(/^blob:fallback-/);
    });
    expect(smallAudioLoader).toHaveBeenCalledTimes(1);

    await act(async () => root.unmount());
    el.remove();
    runSessionCleanups();
    expect(controllerPostMessage).toHaveBeenCalledWith({ type: 'CHOBITS_CLEAR_MEDIA_GRANTS' });
  });
});
