import type { NewThreadDraft, Thread, ThreadPostItem } from '../../types/models';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { appendGrantReferences, discardDraftSecretLeases, getDraftSecretGrants, submitDraftSecretLeases } from '../../lib/secretLeaseTokens';
import { extractMentions } from '../wakePlan';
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
  | 'connected' | 'loc' | 'formatActionError' | 'handleMutationFailure' | 'loadThreadRepositories' | 'loadThreadWorkspace' | 'refreshBootstrapFromBackend' | 'showThread'
  | 'mapThread' | 'syncThread' | 'refreshThreadDetail' | 'withCanTalk' | 'withCanAdmin' | 'setThreads'
  | 'setFilesByThread' | 'setGitByThread' | 'setGitCloneHistory' | 'setUserPinnedByViewer' | 'setUserThreadDraftsByViewer'
  | 'setNewThreadModalOpen'
> & ReadState<
  | 'canPinThread' | 'getProject' | 'getThreadAccess' | 'identities' | 'isSiteAdmin' | 'threads'
  | 'threadsById' | 'userPinnedByViewer' | 'userThreadDraftsByViewer' | 'viewer'
>;

export function createThreadActions({
  read, connected, loc, formatActionError, handleMutationFailure, loadThreadRepositories, loadThreadWorkspace, refreshBootstrapFromBackend, showThread,
  mapThread, syncThread, refreshThreadDetail, withCanTalk, withCanAdmin, setThreads, setFilesByThread, setGitByThread, setGitCloneHistory,
  setUserPinnedByViewer, setUserThreadDraftsByViewer, setNewThreadModalOpen,
}: Dependencies) {
  return {
    async saveThreadDraft(input) {
      const cur = read();
      const existingId = input.id;
      const id = existingId || `draft-${shortHex(6)}`;
      const payload = {
        version: input.version,
        attachments: input.attachments ?? [],
        ...(input.repositories?.length ? { repositories: input.repositories } : {}),
        title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent,
      };
      const draft: NewThreadDraft = { id, ...payload, version: (input.version ?? 0) + 1, updatedAt: nowTime() };
      if (!connected) {
        const current = cur.userThreadDraftsByViewer[cur.viewer]?.[0];
        if (current?.id !== (existingId ?? undefined) || current?.version !== input.version) {
          return { error: tStore(loc(), 'draftConflict') };
        }
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], draft) }));
        return { draftId: id };
      }
      try {
        const srv = await (existingId
          ? api.apiUpdateThreadDraft(existingId, payload)
          : api.apiCreateThreadDraft(payload));
        const saved = srv?.id ? srv : draft;
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], saved) }));
        return { draftId: saved.id };
      } catch (err) {
        if (err instanceof api.ApiError && err.status === 409) {
          void refreshBootstrapFromBackend();
          return { error: tStore(loc(), 'draftConflict') };
        }
        return { error: formatActionError(err) };
      }
    },
    async deleteThreadDraft(draftId, version) {
      const cur = read();
      if (connected && draftId && version !== undefined) {
        try {
          await api.apiDeleteThreadDraft(draftId, version);
          void refreshBootstrapFromBackend();
        } catch (err) {
          return { error: formatActionError(err) };
        }
      }
      discardDraftSecretLeases(null);
      setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: deleteThreadDraftHelper(p[cur.viewer] ?? [], draftId, version) }));
      return {};
    },
    async createThread(input) {
      const cur = read();
      const targetProject = cur.getProject(input.projectId);
      if (input.projectId !== null && (!targetProject || !canTalkInProjectHelper(targetProject, cur.viewer, cur.isSiteAdmin))) return {};
      const body = input.prompt.trim();
      const grants = getDraftSecretGrants(null);
      if (!body && !grants.length && !input.attachments?.length) return {};
      const clearPublishedDraft = () => {
        if (!input.draftId) return;
        setUserThreadDraftsByViewer((prev) => ({
          ...prev, [cur.viewer]: deleteThreadDraftHelper(prev[cur.viewer] ?? [], input.draftId, input.draftVersion),
        }));
      };
      const currentLoc = loc();
      const title = input.title.trim() || deriveThreadTitle(body, currentLoc);
      if (!connected) {
        const nextIid = cur.threads.reduce((m, t) => Math.max(m, t.iid), 0) + 1;
        const id = cur.threadsById.has(`th-${nextIid}`) ? `th-${nextIid}-${shortHex(4)}` : `th-${nextIid}`;
        const createdAt = nowTime();
        const hostSite = cur.identities.find((i) => i.address === cur.viewer)?.site ?? '';
        const baseThread: Thread = { id, iid: nextIid, projectId: input.projectId, hostSite, title, status: 'open', starter: cur.viewer, createdAt, updatedAt: createdAt, summaryAgent: input.summaryAgent, summary: '', summaryUpdatedAt: null, participants: [{ address: cur.viewer, subscribed: true }], items: [] };
        const mentions = extractMentions(body, cur.identities);
        const participants = [...baseThread.participants];
        const notifiedHumans: string[] = [];
        // Never auto-enroll mentioned nonmembers locally; only notify existing project/thread members.
        for (const address of mentions) {
          const person = cur.identities.find((id) => id.address === address);
          if (!person || person.kind !== 'human' || person.archived || address === cur.viewer) continue;
          if (!targetProject || !canViewProjectHelper(targetProject, address, false)) continue;
          notifiedHumans.push(address);
          participants.push({ address, subscribed: true, role: 'talk' });
        }
        const post1: ThreadPostItem = { type: 'post', seq: 1, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: null, body: appendGrantReferences(body, grants), mentions, attachments: input.attachments ?? [], triggeredRuns: [], unreadFor: notifiedHumans, unhandledMentionFor: notifiedHumans.filter((a) => mentions.includes(a)) };
        discardDraftSecretLeases(null);
        setThreads((p) => [{ ...baseThread, participants, items: [post1] }, ...p]);
        clearPublishedDraft();
        showThread(id); setNewThreadModalOpen(false);
        return { threadId: id };
      }
      const idemKey = api.createIdempotencyKey();
      const payload = buildCreateThreadWirePayloadHelper({ title, prompt: body, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent, attachments: input.attachments }, cur.identities, grants);
      const restoreGrants = submitDraftSecretLeases(null);
      try {
        const res = await api.apiCreateThread({
          draftId: input.draftId,
          draftVersion: input.draftVersion,
          autoTitle: !input.title.trim(),
          ...payload,
          ...(input.repositories?.length ? { repositories: input.repositories } : {}),
          idempotencyKey: idemKey,
        });
        const srv = res?.thread;
        if (!srv) {
          restoreGrants?.();
          return { error: tStore(currentLoc, 'actionErrorFallback') };
        }
        setThreads((p) => [srv, ...p.filter((t) => t.id !== srv.id)]);
        if (res.files) setFilesByThread((p) => ({ ...p, [srv.id]: res.files! }));
        if (res.git) setGitByThread((p) => ({ ...p, [srv.id]: res.git! }));
        if (input.repositories?.length) {
          void loadThreadRepositories(srv.id, true);
          void loadThreadWorkspace(srv.id, true);
          void api.fetchGitCloneHistory().then((history) => {
            if (Array.isArray(history)) setGitCloneHistory(history);
          }).catch(() => {});
        }
        clearPublishedDraft();
        showThread(srv.id);
        setNewThreadModalOpen(false);
        if (input.spawnAgent || input.draftId) void refreshBootstrapFromBackend();
        return { threadId: srv.id };
      } catch (err) {
        restoreGrants?.();
        return { error: formatActionError(err) };
      }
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
          .then(() => refreshThreadDetail(threadId).catch(() => {}))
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
    async setThreadStatus(threadId, nextStatus) {
      const thread = withCanAdmin(threadId);
      if (!thread || thread.status === nextStatus) return {};
      const event = makeEventItem(read().viewer,
        tStore(loc(), nextStatus === 'closed' ? 'evClosedThread' : 'evReopenedThread', { iid: thread.iid }));
      if (!connected) {
        mapThread(threadId, (t) => ({
          ...t, status: nextStatus, updatedAt: event.createdAt, items: [...t.items, event],
        }));
        return {};
      }
      try {
        const srv = await api.apiUpdateThread(threadId, { status: nextStatus });
        if (srv?.id) syncThread(threadId, srv);
        else mapThread(threadId, (t) => ({
          ...t, status: nextStatus, updatedAt: event.createdAt, items: [...t.items, event],
        }));
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async setThreadSummaryAgent(threadId, agentAddress) {
      if (!withCanAdmin(threadId)) return {};
      const event = makeEventItem(read().viewer, agentAddress
        ? tStore(loc(), 'evSetSummaryAgent', { agent: formatMentionHandle(agentAddress) })
        : tStore(loc(), 'evSetSummaryAuto'));
      if (!connected) {
        mapThread(threadId, (t) => ({ ...t, summaryAgent: agentAddress, items: [...t.items, event] }));
        return {};
      }
      try {
        await api.apiSetThreadSummaryAgent(threadId, agentAddress);
        mapThread(threadId, (t) => ({ ...t, summaryAgent: agentAddress, items: [...t.items, event] }));
        void refreshThreadDetail(threadId).catch(() => {});
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async refreshThreadSummary(threadId) {
      if (!withCanTalk(threadId)) return {};
      try {
        await api.apiRefreshThreadSummary(threadId);
        void refreshThreadDetail(threadId).catch(() => {});
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async updateThreadSummaryManual(threadId, summary) {
      if (!withCanTalk(threadId)) return {};
      const trimmed = summary.trim();
      const summaryUpdatedAt = trimmed ? nowTime() : null;
      if (!connected) {
        mapThread(threadId, (t) => ({ ...t, summary: trimmed, summaryUpdatedAt, summaryPostSeq: trimmed ? getMaxSeq(t.items) : 0 }));
        return {};
      }
      try {
        await api.apiUpdateThreadSummary(threadId, trimmed);
        mapThread(threadId, (t) => ({ ...t, summary: trimmed, summaryUpdatedAt, summaryPostSeq: trimmed ? getMaxSeq(t.items) : 0 }));
        void refreshThreadDetail(threadId).catch(() => {});
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
  } satisfies Partial<StudioApi>;
}
