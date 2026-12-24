import { useSyncExternalStore } from 'react';
import { formatLocalTime } from '../lib/localTime';
import { registerSessionCleanup } from './sessionCleanup';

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
}

export interface DevtoolsCaptureSnapshot {
  entries: readonly DevtoolsNetworkEntry[];
  paused: boolean;
  totalRecorded: number;
}

export interface RecordHttpStartInput {
  method: string;
  url: string;
  requestHeaders?: Record<string, string>;
  requestBody?: unknown;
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
let snapshotCache: DevtoolsCaptureSnapshot = { entries: entriesState, paused: false, totalRecorded: 0 };

const nowPerf = () =>
  typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : Date.now();

function estimateBytes(value: unknown): number {
  if (value === undefined || value === null) return 0;
  if (typeof value === 'string') return value.length;
  try { return JSON.stringify(value).length; } catch { return 0; }
}

function publishSnapshot(): void {
  snapshotCache = { entries: entriesState, paused: pausedState, totalRecorded: totalRecordedCount };
  for (const listener of listeners) listener();
}

function trimEntries(list: DevtoolsNetworkEntry[]): DevtoolsNetworkEntry[] {
  let httpCount = 0, sseCount = 0;
  const kept: DevtoolsNetworkEntry[] = [];
  for (const entry of list) {
    if (entry.kind === 'fetch') { if (httpCount++ >= MAX_HTTP) continue; }
    else if (sseCount++ >= MAX_SSE) continue;
    kept.push(entry);
    if (kept.length >= MAX_TOTAL) break;
  }
  return kept;
}

function appendEntry(build: (id: number, startedAtIso: string, timeShort: string) => DevtoolsNetworkEntry): number {
  if (pausedState) return -1;
  const id = nextSeqId++;
  const startedAtIso = new Date().toISOString();
  totalRecordedCount += 1;
  entriesState = trimEntries([build(id, startedAtIso, formatLocalTime(startedAtIso, { includeMs: true })), ...entriesState]);
  publishSnapshot();
  return id;
}

function finishHttp(id: number, buildPatch: (durationMs: number | null) => Partial<DevtoolsNetworkEntry>): void {
  if (id < 0) return;
  const startedPerf = pendingHttpTimers.get(id);
  pendingHttpTimers.delete(id);
  const durationMs = startedPerf !== undefined ? Math.max(0, Math.round(nowPerf() - startedPerf)) : null;
  let found = false;
  entriesState = entriesState.map((entry) => (entry.id === id ? ((found = true), { ...entry, ...buildPatch(durationMs) }) : entry));
  if (found) publishSnapshot();
}

export function subscribeDevtoolsCapture(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function getDevtoolsCaptureSnapshot(): DevtoolsCaptureSnapshot { return snapshotCache; }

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
registerSessionCleanup(clearDevtoolsCapture);

function sanitizeRecordedPayload(value: unknown, depth = 0): unknown {
  if (depth > 6 || value === null || value === undefined || typeof value !== 'object') {
    return value;
  }
  if (Array.isArray(value)) {
    return value.map((item) => sanitizeRecordedPayload(item, depth + 1));
  }
  const src = value as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(src)) {
    if (k === 'harnessConfig' && v && typeof v === 'object') {
      const hc = v as Record<string, unknown>;
      out[k] = {
        ...hc,
        ...(hc.advanced && typeof hc.advanced === 'object'
          ? { advanced: '[redacted]' }
          : {}),
      };
    } else {
      out[k] = sanitizeRecordedPayload(v, depth + 1);
    }
  }
  return out;
}

export function recordHttpStart(input: RecordHttpStartInput): number {
  const id = appendEntry((seqId, startedAtIso, timeShort) => ({
    id: seqId, kind: 'fetch', methodOrEvent: input.method.toUpperCase(), urlOrChannel: input.url,
    status: null, statusLabel: 'pending', ok: true, durationMs: null, sizeBytes: estimateBytes(input.requestBody),
    startedAtIso, timeShort, requestHeaders: input.requestHeaders, requestBody: sanitizeRecordedPayload(input.requestBody),
  }));
  if (id >= 0) pendingHttpTimers.set(id, nowPerf());
  return id;
}

export function recordHttpSuccess(id: number, status: number, responseBody: unknown): void {
  finishHttp(id, (durationMs) => ({
    status, statusLabel: String(status), ok: status >= 200 && status < 400,
    durationMs, sizeBytes: estimateBytes(responseBody), responseBody: sanitizeRecordedPayload(responseBody),
  }));
}

export function recordHttpFailure(id: number, status: number | null, errorMessage: string): void {
  finishHttp(id, (durationMs) => ({
    status, statusLabel: status !== null ? String(status) : 'ERR', ok: false,
    durationMs, errorMessage, responseBody: { error: errorMessage },
  }));
}

export function recordSseFrame(eventType: string, rawData: string, parsedPayload: unknown): void {
  appendEntry((id, startedAtIso, timeShort) => ({
    id, kind: 'sse', methodOrEvent: eventType || 'message', urlOrChannel: '/fed/v1/studio/events',
    status: 200, statusLabel: 'SSE', ok: true, durationMs: null, sizeBytes: rawData.length,
    startedAtIso, timeShort, responseBody: sanitizeRecordedPayload(parsedPayload ?? rawData),
  }));
}

export function useDevtoolsCapture(): DevtoolsCaptureSnapshot {
  return useSyncExternalStore(subscribeDevtoolsCapture, getDevtoolsCaptureSnapshot, getDevtoolsCaptureSnapshot);
}
