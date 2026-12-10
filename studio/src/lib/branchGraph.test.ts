import { describe, expect, it } from 'vitest';
import type { Thread, ThreadPostItem } from '../types/models';
import {
  LONG_CONVERSATION_MIN_POSTS,
  buildConversationGroups,
  computeBranchTracks,
} from './branchGraph';

function makePost(seq: number, author: string, inReplyTo: number | null, body = `Post #${seq}`): ThreadPostItem {
  return {
    type: 'post',
    id: `msg-0${seq}`,
    seq,
    author,
    createdAt: `16:10:0${seq}`,
    inReplyTo,
    body,
    mentions: [],
    attachments: [],
    triggeredRuns: [],
  };
}

function makeThread42(): Thread {
  return {
    id: 'thread.01j9k2@laptop',
    iid: 42,
    projectId: 'proj-axi-storage',
    hostSite: 'laptop',
    title: 'OpenDAL streaming cache & Verilator RTL synthesis check',
    status: 'open',
    starter: 'alice@laptop',
    createdAt: '16:10:04',
    updatedAt: '16:15:54',
    labels: [],
    summaryAgent: 'meka.claude-sonnet@laptop',
    summary: 'Summary',
    summaryUpdatedAt: '16:12:30',
    participants: [],
    hopGuard: {
      maxAutoHops: 4,
      currentHops: 1,
      paused: false,
    },
    items: [
      makePost(1, 'alice@laptop', null),
      { type: 'event', id: 'ev-01', createdAt: '16:10:04', actor: 'alice@laptop', action: 'subscribed' },
      {
        type: 'run',
        id: 'run-item-101',
        runId: 'r-101',
        agent: 'codex.gpt-5.4@laptop',
        triggeredBySeq: 1,
        status: 'completed',
        hop: 0,
        startedAt: '16:10:05',
        duration: '14.2s',
        summary: 'Implemented verifier',
        events: [],
        producedPostSeq: 2,
      },
      makePost(2, 'codex.gpt-5.4@laptop', 1),
      makePost(3, 'alice@laptop', 2),
      makePost(4, 'meka.claude-sonnet@laptop', 3),
      makePost(5, 'carol@idc', 4),
      makePost(6, 'bob@laptop', 2),
      makePost(7, 'codex.gpt-5.4@laptop', 6),
    ],
  };
}

describe('branchGraph', () => {
  it('exports LONG_CONVERSATION_MIN_POSTS = 6', () => {
    expect(LONG_CONVERSATION_MIN_POSTS).toBe(6);
  });

  it('partitions Thread #42 into two groups with earlier collapsed and final expanded', () => {
    const thread42 = makeThread42();
    const res = buildConversationGroups(thread42);

    expect(res.posts).toHaveLength(7);
    expect(res.isLongConversation).toBe(true);
    expect(res.groups).toHaveLength(2);

    const firstGroup = res.groups[0];
    const finalGroup = res.groups[1];
    expect(firstGroup).toBeDefined();
    expect(finalGroup).toBeDefined();
    if (!firstGroup || !finalGroup) return;

    expect(firstGroup.rootSeq).toBe(1);
    expect(firstGroup.endSeq).toBe(5);
    expect(firstGroup.posts.map((p) => p.seq)).toEqual([1, 2, 3, 4, 5]);
    expect(firstGroup.defaultCollapsed).toBe(true);
    expect(firstGroup.isCollapsed).toBe(true);

    expect(finalGroup.rootSeq).toBe(6);
    expect(finalGroup.endSeq).toBe(7);
    expect(finalGroup.posts.map((p) => p.seq)).toEqual([6, 7]);
    expect(finalGroup.defaultCollapsed).toBe(false);
    expect(finalGroup.isCollapsed).toBe(false);

    // Collapsed unit count: 1 collapsed card (#1..#5) + #6 + #7 = 3 units
    expect(res.units).toHaveLength(3);
    expect(res.units[0]?.kind).toBe('collapsed_group');
    expect(res.units[1]?.kind).toBe('post');
    expect(res.units[2]?.kind).toBe('post');
  });

  it('computes non-zero left-side merge track between #2 and #6 in Thread #42', () => {
    const thread42 = makeThread42();
    const collapsed = buildConversationGroups(thread42);
    const collapsedGraph = computeBranchTracks(collapsed.posts, collapsed.unitIdxBySeq, collapsed.groupBySeq);

    expect(collapsedGraph.gutterWidthPx).toBeGreaterThan(0);
    expect(collapsedGraph.numLanes).toBe(1);
    expect(collapsedGraph.tracks).toHaveLength(1);
    expect(collapsedGraph.tracks[0]?.parentSeq).toBe(2);
    expect(collapsedGraph.tracks[0]?.childSeqs).toEqual([6]);

    // When collapsed: unit 0 is #1..#5 (contains #2), unit 1 is #6
    const unit0 = collapsedGraph.byUnitIdx.get(0);
    const unit1 = collapsedGraph.byUnitIdx.get(1);
    expect(unit0?.post.some((s) => s.kind === 'fork' && s.sourceGroupKey === 'thread.01j9k2@laptop:6')).toBe(true);
    expect(unit0?.between.some((s) => s.kind === 'pass')).toBe(true);
    expect(unit1?.post.some((s) => s.kind === 'merge' && s.sourceGroupKey === 'thread.01j9k2@laptop:6')).toBe(true);

    // When expanded: #2 is unitIdx 1, #3..#5 are pass lanes, #6 is unitIdx 5 (merge)
    const expanded = buildConversationGroups(thread42, { 'thread.01j9k2@laptop:1': false });
    const expandedGraph = computeBranchTracks(expanded.posts, expanded.unitIdxBySeq);
    expect(expandedGraph.gutterWidthPx).toBeGreaterThan(0);
    expect(expandedGraph.byUnitIdx.get(1)?.post.some((s) => s.kind === 'fork')).toBe(true);
    expect(expandedGraph.byUnitIdx.get(2)?.post.some((s) => s.kind === 'pass')).toBe(true);
    expect(expandedGraph.byUnitIdx.get(3)?.post.some((s) => s.kind === 'pass')).toBe(true);
    expect(expandedGraph.byUnitIdx.get(4)?.post.some((s) => s.kind === 'pass')).toBe(true);
    expect(expandedGraph.byUnitIdx.get(5)?.post.some((s) => s.kind === 'merge')).toBe(true);
  });

  it('keeps short threads uncollapsed and allocates separate lanes for overlapping branches', () => {
    const shortThread: Thread = {
      ...makeThread42(),
      id: 'thread.short@laptop',
      iid: 19,
      items: [
        makePost(1, 'alice@laptop', null),
        makePost(2, 'bob@laptop', 1),
        makePost(3, 'carol@idc', 1),
        makePost(4, 'alice@laptop', 2),
      ],
    };

    const res = buildConversationGroups(shortThread);
    expect(res.isLongConversation).toBe(false);
    expect(res.groups).toHaveLength(3);
    expect(res.groups.every((g) => !g.defaultCollapsed && !g.isCollapsed)).toBe(true);

    const graph = computeBranchTracks(res.posts, res.unitIdxBySeq, res.groupBySeq);
    expect(graph.numLanes).toBe(2);
    expect(graph.gutterWidthPx).toBe(2 * 14 + 10);
  });
});
