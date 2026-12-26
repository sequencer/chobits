import { matchesThreadIdentity, type AgentSpawnRequest, type ExecutionGateHold, type Thread, type ThreadEventItem, type ThreadPostItem, type ThreadRunItem } from '../types/models';
import { formatVisibleAddress, prettifyPlainTextMentions } from './identityPrettifier';

export const DEFAULT_VISIBLE_TAIL_TURNS = 8;
export const REVEAL_MORE_STEP = 6;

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

export interface ThreadStreamData {
  entries: StreamPostEntry[]; entryBySeq: Map<number, StreamPostEntry>; postsBySeq: Map<number, ThreadPostItem>;
  leadingEvents: ThreadEventItem[]; orphanRuns: ThreadRunItem[]; orphanHolds: ExecutionGateHold[];
  orphanSpawnRequests: AgentSpawnRequest[]; maxSeq: number;
  resolvedAgreementBySeq: Map<number, number>;
}

export type StreamTimelineUnit =
  | { kind: 'fold'; key: string; entries: StreamPostEntry[]; startSeq: number; endSeq: number }
  | {
      kind: 'post'; key: string; entry: StreamPostEntry; referenceRows: PostReferenceRow[];
      isAdjacentReply: boolean; isDirectSend: boolean; isDirectBeat: boolean;
      hasAdjacentReplyBelow: boolean; isFirstVisibleUnit: boolean; isSameSpeakerContinuation: boolean;
    };

export interface BuildStreamUnitsOptions {
  viewer?: string; tailKeepCount?: number; expandAll?: boolean;
  pinnedSeqs?: ReadonlySet<number>; includeAllActivity?: boolean; coalesceSameSpeaker?: boolean;
  includeFolded?: boolean;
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
  postsBySeq: ReadonlyMap<number, ThreadPostItem>,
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
  postsBySeq: ReadonlyMap<number, ThreadPostItem>,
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

export function buildThreadStreamData(
  thread: Thread,
  holds: readonly ExecutionGateHold[] = [],
  spawnRequests: readonly AgentSpawnRequest[] = [],
  options?: { includeFolded?: boolean },
): ThreadStreamData {
  const allPosts: ThreadPostItem[] = [];
  const runsBySeq = new Map<number, ThreadRunItem[]>();
  const eventsBySeq = new Map<number, ThreadEventItem[]>();
  const holdsBySeq = new Map<number, ExecutionGateHold[]>();
  const spawnReqsBySeq = new Map<number, AgentSpawnRequest[]>();
  const leadingEvents: ThreadEventItem[] = [];
  const orphanRuns: ThreadRunItem[] = [];
  const orphanHolds: ExecutionGateHold[] = [];
  const orphanSpawnRequests: AgentSpawnRequest[] = [];

  let lastPostSeq: number | null = null;
  for (const item of thread.items) {
    if (item.type === 'post') { allPosts.push(item); lastPostSeq = item.seq; }
    else if (item.type === 'run' && item.kind !== 'summary_refresh') pushToMap(runsBySeq, item.triggeredBySeq, item);
    else if (item.type === 'event') {
      if (lastPostSeq === null) leadingEvents.push(item); else pushToMap(eventsBySeq, lastPostSeq, item);
    }
  }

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
    entries,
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

export function computeIsolatedChainEntries(data: ThreadStreamData, seedSeq: number): StreamPostEntry[] {
  const seedEntry = data.entryBySeq.get(seedSeq);
  if (!seedEntry) return [];

  const included = new Set<number>();
  for (const upStack = [seedSeq]; upStack.length > 0; ) {
    const cur = upStack.pop()!;
    if (included.has(cur)) continue;
    const entry = data.entryBySeq.get(cur);
    if (!entry) continue;
    included.add(cur);
    for (const pSeq of entry.causalParentSeqs) if (!included.has(pSeq)) upStack.push(pSeq);
  }

  const rootSeq = data.entries[0]?.post.seq ?? 1;
  if (seedSeq !== rootSeq) {
    let branchRoot = seedSeq;
    const visitedClimb = new Set<number>([seedSeq]);
    while (true) {
      const pSeq = data.entryBySeq.get(branchRoot)?.post.inReplyTo;
      const parent = typeof pSeq === 'number' ? data.entryBySeq.get(pSeq) : undefined;
      if (!parent || pSeq === rootSeq || visitedClimb.has(pSeq!) || parent.causalChildSeqs.length >= 3) break;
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
    for (let cursor: StreamPostEntry | undefined = seedEntry; cursor && cursor.causalChildSeqs.length === 1; ) {
      const nextSeq = cursor.causalChildSeqs[0]!;
      if (included.has(nextSeq)) break;
      included.add(nextSeq);
      cursor = data.entryBySeq.get(nextSeq);
    }
  }
  return data.entries.filter((e) => included.has(e.post.seq));
}

export function buildStreamUnits(data: ThreadStreamData, options: BuildStreamUnitsOptions = {}): StreamTimelineUnit[] {
  const {
    viewer, tailKeepCount = DEFAULT_VISIBLE_TAIL_TURNS, expandAll = false,
    pinnedSeqs, includeAllActivity = false, coalesceSameSpeaker = true,
  } = options;
  const { entries } = data;
  if (entries.length === 0) return [];

  const mustShow = new Set<number>();
  entries.forEach(({ post, runs, holds }, idx) => {
    if (
      expandAll || entries.length <= tailKeepCount + 2 || idx === 0 || idx >= entries.length - tailKeepCount ||
      pinnedSeqs?.has(post.seq) || runs.some((r) => r.status === 'running') ||
      holds.some((h) => h.status === 'pending') || Boolean(viewer && post.unhandledMentionFor?.includes(viewer))
    ) mustShow.add(post.seq);
  });

  const rawBuckets: ({ kind: 'fold'; entries: StreamPostEntry[] } | { kind: 'post'; entry: StreamPostEntry })[] = [];
  const visibleSeqSet = new Set<number>();
  for (let i = 0; i < entries.length; ) {
    if (mustShow.has(entries[i]!.post.seq)) {
      visibleSeqSet.add(entries[i]!.post.seq);
      rawBuckets.push({ kind: 'post', entry: entries[i++]! });
    } else {
      const folded: StreamPostEntry[] = [];
      while (i < entries.length && !mustShow.has(entries[i]!.post.seq)) folded.push(entries[i++]!);
      if (folded.length === 1) { visibleSeqSet.add(folded[0]!.post.seq); rawBuckets.push({ kind: 'post', entry: folded[0]! }); }
      else rawBuckets.push({ kind: 'fold', entries: folded });
    }
  }

  const units: StreamTimelineUnit[] = [];
  rawBuckets.forEach((bucket, bIdx) => {
    if (bucket.kind === 'fold') {
      const startSeq = bucket.entries[0]!.post.seq;
      const endSeq = bucket.entries[bucket.entries.length - 1]!.post.seq;
      units.push({ kind: 'fold', key: `fold:${startSeq}-${endSeq}`, entries: bucket.entries, startSeq, endSeq });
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
