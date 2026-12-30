export type ThemeMode = 'light' | 'dark';
export type CenterViewMode = 'dashboard' | 'wiki' | 'cronjobs' | 'project' | 'project-wiki' | 'thread' | 'settings';
export type RightPanelMode = 'info' | 'secrets' | 'runs' | 'git' | 'editor' | 'preview' | 'devtools';
export type TimelineFilter = 'conversation' | 'all';
export type ProjectPermission = 'read' | 'talk' | 'admin';
export type AgentTriggerPolicy = 'mention' | 'auto';
export type SettingsSection = 'general' | 'secrets' | 'resources' | 'resources-history';
export type ResourceSharePolicy = 'always_ask' | '1d' | '1w' | '1m' | '3m' | '1y' | 'permanent';
export type ProjectIconKey = 'folder' | 'star' | 'bookmark' | 'cpu' | 'terminal' | 'code' | 'bug' | 'shield' | 'archive' | 'book' | 'flame' | 'sparkles';
export type ProjectColorKey = 'blue' | 'cyan' | 'purple' | 'magenta' | 'red' | 'amber' | 'green' | 'teal';
export type RunToolEventKind = 'tool' | 'thought' | 'response' | 'blob';
export type RunToolEventStatus = 'running' | 'done' | 'error';
export type ExecutionGateScope = 'resource-owner' | 'cross-harness' | 'cross-site' | 'both' | 'local';
export type ExecutionGateStatus = 'pending' | 'released' | 'rejected' | 'expired' | 'invalidated';
export type ThreadSyncStatus = 'home' | 'synced' | 'stale' | 'syncing' | 'revoked';
export type ThreadRole = 'read' | 'talk' | 'admin' | 'creator';
export type ThreadInvitationStatus = 'pending' | 'accepted' | 'declined' | 'withdrawn' | 'expired';
export type MultiQuoteMode = 'stacked' | 'inline';
export type SlotHealth = 'loading' | 'ready' | 'unavailable' | 'exhausted' | 'auth_expired' | 'logged_out';
export type SlotLocalPolicy = 'owner_only' | 'allow_borrow' | 'allow_team' | 'allow_global';
export type SlotExternalPolicy = 'local_only' | 'share_control';
export type WorkerLoginAuthMethod = 'oauth' | 'api_key';
export type WorkerLoginPhase = 'initializing' | 'device_code' | 'oauth_code' | 'verifying' | 'prefetching';
export type CronjobTriggerKind = 'cron' | 'url_poll';
export type CronjobTargetMode = 'existing_thread' | 'new_thread';
export type CronjobPollCondition = 'on_change' | 'non_empty_2xx' | 'contains' | 'json_match';
export type SecretLeaseStatus = 'pending' | 'active' | 'expired' | 'exhausted' | 'revoked';

export type ProjectSection = 'threads' | 'board' | 'settings';
export const UNCATEGORIZED_PROJECT_ID = 'uncategorized';

export function normalizeTriggerPolicy(raw?: string | null): AgentTriggerPolicy {
  const norm = raw?.trim().toLowerCase();
  return norm === 'auto' ? 'auto' : 'mention';
}

export function isUncategorizedProjectId(projectId?: string | null): boolean {
  return projectId === UNCATEGORIZED_PROJECT_ID;
}

export interface ThreadRef { homeSite: string; threadId: string; }

export interface PendingThreadSubmission {
  id: string;
  operationId: string;
  kind: 'post' | 'edit_post' | 'invitation' | 'membership' | 'lifecycle' | 'fuse' | 'summary' | 'spawn' | 'control';
  author: string;
  inReplyTo?: number | null;
  body?: string;
  createdAt: string;
  status: 'pending' | 'retrying' | 'rejected';
  error?: string;
}

export interface SiteInfo {
  id: string; label: string; trustDomain?: string | null; subnet?: string; endpoint?: string; transport?: string | null; isLocal?: boolean;
  status: 'online' | 'degraded' | 'offline' | 'unknown';
}

export type AgentOption = string | number | boolean;

