import { describe, expect, it } from 'vitest';
import type { ThreadRunItem } from '../types/models';
import {
  computeCacheHitPct,
  tokenDistribution,
  tokenPercentage,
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

  it('uses the reported context window and handles empty or unavailable counters', () => {
    expect(tokenPercentage(0, 100)).toBe(0);
    expect(tokenPercentage(2, 3)).toBe(66.7);
    expect(tokenPercentage(5, 0)).toBeNull();
    expect(tokenPercentage(undefined, 100)).toBeNull();
    expect(tokenPercentage(-2, 5)).toBeNull();
    expect(computeCacheHitPct({ inputTokens: 0, cachedInputTokens: 0 })).toBeNull();
    expect(computeCacheHitPct({ inputTokens: 200, cachedInputTokens: 800 })).toBe(80);
    expect(computeCacheHitPct({ inputTokens: 200, cachedInputTokens: 0 })).toBe(0);
  });

  it('counts cached input and reasoning output once in each distribution', () => {
    const usage = { inputTokens: 800, cachedInputTokens: 600, outputTokens: 200, reasoningTokens: 125 };
    expect(computeCacheHitPct(usage, 'codex')).toBe(75);
    expect(tokenDistribution(usage, 'codex')).toEqual([
      { key: 'dtInputLabel', count: 800, percent: 80 },
      { key: 'runReasoningLabel', count: 125, percent: 12.5 },
      { key: 'runOtherOutput', count: 75, percent: 7.5 },
    ]);
    expect(tokenDistribution({ ...usage, inputTokens: 200 }, 'claude')).toEqual(tokenDistribution(usage, 'codex'));
    expect(tokenDistribution({ inputTokens: 1 })).toEqual([]);
    expect(tokenDistribution({ inputTokens: 0, outputTokens: 0 })).toEqual([]);
    expect(tokenDistribution({ inputTokens: 0, outputTokens: 10, reasoningTokens: 15 }))
      .toEqual([{ key: 'dtOutputLabel', count: 10, percent: 100 }]);
  });
});
