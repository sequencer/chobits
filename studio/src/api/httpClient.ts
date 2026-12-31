import type {
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  CreateUserSecretInput,
  Cronjob,
  CronjobInput,
  CronjobPatch,
  CronjobRun,
  ExecutionGateHold,
  ExecutionGatePolicy,
  FuseReviewComment,
  GitCloneHistoryEntry,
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
  ThreadSecretGrant,
  SiteInfo,
  SlotExternalPolicy,
  SlotLocalPolicy,
  SlotPeerDelegation,
  SpawnAgentInput,
  StudioTeam,
  Thread,
  ThreadManagedRepository,
  ThreadPlan,
  ThreadFuseDraft,
  ThreadInvitation,
  ThreadPostItem,
  ThreadRepositoryAuth,
  ThreadRepositoryInput,
  ThreadRepositoryPatch,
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
import { registerSessionCleanup } from './sessionCleanup';
import { rememberStagedMediaBlob } from '../lib/mediaPreview';
import { blobToBytes, sha256Hex } from './sha256';
import {
  normalizeAttachmentFromWire,
  normalizeThreadDraft,
  normalizeExecutionHold,
  normalizeCreatePostResponse,
  normalizeEditPostResponse,
  type NormalizedEditPostResponse,
  normalizeCreateProjectResponse,
  normalizeCreateThreadResponse,
  normalizeFuseCommitResult,
  normalizeFuseDraft,
  normalizeInvitationEnvelope,
  normalizeListInvitationsResponse,
  normalizeListPostsResponse,
  normalizePostFromWire,
  normalizeSiteReadiness,
  normalizeStudioBootstrap,
  normalizeSummaryMutationResult,
  normalizeThread,
  normalizeWorkspaceFileFromWire,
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

export type StudioGrantService = 'aigis' | 'babylon';

export interface StudioGrantRequest {
  service: StudioGrantService;
  method: string;
  path: string;
  query: Record<string, string>;
  threadId: string | null;
  intent?: Record<string, unknown>;
}

export interface StudioGrantResponse {
  grant: string;
  expiresAt: string;
  origin?: string | null;
}

export type ServiceDependencyState = 'ok' | 'unavailable';
export type AigisDependencyState = 'ok' | 'unavailable' | 'disabled';

export interface SiteReadinessResponse {
  ready: boolean;
  status: 'ready' | 'degraded' | 'shutting_down';
  database: ServiceDependencyState;
  babylon: ServiceDependencyState;
  aigis: AigisDependencyState;
}

export interface StudioServiceOrigins {
  aigisOrigin?: string | null;
  babylonOrigin?: string | null;
}

export function getApiErrorCode(err: unknown): string | null {
  if (!(err instanceof ApiError)) return null;
  if (err.details && typeof err.details === 'object' && 'code' in err.details) {
    const code = (err.details as { code?: unknown }).code;
    if (typeof code === 'string' && code) return code;
  }
  const msg = err.message.trim();
  if (msg === 'aigis_unavailable' || msg === 'babylon_unavailable' || msg === 'stage_expired') {
    return msg;
  }
  return null;
}

export function isAigisUnavailableError(err: unknown): boolean {
  return err instanceof ApiError && err.status === 503 && getApiErrorCode(err) === 'aigis_unavailable';
}

export function isBabylonUnavailableError(err: unknown): boolean {
  return err instanceof ApiError && err.status === 503 && getApiErrorCode(err) === 'babylon_unavailable';
}

export function isStageExpiredError(err: unknown): boolean {
  return err instanceof ApiError && err.status === 409 && getApiErrorCode(err) === 'stage_expired';
}

export interface StudioBootstrapResponse {
  bootId?: string;
  currentSeq?: number;
  peeringEnabled?: boolean;
  aigisOrigin?: string | null;
  babylonOrigin?: string | null;
  readiness?: SiteReadinessResponse;
  viewer: string;
  isSiteAdmin?: boolean;
  studioBanner?: string;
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
  cronjobs?: Cronjob[];
  secrets?: UserSecret[];
  gitCloneHistory?: GitCloneHistoryEntry[];
  threadRepositoriesByThread?: Record<string, ThreadManagedRepository[]>;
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

function extractApiErrorFromText(
  text: string,
  fallbackMessage: string,
): { message: string; details: unknown } {
  if (!text.trim()) {
    return { message: fallbackMessage, details: undefined };
  }
  try {
    const parsed = JSON.parse(text) as unknown;
    if (typeof parsed === 'string') {
      const trimmed = parsed.trim();
      return { message: trimmed || fallbackMessage, details: undefined };
    }
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      const obj = parsed as { error?: unknown; message?: unknown; details?: unknown };
      const details = obj.details;
      let message = fallbackMessage;
      if (typeof obj.error === 'string' && obj.error.trim()) {
        message = obj.error.trim();
      } else if (
        obj.error &&
        typeof obj.error === 'object' &&
        typeof (obj.error as { message?: unknown }).message === 'string' &&
        (obj.error as { message: string }).message.trim()
      ) {
        message = (obj.error as { message: string }).message.trim();
      } else if (typeof obj.message === 'string' && obj.message.trim()) {
        message = obj.message.trim();
      }
      return { message, details };
    }
  } catch {
    /* keep fallback status message */
  }
  return { message: fallbackMessage, details: undefined };
}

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
  // Launch inputs, single-use tickets, and service grants must stay out of Studio diagnostics.
  const captureId =
    path === '/api/v1/studio/grants' || path.startsWith('/api/v1/studio/predict/') || path.includes('/previews')
      ? -1
      : recordHttpStart({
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
      ({ message: msg, details } = extractApiErrorFromText(text, msg));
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
  'hello', 'resync_required', 'run_updated', 'run_frames', 'post_created', 'post_edited',
  'hold_created', 'hold_updated', 'hold_decided', 'gate_policy_updated', 'completion_provider_updated',
  'thread_created', 'thread_updated', 'thread_pinned', 'thread_summary_updated',
  'thread_fuse_updated', 'thread_sync_updated', 'thread_repositories_updated',
  'invitation_created', 'invitation_updated',
  'thread_read', 'participant_updated',
  'project_created', 'project_updated', 'project_deleted', 'project_member_updated',
  'wiki_updated', 'wiki_deleted',
  'agent_reserved', 'agent_spawned', 'agent_updated', 'agent_archived', 'agent_unarchived', 'agent_deleted',
  'account_archived', 'account_unarchived', 'account_deleted',
  'worker_resources_updated', 'presence_updated',
  'worker_accounts_updated', 'worker_login_updated', 'teams_updated',
  'cronjob_updated', 'cronjob_deleted', 'secret_updated', 'secret_deleted',
] as const;

// Bootstrap, Readiness, SSE & Preferences
export const fetchStudioBootstrap = async (): Promise<StudioBootstrapResponse> => {
  const bootstrap = normalizeStudioBootstrap(await get<unknown>('/api/v1/studio/bootstrap'));
  setStudioServiceOrigins({
    aigisOrigin: bootstrap.aigisOrigin,
    babylonOrigin: bootstrap.babylonOrigin,
  });
  return bootstrap;
};

export async function fetchSiteReadiness(signal?: AbortSignal): Promise<SiteReadinessResponse | null> {
  if (typeof fetch !== 'function') return null;
  try {
    const res = await fetch('/api/v1/ready', {
      method: 'GET',
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal,
    });
    const text = await res.text();
    if (!text) return null;
    return normalizeSiteReadiness(JSON.parse(text));
  } catch {
    return null;
  }
}

export async function apiGetProjectActivity(projectId: string | null, signal: AbortSignal) {
  const query = projectId === null ? '' : `?projectId=${enc(projectId)}`;
  const data = await get<Record<string, unknown[]>>(`/api/v1/studio/project-activity${query}`, { signal });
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
    const es = new EventSource('/api/v1/studio/events' + (cursor ? '?after=' + enc(cursor) : ''));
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
  patch<UserPreferences>('/api/v1/me/preferences', p);

// Projects & Members
export const apiCreateProject = async (input: {
  name: string;
  description: string;
  icon?: ProjectIconKey;
  color?: ProjectColorKey | null;
  initialMembers?: { address: string; permission: ProjectPermission }[];
}) => normalizeCreateProjectResponse(await post<unknown>('/api/v1/projects', input));

export const apiUpdateProject = (
  projectId: string,
  p: Partial<{
    name: string;
    description: string;
    status: Project['status'];
    icon: ProjectIconKey | null;
    color: ProjectColorKey | null;
  }>,
) => patch<Project>(`/api/v1/projects/${enc(projectId)}`, p);

export const apiDeleteProject = (projectId: string) =>
  del<void>(`/api/v1/projects/${enc(projectId)}`);

type ProjectMemberResult = { projectId: string; address: string; permission: ProjectPermission };

export const apiAddProjectMember = (
  projectId: string,
  input: { address: string; permission: ProjectPermission },
) => post<ProjectMemberResult>(`/api/v1/projects/${enc(projectId)}/members`, input);

export const apiUpdateProjectMember = (
  projectId: string,
  addr: string,
  input: { permission: ProjectPermission },
) => patch<ProjectMemberResult>(`/api/v1/projects/${enc(projectId)}/members/${enc(addr)}`, input);

export const apiRemoveProjectMember = (projectId: string, addr: string) =>
  del<void>(`/api/v1/projects/${enc(projectId)}/members/${enc(addr)}`);

export const apiUpdateThreadPlan = (projectId: string, threadId: string, plan: ThreadPlan) =>
  put<ThreadPlan>(`/api/v1/projects/${enc(projectId)}/threads/${enc(threadId)}/plan`, plan);

// Project Wiki
export const apiCreateWikiPage = (
  projectId: string,
  input: { slug?: string; group: string; title: string; body: string },
) => post<ProjectWikiPage>(`/api/v1/projects/${enc(projectId)}/wiki`, input);

export const apiUpsertWikiPage = (
  projectId: string,
  slug: string,
  input: { group: string; title: string; body: string },
) => put<ProjectWikiPage>(`/api/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`, input);

export const apiDeleteWikiPage = (projectId: string, slug: string) =>
  del<void>(`/api/v1/projects/${enc(projectId)}/wiki/${enc(slug)}`);

// Threads, Posts, Agents & Runs
export const apiCreateThread = async (input: {
  draftId?: string;
  draftVersion?: number;
  autoTitle?: boolean;
  repositories?: ThreadRepositoryInput[];
  title: string;
  prompt: string;
  projectId: string | null;
  summaryAgent: string | null;
  spawnAgent?: SpawnAgentInput;
  attachments?: Attachment[];
  secretLeaseIds?: string[];
  idempotencyKey?: string;
}) => {
  const { attachments } = toWireAttachments(input.attachments);
  const body = {
    title: input.title,
    ...(input.draftId ? { draftId: input.draftId, draftVersion: input.draftVersion } : {}),
    ...(input.autoTitle ? { autoTitle: true } : {}),
    prompt: input.prompt,
    ...(input.repositories?.length ? { repositories: input.repositories } : {}),
    projectId: input.projectId,
    summaryAgent: input.summaryAgent,
    ...(input.spawnAgent ? { spawnAgent: input.spawnAgent } : {}),
    ...(attachments.length > 0 ? { attachments } : {}),
    ...(input.secretLeaseIds?.length ? { secretLeaseIds: input.secretLeaseIds } : {}),
  };
  return normalizeCreateThreadResponse(
    await post<unknown>('/api/v1/threads', body, withIdempotencyKey(input.idempotencyKey)),
  );
};

export const apiGetThread = async (threadId: string, options?: { includeFolded?: boolean }): Promise<Thread> => {
  const qs = options?.includeFolded ? '?include_folded=true' : '';
  return normalizeThread(await get<unknown>(`/api/v1/threads/${enc(threadId)}${qs}`));
};

export const apiUpdateThread = async (
  threadId: string,
  p: Partial<Pick<Thread, 'status' | 'projectId' | 'title'>>,
): Promise<Thread> =>
  // The server treats null as an omitted field. An empty project ID clears the assignment.
  normalizeThread(await patch<unknown>(`/api/v1/threads/${enc(threadId)}`, p.projectId === null ? { ...p, projectId: '' } : p));

export const apiPinThread = (threadId: string): Promise<{ pinned: boolean }> =>
  put<{ pinned: boolean }>(`/api/v1/threads/${enc(threadId)}/pin`);
export const apiUnpinThread = (threadId: string): Promise<{ pinned: boolean }> =>
  del<{ pinned: boolean }>(`/api/v1/threads/${enc(threadId)}/pin`);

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
  return normalizeListPostsResponse(await get<unknown>(`/api/v1/threads/${enc(threadId)}/posts${qs ? `?${qs}` : ''}`));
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
    `/api/v1/threads/${enc(threadId)}/posts/${seq}${qs ? `?${qs}` : ''}`,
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
  const { attachments } = toWireAttachments(input.attachments);
  const payload = {
    body: input.body,
    inReplyTo: input.inReplyTo,
    ...(attachments.length > 0 ? { attachments } : {}),
    ...(input.skippedTargets?.length ? { skippedTargets: input.skippedTargets } : {}),
    ...(input.silent ? { silent: true } : {}),
    ...(input.secretLeaseIds?.length ? { secretLeaseIds: input.secretLeaseIds } : {}),
  };
  return normalizeCreatePostResponse(
    await post<unknown>(`/api/v1/threads/${enc(threadId)}/posts`, payload, withIdempotencyKey(input.idempotencyKey)),
  );
};

export const apiEditPost = async (
  threadId: string,
  seq: number,
  input: {
    body: string;
    attachments?: Attachment[];
    skippedTargets?: string[];
    silent?: boolean;
    expectedEditSeq?: number;
    idempotencyKey?: string;
  },
): Promise<NormalizedEditPostResponse> => {
  const hasAttachments = input.attachments !== undefined;
  const { attachments } = toWireAttachments(input.attachments);
  const payload = {
    body: input.body,
    ...(hasAttachments ? { attachments } : {}),
    ...(input.skippedTargets?.length ? { skippedTargets: input.skippedTargets } : {}),
    ...(input.silent ? { silent: true } : {}),
    ...(input.expectedEditSeq !== undefined ? { expectedEditSeq: input.expectedEditSeq } : {}),
  };
  return normalizeEditPostResponse(
    await patch<unknown>(
      `/api/v1/threads/${enc(threadId)}/posts/${seq}`,
      payload,
      withIdempotencyKey(input.idempotencyKey),
    ),
  );
};

export const apiSetThreadSummaryAgent = async (threadId: string, agentAddress: string | null): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await put<unknown>(`/api/v1/threads/${enc(threadId)}/summary-agent`, { summaryAgent: agentAddress }));

export const apiRefreshThreadSummary = async (threadId: string): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await post<unknown>(`/api/v1/threads/${enc(threadId)}/summary/refresh`));

export const apiUpdateThreadSummary = async (threadId: string, summary: string): Promise<SummaryMutationResult> =>
  normalizeSummaryMutationResult(await put<unknown>(`/api/v1/threads/${enc(threadId)}/summary`, { summary }));

export const apiListFuseDrafts = async (threadId: string): Promise<ThreadFuseDraft[]> => {
  const raw = await get<unknown[]>(`/api/v1/threads/${enc(threadId)}/fuse-drafts`);
  return Array.isArray(raw) ? raw.map(normalizeFuseDraft) : [];
};

export const apiCreateFuseDraft = async (
  threadId: string,
  input: { sourceSeqs: number[]; agentAddress?: string | null; draftMarkdown?: string; instruction?: string },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/api/v1/threads/${enc(threadId)}/fuse-drafts`, input));

export const apiUpdateFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; comments?: FuseReviewComment[]; expectedVersion: number },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await patch<unknown>(`/api/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}`, input));

export const apiReviseFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; comments: FuseReviewComment[]; instruction?: string; agentAddress?: string | null; expectedVersion: number },
): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/api/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/revise`, input));

