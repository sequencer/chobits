import { updateThreadActivity } from '../../lib/threadActivity';
import { getMaxSeq, markPostsReadForViewer } from '../studioHelpers';
import * as api from '../httpClient';
import type { Thread } from '../../types/models';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

const latestSeq = (thread: Thread) => Math.max(thread.currentSeq ?? 0, getMaxSeq(thread.items));

function acknowledgeMentions(thread: Thread, viewer: string, target: number | 'all', upToSeq = Infinity): Thread {
  const matches = (seq: number) => target === 'all' ? seq <= upToSeq : seq === target;
  const unread = thread.unhandledMentions?.filter((post) =>
    matches(post.seq) && post.unreadFor?.includes(viewer)).length ?? 0;
  const unreadCount = thread.unreadCount === undefined ? undefined : Math.max(0, thread.unreadCount - unread);
  const items = updateThreadActivity(thread.items, viewer, { handleMentions: target, upToSeq });
  let firstUnreadSeq = thread.firstUnreadSeq;
  let detailLoaded = thread.detailLoaded;
  if (firstUnreadSeq != null && matches(firstUnreadSeq) && thread.unhandledMentionSeqs?.includes(firstUnreadSeq)) {
    // Only choose a replacement locally when the cache accounts for every
    // unread post. Otherwise refresh detail on open to resolve gaps between pages.
    const remaining = items.flatMap((p) => p.type === 'post' && p.unreadFor?.includes(viewer) ? [p.seq] : []);
    firstUnreadSeq = unreadCount === 0 ? null : remaining.length === unreadCount ? remaining[0] : undefined;
    if (firstUnreadSeq === undefined) detailLoaded = false;
  }
  return {
    ...thread,
    unreadCount,
    firstUnreadSeq,
    detailLoaded,
    unhandledMentionSeqs: thread.unhandledMentionSeqs?.filter((seq) => !matches(seq)),
    unhandledMentions: thread.unhandledMentions?.filter((post) => !matches(post.seq)),
    items,
  };
}

function markRead(thread: Thread, viewer: string): Thread {
  const nextReadUpTo = Math.max(thread.readUpToSeq ?? 0, latestSeq(thread));
  return {
    ...thread,
    unreadCount: 0,
    ...(nextReadUpTo > 0 ? { readUpToSeq: nextReadUpTo } : {}),
    firstUnreadSeq: null,
    unhandledMentions: thread.unhandledMentions?.map((post) => ({ ...post, unreadFor: [] })),
    items: markPostsReadForViewer(thread.items, viewer),
  };
}

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'mapThread' | 'setThreads'
> & ReadState<'getThreadAccess' | 'threads' | 'threadsById' | 'viewer'>;

export function createActivityActions({
  read, connected, handleMutationFailure, mapThread, setThreads,
}: Dependencies) {
  return {
    markMentionHandled(threadId, postSeq) {
      const v = read().viewer;
      mapThread(threadId, (t) => acknowledgeMentions(t, v, postSeq));
      if (connected) {
        void api.apiMarkMentionHandled(threadId, postSeq).catch((err) => handleMutationFailure(err));
      }
    },
    markAllMentionsHandled(watermarks) {
      const cur = read();
      const wm = watermarks ?? Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, latestSeq(t)]));
      setThreads((prev) => prev.map((t) => {
        const upToSeq = wm[t.id];
        if (upToSeq === undefined || !cur.getThreadAccess(t).canRead) return t;
        return acknowledgeMentions(t, cur.viewer, 'all', upToSeq);
      }));
      if (connected) {
        void api.apiHandleAllMentions(wm).catch((err) => handleMutationFailure(err));
      }
    },
    markThreadRead(threadId, observedSeq) {
      const cur = read();
      const target = cur.threadsById.get(threadId);
      if (!target || !cur.getThreadAccess(target).canRead) return;
      const seq = latestSeq(target);
      // A newer snapshot may have arrived since the timeline rendered.
      if (observedSeq !== undefined && observedSeq !== seq) return;
      mapThread(threadId, (t) => latestSeq(t) === seq ? markRead(t, cur.viewer) : t);
      if (connected) {
        void api.apiMarkThreadRead(threadId, seq).catch((err) => handleMutationFailure(err));
      }
    },
    markAllThreadsRead() {
      const cur = read();
      const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, latestSeq(t)]));
      setThreads((prev) => prev.map((t) => (cur.getThreadAccess(t).canRead ? markRead(t, cur.viewer) : t)));
      if (connected) {
        void api.apiMarkAllRead(wm).catch((err) => handleMutationFailure(err));
      }
    },
  } satisfies Partial<StudioApi>;
}
