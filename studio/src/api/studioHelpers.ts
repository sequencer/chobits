import { parseIdentityAddress, sameIdentity } from '../lib/identity';
import { refreshHistory } from '../lib/threadHistory';
import type {
  Attachment, CenterViewMode, ExecutionGateHold, ExecutionGatePolicy, Identity, NewThreadDraft,
  MintedSecretLease, Project, ProjectColorKey, ProjectIconKey, ResourceSharePolicy, SpawnAgentInput,
  Thread, ThreadEventItem, ThreadInvitation, ThreadRunItem, ThreadTimelineItem,
} from '../types/models';
import { threadCanonicalId, UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, normalizeTriggerPolicy } from '../types/models';
import {
  isAigisUnavailableError,
  isBabylonUnavailableError,
  isStageExpiredError,
  type RelatedHoldWarningDetails,
} from './httpClient';
import { isStaleRunUpdate } from './runStream';
import { canonicalizeMentionsForWire } from '../lib/identityPrettifier';
import { appendGrantReferences } from '../lib/secretLeaseTokens';
import { threadActivity, updateThreadActivity } from '../lib/threadActivity';
import { isMobileViewport } from '../lib/panelSizing';
import { resolveThreadFromRef, type parseStudioLocation } from '../lib/studioRouter';
import { canViewProjectHelper, getThreadAccessHelper } from './studioPermissions';
import type { Locale } from '../i18n/common';
import { tStore } from '../i18n/storeMessages';

export const EMPTY_EXECUTION_GATE_POLICY: ExecutionGatePolicy = {};
export const EMPTY_HOLDS: ExecutionGateHold[] = [];
export const EMPTY_INVITATIONS: ThreadInvitation[] = [];
export const DELIVERY_STAGE_RANK: Record<NonNullable<ThreadRunItem['deliveryStage']>, number> = {
  queued: 1,
  claimed: 2,
  running: 3,
  reconciling: 4,
};
export const EXPIRY_DAYS: Partial<Record<ResourceSharePolicy, number>> = {
  '1d': 1,
  '1w': 7,
  '1m': 30,
  '3m': 90,
  '1y': 365,
};

export const nowTime = () => new Date().toISOString();
export const errMessage = (err: unknown, fallback?: string) => (err instanceof Error ? err.message : fallback ?? String(err));

export function formatServiceErrorMessage(err: unknown, locale: Locale, fallback?: string): string {
  if (isAigisUnavailableError(err)) {
    const msg = err instanceof Error ? err.message.toLowerCase() : '';
    return tStore(locale, msg.includes('disabled') ? 'workspaceDisabledError' : 'workspaceUnavailableError');
  }
  if (isBabylonUnavailableError(err)) {
    return tStore(locale, 'shareUnavailableError');
  }
  if (isStageExpiredError(err)) {
    return tStore(locale, 'stageExpiredError');
  }
  return errMessage(err, fallback);
}
export const defaultRightPanelOpen = () => !(typeof window !== 'undefined' && isMobileViewport(window.innerWidth));

export function upsertById<T extends { id: string }>(list: readonly T[], item: T, prepend = false): T[] {
  const idx = list.findIndex((x) => x.id === item.id);
  if (idx === -1) return prepend ? [item, ...list] : [...list, item];
  const next = list.slice();
  next[idx] = item;
  return next;
}

export function isRelatedHoldWarningDetails(details: unknown): details is RelatedHoldWarningDetails {
  if (!details || typeof details !== 'object') return false;
  const d = details as Partial<RelatedHoldWarningDetails>;
  return d.code === 'related_pending_holds' && d.requires_confirmation === true &&
    Array.isArray(d.related_holds) && d.related_holds.length > 0 &&
    d.related_holds.every((h) => h && typeof h.hold_id === 'string' && typeof h.wake_id === 'string' &&
      typeof h.authorized_input_hash === 'string' && typeof h.permission_ceiling === 'string' &&
      typeof h.requester === 'string' && typeof h.payload_preview === 'string');
}

export interface ThreadSnapshotAccess {
  viewer: string;
  getThreadAccess: (thread: Thread) => { canRead: boolean };
}

export function sameThreadCache(previous: Thread, incoming: Thread): boolean {
  return previous.id === incoming.id && previous.syncStatus !== 'revoked' && incoming.syncStatus !== 'revoked' &&
    previous.hostSite.toLowerCase() === incoming.hostSite.toLowerCase() &&
    threadCanonicalId(previous) === threadCanonicalId(incoming);
}

