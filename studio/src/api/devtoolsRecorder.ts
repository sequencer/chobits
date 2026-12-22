import { useSyncExternalStore } from 'react';
import { formatLocalTime } from '../lib/localTime';
import type { Thread } from '../types/models';

export type DevtoolsNetworkKind = 'fetch' | 'sse';

export interface DevtoolsNetworkEntry {
  id: number;
  kind: DevtoolsNetworkKind;
  methodOrEvent: string;
  urlOrChannel: string;
  status: number | null;
  statusLabel: string;
  ok: boolean;
  durationMs: number | null;
  sizeBytes: number;
  startedAtIso: string;
  timeShort: string;
  requestHeaders?: Record<string, string>;
  requestBody?: unknown;
  responseBody?: unknown;
  errorMessage?: string;
  isDemo?: boolean;
}

export interface DevtoolsCaptureSnapshot {
  entries: readonly DevtoolsNetworkEntry[];
  paused: boolean;
  totalRecorded: number;
}

const MAX_HTTP = 200;
const MAX_SSE = 300;
const MAX_TOTAL = MAX_HTTP + MAX_SSE;

let nextSeqId = 1;
let pausedState = false;
let totalRecordedCount = 0;
let entriesState: DevtoolsNetworkEntry[] = [];
const listeners = new Set<() => void>();
const pendingHttpTimers = new Map<number, number>();

let snapshotCache: DevtoolsCaptureSnapshot = {
  entries: entriesState,
  paused: pausedState,
  totalRecorded: totalRecordedCount,
};

function nowPerf(): number {
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    return performance.now();
  }
  return Date.now();
}

function formatLocalHmsMs(date = new Date()): string {
  return formatLocalTime(date.toISOString(), { includeMs: true });
}

// Do not keep a second copy of agent instructions in diagnostic exports.
function forCapture(value: unknown): unknown {
  if (!value || typeof value !== 'object') return value;
  if (Array.isArray(value)) return value.map(forCapture);
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [
    key,
    key === 'harnessConfig' || key === 'harness_config' ? '[redacted]' : forCapture(item),
  ]));
}

function estimateBytes(value: unknown): number {
  if (value === undefined || value === null) return 0;
  if (typeof value === 'string') return value.length;
  try {
    return JSON.stringify(value).length;
  } catch {
    return 0;
  }
}

function publishSnapshot() {
  snapshotCache = {
    entries: entriesState,
    paused: pausedState,
    totalRecorded: totalRecordedCount,
  };
  for (const listener of listeners) {
    listener();
  }
}

function trimEntries(list: DevtoolsNetworkEntry[]): DevtoolsNetworkEntry[] {
  let httpCount = 0;
  let sseCount = 0;
  const kept: DevtoolsNetworkEntry[] = [];
  for (const entry of list) {
    if (entry.kind === 'fetch') {
      if (httpCount >= MAX_HTTP) continue;
      httpCount += 1;
    } else {
      if (sseCount >= MAX_SSE) continue;
      sseCount += 1;
    }
    kept.push(entry);
    if (kept.length >= MAX_TOTAL) break;
  }
  return kept;
}

