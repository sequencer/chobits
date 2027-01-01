import type { ThreadPanel } from './store/threadPanels';
import { createContext, useCallback, useContext, useRef, useSyncExternalStore } from 'react';
import type { ProjectRoleInfo } from './studioPermissions';
import type { ViewerAttentionSummary } from './studioDerived';
import type {
  BorrowWorkerAccountResponse, HoldHashBinding, ProviderChange, RelatedHoldWarningDetails,
  SiteReadinessResponse, StartWorkerLoginSessionInput, SubmitWorkerLoginInput,
  UpdateWorkerAccountSlotPatch, UploadOptions, WorkspaceUploadResult,
} from './httpClient';
import type {
  AgentTriggerPolicy, ApprovalHistoryItem, Attachment, CenterViewMode, ComposerQuoteItem,
  CreateUserSecretInput, Cronjob, CronjobInput, CronjobModalState, CronjobPatch, CronjobRun,
  CronjobTriggerKind, DashboardExpandedPane, ExecutionGateHold, ExecutionGatePolicy, FuseReviewComment, GitCloneHistoryEntry, Identity, IdentityPopoverState,
  MintSecretLeasesInput, MintedSecretLease, MultiQuoteMode, NewThreadDraft, Project,
  ProjectSection, ProjectColorKey, ProjectIconKey, ProjectPermission, ProjectWikiPage, ReplyTarget, ResourceShare,
  ResourceSharePolicy, RightPanelMode, SecretAccessDetail, SecretLease, SettingsSection,
  SiteInfo, SpawnAgentInput, StudioTeam, ThemeMode, UserPreferences, Thread, ThreadAccessInfo, ThreadFuseDraft,
  ThreadInvitation, ThreadManagedRepository, ThreadPlan, ThreadPostItem, ThreadRepositoryInput, ThreadRepositoryPatch, ThreadRole, TimelineFilter, UpdateAgentInput, UpdateUserSecretInput, UserSecret, WakePlan,
  WorkerAccountSlot, WorkerLoginSession, WorkerResource, WorkspaceFile, WorkspaceGitRepo,
} from '../types/models';

export interface ExecutionGateDecisionOptions {
  confirmedRelatedHolds?: HoldHashBinding[];
  permissionCeiling?: string;
  model?: string;
  reasoningEffort?: string;
  name?: string;
  reason?: string;
}

export type ExecutionGateDecisionResult =
  | { ok: true }
  | { ok: false; conflict: RelatedHoldWarningDetails }
  | { ok: false; error: string };

