import { describe, expect, it } from 'vitest';
import type { ThreadRunItem } from '../types/models';
import { formatEventDuration, hasRunProblem, latestSummaryProblem, resolveEventStatus, runProblemMessage, summarizeRunActivity } from './runStatus';

function makeRun(overrides: Partial<ThreadRunItem> = {}): ThreadRunItem {
  return {
    type: 'run',
    id: 'run-item-1',
    runId: 'r-1',
    agent: 'coder@local~1111',
    triggeredBySeq: 1,
    status: 'running',
    startedAt: '2026-12-17T12:00:00Z',
    duration: '3s',
    summary: '',
    events: [],
    ...overrides,
  };
}

describe('runStatus', () => {
  it('formats durations compactly', () => {
    expect(formatEventDuration(undefined)).toBeNull();
    expect(formatEventDuration(450)).toBe('450ms');
    expect(formatEventDuration(1234)).toBe('1.2s');
    expect(formatEventDuration(14_600)).toBe('15s');
    expect(formatEventDuration(75_000)).toBe('1m15s');
  });

  it('summarizes active running step and tool count from static events', () => {
    const run = makeRun({
      events: [
        {
          id: 's-1',
          time: '2026-12-17T12:00:01Z',
          kind: 'thought',
          status: 'done',
          label: 'thinking',
          detail: 'Inspecting files',
          durationMs: 420,
        },
        {
          id: 's-2',
          time: '2026-12-17T12:00:02Z',
          kind: 'tool',
          status: 'done',
          label: 'read_file',
          detail: 'src/App.tsx',
          durationMs: 85,
        },
        {
          id: 's-3',
          time: '2026-12-17T12:00:03Z',
          kind: 'tool',
          status: 'running',
          label: 'run_command',
          detail: 'cargo test',
        },
      ],
    });

    const summary = summarizeRunActivity(run);
    expect(summary.toolCount).toBe(2);
    expect(summary.runningCount).toBe(1);
    expect(summary.errorCount).toBe(0);
    expect(summary.activeStep?.id).toBe('s-3');
    expect(summary.activeSummary).toBe('run_command: cargo test');
  });

  it('settles lingering running events when parent run is terminal', () => {
    const completedRun = makeRun({
      status: 'completed',
      events: [
        {
          id: 's-1',
          time: '2026-12-17T12:00:01Z',
          kind: 'tool',
          status: 'running',
          label: 'shell',
          detail: 'npm test',
        },
      ],
    });
    expect(resolveEventStatus(completedRun.events[0]!, 'completed')).toBe('done');
    expect(resolveEventStatus(completedRun.events[0]!, 'failed')).toBe('error');
    const summary = summarizeRunActivity(completedRun);
    expect(summary.runningCount).toBe(0);
    expect(summary.toolCount).toBe(1);
  });

  it('falls back to streamPreview when events list is empty', () => {
    const run = makeRun({ streamPreview: 'Steered by @alice: check edge cases' });
    const summary = summarizeRunActivity(run);
    expect(summary.activeStep).toBeNull();
    expect(summary.activeSummary).toBe('Steered by @alice: check edge cases');
  });
});

describe('terminal run diagnostics', () => {
  const failure = makeRun({
    status: 'failed',
    summary: 'Provider declined this request',
    events: [{ kind: 'tool', label: 'shell', status: 'done', time: 't', detail: 'exit 0' }],
  });

  it('prefers the failure to a successful last step and handles no frames', () => {
    expect(runProblemMessage(failure)).toBe(failure.summary);
    expect(runProblemMessage({ ...failure, events: [] })).toBe(failure.summary);
    for (const status of ['failed', 'expired', 'session_lost', 'uncertain'] as const) {
      expect(hasRunProblem({ ...failure, status })).toBe(true);
    }
    for (const status of ['completed', 'running', 'cancelled'] as const) {
      expect(hasRunProblem({ ...failure, status })).toBe(false);
    }
    expect(runProblemMessage({ ...failure, status: 'completed' })).toBeNull();
  });

  it('falls back only to explicit response errors and masks credentials', () => {
    expect(runProblemMessage({ ...failure, summary: ' ' })).toBeNull();
    expect(runProblemMessage({
      ...failure,
      summary: '[NO_REPLY]',
      events: [
        { kind: 'response', label: 'provider', status: 'error', time: 't', detail: 'Invalid API_KEY=abcd' },
        { kind: 'thought', label: 'thinking', status: 'error', time: 't', detail: 'not an error message' },
      ],
    })).toBe('Invalid API_KEY=[redacted]');
    expect(runProblemMessage({ ...failure, summary: 'Authorization: Bearer abc.123' })).toBe('Authorization: Bearer [redacted]');
  });

  it('clears summary problems after the next refresh, independently of conversation runs', () => {
    const refresh = { ...failure, kind: 'summary_refresh' };
    expect(latestSummaryProblem([refresh, makeRun()])).toBe(refresh);
    expect(latestSummaryProblem([refresh, makeRun({ kind: 'summary_refresh', status: 'completed' })])).toBeUndefined();
  });
});