export type AgentHarnessConfig =
  | {
      kind: 'codex';
      advanced?: Record<string, AgentOption>;
      webSearch?: string | null;
      verbosity?: string | null;
      summary?: string | null;
      coldStart?: boolean;
    }
  | {
      kind: 'claude';
      advanced?: Record<string, AgentOption>;
      disabledTools?: string[];
      disableSkills?: boolean;
      coldStart?: boolean;
    }
  | {
      kind: 'agy';
      advanced?: Record<string, AgentOption>;
      agent?: string | null;
      mode?: string | null;
      timeoutSeconds?: number | null;
      sandbox?: boolean;
    }
  | {
      kind: 'omp';
      advanced?: Record<string, AgentOption>;
      disabledTools?: string[];
      coldStart?: boolean;
    }
  | {
      kind: 'meka';
      advanced?: Record<string, AgentOption>;
      profile?: string | null;
      project?: string | null;
      timeoutSeconds?: number | null;
    };

export interface Identity {
  address: string; name: string; site: string; kind: 'human' | 'agent'; displayName: string; role: string;
  harness?: string; model?: string; contextWindow?: number; sandboxMode?: string; reasoningEffort?: string;
  harnessConfig?: AgentHarnessConfig;
  status: 'online' | 'idle' | 'busy' | 'offline' | 'archived' | 'reserved';
  reserved?: boolean;
  reservationId?: string;
  reservationStatus?: string;
  workerAddress?: string; accountSlotId?: string; workspaceId?: string; permissionPolicyVersion?: number;
  creator?: string; archived?: boolean; archivedAt?: string; canManage?: boolean; canRename?: boolean;
  originThreadId?: string; originThreadIid?: number; originThreadTitle?: string;
  readyToMention?: boolean; readinessState?: 'ready' | 'loading' | 'unavailable'; readinessReason?: string;
  slotHealth?: SlotHealth; slotRemainingPct?: number;
}

export interface WorkerModelOption {
  id: string; displayName?: string; isDefault?: boolean; reasoningEfforts?: string[]; defaultReasoningEffort?: string;
}

export interface WorkerResource {
  id: string; address: string; name: string; site: string; harness: string;
  defaultModel?: string | null; models?: WorkerModelOption[]; modelsLoading?: boolean;
  permission?: AgentPermission | string; allowedPermissions?: AgentPermission[];
  status: 'online' | 'idle' | 'offline' | 'unknown'; description?: string; owners: string[]; sharable?: boolean; isLocal?: boolean;
}

export interface ApprovalHistoryItem {
  id: string; holdId: string; homeSite?: string; threadId?: string; threadIid?: number; threadTitle?: string;
  resourceAddress: string; requesterAddress: string; approverAddress: string;
  decision: 'approved' | 'rejected'; policyApplied?: string; reason?: string; createdAt: string;
}

export interface SpawnAgentInput {
  name?: string; displayName?: string; workerAddress: string; accountSlotId?: string;
  model?: string; reasoningEffort?: string; sandboxMode?: string; originThreadId?: string;
  harnessConfig?: AgentHarnessConfig;
}

export interface UpdateAgentInput {
  name?: string; displayName?: string; workerAddress?: string;
  model?: string; reasoningEffort?: string; sandboxMode?: string;
  harnessConfig?: AgentHarnessConfig | null;
}

export interface ProjectMember { address: string; permission: ProjectPermission; addedAt: string; }

export interface Project {
  id: string; name: string; description: string; icon?: ProjectIconKey; color?: ProjectColorKey;
  status: 'active' | 'archived'; creator: string; createdAt: string; members: ProjectMember[];
}

export interface Attachment {
  name: string; uri: string; path: string; size: string;
  kind: 'code' | 'diff' | 'text' | 'image' | 'audio' | 'video' | 'binary'; isText: boolean;
  sha256?: string; mediaType?: string; sizeBytes?: number;
  format?: string; fileCount?: number; baseCommit?: string | null;
}