export const apiCommitFuseDraft = async (
  threadId: string,
  draftId: string,
  input: { draftMarkdown?: string; expectedVersion: number; idempotencyKey?: string },
): Promise<FuseCommitResult> =>
  normalizeFuseCommitResult(
    await post<unknown>(
      `/api/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/commit`,
      {
        ...(input.draftMarkdown !== undefined ? { draftMarkdown: input.draftMarkdown } : {}),
        expectedVersion: input.expectedVersion,
      },
      withIdempotencyKey(input.idempotencyKey),
    ),
  );

export const apiDiscardFuseDraft = async (threadId: string, draftId: string): Promise<ThreadFuseDraft> =>
  normalizeFuseDraft(await post<unknown>(`/api/v1/threads/${enc(threadId)}/fuse-drafts/${enc(draftId)}/discard`));

export const apiUpsertThreadParticipant = async (
  threadId: string,
  addr: string,
  input: { subscribed: boolean } | { triggerPolicy: AgentTriggerPolicy } | { role: ThreadRole },
): Promise<void> => {
  await put(`/api/v1/threads/${enc(threadId)}/participants/${enc(addr)}`, input);
};

export const apiRemoveThreadParticipant = async (threadId: string, addr: string): Promise<void> => {
  await del(`/api/v1/threads/${enc(threadId)}/participants/${enc(addr)}`);
};

