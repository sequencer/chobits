import type { Thread } from '../types/models';

type InitialThreadLanding =
  | { kind: 'wait' }
  | { kind: 'skip' }
  | { kind: 'latest' }
  | { kind: 'post'; seq: number };

export function computeUnreadContextScrollTop(elTop: number, clientHeight: number): number {
  const context = Math.min(120, Math.max(72, Math.round(clientHeight * 0.16)));
  return Math.max(0, Math.round(elTop - context));
}

// Only the server knows the viewer's first unread across every page, after
// accounting for silent posts, their own replies, and individual receipts.
export function resolveInitialThreadLanding(
  thread: Pick<Thread, 'detailLoaded' | 'readUpToSeq' | 'firstUnreadSeq' | 'unreadCount'>,
  hasPosts: boolean,
  hasExplicitTarget: boolean,
): InitialThreadLanding {
  if (hasExplicitTarget) return { kind: 'skip' };
  if (thread.detailLoaded === false || !hasPosts) return { kind: 'wait' };
  const read = thread.readUpToSeq ?? 0;
  const first = thread.firstUnreadSeq;
  if (read > 0 && first != null && first > read && thread.unreadCount !== 0) {
    return { kind: 'post', seq: first };
  }
  return { kind: 'latest' };
}