export interface RunToolEvent {
  id?: string; time: string; kind: RunToolEventKind; status?: RunToolEventStatus;
  label: string; detail: string; durationMs?: number;
}

export interface PostEdit {
  editSeq: number;
  revision: number;
  editor: string;
  body: string;
  mentions: string[];
  attachments: Attachment[];
  silent?: boolean;
  skippedTargets?: string[];
  createdAt: string;
}

export interface ThreadPostItem {
  type: 'post'; id: string; seq: number; author: string; createdAt: string; inReplyTo: number | null;
  body: string; mentions: string[]; attachments: Attachment[]; triggeredRuns: string[];
  isAgreement?: boolean;
  fusedIntoSeq?: number; fusedSourceSeqs?: number[];
  editSeq?: number; editedAt?: string | null;
  originalBody?: string | null; originalAttachments?: Attachment[];
  edits?: PostEdit[];
  unreadFor?: string[]; unhandledMentionFor?: string[];
}

export interface FuseReviewComment {
  id: string; lineStart: number; lineEnd: number; lineText: string; comment: string; round: number;
}

export type ThreadFuseDraftStatus = 'drafting' | 'reviewing' | 'committed' | 'discarded';

export interface ThreadFuseDraft {
  id: string; threadId: string; sourceSeqs: number[]; inReplyTo?: number | null;
  status: ThreadFuseDraftStatus; round: number; version?: number; agentAddress?: string | null;
  draftMarkdown: string; comments: FuseReviewComment[]; committedPostSeq?: number | null;
  errorMessage?: string | null; createdBy: string; createdAt: string; updatedAt: string;
}

export interface ThreadEventItem {
  type: 'event'; id: string; createdAt: string; actor: string; action: string; detail?: string;
}

export interface RunUsageMetrics {
  inputTokens?: number; cachedInputTokens?: number; outputTokens?: number; reasoningTokens?: number;
  contextUsedTokens?: number; contextLimitTokens?: number; costUsd?: number;
}

export interface ThreadRunFrame { frameSeq: number; rawJson: string; createdAt?: string; }

export interface ThreadRunItem {
  type: 'run'; id: string; runId: string; turnId?: string; attemptId?: string; kind?: string; hopDepth?: number;
  agent: string; triggeredBySeq: number;
  status: 'running' | 'completed' | 'failed' | 'cancelled' | 'session_lost' | 'uncertain' | 'expired';
  deliveryStage?: 'queued' | 'claimed' | 'running' | 'reconciling';
  turnStatus?: string; attemptStatus?: string; workerId?: string; harness?: string; sessionId?: string;
  lastCheckpointSeq?: number; startedAt: string; claimedAt?: string; finishedAt?: string;
  leaseExpiresAt?: string; cancelRequestedAt?: string; duration: string; summary: string; streamPreview?: string;
  events: RunToolEvent[]; lastActivitySeq?: number; producedPostSeq?: number; producedPostSeqs?: number[];
  coalescedPostSeqs?: number[]; lastFrameSeq?: number; rawFrames?: ThreadRunFrame[];
  usage?: RunUsageMetrics;
  failureInfo?: { code?: string; willRetry?: boolean; providerTurnId?: string };
}

export type ThreadTimelineItem = ThreadPostItem | ThreadEventItem | ThreadRunItem;

export interface ParticipantSubscription {
  kind?: Identity['kind'];
  address: string;
  subscribed: boolean;
  triggerPolicy?: AgentTriggerPolicy;
  role?: ThreadRole;
  membershipId?: string;
  reserved?: boolean;
  reservationStatus?: string;
}

export interface ThreadInvitation {
  id: string;
  homeSite: string;
  threadId: string;
  threadTitle: string;
  inviterAddress: string;
  inviteeAddress: string;
  role: ThreadRole;
  status: ThreadInvitationStatus;
  expiresAt?: string | null;
  createdAt: string;
  updatedAt?: string;
}

export const PLAN_STAGES = ['backlog', 'planned', 'in_progress', 'in_review'] as const;
export const PLAN_PRIORITIES = ['none', 'low', 'medium', 'high'] as const;

