import type {
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  DeploymentMode,
  Identity,
  MailGateHold,
  MailGatePolicy,
  NewThreadDraft,
  PeerPairingRequest,
  Project,
  ProjectPermission,
  ProjectWikiPage,
  ResourceShare,
  ResourceSharePolicy,
  SiteInfo,
  SpawnAgentInput,
  Thread,
  ThreadPostItem,
  ThreadRunItem,
  UpdateAgentInput,
  UserPreferences,
  VirtualDirIconKey,
  VirtualThreadDirectory,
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

  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

let activeActorAddress: string | null = null;

export function setHttpClientActor(address: string | null): void {
  activeActorAddress = address;
}

export interface StudioBootstrapResponse {
  deploymentMode?: DeploymentMode;
  viewer: string;
  isSiteAdmin?: boolean;
  sites: SiteInfo[];
  identities: Identity[];
  workerResources?: WorkerResource[];
  projects: Project[];
  threads: Thread[];
  wikiByProject?: Record<string, ProjectWikiPage[]>;
  mailHolds?: MailGateHold[];
  mailGatePolicy?: MailGatePolicy;
  userPinnedThreads?: string[];
  userPinnedByViewer?: Record<string, string[]>;
  userArchivedThreads?: string[];
  userArchivedByViewer?: Record<string, string[]>;
  userVirtualDirs?: VirtualThreadDirectory[];
  userVirtualDirsByViewer?: Record<string, VirtualThreadDirectory[]>;
  userThreadDirs?: Record<string, string>;
  userThreadDirByViewer?: Record<string, Record<string, string>>;
  userThreadDrafts?: NewThreadDraft[];
  userThreadDraftsByViewer?: Record<string, NewThreadDraft[]>;
  resourceShares?: ResourceShare[];
  approvalHistory?: ApprovalHistoryItem[];
  peerRequests?: PeerPairingRequest[];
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
  if (activeActorAddress) {
    headers['x-misakas-actor'] = activeActorAddress;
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
    try {
      const text = await res.text();
      if (text) {
        const parsed = JSON.parse(text) as { error?: string; message?: string };
        msg = parsed.error ?? parsed.message ?? text;
      }
    } catch {
      // Keep status message
    }
    recordHttpFailure(captureId, res.status, msg);
    throw new ApiError(res.status, msg);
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
): () => void {
  if (typeof EventSource === 'undefined') {
    return () => {};
  }
  const es = new EventSource('/fed/v1/studio/events');

  const emit = (type: string, rawData: string) => {
    let payload: unknown = rawData;
    try {
      payload = rawData ? JSON.parse(rawData) : null;
    } catch {
      // Non-JSON payload
    }
    recordSseFrame(type, rawData, payload);
    onEvent({ type, payload });
  };

  es.onmessage = (e: MessageEvent<string>) => {
    emit('message', e.data);
  };

  const namedEvents = [
    'bootstrap',
    'refresh',
    'project',
    'wiki',
    'thread',
    'post',
    'run',
    'hold',
    'gate',
    'directory',
    'share',
    'peer',
    'preferences',
    'workspace',
  ];
  for (const eventName of namedEvents) {
    es.addEventListener(eventName, (e: Event) => {
      const msg = e as MessageEvent<string>;
      emit(eventName, msg.data ?? '');
    });
  }

  if (onError) {
    es.onerror = onError;
  }

  return () => {
    es.close();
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
  initialMembers?: { address: string; permission: ProjectPermission }[];
}): Promise<{ project: Project; wiki?: ProjectWikiPage[] }> {
  return requestJson<{ project: Project; wiki?: ProjectWikiPage[] }>('/fed/v1/projects', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateProject(
  projectId: string,
  patch: Partial<Pick<Project, 'name' | 'description' | 'status'>>,
): Promise<Project> {
  return requestJson<Project>(`/fed/v1/projects/${enc(projectId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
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
  return requestJson<Identity>(`/fed/v1/studio/agents/${enc(addr)}`, {
    method: 'PATCH',
    body: JSON.stringify(input),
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

export function apiSteerTurn(turnId: string, instruction: string): Promise<unknown> {
  return requestJson<unknown>(`/fed/v1/turns/${enc(turnId)}/steer`, {
    method: 'POST',
    body: JSON.stringify({ instruction }),
  });
}

export function apiCancelTurn(turnId: string, reason?: string): Promise<unknown> {
  return requestJson<unknown>(`/fed/v1/turns/${enc(turnId)}/cancel`, {
    method: 'POST',
    body: JSON.stringify({ reason }),
  });
}

export function apiCompactThreadAgent(
  threadId: string,
  addr: string,
  currentUsedTokens?: number,
): Promise<{ compactedTokens?: number }> {
  return requestJson<{ compactedTokens?: number }>(
    `/fed/v1/threads/${enc(threadId)}/agents/${enc(addr)}/compact`,
    {
      method: 'POST',
      body: JSON.stringify({ currentUsedTokens }),
    },
  );
}

// ---------------------------------------------------------------------------
// Inbox & Mentions
// ---------------------------------------------------------------------------

export function apiMarkThreadRead(threadId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/threads/${enc(threadId)}/read`, {
    method: 'POST',
  });
}

export function apiMarkAllRead(): Promise<void> {
  return requestJson<void>('/fed/v1/inbox/read-all', {
    method: 'POST',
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

export function apiHandleAllMentions(): Promise<void> {
  return requestJson<void>('/fed/v1/inbox/mentions/handle-all', {
    method: 'POST',
  });
}

// ---------------------------------------------------------------------------
// Personal Sidebar (Pins, Virtual Directories, Drafts)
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

export function apiCreateVirtualDirectory(input: {
  name: string;
  parentId?: string | null;
}): Promise<VirtualThreadDirectory> {
  return requestJson<VirtualThreadDirectory>('/fed/v1/me/directories', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiUpdateVirtualDirectory(
  dirId: string,
  patch: Partial<{
    name: string;
    parentId: string | null;
    collapsed: boolean;
    icon: VirtualDirIconKey;
    color: string | null;
  }>,
): Promise<VirtualThreadDirectory> {
  return requestJson<VirtualThreadDirectory>(`/fed/v1/me/directories/${enc(dirId)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch),
  });
}

export function apiDeleteVirtualDirectory(dirId: string): Promise<void> {
  return requestJson<void>(`/fed/v1/me/directories/${enc(dirId)}`, {
    method: 'DELETE',
  });
}

export function apiAssignThreadDirectory(
  threadId: string,
  directoryId: string | null,
): Promise<void> {
  return requestJson<void>(`/fed/v1/me/directories/assignments/${enc(threadId)}`, {
    method: 'PUT',
    body: JSON.stringify({ directoryId }),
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

export function apiDecideStudioHold(
  holdId: string,
  action: 'release' | 'reject',
  grantPolicy?: ResourceSharePolicy,
): Promise<{ hold?: MailGateHold; thread?: Thread }> {
  return requestJson<{ hold?: MailGateHold; thread?: Thread }>(
    `/fed/v1/studio/holds/${enc(holdId)}/decision`,
    {
      method: 'POST',
      body: JSON.stringify(
        grantPolicy ? { action, grantPolicy } : { action },
      ),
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

export function apiRequestPeerPairing(input: {
  peerEndpoint: string;
  peerSiteId?: string;
}): Promise<PeerPairingRequest> {
  return requestJson<PeerPairingRequest>('/fed/v1/peers/pair', {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function apiDecidePeerRequest(
  requestId: string,
  action: 'approve' | 'reject',
): Promise<PeerPairingRequest> {
  return requestJson<PeerPairingRequest>(
    `/fed/v1/peers/requests/${enc(requestId)}/decision`,
    {
      method: 'POST',
      body: JSON.stringify({ action }),
    },
  );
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
    `/fed/v1/threads/${enc(threadId)}/files/rename`,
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
