import { describe, expect, it } from 'vitest';
import { INITIAL_EXECUTION_HOLDS, INITIAL_THREADS } from '../__tests__/fixtures';
import { latestPage, mergeHistoryPage, timelineThread } from './threadHistory';
import type { Thread, ThreadPostItem } from '../types/models';
import {
  LATEST_REPLIES,
  MAX_VISIBLE_REPLIES,
  buildStreamUnits,
  createThreadStreamBuilder,
  chainCountFor,
  moveReplyWindow,
  replyRange,
  windowAroundPost,
  buildThreadStreamData,
  computeFusibleReplyChain,
  computeIsolatedChainEntries,
  extractPostQuotes,
  findBestFuseChainSubset,
  formatStructuredQuoteBlock,
  isPostCompatibleWithFuseSelection,
  resolveDragFuseSelection,
} from './threadStream';

function makePost(
  seq: number,
  author: string,
  inReplyTo: number | null,
  body = `Message body for #${seq}`,
): ThreadPostItem {
  return {
    type: 'post',
    id: `msg-${seq}`,
    seq,
    author,
    createdAt: `15:00:${String(seq).padStart(2, '0')}`,
    inReplyTo,
    body,
    mentions: [],
    attachments: [],
    triggeredRuns: [],
  };
}

function makeThread(posts: ThreadPostItem[]): Thread {
  return {
    id: 'th-stream-test',
    iid: 120,
    projectId: null,
    hostSite: 'laptop',
    title: 'Stream test thread',
    status: 'open',
    starter: 'alice@laptop',
    createdAt: '15:00:00',
    updatedAt: '15:20:00',
    summaryAgent: null,
    summary: '',
    summaryUpdatedAt: null,
    participants: [],
    items: posts,
  };
}