export interface StudioApi {
  setTheme(theme: UserPreferences['theme']): void;
  openDashboard(expandPane?: DashboardExpandedPane): void;
  setDashboardExpandedPane(pane: DashboardExpandedPane): void;
  openGlobalWiki(): void; openCronjobsPage(): void;
  openCronjobModal(options?: { editJob?: Cronjob | null; defaultKind?: CronjobTriggerKind; defaultThreadId?: string | null }): void;
  closeCronjobModal(): void;
  createCronjob(input: CronjobInput): Promise<{ job?: Cronjob; error?: string }>;
  updateCronjob(jobId: string, patch: CronjobPatch): Promise<{ job?: Cronjob; error?: string }>;
  deleteCronjob(jobId: string): Promise<{ deleted?: boolean; error?: string }>;
  runCronjobNow(jobId: string, forcePrompt?: boolean): Promise<{ job?: Cronjob; run?: CronjobRun; error?: string }>;
  fetchCronjobRuns(jobId: string): Promise<{ runs?: CronjobRun[]; error?: string }>;
  createUserSecret(input: CreateUserSecretInput): Promise<{ secret?: UserSecret; error?: string }>;
  updateUserSecret(secretId: string, patch: UpdateUserSecretInput): Promise<{ secret?: UserSecret; error?: string }>;
  deleteUserSecret(secretId: string): Promise<{ deleted?: boolean; error?: string }>;
  refreshUserSecrets(): void;
  fetchUserSecretAccesses(secretId: string): Promise<{ detail?: SecretAccessDetail; error?: string }>;
  mintSecretLeases(input: MintSecretLeasesInput): Promise<{ leases?: MintedSecretLease[]; error?: string }>;
  revokeSecretLease(leaseId: string): Promise<{ lease?: SecretLease; error?: string }>;
  openUserSettings(section?: SettingsSection): void; openProjectDashboard(projectId: string, section?: ProjectSection): void;
  openProjectWiki(projectId: string, slug?: string): void; openThread(threadId: string, scrollToSeq?: number): void;
  setThreadFocusSeq(seq: number | null, options?: { replace?: boolean }): void;
  openSpawnAgentModal(originThreadId?: string | null): void; closeSpawnAgentModal(): void;
  spawnAgent(input: SpawnAgentInput): Promise<{ identity?: Identity; error?: string }>;
  spawnAndOpenAgentProfile(anchorEl?: HTMLElement | null, options?: { originThreadId?: string | null; onSpawned?: (identity: Identity) => void }): Promise<{ identity?: Identity; error?: string }>;
  updateAgent(address: string, input: UpdateAgentInput): Promise<{ identity?: Identity; error?: string }>;
  archiveAgent(address: string): Promise<{ identity?: Identity; error?: string }>;
  unarchiveAgent(address: string): Promise<{ identity?: Identity; error?: string }>;
  deleteAgent(address: string): Promise<{ ok: boolean; error?: string }>;
  setSidebarSearch(query: string): void;
  setTimelineFilter(filter: TimelineFilter): void; setIdentityPopover(popover: IdentityPopoverState): void;
  setSiteConsoleOpen(open: boolean): void; openNewThreadModal(defaultProjectId?: string | null): void; closeNewThreadModal(): void;
  saveThreadDraft(input: { version?: number; attachments?: Attachment[]; repositories?: ThreadRepositoryInput[]; spawnAgent?: SpawnAgentInput; id?: string | null; title: string; prompt: string; projectId: string | null; summaryAgent: string | null }): Promise<{ draftId?: string; error?: string }>;
  deleteThreadDraft(draftId?: string, version?: number): Promise<{ error?: string }>; setNewProjectModalOpen(open: boolean): void;
  selectThreadRun(threadId: string, runId: string | null): void; openRunInspector(runId: string, threadId?: string): void;
  markMentionHandled(threadId: string, postSeq: number): void; markAllMentionsHandled(watermarks?: Record<string, number>): void;
  markThreadRead(threadId: string, observedSeq?: number): void; markAllThreadsRead(): void;
  createProject(input: { name: string; description: string; icon?: ProjectIconKey; color?: ProjectColorKey | null; initialMembers?: { address: string; permission: ProjectPermission }[] }): Promise<{ projectId?: string; error?: string }>;
  renameProject(projectId: string, name: string): Promise<{ error?: string }>;
  updateProjectStyle(projectId: string, patch: { icon?: ProjectIconKey; color?: ProjectColorKey | null }): Promise<{ error?: string }>;
  updateThreadPlan(projectId: string, threadId: string, plan: ThreadPlan): Promise<{ error?: string }>;
  deleteProject(projectId: string): Promise<{ error?: string }>; toggleProjectFolderCollapsed(projectId: string): void;
  addProjectMember(projectId: string, address: string, permission: ProjectPermission): Promise<{ error?: string }>;
  updateProjectMemberPermission(projectId: string, address: string, permission: ProjectPermission): Promise<{ error?: string }>;
  removeProjectMember(projectId: string, address: string): Promise<{ error?: string }>; updateProjectDescription(projectId: string, description: string): Promise<{ error?: string }>;
  selectProjectWikiPage(projectId: string, slug: string): void; startNewWikiPage(projectId: string, defaultGroup?: string): void;
  startEditWikiPage(projectId: string, slug?: string): void;
  updateWikiDraft(patch: Partial<{ group: string; title: string; body: string }>): void; cancelWikiPageEdit(): void;
  saveProjectWikiPage(projectId: string, input: { originalSlug?: string; group?: string; title: string; body: string }): Promise<{ slug?: string; error?: string }>;
  deleteProjectWikiPage(projectId: string, slug: string): Promise<{ error?: string }>; moveThreadToProject(threadId: string, projectId: string | null): Promise<{ error?: string }>;
  toggleThreadPinned(threadId: string): void; toggleUserThreadPinned(threadId: string): void;
  createThread(input: { repositories?: ThreadRepositoryInput[]; draftId?: string; draftVersion?: number; title: string; prompt: string; projectId: string | null; summaryAgent: string | null; spawnAgent?: SpawnAgentInput; attachments?: Attachment[] }): Promise<{ threadId?: string; error?: string }>;
  setThreadStatus(threadId: string, status: Thread['status']): Promise<{ error?: string }>;
  setThreadSummaryAgent(threadId: string, agentAddress: string | null): Promise<{ error?: string }>;
  refreshThreadSummary(threadId: string): Promise<{ error?: string }>; updateThreadSummaryManual(threadId: string, summary: string): Promise<{ error?: string }>;
  createFuseDraft(threadId: string, input: { sourceSeqs: number[]; agentAddress?: string | null; instruction?: string }): Promise<{ draft?: ThreadFuseDraft; error?: string }>;
  updateFuseDraft(threadId: string, draftId: string, input: { draftMarkdown?: string; comments?: FuseReviewComment[]; expectedVersion?: number }): Promise<{ draft?: ThreadFuseDraft; error?: string }>;
  reviseFuseDraft(threadId: string, draftId: string, input: { draftMarkdown?: string; comments: FuseReviewComment[]; instruction?: string; agentAddress?: string | null; expectedVersion?: number }): Promise<{ draft?: ThreadFuseDraft; error?: string }>;
  commitFuseDraft(threadId: string, draftId: string, draftMarkdown?: string, options?: { expectedVersion?: number; idempotencyKey?: string }): Promise<{ status?: 'committed' | 'pending' | 'rejected'; thread?: Thread; error?: string }>;
  discardFuseDraft(threadId: string, draftId: string): Promise<{ error?: string }>;
  loadOlderThreadPosts(threadId: string): Promise<{ loaded?: number; hasMore?: boolean; error?: string }>;
  loadThreadPage(threadId: string, direction: 'earlier' | 'newer' | 'replace', includeFolded: boolean, target?: number, withContext?: boolean): Promise<{ loaded?: number; hasMore?: boolean; error?: string }>;
  returnToLatest(threadId: string): void;
  loadThreadPostSources(threadId: string, seqs: number[]): Promise<{ posts?: ThreadPostItem[]; error?: string }>;
  setViewerThreadSubscribed(threadId: string, subscribed: boolean): Promise<{ error?: string }>;
  updateParticipant(threadId: string, address: string, change: { triggerPolicy: AgentTriggerPolicy } | { role: ThreadRole }): Promise<{ error?: string }>;
  leaveThread(threadId: string): Promise<{ error?: string }>;
  inviteParticipant(threadId: string, input: { inviteeAddress: string; role: ThreadRole; confirmFullHistoryDisclosure: boolean }): Promise<{ invitation?: ThreadInvitation; error?: string }>;
  decideInvitation(threadId: string, invitationId: string, decision: 'accept' | 'decline'): Promise<{ invitation?: ThreadInvitation; error?: string }>;
  withdrawInvitation(threadId: string, invitationId: string): Promise<{ error?: string }>;
  removeParticipant(threadId: string, address: string): Promise<{ error?: string }>;
  requestComposerFocus(threadId: string): void;
  setComposerDraft(threadId: string, draft: string): void; insertTextIntoComposer(threadId: string, snippet: string): void;
  addComposerAttachment(threadId: string, attachment: Attachment): void; removeComposerAttachment(threadId: string, uri: string): void;
  setReplyTarget(threadId: string, target: ReplyTarget | null): void;
  addComposerQuote(threadId: string, item: { seq: number; author: string; excerpt: string }, inlineFormattedBlock?: string): void;
  removeComposerQuote(threadId: string, quoteId: string): void; clearComposerQuotes(threadId: string): void;
  setComposerQuoteMode(threadId: string, mode: MultiQuoteMode, formatBlock?: (item: ComposerQuoteItem) => string): void;
  toggleSkipWakeTarget(threadId: string, address: string): void; restoreAllWakeTargets(threadId: string): void;
  submitPost(threadId: string, override?: { body?: string; inReplyTo?: number | null; silent?: boolean; attachments?: Attachment[] }, onQueued?: (localSeq?: number) => void): Promise<{ ok: boolean; error?: string }>;
  editPost(threadId: string, seq: number, input: { body: string; attachments?: Attachment[]; silent?: boolean; skippedTargets?: string[]; expectedEditSeq?: number }): Promise<{ ok: boolean; error?: string; conflict?: boolean }>;
  steerAgentRun(threadId: string, runId: string, instruction: string, options?: { postSeq?: number }): Promise<{ error?: string }>; cancelAgentRun(threadId: string, runId: string): Promise<{ error?: string }>;
  reconcileAgentRun(threadId: string, runId: string, outcome: 'completed' | 'failed' | 'cancelled' | 'uncertain', summary?: string): Promise<{ error?: string }>;
  hydrateRunFrames(threadId: string, runId: string): void;
  decideExecutionHold(holdId: string, action: 'release' | 'reject', grantPolicy?: ResourceSharePolicy, options?: ExecutionGateDecisionOptions): Promise<ExecutionGateDecisionResult>;
  canDecideExecutionHold(hold: ExecutionGateHold, viewerAddr?: string): boolean;
  configureCompletion(change: ProviderChange): Promise<void>;
  updateExecutionGatePolicy(patch: Partial<ExecutionGatePolicy>): Promise<{ error?: string }>;
  loadThreadWorkspace(threadId: string, force?: boolean): Promise<void>;
  loadThreadRepositories(threadId: string, force?: boolean): Promise<void>;
  refreshGitCloneHistory(): Promise<void>;
  deleteGitCloneHistoryEntry(repoUrl: string): Promise<{ error?: string }>;
  addThreadRepository(threadId: string, input: ThreadRepositoryInput): Promise<{ repo?: ThreadManagedRepository; error?: string }>;
  updateThreadRepository(threadId: string, dir: string, patch: ThreadRepositoryPatch): Promise<{ repo?: ThreadManagedRepository; error?: string }>;
  removeThreadRepository(threadId: string, dir: string): Promise<{ error?: string }>;
  cloneThreadRepository(threadId: string, dir: string): Promise<{ repo?: ThreadManagedRepository; error?: string }>;
  fetchThreadRepositoryRemote(threadId: string, dir: string, unshallow?: boolean): Promise<{ error?: string }>;
  openThreadInfoPanel(): void; openStudioEditorAlone(threadId: string): void;
  closeRightPanel(threadId: string, mode: RightPanelMode): void;
  toggleRightPanelMode(mode: RightPanelMode, threadId?: string): void; openAttachmentInEditor(threadId: string, filePath: string): void;
  toggleFileBrowser(): void; setFileBrowserOpen(open: boolean): void;
  openWorkspaceFile(threadId: string, filePath: string, options?: { preview?: boolean; compare?: boolean; line?: number }): void;
  clearWorkspaceFileError(threadId: string): void;
  refreshWorkspaceFile(threadId: string, filePath: string): Promise<{ error?: string }>;
  uploadWorkspaceFile(threadId: string, relPath: string, file: Blob | File, options?: UploadOptions): Promise<WorkspaceUploadResult>;
  pinEditorTab(threadId: string, filePath: string): void; reorderEditorTabs(threadId: string, key: string, toIndex: number): void;
  closeEditorTab(threadId: string, filePath: string): void; closeEditorTabs(threadId: string, filePaths: string[]): void;
  createWorkspaceFolder(threadId: string, folderPath: string): Promise<{ ok: boolean; error?: string }>;
  renameWorkspaceEntry(threadId: string, fromPath: string, toPath: string): Promise<{ ok: boolean; error?: string }>;
  deleteWorkspaceEntries(threadId: string, paths: string[]): Promise<{ ok: boolean; error?: string }>;
  setEditorWordWrap(wrap: boolean): void; setCompareSideBySide(sideBySide: boolean): void;
  setFileCompareMode(threadId: string, filePath: string, comparing: boolean): void;
  setFileLanguageOverride(threadId: string, filePath: string, languageId: string | undefined): void;
  setFileMarkdownPreview(threadId: string, filePath: string, previewing: boolean): void;
  requestRevealInFiles(threadId: string, filePath: string): void;
  grantResourceShare(resourceAddress: string, granteeAddress: string): Promise<{ error?: string }>;
  setResourceSharePolicy(resourceAddress: string, granteeAddress: string, policy: ResourceSharePolicy): Promise<{ error?: string }>;
  revokeResourceShare(shareId: string): Promise<{ error?: string }>;
  updateWorkerAccountSlot(slotId: string, patch: UpdateWorkerAccountSlotPatch): Promise<{ slot?: WorkerAccountSlot; error?: string }>;
  logoutWorkerAccountSlot(slotId: string): Promise<{ slot?: WorkerAccountSlot; error?: string }>;
  probeWorkerAccountSlot(slotId: string): Promise<{ ok?: boolean; error?: string }>;
  requestBorrowWorkerAccountSlot(slotId: string, reason?: string): Promise<{ result?: BorrowWorkerAccountResponse; error?: string }>;
  startWorkerLoginSession(input: StartWorkerLoginSessionInput): Promise<{ session?: WorkerLoginSession; error?: string }>;
  getWorkerLoginSession(loginId: string): Promise<{ session?: WorkerLoginSession; error?: string }>;
  submitWorkerLoginSession(loginId: string, input: SubmitWorkerLoginInput): Promise<{ session?: WorkerLoginSession; error?: string }>;
  cancelWorkerLoginSession(loginId: string): Promise<{ session?: WorkerLoginSession; error?: string }>;
  subscribeWorkerLoginUpdates(listener: (session: WorkerLoginSession) => void): () => void;
  createTeam(input: { name: string; description?: string; memberAddresses?: string[] }): Promise<{ team?: StudioTeam; error?: string }>;
  updateTeam(teamId: string, patch: { name?: string; description?: string }): Promise<{ team?: StudioTeam; error?: string }>;
  deleteTeam(teamId: string): Promise<{ deleted?: boolean; error?: string }>;
  addTeamMember(teamId: string, address: string, role?: 'member' | 'admin'): Promise<{ team?: StudioTeam; error?: string }>;
  removeTeamMember(teamId: string, address: string): Promise<{ team?: StudioTeam; error?: string }>;
  refreshServiceReadiness(): Promise<SiteReadinessResponse | null>;
  reportActionError(message: string): void;
  dismissActionError(id?: number): void;
}