export interface ThreadPlan {
  stage: typeof PLAN_STAGES[number];
  priority: typeof PLAN_PRIORITIES[number];
  owner: string | null;
}

export function isThreadPlan(value: unknown): value is ThreadPlan {
  if (!value || typeof value !== 'object') return false;
  const plan = value as Partial<ThreadPlan>;
  return PLAN_STAGES.some((stage) => stage === plan.stage)
    && PLAN_PRIORITIES.some((priority) => priority === plan.priority)
    && (plan.owner === null || (typeof plan.owner === 'string' && plan.owner.length > 0));
}

export interface Thread {
  id: string; threadId?: string; iid: number; projectId: string | null; hostSite: string; localSiteId?: string;
  title: string; status: 'open' | 'closed';
  revision?: number; syncStatus?: ThreadSyncStatus; pendingSubmissions?: PendingThreadSubmission[];
  currentSeq?: number;
  plan?: ThreadPlan;
  detailLoaded?: boolean;
  // Studio-only paging state. An end sequence separates history from the live tail.
  postHistory?: { hasEarlier: boolean; includeFolded: boolean; endSeq?: number };
  viewerRole?: ThreadRole;
  viewerSubscribed?: boolean;
  unreadCount?: number;
  unhandledMentionSeqs?: number[];
  unhandledMentions?: ThreadPostItem[];
  runningAgents?: string[];
  postCount?: number;
  pinned?: boolean; pinnedAt?: string; pinnedBy?: string; starter: string; createdAt: string; updatedAt: string;
  summaryAgent: string | null; summaryAuthor?: string | null; summary: string; summaryUpdatedAt: string | null;
  summaryPostSeq?: number; summaryRevision?: number;
  participants: ParticipantSubscription[]; items: ThreadTimelineItem[];
  fuseDrafts?: ThreadFuseDraft[];
}

export function threadCanonicalId(thread: Pick<Thread, 'id' | 'threadId'>): string {
  return thread.threadId && thread.threadId.length > 0 ? thread.threadId : thread.id;
}

export function matchesThreadIdentity(
  thread: Pick<Thread, 'id' | 'threadId' | 'hostSite'>,
  item: { homeSite?: string | null; threadId?: string | null },
): boolean {
  if (!item.threadId) return false;
  const canonicalId = threadCanonicalId(thread);
  if (item.homeSite && thread.hostSite) {
    return item.homeSite.toLowerCase() === thread.hostSite.toLowerCase() && item.threadId === canonicalId;
  }
  return item.threadId === thread.id || item.threadId === canonicalId;
}

export interface ProjectWikiPage {
  slug: string; group: string; title: string; body: string; updatedAt: string; updatedBy: string;
}

export interface ExecutionGateHold {
  accountBorrow?: boolean;
  id: string;
  wakeId: string;
  homeSite: string;
  threadId: string;
  triggerPostSeq: number;
  runId?: string;
  targetMembershipId: string;
  targetAddress: string;
  targetHarness?: string;
  targetSite?: string;
  requesterAddress: string;
  requesterHarness?: string;
  requesterSite?: string;
  scope?: ExecutionGateScope;
  authorizedInputHash: string;
  permissionCeiling: AgentPermission | string;
  payloadPreview: string;
  attachmentPaths: string[];
  revision: number;
  reason: string;
  status: ExecutionGateStatus;
  createdAt: string;
  expiresAt?: string | null;
  decidedBy?: string;
  decidedAt?: string;
  approvers?: string[];
  resourceKind?: 'agent' | 'worker' | 'spawn';
  reservationId?: string;
  spawnConfig?: {
    workerAddress: string;
    harness: string;
    targetSite: string;
    model?: string | null;
    reasoningEffort?: string | null;
    sandboxMode?: AgentPermission | string | null;
    requestedName?: string | null;
    reason?: string | null;
  };
}

export type AgentPermission = 'read-only' | 'workspace-write' | 'full-access';