describe('threadStream helpers', () => {
  it('promotes leading single and stacked multi-quotes to under-avatar elbows while keeping point-by-point quotes inline', () => {
    const stackedMd = [
      '> @codex-5.3@laptop (#8) wrote:',
      '> only mint the 60s single-use response-wrapping token after approval.',
      '',
      '> @agy-carbon@laptop (#11) 写道:',
      '> ConditionPathExists=/run/spire/agent/public/api.sock readiness barrier',
      '',
      'Synthesizing both checks above for the v2.0.4 release.',
    ].join('\n');

    const stacked = extractPostQuotes(stackedMd);
    expect(stacked.stackedQuotes).toHaveLength(2);
    expect(stacked.stackedQuotes[0]?.seq).toBe(8);
    expect(stacked.stackedQuotes[0]?.author).toBe('codex-5.3@laptop');
    expect(stacked.stackedQuotes[1]?.seq).toBe(11);
    expect(stacked.allQuotedSeqs).toEqual([8, 11]);
    expect(stacked.displayBody).toBe('Synthesizing both checks above for the v2.0.4 release.');

    const inlineMultiMd = [
      formatStructuredQuoteBlock({
        author: 'agy-carbon@laptop',
        seq: 26,
        excerpt: 'pinned MACAddressPolicy=none on container veth',
      }),
      '',
      'Confirmed on @idc kernel 6.12.',
      '',
      formatStructuredQuoteBlock({
        author: 'codex-5.3@laptop',
        seq: 30,
        excerpt: 'control_group max_ttl = 15m server-side',
      }),
      '',
      'Security audit approved.',
    ].join('\n');

    const inline = extractPostQuotes(inlineMultiMd);
    expect(inline.stackedQuotes).toHaveLength(0);
    expect(inline.allQuotedSeqs).toEqual([26, 30]);
    expect(inline.displayBody).toContain('(#26)');
    expect(inline.displayBody).toContain('(#30)');
  });

  it('folds middle turns, coalesces same-speaker continuous replies, and only adds elbows for non-adjacent or quoted references', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null, 'Kickoff'),
      makePost(2, 'carol@idc', 1, 'OpenBao wrap TTL question'),
      makePost(3, 'bob@laptop', 1, 'NixOS VM flake 1'),
      makePost(4, 'agy-carbon@laptop', 3, 'NixOS VM flake 2'),
      makePost(5, 'qwen-coder@tokyo-lab', 4, 'Clippy sweep part 1'),
      makePost(6, 'qwen-coder@tokyo-lab', 5, 'Clippy sweep part 2'),
      makePost(7, 'codex-5.3@laptop', 2, 'Late reply back to #2'),
      makePost(8, 'carol@idc', 7, 'Continuous direct reply to #7'),
      makePost(9, 'carol@idc', 8, 'Same-speaker continuous follow-up to #8'),
    ];

    const stream = buildThreadStreamData(makeThread(posts));
    const units = buildStreamUnits(stream, { window: { size: 3 } });

    // Expect #1, a middle fold (#2..#6), and tail #7, #8, #9
    expect(units.map((u) => u.kind)).toEqual(['post', 'fold', 'post', 'post', 'post']);
    const fold = units[1];
    expect(fold?.kind).toBe('fold');
    if (fold?.kind === 'fold') {
      expect(fold.startSeq).toBe(2);
      expect(fold.endSeq).toBe(6);
    }

    // #7 replies to #2 (which is inside the collapsed #2..#6 fold!) -> 1 collapsed-origin elbow
    const u7 = units[2];
    expect(u7?.kind).toBe('post');
    if (u7?.kind === 'post') {
      expect(u7.referenceRows).toHaveLength(1);
      expect(u7.referenceRows[0]?.seq).toBe(2);
      expect(u7.referenceRows[0]?.isOriginCollapsed).toBe(true);
      expect(u7.isSameSpeakerContinuation).toBe(false);
    }

    // #8 replies continuously to #7 -> zero elbows, different speaker
    const u8 = units[3];
    if (u8?.kind === 'post') {
      expect(u8.referenceRows).toHaveLength(0);
      expect(u8.isSameSpeakerContinuation).toBe(false);
    }

    // #9 replies continuously to #8 by the same speaker (carol@idc) -> coalesced!
    const u9 = units[4];
    if (u9?.kind === 'post') {
      expect(u9.referenceRows).toHaveLength(0);
      expect(u9.isSameSpeakerContinuation).toBe(true);
    }
  });

  it('isolates full causal chains across interleaved reply bursts and multi-quote references', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null, 'Root triage'),
      makePost(2, 'carol@idc', 1, 'OpenBao question'),
      makePost(3, 'bob@laptop', 1, 'Unrelated VM log'),
      makePost(4, 'bob@laptop', 3, 'Unrelated VM follow-up'),
      makePost(5, 'codex-5.3@laptop', 2, 'OpenBao answer'),
      makePost(6, 'carol@idc', 5, 'OpenBao disconnect check'),
      makePost(7, 'dave@eu-gpu', 4, 'Unrelated GPU CSV'),
      makePost(8, 'codex-5.3@laptop', 6, 'ControlGroupCancelOnDrop'),
    ];

    const stream = buildThreadStreamData(makeThread(posts));

    // Isolating from #8, #5, or #2 yields the exact 5-turn OpenBao chain (#1 -> #2 -> #5 -> #6 -> #8), omitting #3, #4, #7!
    expect(computeIsolatedChainEntries(stream, 8).map((e) => e.post.seq)).toEqual([
      1, 2, 5, 6, 8,
    ]);
    expect(computeIsolatedChainEntries(stream, 5).map((e) => e.post.seq)).toEqual([
      1, 2, 5, 6, 8,
    ]);
    expect(computeIsolatedChainEntries(stream, 2).map((e) => e.post.seq)).toEqual([
      1, 2, 5, 6, 8,
    ]);
  });

  it('distinguishes Connected Avatar Spine adjacent replies from open-air Direct Sends without dangling stems or false coalescing', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null, 'Thread kickoff'),
      makePost(2, 'carol@idc', 1, 'Adjacent reply to #1'),
      makePost(3, 'alice@laptop', 2, 'Adjacent reply to #2'),
      makePost(4, 'alice@laptop', 3, 'Coalesced same-speaker follow-up inside reply chain'),
      makePost(5, 'alice@laptop', null, 'Fresh Direct Send exiting the reply chain (must NOT coalesce!)'),
      makePost(6, 'alice@laptop', null, 'Second ambient Direct Send by Alice (SHOULD coalesce)'),
      makePost(7, 'bob@idc', 6, 'Adjacent reply to Alice coalesced group (#5/#6)'),
      makePost(8, 'gemini-pro@eu-gpu', null, 'Standalone Direct Send announcement'),
    ];

    const stream = buildThreadStreamData(makeThread(posts));
    const units = buildStreamUnits(stream);
    const postUnits = units.filter(
      (u): u is Extract<(typeof units)[number], { kind: 'post' }> => u.kind === 'post',
    );
    expect(postUnits).toHaveLength(8);

    // #1 -> #2 -> #3: Connected avatar spine bridges #1 -> #2 and #2 -> #3
    expect(postUnits[0]?.hasAdjacentReplyBelow).toBe(true);
    expect(postUnits[1]?.isAdjacentReply).toBe(true);
    expect(postUnits[1]?.hasAdjacentReplyBelow).toBe(true);
    expect(postUnits[2]?.isAdjacentReply).toBe(true);

    // #4 coalesces under #3, and #5 is a Direct Send -> neither #3 nor #4 should draw a dangling spine!
    expect(postUnits[3]?.isSameSpeakerContinuation).toBe(true);
    expect(postUnits[2]?.hasAdjacentReplyBelow).toBe(false);
    expect(postUnits[3]?.hasAdjacentReplyBelow).toBe(false);

    // #5 is by the same author (alice) as #4, but exits the reply chain (`inReplyTo: null`) -> must NOT coalesce!
    expect(postUnits[4]?.isDirectSend).toBe(true);
    expect(postUnits[4]?.isSameSpeakerContinuation).toBe(false);
    expect(postUnits[4]?.isDirectBeat).toBe(true);

    // #6 is a back-to-back ambient Direct Send by alice -> coalesces cleanly with #5, and bridges spine into Bob's #7!
    expect(postUnits[5]?.isDirectSend).toBe(true);
    expect(postUnits[5]?.isSameSpeakerContinuation).toBe(true);
    expect(postUnits[4]?.hasAdjacentReplyBelow).toBe(true);
    expect(postUnits[5]?.hasAdjacentReplyBelow).toBe(true);

    // #7 is Bob's adjacent reply to #6, followed by #8 standalone Direct Send -> #7 has no spine below, #8 is open-air beat
    expect(postUnits[6]?.isAdjacentReply).toBe(true);
    expect(postUnits[6]?.hasAdjacentReplyBelow).toBe(false);
    expect(postUnits[7]?.isDirectSend).toBe(true);
    expect(postUnits[7]?.isDirectBeat).toBe(true);
  });

  it('exercises 4-way and 3-way fan-out, middle fold, 14-turn isolated chain, and 3-quote fan-in on demo Thread #58', () => {
    const th58 = INITIAL_THREADS.find((t) => t.id === 'th-58');
    expect(th58).toBeDefined();

    const stream = buildThreadStreamData(th58!, INITIAL_EXECUTION_HOLDS);
    expect(stream.posts).toHaveLength(24);

    // #2 is a 4-way fan-out hub; #17 is a visible-tail 3-way fan-out hub
    expect(stream.entryBySeq.get(2)?.causalChildSeqs).toEqual([3, 4, 5, 6]);
    expect(stream.entryBySeq.get(17)?.causalChildSeqs).toEqual([18, 20, 21]);

    // Default folded view shows #1, middle fold (#2..#16), and tail #17..#24
    const units = buildStreamUnits(stream, { viewer: 'alice@laptop' });
    expect(units[0]?.kind).toBe('post');
    expect(units[1]?.kind).toBe('fold');
    if (units[1]?.kind === 'fold') {
      expect(units[1].startSeq).toBe(2);
      expect(units[1].endSeq).toBe(16);
    }

    // Isolating from #22 (or #3) yields the exact 14-turn Branch A deep reply chain
    expect(computeIsolatedChainEntries(stream, 22).map((e) => e.post.seq)).toEqual([
      1, 2, 3, 7, 8, 9, 11, 12, 14, 15, 16, 22, 23, 24,
    ]);

    // #19 coalesces under #18; #21 keeps point-by-point quotes inline; #24 stacks 3 quote elbows
    const u19 = units.find((u) => u.kind === 'post' && u.entry.post.seq === 19);
    expect(u19?.kind === 'post' && u19.isSameSpeakerContinuation).toBe(true);
    expect(stream.entryBySeq.get(21)?.extracted.stackedQuotes).toHaveLength(0);
    expect(stream.entryBySeq.get(21)?.extracted.allQuotedSeqs).toEqual([5, 13]);
    expect(stream.entryBySeq.get(24)?.extracted.stackedQuotes.map((q) => q.seq)).toEqual([
      19, 20, 21,
    ]);
  });

  it.each([false, true])('shows a run only while its trigger post is loaded (fusion: %s)', (fusion) => {
    const posts = Array.from({ length: 60 }, (_, i) => makePost(i + 1, 'alice@laptop', null));
    if (fusion) posts[20] = { ...posts[20]!, fusedIntoSeq: 22 };
    const thread = makeThread(posts);
    const run = {
      type: 'run' as const, id: 'r7', runId: 'r7', agent: 'coder@laptop', triggeredBySeq: 7,
      status: 'failed' as const, startedAt: '', duration: '1s', summary: 'Disconnected', events: [],
    };
    const unanchored = { ...run, id: 'r0', runId: 'r0', triggeredBySeq: 0 };
    thread.items = [...posts, run, unanchored];
    const build = createThreadStreamBuilder();
    const latest = latestPage(thread);
    const initial = build(latest, [], false);
    expect(initial.orphanRuns).toEqual([unanchored]);
    expect(initial.entryBySeq.has(7)).toBe(false);

    const expanded = mergeHistoryPage(latest, posts.slice(0, 10), 'earlier', false);
    const loaded = build(expanded, [], false);
    expect(loaded.entryBySeq.get(7)?.runs).toEqual([run]);
    expect(loaded.orphanRuns).toEqual([unanchored]);

    const detached = mergeHistoryPage(expanded, posts.slice(0, 5), 'replace', false);
    expect(build(timelineThread(detached), [], false).orphanRuns).toEqual([unanchored]);
  });

  it('hides completed historical runs on folded posts from orphanRuns while keeping live running ones', () => {
    const p1 = makePost(1, 'alice@laptop', null, 'Root');
    const p2 = { ...makePost(2, 'coder@laptop', 1, 'Folded reply'), fusedIntoSeq: 3 };
    const p3 = { ...makePost(3, 'alice@laptop', 1, 'Fused agreement'), fusedSourceSeqs: [2] };
    const thread = makeThread([p1, p2, p3]);
    thread.items = [
      p1,
      p2,
      {
        type: 'run',
        id: 'run-folded-done',
        runId: 'r-done',
        agent: 'coder@laptop',
        triggeredBySeq: 2,
        status: 'completed',
        startedAt: '15:01:01',
        duration: '2s',
        summary: 'Historical completed run on folded post',
        events: [],
      },
      {
        type: 'run',
        id: 'run-folded-live',
        runId: 'r-live',
        agent: 'coder@laptop',
        triggeredBySeq: 2,
        status: 'running',
        startedAt: '15:01:05',
        duration: '1s',
        summary: 'Still running',
        events: [],
      },
      p3,
    ];

    const stream = buildThreadStreamData(thread);
    expect(stream.orphanRuns.map((r) => r.runId)).toEqual(['r-live']);
    expect(stream.entryBySeq.get(3)?.foldedPosts.map((p) => p.seq)).toEqual([2]);
  });
});

