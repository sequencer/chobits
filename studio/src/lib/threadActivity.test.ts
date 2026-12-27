import { describe, expect, it } from 'vitest';
import { INITIAL_EXECUTION_HOLDS, INITIAL_IDENTITIES, INITIAL_THREADS } from '../__tests__/fixtures';
import type { Thread, ThreadPostItem, ThreadRunItem, ThreadTimelineItem } from '../types/models';
import { runningAgentsFor, mentionAttendees, threadActivity, threadAttention, updateThreadActivity } from './threadActivity';
import {
  computeSummaryRefreshAnchor, hasActiveThreadTurn, isThreadSummaryRefreshing, resolveEffectiveSummaryAgent,
} from './threadSummaryController';

const alice = 'alice@laptop';
const bob = 'bob@laptop';
const agent = 'codex-5.3@laptop';
const other = 'qwen-coder@laptop';
function post(seq: number, author = bob, targets: string[] = []): ThreadPostItem {
  return {
    type: 'post', id: String(seq), seq, author, createdAt: '', body: '', inReplyTo: null,
    mentions: [], attachments: [], triggeredRuns: [], unreadFor: targets, unhandledMentionFor: targets,
  };
}
function run(status: ThreadRunItem['status'], kind?: string): ThreadRunItem {
  return {
    type: 'run', id: 'run', runId: 'run', agent: other, status, kind, triggeredBySeq: 1,
    startedAt: '', duration: '', summary: '', events: [],
  };
}
function thread(items: ThreadTimelineItem[]): Thread {
  return {
    ...INITIAL_THREADS[0]!, hostSite: 'laptop', items, participants: [], summaryAgent: null,
    summary: '', summaryPostSeq: 0,
  };
}