// Thread Invitations
export const apiListThreadInvitations = async (threadId: string): Promise<{ invitations: ThreadInvitation[] }> =>
  normalizeListInvitationsResponse(await get<unknown>(`/api/v1/threads/${enc(threadId)}/invitations`));

export const apiCreateThreadInvitation = async (
  threadId: string,
  input: { inviteeAddress: string; role: ThreadRole; confirmFullHistoryDisclosure: boolean },
): Promise<{ invitation: ThreadInvitation; thread?: Thread }> =>
  normalizeInvitationEnvelope(
    await post<unknown>(`/api/v1/threads/${enc(threadId)}/invitations`, {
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
    await post<unknown>(`/api/v1/threads/${enc(threadId)}/invitations/${enc(invitationId)}/decide`, { decision }),
  );

export const apiWithdrawThreadInvitation = (threadId: string, invitationId: string) =>
  del<void>(`/api/v1/threads/${enc(threadId)}/invitations/${enc(invitationId)}`);

export const apiListWorkerResources = (signal?: AbortSignal) => get<WorkerResource[]>('/api/v1/studio/workers', { signal });
export const apiThreadWorkers = (threadId: string, signal?: AbortSignal) =>
  get<Pick<WorkerResource, 'address' | 'resources'>[]>(`/api/v1/studio/threads/${enc(threadId)}/workers`, { signal });
export const apiSpawnStudioAgent = (input: SpawnAgentInput) => {
  const { originThreadId, ...settings } = input;
  return post<Identity>('/api/v1/studio/agents', { ...settings, threadId: originThreadId });
};
export const apiUpdateStudioAgent = (addr: string, input: UpdateAgentInput) => {
  const { workerAddress: _w, ...rest } = input as UpdateAgentInput & { workerAddress?: string };
  return patch<Identity>(`/api/v1/studio/agents/${enc(addr)}`, rest);
};
export const apiArchiveStudioAgent = (addr: string) =>
  post<Identity>(`/api/v1/studio/agents/${enc(addr)}/archive`);
export const apiUnarchiveStudioAgent = (addr: string) =>
  post<Identity>(`/api/v1/studio/agents/${enc(addr)}/unarchive`);
export const apiDeleteStudioAgent = (addr: string) =>
  del<{ deleted?: boolean; address?: string }>(`/api/v1/studio/agents/${enc(addr)}`);
export const apiListApprovalHistory = () => get<ApprovalHistoryItem[]>('/api/v1/me/approval-history');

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
  return get<TurnFramesResponse>(`/api/v1/turns/${enc(turnId)}/frames${qs ? `?${qs}` : ''}`, {
    signal: options?.signal,
  });
}

export const apiSteerStudioRun = (
  threadId: string,
  runId: string,
  reason: string,
  { postSeq }: { postSeq: number },
) =>
  post<unknown>(`/api/v1/threads/${enc(threadId)}/runs/${enc(runId)}/steer`, {
    postSeq,
    ...(reason ? { reason } : {}),
  });

export const apiCancelStudioRun = (threadId: string, runId: string, reason?: string) =>
  post<unknown>(
    `/api/v1/threads/${enc(threadId)}/runs/${enc(runId)}/cancel`,
    reason !== undefined ? { reason } : {},
  );

export const apiReconcileStudioRun = (
  threadId: string,
  runId: string,
  outcome: 'completed' | 'failed' | 'cancelled' | 'uncertain',
  summary?: string,
) =>
  post<unknown>(
    `/api/v1/threads/${enc(threadId)}/runs/${enc(runId)}/reconcile`,
    summary !== undefined ? { outcome, summary } : { outcome },
  );

// Inbox, Mentions & Personal Sidebar
export const apiMarkThreadRead = (threadId: string, upToSeq?: number) =>
  post<void>(`/api/v1/threads/${enc(threadId)}/read`, typeof upToSeq === 'number' ? { up_to_seq: upToSeq } : {});

export const apiMarkAllRead = (watermarks?: Record<string, number>) =>
  post<void>('/api/v1/inbox/read-all', watermarks ? { watermarks } : {});

export const apiMarkMentionHandled = (threadId: string, seq: number) =>
  post<void>(`/api/v1/threads/${enc(threadId)}/posts/${seq}/mention-handled`);

export const apiHandleAllMentions = (watermarks?: Record<string, number>) =>
  post<void>('/api/v1/inbox/mentions/handle-all', watermarks ? { watermarks } : {});

export const apiPinUserThread = (threadId: string) => put<void>(`/api/v1/me/pinned-threads/${enc(threadId)}`);
export const apiUnpinUserThread = (threadId: string) => del<void>(`/api/v1/me/pinned-threads/${enc(threadId)}`);

type ThreadDraftInput = Omit<NewThreadDraft, 'id' | 'updatedAt' | 'version'> & { version?: number };

export const apiCreateThreadDraft = (input: ThreadDraftInput) =>
  post<NewThreadDraft>('/api/v1/me/thread-drafts', { ...input, ...toWireAttachments(input.attachments) }).then(normalizeThreadDraft);

export const apiUpdateThreadDraft = (draftId: string, input: ThreadDraftInput) =>
  put<NewThreadDraft>(`/api/v1/me/thread-drafts/${enc(draftId)}`, { ...input, ...toWireAttachments(input.attachments) }).then(normalizeThreadDraft);

export const apiDeleteThreadDraft = (draftId: string, version: number) => del<void>(`/api/v1/me/thread-drafts/${enc(draftId)}?version=${version}`);

// Execution Gate Policy & Holds
export const apiListGateHolds = (status?: string) =>
  get<unknown[]>(status ? `/api/v1/gate/holds?status=${enc(status)}` : '/api/v1/gate/holds').then((holds) => holds.map(normalizeExecutionHold));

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
  model?: string | null;
  reasoning_effort?: string | null;
  name?: string | null;
  reason?: string | null;
  grant_policy?: ResourceSharePolicy | null;
  confirm_related_holds?: boolean;
  confirmed_related_holds?: HoldHashBinding[];
}

