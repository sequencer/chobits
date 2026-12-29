import type { ThreadPostItem, ThreadRunItem } from '../../types/models';
import { contiguousFrameSeq, mergeRunFrames, needsRunFrames } from '../runStream';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { tStore } from '../../i18n/storeMessages';
import { sameIdentity } from '../studioPermissions';
import { makeEventItem, nowTime } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'formatActionError' | 'refreshBootstrapFromBackend' | 'frameRequests'
  | 'mapThread' | 'syncThread' | 'withCanTalk'
> & ReadState<'getThreadAccess' | 'threadsById' | 'viewer'>;

export function createRunActions({
  read, connected, loc, formatActionError, refreshBootstrapFromBackend, frameRequests, mapThread,
  syncThread, withCanTalk,
}: Dependencies) {
  return {
    async steerAgentRun(threadId, runId, instruction, options) {
      const trimmed = instruction.trim();
      if (!trimmed || !withCanTalk(threadId)) return {};
      const v = read().viewer;
      const currentLoc = loc();
      const time = nowTime();
      const existingRun = read().threadsById.get(threadId)?.items.find(
        (item): item is ThreadRunItem => item.type === 'run' && item.runId === runId && item.status === 'running',
      );
      const prevPreview = existingRun?.streamPreview;
      const optimisticPreview = tStore(currentLoc, 'evSteerPreview', { actor: formatMentionHandle(v), instruction: trimmed });
      const optimisticEventId = `optimistic-steer-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const optimisticEvent = {
        id: optimisticEventId,
        time,
        kind: 'response' as const,
        label: 'steer_directive',
        detail: `${formatMentionHandle(v)}: ${trimmed}`,
      };
      const revertOptimisticSteer = () => {
        mapThread(threadId, (t) => ({
          ...t,
          items: t.items.map((item) => (
            item.type === 'run' && item.runId === runId
              ? {
                  ...item,
                  ...(item.streamPreview === optimisticPreview ? { streamPreview: prevPreview } : {}),
                  events: item.events.filter((ev) => ev.id !== optimisticEventId),
                }
              : item
          )),
        }));
      };
      mapThread(threadId, (t) => ({
        ...t,
        items: t.items.map((item) => (
          item.type === 'run' && item.runId === runId && item.status === 'running'
            ? {
                ...item,
                streamPreview: optimisticPreview,
                events: [...item.events, optimisticEvent],
              }
            : item
        )),
      }));
      if (!connected) return {};
      try {
        let pseq = options?.postSeq;
        if (typeof pseq !== 'number') {
          const created = await api.apiCreatePost(threadId, {
            body: trimmed,
            inReplyTo: null,
            idempotencyKey: api.createIdempotencyKey(),
          });
          pseq = created.postSeq ?? created.post?.seq;
          if (typeof pseq !== 'number') {
            const detail = await api.apiGetThread(threadId);
            syncThread(threadId, detail);
            const ownPosts = detail.items.filter((i): i is ThreadPostItem => i.type === 'post' && sameIdentity(i.author, v));
            pseq = ownPosts.reduce((m, p) => Math.max(m, p.seq), 0) || undefined;
          }
        }
        if (typeof pseq !== 'number') {
          revertOptimisticSteer();
          return { error: tStore(currentLoc, 'actionErrorFallback') };
        }
        await api.apiSteerStudioRun(threadId, runId, trimmed, { postSeq: pseq });
        return {};
      } catch (err) {
        revertOptimisticSteer();
        void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
        return { error: formatActionError(err) };
      }
    },
    async cancelAgentRun(threadId, runId) {
      if (!withCanTalk(threadId)) return {};
      const v = read().viewer;
      const currentLoc = loc();
      const event = makeEventItem(v, '');
      if (connected) {
        try {
          await api.apiCancelStudioRun(threadId, runId);
        } catch (err) {
          void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
          return { error: formatActionError(err) };
        }
      }
      mapThread(threadId, (t) => {
        const run = t.items.find((it) => it.type === 'run' && it.runId === runId && it.status === 'running');
        if (run?.type !== 'run') return t;
        const next = t.items.map((it) => it === run
          ? { ...run, status: 'cancelled' as const, deliveryStage: undefined, duration: tStore(currentLoc, 'evCancelledDuration'), streamPreview: undefined }
          : it);
        const action = tStore(currentLoc, 'evCancelledRun', { runId, agent: formatMentionHandle(run.agent) });
        return { ...t, items: [...next, { ...event, action }] };
      });
      return {};
    },
    async reconcileAgentRun(threadId, runId, outcome, summary) {
      const th = read().threadsById.get(threadId);
      if (!th || !read().getThreadAccess(th).canAdmin) return {};
      if (!connected) return {};
      try {
        await api.apiReconcileStudioRun(threadId, runId, outcome, summary);
        void api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => refreshBootstrapFromBackend());
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    hydrateRunFrames(threadId, runId) {
      if (!connected) return;
      const findRun = () => read().threadsById.get(threadId)?.items.find((item): item is ThreadRunItem => item.type === 'run' && item.runId === runId);
      const run = findRun();
      if (!run?.turnId) return;
      const { turnId, attemptId } = run;
      frameRequests.enqueue(`${turnId}:${attemptId ?? ''}`, async (signal) => {
        const latest = findRun();
        if (latest?.turnId !== turnId || latest.attemptId !== attemptId || (latest !== run && !needsRunFrames(latest))) return;
        let res;
        try { res = await api.apiGetTurnFrames(turnId, { attemptId, afterSeq: contiguousFrameSeq(latest.rawFrames), signal }); }
        catch (error) { if (error instanceof api.ApiError && [401, 403, 404].includes(error.status)) return; throw error; }
        if (signal.aborted || res.turn_id !== turnId || !res.frames.length) return;
        const frames = res.frames.map((f) => ({ frameSeq: f.frame_seq, rawJson: f.raw_json, createdAt: f.created_at }));
        mapThread(threadId, (t) => ({ ...t, items: t.items.map((it) => (it.type === 'run' && it.runId === runId && it.attemptId === attemptId ? mergeRunFrames(it, { turnId, attemptId: res.attempt_id, lastFrameSeq: res.last_frame_seq, frames }) : it)) }));
      });
    },
  } satisfies Partial<StudioApi>;
}
