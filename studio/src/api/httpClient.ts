import type {
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  CreateUserSecretInput,
  Cronjob,
  CronjobInput,
  CronjobPatch,
  CronjobRun,
  Identity,
  MailGateHold,
  MailGatePolicy,
  MintSecretLeasesInput,
  MintedSecretLease,
  NewThreadDraft,
  Project,
  ProjectColorKey,
  ProjectIconKey,
  ProjectPermission,
  ProjectWikiPage,
  ResourceShare,
  ResourceSharePolicy,
  RunToolEvent,
  SecretAccessDetail,
  SecretLease,
  SiteInfo,
  SlotExternalPolicy,
  SlotLocalPolicy,
  SlotPeerDelegation,
  SpawnAgentInput,
  StudioTeam,
  Thread,
  ThreadPostItem,
  ThreadRunItem,
  UpdateAgentInput,
  UpdateUserSecretInput,
  UserPreferences,
  UserSecret,
  WorkerAccountSlot,
  WorkerLoginSession,
  WorkerResource,
  WorkspaceFile,
  WorkspaceGitRepo,
} from '../types/models';
import {
  recordHttpFailure,
  recordHttpStart,
  recordHttpSuccess,
  recordSseFrame,
} from './devtoolsRecorder';

export class ApiError extends Error {
  readonly status: number;
  readonly details?: unknown;

  constructor(status: number, message: string, details?: unknown) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.details = details;
  }
}

export interface StudioBootstrapResponse {
  bootId?: string;
  currentSeq?: number;
  peeringEnabled?: boolean;
  viewer: string;
  isSiteAdmin?: boolean;
  sites: SiteInfo[];
  identities: Identity[];
  workerResources?: WorkerResource[];
  workerAccounts?: WorkerAccountSlot[];
  teams?: StudioTeam[];
  projects: Project[];
  threads: Thread[];
  wikiByProject?: Record<string, ProjectWikiPage[]>;
  mailHolds?: MailGateHold[];
  mailGatePolicy?: MailGatePolicy;
  userPinnedThreads?: string[];
  userPinnedByViewer?: Record<string, string[]>;
  userArchivedThreads?: string[];
  userArchivedByViewer?: Record<string, string[]>;
  userThreadDrafts?: NewThreadDraft[];
  userThreadDraftsByViewer?: Record<string, NewThreadDraft[]>;
  resourceShares?: ResourceShare[];
  approvalHistory?: ApprovalHistoryItem[];
  cronjobs?: Cronjob[];
  secrets?: UserSecret[];
  preferences?: Partial<UserPreferences>;
  filesByThread?: Record<string, WorkspaceFile[]>;
  foldersByThread?: Record<string, string[]>;
  gitByThread?: Record<string, WorkspaceGitRepo>;
}

export interface StudioStreamEvent {
  type: string;
  payload: unknown;
}

async function requestJson<T>(path: string, init?: RequestInit): Promise<T> {
  if (typeof fetch !== 'function') {
    throw new Error('fetch is unavailable in this environment');
  }
  const headers: Record<string, string> = {
    Accept: 'application/json',
  };
  if (init?.body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  if (init?.headers) {
    const extra = new Headers(init.headers);
    extra.forEach((value, key) => {
      headers[key] = value;
    });
  }

  let parsedReqBody: unknown;
  if (typeof init?.body === 'string' && init.body.trim()) {
    try {
      parsedReqBody = JSON.parse(init.body);
    } catch {
      parsedReqBody = init.body;
    }
  } else if (init?.body !== undefined) {
    parsedReqBody = String(init.body);
  }

  const captureId = recordHttpStart({
    method: init?.method ?? 'GET',
    url: path,
    requestHeaders: headers,
    requestBody: parsedReqBody,
  });

  let res: Response;
  try {
    res = await fetch(path, {
      credentials: 'same-origin',
      ...init,
      headers,
    });
  } catch (err) {
    const errMsg = err instanceof Error ? err.message : String(err);
    recordHttpFailure(captureId, null, errMsg);
    throw err;
  }

  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    let details: unknown;
    try {
      const text = await res.text();
      if (text) {
        const parsed = JSON.parse(text) as {
          error?: string;
          message?: string;
          details?: unknown;
        };
        msg = parsed.error ?? parsed.message ?? text;
        details = parsed.details;
      }
    } catch {
      // Keep status message
    }
    recordHttpFailure(captureId, res.status, msg);
    throw new ApiError(res.status, msg, details);
  }

  if (res.status === 204) {
    recordHttpSuccess(captureId, res.status, null);
    return undefined as T;
  }

  const text = await res.text();
  if (!text) {
    recordHttpSuccess(captureId, res.status, null);
    return undefined as T;
  }
  const parsedRes = JSON.parse(text) as T;
  recordHttpSuccess(captureId, res.status, parsedRes);
  return parsedRes;
}

