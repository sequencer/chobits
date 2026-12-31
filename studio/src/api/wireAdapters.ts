import { appendRunActivity } from './runStream';
import { resolveSafeMediaInfo } from '../lib/mediaTypes';
import type {
  Attachment,
  ExecutionGateHold,
  Identity,
  ParticipantSubscription,
  PendingThreadSubmission,
  PostEdit,
  Project,
  ProjectWikiPage,
  SiteInfo,
  Thread,
  ThreadInvitation,
  ThreadPostItem,
  ThreadRunItem,
  ThreadSyncStatus,
  ThreadTimelineItem,
  WorkerResource,
  WorkspaceFile,
  WorkspaceGitRepo,
} from '../types/models';
import { isThreadPlan, normalizeTriggerPolicy } from '../types/models';
import type { SiteReadinessResponse, StudioBootstrapResponse } from './httpClient';

type UnknownRecord = Record<string, unknown>;

const isRecord = (v: unknown): v is UnknownRecord => Boolean(v && typeof v === 'object' && !Array.isArray(v));

function formatBytesHuman(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes))} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function classifyBlobKind(name: string, mediaType: string): { kind: Attachment['kind']; isText: boolean } {
  const media = resolveSafeMediaInfo(name, mediaType);
  if (media) return { kind: media.kind, isText: false };
  const lower = name.toLowerCase();
  const mt = mediaType.toLowerCase();
  if (/\.(diff|patch)$/.test(lower)) return { kind: 'diff', isText: true };
  if (/\.(ts|tsx|js|jsx|mjs|cjs|rs|py|go|java|c|cc|cpp|h|hpp|sv|svh|v|sh|nix|sql|css|scss|html|json|toml|ya?ml|xml)$/.test(lower)) return { kind: 'code', isText: true };
  if (mt.startsWith('text/') || mt === 'application/json' || mt === 'application/xml' || /\.(txt|md|mdx|log|csv|ini|conf)$/.test(lower)) return { kind: 'text', isText: true };
  return { kind: 'binary', isText: false };
}

export interface WireAttachmentManifest {
  name: string;
  media_type: string;
  size_bytes: number;
  sha256: string;
  format?: string;
  file_count?: number;
  base_commit?: string | null;
}

export function normalizeWorkspaceFileFromWire(
  raw: unknown,
  options?: { contentLoaded?: boolean; headerEtag?: string | null },
): WorkspaceFile {
  const obj = isRecord(raw) ? raw : {};
  const hasContent = typeof obj.content === 'string';
  const content = hasContent ? (obj.content as string) : '';
  const contentLoaded = options?.contentLoaded ?? hasContent;
  const sizeBytes =
    typeof obj.sizeBytes === 'number'
      ? obj.sizeBytes
      : typeof obj.size_bytes === 'number'
        ? obj.size_bytes
        : undefined;
  const isBinary = Boolean(obj.isBinary ?? obj.is_binary);
  const tooLarge = Boolean(obj.tooLarge ?? obj.too_large);
  const updatedAt =
    typeof obj.updatedAt === 'string'
      ? obj.updatedAt
      : typeof obj.updated_at === 'string'
        ? obj.updated_at
        : '';
  const etag = options?.headerEtag ?? (typeof obj.etag === 'string' ? obj.etag : undefined);
  return {
    path: typeof obj.path === 'string' ? obj.path : '',
    content,
    updatedAt,
    ...(etag ? { etag } : {}),
    ...(sizeBytes !== undefined ? { sizeBytes } : {}),
    isBinary,
    tooLarge,
    contentLoaded,
  };
}

export function normalizeAttachmentFromWire(raw: unknown): Attachment {
  const obj = isRecord(raw) ? raw : {};
  const name = typeof obj.name === 'string' && obj.name.trim() ? obj.name : 'attachment.bin';
  const mediaType =
    typeof obj.mediaType === 'string'
      ? obj.mediaType
      : typeof obj.media_type === 'string'
        ? obj.media_type
        : 'application/octet-stream';
  const sizeBytes =
    typeof obj.sizeBytes === 'number'
      ? obj.sizeBytes
      : typeof obj.size_bytes === 'number'
        ? obj.size_bytes
        : 0;
  const sha256 = typeof obj.sha256 === 'string' ? obj.sha256 : undefined;
  const uri =
    typeof obj.uri === 'string' && obj.uri.trim()
      ? obj.uri
      : sha256
        ? `/api/v1/blobs/${sha256.toLowerCase()}`
        : name;
  const classified = classifyBlobKind(name, mediaType);
  const rawKind =
    obj.kind === 'code' ||
    obj.kind === 'diff' ||
    obj.kind === 'text' ||
    obj.kind === 'image' ||
    obj.kind === 'audio' ||
    obj.kind === 'video' ||
    obj.kind === 'binary'
      ? obj.kind
      : classified.kind;
  const kind =
    rawKind === 'binary' && (classified.kind === 'image' || classified.kind === 'audio' || classified.kind === 'video')
      ? classified.kind
      : rawKind;
  const isText = typeof obj.isText === 'boolean' ? obj.isText : classified.isText;
  const size = typeof obj.size === 'string' && obj.size.trim() ? obj.size : formatBytesHuman(sizeBytes);
  const format = typeof obj.format === 'string' ? obj.format : undefined;
  const fileCount =
    typeof obj.fileCount === 'number'
      ? obj.fileCount
      : typeof obj.file_count === 'number'
        ? obj.file_count
        : undefined;
  const baseCommit =
    obj.baseCommit !== undefined
      ? (obj.baseCommit as string | null)
      : obj.base_commit !== undefined
        ? (obj.base_commit as string | null)
        : undefined;

  return {
    name,
    uri,
    path: typeof obj.path === 'string' && obj.path.trim() ? obj.path : name,
    size,
    kind,
    isText,
    ...(sha256 ? { sha256 } : {}),
    mediaType,
    sizeBytes,
    ...(format !== undefined ? { format } : {}),
    ...(fileCount !== undefined ? { fileCount } : {}),
    ...(baseCommit !== undefined ? { baseCommit } : {}),
  };
}

export function toWireAttachments(attachments: readonly Attachment[] | undefined): {
  attachments: WireAttachmentManifest[];
} {
  if (!attachments?.length) return { attachments: [] };
  const manifests: WireAttachmentManifest[] = [];
  for (const att of attachments) {
    if (att.sha256 && /^[0-9a-f]{64}$/i.test(att.sha256)) {
      manifests.push({
        name: att.name,
        media_type: att.mediaType ?? 'application/octet-stream',
        size_bytes: att.sizeBytes ?? 0,
        sha256: att.sha256.toLowerCase(),
        ...(att.format ? { format: att.format } : {}),
        ...(typeof att.fileCount === 'number' ? { file_count: att.fileCount } : {}),
        ...(att.baseCommit !== undefined ? { base_commit: att.baseCommit } : {}),
      });
    }
  }
  return { attachments: manifests };
}

