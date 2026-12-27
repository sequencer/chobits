import { describe, expect, it } from 'vitest';
import type { ThreadRunItem } from '../types/models';
import {
  computeCacheHitPct,
  computeRunEventStats,
  computeRunTimings,
  formatDurationMs,
  parseDurationMsStrict,
} from './runMetrics';

function makeRun(overrides: Partial<ThreadRunItem> = {}): ThreadRunItem {
  return {
    type: 'run',
    id: 'run-1',
    runId: 'r-1',
    agent: 'codex@local',
    triggeredBySeq: 1,
    status: 'completed',
    startedAt: '2026-12-25T10:00:00.000Z',
    duration: '',
    summary: '',
    events: [],
    ...overrides,
  };
}

describe('runMetrics utilities', () => {
  it('parses duration strings strictly without fabricating fallbacks', () => {
    expect(parseDurationMsStrict('840ms')).toBe(840);
    expect(parseDurationMsStrict('4.2s')).toBe(4200);
    expect(parseDurationMsStrict('1m 12s')).toBe(72_000);
    expect(parseDurationMsStrict('running')).toBeNull();
    expect(parseDurationMsStrict('')).toBeNull();
    expect(parseDurationMsStrict(undefined)).toBeNull();
    expect(formatDurationMs(640)).toBe('640ms');
    expect(formatDurationMs(4200)).toBe('4.2s');
    expect(formatDurationMs(72_000)).toBe('1m 12s');
  });

  it('computes strictly real timings and returns null for missing measurements', () => {
    const bare = makeRun({ events: [{ time: '10:00:01', kind: 'tool', label: 'bash', detail: 'ls' }] });
    expect(computeRunTimings(bare)).toEqual({
      wallMs: null,
      claimLatencyMs: null,
      firstFrameLatencyMs: null,
      measuredToolMs: null,
    });

    const measured = makeRun({
      claimedAt: '2026-12-25T10:00:00.120Z',
      finishedAt: '2026-12-25T10:00:05.000Z',
      rawFrames: [{ frameSeq: 1, rawJson: '{}', createdAt: '2026-12-25T10:00:00.450Z' }],
      events: [
        { time: '2026-12-25T10:00:01.000Z', kind: 'tool', status: 'done', label: 'bash', detail: 'ls', durationMs: 320 },
        { time: '2026-12-25T10:00:02.000Z', kind: 'tool', status: 'error', label: 'read_file', detail: 'missing', durationMs: 80 },
      ],
    });
    expect(computeRunTimings(measured)).toEqual({
      wallMs: 5000,
      claimLatencyMs: 120,
      firstFrameLatencyMs: 450,
      measuredToolMs: 400,
    });

    const running = makeRun({ status: 'running', finishedAt: undefined });
    expect(computeRunTimings(running, Date.parse('2026-12-25T10:00:03.500Z')).wallMs).toBe(3500);
  });

  it('aggregates exact event stats, tool durations, and cache hit pct', () => {
    const run = makeRun({
      events: [
        { time: '10:00:01', kind: 'thought', status: 'done', label: 'plan', detail: '' },
        { time: '10:00:02', kind: 'tool', status: 'done', label: 'read_file', detail: 'a.ts', durationMs: 100 },
        { time: '10:00:03', kind: 'tool', status: 'error', label: 'read_file', detail: 'b.ts', durationMs: 50 },
        { time: '10:00:04', kind: 'tool', status: 'done', label: 'bash', detail: 'echo ok' },
      ],
    });
    const stats = computeRunEventStats(run);
    expect(stats.totalEvents).toBe(4);
    expect(stats.toolCount).toBe(3);
    expect(stats.thoughtCount).toBe(1);
    expect(stats.errorCount).toBe(1);
    expect(stats.topTools).toEqual([
      { name: 'read_file', count: 2, errorCount: 1, measuredDurationMs: 150 },
      { name: 'bash', count: 1, errorCount: 0, measuredDurationMs: null },
    ]);

    expect(computeCacheHitPct({ inputTokens: 0, cachedInputTokens: 0, outputTokens: 10, reasoningTokens: 0 })).toBeNull();
    expect(computeCacheHitPct({ inputTokens: 200, cachedInputTokens: 800, outputTokens: 50, reasoningTokens: 0 })).toBe(80);
  });

  it('ranks measured time across all tools even when a slow tool is rarely called', () => {
    const step = { time: '10:00:01', kind: 'tool' as const, detail: '' };
    const events = Array.from({ length: 8 }, (_, i) => ({ ...step, label: `tool-${i}`, durationMs: i }));
    const stats = computeRunEventStats(makeRun({
      events: [...events, ...events, { ...step, label: 'build', durationMs: 5000 }],
    }));
    expect(stats.topTools).toHaveLength(8);
    expect(stats.topTools.some((tool) => tool.name === 'build')).toBe(false);
    expect(stats.topToolsByTime).toHaveLength(8);
    expect(stats.topToolsByTime[0]).toMatchObject({ name: 'build', measuredDurationMs: 5000 });
  });
});
