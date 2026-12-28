import type {
  AgentSpawnRequest,
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  CreateUserSecretInput,
  Cronjob,
  CronjobInput,
  CronjobPatch,
  CronjobRun,
  DecideSpawnRequestInput,
  ExecutionGateHold,
  ExecutionGatePolicy,
  FuseReviewComment,
  Identity,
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
  SecretAccessDetail,
  SecretLease,
  SiteInfo,
  SlotExternalPolicy,
  SlotLocalPolicy,
  SlotPeerDelegation,
  SpawnAgentInput,
  StudioTeam,
  Thread,
  ThreadPlan,
  ThreadFuseDraft,
  ThreadInvitation,
  ThreadPostItem,
  ThreadRole,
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
import {
  normalizeExecutionHold,
  normalizeCreatePostResponse,
  normalizeCreateProjectResponse,
  normalizeCreateThreadResponse,
  normalizeFuseCommitResult,
  normalizeFuseDraft,
  normalizeInvitationEnvelope,
  normalizeListInvitationsResponse,
  normalizeListPostsResponse,
  normalizePostFromWire,
  normalizeStudioBootstrap,
  normalizeSpawnRequest,
  normalizeSummaryMutationResult,
  normalizeThread,
  toWireAttachments,
  type FuseCommitResult,
  type NormalizedCreatePostResponse,
  type SummaryMutationResult,
} from './wireAdapters';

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

export type HttpAuthError =
  | { kind: 'unmapped'; issuer?: string; subject?: string; message: string }
  | { kind: 'unauthorized'; message: string };

export function parseAuthErrorFromApiError(err: unknown): HttpAuthError | null {
  if (!(err instanceof ApiError) || err.status !== 401) return null;
  const details =
    err.details && typeof err.details === 'object'
      ? (err.details as { code?: string; issuer?: string; subject?: string })
      : undefined;
  if (details?.code === 'unmapped_user') {
    return {
      kind: 'unmapped',
      issuer: details.issuer,
      subject: details.subject,
      message: err.message,
    };
  }
  return { kind: 'unauthorized', message: err.message };
}

const authErrorListeners = new Set<(err: HttpAuthError) => void>();

export function subscribeHttpAuthErrors(listener: (err: HttpAuthError) => void): () => void {
  authErrorListeners.add(listener);
  return () => {
    authErrorListeners.delete(listener);
  };
}

export interface StudioBootstrapResponse {
  bootId?: string;
  currentSeq?: number;
  peeringEnabled?: boolean;
  viewer: string;
  isSiteAdmin?: boolean;
  previewsConfigured?: boolean;
  completionModel?: string | null;
  sites: SiteInfo[];
  identities: Identity[];
  workerResources?: WorkerResource[];
  workerAccounts?: WorkerAccountSlot[];
  teams?: StudioTeam[];
  projects: Project[];
  threads: Thread[];
  wikiByProject?: Record<string, ProjectWikiPage[]>;
  executionHolds?: ExecutionGateHold[];
  executionGatePolicy?: ExecutionGatePolicy;
  invitations?: ThreadInvitation[];
  userPinnedThreads?: string[];
  userPinnedByViewer?: Record<string, string[]>;
  userThreadDrafts?: NewThreadDraft[];
  userThreadDraftsByViewer?: Record<string, NewThreadDraft[]>;
  resourceShares?: ResourceShare[];
  approvalHistory?: ApprovalHistoryItem[];
  spawnRequests?: AgentSpawnRequest[];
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

const enc = encodeURIComponent;

async function requestJson<T>(path: string, init?: RequestInit, transform?: (value: T, headers: Headers) => T): Promise<T> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  const method = (init?.method ?? 'GET').toUpperCase();
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (init?.body !== undefined) headers['Content-Type'] = 'application/json';
  if (init?.headers) new Headers(init.headers).forEach((v, k) => { headers[k] = v; });
  if (method !== 'GET' && method !== 'HEAD' && !Object.keys(headers).some((k) => k.toLowerCase() === 'idempotency-key')) {
    headers['Idempotency-Key'] = createIdempotencyKey();
  }

  let parsedReqBody: unknown;
  if (typeof init?.body === 'string' && init.body.trim()) {
    try { parsedReqBody = JSON.parse(init.body); } catch { parsedReqBody = init.body; }
  } else if (init?.body !== undefined) {
    parsedReqBody = String(init.body);
  }

  // Provider configuration carries a write-only API key. Prediction requests
  // contain unsent drafts and must also stay out of the diagnostics recorder.
  // Launch inputs and single-use tickets must stay out of Studio diagnostics.
  const captureId = path.startsWith('/fed/v1/studio/predict/') || path.includes('/previews') ? -1 : recordHttpStart({
    method: init?.method ?? 'GET',
    url: path,
    requestHeaders: headers,
    requestBody: parsedReqBody,
  });

  let res: Response;
  try {
    res = await fetch(path, { credentials: 'same-origin', ...init, headers });
  } catch (err) {
    recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
    throw err;
  }

  if (!res.ok) {
    let msg = `HTTP ${res.status}`;
    let details: unknown;
    try {
      const text = await res.text();
      if (text) {
        const parsed = JSON.parse(text) as { error?: string; message?: string; details?: unknown };
        msg = parsed.error ?? parsed.message ?? text;
        details = parsed.details;
      }
    } catch { /* keep status message */ }
    recordHttpFailure(captureId, res.status, msg);
    const apiErr = new ApiError(res.status, msg, details);
    if (res.status === 401) {
      const authErr = parseAuthErrorFromApiError(apiErr);
      if (authErr) {
        for (const listener of authErrorListeners) {
          try {
            listener(authErr);
          } catch {
            /* ignore auth listener errors */
          }
        }
      }
    }
    throw apiErr;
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
  return transform ? transform(parsedRes, res.headers) : parsedRes;
}

export function createIdempotencyKey(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `idem-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

function withIdempotencyKey(idempotencyKey?: string): RequestInit | undefined {
  return idempotencyKey ? { headers: { 'Idempotency-Key': idempotencyKey } } : undefined;
}

const send = <T>(method: string, path: string, body?: unknown, init?: RequestInit): Promise<T> =>
  requestJson<T>(path, { ...init, method, ...(body !== undefined ? { body: JSON.stringify(body) } : {}) });

const get = <T>(path: string, init?: RequestInit) => requestJson<T>(path, init);
const post = <T>(path: string, body?: unknown, init?: RequestInit) => send<T>('POST', path, body, init);
const put = <T>(path: string, body?: unknown, init?: RequestInit) => send<T>('PUT', path, body, init);
const patch = <T>(path: string, body?: unknown, init?: RequestInit) => send<T>('PATCH', path, body, init);
const del = <T>(path: string, body?: unknown, init?: RequestInit) => send<T>('DELETE', path, body, init);

const SSE_EVENTS = [
  'hello', 'resync_required', 'run_updated', 'run_frames', 'post_created',
  'hold_created', 'hold_updated', 'hold_decided', 'gate_policy_updated', 'completion_provider_updated',
  'spawn_request_created', 'spawn_request_decided',
  'thread_created', 'thread_updated', 'thread_pinned', 'thread_summary_updated',
  'thread_fuse_updated', 'thread_sync_updated',
  'invitation_created', 'invitation_updated',
  'thread_read', 'participant_updated',
  'project_created', 'project_updated', 'project_deleted', 'project_member_updated',
  'wiki_updated', 'wiki_deleted',
  'agent_spawned', 'agent_updated', 'agent_archived', 'agent_unarchived', 'agent_deleted',
  'account_archived', 'account_unarchived', 'account_deleted',
  'worker_resources_updated', 'presence_updated',
  'worker_accounts_updated', 'worker_login_updated', 'teams_updated',
  'cronjob_updated', 'cronjob_deleted', 'secret_updated', 'secret_deleted',
] as const;

// Bootstrap, SSE & Preferences
export const fetchStudioBootstrap = async (): Promise<StudioBootstrapResponse> =>
  normalizeStudioBootstrap(await get<unknown>('/fed/v1/studio/bootstrap'));

export async function apiGetProjectActivity(projectId: string | null, signal: AbortSignal) {
  const query = projectId === null ? '' : `?projectId=${enc(projectId)}`;
  const data = await get<Record<string, unknown[]>>(`/fed/v1/studio/project-activity${query}`, { signal });
  return new Map(Object.entries(data).map(([id, items]) => [id, normalizeThread({ items }).items]));
}

export function openStudioEventStream(
  onEvent: (event: StudioStreamEvent) => void,
  onError?: (err: Event) => void,
  snapshot?: Pick<StudioBootstrapResponse, 'bootId' | 'currentSeq'>,
): () => void {
  if (typeof EventSource === 'undefined') return () => {};
  let cursor =
    snapshot?.bootId && typeof snapshot.currentSeq === 'number'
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
    try { payload = rawData ? JSON.parse(rawData) : null; } catch { /* non-JSON */ }
    recordSseFrame(type, rawData, payload);
    onEvent({ type, payload });
  };

  function connect() {
    const es = new EventSource('/fed/v1/studio/events' + (cursor ? '?after=' + enc(cursor) : ''));
    current = es;
    es.onmessage = (e) => emit('message', e);
    for (const name of SSE_EVENTS) {
      es.addEventListener(name, (e) => emit(name, e as MessageEvent<string>));
    }
    es.onerror = (error) => {
      if (current !== es) return;
      onError?.(error);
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

export const apiUpdatePreferences = (p: Partial<UserPreferences>) =>
  patch<UserPreferences>('/fed/v1/me/preferences', p);

// Projects & Members
export const apiCreateProject = async (input: {
  name: string;
  description: string;
  icon?: ProjectIconKey;
  color?: ProjectColorKey | null;
  initialMembers?: { address: string; permission: ProjectPermission }[];
}) => normalizeCreateProjectResponse(await post<unknown>('/fed/v1/projects', input));

export const apiUpdateProject = (
  projectId: string,
  p: Partial<{
    name: string;
    description: string;
    status: Project['status'];
    icon: ProjectIconKey | null;
    color: ProjectColorKey | null;
  }>,
) => patch<Project>(`/fed/v1/projects/${enc(projectId)}`, p);

export const apiDeleteProject = (projectId: string) =>
  del<void>(`/fed/v1/projects/${enc(projectId)}`);

type ProjectMemberResult = { projectId: string; address: string; permission: ProjectPermission };

export const apiAddProjectMember = (
  projectId: string,
  input: { address: string; permission: ProjectPermission },
) => post<ProjectMemberResult>(`/fed/v1/projects/${enc(projectId)}/members`, input);

export const apiUpdateProjectMember = (
  projectId: string,
  addr: string,
  input: { permission: ProjectPermission },
) => patch<ProjectMemberResult>(`/fed/v1/projects/${enc(projectId)}/members/${enc(addr)}`, input);

export const apiRemoveProjectMember = (projectId: string, addr: string) =>
  del<void>(`/fed/v1/projects/${enc(projectId)}/members/${enc(addr)}`);

export const apiUpdateThreadPlan = (projectId: string, threadId: string, plan: ThreadPlan) =>
  put<ThreadPlan>(`/fed/v1/projects/${enc(projectId)}/threads/${enc(threadId)}/plan`, plan);

// Project Wiki
export const apiCreateWikiPage = (
  projectId: string,
  input: { slug?: string; group: string; title: string; body: string },
) => post<ProjectWikiPage>(`/fed/v1/projects/${enc(projectId)}/wiki`, input);

export const apiUpsertWikiPage = (
  projectId: string,
  slug: string,
  input: { group: string; title: string; body: string },
) => put<ProjectWikiPage>(`/fed/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`, input);

export const apiDeleteWikiPage = (projectId: string, slug: string) =>
  del<void>(`/fed/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`);

// Threads, Posts, Agents & Runs
export const apiCreateThread = async (input: {
  baseRef?: string;
  emptyWorkspace?: boolean;
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
  spawnAgent?: SpawnAgentInput;
  attachments?: Attachment[];
  secretLeaseIds?: string[];
  idempotencyKey?: string;
}) => {
  const { attachRefs, attachments } = toWireAttachments(input.attachments);
  const body = {
    title: input.title,
    prompt: input.prompt,
    ...(input.emptyWorkspace ? { emptyWorkspace: true } : input.baseRef ? { baseRef: input.baseRef } : {}),
    projectId: input.projectId,
    summaryAgent: input.summaryAgent,
    ...(input.spawnAgent ? { spawnAgent: input.spawnAgent } : {}),
    ...(attachments.length > 0 ? { attachments } : {}),
    ...(attachRefs.length > 0 ? { attachRefs } : {}),
    ...(input.secretLeaseIds?.length ? { secretLeaseIds: input.secretLeaseIds } : {}),
  };
  return normalizeCreateThreadResponse(
    await post<unknown>('/fed/v1/threads', body, withIdempotencyKey(input.idempotencyKey)),
  );
};

export const apiGetThread = async (threadId: string, options?: { includeFolded?: boolean }): Promise<Thread> => {
  const qs = options?.includeFolded ? '?include_folded=true' : '';
  return normalizeThread(await get<unknown>(`/fed/v1/threads/${enc(threadId)}${qs}`));
};

export const apiUpdateThread = async (
  threadId: string,
  p: Partial<Pick<Thread, 'status' | 'projectId' | 'title'>>,
): Promise<Thread> =>
  // The server treats null as an omitted field. An empty project ID clears the assignment.
  normalizeThread(await patch<unknown>(`/fed/v1/threads/${enc(threadId)}`, p.projectId === null ? { ...p, projectId: '' } : p));

export const apiPinThread = (threadId: string): Promise<{ pinned: boolean }> =>
  put<{ pinned: boolean }>(`/fed/v1/threads/${enc(threadId)}/pin`);
export const apiUnpinThread = (threadId: string): Promise<{ pinned: boolean }> =>
  del<{ pinned: boolean }>(`/fed/v1/threads/${enc(threadId)}/pin`);

export const apiListThreadPosts = async (
  threadId: string,
  options?: { before?: number; after?: number; limit?: number; includeFolded?: boolean },
): Promise<{ posts: ThreadPostItem[] }> => {
  const params = new URLSearchParams();
  if (typeof options?.before === 'number') params.set('before', String(options.before));
  if (typeof options?.after === 'number') params.set('after', String(options.after));
  if (typeof options?.limit === 'number') params.set('limit', String(options.limit));
  if (options?.includeFolded) params.set('include_folded', 'true');
  const qs = params.toString();
  return normalizeListPostsResponse(await get<unknown>(`/fed/v1/threads/${enc(threadId)}/posts${qs ? `?${qs}` : ''}`));
};

export const apiGetThreadPost = async (
  threadId: string,
  seq: number,
  options?: { chain?: boolean; replies?: boolean; includeFolded?: boolean },
): Promise<{ post: ThreadPostItem; chain: ThreadPostItem[]; replies: ThreadPostItem[] }> => {
  const params = new URLSearchParams();
  if (options?.chain) params.set('chain', 'true');
  if (options?.replies) params.set('replies', 'true');
  if (options?.includeFolded) params.set('include_folded', 'true');
  const qs = params.toString();
  const raw = await get<{ post?: unknown; chain?: unknown[]; replies?: unknown[] }>(
    `/fed/v1/threads/${enc(threadId)}/posts/${seq}${qs ? `?${qs}` : ''}`,
  );
  return {
    post: normalizePostFromWire(raw.post),
    chain: Array.isArray(raw.chain) ? raw.chain.map(normalizePostFromWire) : [],
    replies: Array.isArray(raw.replies) ? raw.replies.map(normalizePostFromWire) : [],
  };
};

export const apiCreatePost = async (
  threadId: string,
  input: {
    body: string;
    inReplyTo: number | null;
    attachments?: Attachment[];
    skippedTargets?: string[];
    silent?: boolean;
    secretLeaseIds?: string[];
    idempotencyKey?: string;
  },
): Promise<NormalizedCreatePostResponse> => {
  const { attachRefs, attachments } = toWireAttachments(input.attachments);
  const payload = {
    body: input.body,
    inReplyTo: input.inReplyTo,
    ...(attachRefs.length > 0 ? { attachRefs } : {}),
    ...(attachments.length > 0 ? { attachments } : {}),
    ...(input.skippedTargets?.length ? { skippedTargets: input.skippedTargets } : {}),
    ...(input.silent ? { silent: true } : {}),
    ...(input.secretLeaseIds?.length ? { secretLeaseIds: input.secretLeaseIds } : {}),
  };
  return normalizeCreatePostResponse(
    await post<unknown>(`/fed/v1/threads/${enc(threadId)}/posts`, payload, withIdempotencyKey(input.idempotencyKey)),
  );
};

export const apiSetThreadSummaryAgent = async (threadId: string, agentAddress: string | null): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await put<unknown>(`/fed/v1/threads/${enc(threadId)}/summary-agent`, { summaryAgent: agentAddress }));

export const apiRefreshThreadSummary = async (threadId: string): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await post<unknown>(`/fed/v1/threads/${enc(threadId)}/summary/refresh`));

export const apiUpdateThreadSummary = async (threadId: string, summary: string): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await put<unknown>(`/fed/v1/threads/${enc(threadId)}/summary`, { summary }));

export const apiListFuseDrafts = async (threadId: string): Promise<ThreadFuseDraft[]> => {
  const raw = await get<unknown[]>(`/fed/v1/threads/${enc(threadId)}/fuse-drafts`);
  return Array.isArray(raw) ? raw.map(normalizeFuseDraft) : [];
};

export const apiCreateFuseDraft = async (
  threadId: string,
  input: { sourceSeqs: number[]; agentAddress?: string | null; draftMarkdown?: string; instruction?: string },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/fed/v1/threads/${enc(threadId)}/fuse-drafts`, input));

export const apiUpdateFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; comments?: FuseReviewComment[]; expectedVersion: number },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await patch<unknown>(`/fed/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}`, input));