export function normalizePostEditFromWire(raw: unknown): PostEdit {
  const obj = isRecord(raw) ? raw : {};
  const editSeq =
    typeof obj.editSeq === 'number'
      ? obj.editSeq
      : typeof obj.edit_seq === 'number'
        ? obj.edit_seq
        : 0;
  const revision = typeof obj.revision === 'number' ? obj.revision : 0;
  const createdAt =
    typeof obj.createdAt === 'string'
      ? obj.createdAt
      : typeof obj.created_at === 'string'
        ? obj.created_at
        : '';
  const skippedRaw = obj.skippedTargets !== undefined ? obj.skippedTargets : obj.skipped_targets;
  return {
    editSeq,
    revision,
    editor: typeof obj.editor === 'string' ? obj.editor : '',
    body: typeof obj.body === 'string' ? obj.body : '',
    mentions: Array.isArray(obj.mentions) ? obj.mentions.filter((x): x is string => typeof x === 'string') : [],
    attachments: Array.isArray(obj.attachments) ? obj.attachments.map(normalizeAttachmentFromWire) : [],
    ...(typeof obj.silent === 'boolean' ? { silent: obj.silent } : {}),
    ...(Array.isArray(skippedRaw) ? { skippedTargets: skippedRaw.filter((x): x is string => typeof x === 'string') } : {}),
    createdAt,
  };
}

export function normalizePostFromWire(raw: unknown): ThreadPostItem {
  const obj = isRecord(raw) ? raw : {};
  const seq = typeof obj.seq === 'number' ? obj.seq : 0;
  const inReplyRaw = obj.inReplyTo !== undefined ? obj.inReplyTo : obj.in_reply_to;
  const createdAt =
    typeof obj.createdAt === 'string'
      ? obj.createdAt
      : typeof obj.created_at === 'string'
        ? obj.created_at
        : '';
  const isAgreementRaw = obj.isAgreement !== undefined ? obj.isAgreement : obj.is_agreement;
  const fusedIntoRaw = obj.fusedIntoSeq !== undefined ? obj.fusedIntoSeq : obj.fused_into_seq;
  const fusedSourcesRaw = obj.fusedSourceSeqs !== undefined ? obj.fusedSourceSeqs : obj.fused_source_seqs;
  const editSeqRaw = obj.editSeq !== undefined ? obj.editSeq : obj.edit_seq;
  const editedAtRaw = obj.editedAt !== undefined ? obj.editedAt : obj.edited_at;
  const originalBodyRaw = obj.originalBody !== undefined ? obj.originalBody : obj.original_body;
  const originalAttachmentsRaw =
    obj.originalAttachments !== undefined ? obj.originalAttachments : obj.original_attachments;
  const attachments = Array.isArray(obj.attachments)
    ? obj.attachments.map(normalizeAttachmentFromWire)
    : [];

  return {
    type: 'post',
    id: typeof obj.id === 'string' && obj.id ? obj.id : `post-${seq}`,
    seq,
    author: typeof obj.author === 'string' ? obj.author : '',
    createdAt,
    inReplyTo: typeof inReplyRaw === 'number' ? inReplyRaw : null,
    body: typeof obj.body === 'string' ? obj.body : '',
    mentions: Array.isArray(obj.mentions) ? obj.mentions.filter((x): x is string => typeof x === 'string') : [],
    attachments,
    triggeredRuns: Array.isArray(obj.triggeredRuns)
      ? obj.triggeredRuns.filter((x): x is string => typeof x === 'string')
      : [],
    ...(typeof isAgreementRaw === 'boolean' ? { isAgreement: isAgreementRaw } : {}),
    ...(typeof fusedIntoRaw === 'number' ? { fusedIntoSeq: fusedIntoRaw } : {}),
    ...(Array.isArray(fusedSourcesRaw) ? { fusedSourceSeqs: fusedSourcesRaw.filter((x): x is number => typeof x === 'number') } : {}),
    ...(typeof editSeqRaw === 'number' && editSeqRaw > 0 ? { editSeq: editSeqRaw } : {}),
    ...(typeof editedAtRaw === 'string' && editedAtRaw ? { editedAt: editedAtRaw } : {}),
    ...(typeof originalBodyRaw === 'string' ? { originalBody: originalBodyRaw } : {}),
    ...(Array.isArray(originalAttachmentsRaw)
      ? { originalAttachments: originalAttachmentsRaw.map(normalizeAttachmentFromWire) }
      : {}),
    ...(Array.isArray(obj.edits) && obj.edits.length > 0
      ? { edits: obj.edits.map(normalizePostEditFromWire) }
      : {}),
    ...(Array.isArray(obj.unreadFor) ? { unreadFor: obj.unreadFor.filter((x): x is string => typeof x === 'string') } : {}),
    ...(Array.isArray(obj.unhandledMentionFor) ? { unhandledMentionFor: obj.unhandledMentionFor.filter((x): x is string => typeof x === 'string') } : {}),
  };
}

function normalizeRunStatus(raw: unknown): ThreadRunItem['status'] {
  switch (raw) {
    case 'running':
    case 'completed':
    case 'failed':
    case 'cancelled':
    case 'session_lost':
    case 'uncertain':
    case 'expired':
      return raw;
    case 'waiting':
    case 'queued':
    case 'claimed':
    case 'held':
    case 'reconciling':
      return 'running';
    default:
      return 'failed';
  }
}

