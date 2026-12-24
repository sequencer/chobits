import type { Thread, ThreadPostItem } from '../types/models';

export const LONG_CONVERSATION_MIN_POSTS = 6;

export interface ConversationGroup {
  key: string; rootSeq: number; endSeq: number; posts: ThreadPostItem[];
  seqSet: Set<number>; defaultCollapsed: boolean; isCollapsed: boolean;
}

export type TimelineUnit =
  | { kind: 'collapsed_group'; group: ConversationGroup; firstPost: ThreadPostItem; seqs: number[] }
  | { kind: 'post'; post: ThreadPostItem; group: ConversationGroup; seqs: number[] };

export interface ConversationGroupsResult {
  posts: ThreadPostItem[]; postIdxBySeq: Map<number, number>; groups: ConversationGroup[];
  groupBySeq: Map<number, ConversationGroup>; groupByKey: Map<string, ConversationGroup>;
  units: TimelineUnit[]; unitIdxBySeq: Map<number, number>; isLongConversation: boolean;
}

export interface BranchTrack {
  trackId: string; parentSeq: number; startIdx: number; endIdx: number;
  childSeqs: number[]; childIdxs: Set<number>; targetGroupKeys: string[];
  rangeSummary: string; firstChildSeq: number; lane: number; xLane: number;
}

export interface BranchHitRect { left: number; width: number; top?: number; bottom?: number; height?: number; }

export interface BranchSegment {
  kind: 'pass' | 'fork' | 'merge'; trackId: string; parentSeq: number;
  left: number; width?: number; sourceGroupKey: string; targetGroupKeys: string[];
  rangeSummary: string; hits: BranchHitRect[];
}

export interface UnitBranchLanes { post: BranchSegment[]; between: BranchSegment[]; }

export interface BranchTracksResult {
  tracks: BranchTrack[]; numLanes: number; gutterPx: number;
  gutterWidthPx: number; byUnitIdx: Map<number, UnitBranchLanes>;
}

function partitionPosts(posts: ThreadPostItem[], keyPrefix: string): ConversationGroup[] {
  const groups: ConversationGroup[] = [];
  let current: ConversationGroup | null = null;
  for (let i = 0; i < posts.length; i++) {
    const post = posts[i]!;
    if (!current || i === 0 || post.inReplyTo !== posts[i - 1]!.seq) {
      current = {
        key: `${keyPrefix}:${post.seq}`, rootSeq: post.seq, endSeq: post.seq,
        posts: [], seqSet: new Set<number>(), defaultCollapsed: false, isCollapsed: false,
      };
      groups.push(current);
    }
    current.posts.push(post);
    current.endSeq = post.seq;
    current.seqSet.add(post.seq);
  }
  return groups;
}

export function buildConversationGroups(
  thread: Thread,
  collapsedOverrides?: Record<string, boolean>,
): ConversationGroupsResult {
  const posts = thread.items.filter((item): item is ThreadPostItem => item.type === 'post');
  const postIdxBySeq = new Map<number, number>(posts.map((p, idx) => [p.seq, idx]));
  const groups = partitionPosts(posts, thread.id);
  const groupBySeq = new Map<number, ConversationGroup>();
  const groupByKey = new Map<string, ConversationGroup>();
  const isLongConversation = posts.length >= LONG_CONVERSATION_MIN_POSTS && groups.length >= 2;
  const units: TimelineUnit[] = [];
  const unitIdxBySeq = new Map<number, number>();

  groups.forEach((grp, gIdx) => {
    grp.defaultCollapsed = isLongConversation && gIdx < groups.length - 1;
    const override = collapsedOverrides?.[grp.key];
    grp.isCollapsed = override !== undefined ? Boolean(override) : grp.defaultCollapsed;
    groupByKey.set(grp.key, grp);
    for (const p of grp.posts) groupBySeq.set(p.seq, grp);

    if (grp.isCollapsed && grp.posts[0]) {
      const uIdx = units.length;
      units.push({ kind: 'collapsed_group', group: grp, firstPost: grp.posts[0], seqs: grp.posts.map((p) => p.seq) });
      for (const p of grp.posts) unitIdxBySeq.set(p.seq, uIdx);
    } else {
      for (const p of grp.posts) {
        unitIdxBySeq.set(p.seq, units.length);
        units.push({ kind: 'post', post: p, group: grp, seqs: [p.seq] });
      }
    }
  });

  return { posts, postIdxBySeq, groups, groupBySeq, groupByKey, units, unitIdxBySeq, isLongConversation };
}

