import type { DemoVirtualServer, VirtualSseMessage } from './virtualServer';
import { acquireMediaServiceWorkerDisable } from '../lib/mediaServiceWorker';

const fedPathname = (rawUrl: string): string => {
  try { return new URL(rawUrl, 'http://demo.chobits.local').pathname; } catch { return rawUrl; }
};

class DemoEventSource extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSED = 2;
  readonly url: string;
  readonly withCredentials: boolean;
  readyState: number = DemoEventSource.CONNECTING;
  onopen: ((this: EventSource, ev: Event) => unknown) | null = null;
  onmessage: ((this: EventSource, ev: MessageEvent<string>) => unknown) | null = null;
  onerror: ((this: EventSource, ev: Event) => unknown) | null = null;
  private unsubscribe: (() => void) | null = null;

  constructor(server: DemoVirtualServer, url: string | URL, init?: EventSourceInit) {
    super();
    this.url = String(url);
    this.withCredentials = Boolean(init?.withCredentials);
    queueMicrotask(() => {
      if (this.readyState === DemoEventSource.CLOSED) return;
      this.readyState = DemoEventSource.OPEN;
      const openEvt = new Event('open');
      this.onopen?.call(this as unknown as EventSource, openEvt);
      this.dispatchEvent(openEvt);
    });
    this.unsubscribe = server.subscribeSse((msg: VirtualSseMessage) => {
      if (this.readyState === DemoEventSource.CLOSED) return;
      const evt = new MessageEvent<string>(msg.event, { data: msg.data, lastEventId: msg.id });
      if (msg.event === 'message') this.onmessage?.call(this as unknown as EventSource, evt);
      this.dispatchEvent(evt);
    });
  }

  close(): void {
    if (this.readyState === DemoEventSource.CLOSED) return;
    this.readyState = DemoEventSource.CLOSED;
    this.unsubscribe?.();
    this.unsubscribe = null;
  }
}

export interface InstalledDemoTransport {
  restore(): void;
}

export function installDemoTransport(
  server: DemoVirtualServer,
  options?: { latencyMs?: number },
): InstalledDemoTransport {
  const originalFetch = globalThis.fetch;
  const OriginalEventSource = globalThis.EventSource;
  const releaseSwDisable = acquireMediaServiceWorkerDisable();
  const latencyMs = options?.latencyMs ?? 12;

  const demoFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const rawUrl = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
    if (!fedPathname(rawUrl).includes('/api/v1/')) {
      if (typeof originalFetch === 'function') return originalFetch(input, init);
      throw new Error(`Unhandled non-federation fetch in demo environment: ${rawUrl}`);
    }
    if (init?.signal?.aborted) throw new DOMException('The operation was aborted.', 'AbortError');
    const method = init?.method ?? (typeof input === 'object' && !(input instanceof URL) && 'method' in input ? input.method : 'GET');
    let parsedBody: unknown;
    const reqHeaders = new Headers(
      init?.headers ?? (typeof input === 'object' && !(input instanceof URL) && 'headers' in input ? input.headers : undefined),
    );
    const reqContentType = (reqHeaders.get('Content-Type') ?? '').toLowerCase();
    if (init?.body instanceof Blob || init?.body instanceof ArrayBuffer || ArrayBuffer.isView(init?.body)) {
      parsedBody = init.body;
    } else if (typeof init?.body === 'string') {
      if (reqContentType.includes('application/octet-stream')) {
        parsedBody = init.body;
      } else if (init.body.trim()) {
        try { parsedBody = JSON.parse(init.body); } catch { parsedBody = init.body; }
      }
    }
    if (latencyMs > 0) {
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(resolve, latencyMs);
        init?.signal?.addEventListener('abort', () => { clearTimeout(timer); reject(new DOMException('The operation was aborted.', 'AbortError')); }, { once: true });
      });
    }
    const res = await server.handleRequest(method, rawUrl, parsedBody, reqHeaders);
    const responseHeaders = new Headers(res.headers);
    if (res.rawBody !== undefined) {
      const responseBody = res.rawBody instanceof Uint8Array
        ? new Uint8Array(res.rawBody)
        : res.rawBody;
      return new Response(responseBody, { status: res.status, headers: responseHeaders });
    }
    if (res.status === 204 || res.body === undefined) {
      return new Response(null, { status: res.status, headers: responseHeaders });
    }
    if (!responseHeaders.has('Content-Type')) responseHeaders.set('Content-Type', 'application/json');
    return new Response(JSON.stringify(res.body), { status: res.status, headers: responseHeaders });
  }) as typeof fetch & { __chobitsDemoFetch?: boolean };
  demoFetch.__chobitsDemoFetch = true;
  globalThis.fetch = demoFetch;

  class PatchedEventSource {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSED = 2;
    constructor(url: string | URL, init?: EventSourceInit) {
      if (!fedPathname(String(url)).endsWith('/api/v1/studio/events') && typeof OriginalEventSource === 'function') {
        return new OriginalEventSource(url, init) as unknown as PatchedEventSource;
      }
      return new DemoEventSource(server, url, init) as unknown as PatchedEventSource;
    }
  }
  globalThis.EventSource = PatchedEventSource as unknown as typeof EventSource;

  return {
    restore: () => {
      releaseSwDisable();
      globalThis.fetch = originalFetch;
      globalThis.EventSource = OriginalEventSource;
    },
  };
}