export function normalizeUsage(raw: unknown): ThreadRunItem['usage'] {
  if (!isRecord(raw)) return undefined;
  const usage: NonNullable<ThreadRunItem['usage']> = {};
  for (const key of ['inputTokens', 'cachedInputTokens', 'outputTokens', 'reasoningTokens', 'contextUsedTokens', 'contextLimitTokens', 'costUsd'] as const) {
    if (typeof raw[key] === 'number') usage[key] = raw[key];
  }
  if (typeof raw.costMicrosUsd === 'number') usage.costUsd = raw.costMicrosUsd / 1_000_000;
  if (Array.isArray(raw.toolUsage)) {
    const tools: NonNullable<NonNullable<ThreadRunItem['usage']>['toolUsage']> = [];
    for (const entry of raw.toolUsage) {
      if (!isRecord(entry) || typeof entry.name !== 'string') continue;
      const name = entry.name.trim();
      const calls = typeof entry.calls === 'number' && Number.isFinite(entry.calls) && entry.calls > 0 ? Math.round(entry.calls) : 0;
      const callBytes = typeof entry.callBytes === 'number' && Number.isFinite(entry.callBytes) && entry.callBytes >= 0 ? entry.callBytes : 0;
      const resultBytes = typeof entry.resultBytes === 'number' && Number.isFinite(entry.resultBytes) && entry.resultBytes >= 0 ? entry.resultBytes : 0;
      if (name && calls > 0 && (callBytes + resultBytes) > 0) {
        tools.push({ name, calls, callBytes, resultBytes });
      }
    }
    if (tools.length > 0) usage.toolUsage = tools;
  }
  return usage;
}

export function normalizeRunState(obj: { status?: unknown; deliveryStage?: unknown }) {
  const rawStatus = obj.status;
  const deliveryStage: ThreadRunItem['deliveryStage'] =
    obj.deliveryStage === 'queued' || obj.deliveryStage === 'claimed' || obj.deliveryStage === 'running' || obj.deliveryStage === 'reconciling'
      ? obj.deliveryStage
      : rawStatus === 'waiting' || rawStatus === 'queued' || rawStatus === 'held'
        ? 'queued'
        : rawStatus === 'claimed'
          ? 'claimed'
          : rawStatus === 'reconciling'
            ? 'reconciling'
            : rawStatus === 'running'
              ? 'running'
              : undefined;
  return { status: normalizeRunStatus(rawStatus), deliveryStage };
}

export function normalizeRunFromWire(raw: unknown): ThreadRunItem {
  const obj = isRecord(raw) ? raw : {};
  const runId =
    typeof obj.runId === 'string' && obj.runId
      ? obj.runId
      : typeof obj.id === 'string' && obj.id
        ? obj.id
        : 'run-unknown';
  const { status, deliveryStage } = normalizeRunState(obj);
  return {
    type: 'run',
    id: typeof obj.id === 'string' && obj.id ? obj.id : runId,
    runId,
    ...(typeof obj.turnId === 'string' && obj.turnId ? { turnId: obj.turnId } : {}),
    ...(typeof obj.attemptId === 'string' && obj.attemptId ? { attemptId: obj.attemptId } : {}),
    ...(typeof obj.kind === 'string' ? { kind: obj.kind } : {}),
    ...(typeof obj.hopDepth === 'number' ? { hopDepth: obj.hopDepth } : {}),
    agent: typeof obj.agent === 'string' ? obj.agent : '',
    triggeredBySeq: typeof obj.triggeredBySeq === 'number' ? obj.triggeredBySeq : 0,
    status,
    ...(deliveryStage ? { deliveryStage } : {}),
    ...(typeof obj.turnStatus === 'string' ? { turnStatus: obj.turnStatus } : {}),
    ...(typeof obj.attemptStatus === 'string' ? { attemptStatus: obj.attemptStatus } : {}),
    ...(typeof obj.workerId === 'string' ? { workerId: obj.workerId } : {}),
    ...(typeof obj.harness === 'string' ? { harness: obj.harness } : {}),
    ...(typeof obj.sessionId === 'string' ? { sessionId: obj.sessionId } : {}),
    ...(typeof obj.lastCheckpointSeq === 'number' ? { lastCheckpointSeq: obj.lastCheckpointSeq } : {}),
    startedAt: typeof obj.startedAt === 'string' ? obj.startedAt : '',
    ...(typeof obj.claimedAt === 'string' ? { claimedAt: obj.claimedAt } : {}),
    ...(typeof obj.finishedAt === 'string' ? { finishedAt: obj.finishedAt } : {}),
    ...(typeof obj.leaseExpiresAt === 'string' ? { leaseExpiresAt: obj.leaseExpiresAt } : {}),
    ...(typeof obj.cancelRequestedAt === 'string' ? { cancelRequestedAt: obj.cancelRequestedAt } : {}),
    duration: typeof obj.duration === 'string' ? obj.duration : '',
    summary: typeof obj.summary === 'string' ? obj.summary : '',
    ...(typeof obj.streamPreview === 'string' ? { streamPreview: obj.streamPreview } : {}),
    ...(Array.isArray(obj.events) ? appendRunActivity({ events: [] }, 1, obj.events) ?? { events: [] } : { events: [] }),
    ...(typeof obj.lastActivitySeq === 'number' ? { lastActivitySeq: obj.lastActivitySeq } : {}),
    ...(typeof obj.producedPostSeq === 'number' ? { producedPostSeq: obj.producedPostSeq } : {}),
    ...(Array.isArray(obj.producedPostSeqs)
      ? { producedPostSeqs: obj.producedPostSeqs.filter((n): n is number => typeof n === 'number') }
      : {}),
    ...(Array.isArray(obj.coalescedPostSeqs)
      ? { coalescedPostSeqs: obj.coalescedPostSeqs.filter((n): n is number => typeof n === 'number') }
      : {}),
    ...(typeof obj.lastFrameSeq === 'number' ? { lastFrameSeq: obj.lastFrameSeq } : {}),
    ...(Array.isArray(obj.rawFrames) ? { rawFrames: obj.rawFrames as ThreadRunItem['rawFrames'] } : {}),
    ...(isRecord(obj.usage) ? { usage: normalizeUsage(obj.usage) } : {}),
    ...(isRecord(obj.failureInfo)
      ? {
          failureInfo: {
            ...(typeof obj.failureInfo.code === 'string' ? { code: obj.failureInfo.code } : {}),
            ...(typeof obj.failureInfo.willRetry === 'boolean' ? { willRetry: obj.failureInfo.willRetry } : {}),
            ...(typeof obj.failureInfo.providerTurnId === 'string' ? { providerTurnId: obj.failureInfo.providerTurnId } : {}),
          },
        }
      : {}),
  };
}

