import { createSnapshotWrites } from '../snapshotWrites';
import { useBrowserTheme } from '../../lib/browserPreferences';
import { useMemo, useReducer, useState } from 'react';
import type {
  ApprovalHistoryItem, Attachment, ComposerQuoteItem, Cronjob, CronjobModalState, DashboardExpandedPane,
  ExecutionGateHold, ExecutionGatePolicy, GitCloneHistoryEntry, Identity, IdentityPopoverState, MultiQuoteMode, NewThreadDraft,
  Project, ProjectWikiPage, ReplyTarget, ResourceShare, RightPanelMode, SettingsSection, SiteInfo, StudioTeam,
  UserPreferences, Thread, ThreadInvitation, ThreadManagedRepository, TimelineFilter, UserSecret, WorkerAccountSlot, WorkerResource,
  WorkspaceFile, WorkspaceGitRepo,
} from '../../types/models';
import type { SiteReadinessResponse, StudioBootstrapResponse } from '../httpClient';
import { parseStudioLocation } from '../../lib/studioRouter';
import {
  EMPTY_EXECUTION_GATE_POLICY, defaultRightPanelOpen, normalizeThreadParticipants, reconcileInitialRouteState,
} from '../studioHelpers';
import { editorTabsReducer, initialEditorTabs } from '../editorTabs';
import { navigationReducer } from '../studioNavigation';