export const apiReviseFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; comments: FuseReviewComment[]; instruction?: string; agentAddress?: string | null; expectedVersion: number },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/fed/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/revise`, input));

export const apiCommitFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; expectedVersion: number; idempotencyKey?: string },
): Promise<FuseCommitResult> =>
  normalizeFuseCommitResult(
    await post<unknown>(
      `/fed/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/commit`,
      {
        ...(input.draftMarkdown !== undefined ? { draftMarkdown: input.draftMarkdown } : {}),
        expectedVersion: input.expectedVersion,
      },
      withIdempotencyKey(input.idempotencyKey),
    ),
  );

export const apiDiscardFuseDraft = async (threadId: string, draftId: string): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/fed/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/discard`));

export const apiUpsertThreadParticipant = async (
  threadId: string,
  addr: string,
  input: { subscribed: boolean } | { triggerPolicy: AgentTriggerPolicy } | { role: ThreadRole },
): Promise<void> => {
  await put(`/fed/v1/threads/${enc(threadId)}/participants/${enc(addr)}`, input);
};

export const apiRemoveThreadParticipant = async (threadId: string, addr: string): Promise<void> => {
  await del(`/fed/v1/threads/${enc(threadId)}/participants/${enc(addr)}`);
};

// Thread Invitations
export const apiListThreadInvitations = async (threadId: string): Promise<{ invitations: ThreadInvitation[] }> =>
  normalizeListInvitationsResponse(await get<unknown>(`/fed/v1/threads/${enc(threadId)}/invitations`));