export interface ExecutionGatePolicy {
  policyVersion?: number;
  gateCrossHarness?: boolean;
  defaultUnmatchedAction?: 'allow' | 'hold' | 'deny';
}

export interface WorkspaceFile {
  path: string;
  content: string;
  savedContent?: string;
  updatedAt: string;
  etag?: string;
  sizeBytes?: number;
  isBinary?: boolean;
  tooLarge?: boolean;
  contentLoaded?: boolean;
}

export interface WorkspaceGitLineStats {
  added: number;
  removed: number;
}

export interface WorkspaceGitRepoEntry {
  root: string;
  branch: string;
  commit: string;
  upstream?: string;
  ahead?: number;
  behind?: number;
  tooMany?: boolean;
  headFiles: Record<string, string>;
  renamedFrom?: Record<string, string>;
  statusByPath?: Record<string, string>;
  lineStatsByPath?: Record<string, WorkspaceGitLineStats>;
  ignoredPaths?: string[];
  stagedAdded?: string[];
}

export interface WorkspaceGitRepo {
  isGitRepo?: boolean;
  branch: string; commit: string; upstream?: string; ahead?: number; behind?: number;
  headFiles: Record<string, string>; renamedFrom?: Record<string, string>;
  statusByPath?: Record<string, string>;
  lineStatsByPath?: Record<string, WorkspaceGitLineStats>;
  ignoredPaths?: string[]; stagedAdded?: string[];
  repos?: WorkspaceGitRepoEntry[];
}

export interface ComposerQuoteItem { id: string; seq: number; author: string; excerpt: string; }
export interface ReplyTarget { seq: number; author: string; quoteText?: string; }
export type IdentityPopoverState = { address: string; anchorRect: { top: number; left: number; bottom: number; right: number } } | null;
export interface WakeEntry { address: string; reason: 'mention' | 'auto-subscribe' | 'subscriber'; skipped: boolean; }
export interface WakePlan { agents: WakeEntry[]; humans: WakeEntry[]; }

export interface ThreadAccessInfo {
  canRead: boolean; canTalk: boolean; canAdmin: boolean;
  roleLabel: 'Creator' | 'Admin' | 'Member · Talk' | 'Member · Read-only' | 'Public · Talk' | 'No access';
  role?: ThreadRole;
  isCreator: boolean; project: Project | null;
}

export type ThreadRepositoryAuth = 'none' | 'token' | 'password' | 'sshKey';
export type ThreadRepositoryAccessMode = 'readOnly' | 'push';

export interface ThreadRepositoryInput {
  repoUrl: string;
  dir?: string;
  baseRef?: string;
  shallow?: boolean;
  auth?: ThreadRepositoryAuth;
  username?: string;
  secretId?: string | null;
  accessMode?: ThreadRepositoryAccessMode;
  allowForcePush?: boolean;
  autoClone?: boolean;
}

export interface ThreadRepositoryPatch {
  repoUrl?: string;
  baseRef?: string;
  shallow?: boolean;
  auth?: ThreadRepositoryAuth;
  username?: string;
  secretId?: string | null;
  accessMode?: ThreadRepositoryAccessMode;
  allowForcePush?: boolean;
  autoClone?: boolean;
}

export interface ThreadManagedRepository {
  dir: string;
  repoUrl: string;
  baseRef: string;
  resolvedRef: string | null;
  headCommit: string | null;
  shallow: boolean;
  auth: ThreadRepositoryAuth;
  hasCredential: boolean;
  credentialHealthy: boolean;
  ownerAddress: string;
  isCredentialOwner: boolean;
  accessMode: ThreadRepositoryAccessMode;
  allowForcePush: boolean;
  autoClone: boolean;
  cloneStatus: 'registered' | 'cloning' | 'cloned' | 'failed';
  lastError: string | null;
  updatedAt: number;
  secretId?: string | null;
  username?: string;
}

