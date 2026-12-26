import type { ExecutionGateHold, Thread, ThreadEventItem, ThreadPostItem, ThreadRunItem } from '../types/models';

export interface RedditCommentNode {
  post: ThreadPostItem; depth: number; parentSeq: number | null; children: RedditCommentNode[];
  runs: ThreadRunItem[]; events: ThreadEventItem[]; holds: ExecutionGateHold[];
  descendantCount: number; subtreeMaxSeq: number;
  subtreeHasPendingHold: boolean; subtreeHasRunningRun: boolean; defaultCollapsed: boolean;
}

export interface RedditTreeData {
  roots: RedditCommentNode[]; leadingEvents: ThreadEventItem[];
  orphanRuns: ThreadRunItem[]; orphanHolds: ExecutionGateHold[];
  postsBySeq: Map<number, ThreadPostItem>; parentBySeq: Map<number, number | null>;
  allBranchSeqs: number[]; maxSeq: number;
}

function finalizeNode(node: RedditCommentNode, depth: number, siblingMaxSeq: number, totalPosts: number): void {
  node.depth = depth;
  let descendants = 0;
  let maxSeq = node.post.seq;
  let hasPending = node.holds.some((h) => h.status === 'pending');
  let hasRunning = node.runs.some((r) => r.status === 'running');
  let maxChildSeq = 0;
  for (const c of node.children) maxChildSeq = Math.max(maxChildSeq, c.post.seq);

  let maxChildSubtreeSeq = 0;
  for (const child of node.children) {
    finalizeNode(child, depth + 1, maxChildSeq, totalPosts);
    descendants += 1 + child.descendantCount;
    maxSeq = Math.max(maxSeq, child.subtreeMaxSeq);
    maxChildSubtreeSeq = Math.max(maxChildSubtreeSeq, child.subtreeMaxSeq);
    hasPending ||= child.subtreeHasPendingHold;
    hasRunning ||= child.subtreeHasRunningRun;
  }

  node.descendantCount = descendants;
  node.subtreeMaxSeq = maxSeq;
  node.subtreeHasPendingHold = hasPending;
  node.subtreeHasRunningRun = hasRunning;

  if (node.children.length > 1 && totalPosts >= 6) {
    for (const c of node.children) {
      if (!c.subtreeHasPendingHold && c.subtreeMaxSeq < maxChildSubtreeSeq) c.defaultCollapsed = true;
    }
  }
  if (depth === 0 && totalPosts >= 10 && !hasPending && maxSeq < siblingMaxSeq) node.defaultCollapsed = true;
}

export function buildRedditCommentTree(thread: Thread, holds: ExecutionGateHold[] = []): RedditTreeData {
  const posts: ThreadPostItem[] = [];
  const runsBySeq = new Map<number, ThreadRunItem[]>();
  const eventsBySeq = new Map<number, ThreadEventItem[]>();
  const leadingEvents: ThreadEventItem[] = [];
  const orphanRuns: ThreadRunItem[] = [];
  const orphanHolds: ExecutionGateHold[] = [];

  let lastPostSeq: number | null = null;
  for (const item of thread.items) {
    if (item.type === 'post') { posts.push(item); lastPostSeq = item.seq; }
    else if (item.type === 'run') {
      const list = runsBySeq.get(item.triggeredBySeq);
      if (list) list.push(item); else runsBySeq.set(item.triggeredBySeq, [item]);
    } else if (item.type === 'event') {
      if (lastPostSeq === null) leadingEvents.push(item);
      else {
        const list = eventsBySeq.get(lastPostSeq);
        if (list) list.push(item); else eventsBySeq.set(lastPostSeq, [item]);
      }
    }
  }

  const postsBySeq = new Map<number, ThreadPostItem>();
  const nodesBySeq = new Map<number, RedditCommentNode>();
  let maxSeq = 0;
  for (const post of posts) {
    postsBySeq.set(post.seq, post);
    maxSeq = Math.max(maxSeq, post.seq);
    nodesBySeq.set(post.seq, {
      post, depth: 0, parentSeq: null, children: [],
      runs: runsBySeq.get(post.seq) ?? [], events: eventsBySeq.get(post.seq) ?? [],
      holds: [], descendantCount: 0, subtreeMaxSeq: post.seq,
      subtreeHasPendingHold: false, subtreeHasRunningRun: false, defaultCollapsed: false,
    });
  }

  for (const [seq, runs] of runsBySeq) if (!nodesBySeq.has(seq)) orphanRuns.push(...runs);
  for (const hold of holds) {
    if (hold.threadId !== thread.id) continue;
    const node = nodesBySeq.get(hold.triggerPostSeq);
    if (node) node.holds.push(hold); else orphanHolds.push(hold);
  }

  const roots: RedditCommentNode[] = [];
  const parentBySeq = new Map<number, number | null>();
  for (const post of posts) {
    const node = nodesBySeq.get(post.seq)!;
    const parentSeq = typeof post.inReplyTo === 'number' && post.inReplyTo < post.seq && nodesBySeq.has(post.inReplyTo)
      ? post.inReplyTo : null;
    node.parentSeq = parentSeq;
    parentBySeq.set(post.seq, parentSeq);
    if (parentSeq !== null) nodesBySeq.get(parentSeq)!.children.push(node); else roots.push(node);
  }

  for (const root of roots) finalizeNode(root, 0, maxSeq, posts.length);
  const allBranchSeqs = posts.filter((p) => nodesBySeq.get(p.seq)!.children.length > 0).map((p) => p.seq);
  return { roots, leadingEvents, orphanRuns, orphanHolds, postsBySeq, parentBySeq, allBranchSeqs, maxSeq };
}

export function ancestorSeqsOf(parentBySeq: Map<number, number | null>, seq: number): number[] {
  const ancestors: number[] = [];
  const visited = new Set<number>([seq]);
  for (let cur = parentBySeq.get(seq) ?? null; cur !== null && !visited.has(cur); cur = parentBySeq.get(cur) ?? null) {
    visited.add(cur);
    ancestors.push(cur);
  }
  return ancestors;
}

export function maxRelativeDepthForWidth(containerWidth: number): number {
  return containerWidth < 520 ? 3 : containerWidth < 780 ? 4 : 6;
}

export function isSeqVisibleInPage(parentBySeq: Map<number, number | null>, focusSeq: number | null, seq: number, maxRelativeDepth: number): boolean {
  const limit = Math.max(1, maxRelativeDepth);
  if (focusSeq === null) return ancestorSeqsOf(parentBySeq, seq).length <= limit;
  if (focusSeq === seq) return true;
  const idx = ancestorSeqsOf(parentBySeq, seq).indexOf(focusSeq);
  return idx !== -1 && idx + 1 <= limit;
}

export function pageRootForSeq(parentBySeq: Map<number, number | null>, seq: number, maxRelativeDepth: number): number | null {
  const step = Math.max(1, maxRelativeDepth);
  const ancestors = ancestorSeqsOf(parentBySeq, seq);
  if (ancestors.length <= step) return null;
  const chain = [...ancestors].reverse();
  chain.push(seq);
  return chain[Math.floor(ancestors.length / step) * step] ?? null;
}

export function previousLevelSeqForFocus(parentBySeq: Map<number, number | null>, focusSeq: number | null, maxRelativeDepth: number): number | null {
  if (focusSeq === null) return null;
  const step = Math.max(1, maxRelativeDepth);
  const ancestors = ancestorSeqsOf(parentBySeq, focusSeq);
  return ancestors.length <= step ? null : (ancestors[step - 1] ?? null);
}
