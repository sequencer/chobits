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
    unreadCount: 2, unhandledMentionSeqs: [11],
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
  expect(thread.unreadCount).toBe(2);
  expect(send).not.toHaveBeenCalled();

  actions.markThreadRead(thread.id, 12);
  expect(thread.unreadCount).toBe(0);
  expect(thread.unhandledMentionSeqs).toEqual([11]);
  expect(send).toHaveBeenCalledExactlyOnceWith(thread.id, 12);
});
