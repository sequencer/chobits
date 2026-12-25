import { describe, expect, it } from 'vitest';
import type { ThreadRunItem } from '../types/models';
import { findBlockingRun, formatEventDuration, resolveEventStatus, summarizeRunActivity } from './runStatus';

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

const waitingRun = (runId: string, extra: Partial<ThreadRunItem> = {}): ThreadRunItem => ({
  type: 'run', id: runId, runId, agent: 'a@local~1', triggeredBySeq: 1, status: 'running', deliveryStage: 'waiting',
  startedAt: '2026-12-25T00:00:00Z', duration: '0s', summary: '', events: [], ...extra,
});

describe('findBlockingRun', () => {
  it('finds a stalled summary refresh but ignores other agents, waiting and finished runs', () => {
    const waiting = waitingRun('r-wait');
    const others = [
      waitingRun('r-other', { agent: 'b@local~2', deliveryStage: 'running' }),
      waitingRun('r-wait2'),
      waitingRun('r-done', { status: 'completed', deliveryStage: undefined }),
    ];
    const stalled = waitingRun('r-stalled', { kind: 'summary_refresh', deliveryStage: 'reconciling' });
    expect(findBlockingRun([...others, stalled, waiting], waiting)).toBe(stalled);
    expect(findBlockingRun([...others, waiting], waiting)).toBeUndefined();
    expect(findBlockingRun(undefined, waiting)).toBeUndefined();
  });
});
