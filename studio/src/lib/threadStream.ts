import type {
  MailGateHold,
  Thread,
  ThreadEventItem,
  ThreadPostItem,
  ThreadRunItem,
} from '../types/models';
import { formatVisibleAddress, prettifyPlainTextMentions } from './identityPrettifier';

export const DEFAULT_VISIBLE_TAIL_TURNS = 8;
export const REVEAL_MORE_STEP = 6;

export interface ParsedQuoteRef {
  seq: number;
  author: string;
  excerpt: string;
}

export interface ExtractedPostQuotes {
  /** Leading contiguous quote blocks promoted to Under-Avatar Reference Elbows (`╭─` / `├─`). */
  stackedQuotes: ParsedQuoteRef[];
  /** All `#seq` IDs referenced via structured quote blocks anywhere in `post.body`. */
  allQuotedSeqs: number[];
  /** Markdown body to render below header (with promoted leading stacked quotes removed). */
  displayBody: string;
}

export interface PostReferenceRow {
  seq: number;
  author: string;
  snippet: string;
  isExplicitQuote: boolean;
  isOriginCollapsed: boolean;
}

export interface StreamPostEntry {
  post: ThreadPostItem;
  index: number;
  runs: ThreadRunItem[];
  events: ThreadEventItem[];
  holds: MailGateHold[];
  extracted: ExtractedPostQuotes;
  causalParentSeqs: number[];
  causalChildSeqs: number[];
  nonAdjacentChildSeqs: number[];
}

export interface ThreadStreamData {
  entries: StreamPostEntry[];
  entryBySeq: Map<number, StreamPostEntry>;
  postsBySeq: Map<number, ThreadPostItem>;
  leadingEvents: ThreadEventItem[];
  orphanRuns: ThreadRunItem[];
  orphanHolds: MailGateHold[];
  maxSeq: number;
}

export type StreamTimelineUnit =
  | {
      kind: 'fold';
      key: string;
      entries: StreamPostEntry[];
      startSeq: number;
      endSeq: number;
    }
  | {
      kind: 'post';
      key: string;
      entry: StreamPostEntry;
      referenceRows: PostReferenceRow[];
      isAdjacentReply: boolean;
      isDirectSend: boolean;
      isDirectBeat: boolean;
      hasAdjacentReplyBelow: boolean;
      isFirstVisibleUnit: boolean;
      isSameSpeakerContinuation: boolean;
    };

/**
 * Matches a structured Chobits quote header line inside a markdown blockquote (after stripping `> `):
 * e.g. `@codex-5.3@laptop (#2) wrote:` or `@codex-5.3@laptop (#2) 写道：` or `@alice (#9): excerpt`
 */