export const apiCreateThreadInvitation = async (
  threadId: string,
  input: { inviteeAddress: string; role: ThreadRole; confirmFullHistoryDisclosure: boolean },
): Promise<{ invitation: ThreadInvitation; thread?: Thread }> =>
  normalizeInvitationEnvelope(
    await post<unknown>(`/fed/v1/threads/${enc(threadId)}/invitations`, {
      invitee: input.inviteeAddress,
      role: input.role,
      discloseHistoryConfirmed: input.confirmFullHistoryDisclosure,
    }),
  );

export const apiDecideThreadInvitation = async (
  threadId: string,
  invitationId: string,
  decision: 'accept' | 'decline',
): Promise<{ invitation: ThreadInvitation; thread?: Thread }> =>
  normalizeInvitationEnvelope(
    await post<unknown>(`/fed/v1/threads/${enc(threadId)}/invitations/${enc(invitationId)}/decide`, { decision }),
  );

export const apiWithdrawThreadInvitation = (threadId: string, invitationId: string) =>
  del<void>(`/fed/v1/threads/${enc(threadId)}/invitations/${enc(invitationId)}`);

export const apiListWorkerResources = () => get<WorkerResource[]>('/fed/v1/studio/workers');
export const apiSpawnStudioAgent = (input: SpawnAgentInput) => {
  const { originThreadId, ...settings } = input;
  return post<Identity>('/fed/v1/studio/agents', { ...settings, threadId: originThreadId });
};
export const apiUpdateStudioAgent = (addr: string, input: UpdateAgentInput) => {
  const { workerAddress: _w, ...rest } = input as UpdateAgentInput & { workerAddress?: string };
  return patch<Identity>(`/fed/v1/studio/agents/${enc(addr)}`, rest);
};
export const apiArchiveStudioAgent = (addr: string) =>
  post<Identity>(`/fed/v1/studio/agents/${enc(addr)}/archive`);
