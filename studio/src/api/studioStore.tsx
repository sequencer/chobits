import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type {
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  CenterViewMode,
  ComposerQuoteItem,
  CreateUserSecretInput,
  Cronjob,
  CronjobInput,
  CronjobModalState,
  CronjobPatch,
  CronjobRun,
  CronjobTriggerKind,
  Identity,
  IdentityPopoverState,
  MailGateHold,
  MailGatePolicy,
  MintSecretLeasesInput,
  MintedSecretLease,
  MultiQuoteMode,
  NewThreadDraft,
  Project,
  ProjectColorKey,
  ProjectIconKey,
  ProjectPermission,
  ProjectWikiPage,
  ReplyTarget,
  ResourceShare,
  ResourceSharePolicy,
  RightPanelMode,
  RunToolEvent,
  SecretAccessDetail,
  SecretLease,
  SettingsSection,
  SidebarThreadFilter,
  SiteInfo,
  SpawnAgentInput,
  StudioTeam,
  ThemeMode,
  Thread,
  ThreadAccessInfo,
  ThreadEventItem,
  ThreadPostItem,
  ThreadRunFrame,
  ThreadRunItem,
  ThreadTimelineItem,
  TimelineFilter,
  UpdateAgentInput,
  UpdateUserSecretInput,
  UserSecret,
  WakePlan,
  WorkerAccountSlot,
  WorkerLoginSession,
  WorkerResource,
  WorkspaceFile,
  WorkspaceGitRepo,
} from '../types/models';
import {
  UNCATEGORIZED_PROJECT_ID,
  isUncategorizedProjectId,
  normalizeTriggerPolicy,
} from '../types/models';
import { formatStructuredQuoteBlock } from '../lib/threadStream';
import {
  ApiError,
  apiAddProjectMember,
  apiArchiveStudioAgent,
  apiArchiveUserThread,
  apiCancelStudioRun,
  apiCreateCronjob,
  apiCreatePost,
  apiCreateProject,
  apiCreateResourceShare,
  apiCreateThread,
  apiCreateThreadDraft,
  apiCreateUserSecret,
  apiCreateWikiPage,
  apiCreateWorkspaceFolder,
  apiDecideStudioHold,
  apiDeleteCronjob,
  apiDeleteProject,
  apiDeleteResourceShare,
  apiDeleteThreadDraft,
  apiDeleteUserSecret,
  apiDeleteWikiPage,
  apiDeleteWorkspaceEntries,
  apiGetThread,
  apiGetTurnFrames,
  apiGetWorkspaceGitStatus,
  apiHandleAllMentions,
  apiListWorkspaceFiles,
  apiMarkAllRead,
  apiMarkMentionHandled,
  apiMarkThreadRead,
  apiMintSecretLeases,
  apiPauseGateSender,
  apiPinThread,
  apiPinUserThread,
  apiPutWorkspaceFile,
  apiReconcileStudioRun,
  apiRefreshThreadSummary,
  apiRemoveProjectMember,
  apiRemoveThreadParticipant,
  apiRenameWorkspaceEntry,
  apiResumeGateSender,
  apiRevokeSecretLease,
  apiRunCronjobNow,
  apiSetInboundGatePolicy,
  apiSetResourceSharePolicy,
  apiSetThreadSummaryAgent,
  apiSpawnStudioAgent,
  apiSteerStudioRun,
  apiUnarchiveUserThread,
  apiUnpinThread,
  apiUnpinUserThread,
  apiUpdateCronjob,
  apiUpdatePreferences,
  apiUpdateProject,
  apiUpdateProjectMember,
  apiUpdateStudioAgent,
  apiUpdateThread,
  apiUpdateThreadDraft,
  apiUpdateThreadSummary,
  apiUpdateUserSecret,
  apiUpsertThreadParticipant,
  apiUpsertWikiPage,
  addStudioTeamMember as apiAddStudioTeamMember,
  cancelWorkerLoginSession as apiCancelWorkerLoginSession,
  createStudioTeam as apiCreateStudioTeam,
  deleteStudioTeam as apiDeleteStudioTeam,
  fetchCronjobDetail as apiFetchCronjobDetail,
  fetchStudioBootstrap,
  fetchStudioTeams as apiFetchStudioTeams,
  fetchUserSecretAccesses as apiFetchUserSecretAccesses,
  fetchUserSecrets as apiFetchUserSecrets,
  fetchWorkerAccounts as apiFetchWorkerAccounts,
  getWorkerLoginSession as apiGetWorkerLoginSession,
  logoutWorkerAccountSlot as apiLogoutWorkerAccountSlot,
  mapHumanUser,
  openStudioEventStream,
  removeStudioTeamMember as apiRemoveStudioTeamMember,
  requestBorrowWorkerAccountSlot as apiRequestBorrowWorkerAccountSlot,
  startWorkerLoginSession as apiStartWorkerLoginSession,
  submitWorkerLoginSession as apiSubmitWorkerLoginSession,
  updateStudioTeam as apiUpdateStudioTeam,
  updateWorkerAccountSlot as apiUpdateWorkerAccountSlot,
  type AncestorHoldWarningDetails,
  type BorrowWorkerAccountResponse,
  type StartWorkerLoginSessionInput,
  type StudioBootstrapResponse,
  type SubmitWorkerLoginInput,
  type UpdateWorkerAccountSlotPatch,
} from './httpClient';
import { createFrameRequests, createStreamRecovery, needsSnapshot, type StudioHello } from './streamRecovery';
import { contiguousFrameSeq, isStaleRunUpdate, mergeRunFrames, needsRunFrames } from './runStream';
import { parseFileLink } from '../files/paths';
import {
  canonicalizeMentionsForWire,
  formatMentionHandle,
  prettifyComposerText,
  replaceAgentMentionHandles,
} from '../lib/identityPrettifier';
import {
  expandSecretMagicTokensForWire,
  recordMintedSecretLeases,
} from '../lib/secretLeaseTokens';
import {
  buildStudioUrl,
  parseStudioLocation,
  resolveThreadFromRef,
} from '../lib/studioRouter';
import { isMobileViewport } from '../lib/panelSizing';
import { StudioContext } from './studioContext';
import type {
  MailGateDecisionOptions,
  MailGateDecisionResult,
  StudioAuthState,
  StudioContextValue,
} from './studioContext';
import { computeWakePlan, extractMentions, parseIdentityAddress } from './wakePlan';

function nowTime(): string {
  return new Date().toISOString();
}

function defaultRightPanelOpen(): boolean {
  return !(typeof window !== 'undefined' && isMobileViewport(window.innerWidth));
}

function sameIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return (
      pa.site.toLowerCase() === pb.site.toLowerCase() &&
      pa.uuid.toLowerCase() === pb.uuid.toLowerCase()
    );
  }
  return (
    pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() &&
    pa.shortAtSite.includes('@')
  );
}

function isAncestorHoldWarningDetails(
  details: unknown,
): details is AncestorHoldWarningDetails {
  if (!details || typeof details !== 'object') return false;
  const d = details as Partial<AncestorHoldWarningDetails>;
  return (
    (d.code === 'unapproved_ancestor_holds' ||
      d.code === 'rejected_ancestor_holds') &&
    Array.isArray(d.ancestor_holds)
  );
}

const DELIVERY_STAGE_RANK: Record<
  NonNullable<ThreadRunItem['deliveryStage']>,
  number
> = {
  queued: 1,
  claimed: 2,
  running: 3,
  reconciling: 4,
};

export function mergeThreadPreservingLiveRuns(
  prevThread: Thread | undefined,
  nextThread: Thread,
): Thread {
  if (!prevThread) return nextThread;
  const prevRunsById = new Map<string, ThreadRunItem>();
  for (const item of prevThread.items) {
    if (item.type === 'run') {
      prevRunsById.set(item.runId, item);
    }
  }
  if (prevRunsById.size === 0) return nextThread;

  let changed = false;
  const mergedItems = nextThread.items.map((item) => {
    if (item.type !== 'run') return item;
    const prevRun = prevRunsById.get(item.runId);
    if (!prevRun) return item;
    if (isStaleRunUpdate(prevRun, item)) {
      changed = true;
      return prevRun;
    }

    if (item.attemptId && prevRun.attemptId && item.attemptId !== prevRun.attemptId) return item;
    const mergedRawFrames =
      item.rawFrames && item.rawFrames.length > 0
        ? item.rawFrames
        : prevRun.rawFrames;
    const mergedLastFrameSeq = Math.max(
      item.lastFrameSeq ?? 0,
      prevRun.lastFrameSeq ?? 0,
    );
    const preserveLiveEvents =
      item.status === 'running' &&
      prevRun.status === 'running' &&
      item.events.length === 0 &&
      prevRun.events.length > 0;
    const mergedEvents = preserveLiveEvents ? prevRun.events : item.events;
    const mergedStreamPreview =
      item.streamPreview !== undefined
        ? item.streamPreview
        : preserveLiveEvents
          ? prevRun.streamPreview
          : undefined;

    let mergedStage = item.deliveryStage;
    let preservedStaleMetadata = false;
    if (item.status === 'running' && prevRun.status === 'running') {
      const nextRank = item.deliveryStage
        ? DELIVERY_STAGE_RANK[item.deliveryStage]
        : 0;
      const prevRank = prevRun.deliveryStage
        ? DELIVERY_STAGE_RANK[prevRun.deliveryStage]
        : 0;
      if (
        prevRun.deliveryStage &&
        prevRank > nextRank &&
        !(
          prevRun.deliveryStage === 'reconciling' &&
          item.deliveryStage === 'running'
        )
      ) {
        mergedStage = prevRun.deliveryStage;
        preservedStaleMetadata = true;
      }
      if (
        mergedRawFrames &&
        mergedRawFrames.length > 0 &&
        (mergedStage === 'queued' || mergedStage === 'claimed' || !mergedStage)
      ) {
        mergedStage = 'running';
      }
    }

    if (
      mergedRawFrames === item.rawFrames &&
      mergedLastFrameSeq === (item.lastFrameSeq ?? 0) &&
      mergedEvents === item.events &&
      mergedStreamPreview === item.streamPreview &&
      mergedStage === item.deliveryStage &&
      !preservedStaleMetadata
    ) {
      return item;
    }

    changed = true;
    const mergedCheckpoint = Math.max(
      item.lastCheckpointSeq ?? 0,
      prevRun.lastCheckpointSeq ?? 0,
    );
    return {
      ...item,
      deliveryStage: mergedStage,
      attemptId: item.attemptId ?? prevRun.attemptId,
      turnStatus:
        preservedStaleMetadata && prevRun.turnStatus
          ? prevRun.turnStatus
          : item.turnStatus,
      attemptStatus:
        preservedStaleMetadata && prevRun.attemptStatus
          ? prevRun.attemptStatus
          : item.attemptStatus,
      workerId: item.workerId ?? prevRun.workerId,
      harness: item.harness ?? prevRun.harness,
      sessionId: item.sessionId ?? prevRun.sessionId,
      lastCheckpointSeq:
        mergedCheckpoint > 0 ? mergedCheckpoint : item.lastCheckpointSeq,
      claimedAt: item.claimedAt ?? prevRun.claimedAt,
      leaseExpiresAt:
        preservedStaleMetadata && prevRun.leaseExpiresAt
          ? prevRun.leaseExpiresAt
          : item.leaseExpiresAt,
      streamPreview: mergedStreamPreview,
      events: mergedEvents,
      rawFrames: mergedRawFrames,
      lastFrameSeq:
        mergedLastFrameSeq > 0 ? mergedLastFrameSeq : item.lastFrameSeq,
    };
  });

  if (!changed) return nextThread;
  return {
    ...nextThread,
    items: mergedItems,
  };
}

function computeExpiryIso(policy: ResourceSharePolicy): string | undefined {
  const days =
    policy === '1d'
      ? 1
      : policy === '1w'
        ? 7
        : policy === '1m'
          ? 30
          : policy === '3m'
            ? 90
            : policy === '1y'
              ? 365
              : 0;
  if (days <= 0) return undefined;
  return new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString();
}

function shortHex(len = 6): string {
  const chars = '0123456789abcdef';
  let out = '';
  for (let i = 0; i < len; i++) {
    out += chars[Math.floor(Math.random() * chars.length)] ?? '0';
  }
  return out;
}

function deriveThreadTitle(prompt: string): string {
  const firstLine =
    prompt
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find((l) => l.length > 0) ?? '';
  if (!firstLine) return '新建话题';
  const stripped =
    firstLine
      .replace(
        /^(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?)?[\s,:;-]*)+/,
        '',
      )
      .trim() || firstLine;
  const capped = stripped.slice(0, 68).trim();
  if (!capped) return '新建话题';
  return capped.charAt(0).toUpperCase() + capped.slice(1);
}

function getMaxSeq(items: ThreadTimelineItem[]): number {
  let max = 0;
  for (const item of items) {
    if (item.type === 'post' && item.seq > max) {
      max = item.seq;
    }
  }
  return max;
}

function makeEventItem(actor: string, action: string, detail?: string): ThreadEventItem {
  return {
    type: 'event',
    id: `ev-${shortHex(6)}`,
    createdAt: nowTime(),
    actor,
    action,
    detail,
  };
}

function markPostsReadForViewer(items: ThreadTimelineItem[], viewerAddr: string): ThreadTimelineItem[] {
  let changed = false;
  const next = items.map((item) => {
    if (item.type !== 'post' || !item.unreadFor || !item.unreadFor.includes(viewerAddr)) {
      return item;
    }
    changed = true;
    return {
      ...item,
      unreadFor: item.unreadFor.filter((addr) => addr !== viewerAddr),
    };
  });
  return changed ? next : items;
}

export function getSameSiteShareTargetsHelper(
  identities: readonly Identity[],
  viewerAddress: string,
): Identity[] {
  const parsedViewer = parseIdentityAddress(viewerAddress);
  const viewerCanonical = parsedViewer.canonical;
  const viewerIdentity = identities.find((id) => id.address === viewerCanonical);
  const viewerSite = viewerIdentity?.site || parsedViewer.site;
  if (!viewerSite) return [];
  return identities.filter((id) => {
    if (id.kind !== 'human') return false;
    const idSite = id.site || parseIdentityAddress(id.address).site;
    if (idSite !== viewerSite) return false;
    return (
      id.address !== viewerCanonical &&
      parseIdentityAddress(id.address).canonical !== viewerCanonical
    );
  });
}

export function canViewProjectHelper(
  project: Project,
  viewerAddr: string,
  isSiteAdmin = false,
): boolean {
  if (isSiteAdmin) return true;
  if (sameIdentity(project.creator, viewerAddr)) return true;
  return project.members.some((m) => sameIdentity(m.address, viewerAddr));
}

export function canManageProjectHelper(
  project: Project,
  viewerAddr: string,
  isSiteAdmin = false,
): boolean {
  if (isSiteAdmin) return true;
  if (sameIdentity(project.creator, viewerAddr)) return true;
  return project.members.some(
    (m) => sameIdentity(m.address, viewerAddr) && m.permission === 'admin',
  );
}

export function canPinProjectThreadHelper(
  thread: Thread,
  project: Project | null,
  viewerAddr: string,
  isSiteAdmin = false,
): boolean {
  if (thread.projectId === null || !project) return false;
  return canManageProjectHelper(project, viewerAddr, isSiteAdmin);
}

export function isThreadUserPinnedHelper(
  userPinnedByViewer: Record<string, readonly string[]>,
  viewerAddr: string,
  threadId: string,
): boolean {
  return Boolean(userPinnedByViewer[viewerAddr]?.includes(threadId));
}

export function toggleUserPinnedListHelper(
  currentIds: readonly string[],
  threadId: string,
): string[] {
  return currentIds.includes(threadId)
    ? currentIds.filter((id) => id !== threadId)
    : [threadId, ...currentIds];
}

export function canDeleteProjectHelper(
  project: Project,
  viewerAddr: string,
  isSiteAdmin = false,
): boolean {
  if (isSiteAdmin) return true;
  return sameIdentity(project.creator, viewerAddr);
}

export function canMoveThreadToProjectHelper(
  thread: Thread,
  sourceProject: Project | null,
  targetProject: Project | null,
  targetProjectId: string | null,
  viewerAddr: string,
  isSiteAdmin = false,
): boolean {
  if (thread.projectId === targetProjectId) return false;
  if (!getThreadAccessHelper(thread, sourceProject, viewerAddr, isSiteAdmin).canTalk) {
    return false;
  }
  if (targetProjectId === null) {
    return true;
  }
  if (!targetProject) return false;
  return (
    isSiteAdmin ||
    sameIdentity(targetProject.creator, viewerAddr) ||
    targetProject.members.some(
      (m) =>
        sameIdentity(m.address, viewerAddr) &&
        (m.permission === 'talk' || m.permission === 'admin'),
    )
  );
}

export function toggleProjectFolderCollapsedHelper(
  current: Record<string, boolean>,
  projectId: string,
): Record<string, boolean> {
  return {
    ...current,
    [projectId]: !current[projectId],
  };
}

export function updateProjectStyleHelper(
  projects: readonly Project[],
  projectId: string,
  patch: { icon?: ProjectIconKey; color?: ProjectColorKey | null },
): Project[] {
  return projects.map((p) => {
    if (p.id !== projectId) return p;
    const nextColor =
      patch.color === undefined ? p.color : patch.color === null ? undefined : patch.color;
    return {
      ...p,
      icon: patch.icon !== undefined ? patch.icon : p.icon,
      color: nextColor,
    };
  });
}

export function deleteProjectFromStateHelper(
  projects: readonly Project[],
  threads: readonly Thread[],
  drafts: readonly NewThreadDraft[],
  projectId: string,
): {
  projects: Project[];
  threads: Thread[];
  drafts: NewThreadDraft[];
} {
  return {
    projects: projects.filter((p) => p.id !== projectId),
    threads: threads.map((t) =>
      t.projectId === projectId
        ? {
            ...t,
            projectId: null,
            pinned: false,
            pinnedAt: undefined,
            pinnedBy: undefined,
          }
        : t,
    ),
    drafts: drafts.map((d) => (d.projectId === projectId ? { ...d, projectId: null } : d)),
  };
}

export function upsertThreadDraftHelper(
  _current: readonly NewThreadDraft[],
  draft: NewThreadDraft,
): NewThreadDraft[] {
  return [draft];
}

export function deleteThreadDraftHelper(
  _current: readonly NewThreadDraft[],
  _draftId?: string,
): NewThreadDraft[] {
  return [];
}

export function getThreadAccessHelper(
  thread: Thread,
  project: Project | null,
  viewerAddr: string,
  isSiteAdmin = false,
): ThreadAccessInfo {
  if (thread.projectId !== null) {
    if (isSiteAdmin) {
      return {
        canRead: true,
        canTalk: true,
        roleLabel: 'Admin',
        isCreator: Boolean(project && sameIdentity(project.creator, viewerAddr)),
        project,
      };
    }
    if (!project) {
      return {
        canRead: false,
        canTalk: false,
        roleLabel: 'No access',
        isCreator: false,
        project: null,
      };
    }
    if (sameIdentity(project.creator, viewerAddr)) {
      return {
        canRead: true,
        canTalk: true,
        roleLabel: 'Creator',
        isCreator: true,
        project,
      };
    }
    const member = project.members.find((m) => sameIdentity(m.address, viewerAddr));
    if (!member) {
      return {
        canRead: false,
        canTalk: false,
        roleLabel: 'No access',
        isCreator: false,
        project,
      };
    }
    if (member.permission === 'admin') {
      return {
        canRead: true,
        canTalk: true,
        roleLabel: 'Admin',
        isCreator: false,
        project,
      };
    }
    if (member.permission === 'talk') {
      return {
        canRead: true,
        canTalk: true,
        roleLabel: 'Member · Talk',
        isCreator: false,
        project,
      };
    }
    return {
      canRead: true,
      canTalk: false,
      roleLabel: 'Member · Read-only',
      isCreator: false,
      project,
    };
  }

  if (isSiteAdmin) {
    return {
      canRead: true,
      canTalk: true,
      roleLabel: 'Admin',
      isCreator: sameIdentity(thread.starter, viewerAddr),
      project: null,
    };
  }

  if (sameIdentity(thread.starter, viewerAddr)) {
    return {
      canRead: true,
      canTalk: true,
      roleLabel: 'Creator',
      isCreator: true,
      project: null,
    };
  }

  const part = thread.participants.find((p) => sameIdentity(p.address, viewerAddr));
  if (part) {
    const canTalk = (part.triggerPolicy as string | undefined) !== 'read';
    return {
      canRead: true,
      canTalk,
      roleLabel: canTalk ? 'Member · Talk' : 'Member · Read-only',
      isCreator: false,
      project: null,
    };
  }

  return {
    canRead: false,
    canTalk: false,
    roleLabel: 'No access',
    isCreator: false,
    project: null,
  };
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
  },
  identities: readonly Identity[],
): {
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
  spawnAgent?: SpawnAgentInput;
} {
  return {
    title: input.title,
    prompt: expandSecretMagicTokensForWire(
      canonicalizeMentionsForWire(input.prompt, identities),
    ),
    projectId: input.projectId,
    summaryAgent: input.summaryAgent,
    spawnAgent: input.spawnAgent,
  };
}

export function buildCreatePostWirePayloadHelper(
  input: {
    body: string;
    inReplyTo: number | null;
    attachments: Attachment[];
    skippedTargets: string[];
  },
  identities: readonly Identity[],
): {
  body: string;
  inReplyTo: number | null;
  attachments: Attachment[];
  skippedTargets: string[];
} {
  return {
    body: expandSecretMagicTokensForWire(
      canonicalizeMentionsForWire(input.body, identities),
    ),
    inReplyTo: input.inReplyTo,
    attachments: input.attachments,
    skippedTargets: input.skippedTargets,
  };
}

export function resolveSelectedRunHelper(
  thread: Thread,
  selectedRunId?: string | null,
): ThreadRunItem | null {
  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  if (runs.length === 0) return null;
  if (selectedRunId) {
    const matched = runs.find((run) => run.runId === selectedRunId || run.id === selectedRunId);
    if (matched) return matched;
  }
  for (let i = runs.length - 1; i >= 0; i -= 1) {
    if (runs[i]?.status === 'running') {
      return runs[i]!;
    }
  }
  return runs[runs.length - 1] ?? null;
}

const EMPTY_MAIL_GATE_POLICY: MailGatePolicy = {
  pausedSenders: {},
  inboundHoldTargets: {},
};

