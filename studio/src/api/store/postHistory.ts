import type { ThreadPostItem } from '../../types/models';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices, 'connected' | 'mapThread'> & ReadState<'threadsById'>;

export function createPostHistoryActions({ read, connected, mapThread }: Dependencies) {
  return {
    async loadOlderThreadPosts(threadId) {
      if (!connected) return { loaded: 0, hasMore: false };
      const th = read().threadsById.get(threadId);
      if (!th) return { loaded: 0, hasMore: false, error: 'Thread not found' };
      const minSeq = th.items.reduce((m, it) => (it.type === 'post' && it.seq < m ? it.seq : m), Infinity);
      if (!Number.isFinite(minSeq) || minSeq <= 1) return { loaded: 0, hasMore: false };
      return runCatch(async () => {
        const { posts } = await api.apiListThreadPosts(threadId, { before: minSeq, limit: 50, includeFolded: false });
        if (posts.length > 0) {
          mapThread(threadId, (t) => {
            const seen = new Set(t.items.filter((i): i is ThreadPostItem => i.type === 'post').map((i) => i.seq));
            const add = posts.filter((p) => !seen.has(p.seq));
            return add.length > 0 ? { ...t, items: [...add, ...t.items] } : t;
          });
        }
        const nextMin = posts.reduce((m, p) => Math.min(m, p.seq), minSeq);
        return { loaded: posts.length, hasMore: posts.length >= 50 && nextMin > 1 };
      });
    },
    async loadThreadPostsIncludingFolded(threadId) {
      if (!connected) return { loaded: 0 };
      return runCatch(async () => {
        const { posts } = await api.apiListThreadPosts(threadId, { limit: 50, includeFolded: true });
        if (posts.length > 0) {
          mapThread(threadId, (t) => {
            const bySeq = new Map<number, ThreadPostItem>();
            for (const p of posts) bySeq.set(p.seq, p);
            const seen = new Set<number>();
            const updated = t.items.map((it) => {
              if (it.type !== 'post') return it;
              seen.add(it.seq);
              return bySeq.get(it.seq) ?? it;
            });
            const extra = posts.filter((p) => !seen.has(p.seq));
            return { ...t, items: [...extra, ...updated] };
          });
        }
        return { loaded: posts.length };
      });
    },
    async loadThreadPostSources(threadId, seqs) {
      if (!connected || seqs.length === 0) return { loaded: 0 };
      return runCatch(async () => {
        const fetched: ThreadPostItem[] = [];
        for (const seq of Array.from(new Set(seqs))) {
          try {
            const res = await api.apiGetThreadPost(threadId, seq, { chain: true, replies: false, includeFolded: true });
            fetched.push(res.post, ...res.chain);
          } catch { /* skip unavailable source */ }
        }
        if (fetched.length > 0) {
          mapThread(threadId, (t) => {
            const bySeq = new Map<number, ThreadPostItem>();
            for (const p of fetched) bySeq.set(p.seq, p);
            const seen = new Set<number>();
            const updated = t.items.map((it) => {
              if (it.type !== 'post') return it;
              seen.add(it.seq);
              return bySeq.get(it.seq) ?? it;
            });
            const extra = Array.from(bySeq.values()).filter((p) => !seen.has(p.seq));
            return { ...t, items: [...extra, ...updated] };
          });
        }
        return { loaded: fetched.length };
      });
    },
  } satisfies Partial<StudioApi>;
}