export function useStudioState(seedBootstrap: Partial<StudioBootstrapResponse>, isLiveSession: boolean) {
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

  const [streamReconnecting, setStreamReconnecting] = useState(false);
  const [peeringEnabled, setPeeringEnabled] = useState(() => Boolean(seedBootstrap.peeringEnabled));
  const [aigisOrigin, setAigisOrigin] = useState<string | null | undefined>(() => seedBootstrap.aigisOrigin);
  const [babylonOrigin, setBabylonOrigin] = useState<string | null | undefined>(() => seedBootstrap.babylonOrigin);
  const [serviceReadiness, setServiceReadiness] = useState<SiteReadinessResponse | null>(() => {
    if (seedBootstrap.readiness) return seedBootstrap.readiness;
    if (seedBootstrap.aigisOrigin === null) {
      return { ready: true, status: 'ready', database: 'ok', babylon: 'ok', aigis: 'disabled' };
    }
    return null;
  });
  const [isSiteAdmin, setIsSiteAdmin] = useState(() => Boolean(seedBootstrap.isSiteAdmin));
  const [actionErrors, setActionErrors] = useState<Array<{ id: number; message: string }>>([]);
  const [workspaceFileErrorByThread, setWorkspaceFileErrorByThread] = useState<Record<string, { path: string; message: string } | null>>({});
  const [resourceShares, setResourceShares] = useState<ResourceShare[]>(() => seedBootstrap.resourceShares ?? []);
  const [approvalHistory, setApprovalHistory] = useState<ApprovalHistoryItem[]>(() => seedBootstrap.approvalHistory ?? []);
  const [workerResources, setWorkerResources] = useState<WorkerResource[]>(() => seedBootstrap.workerResources ?? []);
  const [workerAccounts, setWorkerAccounts] = useState<WorkerAccountSlot[]>(() => seedBootstrap.workerAccounts ?? []);
  const [teams, setTeams] = useState<StudioTeam[]>(() => seedBootstrap.teams ?? []);
  const [cronjobs, setCronjobs] = useState<Cronjob[]>(() => seedBootstrap.cronjobs ?? []);
  const [cronjobModalState, setCronjobModalState] = useState<CronjobModalState>({ open: false });
  const [secrets, setSecrets] = useState<UserSecret[]>(() => seedBootstrap.secrets ?? []);
  const [gitCloneHistory, setGitCloneHistory] = useState<GitCloneHistoryEntry[]>(() => seedBootstrap.gitCloneHistory ?? []);
  const [threadRepositoriesByThread, setThreadRepositoriesByThread] = useState<Record<string, ThreadManagedRepository[]>>(
    () => seedBootstrap.threadRepositoriesByThread ?? {},
  );

  const [themePreference, setThemeState] = useState<UserPreferences['theme']>(seedBootstrap.preferences?.theme ?? 'auto');
  const theme = useBrowserTheme(themePreference);
  const [viewer, setViewerState] = useState(() => seedBootstrap.viewer ?? '');
  const [sites, setSites] = useState<SiteInfo[]>(() => seedBootstrap.sites ?? []);
  const [identities, setIdentities] = useState<Identity[]>(() => seedBootstrap.identities ?? []);
  const [projects, setProjects] = useState<Project[]>(() => seedBootstrap.projects ?? []);
  const [threads, setThreads] = useState<Thread[]>(() => normalizedInitialThreads);

  const [{ centerView, activeProjectId, projectSection }, dispatchNavigation] = useReducer(navigationReducer, {
    centerView: reconciledInit.centerView,
    activeProjectId: reconciledInit.projectId,
    projectSection: reconciledInit.centerView === 'project' ? initialRoute.projectSection : undefined,
  });
  const [dashboardExpandedPane, setDashboardExpandedPane] = useState<DashboardExpandedPane>('none');
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(() => initialRoute.settingsSection ?? 'general');
  const [activeThreadId, setActiveThreadId] = useState(reconciledInit.threadId);
  const [scrollTargetSeq, setScrollTargetSeq] = useState<{ seq: number; nonce: number } | null>(() =>
    initialRoute.postSeq !== undefined ? { seq: initialRoute.postSeq, nonce: 1 } : null,
  );
  const [threadFocusSeq, setThreadFocusSeqState] = useState<number | null>(() => initialRoute.focusSeq ?? null);

  const [timelineFilter, setTimelineFilterState] = useState<TimelineFilter>('conversation');
  const [rightPanelOpen, setRightPanelOpen] = useState(initialRoute.rightPanelOpen ?? defaultRightPanelOpen());
  const [rightPanelMode, setRightPanelMode] = useState<RightPanelMode>(initialRoute.rightPanelMode ?? 'info');
  const [fileBrowserOpen, setFileBrowserOpenState] = useState(initialRoute.fileBrowserOpen ?? false);
  const [selectedRunIdByThread, setSelectedRunIdByThread] = useState<Record<string, string | null>>({});

  const [{ openTabsByThread, activeFileByThread, previewTabByThread }, dispatchTabs] = useReducer(
    editorTabsReducer, reconciledInit.initialEditorFileForThread, initialEditorTabs,
  );
  const [filesByThread, setFilesByThread] = useState<Record<string, WorkspaceFile[]>>(() => seedBootstrap.filesByThread ?? {});
  const [foldersByThread, setFoldersByThread] = useState<Record<string, string[]>>(() => seedBootstrap.foldersByThread ?? {});
  const [workspaceLoad, setWorkspaceLoad] = useState<Record<string, { error?: string; pending: boolean }>>({});
  const [gitByThread, setGitByThread] = useState<Record<string, WorkspaceGitRepo>>(() => seedBootstrap.gitByThread ?? {});
  const [compareFileByThread, setCompareFileByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [languageOverridesByThread, setLanguageOverridesByThread] = useState<Record<string, Record<string, string | undefined>>>({});
  const [markdownPreviewByThread, setMarkdownPreviewByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [revealFileRequest, setRevealFileRequest] = useState<{ threadId: string; path: string; nonce: number } | null>(null);
  const [editorWordWrap, setEditorWordWrapState] = useState(() => Boolean(seedBootstrap.preferences?.editorWordWrap));
  const [compareSideBySide, setCompareSideBySideState] = useState(() => seedBootstrap.preferences?.compareSideBySide ?? true);

  const [composerAttachmentsByThread, setComposerAttachmentsByThread] = useState<Record<string, Attachment[]>>({});
  const [replyTargetByThread, setReplyTargetByThread] = useState<Record<string, ReplyTarget | null>>({});
  const [composerQuotesByThread, setComposerQuotesByThread] = useState<Record<string, ComposerQuoteItem[]>>({});
  const [composerQuoteModeByThread, setComposerQuoteModeByThread] = useState<Record<string, MultiQuoteMode>>({});
  const [composerFocusRequestByThread, setComposerFocusRequestByThread] = useState<Record<string, number>>({});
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
  const [completionModel, setCompletionModel] = useState(seedBootstrap.completionModel);
  const [executionGatePolicy, setExecutionGatePolicy] = useState<ExecutionGatePolicy>(() => seedBootstrap.executionGatePolicy ?? EMPTY_EXECUTION_GATE_POLICY);
  const [identityPopover, setIdentityPopoverState] = useState<IdentityPopoverState>(null);
  const [siteConsoleOpen, setSiteConsoleOpenState] = useState(false);
  const [newThreadModalOpen, setNewThreadModalOpen] = useState(false);
  const [newThreadDefaultProjectId, setNewThreadDefaultProjectId] = useState<string | null>(null);
  const [spawnAgentModalOpen, setSpawnAgentModalOpen] = useState(false);
  const [spawnAgentOriginThreadId, setSpawnAgentOriginThreadId] = useState<string | null>(null);
  const [lastAgentRename, setLastAgentRename] = useState<{ fromAddress: string; toAddress: string; seq: number } | null>(null);
  const [newProjectModalOpen, setNewProjectModalOpenState] = useState(false);

  // React keeps setters and reducer dispatchers stable for the lifetime of this provider.
  const updates = useMemo(() => ({
    setStreamReconnecting, setPeeringEnabled, setAigisOrigin, setBabylonOrigin, setServiceReadiness, setIsSiteAdmin, setActionErrors, setWorkspaceFileErrorByThread, setResourceShares,
    setApprovalHistory, setWorkerResources, setTeams, setCronjobs, setCronjobModalState,
    setSecrets, setGitCloneHistory, setThreadRepositoriesByThread, setThemeState, setViewerState, setSites, setIdentities, setProjects, setThreads,
    dispatchNavigation, setDashboardExpandedPane, setSettingsSection, setActiveThreadId, setScrollTargetSeq, setThreadFocusSeqState,
    setTimelineFilterState, setRightPanelOpen, setRightPanelMode, setFileBrowserOpenState,
    setSelectedRunIdByThread, dispatchTabs, setFilesByThread, setFoldersByThread, setGitByThread, setWorkspaceLoad,
    setCompareFileByThread, setLanguageOverridesByThread, setMarkdownPreviewByThread, setRevealFileRequest,
    setEditorWordWrapState, setCompareSideBySideState, setComposerAttachmentsByThread, setReplyTargetByThread,
    setComposerQuotesByThread, setComposerQuoteModeByThread, setComposerFocusRequestByThread, setSkippedWakeByThread, setWikiByProject,
    setActiveWikiSlugByProject, setWikiDraftMode, setWikiDraftGroup, setWikiDraftTitle, setWikiDraftBody,
    setUserPinnedByViewer, setCollapsedProjectsByViewer, setUserThreadDraftsByViewer, ...createSnapshotWrites(setExecutionHolds, setInvitations, setWorkerAccounts),
    setCompletionModel, setExecutionGatePolicy, setIdentityPopoverState, setSiteConsoleOpenState,
    setNewThreadModalOpen, setNewThreadDefaultProjectId, setSpawnAgentModalOpen, setSpawnAgentOriginThreadId,
    setLastAgentRename, setNewProjectModalOpenState,
  }), []);

  return {
    reconciledInit,
    updates,
    state: {
      studioBanner: seedBootstrap.studioBanner,
      previewsConfigured: seedBootstrap.previewsConfigured,
      isLiveSession, streamReconnecting, peeringEnabled, aigisOrigin, babylonOrigin, serviceReadiness, isSiteAdmin, actionErrors, actionError: actionErrors.length ? actionErrors[actionErrors.length - 1]! : null, workspaceFileErrorByThread, resourceShares, approvalHistory,
      workerResources, workerAccounts, teams, cronjobs, cronjobModalState, secrets, gitCloneHistory, threadRepositoriesByThread, theme, themePreference, viewer, sites,
      identities, projects, threads, centerView, dashboardExpandedPane, activeProjectId, projectSection, settingsSection, activeThreadId,
      scrollTargetSeq, threadFocusSeq, timelineFilter, rightPanelOpen, rightPanelMode, fileBrowserOpen,
      selectedRunIdByThread, openTabsByThread, activeFileByThread, previewTabByThread, filesByThread,
      foldersByThread, gitByThread, workspaceLoad, compareFileByThread, languageOverridesByThread, markdownPreviewByThread,
      revealFileRequest, editorWordWrap, compareSideBySide, composerAttachmentsByThread, replyTargetByThread,
      composerQuotesByThread, composerQuoteModeByThread, composerFocusRequestByThread, skippedWakeByThread, wikiByProject,
      activeWikiSlugByProject, wikiDraftMode, wikiDraftGroup, wikiDraftTitle, wikiDraftBody,
      userPinnedByViewer, collapsedProjectsByViewer, userThreadDraftsByViewer, executionHolds, invitations,
      completionModel, executionGatePolicy, identityPopover, siteConsoleOpen, newThreadModalOpen,
      newThreadDefaultProjectId, spawnAgentModalOpen, spawnAgentOriginThreadId, lastAgentRename,
      newProjectModalOpen,
    },
  };
}

export type StudioUpdates = ReturnType<typeof useStudioState>['updates'];
export type StudioData = ReturnType<typeof useStudioState>['state'];
