import type { StudioUpdates } from './store/state';
import { normalizeExecutionHold, normalizeRunState, normalizeUsage } from './wireAdapters';
import { useCallback, useEffect, useRef, type Dispatch, type SetStateAction } from 'react';
import type {
  ApprovalHistoryItem,
  Cronjob,
  ExecutionGateHold,
  ExecutionGatePolicy,
  Identity,
  ResourceShare,
  StudioTeam,
  Thread,
  ThreadFuseDraft,
  ThreadInvitation,
  ThreadManagedRepository,
  ThreadRunFrame,
  ThreadRunItem,
  ThreadSyncStatus,
  UserSecret,
  WorkerAccountSlot,
  WorkerLoginSession,
  WorkerResource,
} from '../types/models';
import * as api from './httpClient';
import type { StudioBootstrapResponse } from './httpClient';
import { appendRunActivity, isStaleRunUpdate, mergeRunFrames } from './runStream';
import type { AuthenticatedSession } from './sessionStore';
import { createStreamRecovery, needsSnapshot, type StudioHello } from './streamRecovery';
import { mergeThreadPreservingLiveRuns, upsertById } from './studioHelpers';
import { parseIdentityAddress } from './wakePlan';
import { sameIdentity } from './studioPermissions';
import { normalizeFuseDraft, normalizeInvitation, normalizeThread } from './wireAdapters';

export interface EventStreamLatest {
  activeThreadId: string;
  threads: readonly Thread[];
  threadsById: ReadonlyMap<string, Thread>;
}

export interface UseStudioEventStreamInput {
  isLiveSession: boolean;
  session: AuthenticatedSession | undefined;
  shouldLoadInitialWorkspace: boolean;
  initialThreadId: string;
  beginApprovalRead: StudioUpdates['beginApprovalRead'];
  applyBootstrap: (data: StudioBootstrapResponse, approvals: ReturnType<StudioUpdates['beginApprovalRead']>) => void;
  onSessionSwitch?: (nextBootstrap: StudioBootstrapResponse) => void;
  loadThreadWorkspace: (threadId: string, force?: boolean) => Promise<void>;
  loadThreadRepositories: (threadId: string, force?: boolean) => Promise<void>;
  read: () => EventStreamLatest;
  setStreamReconnecting: Dispatch<SetStateAction<boolean>>;
  setThreads: Dispatch<SetStateAction<Thread[]>>;
  setIdentities: Dispatch<SetStateAction<Identity[]>>;
  setWorkerResources: Dispatch<SetStateAction<WorkerResource[]>>;
  setWorkerAccounts: Dispatch<SetStateAction<WorkerAccountSlot[]>>;
  setTeams: Dispatch<SetStateAction<StudioTeam[]>>;
  setCompletionModel: Dispatch<SetStateAction<string | null | undefined>>;
  setExecutionGatePolicy: Dispatch<SetStateAction<ExecutionGatePolicy>>;
  setExecutionHolds: Dispatch<SetStateAction<ExecutionGateHold[]>>;
  setInvitations: Dispatch<SetStateAction<ThreadInvitation[]>>;
  setResourceShares: Dispatch<SetStateAction<ResourceShare[]>>;
  setApprovalHistory: Dispatch<SetStateAction<ApprovalHistoryItem[]>>;
  setCronjobs: Dispatch<SetStateAction<Cronjob[]>>;
  setSecrets: Dispatch<SetStateAction<UserSecret[]>>;
  setThreadRepositoriesByThread: Dispatch<SetStateAction<Record<string, ThreadManagedRepository[]>>>;
}