export interface GitCloneHistoryEntry {
  repoUrl: string;
  dir: string;
  baseRef: string;
  shallow: boolean;
  auth: ThreadRepositoryAuth;
  username: string;
  secretId: string | null;
  secretMissing: boolean;
  accessMode: ThreadRepositoryAccessMode;
  allowForcePush: boolean;
  useCount: number;
  lastUsedAt: number;
}

export interface NewThreadDraft {
  repositories?: ThreadRepositoryInput[];
  spawnAgent?: SpawnAgentInput | null;
  id: string; title: string; prompt: string; projectId: string | null; summaryAgent: string | null; updatedAt: string;
}

export interface ResourceShare {
  id: string; resourceAddress: string; grantorAddress: string; granteeAddress: string; policy: ResourceSharePolicy;
  expiresAt?: string; lastRequestedAt?: string; requestCount?: number; active?: boolean;
  createdAt: string; updatedAt?: string;
}

export interface UserPreferences {
  theme: ThemeMode | 'auto'; locale: 'zh-CN' | 'en' | 'auto'; editorWordWrap: boolean; compareSideBySide: boolean;
}

export interface SlotPeerDelegation { peerSiteId: string; custodianAddress: string; }

export interface WorkerAccountSlot {
  id: string; resourceAddress: string; originSite: string; workerAddress: string; harness: string;
  ownerAddress: string; custodianAddress?: string | null; label: string; health: SlotHealth;
  remainingPct: number; resetAt?: string | null; quotaHint?: string | null;
  localPolicy: SlotLocalPolicy; teamIds: string[]; externalPolicy: SlotExternalPolicy;
  delegations: SlotPeerDelegation[]; activeTurnCount: number; boundAgentCount: number;
  viewerAccess: 'allow' | 'borrowable' | 'denied'; canManagePolicy: boolean; canLogout: boolean;
  createdAt: string; updatedAt: string;
}

export interface StudioTeamMember { address: string; role: 'member' | 'admin'; addedAt: string; }

export interface StudioTeam {
  id: string; siteId: string; name: string; description: string; creatorAddress: string;
  members: StudioTeamMember[]; canManage: boolean; createdAt: string; updatedAt: string;
}

export interface WorkerLoginChallenge {
  phase: WorkerLoginPhase; authUrl?: string | null; deviceCode?: string | null;
  awaitingCode: boolean; codeSubmitted: boolean; exited?: number | null;
}

export interface WorkerLoginSession {
  id: string; workerAddress: string; harness: string; authMethod: WorkerLoginAuthMethod;
  creatorAddress: string; targetSlotId: string; isRelogin: boolean; label: string;
  status: 'pending' | 'running' | 'completed' | 'failed' | 'cancelled';
  challenge?: WorkerLoginChallenge | null; error?: string | null; committedSlot?: WorkerAccountSlot | null;
  createdAt: string; expiresAt: string;
}

export interface Cronjob {
  id: string; siteId: string; ownerAddress: string; name: string; description: string; enabled: boolean;
  triggerKind: CronjobTriggerKind; cronExpr: string; timezone: string; intervalSecs: number;
  targetMode: CronjobTargetMode; threadId?: string | null; projectId?: string | null;
  threadTitleTemplate: string; agentAddress?: string | null; promptTemplate: string;
  pollUrl: string; pollMethod: 'GET' | 'POST'; pollHeaders: Record<string, string>; pollBody: string;
  pollTimeoutSecs: number; pollCondition: CronjobPollCondition; pollMatchPattern: string;
  pollJsonPath: string; pollFireOnInitial: boolean; nextRunAt?: string | null; running: boolean;
  lastRunAt?: string | null; lastTriggeredAt?: string | null;
  lastStatus: 'idle' | 'triggered' | 'polled_noop' | 'error'; lastError?: string | null;
  lastThreadId?: string | null; lastHttpStatus?: number | null; lastResponsePreview?: string | null;
  runCount: number; triggerCount: number; consecutiveFailures: number; createdAt: string; updatedAt: string;
}

