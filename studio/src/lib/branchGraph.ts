import type { Thread, ThreadPostItem } from '../types/models';

export const LONG_CONVERSATION_MIN_POSTS = 6;

export interface ConversationGroup {
  key: string;
  rootSeq: number;
  endSeq: number;
  posts: ThreadPostItem[];
  seqSet: Set<number>;
  defaultCollapsed: boolean;
  isCollapsed: boolean;
}

export type TimelineUnit =
  | {
      kind: 'collapsed_group';
      group: ConversationGroup;
      firstPost: ThreadPostItem;
      seqs: number[];
    }
  | {
      kind: 'post';
      post: ThreadPostItem;
      group: ConversationGroup;
      seqs: number[];
    };

export interface ConversationGroupsResult {
  posts: ThreadPostItem[];
  postIdxBySeq: Map<number, number>;
  groups: ConversationGroup[];
  groupBySeq: Map<number, ConversationGroup>;
  groupByKey: Map<string, ConversationGroup>;
  units: TimelineUnit[];
  unitIdxBySeq: Map<number, number>;
  isLongConversation: boolean;
}

export interface BranchTrack {
  trackId: string;
  parentSeq: number;
  startIdx: number;
  endIdx: number;
  childSeqs: number[];
  childIdxs: Set<number>;
  targetGroupKeys: string[];
  rangeSummary: string;
  firstChildSeq: number;
  lane: number;
  xLane: number;
}

export interface BranchHitRect {
  left: number;
  width: number;
  top?: number;
  bottom?: number;
  height?: number;
}

export interface BranchSegment {
  kind: 'pass' | 'fork' | 'merge';
  trackId: string;
  parentSeq: number;
  left: number;
  width?: number;
  sourceGroupKey: string;
  targetGroupKeys: string[];
  rangeSummary: string;
  hits: BranchHitRect[];
}

export interface UnitBranchLanes {
  post: BranchSegment[];
  between: BranchSegment[];
}

export interface BranchTracksResult {
  tracks: BranchTrack[];
  numLanes: number;
  gutterPx: number;
  gutterWidthPx: number;
  byUnitIdx: Map<number, UnitBranchLanes>;
}

/**
 * Partition thread posts into chronological connected reply groups.
 * Consecutive adjacent replies form one group; non-consecutive branches start a new group.
 */
export function buildConversationGroups(
  thread: Thread,
  collapsedOverrides?: Record<string, boolean>,
): ConversationGroupsResult {
  const posts = thread.items.filter((item): item is ThreadPostItem => item.type === 'post');
  const postIdxBySeq = new Map<number, number>();
  posts.forEach((post, idx) => postIdxBySeq.set(post.seq, idx));

  const groups: ConversationGroup[] = [];
  const groupBySeq = new Map<number, ConversationGroup>();
  const groupByKey = new Map<string, ConversationGroup>();

  let current: ConversationGroup | null = null;
  for (let i = 0; i < posts.length; i++) {
    const post = posts[i];
    if (!post) continue;
    const prev = i > 0 ? posts[i - 1] : undefined;
    if (!current || !prev || post.inReplyTo !== prev.seq) {
      const key = `${thread.id}:${post.seq}`;
      current = {
        key,
        rootSeq: post.seq,
        endSeq: post.seq,
        posts: [],
        seqSet: new Set<number>(),
        defaultCollapsed: false,
        isCollapsed: false,
      };
      groups.push(current);
      groupByKey.set(key, current);
    }
    current.posts.push(post);
    current.endSeq = post.seq;
    current.seqSet.add(post.seq);
    groupBySeq.set(post.seq, current);
  }

  const isLongConversation = posts.length >= LONG_CONVERSATION_MIN_POSTS && groups.length >= 2;
  for (let gIdx = 0; gIdx < groups.length; gIdx++) {
    const grp = groups[gIdx];
    if (!grp) continue;
    grp.defaultCollapsed = isLongConversation && gIdx < groups.length - 1;
    const override = collapsedOverrides?.[grp.key];
    grp.isCollapsed = override !== undefined ? Boolean(override) : grp.defaultCollapsed;
  }

  const units: TimelineUnit[] = [];
  const unitIdxBySeq = new Map<number, number>();
  for (const grp of groups) {
    if (grp.isCollapsed) {
      const firstPost = grp.posts[0];
      if (!firstPost) continue;
      const uIdx = units.length;
      units.push({
        kind: 'collapsed_group',
        group: grp,
        firstPost,
        seqs: grp.posts.map((p) => p.seq),
      });
      for (const p of grp.posts) {
        unitIdxBySeq.set(p.seq, uIdx);
      }
    } else {
      for (const p of grp.posts) {
        const uIdx = units.length;
        units.push({
          kind: 'post',
          post: p,
          group: grp,
          seqs: [p.seq],
        });
        unitIdxBySeq.set(p.seq, uIdx);
      }
    }
  }

  return {
    posts,
    postIdxBySeq,
    groups,
    groupBySeq,
    groupByKey,
    units,
    unitIdxBySeq,
    isLongConversation,
  };
}