export function useStudioEventStream({
  isLiveSession,
  session,
  shouldLoadInitialWorkspace,
  initialThreadId,
  beginApprovalRead,
  applyBootstrap,
  onSessionSwitch,
  loadThreadWorkspace,
  loadThreadRepositories,
  read,
  setStreamReconnecting,
  setThreads,
  setIdentities,
  setWorkerResources,
  setWorkerAccounts,
  setTeams,
  setCompletionModel, setExecutionGatePolicy,
  setExecutionHolds,
  setInvitations,
  setResourceShares,
  setApprovalHistory,
  setCronjobs,
  setSecrets,
  setThreadRepositoriesByThread,
}: UseStudioEventStreamInput) {
  const loginUpdateListenersRef = useRef<Set<(session: WorkerLoginSession) => void>>(new Set());
  useEffect(() => {
    if (!isLiveSession || !session) return undefined;
    let cancelled = false;

    const handleBootstrapSnapshot = (data: StudioBootstrapResponse, approvals = beginApprovalRead()) => {
      if (cancelled) return;
      if (data.viewer && !sameIdentity(data.viewer, session.viewer) && onSessionSwitch) {
        onSessionSwitch(data);
        return;
      }
      applyBootstrap(data, approvals);
    };

    const recovery = createStreamRecovery({
      onRestoring: setStreamReconnecting,
      refreshHolds: async () => {
        const approvals = beginApprovalRead();
        const holds = await api.apiListGateHolds('pending');
        if (!cancelled) approvals.setExecutionHolds(holds);
      },
      refreshAll: async () => {
        const approvals = beginApprovalRead();
        const data = await api.fetchStudioBootstrap();
        handleBootstrapSnapshot(data, approvals);
      },
      refreshThread: async (threadId) => {
        const next = await api.apiGetThread(threadId);
        if (!cancelled) {
          setThreads((prev) => prev.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, next) : t)));
        }
      },
    });

    const resync = () => {
      const targets = new Set<string>();
      const { activeThreadId, threads } = read();
      if (activeThreadId) targets.add(activeThreadId);
      for (const t of threads) {
        if (t.items.some((item) => item.type === 'run' && item.status === 'running')) targets.add(t.id);
      }
      recovery.resync([...targets]);
    };

    if (shouldLoadInitialWorkspace && initialThreadId) {
      void loadThreadWorkspace(initialThreadId);
      void loadThreadRepositories(initialThreadId);
    }

    let cursor = { bootId: session.bootstrap.bootId, currentSeq: session.bootstrap.currentSeq };
    const closeSse = api.openStudioEventStream((evt) => {
      if (cancelled) return;
      if (evt.type === 'hello' && evt.payload && typeof evt.payload === 'object') {
        const hello = evt.payload as StudioHello;
        recovery.connected();
        if (Array.isArray(hello.onlineHumans)) {
          const online = new Set(hello.onlineHumans);
          const localSite = parseIdentityAddress(session.bootstrap.viewer).site;
          setIdentities((prev) => prev.map((id) =>
            id.kind === 'human' && id.status !== 'archived' && id.site === localSite
              ? { ...id, status: online.has(id.address) ? 'online' : 'offline' }
              : id,
          ));
        }
        if (needsSnapshot(hello, cursor)) resync();
        cursor = { bootId: hello.bootId, currentSeq: hello.replayFromSeq ?? hello.currentSeq };
        return;
      }
      if (evt.type === 'resync_required') {
        resync();
        return;
      }
      if (evt.type === 'bootstrap' && evt.payload && typeof evt.payload === 'object' && 'threads' in evt.payload) {
        handleBootstrapSnapshot(evt.payload as StudioBootstrapResponse);
        return;
      }

      let innerPayload: unknown = evt.payload;
      let eventThreadId: string | null = null;
      let eventHomeSite: string | null = null;
      let eventEmittedAt: string | undefined;
      if (evt.payload && typeof evt.payload === 'object') {
        const env = evt.payload as { seq?: number; threadId?: string | null; homeSite?: string | null; emittedAt?: string; payload?: unknown };
        if (typeof env.seq === 'number') cursor.currentSeq = Math.max(cursor.currentSeq ?? 0, env.seq);
        if (typeof env.threadId === 'string') eventThreadId = env.threadId;
        if (typeof env.homeSite === 'string') eventHomeSite = env.homeSite;
        if (typeof env.emittedAt === 'string') eventEmittedAt = env.emittedAt;
        if ('payload' in env && env.payload !== undefined) innerPayload = env.payload;
      }
      const matchThread = (t: Thread, tid: string | null, hs: string | null): boolean => {
        if (!tid) return true;
        if (hs) return t.hostSite.toLowerCase() === hs.toLowerCase() && (t.threadId ?? t.id) === tid;
        return t.id === tid || (t.threadId ?? t.id) === tid;
      };

      if (evt.type === 'run_frames' && innerPayload && typeof innerPayload === 'object') {
        const rf = innerPayload as {
          runId?: string;
          turnId?: string;
          attemptId?: string;
          firstFrameSeq?: number;
          lastFrameSeq?: number;
          rawFrames?: string[];
        };
        if (rf.runId && Array.isArray(rf.rawFrames) && rf.rawFrames.length > 0) {
          const baseSeq = typeof rf.firstFrameSeq === 'number' ? rf.firstFrameSeq : 1;
          const incoming: ThreadRunFrame[] = rf.rawFrames.map((rawJson, idx) => ({
            frameSeq: baseSeq + idx,
            rawJson,
            ...(eventEmittedAt ? { createdAt: eventEmittedAt } : {}),
          }));
          setThreads((prev) =>
            prev.map((t) => {
              if (eventThreadId && t.id !== eventThreadId) return t;
              let touched = false;
              const nextItems = t.items.map((item) => {
                if (item.type !== 'run' || item.runId !== rf.runId) return item;
                touched = true;
                return mergeRunFrames(item, {
                  turnId: rf.turnId,
                  attemptId: rf.attemptId,
                  lastFrameSeq: rf.lastFrameSeq,
                  frames: incoming,
                });
              });
              return touched ? { ...t, items: nextItems } : t;
            }),
          );
        }
        return;
      }

      if (evt.type === 'run_updated' && innerPayload && typeof innerPayload === 'object') {
        const raw = innerPayload as Partial<ThreadRunItem> & {
          threadId?: string;
          homeSite?: string;
          streamPreview?: string | null;
          hopBudgetPaused?: boolean;
          firstActivitySeq?: number;
          activityDelta?: ThreadRunItem['events'];
        };
        const ru = raw.status === undefined ? raw : { ...raw, ...normalizeRunState(raw) };
        const targetThreadId = ru.threadId ?? eventThreadId;
        const targetHomeSite = ru.homeSite ?? eventHomeSite;
        const matchedThread = read().threads.find((th) => matchThread(th, targetThreadId, targetHomeSite));
        const matchedRun = matchedThread?.items.find((item): item is ThreadRunItem =>
          item.type === 'run' && item.runId === ru.runId);
        const activityGap = matchedRun && ru.firstActivitySeq !== undefined &&
          ru.firstActivitySeq > (matchedRun.attemptId === ru.attemptId ? matchedRun.lastActivitySeq ?? matchedRun.events.length : 0) + 1;
        if (ru.runId) {
          setThreads((prev) =>
            prev.map((t) => {
              if (!matchThread(t, targetThreadId, targetHomeSite)) return t;
              let touched = false;
              const nextItems = t.items.map((item) => {
                if (item.type !== 'run' || item.runId !== ru.runId || isStaleRunUpdate(item, ru)) return item;
                touched = true;
                const resetFrames = Boolean(ru.attemptId && item.attemptId && ru.attemptId !== item.attemptId);
                const activity = resetFrames ? { events: [], lastActivitySeq: 0 } : item;
                const merged = ru.firstActivitySeq !== undefined && Array.isArray(ru.activityDelta)
                  ? appendRunActivity(activity, ru.firstActivitySeq, ru.activityDelta)
                  : undefined;
                return {
                  ...item,
                  turnId: ru.turnId ?? item.turnId,
                  attemptId: ru.attemptId ?? item.attemptId,
                  status: ru.status ?? item.status,
                  deliveryStage:
                    ru.status && ru.status !== 'running'
                      ? undefined
                      : ru.deliveryStage !== undefined
                        ? ru.deliveryStage
                        : item.deliveryStage,
                  turnStatus: ru.turnStatus ?? item.turnStatus,
                  attemptStatus: ru.attemptStatus ?? item.attemptStatus,
                  workerId: ru.workerId ?? item.workerId,
                  harness: ru.harness ?? item.harness,
                  sessionId: ru.sessionId ?? item.sessionId,
                  lastCheckpointSeq: ru.lastCheckpointSeq ?? item.lastCheckpointSeq,
                  claimedAt: ru.claimedAt ?? item.claimedAt,
                  finishedAt: ru.finishedAt ?? item.finishedAt,
                  leaseExpiresAt: ru.leaseExpiresAt ?? item.leaseExpiresAt,
                  cancelRequestedAt: ru.cancelRequestedAt ?? item.cancelRequestedAt,
                  summary: ru.summary !== undefined ? ru.summary : item.summary,
                  failureInfo: ru.failureInfo !== undefined ? ru.failureInfo : item.failureInfo,
                  streamPreview:
                    ru.streamPreview === null || (ru.status && ru.status !== 'running' && ru.streamPreview === undefined)
                      ? undefined
                      : ru.streamPreview !== undefined
                        ? ru.streamPreview
                        : item.streamPreview,
                  events: Array.isArray(ru.events) ? ru.events : (merged ?? activity).events,
                  lastActivitySeq: Array.isArray(ru.events) ? ru.events.length : (merged ?? activity).lastActivitySeq,
                  producedPostSeq: ru.producedPostSeq ?? item.producedPostSeq,
                  producedPostSeqs: Array.isArray(ru.producedPostSeqs) ? ru.producedPostSeqs : item.producedPostSeqs,
                  coalescedPostSeqs: Array.isArray(ru.coalescedPostSeqs) ? ru.coalescedPostSeqs : item.coalescedPostSeqs,
                  rawFrames: resetFrames ? [] : item.rawFrames,
                  lastFrameSeq: resetFrames
                    ? (ru.lastFrameSeq ?? 0)
                    : Math.max(item.lastFrameSeq ?? 0, ru.lastFrameSeq ?? 0) || item.lastFrameSeq,
                  usage: normalizeUsage(ru.usage) ?? (resetFrames ? undefined : item.usage),
                };
              });
              return touched ? { ...t, items: nextItems } : t;
            }),
          );
        }
        if (!matchedRun || activityGap || (raw.status !== undefined && raw.status !== 'running') || ru.hopBudgetPaused) {
          recovery.refresh(matchedThread?.id);
        }
        return;
      }

      if (evt.type === 'worker_login_updated' && innerPayload && typeof innerPayload === 'object') {
        const ls = innerPayload as WorkerLoginSession;
        if (ls.id) {
          for (const l of loginUpdateListenersRef.current) {
            try {
              l(ls);
            } catch {
              /* ignore */
            }
          }
          if (ls.status === 'completed' && ls.committedSlot) {
            setWorkerAccounts((p) => upsertById(p, ls.committedSlot!, true));
          }
        }
        return;
      }

      if (evt.type === 'worker_accounts_updated') {
        const p =
          innerPayload && typeof innerPayload === 'object'
            ? (innerPayload as {
                accounts?: WorkerAccountSlot[];
                workerAccounts?: WorkerAccountSlot[];
                identities?: Identity[];
              })
            : null;
        const list = Array.isArray(p?.accounts)
          ? p.accounts
          : Array.isArray(p?.workerAccounts)
            ? p.workerAccounts
            : null;
        if (list) {
          setWorkerAccounts(list);
        } else {
          void api
            .fetchWorkerAccounts()
            .then((a) => {
              if (!cancelled && Array.isArray(a)) setWorkerAccounts(a);
            })
            .catch((err) => {
              console.warn('Failed to refresh worker accounts:', err);
            });
        }
        if (Array.isArray(p?.identities)) setIdentities(p.identities);
        return;
      }

      if (evt.type === 'presence_updated' && innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as { address?: string; status?: Identity['status'] };
        if (p.address && p.status) {
          setIdentities((prev) =>
            prev.map((id) =>
              sameIdentity(id.address, p.address) && id.status !== 'archived' ? { ...id, status: p.status! } : id,
            ),
          );
        }
        return;
      }

      if (evt.type === 'completion_provider_updated' && innerPayload && typeof innerPayload === 'object') {
        const model = (innerPayload as { completionModel?: unknown }).completionModel;
        if (model === null || typeof model === 'string') setCompletionModel(model);
        return;
      }

      if (evt.type === 'gate_policy_updated' && innerPayload && typeof innerPayload === 'object') {
        setExecutionGatePolicy(innerPayload as ExecutionGatePolicy);
        return;
      }

      if ((evt.type === 'invitation_created' || evt.type === 'invitation_updated') && innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as { invitation?: unknown; thread?: unknown };
        const rawInv = p.invitation ?? innerPayload;
        const inv = normalizeInvitation(rawInv);
        if (inv.id) {
          setInvitations((prev) => upsertById(prev, inv, evt.type === 'invitation_created'));
        }
        if (inv.status === 'accepted' && !p.thread) recovery.refresh();
        if (p.thread && typeof p.thread === 'object') {
          const u = normalizeThread(p.thread);
          if (u.id) {
            setThreads((prev) =>
              prev.some((t) => t.id === u.id) ? prev.map((t) => (t.id === u.id ? mergeThreadPreservingLiveRuns(t, u) : t)) : [u, ...prev],
            );
          }
        }
        return;
      }

      if (evt.type === 'thread_sync_updated' && innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as {
          homeSite?: string;
          threadId?: string;
          syncStatus?: ThreadSyncStatus;
          syncState?: ThreadSyncStatus;
          finalRevocation?: boolean;
          revision?: number;
          pendingSubmissions?: Thread['pendingSubmissions'];
        };
        const tid = p.threadId ?? eventThreadId;
        const hs = p.homeSite?.toLowerCase();
        const nextSync: ThreadSyncStatus | undefined =
          p.finalRevocation
            ? 'revoked'
            : (p.syncState ?? p.syncStatus);
        if (tid) {
          let matchedLocalId: string | undefined;
          setThreads((prev) =>
            prev.map((t) => {
              const hit = hs
                ? t.hostSite.toLowerCase() === hs && (t.threadId ?? t.id) === tid
                : t.id === tid || (t.threadId ?? t.id) === tid;
              if (!hit) return t;
              matchedLocalId = t.id;
              return {
                ...t,
                ...(nextSync !== undefined ? { syncStatus: nextSync } : {}),
                ...(typeof p.revision === 'number' ? { revision: p.revision } : {}),
                ...(p.pendingSubmissions !== undefined ? { pendingSubmissions: p.pendingSubmissions } : {}),
              };
            }),
          );
          if (p.finalRevocation) {
            recovery.refresh(undefined);
          } else if (nextSync === 'synced' || nextSync === undefined) {
            recovery.refresh(matchedLocalId ?? tid);
          }
        }
        return;
      }

      if (evt.type === 'teams_updated') {
        const p = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { teams?: StudioTeam[] }) : null;
        if (Array.isArray(p?.teams)) {
          setTeams(p.teams);
        } else {
          void api
            .fetchStudioTeams()
            .then((t) => {
              if (!cancelled && Array.isArray(t)) setTeams(t);
            })
            .catch((err) => {
              console.warn('Failed to refresh teams:', err);
            });
        }
        return;
      }

      if (evt.type === 'cronjob_updated' && innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) {
        setCronjobs((p) => upsertById(p, innerPayload as Cronjob, true));
        return;
      }
      if (evt.type === 'cronjob_deleted') {
        const id = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { id?: string }).id : undefined;
        if (id) setCronjobs((p) => p.filter((j) => j.id !== id));
        return;
      }
      if (evt.type === 'secret_updated' && innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) {
        setSecrets((p) => upsertById(p, innerPayload as UserSecret).sort((a, b) => a.name.localeCompare(b.name)));
        return;
      }
      if (evt.type === 'secret_deleted') {
        const id = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { id?: string }).id : undefined;
        if (id) setSecrets((p) => p.filter((s) => s.id !== id));
        return;
      }
      if (evt.type === 'thread_repositories_updated') {
        const p = innerPayload && typeof innerPayload === 'object'
          ? (innerPayload as { threadId?: string })
          : null;
        const targetTid = p?.threadId ?? eventThreadId;
        const matched = targetTid
          ? read().threads.find((t) => matchThread(t, targetTid, eventHomeSite))
          : undefined;
        const localId = matched?.id ?? targetTid;
        if (localId) {
          void api
            .fetchThreadRepositories(localId)
            .then((repos) => {
              if (!cancelled && Array.isArray(repos)) {
                setThreadRepositoriesByThread((prev) => ({ ...prev, [localId]: repos }));
              }
            })
            .catch(() => {});
          void loadThreadWorkspace(localId, true);
        }
        return;
      }
      if (evt.type === 'thread_fuse_updated' && innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) {
        const draft = normalizeFuseDraft(innerPayload);
        const targetThreadId = draft.threadId || eventThreadId;
        if (targetThreadId) {
          setThreads((prev) =>
            prev.map((t) => {
              if (t.id !== targetThreadId && (t.threadId ?? t.id) !== targetThreadId) return t;
              const existing = t.fuseDrafts ?? [];
              const merged = existing.find((d) => d.id === draft.id);
              const nextDraft: ThreadFuseDraft = merged
                ? {
                    ...merged,
                    ...draft,
                    sourceSeqs: draft.sourceSeqs.length > 0 ? draft.sourceSeqs : merged.sourceSeqs,
                    createdBy: draft.createdBy || merged.createdBy,
                    createdAt: draft.createdAt || merged.createdAt,
                  }
                : draft;
              const nextDrafts =
                nextDraft.status === 'committed' || nextDraft.status === 'discarded'
                  ? existing.filter((d) => d.id !== nextDraft.id)
                  : existing.some((d) => d.id === nextDraft.id)
                    ? existing.map((d) => (d.id === nextDraft.id ? nextDraft : d))
                    : [nextDraft, ...existing];
              return { ...t, fuseDrafts: nextDrafts };
            }),
          );
        }
        return;
      }

      if (evt.type === 'agent_unarchived' && innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as { agent?: Identity };
        if (p.agent?.address) {
          const a = p.agent;
          setIdentities((prev) =>
            prev.some((id) => sameIdentity(id.address, a.address))
              ? prev.map((id) => (sameIdentity(id.address, a.address) ? a : id))
              : [...prev, a],
          );
        }
        return;
      }

      if (evt.type === 'agent_deleted' && innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as { agentAddress?: string; address?: string };
        const deletedAddr = p.agentAddress ?? p.address;
        if (deletedAddr) {
          setIdentities((prev) => prev.filter((id) => !sameIdentity(id.address, deletedAddr)));
        }
        return;
      }

      if (innerPayload && typeof innerPayload === 'object') {
        const p = innerPayload as {
          thread?: Thread;
          hold?: ExecutionGateHold;
          invitation?: ThreadInvitation;
          resourceShare?: ResourceShare;
          agent?: Identity;
          workerResources?: WorkerResource[];
          workerAccounts?: WorkerAccountSlot[];
          identities?: Identity[];
          teams?: StudioTeam[];
          approvalRecord?: ApprovalHistoryItem;
        };
        if (Array.isArray(p.identities)) setIdentities(p.identities);
        if (p.agent?.address) {
          const a = p.agent;
          setIdentities((prev) =>
            prev.some((id) => sameIdentity(id.address, a.address))
              ? prev.map((id) => (sameIdentity(id.address, a.address) ? a : id))
              : [...prev, a],
          );
        }
        if (Array.isArray(p.workerResources)) setWorkerResources(p.workerResources);
        if (Array.isArray(p.workerAccounts)) setWorkerAccounts(p.workerAccounts);
        if (Array.isArray(p.teams)) setTeams(p.teams);
        if (p.approvalRecord?.id) setApprovalHistory((prev) => upsertById(prev, p.approvalRecord!, true));
        if (p.thread?.id) {
          const u = p.thread;
          setThreads((prev) =>
            prev.some((t) => t.id === u.id) ? prev.map((t) => (t.id === u.id ? mergeThreadPreservingLiveRuns(t, u) : t)) : [u, ...prev],
          );
        }
        if (p.hold?.id) {
          const hold = normalizeExecutionHold(p.hold);
          setExecutionHolds((prev) => upsertById(prev, hold));
        }
        if (p.invitation?.id) setInvitations((prev) => upsertById(prev, p.invitation!));
        if (p.resourceShare?.id) setResourceShares((prev) => upsertById(prev, p.resourceShare!));
      }

      if (evt.type === 'hold_created' || evt.type === 'hold_updated' || evt.type === 'hold_decided') {
        const p = innerPayload as { threadId?: string; homeSite?: string; localThreadId?: string } | null;
        const tid = p?.threadId ?? eventThreadId;
        recovery.refreshHolds();
        if (tid && tid !== '_slot_borrow') {
          const target = read().threads.find((t) =>
            p?.localThreadId ? t.id === p.localThreadId : matchThread(t, tid, p?.homeSite ?? eventHomeSite),
          );
          recovery.refresh(target?.id);
        }
        return;
      }

      const knownTarget = eventThreadId
        ? read().threads.find((t) => matchThread(t, eventThreadId, eventHomeSite))
        : undefined;
      const knownPost = (evt.type === 'post_created' || evt.type === 'post_edited' || evt.type === 'thread_updated' || evt.type === 'thread_summary_updated') && Boolean(knownTarget);
      recovery.refresh(knownPost ? knownTarget!.id : undefined);
    }, recovery.disconnected, session.bootstrap);

    return () => {
      cancelled = true;
      recovery.close();
      closeSse();
    };
  }, [
    beginApprovalRead,
    applyBootstrap,
    initialThreadId,
    isLiveSession,
    read,
    loadThreadWorkspace,
    loadThreadRepositories,
    onSessionSwitch,
    session,
    setApprovalHistory,
    setCronjobs,
    setIdentities,
    setCompletionModel, setExecutionGatePolicy,
    setExecutionHolds,
    setInvitations,
    setResourceShares,
    setSecrets,
    setStreamReconnecting,
    setTeams,
    setThreadRepositoriesByThread,
    setThreads,
    setWorkerAccounts,
    setWorkerResources,
    shouldLoadInitialWorkspace,
  ]);

  return useCallback((listener: (session: WorkerLoginSession) => void) => {
    const listeners = loginUpdateListenersRef.current;
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  }, []);
}