export const apiDecideExecutionHold = async (holdId: string, req: HoldDecisionRequest) => {
  const res = await post<{ hold?: unknown; thread?: Thread }>(`/api/v1/gate/holds/${enc(holdId)}/decision`, req);
  return { ...res, hold: res.hold ? normalizeExecutionHold(res.hold) : undefined };
};

// Resource Shares & Workspace Files
export const apiCreateResourceShare = (input: { resourceAddress: string; granteeAddress: string }) =>
  post<ResourceShare>('/api/v1/resources/shares', input);

export const apiDeleteResourceShare = (shareId: string) =>
  del<void>(`/api/v1/resources/shares/${enc(shareId)}`);

export const apiSetResourceSharePolicy = (input: {
  resourceAddress: string;
  granteeAddress: string;
  policy: ResourceSharePolicy;
}) => put<ResourceShare>('/api/v1/resources/shares/policy', input);

export interface WorkspaceUploadResult {
  path: string;
  sizeBytes: number;
  etag: string;
  updatedAt?: string;
  isBinary?: boolean;
  tooLarge?: boolean;
}

export interface CachedWorkspaceReadGrant {
  grant: string;
  expiresAtMs: number;
  origin: string;
}

const READ_GRANT_FALLBACK_TTL_MS = 55_000;
const READ_GRANT_EXPIRY_SKEW_MS = 2_000;

let studioServiceOrigins: StudioServiceOrigins = {
  aigisOrigin: undefined,
  babylonOrigin: undefined,
};
const workspaceReadGrantCache = new Map<string, CachedWorkspaceReadGrant>();
const inFlightWorkspaceReadGrants = new Map<string, Promise<CachedWorkspaceReadGrant>>();

function normalizeConfiguredOrigin(value: string | null | undefined): string | null | undefined {
  if (value === undefined || value === null) return value;
  return value.trim().replace(/\/+$/, '');
}

export function setStudioServiceOrigins(origins: StudioServiceOrigins): void {
  const nextAigis = 'aigisOrigin' in origins
    ? normalizeConfiguredOrigin(origins.aigisOrigin)
    : studioServiceOrigins.aigisOrigin;
  const nextBabylon = 'babylonOrigin' in origins
    ? normalizeConfiguredOrigin(origins.babylonOrigin)
    : studioServiceOrigins.babylonOrigin;
  if (nextAigis !== studioServiceOrigins.aigisOrigin) {
    workspaceReadGrantCache.clear();
    inFlightWorkspaceReadGrants.clear();
  }
  studioServiceOrigins = {
    aigisOrigin: nextAigis,
    babylonOrigin: nextBabylon,
  };
}

export function getStudioServiceOrigins(): Readonly<StudioServiceOrigins> {
  return studioServiceOrigins;
}

export function clearStudioGrantCache(threadId?: string): void {
  if (threadId !== undefined) {
    workspaceReadGrantCache.delete(threadId);
    inFlightWorkspaceReadGrants.delete(threadId);
    return;
  }
  workspaceReadGrantCache.clear();
  inFlightWorkspaceReadGrants.clear();
}

export function resetStudioServiceClient(): void {
  clearStudioGrantCache();
  studioServiceOrigins = {
    aigisOrigin: undefined,
    babylonOrigin: undefined,
  };
}

registerSessionCleanup(resetStudioServiceClient);

function encodePathSegments(relPath: string): string {
  return relPath
    .split('/')
    .map((segment) => enc(segment))
    .join('/');
}

function isCrossOriginUrl(origin: string): boolean {
  if (!origin) return false;
  try {
    const parsedOrigin = new URL(origin).origin;
    if (typeof window !== 'undefined' && window.location?.origin && window.location.origin !== 'null') {
      return parsedOrigin !== window.location.origin;
    }
    return true;
  } catch {
    return false;
  }
}

function resolveDirectOrigin(service: StudioGrantService, grantOrigin?: string | null): string {
  if (service === 'aigis') {
    if (studioServiceOrigins.aigisOrigin === null) {
      throw new ApiError(503, 'Aigis service is disabled on this site', {
        code: 'aigis_unavailable',
      });
    }
    const candidate =
      typeof grantOrigin === 'string' && grantOrigin.trim()
        ? grantOrigin
        : typeof studioServiceOrigins.aigisOrigin === 'string'
          ? studioServiceOrigins.aigisOrigin
          : '';
    return candidate.trim().replace(/\/+$/, '');
  }
  const candidate =
    typeof grantOrigin === 'string' && grantOrigin.trim()
      ? grantOrigin
      : typeof studioServiceOrigins.babylonOrigin === 'string'
        ? studioServiceOrigins.babylonOrigin
        : '';
  return candidate.trim().replace(/\/+$/, '');
}

function directCredentials(origin: string): RequestCredentials {
  return isCrossOriginUrl(origin) ? 'omit' : 'same-origin';
}

function notifyAuthErrorIf401(err: ApiError): void {
  if (err.status !== 401) return;
  const authErr = parseAuthErrorFromApiError(err);
  if (!authErr) return;
  for (const listener of authErrorListeners) {
    try { listener(authErr); } catch { /* ignore auth listener errors */ }
  }
}

async function parseApiErrorResponse(
  res: Response,
  fallbackMessage?: string,
  options?: { notifyAuthOn401?: boolean },
): Promise<ApiError> {
  let msg = fallbackMessage ?? `HTTP ${res.status}`;
  let details: unknown;
  try {
    const text = await res.text();
    ({ message: msg, details } = extractApiErrorFromText(text, msg));
  } catch { /* keep status message */ }
  const apiErr = new ApiError(res.status, msg, details);
  if (options?.notifyAuthOn401 !== false) {
    notifyAuthErrorIf401(apiErr);
  }
  return apiErr;
}

/**
 * Request a short-lived direct service grant from core (`POST /api/v1/studio/grants`).
 * Grant tokens are kept strictly in memory and excluded from URLs, storage, logs, and DevTools.
 */