function normalizePendingSubmission(raw: unknown): PendingThreadSubmission {
  const obj = isRecord(raw) ? raw : {};
  const operationId =
    typeof obj.operationId === 'string' && obj.operationId
      ? obj.operationId
      : typeof obj.id === 'string' && obj.id
        ? obj.id
        : '';
  let body: string | undefined = typeof obj.body === 'string' ? obj.body : undefined;
  let inReplyTo: number | null | undefined =
    typeof obj.inReplyTo === 'number' ? obj.inReplyTo : obj.inReplyTo === null ? null : undefined;
  if (body && body.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(body) as UnknownRecord;
      if (typeof parsed.body === 'string') body = parsed.body;
      else if (typeof parsed.text === 'string') body = parsed.text;
      if (inReplyTo === undefined && typeof parsed.inReplyTo === 'number') inReplyTo = parsed.inReplyTo;
      if (inReplyTo === undefined && typeof parsed.in_reply_to === 'number') inReplyTo = parsed.in_reply_to;
    } catch { /* keep raw string */ }
  }
  const kindRaw = typeof obj.kind === 'string' ? obj.kind : 'post';
  const kind: PendingThreadSubmission['kind'] =
    kindRaw === 'post' || kindRaw === 'invitation' || kindRaw === 'membership' || kindRaw === 'lifecycle' ||
    kindRaw === 'fuse' || kindRaw === 'summary' || kindRaw === 'spawn' || kindRaw === 'control'
      ? kindRaw
      : 'post';
  const statusRaw = obj.status;
  const status: PendingThreadSubmission['status'] =
    statusRaw === 'retrying' || statusRaw === 'rejected' ? statusRaw : 'pending';
  return {
    id: typeof obj.id === 'string' && obj.id ? obj.id : operationId,
    operationId,
    kind,
    author: typeof obj.author === 'string' ? obj.author : '',
    ...(inReplyTo !== undefined ? { inReplyTo } : {}),
    ...(body !== undefined ? { body } : {}),
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    status,
    ...(typeof obj.error === 'string' && obj.error ? { error: obj.error } : {}),
  };
}

function normalizeSyncStatus(raw: unknown): ThreadSyncStatus | undefined {
  switch (raw) {
    case 'home':
    case 'synced':
    case 'stale':
    case 'syncing':
    case 'revoked':
      return raw;
    default:
      return undefined;
  }
}

export function normalizeThread(raw: unknown): Thread {
  const obj = isRecord(raw) ? raw : {};
  const hasItems = Array.isArray(obj.items);
  const hasPosts = Array.isArray(obj.posts);
  const hasRuns = Array.isArray(obj.runs);

  const items: ThreadTimelineItem[] = [];
  if (hasItems) {
    for (const entry of obj.items as unknown[]) {
      if (!isRecord(entry)) continue;
      if (entry.type === 'post') items.push(normalizePostFromWire(entry));
      else if (entry.type === 'run') items.push(normalizeRunFromWire(entry));
      else items.push(entry as unknown as ThreadTimelineItem);
    }
  } else {
    if (hasPosts) {
      for (const p of obj.posts as unknown[]) {
        items.push(normalizePostFromWire(p));
      }
    }
    if (hasRuns) {
      for (const r of obj.runs as unknown[]) {
        items.push(normalizeRunFromWire(r));
      }
    }
  }

  const participants: ParticipantSubscription[] = Array.isArray(obj.participants)
    ? (obj.participants as unknown[]).filter(isRecord).map((p) => ({
        address: typeof p.address === 'string' ? p.address : '',
        ...(p.kind === 'agent' || p.kind === 'human' ? { kind: p.kind } : {}),
        subscribed: Boolean(p.subscribed),
        ...(p.triggerPolicy !== undefined ? { triggerPolicy: normalizeTriggerPolicy(String(p.triggerPolicy)) } : {}),
        ...(typeof p.role === 'string' ? { role: p.role as ParticipantSubscription['role'] } : {}),
        ...(typeof p.membershipId === 'string' ? { membershipId: p.membershipId } : {}),
      }))
    : [];

  const syncStatus = normalizeSyncStatus(obj.syncStatus !== undefined ? obj.syncStatus : obj.syncState);
  const hostSite =
    typeof obj.hostSite === 'string'
      ? obj.hostSite
      : typeof obj.homeSite === 'string'
        ? obj.homeSite
        : '';
  const pendingSubmissions = Array.isArray(obj.pendingSubmissions)
    ? obj.pendingSubmissions.map(normalizePendingSubmission)
    : undefined;
  const detailLoaded =
    typeof obj.detailLoaded === 'boolean' ? obj.detailLoaded : hasItems || hasPosts;
  const localId = typeof obj.id === 'string' && obj.id.length > 0
    ? obj.id
    : typeof obj.threadId === 'string'
      ? obj.threadId
      : '';
  const canonicalThreadId = typeof obj.threadId === 'string' && obj.threadId.length > 0
    ? obj.threadId
    : localId;
  const viewerRole =
    obj.role === 'creator' || obj.role === 'admin' || obj.role === 'talk' || obj.role === 'read'
      ? obj.role
      : obj.viewerRole === 'creator' || obj.viewerRole === 'admin' || obj.viewerRole === 'talk' || obj.viewerRole === 'read'
        ? obj.viewerRole
        : undefined;
  const unhandledMentionSeqs = Array.isArray(obj.unhandledMentionSeqs)
    ? obj.unhandledMentionSeqs.filter((n): n is number => typeof n === 'number' && Number.isFinite(n))
    : undefined;

  return {
    id: localId,
    threadId: canonicalThreadId,
    iid: typeof obj.iid === 'number' ? obj.iid : 0,
    projectId: typeof obj.projectId === 'string' ? obj.projectId : null,
    ...(typeof obj.currentSeq === 'number' ? { currentSeq: obj.currentSeq } : {}),
    ...(isThreadPlan(obj.plan) ? { plan: obj.plan } : {}),
    hostSite,
    ...(typeof obj.localSiteId === 'string' ? { localSiteId: obj.localSiteId } : {}),
    title: typeof obj.title === 'string' ? obj.title : '',
    status: obj.status === 'closed' ? 'closed' : 'open',
    ...(typeof obj.revision === 'number' ? { revision: obj.revision } : {}),
    ...(syncStatus ? { syncStatus } : {}),
    ...(pendingSubmissions ? { pendingSubmissions } : {}),
    detailLoaded,
    ...(viewerRole ? { viewerRole } : {}),
    ...(typeof obj.viewerSubscribed === 'boolean' ? { viewerSubscribed: obj.viewerSubscribed } : {}),
    ...(typeof obj.unreadCount === 'number' ? { unreadCount: obj.unreadCount } : {}),
    ...(typeof obj.readUpToSeq === 'number' ? { readUpToSeq: obj.readUpToSeq } : {}),
    ...(typeof obj.firstUnreadSeq === 'number' || obj.firstUnreadSeq === null
      ? { firstUnreadSeq: obj.firstUnreadSeq }
      : {}),
    ...(unhandledMentionSeqs ? { unhandledMentionSeqs } : {}),
    ...(Array.isArray(obj.unhandledMentions) ? { unhandledMentions: obj.unhandledMentions.map(normalizePostFromWire) } : {}),
    ...(Array.isArray(obj.runningAgents) ? { runningAgents: obj.runningAgents.filter((a): a is string => typeof a === 'string') } : {}),
    ...(typeof obj.postCount === 'number' ? { postCount: obj.postCount } : {}),
    ...(typeof obj.pinned === 'boolean' ? { pinned: obj.pinned } : {}),
    ...(typeof obj.pinnedAt === 'string' ? { pinnedAt: obj.pinnedAt } : {}),
    ...(typeof obj.pinnedBy === 'string' ? { pinnedBy: obj.pinnedBy } : {}),
    starter:
      typeof obj.starter === 'string'
        ? obj.starter
        : typeof obj.creator === 'string'
          ? obj.creator
          : '',
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    updatedAt: typeof obj.updatedAt === 'string' ? obj.updatedAt : '',
    summaryAgent: typeof obj.summaryAgent === 'string' ? obj.summaryAgent : null,
    summaryAuthor: typeof obj.summaryAuthor === 'string' ? obj.summaryAuthor : null,
    summary: typeof obj.summary === 'string' ? obj.summary : '',
    summaryUpdatedAt: typeof obj.summaryUpdatedAt === 'string' ? obj.summaryUpdatedAt : null,
    ...(typeof obj.summaryPostSeq === 'number' ? { summaryPostSeq: obj.summaryPostSeq } : {}),
    ...(typeof obj.summaryRevision === 'number' ? { summaryRevision: obj.summaryRevision } : {}),
    participants,
    items,
    ...(Array.isArray(obj.fuseDrafts) ? { fuseDrafts: obj.fuseDrafts.map(normalizeFuseDraft) } : {}),
  };
}

