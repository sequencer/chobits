import { describe, expect, it, vi, afterEach } from 'vitest';
import {
  normalizeFuseCommitResult,
  normalizeFuseDraft,
  normalizeStudioBootstrap,
  normalizeSummaryMutationResult,
  normalizeThread,
} from './wireAdapters';
import { getThreadAccessHelper } from './studioPermissions';
import { resolveThreadFromRef } from '../lib/studioRouter';
import { mergeThreadDetail, mergeThreadSnapshot } from './studioHelpers';
import { matchesThreadIdentity } from '../types/models';
import { apiCommitFuseDraft, apiSteerStudioRun, apiUpdateFuseDraft } from './httpClient';

afterEach(() => {
  vi.restoreAllMocks();
});

describe('Phase 3 v3 wire contracts (R08, R09, R10, R12, R16, R17)', () => {
  it('R08: joined thread bootstrap with local rth-* ID, homeSite, canonical threadId, and viewerRole grants access and routes by canonical URI', () => {
    const rawBootstrap = {
      bootId: 'boot-1',
      currentSeq: 4,
      viewer: 'bob@site-b~22222222-2222-2222-2222-222222222222',
      isSiteAdmin: false,
      sites: [{ id: 'site-b', name: 'site-b', endpoint: 'http://b', status: 'online', isLocal: true }],
      identities: [],
      projects: [],
      threads: [
        {
          id: 'rth-local-999',
          localSiteId: 'site-b',
          homeSite: 'site-a',
          threadId: 'th-shared-42',
          iid: 1,
          projectId: null,
          title: 'Joined thread',
          status: 'open',
          creator: 'alice@site-a~11111111-1111-1111-1111-111111111111',
          currentSeq: 3,
          revision: 3,
          syncState: 'synced',
          role: 'talk',
          unreadCount: 2,
          readUpToSeq: 1,
          firstUnreadSeq: 2,
          unhandledMentionSeqs: [3],
          createdAt: '2026-12-26T00:00:00Z',
          updatedAt: '2026-12-26T00:01:00Z',
        },
      ],
      invitations: [],
      workerResources: [],
    };
    const boot = normalizeStudioBootstrap(rawBootstrap);
    const th = boot.threads[0]!;
    expect(th.id).toBe('rth-local-999');
    expect(th.threadId).toBe('th-shared-42');
    expect(th.hostSite).toBe('site-a');
    expect(th.viewerRole).toBe('talk');
    expect(th).toMatchObject({ unreadCount: 2, readUpToSeq: 1, firstUnreadSeq: 2 });
    expect(th.unhandledMentionSeqs).toEqual([3]);

    const access = getThreadAccessHelper(th, null, boot.viewer, false);
    expect(access.canRead).toBe(true);
    expect(access.canTalk).toBe(true);
    expect(access.canAdmin).toBe(false);

    const resolved = resolveThreadFromRef(boot.threads, 'chobits-thread://site-a/th-shared-42#post-3');
    expect(resolved?.id).toBe('rth-local-999');
  });

  it('R08: matchesThreadIdentity separates identical threadIds across two homes', () => {
    const thA = normalizeThread({
      id: 'rth-a',
      homeSite: 'site-a',
      threadId: 'th-collide',
      title: 'Home A',
      status: 'open',
    });
    const thB = normalizeThread({
      id: 'rth-b',
      homeSite: 'site-b',
      threadId: 'th-collide',
      title: 'Home B',
      status: 'open',
    });
    expect(matchesThreadIdentity(thA, { homeSite: 'site-a', threadId: 'th-collide' })).toBe(true);
    expect(matchesThreadIdentity(thA, { homeSite: 'site-b', threadId: 'th-collide' })).toBe(false);
    expect(matchesThreadIdentity(thB, { homeSite: 'site-b', threadId: 'th-collide' })).toBe(true);
  });

  it('R09: typed Fuse commit and summary receipts never masquerade as full threads', () => {
    const commitReceipt = normalizeFuseCommitResult({
      id: 'fd-123',
      threadId: 'th-1',
      status: 'pending',
      operationId: 'op-1',
    });
    expect(commitReceipt.status).toBe('pending');
    expect(() => normalizeFuseCommitResult('not-an-object')).toThrow();

    const summaryReceipt = normalizeSummaryMutationResult({
      threadId: 'th-1',
      summary: 'Updated summary',
      updatedAt: '2026-12-26T00:05:00Z',
    });
    expect(summaryReceipt.summary).toBe('Updated summary');
    expect(() => normalizeSummaryMutationResult(null)).toThrow();

    const draft = normalizeFuseDraft({
      id: 'fd-1',
      threadId: 'th-1',
      sourceSeqs: [1, 2],
      version: 3,
      status: 'reviewing',
      round: 2,
      draftMarkdown: '# Draft',
      comments: [],
      createdBy: 'alice@site-a~1',
      createdAt: '2026-12-26T00:00:00Z',
      updatedAt: '2026-12-26T00:01:00Z',
    });
    expect(draft.version).toBe(3);
  });

  it('R09 & R17: Fuse mutations send expectedVersion and steer sends a single canonical postSeq field', async () => {
    const fetchMock = vi.fn().mockImplementation(() =>
      Promise.resolve(
        new Response(JSON.stringify({ id: 'fd-1', threadId: 'th-1', status: 'committed', version: 4 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      ),
    );
    vi.stubGlobal('fetch', fetchMock);

    await apiUpdateFuseDraft('th-1', 'fd-1', { draftMarkdown: 'v4', expectedVersion: 3 });
    await apiCommitFuseDraft('th-1', 'fd-1', { draftMarkdown: 'final', expectedVersion: 4, idempotencyKey: 'idem-commit-1' });
    await apiSteerStudioRun('th-1', 'run-1', 'focus on tests', { postSeq: 7 });

    const bodies = fetchMock.mock.calls.map(([, init]) => JSON.parse(String((init as RequestInit).body)));
    expect(bodies[0]).toEqual({ draftMarkdown: 'v4', expectedVersion: 3 });
    expect(bodies[1]).toEqual({ draftMarkdown: 'final', expectedVersion: 4 });
    const commitHeaders = new Headers((fetchMock.mock.calls[1]![1] as RequestInit).headers);
    expect(commitHeaders.get('Idempotency-Key')).toBe('idem-commit-1');
    expect(bodies[2]).toEqual({ reason: 'focus on tests', postSeq: 7 });
    expect('post_seq' in bodies[2]).toBe(false);
  });

  it('keeps the global unread position across partial updates and clears it on an explicit read receipt', () => {
    const base = { id: 'th-1', homeSite: 'site-a', title: 'Long thread', status: 'open' };
    const summary = normalizeThread({ ...base, readUpToSeq: 5, firstUnreadSeq: 8, unreadCount: 2 });
    const detail = normalizeThread({ ...base, posts: [{ seq: 58, author: 'alice@site-a', body: 'tail' }] });
    const merged = mergeThreadDetail(summary, detail);
    expect(merged).toMatchObject({ readUpToSeq: 5, firstUnreadSeq: 8, unreadCount: 2 });
    const read = normalizeThread({ ...base, readUpToSeq: 58, firstUnreadSeq: null, unreadCount: 0 });
    expect(read.firstUnreadSeq).toBeNull();
    expect(mergeThreadSnapshot(merged, read, 'alice@site-a', {
      viewer: 'alice@site-a', getThreadAccess: () => ({ canRead: true }),
    })).toMatchObject({ readUpToSeq: 58, firstUnreadSeq: null });
  });

  it('R10: mergeThreadDetail preserves already-loaded older/folded posts and canonical metadata', () => {
    const prev = normalizeThread({
      id: 'rth-1',
      homeSite: 'site-a',
      threadId: 'th-1',
      title: 'Long thread',
      status: 'open',
      role: 'talk',
      detailLoaded: true,
      posts: [
        { seq: 1, author: 'alice@site-a~1', body: 'older post', created_at: '2026-12-26T00:00:00Z' },
        { seq: 51, author: 'alice@site-a~1', body: 'latest post', created_at: '2026-12-26T00:50:00Z' },
      ],
    });
    const next = normalizeThread({
      id: 'rth-1',
      homeSite: 'site-a',
      threadId: 'th-1',
      title: 'Long thread',
      status: 'open',
      detailLoaded: true,
      posts: [
        { seq: 51, author: 'alice@site-a~1', body: 'latest post updated', created_at: '2026-12-26T00:50:00Z' },
      ],
    });
    const merged = mergeThreadDetail(prev, next);
    const seqs = merged.items.filter((i) => i.type === 'post').map((i) => i.seq);
    expect(seqs).toContain(1);
    expect(seqs).toContain(51);
    expect(merged.viewerRole).toBe('talk');
  });
});