export const apiUnarchiveStudioAgent = (addr: string) =>
  post<Identity>(`/fed/v1/studio/agents/${enc(addr)}/unarchive`);
export const apiDeleteStudioAgent = (addr: string) =>
  del<{ deleted?: boolean; address?: string }>(`/fed/v1/studio/agents/${enc(addr)}`);
export const apiDecideSpawnRequest = async (requestId: string, input: DecideSpawnRequestInput) => {
  const { action, note, ...settings } = input;
  const response = await post<AgentSpawnRequest | { spawnRequest: AgentSpawnRequest; agent?: Identity; thread?: Thread; approvalRecord?: ApprovalHistoryItem }>(
    `/fed/v1/studio/spawn-requests/${enc(requestId)}/decision`,
    { ...settings, decision: action, decisionNote: note },
  );
  return 'spawnRequest' in response
    ? { ...response, spawnRequest: normalizeSpawnRequest(response.spawnRequest) }
    : { spawnRequest: normalizeSpawnRequest(response), agent: undefined, thread: undefined, approvalRecord: undefined };
};
export const apiListApprovalHistory = () => get<ApprovalHistoryItem[]>('/fed/v1/me/approval-history');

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
  if (options?.attemptId) params.set('attempt_id', options.attemptId);
  if (typeof options?.afterSeq === 'number' && options.afterSeq > 0) {
    params.set('after_seq', String(options.afterSeq));
  }
  const qs = params.toString();
  return get<TurnFramesResponse>(`/fed/v1/turns/${enc(turnId)}/frames${qs ? `?${qs}` : ''}`, {
    signal: options?.signal,
  });
}

