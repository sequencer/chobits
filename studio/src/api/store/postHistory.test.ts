import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_THREADS } from '../../__tests__/fixtures';
import { postsOf, timelineThread } from '../../lib/threadHistory';
import type { Thread, ThreadPostItem } from '../../types/models';
import { mergeThreadDetail, mergeThreadSnapshot } from '../studioHelpers';
import * as api from '../httpClient';
import { createPostHistoryActions } from './postHistory';

it('merges older posts with changes that arrived during the request', async () => {
  const seed = INITIAL_THREADS[0]!;
  const post = seed.items.find((item) => item.type === 'post')!;
  const first = { ...post, seq: 1, id: 'first' };
  const second = { ...post, seq: 2, id: 'second' };
  const third = { ...post, seq: 3, id: 'third' };
  let thread: Thread = { ...seed, items: [third] };
  const actions = createPostHistoryActions({
    connected: true,
    read: () => ({ threadsById: new Map([[thread.id, thread]]) }),
    mapThread(id, update) {
      if (id === thread.id) thread = update(thread);
    },
  });
  const listPosts = vi.spyOn(api, 'apiListThreadPosts').mockResolvedValue({ posts: [first, second] });
  try {
    const pending = actions.loadOlderThreadPosts(thread.id);
    const live = { ...second, body: 'newer live version' };
    thread = { ...thread, items: [live, third] };
    await pending;
    expect(thread.items).toEqual([first, live, third]);
    await actions.loadOlderThreadPosts(thread.id);
    expect(listPosts).toHaveBeenCalledTimes(1);
    expect(listPosts).toHaveBeenCalledWith(thread.id, { before: 3, limit: 50, includeFolded: false });
  } finally {
    listPosts.mockRestore();
  }
});

it('bounds legacy accumulated history on the next live detail response', () => {
  const seed = INITIAL_THREADS[0]!;
  const post = seed.items.find((item) => item.type === 'post')!;
  const history = Array.from({ length: 150_000 }, (_, i) => ({ ...post, seq: i + 1 }));
  const tail = { ...post, seq: history.length + 1 };
  const refreshed = mergeThreadDetail(
    { ...seed, items: history },
    { ...seed, detailLoaded: true, items: [tail] },
  );
  expect(refreshed.items).toHaveLength(200);
  expect(refreshed.items[0]).toBe(history.at(-199));
  expect(refreshed.items.at(-1)).toBe(tail);
});

afterEach(() => { vi.restoreAllMocks(); });

function page(end: number, size = 50, step = 1) {
  const base = INITIAL_THREADS[0]!.items.find((item) => item.type === 'post')!;
  return Array.from({ length: size }, (_, i) => {
    const seq = end - (size - i - 1) * step;
    return { ...base, seq, id: String(seq) };
  });
}

const access = { viewer: 'alice@site-a', getThreadAccess: () => ({ canRead: true }) };
function snapshot(previous: Thread, next: Thread) {
  return mergeThreadSnapshot(previous, next, access.viewer, access);
}

it('retains detached history across repeated summaries while refreshing detail and counters', () => {
  const postHistory = { endSeq: 50, hasEarlier: false, includeFolded: false };
  const thread = { ...INITIAL_THREADS[0]!, detailLoaded: true, items: [...page(50), ...page(200)], postHistory };
  const summary = { ...thread, postHistory: undefined, detailLoaded: false, items: [], unreadCount: 3 };
  const pending = snapshot(snapshot(thread, summary), summary);
  expect(pending.detailLoaded).toBe(false);
  expect(pending.unreadCount).toBe(3);
  expect(pending.items).toBe(thread.items);
  expect(pending.postHistory).toBe(postHistory);
  const refreshed = mergeThreadDetail(pending, { ...summary, detailLoaded: true, items: page(201) });
  expect(postsOf(timelineThread(refreshed))).toEqual(page(50));
  expect(postsOf(refreshed).at(-1)?.seq).toBe(201);
});

it('does not carry cached posts into a revoked or different thread summary', () => {
  const thread = { ...INITIAL_THREADS[0]!, items: page(50) };
  const summary = { ...thread, detailLoaded: false, items: [] };
  expect(snapshot(thread, { ...summary, syncStatus: 'revoked' }).items).toEqual([]);
  expect(snapshot(thread, { ...summary, hostSite: 'other' }).items).toEqual([]);
  expect(snapshot(thread, { ...summary, threadId: 'other' }).items).toEqual([]);
});

