import { HISTORY_LIMIT, POST_PAGE_SIZE, latestPage, mergeHistoryPage, postsOf, timelineThread } from '../../lib/threadHistory';
import { threadCanonicalId, type ThreadPostItem } from '../../types/models';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices, 'connected' | 'mapThread'> & ReadState<'threadsById'>;
type PageRequest = { key: string; promise: ReturnType<StudioApi['loadThreadPage']> };

export function createPostHistoryActions({ read, connected, mapThread }: Dependencies) {
  const pending = new Map<string, PageRequest>();
  const loadThreadPage: StudioApi['loadThreadPage'] = (threadId, direction, includeFolded, target) => {
    const thread = read().threadsById.get(threadId);
    const empty = Promise.resolve({ loaded: 0, hasMore: false });
    if (!connected || !thread) return empty;
    const history = thread.postHistory;
    const first = postsOf(timelineThread(thread))[0]?.seq;
    if (direction === 'earlier' && (!first || first <= 1 || history?.hasEarlier === false)) return empty;
    if (direction === 'newer' && history?.endSeq === undefined) return empty;

    const cursor = direction === 'earlier' ? { before: first }
      : direction === 'newer' ? { after: history?.endSeq }
      : target !== undefined ? { before: target + 1 } : {};
    const options = { ...cursor, limit: POST_PAGE_SIZE, includeFolded };
    const key = JSON.stringify([thread.hostSite, threadCanonicalId(thread), direction, options]);
    const existing = pending.get(threadId);
    if (existing?.key === key) return existing.promise;
    const promise = runCatch(async () => {
      const { posts } = await api.apiListThreadPosts(threadId, options);
      if (pending.get(threadId)?.promise !== promise) return { loaded: 0 };
      if (direction === 'replace' && target !== undefined && !posts.some((post) => post.seq === target)) {
        return { loaded: 0 };
      }
      mapThread(threadId, (current) => {
        if (current.hostSite !== thread.hostSite || threadCanonicalId(current) !== threadCanonicalId(thread)) return current;
        return mergeHistoryPage(current, posts, direction, includeFolded);
      });
      return { loaded: posts.length, hasMore: posts.length === POST_PAGE_SIZE && (direction === 'newer' || posts[0]!.seq > 1) };
    }).finally(() => {
      if (pending.get(threadId)?.promise === promise) pending.delete(threadId);
    });
    pending.set(threadId, { key, promise });
    return promise;
  };
  return {
    loadThreadPage,
    loadOlderThreadPosts(threadId) {
      const folded = read().threadsById.get(threadId)?.postHistory?.includeFolded ?? false;
      return loadThreadPage(threadId, 'earlier', folded);
    },
    returnToLatest(threadId) {
      pending.delete(threadId);
      mapThread(threadId, latestPage);
    },
    async loadThreadPostSources(threadId, seqs) {
      if (!connected || seqs.length === 0) return { loaded: 0 };
      return runCatch(async () => {
        const fetched = new Map<number, ThreadPostItem>();
        for (const seq of new Set(seqs)) {
          if (fetched.size >= HISTORY_LIMIT) break;
          try {
            const res = await api.apiGetThreadPost(threadId, seq, { chain: true, replies: false, includeFolded: true });
            fetched.set(seq, res.post);
            for (const post of res.chain) {
              if (fetched.size >= HISTORY_LIMIT) break;
              fetched.set(post.seq, post);
            }
          } catch { /* skip unavailable source */ }
        }
        if (fetched.size > 0) {
          mapThread(threadId, (t) => mergeHistoryPage(t, [...fetched.values()].sort((a, b) => a.seq - b.seq), 'replace', true));
        }
        return { loaded: fetched.size };
      });
    },
  } satisfies Partial<StudioApi>;
}