export const apiSteerStudioRun = (
  threadId: string,
  runId: string,
  reason: string,
  { postSeq }: { postSeq: number },
) =>
  post<unknown>(`/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/steer`, {
    postSeq,
    ...(reason ? { reason } : {}),
  });

export const apiCancelStudioRun = (threadId: string, runId: string, reason?: string) =>
  post<unknown>(
    `/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/cancel`,
    reason !== undefined ? { reason } : {},
  );

export const apiReconcileStudioRun = (
  threadId: string,
  runId: string,
  outcome: 'completed' | 'failed' | 'cancelled' | 'uncertain',
  summary?: string,
) =>
  post<unknown>(
    `/fed/v1/threads/${enc(threadId)}/runs/${enc(runId)}/reconcile`,
    summary !== undefined ? { outcome, summary } : { outcome },
  );

// Inbox, Mentions & Personal Sidebar
export const apiMarkThreadRead = (threadId: string, upToSeq?: number) =>
  post<void>(`/fed/v1/threads/${enc(threadId)}/read`, typeof upToSeq === 'number' ? { up_to_seq: upToSeq } : {});

export const apiMarkAllRead = (watermarks?: Record<string, number>) =>
  post<void>('/fed/v1/inbox/read-all', watermarks ? { watermarks } : {});

export const apiMarkMentionHandled = (threadId: string, seq: number) =>
  post<void>(`/fed/v1/threads/${enc(threadId)}/posts/${seq}/mention-handled`);

export const apiHandleAllMentions = (watermarks?: Record<string, number>) =>
  post<void>('/fed/v1/inbox/mentions/handle-all', watermarks ? { watermarks } : {});

export const apiPinUserThread = (threadId: string) => put<void>(`/fed/v1/me/pinned-threads/${enc(threadId)}`);
export const apiUnpinUserThread = (threadId: string) => del<void>(`/fed/v1/me/pinned-threads/${enc(threadId)}`);

type ThreadDraftInput = Omit<NewThreadDraft, 'id' | 'updatedAt'>;

export const apiCreateThreadDraft = (input: ThreadDraftInput) =>
  post<NewThreadDraft>('/fed/v1/me/thread-drafts', input);

export const apiUpdateThreadDraft = (draftId: string, input: ThreadDraftInput) =>
  put<NewThreadDraft>(`/fed/v1/me/thread-drafts/${enc(draftId)}`, input);

export const apiDeleteThreadDraft = (draftId: string) => del<void>(`/fed/v1/me/thread-drafts/${enc(draftId)}`);

// Execution Gate Policy & Holds
export const apiListGateHolds = () =>
  get<unknown[]>('/fed/v1/gate/holds').then((holds) => holds.map(normalizeExecutionHold));

export interface HoldHashBinding {
  hold_id: string;
  wake_id: string;
  authorized_input_hash: string;
  permission_ceiling: string;
}

export interface RelatedHoldSummary extends HoldHashBinding {
  thread: { home_site: string; thread_id: string };
  trigger_post_seq?: number | null;
  requester: string;
  target_address: string;
  reason: string;
  payload_preview: string;
}

export interface RelatedHoldWarningDetails {
  code: 'related_pending_holds';
  requires_confirmation: true;
  target_hold_id: string;
  target_address: string;
  related_holds: RelatedHoldSummary[];
}

export interface HoldDecisionRequest {
  action: 'release' | 'reject';
  wake_id: string;
  permission_ceiling: string;
  authorized_input_hash: string;
  grant_policy?: ResourceSharePolicy | null;
  confirm_related_holds?: boolean;
  confirmed_related_holds?: HoldHashBinding[];
}

