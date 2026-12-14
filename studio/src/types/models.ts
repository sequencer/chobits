export type ThemeMode = 'light' | 'dark';
export type DeploymentMode = 'local' | 'federation';
export type CenterViewMode = 'dashboard' | 'wiki' | 'project' | 'project-wiki' | 'thread' | 'settings';
export type RightPanelMode = 'info' | 'runs' | 'editor' | 'devtools';
export type SidebarThreadFilter = 'all' | 'subscribed' | 'mentions';
export type TimelineFilter = 'conversation' | 'all';
export type ProjectPermission = 'read' | 'talk' | 'admin';
export type AgentTriggerPolicy = 'auto' | 'mention';

export interface SiteInfo {
  id: string;
  label: string;
  trustDomain: string;
  subnet: string;
  transport: string;
  status: 'online' | 'degraded' | 'offline';
}

export interface Identity {
  address: string;
  name: string;
  site: string;
  kind: 'human' | 'agent';
  displayName: string;
  role: string;
  harness?: string;
  model?: string;
  contextWindow?: number;
  sandboxMode?: string;
  reasoningEffort?: 'low' | 'medium' | 'high' | 'xhigh';
  status: 'online' | 'idle' | 'busy';
}

export interface ProjectMember {
  address: string;
  permission: ProjectPermission;
  addedAt: string;
}

export interface Project {
  id: string;
  name: string;
  description: string;
  status: 'active' | 'archived';
  creator: string;
  createdAt: string;
  members: ProjectMember[];
}

export interface Attachment {
  name: string;
  uri: string;
  path: string;
  size: string;
  kind: 'code' | 'diff' | 'text' | 'image' | 'binary';
  isText: boolean;
}

export interface RunToolEvent {
  time: string;
  kind: 'tool' | 'blob' | 'thought' | 'mail';
  label: string;
  detail: string;
}

export interface ThreadPostItem {
  type: 'post';
  id: string;
  seq: number;
  author: string;
  createdAt: string;
  inReplyTo: number | null;
  body: string;
  mentions: string[];
  attachments: Attachment[];
  triggeredRuns: string[];
  unreadFor?: string[];
  unhandledMentionFor?: string[];
}

export interface ThreadEventItem {
  type: 'event';
  id: string;
  createdAt: string;
  actor: string;
  action: string;
  detail?: string;
}

export interface RunUsageMetrics {
  inputTokens: number;
  cachedInputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  contextUsedTokens: number;
  contextLimitTokens: number;
  costUsd: number;
  tokensPerSec?: number;
}

export interface ThreadRunItem {
  type: 'run';
  id: string;
  runId: string;
  agent: string;
  triggeredBySeq: number;
  status: 'running' | 'completed' | 'failed' | 'cancelled';
  hop: number;
  startedAt: string;
  duration: string;
  summary: string;
  streamPreview?: string;
  events: RunToolEvent[];
  producedPostSeq?: number;
  usage?: RunUsageMetrics;
}

export type ThreadTimelineItem = ThreadPostItem | ThreadEventItem | ThreadRunItem;

export interface ParticipantSubscription {
  address: string;
  subscribed: boolean;
  triggerPolicy?: AgentTriggerPolicy;
}

export interface HopGuardState {
  maxAutoHops: number;
  currentHops: number;
  paused: boolean;
  pendingAgent?: string;
  pendingTriggerSeq?: number;
}

export interface Thread {
  id: string;
  iid: number;
  projectId: string | null;
  hostSite: string;
  title: string;
  status: 'open' | 'closed';
  pinned?: boolean;
  pinnedAt?: string;
  pinnedBy?: string;
  starter: string;
  createdAt: string;
  updatedAt: string;
  labels: string[];
  summaryAgent: string | null;
  summary: string;
  summaryUpdatedAt: string | null;
  participants: ParticipantSubscription[];
  hopGuard: HopGuardState;
  items: ThreadTimelineItem[];
}

export interface ProjectWikiPage {
  slug: string;
  group: string;
  title: string;
  body: string;
  updatedAt: string;
  updatedBy: string;
}