function enc(value: string): string {
  return encodeURIComponent(value);
}

// ---------------------------------------------------------------------------
// Bootstrap, SSE & Preferences
// ---------------------------------------------------------------------------

export function fetchStudioBootstrap(): Promise<StudioBootstrapResponse> {
  return requestJson<StudioBootstrapResponse>('/fed/v1/studio/bootstrap');
}

export function openStudioEventStream(
  onEvent: (event: StudioStreamEvent) => void,
  onError?: (err: Event) => void,
  snapshot?: Pick<StudioBootstrapResponse, 'bootId' | 'currentSeq'>,
): () => void {
  if (typeof EventSource === 'undefined') {
    return () => {};
  }
  // The server samples this cursor before building the snapshot. Browser retries
  // send Last-Event-ID, which takes precedence over the original query parameter.
  let cursor = snapshot?.bootId && typeof snapshot.currentSeq === 'number'
    ? `${snapshot.bootId}:${snapshot.currentSeq}`
    : '';
  let current: EventSource | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let retryDelay = 2000;

  const emit = (type: string, message: MessageEvent<string>) => {
    if (message.lastEventId) cursor = message.lastEventId;
    retryDelay = 2000;
    const rawData = message.data ?? '';
    let payload: unknown = rawData;
    try {
      payload = rawData ? JSON.parse(rawData) : null;
    } catch {
      // Non-JSON payload
    }
    recordSseFrame(type, rawData, payload);
    onEvent({ type, payload });
  };

  const namedEvents = [
    'hello',
    'resync_required',
    'run_updated',
    'run_frames',
    'post_created',
    'hold_created',
    'hold_decided',
    'gate_policy_updated',
    'thread_created',
    'thread_updated',
    'thread_pinned',
    'thread_summary_updated',
    'thread_read',
    'participant_updated',
    'project_created',
    'project_updated',
    'project_deleted',
    'project_member_updated',
    'wiki_updated',
    'wiki_deleted',
    'agent_spawned',
    'agent_updated',
    'agent_archived',
    'agent_unarchived',
    'agent_deleted',
    'account_archived',
    'account_unarchived',
    'account_deleted',
    'worker_accounts_updated',
    'worker_login_updated',
    'teams_updated',
    'cronjob_updated',
    'cronjob_deleted',
    'secret_updated',
    'secret_deleted',
  ];
  function connect() {
    const after = cursor ? '?after=' + enc(cursor) : '';
    const es = new EventSource('/fed/v1/studio/events' + after);
    current = es;
    es.onmessage = (e) => emit('message', e);
    for (const eventName of namedEvents) {
      es.addEventListener(eventName, (e) => emit(eventName, e as MessageEvent<string>));
    }

    es.onerror = (error) => {
      if (current !== es) return;
      onError?.(error);
      // CONNECTING has built-in retries. CLOSED (e.g. after an HTTP 502)
      // needs a new EventSource initialized with the last delivered ID.
      if (es.readyState === EventSource.CLOSED && retry === undefined) {
        retry = setTimeout(() => {
          retry = undefined;
          if (current === es) connect();
        }, retryDelay);
        retryDelay = Math.min(60_000, retryDelay * 2);
      }
    };
  }

  connect();
  return () => {
    clearTimeout(retry);
    current?.close();
    current = undefined;
  };
}