export interface StudioContextValue extends StudioApi {
  bootstrapSettled: boolean; backendConnected: boolean; streamReconnecting: boolean; isOfflineBlocked: boolean; peeringEnabled: boolean;
  aigisOrigin?: string | null;
  babylonOrigin?: string | null;
  serviceReadiness: SiteReadinessResponse | null;
  studioBanner?: string;
  previewsConfigured?: boolean;
  completionModel?: string | null;
  isSiteAdmin: boolean; actionErrors: Array<{ id: number; message: string }>; actionError: { id: number; message: string } | null;
  workspaceFileErrorByThread: Record<string, { path: string; message: string } | null>;
  resourceShares: ResourceShare[]; approvalHistory: ApprovalHistoryItem[]; workerResources: WorkerResource[];
  workerAccounts: WorkerAccountSlot[]; teams: StudioTeam[]; cronjobs: Cronjob[];
  cronjobModalState: CronjobModalState; secrets: UserSecret[]; gitCloneHistory: GitCloneHistoryEntry[];
  threadRepositoriesByThread: Record<string, ThreadManagedRepository[]>;
  theme: ThemeMode; themePreference: UserPreferences['theme']; viewer: string;
  sites: SiteInfo[]; identities: Identity[]; projects: Project[]; threads: Thread[];
  centerView: CenterViewMode; dashboardExpandedPane: DashboardExpandedPane; projectSection?: ProjectSection; settingsSection: SettingsSection; activeProjectId: string | null; activeThreadId: string;
  scrollTargetSeq: { seq: number; nonce: number } | null; threadFocusSeq: number | null;
  sidebarSearch: string; timelineFilter: TimelineFilter;
  panelsByThread: ReadonlyMap<string, ThreadPanel>;
  rightPanelOpen: boolean; rightPanelMode: RightPanelMode; fileBrowserOpen: boolean;
  selectedRunIdByThread: Record<string, string | null>; openTabsByThread: Record<string, string[]>;
  previewTabByThread: Record<string, string | null>; activeFileByThread: Record<string, string | null>;
  filesByThread: Record<string, WorkspaceFile[]>; foldersByThread: Record<string, string[]>;
  isLiveSession: boolean;
  workspaceLoad: Record<string, { error?: string; pending: boolean }>;
  gitByThread: Record<string, WorkspaceGitRepo>; compareFileByThread: Record<string, Record<string, boolean>>;
  languageOverridesByThread: Record<string, Record<string, string | undefined>>;
  markdownPreviewByThread: Record<string, Record<string, boolean>>;
  revealFileRequest: { threadId: string; path: string; nonce: number } | null;
  editorWordWrap: boolean; compareSideBySide: boolean;
  composerDraftByThread: Record<string, string>; composerAttachmentsByThread: Record<string, Attachment[]>;
  replyTargetByThread: Record<string, ReplyTarget | null>; composerQuotesByThread: Record<string, ComposerQuoteItem[]>;
  composerQuoteModeByThread: Record<string, MultiQuoteMode>;
  composerFocusRequestByThread: Record<string, number>;
  skippedWakeByThread: Record<string, Record<string, boolean>>;
  wikiByProject: Record<string, ProjectWikiPage[]>; activeWikiSlugByProject: Record<string, string>;
  wikiDraftMode: 'view' | 'edit' | 'new'; wikiDraftGroup: string; wikiDraftTitle: string; wikiDraftBody: string;
  userPinnedByViewer: Record<string, string[]>;
  collapsedProjectsByViewer: Record<string, Record<string, boolean>>;
  userThreadDraftsByViewer: Record<string, NewThreadDraft[]>;
  executionHolds: ExecutionGateHold[]; executionGatePolicy: ExecutionGatePolicy;
  invitations: ThreadInvitation[];
  identityPopover: IdentityPopoverState;
  siteConsoleOpen: boolean; spawnAgentModalOpen: boolean; spawnAgentOriginThreadId: string | null;
  lastAgentRename: { fromAddress: string; toAddress: string; seq: number } | null;
  newThreadModalOpen: boolean; newThreadDefaultProjectId: string | null; newProjectModalOpen: boolean;

