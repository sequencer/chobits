import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type {
  AgentSpawnRequest, ApprovalHistoryItem, Attachment, CenterViewMode, ComposerQuoteItem, Cronjob, CronjobModalState,
  DecideSpawnRequestInput, ExecutionGateHold, ExecutionGatePolicy, Identity, IdentityPopoverState, MultiQuoteMode,
  NewThreadDraft, PendingThreadSubmission, Project, ProjectPermission, ProjectWikiPage, ReplyTarget, ResourceShare,
  RightPanelMode, SettingsSection, SiteInfo, StudioTeam, ThemeMode, Thread, ThreadEventItem,
  ThreadFuseDraft, ThreadInvitation, ThreadPostItem, ThreadRunItem, TimelineFilter, UpdateAgentInput, UserSecret,
  WorkerAccountSlot, WorkerLoginSession, WorkerResource, WorkspaceFile, WorkspaceGitRepo,
} from '../types/models';
import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId } from '../types/models';
import { formatStructuredQuoteBlock } from '../lib/threadStream';
import * as api from './httpClient';
import type { StudioBootstrapResponse } from './httpClient';
import { createFrameRequests } from './streamRecovery';
import { contiguousFrameSeq, mergeRunFrames, needsRunFrames } from './runStream';
import { parseFileLink } from '../files/paths';
import {
  formatMentionHandle, prettifyComposerText, replaceAgentMentionHandles,
} from '../lib/identityPrettifier';
import { recordMintedSecretLeases } from '../lib/secretLeaseTokens';
import { isRemoteThread, parseStudioLocation } from '../lib/studioRouter';
import { StudioContext, StudioStoreContext } from './studioContext';
import type {
  ExecutionGateDecisionResult, StudioApi, StudioContextValue, StudioSelectorStore,
} from './studioContext';
import { StudioDomProvider } from './studioDomContext';
import { computeWakePlan, extractMentions } from './wakePlan';
import type { AuthenticatedSession } from './sessionStore';
import { useOptionalI18n } from '../i18n';
import { tStore, type StoreMessageKey } from '../i18n/storeMessages';
import {
  canDeleteProjectHelper, canManageProjectHelper, canMoveThreadToProjectHelper,
  canPinProjectThreadHelper, canTalkInProjectHelper, canViewProjectHelper,
  getProjectRoleHelper, getSameSiteShareTargetsHelper, getThreadAccessHelper, sameIdentity,
  type ProjectRoleInfo,
} from './studioPermissions';
import {
  EMPTY_EXECUTION_GATE_POLICY, buildCreatePostWirePayloadHelper, buildCreateThreadWirePayloadHelper,
  computeExpiryIso, defaultRightPanelOpen, deleteProjectFromStateHelper, deleteThreadDraftHelper,
  deriveThreadTitle, errMessage, getMaxSeq, getThreadWorkspaceSlugHelper,
  isRelatedHoldWarningDetails, isThreadUserPinnedHelper, makeEventItem, markPostsReadForViewer,
  mergeThreadPreservingLiveRuns, normalizeThreadParticipants, nowTime, reconcileInitialRouteState,
  resolveSelectedRunHelper, shortHex, toggleProjectFolderCollapsedHelper, toggleUserPinnedListHelper,
  updateProjectStyleHelper, upsertById, upsertThreadDraftHelper, validateAgentName,
} from './studioHelpers';
import { useStudioDerived } from './studioDerived';
import { useStudioHistorySync } from './studioHistorySync';
import { useStudioEventStream } from './studioEventStream';

export {
  buildCreatePostWirePayloadHelper,
  buildCreateThreadWirePayloadHelper,
  canDeleteProjectHelper,
  canManageProjectHelper,
  canMoveThreadToProjectHelper,
  canPinProjectThreadHelper,
  canTalkInProjectHelper,
  canViewProjectHelper,
  deleteProjectFromStateHelper,
  deleteThreadDraftHelper,
  deriveThreadTitle,
  getProjectRoleHelper,
  getSameSiteShareTargetsHelper,
  getThreadAccessHelper,
  type ProjectRoleInfo,
  getThreadWorkspaceSlugHelper,
  isThreadUserPinnedHelper,
  mergeThreadPreservingLiveRuns,
  resolveSelectedRunHelper,
  toggleProjectFolderCollapsedHelper,
  toggleUserPinnedListHelper,
  updateProjectStyleHelper,
  upsertThreadDraftHelper,
  validateAgentName,
};

const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;

const PERM_KEYS: Record<ProjectPermission, StoreMessageKey> = {
  admin: 'permAdmin',
  talk: 'permTalk',
  read: 'permRead',
};

type MutableSelectorStore = StudioSelectorStore & {
  snapshot: StudioContextValue;
  listeners: Set<() => void>;
  channels: { draft: Set<() => void>; search: Set<() => void> };
};