export function normalizeExecutionHold(raw: unknown): ExecutionGateHold {
  const obj = isRecord(raw) ? raw : {};
  const nestedThread = isRecord(obj.thread) ? obj.thread : undefined;
  const homeSite =
    typeof obj.homeSite === 'string' && obj.homeSite.length > 0
      ? obj.homeSite
      : typeof nestedThread?.home_site === 'string'
        ? nestedThread.home_site
        : typeof nestedThread?.homeSite === 'string'
          ? nestedThread.homeSite
          : '';
  const threadId =
    typeof obj.threadId === 'string' && obj.threadId.length > 0
      ? obj.threadId
      : typeof nestedThread?.thread_id === 'string'
        ? nestedThread.thread_id
        : typeof nestedThread?.threadId === 'string'
          ? nestedThread.threadId
          : '';
  const attachmentsRaw = Array.isArray(obj.attachmentPaths)
    ? obj.attachmentPaths
    : Array.isArray(obj.attachments)
      ? obj.attachments
      : [];
  const attachmentPaths = attachmentsRaw
    .map((a) => (typeof a === 'string' ? a : isRecord(a) && typeof a.name === 'string' ? a.name : ''))
    .filter((s) => s.length > 0);
  return {
    id: typeof obj.id === 'string' ? obj.id : '',
    wakeId: typeof obj.wakeId === 'string' ? obj.wakeId : typeof obj.wake_id === 'string' ? obj.wake_id : '',
    homeSite,
    threadId,
    ...(threadId === '_slot_borrow' ? { accountBorrow: true } : {}),
    triggerPostSeq: typeof obj.triggerPostSeq === 'number' ? obj.triggerPostSeq : 0,
    ...(typeof obj.runId === 'string' ? { runId: obj.runId } : {}),
    targetMembershipId: typeof obj.targetMembershipId === 'string' ? obj.targetMembershipId : '',
    targetAddress: typeof obj.targetAddress === 'string' ? obj.targetAddress : '',
    ...(typeof obj.resourceAddress === 'string' && obj.resourceAddress ? { resourceAddress: obj.resourceAddress } : {}),
    ...(typeof obj.grantUnavailableReason === 'string' && obj.grantUnavailableReason ? { grantUnavailableReason: obj.grantUnavailableReason } : {}),
    ...(typeof obj.targetHarness === 'string' ? { targetHarness: obj.targetHarness } : {}),
    ...(typeof obj.targetSite === 'string' ? { targetSite: obj.targetSite } : {}),
    requesterAddress: typeof obj.requesterAddress === 'string' ? obj.requesterAddress : '',
    ...(typeof obj.requesterHarness === 'string' ? { requesterHarness: obj.requesterHarness } : {}),
    ...(typeof obj.requesterSite === 'string' ? { requesterSite: obj.requesterSite } : {}),
    authorizedInputHash: typeof obj.authorizedInputHash === 'string' ? obj.authorizedInputHash : '',
    permissionCeiling: typeof obj.permissionCeiling === 'string' ? obj.permissionCeiling : 'read-only',
    payloadPreview: typeof obj.payloadPreview === 'string' ? obj.payloadPreview : '',
    attachmentPaths,
    revision: typeof obj.revision === 'number' ? obj.revision : 0,
    reason: typeof obj.reason === 'string' ? obj.reason : '',
    status: (typeof obj.status === 'string' ? obj.status : 'pending') as ExecutionGateHold['status'],
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    ...(obj.expiresAt !== undefined ? { expiresAt: typeof obj.expiresAt === 'string' ? obj.expiresAt : null } : {}),
    ...(typeof obj.decidedBy === 'string' ? { decidedBy: obj.decidedBy } : {}),
    ...(typeof obj.decidedAt === 'string' ? { decidedAt: obj.decidedAt } : {}),
    ...(Array.isArray(obj.approvers) ? { approvers: obj.approvers.filter((x): x is string => typeof x === 'string') } : {}),
    ...(obj.resourceKind === 'agent' || obj.resourceKind === 'worker' || obj.resourceKind === 'spawn'
      ? { resourceKind: obj.resourceKind }
      : {}),
    ...(typeof obj.reservationId === 'string' ? { reservationId: obj.reservationId } : {}),
    ...(isRecord(obj.spawnConfig)
      ? {
          spawnConfig: {
            workerAddress: typeof obj.spawnConfig.workerAddress === 'string' ? obj.spawnConfig.workerAddress : '',
            harness: typeof obj.spawnConfig.harness === 'string' ? obj.spawnConfig.harness : '',
            targetSite: typeof obj.spawnConfig.targetSite === 'string' ? obj.spawnConfig.targetSite : '',
            model: typeof obj.spawnConfig.model === 'string' ? obj.spawnConfig.model : null,
            reasoningEffort: typeof obj.spawnConfig.reasoningEffort === 'string' ? obj.spawnConfig.reasoningEffort : null,
            sandboxMode: typeof obj.spawnConfig.sandboxMode === 'string' ? obj.spawnConfig.sandboxMode : null,
            requestedName: typeof obj.spawnConfig.requestedName === 'string' ? obj.spawnConfig.requestedName : null,
            reason: typeof obj.spawnConfig.reason === 'string' ? obj.spawnConfig.reason : null,
          },
        }
      : {}),
  };
}