// Check the incoming permissions before restoring any viewer-specific metadata.
export function mergeThreadSnapshot(
  previous: Thread | undefined, incoming: Thread, sessionViewer: string | undefined, access: ThreadSnapshotAccess,
): Thread {
  // Only the store owns this version. Even a rejected cache reuse replaces
  // the snapshot and invalidates reads started against its predecessor.
  incoming = { ...incoming, snapshotVersion: Symbol(incoming.id) };
  if (!previous || !sameIdentity(sessionViewer, access.viewer) || !sameThreadCache(previous, incoming) ||
      !access.getThreadAccess(incoming).canRead) return incoming;
  return incoming.detailLoaded === false
    ? mergeThreadSummary(previous, incoming)
    : mergeThreadDetail(previous, incoming);
}

// A summary invalidates freshness without replacing the reader's page. Runs
// are partial updates, so an omitted run is still part of the cached timeline.
function mergeThreadSummary(previous: Thread, summary: Thread): Thread {
  const runs = new Map<string, ThreadRunItem>();
  for (const item of summary.items) if (item.type === 'run') runs.set(item.runId, item);
  let items = previous.items;
  if (runs.size) {
    items = previous.items.map((item) => {
      if (item.type !== 'run') return item;
      const update = runs.get(item.runId);
      if (!update) return item;
      runs.delete(item.runId);
      return mergeLiveRun(item, update);
    });
    items.push(...runs.values());
  }
  return { ...mergeThreadMetadata(previous, summary), items, postHistory: previous.postHistory };
}

export function mergeThreadDetail(prevThread: Thread | undefined, nextThread: Thread): Thread {
  if (!prevThread || !sameThreadCache(prevThread, nextThread)) return nextThread;
  const prevRunsById = new Map<string, ThreadRunItem>();
  for (const item of prevThread.items) if (item.type === 'run') prevRunsById.set(item.runId, item);

  let changed = false;
  const mergedItems = nextThread.items.map((item) => {
    if (item.type !== 'run') return item;
    const prevRun = prevRunsById.get(item.runId);
    if (!prevRun) return item;
    const merged = mergeLiveRun(prevRun, item);
    if (merged !== item) changed = true;
    return merged;
  });
  const metadata = mergeThreadMetadata(prevThread, nextThread);
  const items = changed ? mergedItems : nextThread.items;
  const history = refreshHistory(prevThread, items);
  return history.items === nextThread.items && !history.postHistory ? metadata : { ...metadata, ...history };
}

function mergeLiveRun(prevRun: ThreadRunItem, item: ThreadRunItem): ThreadRunItem {
  if (isStaleRunUpdate(prevRun, item)) return prevRun;
  if (item.attemptId && prevRun.attemptId && item.attemptId !== prevRun.attemptId) return item;
  const mergedRawFrames = item.rawFrames?.length ? item.rawFrames : prevRun.rawFrames;
  const mergedLastFrameSeq = Math.max(item.lastFrameSeq ?? 0, prevRun.lastFrameSeq ?? 0);
  const preserveLiveEvents = item.status === 'running' && prevRun.status === 'running' && item.events.length === 0 && prevRun.events.length > 0;
  const mergedEvents = preserveLiveEvents ? prevRun.events : item.events;
  const mergedStreamPreview = item.streamPreview !== undefined ? item.streamPreview : preserveLiveEvents ? prevRun.streamPreview : undefined;
  const mergedUsage = item.usage ?? prevRun.usage;
  let mergedStage = item.deliveryStage;
  let preservedStaleMetadata = false;
  if (item.status === 'running' && prevRun.status === 'running') {
    const nextRank = item.deliveryStage ? DELIVERY_STAGE_RANK[item.deliveryStage] : 0;
    const prevRank = prevRun.deliveryStage ? DELIVERY_STAGE_RANK[prevRun.deliveryStage] : 0;
    if (prevRun.deliveryStage && prevRank > nextRank && !(prevRun.deliveryStage === 'reconciling' && item.deliveryStage === 'running')) {
      mergedStage = prevRun.deliveryStage;
      preservedStaleMetadata = true;
    }
    if (mergedRawFrames?.length && (mergedStage === 'queued' || mergedStage === 'claimed' || !mergedStage)) {
      mergedStage = 'running';
    }
  }
  if (
    mergedRawFrames === item.rawFrames && mergedLastFrameSeq === (item.lastFrameSeq ?? 0) &&
    mergedEvents === item.events && mergedStreamPreview === item.streamPreview &&
    mergedUsage === item.usage &&
    mergedStage === item.deliveryStage && !preservedStaleMetadata
  ) return item;
  const mergedCheckpoint = Math.max(item.lastCheckpointSeq ?? 0, prevRun.lastCheckpointSeq ?? 0);
  return {
    ...item, deliveryStage: mergedStage, attemptId: item.attemptId ?? prevRun.attemptId,
    turnStatus: preservedStaleMetadata && prevRun.turnStatus ? prevRun.turnStatus : item.turnStatus,
    attemptStatus: preservedStaleMetadata && prevRun.attemptStatus ? prevRun.attemptStatus : item.attemptStatus,
    workerId: item.workerId ?? prevRun.workerId, harness: item.harness ?? prevRun.harness, sessionId: item.sessionId ?? prevRun.sessionId,
    lastCheckpointSeq: mergedCheckpoint > 0 ? mergedCheckpoint : item.lastCheckpointSeq, claimedAt: item.claimedAt ?? prevRun.claimedAt,
    leaseExpiresAt: preservedStaleMetadata && prevRun.leaseExpiresAt ? prevRun.leaseExpiresAt : item.leaseExpiresAt,
    streamPreview: mergedStreamPreview, events: mergedEvents, rawFrames: mergedRawFrames,
    lastFrameSeq: mergedLastFrameSeq > 0 ? mergedLastFrameSeq : item.lastFrameSeq,
    usage: mergedUsage,
  };
}