export async function requestStudioGrant(req: StudioGrantRequest): Promise<StudioGrantResponse> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  if (req.service === 'aigis' && studioServiceOrigins.aigisOrigin === null) {
    throw new ApiError(503, 'Aigis service is disabled on this site', {
      code: 'aigis_unavailable',
    });
  }
  const payload = {
    service: req.service,
    method: req.method.toUpperCase(),
    path: req.path,
    query: req.query,
    threadId: req.threadId,
    ...(req.intent !== undefined ? { intent: req.intent } : {}),
  };
  const res = await fetch('/api/v1/studio/grants', {
    method: 'POST',
    credentials: 'same-origin',
    headers: {
      Accept: 'application/json',
      'Content-Type': 'application/json',
    },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    throw await parseApiErrorResponse(
      res,
      res.status === 401 ? undefined : `Grant request failed (HTTP ${res.status})`,
    );
  }
  const text = await res.text();
  const parsed = (text ? JSON.parse(text) : {}) as {
    grant?: unknown;
    expiresAt?: unknown;
    origin?: unknown;
  };
  if (typeof parsed.grant !== 'string' || !parsed.grant) {
    throw new Error('Invalid Studio grant response: missing grant token');
  }
  const expiresAt = typeof parsed.expiresAt === 'string' ? parsed.expiresAt : '';
  const origin =
    parsed.origin === null
      ? null
      : typeof parsed.origin === 'string'
        ? parsed.origin.trim().replace(/\/+$/, '')
        : undefined;
  return {
    grant: parsed.grant,
    expiresAt,
    ...(origin !== undefined ? { origin } : {}),
  };
}

function parseGrantExpiryMs(expiresAt: string): number {
  const parsed = Date.parse(expiresAt);
  if (Number.isFinite(parsed) && parsed > Date.now()) {
    return parsed;
  }
  return Date.now() + READ_GRANT_FALLBACK_TTL_MS;
}

export async function getWorkspaceReadGrant(threadId: string, forceRefresh = false): Promise<CachedWorkspaceReadGrant> {
  if (studioServiceOrigins.aigisOrigin === null) {
    throw new ApiError(503, 'Aigis service is disabled on this site', {
      code: 'aigis_unavailable',
    });
  }
  if (!forceRefresh) {
    const cached = workspaceReadGrantCache.get(threadId);
    if (cached && Date.now() + READ_GRANT_EXPIRY_SKEW_MS < cached.expiresAtMs) {
      return cached;
    }
    const inflight = inFlightWorkspaceReadGrants.get(threadId);
    if (inflight) return inflight;
  } else {
    workspaceReadGrantCache.delete(threadId);
  }

  const mintPromise = (async () => {
    const granted = await requestStudioGrant({
      service: 'aigis',
      method: 'GET',
      path: `/api/v1/threads/${enc(threadId)}/files*`,
      query: {},
      threadId,
    });
    const origin = resolveDirectOrigin('aigis', granted.origin);
    const entry: CachedWorkspaceReadGrant = {
      grant: granted.grant,
      expiresAtMs: parseGrantExpiryMs(granted.expiresAt),
      origin,
    };
    workspaceReadGrantCache.set(threadId, entry);
    return entry;
  })();

  inFlightWorkspaceReadGrants.set(threadId, mintPromise);
  try {
    return await mintPromise;
  } finally {
    if (inFlightWorkspaceReadGrants.get(threadId) === mintPromise) {
      inFlightWorkspaceReadGrants.delete(threadId);
    }
  }
}

async function fetchWorkspaceReadDirect(
  threadId: string,
  path: string,
  accept: string,
): Promise<{ res: Response; captureId: number }> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');

  const attempt = async (forceRefresh: boolean): Promise<{ res: Response; captureId: number }> => {
    const { grant, origin } = await getWorkspaceReadGrant(threadId, forceRefresh);
    const url = `${origin}${path}`;
    const headers: Record<string, string> = {
      Accept: accept,
      Authorization: `Bearer ${grant}`,
    };
    const captureId = recordHttpStart({ method: 'GET', url, requestHeaders: headers });
    let res: Response;
    try {
      res = await fetch(url, {
        method: 'GET',
        credentials: directCredentials(origin),
        headers,
      });
    } catch (err) {
      recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
      throw err;
    }
    return { res, captureId };
  };

  let result = await attempt(false);
  if (result.res.status === 401 || result.res.status === 403) {
    recordHttpFailure(result.captureId, result.res.status, `HTTP ${result.res.status}`);
    clearStudioGrantCache(threadId);
    result = await attempt(true);
  }
  return result;
}

async function requestWorkspaceWriteJson<T>(
  method: 'POST' | 'DELETE',
  threadId: string,
  path: string,
  intent?: Record<string, unknown>,
  body?: unknown,
): Promise<T> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  const granted = await requestStudioGrant({
    service: 'aigis',
    method,
    path,
    query: {},
    threadId,
    ...(intent !== undefined ? { intent } : {}),
  });
  const origin = resolveDirectOrigin('aigis', granted.origin);
  const url = `${origin}${path}`;
  const headers: Record<string, string> = {
    Accept: 'application/json',
    Authorization: `Bearer ${granted.grant}`,
  };
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  const captureId = recordHttpStart({
    method,
    url,
    requestHeaders: headers,
    requestBody: body,
  });
  let res: Response;
  try {
    res = await fetch(url, {
      method,
      credentials: directCredentials(origin),
      headers,
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
  } catch (err) {
    recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
    throw err;
  }
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, undefined, { notifyAuthOn401: false });
    recordHttpFailure(captureId, res.status, apiErr.message);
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
  const parsed = JSON.parse(text) as T;
  recordHttpSuccess(captureId, res.status, parsed);
  return parsed;
}

export const apiListWorkspaceFiles = async (
  threadId: string,
): Promise<{ files: WorkspaceFile[]; folders?: string[] }> => {
  const path = `/api/v1/threads/${enc(threadId)}/files`;
  const { res, captureId } = await fetchWorkspaceReadDirect(threadId, path, 'application/json');
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, undefined, { notifyAuthOn401: false });
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const text = await res.text();
  const parsed = (text ? JSON.parse(text) : {}) as { files?: unknown[]; folders?: string[] };
  recordHttpSuccess(captureId, res.status, parsed);
  return {
    files: Array.isArray(parsed?.files) ? parsed.files.map((f) => normalizeWorkspaceFileFromWire(f)) : [],
    ...(Array.isArray(parsed?.folders) ? { folders: parsed.folders } : {}),
  };
};

export const apiGetWorkspaceFile = async (threadId: string, filePath: string): Promise<WorkspaceFile> => {
  const path = `/api/v1/threads/${enc(threadId)}/files/${encodePathSegments(filePath)}`;
  const { res, captureId } = await fetchWorkspaceReadDirect(threadId, path, 'application/json');
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, undefined, { notifyAuthOn401: false });
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const text = await res.text();
  const parsed = text ? (JSON.parse(text) as unknown) : {};
  recordHttpSuccess(captureId, res.status, parsed);
  return normalizeWorkspaceFileFromWire(parsed, {
    contentLoaded: true,
    headerEtag: res.headers.get('ETag'),
  });
};

export interface UploadProgress {
  phase: 'hashing' | 'uploading';
  loaded: number;
  total: number;
  percent: number;
}

