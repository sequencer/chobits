import type { RunToolEvent, RunToolEventStatus, ThreadRunItem, ThreadTimelineItem } from '../types/models';

export type RunIndicatorKind =
  | 'failed'
  | 'caution-major'
  | 'caution-minor'
  | 'undefined'
  | 'succeeded'
  | 'normal'
  | 'in-progress'
  | 'incomplete'
  | 'not-started'
  | 'pending'
  | 'unknown'
  | 'informative';

export const RUN_STATUS_INDICATOR: Record<string, RunIndicatorKind> = {
  running: 'in-progress',
  completed: 'succeeded',
  failed: 'failed',
  session_lost: 'failed',
  expired: 'failed',
  cancelled: 'caution-major',
  uncertain: 'caution-major',
};

export const ACTIVITY_STATUS_INDICATOR: Record<string, RunIndicatorKind> = {
  running: 'in-progress',
  error: 'failed',
  done: 'succeeded',
};

export interface RunActivitySummary {
  steps: RunToolEvent[];
  toolCount: number;
  runningCount: number;
  errorCount: number;
  activeStep: RunToolEvent | null;
  activeSummary: string | null;
}

export function formatEventDuration(durationMs?: number): string | null {
  if (typeof durationMs !== 'number' || !Number.isFinite(durationMs) || durationMs < 0) return null;
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  const secs = durationMs / 1000;
  if (secs < 10) return `${secs.toFixed(1)}s`;
  if (secs < 60) return `${Math.round(secs)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return rem > 0 ? `${mins}m${rem}s` : `${mins}m`;
}

export function resolveEventStatus(ev: RunToolEvent, runStatus: ThreadRunItem['status']): RunToolEventStatus {
  if (ev.status === 'running' || ev.status === 'done' || ev.status === 'error') {
    return ev.status === 'running' && runStatus !== 'running' ? (runStatus === 'completed' ? 'done' : 'error') : ev.status;
  }
  return runStatus === 'failed' || runStatus === 'cancelled' || runStatus === 'expired' ? 'error' : 'done';
}

export function summarizeRunActivity(run: ThreadRunItem): RunActivitySummary {
  const steps = Array.isArray(run.events) ? run.events : [];
  let toolCount = 0, runningCount = 0, errorCount = 0;
  let activeRunning: RunToolEvent | null = null;
  for (const ev of steps) {
    if (ev.kind === 'tool' || ev.kind === 'blob') toolCount++;
    const status = resolveEventStatus(ev, run.status);
    if (status === 'running') { runningCount++; activeRunning = ev; }
    else if (status === 'error') errorCount++;
  }
  const activeStep = activeRunning ?? (steps.length > 0 ? steps[steps.length - 1]! : null);
  const label = activeStep?.label.trim() ?? '';
  const detail = activeStep?.detail.trim() ?? '';
  const activeSummary = (label && detail ? `${label}: ${detail}` : label) || run.streamPreview?.trim() || null;
  return { steps, toolCount, runningCount, errorCount, activeStep, activeSummary };
}

export function hasRunProblem(run: ThreadRunItem): boolean {
  return run.status === 'failed' || run.status === 'expired' || run.status === 'session_lost' || run.status === 'uncertain';
}

// Never use a successful tool's output (or private reasoning) as the reason a run stopped.
export function runProblemMessage(run: ThreadRunItem): string | null {
  if (!hasRunProblem(run) && run.status !== 'cancelled') return null;
  const summary = run.summary?.trim();
  let text = summary !== '[NO_REPLY]' ? summary : '';
  for (let i = run.events.length - 1; !text && i >= 0; i--) {
    const step = run.events[i]!;
    if (step.status === 'error' && step.kind === 'response') text = step.detail.trim();
  }
  return text?.replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [redacted]')
    .replace(/\b(sk-[A-Za-z0-9_-]{12,})\b/g, '[redacted]')
    .replace(/(\b(?:access_token|api[_-]?key|token|password)\s*[:=]\s*)[^\s&"']+/gi, '$1[redacted]') || null;
}

export function latestSummaryProblem(items: readonly ThreadTimelineItem[]): ThreadRunItem | undefined {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (item.type === 'run' && item.kind === 'summary_refresh') return hasRunProblem(item) ? item : undefined;
  }
  return undefined;
}