export interface FuseDraftDto {
  id: string;
  threadId: string;
  sourceSeqs: number[];
  version: number;
  status: 'drafting' | 'reviewing' | 'committed' | 'discarded' | 'superseded';
  round: number;
  agentAddress: string | null;
  draftMarkdown: string;
  comments: unknown[];
  errorMessage: string | null;
  createdBy: string;
  createdAt: string;
  updatedAt: string;
}

export function normalizeFuseDraft(raw: unknown): NonNullable<Thread['fuseDrafts']>[number] {
  const obj = isRecord(raw) ? raw : {};
  const sourceSeqs = Array.isArray(obj.sourceSeqs)
    ? obj.sourceSeqs.filter((n): n is number => typeof n === 'number' && Number.isFinite(n))
    : [];
  const comments = Array.isArray(obj.comments) ? obj.comments : [];
  return {
    id: typeof obj.id === 'string' ? obj.id : '',
    threadId: typeof obj.threadId === 'string' ? obj.threadId : '',
    sourceSeqs,
    version: typeof obj.version === 'number' ? obj.version : 1,
    status: (typeof obj.status === 'string' ? obj.status : 'reviewing') as NonNullable<Thread['fuseDrafts']>[number]['status'],
    round: typeof obj.round === 'number' ? obj.round : 1,
    agentAddress: typeof obj.agentAddress === 'string' ? obj.agentAddress : null,
    draftMarkdown: typeof obj.draftMarkdown === 'string' ? obj.draftMarkdown : '',
    comments: comments as NonNullable<Thread['fuseDrafts']>[number]['comments'],
    ...(typeof obj.errorMessage === 'string' ? { errorMessage: obj.errorMessage } : {}),
    createdBy: typeof obj.createdBy === 'string' ? obj.createdBy : '',
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    updatedAt: typeof obj.updatedAt === 'string' ? obj.updatedAt : '',
  };
}

export interface FuseCommitResult {
  id: string;
  threadId: string;
  status: 'committed' | 'pending' | 'rejected';
  committedPostSeq?: number | null;
  revision?: number | null;
  error?: string;
}

export function normalizeFuseCommitResult(raw: unknown): FuseCommitResult {
  if (!isRecord(raw)) throw new Error('Invalid Fuse commit receipt: expected object');
  const id = typeof raw.id === 'string' ? raw.id : '';
  const threadId = typeof raw.threadId === 'string' ? raw.threadId : '';
  const status = raw.status === 'committed' || raw.status === 'pending' || raw.status === 'rejected'
    ? raw.status
    : 'pending';
  return {
    id,
    threadId,
    status,
    ...(typeof raw.committedPostSeq === 'number' ? { committedPostSeq: raw.committedPostSeq } : {}),
    ...(typeof raw.revision === 'number' ? { revision: raw.revision } : {}),
    ...(typeof raw.error === 'string' ? { error: raw.error } : {}),
  };
}

export interface SummaryMutationResult {
  threadId: string;
  summary?: string;
  summaryAgent?: string | null;
  updatedAt?: string;
  wakeId?: string;
  runId?: string;
  status?: string;
}

export function normalizeSummaryMutationResult(raw: unknown): SummaryMutationResult {
  if (!isRecord(raw)) throw new Error('Invalid summary mutation receipt: expected object');
  const threadId = typeof raw.threadId === 'string' ? raw.threadId : '';
  return {
    threadId,
    ...(typeof raw.summary === 'string' ? { summary: raw.summary } : {}),
    ...(raw.summaryAgent === null || typeof raw.summaryAgent === 'string' ? { summaryAgent: raw.summaryAgent } : {}),
    ...(typeof raw.updatedAt === 'string' ? { updatedAt: raw.updatedAt } : {}),
    ...(typeof raw.wakeId === 'string' ? { wakeId: raw.wakeId } : {}),
    ...(typeof raw.runId === 'string' ? { runId: raw.runId } : {}),
    ...(typeof raw.status === 'string' ? { status: raw.status } : {}),
  };
}

export function normalizeProject(raw: unknown): Project {
  const obj = isRecord(raw) ? raw : {};
  return {
    id: typeof obj.id === 'string' ? obj.id : '',
    name: typeof obj.name === 'string' ? obj.name : '',
    description: typeof obj.description === 'string' ? obj.description : '',
    ...(typeof obj.icon === 'string' ? { icon: obj.icon as Project['icon'] } : {}),
    ...(typeof obj.color === 'string' ? { color: obj.color as Project['color'] } : {}),
    status: obj.status === 'archived' ? 'archived' : 'active',
    creator: typeof obj.creator === 'string' ? obj.creator : '',
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    members: Array.isArray(obj.members) ? (obj.members as Project['members']) : [],
  };
}

export function normalizeInvitation(raw: unknown): ThreadInvitation {
  const obj = isRecord(raw) ? raw : {};
  return {
    id:
      typeof obj.id === 'string' && obj.id
        ? obj.id
        : typeof obj.invitationId === 'string'
          ? obj.invitationId
          : '',
    homeSite: typeof obj.homeSite === 'string' ? obj.homeSite : '',
    threadId: typeof obj.threadId === 'string' ? obj.threadId : '',
    threadTitle: typeof obj.threadTitle === 'string' ? obj.threadTitle : '',
    inviterAddress:
      typeof obj.inviterAddress === 'string' && obj.inviterAddress
        ? obj.inviterAddress
        : typeof obj.inviter === 'string'
          ? obj.inviter
          : '',
    inviteeAddress:
      typeof obj.inviteeAddress === 'string' && obj.inviteeAddress
        ? obj.inviteeAddress
        : typeof obj.invitee === 'string'
          ? obj.invitee
          : '',
    role: (typeof obj.role === 'string' ? obj.role : 'talk') as ThreadInvitation['role'],
    status: (typeof obj.status === 'string' ? obj.status : 'pending') as ThreadInvitation['status'],
    expiresAt: typeof obj.expiresAt === 'string' ? obj.expiresAt : obj.expiresAt === null ? null : undefined,
    createdAt: typeof obj.createdAt === 'string' ? obj.createdAt : '',
    ...(typeof obj.updatedAt === 'string' ? { updatedAt: obj.updatedAt } : {}),
  };
}

