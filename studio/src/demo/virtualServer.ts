import { parseIdentityAddress } from '../lib/identity';
import type {
  PreviewInputs, PreviewPlugin, BorrowWorkerAccountResponse, HoldDecisionRequest, SiteReadinessResponse,
  StartWorkerLoginSessionInput, StudioGrantService,
  SubmitWorkerLoginInput, TurnFramesResponse, UpdateWorkerAccountSlotPatch,
} from '../api/httpClient';
import { sha256Hex } from '../api/sha256';
import { computeWakePlan, extractMentions, parentAuthor } from '../api/wakePlan';
import { normalizeAttachmentFromWire } from '../api/wireAdapters';
import { canManageProjectHelper, getThreadAccessHelper, projectPlanOwners } from '../api/studioPermissions';
import { browserLocale } from '../lib/browserPreferences';
import { COMMON_MESSAGES } from '../i18n/common';
import { tStore } from '../i18n/storeMessages';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { resolveSafeMediaInfo } from '../lib/mediaTypes';
import { validateWorkspaceUploadPath } from '../lib/workspaceLink';
import {
  isThreadPlan, normalizeTriggerPolicy, type AgentTriggerPolicy, type ApprovalHistoryItem, type Cronjob,
  type CronjobPollCondition, type CronjobRun, type ExecutionGateHold, type FuseReviewComment, type Identity, type NewThreadDraft,
  type ThreadInvitation, type ThreadRole,
  type Project, type ProjectColorKey, type ProjectIconKey, type ProjectPermission, type ProjectWikiPage,
  type ResourceShare, type ResourceSharePolicy, type SecretAuditEvent, type SecretLease, type SlotLocalPolicy, type SpawnAgentInput,
  type StudioTeam, type Thread, type ThreadFuseDraft, type ThreadPostItem, type ThreadRunFrame, type ThreadRunItem,
  type UpdateAgentInput, type UserPreferences, type UserSecret, type WorkerAccountSlot,
  type WorkerLoginAuthMethod, type WorkerLoginChallenge, type WorkerLoginSession, type WorkspaceFile,
  type WorkspaceGitRepo,
} from '../types/models';
import {
  buildBootstrapForWorld, computeAccountSlotForViewer, computeTeamForViewer, createInitialDemoWorldState,
  isDemoViewerSiteAdmin, sameDemoIdentity, type DemoAuthMode, type DemoWorldState,
} from './demoSeed';
import { layoutFiles, loadPreviewPlugins, plate, selectedFiles, staticPreviewUrl } from './previewPlugins';
import { DemoPredictRuntime } from './demoWordPredictor';

export interface VirtualHttpResponse {
  status: number;
  body?: unknown;
  rawBody?: Blob | Uint8Array | string;
  headers?: Record<string, string>;
}
export interface VirtualSseMessage { id: string; event: string; data: string; }
export type VirtualSseListener = (msg: VirtualSseMessage) => void;
export type DemoStateListener = (snapshot: DemoInspectorSnapshot) => void;
export interface DemoInspectorSnapshot {
  viewer: string; authMode: DemoAuthMode; identities: Identity[]; activeRunCount: number; pendingHoldCount: number;
}
export interface DemoServiceAvailability {
  database: 'ok' | 'unavailable';
  babylon: 'ok' | 'unavailable';
  aigis: 'ok' | 'unavailable' | 'disabled';
}

export interface DemoVirtualServerOptions {
  storageKey?: string | null;
  stepDelayMs?: number;
  aigisOrigin?: string | null;
  babylonOrigin?: string | null;
  availability?: Partial<DemoServiceAvailability>;
}

interface IssuedDemoGrant {
  token: string;
  service: StudioGrantService;
  method: string;
  path: string;
  query: Record<string, string>;
  threadId: string | null;
  viewer: string;
  intent?: Record<string, unknown>;
  singleUse: boolean;
  used: boolean;
  expiresAtMs: number;
}

const DEFAULT_STORAGE_KEY = 'chobits.studio.demo.world.v1';
const SECRET_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;
const POLL_CONDITIONS = ['on_change', 'non_empty_2xx', 'contains', 'json_match'] as const;
const TTL_MULT: Record<string, number> = { s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000, w: 604_800_000, mo: 2_592_000_000, y: 31_536_000_000 };

const ok = (body: unknown = { ok: true }, status = 200): VirtualHttpResponse => ({ status, body });
const err = (status: number, error: string, details?: unknown): VirtualHttpResponse => ({ status, body: details ? { error, details } : { error } });
const noContent = (): VirtualHttpResponse => ({ status: 204 });
const nowIso = (): string => new Date().toISOString();
const nowShortClock = (): string => { const d = new Date(); return [d.getHours(), d.getMinutes(), d.getSeconds()].map((n) => String(n).padStart(2, '0')).join(':'); };
const randomHex = (len = 6): string => Array.from({ length: len }, () => '0123456789abcdef'[Math.floor(Math.random() * 16)]!).join('');
const slugify = (raw: string): string => raw.trim().toLowerCase().replace(/[^a-z0-9\u4e00-\u9fa5]+/g, '-').replace(/^-+|-+$/g, '') || `page-${randomHex(4)}`;
const getMaxPostSeq = (thread: Thread): number => thread.items.reduce((m, i) => (i.type === 'post' && i.seq > m ? i.seq : m), 0);

function isValidDemoOAuthCodeSubmission(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048 || /[\s\x00-\x1f\x7f]/.test(trimmed)) return false;
  if (trimmed.includes('://')) {
    const rest = trimmed.startsWith('http://localhost:') || trimmed.startsWith('http://127.0.0.1:') ? trimmed.slice(17) : null;
    if (!rest) return false;
    const slashIdx = rest.indexOf('/'), portStr = slashIdx > 0 ? rest.slice(0, slashIdx) : '', port = Number(portStr);
    if (!/^\d+$/.test(portStr) || port < 1 || port > 65535) return false;
    const pq = rest.slice(slashIdx);
    return pq.includes('/auth/callback') || pq.includes('code=');
  }
  return trimmed.length >= 4 && /^[A-Za-z0-9._~+/=\-:@%#]+$/.test(trimmed);
}

function parseDemoFriendlyTtlMs(raw: string): number | null {
  const compact = raw.replace(/\s+/g, ''), re = /(\d+)(mo|y|w|d|h|m|s)/g;
  let total = 0, consumed = 0;
  for (let m: RegExpExecArray | null; (m = re.exec(compact)) !== null; ) {
    if (m.index !== consumed) return null;
    consumed += m[0].length;
    total += Number.parseInt(m[1] ?? '0', 10) * (TTL_MULT[m[2] ?? 'y'] ?? TTL_MULT.y!);
  }
  return consumed === compact.length && total > 0 ? total : null;
}

const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder('utf-8', { fatal: true });
const DEMO_MAX_TEXT_BYTES = 512 * 1024;
const DEMO_GRANT_TTL_MS = 60_000;
const SHA256_HEX_RE = /^[0-9a-f]{64}$/;

async function sha256HexBytes(bytes: Uint8Array): Promise<string> {
  return sha256Hex(bytes);
}

async function rawBodyToBytes(rawBody: unknown): Promise<Uint8Array> {
  if (rawBody instanceof Uint8Array) return rawBody;
  if (rawBody instanceof ArrayBuffer) return new Uint8Array(rawBody);
  if (ArrayBuffer.isView(rawBody)) return new Uint8Array(rawBody.buffer, rawBody.byteOffset, rawBody.byteLength);
  if (rawBody instanceof Blob) return new Uint8Array(await rawBody.arrayBuffer());
  if (typeof rawBody === 'string') return utf8Encoder.encode(rawBody);
  return new Uint8Array(0);
}

function guessDemoMediaType(name: string): string {
  const media = resolveSafeMediaInfo(name);
  if (media) return media.mimeType;
  const lower = name.toLowerCase();
  if (lower.endsWith('.json')) return 'application/json';
  if (lower.endsWith('.md')) return 'text/markdown';
  if (lower.endsWith('.diff') || lower.endsWith('.patch')) return 'text/x-diff';
  if (/\.(txt|rs|ts|tsx|js|py|sv|v|toml|yaml|yml|log|csv)$/.test(lower)) return 'text/plain';
  return 'application/octet-stream';
}

function isOctetStreamContentType(headers: Headers): boolean {
  const ct = (headers.get('Content-Type') ?? '').split(';')[0]?.trim().toLowerCase();
  return ct === 'application/octet-stream';
}

function wantsOctetStreamDownload(headers: Headers): boolean {
  const accept = (headers.get('Accept') ?? '').toLowerCase();
  return accept.includes('application/octet-stream') && !accept.includes('application/json');
}

export class DemoVirtualServer {
  private viewerLocale() {
    const locale = this.state.preferencesByViewer[this.state.viewer]?.locale;
    return locale === 'en' || locale === 'zh-CN' ? locale : browserLocale();
  }

  private state: DemoWorldState;
  private readonly storageKey: string | null; private readonly stepDelayMs: number;
  private readonly sseListeners = new Set<VirtualSseListener>(); private readonly stateListeners = new Set<DemoStateListener>();
  private readonly runTimers = new Map<string, ReturnType<typeof setTimeout>[]>(); private readonly runSteers = new Map<string, string[]>();
  private readonly loginInitialAccess = new Map<string, { localPolicy: SlotLocalPolicy; teamIds: string[] }>();
  private readonly blobStore = new Map<string, { bytes: Uint8Array; mediaType: string; name: string }>();
  private readonly binaryWorkspaceFiles = new Map<string, Uint8Array>();
  private readonly grants = new Map<string, IssuedDemoGrant>();
  private readonly predictRuntime = new DemoPredictRuntime();
  private aigisOrigin: string | null;
  private babylonOrigin: string | null;
  private availability: DemoServiceAvailability;
  constructor(options?: DemoVirtualServerOptions) {
    this.storageKey = options?.storageKey === undefined ? DEFAULT_STORAGE_KEY : options.storageKey;
    this.stepDelayMs = options?.stepDelayMs ?? 650;
    this.availability = {
      database: options?.availability?.database ?? 'ok',
      babylon: options?.availability?.babylon ?? 'ok',
      aigis: options?.availability?.aigis ?? (options?.aigisOrigin === null ? 'disabled' : 'ok'),
    };
    this.aigisOrigin =
      this.availability.aigis === 'disabled'
        ? null
        : options?.aigisOrigin !== undefined
          ? options.aigisOrigin
          : '';
    this.babylonOrigin = options?.babylonOrigin !== undefined ? options.babylonOrigin : '';
    this.state = this.loadInitialState();
  }

  private buildBootstrap() {
    return buildBootstrapForWorld(this.state, {
      aigisOrigin: this.availability.aigis === 'disabled' ? null : this.aigisOrigin,
      babylonOrigin: this.babylonOrigin,
    });
  }

  setServiceAvailability(patch: Partial<DemoServiceAvailability>): void {
    this.availability = { ...this.availability, ...patch };
    if (patch.aigis === 'disabled') {
      this.aigisOrigin = null;
    } else if (patch.aigis && this.aigisOrigin === null) {
      this.aigisOrigin = '';
    }
  }

  getServiceReadiness(): SiteReadinessResponse {
    if (this.availability.database === 'unavailable') {
      return {
        ready: false,
        status: 'degraded',
        database: 'unavailable',
        babylon: this.availability.babylon,
        aigis: this.availability.aigis,
      };
    }
    const degraded =
      this.availability.babylon === 'unavailable' ||
      this.availability.aigis === 'unavailable';
    return {
      ready: true,
      status: degraded ? 'degraded' : 'ready',
      database: 'ok',
      babylon: this.availability.babylon,
      aigis: this.availability.aigis,
    };
  }

  expireAllGrants(): void {
    for (const grant of this.grants.values()) {
      grant.expiresAtMs = Date.now() - 1;
    }
  }

  private loadInitialState(): DemoWorldState {
    if (this.storageKey && typeof sessionStorage !== 'undefined') {
      try {
        const parsed = JSON.parse(sessionStorage.getItem(this.storageKey) || 'null') as DemoWorldState | null;
        if (parsed && Array.isArray(parsed.threads) && Array.isArray(parsed.identities)) return parsed;
      } catch { /* ignore */ }
    }
    return createInitialDemoWorldState();
  }

  private persist(): void {
    const snap = this.getInspectorSnapshot();
    for (const listener of this.stateListeners) { try { listener(snap); } catch { /* ignore */ } }
    if (this.storageKey && typeof sessionStorage !== 'undefined') {
      try { sessionStorage.setItem(this.storageKey, JSON.stringify(this.state)); } catch { /* ignore */ }
    }
  }

  private persistOk(body: unknown = { ok: true }, status = 200): VirtualHttpResponse { this.persist(); return ok(body, status); }
  private persistNoContent(): VirtualHttpResponse { this.persist(); return noContent(); }
  private findThread = (id?: string) => (id ? this.state.threads.find((t) => t.id === id) : undefined);
  private findIdentity = (addr?: string) => (addr ? this.state.identities.find((i) => sameDemoIdentity(i.address, addr)) : undefined);
  private findRun = (thread: Thread, runId: string) => thread.items.find((i): i is ThreadRunItem => i.type === 'run' && i.runId === runId);
  private computedTeams(): StudioTeam[] { const a = isDemoViewerSiteAdmin(this.state.viewer); return this.state.teams.map((tm) => computeTeamForViewer(tm, this.state.viewer, a)); }
  private computedAccounts(): WorkerAccountSlot[] { const a = isDemoViewerSiteAdmin(this.state.viewer); return this.state.workerAccounts.map((s) => computeAccountSlotForViewer(s, this.state.viewer, this.state.teams, a)); }
  private emitAccounts(): void { this.emitSse('worker_accounts_updated', { accounts: this.computedAccounts() }); }
  private emitTeams(): void { this.emitSse('teams_updated', { teams: this.computedTeams() }); }

  getInspectorSnapshot(): DemoInspectorSnapshot {
    let activeRunCount = 0;
    for (const th of this.state.threads) for (const i of th.items) if (i.type === 'run' && i.status === 'running') activeRunCount += 1;
    return {
      viewer: this.state.viewer, authMode: this.state.authMode,
      identities: this.state.identities.filter((id) => id.kind === 'human'),
      activeRunCount, pendingHoldCount: this.state.executionHolds.filter((h) => h.status === 'pending').length,
    };
  }

  subscribeState(listener: DemoStateListener): () => void { this.stateListeners.add(listener); return () => { this.stateListeners.delete(listener); }; }
  subscribeSse(listener: VirtualSseListener): () => void {
    this.sseListeners.add(listener);
    const seq = this.state.currentSeq;
    queueMicrotask(() => {
      if (this.sseListeners.has(listener)) listener({ id: `${this.state.bootId}:${seq}`, event: 'hello', data: JSON.stringify({ bootId: this.state.bootId, currentSeq: seq, replayFromSeq: seq }) });
    });
    return () => { this.sseListeners.delete(listener); };
  }

  private emitSse(event: string, payload: unknown, threadId: string | null = null, rawEnvelope = false): void {
    const seq = ++this.state.currentSeq;
    const msg: VirtualSseMessage = { id: `${this.state.bootId}:${seq}`, event, data: JSON.stringify(rawEnvelope ? payload : { seq, kind: event, threadId, emittedAt: nowIso(), payload }) };
    this.persist();
    for (const listener of this.sseListeners) { try { listener(msg); } catch { /* ignore */ } }
  }

  setPersona(viewerAddress: string): void {
    const target = this.state.identities.find((id) => id.kind === 'human' && sameDemoIdentity(id.address, viewerAddress));
    if (!target) return;
    const wasUnmapped = this.state.authMode.kind !== 'ok';
    this.state.authMode = { kind: 'ok' }; this.state.viewer = target.address; this.persist();
    if (!wasUnmapped) this.emitSse('bootstrap', this.buildBootstrap(), null, true);
  }
  enterOnboardingMode(subject = 'eve.chen@chobits.mesh'): void {
    this.state.authMode = { kind: 'unmapped', issuer: 'https://idm.chobits.mesh/oauth2/openid/studio', subject }; this.persist();
  }
  resetWorld(): void {
    this.clearAllRunTimers(); this.runSteers.clear(); this.loginInitialAccess.clear(); this.grants.clear(); this.predictRuntime.reset();
    this.state = createInitialDemoWorldState();
    if (this.storageKey && typeof sessionStorage !== 'undefined') { try { sessionStorage.removeItem(this.storageKey); } catch { /* ignore */ } }
    this.emitSse('bootstrap', this.buildBootstrap(), null, true);
  }
  triggerLiveActivity(preferredThreadId?: string): string {
    const targetThread = this.findThread(preferredThreadId) ?? this.findThread('th-42') ?? this.state.threads[0];
    if (!targetThread) return 'th-42';
    if (targetThread.status === 'closed') return targetThread.id;
    const sender = sameDemoIdentity(this.state.viewer, 'carol@idc') ? 'bob@laptop' : 'carol@idc', agent = 'codex-5.3@laptop';
    const nextSeq = getMaxPostSeq(targetThread) + 1, createdAt = nowShortClock(), run = this.createRunningItem(targetThread, agent, nextSeq);
    const incomingPost: ThreadPostItem = {
      type: 'post', id: `msg-live-${randomHex(6)}`, seq: nextSeq, author: sender, createdAt, inReplyTo: Math.max(1, nextSeq - 1),
      body: `${formatMentionHandle(agent)} 机房侧刚捕到一组新的 64-beat 突发边界波形，请核对 \`rtl/cache_ctrl.sv\` 握手恢复周期并回报延迟裕量。抄送 ${formatMentionHandle(this.state.viewer)}。`,
      mentions: [agent, this.state.viewer], attachments: [], triggeredRuns: [run.runId], unreadFor: [this.state.viewer], unhandledMentionFor: [this.state.viewer],
    };
    targetThread.items.push(incomingPost, run); targetThread.updatedAt = createdAt;
    this.emitSse('post_created', { thread: targetThread, post: incomingPost }, targetThread.id);
    this.scheduleSimulatedAgentRun(targetThread.id, run.runId, agent, nextSeq, incomingPost.body);
    return targetThread.id;
  }
  dispose(): void { this.clearAllRunTimers(); this.sseListeners.clear(); this.stateListeners.clear(); }
  private clearAllRunTimers(): void { for (const timers of this.runTimers.values()) for (const t of timers) clearTimeout(t); this.runTimers.clear(); }
  private clearRunTimer(runId: string): void { const timers = this.runTimers.get(runId); if (timers) { for (const t of timers) clearTimeout(t); this.runTimers.delete(runId); } }