export type MailGateScope = 'cross-harness' | 'cross-site' | 'both' | 'local';
export type MailGateStatus = 'pending' | 'released' | 'rejected' | 'invalidated';

export interface MailGateHold {
  id: string;
  threadId: string;
  triggeredBySeq: number;
  runId?: string;
  direction: 'outbound' | 'inbound';
  messageId: string;
  sender: string;
  senderHarness: string;
  senderSite: string;
  recipient: string;
  recipientHarness: string;
  recipientSite: string;
  scope: MailGateScope;
  payloadPreview: string;
  attachmentPaths: string[];
  revision: number;
  contentHash: string;
  recipientsHash: string;
  attachmentsHash: string;
  reason: string;
  status: MailGateStatus;
  createdAt: string;
  decidedBy?: string;
  decidedAt?: string;
}

export interface MailGatePolicy {
  gateCrossHarness: boolean;
  gateCrossSite: boolean;
  pausedSenders: Record<string, { paused: boolean; reason: string }>;
  inboundHoldTargets: Record<string, boolean>;
}

export interface WorkspaceFile {
  path: string;
  content: string;
  savedContent: string;
  updatedAt: string;
}

export interface WorkspaceGitRepo {
  branch: string;
  commit: string;
  upstream?: string;
  ahead?: number;
  behind?: number;
  /** Baseline HEAD committed file contents by workspace-relative path (e.g. 'rtl/cache_ctrl.sv'). */
  headFiles: Record<string, string>;
  /** Tracks renames: current relative path -> original HEAD relative path. */
  renamedFrom?: Record<string, string>;
  /** Relative paths or folder prefixes ignored by git (e.g. '.misakas/', 'sim/verilator_run.log'). */
  ignoredPaths?: string[];
  /** Relative paths explicitly staged as 'added' rather than 'untracked'. */
  stagedAdded?: string[];
}

export interface ReplyTarget {
  seq: number;
  author: string;
  quoteText?: string;
}

export type IdentityPopoverState = {
  address: string;
  anchorRect: {
    top: number;
    left: number;
    bottom: number;
    right: number;
  };
} | null;

export interface WakeEntry {
  address: string;
  reason: 'mention' | 'auto-subscribe' | 'subscriber';
  skipped: boolean;
}

export interface WakePlan {
  agents: WakeEntry[];
  humans: WakeEntry[];
}

export interface ThreadAccessInfo {
  canRead: boolean;
  canTalk: boolean;
  roleLabel: 'Creator' | 'Admin' | 'Member · Talk' | 'Member · Read-only' | 'Public · Talk' | 'No access';
  isCreator: boolean;
  project: Project | null;
}

export type VirtualDirIconKey =
  | 'folder'
  | 'star'
  | 'bookmark'
  | 'cpu'
  | 'terminal'
  | 'code'
  | 'bug'
  | 'shield'
  | 'archive'
  | 'book'
  | 'flame'
  | 'sparkles';

export interface VirtualThreadDirectory {
  id: string;
  name: string;
  parentId: string | null;
  collapsed?: boolean;
  icon?: VirtualDirIconKey;
  color?: string;
}

export interface NewThreadDraft {
  id: string;
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
  updatedAt: string;
}

export interface ResourceShare {
  id: string;
  resourceAddress: string;
  grantorAddress: string;
  granteeAddress: string;
  createdAt: string;
}

export interface PeerPairingRequest {
  id: string;
  peerSiteId: string;
  peerSiteUuid: string;
  peerSpiffeId?: string;
  peerPublicKeyB64: string;
  peerEndpoint: string;
  peerDescription: string;
  direction: 'inbound' | 'outbound';
  status: 'pending' | 'approved' | 'rejected';
  decidedBy?: string;
  decidedAt?: string;
  createdAt: string;
}

export interface UserPreferences {
  theme: ThemeMode;
  locale: 'zh-CN' | 'en';
  editorWordWrap: boolean;
  compareSideBySide: boolean;
}