export function normalizeSiteReadiness(raw: unknown): SiteReadinessResponse | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.ready !== 'boolean') return null;
  const status = raw.status;
  if (status !== 'ready' && status !== 'degraded' && status !== 'shutting_down') return null;
  const database = raw.database;
  if (database !== 'ok' && database !== 'unavailable') return null;
  const babylon = raw.babylon;
  if (babylon !== 'ok' && babylon !== 'unavailable') return null;
  const aigis = raw.aigis;
  if (aigis !== 'ok' && aigis !== 'unavailable' && aigis !== 'disabled') return null;
  return {
    ready: raw.ready,
    status,
    database,
    babylon,
    aigis,
  };
}

export function normalizeStudioBootstrap(raw: unknown): StudioBootstrapResponse {
  const obj = isRecord(raw) ? raw : {};
  const me = isRecord(obj.me) ? obj.me : undefined;
  const viewer =
    typeof obj.viewer === 'string' && obj.viewer
      ? obj.viewer
      : typeof me?.address === 'string'
        ? me.address
        : '';
  const isSiteAdmin =
    typeof obj.isSiteAdmin === 'boolean' ? obj.isSiteAdmin : Boolean(me?.isAdmin);
  const currentSeq =
    typeof obj.currentSeq === 'number'
      ? obj.currentSeq
      : typeof obj.eventSeq === 'number'
        ? obj.eventSeq
        : 0;
  const workersRaw = Array.isArray(obj.workerResources)
    ? obj.workerResources
    : Array.isArray(obj.workers)
      ? obj.workers
      : [];
  const hasAigisOrigin = Object.prototype.hasOwnProperty.call(obj, 'aigisOrigin');
  const aigisOrigin = hasAigisOrigin
    ? obj.aigisOrigin === null
      ? null
      : typeof obj.aigisOrigin === 'string'
        ? obj.aigisOrigin.trim().replace(/\/+$/, '')
        : undefined
    : undefined;
  const hasBabylonOrigin = Object.prototype.hasOwnProperty.call(obj, 'babylonOrigin');
  const babylonOrigin = hasBabylonOrigin
    ? obj.babylonOrigin === null
      ? null
      : typeof obj.babylonOrigin === 'string'
        ? obj.babylonOrigin.trim().replace(/\/+$/, '')
        : undefined
    : undefined;
  const readiness = normalizeSiteReadiness(obj.readiness);

  return {
    ...(typeof obj.bootId === 'string' ? { bootId: obj.bootId } : {}),
    currentSeq,
    ...(typeof obj.studioBanner === 'string' ? { studioBanner: obj.studioBanner } : {}),
    ...(obj.previewsConfigured === true ? { previewsConfigured: true } : {}),
    ...(typeof obj.peeringEnabled === 'boolean' ? { peeringEnabled: obj.peeringEnabled } : {}),
    ...(hasAigisOrigin && (aigisOrigin === null || typeof aigisOrigin === 'string')
      ? { aigisOrigin }
      : {}),
    ...(hasBabylonOrigin && (babylonOrigin === null || typeof babylonOrigin === 'string')
      ? { babylonOrigin }
      : {}),
    ...(readiness ? { readiness } : {}),
    viewer,
    isSiteAdmin,
    ...(obj.completionModel === null || typeof obj.completionModel === 'string' ? { completionModel: obj.completionModel } : {}),
    sites: Array.isArray(obj.sites) ? (obj.sites as SiteInfo[]) : [],
    identities: Array.isArray(obj.identities) ? (obj.identities as Identity[]) : [],
    workerResources: workersRaw as WorkerResource[],
    ...(Array.isArray(obj.workerAccounts) ? { workerAccounts: obj.workerAccounts as StudioBootstrapResponse['workerAccounts'] } : {}),
    ...(Array.isArray(obj.teams) ? { teams: obj.teams as StudioBootstrapResponse['teams'] } : {}),
    projects: Array.isArray(obj.projects) ? obj.projects.map(normalizeProject) : [],
    threads: Array.isArray(obj.threads) ? obj.threads.map(normalizeThread) : [],
    ...(isRecord(obj.wikiByProject) ? { wikiByProject: obj.wikiByProject as Record<string, ProjectWikiPage[]> } : {}),
    ...(Array.isArray(obj.executionHolds) ? { executionHolds: obj.executionHolds.map(normalizeExecutionHold) } : {}),
    ...(isRecord(obj.executionGatePolicy) ? { executionGatePolicy: obj.executionGatePolicy as StudioBootstrapResponse['executionGatePolicy'] } : {}),
    invitations: Array.isArray(obj.invitations) ? obj.invitations.map(normalizeInvitation) : [],
    ...(Array.isArray(obj.userPinnedThreads) ? { userPinnedThreads: obj.userPinnedThreads as string[] } : {}),
    ...(isRecord(obj.userPinnedByViewer) ? { userPinnedByViewer: obj.userPinnedByViewer as Record<string, string[]> } : {}),
    ...(Array.isArray(obj.userThreadDrafts) ? { userThreadDrafts: obj.userThreadDrafts as StudioBootstrapResponse['userThreadDrafts'] } : {}),
    ...(isRecord(obj.userThreadDraftsByViewer) ? { userThreadDraftsByViewer: obj.userThreadDraftsByViewer as StudioBootstrapResponse['userThreadDraftsByViewer'] } : {}),
    ...(Array.isArray(obj.resourceShares) ? { resourceShares: obj.resourceShares as StudioBootstrapResponse['resourceShares'] } : {}),
    ...(Array.isArray(obj.approvalHistory) ? { approvalHistory: obj.approvalHistory as StudioBootstrapResponse['approvalHistory'] } : {}),
    ...(Array.isArray(obj.cronjobs) ? { cronjobs: obj.cronjobs as StudioBootstrapResponse['cronjobs'] } : {}),
    ...(Array.isArray(obj.secrets) ? { secrets: obj.secrets as StudioBootstrapResponse['secrets'] } : {}),
    ...(Array.isArray(obj.gitCloneHistory) ? { gitCloneHistory: obj.gitCloneHistory as StudioBootstrapResponse['gitCloneHistory'] } : {}),
    ...(isRecord(obj.threadRepositoriesByThread) ? { threadRepositoriesByThread: obj.threadRepositoriesByThread as StudioBootstrapResponse['threadRepositoriesByThread'] } : {}),
    ...(isRecord(obj.preferences) ? { preferences: obj.preferences as StudioBootstrapResponse['preferences'] } : {}),
    ...(isRecord(obj.filesByThread) ? { filesByThread: obj.filesByThread as Record<string, WorkspaceFile[]> } : {}),
    ...(isRecord(obj.foldersByThread) ? { foldersByThread: obj.foldersByThread as Record<string, string[]> } : {}),
    ...(isRecord(obj.gitByThread) ? { gitByThread: obj.gitByThread as Record<string, WorkspaceGitRepo> } : {}),
  };
}