describe('bounded reply windows', () => {
  const posts = Array.from({ length: 251 }, (_, i) => makePost(i + 1, 'alice@laptop', i ? 1 : null));
  const data = buildThreadStreamData(makeThread(posts));

  it('slides both ways without dropping the root, duplicating or skipping replies', () => {
    let window = LATEST_REPLIES;
    const visited = new Set<number>();
    for (const direction of ['earlier', 'newer'] as const) {
      for (let i = 0; i < 20; i++) {
        const { start, end, newer } = replyRange(data, window);
        const units = buildStreamUnits(data, { window });
        const seqs = units.flatMap((u) => u.kind === 'post' ? [u.entry.post.seq] : []);
        expect(seqs).toEqual([1, ...posts.slice(start, end).map((p) => p.seq)]);
        expect(seqs.length).toBeLessThanOrEqual(MAX_VISIBLE_REPLIES + 1);
        for (const seq of seqs) visited.add(seq);
        expect(units.reduce((total, u) => total + (u.kind === 'fold' ? u.count : 1), 0)).toBe(posts.length);
        if (direction === 'earlier' ? start === 1 : !newer) break;
        window = moveReplyWindow(data, window, direction);
        const next = replyRange(data, window);
        if (direction === 'earlier') expect(next.start).toBe(Math.max(1, start - 20));
        else expect(next.end).toBe(Math.min(posts.length, end + 20));
      }
      expect(visited.size).toBe(posts.length);
      visited.clear();
    }
    expect(replyRange(data, window).newer).toBe(0);
  });

  it('holds the target in place as posts arrive or older history loads, even with sequence gaps', () => {
    const initial = buildThreadStreamData(makeThread(posts.slice(30, 180).filter((p) => p.seq !== 100)));
    const window = windowAroundPost(initial, 101);
    const loaded = buildThreadStreamData(makeThread(posts.filter((p) => p.seq !== 100)));
    const replies = (stream: typeof data) => buildStreamUnits(stream, { window })
      .flatMap((u) => u.kind === 'post' ? [u.entry.post.seq] : []).slice(1);
    expect(replies(initial)[10]).toBe(101);
    expect(replies(loaded)).toEqual(replies(initial));
    expect(replyRange(loaded, window).newer - replyRange(initial, window).newer).toBe(71);
    expect(replyRange(loaded, LATEST_REPLIES).newer).toBe(0);
  });

  it('surfaces pending holds and viewer mentions while bounding even a full backlog', () => {
    const thread = makeThread(posts.map((p) => p.seq === 20 ? { ...p, unhandledMentionFor: ['alice@laptop'] } : p));
    const hold = { ...INITIAL_EXECUTION_HOLDS[0]!, threadId: thread.id, homeSite: thread.hostSite, triggerPostSeq: 10, status: 'pending' as const };
    const units = buildStreamUnits(buildThreadStreamData(thread, [hold]), { viewer: 'alice@laptop' });
    expect(units.flatMap((u) => u.kind === 'post' ? [u.entry.post.seq] : []).slice(0, 3)).toEqual([1, 10, 20]);
    const backlog = buildThreadStreamData(makeThread(posts.map((p) => ({ ...p, unhandledMentionFor: ['alice@laptop'] }))));
    expect(buildStreamUnits(backlog, { viewer: 'alice@laptop' }).filter((u) => u.kind === 'post')).toHaveLength(101);
  });
});

