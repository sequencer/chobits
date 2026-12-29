import { threadActivity } from './threadActivity';
import { buildReplyTree, countReplyChains, postIndex, treeChildren, type ReplyTree } from './replyTree';
import { matchesThreadIdentity, type AgentSpawnRequest, type ExecutionGateHold, type Thread, type ThreadEventItem, type ThreadPostItem, type ThreadRunItem } from '../types/models';
import { formatVisibleAddress, prettifyPlainTextMentions } from './identityPrettifier';

export const DEFAULT_VISIBLE_TAIL_TURNS = 8;
export const REVEAL_MORE_STEP = 20;
export const MAX_VISIBLE_REPLIES = 100;

// The first loaded post stays separate. Anchor paused windows by sequence so
// prepending history or receiving new posts does not move the reader.
export interface ReplyWindow {
  size: number;
  endSeq?: number;
}
export const LATEST_REPLIES: ReplyWindow = { size: DEFAULT_VISIBLE_TAIL_TURNS };

export interface ParsedQuoteRef { seq: number; author: string; excerpt: string; }
export interface ExtractedPostQuotes { stackedQuotes: ParsedQuoteRef[]; allQuotedSeqs: number[]; displayBody: string; }
export interface PostReferenceRow { seq: number; author: string; snippet: string; isExplicitQuote: boolean; isOriginCollapsed: boolean; }

export interface StreamPostEntry {
  post: ThreadPostItem; index: number; runs: ThreadRunItem[]; events: ThreadEventItem[]; holds: ExecutionGateHold[];
  spawnRequests: AgentSpawnRequest[];
  extracted: ExtractedPostQuotes; causalParentSeqs: number[]; causalChildSeqs: number[]; nonAdjacentChildSeqs: number[];
  foldedPosts: ThreadPostItem[];
  foldedParentLinkSeq?: number | null;
}

export type PostLookup = Pick<ReadonlyMap<number, ThreadPostItem>, 'get'>;

export interface ThreadStreamData {
  attention: number[];
  tree: ReplyTree | null;
  chainCounts: Uint32Array | null;
  posts: readonly ThreadPostItem[];
  entryAt(index: number): StreamPostEntry;
  entryBySeq: Pick<ReadonlyMap<number, StreamPostEntry>, 'get' | 'has'>;
  postsBySeq: PostLookup;
  leadingEvents: ThreadEventItem[]; orphanRuns: ThreadRunItem[]; orphanHolds: ExecutionGateHold[];
  orphanSpawnRequests: AgentSpawnRequest[]; maxSeq: number;
  resolvedAgreementBySeq: Map<number, number>;
}

export type StreamTimelineUnit =
  | { kind: 'fold'; key: string; count: number; startSeq: number; endSeq: number; direction: 'earlier' | 'newer' }
  | {
      kind: 'post'; key: string; entry: StreamPostEntry; chainCount: number; referenceRows: PostReferenceRow[];
      isAdjacentReply: boolean; isDirectSend: boolean; isDirectBeat: boolean;
      hasAdjacentReplyBelow: boolean; isFirstVisibleUnit: boolean; isSameSpeakerContinuation: boolean;
    };

export interface BuildStreamUnitsOptions {
  viewer?: string; window?: ReplyWindow;
  includeAllActivity?: boolean; coalesceSameSpeaker?: boolean;
}

