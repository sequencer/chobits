import type { NewThreadDraft, Thread, ThreadPostItem } from '../../types/models';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { discardDraftSecretLeases } from '../../lib/secretLeaseTokens';
import { computeWakePlan, extractMentions } from '../wakePlan';
import { tStore } from '../../i18n/storeMessages';
import { canTalkInProjectHelper, canViewProjectHelper } from '../studioPermissions';
import {
  buildCreateThreadWirePayloadHelper, deleteThreadDraftHelper, deriveThreadTitle, getMaxSeq, isThreadUserPinnedHelper, makeEventItem, nowTime,
  shortHex, toggleUserPinnedListHelper, upsertThreadDraftHelper,
} from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'handleMutationFailure' | 'refreshBootstrapFromBackend' | 'showThread'
  | 'replaceThreadId' | 'mapThread' | 'syncThread' | 'withCanTalk' | 'withCanAdmin' | 'setThreads'
  | 'setFilesByThread' | 'setGitByThread' | 'setUserPinnedByViewer' | 'setUserThreadDraftsByViewer'
  | 'setNewThreadModalOpen'
> & ReadState<
  | 'canPinThread' | 'getProject' | 'getThreadAccess' | 'identities' | 'isSiteAdmin' | 'threads'
  | 'threadsById' | 'userPinnedByViewer' | 'userThreadDraftsByViewer' | 'viewer'
>;