export const apiDecideExecutionHold = async (holdId: string, req: HoldDecisionRequest) => {
  const res = await post<{ hold?: unknown; thread?: Thread }>(`/fed/v1/gate/holds/${enc(holdId)}/decision`, req);
  return { ...res, hold: res.hold ? normalizeExecutionHold(res.hold) : undefined };
};

// Resource Shares & Workspace Files
export const apiCreateResourceShare = (input: { resourceAddress: string; granteeAddress: string }) =>
  post<ResourceShare>('/fed/v1/resources/shares', input);

export const apiDeleteResourceShare = (shareId: string) =>
  del<void>(`/fed/v1/resources/shares/${enc(shareId)}`);

export const apiSetResourceSharePolicy = (input: {
  resourceAddress: string;
  granteeAddress: string;
  policy: ResourceSharePolicy;
}) => put<ResourceShare>('/fed/v1/resources/shares/policy', input);

export const apiListWorkspaceFiles = (threadId: string) =>
  get<{ files: WorkspaceFile[]; folders?: string[] }>(`/fed/v1/threads/${enc(threadId)}/files`);

function withWorkspaceEtag(file: WorkspaceFile, headers: Headers): WorkspaceFile {
  return { ...file, etag: headers.get('ETag') ?? file.etag };
}

export const apiGetWorkspaceFile = (threadId: string, filePath: string) =>
  requestJson<WorkspaceFile>(`/fed/v1/threads/${enc(threadId)}/files/${enc(filePath)}`, undefined, withWorkspaceEtag);

export const apiPutWorkspaceFile = (
  threadId: string,
  filePath: string,
  content: string,
  options?: { ifMatch?: string; expectedVersion?: string; createOnly?: boolean },
) =>
  requestJson<WorkspaceFile>(
    `/fed/v1/threads/${enc(threadId)}/files/${enc(filePath)}`,
    {
      method: 'PUT',
      body: JSON.stringify({ content, ...(options?.expectedVersion ? { expected_version: options.expectedVersion } : {}) }),
      headers: {
        ...(options?.ifMatch ? { 'If-Match': options.ifMatch } : {}),
        ...(options?.createOnly ? { 'If-None-Match': '*' } : {}),
      },
    },
    withWorkspaceEtag,
  );

export const apiCreateWorkspaceFolder = (threadId: string, folderPath: string) =>
  post<{ path: string }>(`/fed/v1/threads/${enc(threadId)}/folders`, { path: folderPath });

export const apiRenameWorkspaceEntry = (threadId: string, fromPath: string, toPath: string) =>
  post<{ ok: boolean }>(`/fed/v1/threads/${enc(threadId)}/files-rename`, {
    from: fromPath,
    to: toPath,
  });

export const apiDeleteWorkspaceEntries = (threadId: string, paths: string[]) =>
  del<void>(`/fed/v1/threads/${enc(threadId)}/files`, { paths });

export const apiGetWorkspaceGitStatus = (threadId: string) =>
  get<WorkspaceGitRepo>(`/fed/v1/threads/${enc(threadId)}/git/status`);

export const mapHumanUser = (req: { local_name: string; display_name: string }) =>
  post<{ user_id: string; address: string }>('/fed/v1/users/map', {
    issuer: '',
    subject: '',
    local_name: req.local_name,
    display_name: req.display_name,
  });

// Worker Account Pool, Web CLI-Login Sessions & Teams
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

export const fetchWorkerAccounts = () => get<WorkerAccountSlot[]>('/fed/v1/studio/worker-accounts');
export const updateWorkerAccountSlot = (slotId: string, p: UpdateWorkerAccountSlotPatch) =>
  patch<WorkerAccountSlot>(`/fed/v1/studio/worker-accounts/${enc(slotId)}`, p);
export const logoutWorkerAccountSlot = (slotId: string) =>
  post<WorkerAccountSlot>(`/fed/v1/studio/worker-accounts/${enc(slotId)}/logout`);
export const probeWorkerAccountSlot = (slotId: string) =>
  post<{ ok: boolean; slotId: string }>(`/fed/v1/studio/worker-accounts/${enc(slotId)}/probe`);
export const requestBorrowWorkerAccountSlot = (slotId: string, reason?: string) =>
  post<BorrowWorkerAccountResponse>(
    `/fed/v1/studio/worker-accounts/${enc(slotId)}/borrow`,
    reason !== undefined ? { reason } : {},
  );
export const startWorkerLoginSession = (input: StartWorkerLoginSessionInput) =>
  post<WorkerLoginSession>('/fed/v1/studio/worker-accounts/login-sessions', input);
export const getWorkerLoginSession = (loginId: string) =>
  get<WorkerLoginSession>(`/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}`);
export const submitWorkerLoginSession = (loginId: string, input: SubmitWorkerLoginInput) =>
  post<WorkerLoginSession>(`/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/submit`, input);
export const cancelWorkerLoginSession = (loginId: string) =>
  post<WorkerLoginSession>(`/fed/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/cancel`);

export const fetchStudioTeams = () => get<StudioTeam[]>('/fed/v1/studio/teams');
export const createStudioTeam = (input: { name: string; description?: string; memberAddresses?: string[] }) =>
  post<StudioTeam>('/fed/v1/studio/teams', input);
