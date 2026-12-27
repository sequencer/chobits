import type { ThreadRunFrame, ThreadRunItem } from '../types/models';

export function contiguousFrameSeq(frames: readonly ThreadRunFrame[] = []): number {
  let lo = 0, hi = frames.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (frames[mid]!.frameSeq === mid + 1) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export function needsRunFrames(run: ThreadRunItem): boolean {
  return Boolean(run.turnId) && contiguousFrameSeq(run.rawFrames) < (run.lastFrameSeq ?? 0);
}

interface FrameBatch { turnId?: string; attemptId?: string | null; lastFrameSeq?: number; frames: ThreadRunFrame[]; }

export function mergeRunFrames(run: ThreadRunItem, batch: FrameBatch): ThreadRunItem {
  if (
    (batch.turnId && run.turnId && batch.turnId !== run.turnId) ||
    (run.attemptId && batch.attemptId !== run.attemptId) ||
    batch.frames.length === 0
  ) return run;

  const prev = run.rawFrames ?? [];
  const incoming = batch.frames;
  let rawFrames: ThreadRunFrame[];
  if ((prev.at(-1)?.frameSeq ?? 0) < incoming[0]!.frameSeq) {
    rawFrames = prev.concat(incoming);
  } else {
    const bySeq = new Map(prev.map((f) => [f.frameSeq, f]));
    for (const f of incoming) bySeq.set(f.frameSeq, f);
    rawFrames = [...bySeq.values()].sort((a, b) => a.frameSeq - b.frameSeq);
  }

  return {
    ...run,
    turnId: batch.turnId ?? run.turnId,
    attemptId: batch.attemptId ?? run.attemptId,
    deliveryStage: run.status === 'running' && run.deliveryStage !== 'reconciling' ? 'running' : run.deliveryStage,
    lastFrameSeq: Math.max(run.lastFrameSeq ?? 0, batch.lastFrameSeq ?? 0, rawFrames.at(-1)!.frameSeq),
    rawFrames,
  };
}

export function isStaleRunUpdate(
  current: ThreadRunItem,
  next: Partial<Pick<ThreadRunItem, 'status' | 'attemptId' | 'claimedAt' | 'lastCheckpointSeq' | 'deliveryStage'>>,
): boolean {
  if (next.status === 'running' && current.status !== 'running') return true;
  if (current.attemptId && !next.attemptId && next.deliveryStage === 'queued') return true;
  if (current.attemptId && next.attemptId && current.attemptId !== next.attemptId) {
    return Boolean(current.claimedAt && next.claimedAt && Date.parse(next.claimedAt) < Date.parse(current.claimedAt));
  }
  return next.status === 'running' && next.lastCheckpointSeq != null && next.lastCheckpointSeq < (current.lastCheckpointSeq ?? 0);
}

// Sequences count every update. A worker can report the same tool ID
// several times as it changes state, but the UI should count one tool.
export function appendRunActivity(
  current: Pick<ThreadRunItem, 'events' | 'lastActivitySeq'>,
  firstSeq: number,
  delta: ThreadRunItem['events'],
) {
  const cursor = current.lastActivitySeq ?? current.events.length;
  if (firstSeq > cursor + 1 || firstSeq < 1) return undefined;
  const unseen = delta.slice(cursor + 1 - firstSeq);
  if (!unseen.length) return current;
  const events = current.events.slice();
  const positions = new Map(events.map((event, i) => [event.id, i]));
  for (const event of unseen) {
    const i = event.id ? positions.get(event.id) : undefined;
    if (i !== undefined) events[i] = event;
    else {
      if (event.id) positions.set(event.id, events.length);
      events.push(event);
    }
  }
  return { events, lastActivitySeq: cursor + unseen.length };
}
