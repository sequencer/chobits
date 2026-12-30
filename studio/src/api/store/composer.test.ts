import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../../__tests__/fixtures';
import { beginDraftSecretMint, clearMintedSecretLeases, getDraftSecretGrants } from '../../lib/secretLeaseTokens';
import type { Attachment, Thread } from '../../types/models';
import * as api from '../httpClient';
import { createComposerActions } from './composer';

function fixture(
  remote: boolean,
  initialDraft: string,
  skipped: Record<string, boolean> = {},
  initialAttachments: Attachment[] = [],
) {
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
  let drafts: Record<string, string> = { [thread.id]: initialDraft };
  let attachmentsByThread: Record<string, Attachment[]> = { [thread.id]: initialAttachments };
  const formatActionError = vi.fn((err: unknown) => (err instanceof Error ? err.message : String(err)));

  const actions = createComposerActions({
    connected: true,
    read: () => ({
      viewer,
      identities: INITIAL_IDENTITIES,
      threadsById: new Map([[thread.id, thread]]),
      composerAttachmentsByThread: attachmentsByThread,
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
    formatActionError,
    updateDrafts: (updater) => { drafts = updater(drafts); },
    readDraft: (tid) => drafts[tid],
    mapThread: (_, update) => { thread = update(thread); },
    setThreads: vi.fn(),
    setComposerAttachmentsByThread: (updater) => {
      attachmentsByThread = typeof updater === 'function' ? updater(attachmentsByThread) : updater;
    },
    setReplyTargetByThread: vi.fn(),
    setComposerQuotesByThread: vi.fn(),
    setComposerQuoteModeByThread: vi.fn(),
    setSkippedWakeByThread: vi.fn(),
    setExecutionHolds: vi.fn(),
  });
  return {
    actions,
    getThread: () => thread,
    getDraft: () => drafts[thread.id] ?? '',
    getAttachments: () => attachmentsByThread[thread.id] ?? [],
    formatActionError,
    thread,
  };
}

afterEach(() => { clearMintedSecretLeases(); vi.restoreAllMocks(); });

it.each([false, true])('retries a failed secret grant, then leaves copied names inert (remote: %s)', async (remote) => {
  const post = vi.spyOn(api, 'apiCreatePost').mockRejectedValueOnce(new Error('Rejected'))
    .mockResolvedValueOnce({ status: 'rejected', error: 'Try again' }).mockResolvedValue({ status: 'pending' });
  const body = 'Use the attached secret';
  const { actions, thread, getDraft } = fixture(remote, body);
  beginDraftSecretMint(thread.id)([{
    siteId: 'laptop',
    secretName: 'REPO_TOKEN', leaseId: 'grant', secretId: 'secret', ttlSpec: '1h',
    maxUses: 5, expiresAt: '2099-01-01T00:00:00Z', uri: 'chobits-secret-ref://REPO_TOKEN@laptop',
  }]);
  expect((await actions.submitPost(thread.id, undefined)).ok).toBe(false);
  expect(getDraft()).toBe(body);
  expect((await actions.submitPost(thread.id, undefined)).ok).toBe(false);
  expect(getDraft()).toBe(body);
  expect((await actions.submitPost(thread.id, { silent: true })).ok).toBe(true);
  expect(post.mock.calls[2]![1].body).toBe(body + '\n\n🔒$REPO_TOKEN@laptop');
  actions.setComposerDraft(thread.id, '🔒$REPO_TOKEN@laptop');
  await actions.submitPost(thread.id, undefined);
  expect(post.mock.calls.map(([, payload]) => payload.secretLeaseIds)).toEqual([['grant'], ['grant'], ['grant'], undefined]);
});

it('keeps direct posts separate and sends attachment-only composer posts', async () => {
  const post = vi.spyOn(api, 'apiCreatePost').mockResolvedValue({ status: 'committed' });
  const { actions, thread } = fixture(false, '');
  beginDraftSecretMint(thread.id)([{
    siteId: 'laptop', secretName: 'REPO_TOKEN', leaseId: 'grant', secretId: 'secret', ttlSpec: '1h',
    maxUses: 5, expiresAt: '2099-01-01T00:00:00Z', uri: 'chobits-secret-ref://REPO_TOKEN@laptop',
  }]);
  await actions.submitPost(thread.id, { body: '> 🔒$REPO_TOKEN@laptop' });
  expect(post.mock.calls[0]![1].secretLeaseIds).toBeUndefined();
  await actions.submitPost(thread.id, undefined);
  expect(post.mock.calls[1]![1]).toMatchObject({ body: '🔒$REPO_TOKEN@laptop', secretLeaseIds: ['grant'] });
});

it('does not restore a failed grant to a new quote-only draft', async () => {
  vi.spyOn(api, 'apiCreatePost').mockRejectedValue(new Error('Rejected'));
  const { actions, thread } = fixture(false, '');
  beginDraftSecretMint(thread.id)([{
    siteId: 'laptop', secretName: 'REPO_TOKEN', leaseId: 'grant', secretId: 'secret', ttlSpec: '1h',
    maxUses: 5, expiresAt: '2099-01-01T00:00:00Z', uri: 'chobits-secret-ref://REPO_TOKEN@laptop',
  }]);
  const pending = actions.submitPost(thread.id, undefined);
  actions.addComposerQuote(thread.id, { seq: 1, author: thread.starter, excerpt: '🔒$REPO_TOKEN@laptop' }, undefined);
  expect((await pending).ok).toBe(false);
  expect(getDraftSecretGrants(thread.id)).toEqual([]);
});

it.each([false, true])('submits explicit Silent Note intent even with an empty wake plan (remote: %s)', async (remote) => {
  const post = vi.spyOn(api, 'apiCreatePost').mockResolvedValue({ status: 'pending', pending: true });
  const { actions, thread } = fixture(remote, 'Keep this in the thread');
  expect(await actions.submitPost(thread.id, { silent: true })).toEqual({ ok: true });
  expect(post).toHaveBeenCalledWith(thread.id, expect.objectContaining({
    body: 'Keep this in the thread',
    silent: true,
    skippedTargets: [],
  }));
});

it('preserves selective skip intent on an ordinary post', async () => {
  const post = vi.spyOn(api, 'apiCreatePost').mockResolvedValue({ status: 'committed' });
  const target = INITIAL_IDENTITIES[4]!.address;
  const { actions, thread } = fixture(false, `@${target} shared context`, { [target]: true });
  expect(await actions.submitPost(thread.id, undefined)).toEqual({ ok: true });
  expect(post.mock.calls[0]![1].skippedTargets).toEqual([target]);
  expect(post.mock.calls[0]![1].silent).toBeUndefined();
});

it('marks remote 200 pending response cleanly with durable operationId without erroring or duplicating', async () => {
  vi.spyOn(api, 'apiCreatePost').mockResolvedValue({
    status: 'pending',
    operationId: '42140c51-9d1a-4bb7-b834-71240f670259',
    pending: true,
  });
  const { actions, thread, getThread, formatActionError } = fixture(true, 'Patch waiting for bytes');
  expect(await actions.submitPost(thread.id, undefined)).toEqual({ ok: true });
  expect(getThread().pendingSubmissions).toEqual([
    expect.objectContaining({
      operationId: '42140c51-9d1a-4bb7-b834-71240f670259',
      status: 'pending',
      body: 'Patch waiting for bytes',
    }),
  ]);
  expect(getThread().pendingSubmissions).toHaveLength(1);
  expect(formatActionError).not.toHaveBeenCalled();
});

it.each([
  ['stage_expired', 409, 'Staged attachment expired', false],
  ['stage_expired', 409, 'Staged attachment expired', true],
  ['babylon_unavailable', 503, 'Babylon service is unavailable', false],
  ['babylon_unavailable', 503, 'Babylon service is unavailable', true],
])('restores composer draft and attachments on %s (%i, remote=%s)', async (code, status, message, remote) => {
  const att: Attachment = {
    name: 'design.patch',
    uri: `/fed/v1/blobs/${'b'.repeat(64)}`,
    path: 'design.patch',
    size: '12 B',
    kind: 'diff',
    isText: true,
    sha256: 'b'.repeat(64),
    mediaType: 'text/plain',
    sizeBytes: 12,
  };
  const err = new api.ApiError(status, message, { code });
  vi.spyOn(api, 'apiCreatePost').mockRejectedValueOnce(err);
  const { actions, thread, getThread, getDraft, getAttachments, formatActionError } = fixture(
    remote,
    'Please review attached patch',
    {},
    [att],
  );

  expect(await actions.submitPost(thread.id, undefined)).toEqual({ ok: false, error: message });
  expect(formatActionError).toHaveBeenCalledWith(err);

  expect(getDraft()).toBe('Please review attached patch');
  expect(getAttachments()).toEqual([att]);
  expect(getThread().items.filter((i) => i.type === 'post')).toHaveLength(0);
  expect(getThread().pendingSubmissions ?? []).toHaveLength(0);
});
