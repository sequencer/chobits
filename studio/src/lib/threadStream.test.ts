import { describe, expect, it } from 'vitest';
import { INITIAL_EXECUTION_HOLDS, INITIAL_THREADS } from '../__tests__/fixtures';
import type { Thread, ThreadPostItem } from '../types/models';
import {
  buildStreamUnits,
  buildThreadStreamData,
  computeIsolatedChainEntries,
  extractPostQuotes,
  formatStructuredQuoteBlock,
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
    const units = buildStreamUnits(stream, { tailKeepCount: 3 });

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
    const units = buildStreamUnits(stream, { expandAll: true });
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
    expect(stream.entries).toHaveLength(24);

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
