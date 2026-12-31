import type { Attachment, PendingThreadSubmission, PostEdit, ThreadEventItem, ThreadPostItem } from '../../types/models';
import { updateThreadActivity } from '../../lib/threadActivity';
import { formatStructuredQuoteBlock } from '../../lib/threadStream';
import { canonicalizeMentionsForWire, formatMentionHandle, prettifyComposerText } from '../../lib/identityPrettifier';
import { isRemoteThread } from '../../lib/studioRouter';
import { appendGrantReferences, cancelDraftSecretRetry, getDraftSecretGrants, submitDraftSecretLeases } from '../../lib/secretLeaseTokens';
import { computeWakePlan, extractMentions } from '../wakePlan';
import { tStore } from '../../i18n/storeMessages';
import { canViewProjectHelper, sameIdentity } from '../studioPermissions';
import {
  buildCreatePostWirePayloadHelper, getMaxSeq, makeEventItem, mergeThreadPreservingLiveRuns,
  nowTime, shortHex,
} from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'formatActionError' | 'updateDrafts' | 'readDraft' | 'mapThread' | 'setThreads'
  | 'setComposerAttachmentsByThread' | 'setReplyTargetByThread' | 'setComposerQuotesByThread'
  | 'setComposerQuoteModeByThread' | 'setComposerFocusRequestByThread' | 'setSkippedWakeByThread' | 'setExecutionHolds'
> & ReadState<
  | 'composerAttachmentsByThread' | 'composerQuoteModeByThread' | 'composerQuotesByThread'
  | 'getThreadAccess' | 'identities' | 'replyTargetByThread' | 'skippedWakeByThread' | 'threadsById'
  | 'viewer'
>;