function mergeThreadMetadata(prevThread: Thread, nextThread: Thread): Thread {
  // Preserve canonical identity, viewerRole, summary unread counters, and fuseDrafts if omitted (R08, R09, R16).
  const threadId = nextThread.threadId ?? prevThread.threadId;
  const viewerRole = nextThread.viewerRole ?? prevThread.viewerRole;
  const unreadCount = nextThread.unreadCount ?? prevThread.unreadCount;
  const readUpToSeq = nextThread.readUpToSeq ?? prevThread.readUpToSeq;
  const firstUnreadSeq =
    nextThread.firstUnreadSeq !== undefined
      ? nextThread.firstUnreadSeq
      : nextThread.unreadCount === 0
        ? null
        : prevThread.firstUnreadSeq;
  const unhandledMentionSeqs = nextThread.unhandledMentionSeqs ?? prevThread.unhandledMentionSeqs;
  const fuseDrafts = nextThread.fuseDrafts ?? prevThread.fuseDrafts;
  const metaChanged =
    threadId !== nextThread.threadId ||
    viewerRole !== nextThread.viewerRole ||
    unreadCount !== nextThread.unreadCount ||
    readUpToSeq !== nextThread.readUpToSeq ||
    firstUnreadSeq !== nextThread.firstUnreadSeq ||
    unhandledMentionSeqs !== nextThread.unhandledMentionSeqs ||
    fuseDrafts !== nextThread.fuseDrafts;

  if (!metaChanged) return nextThread;
  return {
    ...nextThread,
    ...(threadId !== undefined ? { threadId } : {}),
    ...(viewerRole !== undefined ? { viewerRole } : {}),
    ...(unreadCount !== undefined ? { unreadCount } : {}),
    ...(readUpToSeq !== undefined ? { readUpToSeq } : {}),
    ...(firstUnreadSeq !== undefined ? { firstUnreadSeq } : {}),
    ...(unhandledMentionSeqs !== undefined ? { unhandledMentionSeqs } : {}),
    ...(fuseDrafts !== undefined ? { fuseDrafts } : {}),
  };
}

export function computeExpiryIso(policy: ResourceSharePolicy): string | undefined {
  const days = EXPIRY_DAYS[policy] ?? 0;
  return days > 0 ? new Date(Date.now() + days * 86_400_000).toISOString() : undefined;
}

export function shortHex(len = 6): string {
  const chars = '0123456789abcdef';
  let out = '';
  for (let i = 0; i < len; i++) out += chars[Math.floor(Math.random() * 16)] ?? '0';
  return out;
}