describe('chain counts', () => {
  it('matches the isolated chain for every node of branching trees, direct posts and overlapping quotes', () => {
    const forest = Array.from({ length: 160 }, (_, i) =>
      makePost(i + 1, 'bob@laptop', i % 23 === 0 ? null : Math.max(1, Math.floor(i / 3))));
    const fused = [
      makePost(1, 'alice@laptop', null),
      { ...makePost(2, 'bob@laptop', 1), fusedIntoSeq: 4 },
      makePost(3, 'alice@laptop', 2),
      makePost(4, 'alice@laptop', 1),
    ];
    for (const thread of [makeThread(forest), makeThread(fused), INITIAL_THREADS.find((t) => t.id === 'th-58')!]) {
      const data = buildThreadStreamData(thread);
      for (const post of data.posts) {
        const entry = data.entryBySeq.get(post.seq)!;
        expect(chainCountFor(data, entry)).toBe(computeIsolatedChainEntries(data, entry.post.seq).length);
      }
    }
  });

  it('counts deep chains iteratively without filtering the full history for each visible post', () => {
    const posts = Array.from({ length: 10_000 }, (_, i) => makePost(i + 1, 'bob@laptop', i || null));
    const data = buildThreadStreamData(makeThread(posts));
    expect(data.chainCounts).not.toBeNull();
    const units = buildStreamUnits(data, { window: { size: 100 } });
    expect(units.every((u) => u.kind !== 'post' || u.chainCount === posts.length)).toBe(true);
  });
});