function buildFallbackGroupKeysBySeq(posts: ThreadPostItem[]): Map<number, { key: string; rootSeq: number; endSeq: number }> {
  const result = new Map<number, { key: string; rootSeq: number; endSeq: number }>();
  let current: { key: string; rootSeq: number; endSeq: number } | null = null;
  for (let i = 0; i < posts.length; i++) {
    const post = posts[i];
    if (!post) continue;
    const prev = i > 0 ? posts[i - 1] : undefined;
    if (!current || !prev || post.inReplyTo !== prev.seq) {
      current = {
        key: `group:${post.seq}`,
        rootSeq: post.seq,
        endSeq: post.seq,
      };
    } else {
      current.endSeq = post.seq;
    }
    result.set(post.seq, current);
  }
  return result;
}

function appendSegment(
  byUnitIdx: Map<number, UnitBranchLanes>,
  unitIdx: number,
  bucket: 'post' | 'between',
  segment: BranchSegment,
): void {
  let lanes = byUnitIdx.get(unitIdx);
  if (!lanes) {
    lanes = { post: [], between: [] };
    byUnitIdx.set(unitIdx, lanes);
  }
  lanes[bucket].push(segment);
}

/**
 * Compute silent left-side Git-style branch/merge lanes for non-adjacent replies.
 */