export function apiUpdatePreferences(
  patch: Partial<UserPreferences>,
): Promise<UserPreferences> {
  return requestJson<UserPreferences>('/fed/v1/me/preferences', {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

// ---------------------------------------------------------------------------
// Projects & Members
// ---------------------------------------------------------------------------

export function apiCreateProject(input: {
  name: string;
  description: string;
  icon?: ProjectIconKey;
  color?: ProjectColorKey | null;
  initialMembers?: { address: string; permission: ProjectPermission }[];
}): Promise<{ project: Project; wiki?: ProjectWikiPage[] }> {
  return requestJson<{ project: Project; wiki?: ProjectWikiPage[] }>('/fed/v1/projects', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateProject(
  projectId: string,
  patch: Partial<{
    name: string;
    description: string;
    status: Project['status'];
    icon: ProjectIconKey | null;
    color: ProjectColorKey | null;
  }>,
): Promise<Project> {
  return requestJson<Project>(`/fed/v1/projects/${enc(projectId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function apiDeleteProject(projectId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/projects/${enc(projectId)}`, {
    method: 'DELETE',
  });
}

export function apiAddProjectMember(
  projectId: string,
  input: { address: string; permission: ProjectPermission },
): Promise<Project> {
  return requestJson<Project>(`/fed/v1/projects/${enc(projectId)}/members`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateProjectMember(
  projectId: string,
  addr: string,
  input: { permission: ProjectPermission },
): Promise<Project> {
  return requestJson<Project>(
    `/fed/v1/projects/${enc(projectId)}/members/${enc(addr)}`,
    {
      method: 'PATCH',
      body: JSON.stringify(input),
    },
  );
}

export function apiRemoveProjectMember(
  projectId: string,
  addr: string,
): Promise<void> {
  return requestJson<void>(
    `/fed/v1/projects/${enc(projectId)}/members/${enc(addr)}`,
    { method: 'DELETE' },
  );
}

// ---------------------------------------------------------------------------
// Project Wiki
// ---------------------------------------------------------------------------

export function apiCreateWikiPage(
  projectId: string,
  input: { slug?: string; group: string; title: string; body: string },
): Promise<ProjectWikiPage> {
  return requestJson<ProjectWikiPage>(`/fed/v1/projects/${enc(projectId)}/wiki`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpsertWikiPage(
  projectId: string,
  slug: string,
  input: { group: string; title: string; body: string },
): Promise<ProjectWikiPage> {
  return requestJson<ProjectWikiPage>(
    `/fed/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`,
    {
      method: 'PUT',
      body: JSON.stringify(input),
    },
  );
}

export function apiDeleteWikiPage(
  projectId: string,
  slug: string,
): Promise<void> {
  return requestJson<void>(
    `/fed/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`,
    { method: 'DELETE' },
  );
}

// ---------------------------------------------------------------------------
// Threads & Posts
// ---------------------------------------------------------------------------

export function apiCreateThread(input: {
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
  spawnAgent?: SpawnAgentInput;
}): Promise<{ thread: Thread; files?: WorkspaceFile[]; git?: WorkspaceGitRepo }> {
  return requestJson<{ thread: Thread; files?: WorkspaceFile[]; git?: WorkspaceGitRepo }>(
    '/fed/v1/threads',
    {
      method: 'POST',
      body: JSON.stringify(input),
    },
  );
}

export function apiGetThread(threadId: string): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}`);
}

export function apiUpdateThread(
  threadId: string,
  patch: Partial<Pick<Thread, 'status' | 'projectId' | 'title' | 'labels'>>,
): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function apiPinThread(threadId: string): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}/pin`, {
    method: 'PUT',
  });
}

export function apiUnpinThread(threadId: string): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}/pin`, {
    method: 'DELETE',
  });
}

export function apiCreatePost(
  threadId: string,
  input: {
    body: string;
    inReplyTo: number | null;
    attachments?: Attachment[];
    skippedTargets?: string[];
  },
): Promise<{
  thread?: Thread;
  post?: ThreadPostItem;
  runs?: ThreadRunItem[];
  holds?: MailGateHold[];
}> {
  return requestJson<{
    thread?: Thread;
    post?: ThreadPostItem;
    runs?: ThreadRunItem[];
    holds?: MailGateHold[];
  }>(`/fed/v1/threads/${enc(threadId)}/posts`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiSetThreadSummaryAgent(
  threadId: string,
  agentAddress: string | null,
): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}/summary-agent`, {
    method: 'PUT',
    body: JSON.stringify({ agentAddress }),
  });
}

export function apiRefreshThreadSummary(threadId: string): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}/summary/refresh`, {
    method: 'POST',
  });
}

export function apiUpdateThreadSummary(
  threadId: string,
  summary: string,
): Promise<Thread> {
  return requestJson<Thread>(`/fed/v1/threads/${enc(threadId)}/summary`, {
    method: 'PUT',
    body: JSON.stringify({ summary }),
  });
}

export function apiUpsertThreadParticipant(
  threadId: string,
  addr: string,
  input: { subscribed: boolean; triggerPolicy?: AgentTriggerPolicy },
): Promise<Thread> {
  return requestJson<Thread>(
    `/fed/v1/threads/${enc(threadId)}/participants/${enc(addr)}`,
    {
      method: 'PUT',
      body: JSON.stringify(input),
    },
  );
}

export function apiRemoveThreadParticipant(
  threadId: string,
  addr: string,
): Promise<Thread | void> {
  return requestJson<Thread | void>(
    `/fed/v1/threads/${enc(threadId)}/participants/${enc(addr)}`,
    { method: 'DELETE' },
  );
}

export function apiListWorkerResources(): Promise<WorkerResource[]> {
  return requestJson<WorkerResource[]>('/fed/v1/studio/workers');
}

export function apiSpawnStudioAgent(input: SpawnAgentInput): Promise<Identity> {
  return requestJson<Identity>('/fed/v1/studio/agents', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateStudioAgent(addr: string, input: UpdateAgentInput): Promise<Identity> {
  const { workerAddress: _workerAddress, ...rest } = input as UpdateAgentInput & {
    workerAddress?: string;
  };
  return requestJson<Identity>(`/fed/v1/studio/agents/${enc(addr)}`, {
    method: 'PATCH',
    body: JSON.stringify(rest),
  });
}

export function apiArchiveStudioAgent(addr: string): Promise<Identity> {
  return requestJson<Identity>(`/fed/v1/studio/agents/${enc(addr)}/archive`, {
    method: 'POST',
  });
}

export function apiListApprovalHistory(): Promise<ApprovalHistoryItem[]> {
  return requestJson<ApprovalHistoryItem[]>('/fed/v1/me/approval-history');
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

export interface TurnFrameEntry {
  frame_seq: number;
  raw_json: string;
  created_at?: string;
}

export interface TurnFramesResponse {
  turn_id: string;
  attempt_id: string | null;
  last_frame_seq: number;
  frames: TurnFrameEntry[];
}

export function apiGetTurnFrames(
  turnId: string,
  options?: { attemptId?: string; afterSeq?: number; signal?: AbortSignal },
): Promise<TurnFramesResponse> {
  const params = new URLSearchParams();
  if (options?.attemptId) {
    params.set('attempt_id', options.attemptId);
  }
  if (typeof options?.afterSeq === 'number' && options.afterSeq > 0) {
    params.set('after_seq', String(options.afterSeq));
  }
  const qs = params.toString();
  return requestJson<TurnFramesResponse>(
    `/fed/v1/turns/${enc(turnId)}/frames${qs ? `?${qs}` : ''}`,
    { signal: options?.signal },
  );
}

export interface ActivityPage {
  turn_id: string;
  attempt_id: string;
  activities: {
    activity_seq: number;
    event: RunToolEvent | { kind: 'run'; status: ThreadRunItem['status']; time: string };
  }[];
  has_more: boolean;
}

export function apiGetTurnActivities(
  turnId: string,
  attemptId: string,
  afterSeq: number,
  signal?: AbortSignal,
): Promise<ActivityPage> {
  const params = new URLSearchParams({ attempt_id: attemptId, after_seq: String(afterSeq) });
  return requestJson<ActivityPage>(
    `/fed/v1/turns/${enc(turnId)}/activities?${params}`,
    { signal },
  );
}

export function apiSteerStudioRun(
  threadId: string,
  runId: string,
  instruction: string,
): Promise<unknown> {
  return requestJson<unknown>(
    `/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/steer`,
    {
      method: 'POST',
      body: JSON.stringify({ instruction }),
    },
  );
}

export function apiCancelStudioRun(
  threadId: string,
  runId: string,
  reason?: string,
): Promise<unknown> {
  return requestJson<unknown>(
    `/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/cancel`,
    {
      method: 'POST',
      body: JSON.stringify(reason !== undefined ? { reason } : {}),
    },
  );
}

export function apiReconcileStudioRun(
  threadId: string,
  runId: string,
  outcome: 'completed' | 'failed' | 'cancelled' | 'uncertain',
  summary?: string,
): Promise<unknown> {
  return requestJson<unknown>(
    `/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/reconcile`,
    {
      method: 'POST',
      body: JSON.stringify(
        summary !== undefined ? { outcome, summary } : { outcome },
      ),
    },
  );
}

// ---------------------------------------------------------------------------
// Inbox & Mentions
// ---------------------------------------------------------------------------

export function apiMarkThreadRead(threadId: string, upToSeq?: number): Promise<void> {
  return requestJson<void>(`/fed/v1/threads/${enc(threadId)}/read`, {
    method: 'POST',
    body: JSON.stringify(
      typeof upToSeq === 'number' ? { up_to_seq: upToSeq } : {},
    ),
  });
}

export function apiMarkAllRead(watermarks?: Record<string, number>): Promise<void> {
  return requestJson<void>('/fed/v1/inbox/read-all', {
    method: 'POST',
    body: JSON.stringify(watermarks ? { watermarks } : {}),
  });
}

export function apiMarkMentionHandled(
  threadId: string,
  seq: number,
): Promise<void> {
  return requestJson<void>(
    `/fed/v1/threads/${enc(threadId)}/posts/${seq}/mention-handled`,
    { method: 'POST' },
  );
}

export function apiHandleAllMentions(watermarks?: Record<string, number>): Promise<void> {
  return requestJson<void>('/fed/v1/inbox/mentions/handle-all', {
    method: 'POST',
    body: JSON.stringify(watermarks ? { watermarks } : {}),
  });
}

// ---------------------------------------------------------------------------
// Personal Sidebar (Pins, Archives, Drafts)
// ---------------------------------------------------------------------------

export function apiPinUserThread(threadId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/pinned-threads/${enc(threadId)}`, {
    method: 'PUT',
  });
}