  private shouldHoldAgentWake(sender: string, agent: Identity): { hold: boolean; reason: string } {
    const worker = agent.workerAddress ? this.state.workerResources.find((w) => w.address === agent.workerAddress) : undefined;
    if (!worker || worker.owners.some((o) => sameDemoIdentity(o, sender))) return { hold: false, reason: '' };
    if (this.state.resourceShares.some((s) => sameDemoIdentity(s.resourceAddress, worker.address) && sameDemoIdentity(s.granteeAddress, sender) && s.active && s.policy !== 'always_ask')) return { hold: false, reason: '' };
    if (agent.accountSlotId) {
      const rawSlot = this.state.workerAccounts.find((s) => s.id === agent.accountSlotId);
      if (rawSlot && computeAccountSlotForViewer(rawSlot, sender, this.state.teams, isDemoViewerSiteAdmin(sender)).viewerAccess === 'allow') return { hold: false, reason: '' };
    }
    if (worker.site !== parseIdentityAddress(sender).site || this.state.executionGatePolicy.defaultUnmatchedAction === 'hold') {
      return { hold: true, reason: `@${sender} requested wake on resource @${worker.address} owned by ${worker.owners.map((o) => `@${o}`).join(', ')}` };
    }
    return { hold: false, reason: '' };
  }

  private createRunningItem(thread: Thread, agentAddr: string, triggeredBySeq: number): ThreadRunItem {
    const agent = this.findIdentity(agentAddr), runId = `r-${randomHex(5)}`, startedAt = nowShortClock();
    const harness = agent?.harness ?? 'codex', sessionId = `sess-${thread.id}-${agent?.name ?? 'agent'}`;
    const initFrame: ThreadRunFrame = { frameSeq: 1, createdAt: nowIso(), rawJson: JSON.stringify({ event: 'init', conversation_id: sessionId, init: { cwd: `/var/lib/chobits/workspaces/${thread.id}`, harness } }) };
    return {
      type: 'run', id: `run-item-${runId}`, runId, turnId: `turn-${thread.iid}-${runId}`, attemptId: `att-${runId}-1`,
      agent: agent?.address ?? agentAddr, triggeredBySeq, status: 'running', deliveryStage: 'claimed',
      turnStatus: 'running', attemptStatus: 'running', workerId: agent?.workerAddress ?? 'codex-runner@laptop',
      harness, sessionId, startedAt, claimedAt: nowIso(), duration: '运行中…',
      summary: `正在处理 #${triggeredBySeq} 的工作区指令…`, streamPreview: '已认领 Turn 租约，正在加载话题上下文与工作区文件快照…',
      events: [{ id: `ev-${runId}-1`, time: startedAt, kind: 'thought', status: 'running', label: 'plan_turn', detail: `解析 #${triggeredBySeq} 上下文并检查工作区状态` }],
      rawFrames: [initFrame], lastFrameSeq: 1,
      usage: { inputTokens: 14_200, cachedInputTokens: 9_800, outputTokens: 120, reasoningTokens: 180, contextUsedTokens: 14_320, contextLimitTokens: agent?.contextWindow ?? 200_000, costUsd: 0.0182 },
    };
  }

  private appendRunFrames(threadId: string, run: ThreadRunItem, rawFrames: string[], extraUpdate: Record<string, unknown>): void {
    const baseSeq = (run.lastFrameSeq ?? 1) + 1, now = nowIso();
    run.rawFrames = [...(run.rawFrames ?? []), ...rawFrames.map((rawJson, idx) => ({ frameSeq: baseSeq + idx, rawJson, createdAt: now }))];
    run.lastFrameSeq = baseSeq + rawFrames.length - 1;
    this.emitSse('run_frames', { runId: run.runId, turnId: run.turnId, attemptId: run.attemptId, firstFrameSeq: baseSeq, lastFrameSeq: run.lastFrameSeq, rawFrames }, threadId);
    this.emitSse('run_updated', { threadId, runId: run.runId, turnId: run.turnId, attemptId: run.attemptId, events: run.events, lastFrameSeq: run.lastFrameSeq, ...extraUpdate }, threadId);
  }

  private scheduleSimulatedAgentRun(threadId: string, runId: string, agentAddr: string, triggeredBySeq: number, promptText: string): void {
    if (this.stepDelayMs <= 0) { this.completeSimulatedRun(threadId, runId, agentAddr, triggeredBySeq, promptText); return; }
    const d = this.stepDelayMs;
    const t1 = setTimeout(() => {
      const thread = this.findThread(threadId), run = thread && this.findRun(thread, runId);
      if (!thread || !run || run.status !== 'running') return;
      const firstFile = this.state.filesByThread[threadId]?.[0]?.path ?? 'src/federation/http.rs';
      run.deliveryStage = 'running';
      run.events = [...run.events.map((e) => ({ ...e, status: 'done' as const, durationMs: 420 })), { id: `ev-${runId}-2`, time: nowShortClock(), kind: 'tool', status: 'running', label: 'read_file', detail: `${firstFile} (完整语法树与边界条件扫描)` }];
      run.streamPreview = `正在读取 ${firstFile} 并交叉核对 #${triggeredBySeq}…`;
      this.appendRunFrames(threadId, run, [
        JSON.stringify({ event: 'step_update', step_update: { step_index: 1, step_type: 'thought', state: 'completed', duration_seconds: 0.42, thought: `定位与 #${triggeredBySeq} 关联的关键模块 ${firstFile}` } }),
        JSON.stringify({ event: 'step_update', step_update: { step_index: 2, step_type: 'tool', state: 'running', tool_name: 'read_file', detail: firstFile } }),
      ], { status: 'running', deliveryStage: 'running', streamPreview: run.streamPreview });
    }, d);
    const t2 = setTimeout(() => {
      const thread = this.findThread(threadId), run = thread && this.findRun(thread, runId);
      if (!thread || !run || run.status !== 'running') return;
      run.events = [...run.events.map((e) => ({ ...e, status: 'done' as const, durationMs: e.durationMs ?? 610 })), { id: `ev-${runId}-3`, time: nowShortClock(), kind: 'tool', status: 'done', label: 'bash', detail: 'cargo test --locked --quiet -> all assertions passed', durationMs: 740 }];
      run.streamPreview = '验证通过，正在汇总结论并写入话题回复…';
      this.appendRunFrames(threadId, run, [JSON.stringify({ event: 'step_update', step_update: { step_index: 3, step_type: 'tool', state: 'completed', duration_seconds: 0.74, tool_name: 'bash', detail: 'cargo test --locked --quiet -> ok' } })], { status: 'running', deliveryStage: 'reconciling', streamPreview: run.streamPreview });
    }, d * 2);
    this.runTimers.set(runId, [t1, t2, setTimeout(() => this.completeSimulatedRun(threadId, runId, agentAddr, triggeredBySeq, promptText), d * 3)]);
  }