export interface UploadOptions {
  onProgress?: (progress: UploadProgress) => void;
  signal?: AbortSignal;
}

interface BinaryUploadResponse {
  status: number;
  ok: boolean;
  text: string;
  etag: string | null;
}

function isDemoPatchedFetch(): boolean {
  return Boolean((globalThis.fetch as ({ __chobitsDemoFetch?: boolean } | undefined))?.__chobitsDemoFetch);
}

async function sendBinaryUpload(params: {
  method: 'POST' | 'PUT';
  url: string;
  origin: string;
  headers: Record<string, string>;
  body: Uint8Array<ArrayBuffer>;
  options?: UploadOptions;
}): Promise<BinaryUploadResponse> {
  const { method, url, origin, headers, body, options } = params;
  const totalBytes = body.byteLength;
  const onProgress = options?.onProgress;
  const signal = options?.signal;

  if (onProgress && typeof XMLHttpRequest === 'function' && !isDemoPatchedFetch()) {
    onProgress({ phase: 'uploading', loaded: 0, total: totalBytes, percent: 0 });
    return new Promise<BinaryUploadResponse>((resolve, reject) => {
      if (signal?.aborted) {
        reject(new DOMException('The operation was aborted.', 'AbortError'));
        return;
      }
      const xhr = new XMLHttpRequest();
      xhr.open(method, url, true);
      // XHR always sends cookies for same-origin and omits them cross-origin when withCredentials is false,
      // matching `directCredentials(origin)` (`same-origin` vs `omit`).
      xhr.withCredentials = false;
      for (const [key, value] of Object.entries(headers)) {
        xhr.setRequestHeader(key, value);
      }
      const onAbortSignal = () => xhr.abort();
      if (signal) signal.addEventListener('abort', onAbortSignal, { once: true });
      const cleanup = () => {
        if (signal) signal.removeEventListener('abort', onAbortSignal);
      };
      if (xhr.upload) {
        xhr.upload.addEventListener('progress', (ev) => {
          const total = ev.lengthComputable && ev.total > 0 ? ev.total : totalBytes;
          const loaded = total > 0 ? Math.min(ev.loaded, total) : ev.loaded;
          const percent = total > 0 ? Math.min(100, Math.round((loaded / total) * 100)) : 100;
          onProgress({ phase: 'uploading', loaded, total, percent });
        });
      }
      xhr.addEventListener('load', () => {
        cleanup();
        const ok = xhr.status >= 200 && xhr.status < 300;
        if (ok) {
          onProgress({ phase: 'uploading', loaded: totalBytes, total: totalBytes, percent: 100 });
        }
        resolve({
          status: xhr.status,
          ok,
          text: xhr.responseText ?? '',
          etag: xhr.getResponseHeader('ETag'),
        });
      });
      xhr.addEventListener('error', () => {
        cleanup();
        reject(new TypeError('Failed to upload file'));
      });
      xhr.addEventListener('abort', () => {
        cleanup();
        reject(new DOMException('The operation was aborted.', 'AbortError'));
      });
      xhr.send(body);
    });
  }

  onProgress?.({ phase: 'uploading', loaded: 0, total: totalBytes, percent: 0 });
  const res = await fetch(url, {
    method,
    credentials: directCredentials(origin),
    headers,
    body,
    ...(signal ? { signal } : {}),
  });
  const text = await res.text();
  if (res.ok) {
    onProgress?.({ phase: 'uploading', loaded: totalBytes, total: totalBytes, percent: 100 });
  }
  return {
    status: res.status,
    ok: res.ok,
    text,
    etag: res.headers.get('ETag'),
  };
}

/**
 * Create-only raw workspace file upload (`PUT /api/v1/threads/{id}/files/{*path}` with
 * `application/octet-stream`, `If-None-Match: *`, and a single-use core grant).
 * Never sends `If-Match` or `Idempotency-Key`, and never caches or reuses write grants.
 */
export async function apiUploadWorkspaceFile(
  threadId: string,
  relPath: string,
  file: Blob | File,
  options?: UploadOptions,
): Promise<WorkspaceUploadResult> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  options?.onProgress?.({ phase: 'hashing', loaded: 0, total: file.size, percent: 0 });
  const bytes = await blobToBytes(file);
  const sha256 = await sha256Hex(bytes);
  const path = `/api/v1/threads/${enc(threadId)}/files/${encodePathSegments(relPath)}`;
  const granted = await requestStudioGrant({
    service: 'aigis',
    method: 'PUT',
    path,
    query: {},
    threadId,
    intent: {
      size_bytes: bytes.byteLength,
      sha256,
      ifNoneMatch: '*',
    },
  });
  const origin = resolveDirectOrigin('aigis', granted.origin);
  const url = `${origin}${path}`;
  const headers: Record<string, string> = {
    'Content-Type': 'application/octet-stream',
    'If-None-Match': '*',
    Authorization: `Bearer ${granted.grant}`,
  };
  const captureId = recordHttpStart({ method: 'PUT', url, requestHeaders: headers });
  let res: BinaryUploadResponse;
  try {
    res = await sendBinaryUpload({ method: 'PUT', url, origin, headers, body: bytes, options });
  } catch (err) {
    recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
    throw err;
  }
  if (!res.ok) {
    const { message, details } = extractApiErrorFromText(res.text, `Upload failed (HTTP ${res.status})`);
    const apiErr = new ApiError(res.status, message, details);
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const parsed = (res.text ? JSON.parse(res.text) : {}) as {
    path?: string;
    size_bytes?: number;
    sizeBytes?: number;
    etag?: string;
    updated_at?: string;
    updatedAt?: string;
    is_binary?: boolean;
    isBinary?: boolean;
    too_large?: boolean;
    tooLarge?: boolean;
  };
  const result: WorkspaceUploadResult = {
    path: parsed.path ?? relPath,
    sizeBytes: parsed.size_bytes ?? parsed.sizeBytes ?? bytes.byteLength,
    etag: res.etag ?? parsed.etag ?? '',
    ...(parsed.updatedAt ?? parsed.updated_at ? { updatedAt: parsed.updatedAt ?? parsed.updated_at } : {}),
    ...(parsed.isBinary !== undefined || parsed.is_binary !== undefined
      ? { isBinary: Boolean(parsed.isBinary ?? parsed.is_binary) }
      : {}),
    ...(parsed.tooLarge !== undefined || parsed.too_large !== undefined
      ? { tooLarge: Boolean(parsed.tooLarge ?? parsed.too_large) }
      : {}),
  };
  recordHttpSuccess(captureId, res.status, result);
  return result;
}

/**
 * Raw workspace file download (`GET /api/v1/threads/{id}/files/{*path}` with `Accept: application/octet-stream`).
 */
export async function apiDownloadWorkspaceFile(threadId: string, relPath: string): Promise<Blob> {
  const path = `/api/v1/threads/${enc(threadId)}/files/${encodePathSegments(relPath)}`;
  const { res, captureId } = await fetchWorkspaceReadDirect(threadId, path, 'application/octet-stream');
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, `Download failed (HTTP ${res.status})`, {
      notifyAuthOn401: false,
    });
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const blob = await res.blob();
  recordHttpSuccess(captureId, res.status, { size: blob.size, type: blob.type });
  return blob;
}