describe('incremental reply indexing', () => {
  it('keeps old trees immutable and matches a fresh build as branches grow and fork', () => {
    const build = createThreadStreamBuilder();
    const posts: ThreadPostItem[] = [];
    const parents = [null, 1, 2, 2, 4, 1, 2, null, 8, 1, 5, 5, 5, 12];
    for (const [i, parent] of parents.entries()) {
      const previous = build(makeThread(posts.slice()), [], false);
      const before = previous.chainCounts?.slice();
      posts.push(makePost(i + 1, 'alice@laptop', parent));
      const next = build(makeThread(posts.slice()), [], false);
      expect(next.tree).not.toBeNull();
      expect(previous.chainCounts).toEqual(before);
      expect(next.tree).toEqual(buildThreadStreamData(makeThread(posts.slice())).tree);
      for (const post of posts) {
        const entry = next.entryBySeq.get(post.seq)!;
        expect(chainCountFor(next, entry)).toBe(computeIsolatedChainEntries(next, post.seq).length);
        expect(entry.causalChildSeqs).toEqual(posts.filter((p) => p.inReplyTo === post.seq).map((p) => p.seq));
      }
    }
  });

  it('skips parsing prior bodies on append and reuses links with fresh receipts', () => {
    const build = createThreadStreamBuilder();
    let reads = 0;
    const root = { ...makePost(1, 'alice@laptop', null), get body() { reads++; return 'Root'; } };
    const child = makePost(3, 'bob@laptop', 1, '> @alice (#1) wrote: Root\n\nReply');
    const first = build(makeThread([root]), [], false);
    const initial = reads;
    const next = build(makeThread([root, child]), [], false);
    expect(reads).toBe(initial);
    expect(first.entryBySeq.get(1)?.causalChildSeqs).toEqual([]);
    expect(next.entryBySeq.get(3)?.extracted.stackedQuotes[0]?.seq).toBe(1);
    const updated = { ...child, unhandledMentionFor: ['alice@laptop'] };
    const refresh = build(makeThread([root, updated]), [], false);
    expect(refresh.tree?.parent).toBe(next.tree?.parent);
    expect(refresh.entryBySeq.get(3)?.post).toBe(updated);
    expect(refresh.attention).toEqual([1]);
    expect(next.attention).toEqual([]);
  });

  it('relinks gaps on prepend, replaces edited links and falls back for cross-post quotes', () => {
    const build = createThreadStreamBuilder();
    const root = makePost(5, 'alice@laptop', null);
    const middle = makePost(10, 'bob@laptop', 5);
    const tail = makePost(21, 'bob@laptop', 5);
    const partial = build(makeThread([middle, tail]), [], false);
    expect(partial.entryBySeq.get(21)?.causalParentSeqs).toEqual([]);
    const loaded = build(makeThread([root, middle, tail]), [], false);
    expect(loaded.entryBySeq.get(5)?.nonAdjacentChildSeqs).toEqual([21]);
    expect(loaded.entryBySeq.has(11)).toBe(false);
    const edited = build(makeThread([root, middle, { ...tail, inReplyTo: 10 }]), [], false);
    expect(edited.entryBySeq.get(10)?.causalChildSeqs).toEqual([21]);
    const cross = { ...tail, body: '> @bob (#10) wrote: Earlier\n\nSee both' };
    const graph = build(makeThread([root, middle, cross]), [], false);
    expect(graph.tree).toBeNull();
    expect(graph.entryBySeq.get(21)?.causalParentSeqs).toEqual([5, 10]);
    expect(computeIsolatedChainEntries(graph, 21).map((e) => e.post.seq)).toEqual([5, 10, 21]);
    const unordered = build(makeThread([middle, root, tail]), [], false);
    expect(unordered.tree).toBeNull();
    expect(unordered.entryBySeq.get(5)?.causalChildSeqs).toEqual([10, 21]);
  });
});