const QUOTE_HEADER_LINE_RE = /^@([^\s()]+)\s*\(#(\d+)\)(?:\s*(?:写道|wrote))?\s*[:：]\s*(.*)$/i;
const BQ_LINE_RE = /^>(?:\s|$)/;

function pushToMap<K, V>(map: Map<K, V[]>, key: K, val: V): void {
  const list = map.get(key);
  if (list) list.push(val); else map.set(key, [val]);
}

export function parseStructuredQuoteHeader(
  unquotedFirstLine: string,
): { author: string; seq: number; inlineRemainder: string } | null {
  const m = QUOTE_HEADER_LINE_RE.exec(unquotedFirstLine.trim());
  if (!m?.[1] || !m[2]) return null;
  const seq = Number.parseInt(m[2], 10);
  return Number.isSafeInteger(seq) && seq >= 1 ? { author: m[1].trim(), seq, inlineRemainder: (m[3] ?? '').trim() } : null;
}

export function extractPlainSnippet(body: string, maxLen = 96): string {
  const lines = (body || '').replace(/\r\n/g, '\n').split('\n');
  let inFence = false;
  let chosen = '';
  for (const raw of lines) {
    const trimmed = raw.trim();
    if (trimmed.startsWith('```')) { inFence = !inFence; continue; }
    if (inFence || !trimmed || trimmed.startsWith('>')) continue;
    chosen = trimmed;
    break;
  }
  if (!chosen) chosen = lines.find((l) => l.trim().length > 0)?.replace(/^>\s?/, '').trim() ?? '';
  const cleaned = prettifyPlainTextMentions(chosen, { mode: 'name-only' }).replace(/[*_`~]/g, '').replace(/\s+/g, ' ').trim();
  return cleaned.length <= maxLen ? cleaned : `${cleaned.slice(0, Math.max(1, maxLen - 3))}...`;
}

export function formatStructuredQuoteBlock(
  item: { author: string; seq: number; excerpt: string },
  headerTemplate?: (params: { author: string; seq: number }) => string,
): string {
  const visibleAuthor = formatVisibleAddress(item.author);
  const header = headerTemplate ? headerTemplate({ author: visibleAuthor, seq: item.seq }) : `> @${visibleAuthor} (#${item.seq}) wrote:`;
  const quotedLines = item.excerpt.replace(/\r\n/g, '\n').trim().split('\n').map((l) => (l ? `> ${l}` : '>')).join('\n');
  return `${header}\n${quotedLines}`;
}

export function extractPostQuotes(body: string): ExtractedPostQuotes {
  const normalized = (body || '').replace(/\r\n/g, '\n');
  if (!normalized.trim()) return { stackedQuotes: [], allQuotedSeqs: [], displayBody: '' };

  const lines = normalized.split('\n');
  const segments: { kind: 'quote' | 'other'; raw: string; quote?: ParsedQuoteRef }[] = [];
  const allQuotedSeqs: number[] = [];
  const seenSeqs = new Set<number>();

  for (let i = 0; i < lines.length; ) {
    const line = lines[i] ?? '';
    if (line.trim() === '') { i++; continue; }
    if (line.trimStart().startsWith('```')) {
      const start = i++;
      while (i < lines.length && !(lines[i] ?? '').trimStart().startsWith('```')) i++;
      if (i < lines.length) i++;
      segments.push({ kind: 'other', raw: lines.slice(start, i).join('\n') });
    } else if (BQ_LINE_RE.test(line)) {
      const start = i;
      const bqLines: string[] = [];
      while (i < lines.length && BQ_LINE_RE.test(lines[i] ?? '')) bqLines.push((lines[i++] ?? '').replace(/^>\s?/, ''));
      const raw = lines.slice(start, i).join('\n');
      const hdr = bqLines[0] !== undefined ? parseStructuredQuoteHeader(bqLines[0]) : null;
      if (hdr) {
        const excerpt = prettifyPlainTextMentions(
          (hdr.inlineRemainder ? [hdr.inlineRemainder, ...bqLines.slice(1)] : bqLines.slice(1)).join(' '),
          { mode: 'name-only' },
        ).replace(/\s+/g, ' ').trim();
        if (!seenSeqs.has(hdr.seq)) { seenSeqs.add(hdr.seq); allQuotedSeqs.push(hdr.seq); }
        segments.push({ kind: 'quote', raw, quote: { seq: hdr.seq, author: hdr.author, excerpt: excerpt || `#${hdr.seq}` } });
      } else segments.push({ kind: 'other', raw });
    } else {
      const start = i++;
      while (i < lines.length && (lines[i] ?? '').trim() !== '' && !(lines[i] ?? '').trimStart().startsWith('```') && !BQ_LINE_RE.test(lines[i] ?? '')) i++;
      segments.push({ kind: 'other', raw: lines.slice(start, i).join('\n') });
    }
  }

  let leading = 0;
  while (leading < segments.length && segments[leading]?.kind === 'quote') leading++;
  const tail = segments.slice(leading);
  return leading > 0 && tail.length > 0 && !tail.some((s) => s.kind === 'quote')
    ? { stackedQuotes: segments.slice(0, leading).map((s) => s.quote!), allQuotedSeqs, displayBody: tail.map((s) => s.raw).join('\n\n') }
    : { stackedQuotes: [], allQuotedSeqs, displayBody: normalized };
}

/** Resolves nested folds transitively to the latest active agreement post seq. */
export function resolveLatestAgreementSeq(
  seq: number,
  postsBySeq: PostLookup,
): number | null {
  const start = postsBySeq.get(seq);
  if (!start || start.fusedIntoSeq == null) return null;
  const visited = new Set<number>([seq]);
  let cur: number | undefined = start.fusedIntoSeq;
  let last = cur;
  while (cur != null && !visited.has(cur)) {
    visited.add(cur);
    last = cur;
    const nextPost = postsBySeq.get(cur);
    if (!nextPost || nextPost.fusedIntoSeq == null) break;
    cur = nextPost.fusedIntoSeq;
  }
  return last ?? null;
}

/** Validates whether selectedSeqs (>=2) form a single contiguous or ordered reply chain with no sibling branches. */
export function isValidFuseReplyChain(
  selectedSeqs: readonly number[],
  postsBySeq: PostLookup,
): { valid: boolean; orderedSeqs: number[]; rootParentSeq: number | null; reason?: string } {
  const unique = Array.from(new Set(selectedSeqs)).sort((a, b) => a - b);
  if (unique.length < 2) {
    return { valid: false, orderedSeqs: unique, rootParentSeq: null, reason: 'min_two' };
  }
  for (const seq of unique) {
    const p = postsBySeq.get(seq);
    if (!p) return { valid: false, orderedSeqs: unique, rootParentSeq: null, reason: 'missing_post' };
    if (p.fusedIntoSeq != null) return { valid: false, orderedSeqs: unique, rootParentSeq: null, reason: 'already_folded' };
  }
  const selectedSet = new Set(unique);
  const isAncestorInThread = (ancestorSeq: number, descendantSeq: number): boolean => {
    const visited = new Set<number>([descendantSeq]);
    let cur = postsBySeq.get(descendantSeq)?.inReplyTo ?? null;
    while (cur != null && !visited.has(cur)) {
      if (cur === ancestorSeq) return true;
      visited.add(cur);
      cur = postsBySeq.get(cur)?.inReplyTo ?? null;
    }
    return false;
  };
  for (let i = 1; i < unique.length; i++) {
    const prev = unique[i - 1]!;
    const curr = unique[i]!;
    if (!isAncestorInThread(prev, curr)) {
      return { valid: false, orderedSeqs: unique, rootParentSeq: null, reason: 'branch_conflict' };
    }
  }
  const firstPost = postsBySeq.get(unique[0]!);
  const rootParent = firstPost?.inReplyTo ?? null;
  // Ensure no two selected posts are siblings (already guaranteed by strict ancestor chain above)
  void selectedSet;
  return { valid: true, orderedSeqs: unique, rootParentSeq: rootParent };
}

/**
 * Computes the maximal linear, active (unfolded) reply chain passing through `seedSeq`.
 * Walks up `inReplyTo` through active ancestors and walks down while there is a unique active direct child.
 */
export function computeFusibleReplyChain(
  seedSeq: number,
  data: Pick<ThreadStreamData, 'posts' | 'postsBySeq'>,
): number[] {
  const seed = data.postsBySeq.get(seedSeq);
  if (!seed || seed.fusedIntoSeq != null) return [];

  const ancestors: number[] = [];
  const visitedUp = new Set<number>([seedSeq]);
  let curParent = seed.inReplyTo ?? null;
  while (curParent != null && !visitedUp.has(curParent)) {
    const parent = data.postsBySeq.get(curParent);
    if (!parent || parent.fusedIntoSeq != null) break;
    visitedUp.add(curParent);
    ancestors.push(curParent);
    curParent = parent.inReplyTo ?? null;
  }
  ancestors.reverse();

  const childrenByParent = new Map<number, number[]>();
  for (const post of data.posts) {
    if (post.fusedIntoSeq != null || post.inReplyTo == null) continue;
    const list = childrenByParent.get(post.inReplyTo);
    if (list) list.push(post.seq);
    else childrenByParent.set(post.inReplyTo, [post.seq]);
  }

  const descendants: number[] = [];
  const visitedDown = new Set<number>([...ancestors, seedSeq]);
  let tip = seedSeq;
  while (true) {
    const nextChildren = (childrenByParent.get(tip) ?? []).filter((seq) => !visitedDown.has(seq));
    if (nextChildren.length !== 1) break;
    const next = nextChildren[0]!;
    visitedDown.add(next);
    descendants.push(next);
    tip = next;
  }

  return [...ancestors, seedSeq, ...descendants];
}

/** Checks whether toggling `candidateSeq` into `selectedSeqs` remains on one valid reply chain. */
export function isPostCompatibleWithFuseSelection(
  candidateSeq: number,
  selectedSeqs: readonly number[],
  postsBySeq: PostLookup,
): boolean {
  const candidate = postsBySeq.get(candidateSeq);
  if (!candidate || candidate.fusedIntoSeq != null) return false;
  if (selectedSeqs.length === 0 || selectedSeqs.includes(candidateSeq)) return true;
  return isValidFuseReplyChain([...selectedSeqs, candidateSeq], postsBySeq).valid;
}

/**
 * Resolves a dragged or Shift-clicked sweep of post sequences against reply-chain rules.
 * When the anchor and swept endpoint share a valid reply chain, interleaved off-branch posts are skipped.
 */
export function resolveDragFuseSelection(
  anchorSeq: number | null,
  sweptSeqs: readonly number[],
  postsBySeq: PostLookup,
): { seqs: number[]; skippedOffBranch: number } {
  const sorted = Array.from(new Set(sweptSeqs))
    .filter((seq) => {
      const p = postsBySeq.get(seq);
      return Boolean(p && p.fusedIntoSeq == null);
    })
    .sort((a, b) => a - b);

  if (sorted.length < 2 || anchorSeq == null || isValidFuseReplyChain(sorted, postsBySeq).valid) {
    return { seqs: sorted, skippedOffBranch: 0 };
  }

  const first = sorted[0]!;
  const last = sorted[sorted.length - 1]!;
  const endSeq = anchorSeq === first
    ? last
    : anchorSeq === last
      ? first
      : Math.abs(last - anchorSeq) >= Math.abs(anchorSeq - first) ? last : first;

  if (endSeq !== anchorSeq && isValidFuseReplyChain([anchorSeq, endSeq], postsBySeq).valid) {
    const lo = Math.min(anchorSeq, endSeq);
    const hi = Math.max(anchorSeq, endSeq);
    const filtered = sorted.filter(
      (s) => s === lo || s === hi || isValidFuseReplyChain([lo, s, hi], postsBySeq).valid,
    );
    return { seqs: filtered, skippedOffBranch: sorted.length - filtered.length };
  }

  return { seqs: sorted, skippedOffBranch: 0 };
}

/** Finds the longest subset of active `selectedSeqs` lying on a single reply chain (min 2 posts). */
export function findBestFuseChainSubset(
  selectedSeqs: readonly number[],
  postsBySeq: PostLookup,
): number[] {
  const sorted = Array.from(new Set(selectedSeqs))
    .filter((seq) => {
      const p = postsBySeq.get(seq);
      return Boolean(p && p.fusedIntoSeq == null);
    })
    .sort((a, b) => a - b);
  if (sorted.length < 2) return [];

  const n = sorted.length;
  const dpLen = new Array<number>(n).fill(1);
  const prevIdx = new Array<number>(n).fill(-1);
  const startSeq = sorted.slice();

  let bestIdx = 0;
  for (let i = 0; i < n; i++) {
    const curr = sorted[i]!;
    for (let j = 0; j < i; j++) {
      const prev = sorted[j]!;
      if (!isValidFuseReplyChain([prev, curr], postsBySeq).valid) continue;
      const candidateLen = dpLen[j]! + 1;
      if (
        candidateLen > dpLen[i]! ||
        (candidateLen === dpLen[i]! && startSeq[j]! < startSeq[i]!)
      ) {
        dpLen[i] = candidateLen;
        prevIdx[i] = j;
        startSeq[i] = startSeq[j]!;
      }
    }
    if (
      dpLen[i]! > dpLen[bestIdx]! ||
      (dpLen[i]! === dpLen[bestIdx]! && startSeq[i]! < startSeq[bestIdx]!)
    ) {
      bestIdx = i;
    }
  }

  if (dpLen[bestIdx]! < 2) return [];
  const chain: number[] = [];
  for (let cur = bestIdx; cur >= 0; cur = prevIdx[cur]!) {
    chain.push(sorted[cur]!);
  }
  chain.reverse();
  return chain;
}

// Keep one previous tree per mounted timeline. Never mutate a published tree:
// React may still be rendering an older snapshot.
export function createThreadStreamBuilder() {
  let previous: ReplyTree | undefined;
  return (thread: Thread, holds: readonly ExecutionGateHold[], requests: readonly AgentSpawnRequest[], includeFolded: boolean) => {
    const data = buildThreadStreamData(thread, holds, requests, { includeFolded, previous });
    previous = data.tree ?? undefined;
    return data;
  };
}

export function buildThreadStreamData(
  thread: Thread,
  holds: readonly ExecutionGateHold[] = [],
  spawnRequests: readonly AgentSpawnRequest[] = [],
  options?: { includeFolded?: boolean; previous?: ReplyTree },
): ThreadStreamData {
  const activity = threadActivity(thread.items);
  const onlyPosts = activity.postCount === thread.items.length;
  const allPosts = onlyPosts ? thread.items as ThreadPostItem[] : [];
  const mentionIndexes: number[] = [];
  const runsBySeq = new Map<number, ThreadRunItem[]>();
  const eventsBySeq = new Map<number, ThreadEventItem[]>();
  const holdsBySeq = new Map<number, ExecutionGateHold[]>();
  const spawnReqsBySeq = new Map<number, AgentSpawnRequest[]>();
  const leadingEvents: ThreadEventItem[] = [];
  const orphanRuns: ThreadRunItem[] = [];
  const orphanHolds: ExecutionGateHold[] = [];
  const orphanSpawnRequests: AgentSpawnRequest[] = [];

  if (onlyPosts) {
    for (const i of activity.flagged) if (allPosts[i]!.unhandledMentionFor?.length) mentionIndexes.push(i);
  } else {
    let lastPostSeq: number | null = null;
    for (const item of thread.items) {
      if (item.type === 'post') {
        if (item.unhandledMentionFor?.length) mentionIndexes.push(allPosts.length);
        allPosts.push(item);
        lastPostSeq = item.seq;
      } else if (item.type === 'run' && item.kind !== 'summary_refresh') {
        pushToMap(runsBySeq, item.triggeredBySeq, item);
      } else if (item.type === 'event') {
        if (lastPostSeq === null) leadingEvents.push(item); else pushToMap(eventsBySeq, lastPostSeq, item);
      }
    }
  }

  const tree = buildReplyTree(allPosts, extractPostQuotes, options?.previous);
  if (tree) {
    const posts = tree.posts;
    const attention = new Set(mentionIndexes);
    for (const [seq, runs] of runsBySeq) {
      const index = postIndex(posts, seq);
      if (index < 0) orphanRuns.push(...runs);
      else if (runs.some((r) => r.status === 'running')) attention.add(index);
    }
    for (const hold of holds) {
      if (!matchesThreadIdentity(thread, hold)) continue;
      const index = postIndex(posts, hold.triggerPostSeq);
      if (index < 0) orphanHolds.push(hold);
      else {
        pushToMap(holdsBySeq, hold.triggerPostSeq, hold);
        if (hold.status === 'pending') attention.add(index);
      }
    }
    for (const req of spawnRequests) {
      if (!matchesThreadIdentity(thread, req)) continue;
      if (req.triggeredBySeq == null || postIndex(posts, req.triggeredBySeq) < 0) orphanSpawnRequests.push(req);
      else pushToMap(spawnReqsBySeq, req.triggeredBySeq, req);
    }

    // Only build rich rows for a visible post or a requested chain. The root
    // may have millions of children, so even its links are resolved lazily.
    const entryAt = (index: number): StreamPostEntry => {
      const post = posts[index]!;
      const parent = tree.parent[index]! - 1;
      let children: number[] | undefined, downstream: number[] | undefined;
      return {
        index, post, extracted: extractPostQuotes(post.body),
        runs: runsBySeq.get(post.seq) ?? [], events: eventsBySeq.get(post.seq) ?? [],
        holds: holdsBySeq.get(post.seq) ?? [], spawnRequests: spawnReqsBySeq.get(post.seq) ?? [],
        foldedPosts: [], causalParentSeqs: parent < 0 ? [] : [posts[parent]!.seq],
        get causalChildSeqs() { return children ??= treeChildren(tree, index); },
        get nonAdjacentChildSeqs() {
          const all = this.causalChildSeqs;
          return downstream ??= all.length && posts[index + 1]?.seq === all[0] ? all.slice(1) : all;
        },
      };
    };
    return {
      posts, tree, entryAt, attention: [...attention].sort((a, b) => a - b), chainCounts: tree.counts,
      entryBySeq: {
        get(seq) { const index = postIndex(posts, seq); return index < 0 ? undefined : entryAt(index); },
        has(seq) { return postIndex(posts, seq) >= 0; },
      },
      postsBySeq: { get: (seq) => posts[postIndex(posts, seq)] },
      leadingEvents, orphanRuns, orphanHolds, orphanSpawnRequests,
      maxSeq: posts.at(-1)?.seq ?? 0, resolvedAgreementBySeq: new Map(),
    };
  }

  // Cross-post quotations, fused agreements and unordered history need the
  // full graph, including links redirected through folded source posts.
  const postsBySeq = new Map<number, ThreadPostItem>();
  const foldedSeqSet = new Set<number>();
  let maxSeq = 0;
  for (const p of allPosts) {
    postsBySeq.set(p.seq, p);
    maxSeq = Math.max(maxSeq, p.seq);
    if (p.fusedIntoSeq != null) foldedSeqSet.add(p.seq);
  }
  const resolvedAgreementBySeq = new Map<number, number>();
  for (const seq of foldedSeqSet) {
    const resolved = resolveLatestAgreementSeq(seq, postsBySeq);
    if (resolved != null) resolvedAgreementBySeq.set(seq, resolved);
  }
  const posts = options?.includeFolded ? allPosts : allPosts.filter((p) => p.fusedIntoSeq == null);
  const activeSeqSet = new Set(posts.map((p) => p.seq));
  for (const [seq, runs] of runsBySeq) {
    if (activeSeqSet.has(seq)) continue;
    if (foldedSeqSet.has(seq)) {
      for (const r of runs) if (r.status === 'running') orphanRuns.push(r);
    } else {
      orphanRuns.push(...runs);
    }
  }
  for (const hold of holds) {
    if (!matchesThreadIdentity(thread, hold)) continue;
    if (activeSeqSet.has(hold.triggerPostSeq)) pushToMap(holdsBySeq, hold.triggerPostSeq, hold);
    else if (!foldedSeqSet.has(hold.triggerPostSeq) || hold.status === 'pending') orphanHolds.push(hold);
  }
  for (const req of spawnRequests) {
    if (!matchesThreadIdentity(thread, req)) continue;
    if (req.triggeredBySeq != null && activeSeqSet.has(req.triggeredBySeq)) pushToMap(spawnReqsBySeq, req.triggeredBySeq, req);
    else if (req.triggeredBySeq == null || !foldedSeqSet.has(req.triggeredBySeq) || req.status === 'pending') orphanSpawnRequests.push(req);
  }

  const entries: StreamPostEntry[] = [];
  const attention: number[] = [];
  const entryBySeq = new Map<number, StreamPostEntry>();
  posts.forEach((post, index) => {
    const extracted = extractPostQuotes(post.body);
    const parentSet = new Set<number>();
    let foldedParentLinkSeq: number | null = null;
    if (typeof post.inReplyTo === 'number' && post.inReplyTo < post.seq) {
      if (activeSeqSet.has(post.inReplyTo)) {
        parentSet.add(post.inReplyTo);
      } else if (foldedSeqSet.has(post.inReplyTo)) {
        // Preserve parent link while attaching under the active agreement that supersedes it.
        foldedParentLinkSeq = post.inReplyTo;
        const resolved = resolvedAgreementBySeq.get(post.inReplyTo);
        if (resolved != null && activeSeqSet.has(resolved) && resolved !== post.seq) {
          parentSet.add(resolved);
        }
      }
    }
    for (const qSeq of extracted.allQuotedSeqs) {
      if (qSeq < post.seq) {
        if (activeSeqSet.has(qSeq)) parentSet.add(qSeq);
        else if (foldedSeqSet.has(qSeq)) {
          const resolved = resolvedAgreementBySeq.get(qSeq);
          if (resolved != null && activeSeqSet.has(resolved) && resolved !== post.seq) parentSet.add(resolved);
        }
      }
    }
    const foldedPosts = (post.fusedSourceSeqs ?? [])
      .map((s) => postsBySeq.get(s))
      .filter((p): p is ThreadPostItem => Boolean(p))
      .sort((a, b) => a.seq - b.seq);
    const entry: StreamPostEntry = {
      post, index, runs: runsBySeq.get(post.seq) ?? [], events: eventsBySeq.get(post.seq) ?? [],
      holds: holdsBySeq.get(post.seq) ?? [], spawnRequests: spawnReqsBySeq.get(post.seq) ?? [], extracted,
      causalParentSeqs: Array.from(parentSet), causalChildSeqs: [], nonAdjacentChildSeqs: [], foldedPosts,
      ...(foldedParentLinkSeq != null ? { foldedParentLinkSeq } : {}),
    };
    if (post.unhandledMentionFor?.length || entry.runs.some((r) => r.status === 'running') ||
        entry.holds.some((h) => h.status === 'pending')) attention.push(index);
    entries.push(entry);
    entryBySeq.set(post.seq, entry);
  });

  for (const entry of entries) {
    for (const pSeq of entry.causalParentSeqs) {
      const parent = entryBySeq.get(pSeq);
      if (!parent) continue;
      parent.causalChildSeqs.push(entry.post.seq);
      if (entry.index !== parent.index + 1) parent.nonAdjacentChildSeqs.push(entry.post.seq);
    }
  }

  return {
    posts, tree: null, entryAt: (index) => entries[index]!,
    attention,
    chainCounts: buildTreeChainCounts(entries, entryBySeq),
    entryBySeq,
    postsBySeq,
    leadingEvents,
    orphanRuns,
    orphanHolds,
    orphanSpawnRequests,
    maxSeq,
    resolvedAgreementBySeq,
  };
}

// A graph containing quotes can still be a simple tree. Verify that every
// edge agrees with inReplyTo before using subtree sizes for the chain badges.
function buildTreeChainCounts(entries: StreamPostEntry[], bySeq: Map<number, StreamPostEntry>): Uint32Array | null {
  const n = entries.length;
  const parents = new Uint32Array(n), degree = new Uint32Array(n), lastChild = new Uint32Array(n);
  for (let i = 0; i < n; i++) {
    const { post, causalParentSeqs } = entries[i]!;
    const parent = post.inReplyTo == null ? undefined : bySeq.get(post.inReplyTo);
    if (causalParentSeqs.length !== (parent ? 1 : 0) ||
        (parent && (parent.index >= i || causalParentSeqs[0] !== parent.post.seq))) return null;
    if (parent) {
      parents[i] = parent.index + 1;
      degree[parent.index] = degree[parent.index]! + 1;
      lastChild[parent.index] = i + 1;
    }
  }
  const counts = new Uint32Array(n);
  countReplyChains(counts, parents, degree, lastChild);
  return counts;
}

function isolatedChainSeqs(data: ThreadStreamData, seedEntry: StreamPostEntry): Set<number> {
  const seedSeq = seedEntry.post.seq;

  const included = new Set<number>();
  for (const upStack = [seedSeq]; upStack.length > 0; ) {
    const cur = upStack.pop()!;
    if (included.has(cur)) continue;
    const entry = data.entryBySeq.get(cur);
    if (!entry) continue;
    included.add(cur);
    for (const pSeq of entry.causalParentSeqs) if (!included.has(pSeq)) upStack.push(pSeq);
  }

  const rootSeq = data.posts[0]?.seq ?? 1;
  if (seedSeq !== rootSeq) {
    let branchRoot = seedSeq;
    const visitedClimb = new Set<number>([seedSeq]);
    while (true) {
      const pSeq = data.entryBySeq.get(branchRoot)?.post.inReplyTo;
      const parent = typeof pSeq === 'number' ? data.entryBySeq.get(pSeq) : undefined;
      if (!parent || pSeq === rootSeq || visitedClimb.has(pSeq!) || (data.tree?.degree[parent.index] ?? parent.causalChildSeqs.length) >= 3) break;
      visitedClimb.add(pSeq!);
      branchRoot = pSeq!;
    }
    const visitedDown = new Set<number>();
    for (const downStack = [branchRoot]; downStack.length > 0; ) {
      const cur = downStack.pop()!;
      if (visitedDown.has(cur)) continue;
      visitedDown.add(cur);
      included.add(cur);
      for (const cSeq of data.entryBySeq.get(cur)?.causalChildSeqs ?? []) if (!visitedDown.has(cSeq)) downStack.push(cSeq);
    }
  } else {
    for (let cursor: StreamPostEntry | undefined = seedEntry; cursor && (data.tree?.degree[cursor.index] ?? cursor.causalChildSeqs.length) === 1; ) {
      const nextSeq = cursor.causalChildSeqs[0]!;
      if (included.has(nextSeq)) break;
      included.add(nextSeq);
      cursor = data.entryBySeq.get(nextSeq);
    }
  }
  return included;
}

export function computeIsolatedChainEntries(data: ThreadStreamData, seedSeq: number): StreamPostEntry[] {
  const seed = data.entryBySeq.get(seedSeq);
  if (!seed) return [];
  const included = isolatedChainSeqs(data, seed);
  return [...included].map((seq) => data.entryBySeq.get(seq)!).sort((a, b) => a.index - b.index);
}

export function chainCountFor(data: ThreadStreamData, entry: StreamPostEntry): number {
  return data.chainCounts?.[entry.index] ?? isolatedChainSeqs(data, entry).size;
}

export function replyRange(data: ThreadStreamData, window: ReplyWindow) {
  const { posts } = data;
  const endSeq = window.endSeq;
  const anchor = endSeq == null ? undefined : data.entryBySeq.get(endSeq)
    ?? data.entryBySeq.get(data.resolvedAgreementBySeq.get(endSeq) ?? endSeq);
  const end = anchor ? anchor.index + 1 : posts.length;
  const start = Math.max(1, end - Math.min(window.size, MAX_VISIBLE_REPLIES));
  return { start, end, newer: posts.length - end };
}

export function moveReplyWindow(
  data: ThreadStreamData, window: ReplyWindow, direction: 'earlier' | 'newer',
): ReplyWindow {
  const range = replyRange(data, window);
  const start = direction === 'earlier' ? Math.max(1, range.start - REVEAL_MORE_STEP) : range.start;
  const end = direction === 'earlier'
    ? Math.min(range.end, start + MAX_VISIBLE_REPLIES)
    : Math.min(data.posts.length, range.end + REVEAL_MORE_STEP);
  return { size: Math.min(MAX_VISIBLE_REPLIES, end - start), endSeq: data.posts[end - 1]?.seq };
}

export function windowAroundPost(data: ThreadStreamData, seq: number): ReplyWindow {
  const index = data.entryBySeq.get(seq)?.index;
  if (index == null || index === 0) return LATEST_REPLIES;
  const size = REVEAL_MORE_STEP;
  const end = Math.min(data.posts.length, Math.max(1 + size, index + Math.ceil(size / 2)));
  return { size, endSeq: data.posts[end - 1]?.seq };
}

export function buildStreamUnits(data: ThreadStreamData, options: BuildStreamUnitsOptions = {}): StreamTimelineUnit[] {
  const { viewer, window = LATEST_REPLIES, includeAllActivity = false, coalesceSameSpeaker = true } = options;
  const { posts } = data;
  if (posts.length === 0) return [];

  const { start, end } = replyRange(data, window);
  const indexes = new Set([0]);
  for (let i = start; i < end; i++) indexes.add(i);
  // Surface live activity and pending decisions where space permits. Do not
  // let a backlog of mentions turn into an unbounded collection of pins.
  for (let i = data.attention.length - 1; i >= 0 && indexes.size <= MAX_VISIBLE_REPLIES; i--) {
    const index = data.attention[i]!;
    if (index >= start) continue;
    const { post, runs, holds } = data.entryAt(index);
    if (runs.some((r) => r.status === 'running') || holds.some((h) => h.status === 'pending') ||
        (viewer && post.unhandledMentionFor?.includes(viewer))) indexes.add(index);
  }

  // Describe gaps by their bounds. Never copy the hidden history into a fold.
  type Fold = Extract<StreamTimelineUnit, { kind: 'fold' }>;
  const rawBuckets: (Fold | { kind: 'post'; entry: StreamPostEntry })[] = [];
  const visibleSeqSet = new Set<number>();
  let cursor = 0;
  for (const index of [...indexes].sort((a, b) => a - b).concat(posts.length)) {
    if (cursor < index) {
      const direction = cursor >= end ? 'newer' : 'earlier';
      const startSeq = posts[cursor]!.seq;
      const endSeq = posts[index - 1]!.seq;
      rawBuckets.push({ kind: 'fold', key: `fold:${direction}:${startSeq}`, count: index - cursor, startSeq, endSeq, direction });
    }
    if (index === posts.length) break;
    const entry = data.entryAt(index);
    visibleSeqSet.add(entry.post.seq);
    rawBuckets.push({ kind: 'post', entry });
    cursor = index + 1;
  }

  const units: StreamTimelineUnit[] = [];
  rawBuckets.forEach((bucket, bIdx) => {
    if (bucket.kind === 'fold') {
      units.push(bucket);
      return;
    }
    const { entry } = bucket;
    const { post, extracted } = entry;
    const prevBucket = bIdx > 0 ? rawBuckets[bIdx - 1] : undefined;
    const prevEntry = prevBucket?.kind === 'post' ? prevBucket.entry : null;
    const referenceRows: PostReferenceRow[] = [];

    if (extracted.stackedQuotes.length > 0) {
      for (const q of extracted.stackedQuotes) {
        referenceRows.push({
          seq: q.seq, author: data.postsBySeq.get(q.seq)?.author ?? q.author, snippet: q.excerpt,
          isExplicitQuote: true, isOriginCollapsed: !visibleSeqSet.has(q.seq),
        });
      }
    } else if (typeof post.inReplyTo === 'number' && post.inReplyTo !== (prevEntry?.post.seq ?? null)) {
      const parentPost = data.postsBySeq.get(post.inReplyTo);
      if (parentPost) {
        referenceRows.push({
          seq: parentPost.seq, author: parentPost.author,
          snippet: extractPlainSnippet(data.entryBySeq.get(parentPost.seq)?.extracted.displayBody || parentPost.body, 88),
          isExplicitQuote: false, isOriginCollapsed: !visibleSeqSet.has(parentPost.seq),
        });
      }
    }

    const prevHadSub = Boolean(
      prevEntry && (prevEntry.holds.length > 0 || (includeAllActivity
        ? prevEntry.runs.length > 0 || prevEntry.events.length > 0
        : prevEntry.runs.some((r) => r.status === 'running'))),
    );
    const isRef = referenceRows.length > 0;
    const isAdj = prevEntry !== null && !isRef && post.inReplyTo === prevEntry.post.seq;
    const isDirect = post.inReplyTo === null;
    const isSame = Boolean(
      coalesceSameSpeaker && prevEntry !== null && !isRef &&
      (isAdj || (prevEntry.post.inReplyTo === null && isDirect)) &&
      prevEntry.post.author === post.author && !prevHadSub,
    );

    units.push({
      kind: 'post', key: `post:${post.id}`, entry, referenceRows,
      chainCount: chainCountFor(data, entry),
      isAdjacentReply: isAdj, isDirectSend: isDirect, isDirectBeat: !isRef && !isAdj && !isSame,
      hasAdjacentReplyBelow: false, isFirstVisibleUnit: bIdx === 0 || prevBucket?.kind === 'fold',
      isSameSpeakerContinuation: isSame,
    });
  });

  for (let uIdx = 1; uIdx < units.length; uIdx++) {
    const nxt = units[uIdx]!;
    if (nxt.kind === 'post' && nxt.isAdjacentReply && !nxt.isSameSpeakerContinuation) {
      for (let back = uIdx - 1; back >= 0; back--) {
        const prevUnit = units[back]!;
        if (prevUnit.kind !== 'post') break;
        prevUnit.hasAdjacentReplyBelow = true;
        if (!prevUnit.isSameSpeakerContinuation) break;
      }
    }
  }
  return units;
}
