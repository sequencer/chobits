import { expect, it, vi } from 'vitest';
import { INITIAL_THREADS } from '../../__tests__/fixtures';
import type { Thread } from '../../types/models';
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