describe('fuse reply-chain selection helpers', () => {
  it('computes maximal linear active chain and stops at forks and folded posts', () => {
    const posts: ThreadPostItem[] = [
      { ...makePost(1, 'alice@laptop', null), fusedIntoSeq: 99 },
      makePost(2, 'bob@laptop', 1),
      makePost(3, 'alice@laptop', 2),
      makePost(4, 'bob@laptop', 3),
      makePost(5, 'carol@laptop', 3), // fork at #3
      makePost(6, 'alice@laptop', 4),
    ];
    const data = buildThreadStreamData(makeThread(posts));
    // From #2: cannot walk up past folded #1, stops down at fork #3
    expect(computeFusibleReplyChain(2, data)).toEqual([2, 3]);
    // From #4: walks up through #3 -> #2 (stops before folded #1) and down to #6
    expect(computeFusibleReplyChain(4, data)).toEqual([2, 3, 4, 6]);
    // Folded post returns empty
    expect(computeFusibleReplyChain(1, data)).toEqual([]);
  });

  it('checks compatibility against current fuse selection', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null),
      makePost(2, 'bob@laptop', 1),
      makePost(3, 'carol@laptop', 1), // sibling of #2
      makePost(4, 'alice@laptop', 2),
      { ...makePost(5, 'bob@laptop', 4), fusedIntoSeq: 9 },
    ];
    const data = buildThreadStreamData(makeThread(posts));
    expect(isPostCompatibleWithFuseSelection(3, [], data.postsBySeq)).toBe(true);
    expect(isPostCompatibleWithFuseSelection(4, [1, 2], data.postsBySeq)).toBe(true);
    expect(isPostCompatibleWithFuseSelection(3, [1, 2], data.postsBySeq)).toBe(false);
    expect(isPostCompatibleWithFuseSelection(5, [1, 2], data.postsBySeq)).toBe(false);
    expect(isPostCompatibleWithFuseSelection(2, [2], data.postsBySeq)).toBe(true);
  });

  it('skips off-branch posts during drag sweep when endpoints lie on one chain', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null),
      makePost(2, 'bob@laptop', 1),
      makePost(3, 'carol@laptop', 1), // interleaved off-branch post
      makePost(4, 'alice@laptop', 2),
      makePost(5, 'dave@laptop', 3),  // off-branch reply
      makePost(6, 'bob@laptop', 4),
    ];
    const data = buildThreadStreamData(makeThread(posts));
    const swept = resolveDragFuseSelection(1, [1, 2, 3, 4, 5, 6], data.postsBySeq);
    expect(swept).toEqual({ seqs: [1, 2, 4, 6], skippedOffBranch: 2 });

    // Endpoints on different branches keep raw sweep so conflict UI can guide user
    const conflict = resolveDragFuseSelection(2, [2, 3, 5], data.postsBySeq);
    expect(conflict).toEqual({ seqs: [2, 3, 5], skippedOffBranch: 0 });
  });

  it('finds the longest valid reply chain subset from a conflicted selection', () => {
    const posts: ThreadPostItem[] = [
      makePost(1, 'alice@laptop', null),
      makePost(2, 'bob@laptop', 1),
      makePost(3, 'carol@laptop', 1),
      makePost(4, 'alice@laptop', 2),
      makePost(5, 'bob@laptop', 4),
    ];
    const data = buildThreadStreamData(makeThread(posts));
    expect(findBestFuseChainSubset([1, 2, 3, 4, 5], data.postsBySeq)).toEqual([1, 2, 4, 5]);
    expect(findBestFuseChainSubset([2, 3], data.postsBySeq)).toEqual([]);
  });
});