  // Derived selectors
  getIdentity(address: string): Identity | undefined;
  getProject(projectId: string | null): Project | null;
  getThreadAccess(thread: Thread, viewerAddr?: string): ThreadAccessInfo;
  canViewProject(project: Project, viewerAddr?: string): boolean;
  canTalkInProject(project: Project, viewerAddr?: string): boolean;
  canManageProject(project: Project, viewerAddr?: string): boolean;
  getProjectRole(project: Project, viewerAddr?: string): ProjectRoleInfo;
  canDeleteProject(project: Project, viewerAddr?: string): boolean;
  canMoveThreadToProject(thread: Thread, targetProjectId: string | null, viewerAddr?: string): boolean;
  canPinThread(thread: Thread, viewerAddr?: string): boolean;
  isThreadUserPinned(threadId: string, viewerAddr?: string): boolean;
  getVisibleProjects(): Project[];
  getVisibleThreads(): Thread[];
  openThreads: Thread[];
  getPendingExecutionHoldsForThread(threadId: string): ExecutionGateHold[];
  getVisiblePendingExecutionHolds(viewerAddr?: string): { hold: ExecutionGateHold; thread?: Thread }[];
  getPendingInvitationsForThread(threadId: string): ThreadInvitation[];
  getPendingInvitationsForViewer(viewerAddr?: string): ThreadInvitation[];
  getUnreadCountForThread(thread: Thread, viewerAddr?: string): number;
  getUnhandledMentionsForViewer(viewerAddr?: string): { thread: Thread; post: ThreadPostItem }[];
  getSubscribedUpdatesForViewer(viewerAddr?: string): { thread: Thread; unreadCount: number }[];
  getViewerAttention(viewerAddr?: string): ViewerAttentionSummary;
  getDashboardActionableCount(viewerAddr?: string): number;
  computeThreadWakePlan(thread: Thread, draftText: string): WakePlan;
  getThreadWorkspaceSlug(thread: Thread): string;
}