export function deriveThreadTitle(prompt: string, locale: Locale = 'zh-CN'): string {
  const firstLine = prompt.split(/\r?\n/).map((l) => l.trim()).find((l) => l.length > 0) ?? '';
  if (!firstLine) return tStore(locale, 'defaultThreadTitle');
  const stripped = firstLine.replace(/^(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?)?[\s,:;-]*)+/, '').trim() || firstLine;
  const capped = stripped.slice(0, 68).trim();
  return capped ? capped.charAt(0).toUpperCase() + capped.slice(1) : tStore(locale, 'defaultThreadTitle');
}

export function getMaxSeq(items: ThreadTimelineItem[]): number {
  return threadActivity(items).maxPostSeq;
}

export const makeEventItem = (actor: string, action: string, detail?: string): ThreadEventItem => ({
  type: 'event',
  id: `ev-${shortHex(6)}`,
  createdAt: nowTime(),
  actor,
  action,
  detail,
});

export function markPostsReadForViewer(items: ThreadTimelineItem[], viewerAddr: string): ThreadTimelineItem[] {
  return updateThreadActivity(items, viewerAddr, { read: true });
}

export function isThreadUserPinnedHelper(
  userPinnedByViewer: Record<string, readonly string[]>,
  viewerAddr: string,
  threadId: string,
): boolean {
  return Boolean(userPinnedByViewer[viewerAddr]?.includes(threadId));
}

export function toggleUserPinnedListHelper(currentIds: readonly string[], threadId: string): string[] {
  return currentIds.includes(threadId) ? currentIds.filter((id) => id !== threadId) : [threadId, ...currentIds];
}

export function toggleProjectFolderCollapsedHelper(current: Record<string, boolean>, projectId: string): Record<string, boolean> {
  return { ...current, [projectId]: !current[projectId] };
}

export function updateProjectStyleHelper(
  projects: readonly Project[],
  projectId: string,
  patch: { icon?: ProjectIconKey; color?: ProjectColorKey | null },
): Project[] {
  return projects.map((p) => (p.id !== projectId ? p : {
    ...p,
    icon: patch.icon !== undefined ? patch.icon : p.icon,
    color: patch.color === undefined ? p.color : patch.color === null ? undefined : patch.color,
  }));
}

export function deleteProjectFromStateHelper(
  projects: readonly Project[],
  threads: readonly Thread[],
  drafts: readonly NewThreadDraft[],
  projectId: string,
): { projects: Project[]; threads: Thread[]; drafts: NewThreadDraft[] } {
  return {
    projects: projects.filter((p) => p.id !== projectId),
    threads: threads.map((t) => (t.projectId === projectId ? { ...t, projectId: null, plan: undefined, pinned: false, pinnedAt: undefined, pinnedBy: undefined } : t)),
    drafts: drafts.map((d) => (d.projectId === projectId ? { ...d, projectId: null } : d)),
  };
}

export function upsertThreadDraftHelper(_current: readonly NewThreadDraft[], draft: NewThreadDraft): NewThreadDraft[] {
  return [draft];
}

export function deleteThreadDraftHelper(current: readonly NewThreadDraft[], id?: string, version?: number): NewThreadDraft[] {
  return current.filter((d) => d.id !== id || d.version !== version);
}

export function getThreadWorkspaceSlugHelper(thread: Thread): string {
  return thread.id.replace(/@/g, '_at_').replace(/[^A-Za-z0-9._-]/g, '_');
}

export function buildCreateThreadWirePayloadHelper(
  input: {
    title: string;
    prompt: string;
    projectId: string | null;
    summaryAgent: string | null;
    spawnAgent?: SpawnAgentInput;
    attachments?: Attachment[];
  },
  identities: readonly Identity[],
  grants: readonly MintedSecretLease[] = [],
) {
  const prompt = appendGrantReferences(canonicalizeMentionsForWire(input.prompt, identities), grants);
  const secretLeaseIds = grants.map((grant) => grant.leaseId);
  return {
    ...input,
    prompt,
    ...(secretLeaseIds.length > 0 ? { secretLeaseIds } : {}),
  };
}

export function buildCreatePostWirePayloadHelper(
  input: { body: string; inReplyTo: number | null; attachments: Attachment[]; skippedTargets: string[]; silent?: boolean },
  identities: readonly Identity[],
  grants: readonly MintedSecretLease[] = [],
) {
  const body = appendGrantReferences(canonicalizeMentionsForWire(input.body, identities), grants);
  const secretLeaseIds = grants.map((grant) => grant.leaseId);
  return {
    ...input,
    body,
    ...(secretLeaseIds.length > 0 ? { secretLeaseIds } : {}),
  };
}