export const updateStudioTeam = (teamId: string, p: { name?: string; description?: string }) =>
  patch<StudioTeam>(`/fed/v1/studio/teams/${enc(teamId)}`, p);
export const deleteStudioTeam = (teamId: string) =>
  del<{ deleted: true }>(`/fed/v1/studio/teams/${enc(teamId)}`);
export const addStudioTeamMember = (teamId: string, address: string, role?: 'member' | 'admin') =>
  post<StudioTeam>(
    `/fed/v1/studio/teams/${enc(teamId)}/members`,
    role !== undefined ? { address, role } : { address },
  );
export const removeStudioTeamMember = (teamId: string, address: string) =>
  del<StudioTeam>(`/fed/v1/studio/teams/${enc(teamId)}/members/${enc(address)}`);

// Word Prediction
export interface PredictWordCompleteInput {
  before?: string;
  prefix: string;
}

export interface PredictWordCompleteResponse {
  suffix?: string | null;
  confidence: number;
}

export const completeWordPrediction = (input: PredictWordCompleteInput) =>
  post<PredictWordCompleteResponse>('/fed/v1/studio/predict/complete', {
    before: input.before ?? '',
    prefix: input.prefix,
  });

export interface CompletionProvider {
  mode: 'completion' | 'chat';
  baseUrl: string;
  model: string;
}

export type ProviderChange = ({ action: 'enable'; apiKey: string } & CompletionProvider) | { action: 'disable' };

export const fetchCompletionProvider = (signal: AbortSignal) =>
  get<CompletionProvider | null>('/fed/v1/studio/predict/provider', { signal });

export const configureCompletion = (change: ProviderChange) =>
  patch<{ completionModel: string | null }>('/fed/v1/studio/predict/provider', change);

export const completePhrase = (prompt: string, signal: AbortSignal) =>
  post<{ suffix: string | null }>('/fed/v1/studio/predict/continue', { prompt }, { signal });

// Cronjobs & URL Event Pollers
export interface CronjobDetailResponse {
  job: Cronjob;
  runs: CronjobRun[];
}

export interface CronjobRunNowApiResponse {
  job: Cronjob;
  run: CronjobRun;
}

export const fetchCronjobs = async (): Promise<Cronjob[]> =>
  get<Cronjob[]>('/fed/v1/cronjobs');
export const fetchCronjobDetail = (jobId: string) =>
  get<CronjobDetailResponse>(`/fed/v1/cronjobs/${enc(jobId)}`);
export const apiCreateCronjob = (input: CronjobInput) => post<Cronjob>('/fed/v1/cronjobs', input);
export const apiUpdateCronjob = (jobId: string, p: CronjobPatch) =>
  patch<Cronjob>(`/fed/v1/cronjobs/${enc(jobId)}`, p);
export const apiDeleteCronjob = (jobId: string) =>
  del<{ deleted: boolean; id: string }>(`/fed/v1/cronjobs/${enc(jobId)}`);
export const apiRunCronjobNow = (jobId: string, forcePrompt = false) =>
  post<CronjobRunNowApiResponse>(`/fed/v1/cronjobs/${enc(jobId)}/run`, { forcePrompt });

// Encrypted User Secrets & Bounded Capability Leases
export const fetchUserSecrets = async (): Promise<UserSecret[]> =>
  get<UserSecret[]>('/fed/v1/me/secrets');
export const apiCreateUserSecret = (input: CreateUserSecretInput) =>
  post<UserSecret>('/fed/v1/me/secrets', input);
export const apiUpdateUserSecret = (secretId: string, p: UpdateUserSecretInput) =>
  patch<UserSecret>(`/fed/v1/me/secrets/${enc(secretId)}`, p);
export const apiDeleteUserSecret = (secretId: string) =>
  del<{ deleted: boolean; id: string }>(`/fed/v1/me/secrets/${enc(secretId)}`);
export const fetchUserSecretAccesses = (secretId: string) =>
  get<SecretAccessDetail>(`/fed/v1/me/secrets/${enc(secretId)}/accesses`);
export const apiMintSecretLeases = async (input: MintSecretLeasesInput): Promise<MintedSecretLease[]> =>
  post<MintedSecretLease[]>('/fed/v1/me/secrets/leases', input);
export const apiRevokeSecretLease = (leaseId: string) =>
  post<SecretLease>(`/fed/v1/me/secret-leases/${enc(leaseId)}/revoke`);

export const apiUpdateGatePolicy = (p: { gateCrossHarness?: boolean; defaultUnmatchedAction?: 'allow' | 'hold' | 'deny' }) =>
  patch<ExecutionGatePolicy>('/fed/v1/gate/policy', p);

interface BlobUploadManifest {
  ref?: string;
  name: string;
  media_type: string;
  size_bytes: number;
  sha256: string;
  format?: string;
  file_count?: number;
  base_commit?: string | null;
}

function formatUploadedSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes))} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function classifyUploadedBlob(name: string, mediaType: string): { kind: Attachment['kind']; isText: boolean } {
  const lower = name.toLowerCase();
  const mt = mediaType.toLowerCase();
  if (mt.startsWith('image/') || /\.(png|jpe?g|gif|webp|svg|bmp|ico)$/.test(lower)) return { kind: 'image', isText: false };
  if (/\.(diff|patch)$/.test(lower)) return { kind: 'diff', isText: true };
  if (/\.(ts|tsx|js|jsx|mjs|cjs|rs|py|go|java|c|cc|cpp|h|hpp|sv|svh|v|sh|nix|sql|css|scss|html|json|toml|ya?ml|xml)$/.test(lower)) return { kind: 'code', isText: true };
  if (mt.startsWith('text/') || mt === 'application/json' || mt === 'application/xml' || /\.(txt|md|mdx|log|csv|ini|conf)$/.test(lower)) return { kind: 'text', isText: true };
  return { kind: 'binary', isText: false };
}