export function apiUnpinUserThread(threadId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/pinned-threads/${enc(threadId)}`, {
    method: 'DELETE',
  });
}

export function apiArchiveUserThread(threadId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/archived-threads/${enc(threadId)}`, {
    method: 'PUT',
  });
}

export function apiUnarchiveUserThread(threadId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/archived-threads/${enc(threadId)}`, {
    method: 'DELETE',
  });
}

export function apiCreateThreadDraft(input: {
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
}): Promise<NewThreadDraft> {
  return requestJson<NewThreadDraft>('/fed/v1/me/thread-drafts', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateThreadDraft(
  draftId: string,
  input: {
    title: string;
    prompt: string;
    projectId: string | null;
    summaryAgent: string | null;
  },
): Promise<NewThreadDraft> {
  return requestJson<NewThreadDraft>(`/fed/v1/me/thread-drafts/${enc(draftId)}`, {
    method: 'PUT',
    body: JSON.stringify(input),
  });
}

export function apiDeleteThreadDraft(draftId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/thread-drafts/${enc(draftId)}`, {
    method: 'DELETE',
  });
}

// ---------------------------------------------------------------------------
// Gate Policy & Holds
// ---------------------------------------------------------------------------

export function apiPauseGateSender(
  addr: string,
  reason = '',
): Promise<unknown> {
  return requestJson<unknown>(`/fed/v1/gate/senders/${enc(addr)}/pause`, {
    method: 'POST',
    body: JSON.stringify({ reason }),
  });
}

