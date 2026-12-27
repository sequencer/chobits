import { getMaxSeq, markPostsReadForViewer } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'mapThread' | 'setThreads'
> & ReadState<'getThreadAccess' | 'threads' | 'threadsById' | 'viewer'>;

export function createActivityActions({
  read, connected, handleMutationFailure, mapThread, setThreads,
}: Dependencies) {
  return {
    markMentionHandled(threadId, postSeq) {
      const v = read().viewer;
      mapThread(threadId, (t) => ({
        ...t,
        items: t.items.map((item) =>
          item.type === 'post' && item.seq === postSeq && item.unhandledMentionFor
            ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== v) } : item,
        ),
      }));
      if (connected) {
        void api.apiMarkMentionHandled(threadId, postSeq).catch((err) => handleMutationFailure(err));
      }
    },
    markAllMentionsHandled() {
      const cur = read();
      const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
      setThreads((prev) => prev.map((t) => (!cur.getThreadAccess(t).canRead ? t : {
        ...t, items: t.items.map((item) => (item.type === 'post' && item.unhandledMentionFor?.includes(cur.viewer) ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== cur.viewer) } : item)),
      })));
      if (connected) {
        void api.apiHandleAllMentions(wm).catch((err) => handleMutationFailure(err));
      }
    },
    markThreadRead(threadId) {
      const cur = read();
      const target = cur.threadsById.get(threadId);
      mapThread(threadId, (t) => ({ ...t, items: markPostsReadForViewer(t.items, cur.viewer) }));
      if (connected) {
        void api.apiMarkThreadRead(threadId, target ? getMaxSeq(target.items) : undefined).catch((err) => {
          console.warn('Failed to mark thread read:', err);
        });
      }
    },
    markAllThreadsRead() {
      const cur = read();
      const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
      setThreads((prev) => prev.map((t) => (cur.getThreadAccess(t).canRead ? { ...t, items: markPostsReadForViewer(t.items, cur.viewer) } : t)));
      if (connected) {
        void api.apiMarkAllRead(wm).catch((err) => handleMutationFailure(err));
      }
    },
  } satisfies Partial<StudioApi>;
}