export const apiCreateWorkspaceFolder = (threadId: string, folderPath: string) =>
  requestWorkspaceWriteJson<{ path: string }>(
    'POST',
    threadId,
    `/api/v1/threads/${enc(threadId)}/folders`,
    { path: folderPath },
    { path: folderPath },
  );

export const apiRenameWorkspaceEntry = (threadId: string, fromPath: string, toPath: string) =>
  requestWorkspaceWriteJson<{ ok: boolean }>(
    'POST',
    threadId,
    `/api/v1/threads/${enc(threadId)}/files-rename`,
    { from: fromPath, to: toPath },
    { from: fromPath, to: toPath },
  );

export const apiDeleteWorkspaceFile = (threadId: string, relPath: string) =>
  requestWorkspaceWriteJson<void>(
    'DELETE',
    threadId,
    `/api/v1/threads/${enc(threadId)}/files/${encodePathSegments(relPath)}`,
  );

export const apiDeleteWorkspaceEntries = (threadId: string, paths: string[]) =>
  requestWorkspaceWriteJson<void>(
    'DELETE',
    threadId,
    `/api/v1/threads/${enc(threadId)}/files`,
    { paths },
    { paths },
  );

export const apiGetWorkspaceGitStatus = async (threadId: string): Promise<WorkspaceGitRepo> => {
  const path = `/api/v1/threads/${enc(threadId)}/git/status`;
  const { res, captureId } = await fetchWorkspaceReadDirect(threadId, path, 'application/json');
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, undefined, { notifyAuthOn401: false });
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const text = await res.text();
  const parsed = (text ? JSON.parse(text) : {}) as WorkspaceGitRepo;
  recordHttpSuccess(captureId, res.status, parsed);
  return parsed;
};