export async function apiUploadBlob(file: File, threadId?: string): Promise<Attachment> {
  const params = new URLSearchParams({ name: file.name || 'upload.bin' });
  if (threadId) params.set('thread_id', threadId);
  const url = `/fed/v1/blobs?${params.toString()}`;
  const res = await fetch(url, {
    method: 'POST',
    credentials: 'same-origin',
    headers: {
      'Content-Type': file.type || 'application/octet-stream',
      'Idempotency-Key': createIdempotencyKey(),
    },
    body: file,
  });
  const text = await res.text();
  if (!res.ok) {
    let message = `Upload failed (HTTP ${res.status})`;
    try {
      const parsed = text ? (JSON.parse(text) as { error?: string | { message?: string } }) : null;
      if (typeof parsed?.error === 'string') message = parsed.error;
      else if (typeof parsed?.error?.message === 'string') message = parsed.error.message;
    } catch { /* non-JSON */ }
    throw new ApiError(res.status, message);
  }
  const manifest = JSON.parse(text) as BlobUploadManifest;
  const { kind, isText } = classifyUploadedBlob(manifest.name, manifest.media_type);
  return {
    name: manifest.name,
    uri: manifest.ref ?? `chobits-blob://sha256/${manifest.sha256}/${manifest.name}`,
    path: manifest.name,
    size: formatUploadedSize(manifest.size_bytes),
    kind,
    isText,
    sha256: manifest.sha256,
    mediaType: manifest.media_type,
    sizeBytes: manifest.size_bytes,
    ...(manifest.format ? { format: manifest.format } : {}),
    ...(typeof manifest.file_count === 'number' ? { fileCount: manifest.file_count } : {}),
    ...(manifest.base_commit !== undefined ? { baseCommit: manifest.base_commit } : {}),
  };
}

/** Snapshot the persisted workspace file and stage its exact UTF-8 bytes for publication. */
export async function apiUploadWorkspaceFile(threadId: string, filePath: string): Promise<Attachment> {
  const file = await apiGetWorkspaceFile(threadId, filePath);
  const name = file.path.split('/').pop() || file.path;
  const uploaded = await apiUploadBlob(new File([file.content], name, { type: 'text/plain' }), threadId);
  return { ...uploaded, path: file.path };
}

export interface RepositoryConfig {
  repoUrl: string;
  baseRef: string;
  shallow: boolean;
  auth: 'none' | 'token' | 'password' | 'sshKey';
  username: string;
  secretId: string | null;
}

export interface RepositoryBranches { baseRef: string; branches: string[] }
const repositoryPath = (project: string) => `/fed/v1/projects/${enc(project)}/repository`;
export const fetchProjectRepository = (project: string, signal: AbortSignal) =>
  get<(RepositoryBranches & Partial<RepositoryConfig>) | null>(repositoryPath(project), { signal });
export const testProjectRepository = (project: string, input: RepositoryConfig) =>
  post<RepositoryBranches>(repositoryPath(project) + '/test', input);
export const saveProjectRepository = (project: string, input: RepositoryConfig) =>
  put<RepositoryBranches>(repositoryPath(project), input);
export const disconnectProjectRepository = (project: string) => del(repositoryPath(project));

export type PreviewInputs = Record<string, string | boolean | string[]>;
export interface PreviewPlugin {
  id: string; name: string; version: string; description: string; minimumWidth?: number;
  inputs: Array<{
    id: string; label: string; optional: boolean; extensions: string[];
    type: 'file' | 'files' | 'directory' | 'string' | 'boolean' | 'secret' | 'command';
    default: string | boolean | string[] | null;
  }>;
}
export interface PreviewCatalog {
  installed: boolean;
  plugins: Array<{ enabled: boolean; manifest: PreviewPlugin }>;
}
export interface PreviewWorkspace {
  site: string; user: string; workspace: string;
  active: Array<{ id: string; plugin: string; name: string }>;
}
const previewRoot = (thread: string) => `/fed/v1/threads/${enc(thread)}/previews`;
export const previewApi = {
  catalog: (signal?: AbortSignal) => get<PreviewCatalog>('/fed/v1/studio/previews', { signal }),
  enable: (id: string, enabled: boolean) => put(`/fed/v1/studio/previews/${enc(id)}`, { enabled }),
  list: (thread: string) => get<PreviewWorkspace>(previewRoot(thread)),
  files: (thread: string) => get<string[]>(`${previewRoot(thread)}/files`),
  launch: (thread: string, plugin: string, name: string, inputs: PreviewInputs) =>
    post<{ id: string }>(previewRoot(thread), { plugin, name, inputs }),
  stop: (thread: string, id: string) => del(`${previewRoot(thread)}/${enc(id)}`),
  ticket: (thread: string, id: string) =>
    post<{ origin: string; ticket: string }>(`${previewRoot(thread)}/${enc(id)}/ticket`, {}),
};