export interface StudioProviderProps {
  children: ReactNode;
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

export function StudioProvider({ children, initialBootstrap }: StudioProviderProps) {
  const initialRoute = useMemo(
    () =>
      typeof window !== 'undefined'
        ? parseStudioLocation(window.location)
        : parseStudioLocation(null),
    [],
  );
  const initialRouteRef = useRef(initialRoute);
  const resolvedInitialThreadId = useMemo(() => {
    if (!initialRoute.threadRef) return initialBootstrap?.threads?.[0]?.id ?? '';
    if (initialBootstrap?.threads) {
      return (
        resolveThreadFromRef(initialBootstrap.threads, initialRoute.threadRef)?.id ??
        initialRoute.threadRef
      );
    }
    return initialRoute.threadRef;
  }, [initialBootstrap?.threads, initialRoute]);

  const [bootstrapSettled, setBootstrapSettled] = useState<boolean>(
    () => typeof window === 'undefined',
  );
  const [backendConnected, setBackendConnected] = useState<boolean>(false);
  const [streamReconnecting, setStreamReconnecting] = useState(false);
  const backendConnectedRef = useRef<boolean>(false);
  const [peeringEnabled, setPeeringEnabled] = useState<boolean>(false);
  const [authState, setAuthState] = useState<StudioAuthState>({ kind: 'ok' });
  const [sessionEpoch, setSessionEpoch] = useState<number>(0);
  const [isSiteAdmin, setIsSiteAdmin] = useState<boolean>(() =>
    Boolean(initialBootstrap?.isSiteAdmin),
  );
  const [resourceShares, setResourceShares] = useState<ResourceShare[]>(
    () => initialBootstrap?.resourceShares ?? [],
  );
  const [approvalHistory, setApprovalHistory] = useState<ApprovalHistoryItem[]>(
    () => initialBootstrap?.approvalHistory ?? [],
  );
  const [workerResources, setWorkerResources] = useState<WorkerResource[]>(
    () => initialBootstrap?.workerResources ?? [],
  );
  const [workerAccounts, setWorkerAccounts] = useState<WorkerAccountSlot[]>(
    () => initialBootstrap?.workerAccounts ?? [],
  );
  const [teams, setTeams] = useState<StudioTeam[]>(
    () => initialBootstrap?.teams ?? [],
  );
  const [cronjobs, setCronjobs] = useState<Cronjob[]>(
    () => initialBootstrap?.cronjobs ?? [],
  );
  const [cronjobModalState, setCronjobModalState] = useState<CronjobModalState>({
    open: false,
  });
  const [secrets, setSecrets] = useState<UserSecret[]>(
    () => initialBootstrap?.secrets ?? [],
  );
  const loginUpdateListenersRef = useRef<Set<(session: WorkerLoginSession) => void>>(new Set());

  const [theme, setThemeState] = useState<ThemeMode>('light');
  const [viewer, setViewerState] = useState<string>(() => initialBootstrap?.viewer ?? '');
  const [sites, setSites] = useState<SiteInfo[]>(() => initialBootstrap?.sites ?? []);
  const [identities, setIdentities] = useState<Identity[]>(
    () => initialBootstrap?.identities ?? [],
  );
  const [projects, setProjects] = useState<Project[]>(() => initialBootstrap?.projects ?? []);
  const [threads, setThreads] = useState<Thread[]>(() => initialBootstrap?.threads ?? []);

  const [centerView, setCenterView] = useState<CenterViewMode>(initialRoute.centerView);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(
    () => initialRoute.settingsSection ?? 'general',
  );
  const [activeProjectId, setActiveProjectId] = useState<string | null>(initialRoute.projectId);
  const [activeThreadId, setActiveThreadId] = useState<string>(resolvedInitialThreadId);
  const [scrollTargetSeq, setScrollTargetSeq] = useState<{ seq: number; nonce: number } | null>(
    () =>
      initialRoute.postSeq !== undefined
        ? { seq: initialRoute.postSeq, nonce: 1 }
        : null,
  );
  const [threadFocusSeq, setThreadFocusSeqState] = useState<number | null>(
    () => initialRoute.focusSeq ?? null,
  );

  const [sidebarSearch, setSidebarSearchState] = useState<string>('');
  const [sidebarFilter, setSidebarFilterState] = useState<SidebarThreadFilter>('all');
  const [timelineFilter, setTimelineFilterState] = useState<TimelineFilter>('conversation');

  const [rightPanelOpen, setRightPanelOpen] = useState<boolean>(
    initialRoute.rightPanelOpen ?? defaultRightPanelOpen(),
  );
  const [rightPanelMode, setRightPanelMode] = useState<RightPanelMode>(
    initialRoute.rightPanelMode ?? 'info',
  );
  const [fileBrowserOpen, setFileBrowserOpenState] = useState<boolean>(
    initialRoute.fileBrowserOpen ?? false,
  );
  const [selectedRunIdByThread, setSelectedRunIdByThread] = useState<Record<string, string | null>>(
    {},
  );

  const [openTabsByThread, setOpenTabsByThread] = useState<Record<string, string[]>>(() =>
    initialRoute.editorFile && resolvedInitialThreadId
      ? { [resolvedInitialThreadId]: [initialRoute.editorFile] }
      : {},
  );
  const [previewTabByThread, setPreviewTabByThread] = useState<Record<string, string | null>>({});
  const [activeFileByThread, setActiveFileByThread] = useState<Record<string, string | null>>(() =>
    initialRoute.editorFile && resolvedInitialThreadId
      ? { [resolvedInitialThreadId]: initialRoute.editorFile }
      : {},
  );
  const [filesByThread, setFilesByThread] = useState<Record<string, WorkspaceFile[]>>(
    () => initialBootstrap?.filesByThread ?? {},
  );
  const [foldersByThread, setFoldersByThread] = useState<Record<string, string[]>>(
    () => initialBootstrap?.foldersByThread ?? {},
  );
  const [gitByThread, setGitByThread] = useState<Record<string, WorkspaceGitRepo>>(
    () => initialBootstrap?.gitByThread ?? {},
  );
  const [compareFileByThread, setCompareFileByThread] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [languageOverridesByThread, setLanguageOverridesByThread] = useState<
    Record<string, Record<string, string | undefined>>
  >({});
  const [markdownPreviewByThread, setMarkdownPreviewByThread] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [revealFileRequest, setRevealFileRequest] = useState<{
    threadId: string;
    path: string;
    nonce: number;
  } | null>(null);
  const [editorWordWrap, setEditorWordWrapState] = useState<boolean>(false);
  const [compareSideBySide, setCompareSideBySideState] = useState<boolean>(true);

  const [composerDraftByThread, setComposerDraftByThread] = useState<Record<string, string>>({});
  const [composerAttachmentsByThread, setComposerAttachmentsByThread] = useState<
    Record<string, Attachment[]>
  >({});
  const [replyTargetByThread, setReplyTargetByThread] = useState<Record<string, ReplyTarget | null>>(
    {},
  );
  const [composerQuotesByThread, setComposerQuotesByThread] = useState<
    Record<string, ComposerQuoteItem[]>
  >({});
  const [composerQuoteModeByThread, setComposerQuoteModeByThread] = useState<
    Record<string, MultiQuoteMode>
  >({});
  const [skippedWakeByThread, setSkippedWakeByThread] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [collapsedGroupsByThread, setCollapsedGroupsByThread] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [collapsedNodesByThread, setCollapsedNodesByThread] = useState<
    Record<string, Record<number, boolean>>
  >({});
  const [compactedContextByThread] = useState<
    Record<string, Record<string, number>>
  >({});
  const [wikiByProject, setWikiByProject] = useState<Record<string, ProjectWikiPage[]>>(
    () => initialBootstrap?.wikiByProject ?? {},
  );
  const [activeWikiSlugByProject, setActiveWikiSlugByProject] = useState<Record<string, string>>(
    () =>
      initialRoute.projectId && initialRoute.wikiSlug
        ? { [initialRoute.projectId]: initialRoute.wikiSlug }
        : {},
  );
  const [wikiDraftMode, setWikiDraftMode] = useState<'view' | 'edit' | 'new'>('view');
  const [wikiDraftGroup, setWikiDraftGroup] = useState('');
  const [wikiDraftTitle, setWikiDraftTitle] = useState('');
  const [wikiDraftBody, setWikiDraftBody] = useState('');
  const [userPinnedByViewer, setUserPinnedByViewer] = useState<Record<string, string[]>>(
    () => initialBootstrap?.userPinnedByViewer ?? {},
  );
  const [userArchivedByViewer, setUserArchivedByViewer] = useState<Record<string, string[]>>({});
  const [archivedThreadsOpen, setArchivedThreadsOpenState] = useState<boolean>(false);
  const [collapsedProjectsByViewer, setCollapsedProjectsByViewer] = useState<
    Record<string, Record<string, boolean>>
  >({});
  const [userThreadDraftsByViewer, setUserThreadDraftsByViewer] = useState<
    Record<string, NewThreadDraft[]>
  >(() => {
    const raw = initialBootstrap?.userThreadDraftsByViewer ?? {};
    const clamped: Record<string, NewThreadDraft[]> = {};
    for (const [k, list] of Object.entries(raw)) {
      clamped[k] = list.slice(0, 1);
    }
    return clamped;
  });
  const [mailHolds, setMailHolds] = useState<MailGateHold[]>(
    () => initialBootstrap?.mailHolds ?? [],
  );
  const [mailGatePolicy, setMailGatePolicy] = useState<MailGatePolicy>(
    () => initialBootstrap?.mailGatePolicy ?? EMPTY_MAIL_GATE_POLICY,
  );

  const threadsRef = useRef<Thread[]>(threads);
  const activeThreadRef = useRef(activeThreadId);
  useLayoutEffect(() => {
    threadsRef.current = threads;
    activeThreadRef.current = activeThreadId;
  }, [threads, activeThreadId]);

  const projectsRef = useRef<Project[]>(projects);
  useEffect(() => {
    projectsRef.current = projects;
  }, [projects]);

  const viewerRef = useRef<string>(viewer);
  useEffect(() => {
    viewerRef.current = viewer;
  }, [viewer]);

  const isSiteAdminRef = useRef<boolean>(isSiteAdmin);
  useEffect(() => {
    isSiteAdminRef.current = isSiteAdmin;
  }, [isSiteAdmin]);

  const frameRequests = useMemo(createFrameRequests, []);
  useEffect(() => () => frameRequests.clear(), [frameRequests, sessionEpoch]);

  const [identityPopover, setIdentityPopoverState] = useState<IdentityPopoverState>(null);
  const [directoryOpen, setDirectoryOpenState] = useState<boolean>(false);
  const [newThreadModalOpen, setNewThreadModalOpen] = useState<boolean>(false);
  const [newThreadDefaultProjectId, setNewThreadDefaultProjectId] = useState<string | null>(null);
  const [spawnAgentModalOpen, setSpawnAgentModalOpen] = useState<boolean>(false);
  const [spawnAgentOriginThreadId, setSpawnAgentOriginThreadId] = useState<string | null>(null);
  const [lastAgentRename, setLastAgentRename] = useState<{
    fromAddress: string;
    toAddress: string;
    seq: number;
  } | null>(null);
  const [newProjectModalOpen, setNewProjectModalOpenState] = useState<boolean>(false);

  const scrollNonceRef = useRef(initialRoute.postSeq !== undefined ? 1 : 0);
  const loadedWorkspacesRef = useRef<Set<string>>(new Set());
  const pendingArchiveOpsRef = useRef(0);
  const optimisticSwapRef = useRef(false);
  const skipNextHistoryWriteRef = useRef(false);
  const hasSyncedInitialUrlRef = useRef(false);
  const userNavigatedRef = useRef(false);
  const bootstrapSettledRef = useRef(bootstrapSettled);
  useEffect(() => {
    bootstrapSettledRef.current = bootstrapSettled;
  }, [bootstrapSettled]);
  const lastWrittenPathRef = useRef(
    typeof window !== 'undefined' ? window.location.pathname : '/',
  );
  const lastWrittenFocusRef = useRef<number | null>(initialRoute.focusSeq ?? null);
  const replaceNextFocusRef = useRef<boolean>(false);

  const applyBootstrap = useCallback((data: StudioBootstrapResponse) => {
    if (typeof data.peeringEnabled === 'boolean') {
      setPeeringEnabled(data.peeringEnabled);
    }
    const nextAdmin =
      typeof data.isSiteAdmin === 'boolean'
        ? data.isSiteAdmin
        : isSiteAdminRef.current;
    if (typeof data.isSiteAdmin === 'boolean') {
      isSiteAdminRef.current = data.isSiteAdmin;
      setIsSiteAdmin(data.isSiteAdmin);
    }
    if (data.viewer) {
      setViewerState(data.viewer);
    }
    if (Array.isArray(data.sites)) {
      setSites(data.sites);
    }
    if (Array.isArray(data.identities)) {
      setIdentities(data.identities);
    }
    if (Array.isArray(data.workerResources)) {
      setWorkerResources(data.workerResources);
    }
    if (Array.isArray(data.workerAccounts)) {
      setWorkerAccounts(data.workerAccounts);
    }
    if (Array.isArray(data.teams)) {
      setTeams(data.teams);
    }
    if (Array.isArray(data.cronjobs)) {
      setCronjobs(data.cronjobs);
    }
    if (Array.isArray(data.secrets)) {
      setSecrets(data.secrets);
    }
    if (Array.isArray(data.projects)) {
      setProjects(data.projects);
      setActiveProjectId((curPid) => {
        if (!curPid || isUncategorizedProjectId(curPid)) return curPid;
        if (data.projects.some((p) => p.id === curPid)) return curPid;
        setCenterView((curView) =>
          curView === 'project' || curView === 'project-wiki' ? 'project' : curView,
        );
        return UNCATEGORIZED_PROJECT_ID;
      });
    }
    if (Array.isArray(data.threads)) {
      const normalizedThreads = data.threads.map((t) => ({
        ...t,
        participants: t.participants.map((p) => ({
          ...p,
          triggerPolicy: normalizeTriggerPolicy(p.triggerPolicy),
        })),
      }));
      setThreads((prevThreads) => {
        const prevById = new Map(prevThreads.map((pt) => [pt.id, pt]));
        return normalizedThreads.map((nt) =>
          mergeThreadPreservingLiveRuns(prevById.get(nt.id), nt),
        );
      });
      const nextProjects = Array.isArray(data.projects) ? data.projects : [];
      const nextViewer = data.viewer || '';
      setActiveThreadId((prevId) => {
        const matched = resolveThreadFromRef(normalizedThreads, prevId);
        if (matched) {
          return matched.id;
        }
        const firstReadable = normalizedThreads.find((t) => {
          const p = t.projectId ? nextProjects.find((pr) => pr.id === t.projectId) ?? null : null;
          return getThreadAccessHelper(t, p, nextViewer, nextAdmin).canRead;
        });
        return firstReadable ? firstReadable.id : normalizedThreads[0]?.id ?? '';
      });
    }
    if (data.wikiByProject) {
      setWikiByProject(data.wikiByProject);
    }
    if (data.mailHolds) {
      setMailHolds(data.mailHolds);
    }
    if (data.mailGatePolicy) {
      setMailGatePolicy(data.mailGatePolicy);
    }
    if (data.resourceShares) {
      setResourceShares(data.resourceShares);
    }
    if (Array.isArray(data.approvalHistory)) {
      setApprovalHistory(data.approvalHistory);
    }
    if (data.filesByThread) {
      setFilesByThread((prev) => ({ ...prev, ...data.filesByThread }));
    }
    if (data.foldersByThread) {
      setFoldersByThread((prev) => ({ ...prev, ...data.foldersByThread }));
    }
    if (data.gitByThread) {
      setGitByThread((prev) => ({ ...prev, ...data.gitByThread }));
    }
    if (data.userPinnedByViewer) {
      setUserPinnedByViewer(data.userPinnedByViewer);
    } else if (data.userPinnedThreads && data.viewer) {
      setUserPinnedByViewer((prev) => ({ ...prev, [data.viewer]: data.userPinnedThreads! }));
    }
    if (pendingArchiveOpsRef.current === 0) {
      if (data.userArchivedByViewer) {
        setUserArchivedByViewer(data.userArchivedByViewer);
      } else if (data.userArchivedThreads && data.viewer) {
        setUserArchivedByViewer((prev) => ({ ...prev, [data.viewer]: data.userArchivedThreads! }));
      }
    }
    if (data.userThreadDraftsByViewer) {
      const clamped: Record<string, NewThreadDraft[]> = {};
      for (const [k, list] of Object.entries(data.userThreadDraftsByViewer)) {
        clamped[k] = list.slice(0, 1);
      }
      setUserThreadDraftsByViewer(clamped);
    } else if (data.userThreadDrafts && data.viewer) {
      setUserThreadDraftsByViewer((prev) => ({
        ...prev,
        [data.viewer]: data.userThreadDrafts!.slice(0, 1),
      }));
    }
    if (data.preferences?.theme) {
      setThemeState(data.preferences.theme);
    }
    if (typeof data.preferences?.editorWordWrap === 'boolean') {
      setEditorWordWrapState(data.preferences.editorWordWrap);
    }
    if (typeof data.preferences?.compareSideBySide === 'boolean') {
      setCompareSideBySideState(data.preferences.compareSideBySide);
    }
  }, []);

  const refreshBootstrapFromBackend = useCallback(async () => {
    try {
      const data = await fetchStudioBootstrap();
      applyBootstrap(data);
    } catch {
      // Keep current state if transient refresh fails
    }
  }, [applyBootstrap]);

  const loadThreadWorkspace = useCallback(async (threadId: string, force = false) => {
    if (!backendConnectedRef.current || !threadId) return;
    if (!force && loadedWorkspacesRef.current.has(threadId)) return;
    loadedWorkspacesRef.current.add(threadId);
    const [filesRes, gitRes] = await Promise.allSettled([
      apiListWorkspaceFiles(threadId),
      apiGetWorkspaceGitStatus(threadId),
    ]);
    if (filesRes.status === 'fulfilled' && filesRes.value) {
      const serverFiles = filesRes.value.files ?? [];
      setFilesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        const dirtyMap = new Map(
          existing.filter((f) => f.content !== f.savedContent).map((f) => [f.path, f]),
        );
        const merged = serverFiles.map((sf) => {
          const dirty = dirtyMap.get(sf.path);
          return dirty ? { ...sf, content: dirty.content } : sf;
        });
        return { ...prev, [threadId]: merged };
      });
      if (filesRes.value.folders) {
        setFoldersByThread((prev) => ({ ...prev, [threadId]: filesRes.value.folders! }));
      }
    }
    if (gitRes.status === 'fulfilled' && gitRes.value) {
      setGitByThread((prev) => ({ ...prev, [threadId]: gitRes.value }));
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    let closeSse: (() => void) | null = null;
    const recovery = createStreamRecovery({
      onRestoring: setStreamReconnecting,
      refreshAll: async () => {
        const data = await fetchStudioBootstrap();
        if (!cancelled) applyBootstrap(data);
      },
      refreshThread: async (threadId) => {
        const next = await apiGetThread(threadId);
        if (cancelled) return;
        setThreads((prev) => prev.map((thread) => thread.id === threadId
          ? mergeThreadPreservingLiveRuns(thread, next)
          : thread));
      },
    });

    const resync = () => {
      const targets = new Set<string>();
      if (activeThreadRef.current) targets.add(activeThreadRef.current);
      for (const thread of threadsRef.current) {
        if (thread.items.some((item) => item.type === 'run' && item.status === 'running')) {
          targets.add(thread.id);
        }
      }
      recovery.resync([...targets]);
    };

    const reconcileInitialRoute = (
      authThreads: readonly Thread[],
      authProjects: readonly Project[],
      authViewer: string,
      authAdmin = false,
    ) => {
      if (userNavigatedRef.current) {
        setBootstrapSettled(true);
        return;
      }
      const init = initialRouteRef.current;
      if (init.centerView === 'thread') {
        const matched = resolveThreadFromRef(authThreads, init.threadRef);
        const proj = matched?.projectId
          ? (authProjects.find((pr) => pr.id === matched.projectId) ?? null)
          : null;
        if (matched && getThreadAccessHelper(matched, proj, authViewer, authAdmin).canRead) {
          setActiveThreadId(matched.id);
          if (init.editorFile) {
            const targetFile = init.editorFile;
            setOpenTabsByThread((prev) => {
              const cur = prev[matched.id] ?? [];
              if (cur.includes(targetFile)) return prev;
              return { ...prev, [matched.id]: [...cur, targetFile] };
            });
            setActiveFileByThread((prev) => ({
              ...prev,
              [matched.id]: prev[matched.id] ?? targetFile,
            }));
          }
          if (
            backendConnectedRef.current &&
            init.rightPanelMode === 'editor' &&
            (init.rightPanelOpen ?? true)
          ) {
            void loadThreadWorkspace(matched.id);
          }
        } else {
          setCenterView('dashboard');
        }
      } else if (init.centerView === 'project' || init.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(init.projectId)) {
          setActiveProjectId(UNCATEGORIZED_PROJECT_ID);
          setCenterView('project');
        } else {
          const proj = init.projectId
            ? authProjects.find((p) => p.id === init.projectId)
            : undefined;
          if (!proj || !canViewProjectHelper(proj, authViewer, authAdmin)) {
            setCenterView('dashboard');
            setActiveProjectId(null);
          }
        }
      }
      setBootstrapSettled(true);
    };

    void (async () => {
      try {
        const bootstrap = await fetchStudioBootstrap();
        if (cancelled) return;
        applyBootstrap(bootstrap);
        backendConnectedRef.current = true;
        setBackendConnected(true);
        reconcileInitialRoute(
          bootstrap.threads ?? [],
          bootstrap.projects ?? [],
          bootstrap.viewer || '',
          Boolean(bootstrap.isSiteAdmin),
        );

        let cursor = { bootId: bootstrap.bootId, currentSeq: bootstrap.currentSeq };
        closeSse = openStudioEventStream((evt) => {
          if (cancelled) return;
          if (evt.type === 'hello' && evt.payload && typeof evt.payload === 'object') {
            const hello = evt.payload as StudioHello;
            recovery.connected();
            if (needsSnapshot(hello, cursor)) resync();
            cursor = {
              bootId: hello.bootId,
              currentSeq: hello.replayFromSeq ?? hello.currentSeq,
            };
            return;
          }
          if (evt.type === 'resync_required') {
            resync();
            return;
          }

          if (evt.type === 'bootstrap' && evt.payload && typeof evt.payload === 'object' && 'threads' in evt.payload) {
            applyBootstrap(evt.payload as StudioBootstrapResponse);
            return;
          }

          let innerPayload: unknown = evt.payload;
          let eventThreadId: string | null = null;
          let eventEmittedAt: string | undefined;
          if (evt.payload && typeof evt.payload === 'object') {
            const env = evt.payload as {
              seq?: number;
              kind?: string;
              threadId?: string | null;
              emittedAt?: string;
              payload?: unknown;
            };
            if (typeof env.seq === 'number') {
              cursor.currentSeq = Math.max(cursor.currentSeq ?? 0, env.seq);
            }
            if (typeof env.threadId === 'string') {
              eventThreadId = env.threadId;
            }
            if (typeof env.emittedAt === 'string') {
              eventEmittedAt = env.emittedAt;
            }
            if ('payload' in env && env.payload !== undefined) {
              innerPayload = env.payload;
            }
          }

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
              const baseSeq =
                typeof rf.firstFrameSeq === 'number' ? rf.firstFrameSeq : 1;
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
                    if (item.type !== 'run' || item.runId !== rf.runId) {
                      return item;
                    }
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
            const ru = innerPayload as {
              threadId?: string;
              runId?: string;
              turnId?: string;
              attemptId?: string;
              status?: ThreadRunItem['status'];
              deliveryStage?: ThreadRunItem['deliveryStage'];
              turnStatus?: string;
              attemptStatus?: string;
              workerId?: string;
              harness?: string;
              sessionId?: string;
              lastCheckpointSeq?: number;
              lastFrameSeq?: number;
              claimedAt?: string;
              finishedAt?: string;
              leaseExpiresAt?: string;
              cancelRequestedAt?: string;
              summary?: string;
              streamPreview?: string | null;
              events?: RunToolEvent[];
              producedPostSeq?: number;
              hopBudgetPaused?: boolean;
            };
            const targetThreadId = ru.threadId ?? eventThreadId;
            // React can defer updater functions. Never decide to refetch based on
            // a flag written inside setThreads.
            const matchedRun = threadsRef.current.some((thread) =>
              (!targetThreadId || thread.id === targetThreadId) &&
              thread.items.some((item) => item.type === 'run' && item.runId === ru.runId));

            if (ru.runId) {
              setThreads((prev) =>
                prev.map((t) => {
                  if (targetThreadId && t.id !== targetThreadId) return t;
                  let touched = false;
                  const nextItems = t.items.map((item) => {
                    if (item.type !== 'run' || item.runId !== ru.runId) {
                      return item;
                    }
                    if (isStaleRunUpdate(item, ru)) return item;
                    touched = true;
                    const resetFrames = Boolean(
                      ru.attemptId && item.attemptId && ru.attemptId !== item.attemptId,
                    );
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
                      lastCheckpointSeq:
                        ru.lastCheckpointSeq !== undefined
                          ? ru.lastCheckpointSeq
                          : item.lastCheckpointSeq,
                      claimedAt: ru.claimedAt ?? item.claimedAt,
                      finishedAt: ru.finishedAt ?? item.finishedAt,
                      leaseExpiresAt: ru.leaseExpiresAt ?? item.leaseExpiresAt,
                      cancelRequestedAt:
                        ru.cancelRequestedAt ?? item.cancelRequestedAt,
                      summary: ru.summary !== undefined ? ru.summary : item.summary,
                      streamPreview:
                        ru.streamPreview === null ||
                        (ru.status && ru.status !== 'running' && ru.streamPreview === undefined)
                          ? undefined
                          : ru.streamPreview !== undefined
                            ? ru.streamPreview
                            : item.streamPreview,
                      events: Array.isArray(ru.events) ? ru.events : item.events,
                      producedPostSeq:
                        ru.producedPostSeq !== undefined
                          ? ru.producedPostSeq
                          : item.producedPostSeq,
                      rawFrames: resetFrames ? [] : item.rawFrames,
                      lastFrameSeq: resetFrames
                        ? ru.lastFrameSeq ?? 0
                        : Math.max(item.lastFrameSeq ?? 0, ru.lastFrameSeq ?? 0) ||
                          item.lastFrameSeq,
                    };
                  });
                  return touched ? { ...t, items: nextItems } : t;
                }),
              );
            }
            const isTerminal =
              ru.status !== undefined && ru.status !== 'running';
            if (!matchedRun || isTerminal || ru.hopBudgetPaused) {
              const knownThread = threadsRef.current.some((thread) => thread.id === targetThreadId);
              recovery.refresh(knownThread ? targetThreadId : undefined);
            }
            return;
          }

          if (evt.type === 'worker_login_updated' && innerPayload && typeof innerPayload === 'object') {
            const loginSession = innerPayload as WorkerLoginSession;
            if (loginSession.id) {
              for (const listener of loginUpdateListenersRef.current) {
                try {
                  listener(loginSession);
                } catch {
                  // Ignore listener errors
                }
              }
              if (loginSession.status === 'completed' && loginSession.committedSlot) {
                const committed = loginSession.committedSlot;
                setWorkerAccounts((prev) =>
                  prev.some((s) => s.id === committed.id)
                    ? prev.map((s) => (s.id === committed.id ? committed : s))
                    : [committed, ...prev],
                );
              }
            }
            return;
          }

          if (evt.type === 'worker_accounts_updated') {
            const payloadObj =
              innerPayload && typeof innerPayload === 'object'
                ? (innerPayload as { accounts?: WorkerAccountSlot[]; workerAccounts?: WorkerAccountSlot[] })
                : null;
            if (Array.isArray(payloadObj?.accounts)) {
              setWorkerAccounts(payloadObj.accounts);
            } else if (Array.isArray(payloadObj?.workerAccounts)) {
              setWorkerAccounts(payloadObj.workerAccounts);
            } else {
              void apiFetchWorkerAccounts()
                .then((accounts) => {
                  if (!cancelled && Array.isArray(accounts)) {
                    setWorkerAccounts(accounts);
                  }
                })
                .catch(() => {});
            }
            return;
          }

          if (evt.type === 'teams_updated') {
            const payloadObj =
              innerPayload && typeof innerPayload === 'object'
                ? (innerPayload as { teams?: StudioTeam[] })
                : null;
            if (Array.isArray(payloadObj?.teams)) {
              setTeams(payloadObj.teams);
            } else {
              void apiFetchStudioTeams()
                .then((nextTeams) => {
                  if (!cancelled && Array.isArray(nextTeams)) {
                    setTeams(nextTeams);
                  }
                })
                .catch(() => {});
            }
            return;
          }

          if (evt.type === 'cronjob_updated') {
            if (innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) {
              const updatedJob = innerPayload as Cronjob;
              setCronjobs((prev) => {
                const idx = prev.findIndex((j) => j.id === updatedJob.id);
                if (idx === -1) return [updatedJob, ...prev];
                const next = [...prev];
                next[idx] = updatedJob;
                return next;
              });
            }
            return;
          }

          if (evt.type === 'cronjob_deleted') {
            const delId =
              innerPayload && typeof innerPayload === 'object'
                ? (innerPayload as { id?: string }).id
                : undefined;
            if (delId) {
              setCronjobs((prev) => prev.filter((j) => j.id !== delId));
            }
            return;
          }

          if (evt.type === 'secret_updated') {
            if (innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) {
              const updatedSecret = innerPayload as UserSecret;
              setSecrets((prev) => {
                const idx = prev.findIndex((s) => s.id === updatedSecret.id);
                const next =
                  idx === -1
                    ? [...prev, updatedSecret]
                    : prev.map((s) => (s.id === updatedSecret.id ? updatedSecret : s));
                return [...next].sort((a, b) => a.name.localeCompare(b.name));
              });
            }
            return;
          }

          if (evt.type === 'secret_deleted') {
            const delId =
              innerPayload && typeof innerPayload === 'object'
                ? (innerPayload as { id?: string }).id
                : undefined;
            if (delId) {
              setSecrets((prev) => prev.filter((s) => s.id !== delId));
            }
            return;
          }

          if (innerPayload && typeof innerPayload === 'object') {
            const p = innerPayload as {
              thread?: Thread;
              hold?: MailGateHold;
              resourceShare?: ResourceShare;
              agent?: Identity;
              workerResources?: WorkerResource[];
              workerAccounts?: WorkerAccountSlot[];
              teams?: StudioTeam[];
              approvalRecord?: ApprovalHistoryItem;
            };
            if (p.agent?.address) {
              const updatedAgent = p.agent;
              setIdentities((prev) =>
                prev.some((id) => sameIdentity(id.address, updatedAgent.address))
                  ? prev.map((id) =>
                      sameIdentity(id.address, updatedAgent.address) ? updatedAgent : id,
                    )
                  : [...prev, updatedAgent],
              );
            }
            if (Array.isArray(p.workerResources)) {
              setWorkerResources(p.workerResources);
            }
            if (Array.isArray(p.workerAccounts)) {
              setWorkerAccounts(p.workerAccounts);
            }
            if (Array.isArray(p.teams)) {
              setTeams(p.teams);
            }
            if (p.approvalRecord?.id) {
              const rec = p.approvalRecord;
              setApprovalHistory((prev) =>
                prev.some((a) => a.id === rec.id)
                  ? prev.map((a) => (a.id === rec.id ? rec : a))
                  : [rec, ...prev],
              );
            }
            if (p.thread?.id) {
              const updatedThread = p.thread;
              setThreads((prev) =>
                prev.some((t) => t.id === updatedThread.id)
                  ? prev.map((t) => (t.id === updatedThread.id ? mergeThreadPreservingLiveRuns(t, updatedThread) : t))
                  : [updatedThread, ...prev],
              );
            }
            if (p.hold?.id) {
              const updatedHold = p.hold;
              setMailHolds((prev) =>
                prev.some((h) => h.id === updatedHold.id)
                  ? prev.map((h) => (h.id === updatedHold.id ? updatedHold : h))
                  : [...prev, updatedHold],
              );
            }
            if (p.resourceShare?.id) {
              const updatedShare = p.resourceShare;
              setResourceShares((prev) =>
                prev.some((s) => s.id === updatedShare.id)
                  ? prev.map((s) => (s.id === updatedShare.id ? updatedShare : s))
                  : [...prev, updatedShare],
              );
            }
          }
          const knownPost = evt.type === 'post_created' &&
            threadsRef.current.some((thread) => thread.id === eventThreadId);
          recovery.refresh(knownPost ? eventThreadId : undefined);
        }, recovery.disconnected, bootstrap);
      } catch (err) {
        backendConnectedRef.current = false;
        if (err instanceof ApiError && err.status === 401) {
          const details =
            err.details && typeof err.details === 'object'
              ? (err.details as { code?: string; issuer?: string; subject?: string })
              : undefined;
          if (!cancelled) {
            if (details?.code === 'unmapped_user') {
              setAuthState({
                kind: 'unmapped',
                issuer: details.issuer,
                subject: details.subject,
              });
            } else {
              setAuthState({
                kind: 'unauthorized',
                message: err.message,
              });
            }
            setBootstrapSettled(true);
          }
          return;
        }
        if (!cancelled) {
          setAuthState({
            kind: 'unauthorized',
            message:
              err instanceof Error && err.message
                ? err.message
                : 'Unable to connect to Chobits Studio backend.',
          });
          setBootstrapSettled(true);
        }
      }
    })();

    return () => {
      cancelled = true;
      recovery.close();
      if (closeSse) {
        closeSse();
      }
    };
  }, [applyBootstrap, loadThreadWorkspace, sessionEpoch]);

  // Listen to browser Back/Forward navigation
  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handlePopState = () => {
      const route = parseStudioLocation(window.location);
      userNavigatedRef.current = true;
      initialRouteRef.current = route;
      skipNextHistoryWriteRef.current = true;
      lastWrittenPathRef.current = window.location.pathname;
      const nextRouteFocus = route.centerView === 'thread' ? (route.focusSeq ?? null) : null;
      lastWrittenFocusRef.current = nextRouteFocus;
      replaceNextFocusRef.current = false;

      if (route.centerView === 'thread') {
        const matched = resolveThreadFromRef(threadsRef.current, route.threadRef);
        const curViewer = viewerRef.current;
        const proj = matched?.projectId
          ? (projectsRef.current.find((pr) => pr.id === matched.projectId) ?? null)
          : null;
        if (!bootstrapSettledRef.current && route.threadRef) {
          setActiveThreadId(matched?.id ?? route.threadRef);
          setActiveProjectId(null);
          setCenterView('thread');
          setThreadFocusSeqState(nextRouteFocus);
          setRightPanelOpen(route.rightPanelOpen ?? defaultRightPanelOpen());
          setRightPanelMode(route.rightPanelMode ?? 'info');
          setFileBrowserOpenState(route.fileBrowserOpen ?? false);
          return;
        }
        if (matched && getThreadAccessHelper(matched, proj, curViewer, isSiteAdminRef.current).canRead) {
          setActiveThreadId(matched.id);
          setActiveProjectId(null);
          setCenterView('thread');
          setThreadFocusSeqState(nextRouteFocus);
          setRightPanelOpen(route.rightPanelOpen ?? defaultRightPanelOpen());
          setRightPanelMode(route.rightPanelMode ?? 'info');
          setFileBrowserOpenState(route.fileBrowserOpen ?? false);
          if (route.editorFile) {
            const targetFile = route.editorFile;
            setOpenTabsByThread((prev) => {
              const cur = prev[matched.id] ?? [];
              if (cur.includes(targetFile)) return prev;
              return { ...prev, [matched.id]: [...cur, targetFile] };
            });
            setActiveFileByThread((prev) => ({ ...prev, [matched.id]: targetFile }));
          }
          if (route.postSeq !== undefined) {
            scrollNonceRef.current += 1;
            setScrollTargetSeq({ seq: route.postSeq, nonce: scrollNonceRef.current });
          } else {
            setScrollTargetSeq(null);
          }
          if (
            backendConnectedRef.current &&
            route.rightPanelMode === 'editor' &&
            (route.rightPanelOpen ?? true)
          ) {
            void loadThreadWorkspace(matched.id);
          }
        } else {
          setCenterView('dashboard');
          setActiveProjectId(null);
          setThreadFocusSeqState(null);
        }
        return;
      }

      setThreadFocusSeqState(null);

      if (route.centerView === 'project' || route.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(route.projectId)) {
          setActiveProjectId(UNCATEGORIZED_PROJECT_ID);
          setWikiDraftMode('view');
          setCenterView('project');
          return;
        }
        if (!bootstrapSettledRef.current && route.projectId) {
          setActiveProjectId(route.projectId);
          if (route.wikiSlug) {
            setActiveWikiSlugByProject((prev) => ({ ...prev, [route.projectId!]: route.wikiSlug! }));
          }
          setWikiDraftMode('view');
          setCenterView(route.centerView);
          return;
        }
        const proj = route.projectId
          ? projectsRef.current.find((p) => p.id === route.projectId)
          : undefined;
        if (proj && canViewProjectHelper(proj, viewerRef.current, isSiteAdminRef.current)) {
          setActiveProjectId(proj.id);
          if (route.wikiSlug) {
            setActiveWikiSlugByProject((prev) => ({ ...prev, [proj.id]: route.wikiSlug! }));
          }
          setWikiDraftMode('view');
          setCenterView(route.centerView);
        } else {
          setCenterView('dashboard');
          setActiveProjectId(null);
        }
        return;
      }

      setCenterView(route.centerView);
      setSettingsSection(route.settingsSection ?? 'general');
      setActiveProjectId(null);
      setWikiDraftMode('view');
    };

    window.addEventListener('popstate', handlePopState);
    return () => window.removeEventListener('popstate', handlePopState);
  }, [loadThreadWorkspace]);

  // Synchronize React navigation state out to window.history cleanly
  useEffect(() => {
    if (!bootstrapSettled || typeof window === 'undefined') return;

    const projectWikiSlug = activeProjectId
      ? (activeWikiSlugByProject[activeProjectId] ??
        wikiByProject[activeProjectId]?.[0]?.slug ??
        null)
      : null;

    let nextUrl = buildStudioUrl({
      centerView,
      settingsSection,
      threadId: activeThreadId,
      projectId: activeProjectId,
      wikiSlug: projectWikiSlug,
      rightPanelOpen,
      rightPanelMode,
      fileBrowserOpen,
      activeEditorFile: activeThreadId ? (activeFileByThread[activeThreadId] ?? null) : null,
      scrollPostSeq: centerView === 'thread' ? scrollTargetSeq?.seq : undefined,
      focusPostSeq:
        centerView === 'thread' && threadFocusSeq !== null ? threadFocusSeq : undefined,
    });

    const nextPathname = nextUrl.split(/[?#]/)[0] || '/';
    const nextFocus = centerView === 'thread' ? threadFocusSeq : null;
    const focusChanged = nextFocus !== lastWrittenFocusRef.current;
    if (
      centerView === 'project-wiki' &&
      window.location.pathname === nextPathname &&
      window.location.hash &&
      !window.location.hash.startsWith('#post-')
    ) {
      nextUrl = `${nextUrl}${window.location.hash}`;
    }

    const currentUrl =
      `${window.location.pathname}${window.location.search}${window.location.hash}`;

    if (nextUrl === currentUrl) {
      hasSyncedInitialUrlRef.current = true;
      skipNextHistoryWriteRef.current = false;
      optimisticSwapRef.current = false;
      replaceNextFocusRef.current = false;
      lastWrittenPathRef.current = nextPathname;
      lastWrittenFocusRef.current = nextFocus;
      return;
    }

    if (skipNextHistoryWriteRef.current) {
      skipNextHistoryWriteRef.current = false;
      hasSyncedInitialUrlRef.current = true;
      replaceNextFocusRef.current = false;
      lastWrittenPathRef.current = nextPathname;
      lastWrittenFocusRef.current = nextFocus;
      return;
    }

    const shouldReplace =
      (!hasSyncedInitialUrlRef.current && !userNavigatedRef.current) ||
      optimisticSwapRef.current ||
      (nextPathname === lastWrittenPathRef.current &&
        (!focusChanged || replaceNextFocusRef.current));

    try {
      if (shouldReplace) {
        window.history.replaceState(null, '', nextUrl);
      } else {
        window.history.pushState(null, '', nextUrl);
      }
    } catch {
      // Ignore history security errors in restricted iframes
    }

    hasSyncedInitialUrlRef.current = true;
    optimisticSwapRef.current = false;
    replaceNextFocusRef.current = false;
    lastWrittenPathRef.current = nextPathname;
    lastWrittenFocusRef.current = nextFocus;
  }, [
    bootstrapSettled,
    centerView,
    settingsSection,
    activeThreadId,
    activeProjectId,
    activeWikiSlugByProject,
    wikiByProject,
    rightPanelOpen,
    rightPanelMode,
    fileBrowserOpen,
    activeFileByThread,
    scrollTargetSeq,
    threadFocusSeq,
  ]);

  useEffect(() => {
    if (typeof document !== 'undefined') {
      document.documentElement.dataset.theme = theme;
    }
  }, [theme]);

  const getIdentity = useCallback(
    (address: string): Identity | undefined => {
      const clean = address.replace(/^@+/, '');
      const exact = identities.find((i) => i.address === clean);
      if (exact) return exact;
      const parsed = parseIdentityAddress(clean);
      const parsedUuid = parsed.uuid;
      if (parsedUuid && parsed.site) {
        const byUid = identities.find((i) => {
          const pi = parseIdentityAddress(i.address);
          return (
            Boolean(pi.uuid) &&
            pi.site.toLowerCase() === parsed.site.toLowerCase() &&
            pi.uuid!.toLowerCase() === parsedUuid.toLowerCase()
          );
        });
        if (byUid) return byUid;
      }
      if (parsed.site) {
        return identities.find(
          (i) =>
            parseIdentityAddress(i.address).shortAtSite.toLowerCase() ===
            parsed.shortAtSite.toLowerCase(),
        );
      }
      return undefined;
    },
    [identities],
  );

  const getProject = useCallback(
    (projectId: string | null): Project | null => {
      if (!projectId) return null;
      return projects.find((p) => p.id === projectId) ?? null;
    },
    [projects],
  );

  const canViewProject = useCallback(
    (project: Project, viewerAddr?: string): boolean =>
      canViewProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin),
    [isSiteAdmin, viewer],
  );

  const canManageProject = useCallback(
    (project: Project, viewerAddr?: string): boolean =>
      canManageProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin),
    [isSiteAdmin, viewer],
  );

  const canDeleteProject = useCallback(
    (project: Project, viewerAddr?: string): boolean =>
      canDeleteProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin),
    [isSiteAdmin, viewer],
  );

  const canMoveThreadToProject = useCallback(
    (thread: Thread, targetProjectId: string | null, viewerAddr?: string): boolean => {
      const target = viewerAddr ?? viewer;
      const srcProj = getProject(thread.projectId);
      const dstProj = getProject(targetProjectId);
      return canMoveThreadToProjectHelper(
        thread,
        srcProj,
        dstProj,
        targetProjectId,
        target,
        isSiteAdmin,
      );
    },
    [getProject, isSiteAdmin, viewer],
  );

  const canPinThread = useCallback(
    (thread: Thread, viewerAddr?: string): boolean => {
      const target = viewerAddr ?? viewer;
      const proj = getProject(thread.projectId);
      return canPinProjectThreadHelper(thread, proj, target, isSiteAdmin);
    },
    [getProject, isSiteAdmin, viewer],
  );

  const isThreadUserPinned = useCallback(
    (threadId: string, viewerAddr?: string): boolean =>
      isThreadUserPinnedHelper(userPinnedByViewer, viewerAddr ?? viewer, threadId),
    [userPinnedByViewer, viewer],
  );

  const isThreadUserArchived = useCallback(
    (threadId: string, viewerAddr?: string): boolean =>
      (userArchivedByViewer[viewerAddr ?? viewer] ?? []).includes(threadId),
    [userArchivedByViewer, viewer],
  );

  const setArchivedThreadsOpen = useCallback((open: boolean) => {
    setArchivedThreadsOpenState(open);
    if (open) {
      setIdentityPopoverState(null);
    }
  }, []);

  const getPendingMailHoldsForThread = useCallback(
    (threadId: string): MailGateHold[] =>
      mailHolds.filter((h) => h.threadId === threadId && h.status === 'pending'),
    [mailHolds],
  );

  const getVisiblePendingMailHolds = useCallback(
    (viewerAddr?: string): { hold: MailGateHold; thread: Thread }[] => {
      const target = viewerAddr ?? viewer;
      const out: { hold: MailGateHold; thread: Thread }[] = [];
      for (const hold of mailHolds) {
        if (hold.status !== 'pending') continue;
        const thread = threads.find((t) => t.id === hold.threadId);
        if (!thread) continue;
        const proj = getProject(thread.projectId);
        if (getThreadAccessHelper(thread, proj, target, isSiteAdmin).canRead) {
          out.push({ hold, thread });
        }
      }
      return out;
    },
    [getProject, isSiteAdmin, mailHolds, threads, viewer],
  );

  const getThreadAccess = useCallback(
    (thread: Thread, viewerAddr?: string): ThreadAccessInfo => {
      const proj = getProject(thread.projectId);
      return getThreadAccessHelper(thread, proj, viewerAddr ?? viewer, isSiteAdmin);
    },
    [getProject, isSiteAdmin, viewer],
  );

  const getVisibleProjects = useCallback(
    (): Project[] => projects.filter((p) => canViewProjectHelper(p, viewer, isSiteAdmin)),
    [isSiteAdmin, projects, viewer],
  );

  const getVisibleThreads = useCallback(
    (): Thread[] =>
      threads.filter((t) =>
        getThreadAccessHelper(t, getProject(t.projectId), viewer, isSiteAdmin).canRead,
      ),
    [getProject, isSiteAdmin, threads, viewer],
  );

  const getUnreadCountForThread = useCallback(
    (thread: Thread, viewerAddr?: string): number => {
      const targetViewer = viewerAddr ?? viewer;
      const proj = getProject(thread.projectId);
      if (!getThreadAccessHelper(thread, proj, targetViewer, isSiteAdmin).canRead) return 0;
      let count = 0;
      for (const item of thread.items) {
        if (
          item.type === 'post' &&
          item.author !== targetViewer &&
          item.unreadFor?.includes(targetViewer)
        ) {
          count += 1;
        }
      }
      return count;
    },
    [getProject, isSiteAdmin, viewer],
  );

  const getUnhandledMentionsForViewer = useCallback(
    (viewerAddr?: string): { thread: Thread; post: ThreadPostItem }[] => {
      const targetViewer = viewerAddr ?? viewer;
      const results: { thread: Thread; post: ThreadPostItem }[] = [];
      for (const thread of threads) {
        const proj = getProject(thread.projectId);
        if (!getThreadAccessHelper(thread, proj, targetViewer, isSiteAdmin).canRead) continue;
        for (const item of thread.items) {
          if (
            item.type === 'post' &&
            item.author !== targetViewer &&
            item.unhandledMentionFor?.includes(targetViewer)
          ) {
            results.push({ thread, post: item });
          }
        }
      }
      results.sort(
        (a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'),
      );
      return results;
    },
    [getProject, isSiteAdmin, threads, viewer],
  );

  const getSubscribedUpdatesForViewer = useCallback(
    (viewerAddr?: string): { thread: Thread; unreadCount: number }[] => {
      const targetViewer = viewerAddr ?? viewer;
      const results: { thread: Thread; unreadCount: number }[] = [];
      for (const thread of threads) {
        const proj = getProject(thread.projectId);
        if (!getThreadAccessHelper(thread, proj, targetViewer, isSiteAdmin).canRead) continue;
        const isSub = thread.participants.some((p) => p.address === targetViewer && p.subscribed);
        if (!isSub) continue;
        const unreadCount = getUnreadCountForThread(thread, targetViewer);
        if (unreadCount > 0) {
          results.push({ thread, unreadCount });
        }
      }
      results.sort(
        (a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'),
      );
      return results;
    },
    [getProject, getUnreadCountForThread, threads, viewer],
  );

  const getDashboardActionableCount = useCallback(
    (viewerAddr?: string): number =>
      getVisiblePendingMailHolds(viewerAddr).length +
      getUnhandledMentionsForViewer(viewerAddr).length +
      getSubscribedUpdatesForViewer(viewerAddr).length,
    [getSubscribedUpdatesForViewer, getUnhandledMentionsForViewer, getVisiblePendingMailHolds],
  );

  const computeThreadWakePlan = useCallback(
    (thread: Thread, draftText: string): WakePlan =>
      computeWakePlan(thread, draftText, viewer, identities, skippedWakeByThread[thread.id]),
    [identities, skippedWakeByThread, viewer],
  );

  const getThreadWorkspaceSlug = useCallback(
    (thread: Thread): string => getThreadWorkspaceSlugHelper(thread),
    [],
  );

  // Navigation & UI state actions
  const setTheme = useCallback((nextTheme: ThemeMode) => {
    setThemeState(nextTheme);
    if (backendConnectedRef.current) {
      void apiUpdatePreferences({ theme: nextTheme }).catch(() => {});
    }
  }, []);

  const openDashboard = useCallback(() => {
    userNavigatedRef.current = true;
    setCenterView('dashboard');
    setActiveProjectId(null);
  }, []);

  const openGlobalWiki = useCallback(() => {
    userNavigatedRef.current = true;
    setCenterView('wiki');
    setActiveProjectId(null);
    setWikiDraftMode('view');
  }, []);

  const openCronjobsPage = useCallback(() => {
    userNavigatedRef.current = true;
    setCenterView('cronjobs');
    setActiveProjectId(null);
  }, []);

  const openCronjobModal = useCallback(
    (options?: {
      editJob?: Cronjob | null;
      defaultKind?: CronjobTriggerKind;
      defaultThreadId?: string | null;
    }) => {
      setCronjobModalState({
        open: true,
        editJob: options?.editJob ?? null,
        defaultKind: options?.defaultKind ?? 'cron',
        defaultThreadId: options?.defaultThreadId ?? null,
      });
    },
    [],
  );

  const closeCronjobModal = useCallback(() => {
    setCronjobModalState({ open: false });
  }, []);

  const createCronjob = useCallback(
    async (input: CronjobInput): Promise<{ job?: Cronjob; error?: string }> => {
      try {
        const job = await apiCreateCronjob(input);
        setCronjobs((prev) => {
          const exists = prev.some((j) => j.id === job.id);
          return exists ? prev.map((j) => (j.id === job.id ? job : j)) : [job, ...prev];
        });
        return { job };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const updateCronjob = useCallback(
    async (jobId: string, patch: CronjobPatch): Promise<{ job?: Cronjob; error?: string }> => {
      try {
        const job = await apiUpdateCronjob(jobId, patch);
        setCronjobs((prev) => prev.map((j) => (j.id === job.id ? job : j)));
        return { job };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const deleteCronjob = useCallback(
    async (jobId: string): Promise<{ deleted?: boolean; error?: string }> => {
      try {
        await apiDeleteCronjob(jobId);
        setCronjobs((prev) => prev.filter((j) => j.id !== jobId));
        return { deleted: true };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const runCronjobNow = useCallback(
    async (
      jobId: string,
      forcePrompt = false,
    ): Promise<{ job?: Cronjob; run?: CronjobRun; error?: string }> => {
      try {
        const res = await apiRunCronjobNow(jobId, forcePrompt);
        setCronjobs((prev) => prev.map((j) => (j.id === res.job.id ? res.job : j)));
        return { job: res.job, run: res.run };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const fetchCronjobRuns = useCallback(
    async (jobId: string): Promise<{ runs?: CronjobRun[]; error?: string }> => {
      try {
        const detail = await apiFetchCronjobDetail(jobId);
        setCronjobs((prev) => prev.map((j) => (j.id === detail.job.id ? detail.job : j)));
        return { runs: detail.runs };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const createUserSecret = useCallback(
    async (input: CreateUserSecretInput): Promise<{ secret?: UserSecret; error?: string }> => {
      try {
        const secret = await apiCreateUserSecret(input);
        setSecrets((prev) => {
          const exists = prev.some((s) => s.id === secret.id);
          const next = exists
            ? prev.map((s) => (s.id === secret.id ? secret : s))
            : [...prev, secret];
          return [...next].sort((a, b) => a.name.localeCompare(b.name));
        });
        return { secret };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const updateUserSecret = useCallback(
    async (
      secretId: string,
      patch: UpdateUserSecretInput,
    ): Promise<{ secret?: UserSecret; error?: string }> => {
      try {
        const secret = await apiUpdateUserSecret(secretId, patch);
        setSecrets((prev) =>
          [...prev.map((s) => (s.id === secret.id ? secret : s))].sort((a, b) =>
            a.name.localeCompare(b.name),
          ),
        );
        return { secret };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const deleteUserSecret = useCallback(
    async (secretId: string): Promise<{ deleted?: boolean; error?: string }> => {
      try {
        await apiDeleteUserSecret(secretId);
        setSecrets((prev) => prev.filter((s) => s.id !== secretId));
        return { deleted: true };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const fetchUserSecretAccesses = useCallback(
    async (secretId: string): Promise<{ detail?: SecretAccessDetail; error?: string }> => {
      try {
        const detail = await apiFetchUserSecretAccesses(secretId);
        return { detail };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const mintSecretLeases = useCallback(
    async (
      input: MintSecretLeasesInput,
    ): Promise<{ leases?: MintedSecretLease[]; error?: string }> => {
      try {
        const leases = await apiMintSecretLeases(input);
        recordMintedSecretLeases(leases);
        void apiFetchUserSecrets()
          .then((list) => {
            if (Array.isArray(list)) setSecrets(list);
          })
          .catch(() => {});
        return { leases };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const revokeSecretLease = useCallback(
    async (leaseId: string): Promise<{ lease?: SecretLease; error?: string }> => {
      try {
        const lease = await apiRevokeSecretLease(leaseId);
        void apiFetchUserSecrets()
          .then((list) => {
            if (Array.isArray(list)) setSecrets(list);
          })
          .catch(() => {});
        return { lease };
      } catch (err) {
        return { error: err instanceof Error ? err.message : String(err) };
      }
    },
    [],
  );

  const openUserSettings = useCallback((section: SettingsSection = 'general') => {
    userNavigatedRef.current = true;
    setSettingsSection(section);
    setCenterView('settings');
    setActiveProjectId(null);
  }, []);

  const closeSpawnAgentModal = useCallback(() => {
    setSpawnAgentModalOpen(false);
    setSpawnAgentOriginThreadId(null);
  }, []);

  const spawnAgent = useCallback(
    async (input: SpawnAgentInput): Promise<{ identity?: Identity; error?: string }> => {
      const worker = workerResources.find((w) => w.address === input.workerAddress);
      if (!worker) {
        return { error: '请选择一个可用的 Worker 资源' };
      }

      const rawName = input.name?.trim() ?? '';
      if (rawName) {
        if (!/^[A-Za-z0-9._-]+$/.test(rawName)) {
          return { error: '名称只能包含字母、数字、点、下划线或连字符' };
        }
        const duplicate = identities.some(
          (id) =>
            id.site === worker.site &&
            parseIdentityAddress(id.address).name.toLowerCase() === rawName.toLowerCase(),
        );
        if (duplicate) {
          return { error: `站点 ${worker.site} 上已存在同名身份 "${rawName}"（含已归档智能体）` };
        }
      }

      try {
        const created = await apiSpawnStudioAgent(input);
        setIdentities((prev) =>
          prev.some((i) => i.address === created.address)
            ? prev.map((i) => (i.address === created.address ? created : i))
            : [...prev, created],
        );
        void refreshBootstrapFromBackend();
        return { identity: created };
      } catch (err) {
        const message =
          err instanceof ApiError
            ? err.message
            : err instanceof Error
              ? err.message
              : '创建智能体失败';
        return { error: message };
      }
    },
    [identities, refreshBootstrapFromBackend, workerResources],
  );

  const spawnAndOpenAgentProfile = useCallback(
    async (
      anchorEl?: HTMLElement | null,
      options?: {
        originThreadId?: string | null;
        onSpawned?: (identity: Identity) => void;
      },
    ): Promise<{ identity?: Identity; error?: string }> => {
      const rawRect = anchorEl?.getBoundingClientRect();
      const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
      const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
      const anchorRect =
        rawRect && (rawRect.width > 0 || rawRect.height > 0)
          ? {
              left: rawRect.left,
              right: rawRect.right,
              top: rawRect.top,
              bottom: rawRect.bottom,
              width: rawRect.width,
              height: rawRect.height,
            }
          : {
              left: Math.round(vw / 2 - 120),
              right: Math.round(vw / 2 + 120),
              top: Math.round(vh / 2 - 160),
              bottom: Math.round(vh / 2 - 120),
              width: 240,
              height: 40,
            };

      const firstWorker = workerResources[0];
      if (!firstWorker) {
        return { error: '请选择一个可用的 Worker 资源' };
      }

      const res = await spawnAgent({
        workerAddress: firstWorker.address,
        originThreadId: options?.originThreadId ?? undefined,
      });
      if (res.identity) {
        options?.onSpawned?.(res.identity);
        setIdentityPopoverState({ address: res.identity.address, anchorRect });
      }
      return res;
    },
    [spawnAgent, workerResources],
  );

  const openSpawnAgentModal = useCallback(
    (originThreadId?: string | null) => {
      void spawnAndOpenAgentProfile(null, { originThreadId: originThreadId ?? null });
    },
    [spawnAndOpenAgentProfile],
  );

  const updateAgent = useCallback(
    async (
      address: string,
      input: UpdateAgentInput,
    ): Promise<{ identity?: Identity; error?: string }> => {
      const target = identities.find((id) => id.address === address);
      if (!target) {
        return { error: `未找到智能体 ${address}` };
      }

      const rawName = input.name?.trim();
      if (rawName) {
        if (!/^[A-Za-z0-9._-]+$/.test(rawName)) {
          return { error: '名称只能包含字母、数字、点、下划线或连字符' };
        }
        const duplicate = identities.some(
          (id) =>
            id.address !== target.address &&
            id.site === target.site &&
            parseIdentityAddress(id.address).name.toLowerCase() === rawName.toLowerCase(),
        );
        if (duplicate) {
          return { error: `站点 ${target.site} 上已存在同名身份 "${rawName}"（含已归档智能体）` };
        }
      }

      const applyIdentityUpdate = (updated: Identity) => {
        setIdentities((prev) =>
          prev.map((id) => (id.address === address || id.address === updated.address ? updated : id)),
        );
        if (updated.address !== address) {
          setThreads((prev) =>
            prev.map((t) => ({
              ...t,
              summaryAgent: t.summaryAgent === address ? updated.address : t.summaryAgent,
              participants: t.participants.map((p) =>
                p.address === address ? { ...p, address: updated.address } : p,
              ),
              items: t.items.map((item) => {
                if (item.type === 'run' && item.agent === address) {
                  return { ...item, agent: updated.address };
                }
                if (item.type === 'post' && item.author === address) {
                  return { ...item, author: updated.address };
                }
                return item;
              }),
            })),
          );
          setComposerDraftByThread((prev) => {
            const next: Record<string, string> = {};
            for (const [tid, draftText] of Object.entries(prev)) {
              next[tid] = replaceAgentMentionHandles(draftText, address, updated.address);
            }
            return next;
          });
          setIdentityPopoverState((prev) =>
            prev && prev.address === address ? { ...prev, address: updated.address } : prev,
          );
          setLastAgentRename((prev) => ({
            fromAddress: address,
            toAddress: updated.address,
            seq: (prev?.seq ?? 0) + 1,
          }));
        }
      };

      const { workerAddress: _omitWorkerAddress, ...safeInput } = input as UpdateAgentInput & {
        workerAddress?: string;
      };

      try {
        const updated = await apiUpdateStudioAgent(address, safeInput);
        applyIdentityUpdate(updated);
        void refreshBootstrapFromBackend();
        return { identity: updated };
      } catch (err) {
        const message =
          err instanceof ApiError
            ? err.message
            : err instanceof Error
              ? err.message
              : '更新智能体失败';
        return { error: message };
      }
    },
    [identities, refreshBootstrapFromBackend],
  );

  const archiveAgent = useCallback((address: string) => {
    const archivedAt = nowTime();
    setIdentities((prev) =>
      prev.map((id) =>
        id.address === address
          ? { ...id, status: 'archived', archived: true, archivedAt }
          : id,
      ),
    );
    if (backendConnectedRef.current) {
      void apiArchiveStudioAgent(address)
        .then((updated) => {
          if (!updated?.address) return;
          setIdentities((prev) =>
            prev.map((id) => (id.address === updated.address ? updated : id)),
          );
        })
        .catch(() => {});
    }
  }, []);

  const openProjectDashboard = useCallback(
    (projectId: string) => {
      if (isUncategorizedProjectId(projectId)) {
        userNavigatedRef.current = true;
        setActiveProjectId(UNCATEGORIZED_PROJECT_ID);
        setWikiDraftMode('view');
        setCenterView('project');
        return;
      }
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canViewProjectHelper(proj, viewer, isSiteAdmin)) return;
      userNavigatedRef.current = true;
      setActiveProjectId(projectId);
      setWikiDraftMode('view');
      setCenterView('project');
    },
    [isSiteAdmin, projects, viewer],
  );

  const openProjectWiki = useCallback(
    (projectId: string, slug?: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canViewProjectHelper(proj, viewer, isSiteAdmin)) return;
      userNavigatedRef.current = true;
      setActiveProjectId(projectId);
      if (slug) {
        setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: slug }));
      }
      setWikiDraftMode('view');
      setCenterView('project-wiki');
    },
    [isSiteAdmin, projects, viewer],
  );

  const openThread = useCallback(
    (threadId: string, scrollToSeq?: number) => {
      const target = threads.find((t) => t.id === threadId);
      if (!target) return;
      const proj = getProject(target.projectId);
      if (!getThreadAccessHelper(target, proj, viewer, isSiteAdmin).canRead) return;

      userNavigatedRef.current = true;
      setActiveThreadId(threadId);
      setCenterView('thread');
      setActiveProjectId(null);

      if (threadId !== activeThreadId || scrollToSeq === undefined) {
        setThreadFocusSeqState(null);
      }

      if (scrollToSeq !== undefined) {
        scrollNonceRef.current += 1;
        setScrollTargetSeq({ seq: scrollToSeq, nonce: scrollNonceRef.current });
      } else {
        setScrollTargetSeq(null);
      }

      setThreads((prev) =>
        prev.map((t) =>
          t.id === threadId ? { ...t, items: markPostsReadForViewer(t.items, viewer) } : t,
        ),
      );

      if (backendConnectedRef.current) {
        const upToSeq = getMaxSeq(target.items);
        void apiMarkThreadRead(threadId, upToSeq).catch(() => {});
        if (rightPanelOpen && rightPanelMode === 'editor') {
          void loadThreadWorkspace(threadId);
        }
      }
    },
    [
      activeThreadId,
      getProject,
      isSiteAdmin,
      loadThreadWorkspace,
      rightPanelMode,
      rightPanelOpen,
      threads,
      viewer,
    ],
  );

  const setThreadFocusSeq = useCallback(
    (seq: number | null, options?: { replace?: boolean }) => {
      userNavigatedRef.current = true;
      replaceNextFocusRef.current = Boolean(options?.replace);
      setThreadFocusSeqState(seq);
    },
    [],
  );

  const setSidebarSearch = useCallback((query: string) => {
    setSidebarSearchState(query);
  }, []);

  const setSidebarFilter = useCallback((filter: SidebarThreadFilter) => {
    setSidebarFilterState(filter);
  }, []);

  const setTimelineFilter = useCallback((filter: TimelineFilter) => {
    setTimelineFilterState(filter);
  }, []);

  const setIdentityPopover = useCallback((popover: IdentityPopoverState) => {
    setIdentityPopoverState(popover);
  }, []);

  const setDirectoryOpen = useCallback((open: boolean) => {
    setDirectoryOpenState(open);
  }, []);

  const openNewThreadModal = useCallback((defaultProjectId?: string | null) => {
    setNewThreadDefaultProjectId(defaultProjectId ?? null);
    setNewThreadModalOpen(true);
  }, []);

  const closeNewThreadModal = useCallback(() => {
    setNewThreadModalOpen(false);
  }, []);

  const saveThreadDraft = useCallback(
    (input: {
      id?: string | null;
      title: string;
      prompt: string;
      projectId: string | null;
      summaryAgent: string | null;
    }): string => {
      const existingId = input.id || userThreadDraftsByViewer[viewer]?.[0]?.id || null;
      const id = existingId || `draft-${shortHex(6)}`;
      const draft: NewThreadDraft = {
        id,
        title: input.title,
        prompt: input.prompt,
        projectId: input.projectId,
        summaryAgent: input.summaryAgent,
        updatedAt: nowTime(),
      };
      setUserThreadDraftsByViewer((prev) => ({
        ...prev,
        [viewer]: upsertThreadDraftHelper(prev[viewer] ?? [], draft),
      }));
      if (backendConnectedRef.current) {
        const payload = {
          title: input.title,
          prompt: input.prompt,
          projectId: input.projectId,
          summaryAgent: input.summaryAgent,
        };
        const req = existingId
          ? apiUpdateThreadDraft(existingId, payload)
          : apiCreateThreadDraft(payload);
        void req
          .then((srv) => {
            if (!srv?.id) return;
            setUserThreadDraftsByViewer((prev) => ({
              ...prev,
              [viewer]: upsertThreadDraftHelper(prev[viewer] ?? [], srv),
            }));
          })
          .catch(() => {});
      }
      return id;
    },
    [userThreadDraftsByViewer, viewer],
  );

  const deleteThreadDraft = useCallback(
    (draftId?: string) => {
      const existingIds = (userThreadDraftsByViewer[viewer] ?? []).map((d) => d.id);
      const targets = draftId
        ? Array.from(new Set([draftId, ...existingIds]))
        : existingIds;
      setUserThreadDraftsByViewer((prev) => ({
        ...prev,
        [viewer]: deleteThreadDraftHelper(prev[viewer] ?? [], draftId),
      }));
      if (backendConnectedRef.current) {
        for (const tid of targets) {
          void apiDeleteThreadDraft(tid).catch(() => {});
        }
      }
    },
    [userThreadDraftsByViewer, viewer],
  );

  const setNewProjectModalOpen = useCallback((open: boolean) => {
    setNewProjectModalOpenState(open);
  }, []);

  const selectThreadRun = useCallback((threadId: string, runId: string | null) => {
    setSelectedRunIdByThread((prev) => ({ ...prev, [threadId]: runId }));
  }, []);

  const openRunInspector = useCallback(
    (runId: string, threadId?: string) => {
      const targetThreadId =
        threadId ??
        threads.find((t) =>
          t.items.some((item) => item.type === 'run' && (item.runId === runId || item.id === runId)),
        )?.id ??
        activeThreadId;
      if (targetThreadId) {
        setSelectedRunIdByThread((prev) => ({ ...prev, [targetThreadId]: runId }));
      }
      setRightPanelOpen(true);
      setRightPanelMode('runs');
    },
    [activeThreadId, threads],
  );

  // Dashboard & notification triage
  const markMentionHandled = useCallback(
    (threadId: string, postSeq: number) => {
      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          return {
            ...t,
            items: t.items.map((item) => {
              if (item.type !== 'post' || item.seq !== postSeq || !item.unhandledMentionFor) {
                return item;
              }
              return {
                ...item,
                unhandledMentionFor: item.unhandledMentionFor.filter((addr) => addr !== viewer),
              };
            }),
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiMarkMentionHandled(threadId, postSeq).catch(() => {});
      }
    },
    [viewer],
  );

  const markAllMentionsHandled = useCallback(() => {
    const watermarks: Record<string, number> = {};
    for (const t of threads) {
      const proj = t.projectId ? projects.find((p) => p.id === t.projectId) ?? null : null;
      if (getThreadAccessHelper(t, proj, viewer, isSiteAdmin).canRead) {
        watermarks[t.id] = getMaxSeq(t.items);
      }
    }
    setThreads((prev) =>
      prev.map((t) => {
        const proj = t.projectId ? projects.find((p) => p.id === t.projectId) ?? null : null;
        if (!getThreadAccessHelper(t, proj, viewer, isSiteAdmin).canRead) return t;
        return {
          ...t,
          items: t.items.map((item) => {
            if (item.type !== 'post' || !item.unhandledMentionFor?.includes(viewer)) {
              return item;
            }
            return {
              ...item,
              unhandledMentionFor: item.unhandledMentionFor.filter((addr) => addr !== viewer),
            };
          }),
        };
      }),
    );
    if (backendConnectedRef.current) {
      void apiHandleAllMentions(watermarks).catch(() => {});
    }
  }, [isSiteAdmin, projects, threads, viewer]);

  const markThreadRead = useCallback(
    (threadId: string) => {
      const target = threads.find((t) => t.id === threadId);
      const upToSeq = target ? getMaxSeq(target.items) : undefined;
      setThreads((prev) =>
        prev.map((t) =>
          t.id === threadId ? { ...t, items: markPostsReadForViewer(t.items, viewer) } : t,
        ),
      );
      if (backendConnectedRef.current) {
        void apiMarkThreadRead(threadId, upToSeq).catch(() => {});
      }
    },
    [threads, viewer],
  );

  const markAllThreadsRead = useCallback(() => {
    const watermarks: Record<string, number> = {};
    for (const t of threads) {
      const proj = t.projectId ? projects.find((p) => p.id === t.projectId) ?? null : null;
      if (getThreadAccessHelper(t, proj, viewer, isSiteAdmin).canRead) {
        watermarks[t.id] = getMaxSeq(t.items);
      }
    }
    setThreads((prev) =>
      prev.map((t) => {
        const proj = t.projectId ? projects.find((p) => p.id === t.projectId) ?? null : null;
        if (!getThreadAccessHelper(t, proj, viewer, isSiteAdmin).canRead) return t;
        return {
          ...t,
          items: markPostsReadForViewer(t.items, viewer),
        };
      }),
    );
    if (backendConnectedRef.current) {
      void apiMarkAllRead(watermarks).catch(() => {});
    }
  }, [isSiteAdmin, projects, threads, viewer]);

  // Projects & permissions
  const createProject = useCallback(
    (input: {
      name: string;
      description: string;
      icon?: ProjectIconKey;
      color?: ProjectColorKey | null;
      initialMembers?: { address: string; permission: ProjectPermission }[];
    }): string | null => {
      const id = `proj-${shortHex(5)}`;
      const createdAt = nowTime();
      const seen = new Set<string>([viewer]);
      const members = (input.initialMembers ?? [])
        .filter((m) => {
          if (!m.address || seen.has(m.address)) return false;
          seen.add(m.address);
          return true;
        })
        .map((m) => ({
          address: m.address,
          permission: m.permission,
          addedAt: createdAt,
        }));

      const newProj: Project = {
        id,
        name: input.name.trim() || '未命名项目',
        description:
          input.description.trim() || `由 ${formatMentionHandle(viewer)} 管理的共享协作工作区`,
        ...(input.icon ? { icon: input.icon } : {}),
        ...(input.color ? { color: input.color } : {}),
        status: 'active',
        creator: viewer,
        createdAt,
        members,
      };

      setProjects((prev) => [newProj, ...prev]);
      setWikiByProject((prev) => ({
        ...prev,
        [id]: [
          {
            slug: 'home',
            group: '概览与入门',
            title: `${newProj.name} · Wiki 首页`,
            body: `# ${newProj.name}\n\n${newProj.description}\n\n- 管理员：${formatMentionHandle(viewer)}\n`,
            updatedAt: createdAt,
            updatedBy: viewer,
          },
        ],
      }));
      userNavigatedRef.current = true;
      setActiveProjectId(id);
      setCenterView('project');
      setNewProjectModalOpenState(false);

      if (backendConnectedRef.current) {
        void apiCreateProject({
          name: newProj.name,
          description: newProj.description,
          ...(input.icon ? { icon: input.icon } : {}),
          ...(input.color ? { color: input.color } : {}),
          initialMembers: members.map((m) => ({
            address: m.address,
            permission: m.permission,
          })),
        })
          .then((res) => {
            if (!res?.project) return;
            const srvProj = res.project;
            setProjects((prev) => prev.map((p) => (p.id === id ? srvProj : p)));
            if (res.wiki) {
              setWikiByProject((prev) => {
                const next = { ...prev };
                if (id !== srvProj.id) {
                  delete next[id];
                }
                next[srvProj.id] = res.wiki!;
                return next;
              });
            }
            if (id !== srvProj.id) {
              optimisticSwapRef.current = true;
            }
            setActiveProjectId((cur) => (cur === id ? srvProj.id : cur));
          })
          .catch(() => {});
      }

      return id;
    },
    [viewer],
  );

  const renameProject = useCallback(
    (projectId: string, name: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      const cleanName = name.trim();
      if (!cleanName || cleanName === proj.name) return;
      setProjects((prev) =>
        prev.map((p) => (p.id === projectId ? { ...p, name: cleanName } : p)),
      );
      if (backendConnectedRef.current) {
        void apiUpdateProject(projectId, { name: cleanName })
          .then((srvProj) => {
            if (srvProj?.id) {
              setProjects((prev) => prev.map((p) => (p.id === projectId ? srvProj : p)));
            }
          })
          .catch(() => {
            void refreshBootstrapFromBackend();
          });
      }
    },
    [isSiteAdmin, projects, refreshBootstrapFromBackend, viewer],
  );

  const updateProjectStyle = useCallback(
    (
      projectId: string,
      patch: { icon?: ProjectIconKey; color?: ProjectColorKey | null },
    ) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      setProjects((prev) => updateProjectStyleHelper(prev, projectId, patch));
      if (backendConnectedRef.current) {
        void apiUpdateProject(projectId, patch)
          .then((srvProj) => {
            if (srvProj?.id) {
              setProjects((prev) => prev.map((p) => (p.id === projectId ? srvProj : p)));
            }
          })
          .catch(() => {
            void refreshBootstrapFromBackend();
          });
      }
    },
    [isSiteAdmin, projects, refreshBootstrapFromBackend, viewer],
  );

  const deleteProject = useCallback(
    (projectId: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canDeleteProjectHelper(proj, viewer, isSiteAdmin)) return;
      const next = deleteProjectFromStateHelper(
        projects,
        threads,
        userThreadDraftsByViewer[viewer] ?? [],
        projectId,
      );
      setProjects(next.projects);
      setThreads(next.threads);
      setUserThreadDraftsByViewer((prev) => ({
        ...prev,
        [viewer]: next.drafts,
      }));
      setWikiByProject((prev) => {
        const copy = { ...prev };
        delete copy[projectId];
        return copy;
      });
      if ((centerView === 'project' || centerView === 'project-wiki') && activeProjectId === projectId) {
        userNavigatedRef.current = true;
        setActiveProjectId(UNCATEGORIZED_PROJECT_ID);
        setWikiDraftMode('view');
        setCenterView('project');
      }
      if (backendConnectedRef.current) {
        void apiDeleteProject(projectId).catch(() => {
          void refreshBootstrapFromBackend();
        });
      }
    },
    [
      activeProjectId,
      centerView,
      isSiteAdmin,
      projects,
      refreshBootstrapFromBackend,
      threads,
      userThreadDraftsByViewer,
      viewer,
    ],
  );

  const toggleProjectFolderCollapsed = useCallback(
    (projectId: string) => {
      setCollapsedProjectsByViewer((prev) => ({
        ...prev,
        [viewer]: toggleProjectFolderCollapsedHelper(prev[viewer] ?? {}, projectId),
      }));
    },
    [viewer],
  );

  const addProjectMember = useCallback(
    (projectId: string, address: string, permission: ProjectPermission) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      if (!address || address === proj.creator) return;
      if (!identities.some((i) => i.address === address)) return;

      const addedAt = nowTime();
      setProjects((prev) =>
        prev.map((p) => {
          if (p.id !== projectId) return p;
          const exists = p.members.some((m) => m.address === address);
          const nextMembers = exists
            ? p.members.map((m) => (m.address === address ? { ...m, permission } : m))
            : [...p.members, { address, permission, addedAt }];
          return { ...p, members: nextMembers };
        }),
      );
      setThreads((prev) =>
        prev.map((t) =>
          t.projectId === projectId
            ? {
                ...t,
                items: [
                  ...t.items,
                  makeEventItem(
                    viewer,
                    `授予 ${formatMentionHandle(address)} 在 ${proj.name} 中的${
                      permission === 'admin'
                        ? '管理员'
                        : permission === 'talk'
                          ? '可发言'
                          : '只读'
                    }权限`,
                  ),
                ],
              }
            : t,
        ),
      );

      if (backendConnectedRef.current) {
        void apiAddProjectMember(projectId, { address, permission })
          .then((srvProj) => {
            if (srvProj?.id) {
              setProjects((prev) => prev.map((p) => (p.id === projectId ? srvProj : p)));
            }
          })
          .catch(() => {});
      }
    },
    [identities, isSiteAdmin, projects, viewer],
  );

  const updateProjectMemberPermission = useCallback(
    (projectId: string, address: string, permission: ProjectPermission) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      if (!proj.members.some((m) => m.address === address)) return;

      setProjects((prev) =>
        prev.map((p) =>
          p.id === projectId
            ? {
                ...p,
                members: p.members.map((m) =>
                  m.address === address ? { ...m, permission } : m,
                ),
              }
            : p,
        ),
      );
      setThreads((prev) =>
        prev.map((t) =>
          t.projectId === projectId
            ? {
                ...t,
                items: [
                  ...t.items,
                  makeEventItem(
                    viewer,
                    `将 ${formatMentionHandle(address)} 的项目权限更新为${
                      permission === 'admin'
                        ? '管理员'
                        : permission === 'talk'
                          ? '可发言'
                          : '只读'
                    }`,
                  ),
                ],
              }
            : t,
        ),
      );

      if (backendConnectedRef.current) {
        void apiUpdateProjectMember(projectId, address, { permission })
          .then((srvProj) => {
            if (srvProj?.id) {
              setProjects((prev) => prev.map((p) => (p.id === projectId ? srvProj : p)));
            }
          })
          .catch(() => {});
      }
    },
    [isSiteAdmin, projects, viewer],
  );

  const removeProjectMember = useCallback(
    (projectId: string, address: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      if (address === proj.creator || !proj.members.some((m) => m.address === address)) return;

      setProjects((prev) =>
        prev.map((p) =>
          p.id === projectId
            ? { ...p, members: p.members.filter((m) => m.address !== address) }
            : p,
        ),
      );
      setThreads((prev) =>
        prev.map((t) =>
          t.projectId === projectId
            ? {
                ...t,
                items: [
                  ...t.items,
                  makeEventItem(viewer, `将 ${formatMentionHandle(address)} 移出项目 ${proj.name}`),
                ],
              }
            : t,
        ),
      );

      if (backendConnectedRef.current) {
        void apiRemoveProjectMember(projectId, address).catch(() => {});
      }
    },
    [isSiteAdmin, projects, viewer],
  );

  const updateProjectDescription = useCallback(
    (projectId: string, description: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      const clean = description.trim();
      setProjects((prev) =>
        prev.map((p) => (p.id === projectId ? { ...p, description: clean } : p)),
      );
      if (backendConnectedRef.current) {
        void apiUpdateProject(projectId, { description: clean }).catch(() => {});
      }
    },
    [isSiteAdmin, projects, viewer],
  );

  const selectProjectWikiPage = useCallback((projectId: string, slug: string) => {
    setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: slug }));
    setWikiDraftMode('view');
  }, []);

  const startNewWikiPage = useCallback(
    (projectId: string, defaultGroup?: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj) return;
      const canEdit =
        proj.creator === viewer ||
        proj.members.some(
          (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
        );
      if (!canEdit) return;
      const pages = wikiByProject[projectId] ?? [];
      setWikiDraftGroup(defaultGroup?.trim() || pages[0]?.group || '概览与规范');
      setWikiDraftTitle('');
      setWikiDraftBody('# ');
      setWikiDraftMode('new');
    },
    [projects, viewer, wikiByProject],
  );

  const startEditWikiPage = useCallback(
    (projectId: string, slug?: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj) return;
      const canEdit =
        proj.creator === viewer ||
        proj.members.some(
          (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
        );
      if (!canEdit) return;
      const pages = wikiByProject[projectId] ?? [];
      const targetSlug = slug ?? activeWikiSlugByProject[projectId] ?? pages[0]?.slug;
      const targetPage = pages.find((p) => p.slug === targetSlug) ?? pages[0];
      if (!targetPage) return;
      setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: targetPage.slug }));
      setWikiDraftGroup(targetPage.group || '概览与规范');
      setWikiDraftTitle(targetPage.title);
      setWikiDraftBody(prettifyComposerText(targetPage.body));
      setWikiDraftMode('edit');
    },
    [activeWikiSlugByProject, projects, viewer, wikiByProject],
  );

  const updateWikiDraft = useCallback(
    (patch: Partial<{ group: string; title: string; body: string }>) => {
      if (patch.group !== undefined) setWikiDraftGroup(patch.group);
      if (patch.title !== undefined) setWikiDraftTitle(patch.title);
      if (patch.body !== undefined) setWikiDraftBody(prettifyComposerText(patch.body));
    },
    [],
  );

  const cancelWikiPageEdit = useCallback(() => {
    setWikiDraftMode('view');
  }, []);

  const saveProjectWikiPage = useCallback(
    (
      projectId: string,
      input: { originalSlug?: string; group?: string; title: string; body: string },
    ): string | null => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj) return null;
      const canEdit =
        proj.creator === viewer ||
        proj.members.some(
          (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
        );
      if (!canEdit) return null;

      const group = input.group?.trim() || '概览与规范';
      const title = input.title.trim() || '未命名 Wiki 页面';
      const body = input.body;
      const updatedAt = nowTime();
      const existing = wikiByProject[projectId] ?? [];

      let targetSlug = input.originalSlug;
      if (!targetSlug) {
        const asciiBase = title
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, '-')
          .replace(/^-+|-+$/g, '');
        let candidate = asciiBase || `page-${shortHex(4)}`;
        if (existing.some((p) => p.slug === candidate)) {
          candidate = `${candidate}-${shortHex(3)}`;
        }
        targetSlug = candidate;
      }

      const finalSlug = targetSlug;
      setWikiByProject((prev) => {
        const list = prev[projectId] ?? [];
        const hasPage = list.some((p) => p.slug === finalSlug);
        const nextList = hasPage
          ? list.map((p) =>
              p.slug === finalSlug
                ? { ...p, group, title, body, updatedAt, updatedBy: viewer }
                : p,
            )
          : [...list, { slug: finalSlug, group, title, body, updatedAt, updatedBy: viewer }];
        return { ...prev, [projectId]: nextList };
      });
      setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: finalSlug }));
      setWikiDraftMode('view');

      if (backendConnectedRef.current) {
        const req = input.originalSlug
          ? apiUpsertWikiPage(projectId, finalSlug, { group, title, body })
          : apiCreateWikiPage(projectId, { slug: finalSlug, group, title, body });
        void req
          .then((srvPage) => {
            if (!srvPage?.slug) return;
            setWikiByProject((prev) => {
              const list = prev[projectId] ?? [];
              const replaced = list.some((p) => p.slug === finalSlug)
                ? list.map((p) => (p.slug === finalSlug ? srvPage : p))
                : [...list, srvPage];
              return { ...prev, [projectId]: replaced };
            });
            setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: srvPage.slug }));
          })
          .catch(() => {});
      }

      return finalSlug;
    },
    [projects, viewer, wikiByProject],
  );

  const deleteProjectWikiPage = useCallback(
    (projectId: string, slug: string) => {
      const proj = projects.find((p) => p.id === projectId);
      if (!proj || !canManageProjectHelper(proj, viewer, isSiteAdmin)) return;
      const list = wikiByProject[projectId] ?? [];
      if (list.length <= 1) return;
      const nextList = list.filter((p) => p.slug !== slug);
      setWikiByProject((prev) => ({ ...prev, [projectId]: nextList }));
      setActiveWikiSlugByProject((prev) => ({
        ...prev,
        [projectId]: nextList[0]?.slug ?? 'home',
      }));
      if (backendConnectedRef.current) {
        void apiDeleteWikiPage(projectId, slug).catch(() => {});
      }
    },
    [isSiteAdmin, projects, viewer, wikiByProject],
  );

  const moveThreadToProject = useCallback(
    (threadId: string, projectId: string | null) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread) return;
      const curProj = getProject(thread.projectId);
      if (!getThreadAccessHelper(thread, curProj, viewer, isSiteAdmin).canTalk) return;

      const nextProj = getProject(projectId);
      if (projectId !== null) {
        if (!nextProj) return;
        const canTalkTarget =
          isSiteAdmin ||
          sameIdentity(nextProj.creator, viewer) ||
          nextProj.members.some(
            (m) =>
              sameIdentity(m.address, viewer) &&
              (m.permission === 'talk' || m.permission === 'admin'),
          );
        if (!canTalkTarget) return;
      }

      if (thread.projectId === projectId) return;

      setCollapsedProjectsByViewer((prev) => {
        const folderKey = projectId ?? UNCATEGORIZED_PROJECT_ID;
        const cur = prev[viewer] ?? {};
        if (!cur[folderKey]) return prev;
        return {
          ...prev,
          [viewer]: { ...cur, [folderKey]: false },
        };
      });

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const ev = makeEventItem(
            viewer,
            nextProj
              ? `将话题移入项目「${nextProj.name}」`
              : '将话题移出项目，转为直接参与者对话',
          );
          return {
            ...t,
            projectId,
            pinned: false,
            pinnedBy: undefined,
            pinnedAt: undefined,
            updatedAt: nowTime(),
            items: [...t.items, ev],
          };
        }),
      );

      if (backendConnectedRef.current) {
        void apiUpdateThread(threadId, { projectId })
          .then((srv) => {
            if (srv?.id) {
              setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
            }
          })
          .catch(() => {
            void refreshBootstrapFromBackend();
          });
      }
    },
    [getProject, isSiteAdmin, refreshBootstrapFromBackend, threads, viewer],
  );

  // Threads & subscriptions
  const createThread = useCallback(
    (input: {
      title: string;
      prompt: string;
      projectId: string | null;
      summaryAgent: string | null;
      spawnAgent?: SpawnAgentInput;
    }): string | null => {
      const targetProject = getProject(input.projectId);
      if (input.projectId !== null) {
        if (!targetProject) return null;
        const canTalkProj =
          targetProject.creator === viewer ||
          targetProject.members.some(
            (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
          );
        if (!canTalkProj) return null;
      }

      const body = input.prompt.trim();
      if (!body) return null;

      const title = input.title.trim() || deriveThreadTitle(body);
      const nextIid = threads.reduce((max, t) => Math.max(max, t.iid), 0) + 1;
      const id = threads.some((t) => t.id === `th-${nextIid}`)
        ? `th-${nextIid}-${shortHex(4)}`
        : `th-${nextIid}`;
      const createdAt = nowTime();
      const viewerIdentity = identities.find((i) => i.address === viewer);
      const hostSite = viewerIdentity?.site ?? '';

      const baseThread: Thread = {
        id,
        iid: nextIid,
        projectId: input.projectId,
        hostSite,
        title,
        status: 'open',
        starter: viewer,
        createdAt,
        updatedAt: createdAt,
        labels: [],
        summaryAgent: input.summaryAgent,
        summary: '',
        summaryUpdatedAt: null,
        participants: [{ address: viewer, subscribed: true }],
        items: [],
      };

      const plan = computeWakePlan(baseThread, body, viewer, identities);
      const mentions = extractMentions(body, identities);

      const participants = [...baseThread.participants];
      const notifiedHumans: string[] = [];

      for (const h of plan.humans) {
        if (h.skipped) continue;
        if (targetProject && !canViewProjectHelper(targetProject, h.address, false)) continue;
        notifiedHumans.push(h.address);
        if (!participants.some((p) => p.address === h.address)) {
          participants.push({ address: h.address, subscribed: true });
        }
      }

      for (const a of plan.agents) {
        if (a.skipped) continue;
        if (!participants.some((p) => p.address === a.address)) {
          participants.push({ address: a.address, subscribed: true, triggerPolicy: 'mention' });
        }
      }

      const post1: ThreadPostItem = {
        type: 'post',
        seq: 1,
        id: `msg-${shortHex(6)}`,
        author: viewer,
        createdAt,
        inReplyTo: null,
        body,
        mentions,
        attachments: [],
        triggeredRuns: [],
        unreadFor: notifiedHumans,
        unhandledMentionFor: notifiedHumans.filter((addr) => mentions.includes(addr)),
      };

      const newThread: Thread = {
        ...baseThread,
        participants,
        items: [post1],
      };

      setThreads((prev) => [newThread, ...prev]);
      userNavigatedRef.current = true;
      setActiveThreadId(id);
      setCenterView('thread');
      setNewThreadModalOpen(false);

      void apiCreateThread(
        buildCreateThreadWirePayloadHelper(
          {
            title,
            prompt: body,
            projectId: input.projectId,
            summaryAgent: input.summaryAgent,
            spawnAgent: input.spawnAgent,
          },
          identities,
        ),
      )
        .then((res) => {
          if (!res?.thread) return;
          const srvThread = res.thread;
          setThreads((prev) => {
            const filtered = prev.filter((t) => t.id !== id && t.id !== srvThread.id);
            return [srvThread, ...filtered];
          });
          if (id !== srvThread.id) {
            optimisticSwapRef.current = true;
          }
          setActiveThreadId((cur) => (cur === id ? srvThread.id : cur));
          if (res.files) {
            setFilesByThread((prev) => {
              const next = { ...prev };
              if (id !== srvThread.id) delete next[id];
              next[srvThread.id] = res.files!;
              return next;
            });
          }
          if (res.git) {
            setGitByThread((prev) => {
              const next = { ...prev };
              if (id !== srvThread.id) delete next[id];
              next[srvThread.id] = res.git!;
              return next;
            });
          }
          if (input.spawnAgent) {
            void refreshBootstrapFromBackend();
          }
        })
        .catch(() => {});

      return id;
    },
    [
      getProject,
      identities,
      refreshBootstrapFromBackend,
      threads,
      viewer,
    ],
  );

  const toggleThreadPinned = useCallback(
    (threadId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !canPinThread(thread)) return;
      const nextPinned = !thread.pinned;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const ev = makeEventItem(
            viewer,
            `${nextPinned ? '置顶' : '取消置顶'}了话题 #${t.iid}`,
          );
          return {
            ...t,
            pinned: nextPinned,
            pinnedBy: nextPinned ? viewer : undefined,
            pinnedAt: nextPinned ? nowTime() : undefined,
            items: [...t.items, ev],
          };
        }),
      );

      if (backendConnectedRef.current) {
        const req = nextPinned ? apiPinThread(threadId) : apiUnpinThread(threadId);
        void req
          .then((srv) => {
            if (srv?.id) {
              setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
            }
          })
          .catch(() => {});
      }
    },
    [canPinThread, threads, viewer],
  );

  const toggleUserThreadPinned = useCallback(
    (threadId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canRead) return;
      const wasPinned = isThreadUserPinnedHelper(userPinnedByViewer, viewer, threadId);
      setUserPinnedByViewer((prev) => ({
        ...prev,
        [viewer]: toggleUserPinnedListHelper(prev[viewer] ?? [], threadId),
      }));
      if (backendConnectedRef.current) {
        const req = wasPinned ? apiUnpinUserThread(threadId) : apiPinUserThread(threadId);
        void req.catch(() => {});
      }
    },
    [getThreadAccess, threads, userPinnedByViewer, viewer],
  );

  const toggleUserThreadArchived = useCallback(
    (threadId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canRead) return;
      const prevList = userArchivedByViewer[viewer] ?? [];
      const wasArchived = prevList.includes(threadId);
      const nextList = wasArchived
        ? prevList.filter((id) => id !== threadId)
        : [threadId, ...prevList];

      setUserArchivedByViewer((prev) => ({
        ...prev,
        [viewer]: nextList,
      }));

      if (!wasArchived && centerView === 'thread' && activeThreadId === threadId) {
        const archivedSet = new Set(nextList);
        const nextVisible = threads.find(
          (t) =>
            t.id !== threadId &&
            !archivedSet.has(t.id) &&
            getThreadAccess(t).canRead,
        );
        if (nextVisible) {
          userNavigatedRef.current = true;
          setActiveThreadId(nextVisible.id);
          setCenterView('thread');
        } else {
          userNavigatedRef.current = true;
          setCenterView('dashboard');
          setActiveProjectId(null);
        }
      }

      if (backendConnectedRef.current) {
        pendingArchiveOpsRef.current += 1;
        const req = wasArchived
          ? apiUnarchiveUserThread(threadId)
          : apiArchiveUserThread(threadId);
        void req
          .catch(() => {})
          .finally(() => {
            pendingArchiveOpsRef.current = Math.max(0, pendingArchiveOpsRef.current - 1);
            if (pendingArchiveOpsRef.current === 0) {
              void refreshBootstrapFromBackend();
            }
          });
      }
    },
    [
      activeThreadId,
      centerView,
      getThreadAccess,
      refreshBootstrapFromBackend,
      threads,
      userArchivedByViewer,
      viewer,
    ],
  );

  const toggleThreadStatus = useCallback(
    (threadId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;
      const nextStatus = thread.status === 'open' ? 'closed' : 'open';

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const ev = makeEventItem(
            viewer,
            `${nextStatus === 'closed' ? '关闭' : '重新开启'}了话题 #${t.iid}`,
          );
          return {
            ...t,
            status: nextStatus,
            updatedAt: nowTime(),
            items: [...t.items, ev],
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiUpdateThread(threadId, { status: nextStatus })
          .then((srv) => {
            if (srv?.id) {
              setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
            }
          })
          .catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const setThreadSummaryAgent = useCallback(
    (threadId: string, agentAddress: string | null) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const ev = makeEventItem(
            viewer,
            agentAddress
              ? `将话题摘要智能体设为 ${formatMentionHandle(agentAddress)}`
              : '将话题摘要切换为自动跟随活跃会话 (/btw)',
          );
          return {
            ...t,
            summaryAgent: agentAddress,
            items: [...t.items, ev],
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiSetThreadSummaryAgent(threadId, agentAddress)
          .then((srv) => {
            if (srv?.id) {
              setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
            }
          })
          .catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const refreshThreadSummary = useCallback(
    (threadId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      void apiRefreshThreadSummary(threadId)
        .then((srv) => {
          if (srv?.id) {
            setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
          }
        })
        .catch(() => {});
    },
    [getThreadAccess, threads],
  );

  const updateThreadSummaryManual = useCallback(
    (threadId: string, summary: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;
      const trimmed = summary.trim();
      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          let maxSeq = 0;
          for (const item of t.items) {
            if (item.type === 'post' && item.seq > maxSeq) maxSeq = item.seq;
          }
          return {
            ...t,
            summary: trimmed,
            summaryUpdatedAt: trimmed ? nowTime() : null,
            summaryPostSeq: trimmed ? maxSeq : 0,
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiUpdateThreadSummary(threadId, trimmed)
          .then((srv) => {
            if (srv?.id) {
              setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
            }
          })
          .catch(() => {});
      }
    },
    [getThreadAccess, threads],
  );

  const setViewerThreadSubscribed = useCallback(
    (threadId: string, subscribed: boolean) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canRead) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const exists = t.participants.some((p) => p.address === viewer);
          const nextParticipants = exists
            ? t.participants.map((p) => (p.address === viewer ? { ...p, subscribed } : p))
            : [...t.participants, { address: viewer, subscribed }];
          const ev = makeEventItem(
            viewer,
            subscribed ? '订阅了该话题' : '取消订阅该话题',
          );
          return {
            ...t,
            participants: nextParticipants,
            items: [...t.items, ev],
          };
        }),
      );
      if (backendConnectedRef.current) {
        const req = subscribed
          ? apiUpsertThreadParticipant(threadId, viewer, { subscribed: true })
          : apiRemoveThreadParticipant(threadId, viewer);
        void req.catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const setAgentTriggerPolicy = useCallback(
    (threadId: string, address: string, policy: AgentTriggerPolicy | 'unsub') => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const exists = t.participants.some((p) => p.address === address);
          const nextParticipants = exists
            ? t.participants.map((p) => {
                if (p.address !== address) return p;
                if (policy === 'unsub') {
                  return { ...p, subscribed: false };
                }
                return { ...p, subscribed: true, triggerPolicy: policy };
              })
            : policy === 'unsub'
              ? t.participants
              : [...t.participants, { address, subscribed: true, triggerPolicy: policy }];

          const ev = makeEventItem(
            viewer,
            policy === 'unsub'
              ? `取消了 ${formatMentionHandle(address)} 的订阅`
              : `将 ${formatMentionHandle(address)} 的触发策略更改为 ${policy}`,
          );
          return {
            ...t,
            participants: nextParticipants,
            items: [...t.items, ev],
          };
        }),
      );
      if (backendConnectedRef.current) {
        const req =
          policy === 'unsub'
            ? apiRemoveThreadParticipant(threadId, address)
            : apiUpsertThreadParticipant(threadId, address, {
                subscribed: true,
                triggerPolicy: policy,
              });
        void req.catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const unsubscribeParticipant = useCallback(
    (threadId: string, address: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread) return;
      const access = getThreadAccess(thread);
      if (address === viewer ? !access.canRead : !access.canTalk) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const nextParticipants = t.participants.map((p) =>
            p.address === address ? { ...p, subscribed: false } : p,
          );
          const ev = makeEventItem(viewer, `取消了 ${formatMentionHandle(address)} 的订阅`);
          return {
            ...t,
            participants: nextParticipants,
            items: [...t.items, ev],
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiRemoveThreadParticipant(threadId, address).catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  // Timeline, composer & runs
  const setComposerDraft = useCallback((threadId: string, draft: string) => {
    setComposerDraftByThread((prev) => ({ ...prev, [threadId]: prettifyComposerText(draft) }));
  }, []);

  const insertTextIntoComposer = useCallback((threadId: string, snippet: string) => {
    setComposerDraftByThread((prev) => {
      const cur = prev[threadId] ?? '';
      if (!snippet) return prev;
      const cleanSnippet = prettifyComposerText(snippet);
      const sep = cur.length === 0 || /[\s\n]$/.test(cur) ? '' : ' ';
      return { ...prev, [threadId]: prettifyComposerText(`${cur}${sep}${cleanSnippet}`) };
    });
  }, []);

  const addComposerAttachment = useCallback((threadId: string, attachment: Attachment) => {
    setComposerAttachmentsByThread((prev) => {
      const existing = prev[threadId] ?? [];
      if (existing.some((a) => a.uri === attachment.uri)) return prev;
      return { ...prev, [threadId]: [...existing, attachment] };
    });
  }, []);

  const removeComposerAttachment = useCallback((threadId: string, uri: string) => {
    setComposerAttachmentsByThread((prev) => {
      const existing = prev[threadId] ?? [];
      return { ...prev, [threadId]: existing.filter((a) => a.uri !== uri) };
    });
  }, []);

  const setReplyTarget = useCallback((threadId: string, target: ReplyTarget | null) => {
    const normalizedTarget = target
      ? {
          ...target,
          pingAuthor:
            target.pingAuthor !== undefined
              ? target.pingAuthor
              : target.author !== viewerRef.current,
        }
      : null;
    setReplyTargetByThread((prev) => ({ ...prev, [threadId]: normalizedTarget }));
    if (normalizedTarget) {
      setComposerQuotesByThread((prev) =>
        (prev[threadId]?.length ?? 0) > 0 ? { ...prev, [threadId]: [] } : prev,
      );
    }
  }, []);

  const addComposerQuote = useCallback(
    (
      threadId: string,
      item: { seq: number; author: string; excerpt: string },
      inlineFormattedBlock?: string,
    ) => {
      const cleanExcerpt = item.excerpt.trim();
      if (!cleanExcerpt) return;
      const mode = composerQuoteModeByThread[threadId] ?? 'stacked';

      setReplyTargetByThread((prev) =>
        prev[threadId] ? { ...prev, [threadId]: null } : prev,
      );

      setComposerQuotesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        if (existing.some((q) => q.seq === item.seq && q.excerpt === cleanExcerpt)) {
          return prev;
        }
        const nextItem: ComposerQuoteItem = {
          id: `q-${item.seq}-${shortHex(4)}`,
          seq: item.seq,
          author: item.author,
          excerpt: cleanExcerpt,
        };
        return { ...prev, [threadId]: [...existing, nextItem] };
      });

      if (mode === 'inline') {
        const block = inlineFormattedBlock ?? `${formatStructuredQuoteBlock(item)}\n\n`;
        setComposerDraftByThread((prev) => {
          const cur = prev[threadId] ?? '';
          const sep = cur.length === 0 || /\n\n$/.test(cur) ? '' : /\n$/.test(cur) ? '\n' : '\n\n';
          return { ...prev, [threadId]: `${cur}${sep}${block}` };
        });
      }
    },
    [composerQuoteModeByThread],
  );

  const removeComposerQuote = useCallback((threadId: string, quoteId: string) => {
    setComposerQuotesByThread((prev) => {
      const existing = prev[threadId] ?? [];
      return { ...prev, [threadId]: existing.filter((q) => q.id !== quoteId) };
    });
  }, []);

  const clearComposerQuotes = useCallback((threadId: string) => {
    setComposerQuotesByThread((prev) => ({ ...prev, [threadId]: [] }));
  }, []);

  const setComposerQuoteMode = useCallback(
    (
      threadId: string,
      mode: MultiQuoteMode,
      formatBlock?: (item: ComposerQuoteItem) => string,
    ) => {
      setComposerQuoteModeByThread((prev) => ({ ...prev, [threadId]: mode }));
      if (mode === 'inline') {
        const pending = composerQuotesByThread[threadId] ?? [];
        if (pending.length > 0) {
          setComposerDraftByThread((prev) => {
            let cur = prev[threadId] ?? '';
            for (const q of pending) {
              const block = formatBlock ? formatBlock(q) : formatStructuredQuoteBlock(q);
              if (!cur.includes(`(#${q.seq})`)) {
                const sep =
                  cur.length === 0 ? '' : /\n\n$/.test(cur) ? '' : /\n$/.test(cur) ? '\n' : '\n\n';
                cur = `${cur}${sep}${block}\n\n`;
              }
            }
            return { ...prev, [threadId]: cur };
          });
        }
      }
    },
    [composerQuotesByThread],
  );

  const toggleSkipWakeTarget = useCallback((threadId: string, address: string) => {
    setSkippedWakeByThread((prev) => {
      const threadSkips = prev[threadId] ?? {};
      return {
        ...prev,
        [threadId]: {
          ...threadSkips,
          [address]: !threadSkips[address],
        },
      };
    });
  }, []);

  const restoreAllWakeTargets = useCallback((threadId: string) => {
    setSkippedWakeByThread((prev) => ({
      ...prev,
      [threadId]: {},
    }));
  }, []);

  const submitPost = useCallback(
    (
      threadId: string,
      override?: { body?: string; inReplyTo?: number | null; silent?: boolean },
    ): boolean => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread) return false;
      const access = getThreadAccess(thread);
      if (!access.canTalk) return false;

      const isDirectOverride =
        override !== undefined && typeof override.body === 'string';
      const forceSilent = Boolean(override?.silent);
      const pendingQuotes = isDirectOverride
        ? []
        : (composerQuotesByThread[threadId] ?? []);
      const quoteMode = composerQuoteModeByThread[threadId] ?? 'stacked';
      const draftInput = isDirectOverride
        ? override.body!.trim()
        : (composerDraftByThread[threadId] ?? '').trim();
      const attachments = isDirectOverride
        ? []
        : (composerAttachmentsByThread[threadId] ?? []);

      if (!draftInput && pendingQuotes.length === 0 && attachments.length === 0) {
        return false;
      }

      const replyTarget = isDirectOverride
        ? null
        : (replyTargetByThread[threadId] ?? null);

      let rawDraft = draftInput;
      if (!isDirectOverride && pendingQuotes.length > 0 && quoteMode === 'stacked') {
        const stackedMarkdown = pendingQuotes
          .map((q) => formatStructuredQuoteBlock(q))
          .join('\n\n');
        rawDraft = draftInput ? `${stackedMarkdown}\n\n${draftInput}` : stackedMarkdown;
      }

      const baseSkippedMap = isDirectOverride
        ? undefined
        : skippedWakeByThread[threadId];
      const effectiveSkippedMap: Record<string, boolean> = {
        ...(baseSkippedMap ?? {}),
      };

      // Discord-style `@ ON / @ OFF` reply ping toggle:
      // - `@ OFF` suppresses waking/notifying the replied-to author via `skippedTargets`.
      // - `@ ON` wakes/notifies the replied-to author (prepending `@handle ` only when they
      //   would not already be woken/notified by subscription or Free mode).
      if (
        !isDirectOverride &&
        pendingQuotes.length === 0 &&
        replyTarget &&
        replyTarget.author !== viewer
      ) {
        const shouldPing = !forceSilent && (replyTarget.pingAuthor ?? true);
        if (!shouldPing) {
          effectiveSkippedMap[replyTarget.author] = true;
        } else {
          const probePlan = computeWakePlan(
            thread,
            rawDraft,
            viewer,
            identities,
            effectiveSkippedMap,
          );
          const alreadyRouted =
            probePlan.agents.some((a) => a.address === replyTarget.author) ||
            probePlan.humans.some((h) => h.address === replyTarget.author);
          if (!alreadyRouted) {
            const handleToken = formatMentionHandle(replyTarget.author);
            rawDraft = rawDraft ? `${handleToken} ${rawDraft}` : handleToken;
          }
        }
      }

      const plan = computeWakePlan(
        thread,
        rawDraft,
        viewer,
        identities,
        effectiveSkippedMap,
      );
      const mentions = extractMentions(rawDraft, identities);
      const resolvedInReplyTo = isDirectOverride
        ? (override.inReplyTo ?? null)
        : replyTarget
          ? replyTarget.seq
          : pendingQuotes.length > 0
            ? pendingQuotes[0]!.seq
            : null;
      const nextSeq = getMaxSeq(thread.items) + 1;
      const createdAt = nowTime();

      const activeHumans = forceSilent
        ? []
        : plan.humans.filter((h) => !h.skipped);
      const activeAgents = forceSilent
        ? []
        : plan.agents.filter((a) => !a.skipped);
      const skippedAll = Array.from(
        new Set([
          ...(forceSilent
            ? [...plan.agents, ...plan.humans].map((e) => e.address)
            : [...plan.agents, ...plan.humans]
                .filter((e) => e.skipped)
                .map((e) => e.address)),
          ...Object.entries(effectiveSkippedMap)
            .filter(([, skipped]) => skipped)
            .map(([addr]) => addr),
        ]),
      );

      const unreadFor: string[] = [];
      const unhandledMentionFor: string[] = [];
      const extraEvents: ThreadEventItem[] = [];

      const nextParticipants = [...thread.participants];
      const ensureHumanSub = (addr: string) => {
        const idx = nextParticipants.findIndex((p) => p.address === addr);
        if (idx === -1) {
          nextParticipants.push({ address: addr, subscribed: true });
          return true;
        }
        const existing = nextParticipants[idx];
        if (existing && !existing.subscribed) {
          nextParticipants[idx] = { ...existing, subscribed: true };
          return true;
        }
        return false;
      };

      if (ensureHumanSub(viewer)) {
        extraEvents.push(makeEventItem(viewer, '加入并订阅了该话题'));
      }

      for (const h of activeHumans) {
        if (access.project && !canViewProjectHelper(access.project, h.address, false)) {
          if (h.reason === 'mention') {
            extraEvents.push(
              makeEventItem('system', `无法通知 ${formatMentionHandle(h.address)}（非项目成员）`),
            );
          }
          continue;
        }
        unreadFor.push(h.address);
        if (h.reason === 'mention') {
          unhandledMentionFor.push(h.address);
          if (ensureHumanSub(h.address)) {
            extraEvents.push(makeEventItem(viewer, `提及并订阅了 ${formatMentionHandle(h.address)}`));
          }
        }
      }

      for (const a of activeAgents) {
        if (a.reason === 'mention') {
          const idx = nextParticipants.findIndex((p) => p.address === a.address);
          if (idx === -1) {
            nextParticipants.push({
              address: a.address,
              subscribed: true,
              triggerPolicy: 'mention',
            });
            extraEvents.push(
              makeEventItem(viewer, `自动订阅了 ${formatMentionHandle(a.address)}（策略：mention）`),
            );
          } else {
            const existing = nextParticipants[idx];
            if (existing && !existing.subscribed) {
              nextParticipants[idx] = {
                ...existing,
                subscribed: true,
                triggerPolicy: existing.triggerPolicy ?? 'mention',
              };
            }
          }
        }
      }

      if (skippedAll.length > 0) {
        extraEvents.push(
          makeEventItem(
            viewer,
            `在 #${nextSeq} 中跳过了唤醒：${skippedAll.map((a) => formatMentionHandle(a)).join('、')}`,
          ),
        );
      }

      const newPost: ThreadPostItem = {
        type: 'post',
        seq: nextSeq,
        id: `msg-${shortHex(6)}`,
        author: viewer,
        createdAt,
        inReplyTo: resolvedInReplyTo,
        body: rawDraft,
        mentions,
        attachments,
        triggeredRuns: [],
        unreadFor,
        unhandledMentionFor,
      };

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          const cleaned = markPostsReadForViewer(t.items, viewer).map((item) => {
            if (item.type === 'post' && item.unhandledMentionFor?.includes(viewer)) {
              return {
                ...item,
                unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== viewer),
              };
            }
            return item;
          });
          return {
            ...t,
            updatedAt: createdAt,
            participants: nextParticipants,
            items: [...cleaned, newPost, ...extraEvents],
          };
        }),
      );

      if (!isDirectOverride) {
        setComposerDraftByThread((prev) => ({ ...prev, [threadId]: '' }));
        setComposerAttachmentsByThread((prev) => ({ ...prev, [threadId]: [] }));
        setReplyTargetByThread((prev) => ({ ...prev, [threadId]: null }));
        setComposerQuotesByThread((prev) => ({ ...prev, [threadId]: [] }));
        setSkippedWakeByThread((prev) => ({ ...prev, [threadId]: {} }));
      }

      void apiCreatePost(
        threadId,
        buildCreatePostWirePayloadHelper(
          {
            body: rawDraft,
            inReplyTo: resolvedInReplyTo,
            attachments,
            skippedTargets: skippedAll,
          },
          identities,
        ),
      )
        .then((res) => {
          if (res?.thread?.id) {
            const serverThread = res.thread;
            setThreads((prev) =>
              prev.map((t) =>
                t.id === threadId
                  ? mergeThreadPreservingLiveRuns(t, serverThread)
                  : t,
              ),
            );
          }
          if (res?.holds && res.holds.length > 0) {
            setMailHolds((prev) => {
              const seenIds = new Set(prev.map((h) => h.id));
              const added = res.holds!.filter((h) => !seenIds.has(h.id));
              return added.length > 0 ? [...prev, ...added] : prev;
            });
          }
        })
        .catch(() => {});

      return true;
    },
    [
      composerAttachmentsByThread,
      composerDraftByThread,
      composerQuoteModeByThread,
      composerQuotesByThread,
      getThreadAccess,
      identities,
      replyTargetByThread,
      skippedWakeByThread,
      threads,
      viewer,
    ],
  );

  const steerAgentRun = useCallback(
    (threadId: string, runId: string, instruction: string) => {
      const trimmed = instruction.trim();
      if (!trimmed) return;
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          return {
            ...t,
            items: t.items.map((item) => {
              if (item.type !== 'run' || item.runId !== runId || item.status !== 'running') {
                return item;
              }
              return {
                ...item,
                streamPreview: `由 ${formatMentionHandle(viewer)} 实时引导：${trimmed}`,
                events: [
                  ...item.events,
                  {
                    time: nowTime(),
                    kind: 'mail',
                    label: 'steer_directive',
                    detail: `${formatMentionHandle(viewer)}：${trimmed}`,
                  },
                ],
              };
            }),
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiSteerStudioRun(threadId, runId, trimmed).catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const cancelAgentRun = useCallback(
    (threadId: string, runId: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      setThreads((prev) =>
        prev.map((t) => {
          if (t.id !== threadId) return t;
          let cancelledAgent: string | null = null;
          const nextItems = t.items.map((item) => {
            if (item.type !== 'run' || item.runId !== runId || item.status !== 'running') {
              return item;
            }
            cancelledAgent = item.agent;
            return {
              ...item,
              status: 'cancelled' as const,
              deliveryStage: undefined,
              duration: '已取消',
              streamPreview: undefined,
            };
          });
          if (!cancelledAgent) return t;
          return {
            ...t,
            items: [
              ...nextItems,
              makeEventItem(viewer, `取消了运行 ${runId} (${formatMentionHandle(cancelledAgent)})`),
            ],
          };
        }),
      );
      if (backendConnectedRef.current) {
        void apiCancelStudioRun(threadId, runId).catch(() => {});
      }
    },
    [getThreadAccess, threads, viewer],
  );

  const reconcileAgentRun = useCallback(
    (
      threadId: string,
      runId: string,
      outcome: 'completed' | 'failed' | 'cancelled' | 'uncertain',
      summary?: string,
    ) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      void apiReconcileStudioRun(threadId, runId, outcome, summary)
        .then(() => refreshBootstrapFromBackend())
        .catch(() => {});
    },
    [getThreadAccess, refreshBootstrapFromBackend, threads],
  );

  const hydrateRunFrames = useCallback(
    (threadId: string, runId: string) => {
      if (!backendConnectedRef.current) return;
      const findRun = () => threadsRef.current.find((t) => t.id === threadId)?.items.find(
        (item): item is ThreadRunItem => item.type === 'run' && item.runId === runId,
      );
      const run = findRun();
      if (!run?.turnId) return;
      const { turnId, attemptId } = run;
      frameRequests.enqueue(`${turnId}:${attemptId ?? ''}`, async (signal) => {
        const latest = findRun();
        if (latest?.turnId !== turnId || latest.attemptId !== attemptId) return;
        if (latest !== run && !needsRunFrames(latest)) return;

        const afterSeq = contiguousFrameSeq(latest.rawFrames);
        let res;
        try {
          res = await apiGetTurnFrames(turnId, { attemptId, afterSeq, signal });
        } catch (error) {
          if (error instanceof ApiError && [401, 403, 404].includes(error.status)) return;
          throw error;
        }
        if (signal.aborted || res.turn_id !== turnId || !res.frames.length) return;
        const frames = res.frames.map((f) => ({
          frameSeq: f.frame_seq,
          rawJson: f.raw_json,
          createdAt: f.created_at,
        }));
        setThreads((prev) =>
          prev.map((t) => t.id !== threadId ? t : {
            ...t,
            items: t.items.map((item) =>
              item.type === 'run' && item.runId === runId && item.attemptId === attemptId
                ? mergeRunFrames(item, {
                    turnId,
                    attemptId: res.attempt_id,
                    lastFrameSeq: res.last_frame_seq,
                    frames,
                  })
                : item,
            ),
          }),
        );
      });
    },
    [frameRequests],
  );

  useEffect(() => {
    if (!backendConnected || streamReconnecting) return;
    // Only recover traces already streaming locally. Untouched history remains
    // lazy until the user opens the run or DevTools.
    for (const thread of threads) {
      for (const run of thread.items) {
        if (run.type === 'run' && run.rawFrames?.length && needsRunFrames(run)) {
          hydrateRunFrames(thread.id, run.runId);
        }
      }
    }
  }, [backendConnected, streamReconnecting, threads, hydrateRunFrames]);

  const toggleConversationGroupCollapsed = useCallback(
    (threadId: string, groupKey: string, defaultCollapsed: boolean) => {
      setCollapsedGroupsByThread((prev) => {
        const threadMap = prev[threadId] ?? {};
        const current = threadMap[groupKey] ?? defaultCollapsed;
        return {
          ...prev,
          [threadId]: {
            ...threadMap,
            [groupKey]: !current,
          },
        };
      });
    },
    [],
  );

  const setAllPreviousGroupsCollapsed = useCallback(
    (threadId: string, allKeys: string[], lastKey: string | null, collapsed: boolean) => {
      setCollapsedGroupsByThread((prev) => {
        const nextMap: Record<string, boolean> = { ...(prev[threadId] ?? {}) };
        for (const key of allKeys) {
          nextMap[key] = collapsed ? key !== lastKey : false;
        }
        return {
          ...prev,
          [threadId]: nextMap,
        };
      });
    },
    [],
  );

  const toggleRedditCommentCollapsed = useCallback(
    (threadId: string, postSeq: number, defaultCollapsed: boolean) => {
      setCollapsedNodesByThread((prev) => {
        const curMap = prev[threadId] ?? {};
        const curVal = curMap[postSeq] ?? defaultCollapsed;
        return {
          ...prev,
          [threadId]: {
            ...curMap,
            [postSeq]: !curVal,
          },
        };
      });
    },
    [],
  );

  const setAllRedditBranchesCollapsed = useCallback(
    (threadId: string, collapsedBySeq: Record<number, boolean>) => {
      setCollapsedNodesByThread((prev) => ({
        ...prev,
        [threadId]: { ...(prev[threadId] ?? {}), ...collapsedBySeq },
      }));
    },
    [],
  );

  const canDecideMailHold = useCallback(
    (hold: MailGateHold, viewerAddr = viewer): boolean => {
      if (hold.status !== 'pending') return false;
      if (isSiteAdmin) return true;
      if (hold.approvers && hold.approvers.length > 0) {
        return hold.approvers.some((approver) => sameIdentity(approver, viewerAddr));
      }
      const thread = threads.find((t) => t.id === hold.threadId);
      if (!thread) return false;
      return getThreadAccess(thread, viewerAddr).canTalk;
    },
    [getThreadAccess, isSiteAdmin, threads, viewer],
  );

  const decideMailGateHold = useCallback(
    async (
      holdId: string,
      action: 'release' | 'reject',
      grantPolicy?: ResourceSharePolicy,
      options?: MailGateDecisionOptions,
    ): Promise<MailGateDecisionResult> => {
      const hold = mailHolds.find((h) => h.id === holdId);
      if (!hold || !canDecideMailHold(hold, viewer)) {
        return { ok: false, error: 'Unauthorized or hold not found' };
      }
      const thread = threads.find((t) => t.id === hold.threadId);
      if (!thread) {
        return { ok: false, error: 'Thread not found' };
      }

      try {
        const res = await apiDecideStudioHold(holdId, {
          action,
          revision: hold.revision,
          content_hash: hold.contentHash,
          recipients_hash: hold.recipientsHash,
          attachments_hash: hold.attachmentsHash,
          grant_policy: grantPolicy ?? null,
          confirm_ancestor_approval: options?.confirmAncestorApproval ?? false,
          confirmed_ancestor_holds: options?.confirmedAncestorHolds ?? [],
          confirm_rejected_ancestors: options?.confirmRejectedAncestors ?? false,
        });
        if (res?.hold?.id) {
          setMailHolds((prev) => prev.map((h) => (h.id === holdId ? res.hold! : h)));
        }
        if (res?.thread?.id) {
          setThreads((prev) =>
            prev.map((t) => (t.id === res.thread!.id ? res.thread! : t)),
          );
        }
        void refreshBootstrapFromBackend();
        return { ok: true };
      } catch (err) {
        if (
          err instanceof ApiError &&
          err.status === 409 &&
          isAncestorHoldWarningDetails(err.details)
        ) {
          return { ok: false, conflict: err.details };
        }
        const message = err instanceof Error ? err.message : 'Hold decision failed';
        return { ok: false, error: message };
      }
    },
    [
      canDecideMailHold,
      mailHolds,
      refreshBootstrapFromBackend,
      threads,
      viewer,
    ],
  );

  const setSenderPaused = useCallback(
    (agentAddress: string, paused: boolean, reason = '人工暂停外发') => {
      setMailGatePolicy((prev) => ({
        ...prev,
        pausedSenders: {
          ...prev.pausedSenders,
          [agentAddress]: { paused, reason },
        },
      }));
      if (backendConnectedRef.current) {
        const req = paused
          ? apiPauseGateSender(agentAddress, reason)
          : apiResumeGateSender(agentAddress);
        void req.catch(() => {});
      }
    },
    [],
  );

  const setTargetInboundHold = useCallback((agentAddress: string, holdInbound: boolean) => {
    setMailGatePolicy((prev) => ({
      ...prev,
      inboundHoldTargets: {
        ...prev.inboundHoldTargets,
        [agentAddress]: holdInbound,
      },
    }));
    if (backendConnectedRef.current) {
      void apiSetInboundGatePolicy(agentAddress, holdInbound).catch(() => {});
    }
  }, []);

  // Right-side Studio Monaco Editor & Working-Dir Browser
  const openThreadInfoPanel = useCallback(() => {
    setRightPanelOpen(true);
    setRightPanelMode('info');
  }, []);

  const openStudioEditorAlone = useCallback(
    (threadId: string) => {
      setRightPanelOpen(true);
      setRightPanelMode('editor');
      setFileBrowserOpenState(true);
      void loadThreadWorkspace(threadId);

      const threadFiles = filesByThread[threadId] ?? [];
      const existingTabs = openTabsByThread[threadId] ?? [];
      const existingActive = activeFileByThread[threadId] ?? null;

      if (existingTabs.length === 0 || !existingActive) {
        const preferred =
          threadFiles.find((f) => !f.path.startsWith('.chobits/')) ?? threadFiles[0];
        if (preferred) {
          setOpenTabsByThread((prev) => {
            const cur = prev[threadId] ?? [];
            if (cur.includes(preferred.path)) return prev;
            return { ...prev, [threadId]: [...cur, preferred.path] };
          });
          setActiveFileByThread((prev) => ({ ...prev, [threadId]: preferred.path }));
        }
      }
    },
    [activeFileByThread, filesByThread, loadThreadWorkspace, openTabsByThread],
  );

  const toggleRightPanelMode = useCallback(
    (mode: RightPanelMode, threadId?: string) => {
      if (rightPanelOpen && rightPanelMode === mode) {
        setRightPanelOpen(false);
        return;
      }
      if (mode === 'editor' && threadId) {
        openStudioEditorAlone(threadId);
        return;
      }
      setRightPanelOpen(true);
      setRightPanelMode(mode);
    },
    [openStudioEditorAlone, rightPanelMode, rightPanelOpen],
  );

  const openWorkspaceFile = useCallback(
    (
      threadId: string,
      filePath: string,
      options?: { preview?: boolean; compare?: boolean; line?: number },
    ) => {
      const parsed = parseFileLink(filePath);
      const cleanPath = parsed.path
        .replace(/^chobits-file:\/\//i, '')
        .replace(/^\/+/, '')
        .replace(/\/+$/, '');
      if (!cleanPath) return;

      const repoHead = gitByThread[threadId]?.headFiles;
      const inHead = Boolean(repoHead && Object.prototype.hasOwnProperty.call(repoHead, cleanPath));

      setFilesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        if (existing.some((f) => f.path === cleanPath) || inHead) return prev;
        return {
          ...prev,
          [threadId]: [
            ...existing,
            { path: cleanPath, content: '', savedContent: '', updatedAt: nowTime() },
          ],
        };
      });

      const asPreview = options?.preview === true;

      setOpenTabsByThread((prev) => {
        const cur = prev[threadId] ?? [];
        if (cur.includes(cleanPath)) return prev;
        const currentPreview = previewTabByThread[threadId] ?? null;
        if (asPreview && currentPreview && cur.includes(currentPreview)) {
          return {
            ...prev,
            [threadId]: cur.map((p) => (p === currentPreview ? cleanPath : p)),
          };
        }
        return { ...prev, [threadId]: [...cur, cleanPath] };
      });

      setPreviewTabByThread((prev) => {
        const curPreview = prev[threadId] ?? null;
        if (asPreview) {
          return curPreview === cleanPath || !openTabsByThread[threadId]?.includes(cleanPath)
            ? { ...prev, [threadId]: cleanPath }
            : prev;
        }
        if (curPreview === cleanPath) {
          return { ...prev, [threadId]: null };
        }
        return prev;
      });

      if (options?.compare !== undefined) {
        setCompareFileByThread((prev) => ({
          ...prev,
          [threadId]: { ...(prev[threadId] ?? {}), [cleanPath]: options.compare === true },
        }));
      }

      setActiveFileByThread((prev) => ({ ...prev, [threadId]: cleanPath }));
      setRightPanelOpen(true);
      setRightPanelMode('editor');
      void loadThreadWorkspace(threadId);
    },
    [gitByThread, loadThreadWorkspace, openTabsByThread, previewTabByThread],
  );

  const openAttachmentInEditor = useCallback(
    (threadId: string, filePath: string) => {
      const parsed = parseFileLink(filePath);
      const cleanPath = parsed.path
        .replace(/^chobits-file:\/\//i, '')
        .replace(/^\/+/, '');
      if (!cleanPath) return;

      setFilesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        if (existing.some((f) => f.path === cleanPath)) return prev;
        return {
          ...prev,
          [threadId]: [
            ...existing,
            {
              path: cleanPath,
              content: '',
              savedContent: '',
              updatedAt: nowTime(),
            },
          ],
        };
      });

      userNavigatedRef.current = true;
      setActiveThreadId(threadId);
      setCenterView('thread');
      setActiveProjectId(null);
      openWorkspaceFile(threadId, cleanPath, { preview: false });
      void loadThreadWorkspace(threadId, true);
    },
    [loadThreadWorkspace, openWorkspaceFile],
  );

  const toggleFileBrowser = useCallback(() => {
    setFileBrowserOpenState((prev) => !prev);
  }, []);

  const setFileBrowserOpen = useCallback((open: boolean) => {
    setFileBrowserOpenState(open);
  }, []);

  const pinEditorTab = useCallback((threadId: string, filePath: string) => {
    setPreviewTabByThread((prev) => {
      if (prev[threadId] !== filePath) return prev;
      return { ...prev, [threadId]: null };
    });
  }, []);

  const reorderEditorTabs = useCallback((threadId: string, key: string, toIndex: number) => {
    setOpenTabsByThread((prev) => {
      const cur = prev[threadId] ?? [];
      const fromIndex = cur.indexOf(key);
      if (fromIndex < 0) return prev;
      const next = cur.slice();
      next.splice(fromIndex, 1);
      const clamped = Math.max(0, Math.min(next.length, toIndex));
      next.splice(clamped, 0, key);
      return { ...prev, [threadId]: next };
    });
  }, []);

  const closeEditorTabs = useCallback((threadId: string, filePaths: string[]) => {
    if (filePaths.length === 0) return;
    const closingSet = new Set(filePaths);
    setOpenTabsByThread((prev) => {
      const cur = prev[threadId] ?? [];
      const nextTabs = cur.filter((p) => !closingSet.has(p));

      setActiveFileByThread((prevActive) => {
        const active = prevActive[threadId];
        if (!active || !closingSet.has(active)) return prevActive;
        const removedIdx = cur.indexOf(active);
        const fallback =
          nextTabs[Math.min(Math.max(0, removedIdx - 1), nextTabs.length - 1)] ??
          nextTabs[0] ??
          null;
        return { ...prevActive, [threadId]: fallback };
      });

      return { ...prev, [threadId]: nextTabs };
    });

    setPreviewTabByThread((prev) => {
      const cur = prev[threadId];
      if (!cur || !closingSet.has(cur)) return prev;
      return { ...prev, [threadId]: null };
    });
  }, []);

  const closeEditorTab = useCallback(
    (threadId: string, filePath: string) => {
      closeEditorTabs(threadId, [filePath]);
    },
    [closeEditorTabs],
  );

  const updateWorkspaceFileContent = useCallback(
    (threadId: string, filePath: string, content: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      setFilesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        const has = existing.some((f) => f.path === filePath);
        if (!has) return prev;
        return {
          ...prev,
          [threadId]: existing.map((f) => (f.path === filePath ? { ...f, content } : f)),
        };
      });

      setPreviewTabByThread((prev) =>
        prev[threadId] === filePath ? { ...prev, [threadId]: null } : prev,
      );
    },
    [getThreadAccess, threads],
  );

  const saveWorkspaceFile = useCallback(
    (threadId: string, filePath: string) => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return;

      const target = (filesByThread[threadId] ?? []).find((f) => f.path === filePath);
      setFilesByThread((prev) => {
        const existing = prev[threadId] ?? [];
        return {
          ...prev,
          [threadId]: existing.map((f) =>
            f.path === filePath ? { ...f, savedContent: f.content, updatedAt: nowTime() } : f,
          ),
        };
      });
      if (backendConnectedRef.current && target) {
        void apiPutWorkspaceFile(threadId, filePath, target.content)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch(() => {});
      }
    },
    [filesByThread, getThreadAccess, loadThreadWorkspace, threads],
  );

  const createWorkspaceFile = useCallback(
    (threadId: string, filePath: string, initialContent?: string): boolean => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return false;

      const cleanPath = filePath.trim().replace(/^\/+/, '').replace(/\/+$/, '');
      if (!cleanPath) return false;

      const existing = filesByThread[threadId] ?? [];
      const alreadyExists = existing.some((f) => f.path === cleanPath);

      if (!alreadyExists) {
        const content = initialContent ?? '';
        setFilesByThread((prev) => ({
          ...prev,
          [threadId]: [
            ...(prev[threadId] ?? []),
            { path: cleanPath, content, savedContent: content, updatedAt: nowTime() },
          ],
        }));
        if (backendConnectedRef.current) {
          void apiPutWorkspaceFile(threadId, cleanPath, content)
            .then(() => loadThreadWorkspace(threadId, true))
            .catch(() => {});
        }
      }

      openWorkspaceFile(threadId, cleanPath, { preview: false });
      return !alreadyExists;
    },
    [filesByThread, getThreadAccess, loadThreadWorkspace, openWorkspaceFile, threads],
  );

  const createWorkspaceFolder = useCallback(
    (threadId: string, folderPath: string): boolean => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return false;

      const clean = folderPath.trim().replace(/^\/+/, '').replace(/\/+$/, '');
      if (!clean) return false;

      setFoldersByThread((prev) => {
        const existing = prev[threadId] ?? [];
        if (existing.includes(clean)) return prev;
        return { ...prev, [threadId]: [...existing, clean] };
      });
      if (backendConnectedRef.current) {
        void apiCreateWorkspaceFolder(threadId, clean)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch(() => {});
      }
      return true;
    },
    [getThreadAccess, loadThreadWorkspace, threads],
  );

  const renameWorkspaceEntry = useCallback(
    (threadId: string, fromPath: string, toPath: string): boolean => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return false;

      const cleanFrom = fromPath.trim().replace(/^\/+/, '').replace(/\/+$/, '');
      const cleanTo = toPath.trim().replace(/^\/+/, '').replace(/\/+$/, '');
      if (!cleanFrom || !cleanTo || cleanFrom === cleanTo) return false;

      const existingFiles = filesByThread[threadId] ?? [];
      const conflict = existingFiles.some(
        (f) =>
          f.path === cleanTo ||
          (f.path.startsWith(`${cleanTo}/`) && !f.path.startsWith(`${cleanFrom}/`)),
      );
      if (conflict) return false;

      const remap = (p: string): string => {
        if (p === cleanFrom) return cleanTo;
        if (p.startsWith(`${cleanFrom}/`)) return `${cleanTo}${p.slice(cleanFrom.length)}`;
        return p;
      };

      setFilesByThread((prev) => {
        const list = prev[threadId] ?? [];
        return {
          ...prev,
          [threadId]: list.map((f) => {
            const next = remap(f.path);
            return next === f.path ? f : { ...f, path: next, updatedAt: nowTime() };
          }),
        };
      });

      setFoldersByThread((prev) => {
        const list = prev[threadId] ?? [];
        if (list.length === 0) return prev;
        return { ...prev, [threadId]: list.map(remap) };
      });

      setGitByThread((prev) => {
        const repo = prev[threadId];
        if (!repo) return prev;
        const nextRenamed = { ...(repo.renamedFrom ?? {}) };
        for (const f of existingFiles) {
          const next = remap(f.path);
          if (next !== f.path) {
            const origHead =
              nextRenamed[f.path] ?? (repo.headFiles[f.path] !== undefined ? f.path : undefined);
            delete nextRenamed[f.path];
            if (origHead && origHead !== next) {
              nextRenamed[next] = origHead;
            }
          }
        }
        return {
          ...prev,
          [threadId]: { ...repo, renamedFrom: nextRenamed },
        };
      });

      setOpenTabsByThread((prev) => {
        const list = prev[threadId];
        if (!list) return prev;
        return { ...prev, [threadId]: list.map(remap) };
      });
      setActiveFileByThread((prev) => {
        const cur = prev[threadId];
        if (!cur) return prev;
        const next = remap(cur);
        return next === cur ? prev : { ...prev, [threadId]: next };
      });
      setPreviewTabByThread((prev) => {
        const cur = prev[threadId];
        if (!cur) return prev;
        const next = remap(cur);
        return next === cur ? prev : { ...prev, [threadId]: next };
      });

      if (backendConnectedRef.current) {
        void apiRenameWorkspaceEntry(threadId, cleanFrom, cleanTo)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch(() => {});
      }

      return true;
    },
    [filesByThread, getThreadAccess, loadThreadWorkspace, threads],
  );

  const deleteWorkspaceEntries = useCallback(
    (threadId: string, paths: string[]): boolean => {
      const thread = threads.find((t) => t.id === threadId);
      if (!thread || !getThreadAccess(thread).canTalk) return false;
      const targets = paths.map((p) => p.trim().replace(/^\/+/, '').replace(/\/+$/, '')).filter(Boolean);
      if (targets.length === 0) return false;

      const matches = (candidate: string) =>
        targets.some((t) => candidate === t || candidate.startsWith(`${t}/`));

      const existing = filesByThread[threadId] ?? [];
      const removedPaths = existing.filter((f) => matches(f.path)).map((f) => f.path);

      setFilesByThread((prev) => ({
        ...prev,
        [threadId]: (prev[threadId] ?? []).filter((f) => !matches(f.path)),
      }));

      setFoldersByThread((prev) => ({
        ...prev,
        [threadId]: (prev[threadId] ?? []).filter((d) => !matches(d)),
      }));

      if (removedPaths.length > 0) {
        closeEditorTabs(threadId, removedPaths);
      }

      if (backendConnectedRef.current) {
        void apiDeleteWorkspaceEntries(threadId, targets)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch(() => {});
      }

      return true;
    },
    [closeEditorTabs, filesByThread, getThreadAccess, loadThreadWorkspace, threads],
  );

  const setEditorWordWrap = useCallback((wrap: boolean) => {
    setEditorWordWrapState(wrap);
    if (backendConnectedRef.current) {
      void apiUpdatePreferences({ editorWordWrap: wrap }).catch(() => {});
    }
  }, []);

  const setCompareSideBySide = useCallback((sideBySide: boolean) => {
    setCompareSideBySideState(sideBySide);
    if (backendConnectedRef.current) {
      void apiUpdatePreferences({ compareSideBySide: sideBySide }).catch(() => {});
    }
  }, []);

  const setFileCompareMode = useCallback(
    (threadId: string, filePath: string, comparing: boolean) => {
      setCompareFileByThread((prev) => ({
        ...prev,
        [threadId]: { ...(prev[threadId] ?? {}), [filePath]: comparing },
      }));
    },
    [],
  );

  const setFileLanguageOverride = useCallback(
    (threadId: string, filePath: string, languageId: string | undefined) => {
      setLanguageOverridesByThread((prev) => {
        const cur = { ...(prev[threadId] ?? {}) };
        if (languageId === undefined) delete cur[filePath];
        else cur[filePath] = languageId;
        return { ...prev, [threadId]: cur };
      });
    },
    [],
  );

  const setFileMarkdownPreview = useCallback(
    (threadId: string, filePath: string, previewing: boolean) => {
      setMarkdownPreviewByThread((prev) => ({
        ...prev,
        [threadId]: { ...(prev[threadId] ?? {}), [filePath]: previewing },
      }));
    },
    [],
  );

  const requestRevealInFiles = useCallback(
    (threadId: string, filePath: string) => {
      const clean = filePath.trim().replace(/^\/+/, '');
      if (!clean) return;
      setFileBrowserOpenState(true);
      setRightPanelOpen(true);
      setRightPanelMode('editor');
      void loadThreadWorkspace(threadId);
      setRevealFileRequest((prev) => ({
        threadId,
        path: clean,
        nonce: (prev?.nonce ?? 0) + 1,
      }));
    },
    [loadThreadWorkspace],
  );

  const grantResourceShare = useCallback(
    (resourceAddress: string, granteeAddress: string) => {
      const sameSiteTargets = getSameSiteShareTargetsHelper(identities, viewer);
      if (!sameSiteTargets.some((t) => t.address === granteeAddress)) {
        return;
      }
      if (
        resourceShares.some(
          (s) => s.resourceAddress === resourceAddress && s.granteeAddress === granteeAddress,
        )
      ) {
        return;
      }

      const tempId = `share-${shortHex(6)}`;
      const createdAt = nowTime();
      const optimistic: ResourceShare = {
        id: tempId,
        resourceAddress,
        grantorAddress: viewer,
        granteeAddress,
        policy: 'permanent',
        active: true,
        createdAt,
        updatedAt: createdAt,
      };
      setResourceShares((prev) => [...prev, optimistic]);

      if (backendConnectedRef.current) {
        void apiCreateResourceShare({ resourceAddress, granteeAddress })
          .then((srvShare) => {
            if (!srvShare?.id) return;
            setResourceShares((prev) =>
              prev.map((s) => (s.id === tempId ? srvShare : s)),
            );
          })
          .catch(() => {});
      }
    },
    [identities, resourceShares, viewer],
  );

  const setResourceSharePolicy = useCallback(
    (resourceAddress: string, granteeAddress: string, policy: ResourceSharePolicy) => {
      const updatedAt = nowTime();
      const expiresAt = computeExpiryIso(policy);
      const active = policy !== 'always_ask';

      setResourceShares((prev) => {
        const idx = prev.findIndex(
          (s) =>
            sameIdentity(s.resourceAddress, resourceAddress) &&
            sameIdentity(s.grantorAddress, viewer) &&
            sameIdentity(s.granteeAddress, granteeAddress),
        );
        if (idx === -1) {
          return [
            ...prev,
            {
              id: `share-${shortHex(6)}`,
              resourceAddress,
              grantorAddress: viewer,
              granteeAddress,
              policy,
              expiresAt,
              active,
              createdAt: updatedAt,
              updatedAt,
            },
          ];
        }
        return prev.map((s, i) =>
          i === idx
            ? {
                ...s,
                policy,
                expiresAt,
                active,
                updatedAt,
              }
            : s,
        );
      });

      if (backendConnectedRef.current) {
        void apiSetResourceSharePolicy({
          resourceAddress,
          granteeAddress,
          policy,
        })
          .then((srvShare) => {
            if (!srvShare?.id) return;
            setResourceShares((prev) => {
              const idx = prev.findIndex(
                (s) =>
                  sameIdentity(s.resourceAddress, srvShare.resourceAddress) &&
                  sameIdentity(s.grantorAddress, srvShare.grantorAddress) &&
                  sameIdentity(s.granteeAddress, srvShare.granteeAddress),
              );
              if (idx === -1) return [...prev, srvShare];
              return prev.map((s, i) => (i === idx ? srvShare : s));
            });
          })
          .catch(() => {});
      }
    },
    [viewer],
  );

  const revokeResourceShare = useCallback((shareId: string) => {
    setResourceShares((prev) => prev.filter((s) => s.id !== shareId));
    if (backendConnectedRef.current) {
      void apiDeleteResourceShare(shareId).catch(() => {});
    }
  }, []);

  const completeOnboarding = useCallback(
    async (localName: string, displayName: string): Promise<string | null> => {
      try {
        await mapHumanUser({
          local_name: localName.trim(),
          display_name: displayName.trim() || localName.trim(),
        });
        setAuthState({ kind: 'ok' });
        setSessionEpoch((n) => n + 1);
        return null;
      } catch (err) {
        return err instanceof Error ? err.message : String(err);
      }
    },
    [],
  );

  const subscribeWorkerLoginUpdates = useCallback(
    (listener: (session: WorkerLoginSession) => void): (() => void) => {
      loginUpdateListenersRef.current.add(listener);
      return () => {
        loginUpdateListenersRef.current.delete(listener);
      };
    },
    [],
  );

  const updateWorkerAccountSlot = useCallback(
    async (
      slotId: string,
      patch: UpdateWorkerAccountSlotPatch,
    ): Promise<{ slot?: WorkerAccountSlot; error?: string }> => {
      if (!backendConnectedRef.current) {
        let updated: WorkerAccountSlot | undefined;
        setWorkerAccounts((prev) =>
          prev.map((slot) => {
            if (slot.id !== slotId) return slot;
            updated = {
              ...slot,
              ...patch,
              updatedAt: nowTime(),
            };
            return updated;
          }),
        );
        return { slot: updated };
      }
      try {
        const slot = await apiUpdateWorkerAccountSlot(slotId, patch);
        setWorkerAccounts((prev) =>
          prev.some((s) => s.id === slot.id)
            ? prev.map((s) => (s.id === slot.id ? slot : s))
            : [slot, ...prev],
        );
        return { slot };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const logoutWorkerAccountSlot = useCallback(
    async (slotId: string): Promise<{ slot?: WorkerAccountSlot; error?: string }> => {
      if (!backendConnectedRef.current) {
        let updated: WorkerAccountSlot | undefined;
        setWorkerAccounts((prev) =>
          prev.map((slot) => {
            if (slot.id !== slotId) return slot;
            updated = {
              ...slot,
              health: 'logged_out',
              remainingPct: 0,
              updatedAt: nowTime(),
            };
            return updated;
          }),
        );
        return { slot: updated };
      }
      try {
        const slot = await apiLogoutWorkerAccountSlot(slotId);
        setWorkerAccounts((prev) =>
          prev.some((s) => s.id === slot.id)
            ? prev.map((s) => (s.id === slot.id ? slot : s))
            : prev,
        );
        return { slot };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const requestBorrowWorkerAccountSlot = useCallback(
    async (
      slotId: string,
      reason?: string,
    ): Promise<{ result?: BorrowWorkerAccountResponse; error?: string }> => {
      if (!backendConnectedRef.current) {
        return { result: { status: 'hold_created', holdId: `hold-${shortHex(6)}` } };
      }
      try {
        const result = await apiRequestBorrowWorkerAccountSlot(slotId, reason);
        return { result };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const startWorkerLoginSession = useCallback(
    async (
      input: StartWorkerLoginSessionInput,
    ): Promise<{ session?: WorkerLoginSession; error?: string }> => {
      try {
        const session = await apiStartWorkerLoginSession(input);
        if (session.status === 'completed' && session.committedSlot) {
          const committed = session.committedSlot;
          setWorkerAccounts((prev) =>
            prev.some((s) => s.id === committed.id)
              ? prev.map((s) => (s.id === committed.id ? committed : s))
              : [committed, ...prev],
          );
        }
        return { session };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const getWorkerLoginSession = useCallback(
    async (loginId: string): Promise<{ session?: WorkerLoginSession; error?: string }> => {
      try {
        const session = await apiGetWorkerLoginSession(loginId);
        if (session.status === 'completed' && session.committedSlot) {
          const committed = session.committedSlot;
          setWorkerAccounts((prev) =>
            prev.some((s) => s.id === committed.id)
              ? prev.map((s) => (s.id === committed.id ? committed : s))
              : [committed, ...prev],
          );
        }
        return { session };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const submitWorkerLoginSession = useCallback(
    async (
      loginId: string,
      input: SubmitWorkerLoginInput,
    ): Promise<{ session?: WorkerLoginSession; error?: string }> => {
      try {
        const session = await apiSubmitWorkerLoginSession(loginId, input);
        if (session.status === 'completed' && session.committedSlot) {
          const committed = session.committedSlot;
          setWorkerAccounts((prev) =>
            prev.some((s) => s.id === committed.id)
              ? prev.map((s) => (s.id === committed.id ? committed : s))
              : [committed, ...prev],
          );
        }
        return { session };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const cancelWorkerLoginSession = useCallback(
    async (loginId: string): Promise<{ session?: WorkerLoginSession; error?: string }> => {
      try {
        const session = await apiCancelWorkerLoginSession(loginId);
        return { session };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const createTeam = useCallback(
    async (input: {
      name: string;
      description?: string;
      memberAddresses?: string[];
    }): Promise<{ team?: StudioTeam; error?: string }> => {
      const cleanName = input.name.trim();
      if (!cleanName) return { error: 'Team name is required' };
      if (!backendConnectedRef.current) {
        const now = nowTime();
        const viewerSite =
          identities.find((id) => sameIdentity(id.address, viewer))?.site ||
          parseIdentityAddress(viewer).site;
        const memberSet = Array.from(
          new Set([viewer, ...(input.memberAddresses ?? [])].filter(Boolean)),
        );
        const created: StudioTeam = {
          id: `team-${shortHex(6)}`,
          siteId: viewerSite,
          name: cleanName,
          description: input.description?.trim() ?? '',
          creatorAddress: viewer,
          members: memberSet.map((addr) => ({
            address: addr,
            role: sameIdentity(addr, viewer) ? 'admin' : 'member',
            addedAt: now,
          })),
          canManage: true,
          createdAt: now,
          updatedAt: now,
        };
        setTeams((prev) => [created, ...prev]);
        return { team: created };
      }
      try {
        const team = await apiCreateStudioTeam({
          name: cleanName,
          description: input.description?.trim() ?? '',
          memberAddresses: input.memberAddresses,
        });
        setTeams((prev) =>
          prev.some((t) => t.id === team.id)
            ? prev.map((t) => (t.id === team.id ? team : t))
            : [team, ...prev],
        );
        return { team };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [identities, viewer],
  );

  const updateTeam = useCallback(
    async (
      teamId: string,
      patch: { name?: string; description?: string },
    ): Promise<{ team?: StudioTeam; error?: string }> => {
      if (!backendConnectedRef.current) {
        let updated: StudioTeam | undefined;
        setTeams((prev) =>
          prev.map((team) => {
            if (team.id !== teamId) return team;
            updated = { ...team, ...patch, updatedAt: nowTime() };
            return updated;
          }),
        );
        return { team: updated };
      }
      try {
        const team = await apiUpdateStudioTeam(teamId, patch);
        setTeams((prev) => prev.map((t) => (t.id === team.id ? team : t)));
        return { team };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const deleteTeam = useCallback(
    async (teamId: string): Promise<{ deleted?: boolean; error?: string }> => {
      if (!backendConnectedRef.current) {
        setTeams((prev) => prev.filter((t) => t.id !== teamId));
        setWorkerAccounts((prev) =>
          prev.map((slot) =>
            slot.teamIds.includes(teamId)
              ? { ...slot, teamIds: slot.teamIds.filter((id) => id !== teamId) }
              : slot,
          ),
        );
        return { deleted: true };
      }
      try {
        const res = await apiDeleteStudioTeam(teamId);
        setTeams((prev) => prev.filter((t) => t.id !== teamId));
        setWorkerAccounts((prev) =>
          prev.map((slot) =>
            slot.teamIds.includes(teamId)
              ? { ...slot, teamIds: slot.teamIds.filter((id) => id !== teamId) }
              : slot,
          ),
        );
        return { deleted: Boolean(res?.deleted ?? true) };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const addTeamMember = useCallback(
    async (
      teamId: string,
      address: string,
      role?: 'member' | 'admin',
    ): Promise<{ team?: StudioTeam; error?: string }> => {
      if (!backendConnectedRef.current) {
        let updated: StudioTeam | undefined;
        setTeams((prev) =>
          prev.map((team) => {
            if (team.id !== teamId) return team;
            if (team.members.some((m) => sameIdentity(m.address, address))) {
              updated = team;
              return team;
            }
            updated = {
              ...team,
              members: [
                ...team.members,
                { address, role: role ?? 'member', addedAt: nowTime() },
              ],
              updatedAt: nowTime(),
            };
            return updated;
          }),
        );
        return { team: updated };
      }
      try {
        const team = await apiAddStudioTeamMember(teamId, address, role);
        setTeams((prev) => prev.map((t) => (t.id === team.id ? team : t)));
        return { team };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const removeTeamMember = useCallback(
    async (
      teamId: string,
      address: string,
    ): Promise<{ team?: StudioTeam; error?: string }> => {
      if (!backendConnectedRef.current) {
        let updated: StudioTeam | undefined;
        setTeams((prev) =>
          prev.map((team) => {
            if (team.id !== teamId) return team;
            updated = {
              ...team,
              members: team.members.filter((m) => !sameIdentity(m.address, address)),
              updatedAt: nowTime(),
            };
            return updated;
          }),
        );
        return { team: updated };
      }
      try {
        const team = await apiRemoveStudioTeamMember(teamId, address);
        setTeams((prev) => prev.map((t) => (t.id === team.id ? team : t)));
        return { team };
      } catch (err) {
        const error = err instanceof Error ? err.message : String(err);
        return { error };
      }
    },
    [],
  );

  const value = useMemo<StudioContextValue>(
    () => ({
      bootstrapSettled,
      backendConnected,
      streamReconnecting,
      peeringEnabled,
      authState,
      completeOnboarding,
      isSiteAdmin,
      resourceShares,
      approvalHistory,
      theme,
      viewer,
      sites,
      identities,
      workerResources,
      workerAccounts,
      teams,
      cronjobs,
      cronjobModalState,
      secrets,
      projects,
      threads,
      centerView,
      settingsSection,
      activeProjectId,
      activeThreadId,
      scrollTargetSeq,
      threadFocusSeq,
      sidebarSearch,
      sidebarFilter,
      timelineFilter,
      rightPanelOpen,
      rightPanelMode,
      fileBrowserOpen,
      selectedRunIdByThread,
      openTabsByThread,
      previewTabByThread,
      activeFileByThread,
      filesByThread,
      foldersByThread,
      gitByThread,
      compareFileByThread,
      languageOverridesByThread,
      markdownPreviewByThread,
      revealFileRequest,
      editorWordWrap,
      compareSideBySide,
      composerDraftByThread,
      composerAttachmentsByThread,
      replyTargetByThread,
      composerQuotesByThread,
      composerQuoteModeByThread,
      skippedWakeByThread,
      collapsedGroupsByThread,
      collapsedNodesByThread,
      compactedContextByThread,
      wikiByProject,
      activeWikiSlugByProject,
      wikiDraftMode,
      wikiDraftGroup,
      wikiDraftTitle,
      wikiDraftBody,
      userPinnedByViewer,
      userArchivedByViewer,
      archivedThreadsOpen,
      collapsedProjectsByViewer,
      userThreadDraftsByViewer,
      mailHolds,
      mailGatePolicy,
      identityPopover,
      directoryOpen,
      newThreadModalOpen,
      newThreadDefaultProjectId,
      spawnAgentModalOpen,
      spawnAgentOriginThreadId,
      lastAgentRename,
      newProjectModalOpen,
      setTheme,
      openDashboard,
      openGlobalWiki,
      openCronjobsPage,
      openCronjobModal,
      closeCronjobModal,
      createCronjob,
      updateCronjob,
      deleteCronjob,
      runCronjobNow,
      fetchCronjobRuns,
      createUserSecret,
      updateUserSecret,
      deleteUserSecret,
      fetchUserSecretAccesses,
      mintSecretLeases,
      revokeSecretLease,
      openUserSettings,
      openProjectDashboard,
      openProjectWiki,
      openThread,
      setThreadFocusSeq,
      setSidebarSearch,
      setSidebarFilter,
      setTimelineFilter,
      setIdentityPopover,
      setDirectoryOpen,
      openNewThreadModal,
      closeNewThreadModal,
      saveThreadDraft,
      deleteThreadDraft,
      setNewProjectModalOpen,
      selectThreadRun,
      openRunInspector,
      markMentionHandled,
      markAllMentionsHandled,
      markThreadRead,
      markAllThreadsRead,
      createProject,
      renameProject,
      updateProjectStyle,
      deleteProject,
      toggleProjectFolderCollapsed,
      addProjectMember,
      updateProjectMemberPermission,
      removeProjectMember,
      updateProjectDescription,
      selectProjectWikiPage,
      startNewWikiPage,
      startEditWikiPage,
      updateWikiDraft,
      cancelWikiPageEdit,
      saveProjectWikiPage,
      deleteProjectWikiPage,
      moveThreadToProject,
      toggleThreadPinned,
      toggleUserThreadPinned,
      toggleUserThreadArchived,
      setArchivedThreadsOpen,
      createThread,
      toggleThreadStatus,
      setThreadSummaryAgent,
      refreshThreadSummary,
      updateThreadSummaryManual,
      setViewerThreadSubscribed,
      setAgentTriggerPolicy,
      unsubscribeParticipant,
      spawnAgent,
      spawnAndOpenAgentProfile,
      updateAgent,
      archiveAgent,
      openSpawnAgentModal,
      closeSpawnAgentModal,
      setComposerDraft,
      insertTextIntoComposer,
      addComposerAttachment,
      removeComposerAttachment,
      setReplyTarget,
      addComposerQuote,
      removeComposerQuote,
      clearComposerQuotes,
      setComposerQuoteMode,
      toggleSkipWakeTarget,
      restoreAllWakeTargets,
      submitPost,
      steerAgentRun,
      cancelAgentRun,
      reconcileAgentRun,
      hydrateRunFrames,
      toggleConversationGroupCollapsed,
      setAllPreviousGroupsCollapsed,
      toggleRedditCommentCollapsed,
      setAllRedditBranchesCollapsed,
      canDecideMailHold,
      decideMailGateHold,
      setSenderPaused,
      setTargetInboundHold,
      openThreadInfoPanel,
      openStudioEditorAlone,
      toggleRightPanelMode,
      openAttachmentInEditor,
      toggleFileBrowser,
      setFileBrowserOpen,
      openWorkspaceFile,
      pinEditorTab,
      reorderEditorTabs,
      closeEditorTab,
      closeEditorTabs,
      updateWorkspaceFileContent,
      saveWorkspaceFile,
      createWorkspaceFile,
      createWorkspaceFolder,
      renameWorkspaceEntry,
      deleteWorkspaceEntries,
      setEditorWordWrap,
      setCompareSideBySide,
      setFileCompareMode,
      setFileLanguageOverride,
      setFileMarkdownPreview,
      requestRevealInFiles,
      grantResourceShare,
      setResourceSharePolicy,
      revokeResourceShare,
      updateWorkerAccountSlot,
      logoutWorkerAccountSlot,
      requestBorrowWorkerAccountSlot,
      startWorkerLoginSession,
      getWorkerLoginSession,
      submitWorkerLoginSession,
      cancelWorkerLoginSession,
      subscribeWorkerLoginUpdates,
      createTeam,
      updateTeam,
      deleteTeam,
      addTeamMember,
      removeTeamMember,
      getIdentity,
      getProject,
      getThreadAccess,
      canViewProject,
      canManageProject,
      canDeleteProject,
      canMoveThreadToProject,
      canPinThread,
      isThreadUserPinned,
      isThreadUserArchived,
      getVisibleProjects,
      getVisibleThreads,
      getPendingMailHoldsForThread,
      getVisiblePendingMailHolds,
      getUnreadCountForThread,
      getUnhandledMentionsForViewer,
      getSubscribedUpdatesForViewer,
      getDashboardActionableCount,
      computeThreadWakePlan,
      getThreadWorkspaceSlug,
    }),
    [
      bootstrapSettled,
      backendConnected,
      streamReconnecting,
      peeringEnabled,
      authState,
      completeOnboarding,
      isSiteAdmin,
      resourceShares,
      approvalHistory,
      theme,
      viewer,
      sites,
      identities,
      workerResources,
      workerAccounts,
      teams,
      cronjobs,
      cronjobModalState,
      secrets,
      projects,
      threads,
      centerView,
      settingsSection,
      activeProjectId,
      activeThreadId,
      scrollTargetSeq,
      threadFocusSeq,
      sidebarSearch,
      sidebarFilter,
      timelineFilter,
      rightPanelOpen,
      rightPanelMode,
      fileBrowserOpen,
      selectedRunIdByThread,
      openTabsByThread,
      previewTabByThread,
      activeFileByThread,
      filesByThread,
      foldersByThread,
      gitByThread,
      compareFileByThread,
      languageOverridesByThread,
      markdownPreviewByThread,
      revealFileRequest,
      editorWordWrap,
      compareSideBySide,
      composerDraftByThread,
      composerAttachmentsByThread,
      replyTargetByThread,
      composerQuotesByThread,
      composerQuoteModeByThread,
      skippedWakeByThread,
      collapsedGroupsByThread,
      collapsedNodesByThread,
      compactedContextByThread,
      wikiByProject,
      activeWikiSlugByProject,
      wikiDraftMode,
      wikiDraftGroup,
      wikiDraftTitle,
      wikiDraftBody,
      userPinnedByViewer,
      userArchivedByViewer,
      archivedThreadsOpen,
      collapsedProjectsByViewer,
      userThreadDraftsByViewer,
      mailHolds,
      mailGatePolicy,
      identityPopover,
      directoryOpen,
      newThreadModalOpen,
      newThreadDefaultProjectId,
      spawnAgentModalOpen,
      spawnAgentOriginThreadId,
      lastAgentRename,
      newProjectModalOpen,
      setTheme,
      openDashboard,
      openGlobalWiki,
      openCronjobsPage,
      openCronjobModal,
      closeCronjobModal,
      createCronjob,
      updateCronjob,
      deleteCronjob,
      runCronjobNow,
      fetchCronjobRuns,
      createUserSecret,
      updateUserSecret,
      deleteUserSecret,
      fetchUserSecretAccesses,
      mintSecretLeases,
      revokeSecretLease,
      openUserSettings,
      openProjectDashboard,
      openProjectWiki,
      openThread,
      setThreadFocusSeq,
      setSidebarSearch,
      setSidebarFilter,
      setTimelineFilter,
      setIdentityPopover,
      setDirectoryOpen,
      openNewThreadModal,
      closeNewThreadModal,
      saveThreadDraft,
      deleteThreadDraft,
      setNewProjectModalOpen,
      selectThreadRun,
      openRunInspector,
      markMentionHandled,
      markAllMentionsHandled,
      markThreadRead,
      markAllThreadsRead,
      createProject,
      renameProject,
      updateProjectStyle,
      deleteProject,
      toggleProjectFolderCollapsed,
      addProjectMember,
      updateProjectMemberPermission,
      removeProjectMember,
      updateProjectDescription,
      selectProjectWikiPage,
      startNewWikiPage,
      startEditWikiPage,
      updateWikiDraft,
      cancelWikiPageEdit,
      saveProjectWikiPage,
      deleteProjectWikiPage,
      moveThreadToProject,
      toggleThreadPinned,
      toggleUserThreadPinned,
      toggleUserThreadArchived,
      setArchivedThreadsOpen,
      createThread,
      toggleThreadStatus,
      setThreadSummaryAgent,
      refreshThreadSummary,
      updateThreadSummaryManual,
      setViewerThreadSubscribed,
      setAgentTriggerPolicy,
      unsubscribeParticipant,
      spawnAgent,
      spawnAndOpenAgentProfile,
      updateAgent,
      archiveAgent,
      openSpawnAgentModal,
      closeSpawnAgentModal,
      setComposerDraft,
      insertTextIntoComposer,
      addComposerAttachment,
      removeComposerAttachment,
      setReplyTarget,
      addComposerQuote,
      removeComposerQuote,
      clearComposerQuotes,
      setComposerQuoteMode,
      toggleSkipWakeTarget,
      restoreAllWakeTargets,
      submitPost,
      steerAgentRun,
      cancelAgentRun,
      reconcileAgentRun,
      hydrateRunFrames,
      toggleConversationGroupCollapsed,
      setAllPreviousGroupsCollapsed,
      toggleRedditCommentCollapsed,
      setAllRedditBranchesCollapsed,
      canDecideMailHold,
      decideMailGateHold,
      setSenderPaused,
      setTargetInboundHold,
      openThreadInfoPanel,
      openStudioEditorAlone,
      toggleRightPanelMode,
      openAttachmentInEditor,
      toggleFileBrowser,
      setFileBrowserOpen,
      openWorkspaceFile,
      pinEditorTab,
      reorderEditorTabs,
      closeEditorTab,
      closeEditorTabs,
      updateWorkspaceFileContent,
      saveWorkspaceFile,
      createWorkspaceFile,
      createWorkspaceFolder,
      renameWorkspaceEntry,
      deleteWorkspaceEntries,
      setEditorWordWrap,
      setCompareSideBySide,
      setFileCompareMode,
      setFileLanguageOverride,
      setFileMarkdownPreview,
      requestRevealInFiles,
      grantResourceShare,
      setResourceSharePolicy,
      revokeResourceShare,
      updateWorkerAccountSlot,
      logoutWorkerAccountSlot,
      requestBorrowWorkerAccountSlot,
      startWorkerLoginSession,
      getWorkerLoginSession,
      submitWorkerLoginSession,
      cancelWorkerLoginSession,
      subscribeWorkerLoginUpdates,
      createTeam,
      updateTeam,
      deleteTeam,
      addTeamMember,
      removeTeamMember,
      getIdentity,
      getProject,
      getThreadAccess,
      canViewProject,
      canManageProject,
      canDeleteProject,
      canMoveThreadToProject,
      canPinThread,
      isThreadUserPinned,
      isThreadUserArchived,
      getVisibleProjects,
      getVisibleThreads,
      getPendingMailHoldsForThread,
      getVisiblePendingMailHolds,
      getUnreadCountForThread,
      getUnhandledMentionsForViewer,
      getSubscribedUpdatesForViewer,
      getDashboardActionableCount,
      computeThreadWakePlan,
      getThreadWorkspaceSlug,
    ],
  );

  return <StudioContext.Provider value={value}>{children}</StudioContext.Provider>;
}