export function computeBranchTracks(
  posts: ThreadPostItem[],
  unitIdxBySeq: Map<number, number>,
  groupBySeq?: Map<number, ConversationGroup>,
): BranchTracksResult {
  const postIdxBySeq = new Map<number, number>();
  posts.forEach((post, idx) => postIdxBySeq.set(post.seq, idx));

  const fallbackGroups = groupBySeq ? null : buildFallbackGroupKeysBySeq(posts);

  interface RawTrack {
    trackId: string;
    parentSeq: number;
    startIdx: number;
    endIdx: number;
    childSeqs: number[];
    childIdxs: Set<number>;
    targetGroupKeys: string[];
  }

  const grouped = new Map<number, RawTrack>();
  for (let rawChildIdx = 0; rawChildIdx < posts.length; rawChildIdx++) {
    const child = posts[rawChildIdx];
    if (!child || child.inReplyTo === null) continue;
    const rawParentIdx = postIdxBySeq.get(child.inReplyTo);
    if (rawParentIdx === undefined || rawChildIdx <= rawParentIdx + 1) continue;

    const startUnitIdx = unitIdxBySeq.get(child.inReplyTo);
    const childUnitIdx = unitIdxBySeq.get(child.seq);
    if (startUnitIdx === undefined || childUnitIdx === undefined || childUnitIdx <= startUnitIdx) {
      continue;
    }

    let g = grouped.get(child.inReplyTo);
    if (!g) {
      g = {
        trackId: `t-${child.inReplyTo}`,
        parentSeq: child.inReplyTo,
        startIdx: startUnitIdx,
        endIdx: childUnitIdx,
        childSeqs: [],
        childIdxs: new Set<number>(),
        targetGroupKeys: [],
      };
      grouped.set(child.inReplyTo, g);
    }
    g.endIdx = Math.max(g.endIdx, childUnitIdx);
    g.childSeqs.push(child.seq);
    g.childIdxs.add(childUnitIdx);

    const childGroupKey = groupBySeq
      ? groupBySeq.get(child.seq)?.key
      : fallbackGroups?.get(child.seq)?.key;
    if (childGroupKey && !g.targetGroupKeys.includes(childGroupKey)) {
      g.targetGroupKeys.push(childGroupKey);
    }
  }

  const tracks: BranchTrack[] = Array.from(grouped.values()).map((g) => {
    const firstChildSeq = g.childSeqs[0] ?? g.parentSeq;
    let rangeSummary = `#${firstChildSeq}`;
    if (g.targetGroupKeys.length === 1) {
      const grpMeta = groupBySeq
        ? groupBySeq.get(firstChildSeq)
        : fallbackGroups?.get(firstChildSeq);
      if (grpMeta && grpMeta.rootSeq !== grpMeta.endSeq) {
        rangeSummary = `#${grpMeta.rootSeq}..#${grpMeta.endSeq}`;
      }
    } else if (g.childSeqs.length > 1) {
      rangeSummary = g.childSeqs.map((s) => `#${s}`).join(', ');
    }
    return {
      ...g,
      rangeSummary,
      firstChildSeq,
      lane: 0,
      xLane: -16,
    };
  });

  tracks.sort((a, b) => a.endIdx - a.startIdx - (b.endIdx - b.startIdx) || a.startIdx - b.startIdx);

  const laneLastEndIdx: number[] = [];
  for (const track of tracks) {
    let lane = laneLastEndIdx.findIndex((lastEnd) => lastEnd < track.startIdx);
    if (lane === -1) lane = laneLastEndIdx.length;
    laneLastEndIdx[lane] = track.endIdx;
    track.lane = lane;
    track.xLane = -(16 + lane * 14);
  }

  const numLanes = laneLastEndIdx.length;
  const gutterPx = numLanes > 0 ? numLanes * 14 + 10 : 0;

  const byUnitIdx = new Map<number, UnitBranchLanes>();
  const allUnitIdxs = new Set<number>(unitIdxBySeq.values());

  for (const unitIdx of allUnitIdxs) {
    for (const track of tracks) {
      const xLeft = track.xLane - 1;
      const sourceGroupKey = track.targetGroupKeys[0] ?? '';

      if (unitIdx === track.startIdx) {
        const hits: BranchHitRect[] = [
          { left: xLeft - 4, width: 10, top: 17, bottom: -1 },
        ];
        if (-xLeft + 2 > 0) {
          hits.push({ left: xLeft - 2, width: -xLeft + 2, top: 13, height: 10 });
        }
        appendSegment(byUnitIdx, unitIdx, 'post', {
          kind: 'fork',
          trackId: track.trackId,
          parentSeq: track.parentSeq,
          left: xLeft,
          width: 8 - xLeft,
          sourceGroupKey,
          targetGroupKeys: track.targetGroupKeys,
          rangeSummary: track.rangeSummary,
          hits,
        });
      } else if (track.childIdxs.has(unitIdx)) {
        if (unitIdx < track.endIdx) {
          appendSegment(byUnitIdx, unitIdx, 'post', {
            kind: 'pass',
            trackId: track.trackId,
            parentSeq: track.parentSeq,
            left: xLeft,
            sourceGroupKey,
            targetGroupKeys: track.targetGroupKeys,
            rangeSummary: track.rangeSummary,
            hits: [{ left: xLeft - 4, width: 10, top: -1, bottom: -1 }],
          });
        }
        const mergeHits: BranchHitRect[] = unitIdx >= track.endIdx
          ? [{ left: xLeft - 4, width: 10, top: -1, height: 22 }]
          : [];
        if (-xLeft + 2 > 0) {
          mergeHits.push({ left: xLeft - 2, width: -xLeft + 2, top: 13, height: 10 });
        }
        appendSegment(byUnitIdx, unitIdx, 'post', {
          kind: 'merge',
          trackId: track.trackId,
          parentSeq: track.parentSeq,
          left: xLeft,
          width: 8 - xLeft,
          sourceGroupKey,
          targetGroupKeys: track.targetGroupKeys,
          rangeSummary: track.rangeSummary,
          hits: mergeHits,
        });
      } else if (unitIdx > track.startIdx && unitIdx < track.endIdx) {
        appendSegment(byUnitIdx, unitIdx, 'post', {
          kind: 'pass',
          trackId: track.trackId,
          parentSeq: track.parentSeq,
          left: xLeft,
          sourceGroupKey,
          targetGroupKeys: track.targetGroupKeys,
          rangeSummary: track.rangeSummary,
          hits: [{ left: xLeft - 4, width: 10, top: -1, bottom: -1 }],
        });
      }

      if (track.startIdx <= unitIdx && unitIdx < track.endIdx) {
        appendSegment(byUnitIdx, unitIdx, 'between', {
          kind: 'pass',
          trackId: track.trackId,
          parentSeq: track.parentSeq,
          left: xLeft,
          sourceGroupKey,
          targetGroupKeys: track.targetGroupKeys,
          rangeSummary: track.rangeSummary,
          hits: [{ left: xLeft - 4, width: 10, top: -1, bottom: -1 }],
        });
      }
    }
  }

  return {
    tracks,
    numLanes,
    gutterPx,
    gutterWidthPx: gutterPx,
    byUnitIdx,
  };
}