export function resolveSelectedRunHelper(thread: Thread, selectedRunId?: string | null): ThreadRunItem | null {
  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  if (runs.length === 0) return null;
  if (selectedRunId) {
    const matched = runs.find((run) => run.runId === selectedRunId || run.id === selectedRunId);
    if (matched) return matched;
  }
  for (let i = runs.length - 1; i >= 0; i -= 1) if (runs[i]?.status === 'running') return runs[i]!;
  return runs[runs.length - 1] ?? null;
}

export function validateAgentName(
  rawName: string,
  site: string,
  identities: readonly Identity[],
  locale: Locale,
  excludeAddress?: string,
): string | null {
  if (!rawName) return null;
  if (!/^[A-Za-z0-9._-]+$/.test(rawName)) return tStore(locale, 'agentNameInvalidChars');
  const lower = rawName.toLowerCase();
  const duplicate = identities.some(
    (id) => id.address !== excludeAddress && id.site === site && parseIdentityAddress(id.address).name.toLowerCase() === lower,
  );
  return duplicate ? tStore(locale, 'agentNameDuplicate', { site, name: rawName }) : null;
}

export function normalizeThreadParticipants(threads: readonly Thread[]): Thread[] {
  return threads.map((t) => ({
    ...t,
    participants: (t.participants ?? []).map((p) => ({
      ...p,
      triggerPolicy: normalizeTriggerPolicy(p.triggerPolicy),
    })),
  }));
}

export function reconcileInitialRouteState(
  initialRoute: ReturnType<typeof parseStudioLocation>,
  authThreads: readonly Thread[],
  authProjects: readonly Project[],
  authViewer: string,
  authAdmin: boolean,
  isLiveSession: boolean,
): {
  centerView: CenterViewMode;
  projectId: string | null;
  threadId: string;
  initialEditorFileForThread: { threadId: string; file: string } | null;
  shouldLoadInitialWorkspace: boolean;
} {
  let nextCenterView = initialRoute.centerView;
  let nextProjectId = initialRoute.projectId;
  let nextThreadId =
    resolveThreadFromRef(authThreads, initialRoute.threadRef)?.id ??
    authThreads.find((t) =>
      getThreadAccessHelper(
        t,
        t.projectId ? (authProjects.find((pr) => pr.id === t.projectId) ?? null) : null,
        authViewer,
        authAdmin,
      ).canRead,
    )?.id ??
    authThreads[0]?.id ??
    '';
  let initialEditorFileForThread: { threadId: string; file: string } | null = null;
  let shouldLoadInitialWorkspace = false;

  if (initialRoute.centerView === 'thread') {
    const matched = resolveThreadFromRef(authThreads, initialRoute.threadRef);
    const proj = matched?.projectId ? (authProjects.find((pr) => pr.id === matched.projectId) ?? null) : null;
    if (matched && getThreadAccessHelper(matched, proj, authViewer, authAdmin).canRead) {
      nextThreadId = matched.id;
      if (initialRoute.editorFile) {
        initialEditorFileForThread = { threadId: matched.id, file: initialRoute.editorFile };
      }
      if (isLiveSession && (initialRoute.rightPanelMode === 'editor' || initialRoute.rightPanelMode === 'git') && (initialRoute.rightPanelOpen ?? true)) {
        shouldLoadInitialWorkspace = true;
      }
    } else {
      nextCenterView = 'dashboard';
    }
  } else if (initialRoute.centerView === 'project' || initialRoute.centerView === 'project-wiki') {
    if (isUncategorizedProjectId(initialRoute.projectId)) {
      nextProjectId = UNCATEGORIZED_PROJECT_ID;
      nextCenterView = 'project';
    } else {
      const proj = initialRoute.projectId ? authProjects.find((p) => p.id === initialRoute.projectId) : undefined;
      if (!proj || !canViewProjectHelper(proj, authViewer, authAdmin)) {
        nextCenterView = 'dashboard';
        nextProjectId = null;
      }
    }
  }

  return {
    centerView: nextCenterView,
    projectId: nextProjectId,
    threadId: nextThreadId,
    initialEditorFileForThread,
    shouldLoadInitialWorkspace,
  };
}