export function normalizeCreateProjectResponse(raw: unknown): { project: Project; wiki?: ProjectWikiPage[] } {
  const obj = isRecord(raw) ? raw : {};
  if (isRecord(obj.project)) {
    return {
      project: normalizeProject(obj.project),
      ...(Array.isArray(obj.wiki) ? { wiki: obj.wiki as ProjectWikiPage[] } : {}),
    };
  }
  return { project: normalizeProject(obj) };
}

export function normalizeCreateThreadResponse(raw: unknown): {
  thread: Thread;
  files?: WorkspaceFile[];
  git?: WorkspaceGitRepo;
} {
  const obj = isRecord(raw) ? raw : {};
  if (isRecord(obj.thread)) {
    return {
      thread: normalizeThread(obj.thread),
      ...(Array.isArray(obj.files) ? { files: obj.files as WorkspaceFile[] } : {}),
      ...(isRecord(obj.git) ? { git: obj.git as unknown as WorkspaceGitRepo } : {}),
    };
  }
  return { thread: normalizeThread(obj) };
}

export function normalizeListPostsResponse(raw: unknown): { posts: ThreadPostItem[] } {
  if (Array.isArray(raw)) {
    return { posts: raw.map(normalizePostFromWire) };
  }
  const obj = isRecord(raw) ? raw : {};
  return {
    posts: Array.isArray(obj.posts) ? obj.posts.map(normalizePostFromWire) : [],
  };
}

export interface NormalizedCreatePostResponse {
  status?: 'committed' | 'pending' | 'rejected';
  operationId?: string;
  postSeq?: number;
  thread?: Thread;
  post?: ThreadPostItem;
  runs?: ThreadRunItem[];
  holds?: ExecutionGateHold[];
  pending?: boolean;
  error?: string;
}

export function normalizeCreatePostResponse(raw: unknown): NormalizedCreatePostResponse {
  const obj = isRecord(raw) ? raw : {};
  const status =
    obj.status === 'committed' || obj.status === 'pending' || obj.status === 'rejected'
      ? obj.status
      : obj.pending === true
        ? 'pending'
        : undefined;
  const operationId =
    typeof obj.operationId === 'string' && obj.operationId
      ? obj.operationId
      : typeof obj.operation_id === 'string' && obj.operation_id
        ? obj.operation_id
        : undefined;
  const postSeq =
    typeof obj.postSeq === 'number'
      ? obj.postSeq
      : typeof obj.seq === 'number'
        ? obj.seq
        : undefined;
  const error =
    typeof obj.error === 'string' && obj.error
      ? obj.error
      : typeof obj.message === 'string' && obj.message
        ? obj.message
        : undefined;
  return {
    ...(status ? { status } : {}),
    ...(operationId ? { operationId } : {}),
    ...(postSeq !== undefined ? { postSeq } : {}),
    ...(isRecord(obj.thread) ? { thread: normalizeThread(obj.thread) } : {}),
    ...(isRecord(obj.post) ? { post: normalizePostFromWire(obj.post) } : {}),
    ...(Array.isArray(obj.runs) ? { runs: obj.runs.map(normalizeRunFromWire) } : {}),
    ...(Array.isArray(obj.holds) ? { holds: obj.holds as ExecutionGateHold[] } : {}),
    pending: status === 'pending' || Boolean(obj.pending),
    ...(error ? { error } : {}),
  };
}

export interface NormalizedEditPostResponse {
  status?: 'committed' | 'pending' | 'rejected';
  operationId?: string;
  seq?: number;
  editSeq?: number;
  revision?: number;
  edit?: PostEdit;
  pending: boolean;
  error?: string;
}

export function normalizeEditPostResponse(raw: unknown): NormalizedEditPostResponse {
  const obj = isRecord(raw) ? raw : {};
  const status =
    obj.status === 'committed' || obj.status === 'pending' || obj.status === 'rejected'
      ? obj.status
      : undefined;
  const operationId =
    typeof obj.operationId === 'string' && obj.operationId
      ? obj.operationId
      : typeof obj.operation_id === 'string' && obj.operation_id
        ? obj.operation_id
        : undefined;
  const seq = typeof obj.seq === 'number' ? obj.seq : undefined;
  const editSeq =
    typeof obj.editSeq === 'number'
      ? obj.editSeq
      : typeof obj.edit_seq === 'number'
        ? obj.edit_seq
        : undefined;
  const revision = typeof obj.revision === 'number' ? obj.revision : undefined;
  const error =
    typeof obj.error === 'string' && obj.error
      ? obj.error
      : typeof obj.message === 'string' && obj.message
        ? obj.message
        : undefined;
  return {
    ...(status ? { status } : {}),
    ...(operationId ? { operationId } : {}),
    ...(seq !== undefined ? { seq } : {}),
    ...(editSeq !== undefined ? { editSeq } : {}),
    ...(revision !== undefined ? { revision } : {}),
    ...(isRecord(obj.edit) ? { edit: normalizePostEditFromWire(obj.edit) } : {}),
    pending: status === 'pending' || Boolean(obj.pending),
    ...(error ? { error } : {}),
  };
}

export function normalizeInvitationEnvelope(raw: unknown): { invitation: ThreadInvitation; thread?: Thread } {
  const obj = isRecord(raw) ? raw : {};
  const invRaw = isRecord(obj.invitation) ? obj.invitation : obj;
  return {
    invitation: normalizeInvitation(invRaw),
    ...(isRecord(obj.thread) ? { thread: normalizeThread(obj.thread) } : {}),
  };
}

export function normalizeListInvitationsResponse(raw: unknown): { invitations: ThreadInvitation[] } {
  if (Array.isArray(raw)) {
    return { invitations: raw.map(normalizeInvitation) };
  }
  const obj = isRecord(raw) ? raw : {};
  return {
    invitations: Array.isArray(obj.invitations) ? obj.invitations.map(normalizeInvitation) : [],
  };
}
