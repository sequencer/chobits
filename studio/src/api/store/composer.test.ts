import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../../__tests__/fixtures';
import type { Thread } from '../../types/models';
import * as api from '../httpClient';
import { createComposerActions } from './composer';

function fixture(remote: boolean, draft: string, skipped: Record<string, boolean> = {}) {
  const viewer = INITIAL_IDENTITIES[0]!.address;
  let thread: Thread = {
    ...INITIAL_THREADS[0]!,
    status: 'open',
    localSiteId: 'laptop',
    hostSite: remote ? 'idc' : 'laptop',
    syncStatus: remote ? 'synced' : 'home',
    items: [],
    participants: [{ address: viewer, subscribed: true, role: 'creator' }],
  };
  const actions = createComposerActions({
    read: () => ({
      viewer,
      identities: INITIAL_IDENTITIES,
      threadsById: new Map([[thread.id, thread]]),
      composerAttachmentsByThread: {},
      composerQuoteModeByThread: {},
      composerQuotesByThread: {},
      replyTargetByThread: {},
      skippedWakeByThread: { [thread.id]: skipped },
      getThreadAccess: () => ({
        canRead: true,
        canTalk: true,
        canAdmin: true,
        roleLabel: 'Creator',
        role: 'creator',
        isCreator: true,
        project: null,
      }),
    }),
    loc: () => 'en',
    handleMutationFailure: vi.fn(),
    updateDrafts: vi.fn(),
    readDraft: () => draft,
    mapThread: (_, update) => { thread = update(thread); },
    setThreads: vi.fn(),
    setComposerAttachmentsByThread: vi.fn(),
    setReplyTargetByThread: vi.fn(),
    setComposerQuotesByThread: vi.fn(),
    setComposerQuoteModeByThread: vi.fn(),
    setSkippedWakeByThread: vi.fn(),
    setExecutionHolds: vi.fn(),
  });
  return { actions, thread };
}

afterEach(() => vi.restoreAllMocks());

it.each([false, true])('submits explicit Silent Note intent even with an empty wake plan (remote: %s)', async (remote) => {
  const post = vi.spyOn(api, 'apiCreatePost').mockResolvedValue({ status: 'pending', pending: true });
  const { actions, thread } = fixture(remote, 'Keep this in the thread');
  expect(actions.submitPost(thread.id, { silent: true })).toBe(true);
  expect(post).toHaveBeenCalledWith(thread.id, expect.objectContaining({
    body: 'Keep this in the thread',
    silent: true,
    skippedTargets: [],
  }));
  await Promise.resolve();
});

it('preserves selective skip intent on an ordinary post', async () => {
  const post = vi.spyOn(api, 'apiCreatePost').mockResolvedValue({ status: 'committed' });
  const target = INITIAL_IDENTITIES[4]!.address;
  const { actions, thread } = fixture(false, `@${target} shared context`, { [target]: true });
  expect(actions.submitPost(thread.id, undefined)).toBe(true);
  expect(post.mock.calls[0]![1].skippedTargets).toEqual([target]);
  expect(post.mock.calls[0]![1].silent).toBeUndefined();
  await Promise.resolve();
});