export const mapHumanUser = (req: { local_name: string; display_name: string }) =>
  post<{ user_id: string; address: string }>('/api/v1/users/map', {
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

export const fetchWorkerAccounts = () => get<WorkerAccountSlot[]>('/api/v1/studio/worker-accounts');
export const updateWorkerAccountSlot = (slotId: string, p: UpdateWorkerAccountSlotPatch) =>
  patch<WorkerAccountSlot>(`/api/v1/studio/worker-accounts/${enc(slotId)}`, p);
export const logoutWorkerAccountSlot = (slotId: string) =>
  post<WorkerAccountSlot>(`/api/v1/studio/worker-accounts/${enc(slotId)}/logout`);
export const probeWorkerAccountSlot = (slotId: string) =>
  post<{ ok: boolean; slotId: string }>(`/api/v1/studio/worker-accounts/${enc(slotId)}/probe`);
export const requestBorrowWorkerAccountSlot = (slotId: string, reason?: string) =>
  post<BorrowWorkerAccountResponse>(
    `/api/v1/studio/worker-accounts/${enc(slotId)}/borrow`,
    reason !== undefined ? { reason } : {},
  );
export const startWorkerLoginSession = (input: StartWorkerLoginSessionInput) =>
  post<WorkerLoginSession>('/api/v1/studio/worker-accounts/login-sessions', input);
export const getWorkerLoginSession = (loginId: string) =>
  get<WorkerLoginSession>(`/api/v1/studio/worker-accounts/login-sessions/${enc(loginId)}`);
export const submitWorkerLoginSession = (loginId: string, input: SubmitWorkerLoginInput) =>
  post<WorkerLoginSession>(`/api/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/submit`, input);
export const cancelWorkerLoginSession = (loginId: string) =>
  post<WorkerLoginSession>(`/api/v1/studio/worker-accounts/login-sessions/${enc(loginId)}/cancel`);

export const fetchStudioTeams = () => get<StudioTeam[]>('/api/v1/studio/teams');
export const createStudioTeam = (input: { name: string; description?: string; memberAddresses?: string[] }) =>
  post<StudioTeam>('/api/v1/studio/teams', input);
export const updateStudioTeam = (teamId: string, p: { name?: string; description?: string }) =>
  patch<StudioTeam>(`/api/v1/studio/teams/${enc(teamId)}`, p);
export const deleteStudioTeam = (teamId: string) =>
  del<{ deleted: true }>(`/api/v1/studio/teams/${enc(teamId)}`);
export const addStudioTeamMember = (teamId: string, address: string, role?: 'member' | 'admin') =>
  post<StudioTeam>(
    `/api/v1/studio/teams/${enc(teamId)}/members`,
    role !== undefined ? { address, role } : { address },
  );
export const removeStudioTeamMember = (teamId: string, address: string) =>
  del<StudioTeam>(`/api/v1/studio/teams/${enc(teamId)}/members/${enc(address)}`);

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
  post<PredictWordCompleteResponse>('/api/v1/studio/predict/complete', {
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
  get<CompletionProvider | null>('/api/v1/studio/predict/provider', { signal });

export const configureCompletion = (change: ProviderChange) =>
  patch<{ completionModel: string | null }>('/api/v1/studio/predict/provider', change);

export const completePhrase = (prompt: string, signal: AbortSignal) =>
  post<{ suffix: string | null }>('/api/v1/studio/predict/continue', { prompt }, { signal });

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
  get<Cronjob[]>('/api/v1/cronjobs');
export const fetchCronjobDetail = (jobId: string) =>
  get<CronjobDetailResponse>(`/api/v1/cronjobs/${enc(jobId)}`);
export const apiCreateCronjob = (input: CronjobInput) => post<Cronjob>('/api/v1/cronjobs', input);
export const apiUpdateCronjob = (jobId: string, p: CronjobPatch) =>
  patch<Cronjob>(`/api/v1/cronjobs/${enc(jobId)}`, p);
export const apiDeleteCronjob = (jobId: string) =>
  del<{ deleted: boolean; id: string }>(`/api/v1/cronjobs/${enc(jobId)}`);
export const apiRunCronjobNow = (jobId: string, forcePrompt = false) =>
  post<CronjobRunNowApiResponse>(`/api/v1/cronjobs/${enc(jobId)}/run`, { forcePrompt });

// Encrypted user secrets and thread grants
export const fetchThreadSecretGrants = (threadId: string) =>
  get<ThreadSecretGrant[]>(`/api/v1/threads/${enc(threadId)}/secret-grants`);
export const apiSetSecretGrantSites = (leaseId: string, allowedSites: string[], expectedAllowedSites: string[], expectedSecretVersion: number) =>
  put<void>(`/api/v1/me/secret-leases/${enc(leaseId)}/sites`, { allowedSites, expectedAllowedSites, expectedSecretVersion });
export const fetchUserSecrets = async (): Promise<UserSecret[]> =>
  get<UserSecret[]>('/api/v1/me/secrets');
export const apiCreateUserSecret = (input: CreateUserSecretInput) =>
  post<UserSecret>('/api/v1/me/secrets', input);
export const apiUpdateUserSecret = (secretId: string, p: UpdateUserSecretInput) =>
  patch<UserSecret>(`/api/v1/me/secrets/${enc(secretId)}`, p);
export const apiDeleteUserSecret = (secretId: string) =>
  del<{ deleted: boolean; id: string }>(`/api/v1/me/secrets/${enc(secretId)}`);
export const fetchUserSecretAccesses = (secretId: string) =>
  get<SecretAccessDetail>(`/api/v1/me/secrets/${enc(secretId)}/accesses`);
export const apiMintSecretLeases = async (input: MintSecretLeasesInput): Promise<MintedSecretLease[]> =>
  post<MintedSecretLease[]>('/api/v1/me/secrets/leases', input);
export const apiRevokeSecretLease = (leaseId: string) =>
  post<SecretLease>(`/api/v1/me/secret-leases/${enc(leaseId)}/revoke`);

export const apiUpdateGatePolicy = (p: { gateCrossHarness?: boolean; defaultUnmatchedAction?: 'allow' | 'hold' | 'deny' }) =>
  patch<ExecutionGatePolicy>('/api/v1/gate/policy', p);

export async function apiUploadBlob(
  file: File,
  threadId?: string,
  options?: UploadOptions,
): Promise<Attachment> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  options?.onProgress?.({ phase: 'hashing', loaded: 0, total: file.size, percent: 0 });
  const bytes = await blobToBytes(file);
  const sha256 = await sha256Hex(bytes);
  const name = file.name || 'upload.bin';
  const mediaType = file.type || 'application/octet-stream';
  const query: Record<string, string> = threadId ? { name, thread_id: threadId } : { name };
  const granted = await requestStudioGrant({
    service: 'babylon',
    method: 'POST',
    path: '/api/v1/blobs',
    query,
    threadId: threadId ?? null,
    intent: {
      media_type: mediaType,
      size_bytes: bytes.byteLength,
      sha256,
    },
  });
  const origin = resolveDirectOrigin('babylon', granted.origin);
  const params = new URLSearchParams(query);
  const url = `${origin}/api/v1/blobs?${params.toString()}`;
  const headers: Record<string, string> = {
    'Content-Type': mediaType,
    Authorization: `Bearer ${granted.grant}`,
  };
  const captureId = recordHttpStart({ method: 'POST', url, requestHeaders: headers });
  let res: BinaryUploadResponse;
  try {
    res = await sendBinaryUpload({ method: 'POST', url, origin, headers, body: bytes, options });
  } catch (err) {
    recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
    throw err;
  }
  if (!res.ok) {
    const { message, details } = extractApiErrorFromText(res.text, `Upload failed (HTTP ${res.status})`);
    const apiErr = new ApiError(res.status, message, details);
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const manifest = JSON.parse(res.text) as Record<string, unknown>;
  recordHttpSuccess(captureId, res.status, manifest);
  const normalized = normalizeAttachmentFromWire({ ...manifest, uri: undefined });
  rememberStagedMediaBlob(normalized.sha256 ?? sha256, file);
  return normalized;
}

export async function requestBlobReadGrant(
  sha256: string,
  threadId?: string | null,
): Promise<CachedWorkspaceReadGrant> {
  const sha = sha256.trim().toLowerCase();
  const path = `/api/v1/blobs/${enc(sha)}`;
  const granted = await requestStudioGrant({
    service: 'babylon',
    method: 'GET',
    path,
    query: {},
    threadId: threadId ?? null,
  });
  return {
    grant: granted.grant,
    expiresAtMs: parseGrantExpiryMs(granted.expiresAt),
    origin: resolveDirectOrigin('babylon', granted.origin),
  };
}

export async function apiDownloadBlob(sha256: string, threadId?: string | null): Promise<Blob> {
  if (typeof fetch !== 'function') throw new Error('fetch is unavailable in this environment');
  const sha = sha256.trim().toLowerCase();
  const path = `/api/v1/blobs/${enc(sha)}`;
  const { grant, origin } = await requestBlobReadGrant(sha, threadId ?? null);
  const url = `${origin}${path}`;
  const headers: Record<string, string> = {
    Authorization: `Bearer ${grant}`,
  };
  const captureId = recordHttpStart({ method: 'GET', url, requestHeaders: headers });
  let res: Response;
  try {
    res = await fetch(url, {
      method: 'GET',
      credentials: directCredentials(origin),
      headers,
    });
  } catch (err) {
    recordHttpFailure(captureId, null, err instanceof Error ? err.message : String(err));
    throw err;
  }
  if (!res.ok) {
    const apiErr = await parseApiErrorResponse(res, `Download failed (HTTP ${res.status})`, {
      notifyAuthOn401: false,
    });
    recordHttpFailure(captureId, res.status, apiErr.message);
    throw apiErr;
  }
  const blob = await res.blob();
  recordHttpSuccess(captureId, res.status, { size: blob.size, type: blob.type });
  return blob;
}

export interface RepositoryProbeResult {
  branches: string[];
  baseRef: string;
  dir: string;
}

export interface TestGitRepoInput {
  repoUrl: string;
  baseRef?: string;
  auth?: ThreadRepositoryAuth;
  username?: string;
  secretId?: string | null;
}

export const testGitRepository = (input: TestGitRepoInput) =>
  post<RepositoryProbeResult>('/api/v1/me/git/test', input);

export const fetchGitCloneHistory = (signal?: AbortSignal) =>
  get<GitCloneHistoryEntry[]>('/api/v1/me/git-history', { signal });

export const deleteGitCloneHistory = (repoUrl: string) =>
  del<{ deleted?: boolean }>(`/api/v1/me/git-history?repoUrl=${enc(repoUrl)}`);

export const fetchThreadRepositories = (threadId: string, signal?: AbortSignal) =>
  get<ThreadManagedRepository[]>(`/api/v1/threads/${enc(threadId)}/repositories`, { signal });

export const addThreadRepository = (threadId: string, input: ThreadRepositoryInput) =>
  post<ThreadManagedRepository>(`/api/v1/threads/${enc(threadId)}/repositories`, input);

export const updateThreadRepository = (threadId: string, dir: string, patchInput: ThreadRepositoryPatch) =>
  patch<ThreadManagedRepository>(`/api/v1/threads/${enc(threadId)}/repositories/${enc(dir)}`, patchInput);

export const removeThreadRepository = (threadId: string, dir: string) =>
  del<{ deleted?: boolean }>(`/api/v1/threads/${enc(threadId)}/repositories/${enc(dir)}`);

export const cloneThreadRepository = (threadId: string, dir: string) =>
  post<ThreadManagedRepository>(`/api/v1/threads/${enc(threadId)}/repositories/${enc(dir)}/clone`);

export const fetchThreadRepositoryRemote = (threadId: string, dir: string, unshallow = false) =>
  post<{ dir: string; head_commit?: string | null; headCommit?: string | null; shallow: boolean }>(
    `/api/v1/threads/${enc(threadId)}/repositories/${enc(dir)}/fetch`,
    { unshallow },
  );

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
const previewRoot = (thread: string) => `/api/v1/threads/${enc(thread)}/previews`;
export const previewApi = {
  catalog: (signal?: AbortSignal) => get<PreviewCatalog>('/api/v1/studio/previews', { signal }),
  enable: (id: string, enabled: boolean) => put(`/api/v1/studio/previews/${enc(id)}`, { enabled }),
  list: (thread: string) => get<PreviewWorkspace>(previewRoot(thread)),
  files: (thread: string) => get<string[]>(`${previewRoot(thread)}/files`),
  launch: (thread: string, plugin: string, name: string, inputs: PreviewInputs) =>
    post<{ id: string }>(previewRoot(thread), { plugin, name, inputs }),
  stop: (thread: string, id: string) => del(`${previewRoot(thread)}/${enc(id)}`),
  ticket: (thread: string, id: string) =>
    post<{ origin: string; ticket: string }>(`${previewRoot(thread)}/${enc(id)}/ticket`, {}),
};