export function createThreadActions({
  read, connected, loc, handleMutationFailure, refreshBootstrapFromBackend, showThread, replaceThreadId,
  mapThread, syncThread, withCanTalk, withCanAdmin, setThreads, setFilesByThread, setGitByThread,
  setUserPinnedByViewer, setUserThreadDraftsByViewer, setNewThreadModalOpen,
}: Dependencies) {
  return {
    saveThreadDraft(input) {
      const cur = read();
      const existingId = input.id || cur.userThreadDraftsByViewer[cur.viewer]?.[0]?.id || null;
      const id = existingId || `draft-${shortHex(6)}`;
      const payload = { baseRef: input.baseRef, emptyWorkspace: input.emptyWorkspace, title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent };
      const draft: NewThreadDraft = { id, ...payload, updatedAt: nowTime() };
      setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], draft) }));
      if (connected) {
        void (existingId ? api.apiUpdateThreadDraft(existingId, payload) : api.apiCreateThreadDraft(payload))
          .then((srv) => { if (srv?.id) setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], srv) })); })
          .catch((err) => handleMutationFailure(err));
      }
      return id;
    },
    deleteThreadDraft(draftId) {
      discardDraftSecretLeases(null);
      const cur = read();
      const existingIds = (cur.userThreadDraftsByViewer[cur.viewer] ?? []).map((d) => d.id);
      const targets = draftId ? Array.from(new Set([draftId, ...existingIds])) : existingIds;
      setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: deleteThreadDraftHelper(p[cur.viewer] ?? [], draftId) }));
      if (connected) {
        for (const tid of targets) void api.apiDeleteThreadDraft(tid).catch((err) => handleMutationFailure(err));
      }
    },
    createThread(input) {
      const cur = read();
      const targetProject = cur.getProject(input.projectId);
      if (input.projectId !== null && (!targetProject || !canTalkInProjectHelper(targetProject, cur.viewer, cur.isSiteAdmin))) return null;
      const body = input.prompt.trim();
      if (!body) return null;
      const currentLoc = loc();
      const title = input.title.trim() || deriveThreadTitle(body, currentLoc);
      const nextIid = cur.threads.reduce((m, t) => Math.max(m, t.iid), 0) + 1;
      const id = cur.threadsById.has(`th-${nextIid}`) ? `th-${nextIid}-${shortHex(4)}` : `th-${nextIid}`;
      const createdAt = nowTime();
      const hostSite = cur.identities.find((i) => i.address === cur.viewer)?.site ?? '';
      const baseThread: Thread = { id, iid: nextIid, projectId: input.projectId, hostSite, title, status: 'open', starter: cur.viewer, createdAt, updatedAt: createdAt, summaryAgent: input.summaryAgent, summary: '', summaryUpdatedAt: null, participants: [{ address: cur.viewer, subscribed: true }], items: [] };
      const plan = computeWakePlan(baseThread, body, cur.viewer, cur.identities);
      const mentions = extractMentions(body, cur.identities);
      const participants = [...baseThread.participants];
      const notifiedHumans: string[] = [];
      // Never auto-enroll mentioned nonmembers locally; only notify existing project/thread members.
      for (const h of plan.humans) {
        if (h.skipped || !targetProject || !canViewProjectHelper(targetProject, h.address, false)) continue;
        notifiedHumans.push(h.address);
        if (!participants.some((p) => p.address === h.address)) participants.push({ address: h.address, subscribed: true, role: 'talk' });
      }
      const post1: ThreadPostItem = { type: 'post', seq: 1, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: null, body, mentions, attachments: input.attachments ?? [], triggeredRuns: [], unreadFor: notifiedHumans, unhandledMentionFor: notifiedHumans.filter((a) => mentions.includes(a)) };
      setThreads((p) => [{ ...baseThread, participants, items: [post1] }, ...p]);
      showThread(id); setNewThreadModalOpen(false);
      const idemKey = api.createIdempotencyKey();
      void api.apiCreateThread({
        ...buildCreateThreadWirePayloadHelper({ title, prompt: body, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent, attachments: input.attachments }, cur.identities),
        baseRef: input.baseRef, emptyWorkspace: input.emptyWorkspace,
        idempotencyKey: idemKey,
      }).then(async (res) => {
        if (!res?.thread) return;
        const srv = res.thread;
        setThreads((p) => [srv, ...p.filter((t) => t.id !== id && t.id !== srv.id)]);
        replaceThreadId(id, srv.id);
        if (res.files) setFilesByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.files!; return n; });
        if (res.git) setGitByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.git!; return n; });
        if (input.draftId) {
          const draftId = input.draftId;
          await api.apiDeleteThreadDraft(draftId).then(() => {
            setUserThreadDraftsByViewer((prev) => ({
              ...prev, [cur.viewer]: (prev[cur.viewer] ?? []).filter((draft) => draft.id !== draftId),
            }));
          }).catch((err) => handleMutationFailure(err));
        }
        if (input.spawnAgent) void refreshBootstrapFromBackend();
      }).catch((err) => {
        if (api.isStageExpiredError(err) || api.isShareUnavailableError(err) || api.isWorkspaceUnavailableError(err)) {
          setThreads((p) => p.filter((t) => t.id !== id));
          const preservedDraft: NewThreadDraft = {
            id: input.draftId || `draft-${shortHex(6)}`,
            title: input.title,
            prompt: body,
            projectId: input.projectId,
            summaryAgent: input.summaryAgent,
            baseRef: input.baseRef,
            emptyWorkspace: input.emptyWorkspace,
            spawnAgent: input.spawnAgent,
            updatedAt: nowTime(),
          };
          setUserThreadDraftsByViewer((p) => ({
            ...p,
            [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], preservedDraft),
          }));
          handleMutationFailure(err, { reconcile: false });
          return;
        }
        handleMutationFailure(err);
      });
      return id;
    },
    toggleThreadPinned(threadId) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread || !cur.canPinThread(thread)) return;
      const next = !thread.pinned;
      const event = makeEventItem(cur.viewer, tStore(loc(), next ? 'evPinnedThread' : 'evUnpinnedThread', { iid: thread.iid }));
      mapThread(threadId, (t) => ({
        ...t,
        pinned: next,
        pinnedBy: next ? cur.viewer : undefined,
        pinnedAt: next ? event.createdAt : undefined,
        items: [...t.items, event],
      }));
      if (connected) {
        void (next ? api.apiPinThread(threadId) : api.apiUnpinThread(threadId))
          .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
          .catch((err) => handleMutationFailure(err));
      }
    },
    toggleUserThreadPinned(threadId) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread || !cur.getThreadAccess(thread).canRead) return;
      const wasPinned = isThreadUserPinnedHelper(cur.userPinnedByViewer, cur.viewer, threadId);
      setUserPinnedByViewer((p) => ({ ...p, [cur.viewer]: toggleUserPinnedListHelper(p[cur.viewer] ?? [], threadId) }));
      if (connected) {
        void (wasPinned ? api.apiUnpinUserThread(threadId) : api.apiPinUserThread(threadId))
          .catch((err) => handleMutationFailure(err));
      }
    },
    setThreadStatus(threadId, nextStatus) {
      const thread = withCanAdmin(threadId);
      if (!thread || thread.status === nextStatus) return;
      const event = makeEventItem(read().viewer,
        tStore(loc(), nextStatus === 'closed' ? 'evClosedThread' : 'evReopenedThread', { iid: thread.iid }));
      mapThread(threadId, (t) => ({
        ...t, status: nextStatus, updatedAt: event.createdAt, items: [...t.items, event],
      }));
      if (connected) {
        void api.apiUpdateThread(threadId, { status: nextStatus })
          .then((srv) => syncThread(threadId, srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
    setThreadSummaryAgent(threadId, agentAddress) {
      if (!withCanAdmin(threadId)) return;
      const event = makeEventItem(read().viewer, agentAddress
        ? tStore(loc(), 'evSetSummaryAgent', { agent: formatMentionHandle(agentAddress) })
        : tStore(loc(), 'evSetSummaryAuto'));
      mapThread(threadId, (t) => ({ ...t, summaryAgent: agentAddress, items: [...t.items, event] }));
      if (connected) {
        void api.apiSetThreadSummaryAgent(threadId, agentAddress)
          .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
          .catch((err) => handleMutationFailure(err));
      }
    },
    refreshThreadSummary(threadId) {
      if (!withCanTalk(threadId)) return;
      void api.apiRefreshThreadSummary(threadId)
        .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
        .catch((err) => handleMutationFailure(err, { reconcile: false }));
    },
    updateThreadSummaryManual(threadId, summary) {
      if (!withCanTalk(threadId)) return;
      const trimmed = summary.trim();
      const summaryUpdatedAt = trimmed ? nowTime() : null;
      mapThread(threadId, (t) => ({ ...t, summary: trimmed, summaryUpdatedAt, summaryPostSeq: trimmed ? getMaxSeq(t.items) : 0 }));
      if (connected) {
        void api.apiUpdateThreadSummary(threadId, trimmed)
          .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
          .catch((err) => handleMutationFailure(err));
      }
    },
  } satisfies Partial<StudioApi>;
}