export function apiResumeGateSender(addr: string): Promise<unknown> {
  return requestJson<unknown>(`/fed/v1/gate/senders/${enc(addr)}/resume`, {
    method: 'POST',
  });
}

export function apiSetInboundGatePolicy(
  target: string,
  holdInbound: boolean,
): Promise<unknown> {
  return requestJson<unknown>('/fed/v1/gate/inbound-policy', {
    method: 'POST',
    body: JSON.stringify({ target, hold_inbound: holdInbound, holdInbound }),
  });
}

export interface HoldHashBinding {
  hold_id: string;
  revision: number;
  content_hash: string;
  recipients_hash: string;
  attachments_hash: string;
}

export interface AncestorHoldSummary {
  hold_id: string;
  direction: string;
  origin_site: string;
  message_id: string;
  thread_id?: string | null;
  triggered_by_seq?: number | null;
  sender: string;
  revision: number;
  content_hash: string;
  recipients_hash: string;
  attachments_hash: string;
  reason: string;
  payload_preview: string;
}

export interface AncestorHoldWarningDetails {
  code: 'unapproved_ancestor_holds' | 'rejected_ancestor_holds';
  requires_confirmation: boolean;
  target_hold_id: string;
  conversation_address: string;
  ancestor_holds: AncestorHoldSummary[];
}

