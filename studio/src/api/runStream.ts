import type { ThreadRunFrame, ThreadRunItem } from '../types/models';

// Frame arrays are sorted and deduplicated on insertion. Once a gap is found,
// frameSeq is greater than index + 1 for every remaining entry.
export function contiguousFrameSeq(frames: readonly ThreadRunFrame[] = []): number {
  let lo = 0;
  let hi = frames.length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (frames[mid]!.frameSeq === mid + 1) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export function needsRunFrames(run: ThreadRunItem): boolean {
  return Boolean(run.turnId) &&
    contiguousFrameSeq(run.rawFrames) < (run.lastFrameSeq ?? 0);
}

interface FrameBatch {
  turnId?: string;
  attemptId?: string | null;
  lastFrameSeq?: number;
  frames: ThreadRunFrame[];
}

// Both sources send sorted unique ranges. A late HTTP response can overlap
// newer SSE batches, but it can't change which attempt the run is showing.
export function mergeRunFrames(run: ThreadRunItem, batch: FrameBatch): ThreadRunItem {
  if ((batch.turnId && run.turnId && batch.turnId !== run.turnId) ||
      (run.attemptId && batch.attemptId !== run.attemptId) ||
      batch.frames.length === 0) return run;

  const previous = run.rawFrames ?? [];
  const incoming = batch.frames;
  let rawFrames: ThreadRunFrame[];
  if ((previous.at(-1)?.frameSeq ?? 0) < incoming[0]!.frameSeq) {
    rawFrames = previous.concat(incoming);
  } else {
    const bySeq = new Map(previous.map((frame) => [frame.frameSeq, frame]));
    for (const frame of incoming) bySeq.set(frame.frameSeq, frame);
    rawFrames = [...bySeq.values()].sort((a, b) => a.frameSeq - b.frameSeq);
  }

  return {
    ...run,
    turnId: batch.turnId ?? run.turnId,
    attemptId: batch.attemptId ?? run.attemptId,
    deliveryStage:
      run.status === 'running' && run.deliveryStage !== 'reconciling'
        ? 'running'
        : run.deliveryStage,
    lastFrameSeq: Math.max(run.lastFrameSeq ?? 0, batch.lastFrameSeq ?? 0, rawFrames.at(-1)!.frameSeq),
    rawFrames,
  };
}

// A snapshot may finish after newer SSE messages. Checkpoint numbers are local
// to one attempt. An old attempt can have a much larger number than its successor.
export function isStaleRunUpdate(
  current: ThreadRunItem,
  next: Partial<Pick<ThreadRunItem, 'status' | 'attemptId' | 'claimedAt' | 'lastCheckpointSeq' | 'deliveryStage'>>,
): boolean {
  if (next.status === 'running' && current.status !== 'running') return true;
  // A bootstrap racing the initial enqueue may already include the claim.
  if (current.attemptId && !next.attemptId && next.deliveryStage === 'queued') return true;
  if (current.attemptId && next.attemptId && current.attemptId !== next.attemptId) {
    return Boolean(current.claimedAt && next.claimedAt &&
      Date.parse(next.claimedAt) < Date.parse(current.claimedAt));
  }
  return next.status === 'running' && next.lastCheckpointSeq != null &&
    next.lastCheckpointSeq < (current.lastCheckpointSeq ?? 0);
}