  private completeSimulatedRun(threadId: string, runId: string, agentAddr: string, triggeredBySeq: number, promptText: string): void {
    this.clearRunTimer(runId);
    const thread = this.findThread(threadId), run = thread && this.findRun(thread, runId);
    if (!thread || !run || run.status !== 'running') return;
    const agent = this.findIdentity(agentAddr), steers = this.runSteers.get(runId) ?? [];
    this.runSteers.delete(runId);
    const firstFile = this.state.filesByThread[threadId]?.[0]?.path ?? 'rtl/cache_ctrl.sv', nextSeq = getMaxPostSeq(thread) + 1, finishedClock = nowShortClock();
    const cleanExcerpt = promptText.replace(/\s+/g, ' ').trim().slice(0, 88);
    const steerNote = steers.length > 0 ? `\n\n> **已采纳实时引导（Steer）：** ${steers.map((s) => `\`${s}\``).join(' → ')}` : '';
    const replyBody = [
      `已完成对 **#${triggeredBySeq}**（${cleanExcerpt ? `“${cleanExcerpt}”` : '当前任务'}）的核查与回归验证：`, '',
      `- **工作区产物：** 已复核 \`${firstFile}\` 的状态机边界与不变量约束，无组合逻辑环路残留。`,
      `- **执行引擎：** \`${agent?.harness ?? 'codex'}\` · 模型 \`${agent?.model ?? 'gpt-5.3-codex'}\`（站点 \`${agent?.site ?? 'laptop'}\`）。`,
      `- **回归结果：** 关联测试套件全部通过，可在右侧 **Editor** 对比变更或在 **DevTools** 查看运行帧。${steerNote}`,
    ].join('\n');
    Object.assign(run, {
      status: 'completed', deliveryStage: undefined, turnStatus: 'completed', attemptStatus: 'completed',
      finishedAt: nowIso(), duration: '2.0s', summary: `已完成 #${triggeredBySeq} 核查并在 #${nextSeq} 回传验证报告`,
      streamPreview: undefined, producedPostSeq: nextSeq,
      events: run.events.map((e) => ({ ...e, status: 'done' as const, durationMs: e.durationMs ?? 520 })),
      usage: { inputTokens: 19_640, cachedInputTokens: 12_400, outputTokens: 1_580, reasoningTokens: 690, contextUsedTokens: 21_220, contextLimitTokens: agent?.contextWindow ?? 200_000, costUsd: 0.0368 },
    });
    const respFrame = JSON.stringify({ event: 'step_update', step_update: { step_index: 4, step_type: 'agent_response', state: 'completed', duration_seconds: 0.65, response: run.summary, usage: { input_tokens: 19_640, cached_input_tokens: 12_400, output_tokens: 1_580 } } });
    const plan = computeWakePlan(thread, replyBody, agent?.address ?? agentAddr, this.state.identities, {}, parentAuthor(thread, triggeredBySeq));
    const replyPost: ThreadPostItem = { type: 'post', id: `msg-${randomHex(6)}`, seq: nextSeq, author: agent?.address ?? agentAddr, createdAt: finishedClock, inReplyTo: triggeredBySeq, body: replyBody, mentions: plan.mentions, attachments: [], triggeredRuns: [], unreadFor: plan.humans.map((h) => h.address), unhandledMentionFor: plan.humans.filter((h) => h.reason === 'mention').map((h) => h.address) };
    thread.items.push(replyPost); thread.updatedAt = finishedClock;
    this.appendRunFrames(threadId, run, [respFrame], { status: 'completed', finishedAt: run.finishedAt, summary: run.summary, streamPreview: null, producedPostSeq: nextSeq });
    this.emitSse('post_created', { thread, post: replyPost }, threadId);
  }

  private createHold(init: Omit<ExecutionGateHold, 'id' | 'wakeId' | 'scope' | 'revision' | 'authorizedInputHash' | 'permissionCeiling' | 'status' | 'createdAt'> & { idPrefix: string; createdAt?: string; permissionCeiling?: ExecutionGateHold['permissionCeiling'] }): ExecutionGateHold {
    const { idPrefix, createdAt, permissionCeiling, ...rest } = init;
    return {
      id: `${idPrefix}-${randomHex(4)}`,
      wakeId: `wake-${randomHex(8)}`,
      scope: 'resource-owner',
      revision: 1,
      authorizedInputHash: `sha256:${randomHex(16)}`,
      permissionCeiling: permissionCeiling ?? 'workspace-write',
      status: 'pending',
      createdAt: createdAt ?? nowShortClock(),
      ...rest,
    };
  }

  private serviceUnavailableResponse(service: StudioGrantService): VirtualHttpResponse | null {
    if (service === 'aigis' && this.availability.aigis !== 'ok') {
      const msg =
        this.availability.aigis === 'disabled'
          ? 'Aigis service is disabled on this site'
          : 'Aigis service is unavailable';
      return err(503, msg, { code: 'aigis_unavailable' });
    }
    if (service === 'babylon' && this.availability.babylon !== 'ok') {
      return err(503, 'Babylon service is unavailable', { code: 'babylon_unavailable' });
    }
    return null;
  }

  private normalizeGrantPath(rawPath: string): string {
    const idx = rawPath.indexOf('/api/v1/');
    const subPath = idx >= 0 ? rawPath.slice(idx) : rawPath;
    return subPath
      .split('/')
      .map((seg) => {
        try { return decodeURIComponent(seg); } catch { return seg; }
      })
      .join('/');
  }

  private handleMintGrant(body: Record<string, unknown>): VirtualHttpResponse {
    const service = body.service === 'aigis' || body.service === 'babylon' ? body.service : null;
    if (!service) return err(400, 'Invalid grant service');
    const unavailable = this.serviceUnavailableResponse(service);
    if (unavailable) return unavailable;

    const method = typeof body.method === 'string' ? body.method.toUpperCase() : '';
    const path = typeof body.path === 'string' ? body.path : '';
    const threadId = body.threadId === null ? null : typeof body.threadId === 'string' ? body.threadId : undefined;
    const queryRaw = body.query;
    const query: Record<string, string> = {};
    if (queryRaw && typeof queryRaw === 'object' && !Array.isArray(queryRaw)) {
      for (const [k, v] of Object.entries(queryRaw as Record<string, unknown>)) {
        if (typeof v !== 'string') return err(400, 'Grant query values must be strings');
        query[k] = v;
      }
    }
    const intent =
      body.intent && typeof body.intent === 'object' && !Array.isArray(body.intent)
        ? (body.intent as Record<string, unknown>)
        : undefined;

    if (!method || !path.startsWith('/api/v1/') || threadId === undefined) {
      return err(400, 'Invalid grant request');
    }

    if (threadId !== null) {
      const thread = this.findThread(threadId);
      if (!thread) return err(404, 'Thread not found');
      const project = this.state.projects.find((p) => p.id === thread.projectId) ?? null;
      const access = getThreadAccessHelper(thread, project, this.state.viewer, isDemoViewerSiteAdmin(this.state.viewer));
      if (method === 'GET' ? !access.canRead : !access.canTalk) {
        return err(403, 'Insufficient thread permissions for requested grant');
      }
    } else if (
      !(
        service === 'babylon' &&
        ((method === 'POST' && path === '/api/v1/blobs') ||
          (method === 'GET' && /^\/api\/v1\/blobs\/[0-9a-f]{64}$/i.test(path)))
      )
    ) {
      return err(400, 'threadId may only be null for pre-thread Babylon blob operations');
    }

    const decodedPath = this.normalizeGrantPath(path);
    let singleUse = true;

    if (service === 'aigis') {
      if (!threadId) return err(400, 'Workspace grant requires threadId');
      const threadPrefix = `/api/v1/threads/${threadId}/`;
      if (!decodedPath.startsWith(threadPrefix)) {
        return err(400, 'Workspace grant path does not match threadId');
      }
      if (method === 'GET') {
        if (intent !== undefined) return err(400, 'Workspace read grant must omit intent');
        singleUse = false;
      } else if (method === 'PUT') {
        if (
          !intent ||
          typeof intent.size_bytes !== 'number' ||
          typeof intent.sha256 !== 'string' ||
          !SHA256_HEX_RE.test(intent.sha256) ||
          intent.ifNoneMatch !== '*'
        ) {
          return err(400, 'Workspace PUT grant requires intent { size_bytes, sha256, ifNoneMatch: "*" }');
        }
      } else if (method === 'DELETE' && decodedPath.startsWith(`${threadPrefix}files/`)) {
        if (intent !== undefined) return err(400, 'Single-path workspace DELETE grant must omit intent');
      } else if (method === 'DELETE' && decodedPath === `${threadPrefix}files`) {
        if (!intent || !Array.isArray(intent.paths)) return err(400, 'Batch DELETE grant requires intent.paths');
      } else if (method === 'POST' && (decodedPath === `${threadPrefix}folders` || decodedPath === `${threadPrefix}files-rename`)) {
        if (!intent) return err(400, 'Workspace write grant requires intent');
      } else {
        return err(400, 'Unsupported workspace grant route');
      }
    } else {
      if (method === 'POST' && decodedPath === '/api/v1/blobs') {
        if (!query.name) return err(400, 'Share upload grant requires query.name');
        singleUse = true;
      } else if (method === 'GET' && /^\/api\/v1\/blobs\/[0-9a-f]{64}$/.test(decodedPath)) {
        singleUse = false;
      } else {
        return err(400, 'Unsupported Share Server grant route');
      }
    }

    const token = `demo-grant-${randomHex(24)}`;
    const expiresAtMs = Date.now() + DEMO_GRANT_TTL_MS;
    this.grants.set(token, {
      token,
      service,
      method,
      path: decodedPath,
      query,
      threadId,
      viewer: this.state.viewer,
      intent,
      singleUse,
      used: false,
      expiresAtMs,
    });
    const origin = service === 'aigis' ? this.aigisOrigin : this.babylonOrigin;
    return ok({
      grant: token,
      expiresAt: new Date(expiresAtMs).toISOString(),
      origin,
    });
  }

  private verifyAndConsumeGrant(
    service: StudioGrantService,
    method: string,
    pathname: string,
    query: URLSearchParams,
    threadId: string | null,
    headers: Headers,
  ): { grant?: IssuedDemoGrant; error?: VirtualHttpResponse } {
    const unavailable = this.serviceUnavailableResponse(service);
    if (unavailable) return { error: unavailable };

    const auth = headers.get('Authorization')?.trim() ?? '';
    const match = /^Bearer\s+(\S+)$/i.exec(auth);
    const token = match?.[1];
    if (!token) {
      return { error: err(401, 'Missing Bearer grant') };
    }
    const grant = this.grants.get(token);
    if (!grant) {
      return { error: err(401, 'Unknown or invalid grant') };
    }
    if (Date.now() >= grant.expiresAtMs) {
      this.grants.delete(token);
      return { error: err(401, 'Grant expired') };
    }
    if (!sameDemoIdentity(grant.viewer, this.state.viewer)) {
      return { error: err(403, 'Grant does not belong to current viewer') };
    }
    if (grant.service !== service || grant.method !== method) {
      return { error: err(403, 'Grant scope mismatch') };
    }
    if (threadId !== null && grant.threadId !== threadId) {
      return { error: err(403, 'Grant thread mismatch') };
    }
    if (threadId === null && grant.threadId !== null && service === 'babylon' && method === 'POST') {
      return { error: err(403, 'Grant thread mismatch') };
    }

    const decodedPathname = this.normalizeGrantPath(pathname);
    if (service === 'aigis' && method === 'GET' && grant.path === `/api/v1/threads/${grant.threadId}/files*`) {
      const filesPrefix = `/api/v1/threads/${grant.threadId}/files`;
      const gitPath = `/api/v1/threads/${grant.threadId}/git/status`;
      const allowed =
        decodedPathname === filesPrefix ||
        decodedPathname.startsWith(`${filesPrefix}/`) ||
        decodedPathname === gitPath;
      if (!allowed) return { error: err(403, 'Grant path mismatch') };
    } else if (grant.path !== decodedPathname) {
      return { error: err(403, 'Grant path mismatch') };
    }

    for (const [k, v] of Object.entries(grant.query)) {
      if (query.get(k) !== v) {
        return { error: err(403, 'Grant query mismatch') };
      }
    }

    if (grant.singleUse) {
      if (grant.used) {
        return { error: err(401, 'Single-use grant already consumed') };
      }
      grant.used = true;
    }
    return { grant };
  }

  async handleRequest(method: string, rawUrl: string, rawBody?: unknown, headers = new Headers()): Promise<VirtualHttpResponse> {
    const parsedUrl = new URL(rawUrl, 'http://demo.chobits.local'), idx = parsedUrl.pathname.indexOf('/api/v1/');
    const segments = (idx >= 0 ? parsedUrl.pathname.slice(idx + 7) : parsedUrl.pathname).split('/').filter(Boolean).map((s) => decodeURIComponent(s));
    const upper = method.toUpperCase(), body = (rawBody && typeof rawBody === 'object' ? rawBody : {}) as Record<string, unknown>, root = segments[0], sub = segments.slice(1);
    if (root === 'ready' && upper === 'GET') {
      const readiness = this.getServiceReadiness();
      return ok(readiness, readiness.ready ? 200 : 503);
    }
    if (root === 'studio') return this.handleStudioRoute(upper, sub, body);
    if (root === 'users' && segments[1] === 'map' && upper === 'POST') return this.handleMapUser(body);
    if (root === 'me') return this.handleMeRoute(upper, sub, body, parsedUrl.searchParams);
    if (root === 'inbox') return this.handleInboxRoute(upper, sub);
    if (root === 'projects') return this.handleProjectsRoute(upper, sub, body);
    if (root === 'turns' && upper === 'GET' && segments[1]) return this.handleTurnsRoute(segments[1], segments[2], parsedUrl);
    if (root === 'threads') return this.handleThreadsRoute(upper, sub, body, rawBody, parsedUrl.pathname, parsedUrl.searchParams, headers);
    if (root === 'blobs') {
      if (upper === 'POST') {
        const threadId = parsedUrl.searchParams.get('thread_id');
        const verified = this.verifyAndConsumeGrant('babylon', 'POST', parsedUrl.pathname, parsedUrl.searchParams, threadId, headers);
        if (verified.error) return verified.error;
        const name = parsedUrl.searchParams.get('name') || 'upload.bin';
        const bytes = await rawBodyToBytes(rawBody);
        const sha256 = await sha256HexBytes(bytes);
        const intent = verified.grant?.intent;
        if (intent && typeof intent.size_bytes === 'number' && intent.size_bytes !== bytes.byteLength) {
          return err(409, 'Uploaded byte length does not match grant intent');
        }
        if (intent && typeof intent.sha256 === 'string' && intent.sha256.toLowerCase() !== sha256) {
          return err(409, 'Uploaded SHA-256 digest does not match grant intent');
        }
        const mediaType = headers.get('Content-Type') || guessDemoMediaType(name);
        this.blobStore.set(sha256, { bytes, mediaType, name });
        return ok({ name, media_type: mediaType, size_bytes: bytes.byteLength, sha256 });
      }
      if (upper === 'GET' && sub[0]) {
        const verified = this.verifyAndConsumeGrant('babylon', 'GET', parsedUrl.pathname, parsedUrl.searchParams, null, headers);
        if (verified.error) return verified.error;
        const sha = sub[0].toLowerCase();
        const stored = this.blobStore.get(sha);
        if (!stored) return err(404, 'Blob not found');
        return {
          status: 200,
          rawBody: stored.bytes,
          headers: {
            'Content-Type': stored.mediaType,
            'Content-Disposition': `attachment; filename="${stored.name}"`,
          },
        };
      }
    }
    if (root === 'gate' || (root === 'resources' && segments[1] === 'shares')) return this.handleGateAndSharesRoute(upper, segments, body, parsedUrl.searchParams);
    if (root === 'cronjobs') return this.handleCronjobsRoute(upper, sub, body);
    return ok();
  }

  private handleMapUser(body: Record<string, unknown>): VirtualHttpResponse {
    const localName = String(body.local_name ?? '').trim().toLowerCase();
    if (!localName || !/^[a-z0-9._-]+$/i.test(localName)) return err(400, 'Handle must contain only letters, digits, dots, underscores, or hyphens.');
    const address = `${localName}@laptop`, existing = this.findIdentity(address);
    if (!existing) {
      this.state.identities.push({ address, name: localName, site: 'laptop', kind: 'human', displayName: String(body.display_name ?? '').trim() || localName, role: '体验访客 · 本地工作站成员', status: 'online' });
      for (const proj of this.state.projects) if (proj.id === 'proj-axi' || proj.id === 'proj-fed') proj.members.push({ address, permission: 'talk', addedAt: nowShortClock() });
    }
    this.state.viewer = existing?.address ?? address; this.state.authMode = { kind: 'ok' };
    return this.persistOk({ user_id: `usr-${localName}`, address: this.state.viewer });
  }

  private handleMeRoute(method: string, sub: string[], body: Record<string, unknown>, query?: URLSearchParams): VirtualHttpResponse {
    const viewer = this.state.viewer;
    if (method === 'PATCH' && sub[0] === 'preferences') {
      const prev = this.state.preferencesByViewer[viewer] ?? { theme: 'auto', locale: 'auto', editorWordWrap: false, compareSideBySide: true };
      const next: UserPreferences = { ...prev, ...(body as Partial<UserPreferences>) };
      this.state.preferencesByViewer[viewer] = next; return this.persistOk(next);
    }
    if (method === 'GET' && sub[0] === 'approval-history') return ok(this.state.approvalHistory);
    if (sub[0] === 'git' && sub[1] === 'test' && method === 'POST') {
      const repoUrl = String(body.repoUrl ?? '').trim();
      if (!repoUrl) return err(400, 'repoUrl is required');
      const dir = repoUrl.replace(/\/+$/, '').split('/').pop()?.replace(/\.git$/i, '') || 'repo';
      const baseRef = String(body.baseRef ?? '').trim() || 'main';
      return ok({ branches: Array.from(new Set([baseRef, 'main', 'develop'])), baseRef, dir });
    }
    if (sub[0] === 'git-history') {
      this.state.gitCloneHistoryByViewer ??= {};
      const list = this.state.gitCloneHistoryByViewer[viewer] ?? [];
      if (method === 'GET') return ok(list);
      if (method === 'DELETE') {
        const repoUrl = (query?.get('repoUrl') ?? String(body.repoUrl ?? '')).trim();
        this.state.gitCloneHistoryByViewer[viewer] = list.filter((e) => e.repoUrl !== repoUrl);
        return this.persistOk({ deleted: true });
      }
    }
    if (sub[0] === 'pinned-threads' && sub[1]) {
      const map = this.state.userPinnedByViewer, cur = map[viewer] ?? [];
      if (method === 'PUT') map[viewer] = cur.includes(sub[1]) ? cur : [sub[1], ...cur];
      else if (method === 'DELETE') map[viewer] = cur.filter((id) => id !== sub[1]);
      return this.persistNoContent();
    }
    if (sub[0] === 'thread-drafts') {
      const current = this.state.userThreadDraftsByViewer[viewer]?.[0];
      if ((method === 'POST' && sub.length === 1) || (method === 'PUT' && sub[1])) {
        if (method === 'POST' ? current : !current || current.id !== sub[1] || current.version !== body.version) {
          return err(409, 'Draft changed in another editor');
        }
        const draft: NewThreadDraft = {
          version: (current?.version ?? 0) + 1,
          attachments: Array.isArray(body.attachments) ? body.attachments.map(normalizeAttachmentFromWire) : [],
          ...(Array.isArray(body.repositories) ? { repositories: body.repositories as NewThreadDraft['repositories'] } : {}),
          spawnAgent: body.spawnAgent as NewThreadDraft['spawnAgent'],
          id: sub[1] ?? `draft-${randomHex(6)}`, title: String(body.title ?? ''), prompt: String(body.prompt ?? ''),
          projectId: (body.projectId as string | null) ?? null, summaryAgent: (body.summaryAgent as string | null) ?? null, updatedAt: nowShortClock(),
        };
        this.state.userThreadDraftsByViewer[viewer] = [draft]; return this.persistOk(draft);
      }
      if (method === 'DELETE' && sub[1]) {
        if (current?.id === sub[1] && current.version === Number(query?.get('version'))) this.state.userThreadDraftsByViewer[viewer] = [];
        return this.persistNoContent();
      }
    }
    if (sub[0] === 'secrets' || sub[0] === 'secret-leases') return this.handleDemoSecretsRoute(method, sub, body);
    return ok();
  }

  private handleInboxRoute(method: string, sub: string[]): VirtualHttpResponse {
    if (method === 'POST' && (sub[0] === 'read-all' || (sub[0] === 'mentions' && sub[1] === 'handle-all'))) {
      const field = sub[0] === 'read-all' ? 'unreadFor' : 'unhandledMentionFor';
      for (const th of this.state.threads) for (const item of th.items) if (item.type === 'post' && item[field]) item[field] = item[field]!.filter((a) => !sameDemoIdentity(a, this.state.viewer));
      return this.persistNoContent();
    }
    return ok();
  }

  private handleProjectsRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    if (method === 'POST' && sub.length === 0) {
      const projectId = `proj-${slugify(String(body.name ?? 'new'))}-${randomHex(3)}`;
      const initialMembers = Array.isArray(body.initialMembers) ? (body.initialMembers as { address: string; permission: ProjectPermission }[]) : [];
      const project: Project = {
        id: projectId, name: String(body.name ?? '新建项目'), description: String(body.description ?? ''),
        ...(typeof body.icon === 'string' && body.icon ? { icon: body.icon as ProjectIconKey } : {}),
        ...(typeof body.color === 'string' && body.color ? { color: body.color as ProjectColorKey } : {}),
        status: 'active', creator: this.state.viewer, createdAt: nowShortClock(),
        members: initialMembers.map((m) => ({ address: m.address, permission: m.permission, addedAt: nowShortClock() })),
      };
      const overviewWiki: ProjectWikiPage = { slug: 'overview', group: '架构总览', title: project.name, body: `# ${project.name}\n\n${project.description || '欢迎使用项目知识库。支持 GFM、KaTeX 公式与 Shiki 代码高亮。'}`, updatedAt: nowShortClock(), updatedBy: this.state.viewer };
      this.state.projects.unshift(project); this.state.wikiByProject[projectId] = [overviewWiki];
      return this.persistOk({ project, wiki: [overviewWiki] });
    }
    const project = sub[0] ? this.state.projects.find((p) => p.id === sub[0]) : undefined;
    if (!project) return err(404, 'Project not found');
    if (method === 'PUT' && sub.length === 4 && sub[1] === 'threads' && sub[3] === 'plan') {
      const { viewer } = this.state;
      const unavailable = tStore(this.viewerLocale(), 'planUnavailable');
      if (!canManageProjectHelper(project, viewer, isDemoViewerSiteAdmin(viewer))) return err(403, unavailable);
      const thread = this.findThread(sub[2]);
      if (!thread || thread.projectId !== project.id) return err(404, unavailable);
      if (thread.status === 'closed') return err(409, unavailable);
      if (!isThreadPlan(body) || (body.owner !== null && !projectPlanOwners(project, this.findIdentity).includes(body.owner))) {
        return err(400, unavailable);
      }
      thread.plan = { stage: body.stage, priority: body.priority, owner: body.owner };
      this.emitSse('project_updated', { projectId: project.id });
      return ok(thread.plan);
    }
    if (sub.length === 1 && method === 'PATCH') {
      if (typeof body.name === 'string') project.name = body.name; if (typeof body.description === 'string') project.description = body.description;
      if (body.status === 'active' || body.status === 'archived') project.status = body.status;
      if ('icon' in body) { if (typeof body.icon === 'string' && body.icon) project.icon = body.icon as ProjectIconKey; else if (body.icon === null || body.icon === '') delete project.icon; }
      if ('color' in body) { if (typeof body.color === 'string' && body.color) project.color = body.color as ProjectColorKey; else if (body.color === null || body.color === '') delete project.color; }
      return this.persistOk(project);
    }
    if (sub.length === 1 && method === 'DELETE') {
      if (!isDemoViewerSiteAdmin(this.state.viewer) && !sameDemoIdentity(project.creator, this.state.viewer)) return err(403, 'Only project creator or site_admin may delete a project');
      this.state.projects = this.state.projects.filter((p) => p.id !== project.id); delete this.state.wikiByProject[project.id];
      this.state.threads = this.state.threads.map((t) => t.projectId === project.id ? { ...t, projectId: null, plan: undefined, pinned: false, pinnedAt: undefined, pinnedBy: undefined } : t);
      for (const [k, drafts] of Object.entries(this.state.userThreadDraftsByViewer)) this.state.userThreadDraftsByViewer[k] = drafts.map((d) => (d.projectId === project.id ? { ...d, projectId: null } : d));
      return this.persistNoContent();
    }
    if (sub[1] === 'members') {
      if (method === 'POST' && sub.length === 2) {
        const address = String(body.address ?? ''), permission = (body.permission as ProjectPermission) ?? 'talk', existing = project.members.find((m) => sameDemoIdentity(m.address, address));
        if (existing) existing.permission = permission; else project.members.push({ address, permission, addedAt: nowShortClock() });
        return this.persistOk(project);
      }
      if (sub[2] && method === 'PATCH') { project.members = project.members.map((m) => (sameDemoIdentity(m.address, sub[2]) ? { ...m, permission: (body.permission as ProjectPermission) ?? 'talk' } : m)); return this.persistOk(project); }
      if (sub[2] && method === 'DELETE') {
        project.members = project.members.filter((m) => !sameDemoIdentity(m.address, sub[2]));
        for (const thread of this.state.threads) {
          if (thread.projectId === project.id && thread.plan && sameDemoIdentity(thread.plan.owner, sub[2])) thread.plan.owner = null;
        }
        return this.persistNoContent();
      }
    }
    if (sub[1] === 'wiki') {
      const pages = this.state.wikiByProject[project.id] ?? [];
      if ((method === 'POST' && sub.length === 2) || (method === 'PUT' && sub[2])) {
        const slug = sub[2] ?? (String(body.slug ?? '').trim() || slugify(String(body.title ?? 'page'))), page: ProjectWikiPage = { slug, group: String(body.group ?? '文档'), title: String(body.title ?? '未命名文档'), body: String(body.body ?? ''), updatedAt: nowShortClock(), updatedBy: this.state.viewer };
        this.state.wikiByProject[project.id] = pages.some((p) => p.slug === slug) ? pages.map((p) => (p.slug === slug ? page : p)) : [...pages, page];
        return this.persistOk(page);
      }
      if (sub[2] && method === 'DELETE') { this.state.wikiByProject[project.id] = pages.filter((p) => p.slug !== sub[2]); return this.persistNoContent(); }
    }
    return ok();
  }

  private handleTurnsRoute(turnId: string, action: string | undefined, parsedUrl: URL): VirtualHttpResponse {
    let run: ThreadRunItem | undefined;
    for (const th of this.state.threads) if ((run = th.items.find((i): i is ThreadRunItem => i.type === 'run' && (i.turnId === turnId || i.runId === turnId)))) break;
    if (!run) return err(404, 'Turn not found');
    const afterSeq = Number.parseInt(parsedUrl.searchParams.get('after_seq') ?? '0', 10) || 0;
    if (action === 'frames') {
      const frames = (run.rawFrames ?? []).filter((f) => f.frameSeq > afterSeq).map((f) => ({ frame_seq: f.frameSeq, raw_json: f.rawJson, created_at: f.createdAt }));
      return ok({ turn_id: turnId, attempt_id: run.attemptId ?? null, last_frame_seq: run.lastFrameSeq ?? frames.length, frames } satisfies TurnFramesResponse);
    }
    return ok();
  }

  private cancelRun(run: ThreadRunItem): void {
    this.clearRunTimer(run.runId);
    const locale = this.viewerLocale();
    run.status = run.turnStatus = run.attemptStatus = 'cancelled';
    run.finishedAt = nowShortClock();
    run.deliveryStage = undefined;
    run.streamPreview = undefined;
    run.duration = COMMON_MESSAGES[locale].runCancelled;
  }

  private cancelThreadWork(thread: Thread): void {
    const locale = this.viewerLocale();
    for (const item of thread.items) {
      if (item.type !== 'run' || item.status !== 'running') continue;
      this.cancelRun(item);
      item.summary = tStore(locale, 'evClosedThread', { iid: thread.iid });
    }
    for (const hold of this.state.executionHolds) {
      if (hold.threadId === thread.id && hold.status === 'pending') hold.status = 'invalidated';
    }
  }

  private manifests?: Promise<PreviewPlugin[]>;

  private async previewCatalog() {
    this.manifests ??= loadPreviewPlugins().catch((error) => {
      this.manifests = undefined;
      throw error;
    });
    return (await this.manifests).map((manifest) => ({
      manifest, enabled: !this.state.disabledPreviewPlugins?.includes(manifest.id),
    }));
  }

  readonly previewUrl = (id: string) => staticPreviewUrl(
    this.state.previews?.find((p) => p.id === id && p.user === this.state.viewer),
  );

  private async handleThreadPreviews(thread: Thread, method: string, sub: string[], body: Record<string, unknown>): Promise<VirtualHttpResponse> {
    const { viewer, projects, previews = [] } = this.state;
    const project = projects.find((p) => p.id === thread.projectId) ?? null;
    if (!getThreadAccessHelper(thread, project, viewer, isDemoViewerSiteAdmin(viewer)).canTalk) {
      return err(403, 'Workspace access required');
    }
    const mine = previews.filter((p) => p.threadId === thread.id && p.user === viewer);
    if (!sub.length && method === 'GET') {
      const active = mine.map(({ id, name, plugin }) => ({ id, name, plugin }));
      return ok({ site: 'demo', user: viewer, workspace: thread.id, active });
    }
    if (sub[0] === 'files' && method === 'GET') return ok([plate, ...layoutFiles]);
    if (!sub.length && method === 'POST') {
      const plugin = (await this.previewCatalog()).find((p) => p.enabled && p.manifest.id === body.plugin);
      if (!plugin) return err(403, 'Preview plugin unavailable');
      const id = randomHex(16);
      const name = String(body.name ?? '').trim() || plugin.manifest.name;
      const inputs = (body.inputs ?? {}) as PreviewInputs;
      const files = body.plugin === 'lefdef' ? selectedFiles(inputs) : undefined;
      this.state.previews ??= [];
      this.state.previews.push({ id, name, plugin: plugin.manifest.id, user: viewer, threadId: thread.id, files });
      return this.persistOk({ id });
    }
    if (sub.length === 1 && method === 'DELETE' && mine.some((p) => p.id === sub[0])) {
      this.state.previews = previews.filter((p) => p.id !== sub[0]);
      return this.persistOk({ stopped: true });
    }
    return err(404, 'Preview not found');
  }

  private async handleThreadsRoute(method: string, sub: string[], body: Record<string, unknown>, rawBody: unknown, pathname: string, query: URLSearchParams, headers: Headers): Promise<VirtualHttpResponse> {
    if (method === 'POST' && sub.length === 0) return this.handleCreateThread(body);
    const thread = this.findThread(sub[0]);
    if (!thread) return err(404, 'Thread not found');
    if (sub[1] === 'secret-grants' && method === 'GET') {
      if (thread.status !== 'open') return ok([]);
      return ok((this.state.secrets ?? []).flatMap(({ id, ownerAddress }) =>
        (this.state.secretLeasesBySecret?.[id] ?? []).filter((lease) =>
          lease.threadId === thread.id && lease.status === 'active' && Date.parse(lease.expiresAt) > Date.now()
        ).map(({ id: leaseId, secretName, secretVersion, maxUses, usedCount, expiresAt, postSeq }) => ({
          ...(sameDemoIdentity(ownerAddress, this.state.viewer) ? { leaseId } : {}),
          ownerAddress, secretName, secretVersion, maxUses, usedCount, expiresAt, postSeq,
          homeSite: thread.hostSite, siteId: parseIdentityAddress(ownerAddress).site, allowedSites: [], eligibleSites: [],
        })),
      ));
    }
    if (sub[1] === 'previews') return this.handleThreadPreviews(thread, method, sub.slice(2), body);
    if (sub.length === 1 && method === 'GET') return ok(thread);
    if (sub.length === 1 && method === 'PATCH') {
      if (body.status === 'closed' && thread.status === 'open') this.cancelThreadWork(thread);
      if (body.status === 'open' || body.status === 'closed') thread.status = body.status;
      if ('projectId' in body) {
        const destination = (body.projectId as string) || null;
        if (thread.projectId !== destination) {
          delete thread.plan;
          thread.pinned = false;
          delete thread.pinnedAt;
          delete thread.pinnedBy;
        }
        thread.projectId = destination;
      }
      if (typeof body.title === 'string') thread.title = body.title;
      thread.updatedAt = nowShortClock();
      this.emitSse('thread_updated', { thread }, thread.id);
      return ok(thread);
    }
    if (sub[1] === 'pin') {
      Object.assign(thread, method === 'PUT' ? { pinned: true, pinnedBy: this.state.viewer, pinnedAt: nowShortClock() } : { pinned: false, pinnedBy: undefined, pinnedAt: undefined });
      return this.persistOk(thread);
    }
    if (sub[1] === 'posts' && sub.length === 2 && method === 'GET') {
      const before = query.get('before'), after = query.get('after');
      if (before && after) return err(400, 'Choose either before or after');
      const limit = Math.min(50, Math.max(1, Number(query.get('limit') ?? 50)));
      const posts = thread.items.filter((item): item is ThreadPostItem =>
        item.type === 'post' && (query.get('include_folded') === 'true' || !item.fusedIntoSeq) &&
        (!before || item.seq < Number(before)) && (!after || item.seq > Number(after)));
      return ok(after ? posts.slice(0, limit) : posts.slice(-limit));
    }
    if (sub[1] === 'posts' && sub.length === 2 && method === 'POST') return this.handleCreatePost(thread, body);
    if (sub[1] === 'posts' && sub[2] && sub[3] === 'mention-handled' && method === 'POST') {
      const seq = Number.parseInt(sub[2], 10);
      for (const i of thread.items) if (i.type === 'post' && i.seq === seq && i.unhandledMentionFor) i.unhandledMentionFor = i.unhandledMentionFor.filter((a) => !sameDemoIdentity(a, this.state.viewer));
      return this.persistNoContent();
    }
    if (sub[1] === 'read' && method === 'POST') { for (const i of thread.items) if (i.type === 'post' && i.unreadFor) i.unreadFor = i.unreadFor.filter((a) => !sameDemoIdentity(a, this.state.viewer)); return this.persistNoContent(); }
    if (sub[1] === 'summary-agent' && method === 'PUT') {
      const next = body.summaryAgent !== undefined ? body.summaryAgent : body.agentAddress;
      thread.summaryAgent = (next as string | null) ?? null;
      return this.persistOk(thread);
    }
    if (sub[1] === 'summary' && sub[2] === 'refresh' && method === 'POST') {
      const posts = thread.items.filter((i): i is ThreadPostItem => i.type === 'post'), maxSeq = posts.reduce((m, p) => Math.max(m, p.seq), 0);
      const bullets = posts.slice(-3).map((p) => `- **#${p.seq} (${formatMentionHandle(p.author)})：** ${p.body.replace(/\s+/g, ' ').slice(0, 86)}`).join('\n');
      const resolvedAgent = thread.summaryAgent ?? [...posts].reverse().find((p) => this.state.identities.some((id) => id.kind === 'agent' && !id.archived && sameDemoIdentity(id.address, p.author)))?.author;
      thread.summary = `**最新自动摘要（共 ${posts.length} 帖 · ${resolvedAgent ? `${formatMentionHandle(resolvedAgent)} \`/btw\` 旁路会话复用` : '`/btw` 自动汇总'}）：**\n\n${bullets}`;
      thread.summaryUpdatedAt = nowShortClock(); thread.summaryPostSeq = maxSeq;
      this.emitSse('thread_summary_updated', { threadId: thread.id, summary: thread.summary, summaryPostSeq: maxSeq }, thread.id); return ok(thread);
    }
    if (sub[1] === 'summary' && sub.length === 2 && method === 'PUT') {
      const trimmed = String(body.summary ?? '').trim();
      thread.summary = trimmed; thread.summaryUpdatedAt = trimmed ? nowShortClock() : null; thread.summaryPostSeq = trimmed ? getMaxPostSeq(thread) : 0; return this.persistOk(thread);
    }
    if (sub[1] === 'fuse-drafts' && sub.length === 2 && method === 'POST') {
      const rawSeqs = Array.isArray(body.sourceSeqs) ? body.sourceSeqs.map(Number).filter((n) => Number.isSafeInteger(n) && n >= 1) : [];
      const sourceSeqs = Array.from(new Set(rawSeqs)).sort((a, b) => a - b);
      if (sourceSeqs.length < 2) return err(400, 'Select at least 2 active posts to fuse');
      const posts = thread.items.filter((i): i is ThreadPostItem => i.type === 'post' && sourceSeqs.includes(i.seq) && i.fusedIntoSeq == null);
      if (posts.length !== sourceSeqs.length) return err(409, 'Some selected posts are missing or already fused');
      const srcSet = new Set(sourceSeqs);
      const inReplyTo = posts[0]?.inReplyTo && !srcSet.has(posts[0].inReplyTo) ? posts[0].inReplyTo : null;
      const md = [
        `### Fused Agreement (#${sourceSeqs[0]}-#${sourceSeqs[sourceSeqs.length - 1]})`,
        '',
        '**Discussion Points:**',
        ...posts.map((p) => `- **#${p.seq} (${formatMentionHandle(p.author)}):** ${p.body.replace(/\s+/g, ' ').slice(0, 120)}`),
        '',
        '**Agreed Decisions:**',
        '- Consensus captured in fused agreement',
      ].join('\n');
      const ts = nowShortClock();
      const draft: ThreadFuseDraft = {
        id: `fuse-${randomHex(8)}`, threadId: thread.id, sourceSeqs, inReplyTo,
        status: 'reviewing', round: 1, agentAddress: (body.agentAddress as string | null) ?? thread.summaryAgent ?? null,
        draftMarkdown: md, comments: [], createdBy: this.state.viewer, createdAt: ts, updatedAt: ts,
      };
      thread.fuseDrafts = [draft, ...(thread.fuseDrafts ?? [])];
      this.emitSse('thread_fuse_updated', draft, thread.id);
      return { status: 201, body: draft };
    }
    if (sub[1] === 'fuse-drafts' && sub[2]) {
      const draftId = sub[2];
      const drafts = thread.fuseDrafts ?? [];
      const draft = drafts.find((d) => d.id === draftId);
      if (!draft) return err(404, 'Fuse draft not found');
      if (sub.length === 3 && method === 'PATCH') {
        if (typeof body.draftMarkdown === 'string') draft.draftMarkdown = body.draftMarkdown;
        if (Array.isArray(body.comments)) draft.comments = body.comments as FuseReviewComment[];
        draft.updatedAt = nowShortClock();
        this.emitSse('thread_fuse_updated', draft, thread.id);
        return this.persistOk(draft);
      }
      if (sub.length === 4 && sub[3] === 'discard' && method === 'POST') {
        draft.status = 'discarded';
        thread.fuseDrafts = drafts.filter((d) => d.id !== draftId);
        this.emitSse('thread_fuse_updated', draft, thread.id);
        return this.persistOk(draft);
      }
      if (sub.length === 4 && sub[3] === 'revise' && method === 'POST') {
        const comments = Array.isArray(body.comments) ? (body.comments as FuseReviewComment[]) : [];
        const baseMd = typeof body.draftMarkdown === 'string' ? body.draftMarkdown : draft.draftMarkdown;
        const notes = comments.map((c) => `- [Round ${draft.round + 1} · L${c.lineStart}] ${c.comment}`).join('\n');
        draft.round += 1;
        draft.comments = comments;
        draft.draftMarkdown = notes ? `${baseMd}\n\n${notes}` : baseMd;
        draft.status = 'reviewing';
        draft.updatedAt = nowShortClock();
        this.emitSse('thread_fuse_updated', draft, thread.id);
        return this.persistOk(draft);
      }
      if (sub.length === 4 && sub[3] === 'commit' && method === 'POST') {
        if (thread.status === 'closed') return err(409, 'Thread closed');
        const finalBody = (typeof body.draftMarkdown === 'string' ? body.draftMarkdown : draft.draftMarkdown).trim();
        if (!finalBody) return err(400, 'Fused agreement body cannot be empty');
        const newSeq = getMaxPostSeq(thread) + 1;
        const srcSet = new Set(draft.sourceSeqs);
        for (const item of thread.items) {
          if (item.type === 'post' && srcSet.has(item.seq)) item.fusedIntoSeq = newSeq;
        }
        const agreedPost: ThreadPostItem = {
          type: 'post', id: `msg-${randomHex(6)}`, seq: newSeq, author: this.state.viewer, createdAt: nowShortClock(),
          inReplyTo: draft.inReplyTo ?? null, body: finalBody, mentions: [], attachments: [], triggeredRuns: [],
          fusedSourceSeqs: [...draft.sourceSeqs],
        };
        thread.items.push(agreedPost, { type: 'event', id: `ev-${randomHex(6)}`, createdAt: nowShortClock(), actor: this.state.viewer, action: `Fused ${draft.sourceSeqs.map((s) => `#${s}`).join(', ')} into agreement #${newSeq}` });
        thread.fuseDrafts = drafts.filter((d) => d.id !== draftId);
        draft.status = 'committed';
        draft.committedPostSeq = newSeq;
        this.emitSse('thread_fuse_updated', draft, thread.id);
        this.emitSse('post_created', { threadId: thread.id, seq: newSeq }, thread.id);
        return this.persistOk(thread);
      }
    }
    if (sub[1] === 'invitations') {
      const list = (this.state.invitations ??= []);
      if (sub.length === 2 && method === 'GET') {
        return ok({ invitations: list.filter((i) => i.threadId === thread.id) });
      }
      if (sub.length === 2 && method === 'POST') {
        const disclosed = Boolean(body.discloseHistoryConfirmed ?? body.confirmFullHistoryDisclosure);
        if (!disclosed) return err(400, 'Full history disclosure confirmation required');
        const createdAt = nowIso();
        const invitation: ThreadInvitation = {
          id: `inv-${randomHex(8)}`,
          homeSite: thread.hostSite,
          threadId: thread.id,
          threadTitle: thread.title,
          inviterAddress: this.state.viewer,
          inviteeAddress: String(body.invitee ?? body.inviteeAddress ?? ''),
          role: (body.role as ThreadRole) ?? 'talk',
          status: 'pending',
          createdAt,
          updatedAt: createdAt,
        };
        list.unshift(invitation);
        this.emitSse('invitation_created', { invitation, thread }, thread.id);
        return this.persistOk({ invitation, thread });
      }
      if (sub[2] && sub[3] === 'decide' && method === 'POST') {
        const inv = list.find((i) => i.id === sub[2] && i.threadId === thread.id);
        if (!inv) return err(404, 'Invitation not found');
        const accept = body.decision === 'accept';
        inv.status = accept ? 'accepted' : 'declined';
        inv.updatedAt = nowIso();
        if (accept && !thread.participants.some((p) => sameDemoIdentity(p.address, inv.inviteeAddress))) {
          thread.participants.push({ address: inv.inviteeAddress, subscribed: true, role: inv.role, membershipId: `mem-${randomHex(8)}` });
        }
        this.emitSse('invitation_updated', { invitation: inv, thread }, thread.id);
        return this.persistOk({ invitation: inv, thread });
      }
      if (sub[2] && sub.length === 3 && method === 'DELETE') {
        const inv = list.find((i) => i.id === sub[2] && i.threadId === thread.id);
        if (inv) { inv.status = 'withdrawn'; inv.updatedAt = nowIso(); this.emitSse('invitation_updated', { invitation: inv, thread }, thread.id); }
        return this.persistNoContent();
      }
    }
    if (sub[1] === 'participants' && sub[2]) {
      if (method === 'PUT') {
        const tp = body.triggerPolicy ? (normalizeTriggerPolicy(String(body.triggerPolicy)) as AgentTriggerPolicy) : undefined;
        const role = body.role ? (String(body.role) as ThreadRole) : undefined;
        const idx = thread.participants.findIndex((p) => sameDemoIdentity(p.address, sub[2]));
        const subscribed = typeof body.subscribed === 'boolean' ? body.subscribed : thread.participants[idx]?.subscribed ?? false;
        if (idx >= 0) thread.participants[idx] = { ...thread.participants[idx]!, subscribed, ...(tp ? { triggerPolicy: tp } : {}), ...(role ? { role } : {}) };
        else thread.participants.push({ address: sub[2], subscribed, ...(tp ? { triggerPolicy: tp } : {}), ...(role ? { role } : {}) });
      } else if (method === 'DELETE') thread.participants = thread.participants.filter((p) => !sameDemoIdentity(p.address, sub[2]));
      return this.persistOk(thread);
    }
    if (sub[1] === 'runs' && sub[2] && sub[3] && method === 'POST') {
      const run = this.findRun(thread, sub[2]); if (!run) return err(404, 'Run not found');
      if (sub[3] === 'steer') {
        const instruction = String(body.instruction ?? '').trim();
        if (instruction) {
          this.runSteers.set(run.runId, [...(this.runSteers.get(run.runId) ?? []), instruction]); run.streamPreview = `已接收实时引导：${instruction}`;
          run.events.push({ id: `ev-steer-${randomHex(4)}`, time: nowShortClock(), kind: 'response', status: 'done', label: 'steer_directive', detail: `${formatMentionHandle(this.state.viewer)}：${instruction}` });
          if (!this.runTimers.has(run.runId)) this.scheduleSimulatedAgentRun(thread.id, run.runId, run.agent, run.triggeredBySeq, instruction);
        }
        return this.persistOk();
      }
      if (sub[3] === 'cancel') { this.cancelRun(run); this.emitSse('run_updated', { threadId: thread.id, runId: run.runId, status: 'cancelled', streamPreview: null }, thread.id); return ok(); }
      if (sub[3] === 'reconcile') { this.clearRunTimer(run.runId); run.status = (body.outcome as ThreadRunItem['status']) || 'completed'; run.deliveryStage = undefined; if (typeof body.summary === 'string' && body.summary.trim()) run.summary = body.summary.trim(); return this.persistOk(); }
    }
    if (sub[1] === 'files' && method === 'GET') {
      const verified = this.verifyAndConsumeGrant('aigis', 'GET', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      const files = this.state.filesByThread[thread.id] ?? [];
      for (const file of files) {
        if (!file.etag) {
          const bytes = this.binaryWorkspaceFiles.get(`${thread.id}\0${file.path}`) ?? utf8Encoder.encode(file.content);
          file.etag = `"${await sha256HexBytes(bytes)}"`;
        }
        if (file.sizeBytes === undefined) {
          const bytes = this.binaryWorkspaceFiles.get(`${thread.id}\0${file.path}`) ?? utf8Encoder.encode(file.content);
          file.sizeBytes = bytes.byteLength;
        }
      }
      if (sub.length === 2) {
        return ok({
          files: files.map((file) => ({
            path: file.path,
            sizeBytes: file.sizeBytes ?? utf8Encoder.encode(file.content).byteLength,
            isBinary: Boolean(file.isBinary),
            tooLarge: Boolean(file.tooLarge),
            updatedAt: file.updatedAt,
            etag: file.etag,
          })),
          folders: this.state.foldersByThread[thread.id] ?? [],
        });
      }
      const filePath = sub.slice(2).join('/');
      const file = files.find((f) => f.path === filePath);
      if (!file) return err(404, 'File not found');
      const rawBytes = this.binaryWorkspaceFiles.get(`${thread.id}\0${file.path}`) ?? utf8Encoder.encode(file.content);
      if (wantsOctetStreamDownload(headers)) {
        const name = file.path.split('/').pop() || 'file.bin';
        return {
          status: 200,
          rawBody: rawBytes,
          headers: {
            'Content-Type': 'application/octet-stream',
            ETag: file.etag ?? '',
            'Content-Disposition': `attachment; filename="${name}"`,
          },
        };
      }
      if (file.isBinary) return err(400, 'File is binary; download with Accept: application/octet-stream');
      if (file.tooLarge || rawBytes.byteLength > DEMO_MAX_TEXT_BYTES) {
        return err(413, 'File exceeds text editor limit; download with Accept: application/octet-stream');
      }
      return {
        status: 200,
        headers: file.etag ? { ETag: file.etag } : undefined,
        body: {
          path: file.path,
          content: file.content,
          sizeBytes: rawBytes.byteLength,
          isBinary: false,
          tooLarge: false,
          updatedAt: file.updatedAt,
          etag: file.etag,
        },
      };
    }
    if (sub[1] === 'files' && sub[2] && method === 'PUT') {
      const verified = this.verifyAndConsumeGrant('aigis', 'PUT', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      if (!isOctetStreamContentType(headers)) {
        return err(415, 'Unsupported Media Type: workspace PUT accepts application/octet-stream only');
      }
      const ifNoneMatch = headers.get('If-None-Match')?.trim();
      const ifMatch = headers.get('If-Match')?.trim();
      if (ifNoneMatch !== '*' || Boolean(ifMatch)) {
        return err(400, 'Create-only workspace upload requires If-None-Match: * and must not send If-Match');
      }
      const filePath = validateWorkspaceUploadPath(sub.slice(2).join('/'));
      if (!filePath) return err(400, 'Invalid workspace path');
      const files = this.state.filesByThread[thread.id] ?? [];
      if (files.some((file) => file.path === filePath)) {
        return err(409, 'File already exists');
      }
      const bytes = await rawBodyToBytes(rawBody);
      const sha256 = await sha256HexBytes(bytes);
      const intent = verified.grant?.intent;
      if (intent && typeof intent.size_bytes === 'number' && intent.size_bytes !== bytes.byteLength) {
        return err(409, 'Uploaded byte length does not match grant intent');
      }
      if (intent && typeof intent.sha256 === 'string' && intent.sha256.toLowerCase() !== sha256) {
        return err(409, 'Uploaded SHA-256 digest does not match grant intent');
      }
      const etag = `"${sha256}"`;
      const tooLarge = bytes.byteLength > DEMO_MAX_TEXT_BYTES;
      let isBinary = bytes.includes(0);
      let textContent = '';
      if (!isBinary && !tooLarge) {
        try {
          textContent = utf8Decoder.decode(bytes);
        } catch {
          isBinary = true;
        }
      }
      const updatedAt = nowShortClock();
      const createdFile: WorkspaceFile = {
        path: filePath,
        content: isBinary || tooLarge ? '' : textContent,
        sizeBytes: bytes.byteLength,
        isBinary,
        tooLarge,
        contentLoaded: !isBinary && !tooLarge,
        updatedAt,
        etag,
      };
      if (isBinary || tooLarge) {
        this.binaryWorkspaceFiles.set(`${thread.id}\0${filePath}`, bytes);
      }
      this.state.filesByThread[thread.id] = [...files, createdFile];
      this.persist();
      return {
        status: 201,
        headers: { ETag: etag },
        body: {
          path: filePath,
          size_bytes: bytes.byteLength,
          etag,
          is_binary: isBinary,
          too_large: tooLarge,
          updated_at: updatedAt,
        },
      };
    }
    if (sub[1] === 'folders' && method === 'POST') {
      const verified = this.verifyAndConsumeGrant('aigis', 'POST', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      const folderPath = String(body.path ?? '').trim(), cur = this.state.foldersByThread[thread.id] ?? [];
      if (folderPath && !cur.includes(folderPath)) this.state.foldersByThread[thread.id] = [...cur, folderPath].sort();
      return this.persistOk({ path: folderPath });
    }
    if (sub[1] === 'files-rename' && method === 'POST') {
      const verified = this.verifyAndConsumeGrant('aigis', 'POST', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      const fromPath = String(body.from ?? ''), toPath = String(body.to ?? '');
      this.state.filesByThread[thread.id] = (this.state.filesByThread[thread.id] ?? []).map((f) => f.path === fromPath ? { ...f, path: toPath } : f.path.startsWith(`${fromPath}/`) ? { ...f, path: `${toPath}${f.path.slice(fromPath.length)}` } : f);
      this.state.foldersByThread[thread.id] = (this.state.foldersByThread[thread.id] ?? []).map((path) => path === fromPath ? toPath : path.startsWith(`${fromPath}/`) ? `${toPath}${path.slice(fromPath.length)}` : path);
      return this.persistOk();
    }
    if (sub[1] === 'files' && sub.length >= 3 && method === 'DELETE') {
      const verified = this.verifyAndConsumeGrant('aigis', 'DELETE', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      const targetPath = sub.slice(2).join('/');
      this.state.filesByThread[thread.id] = (this.state.filesByThread[thread.id] ?? []).filter((f) => f.path !== targetPath && !f.path.startsWith(`${targetPath}/`));
      this.state.foldersByThread[thread.id] = (this.state.foldersByThread[thread.id] ?? []).filter((path) => path !== targetPath && !path.startsWith(`${targetPath}/`));
      return this.persistNoContent();
    }
    if (sub[1] === 'files' && sub.length === 2 && method === 'DELETE') {
      const verified = this.verifyAndConsumeGrant('aigis', 'DELETE', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      const paths = Array.isArray(body.paths) ? body.paths.map(String) : [];
      this.state.filesByThread[thread.id] = (this.state.filesByThread[thread.id] ?? []).filter((f) => !paths.some((p) => f.path === p || f.path.startsWith(`${p}/`)));
      this.state.foldersByThread[thread.id] = (this.state.foldersByThread[thread.id] ?? []).filter((path) => !paths.some((p) => path === p || path.startsWith(`${p}/`)));
      return this.persistNoContent();
    }
    if (sub[1] === 'repositories') {
      this.state.threadRepositoriesByThread ??= {};
      const list = this.state.threadRepositoriesByThread[thread.id] ?? [];
      if (method === 'GET' && sub.length === 2) return ok(list);
      if (method === 'POST' && sub.length === 2) {
        const repoUrl = String(body.repoUrl ?? '').trim();
        if (!repoUrl) return err(400, 'repoUrl is required');
        const dir = String(body.dir ?? '').trim() || repoUrl.replace(/\/+$/, '').split('/').pop()?.replace(/\.git$/i, '') || 'repo';
        if (list.some((r) => r.dir.toLowerCase() === dir.toLowerCase())) return err(409, `Repository '${dir}' already exists`);
        const auth = (body.auth as 'none' | 'token' | 'password' | 'sshKey') ?? 'none';
        const accessMode = auth === 'none' ? 'readOnly' : ((body.accessMode as 'readOnly' | 'push') ?? 'readOnly');
        const autoClone = body.autoClone !== false;
        const baseRef = String(body.baseRef ?? '').trim();
        const created = {
          dir, repoUrl, baseRef, resolvedRef: baseRef || 'main', headCommit: autoClone ? randomHex(7) : null,
          shallow: body.shallow !== false, auth, hasCredential: auth !== 'none', credentialHealthy: true,
          ownerAddress: this.state.viewer, isCredentialOwner: true, accessMode,
          allowForcePush: accessMode === 'push' && body.allowForcePush === true, autoClone,
          cloneStatus: autoClone ? ('cloned' as const) : ('registered' as const), lastError: null, updatedAt: Date.now(),
          username: String(body.username ?? ''), secretId: (body.secretId as string | null) ?? null,
        };
        this.state.threadRepositoriesByThread[thread.id] = [...list, created].sort((a, b) => a.dir.localeCompare(b.dir));
        this.recordDemoCloneHistory(created);
        if (autoClone) this.materializeDemoRepoFiles(thread.id, created.dir, created.resolvedRef ?? 'main', created.headCommit ?? randomHex(7));
        this.emitSse('thread_repositories_updated', { threadId: thread.id, workspaceId: thread.id }, thread.id);
        return this.persistOk(created);
      }
      if (sub[2]) {
        const dir = sub[2];
        const idx = list.findIndex((r) => r.dir.toLowerCase() === dir.toLowerCase());
        if (idx === -1) return err(404, 'Repository not found');
        const current = list[idx]!;
        if (sub.length === 3 && method === 'PATCH') {
          const nextAuth = (body.auth as typeof current.auth | undefined) ?? current.auth;
          const nextAccess = nextAuth === 'none' ? 'readOnly' : ((body.accessMode as typeof current.accessMode | undefined) ?? current.accessMode);
          const updated = {
            ...current,
            ...(typeof body.repoUrl === 'string' ? { repoUrl: body.repoUrl.trim() } : {}),
            ...(typeof body.baseRef === 'string' ? { baseRef: body.baseRef.trim() } : {}),
            ...(typeof body.shallow === 'boolean' ? { shallow: body.shallow } : {}),
            ...(typeof body.autoClone === 'boolean' ? { autoClone: body.autoClone } : {}),
            auth: nextAuth,
            hasCredential: nextAuth !== 'none',
            accessMode: nextAccess,
            allowForcePush: nextAccess === 'push' && (typeof body.allowForcePush === 'boolean' ? body.allowForcePush : current.allowForcePush),
            ...(typeof body.username === 'string' ? { username: body.username } : {}),
            ...(body.secretId !== undefined ? { secretId: body.secretId as string | null } : {}),
            updatedAt: Date.now(),
          };
          list[idx] = updated;
          this.recordDemoCloneHistory(updated);
          this.emitSse('thread_repositories_updated', { threadId: thread.id, workspaceId: thread.id }, thread.id);
          return this.persistOk(updated);
        }
        if (sub.length === 3 && method === 'DELETE') {
          this.state.threadRepositoriesByThread[thread.id] = list.filter((r) => r.dir.toLowerCase() !== dir.toLowerCase());
          this.emitSse('thread_repositories_updated', { threadId: thread.id, workspaceId: thread.id }, thread.id);
          return this.persistOk({ deleted: true });
        }
        if (sub[3] === 'clone' && method === 'POST') {
          const commit = randomHex(7);
          const updated = { ...current, cloneStatus: 'cloned' as const, headCommit: commit, resolvedRef: current.baseRef || 'main', lastError: null, updatedAt: Date.now() };
          list[idx] = updated;
          this.materializeDemoRepoFiles(thread.id, updated.dir, updated.resolvedRef, commit);
          this.emitSse('thread_repositories_updated', { threadId: thread.id, workspaceId: thread.id }, thread.id);
          return this.persistOk(updated);
        }
        if (sub[3] === 'fetch' && method === 'POST') {
          const commit = current.headCommit ?? randomHex(7);
          list[idx] = { ...current, headCommit: commit, shallow: body.unshallow === true ? false : current.shallow, updatedAt: Date.now() };
          this.emitSse('thread_repositories_updated', { threadId: thread.id, workspaceId: thread.id }, thread.id);
          return this.persistOk({ dir: current.dir, headCommit: commit, shallow: list[idx]!.shallow });
        }
      }
    }
    if (sub[1] === 'git' && sub[2] === 'status' && method === 'GET') {
      const verified = this.verifyAndConsumeGrant('aigis', 'GET', pathname, query, thread.id, headers);
      if (verified.error) return verified.error;
      return ok(this.state.gitByThread[thread.id] ?? ({ isGitRepo: false, branch: '', commit: '', headFiles: {}, repos: [] } satisfies WorkspaceGitRepo));
    }
    return ok();
  }

  private handleGateAndSharesRoute(method: string, segments: string[], body: Record<string, unknown>, query: URLSearchParams): VirtualHttpResponse {
    if (segments[0] === 'gate') {
      if (segments[1] === 'holds' && segments.length === 2 && method === 'GET') {
        const status = query.get('status');
        return ok(this.state.executionHolds.filter((hold) => !status || hold.status === status));
      }
      if (segments[1] === 'holds' && segments[2] && segments[3] === 'decision' && method === 'POST') {
        return this.handleHoldDecision(segments[2], body as unknown as HoldDecisionRequest);
      }
      if (segments[1] === 'policy' && method === 'PATCH') {
        if (typeof body.gateCrossHarness === 'boolean') this.state.executionGatePolicy.gateCrossHarness = body.gateCrossHarness;
        if (body.defaultUnmatchedAction === 'allow' || body.defaultUnmatchedAction === 'hold' || body.defaultUnmatchedAction === 'deny') {
          this.state.executionGatePolicy.defaultUnmatchedAction = body.defaultUnmatchedAction;
        }
        this.state.executionGatePolicy.policyVersion = (this.state.executionGatePolicy.policyVersion ?? 1) + 1;
        this.emitSse('gate_policy_updated', this.state.executionGatePolicy);
        return this.persistOk(this.state.executionGatePolicy);
      }
    }
    if (segments[0] === 'resources' && segments[1] === 'shares') {
      if (method === 'POST' && segments.length === 2) {
        const created: ResourceShare = { id: `share-${randomHex(6)}`, resourceAddress: String(body.resourceAddress ?? ''), grantorAddress: this.state.viewer, granteeAddress: String(body.granteeAddress ?? ''), policy: '1w', active: true, createdAt: nowIso(), updatedAt: nowIso() };
        this.state.resourceShares.push(created); return this.persistOk(created);
      }
      if (segments[2] === 'policy' && method === 'PUT') return this.persistOk(this.upsertResourceShare(String(body.resourceAddress ?? ''), String(body.granteeAddress ?? ''), (body.policy as ResourceSharePolicy) ?? 'always_ask'));
      if (segments[2] && method === 'DELETE') { this.state.resourceShares = this.state.resourceShares.filter((s) => s.id !== segments[2]); return this.persistNoContent(); }
    }
    return ok();
  }

  private upsertResourceShare(resourceAddress: string, granteeAddress: string, policy: ResourceSharePolicy): ResourceShare {
    const days = { '1d': 1, '1w': 7, '1m': 30, '3m': 90, '1y': 365, always_ask: 0, permanent: 0 }[policy];
    const expiresAt = days ? new Date(Date.now() + days * 86_400_000).toISOString() : undefined;
    let matched = this.state.resourceShares.find((s) => sameDemoIdentity(s.resourceAddress, resourceAddress) && sameDemoIdentity(s.granteeAddress, granteeAddress));
    if (matched) { matched.policy = policy; matched.expiresAt = expiresAt; matched.active = policy !== 'always_ask'; matched.updatedAt = nowIso(); return matched; }
    matched = { id: `share-${randomHex(6)}`, resourceAddress, grantorAddress: this.state.viewer, granteeAddress, policy, expiresAt, active: policy !== 'always_ask', createdAt: nowIso(), updatedAt: nowIso() };
    this.state.resourceShares.push(matched); return matched;
  }

  private async handleStudioRoute(method: string, sub: string[], body: Record<string, unknown>): Promise<VirtualHttpResponse> {
    if (sub[0] === 'previews') {
      const admin = isDemoViewerSiteAdmin(this.state.viewer);
      const plugins = await this.previewCatalog();
      if (method === 'GET' && sub.length === 1) {
        return ok({ installed: true, plugins: plugins.filter((p) => admin || p.enabled) });
      }
      if (!admin) return err(403, 'Site admin required');
      const id = sub[1];
      if (method !== 'PUT' || !id || !plugins.some((p) => p.manifest.id === id)) return err(404, 'Unknown plugin');
      if (typeof body.enabled !== 'boolean') return err(400, 'Expected enabled flag');
      const disabled = new Set(this.state.disabledPreviewPlugins);
      if (body.enabled) disabled.delete(id);
      else {
        disabled.add(id);
        this.state.previews = this.state.previews?.filter((p) => p.plugin !== id);
      }
      this.state.disabledPreviewPlugins = [...disabled];
      return this.persistOk();
    }
    if (method === 'GET' && sub.length === 1 && sub[0] === 'bootstrap') {
      if (this.state.authMode.kind === 'unmapped') return err(401, 'OIDC subject is not mapped to a local Chobits handle', { code: 'unmapped_user', issuer: this.state.authMode.issuer, subject: this.state.authMode.subject });
      return ok(this.buildBootstrap());
    }
    if (method === 'POST' && sub.length === 1 && sub[0] === 'grants') {
      if (this.state.authMode.kind === 'unmapped') return err(401, 'OIDC subject is not mapped to a local Chobits handle', { code: 'unmapped_user', issuer: this.state.authMode.issuer, subject: this.state.authMode.subject });
      return this.handleMintGrant(body);
    }
    if (sub[0] === 'workers' && method === 'GET') return ok(this.state.workerResources);
    if (sub[0] === 'predict' && sub[1] === 'complete' && method === 'POST') return this.handleWordPredictComplete(body);
    if (sub[0] === 'agents') {
      if (method === 'POST' && sub.length === 1) return this.handleSpawnAgent({ ...body, originThreadId: body.threadId } as unknown as SpawnAgentInput);
      if (sub[1] && sub.length === 2 && method === 'PATCH') return this.handleUpdateAgent(sub[1], body as unknown as UpdateAgentInput);
      if (sub[1] && sub.length === 2 && method === 'DELETE') {
        const idx = this.state.identities.findIndex((id) => id.kind === 'agent' && sameDemoIdentity(id.address, sub[1]));
        if (idx === -1) return err(404, 'Agent not found');
        const [removed] = this.state.identities.splice(idx, 1);
        this.emitSse('agent_deleted', { agentAddress: removed!.address });
        return this.persistOk({ deleted: true, address: removed!.address });
      }
      if (sub[1] && sub[2] === 'archive' && method === 'POST') {
        const agent = this.findIdentity(sub[1]); if (!agent) return err(404, 'Agent not found');
        Object.assign(agent, { status: 'archived', archived: true, archivedAt: nowIso() }); return this.persistOk(agent);
      }
      if (sub[1] && sub[2] === 'unarchive' && method === 'POST') {
        const agent = this.findIdentity(sub[1]); if (!agent) return err(404, 'Agent not found');
        Object.assign(agent, { status: 'idle', archived: false, archivedAt: undefined });
        this.emitSse('agent_unarchived', { agent });
        return this.persistOk(agent);
      }
    }
    if (sub[0] === 'worker-accounts') return sub[1] === 'login-sessions' ? this.handleWorkerLoginRoute(method, sub.slice(2), body) : this.handleWorkerAccountsRoute(method, sub.slice(1), body);
    if (sub[0] === 'teams') return this.handleTeamsRoute(method, sub.slice(1), body);
    return ok();
  }

  private personaPredictKey(viewer: string): string { const p = parseIdentityAddress(viewer); return `${p.name.toLowerCase()}@${p.site.toLowerCase()}`; }

  private async handleWordPredictComplete(body: Record<string, unknown>): Promise<VirtualHttpResponse> {
    const viewer = this.state.viewer;
    return ok(await this.predictRuntime.complete(
      this.personaPredictKey(viewer), typeof body.before === 'string' ? body.before : '', typeof body.prefix === 'string' ? body.prefix : '',
      () => this.state.threads.flatMap((th) => th.items.filter((i): i is ThreadPostItem => i.type === 'post' && sameDemoIdentity(i.author, viewer)).map((i) => i.body)),
    ));
  }

  private recordDemoCloneHistory(entry: {
    repoUrl: string; dir: string; baseRef: string; shallow: boolean;
    auth: 'none' | 'token' | 'password' | 'sshKey'; username?: string; secretId?: string | null;
    accessMode: 'readOnly' | 'push'; allowForcePush: boolean;
  }): void {
    this.state.gitCloneHistoryByViewer ??= {};
    const viewer = this.state.viewer;
    const prev = this.state.gitCloneHistoryByViewer[viewer] ?? [];
    const existing = prev.find((h) => h.repoUrl === entry.repoUrl);
    const next = {
      repoUrl: entry.repoUrl,
      dir: entry.dir,
      baseRef: entry.baseRef,
      shallow: entry.shallow,
      auth: entry.auth,
      username: entry.username ?? '',
      secretId: entry.secretId ?? null,
      secretMissing: false,
      accessMode: entry.accessMode,
      allowForcePush: entry.allowForcePush,
      useCount: (existing?.useCount ?? 0) + 1,
      lastUsedAt: Date.now(),
    };
    this.state.gitCloneHistoryByViewer[viewer] = [next, ...prev.filter((h) => h.repoUrl !== entry.repoUrl)].slice(0, 50);
  }

  private materializeDemoRepoFiles(threadId: string, dir: string, branch: string, commit: string): void {
    const readmePath = `${dir}/README.md`;
    const readmeContent = `# ${dir}\n\nCloned on branch \`${branch}\` (${commit}).\n`;
    const files = this.state.filesByThread[threadId] ?? [];
    if (!files.some((f) => f.path === readmePath)) {
      files.push({
        path: readmePath,
        content: readmeContent,
        sizeBytes: utf8Encoder.encode(readmeContent).byteLength,
        contentLoaded: true,
        updatedAt: nowShortClock(),
      });
      this.state.filesByThread[threadId] = files;
    }
    const folders = this.state.foldersByThread[threadId] ?? [];
    if (!folders.includes(dir)) {
      this.state.foldersByThread[threadId] = [...folders, dir].sort();
    }
    const git = this.state.gitByThread[threadId] ?? { isGitRepo: false, branch: '', commit: '', headFiles: {}, repos: [] };
    const repos = [...(git.repos ?? [])];
    if (!repos.some((r) => r.root.toLowerCase() === dir.toLowerCase())) {
      repos.push({
        root: dir,
        branch,
        commit,
        upstream: `origin/${branch}`,
        ahead: 0,
        behind: 0,
        headFiles: { 'README.md': readmeContent },
      });
    }
    this.state.gitByThread[threadId] = { ...git, repos };
  }

  private handleCreateThread(body: Record<string, unknown>): VirtualHttpResponse {
    if (Array.isArray(body.attachRefs) && body.attachRefs.length > 0) return err(400, 'attachRefs is retired; send structured attachments');
    if (Array.isArray(body.attach_refs) && body.attach_refs.length > 0) return err(400, 'attach_refs is retired; send structured attachments');
    const prompt = String(body.prompt ?? '').trim(), rawTitle = String(body.title ?? '').trim(), title = rawTitle || prompt.slice(0, 64) || '新建演示话题';
    const spawnedAgent = body.spawnAgent && typeof body.spawnAgent === 'object' ? (this.handleSpawnAgent(body.spawnAgent as SpawnAgentInput).body as Identity | undefined) : undefined;
    const nextIid = this.state.threads.reduce((m, t) => Math.max(m, t.iid), 58) + 1, threadId = `th-${nextIid}`, createdAt = nowShortClock();
    const mentions = prompt ? extractMentions(prompt, this.state.identities) : [];
    if (spawnedAgent && !mentions.includes(spawnedAgent.address)) mentions.push(spawnedAgent.address);
    const participants: Thread['participants'] = [{ address: this.state.viewer, subscribed: true }];
    for (const m of mentions) {
      if (sameDemoIdentity(m, this.state.viewer)) continue;
      const id = this.findIdentity(m);
      if (id) participants.push({ address: id.address, subscribed: true, ...(id.kind === 'agent' ? { triggerPolicy: 'mention' as const } : {}) });
    }
    const attachments = Array.isArray(body.attachments) ? body.attachments.map(normalizeAttachmentFromWire) : [];
    const firstPost: ThreadPostItem | null = prompt || attachments.length
      ? { type: 'post', id: `msg-${nextIid}-01`, seq: 1, author: this.state.viewer, createdAt, inReplyTo: null, body: prompt, mentions, attachments, triggeredRuns: [] }
      : null;
    const thread: Thread = {
      id: threadId, iid: nextIid, projectId: (body.projectId as string | null) ?? null, hostSite: parseIdentityAddress(this.state.viewer).site || 'laptop',
      title, status: 'open', starter: this.state.viewer, createdAt, updatedAt: createdAt,
      summaryAgent: (body.summaryAgent as string | null) ?? null, summary: '', summaryUpdatedAt: null, participants, items: firstPost ? [firstPost] : [],
    };
    const readme = `# ${title}\n\n由 @${this.state.viewer} 在 Chobits Studio 交互演示中创建。\n`;
    const files: WorkspaceFile[] = [{ path: 'README.md', content: readme, sizeBytes: utf8Encoder.encode(readme).byteLength, contentLoaded: true, updatedAt: createdAt }];
    const git: WorkspaceGitRepo = { isGitRepo: false, branch: '', commit: '', headFiles: {}, repos: [] };
    if (spawnedAgent) {
      spawnedAgent.originThreadId = threadId;
      spawnedAgent.originThreadIid = nextIid;
      spawnedAgent.originThreadTitle = title;
    }
    if (body.draftId) {
      const viewer = this.state.viewer;
      this.state.userThreadDraftsByViewer[viewer] = (this.state.userThreadDraftsByViewer[viewer] ?? []).filter((d) => d.id !== body.draftId || d.version !== body.draftVersion);
    }
    this.state.threads.unshift(thread); this.state.filesByThread[threadId] = files; this.state.foldersByThread[threadId] = []; this.state.gitByThread[threadId] = git;
    if (Array.isArray(body.repositories) && body.repositories.length > 0) {
      this.state.threadRepositoriesByThread ??= {};
      const registered = [];
      for (const raw of body.repositories as Record<string, unknown>[]) {
        const repoUrl = String(raw.repoUrl ?? '').trim();
        if (!repoUrl) continue;
        const dir = String(raw.dir ?? '').trim() || repoUrl.replace(/\/+$/, '').split('/').pop()?.replace(/\.git$/i, '') || 'repo';
        const auth = (raw.auth as 'none' | 'token' | 'password' | 'sshKey') ?? 'none';
        const accessMode = auth === 'none' ? 'readOnly' : ((raw.accessMode as 'readOnly' | 'push') ?? 'readOnly');
        const autoClone = raw.autoClone !== false;
        const baseRef = String(raw.baseRef ?? '').trim();
        const commit = autoClone ? randomHex(7) : null;
        const entry = {
          dir, repoUrl, baseRef, resolvedRef: baseRef || 'main', headCommit: commit,
          shallow: raw.shallow !== false, auth, hasCredential: auth !== 'none', credentialHealthy: true,
          ownerAddress: this.state.viewer, isCredentialOwner: true, accessMode,
          allowForcePush: accessMode === 'push' && raw.allowForcePush === true, autoClone,
          cloneStatus: autoClone ? ('cloned' as const) : ('registered' as const), lastError: null, updatedAt: Date.now(),
          username: String(raw.username ?? ''), secretId: (raw.secretId as string | null) ?? null,
        };
        registered.push(entry);
        this.recordDemoCloneHistory(entry);
        if (autoClone) this.materializeDemoRepoFiles(threadId, entry.dir, entry.resolvedRef, commit!);
      }
      this.state.threadRepositoriesByThread[threadId] = registered;
    }
    if (firstPost) {
      this.bindDemoSecretGrants(thread, firstPost.seq, body.secretLeaseIds);
      for (const m of mentions) {
        const id = this.findIdentity(m);
        if (id?.kind === 'agent') { const run = this.createRunningItem(thread, id.address, 1); firstPost.triggeredRuns.push(run.runId); thread.items.push(run); this.scheduleSimulatedAgentRun(threadId, run.runId, id.address, 1, firstPost.body); }
      }
      const pk = this.personaPredictKey(this.state.viewer);
      this.predictRuntime.observeIfHydrated(pk, firstPost.body);
      if (rawTitle && rawTitle !== firstPost.body) this.predictRuntime.observeIfHydrated(pk, rawTitle);
    }
    return this.persistOk({ thread, files, git });
  }

  private handleCreatePost(thread: Thread, body: Record<string, unknown>): VirtualHttpResponse {
    if (thread.status === 'closed') return err(409, 'Thread closed');
    if (Array.isArray(body.attachRefs) && body.attachRefs.length > 0) return err(400, 'attachRefs is retired; send structured attachments');
    if (Array.isArray(body.attach_refs) && body.attach_refs.length > 0) return err(400, 'attach_refs is retired; send structured attachments');
    const postBody = String(body.body ?? '').trim(), attachments = Array.isArray(body.attachments) ? body.attachments.map(normalizeAttachmentFromWire) : [];
    const skippedMap: Record<string, boolean> = {};
    if (Array.isArray(body.skippedTargets)) for (const s of body.skippedTargets) skippedMap[String(s)] = true;
    const inReplyTo = typeof body.inReplyTo === 'number' ? body.inReplyTo : null;
    const plan = computeWakePlan(thread, postBody, this.state.viewer, this.state.identities, skippedMap, parentAuthor(thread, inReplyTo));
    const silent = body.silent === true;
    const nextSeq = getMaxPostSeq(thread) + 1, createdAt = nowShortClock();
    const newPost: ThreadPostItem = {
      type: 'post', id: `msg-${randomHex(6)}`, seq: nextSeq, author: this.state.viewer, createdAt,
      inReplyTo, body: postBody, mentions: plan.mentions, attachments, triggeredRuns: [],
      unreadFor: silent ? [] : plan.humans.filter((h) => !h.skipped).map((h) => h.address),
      unhandledMentionFor: silent ? [] : plan.humans.filter((h) => !h.skipped && h.reason === 'mention').map((h) => h.address),
    };
    if (!thread.participants.some((p) => sameDemoIdentity(p.address, this.state.viewer))) thread.participants.push({ address: this.state.viewer, subscribed: true, role: 'talk' });
    const createdRuns: ThreadRunItem[] = [], createdHolds: ExecutionGateHold[] = [];
    for (const wakeAgent of plan.agents) {
      if (silent || wakeAgent.skipped) continue;
      const agent = this.findIdentity(wakeAgent.address); if (!agent || agent.kind !== 'agent') continue;
      if (!thread.participants.some((p) => sameDemoIdentity(p.address, agent.address))) continue;
      const gateCheck = this.shouldHoldAgentWake(this.state.viewer, agent);
      if (gateCheck.hold) {
        const worker = this.state.workerResources.find((w) => w.address === agent.workerAddress);
        const hold = this.createHold({
          idPrefix: `hold-${thread.iid}`,
          homeSite: thread.hostSite,
          threadId: thread.id,
          triggerPostSeq: nextSeq,
          targetMembershipId: `mem-${randomHex(8)}`,
          requesterAddress: this.state.viewer,
          requesterHarness: 'studio',
          requesterSite: parseIdentityAddress(this.state.viewer).site || 'laptop',
          targetAddress: worker?.address ?? agent.address,
          targetHarness: agent.harness ?? 'omp',
          targetSite: agent.site,
          payloadPreview: postBody.slice(0, 240),
          attachmentPaths: attachments.map((a) => a.path),
          reason: gateCheck.reason,
          createdAt,
          approvers: worker?.owners.length ? worker.owners : [this.state.viewer],
        });
        this.state.executionHolds.push(hold); createdHolds.push(hold);
      } else { const run = this.createRunningItem(thread, agent.address, nextSeq); newPost.triggeredRuns.push(run.runId); createdRuns.push(run); }
    }
    this.bindDemoSecretGrants(thread, nextSeq, body.secretLeaseIds);
    thread.items.push(newPost, ...createdRuns); thread.updatedAt = createdAt;
    this.predictRuntime.observeIfHydrated(this.personaPredictKey(this.state.viewer), newPost.body);
    this.persist();
    for (const hold of createdHolds) this.emitSse('hold_created', { hold, thread }, thread.id);
    for (const run of createdRuns) this.scheduleSimulatedAgentRun(thread.id, run.runId, run.agent, nextSeq, postBody);
    return ok({ thread, post: newPost, runs: createdRuns, holds: createdHolds });
  }

  private handleHoldDecision(holdId: string, req: HoldDecisionRequest): VirtualHttpResponse {
    const hold = this.state.executionHolds.find((h) => h.id === holdId); if (!hold) return err(404, 'Hold not found');
    if (hold.status !== 'pending') return err(409, 'Hold is no longer pending');
    const thread = this.findThread(hold.threadId), decidedAt = nowShortClock(), isRelease = req.action === 'release';
    Object.assign(hold, { status: isRelease ? 'released' : 'rejected', decidedBy: this.state.viewer, decidedAt });
    const policyApplied: ResourceSharePolicy = isRelease ? (req.grant_policy ?? 'always_ask') : 'always_ask';
    const resourceAddress = hold.resourceAddress ?? hold.spawnConfig?.workerAddress ?? hold.targetAddress;
    const share = policyApplied !== 'always_ask' ? this.upsertResourceShare(resourceAddress, hold.requesterAddress, policyApplied) : undefined;
    const record: ApprovalHistoryItem = {
      id: `aph-${randomHex(6)}`, holdId: hold.id, threadId: hold.threadId, threadIid: thread?.iid, threadTitle: thread?.title,
      resourceAddress, requesterAddress: hold.requesterAddress, approverAddress: this.state.viewer,
      decision: isRelease ? 'approved' : 'rejected', policyApplied: share?.policy, expiresAt: share?.expiresAt, reason: hold.reason, createdAt: nowIso(),
    };
    this.state.approvalHistory.unshift(record);
    if (thread) {
      thread.items.push({ type: 'event', id: `ev-hold-${randomHex(5)}`, createdAt: decidedAt, actor: this.state.viewer, action: isRelease ? `Released Execution Gate hold (@${hold.targetAddress} · policy: ${policyApplied})` : `Rejected Execution Gate hold (@${hold.targetAddress})` });
      thread.updatedAt = decidedAt;
      if (isRelease) {
        const targetAgent = this.state.identities.find((id) => id.kind === 'agent' && (sameDemoIdentity(id.address, hold.targetAddress) || sameDemoIdentity(id.workerAddress, hold.targetAddress))) ?? this.state.identities.find((id) => id.kind === 'agent');
        if (targetAgent) { const run = this.createRunningItem(thread, targetAgent.address, hold.triggerPostSeq); thread.items.push(run); this.scheduleSimulatedAgentRun(thread.id, run.runId, targetAgent.address, hold.triggerPostSeq, hold.payloadPreview); }
      }
    }
    this.emitSse('hold_decided', { hold, thread, approvalRecord: record }, hold.threadId);
    return ok({ hold, thread });
  }

  private handleSpawnAgent(input: SpawnAgentInput): VirtualHttpResponse {
    const worker = this.state.workerResources.find((w) => w.address === input.workerAddress); if (!worker) return err(400, 'Worker resource not found');
    const baseName = input.name?.trim() || `${worker.harness}-${randomHex(3)}`, originThread = this.findThread(input.originThreadId);
    if (originThread?.status === 'closed') return err(409, 'Thread closed');
    const created: Identity = {
      address: `${baseName}@${worker.site}`, name: baseName, site: worker.site, kind: 'agent',
      displayName: input.displayName?.trim() || baseName, role: `由 @${this.state.viewer} 动态拉起的 ${worker.harness} 智能体实例`,
      harness: worker.harness, model: input.model?.trim() || worker.defaultModel || 'gpt-6.3-astra', contextWindow: 256_000,
      sandboxMode: input.sandboxMode || 'workspace-write', reasoningEffort: (input.reasoningEffort as Identity['reasoningEffort']) || 'high',
      status: 'online', workerAddress: worker.address, accountSlotId: input.accountSlotId, creator: this.state.viewer, archived: false,
      originThreadId: originThread?.id, originThreadIid: originThread?.iid, originThreadTitle: originThread?.title,
    };
    this.state.identities.push(created); this.emitSse('agent_spawned', { agent: created }); return ok(created);
  }

  private handleUpdateAgent(addr: string, input: UpdateAgentInput): VirtualHttpResponse {
    const agent = this.findIdentity(addr); if (!agent) return err(404, 'Agent not found');
    const oldAddress = agent.address;
    if (input.name?.trim()) { agent.name = input.name.trim(); agent.address = `${agent.name}@${agent.site}`; }
    if (input.displayName?.trim()) agent.displayName = input.displayName.trim();
    if (input.model?.trim()) agent.model = input.model.trim();
    if (input.reasoningEffort) agent.reasoningEffort = input.reasoningEffort as Identity['reasoningEffort'];
    if (input.sandboxMode?.trim()) agent.sandboxMode = input.sandboxMode.trim();
    if (agent.address !== oldAddress) {
      for (const th of this.state.threads) {
        if (th.summaryAgent === oldAddress) th.summaryAgent = agent.address;
        th.participants = th.participants.map((p) => (p.address === oldAddress ? { ...p, address: agent.address } : p));
      }
    }
    this.emitSse('agent_updated', { agent }); return ok(agent);
  }

  private handleWorkerAccountsRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    if (method === 'GET' && sub.length === 0) return ok(this.computedAccounts());
    const slot = sub[0] ? this.state.workerAccounts.find((s) => s.id === sub[0]) : undefined;
    if (!slot) return err(404, 'Worker account slot not found');
    const isAdmin = isDemoViewerSiteAdmin(this.state.viewer);
    if (method === 'PATCH' && sub.length === 1) {
      const p = body as UpdateWorkerAccountSlotPatch;
      if (typeof p.label === 'string') slot.label = p.label;
      if (p.localPolicy) slot.localPolicy = p.localPolicy;
      if (Array.isArray(p.teamIds)) slot.teamIds = p.teamIds;
      if (p.externalPolicy) slot.externalPolicy = p.externalPolicy;
      if (Array.isArray(p.delegations)) slot.delegations = p.delegations;
      slot.updatedAt = nowIso(); this.emitAccounts();
      return ok(computeAccountSlotForViewer(slot, this.state.viewer, this.state.teams, isAdmin));
    }
    if (method === 'POST' && sub[1] === 'logout') {
      Object.assign(slot, { health: 'logged_out', remainingPct: 0, quotaHint: '已登出 CLI 凭据 — 可随时点击重新登录恢复', updatedAt: nowIso() });
      this.emitAccounts(); return ok(computeAccountSlotForViewer(slot, this.state.viewer, this.state.teams, isAdmin));
    }
    if (method === 'POST' && sub[1] === 'probe') {
      if (slot.health === 'logged_out') return err(409, 'Logged-out account slots cannot be probed');
      Object.assign(slot, { health: 'ready', remainingPct: slot.remainingPct != null && slot.remainingPct > 0 ? slot.remainingPct : 100, updatedAt: nowIso() });
      this.emitAccounts(); return ok({ ok: true, slotId: slot.id });
    }
    if (method === 'POST' && sub[1] === 'borrow') {
      if (computeAccountSlotForViewer(slot, this.state.viewer, this.state.teams, isAdmin).viewerAccess === 'allow') return ok({ status: 'already_allowed' } satisfies BorrowWorkerAccountResponse);
      const targetThread = this.state.threads[0];
      const hold = this.createHold({
        idPrefix: 'hold-borrow',
        homeSite: targetThread?.hostSite ?? 'laptop',
        threadId: targetThread?.id ?? 'th-42',
        triggerPostSeq: targetThread ? (getMaxPostSeq(targetThread) || 1) : 1,
        targetMembershipId: `mem-${randomHex(8)}`,
        requesterAddress: this.state.viewer,
        requesterHarness: 'studio',
        requesterSite: parseIdentityAddress(this.state.viewer).site || 'laptop',
        targetAddress: slot.resourceAddress,
        targetHarness: slot.harness,
        targetSite: slot.originSite,
        payloadPreview: String(body.reason ?? '').trim() || `Request temporary borrow of slot "${slot.label}"`,
        attachmentPaths: [],
        reason: `@${this.state.viewer} requested borrow of slot ${slot.label} owned by @${slot.ownerAddress}`,
        approvers: [slot.ownerAddress],
      });
      if (targetThread) { this.state.executionHolds.push(hold); this.emitSse('hold_created', { hold, thread: targetThread }, targetThread.id); }
      return ok({ status: 'hold_created', holdId: hold.id } satisfies BorrowWorkerAccountResponse);
    }
    return err(404, 'Unknown worker-accounts route');
  }

  private commitDemoLoginSlot(session: WorkerLoginSession, quotaHint: string, accessOverride?: { localPolicy: SlotLocalPolicy; teamIds: string[] }): WorkerAccountSlot {
    const viewer = this.state.viewer;
    let slot = this.state.workerAccounts.find((s) => s.id === session.targetSlotId);
    if (slot) {
      Object.assign(slot, {
        health: 'ready', remainingPct: 100, label: session.label || slot.label, quotaHint, updatedAt: nowIso(),
        ...(accessOverride ? { localPolicy: accessOverride.localPolicy, teamIds: accessOverride.localPolicy === 'allow_team' ? accessOverride.teamIds : [] } : {}),
      });
    } else {
      const originSite = parseIdentityAddress(session.workerAddress).site || 'laptop', localPolicy = accessOverride?.localPolicy ?? 'allow_team';
      const defaultTeams = this.state.teams[0] ? [this.state.teams[0].id] : [];
      slot = {
        id: session.targetSlotId, resourceAddress: `${parseIdentityAddress(session.workerAddress).name}:${session.targetSlotId}@${originSite}`,
        originSite, workerAddress: session.workerAddress, harness: session.harness, ownerAddress: viewer, custodianAddress: null,
        label: session.label, health: 'ready', remainingPct: 100, resetAt: new Date(Date.now() + 5 * 3600_000).toISOString(),
        quotaHint, localPolicy, teamIds: localPolicy === 'allow_team' ? (accessOverride?.teamIds ?? defaultTeams) : [],
        externalPolicy: 'local_only', delegations: [], activeTurnCount: 0, boundAgentCount: 0,
        viewerAccess: 'allow', canManagePolicy: true, canLogout: true, createdAt: nowIso(), updatedAt: nowIso(),
      };
      this.state.workerAccounts.unshift(slot);
    }
    return computeAccountSlotForViewer(slot, viewer, this.state.teams, isDemoViewerSiteAdmin(viewer));
  }

  private handleWorkerLoginRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    const viewer = this.state.viewer;
    if (method === 'POST' && sub.length === 0) {
      const input = body as unknown as StartWorkerLoginSessionInput, authMethod = (input.authMethod ?? 'oauth') as WorkerLoginAuthMethod;
      if (authMethod !== 'oauth' && authMethod !== 'api_key') return err(400, `Unsupported authMethod '${String(authMethod)}'`);
      const worker = this.state.workerResources.find((w) => w.address === input.workerAddress) ?? this.state.workerResources[0]!;
      if (authMethod === 'api_key' && worker.harness === 'agy') return err(400, "Harness 'agy' only supports OAuth authentication");
      const loginId = `login-${randomHex(6)}`, targetSlotId = input.reloginSlotId || `slot-${worker.harness}-${randomHex(4)}`;
      const access = { localPolicy: (input.localPolicy ?? 'allow_team') as SlotLocalPolicy, teamIds: input.teamIds ?? (this.state.teams[0] ? [this.state.teams[0].id] : []) };
      const base = {
        id: loginId, workerAddress: worker.address, harness: worker.harness, authMethod, creatorAddress: viewer, targetSlotId,
        isRelogin: Boolean(input.reloginSlotId), label: input.label?.trim() || `${worker.harness.toUpperCase()} · 安全连接槽位`,
        error: null, committedSlot: null, createdAt: nowIso(), expiresAt: new Date(Date.now() + 10 * 60_000).toISOString(),
      };
      if (authMethod === 'api_key') {
        const apiKey = (input.apiKey ?? '').trim();
        if (apiKey.length < 4 || /[\r\n\0]/.test(apiKey)) return err(400, 'Valid API token is required');
        const session: WorkerLoginSession = { ...base, status: 'completed', challenge: { phase: 'verifying', awaitingCode: false, codeSubmitted: true, exited: 0 } };
        session.committedSlot = this.commitDemoLoginSlot(session, '刚刚通过 API Token 完成隔离槽位连接 · 额度 100%', access);
        this.state.loginSessions[loginId] = session; this.emitSse('worker_login_updated', session); this.emitAccounts(); return ok(session);
      }
      const challenge: WorkerLoginChallenge = worker.harness === 'agy' || worker.harness === 'claude'
        ? { phase: 'oauth_code', authUrl: worker.harness === 'agy' ? 'https://accounts.google.com/o/oauth2/v2/auth?client_id=antigravity-demo' : 'https://claude.ai/oauth/authorize?client_id=claude-code-demo', deviceCode: null, awaitingCode: true, codeSubmitted: false, exited: null }
        : { phase: 'device_code', authUrl: `https://auth.chobits.example/${worker.harness}/device`, deviceCode: `CHOB-${randomHex(4).toUpperCase()}`, awaitingCode: false, codeSubmitted: false, exited: null };
      const session: WorkerLoginSession = { ...base, status: 'running', challenge };
      this.state.loginSessions[loginId] = session; this.loginInitialAccess.set(loginId, access); this.emitSse('worker_login_updated', session); return ok(session);
    }
    const session = sub[0] ? this.state.loginSessions[sub[0]] : undefined;
    if (!session) return err(404, 'Login session not found');
    if (method === 'GET' && sub.length === 1) return ok(session);
    if (method === 'POST' && sub[1] === 'cancel') { session.status = 'cancelled'; this.loginInitialAccess.delete(session.id); this.emitSse('worker_login_updated', session); return ok(session); }
    if (method === 'POST' && sub[1] === 'submit') {
      const payload = body as SubmitWorkerLoginInput;
      if (session.authMethod !== 'oauth') return err(400, 'Submit is only valid for OAuth sessions');
      if (session.status !== 'running') return err(409, 'Login session is not running');
      if (session.challenge?.codeSubmitted) return err(409, 'Login confirmation has already been submitted for this session');
      const hasCode = typeof payload.code === 'string' && payload.code.trim().length > 0;
      if (!hasCode && !payload.confirm) return err(400, 'Either authorization code or confirm=true is required');
      if (session.challenge?.awaitingCode && !hasCode) return err(400, 'Authorization code or localhost callback URL is required');
      if (hasCode && !isValidDemoOAuthCodeSubmission(payload.code!)) return err(400, 'Invalid authorization code or callback URL (must be a single token without spaces or control characters)');
      const access = this.loginInitialAccess.get(session.id); this.loginInitialAccess.delete(session.id);
      session.committedSlot = this.commitDemoLoginSlot(session, '刚刚通过安全连接向导完成 OAuth 授权 · 额度 100%', access);
      session.status = 'completed';
      session.challenge = { phase: 'verifying', authUrl: session.challenge?.authUrl ?? null, deviceCode: session.challenge?.deviceCode ?? null, awaitingCode: false, codeSubmitted: true, exited: 0 };
      this.emitSse('worker_login_updated', session); this.emitAccounts(); return ok(session);
    }
    return err(404, 'Unknown login-sessions route');
  }

  private handleTeamsRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    const viewer = this.state.viewer, isAdmin = isDemoViewerSiteAdmin(viewer);
    if (method === 'GET' && sub.length === 0) return ok(this.computedTeams());
    if (method === 'POST' && sub.length === 0) {
      const members = new Map<string, StudioTeam['members'][number]>([[viewer, { address: viewer, role: 'admin', addedAt: nowIso() }]]);
      if (Array.isArray(body.memberAddresses)) for (const a of body.memberAddresses.map(String)) if (!sameDemoIdentity(a, viewer)) members.set(a, { address: a, role: 'member', addedAt: nowIso() });
      const created: StudioTeam = { id: `team-${randomHex(5)}`, siteId: parseIdentityAddress(viewer).site || 'laptop', name: String(body.name ?? '新建团队'), description: String(body.description ?? ''), creatorAddress: viewer, members: [...members.values()], canManage: true, createdAt: nowIso(), updatedAt: nowIso() };
      this.state.teams.unshift(created); this.emitTeams(); return ok(computeTeamForViewer(created, viewer, isAdmin));
    }
    const team = sub[0] ? this.state.teams.find((t) => t.id === sub[0]) : undefined;
    if (!team) return err(404, 'Team not found');
    if (method === 'PATCH' && sub.length === 1) {
      if (typeof body.name === 'string') team.name = body.name;
      if (typeof body.description === 'string') team.description = body.description;
      team.updatedAt = nowIso(); this.emitTeams(); return ok(computeTeamForViewer(team, viewer, isAdmin));
    }
    if (method === 'DELETE' && sub.length === 1) { this.state.teams = this.state.teams.filter((t) => t.id !== team.id); this.emitTeams(); return ok({ deleted: true }); }
    if (sub[1] === 'members') {
      if (method === 'POST' && sub.length === 2) {
        const address = String(body.address ?? ''), role = body.role === 'admin' ? 'admin' : 'member';
        const existing = team.members.find((m) => sameDemoIdentity(m.address, address));
        if (existing) existing.role = role; else if (address) team.members.push({ address, role, addedAt: nowIso() });
      } else if (method === 'DELETE' && sub[2]) team.members = team.members.filter((m) => !sameDemoIdentity(m.address, sub[2]));
      else return err(404, 'Unknown teams route');
      team.updatedAt = nowIso(); this.emitTeams(); return ok(computeTeamForViewer(team, viewer, isAdmin));
    }
    return err(404, 'Unknown teams route');
  }

  private handleCronjobsRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    const viewer = this.state.viewer, isAdmin = isDemoViewerSiteAdmin(viewer);
    const jobs = Array.isArray(this.state.cronjobs) ? this.state.cronjobs : (this.state.cronjobs = []);
    const runsByJob = this.state.cronjobRunsByJob ?? (this.state.cronjobRunsByJob = {});
    if (method === 'GET' && sub.length === 0) return ok(jobs.filter((j) => isAdmin || sameDemoIdentity(j.ownerAddress, viewer)));
    if (method === 'POST' && sub.length === 0) {
      const name = String(body.name ?? '').trim(), promptTemplate = String(body.promptTemplate ?? '').trim();
      if (!name || !promptTemplate) return err(400, 'Name and promptTemplate are required');
      const triggerKind = body.triggerKind === 'url_poll' ? 'url_poll' : 'cron', intervalSecs = Math.max(5, Number(body.intervalSecs ?? 60) || 60), enabled = body.enabled !== false, now = nowIso();
      const created: Cronjob = {
        id: `cj-${randomHex(8)}`, siteId: parseIdentityAddress(viewer).site || 'laptop', ownerAddress: viewer, name, description: String(body.description ?? ''), enabled, triggerKind,
        cronExpr: String(body.cronExpr ?? (triggerKind === 'cron' ? '0 9 * * *' : '')), timezone: String(body.timezone ?? 'UTC'), intervalSecs,
        targetMode: body.targetMode === 'new_thread' ? 'new_thread' : 'existing_thread',
        threadId: typeof body.threadId === 'string' && body.threadId ? body.threadId : null, projectId: typeof body.projectId === 'string' && body.projectId ? body.projectId : null,
        threadTitleTemplate: String(body.threadTitleTemplate ?? ''), agentAddress: typeof body.agentAddress === 'string' && body.agentAddress ? body.agentAddress : null,
        promptTemplate, pollUrl: String(body.pollUrl ?? ''), pollMethod: body.pollMethod === 'POST' ? 'POST' : 'GET',
        pollHeaders: body.pollHeaders && typeof body.pollHeaders === 'object' ? (body.pollHeaders as Record<string, string>) : {},
        pollBody: String(body.pollBody ?? ''), pollTimeoutSecs: Number(body.pollTimeoutSecs ?? 15) || 15,
        pollCondition: (POLL_CONDITIONS.includes(body.pollCondition as CronjobPollCondition) ? body.pollCondition : 'on_change') as CronjobPollCondition,
        pollMatchPattern: String(body.pollMatchPattern ?? ''), pollJsonPath: String(body.pollJsonPath ?? ''), pollFireOnInitial: Boolean(body.pollFireOnInitial),
        nextRunAt: enabled ? new Date(Date.now() + intervalSecs * 1000).toISOString() : null, running: false, lastRunAt: null, lastTriggeredAt: null,
        lastStatus: 'idle', lastError: null, lastThreadId: null, lastHttpStatus: null, lastResponsePreview: null, runCount: 0, triggerCount: 0, consecutiveFailures: 0, createdAt: now, updatedAt: now,
      };
      jobs.unshift(created); runsByJob[created.id] = []; this.emitSse('cronjob_updated', created); return ok(created, 201);
    }
    const job = sub[0] ? jobs.find((j) => j.id === sub[0]) : undefined;
    if (!job) return err(404, 'Cronjob not found');
    if (!isAdmin && !sameDemoIdentity(job.ownerAddress, viewer)) return err(403, 'Forbidden');
    if (method === 'GET' && sub.length === 1) return ok({ job, runs: runsByJob[job.id] ?? [] });
    if (method === 'PATCH' && sub.length === 1) {
      for (const k of ['description', 'cronExpr', 'timezone', 'threadTitleTemplate', 'pollUrl', 'pollBody', 'pollMatchPattern', 'pollJsonPath'] as const) if (typeof body[k] === 'string') job[k] = body[k];
      if (typeof body.name === 'string' && body.name.trim()) job.name = body.name.trim(); if (typeof body.promptTemplate === 'string' && body.promptTemplate.trim()) job.promptTemplate = body.promptTemplate.trim();
      if (typeof body.enabled === 'boolean') job.enabled = body.enabled; if (typeof body.pollFireOnInitial === 'boolean') job.pollFireOnInitial = body.pollFireOnInitial;
      if (body.triggerKind === 'cron' || body.triggerKind === 'url_poll') job.triggerKind = body.triggerKind; if (body.targetMode === 'existing_thread' || body.targetMode === 'new_thread') job.targetMode = body.targetMode;
      if (body.pollMethod === 'GET' || body.pollMethod === 'POST') job.pollMethod = body.pollMethod; if (typeof body.intervalSecs === 'number') job.intervalSecs = Math.max(5, body.intervalSecs);
      if (typeof body.pollTimeoutSecs === 'number') job.pollTimeoutSecs = body.pollTimeoutSecs; if (body.pollHeaders && typeof body.pollHeaders === 'object') job.pollHeaders = body.pollHeaders as Record<string, string>;
      if (POLL_CONDITIONS.includes(body.pollCondition as CronjobPollCondition)) job.pollCondition = body.pollCondition as CronjobPollCondition;
      for (const k of ['threadId', 'projectId', 'agentAddress'] as const) if (k in body) job[k] = typeof body[k] === 'string' && body[k] ? body[k] : null;
      job.nextRunAt = job.enabled ? new Date(Date.now() + job.intervalSecs * 1000).toISOString() : null; job.updatedAt = nowIso();
      this.emitSse('cronjob_updated', job); return ok(job);
    }
    if (method === 'DELETE' && sub.length === 1) {
      this.state.cronjobs = jobs.filter((j) => j.id !== job.id); delete runsByJob[job.id];
      this.emitSse('cronjob_deleted', { id: job.id, ownerAddress: job.ownerAddress }); return ok({ deleted: true, id: job.id });
    }
    if (method === 'POST' && sub[1] === 'run') {
      const now = nowIso(), isPoll = job.triggerKind === 'url_poll', preview = isPoll ? JSON.stringify({ status: 'ok', url: job.pollUrl, sampledAt: now }, null, 2) : null;
      const targetThreadId = job.threadId ?? this.state.threads[0]?.id ?? null;
      Object.assign(job, { lastRunAt: now, lastTriggeredAt: now, lastStatus: 'triggered', lastThreadId: targetThreadId, lastHttpStatus: isPoll ? 200 : null, lastResponsePreview: preview, runCount: job.runCount + 1, triggerCount: job.triggerCount + 1, updatedAt: now });
      const run: CronjobRun = { id: `cjr-${randomHex(8)}`, jobId: job.id, triggerSource: 'manual', outcome: 'triggered', startedAt: now, finishedAt: now, durationMs: 12, threadId: targetThreadId, postSeq: 1, httpStatus: isPoll ? 200 : null, responseSha256: null, responsePreview: preview, detail: isPoll ? `Simulated poll 200 OK (${job.pollUrl})` : 'Simulated scheduled prompt execution' };
      runsByJob[job.id] = [run, ...(runsByJob[job.id] ?? [])].slice(0, 50);
      this.emitSse('cronjob_updated', job); return ok({ job, run });
    }
    return err(404, 'Unknown cronjobs route');
  }

  private secretEvent(kind: SecretAuditEvent['kind'], secret: UserSecret, grant?: SecretLease) {
    const events = this.state.secretEventsBySecret ??= {};
    (events[secret.id] ??= []).unshift({
      id: randomHex(8), kind, at: nowIso(), outcome: 'ok', secretId: secret.id,
      secretName: grant?.secretName ?? secret.name, secretVersion: grant?.secretVersion ?? secret.version,
      ownerAddress: secret.ownerAddress, actorAddress: this.state.viewer, siteId: parseIdentityAddress(this.state.viewer).site,
      leaseId: grant?.id, homeSite: grant?.homeSite, threadId: grant?.threadId, postSeq: grant?.postSeq,
      allowedSites: [], previousAllowedSites: [], steeringParticipants: [],
    });
  }

  private revokeDemoGrant(secret: UserSecret, grant: SecretLease) {
    if (grant.revoked) return;
    grant.revoked = true;
    grant.status = 'revoked';
    this.secretEvent('revoked', secret, grant);
  }

  private bindDemoSecretGrants(thread: Thread, postSeq: number, ids: unknown) {
    if (!Array.isArray(ids)) return;
    for (const secret of this.state.secrets ?? []) {
      if (!sameDemoIdentity(secret.ownerAddress, this.state.viewer)) continue;
      const leases = this.state.secretLeasesBySecret?.[secret.id] ?? [];
      const grant = leases.find((l) => ids.includes(l.id) && l.status === 'pending'
        && (!l.threadId || l.threadId === thread.id) && Date.parse(l.expiresAt) > Date.now());
      if (!grant) continue;
      for (const old of leases) {
        if (old.threadId === thread.id && old.status === 'active') {
          this.revokeDemoGrant(secret, old);
        }
      }
      Object.assign(grant, { status: 'active', grantedAt: nowIso(), threadId: thread.id, homeSite: thread.hostSite, postSeq });
      this.secretEvent('activated', secret, grant);
      secret.activeLeaseCount = leases.filter((l) => l.status === 'active').length;
      this.emitSse('secret_updated', secret);
    }
  }

  private handleDemoSecretsRoute(method: string, sub: string[], body: Record<string, unknown>): VirtualHttpResponse {
    const viewer = this.state.viewer, secrets = this.state.secrets ?? (this.state.secrets = []);
    const leasesBySecret = this.state.secretLeasesBySecret ?? (this.state.secretLeasesBySecret = {});
    const accessesBySecret = this.state.secretAccessesBySecret ?? (this.state.secretAccessesBySecret = {});
    for (const secret of secrets) {
      const grants = leasesBySecret[secret.id] ?? [];
      for (const grant of grants) {
        if (grant.revoked) grant.status = 'revoked';
        else if (grant.usedCount >= grant.maxUses) grant.status = 'exhausted';
        else if (Date.parse(grant.expiresAt) <= Date.now()) grant.status = 'expired';
        else grant.status = grant.grantedAt ? 'active' : 'pending';
      }
      secret.activeLeaseCount = grants.filter((g) => g.status === 'active').length;
    }
    if (sub[0] === 'secret-leases' && sub[1] && sub[2] === 'revoke' && method === 'POST') {
      for (const sec of secrets) {
        if (!sameDemoIdentity(sec.ownerAddress, viewer)) continue;
        const list = leasesBySecret[sec.id] ?? [], lease = list.find((l) => l.id === sub[1]);
        if (lease) { this.revokeDemoGrant(sec, lease); sec.activeLeaseCount = list.filter((l) => l.status === 'active').length; this.emitSse('secret_updated', sec); return ok(lease); }
      }
      return err(404, 'Secret lease not found');
    }
    if (sub[0] !== 'secrets') return err(404, 'Not found');
    if (method === 'GET' && sub.length === 1) return ok(secrets.filter((s) => sameDemoIdentity(s.ownerAddress, viewer)).sort((a, b) => a.name.localeCompare(b.name)));
    if (method === 'POST' && sub.length === 1) {
      const name = String(body.name ?? '').trim();
      if (!SECRET_NAME_RE.test(name)) return err(400, 'Invalid secret name');
      if (!String(body.value ?? '').trim()) return err(400, 'Secret value must not be empty');
      if (secrets.some((s) => sameDemoIdentity(s.ownerAddress, viewer) && s.name === name)) return err(409, `A secret named '${name}' already exists`);
      const now = nowIso();
      const created: UserSecret = { version: 1, id: `sec-${randomHex(8)}`, ownerAddress: viewer, name, description: String(body.description ?? '').trim(), needsUpdate: false, activeLeaseCount: 0, totalLeaseCount: 0, totalAccessCount: 0, lastAccessedAt: null, createdAt: now, updatedAt: now };
      this.secretEvent('created', created);
      secrets.push(created); leasesBySecret[created.id] = []; accessesBySecret[created.id] = [];
      this.emitSse('secret_updated', created); return ok(created, 201);
    }
    if (method === 'POST' && sub[1] === 'leases' && sub.length === 2) {
      if (body.scope !== 'thread' || body.scopeVersion !== 1) return err(400, 'Explicit thread scope required');
      const siteId = parseIdentityAddress(viewer).site;
      const secretIds = Array.isArray(body.secretIds) ? body.secretIds.map(String) : [], ttl = String(body.ttl ?? '1h').trim(), maxUses = Number(body.maxUses ?? 1);
      if (secretIds.length === 0 || !ttl || !Number.isInteger(maxUses) || maxUses < 1) return err(400, 'Invalid lease parameters');
      const ttlMs = parseDemoFriendlyTtlMs(ttl); if (ttlMs === null) return err(400, `Invalid lease duration '${ttl}'`);
      const now = nowIso(), expiresAt = new Date(Date.now() + ttlMs).toISOString(), minted = [];
      for (const sid of secretIds) {
        const sec = secrets.find((s) => s.id === sid && sameDemoIdentity(s.ownerAddress, viewer)); if (!sec) return err(404, `Secret '${sid}' not found`);
        const leaseId = `lease-${randomHex(8)}`, lease: SecretLease = { secretVersion: sec.version ?? 1, id: leaseId, secretId: sec.id, secretName: sec.name, ttlSpec: ttl, maxUses, usedCount: 0, expiresAt, revoked: false, status: 'pending', createdAt: now, threadId: typeof body.threadId === 'string' ? body.threadId : null };
        const list = leasesBySecret[sec.id] ?? (leasesBySecret[sec.id] = []);
        this.secretEvent('drafted', sec, lease);
        list.unshift(lease); sec.totalLeaseCount = list.length; sec.activeLeaseCount = list.filter((l) => l.status === 'active').length;
        this.emitSse('secret_updated', sec);
        minted.push({ siteId, leaseId, secretId: sec.id, secretName: sec.name, uri: `chobits-secret-ref://${sec.name}@${siteId}`, ttlSpec: ttl, maxUses, expiresAt });
      }
      return this.persistOk(minted, 201);
    }
    const sec = sub[1] ? secrets.find((s) => s.id === sub[1] && sameDemoIdentity(s.ownerAddress, viewer)) : undefined;
    if (method === 'GET' && sub[2] === 'accesses' && sub[1]) {
      const id = sub[1];
      const events = (this.state.secretEventsBySecret?.[id] ?? []).filter((e) => sameDemoIdentity(e.ownerAddress, viewer));
      if (sec || events.length) return ok({ secretId: id, leases: leasesBySecret[id] ?? [], accesses: accessesBySecret[id] ?? [], events: events.slice(0, 200) });
    }
    if (!sec) return err(404, 'Secret not found');
    const grants = leasesBySecret[sec.id] ?? [];
    if (method === 'PATCH' && sub.length === 2) {
      const keep = Array.isArray(body.preserveGrantIds) ? body.preserveGrantIds : [];
      const rotating = typeof body.value === 'string' && Boolean(body.value.trim());
      if (keep.length && (!rotating || grants.filter((g) => g.status === 'active' && keep.includes(g.id)).length !== keep.length))
        return err(409, 'Invalid grant selection');
      if (typeof body.name === 'string') {
        const nextName = body.name.trim();
        if (!SECRET_NAME_RE.test(nextName)) return err(400, 'Invalid secret name');
        if (sec.name !== nextName) {
          for (const grant of grants) if (!grant.grantedAt) this.revokeDemoGrant(sec, grant);
          sec.name = nextName;
        }
      }
      if (typeof body.description === 'string') sec.description = body.description.trim();
      if (rotating) {
        sec.version = (sec.version ?? 1) + 1;
        sec.needsUpdate = false;
        this.secretEvent('rotated', sec);
        for (const grant of grants) {
          if (keep.includes(grant.id)) {
            grant.secretVersion = sec.version;
            this.secretEvent('version_changed', sec, grant);
          } else this.revokeDemoGrant(sec, grant);
        }
        sec.activeLeaseCount = keep.length;
      }
      sec.updatedAt = nowIso(); this.emitSse('secret_updated', sec); return ok(sec);
    }
    if (method === 'DELETE' && sub.length === 2) {
      for (const grant of grants) this.revokeDemoGrant(sec, grant);
      this.secretEvent('deleted', sec);
      this.state.secrets = secrets.filter((s) => s.id !== sec.id); delete leasesBySecret[sec.id];
      this.emitSse('secret_deleted', { id: sec.id, ownerAddress: sec.ownerAddress }); return ok({ id: sec.id, deleted: true });
    }
    return err(404, 'Unknown secrets route');
  }
}
