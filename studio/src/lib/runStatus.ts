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

/** The admitted run holding `run`'s agent in the same thread. Includes summary refreshes, which the message stream hides. */
export function findBlockingRun(items: readonly ThreadTimelineItem[] | undefined, run: ThreadRunItem): ThreadRunItem | undefined {
  return items?.find((it): it is ThreadRunItem =>
    it.type === 'run' && it.runId !== run.runId && it.agent === run.agent && it.status === 'running'
    && it.deliveryStage !== undefined && it.deliveryStage !== 'waiting');
}

export function summarizeRunActivity(run: ThreadRunItem): RunActivitySummary {
  const steps = Array.isArray(run.events) ? run.events : [];
  let toolCount = 0, runningCount = 0, errorCount = 0;
  let activeRunning: RunToolEvent | null = null;
  for (const ev of steps) {
    if (ev.kind === 'tool' || ev.kind === 'blob' || ev.kind === 'mail') toolCount++;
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