export function createComposerActions({
  read, connected, loc, formatActionError, updateDrafts, readDraft, mapThread, setThreads,
  setComposerAttachmentsByThread, setReplyTargetByThread, setComposerQuotesByThread,
  setComposerQuoteModeByThread, setComposerFocusRequestByThread, setSkippedWakeByThread, setExecutionHolds,
}: Dependencies) {
  const requestComposerFocus = (threadId: string) => {
    setComposerFocusRequestByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? 0) + 1 }));
  };
  return {
    requestComposerFocus,
    setComposerDraft(threadId, draft) {
      // The editor normalizes committed text. Preserve IME preedit text verbatim.
      if (draft !== (readDraft(threadId) ?? '')) cancelDraftSecretRetry(threadId);
      updateDrafts((prev) => (prev[threadId] === draft ? prev : { ...prev, [threadId]: draft }));
    },
    insertTextIntoComposer(threadId, snippet) {
      if (!snippet) return;
      cancelDraftSecretRetry(threadId);
      updateDrafts((prev) => {
        const cur = prev[threadId] ?? '';
        const clean = prettifyComposerText(snippet);
        const sep = cur.length === 0 || /[\s\n]$/.test(cur) ? '' : ' ';
        return { ...prev, [threadId]: prettifyComposerText(`${cur}${sep}${clean}`) };
      });
      requestComposerFocus(threadId);
    },
    addComposerAttachment(threadId, attachment) {
      cancelDraftSecretRetry(threadId);
      setComposerAttachmentsByThread((prev) => {
        const existing = prev[threadId] ?? [];
        return existing.some((a) => a.uri === attachment.uri) ? prev : { ...prev, [threadId]: [...existing, attachment] };
      });
    },
    removeComposerAttachment(threadId, uri) {
      setComposerAttachmentsByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((a) => a.uri !== uri) }));
    },
    setReplyTarget(threadId, target) {
      if (target) cancelDraftSecretRetry(threadId);
      setReplyTargetByThread((prev) => ({ ...prev, [threadId]: target }));
      if (target) {
        setComposerQuotesByThread((prev) => ((prev[threadId]?.length ?? 0) > 0 ? { ...prev, [threadId]: [] } : prev));
        requestComposerFocus(threadId);
      }
    },
    addComposerQuote(threadId, item, inlineFormattedBlock) {
      const cleanExcerpt = item.excerpt.trim();
      if (!cleanExcerpt) return;
      cancelDraftSecretRetry(threadId);
      const mode = read().composerQuoteModeByThread[threadId] ?? 'stacked';
      setReplyTargetByThread((p) => (p[threadId] ? { ...p, [threadId]: null } : p));
      const id = `q-${item.seq}-${shortHex(4)}`;
      setComposerQuotesByThread((p) => { const ex = p[threadId] ?? []; return ex.some((q) => q.seq === item.seq && q.excerpt === cleanExcerpt) ? p : { ...p, [threadId]: [...ex, { id, seq: item.seq, author: item.author, excerpt: cleanExcerpt }] }; });
      if (mode === 'inline') {
        const block = inlineFormattedBlock ?? `${formatStructuredQuoteBlock(item)}\n\n`;
        updateDrafts((p) => { const c = p[threadId] ?? ''; return { ...p, [threadId]: `${c}${c.length === 0 || /\n\n$/.test(c) ? '' : /\n$/.test(c) ? '\n' : '\n\n'}${block}` }; });
      }
      requestComposerFocus(threadId);
    },
    removeComposerQuote(threadId, quoteId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).filter((q) => q.id !== quoteId) })); },
    clearComposerQuotes(threadId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] })); },
    setComposerQuoteMode(threadId, mode, formatBlock) {
      setComposerQuoteModeByThread((p) => ({ ...p, [threadId]: mode }));
      const pending = mode === 'inline' ? (read().composerQuotesByThread[threadId] ?? []) : [];
      if (pending.length > 0) {
        updateDrafts((p) => {
          let cur = p[threadId] ?? '';
          for (const q of pending) if (!cur.includes(`(#${q.seq})`)) cur = `${cur}${cur.length === 0 || /\n\n$/.test(cur) ? '' : /\n$/.test(cur) ? '\n' : '\n\n'}${formatBlock ? formatBlock(q) : formatStructuredQuoteBlock(q)}\n\n`;
          return { ...p, [threadId]: cur };
        });
      }
    },
    toggleSkipWakeTarget(threadId, address) {
      setSkippedWakeByThread((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? {}), [address]: !prev[threadId]?.[address] } }));
    },
    restoreAllWakeTargets(threadId) { setSkippedWakeByThread((prev) => ({ ...prev, [threadId]: {} })); },
    async submitPost(threadId, override) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread) return { ok: false };
      const access = cur.getThreadAccess(thread);
      if (thread.status !== 'open' || !access.canTalk) return { ok: false };
      const isDirect = override !== undefined && typeof override.body === 'string';
      const forceSilent = Boolean(override?.silent);
      const pendingQuotes = isDirect ? [] : (cur.composerQuotesByThread[threadId] ?? []);
      const quoteMode = cur.composerQuoteModeByThread[threadId] ?? 'stacked';
      const draftInput = isDirect ? override.body!.trim() : (readDraft(threadId) ?? '').trim();
      const attachments = isDirect ? (override.attachments ?? []) : (cur.composerAttachmentsByThread[threadId] ?? []);
      const grants = isDirect ? [] : getDraftSecretGrants(threadId);
      if (!draftInput && !pendingQuotes.length && !attachments.length && !grants.length) return { ok: false };

      const currentLoc = loc();
      const replyTarget = isDirect ? null : (cur.replyTargetByThread[threadId] ?? null);
      let rawDraft = draftInput;
      if (!isDirect && pendingQuotes.length > 0 && quoteMode === 'stacked') {
        const stacked = pendingQuotes.map((q) => formatStructuredQuoteBlock(q)).join('\n\n');
        rawDraft = draftInput ? `${stacked}\n\n${draftInput}` : stacked;
      }
      const effectiveSkipped: Record<string, boolean> = { ...(isDirect ? undefined : cur.skippedWakeByThread[threadId]) };
      if (!isDirect && pendingQuotes.length === 0 && replyTarget && replyTarget.author !== cur.viewer && !forceSilent && !effectiveSkipped[replyTarget.author]) {
        const probe = computeWakePlan(thread, rawDraft, cur.viewer, cur.identities, effectiveSkipped);
        if (!probe.agents.some((a) => a.address === replyTarget.author) && !probe.humans.some((h) => h.address === replyTarget.author)) {
          const handle = formatMentionHandle(replyTarget.author);
          rawDraft = rawDraft ? `${handle} ${rawDraft}` : handle;
        }
      }
      const plan = computeWakePlan(thread, rawDraft, cur.viewer, cur.identities, effectiveSkipped);
      const mentions = extractMentions(rawDraft, cur.identities);
      const resolvedInReplyTo = isDirect ? (override.inReplyTo ?? null) : replyTarget ? replyTarget.seq : pendingQuotes[0]?.seq ?? null;
      const remote = isRemoteThread(thread);
      const createdAt = nowTime();
      const skippedAll = Array.from(new Set([
        ...(forceSilent ? [...plan.agents, ...plan.humans].map((e) => e.address) : [...plan.agents, ...plan.humans].filter((e) => e.skipped).map((e) => e.address)),
        ...Object.entries(effectiveSkipped).filter(([, s]) => s).map(([a]) => a),
      ]));

      const payload = buildCreatePostWirePayloadHelper(
        { body: rawDraft, inReplyTo: resolvedInReplyTo, attachments, skippedTargets: skippedAll, ...(forceSilent ? { silent: true } : {}) },
        cur.identities, grants,
      );
      rawDraft = appendGrantReferences(rawDraft, grants);
      const restoreGrants = isDirect ? undefined : submitDraftSecretLeases(threadId);

      // Capture unsent composer state so recoverable failures (409 stage_expired,
      // 503 babylon_unavailable / aigis_unavailable) never silently drop drafts.
      const savedDraft = isDirect ? '' : (readDraft(threadId) ?? '');
      const savedAttachments = isDirect ? [] : [...attachments];
      const savedReplyTarget = isDirect ? null : replyTarget;
      const savedQuotes = isDirect ? [] : [...pendingQuotes];
      const savedSkipped = isDirect ? {} : { ...(cur.skippedWakeByThread[threadId] ?? {}) };
      const shouldPreserveDraftOnError = (err: unknown): boolean =>
        api.isStageExpiredError(err) ||
        api.isBabylonUnavailableError(err) ||
        api.isAigisUnavailableError(err);
      const restoreComposerDraft = () => {
        if (isDirect) return;
        if (!readDraft(threadId)?.trim()) restoreGrants?.();
        updateDrafts((p) => (p[threadId]?.trim() ? p : { ...p, [threadId]: savedDraft }));
        if (savedAttachments.length > 0) {
          setComposerAttachmentsByThread((p) => {
            const current = p[threadId] ?? [];
            const seen = new Set(current.map((a) => a.uri));
            const restored = [...current, ...savedAttachments.filter((a) => !seen.has(a.uri))];
            return { ...p, [threadId]: restored };
          });
        }
        if (savedReplyTarget) {
          setReplyTargetByThread((p) => (p[threadId] ? p : { ...p, [threadId]: savedReplyTarget }));
        }
        if (savedQuotes.length > 0) {
          setComposerQuotesByThread((p) => ((p[threadId]?.length ?? 0) > 0 ? p : { ...p, [threadId]: savedQuotes }));
        }
        if (Object.keys(savedSkipped).length > 0) {
          setSkippedWakeByThread((p) => (Object.keys(p[threadId] ?? {}).length > 0 ? p : { ...p, [threadId]: savedSkipped }));
        }
      };

      const upsertPendingSubmission = (
        existing: readonly PendingThreadSubmission[] | undefined,
        tempId: string | null,
        entry: PendingThreadSubmission,
      ): PendingThreadSubmission[] => {
        const list = existing ?? [];
        const withoutTemp = tempId ? list.filter((s) => s.id !== tempId) : list;
        if (entry.operationId && withoutTemp.some((s) => s.operationId === entry.operationId)) {
          return withoutTemp.map((s) =>
            s.operationId === entry.operationId ? { ...s, ...entry, id: s.id } : s,
          );
        }
        return [...withoutTemp, entry];
      };

      // Remote threads: NEVER assign a provisional canonical seq; track pending submission cleanly.
      if (remote) {
        const pendingOp: PendingThreadSubmission = {
          id: `pend-${shortHex(8)}`,
          operationId: `op-${shortHex(12)}`,
          kind: 'post',
          author: cur.viewer,
          inReplyTo: resolvedInReplyTo,
          body: rawDraft,
          createdAt,
          status: 'pending',
        };
        mapThread(threadId, (t) => ({
          ...t,
          updatedAt: createdAt,
          pendingSubmissions: [...(t.pendingSubmissions ?? []), pendingOp],
        }));
        if (!isDirect) {
          updateDrafts((p) => ({ ...p, [threadId]: '' })); setComposerAttachmentsByThread((p) => ({ ...p, [threadId]: [] }));
          setReplyTargetByThread((p) => ({ ...p, [threadId]: null })); setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] }));
          setSkippedWakeByThread((p) => ({ ...p, [threadId]: {} }));
        }
        if (!connected) {
          return { ok: true };
        }
        try {
          const res = await api.apiCreatePost(threadId, {
            ...payload,
            idempotencyKey: api.createIdempotencyKey(),
          });
          if (res?.status === 'rejected' && restoreGrants) throw new Error(res.error ?? tStore(currentLoc, 'actionErrorFallback'));
          const durableOpId = res?.operationId ?? pendingOp.operationId;
          if (res?.thread?.id) {
            setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, res.thread!) : t)));
          } else if (res?.status === 'rejected') {
            mapThread(threadId, (t) => ({
              ...t,
              pendingSubmissions: upsertPendingSubmission(t.pendingSubmissions, pendingOp.id, {
                ...pendingOp,
                operationId: durableOpId,
                status: 'rejected',
                error: res.error ?? 'Rejected by home site',
              }),
            }));
          } else if (res?.status === 'pending' || res?.pending) {
            mapThread(threadId, (t) => ({
              ...t,
              pendingSubmissions: upsertPendingSubmission(t.pendingSubmissions, pendingOp.id, {
                ...pendingOp,
                operationId: durableOpId,
                status: 'pending',
              }),
            }));
          } else {
            mapThread(threadId, (t) => ({
              ...t,
              pendingSubmissions: (t.pendingSubmissions ?? []).filter((s) => s.id !== pendingOp.id && s.operationId !== durableOpId),
            }));
            void api.apiGetThread(threadId)
              .then((detail) => {
                if (detail?.id) {
                  setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, detail) : t)));
                }
              })
              .catch(() => {});
          }
          if (res?.holds?.length) setExecutionHolds((p) => { const seen = new Set(p.map((h) => h.id)); const added = res.holds!.filter((h) => !seen.has(h.id)); return added.length ? [...p, ...added] : p; });
          return { ok: true };
        } catch (err) {
          const error = formatActionError(err);
          if (restoreGrants || shouldPreserveDraftOnError(err)) {
            mapThread(threadId, (t) => ({
              ...t,
              pendingSubmissions: (t.pendingSubmissions ?? []).filter((s) => s.id !== pendingOp.id),
            }));
            restoreComposerDraft();
            return { ok: false, error };
          }
          mapThread(threadId, (t) => ({
            ...t,
            pendingSubmissions: (t.pendingSubmissions ?? []).map((s) =>
              s.id === pendingOp.id ? { ...s, status: 'rejected', error } : s,
            ),
          }));
          return { ok: false, error };
        }
      }

      const nextSeq = getMaxSeq(thread.items) + 1;
      const activeHumans = forceSilent ? [] : plan.humans.filter((h) => !h.skipped);
      const unreadFor: string[] = [];
      const unhandledMentionFor: string[] = [];
      const extraEvents: ThreadEventItem[] = [];
      const nextParticipants = [...thread.participants];
      const viewerIdx = nextParticipants.findIndex((p) => sameIdentity(p.address, cur.viewer));
      if (!connected && viewerIdx === -1) {
        nextParticipants.push({ address: cur.viewer, subscribed: true, role: access.role ?? 'talk' });
        extraEvents.push(makeEventItem(cur.viewer, tStore(currentLoc, 'evJoinedSubscribed')));
      }
      // Never auto-enroll mentioned nonmembers locally.
      for (const h of activeHumans) {
        const isMember = nextParticipants.some((p) => sameIdentity(p.address, h.address)) || (access.project ? canViewProjectHelper(access.project, h.address, false) : false);
        if (!isMember) {
          if (h.reason === 'mention') extraEvents.push(makeEventItem('system', tStore(currentLoc, 'evCannotNotifyNonMember', { target: formatMentionHandle(h.address) })));
          continue;
        }
        unreadFor.push(h.address);
        if (h.reason === 'mention') unhandledMentionFor.push(h.address);
      }
      if (skippedAll.length > 0) {
        extraEvents.push(makeEventItem(cur.viewer, tStore(currentLoc, 'evSkippedWake', { seq: nextSeq, targets: skippedAll.map(formatMentionHandle).join(', ') })));
      }
      const newPost: ThreadPostItem = { type: 'post', seq: nextSeq, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: resolvedInReplyTo, body: rawDraft, mentions, attachments, triggeredRuns: [], unreadFor, unhandledMentionFor };
      const extraEventIds = new Set(extraEvents.map((ev) => ev.id));
      mapThread(threadId, (t) => ({
        ...t, updatedAt: createdAt, participants: nextParticipants,
        items: updateThreadActivity(t.items, cur.viewer, {
          read: true, handleMentions: 'all', reply: newPost, events: extraEvents,
        }),
      }));
      if (!isDirect) {
        updateDrafts((p) => ({ ...p, [threadId]: '' })); setComposerAttachmentsByThread((p) => ({ ...p, [threadId]: [] }));
        setReplyTargetByThread((p) => ({ ...p, [threadId]: null })); setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] }));
        setSkippedWakeByThread((p) => ({ ...p, [threadId]: {} }));
      }
      if (!connected) {
        return { ok: true };
      }
      try {
        const res = await api.apiCreatePost(threadId, payload);
        if (res?.status === 'rejected') throw new Error(res.error ?? tStore(currentLoc, 'actionErrorFallback'));
        if (res?.thread?.id) {
          setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, res.thread!) : t)));
        } else if (res?.status === 'pending' || res?.pending) {
          const opId = res.operationId ?? `op-${shortHex(12)}`;
          mapThread(threadId, (t) => ({
            ...t,
            items: t.items.filter((item) => item.id !== newPost.id && !extraEventIds.has(item.id)),
            pendingSubmissions: upsertPendingSubmission(t.pendingSubmissions, null, {
              id: `pend-${opId}`,
              operationId: opId,
              kind: 'post',
              author: cur.viewer,
              inReplyTo: resolvedInReplyTo,
              body: rawDraft,
              createdAt,
              status: 'pending',
            }),
          }));
        }
        if (res?.holds?.length) setExecutionHolds((p) => { const seen = new Set(p.map((h) => h.id)); const added = res.holds!.filter((h) => !seen.has(h.id)); return added.length ? [...p, ...added] : p; });
        return { ok: true };
      } catch (err) {
        const error = formatActionError(err);
        mapThread(threadId, (t) => ({
          ...t,
          items: t.items.filter((item) => item.id !== newPost.id && !extraEventIds.has(item.id)),
        }));
        restoreComposerDraft();
        return { ok: false, error };
      }
    },
    async editPost(threadId, seq, input) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread) return { ok: false };
      const access = cur.getThreadAccess(thread);
      if (thread.status !== 'open' || !access.canTalk) return { ok: false };
      const targetPost = thread.items.find(
        (item): item is ThreadPostItem => item.type === 'post' && item.seq === seq,
      );
      if (!targetPost || targetPost.isAgreement || targetPost.fusedIntoSeq != null) return { ok: false };
      if (!sameIdentity(targetPost.author, cur.viewer)) return { ok: false };

      const currentLoc = loc();
      const wireBody = canonicalizeMentionsForWire(input.body, cur.identities);
      const nextAttachments: Attachment[] = input.attachments !== undefined ? input.attachments : targetPost.attachments;
      const expectedEditSeq = input.expectedEditSeq ?? (targetPost.editSeq ?? 0);

      const applyEditToPost = (post: ThreadPostItem, edit: PostEdit): ThreadPostItem => {
        const existingEdits = post.edits ?? [];
        const deduped = existingEdits.some((e) => e.editSeq === edit.editSeq)
          ? existingEdits.map((e) => (e.editSeq === edit.editSeq ? edit : e))
          : [...existingEdits, edit];
        return {
          ...post,
          originalBody: post.originalBody ?? post.body,
          originalAttachments: post.originalAttachments ?? post.attachments,
          body: edit.body,
          mentions: edit.mentions,
          attachments: edit.attachments,
          editSeq: edit.editSeq,
          editedAt: edit.createdAt,
          edits: deduped,
        };
      };

      if (!connected) {
        const createdAt = nowTime();
        const nextEdit: PostEdit = {
          editSeq: expectedEditSeq + 1,
          revision: (thread.revision ?? 0) + 1,
          editor: cur.viewer,
          body: wireBody,
          mentions: extractMentions(wireBody, cur.identities),
          attachments: nextAttachments,
          silent: Boolean(input.silent),
          ...(input.skippedTargets?.length ? { skippedTargets: input.skippedTargets } : {}),
          createdAt,
        };
        mapThread(threadId, (t) => ({
          ...t,
          updatedAt: createdAt,
          items: t.items.map((item) =>
            item.type === 'post' && item.seq === seq ? applyEditToPost(item, nextEdit) : item,
          ),
        }));
        return { ok: true };
      }

      try {
        const res = await api.apiEditPost(threadId, seq, {
          body: wireBody,
          ...(input.attachments !== undefined ? { attachments: input.attachments } : {}),
          ...(input.silent ? { silent: true } : {}),
          ...(input.skippedTargets?.length ? { skippedTargets: input.skippedTargets } : {}),
          expectedEditSeq,
        });
        if (res?.status === 'rejected') {
          throw new Error(res.error ?? tStore(currentLoc, 'actionErrorFallback'));
        }
        if (res?.status === 'pending' || res?.pending) {
          const opId = res.operationId ?? `op-${shortHex(12)}`;
          const createdAt = nowTime();
          mapThread(threadId, (t) => ({
            ...t,
            updatedAt: createdAt,
            pendingSubmissions: [
              ...(t.pendingSubmissions ?? []).filter((s) => s.operationId !== opId),
              {
                id: `pend-${opId}`,
                operationId: opId,
                kind: 'edit_post',
                author: cur.viewer,
                inReplyTo: seq,
                body: wireBody,
                createdAt,
                status: 'pending',
              },
            ],
          }));
          return { ok: true };
        }
        if (res?.edit) {
          const committedEdit = res.edit;
          mapThread(threadId, (t) => ({
            ...t,
            updatedAt: committedEdit.createdAt || t.updatedAt,
            ...(typeof res.revision === 'number' ? { revision: res.revision } : {}),
            items: t.items.map((item) =>
              item.type === 'post' && item.seq === seq ? applyEditToPost(item, committedEdit) : item,
            ),
          }));
        }
        return { ok: true };
      } catch (err) {
        const details = err instanceof api.ApiError && err.details && typeof err.details === 'object'
          ? (err.details as { code?: string })
          : undefined;
        const conflict = err instanceof api.ApiError && err.status === 409 && details?.code === 'edit_conflict';
        return { ok: false, error: formatActionError(err), ...(conflict ? { conflict: true } : {}) };
      }
    },
  } satisfies Partial<StudioApi>;
}