describe('cached thread activity', () => {
  it('reuses the snapshot for the same viewer and handles aliases, self posts and duplicate flags', () => {
    const items = [
      post(1, bob, ['Alice@LAPTOP', alice]), post(2, 'Alice@laptop', [alice, bob]),
      post(3, agent, ['alice@another-site']), post(4, agent, ['old-name~123@laptop']),
    ];
    const first = threadAttention(items, alice);
    expect(first.unreadCount).toBe(1);
    expect(first.mentions).toEqual([items[0]]);
    expect(threadAttention(items, alice)).toBe(first);
    expect(threadAttention(items, bob).mentions).toEqual([items[1]]);
    expect(threadAttention(items, 'new-name@laptop~123').mentions).toEqual([items[3]]);
    expect(threadAttention(items, alice)).toEqual(first);
  });

  it('keeps read and handled flags independent and preserves earlier snapshots', () => {
    const items = [post(1, agent, [alice, bob]), post(5, agent, [alice])];
    const read = updateThreadActivity(items, alice, { read: true });
    expect(threadAttention(read, alice)).toMatchObject({ unreadCount: 0, mentions: read });
    expect(updateThreadActivity(read, alice, { read: true })).toBe(read);
    const handled = updateThreadActivity(read, alice, { handleMentions: 5 });
    expect(threadAttention(handled, alice).mentions).toEqual([read[0]]);
    expect(threadAttention(handled, bob).unreadCount).toBe(1);
    const cleared = updateThreadActivity(handled, alice, { handleMentions: 'all' });
    expect(threadAttention(cleared, alice).mentions).toEqual([]);
    expect(threadAttention(cleared, bob).mentions).toEqual([cleared[0]]);
    expect(threadAttention(items, alice)).toMatchObject({ unreadCount: 2, mentions: items });
  });

  it('updates a local reply without revisiting unflagged posts and agrees with a full rebuild', () => {
    let reads = 0;
    const items = [{ ...post(9), get author() { reads++; return bob; } }, post(3, agent, [alice])];
    const prev = threadActivity(items);
    const initialReads = reads;
    const reply = post(10, alice, [bob]);
    const next = updateThreadActivity(items, alice, {
      read: true, handleMentions: 'all', reply,
      events: [{ type: 'event', id: 'e', createdAt: '', action: 'joined', actor: alice }],
    });
    expect(threadActivity(next).maxPostSeq).toBe(10);
    expect(threadActivity(next).authors.get(alice)).toBe(2);
    expect(prev.authors.has(alice)).toBe(false);
    expect(prev.maxPostSeq).toBe(9);
    expect(reads).toBe(initialReads);
    expect(threadActivity(next)).toEqual(threadActivity(next.slice()));
    expect(threadAttention(next, alice).unreadCount).toBe(0);
    expect(threadAttention(next, bob).mentions).toEqual([reply]);
  });

  it('invalidates on equal-length replacements, prepends and run state changes', () => {
    const old = thread([post(9, agent, [alice]), run('running')]);
    expect(hasActiveThreadTurn(old)).toBe(true);
    expect(computeSummaryRefreshAnchor(old, INITIAL_IDENTITIES)).toBeNull();
    const updated = thread([post(9), run('completed')]);
    expect(hasActiveThreadTurn(updated)).toBe(false);
    expect(computeSummaryRefreshAnchor(updated, INITIAL_IDENTITIES)).toBe(9);
    expect(threadAttention(updated.items, alice).mentions).toEqual([]);
    expect(threadAttention(old.items, alice).unreadCount).toBe(1);
    const extended = thread([post(2, agent, [alice]), ...updated.items]);
    expect(threadActivity(extended.items).maxPostSeq).toBe(9);
    expect(threadAttention(extended.items, alice).unreadCount).toBe(1);
    const refresh = thread([post(9), run('running', 'summary_refresh')]);
    expect(isThreadSummaryRefreshing(refresh)).toBe(true);
    expect(computeSummaryRefreshAnchor(thread([post(9), run('completed', 'summary_refresh')]), INITIAL_IDENTITIES)).toBeNull();
  });

  it('checks the current identities, summary coverage and site-specific holds with unchanged items', () => {
    const t = { ...thread([post(1, agent), post(4)]), threadId: 'canonical' };
    const hold = { ...INITIAL_EXECUTION_HOLDS[0]!, homeSite: t.hostSite, threadId: t.threadId, status: 'pending' as const };
    expect(computeSummaryRefreshAnchor(t, [])).toBeNull();
    expect(computeSummaryRefreshAnchor(t, INITIAL_IDENTITIES)).toBe(4);
    expect(computeSummaryRefreshAnchor(t, INITIAL_IDENTITIES, [hold])).toBeNull();
    expect(computeSummaryRefreshAnchor(t, INITIAL_IDENTITIES, [{ ...hold, homeSite: 'elsewhere' }])).toBe(4);
    expect(computeSummaryRefreshAnchor({ ...t, summaryPostSeq: 4 }, INITIAL_IDENTITIES)).toBeNull();
    expect(computeSummaryRefreshAnchor({ ...t, summary: 'covered', summaryPostSeq: undefined }, INITIAL_IDENTITIES)).toBeNull();
    expect(computeSummaryRefreshAnchor({ ...t, summaryPostSeq: 1 }, INITIAL_IDENTITIES)).toBe(4);
  });

  it('picks the latest active local author ahead of runs and participants, respecting a pin', () => {
    const t = thread([post(1, agent), post(2, other), post(3, agent), run('completed')]);
    expect(resolveEffectiveSummaryAgent(t, INITIAL_IDENTITIES).address).toBe(agent);
    const archived = INITIAL_IDENTITIES.map((id) => id.address === agent ? { ...id, archived: true } : id);
    expect(resolveEffectiveSummaryAgent(t, archived).address).toBe(other);
    expect(resolveEffectiveSummaryAgent({ ...t, summaryAgent: other }, INITIAL_IDENTITIES).address).toBe(other);
    expect(resolveEffectiveSummaryAgent(thread([post(1), run('completed')]), INITIAL_IDENTITIES).address).toBe(other);
    expect(resolveEffectiveSummaryAgent({
      ...thread([post(1), run('completed', 'summary_refresh')]),
      participants: [{ address: agent, subscribed: true }],
    }, INITIAL_IDENTITIES).address).toBe(agent);
  });
});

it('ranks mention candidates by the most recent post alias or run, including summary activity', () => {
  const t = thread([post(1, alice), post(2, 'Alice@LAPTOP'), post(3, alice), run('running', 'summary_refresh')]);
  const result = mentionAttendees(t);
  expect(result.lastActivity.get(alice)).toBe(2);
  expect(result.lastActivity.get(other)).toBe(3);
  const activity = threadActivity(t.items);
  expect(activity.postCount).toBe(3);
  expect(activity.runningCount).toBe(1);
  expect(activity.runAgents.has(other)).toBe(false);
  const replied = updateThreadActivity(t.items, alice, { reply: post(4, alice) });
  expect(threadActivity(replied).postCount).toBe(4);
  expect(threadActivity(t.items).postCount).toBe(3);
});

it('counts live agents without treating queued work as running', () => {
  const queued = thread([{ ...run('running'), deliveryStage: 'queued' }]);
  expect(hasActiveThreadTurn(queued)).toBe(true);
  expect(runningAgentsFor(queued)).toEqual([]);
  expect(runningAgentsFor({ ...queued, detailLoaded: false, runningAgents: [agent] })).toEqual([agent]);
  expect(runningAgentsFor({ ...queued, detailLoaded: true, runningAgents: [agent] })).toEqual([]);
});

it('preserves later mentions and unread flags past the clicked watermark', () => {
  const next = updateThreadActivity([post(4, bob, [alice]), post(5, bob, [alice])], alice, {
    handleMentions: 'all', upToSeq: 4,
  });
  expect(threadAttention(next, alice).mentions.map((p) => p.seq)).toEqual([5]);
  expect(threadAttention(next, alice).unreadCount).toBe(1);
});