export type StudioStoreChannel = 'draft' | 'search';

export interface StudioSelectorStore {
  getSnapshot(): StudioContextValue;
  subscribe(listener: () => void): () => void;
  subscribeChannel?(channel: StudioStoreChannel, listener: () => void): () => void;
  actions: StudioApi;
}

export const StudioContext = createContext<StudioContextValue | null>(null);
export const StudioStoreContext = createContext<StudioSelectorStore | null>(null);

export function shallowEqual<T>(a: T, b: T): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== 'object' || a === null || typeof b !== 'object' || b === null) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!Object.is(a[i], b[i])) return false;
    return true;
  }
  const ka = Object.keys(a as Record<string, unknown>), kb = Object.keys(b as Record<string, unknown>);
  if (ka.length !== kb.length) return false;
  for (let i = 0; i < ka.length; i++) {
    const k = ka[i]!;
    if (!Object.prototype.hasOwnProperty.call(b, k) || !Object.is((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k])) return false;
  }
  return true;
}

const NOOP_SUBSCRIBE = () => () => {};
const IS_SERVER = typeof window === 'undefined';

function useStudioSelectorServer<T>(
  selector: (state: StudioContextValue) => T,
  _isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const ctx = useContext(StudioContext);
  const store = useContext(StudioStoreContext);
  const snap = ctx ?? store?.getSnapshot();
  if (!snap) throw new Error('useStudioSelector must be used inside <StudioProvider>');
  return selector(snap);
}

