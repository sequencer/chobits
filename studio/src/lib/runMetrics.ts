import type { RunToolEvent, RunUsageMetrics, ThreadRunItem } from '../types/models';

export interface RunTimings {
  wallMs: number | null;
  claimLatencyMs: number | null;
  firstFrameLatencyMs: number | null;
  measuredToolMs: number | null;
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

export function runDurationMs(run: ThreadRunItem, nowMs?: number): number | null {
  const startMs = Date.parse(run.startedAt);
  let wallMs: number | null = null;
  if (run.finishedAt) {
    wallMs = safeTimestampDeltaMs(run.finishedAt, run.startedAt);
  } else if (run.status === 'running' && Number.isFinite(startMs)) {
    const ref = nowMs ?? Date.now();
    wallMs = Math.max(0, Math.round(ref - startMs));
  }
  return wallMs ?? parseDurationMsStrict(run.duration);
}

/** Computes real timings from timestamps, duration strings, and measured events. */
export function computeRunTimings(run: ThreadRunItem, nowMs?: number): RunTimings {
  const wallMs = runDurationMs(run, nowMs);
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

export function tokenPercentage(part?: number, total?: number): number | null {
  if (part == null || total == null || !Number.isFinite(part) || !Number.isFinite(total) || part < 0 || total <= 0) return null;
  return Math.round((part / total) * 1000) / 10;
}

// Codex includes cached tokens in input. Other worker counters report them separately.
export function promptTokens(usage: RunUsageMetrics, harness?: string): number | undefined {
  const { inputTokens, cachedInputTokens = 0 } = usage;
  if (inputTokens == null || inputTokens < 0 || cachedInputTokens < 0) return undefined;
  return harness === 'codex' ? inputTokens : inputTokens + cachedInputTokens;
}

export function computeCacheHitPct(usage: RunUsageMetrics, harness?: string): number | null {
  const prompt = promptTokens(usage, harness);
  if (prompt == null || usage.cachedInputTokens == null || usage.cachedInputTokens > prompt) return null;
  return tokenPercentage(usage.cachedInputTokens, prompt);
}

export function tokenDistribution(usage: RunUsageMetrics, harness?: string) {
  const input = promptTokens(usage, harness);
  const { outputTokens: output, reasoningTokens = 0 } = usage;
  if (input == null || output == null || output < 0 || !Number.isFinite(input + output) || input + output === 0) return [];
  // Only split output when the reported reasoning count fits inside it.
  const reasoning = reasoningTokens > 0 && reasoningTokens <= output ? reasoningTokens : 0;
  const parts = [
    { key: 'dtInputLabel', count: input },
    { key: 'runReasoningLabel', count: reasoning },
    { key: reasoning ? 'runOtherOutput' : 'dtOutputLabel', count: output - reasoning },
  ] as const;
  return parts.filter(({ count }) => count > 0).map((part) => ({
    ...part, percent: tokenPercentage(part.count, input + output)!,
  }));
}