export interface HoldDecisionRequest {
  action: 'release' | 'reject';
  revision: number;
  content_hash: string;
  recipients_hash: string;
  attachments_hash: string;
  grant_policy?: ResourceSharePolicy | null;
  confirm_ancestor_approval?: boolean;
  confirmed_ancestor_holds?: HoldHashBinding[];
  confirm_rejected_ancestors?: boolean;
}

export function apiDecideStudioHold(
  holdId: string,
  req: HoldDecisionRequest,
): Promise<{ hold?: MailGateHold; thread?: Thread }> {
  return requestJson<{ hold?: MailGateHold; thread?: Thread }>(
    `/fed/v1/studio/holds/${enc(holdId)}/decision`,
    {
      method: 'POST',
      body: JSON.stringify({
        action: req.action,
        revision: req.revision,
        content_hash: req.content_hash,
        recipients_hash: req.recipients_hash,
        attachments_hash: req.attachments_hash,
        ...(req.grant_policy !== undefined ? { grant_policy: req.grant_policy } : {}),
        ...(req.confirm_ancestor_approval !== undefined
          ? { confirm_ancestor_approval: req.confirm_ancestor_approval }
          : {}),
        ...(req.confirmed_ancestor_holds !== undefined
          ? { confirmed_ancestor_holds: req.confirmed_ancestor_holds }
          : {}),
        ...(req.confirm_rejected_ancestors !== undefined
          ? { confirm_rejected_ancestors: req.confirm_rejected_ancestors }
          : {}),
      }),
    },
  );
}

// ---------------------------------------------------------------------------
// Resource Shares & SPIFFE Peer Pairing
// ---------------------------------------------------------------------------

