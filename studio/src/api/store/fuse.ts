import type { ThreadFuseDraft, ThreadPostItem } from '../../types/models';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { getMaxSeq, makeEventItem, nowTime, shortHex } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'mapThread' | 'syncThread' | 'withCanTalk'
> & ReadState<'threadsById' | 'viewer'>;

export function createFuseActions({
  read, connected, mapThread, syncThread, withCanTalk,
}: Dependencies) {
  return {
    async createFuseDraft(threadId, input) {
      if (!withCanTalk(threadId)) return { error: 'No talk permission' };
      const upsertDraft = (draft: ThreadFuseDraft) => {
        mapThread(threadId, (t) => {
          const existing = t.fuseDrafts ?? [];
          const next = existing.some((d) => d.id === draft.id)
            ? existing.map((d) => (d.id === draft.id ? draft : d))
            : [draft, ...existing];
          return { ...t, fuseDrafts: next };
        });
      };
      if (connected) {
        return runCatch(async () => {
          const draft = await api.apiCreateFuseDraft(threadId, input);
          upsertDraft(draft);
          return { draft };
        });
      }
      const cur = read();
      const th = cur.threadsById.get(threadId);
      if (!th) return { error: 'Thread not found' };
      const sortedSeqs = Array.from(new Set(input.sourceSeqs)).sort((a, b) => a - b);
      const posts = th.items.filter((i): i is ThreadPostItem => i.type === 'post' && sortedSeqs.includes(i.seq));
      const md = [
        `### Fused Agreement (#${sortedSeqs[0] ?? 1}-#${sortedSeqs[sortedSeqs.length - 1] ?? 1})`,
        '',
        '**Discussion Points:**',
        ...posts.map((p) => `- **#${p.seq} (@${formatMentionHandle(p.author)}):** ${p.body.replace(/\s+/g, ' ').slice(0, 120)}`),
        '',
        '**Agreed Decisions:**',
        '- Pending final confirmation',
      ].join('\n');
      const ts = nowTime();
      const draft: ThreadFuseDraft = {
        id: `fuse-${shortHex(8)}`, threadId, sourceSeqs: sortedSeqs,
        inReplyTo: posts[0]?.inReplyTo ?? null, status: 'reviewing', round: 1,
        agentAddress: input.agentAddress ?? th.summaryAgent ?? null,
        draftMarkdown: md, comments: [], createdBy: cur.viewer, createdAt: ts, updatedAt: ts,
      };
      upsertDraft(draft);
      return { draft };
    },
    async updateFuseDraft(threadId, draftId, input) {
      if (!withCanTalk(threadId)) return { error: 'No talk permission' };
      const applyLocal = (patch: Partial<ThreadFuseDraft>) => {
        const updatedAt = nowTime();
        mapThread(threadId, (t) => ({
          ...t,
          fuseDrafts: (t.fuseDrafts ?? []).map((d) => (d.id === draftId ? { ...d, ...patch, updatedAt } : d)),
        }));
      };
      const currentDraft = read().threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
      const expectedVersion = input.expectedVersion ?? currentDraft?.version ?? 1;
      applyLocal({
        ...(input.draftMarkdown !== undefined ? { draftMarkdown: input.draftMarkdown } : {}),
        ...(input.comments !== undefined ? { comments: input.comments } : {}),
      });
      if (connected) {
        return runCatch(async () => {
          try {
            const draft = await api.apiUpdateFuseDraft(threadId, draftId, {
              draftMarkdown: input.draftMarkdown,
              comments: input.comments,
              expectedVersion,
            });
            applyLocal(draft);
            return { draft };
          } catch (err) {
            if (err instanceof api.ApiError && err.status === 409) {
              void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
            }
            throw err;
          }
        });
      }
      const local = read().threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
      return local ? { draft: local } : { error: 'Draft not found' };
    },
    async reviseFuseDraft(threadId, draftId, input) {
      if (!withCanTalk(threadId)) return { error: 'No talk permission' };
      const upsertDraft = (draft: ThreadFuseDraft) => {
        mapThread(threadId, (t) => ({
          ...t,
          fuseDrafts: (t.fuseDrafts ?? []).map((d) => (d.id === draft.id ? draft : d)),
        }));
      };
      const currentDraft = read().threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
      const expectedVersion = input.expectedVersion ?? currentDraft?.version ?? 1;
      if (connected) {
        return runCatch(async () => {
          try {
            const draft = await api.apiReviseFuseDraft(threadId, draftId, {
              ...input,
              expectedVersion,
            });
            upsertDraft(draft);
            return { draft };
          } catch (err) {
            if (err instanceof api.ApiError && err.status === 409) {
              void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
            }
            throw err;
          }
        });
      }
      const existing = read().threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
      if (!existing) return { error: 'Draft not found' };
      const baseMd = input.draftMarkdown ?? existing.draftMarkdown;
      const notes = input.comments.map((c) => `- Addressed L${c.lineStart}: ${c.comment}`).join('\n');
      const nextDraft: ThreadFuseDraft = {
        ...existing,
        round: existing.round + 1,
        status: 'reviewing',
        comments: input.comments,
        draftMarkdown: notes ? `${baseMd}\n\n${notes}` : baseMd,
        updatedAt: nowTime(),
      };
      upsertDraft(nextDraft);
      return { draft: nextDraft };
    },
    async commitFuseDraft(threadId, draftId, draftMarkdown, options) {
      if (!withCanTalk(threadId)) return { error: 'No talk permission' };
      if (connected) {
        const currentDraft = read().threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
        const expectedVersion = options?.expectedVersion ?? currentDraft?.version ?? 1;
        const idempotencyKey = options?.idempotencyKey ?? api.createIdempotencyKey();
        return runCatch(async () => {
          try {
            const receipt = await api.apiCommitFuseDraft(threadId, draftId, {
              ...(draftMarkdown !== undefined ? { draftMarkdown } : {}),
              expectedVersion,
              idempotencyKey,
            });
            if (receipt.status === 'rejected') {
              return { status: 'rejected' as const, error: receipt.error ?? 'Fuse commit rejected by home site' };
            }
            if (receipt.status === 'pending') {
              return { status: 'pending' as const };
            }
            const detail = await api.apiGetThread(threadId);
            syncThread(threadId, detail);
            return { status: 'committed' as const, thread: detail };
          } catch (err) {
            if (err instanceof api.ApiError && err.status === 409) {
              void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
            }
            throw err;
          }
        });
      }
      const cur = read();
      const th = cur.threadsById.get(threadId);
      const draft = th?.fuseDrafts?.find((d) => d.id === draftId);
      if (!th || !draft) return { error: 'Draft not found' };
      const body = (draftMarkdown ?? draft.draftMarkdown).trim();
      if (!body) return { error: 'Fused agreement body cannot be empty' };
      const newSeq = getMaxSeq(th.items) + 1;
      const srcSet = new Set(draft.sourceSeqs);
      const agreedPost: ThreadPostItem = {
        type: 'post', id: `msg-${shortHex(6)}`, seq: newSeq, author: cur.viewer, createdAt: nowTime(),
        inReplyTo: draft.inReplyTo ?? null, body, mentions: [], attachments: [], triggeredRuns: [],
        fusedSourceSeqs: draft.sourceSeqs,
      };
      const event = makeEventItem(cur.viewer, `Fused ${draft.sourceSeqs.map((s) => `#${s}`).join(', ')} into agreement #${newSeq}`);
      mapThread(threadId, (t) => ({
        ...t,
        updatedAt: agreedPost.createdAt,
        fuseDrafts: (t.fuseDrafts ?? []).filter((d) => d.id !== draftId),
        items: [
          ...t.items.map((it) => (it.type === 'post' && srcSet.has(it.seq) ? { ...it, fusedIntoSeq: newSeq } : it)),
          agreedPost,
          event,
        ],
      }));
      return { thread: read().threadsById.get(threadId) };
    },
    async discardFuseDraft(threadId, draftId) {
      if (!withCanTalk(threadId)) return { error: 'No talk permission' };
      const prevDrafts = read().threadsById.get(threadId)?.fuseDrafts;
      mapThread(threadId, (t) => ({
        ...t,
        fuseDrafts: (t.fuseDrafts ?? []).filter((d) => d.id !== draftId),
      }));
      if (connected) {
        return runCatch(async () => {
          await api.apiDiscardFuseDraft(threadId, draftId);
          return {};
        }).then((res) => {
          if ('error' in res && res.error && prevDrafts) {
            mapThread(threadId, (t) => ({ ...t, fuseDrafts: prevDrafts }));
          }
          return res;
        });
      }
      return {};
    },
  } satisfies Partial<StudioApi>;
}
