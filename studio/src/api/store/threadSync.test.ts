import { afterEach, expect, it, vi } from 'vitest';
import type { Thread } from '../../types/models';
import * as api from '../httpClient';
import { mergeThreadSnapshot } from '../studioHelpers';
import { normalizeThread } from '../wireAdapters';
import { createThreadDetailLoader } from './threadSync';

afterEach(() => { vi.restoreAllMocks(); });

function fixture() {
  const viewer = 'alice@laptop';
  const summary = { id: 'local', threadId: 'original', homeSite: 'remote', role: 'read' };
  let current = normalizeThread(summary);
  const read = () => ({
    viewer, threadsById: new Map([[current.id, current]]),
    getThreadAccess: (thread: Thread) => ({ canRead: thread.viewerRole === 'read' }),
  });
  const refresh = createThreadDetailLoader(read, (update) => {
    current = (typeof update === 'function' ? update([current]) : update)[0]!;
  }, viewer);
  const resolve: Array<(thread: Thread) => void> = [];
  const get = vi.spyOn(api, 'apiGetThread').mockImplementation(() => new Promise((done) => resolve.push(done)));
  return {
    get, refresh: (ifStale = false) => refresh(current.id, { ifStale }),
    current: () => current, replace: (thread: Thread) => { current = thread; },
    summary: () => mergeThreadSnapshot(current, normalizeThread(summary), viewer, read()),
    finish: (index: number, title: string) => resolve[index]!(normalizeThread({ ...summary, title, posts: [] })),
  };
}

it('deduplicates automatic reads and lets the newest explicit refresh win', async () => {
  const state = fixture();
  const first = state.refresh(true);
  await state.refresh(true);
  expect(state.get).toHaveBeenCalledTimes(1);
  const second = state.refresh();
  state.finish(1, 'current');
  await second;
  state.finish(0, 'obsolete');
  await first;
  expect(state.current().title).toBe('current');
});

it('keeps a replacement request pending when an earlier request finishes first', async () => {
  const state = fixture();
  const first = state.refresh();
  state.replace(state.summary());
  const second = state.refresh(true);
  state.finish(0, 'obsolete');
  await first;
  await state.refresh(true);
  expect(state.get).toHaveBeenCalledTimes(2);
  expect(state.current().detailLoaded).toBe(false);
  state.finish(1, 'fresh');
  await second;
  expect(state.current().title).toBe('fresh');
});

it.each(['thread', 'site', 'permission', 'revocation', 'regrant'])(
  'rejects a delayed detail after a change of %s', async (change) => {
    const state = fixture();
    const request = state.refresh();
    const next = { ...state.current() };
    if (change === 'thread') next.threadId = 'replacement';
    if (change === 'site') next.hostSite = 'elsewhere';
    if (change === 'permission') next.viewerRole = undefined;
    if (change === 'revocation' || change === 'regrant') next.syncStatus = 'revoked';
    state.replace(next);
    if (change === 'regrant') state.replace(state.summary());
    const before = state.current();
    state.finish(0, 'obsolete');
    expect(await request).toBeUndefined();
    expect(state.current()).toBe(before);
  },
);
