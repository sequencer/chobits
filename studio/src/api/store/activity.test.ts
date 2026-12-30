import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_THREADS } from '../../__tests__/fixtures';
import type { Thread } from '../../types/models';
import * as api from '../httpClient';
import { getThreadAccessHelper } from '../studioPermissions';
import { createActivityActions } from './activity';

afterEach(() => { vi.restoreAllMocks(); });

it('acknowledges only the observed sequence and keeps mentions pending', () => {
  const send = vi.spyOn(api, 'apiMarkThreadRead').mockResolvedValue(undefined);
  const viewer = 'alice@laptop';
  let thread: Thread = {
    ...INITIAL_THREADS[0]!, starter: viewer, items: [], currentSeq: 12,
    unreadCount: 2, readUpToSeq: 10, firstUnreadSeq: 11, unhandledMentionSeqs: [11],
  };
  const actions = createActivityActions({
    connected: true,
    read: () => ({
      viewer, threads: [thread], threadsById: new Map([[thread.id, thread]]),
      getThreadAccess: (t) => getThreadAccessHelper(t, null, viewer, true),
    }),
    mapThread: (_, update) => { thread = update(thread); },
    setThreads: vi.fn(),
    handleMutationFailure: vi.fn(),
  });

  actions.markThreadRead(thread.id, 11);
  expect(thread).toMatchObject({ unreadCount: 2, readUpToSeq: 10, firstUnreadSeq: 11 });
  expect(send).not.toHaveBeenCalled();

  actions.markThreadRead(thread.id, 12);
  expect(thread).toMatchObject({ unreadCount: 0, readUpToSeq: 12, firstUnreadSeq: null });
  expect(thread.unhandledMentionSeqs).toEqual([11]);
  expect(send).toHaveBeenCalledExactlyOnceWith(thread.id, 12);
});

it.each([true, false])('updates the landing target when handling the first unread mention (cached=%s)', (cached) => {
  const viewer = 'alice@laptop';
  const post = (seq: number) => ({
    type: 'post' as const, seq, id: String(seq), author: 'bob@laptop', body: 'Hello', createdAt: '',
    unreadFor: [viewer], unhandledMentionFor: [viewer], attachments: [], mentions: [], inReplyTo: null, triggeredRuns: [],
  });
  let thread: Thread = {
    ...INITIAL_THREADS[0]!, items: cached ? [post(11), post(14)] : [post(11)],
    readUpToSeq: 10, firstUnreadSeq: 11, unreadCount: 2, detailLoaded: true,
    unhandledMentionSeqs: [11, 14], unhandledMentions: [post(11), post(14)],
  };
  const actions = createActivityActions({
    connected: true,
    read: () => ({
      viewer, threads: [thread], threadsById: new Map([[thread.id, thread]]),
      getThreadAccess: (t) => getThreadAccessHelper(t, null, viewer, true),
    }),
    mapThread: (_, update) => { thread = update(thread); },
    setThreads: vi.fn(),
    handleMutationFailure: vi.fn(),
  });
  vi.spyOn(api, 'apiMarkMentionHandled').mockResolvedValue(undefined);
  actions.markMentionHandled(thread.id, 11);
  expect(thread).toMatchObject({ unreadCount: 1, readUpToSeq: 10, detailLoaded: cached });
  expect(thread.firstUnreadSeq).toBe(cached ? 14 : undefined);
  actions.markMentionHandled(thread.id, 14);
  expect(thread.unreadCount).toBe(0);
});
