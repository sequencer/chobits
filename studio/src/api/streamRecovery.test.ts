import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ThreadRunItem } from '../types/models';
import { appendRunActivity, contiguousFrameSeq, isStaleRunUpdate, mergeRunFrames, needsRunFrames } from './runStream';
import { createFrameRequests, createStreamRecovery, needsSnapshot } from './streamRecovery';

function frames(...sequences: number[]) {
  return sequences.map((frameSeq) => ({ frameSeq, rawJson: String(frameSeq) }));
}

const run: ThreadRunItem = {
  id: 'r1', type: 'run', runId: 'r1', turnId: 'turn', agent: 'a', triggeredBySeq: 1,
  attemptId: 'new', status: 'running', startedAt: '2026-12-21T01:00:00Z',
  claimedAt: '2026-12-21T01:00:00Z', duration: '1s', summary: '', events: [],
  lastCheckpointSeq: 3, lastFrameSeq: 2, rawFrames: frames(1, 2),
};

describe('attempt-local frame recovery', () => {
  it('requests the missing prefix when the first live batch starts mid-stream', () => {
    expect(contiguousFrameSeq()).toBe(0);
    expect(contiguousFrameSeq(frames(8, 9))).toBe(0);
    expect(contiguousFrameSeq(frames(1, 2, 4, 5, 6, 7, 10))).toBe(2);
    expect(needsRunFrames(run)).toBe(false);
    expect(needsRunFrames({ ...run, lastFrameSeq: 3 })).toBe(true);
  });

  it('repairs a hole despite overlapping SSE and HTTP delivery in either order', () => {
    const batch = { attemptId: 'new', frames: frames(5, 6) };
    const backfill = { attemptId: 'new', frames: frames(3, 4, 5), lastFrameSeq: 5 };
    const live = mergeRunFrames(run, batch);
    expect(contiguousFrameSeq(live.rawFrames)).toBe(2);
    expect(needsRunFrames(live)).toBe(true);
    const repaired = mergeRunFrames(live, backfill);
    expect(mergeRunFrames(mergeRunFrames(run, backfill), batch)).toEqual(repaired);
    expect(repaired.rawFrames).toEqual(frames(1, 2, 3, 4, 5, 6));
    expect(repaired.lastFrameSeq).toBe(6);
    expect(needsRunFrames(repaired)).toBe(false);
  });

  it('never lets a delayed fetch reset a newer attempt or move its high watermark back', () => {
    expect(mergeRunFrames(run, { attemptId: 'old', frames: frames(1) })).toBe(run);
    expect(mergeRunFrames(run, { attemptId: 'new', turnId: 'wrong', frames: frames(3) })).toBe(run);
    expect(mergeRunFrames({ ...run, lastFrameSeq: 7 }, {
      attemptId: 'new', frames: frames(3), lastFrameSeq: 3,
    }).lastFrameSeq).toBe(7);
  });

  it('prevents stale snapshots and replayed messages from regressing a run', () => {
    expect(isStaleRunUpdate(run, { ...run, lastCheckpointSeq: 2 })).toBe(true);
    expect(isStaleRunUpdate({ ...run, status: 'completed' }, run)).toBe(true);
    expect(isStaleRunUpdate(run, { status: 'running', deliveryStage: 'queued' })).toBe(true);
    expect(isStaleRunUpdate(run, {
      ...run, attemptId: 'old', claimedAt: '2026-12-21T00:00:00Z', lastCheckpointSeq: 99,
    })).toBe(true);
    expect(isStaleRunUpdate(run, {
      ...run, attemptId: 'next', claimedAt: '2026-12-21T02:00:00Z', lastCheckpointSeq: 0,
    })).toBe(false);
  });
});