const QUOTE_HEADER_LINE_RE =
  /^@([^\s()]+)\s*\(#(\d+)\)(?:\s*(?:写道|wrote))?\s*[:：]\s*(.*)$/i;

export function parseStructuredQuoteHeader(
  unquotedFirstLine: string,
): { author: string; seq: number; inlineRemainder: string } | null {
  const m = QUOTE_HEADER_LINE_RE.exec(unquotedFirstLine.trim());
  if (!m || !m[1] || !m[2]) return null;
  const seq = Number.parseInt(m[2], 10);
  if (!Number.isSafeInteger(seq) || seq < 1) return null;
  return {
    author: m[1].trim(),
    seq,
    inlineRemainder: (m[3] ?? '').trim(),
  };
}

/**
 * Extracts a clean 1-line plain-text snippet from markdown prose (skipping code fences and blockquotes).
 */
export function extractPlainSnippet(body: string, maxLen = 96): string {
  const lines = (body || '').replace(/\r\n/g, '\n').split('\n');
  let inFence = false;
  let chosen = '';
  for (const raw of lines) {
    const trimmed = raw.trim();
    if (trimmed.startsWith('```')) {
      inFence = !inFence;
      continue;
    }
    if (inFence || !trimmed || trimmed.startsWith('>')) continue;
    chosen = trimmed;
    break;
  }
  if (!chosen) {
    chosen = lines.find((l) => l.trim().length > 0)?.replace(/^>\s?/, '').trim() ?? '';
  }
  const cleaned = prettifyPlainTextMentions(chosen, { mode: 'name-only' })
    .replace(/[*_`~]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (cleaned.length <= maxLen) return cleaned;
  return `${cleaned.slice(0, Math.max(1, maxLen - 3))}...`;
}

/**
 * Formats a structured Markdown blockquote for wire persistence and inline point-by-point quoting.
 */
export function formatStructuredQuoteBlock(
  item: { author: string; seq: number; excerpt: string },
  headerTemplate?: (params: { author: string; seq: number }) => string,
): string {
  const visibleAuthor = formatVisibleAddress(item.author);
  const header = headerTemplate
    ? headerTemplate({ author: visibleAuthor, seq: item.seq })
    : `> @${visibleAuthor} (#${item.seq}) wrote:`;
  const quotedLines = item.excerpt
    .replace(/\r\n/g, '\n')
    .trim()
    .split('\n')
    .map((line) => (line.length > 0 ? `> ${line}` : '>'))
    .join('\n');
  return `${header}\n${quotedLines}`;
}

interface TopLevelSegment {
  kind: 'quote' | 'other';
  raw: string;
  quote?: ParsedQuoteRef;
}

/**
 * Splits `post.body` into top-level segments (respecting fenced code blocks) to distinguish:
 * - Leading contiguous quote blocks followed only by non-quote prose -> `stackedQuotes` (promoted to `╭─ / ├─` elbows)
 * - Interleaved point-by-point quote blocks (`Quote 1 -> Reply 1 -> Quote 2 -> Reply 2`) -> kept inline in `displayBody`
 */
export function extractPostQuotes(body: string): ExtractedPostQuotes {
  const normalized = (body || '').replace(/\r\n/g, '\n');
  if (!normalized.trim()) {
    return { stackedQuotes: [], allQuotedSeqs: [], displayBody: '' };
  }

  const lines = normalized.split('\n');
  const segments: TopLevelSegment[] = [];
  const allQuotedSeqs: number[] = [];
  const seenSeqs = new Set<number>();

  let i = 0;
  while (i < lines.length) {
    const line = lines[i] ?? '';

    // Skip blank separator lines between segments while preserving them inside `other` reconstruction
    if (line.trim() === '') {
      i++;
      continue;
    }

    // Fenced code block
    if (line.trimStart().startsWith('```')) {
      const start = i;
      i++;
      while (i < lines.length && !(lines[i] ?? '').trimStart().startsWith('```')) {
        i++;
      }
      if (i < lines.length) i++;
      segments.push({ kind: 'other', raw: lines.slice(start, i).join('\n') });
      continue;
    }

    // Blockquote segment
    if (/^>(?:\s|$)/.test(line)) {
      const start = i;
      const bqLines: string[] = [];
      while (i < lines.length && /^>(?:\s|$)/.test(lines[i] ?? '')) {
        bqLines.push((lines[i] ?? '').replace(/^>\s?/, ''));
        i++;
      }
      const rawBlock = lines.slice(start, i).join('\n');
      const parsedHdr = bqLines[0] !== undefined ? parseStructuredQuoteHeader(bqLines[0]) : null;
      if (parsedHdr) {
        const excerptParts = [
          ...(parsedHdr.inlineRemainder ? [parsedHdr.inlineRemainder] : []),
          ...bqLines.slice(1),
        ];
        const excerptClean = prettifyPlainTextMentions(excerptParts.join(' '), {
          mode: 'name-only',
        })
          .replace(/\s+/g, ' ')
          .trim();
        if (!seenSeqs.has(parsedHdr.seq)) {
          seenSeqs.add(parsedHdr.seq);
          allQuotedSeqs.push(parsedHdr.seq);
        }
        segments.push({
          kind: 'quote',
          raw: rawBlock,
          quote: {
            seq: parsedHdr.seq,
            author: parsedHdr.author,
            excerpt: excerptClean || `#${parsedHdr.seq}`,
          },
        });
      } else {
        segments.push({ kind: 'other', raw: rawBlock });
      }
      continue;
    }

    // Non-blockquote prose / list / table chunk up to next blank line, blockquote, or fence
    const start = i;
    i++;
    while (
      i < lines.length &&
      (lines[i] ?? '').trim() !== '' &&
      !(lines[i] ?? '').trimStart().startsWith('```') &&
      !/^>(?:\s|$)/.test(lines[i] ?? '')
    ) {
      i++;
    }
    segments.push({ kind: 'other', raw: lines.slice(start, i).join('\n') });
  }

  let leadingQuoteCount = 0;
  while (
    leadingQuoteCount < segments.length &&
    segments[leadingQuoteCount]?.kind === 'quote'
  ) {
    leadingQuoteCount++;
  }

  const tailSegments = segments.slice(leadingQuoteCount);
  const hasLaterStructuredQuotes = tailSegments.some((s) => s.kind === 'quote');

  // Promote leading contiguous quotes to Under-Avatar Elbows ONLY when there are no later point-by-point inline quotes
  // and there is actual reply prose following the leading quote(s).
  if (leadingQuoteCount > 0 && !hasLaterStructuredQuotes && tailSegments.length > 0) {
    const stackedQuotes = segments
      .slice(0, leadingQuoteCount)
      .map((s) => s.quote!)
      .filter(Boolean);
    const displayBody = tailSegments.map((s) => s.raw).join('\n\n');
    return {
      stackedQuotes,
      allQuotedSeqs,
      displayBody,
    };
  }

  return {
    stackedQuotes: [],
    allQuotedSeqs,
    displayBody: normalized,
  };
}

/**
 * Builds the flat chronological stream index + causal parent/child graph (including multi-quote references).
 */
export function buildThreadStreamData(
  thread: Thread,
  holds: readonly MailGateHold[] = [],
): ThreadStreamData {
  const posts: ThreadPostItem[] = [];
  const runsBySeq = new Map<number, ThreadRunItem[]>();
  const orphanRuns: ThreadRunItem[] = [];
  const eventsBySeq = new Map<number, ThreadEventItem[]>();
  const leadingEvents: ThreadEventItem[] = [];
  const holdsBySeq = new Map<number, MailGateHold[]>();
  const orphanHolds: MailGateHold[] = [];

  let lastSeenPostSeq: number | null = null;
  for (const item of thread.items) {
    if (item.type === 'post') {
      posts.push(item);
      lastSeenPostSeq = item.seq;
    } else if (item.type === 'run') {
      if (item.kind === 'summary_refresh') {
        continue;
      }
      const list = runsBySeq.get(item.triggeredBySeq) ?? [];
      list.push(item);
      runsBySeq.set(item.triggeredBySeq, list);
    } else if (item.type === 'event') {
      if (lastSeenPostSeq === null) {
        leadingEvents.push(item);
      } else {
        const list = eventsBySeq.get(lastSeenPostSeq) ?? [];
        list.push(item);
        eventsBySeq.set(lastSeenPostSeq, list);
      }
    }
  }

  const postsBySeq = new Map<number, ThreadPostItem>();
  let maxSeq = 0;
  for (const p of posts) {
    postsBySeq.set(p.seq, p);
    maxSeq = Math.max(maxSeq, p.seq);
  }

  for (const [seq, runs] of runsBySeq.entries()) {
    if (!postsBySeq.has(seq)) {
      orphanRuns.push(...runs);
    }
  }

  for (const hold of holds) {
    if (hold.threadId !== thread.id) continue;
    if (postsBySeq.has(hold.triggeredBySeq)) {
      const list = holdsBySeq.get(hold.triggeredBySeq) ?? [];
      list.push(hold);
      holdsBySeq.set(hold.triggeredBySeq, list);
    } else {
      orphanHolds.push(hold);
    }
  }

  const entries: StreamPostEntry[] = [];
  const entryBySeq = new Map<number, StreamPostEntry>();

  posts.forEach((post, index) => {
    const extracted = extractPostQuotes(post.body);
    const parentSet = new Set<number>();
    if (
      typeof post.inReplyTo === 'number' &&
      post.inReplyTo < post.seq &&
      postsBySeq.has(post.inReplyTo)
    ) {
      parentSet.add(post.inReplyTo);
    }
    for (const qSeq of extracted.allQuotedSeqs) {
      if (qSeq < post.seq && postsBySeq.has(qSeq)) {
        parentSet.add(qSeq);
      }
    }

    const entry: StreamPostEntry = {
      post,
      index,
      runs: runsBySeq.get(post.seq) ?? [],
      events: eventsBySeq.get(post.seq) ?? [],
      holds: holdsBySeq.get(post.seq) ?? [],
      extracted,
      causalParentSeqs: Array.from(parentSet),
      causalChildSeqs: [],
      nonAdjacentChildSeqs: [],
    };
    entries.push(entry);
    entryBySeq.set(post.seq, entry);
  });

  // Populate forward causal children and non-adjacent later references
  for (const entry of entries) {
    for (const pSeq of entry.causalParentSeqs) {
      const parentEntry = entryBySeq.get(pSeq);
      if (!parentEntry) continue;
      parentEntry.causalChildSeqs.push(entry.post.seq);
      if (entry.index !== parentEntry.index + 1) {
        parentEntry.nonAdjacentChildSeqs.push(entry.post.seq);
      }
    }
  }

  return {
    entries,
    entryBySeq,
    postsBySeq,
    leadingEvents,
    orphanRuns,
    orphanHolds,
    maxSeq,
  };
}

/**
 * Extracts the chronologically ordered causal reply chain containing `seedSeq`
 * for the Standalone Popup Thread viewer (`Ancestors(seedSeq) ∪ BranchDescendants(seedSeq)`).
 */
export function computeIsolatedChainEntries(
  data: ThreadStreamData,
  seedSeq: number,
): StreamPostEntry[] {
  const seedEntry = data.entryBySeq.get(seedSeq);
  if (!seedEntry) return [];

  const included = new Set<number>();

  // 1. Walk up all causal parents (both `inReplyTo` and structured quotes) to root(s)
  const upStack: number[] = [seedSeq];
  while (upStack.length > 0) {
    const cur = upStack.pop()!;
    if (included.has(cur)) continue;
    const entry = data.entryBySeq.get(cur);
    if (!entry) continue;
    included.add(cur);
    for (const pSeq of entry.causalParentSeqs) {
      if (!included.has(pSeq)) {
        upStack.push(pSeq);
      }
    }
  }

  // 2. Climb from `seedSeq` along primary `inReplyTo` up to the branch root
  //    (stopping before root #1 or any multi-way fan-out node with >= 3 children)
  //    so clicking any intermediate turn opens that entire branch conversation.
  const firstEntry = data.entries[0];
  const rootSeq = firstEntry?.post.seq ?? 1;
  if (seedSeq !== rootSeq) {
    let branchRoot = seedSeq;
    const visitedClimb = new Set<number>([seedSeq]);
    while (true) {
      const curEntry = data.entryBySeq.get(branchRoot);
      const pSeq = curEntry?.post.inReplyTo;
      if (typeof pSeq !== 'number' || pSeq === rootSeq || visitedClimb.has(pSeq)) {
        break;
      }
      const parentEntry = data.entryBySeq.get(pSeq);
      if (!parentEntry || parentEntry.causalChildSeqs.length >= 3) {
        break;
      }
      visitedClimb.add(pSeq);
      branchRoot = pSeq;
    }

    const downStack: number[] = [branchRoot];
    const visitedDown = new Set<number>();
    while (downStack.length > 0) {
      const cur = downStack.pop()!;
      if (visitedDown.has(cur)) continue;
      visitedDown.add(cur);
      included.add(cur);
      const entry = data.entryBySeq.get(cur);
      if (!entry) continue;
      for (const cSeq of entry.causalChildSeqs) {
        if (!visitedDown.has(cSeq)) {
          downStack.push(cSeq);
        }
      }
    }
  } else {
    // When opening chain directly on root #1, include direct unary trunk until fan-out
    let cursor: StreamPostEntry | undefined = seedEntry;
    while (cursor && cursor.causalChildSeqs.length === 1) {
      const nextChildSeq: number = cursor.causalChildSeqs[0]!;
      if (included.has(nextChildSeq)) break;
      included.add(nextChildSeq);
      cursor = data.entryBySeq.get(nextChildSeq);
    }
  }

  return data.entries.filter((e) => included.has(e.post.seq));
}

export interface BuildStreamUnitsOptions {
  viewer?: string;
  tailKeepCount?: number;
  expandAll?: boolean;
  pinnedSeqs?: ReadonlySet<number>;
  includeAllActivity?: boolean;
  coalesceSameSpeaker?: boolean;
}

/**
 * Partitions chronological entries into visible chromeless turns and borderless middle folds,
 * computing Discord-style same-speaker coalescing and reference-only under-avatar elbows.
 */
export function buildStreamUnits(
  data: ThreadStreamData,
  options: BuildStreamUnitsOptions = {},
): StreamTimelineUnit[] {
  const {
    viewer,
    tailKeepCount = DEFAULT_VISIBLE_TAIL_TURNS,
    expandAll = false,
    pinnedSeqs,
    includeAllActivity = false,
    coalesceSameSpeaker = true,
  } = options;

  const entries = data.entries;
  if (entries.length === 0) return [];

  const mustShow = new Set<number>();
  entries.forEach((entry, idx) => {
    const { post, runs, holds } = entry;
    if (expandAll || entries.length <= tailKeepCount + 2) {
      mustShow.add(post.seq);
      return;
    }
    if (idx === 0 || idx >= entries.length - tailKeepCount) {
      mustShow.add(post.seq);
      return;
    }
    if (pinnedSeqs?.has(post.seq)) {
      mustShow.add(post.seq);
      return;
    }
    if (runs.some((r) => r.status === 'running')) {
      mustShow.add(post.seq);
      return;
    }
    if (holds.some((h) => h.status === 'pending')) {
      mustShow.add(post.seq);
      return;
    }
    if (viewer && post.unhandledMentionFor?.includes(viewer)) {
      mustShow.add(post.seq);
    }
  });

  // First pass: group into raw post / fold buckets to know exact visibleSeqSet
  type RawBucket =
    | { kind: 'fold'; entries: StreamPostEntry[] }
    | { kind: 'post'; entry: StreamPostEntry };

  const rawBuckets: RawBucket[] = [];
  const visibleSeqSet = new Set<number>();

  let i = 0;
  while (i < entries.length) {
    const cur = entries[i]!;
    if (mustShow.has(cur.post.seq)) {
      rawBuckets.push({ kind: 'post', entry: cur });
      visibleSeqSet.add(cur.post.seq);
      i++;
    } else {
      const folded: StreamPostEntry[] = [];
      while (i < entries.length && !mustShow.has(entries[i]!.post.seq)) {
        folded.push(entries[i]!);
        i++;
      }
      if (folded.length === 1) {
        const single = folded[0]!;
        rawBuckets.push({ kind: 'post', entry: single });
        visibleSeqSet.add(single.post.seq);
      } else {
        rawBuckets.push({ kind: 'fold', entries: folded });
      }
    }
  }

  // Second pass: compute under-avatar reference elbows and Discord same-speaker coalescing
  const units: StreamTimelineUnit[] = [];
  for (let bIdx = 0; bIdx < rawBuckets.length; bIdx++) {
    const bucket = rawBuckets[bIdx]!;
    if (bucket.kind === 'fold') {
      const startSeq = bucket.entries[0]!.post.seq;
      const endSeq = bucket.entries[bucket.entries.length - 1]!.post.seq;
      units.push({
        kind: 'fold',
        key: `fold:${startSeq}-${endSeq}`,
        entries: bucket.entries,
        startSeq,
        endSeq,
      });
      continue;
    }

    const { entry } = bucket;
    const { post, extracted } = entry;
    const prevBucket = bIdx > 0 ? rawBuckets[bIdx - 1] : undefined;
    const prevEntry = prevBucket?.kind === 'post' ? prevBucket.entry : null;
    const prevVisSeq = prevEntry?.post.seq ?? null;

    const referenceRows: PostReferenceRow[] = [];
    if (extracted.stackedQuotes.length > 0) {
      for (const q of extracted.stackedQuotes) {
        const originPost = data.postsBySeq.get(q.seq);
        referenceRows.push({
          seq: q.seq,
          author: originPost?.author ?? q.author,
          snippet: q.excerpt,
          isExplicitQuote: true,
          isOriginCollapsed: !visibleSeqSet.has(q.seq),
        });
      }
    } else if (typeof post.inReplyTo === 'number' && post.inReplyTo !== prevVisSeq) {
      const parentPost = data.postsBySeq.get(post.inReplyTo);
      if (parentPost) {
        referenceRows.push({
          seq: parentPost.seq,
          author: parentPost.author,
          snippet: extractPlainSnippet(
            data.entryBySeq.get(parentPost.seq)?.extracted.displayBody || parentPost.body,
            88,
          ),
          isExplicitQuote: false,
          isOriginCollapsed: !visibleSeqSet.has(parentPost.seq),
        });
      }
    }

    const prevHadVisibleSubItems = prevEntry
      ? prevEntry.holds.length > 0 ||
        (includeAllActivity
          ? prevEntry.runs.length > 0 || prevEntry.events.length > 0
          : prevEntry.runs.some((r) => r.status === 'running'))
      : false;

    const isFirstVisibleUnit = bIdx === 0 || prevBucket?.kind === 'fold';
    const isReferenceTurn = referenceRows.length > 0;
    const isAdjacentReply =
      prevEntry !== null &&
      !isReferenceTurn &&
      post.inReplyTo === prevEntry.post.seq;
    const isDirectSend = post.inReplyTo === null;

    // Causal coalescing guard: only coalesce same-speaker turns when continuing an adjacent
    // reply chain OR continuing back-to-back ambient Direct Sends (`inReplyTo === null`),
    // never when exiting a reply chain into a fresh Direct Send.
    const isCausalSameSpeakerLink =
      prevEntry !== null &&
      !isReferenceTurn &&
      (isAdjacentReply || (prevEntry.post.inReplyTo === null && isDirectSend));

    const isSameSpeakerContinuation = Boolean(
      coalesceSameSpeaker &&
        isCausalSameSpeakerLink &&
        prevEntry !== null &&
        prevEntry.post.author === post.author &&
        !prevHadVisibleSubItems,
    );

    const isDirectBeat =
      !isReferenceTurn && !isAdjacentReply && !isSameSpeakerContinuation;

    units.push({
      kind: 'post',
      key: `post:${post.id}`,
      entry,
      referenceRows,
      isAdjacentReply,
      isDirectSend,
      isDirectBeat,
      hasAdjacentReplyBelow: false,
      isFirstVisibleUnit,
      isSameSpeakerContinuation,
    });
  }

  // Third pass: propagate `hasAdjacentReplyBelow` up from every non-coalesced adjacent reply
  // to the preceding avatar-bearing turn (bridging cleanly across any coalesced same-speaker lines
  // while never leaving a dangling spine when no avatar follows).
  for (let uIdx = 1; uIdx < units.length; uIdx++) {
    const nxt = units[uIdx]!;
    if (
      nxt.kind === 'post' &&
      nxt.isAdjacentReply &&
      !nxt.isSameSpeakerContinuation
    ) {
      let back = uIdx - 1;
      while (back >= 0) {
        const prevUnit = units[back]!;
        if (prevUnit.kind !== 'post') break;
        prevUnit.hasAdjacentReplyBelow = true;
        if (!prevUnit.isSameSpeakerContinuation) break;
        back--;
      }
    }
  }

  return units;
}