function useStudioSelectorClient<T>(
  selector: (state: StudioContextValue) => T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const store = useContext(StudioStoreContext);
  const cacheRef = useRef<{ has: boolean; value: T }>({ has: false, value: undefined as T });
  const getSelection = () => {
    if (!store) throw new Error('useStudioSelector must be used inside <StudioProvider>');
    const next = selector(store.getSnapshot());
    if (cacheRef.current.has && isEqual(cacheRef.current.value, next)) return cacheRef.current.value;
    cacheRef.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(store ? store.subscribe : NOOP_SUBSCRIBE, getSelection, getSelection);
}

export const useStudioSelector = IS_SERVER ? useStudioSelectorServer : useStudioSelectorClient;

function useStudioChannelSelectorServer<T>(
  _channel: StudioStoreChannel,
  selector: (state: StudioContextValue) => T,
  _isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const ctx = useContext(StudioContext);
  const store = useContext(StudioStoreContext);
  const snap = ctx ?? store?.getSnapshot();
  if (!snap) throw new Error('useStudioChannelSelector must be used inside <StudioProvider>');
  return selector(snap);
}

function useStudioChannelSelectorClient<T>(
  channel: StudioStoreChannel,
  selector: (state: StudioContextValue) => T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const store = useContext(StudioStoreContext);
  const cacheRef = useRef<{ has: boolean; value: T }>({ has: false, value: undefined as T });
  const subscribe = useCallback(
    (listener: () => void) =>
      store
        ? store.subscribeChannel
          ? store.subscribeChannel(channel, listener)
          : store.subscribe(listener)
        : NOOP_SUBSCRIBE(),
    [store, channel],
  );
  const getSelection = () => {
    if (!store) throw new Error('useStudioChannelSelector must be used inside <StudioProvider>');
    const next = selector(store.getSnapshot());
    if (cacheRef.current.has && isEqual(cacheRef.current.value, next)) return cacheRef.current.value;
    cacheRef.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(subscribe, getSelection, getSelection);
}

export const useStudioChannelSelector = IS_SERVER
  ? useStudioChannelSelectorServer
  : useStudioChannelSelectorClient;

function useOptionalStudioSelectorServer<T>(
  selector: (state: StudioContextValue) => T,
  fallback: T,
  _isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const ctx = useContext(StudioContext);
  const store = useContext(StudioStoreContext);
  const snap = ctx ?? store?.getSnapshot();
  return snap ? selector(snap) : fallback;
}

function useOptionalStudioSelectorClient<T>(
  selector: (state: StudioContextValue) => T,
  fallback: T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const store = useContext(StudioStoreContext);
  const cacheRef = useRef<{ has: boolean; value: T }>({ has: false, value: fallback });
  const getSelection = () => {
    if (!store) return fallback;
    const next = selector(store.getSnapshot());
    if (cacheRef.current.has && isEqual(cacheRef.current.value, next)) return cacheRef.current.value;
    cacheRef.current = { has: true, value: next };
    return next;
  };
  return useSyncExternalStore(store ? store.subscribe : NOOP_SUBSCRIBE, getSelection, getSelection);
}

export const useOptionalStudioSelector = IS_SERVER
  ? useOptionalStudioSelectorServer
  : useOptionalStudioSelectorClient;

function useStudioActionsServer(): StudioApi {
  const ctx = useContext(StudioContext);
  const store = useContext(StudioStoreContext);
  const res = ctx ?? store?.actions;
  if (res) return res;
  throw new Error('useStudioActions must be used inside <StudioProvider>');
}

function useStudioActionsClient(): StudioApi {
  const store = useContext(StudioStoreContext);
  if (!store) throw new Error('useStudioActions must be used inside <StudioProvider>');
  return store.actions;
}

export const useStudioActions = IS_SERVER ? useStudioActionsServer : useStudioActionsClient;

export function useStudio(): StudioContextValue {
  const ctx = useContext(StudioContext);
  if (!ctx) throw new Error('useStudio must be used inside <StudioProvider>');
  return ctx;
}