export interface CronjobRun {
  id: string; jobId: string; triggerSource: 'scheduled' | 'manual';
  outcome: 'triggered' | 'polled_noop' | 'error'; startedAt: string; finishedAt: string; durationMs: number;
  threadId?: string | null; postSeq?: number | null; httpStatus?: number | null;
  responseSha256?: string | null; responsePreview?: string | null; detail: string;
}

export interface CronjobInput {
  name: string; description?: string; enabled?: boolean; triggerKind: CronjobTriggerKind;
  cronExpr?: string; timezone?: string; intervalSecs?: number; targetMode: CronjobTargetMode;
  threadId?: string | null; projectId?: string | null; threadTitleTemplate?: string;
  agentAddress?: string | null; promptTemplate: string; pollUrl?: string; pollMethod?: 'GET' | 'POST';
  pollHeaders?: Record<string, string>; pollBody?: string; pollTimeoutSecs?: number;
  pollCondition?: CronjobPollCondition; pollMatchPattern?: string; pollJsonPath?: string;
  pollFireOnInitial?: boolean;
}

export type CronjobPatch = Partial<CronjobInput>;

export interface CronjobModalState {
  open: boolean; editJob?: Cronjob | null; defaultKind?: CronjobTriggerKind; defaultThreadId?: string | null;
}

export interface UserSecret {
  version?: number;
  id: string; ownerAddress: string; name: string; description: string; needsUpdate: boolean;
  activeLeaseCount: number; totalLeaseCount: number; totalAccessCount: number;
  lastAccessedAt?: string | null; createdAt: string; updatedAt: string;
}

export interface SecretLease {
  secretVersion?: number; allowedSites?: string[];
  id: string; secretId: string; secretName: string; ttlSpec: string; maxUses: number; usedCount: number;
  expiresAt: string; revoked: boolean; status: SecretLeaseStatus; createdAt: string;
  homeSite?: string | null; threadId?: string | null; postSeq?: number | null; grantedAt?: string | null;
}

export interface ThreadSecretGrant {
  secretVersion: number;
  leaseId?: string | null; secretName: string; ownerAddress: string; postSeq: number;
  expiresAt: string; maxUses: number; usedCount: number;
  siteId: string; homeSite: string; allowedSites: string[]; eligibleSites?: string[];
}

export interface SecretAccessLog {
  id: string; secretId: string; leaseId: string; accessedAt: string; sourceIp: string; workerId: string;
  harness: string; agentAddress: string; turnId: string; attemptId: string; userAgent: string;
  leaseUsedCount: number; leaseMaxUses: number;
  requesterAddress?: string | null; siteId?: string | null;
  homeSite?: string | null; threadId?: string | null; postSeq?: number | null;
}

export interface SecretAuditEvent {
  id: string; at: string; outcome: 'ok' | 'granted' | 'denied';
  kind: 'imported' | 'created' | 'drafted' | 'activated' | 'sites_changed' | 'read' | 'rotated' | 'version_changed' | 'revoked' | 'deleted';
  secretId: string; secretName: string; secretVersion?: number | null; leaseId?: string | null;
  ownerAddress: string; actorAddress?: string | null; siteId: string;
  homeSite?: string | null; threadId?: string | null; postSeq?: number | null;
  allowedSites: string[]; previousAllowedSites: string[]; executingSite?: string | null;
  turnId?: string | null; attemptId?: string | null; turnInitiator?: string | null; steeringParticipants: string[];
}

export interface SecretAccessDetail { events?: SecretAuditEvent[]; secretId: string; leases: SecretLease[]; accesses: SecretAccessLog[]; }

export interface MintedSecretLease {
  leaseId: string; secretId: string; secretName: string; uri: string; siteId: string;
  ttlSpec: string; maxUses: number; expiresAt: string;
}

export interface CreateUserSecretInput { name: string; description?: string; value: string; }
export interface UpdateUserSecretInput { preserveGrantIds?: string[]; name?: string; description?: string; value?: string; }
export interface MintSecretLeasesInput {
  scope: 'thread';
  scopeVersion: 1;
  secretIds: string[];
  ttl: string;
  maxUses: number;
  threadId?: string;
}