export function computeBranchTracks(
  posts: ThreadPostItem[],
  unitIdxBySeq: Map<number, number>,
  groupBySeq?: Map<number, ConversationGroup>,
): BranchTracksResult {
  const postIdxBySeq = new Map<number, number>(posts.map((p, idx) => [p.seq, idx]));
  const resolvedGroups = groupBySeq ?? new Map(partitionPosts(posts, 'group').flatMap((g) => g.posts.map((p) => [p.seq, g] as const)));
  const grouped = new Map<number, BranchTrack>();

  for (let rawChildIdx = 0; rawChildIdx < posts.length; rawChildIdx++) {
    const child = posts[rawChildIdx]!;
    if (child.inReplyTo === null) continue;
    const rawParentIdx = postIdxBySeq.get(child.inReplyTo);
    const startUnitIdx = unitIdxBySeq.get(child.inReplyTo);
    const childUnitIdx = unitIdxBySeq.get(child.seq);
    if (rawParentIdx === undefined || rawChildIdx <= rawParentIdx + 1 || startUnitIdx === undefined || childUnitIdx === undefined || childUnitIdx <= startUnitIdx) continue;

    let g = grouped.get(child.inReplyTo);
    if (!g) {
      g = {
        trackId: `t-${child.inReplyTo}`, parentSeq: child.inReplyTo, startIdx: startUnitIdx, endIdx: childUnitIdx,
        childSeqs: [], childIdxs: new Set<number>(), targetGroupKeys: [], rangeSummary: '',
        firstChildSeq: child.seq, lane: 0, xLane: -16,
      };
      grouped.set(child.inReplyTo, g);
    }
    g.endIdx = Math.max(g.endIdx, childUnitIdx);
    g.childSeqs.push(child.seq);
    g.childIdxs.add(childUnitIdx);
    const childGroupKey = resolvedGroups.get(child.seq)?.key;
    if (childGroupKey && !g.targetGroupKeys.includes(childGroupKey)) g.targetGroupKeys.push(childGroupKey);
  }

  const tracks = Array.from(grouped.values()).map((g) => {
    const firstChildSeq = g.childSeqs[0] ?? g.parentSeq;
    const grpMeta = g.targetGroupKeys.length === 1 ? resolvedGroups.get(firstChildSeq) : undefined;
    g.firstChildSeq = firstChildSeq;
    g.rangeSummary = grpMeta && grpMeta.rootSeq !== grpMeta.endSeq
      ? `#${grpMeta.rootSeq}..#${grpMeta.endSeq}`
      : g.childSeqs.length > 1 ? g.childSeqs.map((s) => `#${s}`).join(', ') : `#${firstChildSeq}`;
    return g;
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
  const addSeg = (unitIdx: number, bucket: 'post' | 'between', seg: BranchSegment) => {
    let lanes = byUnitIdx.get(unitIdx);
    if (!lanes) byUnitIdx.set(unitIdx, (lanes = { post: [], between: [] }));
    lanes[bucket].push(seg);
  };

  for (const unitIdx of new Set<number>(unitIdxBySeq.values())) {
    for (const track of tracks) {
      const xLeft = track.xLane - 1;
      const base = {
        trackId: track.trackId, parentSeq: track.parentSeq, left: xLeft,
        sourceGroupKey: track.targetGroupKeys[0] ?? '', targetGroupKeys: track.targetGroupKeys, rangeSummary: track.rangeSummary,
      };
      const passSeg = (): BranchSegment => ({ ...base, kind: 'pass', hits: [{ left: xLeft - 4, width: 10, top: -1, bottom: -1 }] });
      const horizHit: BranchHitRect[] = -xLeft + 2 > 0 ? [{ left: xLeft - 2, width: -xLeft + 2, top: 13, height: 10 }] : [];

      if (unitIdx === track.startIdx) {
        addSeg(unitIdx, 'post', { ...base, kind: 'fork', width: 8 - xLeft, hits: [{ left: xLeft - 4, width: 10, top: 17, bottom: -1 }, ...horizHit] });
      } else if (track.childIdxs.has(unitIdx)) {
        if (unitIdx < track.endIdx) addSeg(unitIdx, 'post', passSeg());
        addSeg(unitIdx, 'post', {
          ...base, kind: 'merge', width: 8 - xLeft,
          hits: [...(unitIdx >= track.endIdx ? [{ left: xLeft - 4, width: 10, top: -1, height: 22 }] : []), ...horizHit],
        });
      } else if (unitIdx > track.startIdx && unitIdx < track.endIdx) addSeg(unitIdx, 'post', passSeg());
      if (track.startIdx <= unitIdx && unitIdx < track.endIdx) addSeg(unitIdx, 'between', passSeg());
    }
  }

  return { tracks, numLanes, gutterPx, gutterWidthPx: gutterPx, byUnitIdx };
}
