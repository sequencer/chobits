import type { RunToolEvent, RunToolEventStatus, ThreadRunItem } from '../types/models';

export interface RunActivitySummary {
  steps: RunToolEvent[];
  toolCount: number;
  runningCount: number;
  errorCount: number;
  activeStep: RunToolEvent | null;
  activeSummary: string | null;
}

export function formatEventDuration(durationMs?: number): string | null {
  if (typeof durationMs !== 'number' || !Number.isFinite(durationMs) || durationMs < 0) {
    return null;
  }
  if (durationMs < 1000) {
    return `${Math.round(durationMs)}ms`;
  }
  const secs = durationMs / 1000;
  if (secs < 10) {
    return `${secs.toFixed(1)}s`;
  }
  if (secs < 60) {
    return `${Math.round(secs)}s`;
  }
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  return rem > 0 ? `${mins}m${rem}s` : `${mins}m`;
}

export function resolveEventStatus(
  ev: RunToolEvent,
  runStatus: ThreadRunItem['status'],
): RunToolEventStatus {
  if (ev.status === 'running' || ev.status === 'done' || ev.status === 'error') {
    if (ev.status === 'running' && runStatus !== 'running') {
      return runStatus === 'completed' ? 'done' : 'error';
    }
    return ev.status;
  }
  return runStatus === 'failed' || runStatus === 'cancelled' || runStatus === 'expired'
    ? 'error'
    : 'done';
}

export function summarizeRunActivity(run: ThreadRunItem): RunActivitySummary {
  const steps = Array.isArray(run.events) ? run.events : [];
  let toolCount = 0;
  let runningCount = 0;
  let errorCount = 0;
  let activeRunning: RunToolEvent | null = null;

  for (const ev of steps) {
    if (ev.kind === 'tool' || ev.kind === 'blob' || ev.kind === 'mail') {
      toolCount += 1;
    }
    const effectiveStatus = resolveEventStatus(ev, run.status);
    if (effectiveStatus === 'running') {
      runningCount += 1;
      activeRunning = ev;
    } else if (effectiveStatus === 'error') {
      errorCount += 1;
    }
  }

  const activeStep = activeRunning ?? (steps.length > 0 ? steps[steps.length - 1]! : null);

  let activeSummary: string | null = null;
  if (activeStep) {
    const label = activeStep.label.trim();
    const detail = activeStep.detail.trim();
    if (label && detail) {
      activeSummary = `${label}: ${detail}`;
    } else if (label) {
      activeSummary = label;
    }
  }
  if (!activeSummary && run.streamPreview && run.streamPreview.trim()) {
    activeSummary = run.streamPreview.trim();
  }

  return {
    steps,
    toolCount,
    runningCount,
    errorCount,
    activeStep,
    activeSummary,
  };
}