describe('SSE stream recovery', () => {
  afterEach(() => vi.useRealTimers());

  it('skips bootstrap for replay or an explicit resync notice, retaining the legacy fallback', () => {
    const prev = { bootId: 'a', currentSeq: 10 };
    expect(needsSnapshot({ ...prev, currentSeq: 12, replayFromSeq: 10 }, prev)).toBe(false);
    expect(needsSnapshot({ bootId: 'b', currentSeq: 0, resume: 'resync' }, prev)).toBe(false);
    expect(needsSnapshot({ bootId: 'b', currentSeq: 0 }, prev)).toBe(true);
    expect(needsSnapshot({ ...prev, currentSeq: 12 }, prev)).toBe(true);
  });

  function setup() {
    vi.useFakeTimers();
    const refreshThread = vi.fn(async (_id: string) => {});
    const refreshAll = vi.fn(async () => {});
    const onRestoring = vi.fn();
    const queue = createStreamRecovery({ refreshHolds: vi.fn(), refreshThread, refreshAll, onRestoring });
    return { queue, refreshThread, refreshAll, onRestoring };
  }

  it('queues a second hold refresh while the first request is in flight', async () => {
    vi.useFakeTimers();
    let release!: () => void;
    const refreshHolds = vi.fn(async () => {}).mockImplementationOnce(
      () => new Promise<void>((resolve) => { release = resolve; }),
    );
    const queue = createStreamRecovery({ refreshHolds, refreshThread: vi.fn(), refreshAll: vi.fn(), onRestoring: vi.fn() });
    queue.refreshHolds();
    await vi.advanceTimersByTimeAsync(200);
    queue.refreshHolds();
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshHolds).toHaveBeenCalledTimes(1);
    release();
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshHolds).toHaveBeenCalledTimes(2);
    queue.close();
  });

  it('merges repeated invalidations and refreshes only the affected threads', async () => {
    const { queue, refreshThread, refreshAll } = setup();
    queue.refresh('a');
    queue.refresh('a');
    queue.refresh('b');
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshThread.mock.calls).toEqual([['a'], ['b']]);
    expect(refreshAll).not.toHaveBeenCalled();
    queue.close();
  });

  it('keeps rendered state during reconnect and reconciles global permissions once', async () => {
    const { queue, refreshThread, refreshAll, onRestoring } = setup();
    queue.disconnected();
    queue.refresh('a');
    await vi.advanceTimersByTimeAsync(500);
    expect(refreshThread).not.toHaveBeenCalled();
    queue.connected();
    queue.resync(['a', 'b']);
    await vi.advanceTimersByTimeAsync(150);
    expect(refreshThread.mock.calls).toEqual([['a'], ['b']]);
    expect(onRestoring).toHaveBeenLastCalledWith(true);
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshAll).toHaveBeenCalledTimes(1);
    expect(onRestoring).toHaveBeenLastCalledWith(false);
    queue.close();
  });

  it('limits immediate thread reads and reconciles all remaining runs in one snapshot', async () => {
    const { queue, refreshThread, refreshAll } = setup();
    queue.resync(Array.from({ length: 150 }, (_, i) => String(i)));
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshThread.mock.calls).toEqual([['0'], ['1'], ['2'], ['3']]);
    expect(refreshAll).toHaveBeenCalledTimes(1);
    queue.close();
  });

  it('does not lose a trailing invalidation received during a thread refresh', async () => {
    const { queue, refreshThread, refreshAll } = setup();
    let release!: () => void;
    refreshThread.mockImplementationOnce(() => new Promise<void>((resolve) => { release = resolve; }));
    queue.refresh('a');
    await vi.advanceTimersByTimeAsync(200);
    queue.refresh('a');
    queue.refresh('a');
    await vi.advanceTimersByTimeAsync(500);
    expect(refreshThread).toHaveBeenCalledTimes(1);
    release();
    await vi.advanceTimersByTimeAsync(200);
    expect(refreshThread).toHaveBeenCalledTimes(2);
    expect(refreshAll).not.toHaveBeenCalled();
    queue.close();
  });

  it('retries transient failures and cancels pending work on close', async () => {
    const { queue, refreshAll, onRestoring } = setup();
    refreshAll.mockRejectedValueOnce(new Error('offline'));
    queue.resync([]);
    await vi.advanceTimersByTimeAsync(200);
    expect(onRestoring).toHaveBeenLastCalledWith(true);
    await vi.advanceTimersByTimeAsync(3000);
    expect(refreshAll).toHaveBeenCalledTimes(2);
    expect(onRestoring).toHaveBeenLastCalledWith(false);
    queue.refresh();
    queue.close();
    await vi.runAllTimersAsync();
    expect(refreshAll).toHaveBeenCalledTimes(2);
  });
});

describe('frame requests', () => {
  afterEach(() => vi.useRealTimers());

  it('limits concurrent requests and aborts obsolete requests on cleanup', async () => {
    const pending = createFrameRequests();
    const load = vi.fn((signal: AbortSignal) =>
      new Promise<void>((resolve) => signal.addEventListener('abort', () => resolve())));
    for (let i = 0; i < 30; i++) pending.enqueue(String(i), load);
    expect(load).toHaveBeenCalledTimes(4);
    pending.clear();
    await Promise.resolve();
    expect(load).toHaveBeenCalledTimes(4);
    expect(load.mock.calls.every(([signal]) => signal.aborted)).toBe(true);
  });

  it('deduplicates retries for the same attempt even without a new SSE message', async () => {
    vi.useFakeTimers();
    const pending = createFrameRequests();
    const load = vi.fn(async () => {}).mockRejectedValueOnce(new Error('offline'));
    pending.enqueue('turn:a', load);
    await vi.advanceTimersByTimeAsync(500);
    pending.enqueue('turn:a', load);
    expect(load).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(500);
    expect(load).toHaveBeenCalledTimes(2);
    pending.clear();
  });
});

it('settles repeated tool IDs once while tracking replay and gaps by sequence', () => {
  const start = { id: 'tool', kind: 'tool', status: 'running', time: '', detail: '', label: 'Read' } as const;
  const done = { ...start, status: 'done' } as const;
  const current = appendRunActivity({ events: [] }, 1, [start, done])!;
  expect(current).toEqual({ events: [done], lastActivitySeq: 2 });
  expect(appendRunActivity(current, 2, [done])).toBe(current);
  expect(appendRunActivity(current, 4, [start])).toBeUndefined();
  expect(appendRunActivity(current, 3, [{ ...start, id: 'next' }])!.events).toHaveLength(2);
});