export interface StudioProviderProps {
  children: ReactNode;
  session?: AuthenticatedSession;
  onSessionSwitch?: (nextBootstrap: StudioBootstrapResponse) => void;
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

function requireSeedBootstrap(
  session: AuthenticatedSession | undefined,
  initialBootstrap: Partial<StudioBootstrapResponse> | undefined,
): Partial<StudioBootstrapResponse> {
  const seed = session?.bootstrap ?? initialBootstrap;
  if (!seed) {
    throw new Error('StudioProvider requires an authenticated session or an initialBootstrap fixture');
  }
  return seed;
}

export function StudioProvider({ children, session, onSessionSwitch, initialBootstrap }: StudioProviderProps) {
  const seedBootstrap = requireSeedBootstrap(session, initialBootstrap);
  const isLiveSession = Boolean(session);
  const i18n = useOptionalI18n();
  const i18nRef = useRef(i18n);
  const initialRoute = useMemo(() => parseStudioLocation(typeof window !== 'undefined' ? window.location : null), []);
  const normalizedInitialThreads = useMemo(
    () => normalizeThreadParticipants(seedBootstrap.threads ?? []),
    [seedBootstrap.threads],
  );
  const reconciledInit = useMemo(
    () =>
      reconcileInitialRouteState(
        initialRoute,
        normalizedInitialThreads,
        seedBootstrap.projects ?? [],
        seedBootstrap.viewer ?? '',
        Boolean(seedBootstrap.isSiteAdmin),
        isLiveSession,
      ),
    [initialRoute, isLiveSession, normalizedInitialThreads, seedBootstrap.isSiteAdmin, seedBootstrap.projects, seedBootstrap.viewer],
  );

  const bootstrapSettled = true;
  const backendConnected = isLiveSession;
  const [streamReconnecting, setStreamReconnecting] = useState(false);
  const backendConnectedRef = useRef(isLiveSession);
  const [peeringEnabled, setPeeringEnabled] = useState(() => Boolean(seedBootstrap.peeringEnabled));
  const [isSiteAdmin, setIsSiteAdmin] = useState(() => Boolean(seedBootstrap.isSiteAdmin));
  const [actionError, setActionError] = useState<{ id: number; message: string } | null>(null);
  const actionErrorSeqRef = useRef(0);
  const [resourceShares, setResourceShares] = useState<ResourceShare[]>(() => seedBootstrap.resourceShares ?? []);
  const [approvalHistory, setApprovalHistory] = useState<ApprovalHistoryItem[]>(() => seedBootstrap.approvalHistory ?? []);
  const [workerResources, setWorkerResources] = useState<WorkerResource[]>(() => seedBootstrap.workerResources ?? []);
  const [workerAccounts, setWorkerAccounts] = useState<WorkerAccountSlot[]>(() => seedBootstrap.workerAccounts ?? []);
  const [teams, setTeams] = useState<StudioTeam[]>(() => seedBootstrap.teams ?? []);
  const [cronjobs, setCronjobs] = useState<Cronjob[]>(() => seedBootstrap.cronjobs ?? []);
  const [cronjobModalState, setCronjobModalState] = useState<CronjobModalState>({ open: false });
  const [secrets, setSecrets] = useState<UserSecret[]>(() => seedBootstrap.secrets ?? []);
  const loginUpdateListenersRef = useRef<Set<(session: WorkerLoginSession) => void>>(new Set());

  const [theme, setThemeState] = useState<ThemeMode>(() => seedBootstrap.preferences?.theme ?? 'light');
  const [viewer, setViewerState] = useState(() => seedBootstrap.viewer ?? '');
  const [sites, setSites] = useState<SiteInfo[]>(() => seedBootstrap.sites ?? []);
  const [identities, setIdentities] = useState<Identity[]>(() => seedBootstrap.identities ?? []);
  const [projects, setProjects] = useState<Project[]>(() => seedBootstrap.projects ?? []);
  const [threads, setThreads] = useState<Thread[]>(() => normalizedInitialThreads);

  const [centerView, setCenterView] = useState<CenterViewMode>(reconciledInit.centerView);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(() => initialRoute.settingsSection ?? 'general');
  const [activeProjectId, setActiveProjectId] = useState<string | null>(reconciledInit.projectId);
  const [activeThreadId, setActiveThreadId] = useState(reconciledInit.threadId);
  const [scrollTargetSeq, setScrollTargetSeq] = useState<{ seq: number; nonce: number } | null>(() =>
    initialRoute.postSeq !== undefined ? { seq: initialRoute.postSeq, nonce: 1 } : null,
  );
  const [threadFocusSeq, setThreadFocusSeqState] = useState<number | null>(() => initialRoute.focusSeq ?? null);

  const [selectorStore] = useState<MutableSelectorStore>(() => {
    const listeners = new Set<() => void>();
    const channels = { draft: new Set<() => void>(), search: new Set<() => void>() };
    const store: MutableSelectorStore = {
      snapshot: undefined as unknown as StudioContextValue,
      listeners,
      channels,
      actions: undefined as unknown as StudioApi,
      getSnapshot: () => store.snapshot,
      subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
      subscribeChannel: (ch, listener) => {
        const set = channels[ch];
        set.add(listener);
        return () => { set.delete(listener); };
      },
    };
    return store;
  });
  const sidebarSearchRef = useRef('');
  const sidebarSearch = sidebarSearchRef.current;
  const setSidebarSearchState = useCallback((next: string) => {
    if (sidebarSearchRef.current === next) return;
    sidebarSearchRef.current = next;
    if (selectorStore.snapshot) selectorStore.snapshot = { ...selectorStore.snapshot, sidebarSearch: next };
    for (const listener of selectorStore.channels.search) listener();
  }, [selectorStore]);
  const [timelineFilter, setTimelineFilterState] = useState<TimelineFilter>('conversation');
  const [rightPanelOpen, setRightPanelOpen] = useState(initialRoute.rightPanelOpen ?? defaultRightPanelOpen());
  const [rightPanelMode, setRightPanelMode] = useState<RightPanelMode>(initialRoute.rightPanelMode ?? 'info');
  const [fileBrowserOpen, setFileBrowserOpenState] = useState(initialRoute.fileBrowserOpen ?? false);
  const [selectedRunIdByThread, setSelectedRunIdByThread] = useState<Record<string, string | null>>({});

  const [openTabsByThread, setOpenTabsByThread] = useState<Record<string, string[]>>(() =>
    reconciledInit.initialEditorFileForThread
      ? { [reconciledInit.initialEditorFileForThread.threadId]: [reconciledInit.initialEditorFileForThread.file] }
      : {},
  );
  const [previewTabByThread, setPreviewTabByThread] = useState<Record<string, string | null>>({});
  const [activeFileByThread, setActiveFileByThread] = useState<Record<string, string | null>>(() =>
    reconciledInit.initialEditorFileForThread
      ? { [reconciledInit.initialEditorFileForThread.threadId]: reconciledInit.initialEditorFileForThread.file }
      : {},
  );
  const [filesByThread, setFilesByThread] = useState<Record<string, WorkspaceFile[]>>(() => seedBootstrap.filesByThread ?? {});
  const [foldersByThread, setFoldersByThread] = useState<Record<string, string[]>>(() => seedBootstrap.foldersByThread ?? {});
  const [gitByThread, setGitByThread] = useState<Record<string, WorkspaceGitRepo>>(() => seedBootstrap.gitByThread ?? {});
  const [compareFileByThread, setCompareFileByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [languageOverridesByThread, setLanguageOverridesByThread] = useState<Record<string, Record<string, string | undefined>>>({});
  const [markdownPreviewByThread, setMarkdownPreviewByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [revealFileRequest, setRevealFileRequest] = useState<{ threadId: string; path: string; nonce: number } | null>(null);
  const [editorWordWrap, setEditorWordWrapState] = useState(() => Boolean(seedBootstrap.preferences?.editorWordWrap));
  const [compareSideBySide, setCompareSideBySideState] = useState(() => seedBootstrap.preferences?.compareSideBySide ?? true);

  const composerDraftByThreadRef = useRef<Record<string, string>>({});
  const composerDraftByThread = composerDraftByThreadRef.current;
  const setComposerDraftByThread = useCallback(
    (updater: Record<string, string> | ((prev: Record<string, string>) => Record<string, string>)) => {
      const prev = composerDraftByThreadRef.current;
      const next = typeof updater === 'function' ? updater(prev) : updater;
      if (next === prev) return;
      composerDraftByThreadRef.current = next;
      latestRef.current.composerDraftByThread = next;
      if (selectorStore.snapshot) selectorStore.snapshot = { ...selectorStore.snapshot, composerDraftByThread: next };
      for (const listener of selectorStore.channels.draft) listener();
    },
    [selectorStore],
  );
  const [composerAttachmentsByThread, setComposerAttachmentsByThread] = useState<Record<string, Attachment[]>>({});
  const [replyTargetByThread, setReplyTargetByThread] = useState<Record<string, ReplyTarget | null>>({});
  const [composerQuotesByThread, setComposerQuotesByThread] = useState<Record<string, ComposerQuoteItem[]>>({});
  const [composerQuoteModeByThread, setComposerQuoteModeByThread] = useState<Record<string, MultiQuoteMode>>({});
  const [skippedWakeByThread, setSkippedWakeByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [wikiByProject, setWikiByProject] = useState<Record<string, ProjectWikiPage[]>>(() => seedBootstrap.wikiByProject ?? {});
  const [activeWikiSlugByProject, setActiveWikiSlugByProject] = useState<Record<string, string>>(() =>
    initialRoute.projectId && initialRoute.wikiSlug ? { [initialRoute.projectId]: initialRoute.wikiSlug } : {},
  );
  const [wikiDraftMode, setWikiDraftMode] = useState<'view' | 'edit' | 'new'>('view');
  const [wikiDraftGroup, setWikiDraftGroup] = useState('');
  const [wikiDraftTitle, setWikiDraftTitle] = useState('');
  const [wikiDraftBody, setWikiDraftBody] = useState('');
  const [userPinnedByViewer, setUserPinnedByViewer] = useState<Record<string, string[]>>(() => {
    if (seedBootstrap.userPinnedByViewer) return seedBootstrap.userPinnedByViewer;
    if (seedBootstrap.userPinnedThreads && seedBootstrap.viewer) {
      return { [seedBootstrap.viewer]: seedBootstrap.userPinnedThreads };
    }
    return {};
  });
  const [userArchivedByViewer, setUserArchivedByViewer] = useState<Record<string, string[]>>(() => {
    if (seedBootstrap.userArchivedByViewer) return seedBootstrap.userArchivedByViewer;
    if (seedBootstrap.userArchivedThreads && seedBootstrap.viewer) {
      return { [seedBootstrap.viewer]: seedBootstrap.userArchivedThreads };
    }
    return {};
  });
  const [archivedThreadsOpen, setArchivedThreadsOpenState] = useState(false);
  const [collapsedProjectsByViewer, setCollapsedProjectsByViewer] = useState<Record<string, Record<string, boolean>>>({});
  const [userThreadDraftsByViewer, setUserThreadDraftsByViewer] = useState<Record<string, NewThreadDraft[]>>(() => {
    const clamped: Record<string, NewThreadDraft[]> = {};
    if (seedBootstrap.userThreadDraftsByViewer) {
      for (const [k, list] of Object.entries(seedBootstrap.userThreadDraftsByViewer)) {
        clamped[k] = list.slice(0, 1);
      }
    } else if (seedBootstrap.userThreadDrafts && seedBootstrap.viewer) {
      clamped[seedBootstrap.viewer] = seedBootstrap.userThreadDrafts.slice(0, 1);
    }
    return clamped;
  });
  const [executionHolds, setExecutionHolds] = useState<ExecutionGateHold[]>(() => seedBootstrap.executionHolds ?? []);
  const [invitations, setInvitations] = useState<ThreadInvitation[]>(() => seedBootstrap.invitations ?? []);
  const [spawnRequests, setSpawnRequests] = useState<AgentSpawnRequest[]>(() => seedBootstrap.spawnRequests ?? []);
  const [executionGatePolicy, setExecutionGatePolicy] = useState<ExecutionGatePolicy>(() => seedBootstrap.executionGatePolicy ?? EMPTY_EXECUTION_GATE_POLICY);
  const [identityPopover, setIdentityPopoverState] = useState<IdentityPopoverState>(null);
  const [directoryOpen, setDirectoryOpenState] = useState(false);
  const [newThreadModalOpen, setNewThreadModalOpen] = useState(false);
  const [newThreadDefaultProjectId, setNewThreadDefaultProjectId] = useState<string | null>(null);
  const [spawnAgentModalOpen, setSpawnAgentModalOpen] = useState(false);
  const [spawnAgentOriginThreadId, setSpawnAgentOriginThreadId] = useState<string | null>(null);
  const [lastAgentRename, setLastAgentRename] = useState<{ fromAddress: string; toAddress: string; seq: number } | null>(null);
  const [newProjectModalOpen, setNewProjectModalOpenState] = useState(false);

  const frameRequests = useMemo(createFrameRequests, []);
  useEffect(() => () => frameRequests.clear(), [frameRequests]);

  const scrollNonceRef = useRef(initialRoute.postSeq !== undefined ? 1 : 0);
  const loadedWorkspacesRef = useRef<Set<string>>(new Set());
  const pendingArchiveOpsRef = useRef(0);
  const optimisticSwapRef = useRef(false);
  const skipNextHistoryWriteRef = useRef(false);
  const hasSyncedInitialUrlRef = useRef(false);
  const userNavigatedRef = useRef(false);
  const lastWrittenPathRef = useRef(typeof window !== 'undefined' ? window.location.pathname : '/');
  const lastWrittenFocusRef = useRef<number | null>(initialRoute.focusSeq ?? null);
  const replaceNextFocusRef = useRef(false);

  const derived = useStudioDerived({
    identities,
    projects,
    threads,
    executionHolds,
    spawnRequests,
    invitations,
    viewer,
    isSiteAdmin,
    userPinnedByViewer,
    userArchivedByViewer,
    skippedWakeByThread,
  });
  const {
    projectsById,
    threadsById,
    getIdentity,
    getProject,
    getThreadAccess,
    canViewProject,
    canTalkInProject,
    canManageProject,
    getProjectRole,
    canDeleteProject,
    canMoveThreadToProject,
    canPinThread,
    isThreadUserPinned,
    isThreadUserArchived,
    getPendingExecutionHoldsForThread,
    getVisiblePendingExecutionHolds,
    getPendingInvitationsForThread,
    getPendingInvitationsForViewer,
    getPendingSpawnRequestsForThread,
    getVisiblePendingSpawnRequests,
    getVisibleProjects,
    getVisibleThreads,
    getUnreadCountForThread,
    getUnhandledMentionsForViewer,
    getSubscribedUpdatesForViewer,
    getDashboardActionableCount,
    computeThreadWakePlan,
    getThreadWorkspaceSlug,
  } = derived;

  const latestState = {
    bootstrapSettled, isSiteAdmin, viewer, identities, workerResources, projects, threads,
    projectsById, threadsById, executionHolds, invitations, spawnRequests, resourceShares, centerView, activeProjectId, activeThreadId,
    rightPanelOpen, rightPanelMode, openTabsByThread, previewTabByThread, activeFileByThread,
    filesByThread, gitByThread, composerDraftByThread, composerAttachmentsByThread,
    replyTargetByThread, composerQuotesByThread, composerQuoteModeByThread, skippedWakeByThread,
    wikiByProject, activeWikiSlugByProject, userPinnedByViewer, userArchivedByViewer,
    userThreadDraftsByViewer, getProject, getThreadAccess, canPinThread,
  };
  const latestRef = useRef(latestState);

  const applyBootstrap = useCallback((data: StudioBootstrapResponse) => {
    if (typeof data.peeringEnabled === 'boolean') setPeeringEnabled(data.peeringEnabled);
    const nextAdmin = typeof data.isSiteAdmin === 'boolean' ? data.isSiteAdmin : latestRef.current.isSiteAdmin;
    if (typeof data.isSiteAdmin === 'boolean') {
      latestRef.current.isSiteAdmin = data.isSiteAdmin;
      setIsSiteAdmin(data.isSiteAdmin);
    }
    if (data.viewer) setViewerState(data.viewer);
    if (Array.isArray(data.sites)) setSites(data.sites);
    if (Array.isArray(data.identities)) setIdentities(data.identities);
    if (Array.isArray(data.workerResources)) setWorkerResources(data.workerResources);
    if (Array.isArray(data.workerAccounts)) setWorkerAccounts(data.workerAccounts);
    if (Array.isArray(data.teams)) setTeams(data.teams);
    if (Array.isArray(data.cronjobs)) setCronjobs(data.cronjobs);
    if (Array.isArray(data.secrets)) setSecrets(data.secrets);
    if (data.viewer) {
      if (Array.isArray(data.userPinnedThreads)) {
        setUserPinnedByViewer((p) => ({ ...p, [data.viewer]: data.userPinnedThreads! }));
      }
      if (Array.isArray(data.userArchivedThreads)) {
        setUserArchivedByViewer((p) => ({ ...p, [data.viewer]: data.userArchivedThreads! }));
      }
      if (Array.isArray(data.userThreadDrafts)) {
        setUserThreadDraftsByViewer((p) => ({ ...p, [data.viewer]: data.userThreadDrafts! }));
      }
    }
    if (Array.isArray(data.projects)) {
      setProjects(data.projects);
      setActiveProjectId((curPid) => {
        if (!curPid || isUncategorizedProjectId(curPid) || data.projects.some((p) => p.id === curPid)) return curPid;
        setCenterView((v) => (v === 'project' || v === 'project-wiki' ? 'project' : v));
        return UNCATEGORIZED_PROJECT_ID;
      });
    }
    if (Array.isArray(data.threads)) {
      const normalized = normalizeThreadParticipants(data.threads);
      setThreads((prev) => {
        const prevMap = new Map(prev.map((pt) => [pt.id, pt]));
        return normalized.map((nt) => mergeThreadPreservingLiveRuns(prevMap.get(nt.id), nt));
      });
      const nextProjMap = new Map((Array.isArray(data.projects) ? data.projects : []).map((pr) => [pr.id, pr]));
      const nextViewer = data.viewer || '';
      setActiveThreadId((prevId) => {
        if (prevId && normalized.some((t) => t.id === prevId)) return prevId;
        return (
          normalized.find((t) =>
            getThreadAccessHelper(t, t.projectId ? (nextProjMap.get(t.projectId) ?? null) : null, nextViewer, nextAdmin).canRead,
          )?.id ??
          normalized[0]?.id ??
          ''
        );
      });
    }
    if (data.wikiByProject) setWikiByProject(data.wikiByProject);
    if (data.executionHolds) setExecutionHolds(data.executionHolds);
    if (Array.isArray(data.invitations)) setInvitations(data.invitations);
    if (Array.isArray(data.spawnRequests)) setSpawnRequests(data.spawnRequests);
    if (data.executionGatePolicy) setExecutionGatePolicy(data.executionGatePolicy);
    if (data.resourceShares) setResourceShares(data.resourceShares);
    if (Array.isArray(data.approvalHistory)) setApprovalHistory(data.approvalHistory);
    if (data.filesByThread) setFilesByThread((prev) => ({ ...prev, ...data.filesByThread }));
    if (data.foldersByThread) setFoldersByThread((prev) => ({ ...prev, ...data.foldersByThread }));
    if (data.gitByThread) setGitByThread((prev) => ({ ...prev, ...data.gitByThread }));
    if (data.userPinnedByViewer) setUserPinnedByViewer(data.userPinnedByViewer);
    else if (data.userPinnedThreads && data.viewer) setUserPinnedByViewer((prev) => ({ ...prev, [data.viewer]: data.userPinnedThreads! }));
    if (pendingArchiveOpsRef.current === 0) {
      if (data.userArchivedByViewer) setUserArchivedByViewer(data.userArchivedByViewer);
      else if (data.userArchivedThreads && data.viewer) setUserArchivedByViewer((prev) => ({ ...prev, [data.viewer]: data.userArchivedThreads! }));
    }
    if (data.userThreadDraftsByViewer) {
      const clamped: Record<string, NewThreadDraft[]> = {};
      for (const [k, list] of Object.entries(data.userThreadDraftsByViewer)) clamped[k] = list.slice(0, 1);
      setUserThreadDraftsByViewer(clamped);
    } else if (data.userThreadDrafts && data.viewer) {
      setUserThreadDraftsByViewer((prev) => ({ ...prev, [data.viewer]: data.userThreadDrafts!.slice(0, 1) }));
    }
    if (data.preferences?.theme) setThemeState(data.preferences.theme);
    if (data.preferences?.locale === 'zh-CN' || data.preferences?.locale === 'en') {
      i18nRef.current?.syncLocale(data.preferences.locale);
    }
    if (typeof data.preferences?.editorWordWrap === 'boolean') setEditorWordWrapState(data.preferences.editorWordWrap);
    if (typeof data.preferences?.compareSideBySide === 'boolean') setCompareSideBySideState(data.preferences.compareSideBySide);
  }, []);

  useEffect(() => {
    if (!i18n) return undefined;
    return i18n.subscribeUserLocaleChange((nextLocale) => {
      if (backendConnectedRef.current) {
        void api.apiUpdatePreferences({ locale: nextLocale }).catch((err) => {
          console.warn('Failed to persist locale preference:', err);
        });
      }
    });
  }, [i18n]);

  const refreshBootstrapFromBackend = useCallback(async () => {
    try {
      applyBootstrap(await api.fetchStudioBootstrap());
    } catch (err) {
      if (!api.parseAuthErrorFromApiError(err)) {
        console.warn('Failed to refresh studio bootstrap:', err);
      }
    }
  }, [applyBootstrap]);

  const handleMutationFailure = useCallback(
    (err: unknown, options?: { reconcile?: boolean }) => {
      if (api.parseAuthErrorFromApiError(err)) return;
      const loc = i18nRef.current?.locale ?? 'zh-CN';
      setActionError({
        id: ++actionErrorSeqRef.current,
        message: errMessage(err, tStore(loc, 'actionErrorFallback')),
      });
      if (options?.reconcile !== false) {
        void refreshBootstrapFromBackend();
      }
    },
    [refreshBootstrapFromBackend],
  );

  const loadThreadWorkspace = useCallback(async (threadId: string, force = false) => {
    if (!backendConnectedRef.current || !threadId) return;
    if (!force && loadedWorkspacesRef.current.has(threadId)) return;
    loadedWorkspacesRef.current.add(threadId);
    const [filesRes, gitRes] = await Promise.allSettled([api.apiListWorkspaceFiles(threadId), api.apiGetWorkspaceGitStatus(threadId)]);
    if (filesRes.status === 'fulfilled' && filesRes.value) {
      const serverFiles = filesRes.value.files ?? [];
      setFilesByThread((prev) => {
        const dirtyMap = new Map((prev[threadId] ?? []).filter((f) => f.content !== f.savedContent).map((f) => [f.path, f]));
        return { ...prev, [threadId]: serverFiles.map((sf) => { const d = dirtyMap.get(sf.path); return d ? { ...sf, content: d.content } : sf; }) };
      });
      if (filesRes.value.folders) setFoldersByThread((prev) => ({ ...prev, [threadId]: filesRes.value.folders! }));
    }
    if (gitRes.status === 'fulfilled' && gitRes.value) setGitByThread((prev) => ({ ...prev, [threadId]: gitRes.value }));
  }, []);

  const initialLocale = seedBootstrap.preferences?.locale;
  useEffect(() => {
    if (initialLocale === 'zh-CN' || initialLocale === 'en') {
      i18nRef.current?.syncLocale(initialLocale);
    }
  }, [initialLocale]);

  useStudioEventStream({
    isLiveSession,
    session,
    shouldLoadInitialWorkspace: reconciledInit.shouldLoadInitialWorkspace,
    initialThreadId: reconciledInit.threadId,
    applyBootstrap,
    onSessionSwitch,
    loadThreadWorkspace,
    latestRef,
    loginUpdateListenersRef,
    setStreamReconnecting,
    setThreads,
    setIdentities,
    setWorkerResources,
    setWorkerAccounts,
    setTeams,
    setExecutionGatePolicy,
    setExecutionHolds,
    setInvitations,
    setSpawnRequests,
    setResourceShares,
    setApprovalHistory,
    setCronjobs,
    setSecrets,
  });

  useStudioHistorySync({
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
    latestRef,
    backendConnectedRef,
    scrollNonceRef,
    optimisticSwapRef,
    skipNextHistoryWriteRef,
    hasSyncedInitialUrlRef,
    userNavigatedRef,
    lastWrittenPathRef,
    lastWrittenFocusRef,
    replaceNextFocusRef,
    loadThreadWorkspace,
    setCenterView,
    setSettingsSection,
    setActiveProjectId,
    setActiveThreadId,
    setThreadFocusSeqState,
    setRightPanelOpen,
    setRightPanelMode,
    setFileBrowserOpenState,
    setOpenTabsByThread,
    setActiveFileByThread,
    setScrollTargetSeq,
    setActiveWikiSlugByProject,
    setWikiDraftMode,
  });

  useEffect(() => {
    if (typeof document !== 'undefined') document.documentElement.dataset.theme = theme;
  }, [theme]);

  const inFlightDetailRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    if (!isLiveSession || centerView !== 'thread' || !activeThreadId) return;
    const thread = latestRef.current.threadsById.get(activeThreadId);
    if (!thread || thread.detailLoaded !== false) return;
    if (inFlightDetailRef.current.has(activeThreadId)) return;
    inFlightDetailRef.current.add(activeThreadId);
    void api.apiGetThread(activeThreadId)
      .then((detail) => {
        if (detail?.id) {
          setThreads((prev) =>
            prev.map((t) => (t.id === detail.id ? mergeThreadPreservingLiveRuns(t, detail) : t)),
          );
        }
      })
      .catch((err) => {
        console.warn('Failed to load thread detail:', err);
      })
      .finally(() => {
        inFlightDetailRef.current.delete(activeThreadId);
      });
  }, [isLiveSession, centerView, activeThreadId, threads, latestRef]);

  const actions = useMemo<StudioApi>(() => {
    const loc = () => i18nRef.current?.locale ?? 'zh-CN';
    const syncThread = (threadId: string, srv: Thread | undefined) => {
      if (srv?.id) setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
    };
    const syncProject = (projectId: string, srv: Project | undefined) => {
      if (srv?.id) setProjects((prev) => prev.map((p) => (p.id === projectId ? srv : p)));
    };
    const mapThread = (threadId: string, fn: (t: Thread) => Thread) =>
      setThreads((prev) => prev.map((t) => (t.id === threadId ? fn(t) : t)));
    const mapProject = (projectId: string, fn: (p: Project) => Project) =>
      setProjects((prev) => prev.map((p) => (p.id === projectId ? fn(p) : p)));
    const appendProjectEvent = (projectId: string, actor: string, action: string) =>
      setThreads((prev) => prev.map((t) => (t.projectId === projectId ? { ...t, items: [...t.items, makeEventItem(actor, action)] } : t)));
    const withCanTalk = (threadId: string) => {
      const cur = latestRef.current;
      const t = cur.threadsById.get(threadId);
      return t && cur.getThreadAccess(t).canTalk ? t : null;
    };
    const withCanAdmin = (threadId: string) => {
      const cur = latestRef.current;
      const t = cur.threadsById.get(threadId);
      return t && cur.getThreadAccess(t).canAdmin ? t : null;
    };
    const withCanManageProject = (projectId: string) => {
      const cur = latestRef.current;
      const p = cur.projectsById.get(projectId);
      return p && canManageProjectHelper(p, cur.viewer, cur.isSiteAdmin) ? p : null;
    };
    const runCatch = async <T,>(fn: () => Promise<T>, fallback?: string): Promise<T | { error: string }> => {
      try { return await fn(); } catch (err) { return { error: errMessage(err, fallback) }; }
    };
    const stripSlashes = (p: string) => p.trim().replace(/^\/+|\/+$/g, '');
    const commitLoginSlot = (loginSession: WorkerLoginSession) => {
      if (loginSession.status === 'completed' && loginSession.committedSlot) {
        setWorkerAccounts((prev) => upsertById(prev, loginSession.committedSlot!, true));
      }
    };
    const refreshSecretsBg = () => {
      void api.fetchUserSecrets().then((l) => { if (Array.isArray(l)) setSecrets(l); }).catch((err) => {
        console.warn('Failed to refresh secrets:', err);
      });
    };

    const apiObj: StudioApi = {
      setTheme(nextTheme) {
        setThemeState(nextTheme);
        if (backendConnectedRef.current) {
          void api.apiUpdatePreferences({ theme: nextTheme }).catch((err) => handleMutationFailure(err));
        }
      },
      openDashboard() { userNavigatedRef.current = true; setCenterView('dashboard'); setActiveProjectId(null); },
      openGlobalWiki() { userNavigatedRef.current = true; setCenterView('wiki'); setActiveProjectId(null); setWikiDraftMode('view'); },
      openCronjobsPage() { userNavigatedRef.current = true; setCenterView('cronjobs'); setActiveProjectId(null); },
      openCronjobModal(options) {
        setCronjobModalState({ open: true, editJob: options?.editJob ?? null, defaultKind: options?.defaultKind ?? 'cron', defaultThreadId: options?.defaultThreadId ?? null });
      },
      closeCronjobModal() { setCronjobModalState({ open: false }); },

      createCronjob: (input) => runCatch(async () => { const job = await api.apiCreateCronjob(input); setCronjobs((p) => upsertById(p, job, true)); return { job }; }),
      updateCronjob: (jobId, patch) => runCatch(async () => { const job = await api.apiUpdateCronjob(jobId, patch); setCronjobs((p) => p.map((j) => (j.id === job.id ? job : j))); return { job }; }),
      deleteCronjob: (jobId) => runCatch(async () => { await api.apiDeleteCronjob(jobId); setCronjobs((p) => p.filter((j) => j.id !== jobId)); return { deleted: true }; }),
      runCronjobNow: (jobId, forcePrompt = false) => runCatch(async () => {
        const res = await api.apiRunCronjobNow(jobId, forcePrompt);
        setCronjobs((p) => p.map((j) => (j.id === res.job.id ? res.job : j)));
        return { job: res.job, run: res.run };
      }),
      fetchCronjobRuns: (jobId) => runCatch(async () => {
        const detail = await api.fetchCronjobDetail(jobId);
        setCronjobs((p) => p.map((j) => (j.id === detail.job.id ? detail.job : j)));
        return { runs: detail.runs };
      }),

      createUserSecret: (input) => runCatch(async () => {
        const secret = await api.apiCreateUserSecret(input);
        setSecrets((p) => upsertById(p, secret).sort((a, b) => a.name.localeCompare(b.name)));
        return { secret };
      }),
      updateUserSecret: (secretId, patch) => runCatch(async () => {
        const secret = await api.apiUpdateUserSecret(secretId, patch);
        setSecrets((p) => p.map((s) => (s.id === secret.id ? secret : s)).sort((a, b) => a.name.localeCompare(b.name)));
        return { secret };
      }),
      deleteUserSecret: (secretId) => runCatch(async () => { await api.apiDeleteUserSecret(secretId); setSecrets((p) => p.filter((s) => s.id !== secretId)); return { deleted: true }; }),
      fetchUserSecretAccesses: (secretId) => runCatch(async () => ({ detail: await api.fetchUserSecretAccesses(secretId) })),
      mintSecretLeases: (input) => runCatch(async () => { const leases = await api.apiMintSecretLeases(input); recordMintedSecretLeases(leases); refreshSecretsBg(); return { leases }; }),
      revokeSecretLease: (leaseId) => runCatch(async () => { const lease = await api.apiRevokeSecretLease(leaseId); refreshSecretsBg(); return { lease }; }),

      openUserSettings(section = 'general') { userNavigatedRef.current = true; setSettingsSection(section); setCenterView('settings'); setActiveProjectId(null); },
      closeSpawnAgentModal() { setSpawnAgentModalOpen(false); setSpawnAgentOriginThreadId(null); },
      async spawnAgent(input) {
        const cur = latestRef.current;
        const worker = cur.workerResources.find((w) => w.address === input.workerAddress);
        if (!worker) return { error: tStore(loc(), 'selectWorkerRequired') };
        const nameErr = validateAgentName(input.name?.trim() ?? '', worker.site, cur.identities, loc());
        if (nameErr) return { error: nameErr };
        return runCatch(async () => {
          const created = await api.apiSpawnStudioAgent(input);
          setIdentities((p) => (p.some((i) => i.address === created.address) ? p.map((i) => (i.address === created.address ? created : i)) : [...p, created]));
          void refreshBootstrapFromBackend();
          return { identity: created };
        }, tStore(loc(), 'spawnAgentFailed'));
      },
      async spawnAndOpenAgentProfile(anchorEl, options) {
        const r = anchorEl?.getBoundingClientRect();
        const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
        const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
        const anchorRect = r && (r.width > 0 || r.height > 0)
          ? { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height }
          : { left: Math.round(vw / 2 - 120), right: Math.round(vw / 2 + 120), top: Math.round(vh / 2 - 160), bottom: Math.round(vh / 2 - 120), width: 240, height: 40 };
        const firstWorker = latestRef.current.workerResources[0];
        if (!firstWorker) return { error: tStore(loc(), 'selectWorkerRequired') };
        const res = await apiObj.spawnAgent({ workerAddress: firstWorker.address, originThreadId: options?.originThreadId ?? undefined });
        if (res.identity) { options?.onSpawned?.(res.identity); setIdentityPopoverState({ address: res.identity.address, anchorRect }); }
        return res;
      },
      openSpawnAgentModal(originThreadId) {
        setSpawnAgentOriginThreadId(originThreadId ?? null);
        setSpawnAgentModalOpen(true);
      },
      async updateAgent(address, input) {
        const cur = latestRef.current;
        const target = cur.identities.find((id) => id.address === address);
        if (!target) return { error: tStore(loc(), 'agentNotFound', { address }) };
        const nameErr = validateAgentName(input.name?.trim() ?? '', target.site, cur.identities, loc(), target.address);
        if (nameErr) return { error: nameErr };
        const { workerAddress: _w, ...safeInput } = input as UpdateAgentInput & { workerAddress?: string };
        return runCatch(async () => {
          const u = await api.apiUpdateStudioAgent(address, safeInput);
          setIdentities((p) => p.map((id) => (id.address === address || id.address === u.address ? u : id)));
          if (u.address !== address) {
            setThreads((p) => p.map((t) => ({
              ...t, summaryAgent: t.summaryAgent === address ? u.address : t.summaryAgent,
              participants: t.participants.map((pt) => (pt.address === address ? { ...pt, address: u.address } : pt)),
              items: t.items.map((it) => (it.type === 'run' && it.agent === address ? { ...it, agent: u.address } : it.type === 'post' && it.author === address ? { ...it, author: u.address } : it)),
            })));
            setComposerDraftByThread((p) => Object.fromEntries(Object.entries(p).map(([tid, txt]) => [tid, replaceAgentMentionHandles(txt, address, u.address)])));
            setIdentityPopoverState((p) => (p?.address === address ? { ...p, address: u.address } : p));
            setLastAgentRename((p) => ({ fromAddress: address, toAddress: u.address, seq: (p?.seq ?? 0) + 1 }));
          }
          void refreshBootstrapFromBackend();
          return { identity: u };
        }, tStore(loc(), 'updateAgentFailed'));
      },
      archiveAgent(address) {
        const archivedAt = nowTime();
        setIdentities((prev) => prev.map((id) => (id.address === address ? { ...id, status: 'archived', archived: true, archivedAt } : id)));
        setSpawnRequests((prev) =>
          prev.map((req) => (req.status === 'pending' && sameIdentity(req.requesterAddress, address) ? { ...req, status: 'cancelled' } : req)),
        );
        if (backendConnectedRef.current) {
          void api.apiArchiveStudioAgent(address)
            .then((u) => { if (u?.address) setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id))); })
            .catch((err) => handleMutationFailure(err));
        }
      },
      unarchiveAgent(address) {
        setIdentities((prev) =>
          prev.map((id) =>
            id.address === address ? { ...id, status: 'idle', archived: false, archivedAt: undefined } : id,
          ),
        );
        if (backendConnectedRef.current) {
          void api.apiUnarchiveStudioAgent(address)
            .then((u) => { if (u?.address) setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id))); })
            .catch((err) => handleMutationFailure(err));
        }
      },
      async deleteAgent(address) {
        try {
          await api.apiDeleteStudioAgent(address);
          setIdentities((prev) => prev.filter((id) => !sameIdentity(id.address, address)));
          setSpawnRequests((prev) =>
            prev.map((req) => (req.status === 'pending' && sameIdentity(req.requesterAddress, address) ? { ...req, status: 'cancelled' } : req)),
          );
          if (backendConnectedRef.current) void refreshBootstrapFromBackend();
          return { ok: true };
        } catch (err) {
          handleMutationFailure(err);
          return { ok: false, error: errMessage(err, 'Failed to delete agent') };
        }
      },

      openProjectDashboard(projectId) {
        const cur = latestRef.current;
        if (isUncategorizedProjectId(projectId)) { userNavigatedRef.current = true; setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setWikiDraftMode('view'); setCenterView('project'); return; }
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        userNavigatedRef.current = true; setActiveProjectId(projectId); setWikiDraftMode('view'); setCenterView('project');
      },
      openProjectWiki(projectId, slug) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        userNavigatedRef.current = true; setActiveProjectId(projectId);
        if (slug) setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: slug }));
        setWikiDraftMode('view'); setCenterView('project-wiki');
      },
      openThread(threadId, scrollToSeq) {
        const cur = latestRef.current;
        const target = cur.threadsById.get(threadId);
        if (!target || !cur.getThreadAccess(target).canRead) return;
        userNavigatedRef.current = true; setActiveThreadId(threadId); setCenterView('thread'); setActiveProjectId(null);
        if (threadId !== cur.activeThreadId || scrollToSeq === undefined) setThreadFocusSeqState(null);
        setScrollTargetSeq(scrollToSeq !== undefined ? { seq: scrollToSeq, nonce: ++scrollNonceRef.current } : null);
        mapThread(threadId, (t) => ({ ...t, items: markPostsReadForViewer(t.items, cur.viewer) }));
        if (backendConnectedRef.current) {
          void api.apiMarkThreadRead(threadId, getMaxSeq(target.items)).catch((err) => {
            console.warn('Failed to mark thread read:', err);
          });
          if (cur.rightPanelOpen && cur.rightPanelMode === 'editor') void loadThreadWorkspace(threadId);
        }
      },
      setThreadFocusSeq(seq, options) { userNavigatedRef.current = true; replaceNextFocusRef.current = Boolean(options?.replace); setThreadFocusSeqState(seq); },
      setSidebarSearch: setSidebarSearchState,
      setTimelineFilter: setTimelineFilterState,
      setIdentityPopover: setIdentityPopoverState,
      setDirectoryOpen: setDirectoryOpenState,
      openNewThreadModal(defaultProjectId) { setNewThreadDefaultProjectId(defaultProjectId ?? null); setNewThreadModalOpen(true); },
      closeNewThreadModal() { setNewThreadModalOpen(false); },
      saveThreadDraft(input) {
        const cur = latestRef.current;
        const existingId = input.id || cur.userThreadDraftsByViewer[cur.viewer]?.[0]?.id || null;
        const id = existingId || `draft-${shortHex(6)}`;
        const draft: NewThreadDraft = { id, title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent, updatedAt: nowTime() };
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], draft) }));
        if (backendConnectedRef.current) {
          const payload = { title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent };
          void (existingId ? api.apiUpdateThreadDraft(existingId, payload) : api.apiCreateThreadDraft(payload))
            .then((srv) => { if (srv?.id) setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], srv) })); })
            .catch((err) => handleMutationFailure(err));
        }
        return id;
      },
      deleteThreadDraft(draftId) {
        const cur = latestRef.current;
        const existingIds = (cur.userThreadDraftsByViewer[cur.viewer] ?? []).map((d) => d.id);
        const targets = draftId ? Array.from(new Set([draftId, ...existingIds])) : existingIds;
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: deleteThreadDraftHelper(p[cur.viewer] ?? [], draftId) }));
        if (backendConnectedRef.current) {
          for (const tid of targets) void api.apiDeleteThreadDraft(tid).catch((err) => handleMutationFailure(err));
        }
      },
      setNewProjectModalOpen: setNewProjectModalOpenState,
      selectThreadRun(threadId, runId) { setSelectedRunIdByThread((p) => ({ ...p, [threadId]: runId })); },
      openRunInspector(runId, threadId) {
        const cur = latestRef.current;
        const tid = threadId ?? cur.threads.find((t) => t.items.some((item) => item.type === 'run' && (item.runId === runId || item.id === runId)))?.id ?? cur.activeThreadId;
        if (tid) setSelectedRunIdByThread((p) => ({ ...p, [tid]: runId }));
        setRightPanelOpen(true); setRightPanelMode('runs');
      },

      markMentionHandled(threadId, postSeq) {
        const v = latestRef.current.viewer;
        mapThread(threadId, (t) => ({
          ...t,
          items: t.items.map((item) =>
            item.type === 'post' && item.seq === postSeq && item.unhandledMentionFor
              ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== v) } : item,
          ),
        }));
        if (backendConnectedRef.current) {
          void api.apiMarkMentionHandled(threadId, postSeq).catch((err) => handleMutationFailure(err));
        }
      },
      markAllMentionsHandled() {
        const cur = latestRef.current;
        const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
        setThreads((prev) => prev.map((t) => (!cur.getThreadAccess(t).canRead ? t : {
          ...t, items: t.items.map((item) => (item.type === 'post' && item.unhandledMentionFor?.includes(cur.viewer) ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== cur.viewer) } : item)),
        })));
        if (backendConnectedRef.current) {
          void api.apiHandleAllMentions(wm).catch((err) => handleMutationFailure(err));
        }
      },
      markThreadRead(threadId) {
        const cur = latestRef.current;
        const target = cur.threadsById.get(threadId);
        mapThread(threadId, (t) => ({ ...t, items: markPostsReadForViewer(t.items, cur.viewer) }));
        if (backendConnectedRef.current) {
          void api.apiMarkThreadRead(threadId, target ? getMaxSeq(target.items) : undefined).catch((err) => {
            console.warn('Failed to mark thread read:', err);
          });
        }
      },
      markAllThreadsRead() {
        const cur = latestRef.current;
        const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
        setThreads((prev) => prev.map((t) => (cur.getThreadAccess(t).canRead ? { ...t, items: markPostsReadForViewer(t.items, cur.viewer) } : t)));
        if (backendConnectedRef.current) {
          void api.apiMarkAllRead(wm).catch((err) => handleMutationFailure(err));
        }
      },

      createProject(input) {
        const v = latestRef.current.viewer;
        const id = `proj-${shortHex(5)}`;
        const createdAt = nowTime();
        const seen = new Set([v]);
        const currentLoc = loc();
        const members = (input.initialMembers ?? []).filter((m) => Boolean(m.address) && !seen.has(m.address) && (seen.add(m.address), true)).map((m) => ({ address: m.address, permission: m.permission, addedAt: createdAt }));
        const newProj: Project = {
          id,
          name: input.name.trim() || tStore(currentLoc, 'defaultProjectName'),
          description: input.description.trim() || tStore(currentLoc, 'defaultProjectDesc', { owner: formatMentionHandle(v) }),
          ...(input.icon ? { icon: input.icon } : {}),
          ...(input.color ? { color: input.color } : {}),
          status: 'active',
          creator: v,
          createdAt,
          members,
        };
        setProjects((p) => [newProj, ...p]);
        setWikiByProject((p) => ({
          ...p,
          [id]: [{
            slug: 'home',
            group: tStore(currentLoc, 'defaultWikiGroup'),
            title: tStore(currentLoc, 'defaultWikiTitle', { name: newProj.name }),
            body: `# ${newProj.name}\n\n${newProj.description}\n\n- ${tStore(currentLoc, 'defaultWikiAdminLabel')}：${formatMentionHandle(v)}\n`,
            updatedAt: createdAt,
            updatedBy: v,
          }],
        }));
        userNavigatedRef.current = true; setActiveProjectId(id); setCenterView('project'); setNewProjectModalOpenState(false);
        if (backendConnectedRef.current) {
          void api.apiCreateProject({ name: newProj.name, description: newProj.description, ...(input.icon ? { icon: input.icon } : {}), ...(input.color ? { color: input.color } : {}), initialMembers: members.map((m) => ({ address: m.address, permission: m.permission })) })
            .then((res) => {
              if (!res?.project) return;
              const srv = res.project; syncProject(id, srv);
              if (res.wiki) setWikiByProject((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.wiki!; return n; });
              if (id !== srv.id) optimisticSwapRef.current = true;
              setActiveProjectId((c) => (c === id ? srv.id : c));
            }).catch((err) => handleMutationFailure(err));
        }
        return id;
      },
      renameProject(projectId, name) {
        const proj = withCanManageProject(projectId);
        const cleanName = name.trim();
        if (!proj || !cleanName || cleanName === proj.name) return;
        mapProject(projectId, (p) => ({ ...p, name: cleanName }));
        if (backendConnectedRef.current) {
          void api.apiUpdateProject(projectId, { name: cleanName })
            .then((srv) => syncProject(projectId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      updateProjectStyle(projectId, patch) {
        if (!withCanManageProject(projectId)) return;
        setProjects((prev) => updateProjectStyleHelper(prev, projectId, patch));
        if (backendConnectedRef.current) {
          void api.apiUpdateProject(projectId, patch)
            .then((srv) => syncProject(projectId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      deleteProject(projectId) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canDeleteProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        const next = deleteProjectFromStateHelper(cur.projects, cur.threads, cur.userThreadDraftsByViewer[cur.viewer] ?? [], projectId);
        setProjects(next.projects); setThreads(next.threads);
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: next.drafts }));
        setWikiByProject((p) => { const c = { ...p }; delete c[projectId]; return c; });
        if ((cur.centerView === 'project' || cur.centerView === 'project-wiki') && cur.activeProjectId === projectId) {
          userNavigatedRef.current = true; setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setWikiDraftMode('view'); setCenterView('project');
        }
        if (backendConnectedRef.current) {
          void api.apiDeleteProject(projectId).catch((err) => handleMutationFailure(err));
        }
      },
      toggleProjectFolderCollapsed(projectId) {
        const v = latestRef.current.viewer;
        setCollapsedProjectsByViewer((prev) => ({ ...prev, [v]: toggleProjectFolderCollapsedHelper(prev[v] ?? {}, projectId) }));
      },
      addProjectMember(projectId, address, permission) {
        const cur = latestRef.current;
        const proj = withCanManageProject(projectId);
        if (!proj || !address || sameIdentity(address, proj.creator) || !cur.identities.some((i) => sameIdentity(i.address, address))) return;
        const addedAt = nowTime();
        mapProject(projectId, (p) => ({
          ...p,
          members: p.members.some((m) => sameIdentity(m.address, address))
            ? p.members.map((m) => (sameIdentity(m.address, address) ? { ...m, permission } : m))
            : [...p.members, { address, permission, addedAt }],
        }));
        appendProjectEvent(
          projectId,
          cur.viewer,
          tStore(loc(), 'evGrantedProjectPerm', {
            target: formatMentionHandle(address),
            project: proj.name,
            permission: tStore(loc(), PERM_KEYS[permission]),
          }),
        );
        if (backendConnectedRef.current) {
          void api.apiAddProjectMember(projectId, { address, permission })
            .then((srv) => syncProject(projectId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      updateProjectMemberPermission(projectId, address, permission) {
        const proj = withCanManageProject(projectId);
        if (!proj || !proj.members.some((m) => sameIdentity(m.address, address))) return;
        mapProject(projectId, (p) => ({ ...p, members: p.members.map((m) => (sameIdentity(m.address, address) ? { ...m, permission } : m)) }));
        appendProjectEvent(
          projectId,
          latestRef.current.viewer,
          tStore(loc(), 'evUpdatedProjectPerm', {
            target: formatMentionHandle(address),
            permission: tStore(loc(), PERM_KEYS[permission]),
          }),
        );
        if (backendConnectedRef.current) {
          void api.apiUpdateProjectMember(projectId, address, { permission })
            .then((srv) => syncProject(projectId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      removeProjectMember(projectId, address) {
        const proj = withCanManageProject(projectId);
        if (!proj || sameIdentity(address, proj.creator) || !proj.members.some((m) => sameIdentity(m.address, address))) return;
        mapProject(projectId, (p) => ({ ...p, members: p.members.filter((m) => !sameIdentity(m.address, address)) }));
        appendProjectEvent(
          projectId,
          latestRef.current.viewer,
          tStore(loc(), 'evRemovedProjectMember', { target: formatMentionHandle(address), project: proj.name }),
        );
        if (backendConnectedRef.current) {
          void api.apiRemoveProjectMember(projectId, address).catch((err) => handleMutationFailure(err));
        }
      },
      updateProjectDescription(projectId, description) {
        if (!withCanManageProject(projectId)) return;
        const clean = description.trim();
        mapProject(projectId, (p) => ({ ...p, description: clean }));
        if (backendConnectedRef.current) {
          void api.apiUpdateProject(projectId, { description: clean }).catch((err) => handleMutationFailure(err));
        }
      },
      selectProjectWikiPage(projectId, slug) { setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: slug })); setWikiDraftMode('view'); },
      startNewWikiPage(projectId, defaultGroup) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        setWikiDraftGroup(defaultGroup?.trim() || cur.wikiByProject[projectId]?.[0]?.group || tStore(loc(), 'defaultWikiPageGroup'));
        setWikiDraftTitle(''); setWikiDraftBody('# '); setWikiDraftMode('new');
      },
      startEditWikiPage(projectId, slug) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        const pages = cur.wikiByProject[projectId] ?? [];
        const tp = pages.find((p) => p.slug === (slug ?? cur.activeWikiSlugByProject[projectId] ?? pages[0]?.slug)) ?? pages[0];
        if (!tp) return;
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: tp.slug }));
        setWikiDraftGroup(tp.group || tStore(loc(), 'defaultWikiPageGroup')); setWikiDraftTitle(tp.title); setWikiDraftBody(prettifyComposerText(tp.body)); setWikiDraftMode('edit');
      },
      updateWikiDraft(patch) {
        if (patch.group !== undefined) setWikiDraftGroup(patch.group);
        if (patch.title !== undefined) setWikiDraftTitle(patch.title);
        if (patch.body !== undefined) setWikiDraftBody(prettifyComposerText(patch.body));
      },
      cancelWikiPageEdit() { setWikiDraftMode('view'); },
      saveProjectWikiPage(projectId, input) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return null;
        const currentLoc = loc();
        const group = input.group?.trim() || tStore(currentLoc, 'defaultWikiPageGroup');
        const title = input.title.trim() || tStore(currentLoc, 'defaultWikiPageTitle');
        const { body } = input;
        const updatedAt = nowTime();
        const existing = cur.wikiByProject[projectId] ?? [];
        let slugVal = input.originalSlug;
        if (!slugVal) {
          const base = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '') || `page-${shortHex(4)}`;
          slugVal = existing.some((p) => p.slug === base) ? `${base}-${shortHex(3)}` : base;
        }
        const s = slugVal;
        setWikiByProject((p) => { const list = p[projectId] ?? []; return { ...p, [projectId]: list.some((x) => x.slug === s) ? list.map((x) => (x.slug === s ? { ...x, group, title, body, updatedAt, updatedBy: cur.viewer } : x)) : [...list, { slug: s, group, title, body, updatedAt, updatedBy: cur.viewer }] }; });
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: s })); setWikiDraftMode('view');
        if (backendConnectedRef.current) {
          void (input.originalSlug ? api.apiUpsertWikiPage(projectId, s, { group, title, body }) : api.apiCreateWikiPage(projectId, { slug: s, group, title, body }))
            .then((srv) => {
              if (!srv?.slug) return;
              setWikiByProject((p) => { const list = p[projectId] ?? []; return { ...p, [projectId]: list.some((x) => x.slug === s) ? list.map((x) => (x.slug === s ? srv : x)) : [...list, srv] }; });
              setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: srv.slug }));
            }).catch((err) => handleMutationFailure(err));
        }
        return s;
      },
      deleteProjectWikiPage(projectId, slug) {
        const cur = latestRef.current;
        const list = cur.wikiByProject[projectId] ?? [];
        if (!withCanManageProject(projectId) || list.length <= 1) return;
        const nextList = list.filter((p) => p.slug !== slug);
        setWikiByProject((prev) => ({ ...prev, [projectId]: nextList }));
        setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: nextList[0]?.slug ?? 'home' }));
        if (backendConnectedRef.current) {
          void api.apiDeleteWikiPage(projectId, slug).catch((err) => handleMutationFailure(err));
        }
      },
      moveThreadToProject(threadId, projectId) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || thread.projectId === projectId || isRemoteThread(thread)) return;
        const sourceProj = cur.getProject(thread.projectId);
        const nextProj = cur.getProject(projectId);
        if (!canMoveThreadToProjectHelper(thread, sourceProj, nextProj, projectId, cur.viewer, cur.isSiteAdmin)) return;
        setCollapsedProjectsByViewer((prev) => {
          const key = projectId ?? UNCATEGORIZED_PROJECT_ID;
          const map = prev[cur.viewer] ?? {};
          return map[key] ? { ...prev, [cur.viewer]: { ...map, [key]: false } } : prev;
        });
        mapThread(threadId, (t) => ({
          ...t, projectId, pinned: false, pinnedBy: undefined, pinnedAt: undefined, updatedAt: nowTime(),
          items: [
            ...t.items,
            makeEventItem(
              cur.viewer,
              nextProj ? tStore(loc(), 'evMovedToProject', { project: nextProj.name }) : tStore(loc(), 'evMovedOutOfProject'),
            ),
          ],
        }));
        if (backendConnectedRef.current) {
          void api.apiUpdateThread(threadId, { projectId })
            .then((srv) => syncThread(threadId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },

      createThread(input) {
        const cur = latestRef.current;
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
        const post1: ThreadPostItem = { type: 'post', seq: 1, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: null, body, mentions, attachments: [], triggeredRuns: [], unreadFor: notifiedHumans, unhandledMentionFor: notifiedHumans.filter((a) => mentions.includes(a)) };
        setThreads((p) => [{ ...baseThread, participants, items: [post1] }, ...p]);
        userNavigatedRef.current = true; setActiveThreadId(id); setCenterView('thread'); setNewThreadModalOpen(false);
        const idemKey = api.createIdempotencyKey();
        void api.apiCreateThread({
          ...buildCreateThreadWirePayloadHelper({ title, prompt: body, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent }, cur.identities),
          idempotencyKey: idemKey,
        }).then((res) => {
          if (!res?.thread) return;
          const srv = res.thread;
          setThreads((p) => [srv, ...p.filter((t) => t.id !== id && t.id !== srv.id)]);
          if (id !== srv.id) optimisticSwapRef.current = true;
          setActiveThreadId((c) => (c === id ? srv.id : c));
          if (res.files) setFilesByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.files!; return n; });
          if (res.git) setGitByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.git!; return n; });
          if (input.spawnAgent) void refreshBootstrapFromBackend();
        }).catch((err) => handleMutationFailure(err));
        return id;
      },
      toggleThreadPinned(threadId) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || !cur.canPinThread(thread)) return;
        const next = !thread.pinned;
        mapThread(threadId, (t) => ({
          ...t,
          pinned: next,
          pinnedBy: next ? cur.viewer : undefined,
          pinnedAt: next ? nowTime() : undefined,
          items: [...t.items, makeEventItem(cur.viewer, tStore(loc(), next ? 'evPinnedThread' : 'evUnpinnedThread', { iid: t.iid }))],
        }));
        if (backendConnectedRef.current) {
          void (next ? api.apiPinThread(threadId) : api.apiUnpinThread(threadId))
            .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
            .catch((err) => handleMutationFailure(err));
        }
      },
      toggleUserThreadPinned(threadId) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        const wasPinned = isThreadUserPinnedHelper(cur.userPinnedByViewer, cur.viewer, threadId);
        setUserPinnedByViewer((p) => ({ ...p, [cur.viewer]: toggleUserPinnedListHelper(p[cur.viewer] ?? [], threadId) }));
        if (backendConnectedRef.current) {
          void (wasPinned ? api.apiUnpinUserThread(threadId) : api.apiPinUserThread(threadId))
            .catch((err) => handleMutationFailure(err));
        }
      },
      toggleUserThreadArchived(threadId) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        const prevList = cur.userArchivedByViewer[cur.viewer] ?? [];
        const wasArchived = prevList.includes(threadId);
        const nextList = wasArchived ? prevList.filter((id) => id !== threadId) : [threadId, ...prevList];
        setUserArchivedByViewer((p) => ({ ...p, [cur.viewer]: nextList }));
        if (!wasArchived && cur.centerView === 'thread' && cur.activeThreadId === threadId) {
          const archivedSet = new Set(nextList);
          const nextVisible = cur.threads.find((t) => t.id !== threadId && !archivedSet.has(t.id) && cur.getThreadAccess(t).canRead);
          userNavigatedRef.current = true;
          if (nextVisible) { setActiveThreadId(nextVisible.id); setCenterView('thread'); } else { setCenterView('dashboard'); setActiveProjectId(null); }
        }
        if (backendConnectedRef.current) {
          pendingArchiveOpsRef.current += 1;
          void (wasArchived ? api.apiUnarchiveUserThread(threadId) : api.apiArchiveUserThread(threadId))
            .catch((err) => handleMutationFailure(err, { reconcile: false }))
            .finally(() => {
              pendingArchiveOpsRef.current = Math.max(0, pendingArchiveOpsRef.current - 1);
              if (pendingArchiveOpsRef.current === 0) void refreshBootstrapFromBackend();
            });
        }
      },
      setArchivedThreadsOpen(open) { setArchivedThreadsOpenState(open); if (open) setIdentityPopoverState(null); },
      toggleThreadStatus(threadId) {
        const thread = withCanAdmin(threadId);
        if (!thread) return;
        const nextStatus = thread.status === 'open' ? 'closed' : 'open';
        mapThread(threadId, (t) => ({
          ...t, status: nextStatus, updatedAt: nowTime(),
          items: [...t.items, makeEventItem(latestRef.current.viewer, tStore(loc(), nextStatus === 'closed' ? 'evClosedThread' : 'evReopenedThread', { iid: t.iid }))],
        }));
        if (backendConnectedRef.current) {
          void api.apiUpdateThread(threadId, { status: nextStatus })
            .then((srv) => syncThread(threadId, srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      setThreadSummaryAgent(threadId, agentAddress) {
        if (!withCanAdmin(threadId)) return;
        mapThread(threadId, (t) => ({
          ...t, summaryAgent: agentAddress,
          items: [
            ...t.items,
            makeEventItem(
              latestRef.current.viewer,
              agentAddress
                ? tStore(loc(), 'evSetSummaryAgent', { agent: formatMentionHandle(agentAddress) })
                : tStore(loc(), 'evSetSummaryAuto'),
            ),
          ],
        }));
        if (backendConnectedRef.current) {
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
        mapThread(threadId, (t) => ({ ...t, summary: trimmed, summaryUpdatedAt: trimmed ? nowTime() : null, summaryPostSeq: trimmed ? getMaxSeq(t.items) : 0 }));
        if (backendConnectedRef.current) {
          void api.apiUpdateThreadSummary(threadId, trimmed)
            .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {}))
            .catch((err) => handleMutationFailure(err));
        }
      },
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
        if (backendConnectedRef.current) {
          return runCatch(async () => {
            const draft = await api.apiCreateFuseDraft(threadId, input);
            upsertDraft(draft);
            return { draft };
          });
        }
        const cur = latestRef.current;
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
          mapThread(threadId, (t) => ({
            ...t,
            fuseDrafts: (t.fuseDrafts ?? []).map((d) => (d.id === draftId ? { ...d, ...patch, updatedAt: nowTime() } : d)),
          }));
        };
        const currentDraft = latestRef.current.threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
        const expectedVersion = input.expectedVersion ?? currentDraft?.version ?? 1;
        applyLocal({
          ...(input.draftMarkdown !== undefined ? { draftMarkdown: input.draftMarkdown } : {}),
          ...(input.comments !== undefined ? { comments: input.comments } : {}),
        });
        if (backendConnectedRef.current) {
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
        const local = latestRef.current.threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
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
        const currentDraft = latestRef.current.threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
        const expectedVersion = input.expectedVersion ?? currentDraft?.version ?? 1;
        if (backendConnectedRef.current) {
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
        const existing = latestRef.current.threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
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
        if (backendConnectedRef.current) {
          const currentDraft = latestRef.current.threadsById.get(threadId)?.fuseDrafts?.find((d) => d.id === draftId);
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
        const cur = latestRef.current;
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
        mapThread(threadId, (t) => ({
          ...t,
          updatedAt: agreedPost.createdAt,
          fuseDrafts: (t.fuseDrafts ?? []).filter((d) => d.id !== draftId),
          items: [
            ...t.items.map((it) => (it.type === 'post' && srcSet.has(it.seq) ? { ...it, fusedIntoSeq: newSeq } : it)),
            agreedPost,
            makeEventItem(cur.viewer, `Fused ${draft.sourceSeqs.map((s) => `#${s}`).join(', ')} into agreement #${newSeq}`),
          ],
        }));
        return { thread: latestRef.current.threadsById.get(threadId) };
      },
      async loadOlderThreadPosts(threadId) {
        if (!backendConnectedRef.current) return { loaded: 0, hasMore: false };
        const th = latestRef.current.threadsById.get(threadId);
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
        if (!backendConnectedRef.current) return { loaded: 0 };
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
        if (!backendConnectedRef.current || seqs.length === 0) return { loaded: 0 };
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
      async discardFuseDraft(threadId, draftId) {
        if (!withCanTalk(threadId)) return { error: 'No talk permission' };
        const prevDrafts = latestRef.current.threadsById.get(threadId)?.fuseDrafts;
        mapThread(threadId, (t) => ({
          ...t,
          fuseDrafts: (t.fuseDrafts ?? []).filter((d) => d.id !== draftId),
        }));
        if (backendConnectedRef.current) {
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
      setViewerThreadSubscribed(threadId, subscribed) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.some((p) => p.address === cur.viewer)
            ? t.participants.map((p) => (p.address === cur.viewer ? { ...p, subscribed } : p))
            : [...t.participants, { address: cur.viewer, subscribed }],
          items: [...t.items, makeEventItem(cur.viewer, tStore(loc(), subscribed ? 'evSubscribedThread' : 'evUnsubscribedThread'))],
        }));
        if (backendConnectedRef.current) {
          void (subscribed ? api.apiUpsertThreadParticipant(threadId, cur.viewer, { subscribed: true }) : api.apiRemoveThreadParticipant(threadId, cur.viewer))
            .catch((err) => handleMutationFailure(err));
        }
      },
      setAgentTriggerPolicy(threadId, address, policy) {
        if (!withCanTalk(threadId)) return;
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.map((p) =>
            p.address !== address ? p : policy === 'unsub' ? { ...p, subscribed: false } : { ...p, subscribed: true, triggerPolicy: policy },
          ),
          items: [
            ...t.items,
            makeEventItem(
              latestRef.current.viewer,
              policy === 'unsub'
                ? tStore(loc(), 'evUnsubscribedTarget', { target: formatMentionHandle(address) })
                : tStore(loc(), 'evUpdatedAgentPolicy', { target: formatMentionHandle(address), policy }),
            ),
          ],
        }));
        if (backendConnectedRef.current) {
          void (policy === 'unsub' ? api.apiRemoveThreadParticipant(threadId, address) : api.apiUpsertThreadParticipant(threadId, address, { subscribed: true, triggerPolicy: policy }))
            .catch((err) => handleMutationFailure(err));
        }
      },
      async setParticipantRole(threadId, address, role) {
        const thread = withCanAdmin(threadId);
        if (!thread) return { error: 'Admin role required' };
        const existing = thread.participants.find((p) => sameIdentity(p.address, address));
        if (!existing) return { error: 'Participant not found' };
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.map((p) => (sameIdentity(p.address, address) ? { ...p, role } : p)),
        }));
        if (backendConnectedRef.current) {
          return runCatch(async () => {
            const srv = await api.apiUpsertThreadParticipant(threadId, address, {
              subscribed: existing.subscribed,
              ...(existing.triggerPolicy ? { triggerPolicy: existing.triggerPolicy } : {}),
              role,
            });
            syncThread(threadId, srv);
            return {};
          });
        }
        return {};
      },
      async leaveThread(threadId) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread) return { error: 'Thread not found' };
        if (sameIdentity(thread.starter, cur.viewer)) return { error: 'Creator cannot leave without transferring ownership' };
        if (backendConnectedRef.current) {
          const res = await runCatch(async () => {
            await api.apiRemoveThreadParticipant(threadId, cur.viewer);
            return {};
          });
          if ('error' in res && res.error) return res;
        }
        setThreads((prev) => prev.filter((t) => t.id !== threadId));
        if (cur.activeThreadId === threadId) {
          userNavigatedRef.current = true;
          setCenterView('dashboard');
          setActiveProjectId(null);
        }
        return {};
      },
      async inviteParticipant(threadId, input) {
        const thread = withCanAdmin(threadId);
        if (!thread) return { error: 'Admin role required to invite participants' };
        if (!input.confirmFullHistoryDisclosure) {
          return { error: 'Explicit full-history and attachments disclosure confirmation is required' };
        }
        const cur = latestRef.current;
        if (backendConnectedRef.current) {
          return runCatch(async () => {
            const res = await api.apiCreateThreadInvitation(threadId, input);
            if (res.invitation?.id) setInvitations((prev) => upsertById(prev, res.invitation, true));
            if (res.thread?.id) syncThread(threadId, res.thread);
            return { invitation: res.invitation };
          });
        }
        const createdAt = nowTime();
        const invitation: ThreadInvitation = {
          id: `inv-${shortHex(8)}`,
          homeSite: thread.hostSite,
          threadId: thread.id,
          threadTitle: thread.title,
          inviterAddress: cur.viewer,
          inviteeAddress: input.inviteeAddress,
          role: input.role,
          status: 'pending',
          createdAt,
          updatedAt: createdAt,
        };
        setInvitations((prev) => [invitation, ...prev]);
        mapThread(threadId, (t) => ({
          ...t,
          items: [...t.items, makeEventItem(cur.viewer, `Invited ${formatMentionHandle(input.inviteeAddress)} (${input.role})`)],
        }));
        return { invitation };
      },
      async decideInvitation(threadId, invitationId, decision) {
        const cur = latestRef.current;
        if (backendConnectedRef.current) {
          return runCatch(async () => {
            const res = await api.apiDecideThreadInvitation(threadId, invitationId, decision);
            if (res.invitation?.id) setInvitations((prev) => upsertById(prev, res.invitation));
            if (res.thread?.id) {
              setThreads((prev) =>
                prev.some((t) => t.id === res.thread!.id)
                  ? prev.map((t) => (t.id === res.thread!.id ? mergeThreadPreservingLiveRuns(t, res.thread!) : t))
                  : [res.thread!, ...prev],
              );
            }
            return { invitation: res.invitation };
          });
        }
        let updated: ThreadInvitation | undefined;
        setInvitations((prev) =>
          prev.map((inv) => {
            if (inv.id !== invitationId) return inv;
            updated = { ...inv, status: decision === 'accept' ? 'accepted' : 'declined', updatedAt: nowTime() };
            return updated;
          }),
        );
        if (decision === 'accept' && updated) {
          const accepted = updated;
          mapThread(threadId, (t) => ({
            ...t,
            syncStatus: t.syncStatus ?? 'synced',
            participants: t.participants.some((p) => sameIdentity(p.address, cur.viewer))
              ? t.participants
              : [...t.participants, { address: cur.viewer, subscribed: true, role: accepted.role, membershipId: `mem-${shortHex(8)}` }],
          }));
        }
        return { invitation: updated };
      },
      async withdrawInvitation(threadId, invitationId) {
        if (!withCanAdmin(threadId)) return { error: 'Admin role required' };
        if (backendConnectedRef.current) {
          const res = await runCatch(async () => {
            await api.apiWithdrawThreadInvitation(threadId, invitationId);
            return {};
          });
          if ('error' in res && res.error) return res;
        }
        setInvitations((prev) =>
          prev.map((inv) => (inv.id === invitationId ? { ...inv, status: 'withdrawn', updatedAt: nowTime() } : inv)),
        );
        return {};
      },
      unsubscribeParticipant(threadId, address) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        const isSelf = sameIdentity(address, cur.viewer);
        if (!thread || (isSelf ? !cur.getThreadAccess(thread).canRead : !cur.getThreadAccess(thread).canAdmin)) return;
        mapThread(threadId, (t) => ({
          ...t,
          participants: isSelf
            ? t.participants.map((p) => (sameIdentity(p.address, address) ? { ...p, subscribed: false } : p))
            : t.participants.filter((p) => !sameIdentity(p.address, address)),
          items: [...t.items, makeEventItem(cur.viewer, tStore(loc(), 'evUnsubscribedTarget', { target: formatMentionHandle(address) }))],
        }));
        if (backendConnectedRef.current) {
          void api.apiRemoveThreadParticipant(threadId, address).catch((err) => handleMutationFailure(err));
        }
      },

      setComposerDraft(threadId, draft) {
        const nextVal = prettifyComposerText(draft);
        setComposerDraftByThread((prev) => (prev[threadId] === nextVal ? prev : { ...prev, [threadId]: nextVal }));
      },
      insertTextIntoComposer(threadId, snippet) {
        if (!snippet) return;
        setComposerDraftByThread((prev) => {
          const cur = prev[threadId] ?? '';
          const clean = prettifyComposerText(snippet);
          const sep = cur.length === 0 || /[\s\n]$/.test(cur) ? '' : ' ';
          return { ...prev, [threadId]: prettifyComposerText(`${cur}${sep}${clean}`) };
        });
      },
      addComposerAttachment(threadId, attachment) {
        setComposerAttachmentsByThread((prev) => {
          const existing = prev[threadId] ?? [];
          return existing.some((a) => a.uri === attachment.uri) ? prev : { ...prev, [threadId]: [...existing, attachment] };
        });
      },
      removeComposerAttachment(threadId, uri) {
        setComposerAttachmentsByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((a) => a.uri !== uri) }));
      },
      setReplyTarget(threadId, target) {
        const normalized = target ? { ...target, pingAuthor: target.pingAuthor ?? target.author !== latestRef.current.viewer } : null;
        setReplyTargetByThread((prev) => ({ ...prev, [threadId]: normalized }));
        if (normalized) setComposerQuotesByThread((prev) => ((prev[threadId]?.length ?? 0) > 0 ? { ...prev, [threadId]: [] } : prev));
      },
      addComposerQuote(threadId, item, inlineFormattedBlock) {
        const cleanExcerpt = item.excerpt.trim();
        if (!cleanExcerpt) return;
        const mode = latestRef.current.composerQuoteModeByThread[threadId] ?? 'stacked';
        setReplyTargetByThread((p) => (p[threadId] ? { ...p, [threadId]: null } : p));
        setComposerQuotesByThread((p) => { const ex = p[threadId] ?? []; return ex.some((q) => q.seq === item.seq && q.excerpt === cleanExcerpt) ? p : { ...p, [threadId]: [...ex, { id: `q-${item.seq}-${shortHex(4)}`, seq: item.seq, author: item.author, excerpt: cleanExcerpt }] }; });
        if (mode === 'inline') {
          const block = inlineFormattedBlock ?? `${formatStructuredQuoteBlock(item)}\n\n`;
          setComposerDraftByThread((p) => { const c = p[threadId] ?? ''; return { ...p, [threadId]: `${c}${c.length === 0 || /\n\n$/.test(c) ? '' : /\n$/.test(c) ? '\n' : '\n\n'}${block}` }; });
        }
      },
      removeComposerQuote(threadId, quoteId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).filter((q) => q.id !== quoteId) })); },
      clearComposerQuotes(threadId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] })); },
      setComposerQuoteMode(threadId, mode, formatBlock) {
        setComposerQuoteModeByThread((p) => ({ ...p, [threadId]: mode }));
        const pending = mode === 'inline' ? (latestRef.current.composerQuotesByThread[threadId] ?? []) : [];
        if (pending.length > 0) {
          setComposerDraftByThread((p) => {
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
      submitPost(threadId, override) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread) return false;
        const access = cur.getThreadAccess(thread);
        if (!access.canTalk) return false;
        const isDirect = override !== undefined && typeof override.body === 'string';
        const forceSilent = Boolean(override?.silent);
        const pendingQuotes = isDirect ? [] : (cur.composerQuotesByThread[threadId] ?? []);
        const quoteMode = cur.composerQuoteModeByThread[threadId] ?? 'stacked';
        const draftInput = isDirect ? override.body!.trim() : (cur.composerDraftByThread[threadId] ?? '').trim();
        const attachments = isDirect ? [] : (cur.composerAttachmentsByThread[threadId] ?? []);
        if (!draftInput && pendingQuotes.length === 0 && attachments.length === 0) return false;

        const currentLoc = loc();
        const replyTarget = isDirect ? null : (cur.replyTargetByThread[threadId] ?? null);
        let rawDraft = draftInput;
        if (!isDirect && pendingQuotes.length > 0 && quoteMode === 'stacked') {
          const stacked = pendingQuotes.map((q) => formatStructuredQuoteBlock(q)).join('\n\n');
          rawDraft = draftInput ? `${stacked}\n\n${draftInput}` : stacked;
        }
        const effectiveSkipped: Record<string, boolean> = { ...(isDirect ? undefined : cur.skippedWakeByThread[threadId]) };
        if (!isDirect && pendingQuotes.length === 0 && replyTarget && replyTarget.author !== cur.viewer) {
          if (!forceSilent && (replyTarget.pingAuthor ?? true)) {
            const probe = computeWakePlan(thread, rawDraft, cur.viewer, cur.identities, effectiveSkipped);
            if (!probe.agents.some((a) => a.address === replyTarget.author) && !probe.humans.some((h) => h.address === replyTarget.author)) {
              const handle = formatMentionHandle(replyTarget.author);
              rawDraft = rawDraft ? `${handle} ${rawDraft}` : handle;
            }
          } else effectiveSkipped[replyTarget.author] = true;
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
            setComposerDraftByThread((p) => ({ ...p, [threadId]: '' })); setComposerAttachmentsByThread((p) => ({ ...p, [threadId]: [] }));
            setReplyTargetByThread((p) => ({ ...p, [threadId]: null })); setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] }));
            setSkippedWakeByThread((p) => ({ ...p, [threadId]: {} }));
          }
          void api.apiCreatePost(threadId, {
            ...buildCreatePostWirePayloadHelper({ body: rawDraft, inReplyTo: resolvedInReplyTo, attachments, skippedTargets: skippedAll }, cur.identities),
            idempotencyKey: api.createIdempotencyKey(),
          }).then((res) => {
            const durableOpId = res?.operationId ?? pendingOp.operationId;
            if (res?.thread?.id) {
              setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, res.thread!) : t)));
            } else if (res?.status === 'rejected') {
              mapThread(threadId, (t) => ({
                ...t,
                pendingSubmissions: (t.pendingSubmissions ?? []).map((s) =>
                  s.id === pendingOp.id
                    ? { ...s, operationId: durableOpId, status: 'rejected', error: res.error ?? 'Rejected by home site' }
                    : s,
                ),
              }));
            } else if (res?.status === 'pending' || res?.pending) {
              mapThread(threadId, (t) => ({
                ...t,
                pendingSubmissions: (t.pendingSubmissions ?? []).map((s) =>
                  s.id === pendingOp.id ? { ...s, operationId: durableOpId, status: 'pending' } : s,
                ),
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
          }).catch((err) => {
            mapThread(threadId, (t) => ({
              ...t,
              pendingSubmissions: (t.pendingSubmissions ?? []).map((s) =>
                s.id === pendingOp.id ? { ...s, status: 'rejected', error: errMessage(err) } : s,
              ),
            }));
            handleMutationFailure(err);
          });
          return true;
        }

        const nextSeq = getMaxSeq(thread.items) + 1;
        const activeHumans = forceSilent ? [] : plan.humans.filter((h) => !h.skipped);
        const unreadFor: string[] = [];
        const unhandledMentionFor: string[] = [];
        const extraEvents: ThreadEventItem[] = [];
        const nextParticipants = [...thread.participants];
        const viewerIdx = nextParticipants.findIndex((p) => sameIdentity(p.address, cur.viewer));
        if (viewerIdx === -1) {
          nextParticipants.push({ address: cur.viewer, subscribed: true, role: access.role ?? 'talk' });
          extraEvents.push(makeEventItem(cur.viewer, tStore(currentLoc, 'evJoinedSubscribed')));
        } else if (!nextParticipants[viewerIdx]!.subscribed) {
          nextParticipants[viewerIdx] = { ...nextParticipants[viewerIdx]!, subscribed: true };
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
        mapThread(threadId, (t) => ({
          ...t, updatedAt: createdAt, participants: nextParticipants,
          items: [...markPostsReadForViewer(t.items, cur.viewer).map((item) => (item.type === 'post' && item.unhandledMentionFor?.includes(cur.viewer) ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== cur.viewer) } : item)), newPost, ...extraEvents],
        }));
        if (!isDirect) {
          setComposerDraftByThread((p) => ({ ...p, [threadId]: '' })); setComposerAttachmentsByThread((p) => ({ ...p, [threadId]: [] }));
          setReplyTargetByThread((p) => ({ ...p, [threadId]: null })); setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] }));
          setSkippedWakeByThread((p) => ({ ...p, [threadId]: {} }));
        }
        void api.apiCreatePost(threadId, buildCreatePostWirePayloadHelper({ body: rawDraft, inReplyTo: resolvedInReplyTo, attachments, skippedTargets: skippedAll }, cur.identities)).then((res) => {
          if (res?.thread?.id) setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, res.thread!) : t)));
          if (res?.holds?.length) setExecutionHolds((p) => { const seen = new Set(p.map((h) => h.id)); const added = res.holds!.filter((h) => !seen.has(h.id)); return added.length ? [...p, ...added] : p; });
        }).catch((err) => handleMutationFailure(err));
        return true;
      },
      steerAgentRun(threadId, runId, instruction, options) {
        const trimmed = instruction.trim();
        if (!trimmed || !withCanTalk(threadId)) return;
        const v = latestRef.current.viewer;
        const currentLoc = loc();
        mapThread(threadId, (t) => ({
          ...t,
          items: t.items.map((item) => (
            item.type === 'run' && item.runId === runId && item.status === 'running'
              ? {
                  ...item,
                  streamPreview: tStore(currentLoc, 'evSteerPreview', { actor: formatMentionHandle(v), instruction: trimmed }),
                  events: [...item.events, { time: nowTime(), kind: 'response', label: 'steer_directive', detail: `${formatMentionHandle(v)}: ${trimmed}` }],
                }
              : item
          )),
        }));
        if (backendConnectedRef.current) {
          const sendSteer = async () => {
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
            if (typeof pseq !== 'number') return;
            await api.apiSteerStudioRun(threadId, runId, trimmed, { postSeq: pseq });
          };
          void sendSteer().catch((err) => handleMutationFailure(err));
        }
      },
      cancelAgentRun(threadId, runId) {
        if (!withCanTalk(threadId)) return;
        const v = latestRef.current.viewer;
        const currentLoc = loc();
        mapThread(threadId, (t) => {
          let agent: string | null = null;
          const next = t.items.map((it) => (it.type === 'run' && it.runId === runId && it.status === 'running' ? ((agent = it.agent), { ...it, status: 'cancelled' as const, deliveryStage: undefined, duration: tStore(currentLoc, 'evCancelledDuration'), streamPreview: undefined }) : it));
          return agent ? { ...t, items: [...next, makeEventItem(v, tStore(currentLoc, 'evCancelledRun', { runId, agent: formatMentionHandle(agent) }))] } : t;
        });
        if (backendConnectedRef.current) {
          void api.apiCancelStudioRun(threadId, runId).catch((err) => handleMutationFailure(err));
        }
      },
      reconcileAgentRun(threadId, runId, outcome, summary) {
        const th = latestRef.current.threadsById.get(threadId);
        if (th && latestRef.current.getThreadAccess(th).canAdmin) {
          void api.apiReconcileStudioRun(threadId, runId, outcome, summary)
            .then(() => api.apiGetThread(threadId).then((srv) => syncThread(threadId, srv)).catch(() => refreshBootstrapFromBackend()))
            .catch((err) => handleMutationFailure(err));
        }
      },
      hydrateRunFrames(threadId, runId) {
        if (!backendConnectedRef.current) return;
        const findRun = () => latestRef.current.threadsById.get(threadId)?.items.find((item): item is ThreadRunItem => item.type === 'run' && item.runId === runId);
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

      canDecideExecutionHold(hold, viewerAddr) {
        const cur = latestRef.current;
        const target = viewerAddr ?? cur.viewer;
        if (hold.status !== 'pending') return false;
        if (cur.isSiteAdmin && sameIdentity(target, cur.viewer)) return true;
        if (hold.approvers?.length) return hold.approvers.some((a) => sameIdentity(a, target));
        const thread = hold.threadId ? cur.threadsById.get(hold.threadId) : undefined;
        return Boolean(thread && cur.getThreadAccess(thread, target).canAdmin);
      },
      async decideExecutionHold(holdId, action, grantPolicy, options): Promise<ExecutionGateDecisionResult> {
        const cur = latestRef.current;
        const hold = cur.executionHolds.find((h) => h.id === holdId);
        if (!hold || !apiObj.canDecideExecutionHold(hold, cur.viewer)) return { ok: false, error: 'Unauthorized or hold not found' };
        if (!hold.threadId || !cur.threadsById.has(hold.threadId)) return { ok: false, error: 'Thread not found' };
        try {
          const res = await api.apiDecideExecutionHold(holdId, {
            action,
            revision: hold.revision,
            authorized_input_hash: hold.authorizedInputHash,
            grant_policy: grantPolicy ?? null,
            confirm_related_approval: options?.confirmRelatedApproval ?? false,
            confirmed_related_holds: options?.confirmedRelatedHolds ?? [],
            confirm_rejected_related: options?.confirmRejectedRelated ?? false,
          });
          if (res?.hold?.id) setExecutionHolds((p) => p.map((h) => (h.id === holdId ? res.hold! : h)));
          if (res?.thread?.id) syncThread(res.thread.id, res.thread);
          void refreshBootstrapFromBackend();
          return { ok: true };
        } catch (err) {
          if (err instanceof api.ApiError && err.status === 409 && isRelatedHoldWarningDetails(err.details)) return { ok: false, conflict: err.details };
          return { ok: false, error: errMessage(err, 'Hold decision failed') };
        }
      },
      canDecideSpawnRequest(req, viewerAddr) {
        const cur = latestRef.current, target = viewerAddr ?? cur.viewer, thread = req.threadId ? cur.threadsById.get(req.threadId) : undefined;
        return Boolean(thread && cur.getThreadAccess(thread, target).canAdmin);
      },
      async decideSpawnRequest(requestId, input: DecideSpawnRequestInput) {
        const cur = latestRef.current;
        const req = cur.spawnRequests.find((r) => r.id === requestId);
        if (!req || !apiObj.canDecideSpawnRequest(req, cur.viewer)) {
          return { ok: false, error: 'Admin role required to approve or reject spawn requests' };
        }
        try {
          const res = await api.apiDecideSpawnRequest(requestId, input);
          if (res?.spawnRequest?.id) setSpawnRequests((prev) => upsertById(prev, res.spawnRequest));
          if (res?.approvalRecord?.id) setApprovalHistory((prev) => upsertById(prev, res.approvalRecord!, true));
          if (res?.agent?.address) {
            const spawned = res.agent;
            setIdentities((prev) =>
              prev.some((id) => sameIdentity(id.address, spawned.address))
                ? prev.map((id) => (sameIdentity(id.address, spawned.address) ? spawned : id))
                : [...prev, spawned],
            );
          }
          if (res?.thread?.id) syncThread(res.thread.id, res.thread);
          if (backendConnectedRef.current) void refreshBootstrapFromBackend();
          return { ok: true, spawnRequest: res?.spawnRequest, agent: res?.agent, thread: res?.thread };
        } catch (err) {
          return { ok: false, error: errMessage(err, 'Spawn request decision failed') };
        }
      },
      updateExecutionGatePolicy(patch) {
        setExecutionGatePolicy((prev) => ({ ...prev, ...patch }));
        if (backendConnectedRef.current) {
          void api.apiUpdateGatePolicy(patch)
            .then((srv) => setExecutionGatePolicy(srv))
            .catch((err) => handleMutationFailure(err));
        }
      },
      loadThreadWorkspace,

      openThreadInfoPanel() { setRightPanelOpen(true); setRightPanelMode('info'); },
      openStudioEditorAlone(threadId) {
        const cur = latestRef.current;
        setRightPanelOpen(true); setRightPanelMode('editor'); setFileBrowserOpenState(true);
        void loadThreadWorkspace(threadId);
        const files = cur.filesByThread[threadId] ?? [];
        if (!(cur.openTabsByThread[threadId]?.length) || !cur.activeFileByThread[threadId]) {
          const pref = files.find((f) => !f.path.startsWith('.chobits/')) ?? files[0];
          if (pref) {
            setOpenTabsByThread((p) => ((p[threadId] ?? []).includes(pref.path) ? p : { ...p, [threadId]: [...(p[threadId] ?? []), pref.path] }));
            setActiveFileByThread((p) => ({ ...p, [threadId]: pref.path }));
          }
        }
      },
      toggleRightPanelMode(mode, threadId) {
        const cur = latestRef.current;
        if (cur.rightPanelOpen && cur.rightPanelMode === mode) { setRightPanelOpen(false); return; }
        if (mode === 'editor' && threadId) { apiObj.openStudioEditorAlone(threadId); return; }
        setRightPanelOpen(true); setRightPanelMode(mode);
      },
      openWorkspaceFile(threadId, filePath, options) {
        const cur = latestRef.current;
        const cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+|\/+$/g, '');
        if (!cleanPath) return;
        const repoHead = cur.gitByThread[threadId]?.headFiles;
        const inHead = Boolean(repoHead && Object.prototype.hasOwnProperty.call(repoHead, cleanPath));
        setFilesByThread((p) => { const list = p[threadId] ?? []; return list.some((f) => f.path === cleanPath) || inHead ? p : { ...p, [threadId]: [...list, { path: cleanPath, content: '', savedContent: '', updatedAt: nowTime() }] }; });
        const asPreview = options?.preview === true;
        setOpenTabsByThread((p) => {
          const list = p[threadId] ?? [];
          if (list.includes(cleanPath)) return p;
          const curPrev = cur.previewTabByThread[threadId] ?? null;
          return { ...p, [threadId]: asPreview && curPrev && list.includes(curPrev) ? list.map((x) => (x === curPrev ? cleanPath : x)) : [...list, cleanPath] };
        });
        setPreviewTabByThread((p) => {
          const curPrev = p[threadId] ?? null;
          return asPreview ? (curPrev === cleanPath || !cur.openTabsByThread[threadId]?.includes(cleanPath) ? { ...p, [threadId]: cleanPath } : p) : (curPrev === cleanPath ? { ...p, [threadId]: null } : p);
        });
        if (options?.compare !== undefined) setCompareFileByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [cleanPath]: options.compare === true } }));
        setActiveFileByThread((p) => ({ ...p, [threadId]: cleanPath })); setRightPanelOpen(true); setRightPanelMode('editor');
        void loadThreadWorkspace(threadId);
      },
      openAttachmentInEditor(threadId, filePath) {
        const cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+/, '');
        if (!cleanPath) return;
        setFilesByThread((p) => ((p[threadId] ?? []).some((f) => f.path === cleanPath) ? p : { ...p, [threadId]: [...(p[threadId] ?? []), { path: cleanPath, content: '', savedContent: '', updatedAt: nowTime() }] }));
        userNavigatedRef.current = true; setActiveThreadId(threadId); setCenterView('thread'); setActiveProjectId(null);
        apiObj.openWorkspaceFile(threadId, cleanPath, { preview: false });
        void loadThreadWorkspace(threadId, true);
      },
      toggleFileBrowser() { setFileBrowserOpenState((p) => !p); },
      setFileBrowserOpen: setFileBrowserOpenState,
      pinEditorTab(threadId, filePath) { setPreviewTabByThread((p) => (p[threadId] === filePath ? { ...p, [threadId]: null } : p)); },
      reorderEditorTabs(threadId, key, toIndex) {
        setOpenTabsByThread((p) => {
          const cur = p[threadId] ?? [];
          const from = cur.indexOf(key);
          if (from < 0) return p;
          const next = cur.slice(); next.splice(from, 1); next.splice(Math.max(0, Math.min(next.length, toIndex)), 0, key);
          return { ...p, [threadId]: next };
        });
      },
      closeEditorTabs(threadId, filePaths) {
        if (!filePaths.length) return;
        const closing = new Set(filePaths);
        setOpenTabsByThread((p) => {
          const cur = p[threadId] ?? [];
          const next = cur.filter((x) => !closing.has(x));
          setActiveFileByThread((pa) => {
            const active = pa[threadId];
            if (!active || !closing.has(active)) return pa;
            return { ...pa, [threadId]: next[Math.min(Math.max(0, cur.indexOf(active) - 1), next.length - 1)] ?? next[0] ?? null };
          });
          return { ...p, [threadId]: next };
        });
        setPreviewTabByThread((p) => (p[threadId] && closing.has(p[threadId]!) ? { ...p, [threadId]: null } : p));
      },
      closeEditorTab(threadId, filePath) { apiObj.closeEditorTabs(threadId, [filePath]); },
      updateWorkspaceFileContent(threadId, filePath, content) {
        if (!withCanTalk(threadId)) return;
        setFilesByThread((prev) => {
          const list = prev[threadId] ?? [];
          return list.some((f) => f.path === filePath) ? { ...prev, [threadId]: list.map((f) => (f.path === filePath ? { ...f, content } : f)) } : prev;
        });
        setPreviewTabByThread((prev) => (prev[threadId] === filePath ? { ...prev, [threadId]: null } : prev));
      },
      saveWorkspaceFile(threadId, filePath) {
        if (!withCanTalk(threadId)) return;
        const target = (latestRef.current.filesByThread[threadId] ?? []).find((f) => f.path === filePath);
        if (!target) return;
        const previousSaved = target.savedContent;
        setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, savedContent: f.content, updatedAt: nowTime() } : f)) }));
        if (backendConnectedRef.current) {
          void api.apiPutWorkspaceFile(threadId, filePath, target.content, target.etag ? { ifMatch: target.etag, expectedVersion: target.etag } : undefined)
            .then((srv) => {
              if (srv?.etag) {
                setFilesByThread((prev) => ({
                  ...prev,
                  [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, etag: srv.etag } : f)),
                }));
              }
              return loadThreadWorkspace(threadId, true);
            })
            .catch((err) => {
              if (err instanceof api.ApiError && err.status === 409) {
                setFilesByThread((prev) => ({
                  ...prev,
                  [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, savedContent: previousSaved } : f)),
                }));
                setActionError({
                  id: ++actionErrorSeqRef.current,
                  message: `Conflict saving ${filePath}: file was modified on disk (409). Reloaded latest version.`,
                });
                void loadThreadWorkspace(threadId, true);
                return;
              }
              handleMutationFailure(err);
            });
        }
      },
      createWorkspaceFile(threadId, filePath, initialContent) {
        const clean = stripSlashes(filePath);
        if (!withCanTalk(threadId) || !clean) return false;
        const exists = (latestRef.current.filesByThread[threadId] ?? []).some((f) => f.path === clean);
        if (!exists) {
          const content = initialContent ?? '';
          setFilesByThread((prev) => ({ ...prev, [threadId]: [...(prev[threadId] ?? []), { path: clean, content, savedContent: content, updatedAt: nowTime() }] }));
          if (backendConnectedRef.current) {
            void api.apiPutWorkspaceFile(threadId, clean, content)
              .then(() => loadThreadWorkspace(threadId, true))
              .catch((err) => handleMutationFailure(err));
          }
        }
        apiObj.openWorkspaceFile(threadId, clean, { preview: false });
        return !exists;
      },
      createWorkspaceFolder(threadId, folderPath) {
        const clean = stripSlashes(folderPath);
        if (!withCanTalk(threadId) || !clean) return false;
        setFoldersByThread((prev) => { const list = prev[threadId] ?? []; return list.includes(clean) ? prev : { ...prev, [threadId]: [...list, clean] }; });
        if (backendConnectedRef.current) {
          void api.apiCreateWorkspaceFolder(threadId, clean)
            .then(() => loadThreadWorkspace(threadId, true))
            .catch((err) => handleMutationFailure(err));
        }
        return true;
      },
      renameWorkspaceEntry(threadId, fromPath, toPath) {
        const from = stripSlashes(fromPath);
        const to = stripSlashes(toPath);
        if (!withCanTalk(threadId) || !from || !to || from === to) return false;
        const existingFiles = latestRef.current.filesByThread[threadId] ?? [];
        if (existingFiles.some((f) => f.path === to || (f.path.startsWith(`${to}/`) && !f.path.startsWith(`${from}/`)))) return false;
        const remap = (p: string) => (p === from ? to : p.startsWith(`${from}/`) ? `${to}${p.slice(from.length)}` : p);
        setFilesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).map((f) => { const n = remap(f.path); return n === f.path ? f : { ...f, path: n, updatedAt: nowTime() }; }) }));
        setFoldersByThread((p) => (p[threadId]?.length ? { ...p, [threadId]: p[threadId]!.map(remap) } : p));
        setGitByThread((p) => {
          const repo = p[threadId];
          if (!repo) return p;
          const nextRenamed = { ...(repo.renamedFrom ?? {}) };
          for (const f of existingFiles) {
            const n = remap(f.path);
            if (n !== f.path) { const orig = nextRenamed[f.path] ?? (repo.headFiles[f.path] !== undefined ? f.path : undefined); delete nextRenamed[f.path]; if (orig && orig !== n) nextRenamed[n] = orig; }
          }
          return { ...p, [threadId]: { ...repo, renamedFrom: nextRenamed } };
        });
        setOpenTabsByThread((p) => (p[threadId] ? { ...p, [threadId]: p[threadId]!.map(remap) } : p));
        setActiveFileByThread((p) => { const c = p[threadId]; return c && remap(c) !== c ? { ...p, [threadId]: remap(c) } : p; });
        setPreviewTabByThread((p) => { const c = p[threadId]; return c && remap(c) !== c ? { ...p, [threadId]: remap(c) } : p; });
        if (backendConnectedRef.current) {
          void api.apiRenameWorkspaceEntry(threadId, from, to)
            .then(() => loadThreadWorkspace(threadId, true))
            .catch((err) => handleMutationFailure(err));
        }
        return true;
      },
      deleteWorkspaceEntries(threadId, paths) {
        const targets = paths.map(stripSlashes).filter(Boolean);
        if (!withCanTalk(threadId) || !targets.length) return false;
        const matches = (c: string) => targets.some((t) => c === t || c.startsWith(`${t}/`));
        const removed = (latestRef.current.filesByThread[threadId] ?? []).filter((f) => matches(f.path)).map((f) => f.path);
        setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((f) => !matches(f.path)) }));
        setFoldersByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((d) => !matches(d)) }));
        if (removed.length) apiObj.closeEditorTabs(threadId, removed);
        if (backendConnectedRef.current) {
          void api.apiDeleteWorkspaceEntries(threadId, targets)
            .then(() => loadThreadWorkspace(threadId, true))
            .catch((err) => handleMutationFailure(err));
        }
        return true;
      },
      setEditorWordWrap(wrap) {
        setEditorWordWrapState(wrap);
        if (backendConnectedRef.current) {
          void api.apiUpdatePreferences({ editorWordWrap: wrap }).catch((err) => handleMutationFailure(err));
        }
      },
      setCompareSideBySide(sideBySide) {
        setCompareSideBySideState(sideBySide);
        if (backendConnectedRef.current) {
          void api.apiUpdatePreferences({ compareSideBySide: sideBySide }).catch((err) => handleMutationFailure(err));
        }
      },
      setFileCompareMode(threadId, filePath, comparing) { setCompareFileByThread((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? {}), [filePath]: comparing } })); },
      setFileLanguageOverride(threadId, filePath, languageId) { setLanguageOverridesByThread((p) => { const m = { ...(p[threadId] ?? {}) }; if (languageId === undefined) delete m[filePath]; else m[filePath] = languageId; return { ...p, [threadId]: m }; }); },
      setFileMarkdownPreview(threadId, filePath, previewing) { setMarkdownPreviewByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [filePath]: previewing } })); },
      requestRevealInFiles(threadId, filePath) {
        const clean = filePath.trim().replace(/^\/+/, '');
        if (!clean) return;
        setFileBrowserOpenState(true); setRightPanelOpen(true); setRightPanelMode('editor'); void loadThreadWorkspace(threadId);
        setRevealFileRequest((p) => ({ threadId, path: clean, nonce: (p?.nonce ?? 0) + 1 }));
      },
      grantResourceShare(resourceAddress, granteeAddress) {
        const cur = latestRef.current;
        if (!getSameSiteShareTargetsHelper(cur.identities, cur.viewer).some((t) => t.address === granteeAddress) || cur.resourceShares.some((s) => s.resourceAddress === resourceAddress && s.granteeAddress === granteeAddress)) return;
        const tempId = `share-${shortHex(6)}`;
        const createdAt = nowTime();
        setResourceShares((p) => [...p, { id: tempId, resourceAddress, grantorAddress: cur.viewer, granteeAddress, policy: 'permanent', active: true, createdAt, updatedAt: createdAt }]);
        if (backendConnectedRef.current) {
          void api.apiCreateResourceShare({ resourceAddress, granteeAddress })
            .then((srv) => { if (srv?.id) setResourceShares((p) => p.map((s) => (s.id === tempId ? srv : s))); })
            .catch((err) => handleMutationFailure(err));
        }
      },
      setResourceSharePolicy(resourceAddress, granteeAddress, policy) {
        const v = latestRef.current.viewer;
        const updatedAt = nowTime();
        const expiresAt = computeExpiryIso(policy);
        const active = policy !== 'always_ask';
        const matchShare = (s: ResourceShare, g: string, r: string, t: string) => sameIdentity(s.resourceAddress, r) && sameIdentity(s.grantorAddress, g) && sameIdentity(s.granteeAddress, t);
        setResourceShares((p) => {
          const idx = p.findIndex((s) => matchShare(s, v, resourceAddress, granteeAddress));
          return idx === -1 ? [...p, { id: `share-${shortHex(6)}`, resourceAddress, grantorAddress: v, granteeAddress, policy, expiresAt, active, createdAt: updatedAt, updatedAt }] : p.map((s, i) => (i === idx ? { ...s, policy, expiresAt, active, updatedAt } : s));
        });
        if (backendConnectedRef.current) {
          void api.apiSetResourceSharePolicy({ resourceAddress, granteeAddress, policy }).then((srv) => {
            if (!srv?.id) return;
            setResourceShares((p) => { const idx = p.findIndex((s) => matchShare(s, srv.grantorAddress, srv.resourceAddress, srv.granteeAddress)); return idx === -1 ? [...p, srv] : p.map((s, i) => (i === idx ? srv : s)); });
          }).catch((err) => handleMutationFailure(err));
        }
      },
      revokeResourceShare(shareId) {
        setResourceShares((prev) => prev.filter((s) => s.id !== shareId));
        if (backendConnectedRef.current) {
          void api.apiDeleteResourceShare(shareId).catch((err) => handleMutationFailure(err));
        }
      },
      subscribeWorkerLoginUpdates(listener) {
        loginUpdateListenersRef.current.add(listener);
        return () => { loginUpdateListenersRef.current.delete(listener); };
      },
      async updateWorkerAccountSlot(slotId, patch) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const slot = await api.updateWorkerAccountSlot(slotId, patch); setWorkerAccounts((p) => upsertById(p, slot, true)); return { slot }; });
      },
      async logoutWorkerAccountSlot(slotId) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const slot = await api.logoutWorkerAccountSlot(slotId); setWorkerAccounts((p) => p.map((s) => (s.id === slot.id ? slot : s))); return { slot }; });
      },
      async probeWorkerAccountSlot(slotId) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const res = await api.probeWorkerAccountSlot(slotId); return { ok: res.ok }; });
      },
      requestBorrowWorkerAccountSlot: (slotId, reason) => !backendConnectedRef.current ? Promise.resolve({ error: 'Not connected to server' }) : runCatch(async () => ({ result: await api.requestBorrowWorkerAccountSlot(slotId, reason) })),
      startWorkerLoginSession: (input) => runCatch(async () => { const loginSession = await api.startWorkerLoginSession(input); commitLoginSlot(loginSession); return { session: loginSession }; }),
      getWorkerLoginSession: (loginId) => runCatch(async () => { const loginSession = await api.getWorkerLoginSession(loginId); commitLoginSlot(loginSession); return { session: loginSession }; }),
      submitWorkerLoginSession: (loginId, input) => runCatch(async () => { const loginSession = await api.submitWorkerLoginSession(loginId, input); commitLoginSlot(loginSession); return { session: loginSession }; }),
      cancelWorkerLoginSession: (loginId) => runCatch(async () => ({ session: await api.cancelWorkerLoginSession(loginId) })),
      async createTeam(input) {
        const cleanName = input.name.trim();
        if (!cleanName) return { error: 'Team name is required' };
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.createStudioTeam({ name: cleanName, description: input.description?.trim() ?? '', memberAddresses: input.memberAddresses }); setTeams((p) => upsertById(p, team, true)); return { team }; });
      },
      async updateTeam(teamId, patch) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.updateStudioTeam(teamId, patch); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
      async deleteTeam(teamId) {
        const dropTeam = () => { setTeams((p) => p.filter((t) => t.id !== teamId)); setWorkerAccounts((p) => p.map((s) => (s.teamIds.includes(teamId) ? { ...s, teamIds: s.teamIds.filter((id) => id !== teamId) } : s))); };
        if (!backendConnectedRef.current) return { deleted: false, error: 'Not connected to server' };
        return runCatch(async () => { const res = await api.deleteStudioTeam(teamId); dropTeam(); return { deleted: Boolean(res?.deleted ?? true) }; });
      },
      async addTeamMember(teamId, address, role) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.addStudioTeamMember(teamId, address, role); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
      async removeTeamMember(teamId, address) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.removeStudioTeamMember(teamId, address); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
      dismissActionError() {
        setActionError(null);
      },
    };
    return apiObj;
  }, [frameRequests, handleMutationFailure, loadThreadWorkspace, refreshBootstrapFromBackend, setComposerDraftByThread, setSidebarSearchState]);

  // Recover traces already streaming locally on reconnect
  useEffect(() => {
    if (!backendConnected || streamReconnecting) return;
    for (const thread of threads) {
      for (const run of thread.items) {
        if (run.type === 'run' && run.rawFrames?.length && needsRunFrames(run)) actions.hydrateRunFrames(thread.id, run.runId);
      }
    }
  }, [actions, backendConnected, streamReconnecting, threads]);

  const isOfflineBlocked = typeof window !== 'undefined' && isLiveSession && bootstrapSettled && (!backendConnected || streamReconnecting);

  const value: StudioContextValue = {
    ...actions,
    bootstrapSettled, backendConnected, streamReconnecting, isOfflineBlocked, peeringEnabled,
    isSiteAdmin, actionError, resourceShares, approvalHistory, workerResources, workerAccounts, teams,
    cronjobs, cronjobModalState, secrets, theme, viewer, sites, identities, projects, threads,
    centerView, settingsSection, activeProjectId, activeThreadId, scrollTargetSeq, threadFocusSeq,
    sidebarSearch, timelineFilter, rightPanelOpen, rightPanelMode, fileBrowserOpen,
    selectedRunIdByThread, openTabsByThread, previewTabByThread, activeFileByThread,
    filesByThread, foldersByThread, gitByThread, compareFileByThread, languageOverridesByThread,
    markdownPreviewByThread, revealFileRequest, editorWordWrap, compareSideBySide,
    composerDraftByThread, composerAttachmentsByThread, replyTargetByThread, composerQuotesByThread,
    composerQuoteModeByThread, skippedWakeByThread,
    wikiByProject, activeWikiSlugByProject, wikiDraftMode,
    wikiDraftGroup, wikiDraftTitle, wikiDraftBody, userPinnedByViewer, userArchivedByViewer,
    archivedThreadsOpen, collapsedProjectsByViewer, userThreadDraftsByViewer, executionHolds, spawnRequests,
    executionGatePolicy, invitations, identityPopover, directoryOpen, newThreadModalOpen, newThreadDefaultProjectId,
    spawnAgentModalOpen, spawnAgentOriginThreadId, lastAgentRename, newProjectModalOpen,
    getIdentity, getProject, getThreadAccess, canViewProject, canTalkInProject, canManageProject, getProjectRole, canDeleteProject,
    canMoveThreadToProject, canPinThread, isThreadUserPinned, isThreadUserArchived,
    getVisibleProjects, getVisibleThreads, getPendingExecutionHoldsForThread, getVisiblePendingExecutionHolds,
    getPendingInvitationsForThread, getPendingInvitationsForViewer,
    getPendingSpawnRequestsForThread, getVisiblePendingSpawnRequests,
    getUnreadCountForThread, getUnhandledMentionsForViewer, getSubscribedUpdatesForViewer,
    getDashboardActionableCount, computeThreadWakePlan, getThreadWorkspaceSlug,
  };

  if (!selectorStore.snapshot) {
    selectorStore.snapshot = value;
    selectorStore.actions = actions;
  }

  useIsomorphicLayoutEffect(() => {
    i18nRef.current = i18n;
    latestRef.current = latestState;
    selectorStore.snapshot = value;
    selectorStore.actions = actions;
    for (const listener of selectorStore.listeners) listener();
    for (const listener of selectorStore.channels.draft) listener();
    for (const listener of selectorStore.channels.search) listener();
  });

  return (
    <StudioDomProvider>
      <StudioStoreContext.Provider value={selectorStore}>
        <StudioContext.Provider value={value}>{children}</StudioContext.Provider>
      </StudioStoreContext.Provider>
    </StudioDomProvider>
  );
}
