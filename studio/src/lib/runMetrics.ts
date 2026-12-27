import type { RunToolEvent, RunUsageMetrics, ThreadRunItem } from '../types/models';
import { resolveEventStatus } from './runStatus';

export interface RunTimings {
  wallMs: number | null;
  claimLatencyMs: number | null;
  firstFrameLatencyMs: number | null;
  measuredToolMs: number | null;
}

export interface RunToolSummary {
  name: string;
  count: number;
  errorCount: number;
  measuredDurationMs: number | null;
}

export interface RunEventStats {
  totalEvents: number;
  toolCount: number;
  thoughtCount: number;
  blobCount: number;
  responseCount: number;
  runningCount: number;
  errorCount: number;
  topTools: RunToolSummary[];
  topToolsByTime: (RunToolSummary & { measuredDurationMs: number })[];
}

/** Parses human duration strings (`"840ms"`, `"4.2s"`, `"1m 12s"`). Returns `null` when unparseable. */
export function parseDurationMsStrict(duration?: string): number | null {
  if (!duration) return null;
  const s = duration.trim().toLowerCase();
  if (!s) return null;
  let totalMs = 0;
  let matched = false;
  const minMatch = s.match(/(\d+(?:\.\d+)?)\s*m(?!s)/);
  const msMatch = s.match(/(\d+(?:\.\d+)?)\s*ms/);
  const secMatch = s.match(/(\d+(?:\.\d+)?)\s*s\b/);
  if (minMatch?.[1]) {
    totalMs += Number.parseFloat(minMatch[1]) * 60_000;
    matched = true;
  }
  if (msMatch?.[1]) {
    totalMs += Number.parseFloat(msMatch[1]);
    matched = true;
  }
  if (secMatch?.[1]) {
    totalMs += Number.parseFloat(secMatch[1]) * 1_000;
    matched = true;
  }
  return matched && Number.isFinite(totalMs) && totalMs >= 0 ? Math.round(totalMs) : null;
}

/** Formats milliseconds compactly (`840ms`, `4.2s`, `1m 12s`). */
export function formatDurationMs(ms: number): string {
  const n = Math.max(0, Math.round(ms));
  if (n < 1_000) return `${n}ms`;
  if (n < 60_000) return `${(n / 1_000).toFixed(1).replace(/\.0$/, '')}s`;
  const mins = Math.floor(n / 60_000);
  const remSec = Math.round((n % 60_000) / 1_000);
  return `${mins}m${remSec > 0 ? ` ${remSec}s` : ''}`;
}

export function safeTimestampDeltaMs(laterIso?: string, earlierIso?: string): number | null {
  if (!laterIso || !earlierIso) return null;
  const later = Date.parse(laterIso);
  const earlier = Date.parse(earlierIso);
  return Number.isFinite(later) && Number.isFinite(earlier) && later >= earlier
    ? Math.round(later - earlier)
    : null;
}

function isToolLikeEvent(ev: RunToolEvent): boolean {
  return ev.kind === 'tool' || ev.kind === 'blob';
}

/** Computes strictly real run timing metrics from timestamps, duration strings, and measured events. */
export function computeRunTimings(run: ThreadRunItem, nowMs?: number): RunTimings {
  const startMs = Date.parse(run.startedAt);
  let wallMs: number | null = null;
  if (run.finishedAt) {
    wallMs = safeTimestampDeltaMs(run.finishedAt, run.startedAt);
  } else if (run.status === 'running' && Number.isFinite(startMs)) {
    const ref = nowMs ?? Date.now();
    wallMs = Math.max(0, Math.round(ref - startMs));
  }
  if (wallMs === null) {
    wallMs = parseDurationMsStrict(run.duration);
  }

  const claimLatencyMs = safeTimestampDeltaMs(run.claimedAt, run.startedAt);
  const firstFrameLatencyMs = safeTimestampDeltaMs(run.rawFrames?.[0]?.createdAt, run.startedAt);

  let toolMsSum = 0;
  let sawMeasuredTool = false;
  for (const ev of run.events) {
    if (isToolLikeEvent(ev) && typeof ev.durationMs === 'number' && Number.isFinite(ev.durationMs) && ev.durationMs >= 0) {
      toolMsSum += ev.durationMs;
      sawMeasuredTool = true;
    }
  }

  return {
    wallMs,
    claimLatencyMs,
    firstFrameLatencyMs,
    measuredToolMs: sawMeasuredTool ? Math.round(toolMsSum) : null,
  };
}

/** Computes exact counts and per-tool aggregates from real `run.events`. */
export function computeRunEventStats(run: ThreadRunItem): RunEventStats {
  let toolCount = 0;
  let thoughtCount = 0;
  let blobCount = 0;
  let responseCount = 0;
  let runningCount = 0;
  let errorCount = 0;
  const toolMap = new Map<string, { count: number; errorCount: number; durSum: number; hasDur: boolean }>();

  for (const ev of run.events) {
    if (ev.kind === 'tool') toolCount += 1;
    else if (ev.kind === 'thought') thoughtCount += 1;
    else if (ev.kind === 'blob') blobCount += 1;
    else if (ev.kind === 'response') responseCount += 1;

    const status = resolveEventStatus(ev, run.status);
    if (status === 'running') runningCount += 1;
    else if (status === 'error') errorCount += 1;

    if (isToolLikeEvent(ev)) {
      const entry = toolMap.get(ev.label) ?? { count: 0, errorCount: 0, durSum: 0, hasDur: false };
      entry.count += 1;
      if (status === 'error') entry.errorCount += 1;
      if (typeof ev.durationMs === 'number' && Number.isFinite(ev.durationMs) && ev.durationMs >= 0) {
        entry.durSum += ev.durationMs;
        entry.hasDur = true;
      }
      toolMap.set(ev.label, entry);
    }
  }

  const tools: RunToolSummary[] = [...toolMap.entries()]
    .map(([name, st]) => ({
      name,
      count: st.count,
      errorCount: st.errorCount,
      measuredDurationMs: st.hasDur ? Math.round(st.durSum) : null,
    }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
  const topToolsByTime = tools
    .filter((tool): tool is RunToolSummary & { measuredDurationMs: number } => tool.measuredDurationMs !== null)
    .sort((a, b) => b.measuredDurationMs - a.measuredDurationMs)
    .slice(0, 8);

  return {
    totalEvents: run.events.length,
    toolCount,
    thoughtCount,
    blobCount,
    responseCount,
    runningCount,
    errorCount,
    topTools: tools.slice(0, 8),
    topToolsByTime,
  };
}

/** Returns cache hit percentage (`0..100`) rounded to 1 decimal, or `null` when prompt tokens are zero. */
export function computeCacheHitPct(usage: RunUsageMetrics): number | null {
  if (usage.inputTokens === undefined || usage.cachedInputTokens === undefined) return null;
  const denom = usage.inputTokens + usage.cachedInputTokens;
  if (denom <= 0) return null;
  return Math.round((usage.cachedInputTokens / denom) * 1000) / 10;
}