export function subscribeDevtoolsCapture(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getDevtoolsCaptureSnapshot(): DevtoolsCaptureSnapshot {
  return snapshotCache;
}

export function setDevtoolsCapturePaused(paused: boolean): void {
  if (pausedState === paused) return;
  pausedState = paused;
  publishSnapshot();
}

export function clearDevtoolsCapture(): void {
  entriesState = [];
  pendingHttpTimers.clear();
  publishSnapshot();
}

export interface RecordHttpStartInput {
  method: string;
  url: string;
  requestHeaders?: Record<string, string>;
  requestBody?: unknown;
}

export function recordHttpStart(input: RecordHttpStartInput): number {
  if (pausedState) return -1;
  const id = nextSeqId++;
  const now = new Date();
  pendingHttpTimers.set(id, nowPerf());
  totalRecordedCount += 1;

  const entry: DevtoolsNetworkEntry = {
    id,
    kind: 'fetch',
    methodOrEvent: input.method.toUpperCase(),
    urlOrChannel: input.url,
    status: null,
    statusLabel: 'pending',
    ok: true,
    durationMs: null,
    sizeBytes: estimateBytes(input.requestBody),
    startedAtIso: now.toISOString(),
    timeShort: formatLocalHmsMs(now),
    requestHeaders: input.requestHeaders,
    requestBody: forCapture(input.requestBody),
  };

  entriesState = trimEntries([entry, ...entriesState]);
  publishSnapshot();
  return id;
}

export function recordHttpSuccess(id: number, status: number, responseBody: unknown): void {
  if (id < 0) return;
  const startedPerf = pendingHttpTimers.get(id);
  pendingHttpTimers.delete(id);
  const durationMs =
    startedPerf !== undefined ? Math.max(0, Math.round(nowPerf() - startedPerf)) : null;

  let found = false;
  entriesState = entriesState.map((entry) => {
    if (entry.id !== id) return entry;
    found = true;
    return {
      ...entry,
      status,
      statusLabel: String(status),
      ok: status >= 200 && status < 400,
      durationMs,
      sizeBytes: estimateBytes(responseBody),
      responseBody: forCapture(responseBody),
    };
  });
  if (found) {
    publishSnapshot();
  }
}

export function recordHttpFailure(id: number, status: number | null, errorMessage: string): void {
  if (id < 0) return;
  const startedPerf = pendingHttpTimers.get(id);
  pendingHttpTimers.delete(id);
  const durationMs =
    startedPerf !== undefined ? Math.max(0, Math.round(nowPerf() - startedPerf)) : null;

  let found = false;
  entriesState = entriesState.map((entry) => {
    if (entry.id !== id) return entry;
    found = true;
    return {
      ...entry,
      status,
      statusLabel: status !== null ? String(status) : 'ERR',
      ok: false,
      durationMs,
      errorMessage,
      responseBody: { error: errorMessage },
    };
  });
  if (found) {
    publishSnapshot();
  }
}

export function recordSseFrame(eventType: string, rawData: string, parsedPayload: unknown): void {
  if (pausedState) return;
  const id = nextSeqId++;
  const now = new Date();
  totalRecordedCount += 1;

  const entry: DevtoolsNetworkEntry = {
    id,
    kind: 'sse',
    methodOrEvent: eventType || 'message',
    urlOrChannel: '/fed/v1/studio/events',
    status: 200,
    statusLabel: 'SSE',
    ok: true,
    durationMs: null,
    sizeBytes: rawData.length,
    startedAtIso: now.toISOString(),
    timeShort: formatLocalHmsMs(now),
    responseBody: parsedPayload == null
      ? (/harness_?[cC]onfig/.test(rawData) ? '[redacted]' : rawData)
      : forCapture(parsedPayload),
  };

  entriesState = trimEntries([entry, ...entriesState]);
  publishSnapshot();
}

export function useDevtoolsCapture(): DevtoolsCaptureSnapshot {
  return useSyncExternalStore(
    subscribeDevtoolsCapture,
    getDevtoolsCaptureSnapshot,
    getDevtoolsCaptureSnapshot,
  );
}

/**
 * Generates deterministic demo-tagged fetch & SSE entries when offline (`!backendConnected`)
 * and no live HTTP requests have been captured yet.
 */
export function buildDemoCaptureFallback(thread: Thread, viewer: string): DevtoolsNetworkEntry[] {
  const iso = new Date().toISOString();
  const time = formatLocalTime(iso, { includeMs: true });
  return [
    {
      id: -1,
      kind: 'fetch',
      methodOrEvent: 'GET',
      urlOrChannel: '/fed/v1/studio/bootstrap',
      status: 200,
      statusLabel: '200 (demo)',
      ok: true,
      durationMs: 14,
      sizeBytes: 4280,
      startedAtIso: iso,
      timeShort: time,
      requestHeaders: { Accept: 'application/json', 'x-misakas-actor': viewer },
      responseBody: {
        mode: 'demo-fallback',
        viewer,
        activeThreadId: thread.id,
        itemCount: thread.items.length,
      },
      isDemo: true,
    },
    {
      id: -2,
      kind: 'fetch',
      methodOrEvent: 'GET',
      urlOrChannel: `/fed/v1/threads/${encodeURIComponent(thread.id)}/workspace`,
      status: 200,
      statusLabel: '200 (demo)',
      ok: true,
      durationMs: 9,
      sizeBytes: 1840,
      startedAtIso: iso,
      timeShort: time,
      requestHeaders: { Accept: 'application/json', 'x-misakas-actor': viewer },
      responseBody: {
        threadId: thread.id,
        iid: thread.iid,
        hostSite: thread.hostSite,
        participants: thread.participants.length,
      },
      isDemo: true,
    },
    {
      id: -3,
      kind: 'sse',
      methodOrEvent: 'message',
      urlOrChannel: '/fed/v1/studio/events',
      status: 200,
      statusLabel: 'SSE (demo)',
      ok: true,
      durationMs: null,
      sizeBytes: 312,
      startedAtIso: iso,
      timeShort: time,
      responseBody: {
        type: 'studio.heartbeat',
        threadId: thread.id,
        status: thread.status,
      },
      isDemo: true,
    },
  ];
}
