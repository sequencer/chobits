import type { ThreadPostItem } from '../types/models';

// Ordered posts can be addressed directly even when the first page starts late.
// After a gap (e.g. a fused reply), use binary search instead of a per-post map.
export function postIndex(posts: readonly ThreadPostItem[], seq: number): number {
  if (!posts.length) return -1;
  const offset = seq - posts[0]!.seq;
  if (posts[offset]?.seq === seq) return offset;
  let lo = 0, hi = Math.min(offset, posts.length - 1);
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const value = posts[mid]!.seq;
    if (seq === value) return mid;
    if (seq < value) hi = mid - 1;
    else lo = mid + 1;
  }
  return -1;
}

// Positions use one-based links, leaving zero for an absent parent/sibling.
// Keep numeric links for hidden history. Only materialize child lists on demand.
export interface ReplyTree {
  posts: readonly ThreadPostItem[];
  parent: Uint32Array;
  lastChild: Uint32Array;
  previousSibling: Uint32Array;
  degree: Uint32Array;
  counts: Uint32Array;
}

function extend(source: Uint32Array | undefined, length: number) {
  const result = new Uint32Array(length);
  if (source) result.set(source);
  return result;
}

export function buildReplyTree(
  posts: readonly ThreadPostItem[],
  extract: (body: string) => { allQuotedSeqs: number[] },
  previous?: ReplyTree,
): ReplyTree | null {
  const n = posts.length;
  // Server refreshes may edit any earlier post. Only share a verified immutable prefix.
  if (previous?.posts === posts) return previous;
  if (previous && previous.posts.length > n) previous = undefined;
  if (previous) {
    for (let i = 0; i < previous.posts.length; i++) {
      const old = previous.posts[i]!, post = posts[i]!;
      if (old === post) continue;
      // A read receipt or a re-fetched page may replace a post without
      // changing its links. Keep the new post object and share only the links.
      if (old.seq !== post.seq || old.inReplyTo !== post.inReplyTo || old.body !== post.body ||
          post.fusedIntoSeq != null || post.fusedSourceSeqs?.length) {
        previous = undefined;
        break;
      }
    }
  }
  const start = previous?.posts.length ?? 0;
  if (previous && start === n) return { ...previous, posts };
  for (let i = start; i < n; i++) {
    const post = posts[i]!;
    if ((i > 0 && post.seq <= posts[i - 1]!.seq) || post.fusedIntoSeq != null || post.fusedSourceSeqs?.length ||
        (post.inReplyTo != null && post.inReplyTo >= post.seq)) return null;
    if (post.body.includes('>') && extract(post.body).allQuotedSeqs.some((seq) => seq !== post.inReplyTo)) return null;
  }

  const parent = extend(previous?.parent, n);
  const lastChild = extend(previous?.lastChild, n);
  const previousSibling = extend(previous?.previousSibling, n);
  const degree = extend(previous?.degree, n);
  let rootRepliesOnly = !!previous && start > 0;
  for (let i = start; i < n; i++) {
    const seq = posts[i]!.inReplyTo;
    const p = seq == null ? -1 : postIndex(posts, seq);
    if (p < 0) continue;
    if (p !== 0) rootRepliesOnly = false;
    parent[i] = p + 1;
    previousSibling[i] = lastChild[p]!;
    lastChild[p] = i + 1;
    degree[p] = degree[p]! + 1;
  }

  const counts = new Uint32Array(n);
  if (previous && rootRepliesOnly) {
    // New top-level branches cannot change the counts of earlier branches.
    counts.set(previous.counts);
    for (let i = start; i < n; i++) counts[i] = parent[i] ? 2 : 1;
    if (degree[0] !== previous.degree[0]) counts[0] = degree[0] === 1 ? 2 : 1;
  } else {
    // A new fork inside a branch can change the chain of a sibling. Recompute
    // the numeric subtree sizes and depths without re-parsing any earlier post.
    countReplyChains(counts, parent, degree, lastChild);
  }
  return { posts, parent, lastChild, previousSibling, degree, counts };
}

// A chain consists of the branch subtree and its ancestors. Siblings share a
// branch until the third child. The root's own chain stops at its first fork.
export function countReplyChains(
  counts: Uint32Array, parent: Uint32Array, degree: Uint32Array, lastChild: Uint32Array,
) {
  const n = counts.length;
  counts.fill(1);
  for (let i = n - 1; i > 0; i--) {
    const p = parent[i]! - 1;
    if (p >= 0) counts[p] = counts[p]! + counts[i]!;
  }
  const depth = new Uint32Array(n);
  for (let i = 1; i < n; i++) {
    const p = parent[i]! - 1;
    if (p < 0) continue;
    depth[i] = depth[p]! + 1;
    counts[i] = p === 0 || degree[p]! >= 3 ? counts[i]! + depth[i]! : counts[p]!;
  }
  if (n) {
    counts[0] = 1;
    for (let i = 0; degree[i] === 1; i = lastChild[i]! - 1) counts[0] = counts[0]! + 1;
  }
}

export function treeChildren(tree: ReplyTree, index: number): number[] {
  const children = new Array<number>(tree.degree[index]!);
  let at = children.length;
  for (let i = tree.lastChild[index]! - 1; i >= 0; i = tree.previousSibling[i]! - 1) {
    children[--at] = tree.posts[i]!.seq;
  }
  return children;
}