export function apiCreateResourceShare(input: {
  resourceAddress: string;
  granteeAddress: string;
}): Promise<ResourceShare> {
  return requestJson<ResourceShare>('/fed/v1/resources/shares', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiDeleteResourceShare(shareId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/resources/shares/${enc(shareId)}`, {
    method: 'DELETE',
  });
}

export function apiSetResourceSharePolicy(input: {
  resourceAddress: string;
  granteeAddress: string;
  policy: ResourceSharePolicy;
}): Promise<ResourceShare> {
  return requestJson<ResourceShare>('/fed/v1/resources/shares/policy', {
    method: 'PUT',
    body: JSON.stringify(input),
  });
}

// ---------------------------------------------------------------------------
// Workspace Filesystem & Git Status
// ---------------------------------------------------------------------------

export function apiListWorkspaceFiles(threadId: string): Promise<{
  files: WorkspaceFile[];
  folders?: string[];
}> {
  return requestJson<{ files: WorkspaceFile[]; folders?: string[] }>(
    `/fed/v1/threads/${enc(threadId)}/files`,
  );
}

export function apiPutWorkspaceFile(
  threadId: string,
  filePath: string,
  content: string,
): Promise<WorkspaceFile> {
  return requestJson<WorkspaceFile>(
    `/fed/v1/threads/${enc(threadId)}/files/${enc(filePath)}`,
    {
      method: 'PUT',
      body: JSON.stringify({ content }),
    },
  );
}

export function apiCreateWorkspaceFolder(
  threadId: string,
  folderPath: string,
): Promise<{ path: string }> {
  return requestJson<{ path: string }>(`/fed/v1/threads/${enc(threadId)}/folders`, {
    method: 'POST',
    body: JSON.stringify({ path: folderPath }),
  });
}

export function apiRenameWorkspaceEntry(
  threadId: string,
  fromPath: string,
  toPath: string,
): Promise<{ fromPath: string; toPath: string }> {
  return requestJson<{ fromPath: string; toPath: string }>(
    `/fed/v1/threads/${enc(threadId)}/files-rename`,
    {
      method: 'POST',
      body: JSON.stringify({ fromPath, toPath }),
    },
  );
}

export function apiDeleteWorkspaceEntries(
  threadId: string,
  paths: string[],
): Promise<void> {
  return requestJson<void>(`/fed/v1/threads/${enc(threadId)}/files`, {
    method: 'DELETE',
    body: JSON.stringify({ paths }),
  });
}

export function apiGetWorkspaceGitStatus(
  threadId: string,
): Promise<WorkspaceGitRepo> {
  return requestJson<WorkspaceGitRepo>(
    `/fed/v1/threads/${enc(threadId)}/git/status`,
  );
}

export function mapHumanUser(req: {
  local_name: string;
  display_name: string;
}): Promise<{ user_id: string; address: string }> {
  return requestJson<{ user_id: string; address: string }>('/fed/v1/users/map', {
    method: 'POST',
    body: JSON.stringify({
      issuer: '',
      subject: '',
      local_name: req.local_name,
      display_name: req.display_name,
    }),
  });
}

// ---------------------------------------------------------------------------
// Worker Account Pool, Web CLI-Login Sessions & Teams
// ---------------------------------------------------------------------------

export interface UpdateWorkerAccountSlotPatch {
  label?: string;
  localPolicy?: SlotLocalPolicy;
  teamIds?: string[];
  externalPolicy?: SlotExternalPolicy;
  delegations?: SlotPeerDelegation[];
}

export interface BorrowWorkerAccountResponse {
  status: 'already_allowed' | 'hold_created';
  holdId?: string;
}

export interface StartWorkerLoginSessionInput {
  workerAddress: string;
  authMethod?: 'oauth' | 'api_key';
  apiKey?: string;
  provider?: string;
  label?: string;
  reloginSlotId?: string;
  localPolicy?: SlotLocalPolicy;
  teamIds?: string[];
}

export interface SubmitWorkerLoginInput {
  code?: string;
  confirm?: boolean;
}

export function fetchWorkerAccounts(): Promise<WorkerAccountSlot[]> {
  return requestJson<WorkerAccountSlot[]>('/fed/v1/studio/worker-accounts');
}

export function updateWorkerAccountSlot(
  slotId: string,
  patch: UpdateWorkerAccountSlotPatch,
): Promise<WorkerAccountSlot> {
  return requestJson<WorkerAccountSlot>(`/fed/v1/studio/worker-accounts/${enc(slotId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function logoutWorkerAccountSlot(slotId: string): Promise<WorkerAccountSlot> {
  return requestJson<WorkerAccountSlot>(`/fed/v1/studio/worker-accounts/${enc(slotId)}/logout`, {
    method: 'POST',
  });
}

export function requestBorrowWorkerAccountSlot(
  slotId: string,
  reason?: string,
): Promise<BorrowWorkerAccountResponse> {
  return requestJson<BorrowWorkerAccountResponse>(
    `/fed/v1/studio/worker-accounts/${enc(slotId)}/borrow`,
    {
      method: 'POST',
      body: JSON.stringify(reason !== undefined ? { reason } : {}),
    },
  );
}

export function startWorkerLoginSession(
  input: StartWorkerLoginSessionInput,
): Promise<WorkerLoginSession> {
  return requestJson<WorkerLoginSession>('/fed/v1/studio/worker-accounts/login-sessions', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function getWorkerLoginSession(loginId: string): Promise<WorkerLoginSession> {
  return requestJson<WorkerLoginSession>(
    `/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}`,
  );
}

export function submitWorkerLoginSession(
  loginId: string,
  input: SubmitWorkerLoginInput,
): Promise<WorkerLoginSession> {
  return requestJson<WorkerLoginSession>(
    `/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/submit`,
    {
      method: 'POST',
      body: JSON.stringify(input),
    },
  );
}

export function cancelWorkerLoginSession(loginId: string): Promise<WorkerLoginSession> {
  return requestJson<WorkerLoginSession>(
    `/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/cancel`,
    {
      method: 'POST',
    },
  );
}

export function fetchStudioTeams(): Promise<StudioTeam[]> {
  return requestJson<StudioTeam[]>('/fed/v1/studio/teams');
}

export function createStudioTeam(input: {
  name: string;
  description?: string;
  memberAddresses?: string[];
}): Promise<StudioTeam> {
  return requestJson<StudioTeam>('/fed/v1/studio/teams', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function updateStudioTeam(
  teamId: string,
  patch: { name?: string; description?: string },
): Promise<StudioTeam> {
  return requestJson<StudioTeam>(`/fed/v1/studio/teams/${enc(teamId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function deleteStudioTeam(teamId: string): Promise<{ deleted: true }> {
  return requestJson<{ deleted: true }>(`/fed/v1/studio/teams/${enc(teamId)}`, {
    method: 'DELETE',
  });
}

export function addStudioTeamMember(
  teamId: string,
  address: string,
  role?: 'member' | 'admin',
): Promise<StudioTeam> {
  return requestJson<StudioTeam>(`/fed/v1/studio/teams/${enc(teamId)}/members`, {
    method: 'POST',
    body: JSON.stringify(role !== undefined ? { address, role } : { address }),
  });
}

export function removeStudioTeamMember(teamId: string, address: string): Promise<StudioTeam> {
  return requestJson<StudioTeam>(
    `/fed/v1/studio/teams/${enc(teamId)}/members/${enc(address)}`,
    {
      method: 'DELETE',
    },
  );
}

// ---------------------------------------------------------------------------
// Per-User As-You-Type Word Prediction
// ---------------------------------------------------------------------------

export interface PredictWordCompleteInput {
  before?: string;
  prefix: string;
}

export interface PredictWordCompleteResponse {
  suffix?: string | null;
  confidence: number;
}

export function completeWordPrediction(
  input: PredictWordCompleteInput,
): Promise<PredictWordCompleteResponse> {
  return requestJson<PredictWordCompleteResponse>('/fed/v1/studio/predict/complete', {
    method: 'POST',
    body: JSON.stringify({
      before: input.before ?? '',
      prefix: input.prefix,
    }),
  });
}

// ---------------------------------------------------------------------------
// Cronjobs & URL Event Pollers
// ---------------------------------------------------------------------------

export interface CronjobDetailResponse {
  job: Cronjob;
  runs: CronjobRun[];
}

export interface CronjobRunNowApiResponse {
  job: Cronjob;
  run: CronjobRun;
}

export async function fetchCronjobs(): Promise<Cronjob[]> {
  const res = await requestJson<{ cronjobs: Cronjob[] }>('/fed/v1/cronjobs');
  return res.cronjobs ?? [];
}

export function fetchCronjobDetail(jobId: string): Promise<CronjobDetailResponse> {
  return requestJson<CronjobDetailResponse>(`/fed/v1/cronjobs/${enc(jobId)}`);
}

export function apiCreateCronjob(input: CronjobInput): Promise<Cronjob> {
  return requestJson<Cronjob>('/fed/v1/cronjobs', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateCronjob(jobId: string, patch: CronjobPatch): Promise<Cronjob> {
  return requestJson<Cronjob>(`/fed/v1/cronjobs/${enc(jobId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function apiDeleteCronjob(jobId: string): Promise<{ deleted: boolean; id: string }> {
  return requestJson<{ deleted: boolean; id: string }>(`/fed/v1/cronjobs/${enc(jobId)}`, {
    method: 'DELETE',
  });
}

export function apiRunCronjobNow(
  jobId: string,
  forcePrompt = false,
): Promise<CronjobRunNowApiResponse> {
  return requestJson<CronjobRunNowApiResponse>(`/fed/v1/cronjobs/${enc(jobId)}/run`, {
    method: 'POST',
    body: JSON.stringify({ forcePrompt }),
  });
}

// ---------------------------------------------------------------------------
// Encrypted User Secrets & Bounded Capability Leases
// ---------------------------------------------------------------------------

export async function fetchUserSecrets(): Promise<UserSecret[]> {
  const res = await requestJson<{ secrets: UserSecret[] }>('/fed/v1/me/secrets');
  return res.secrets ?? [];
}

export function apiCreateUserSecret(input: CreateUserSecretInput): Promise<UserSecret> {
  return requestJson<UserSecret>('/fed/v1/me/secrets', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateUserSecret(
  secretId: string,
  patch: UpdateUserSecretInput,
): Promise<UserSecret> {
  return requestJson<UserSecret>(`/fed/v1/me/secrets/${enc(secretId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function apiDeleteUserSecret(secretId: string): Promise<{ deleted: boolean; id: string }> {
  return requestJson<{ deleted: boolean; id: string }>(`/fed/v1/me/secrets/${enc(secretId)}`, {
    method: 'DELETE',
  });
}

export function fetchUserSecretAccesses(secretId: string): Promise<SecretAccessDetail> {
  return requestJson<SecretAccessDetail>(`/fed/v1/me/secrets/${enc(secretId)}/accesses`);
}

export async function apiMintSecretLeases(
  input: MintSecretLeasesInput,
): Promise<MintedSecretLease[]> {
  const res = await requestJson<{ leases: MintedSecretLease[] }>('/fed/v1/me/secrets/leases', {
    method: 'POST',
    body: JSON.stringify(input),
  });
  return res.leases ?? [];
}

export function apiRevokeSecretLease(leaseId: string): Promise<SecretLease> {
  return requestJson<SecretLease>(`/fed/v1/me/secret-leases/${enc(leaseId)}/revoke`, {
    method: 'POST',
  });
}