it('merges partial run updates without replacing posts, missing runs or newer frames', () => {
  const seed = INITIAL_THREADS[0]!;
  const run = seed.items.find((item) => item.type === 'run')!;
  const live = { ...run, status: 'running' as const, lastCheckpointSeq: 5, streamPreview: 'latest' };
  const other = { ...run, runId: 'other' };
  const added = { ...run, runId: 'added' };
  const post = page(1, 1)[0]!;
  const thread = { ...seed, items: [post, live, other] };
  const stale = { ...live, lastCheckpointSeq: 4, streamPreview: 'old' };
  const next = snapshot(thread, { ...seed, detailLoaded: false, items: [stale, added] });
  expect(next.items).toEqual([post, live, other, added]);
  expect(next.detailLoaded).toBe(false);
});

it('isolates cached metadata and history across viewers, permission loss and prior revocation', () => {
  const seed = INITIAL_THREADS[0]!;
  const thread = { ...seed, unreadCount: 7, items: page(50), postHistory: { hasEarlier: true, includeFolded: false } };
  const summary = { ...seed, unreadCount: undefined, detailLoaded: false, items: [] };
  expect(mergeThreadSnapshot(thread, summary, 'bob@site-a', access)).toEqual({ ...summary, snapshotVersion: expect.any(Symbol) });
  expect(mergeThreadSnapshot(thread, summary, access.viewer, {
    ...access, getThreadAccess: () => ({ canRead: false }),
  })).toEqual({ ...summary, snapshotVersion: expect.any(Symbol) });
  expect(snapshot({ ...thread, syncStatus: 'revoked' }, summary)).toEqual({ ...summary, snapshotVersion: expect.any(Symbol) });
  const different = { ...summary, id: 'different', threadId: thread.threadId ?? thread.id };
  expect(snapshot(thread, different)).toEqual({ ...different, snapshotVersion: expect.any(Symbol) });
});

function historyFixture(items: Thread['items']) {
  let thread: Thread = { ...INITIAL_THREADS[0]!, detailLoaded: true, items };
  const actions = createPostHistoryActions({
    connected: true,
    read: () => ({ threadsById: new Map([[thread.id, thread]]) }),
    mapThread: (_, update) => { thread = update(thread); },
  });
  return {
    ...actions, id: thread.id, read: () => thread, visible: () => postsOf(timelineThread(thread)),
    refresh: (items: Thread['items']) => {
      thread = mergeThreadDetail(thread, { ...thread, postHistory: undefined, items });
    },
  };
}

it('fetches missing originals in order without replacing the timeline or including unrelated ancestors', async () => {
  const state = historyFixture(page(100));
  const before = state.read();
  const posts = page(5, 5);
  const fetchPost = vi.spyOn(api, 'apiGetThreadPost').mockResolvedValue({
    post: posts[4]!, chain: posts.slice(0, 4), replies: [],
  });
  const result = await state.loadThreadPostSources(state.id, [4, 5]);
  expect(result).toEqual({ posts: posts.slice(3) });
  expect(fetchPost).toHaveBeenCalledTimes(1);
  expect(fetchPost).toHaveBeenCalledWith(state.id, 5, { chain: true, includeFolded: true });
  expect(state.read()).toBe(before);
});

it('pages both ways across gaps and holds at most four pages plus the live tail', async () => {
  const newest = 1_000_001;
  const state = historyFixture(page(newest, 50, 2));
  vi.spyOn(api, 'apiListThreadPosts').mockImplementation(async (_, options) => {
    const end = options?.before ? options.before - 2 : options!.after! + 100;
    return { posts: page(end, 50, 2) };
  });
  for (let i = 1; i <= 100; i++) {
    await state.loadOlderThreadPosts(state.id);
    expect(state.visible()[0]!.seq).toBe(newest - 98 - i * 100);
    expect(state.visible().length).toBeLessThanOrEqual(200);
    expect(state.read().items.length).toBeLessThanOrEqual(250);
    expect(postsOf(state.read()).at(-1)?.seq).toBe(newest);
  }
  for (let i = 1; i <= 97; i++) {
    await state.loadThreadPage(state.id, 'newer', false);
    expect(state.visible().at(-1)?.seq).toBe(newest - (97 - i) * 100);
    expect(state.visible()).toHaveLength(200);
    expect(new Set(postsOf(state.read()).map((p) => p.seq)).size).toBe(state.read().items.length);
  }
  expect(state.read().postHistory?.endSeq).toBeUndefined();
});

it('keeps the reading window stable on live refresh and jumps to the current tail without a request', async () => {
  const state = historyFixture(page(500));
  const list = vi.spyOn(api, 'apiListThreadPosts').mockImplementation(async (_, options) => ({ posts: page(options!.before! - 1) }));
  for (let i = 0; i < 3; i++) await state.loadOlderThreadPosts(state.id);
  const before = state.visible();
  state.refresh(page(501));
  expect(state.visible()).toEqual(before);
  state.refresh(page(999));
  expect(state.visible()).toEqual(before);
  expect(state.read().items).toHaveLength(250);
  state.returnToLatest(state.id);
  expect(state.visible()).toEqual(page(999));
  expect(list).toHaveBeenCalledTimes(3);
});

it('deduplicates pending requests and ignores a late response after returning to latest', async () => {
  const state = historyFixture(page(500));
  let resolve!: (res: { posts: ThreadPostItem[] }) => void;
  const list = vi.spyOn(api, 'apiListThreadPosts').mockReturnValue(new Promise((r) => { resolve = r; }));
  const first = state.loadOlderThreadPosts(state.id);
  const second = state.loadOlderThreadPosts(state.id);
  expect(list).toHaveBeenCalledTimes(1);
  state.returnToLatest(state.id);
  resolve({ posts: page(450) });
  await Promise.all([first, second]);
  expect(state.visible()).toEqual(page(500));
});

it('retries errors, seeks evicted targets and stops at a short first page even if folded posts precede it', async () => {
  const state = historyFixture(page(1000));
  const list = vi.spyOn(api, 'apiListThreadPosts').mockRejectedValueOnce(new Error('offline'))
    .mockResolvedValueOnce({ posts: page(20, 16) });
  expect(await state.loadThreadPage(state.id, 'replace', false, 20)).toMatchObject({ error: 'offline' });
  expect(state.visible()).toEqual(page(1000));
  await state.loadThreadPage(state.id, 'replace', false, 20);
  expect(state.visible()).toEqual(page(20, 16));
  expect(list).toHaveBeenLastCalledWith(state.id, { before: 21, limit: 50, includeFolded: false });
  await state.loadOlderThreadPosts(state.id);
  expect(list).toHaveBeenCalledTimes(2);
});

it('preserves non-post activity through eviction and a jump back to the live page', async () => {
  const event = { type: 'event' as const, id: 'activity', actor: 'viewer', action: 'joined', createdAt: '12:00' };
  const state = historyFixture([...page(500), event]);
  vi.spyOn(api, 'apiListThreadPosts').mockImplementation(async (_, options) => ({ posts: page(options!.before! - 1) }));
  for (let i = 0; i < 6; i++) await state.loadOlderThreadPosts(state.id);
  expect(state.read().items).toHaveLength(251);
  expect(state.read().items.at(-1)).toBe(event);
  state.returnToLatest(state.id);
  expect(state.read().items).toEqual([...page(500), event]);
});

it('ignores an older response after a new target wins, and keeps folded paging enabled', async () => {
  const state = historyFixture(page(1000));
  let resolve!: (res: { posts: ThreadPostItem[] }) => void;
  const list = vi.spyOn(api, 'apiListThreadPosts')
    .mockReturnValueOnce(new Promise((r) => { resolve = r; }))
    .mockResolvedValueOnce({ posts: page(500) })
    .mockResolvedValueOnce({ posts: page(450) });
  const pending = state.loadOlderThreadPosts(state.id);
  await state.loadThreadPage(state.id, 'replace', true, 500);
  resolve({ posts: page(950) });
  await pending;
  expect(state.visible()).toEqual(page(500));
  await state.loadOlderThreadPosts(state.id);
  expect(list).toHaveBeenLastCalledWith(state.id, { before: 451, limit: 50, includeFolded: true });
  expect(state.visible()).toEqual(page(500, 100));
});

it('fetches context on both sides of an unread target across folded gaps and retains earlier paging', async () => {
  const state = historyFixture(page(500));
  const list = vi.spyOn(api, 'apiListThreadPosts')
    .mockResolvedValueOnce({ posts: page(100, 25, 2) })
    .mockResolvedValueOnce({ posts: page(150, 25, 2) });
  await state.loadThreadPage(state.id, 'replace', false, 100, true);
  expect(list).toHaveBeenCalledWith(state.id, { before: 101, limit: 25, includeFolded: false });
  expect(list).toHaveBeenCalledWith(state.id, { after: 100, limit: 25, includeFolded: false });
  expect(state.visible()).toEqual(page(150, 50, 2));
  expect(state.read().postHistory).toMatchObject({ hasEarlier: true, endSeq: 150 });
  state.returnToLatest(state.id);
  expect(state.visible()).toEqual(page(500));
});

it('ignores both halves of a late unread seek after a return to latest', async () => {
  const state = historyFixture(page(500));
  vi.spyOn(api, 'apiListThreadPosts')
    .mockResolvedValueOnce({ posts: page(10, 10) })
    .mockResolvedValueOnce({ posts: page(35, 25) });
  const pending = state.loadThreadPage(state.id, 'replace', false, 10, true);
  state.returnToLatest(state.id);
  await pending;
  expect(state.visible()).toEqual(page(500));
});
