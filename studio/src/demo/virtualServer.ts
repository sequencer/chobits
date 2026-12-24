import type {
  ActivityPage,
  BorrowWorkerAccountResponse,
  HoldDecisionRequest,
  StartWorkerLoginSessionInput,
  SubmitWorkerLoginInput,
  TurnFramesResponse,
  UpdateWorkerAccountSlotPatch,
} from '../api/httpClient';
import { computeWakePlan, extractMentions, parseIdentityAddress } from '../api/wakePlan';
import { formatMentionHandle } from '../lib/identityPrettifier';
import {
  normalizeTriggerPolicy,
  type AgentTriggerPolicy,
  type ApprovalHistoryItem,
  type Attachment,
  type Cronjob,
  type CronjobPollCondition,
  type CronjobRun,
  type CronjobTargetMode,
  type CronjobTriggerKind,
  type Identity,
  type MailGateHold,
  type NewThreadDraft,
  type Project,
  type ProjectColorKey,
  type ProjectIconKey,
  type ProjectPermission,
  type ProjectWikiPage,
  type ResourceShare,
  type ResourceSharePolicy,
  type RunToolEvent,
  type SecretLease,
  type SpawnAgentInput,
  type StudioTeam,
  type SlotLocalPolicy,
  type Thread,
  type ThreadEventItem,
  type ThreadPostItem,
  type ThreadRunFrame,
  type ThreadRunItem,
  type UpdateAgentInput,
  type UserPreferences,
  type UserSecret,
  type WorkerAccountSlot,
  type WorkerLoginAuthMethod,
  type WorkerLoginChallenge,
  type WorkerLoginSession,
  type WorkspaceFile,
  type WorkspaceGitRepo,
} from '../types/models';
import {
  buildBootstrapForWorld,
  computeAccountSlotForViewer,
  computeTeamForViewer,
  createInitialDemoWorldState,
  isDemoViewerSiteAdmin,
  sameDemoIdentity,
  type DemoAuthMode,
  type DemoWorldState,
} from './demoSeed';
import { DemoPredictRuntime } from './demoWordPredictor';

export interface VirtualHttpResponse {
  status: number;
  body?: unknown;
}

export interface VirtualSseMessage {
  id: string;
  event: string;
  data: string;
}

export type VirtualSseListener = (msg: VirtualSseMessage) => void;
export type DemoStateListener = (snapshot: DemoInspectorSnapshot) => void;

export interface DemoInspectorSnapshot {
  viewer: string;
  authMode: DemoAuthMode;
  identities: Identity[];
  activeRunCount: number;
  pendingHoldCount: number;
}

export interface DemoVirtualServerOptions {
  storageKey?: string | null;
  stepDelayMs?: number;
}

const DEFAULT_STORAGE_KEY = 'chobits.studio.demo.world.v1';

function nowIso(): string {
  return new Date().toISOString();
}

function nowShortClock(): string {
  const d = new Date();
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

function randomHex(len = 6): string {
  const chars = '0123456789abcdef';
  let out = '';
  for (let i = 0; i < len; i += 1) {
    out += chars[Math.floor(Math.random() * chars.length)] ?? '0';
  }
  return out;
}

function slugify(raw: string): string {
  const base = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9\u4e00-\u9fa5]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return base || `page-${randomHex(4)}`;
}

function getMaxPostSeq(thread: Thread): number {
  let max = 0;
  for (const item of thread.items) {
    if (item.type === 'post' && item.seq > max) {
      max = item.seq;
    }
  }
  return max;
}

function isValidDemoOAuthCodeSubmission(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048) return false;
  if (/[\s\x00-\x1f\x7f]/.test(trimmed)) return false;
  if (trimmed.includes('://')) {
    const rest = trimmed.startsWith('http://localhost:')
      ? trimmed.slice('http://localhost:'.length)
      : trimmed.startsWith('http://127.0.0.1:')
        ? trimmed.slice('http://127.0.0.1:'.length)
        : null;
    if (!rest) return false;
    const slashIdx = rest.indexOf('/');
    if (slashIdx <= 0) return false;
    const portStr = rest.slice(0, slashIdx);
    const pathAndQuery = rest.slice(slashIdx);
    const port = Number(portStr);
    if (!/^\d+$/.test(portStr) || port < 1 || port > 65535) return false;
    return pathAndQuery.includes('/auth/callback') || pathAndQuery.includes('code=');
  }
  return trimmed.length >= 4 && /^[A-Za-z0-9._~+/=\-:@%]+$/.test(trimmed);
}

export class DemoVirtualServer {
  private state: DemoWorldState;
  private readonly storageKey: string | null;
  private readonly stepDelayMs: number;
  private readonly sseListeners = new Set<VirtualSseListener>();
  private readonly stateListeners = new Set<DemoStateListener>();
  private readonly runTimers = new Map<string, ReturnType<typeof setTimeout>[]>();
  private readonly runSteers = new Map<string, string[]>();
  private readonly loginInitialAccess = new Map<
    string,
    { localPolicy: SlotLocalPolicy; teamIds: string[] }
  >();
  private readonly predictRuntime = new DemoPredictRuntime();

  constructor(options?: DemoVirtualServerOptions) {
    this.storageKey =
      options?.storageKey === undefined ? DEFAULT_STORAGE_KEY : options.storageKey;
    this.stepDelayMs = options?.stepDelayMs ?? 650;
    this.state = this.loadInitialState();
  }

  private loadInitialState(): DemoWorldState {
    if (this.storageKey && typeof sessionStorage !== 'undefined') {
      try {
        const raw = sessionStorage.getItem(this.storageKey);
        if (raw) {
          const parsed = JSON.parse(raw) as DemoWorldState;
          if (parsed && Array.isArray(parsed.threads) && Array.isArray(parsed.identities)) {
            return parsed;
          }
        }
      } catch {
        // Ignore corrupted sessionStorage entries
      }
    }
    return createInitialDemoWorldState();
  }

  private persist(): void {
    this.notifyStateListeners();
    if (!this.storageKey || typeof sessionStorage === 'undefined') return;
    try {
      sessionStorage.setItem(this.storageKey, JSON.stringify(this.state));
    } catch {
      // Ignore quota errors
    }
  }

  getInspectorSnapshot(): DemoInspectorSnapshot {
    let activeRunCount = 0;
    for (const thread of this.state.threads) {
      for (const item of thread.items) {
        if (item.type === 'run' && item.status === 'running') {
          activeRunCount += 1;
        }
      }
    }
    const pendingHoldCount = this.state.mailHolds.filter((h) => h.status === 'pending').length;
    return {
      viewer: this.state.viewer,
      authMode: this.state.authMode,
      identities: this.state.identities.filter((id) => id.kind === 'human'),
      activeRunCount,
      pendingHoldCount,
    };
  }

  subscribeState(listener: DemoStateListener): () => void {
    this.stateListeners.add(listener);
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  private notifyStateListeners(): void {
    const snap = this.getInspectorSnapshot();
    for (const listener of this.stateListeners) {
      try {
        listener(snap);
      } catch {
        // Ignore subscriber errors
      }
    }
  }

  subscribeSse(listener: VirtualSseListener): () => void {
    this.sseListeners.add(listener);
    // Immediately deliver `hello` handshake just like the Rust server
    const helloPayload = {
      bootId: this.state.bootId,
      currentSeq: this.state.currentSeq,
      replayFromSeq: this.state.currentSeq,
    };
    queueMicrotask(() => {
      if (!this.sseListeners.has(listener)) return;
      listener({
        id: `${this.state.bootId}:${this.state.currentSeq}`,
        event: 'hello',
        data: JSON.stringify(helloPayload),
      });
    });
    return () => {
      this.sseListeners.delete(listener);
    };
  }

  private emitSse(
    event: string,
    payload: unknown,
    threadId: string | null = null,
    rawEnvelope = false,
  ): void {
    this.state.currentSeq += 1;
    const seq = this.state.currentSeq;
    const dataObj = rawEnvelope
      ? payload
      : {
          seq,
          kind: event,
          threadId,
          emittedAt: nowIso(),
          payload,
        };
    const msg: VirtualSseMessage = {
      id: `${this.state.bootId}:${seq}`,
      event,
      data: JSON.stringify(dataObj),
    };
    this.persist();
    for (const listener of this.sseListeners) {
      try {
        listener(msg);
      } catch {
        // Ignore listener failure
      }
    }
  }

  // -------------------------------------------------------------------------
  // Demo Controller Actions (called by sibling DemoOverlay outside StudioContext)
  // -------------------------------------------------------------------------

  setPersona(viewerAddress: string): void {
    const target = this.state.identities.find(
      (id) => id.kind === 'human' && sameDemoIdentity(id.address, viewerAddress),
    );
    if (!target) return;
    const wasUnmapped = this.state.authMode.kind !== 'ok';
    this.state.authMode = { kind: 'ok' };
    this.state.viewer = target.address;
    this.persist();
    if (!wasUnmapped) {
      this.emitSse('bootstrap', buildBootstrapForWorld(this.state), null, true);
    }
  }

  enterOnboardingMode(subject = 'eve.chen@chobits.mesh'): void {
    this.state.authMode = {
      kind: 'unmapped',
      issuer: 'https://idm.chobits.mesh/oauth2/openid/studio',
      subject,
    };
    this.persist();
  }

  resetWorld(): void {
    this.clearAllRunTimers();
    this.runSteers.clear();
    this.loginInitialAccess.clear();
    this.predictRuntime.reset();
    this.state = createInitialDemoWorldState();
    if (this.storageKey && typeof sessionStorage !== 'undefined') {
      try {
        sessionStorage.removeItem(this.storageKey);
      } catch {
        // Ignore
      }
    }
    this.emitSse('bootstrap', buildBootstrapForWorld(this.state), null, true);
  }

  triggerLiveActivity(preferredThreadId?: string): string {
    const targetThread =
      (preferredThreadId
        ? this.state.threads.find((t) => t.id === preferredThreadId)
        : undefined) ??
      this.state.threads.find((t) => t.id === 'th-42') ??
      this.state.threads[0];
    if (!targetThread) return 'th-42';

    const sender = sameDemoIdentity(this.state.viewer, 'carol@idc')
      ? 'bob@laptop'
      : 'carol@idc';
    const agent = 'codex-5.3@laptop';
    const nextSeq = getMaxPostSeq(targetThread) + 1;
    const createdAt = nowShortClock();

    const incomingPost: ThreadPostItem = {
      type: 'post',
      id: `msg-live-${randomHex(6)}`,
      seq: nextSeq,
      author: sender,
      createdAt,
      inReplyTo: Math.max(1, nextSeq - 1),
      body: `${formatMentionHandle(agent)} 机房侧刚捕到一组新的 64-beat 突发边界波形，请核对 \`rtl/cache_ctrl.sv\` 握手恢复周期并回报延迟裕量。抄送 ${formatMentionHandle(this.state.viewer)}。`,
      mentions: [agent, this.state.viewer],
      attachments: [],
      triggeredRuns: [],
      unreadFor: [this.state.viewer],
      unhandledMentionFor: [this.state.viewer],
    };

    const run = this.createRunningItem(targetThread, agent, nextSeq);
    incomingPost.triggeredRuns = [run.runId];
    targetThread.items.push(incomingPost, run);
    targetThread.updatedAt = createdAt;

    this.emitSse('post_created', { thread: targetThread, post: incomingPost }, targetThread.id);
    this.scheduleSimulatedAgentRun(
      targetThread.id,
      run.runId,
      agent,
      nextSeq,
      incomingPost.body,
    );
    return targetThread.id;
  }

  dispose(): void {
    this.clearAllRunTimers();
    this.sseListeners.clear();
    this.stateListeners.clear();
  }

  private clearAllRunTimers(): void {
    for (const timers of this.runTimers.values()) {
      for (const timer of timers) {
        clearTimeout(timer);
      }
    }
    this.runTimers.clear();
  }

  private clearRunTimer(runId: string): void {
    const timers = this.runTimers.get(runId);
    if (timers) {
      for (const timer of timers) {
        clearTimeout(timer);
      }
      this.runTimers.delete(runId);
    }
  }

  // -------------------------------------------------------------------------
  // Simulated Live Agent Execution & SSE Streaming
  // -------------------------------------------------------------------------

  private shouldHoldAgentWake(sender: string, agent: Identity): { hold: boolean; reason: string } {
    const paused = this.state.mailGatePolicy.pausedSenders[sender];
    if (paused?.paused) {
      return {
        hold: true,
        reason: paused.reason || `${sender} 已被发件策略暂停，需人工放行`,
      };
    }
    if (this.state.mailGatePolicy.inboundHoldTargets[agent.address]) {
      return {
        hold: true,
        reason: `目标智能体 @${agent.address} 启用了入站人工拦截策略`,
      };
    }
    const workerAddr = agent.workerAddress;
    if (!workerAddr) return { hold: false, reason: '' };
    const worker = this.state.workerResources.find((w) => w.address === workerAddr);
    if (!worker) return { hold: false, reason: '' };

    const isOwner = worker.owners.some((o) => sameDemoIdentity(o, sender));
    if (isOwner) return { hold: false, reason: '' };

    const activeShare = this.state.resourceShares.find(
      (s) =>
        sameDemoIdentity(s.resourceAddress, worker.address) &&
        sameDemoIdentity(s.granteeAddress, sender) &&
        s.active &&
        s.policy !== 'always_ask',
    );
    if (activeShare) return { hold: false, reason: '' };

    if (agent.accountSlotId) {
      const rawSlot = this.state.workerAccounts.find((s) => s.id === agent.accountSlotId);
      if (rawSlot) {
        const computed = computeAccountSlotForViewer(
          rawSlot,
          sender,
          this.state.teams,
          isDemoViewerSiteAdmin(sender),
        );
        if (computed.viewerAccess === 'allow') {
          return { hold: false, reason: '' };
        }
      }
    }

    const senderSite = parseIdentityAddress(sender).site;
    if (worker.site !== senderSite) {
      return {
        hold: true,
        reason: `@${sender} 请求调用归属于 ${worker.owners.map((o) => `@${o}`).join(', ')} 的跨站点资源 @${worker.address}`,
      };
    }

    return { hold: false, reason: '' };
  }

  private createRunningItem(
    thread: Thread,
    agentAddr: string,
    triggeredBySeq: number,
  ): ThreadRunItem {
    const agent = this.state.identities.find((id) => sameDemoIdentity(id.address, agentAddr));
    const runId = `r-${randomHex(5)}`;
    const turnId = `turn-${thread.iid}-${runId}`;
    const attemptId = `att-${runId}-1`;
    const startedAt = nowShortClock();
    const harness = agent?.harness ?? 'codex';
    const sessionId = `sess-${thread.id}-${agent?.name ?? 'agent'}`;
    const initFrame: ThreadRunFrame = {
      frameSeq: 1,
      createdAt: nowIso(),
      rawJson: JSON.stringify({
        event: 'init',
        conversation_id: sessionId,
        init: {
          cwd: `/var/lib/chobits/workspaces/${thread.id}`,
          harness,
        },
      }),
    };

    return {
      type: 'run',
      id: `run-item-${runId}`,
      runId,
      turnId,
      attemptId,
      agent: agent?.address ?? agentAddr,
      triggeredBySeq,
      status: 'running',
      deliveryStage: 'claimed',
      turnStatus: 'running',
      attemptStatus: 'running',
      workerId: agent?.workerAddress ?? 'codex-runner@laptop',
      harness,
      sessionId,
      startedAt,
      claimedAt: nowIso(),
      duration: '运行中…',
      summary: `正在处理 #${triggeredBySeq} 的工作区指令…`,
      streamPreview: '已认领 Turn 租约，正在加载话题上下文与工作区文件快照…',
      events: [
        {
          id: `ev-${runId}-1`,
          time: startedAt,
          kind: 'thought',
          status: 'running',
          label: 'plan_turn',
          detail: `解析 #${triggeredBySeq} 上下文并检查工作区状态`,
        },
      ],
      rawFrames: [initFrame],
      lastFrameSeq: 1,
      usage: {
        inputTokens: 14_200,
        cachedInputTokens: 9_800,
        outputTokens: 120,
        reasoningTokens: 180,
        contextUsedTokens: 14_320,
        contextLimitTokens: agent?.contextWindow ?? 200_000,
        costUsd: 0.0182,
        tokensPerSec: 88.4,
      },
    };
  }

  private scheduleSimulatedAgentRun(
    threadId: string,
    runId: string,
    agentAddr: string,
    triggeredBySeq: number,
    promptText: string,
  ): void {
    if (this.stepDelayMs <= 0) {
      this.completeSimulatedRun(threadId, runId, agentAddr, triggeredBySeq, promptText);
      return;
    }

    const d = this.stepDelayMs;
    const t1 = setTimeout(() => {
      const thread = this.state.threads.find((t) => t.id === threadId);
      const run = thread?.items.find(
        (i): i is ThreadRunItem => i.type === 'run' && i.runId === runId,
      );
      if (!thread || !run || run.status !== 'running') return;

      const firstFile = this.state.filesByThread[threadId]?.[0]?.path ?? 'src/federation/http.rs';
      const stepTime = nowShortClock();
      const nextEvents: RunToolEvent[] = [
        ...run.events.map((e) => ({ ...e, status: 'done' as const, durationMs: 420 })),
        {
          id: `ev-${runId}-2`,
          time: stepTime,
          kind: 'tool',
          status: 'running',
          label: 'read_file',
          detail: `${firstFile} (完整语法树与边界条件扫描)`,
        },
      ];
      run.deliveryStage = 'running';
      run.events = nextEvents;
      run.streamPreview = `正在读取 ${firstFile} 并交叉核对 #${triggeredBySeq}…`;

      const frame2 = JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: 1,
          step_type: 'thought',
          state: 'completed',
          duration_seconds: 0.42,
          thought: `定位与 #${triggeredBySeq} 关联的关键模块 ${firstFile}`,
        },
      });
      const frame3 = JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: 2,
          step_type: 'tool',
          state: 'running',
          tool_name: 'read_file',
          detail: firstFile,
        },
      });
      const baseSeq = (run.lastFrameSeq ?? 1) + 1;
      run.rawFrames = [
        ...(run.rawFrames ?? []),
        { frameSeq: baseSeq, rawJson: frame2, createdAt: nowIso() },
        { frameSeq: baseSeq + 1, rawJson: frame3, createdAt: nowIso() },
      ];
      run.lastFrameSeq = baseSeq + 1;

      this.emitSse(
        'run_frames',
        {
          runId,
          turnId: run.turnId,
          attemptId: run.attemptId,
          firstFrameSeq: baseSeq,
          lastFrameSeq: baseSeq + 1,
          rawFrames: [frame2, frame3],
        },
        threadId,
      );
      this.emitSse(
        'run_updated',
        {
          threadId,
          runId,
          turnId: run.turnId,
          attemptId: run.attemptId,
          status: 'running',
          deliveryStage: 'running',
          streamPreview: run.streamPreview,
          events: run.events,
          lastFrameSeq: run.lastFrameSeq,
        },
        threadId,
      );
    }, d);

    const t2 = setTimeout(() => {
      const thread = this.state.threads.find((t) => t.id === threadId);
      const run = thread?.items.find(
        (i): i is ThreadRunItem => i.type === 'run' && i.runId === runId,
      );
      if (!thread || !run || run.status !== 'running') return;

      const stepTime = nowShortClock();
      run.events = [
        ...run.events.map((e) => ({
          ...e,
          status: 'done' as const,
          durationMs: e.durationMs ?? 610,
        })),
        {
          id: `ev-${runId}-3`,
          time: stepTime,
          kind: 'tool',
          status: 'done',
          label: 'bash',
          detail: 'cargo test --locked --quiet -> all assertions passed',
          durationMs: 740,
        },
      ];
      run.streamPreview = '验证通过，正在汇总结论并写入话题回复…';

      const baseSeq = (run.lastFrameSeq ?? 3) + 1;
      const frame4 = JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: 3,
          step_type: 'tool',
          state: 'completed',
          duration_seconds: 0.74,
          tool_name: 'bash',
          detail: 'cargo test --locked --quiet -> ok',
        },
      });
      run.rawFrames = [
        ...(run.rawFrames ?? []),
        { frameSeq: baseSeq, rawJson: frame4, createdAt: nowIso() },
      ];
      run.lastFrameSeq = baseSeq;

      this.emitSse(
        'run_frames',
        {
          runId,
          turnId: run.turnId,
          attemptId: run.attemptId,
          firstFrameSeq: baseSeq,
          lastFrameSeq: baseSeq,
          rawFrames: [frame4],
        },
        threadId,
      );
      this.emitSse(
        'run_updated',
        {
          threadId,
          runId,
          turnId: run.turnId,
          attemptId: run.attemptId,
          status: 'running',
          deliveryStage: 'reconciling',
          streamPreview: run.streamPreview,
          events: run.events,
          lastFrameSeq: run.lastFrameSeq,
        },
        threadId,
      );
    }, d * 2);

    const t3 = setTimeout(() => {
      this.completeSimulatedRun(threadId, runId, agentAddr, triggeredBySeq, promptText);
    }, d * 3);

    this.runTimers.set(runId, [t1, t2, t3]);
  }

  private completeSimulatedRun(
    threadId: string,
    runId: string,
    agentAddr: string,
    triggeredBySeq: number,
    promptText: string,
  ): void {
    this.clearRunTimer(runId);
    const thread = this.state.threads.find((t) => t.id === threadId);
    const run = thread?.items.find(
      (i): i is ThreadRunItem => i.type === 'run' && i.runId === runId,
    );
    if (!thread || !run || run.status !== 'running') return;

    const agent = this.state.identities.find((id) => sameDemoIdentity(id.address, agentAddr));
    const steers = this.runSteers.get(runId) ?? [];
    this.runSteers.delete(runId);

    const firstFile = this.state.filesByThread[threadId]?.[0]?.path ?? 'rtl/cache_ctrl.sv';
    const nextSeq = getMaxPostSeq(thread) + 1;
    const finishedClock = nowShortClock();
    const cleanExcerpt = promptText
      .replace(/\s+/g, ' ')
      .trim()
      .slice(0, 88);

    const steerNote =
      steers.length > 0
        ? `\n\n> **已采纳实时引导（Steer）：** ${steers.map((s) => `\`${s}\``).join(' → ')}`
        : '';

    const replyBody = [
      `已完成对 **#${triggeredBySeq}**（${cleanExcerpt ? `“${cleanExcerpt}”` : '当前任务'}）的核查与回归验证：`,
      '',
      `- **工作区产物：** 已复核 \`${firstFile}\` 的状态机边界与不变量约束，无组合逻辑环路残留。`,
      `- **执行引擎：** \`${agent?.harness ?? 'codex'}\` · 模型 \`${agent?.model ?? 'gpt-5.3-codex'}\`（站点 \`${agent?.site ?? 'laptop'}\`）。`,
      `- **回归结果：** 关联测试套件全部通过，可在右侧 **Editor** 对比变更或在 **Runs / DSH DevTools** 查看完整帧回放。${steerNote}`,
    ].join('\n');

    run.status = 'completed';
    run.deliveryStage = undefined;
    run.turnStatus = 'completed';
    run.attemptStatus = 'completed';
    run.finishedAt = nowIso();
    run.duration = '2.0s';
    run.summary = `已完成 #${triggeredBySeq} 核查并在 #${nextSeq} 回传验证报告`;
    run.streamPreview = undefined;
    run.producedPostSeq = nextSeq;
    run.events = run.events.map((e) => ({
      ...e,
      status: 'done',
      durationMs: e.durationMs ?? 520,
    }));
    run.usage = {
      inputTokens: 19_640,
      cachedInputTokens: 12_400,
      outputTokens: 1_580,
      reasoningTokens: 690,
      contextUsedTokens: 21_220,
      contextLimitTokens: agent?.contextWindow ?? 200_000,
      costUsd: 0.0368,
      tokensPerSec: 92.6,
    };

    const baseSeq = (run.lastFrameSeq ?? 4) + 1;
    const respFrame = JSON.stringify({
      event: 'step_update',
      step_update: {
        step_index: 4,
        step_type: 'agent_response',
        state: 'completed',
        duration_seconds: 0.65,
        response: run.summary,
        usage: {
          input_tokens: run.usage.inputTokens,
          cached_input_tokens: run.usage.cachedInputTokens,
          output_tokens: run.usage.outputTokens,
        },
      },
    });
    run.rawFrames = [
      ...(run.rawFrames ?? []),
      { frameSeq: baseSeq, rawJson: respFrame, createdAt: nowIso() },
    ];
    run.lastFrameSeq = baseSeq;

    const replyPost: ThreadPostItem = {
      type: 'post',
      id: `msg-${randomHex(6)}`,
      seq: nextSeq,
      author: agent?.address ?? agentAddr,
      createdAt: finishedClock,
      inReplyTo: triggeredBySeq,
      body: replyBody,
      mentions: [],
      attachments: [],
      triggeredRuns: [],
      unreadFor: [],
    };

    thread.items.push(replyPost);
    thread.updatedAt = finishedClock;

    this.emitSse(
      'run_frames',
      {
        runId,
        turnId: run.turnId,
        attemptId: run.attemptId,
        firstFrameSeq: baseSeq,
        lastFrameSeq: baseSeq,
        rawFrames: [respFrame],
      },
      threadId,
    );
    this.emitSse(
      'run_updated',
      {
        threadId,
        runId,
        turnId: run.turnId,
        attemptId: run.attemptId,
        status: 'completed',
        finishedAt: run.finishedAt,
        summary: run.summary,
        streamPreview: null,
        events: run.events,
        producedPostSeq: nextSeq,
        lastFrameSeq: run.lastFrameSeq,
      },
      threadId,
    );
    this.emitSse('post_created', { thread, post: replyPost }, threadId);
  }

  // -------------------------------------------------------------------------
  // Main HTTP Request Router (`/fed/v1/*`)
  // -------------------------------------------------------------------------

  async handleRequest(
    method: string,
    rawUrl: string,
    rawBody?: unknown,
  ): Promise<VirtualHttpResponse> {
    const parsedUrl = new URL(rawUrl, 'http://demo.chobits.local');
    const idx = parsedUrl.pathname.indexOf('/fed/v1/');
    const fedPath = idx >= 0 ? parsedUrl.pathname.slice(idx + '/fed/v1'.length) : parsedUrl.pathname;
    const segments = fedPath
      .split('/')
      .filter(Boolean)
      .map((s) => decodeURIComponent(s));
    const upper = method.toUpperCase();
    const body = (rawBody && typeof rawBody === 'object' ? rawBody : {}) as Record<
      string,
      unknown
    >;

    // 1. Bootstrap & User Onboarding
    if (upper === 'GET' && segments.length === 2 && segments[0] === 'studio' && segments[1] === 'bootstrap') {
      if (this.state.authMode.kind === 'unmapped') {
        return {
          status: 401,
          body: {
            error: 'OIDC subject is not mapped to a local Chobits handle',
            details: {
              code: 'unmapped_user',
              issuer: this.state.authMode.issuer,
              subject: this.state.authMode.subject,
            },
          },
        };
      }
      return { status: 200, body: buildBootstrapForWorld(this.state) };
    }

    if (upper === 'POST' && segments.length === 2 && segments[0] === 'users' && segments[1] === 'map') {
      const localName = String(body.local_name ?? '').trim().toLowerCase();
      const displayName = String(body.display_name ?? '').trim() || localName;
      if (!localName || !/^[a-z0-9._-]+$/i.test(localName)) {
        return {
          status: 400,
          body: { error: 'Handle must contain only letters, digits, dots, underscores, or hyphens.' },
        };
      }
      const address = `${localName}@laptop`;
      const existing = this.state.identities.find((id) => sameDemoIdentity(id.address, address));
      if (!existing) {
        const newIdentity: Identity = {
          address,
          name: localName,
          site: 'laptop',
          kind: 'human',
          displayName,
          role: '体验访客 · 本地工作站成员',
          status: 'online',
        };
        this.state.identities.push(newIdentity);
        for (const proj of this.state.projects) {
          if (proj.id === 'proj-axi' || proj.id === 'proj-fed') {
            proj.members.push({
              address,
              permission: 'talk',
              addedAt: nowShortClock(),
            });
          }
        }
      }
      this.state.viewer = existing?.address ?? address;
      this.state.authMode = { kind: 'ok' };
      this.persist();
      return {
        status: 200,
        body: { user_id: `usr-${localName}`, address: this.state.viewer },
      };
    }

    // 2. Preferences & Approval History
    if (upper === 'PATCH' && segments[0] === 'me' && segments[1] === 'preferences') {
      const prev = this.state.preferencesByViewer[this.state.viewer] ?? {
        theme: 'light',
        locale: 'zh-CN',
        editorWordWrap: false,
        compareSideBySide: true,
      };
      const next: UserPreferences = {
        ...prev,
        ...(body as Partial<UserPreferences>),
      };
      this.state.preferencesByViewer[this.state.viewer] = next;
      this.persist();
      return { status: 200, body: next };
    }

    if (upper === 'GET' && segments[0] === 'me' && segments[1] === 'approval-history') {
      return { status: 200, body: this.state.approvalHistory };
    }

    // 3. Personal Sidebar (Pins, Archives, Virtual Directories, Thread Drafts)
    if (segments[0] === 'me' && segments[1] === 'pinned-threads' && segments[2]) {
      const threadId = segments[2];
      const cur = this.state.userPinnedByViewer[this.state.viewer] ?? [];
      if (upper === 'PUT') {
        this.state.userPinnedByViewer[this.state.viewer] = cur.includes(threadId)
          ? cur
          : [threadId, ...cur];
      } else if (upper === 'DELETE') {
        this.state.userPinnedByViewer[this.state.viewer] = cur.filter((id) => id !== threadId);
      }
      this.persist();
      return { status: 204 };
    }

    if (segments[0] === 'me' && segments[1] === 'archived-threads' && segments[2]) {
      const threadId = segments[2];
      const cur = this.state.userArchivedByViewer[this.state.viewer] ?? [];
      if (upper === 'PUT') {
        this.state.userArchivedByViewer[this.state.viewer] = cur.includes(threadId)
          ? cur
          : [threadId, ...cur];
      } else if (upper === 'DELETE') {
        this.state.userArchivedByViewer[this.state.viewer] = cur.filter((id) => id !== threadId);
      }
      this.persist();
      return { status: 204 };
    }

    if (segments[0] === 'me' && segments[1] === 'thread-drafts') {
      const viewer = this.state.viewer;
      if (upper === 'POST' && segments.length === 2) {
        const created: NewThreadDraft = {
          id: `draft-${randomHex(6)}`,
          title: String(body.title ?? ''),
          prompt: String(body.prompt ?? ''),
          projectId: (body.projectId as string | null) ?? null,
          summaryAgent: (body.summaryAgent as string | null) ?? null,
          updatedAt: nowShortClock(),
        };
        this.state.userThreadDraftsByViewer[viewer] = [created];
        this.persist();
        return { status: 200, body: created };
      }
      if (segments[2] && upper === 'PUT') {
        const draftId = segments[2];
        const updated: NewThreadDraft = {
          id: draftId,
          title: String(body.title ?? ''),
          prompt: String(body.prompt ?? ''),
          projectId: (body.projectId as string | null) ?? null,
          summaryAgent: (body.summaryAgent as string | null) ?? null,
          updatedAt: nowShortClock(),
        };
        this.state.userThreadDraftsByViewer[viewer] = [updated];
        this.persist();
        return { status: 200, body: updated };
      }
      if (segments[2] && upper === 'DELETE') {
        this.state.userThreadDraftsByViewer[viewer] = [];
        this.persist();
        return { status: 204 };
      }
    }

    if (segments[0] === 'me' && (segments[1] === 'secrets' || segments[1] === 'secret-leases')) {
      return this.handleDemoSecretsRoute(upper, segments.slice(1), body);
    }

    // 4. Inbox Read & Mention Triage
    if (upper === 'POST' && segments[0] === 'inbox' && segments[1] === 'read-all') {
      for (const thread of this.state.threads) {
        for (const item of thread.items) {
          if (item.type === 'post' && item.unreadFor) {
            item.unreadFor = item.unreadFor.filter((a) => !sameDemoIdentity(a, this.state.viewer));
          }
        }
      }
      this.persist();
      return { status: 204 };
    }

    if (
      upper === 'POST' &&
      segments[0] === 'inbox' &&
      segments[1] === 'mentions' &&
      segments[2] === 'handle-all'
    ) {
      for (const thread of this.state.threads) {
        for (const item of thread.items) {
          if (item.type === 'post' && item.unhandledMentionFor) {
            item.unhandledMentionFor = item.unhandledMentionFor.filter(
              (a) => !sameDemoIdentity(a, this.state.viewer),
            );
          }
        }
      }
      this.persist();
      return { status: 204 };
    }

    // 5. Projects, Members & Project Wiki
    if (segments[0] === 'projects') {
      if (upper === 'POST' && segments.length === 1) {
        const projectId = `proj-${slugify(String(body.name ?? 'new'))}-${randomHex(3)}`;
        const initialMembers = Array.isArray(body.initialMembers)
          ? (body.initialMembers as { address: string; permission: ProjectPermission }[])
          : [];
        const project: Project = {
          id: projectId,
          name: String(body.name ?? '新建项目'),
          description: String(body.description ?? ''),
          ...(typeof body.icon === 'string' && body.icon
            ? { icon: body.icon as ProjectIconKey }
            : {}),
          ...(typeof body.color === 'string' && body.color
            ? { color: body.color as ProjectColorKey }
            : {}),
          status: 'active',
          creator: this.state.viewer,
          createdAt: nowShortClock(),
          members: initialMembers.map((m) => ({
            address: m.address,
            permission: m.permission,
            addedAt: nowShortClock(),
          })),
        };
        const overviewWiki: ProjectWikiPage = {
          slug: 'overview',
          group: '架构总览',
          title: project.name,
          body: `# ${project.name}\n\n${project.description || '欢迎使用项目知识库。支持 GFM、KaTeX 公式与 Shiki 代码高亮。'}`,
          updatedAt: nowShortClock(),
          updatedBy: this.state.viewer,
        };
        this.state.projects.unshift(project);
        this.state.wikiByProject[projectId] = [overviewWiki];
        this.persist();
        return { status: 200, body: { project, wiki: [overviewWiki] } };
      }

      const projectId = segments[1];
      const project = projectId
        ? this.state.projects.find((p) => p.id === projectId)
        : undefined;
      if (!project) {
        return { status: 404, body: { error: 'Project not found' } };
      }

      if (segments.length === 2 && upper === 'PATCH') {
        if (typeof body.name === 'string') project.name = body.name;
        if (typeof body.description === 'string') project.description = body.description;
        if (body.status === 'active' || body.status === 'archived') project.status = body.status;
        if ('icon' in body) {
          if (typeof body.icon === 'string' && body.icon) {
            project.icon = body.icon as ProjectIconKey;
          } else if (body.icon === null || body.icon === '') {
            delete project.icon;
          }
        }
        if ('color' in body) {
          if (typeof body.color === 'string' && body.color) {
            project.color = body.color as ProjectColorKey;
          } else if (body.color === null || body.color === '') {
            delete project.color;
          }
        }
        this.persist();
        return { status: 200, body: project };
      }

      if (segments.length === 2 && upper === 'DELETE') {
        const isAdmin = isDemoViewerSiteAdmin(this.state.viewer);
        if (!isAdmin && !sameDemoIdentity(project.creator, this.state.viewer)) {
          return { status: 403, body: { error: 'Only project creator or site_admin may delete a project' } };
        }
        this.state.projects = this.state.projects.filter((p) => p.id !== project.id);
        delete this.state.wikiByProject[project.id];
        this.state.threads = this.state.threads.map((t) =>
          t.projectId === project.id
            ? {
                ...t,
                projectId: null,
                pinned: false,
                pinnedAt: undefined,
                pinnedBy: undefined,
              }
            : t,
        );
        for (const [viewerKey, drafts] of Object.entries(this.state.userThreadDraftsByViewer)) {
          this.state.userThreadDraftsByViewer[viewerKey] = drafts.map((d) =>
            d.projectId === project.id ? { ...d, projectId: null } : d,
          );
        }
        this.persist();
        return { status: 204 };
      }

      if (segments[2] === 'members') {
        if (upper === 'POST' && segments.length === 3) {
          const address = String(body.address ?? '');
          const permission = (body.permission as ProjectPermission) ?? 'talk';
          const existing = project.members.find((m) => sameDemoIdentity(m.address, address));
          if (existing) {
            existing.permission = permission;
          } else {
            project.members.push({ address, permission, addedAt: nowShortClock() });
          }
          this.persist();
          return { status: 200, body: project };
        }
        if (segments[3] && upper === 'PATCH') {
          const addr = segments[3];
          const permission = (body.permission as ProjectPermission) ?? 'talk';
          project.members = project.members.map((m) =>
            sameDemoIdentity(m.address, addr) ? { ...m, permission } : m,
          );
          this.persist();
          return { status: 200, body: project };
        }
        if (segments[3] && upper === 'DELETE') {
          const addr = segments[3];
          project.members = project.members.filter((m) => !sameDemoIdentity(m.address, addr));
          this.persist();
          return { status: 204 };
        }
      }

      if (segments[2] === 'wiki') {
        const pages = this.state.wikiByProject[project.id] ?? [];
        if (upper === 'POST' && segments.length === 3) {
          const slug = String(body.slug ?? '').trim() || slugify(String(body.title ?? 'page'));
          const page: ProjectWikiPage = {
            slug,
            group: String(body.group ?? '文档'),
            title: String(body.title ?? '未命名文档'),
            body: String(body.body ?? ''),
            updatedAt: nowShortClock(),
            updatedBy: this.state.viewer,
          };
          this.state.wikiByProject[project.id] = [
            ...pages.filter((p) => p.slug !== slug),
            page,
          ];
          this.persist();
          return { status: 200, body: page };
        }
        if (segments[3] && upper === 'PUT') {
          const slug = segments[3];
          const page: ProjectWikiPage = {
            slug,
            group: String(body.group ?? '文档'),
            title: String(body.title ?? '未命名文档'),
            body: String(body.body ?? ''),
            updatedAt: nowShortClock(),
            updatedBy: this.state.viewer,
          };
          const exists = pages.some((p) => p.slug === slug);
          this.state.wikiByProject[project.id] = exists
            ? pages.map((p) => (p.slug === slug ? page : p))
            : [...pages, page];
          this.persist();
          return { status: 200, body: page };
        }
        if (segments[3] && upper === 'DELETE') {
          this.state.wikiByProject[project.id] = pages.filter((p) => p.slug !== segments[3]);
          this.persist();
          return { status: 204 };
        }
      }
    }

    // 6. Turns Frames & Activity Replay
    if (upper === 'GET' && segments[0] === 'turns' && segments[1]) {
      const turnId = segments[1];
      let matchedRun: ThreadRunItem | undefined;
      for (const thread of this.state.threads) {
        for (const item of thread.items) {
          if (item.type === 'run' && (item.turnId === turnId || item.runId === turnId)) {
            matchedRun = item;
            break;
          }
        }
        if (matchedRun) break;
      }
      if (!matchedRun) {
        return { status: 404, body: { error: 'Turn not found' } };
      }

      if (segments[2] === 'frames') {
        const afterSeq = Number.parseInt(parsedUrl.searchParams.get('after_seq') ?? '0', 10) || 0;
        const frames = (matchedRun.rawFrames ?? [])
          .filter((f) => f.frameSeq > afterSeq)
          .map((f) => ({
            frame_seq: f.frameSeq,
            raw_json: f.rawJson,
            created_at: f.createdAt,
          }));
        const res: TurnFramesResponse = {
          turn_id: turnId,
          attempt_id: matchedRun.attemptId ?? null,
          last_frame_seq: matchedRun.lastFrameSeq ?? frames.length,
          frames,
        };
        return { status: 200, body: res };
      }

      if (segments[2] === 'activities') {
        const afterSeq = Number.parseInt(parsedUrl.searchParams.get('after_seq') ?? '0', 10) || 0;
        const allActivities: ActivityPage['activities'] = [
          {
            activity_seq: 1,
            event: { kind: 'run', status: 'running', time: matchedRun.startedAt },
          },
          ...matchedRun.events.map((ev, i) => ({
            activity_seq: i + 2,
            event: ev,
          })),
        ];
        if (matchedRun.status !== 'running') {
          allActivities.push({
            activity_seq: allActivities.length + 1,
            event: {
              kind: 'run',
              status: matchedRun.status,
              time: matchedRun.finishedAt ?? matchedRun.startedAt,
            },
          });
        }
        const res: ActivityPage = {
          turn_id: turnId,
          attempt_id:
            parsedUrl.searchParams.get('attempt_id') ?? matchedRun.attemptId ?? 'att-1',
          activities: allActivities.filter((a) => a.activity_seq > afterSeq),
          has_more: false,
        };
        return { status: 200, body: res };
      }
    }

    // 7. Threads, Posts, Runs & Workspace Files/Git
    if (segments[0] === 'threads') {
      if (upper === 'POST' && segments.length === 1) {
        return this.handleCreateThread(body);
      }

      const threadId = segments[1];
      const thread = threadId
        ? this.state.threads.find((t) => t.id === threadId)
        : undefined;
      if (!thread) {
        return { status: 404, body: { error: 'Thread not found' } };
      }

      if (segments.length === 2 && upper === 'GET') {
        return { status: 200, body: thread };
      }

      if (segments.length === 2 && upper === 'PATCH') {
        if (body.status === 'open' || body.status === 'closed') thread.status = body.status;
        if ('projectId' in body) thread.projectId = (body.projectId as string | null) ?? null;
        if (typeof body.title === 'string') thread.title = body.title;
        if (Array.isArray(body.labels)) thread.labels = body.labels.map(String);
        thread.updatedAt = nowShortClock();
        this.persist();
        return { status: 200, body: thread };
      }

      if (segments[2] === 'pin') {
        if (upper === 'PUT') {
          thread.pinned = true;
          thread.pinnedBy = this.state.viewer;
          thread.pinnedAt = nowShortClock();
        } else if (upper === 'DELETE') {
          thread.pinned = false;
          thread.pinnedBy = undefined;
          thread.pinnedAt = undefined;
        }
        this.persist();
        return { status: 200, body: thread };
      }

      if (segments[2] === 'posts' && segments.length === 3 && upper === 'POST') {
        return this.handleCreatePost(thread, body);
      }

      if (
        segments[2] === 'posts' &&
        segments[3] &&
        segments[4] === 'mention-handled' &&
        upper === 'POST'
      ) {
        const seq = Number.parseInt(segments[3], 10);
        for (const item of thread.items) {
          if (item.type === 'post' && item.seq === seq && item.unhandledMentionFor) {
            item.unhandledMentionFor = item.unhandledMentionFor.filter(
              (a) => !sameDemoIdentity(a, this.state.viewer),
            );
          }
        }
        this.persist();
        return { status: 204 };
      }

      if (segments[2] === 'read' && upper === 'POST') {
        for (const item of thread.items) {
          if (item.type === 'post' && item.unreadFor) {
            item.unreadFor = item.unreadFor.filter((a) => !sameDemoIdentity(a, this.state.viewer));
          }
        }
        this.persist();
        return { status: 204 };
      }

      if (segments[2] === 'summary-agent' && upper === 'PUT') {
        thread.summaryAgent = (body.agentAddress as string | null) ?? null;
        this.persist();
        return { status: 200, body: thread };
      }

      if (segments[2] === 'summary' && segments[3] === 'refresh' && upper === 'POST') {
        const posts = thread.items.filter((i): i is ThreadPostItem => i.type === 'post');
        const maxSeq = posts.reduce((m, p) => Math.max(m, p.seq), 0);
        const recent = posts.slice(-3);
        const bullets = recent
          .map(
            (p) =>
              `- **#${p.seq} (${formatMentionHandle(p.author)})：** ${p.body.replace(/\s+/g, ' ').slice(0, 86)}`,
          )
          .join('\n');
        let resolvedAgent = thread.summaryAgent;
        if (!resolvedAgent) {
          for (let idx = posts.length - 1; idx >= 0; idx -= 1) {
            const p = posts[idx]!;
            const isAgent = this.state.identities.some(
              (id) => id.kind === 'agent' && !id.archived && sameDemoIdentity(id.address, p.author),
            );
            if (isAgent) {
              resolvedAgent = p.author;
              break;
            }
          }
        }
        const viaLabel = resolvedAgent
          ? `${formatMentionHandle(resolvedAgent)} \`/btw\` 旁路会话复用`
          : '`/btw` 自动汇总';
        thread.summary = `**最新自动摘要（共 ${posts.length} 帖 · ${viaLabel}）：**\n\n${bullets}`;
        thread.summaryUpdatedAt = nowShortClock();
        thread.summaryPostSeq = maxSeq;
        this.persist();
        this.emitSse(
          'thread_summary_updated',
          {
            threadId: thread.id,
            summary: thread.summary,
            summaryPostSeq: thread.summaryPostSeq,
          },
          thread.id,
        );
        return { status: 200, body: thread };
      }

      if (segments[2] === 'summary' && segments.length === 3 && upper === 'PUT') {
        const trimmed = String(body.summary ?? '').trim();
        const maxSeq = thread.items.reduce(
          (m, item) => (item.type === 'post' ? Math.max(m, item.seq) : m),
          0,
        );
        thread.summary = trimmed;
        thread.summaryUpdatedAt = trimmed ? nowShortClock() : null;
        thread.summaryPostSeq = trimmed ? maxSeq : 0;
        this.persist();
        return { status: 200, body: thread };
      }

      if (segments[2] === 'participants' && segments[3]) {
        const addr = segments[3];
        if (upper === 'PUT') {
          const subscribed = Boolean(body.subscribed);
          const triggerPolicy = body.triggerPolicy
            ? normalizeTriggerPolicy(String(body.triggerPolicy))
            : undefined;
          const idx = thread.participants.findIndex((p) => sameDemoIdentity(p.address, addr));
          if (idx >= 0) {
            thread.participants[idx] = {
              ...thread.participants[idx]!,
              subscribed,
              ...(triggerPolicy ? { triggerPolicy: triggerPolicy as AgentTriggerPolicy } : {}),
            };
          } else {
            thread.participants.push({
              address: addr,
              subscribed,
              ...(triggerPolicy ? { triggerPolicy: triggerPolicy as AgentTriggerPolicy } : {}),
            });
          }
          this.persist();
          return { status: 200, body: thread };
        }
        if (upper === 'DELETE') {
          thread.participants = thread.participants.filter(
            (p) => !sameDemoIdentity(p.address, addr),
          );
          this.persist();
          return { status: 200, body: thread };
        }
      }

      if (segments[2] === 'runs' && segments[3] && segments[4] && upper === 'POST') {
        const runId = segments[3];
        const action = segments[4];
        const run = thread.items.find(
          (i): i is ThreadRunItem => i.type === 'run' && i.runId === runId,
        );
        if (!run) {
          return { status: 404, body: { error: 'Run not found' } };
        }
        if (action === 'steer') {
          const instruction = String(body.instruction ?? '').trim();
          if (instruction) {
            const existing = this.runSteers.get(runId) ?? [];
            this.runSteers.set(runId, [...existing, instruction]);
            run.streamPreview = `已接收实时引导：${instruction}`;
            run.events.push({
              id: `ev-steer-${randomHex(4)}`,
              time: nowShortClock(),
              kind: 'mail',
              status: 'done',
              label: 'steer_directive',
              detail: `${formatMentionHandle(this.state.viewer)}：${instruction}`,
            });
            // If this was a static pre-seeded running item without an active timer, complete it shortly
            if (!this.runTimers.has(runId)) {
              this.scheduleSimulatedAgentRun(
                thread.id,
                runId,
                run.agent,
                run.triggeredBySeq,
                instruction,
              );
            }
          }
          this.persist();
          return { status: 200, body: { ok: true } };
        }
        if (action === 'cancel') {
          this.clearRunTimer(runId);
          run.status = 'cancelled';
          run.deliveryStage = undefined;
          run.duration = '已取消';
          run.streamPreview = undefined;
          this.emitSse(
            'run_updated',
            {
              threadId: thread.id,
              runId,
              status: 'cancelled',
              streamPreview: null,
            },
            thread.id,
          );
          return { status: 200, body: { ok: true } };
        }
        if (action === 'reconcile') {
          this.clearRunTimer(runId);
          const outcome = body.outcome as ThreadRunItem['status'];
          run.status = outcome || 'completed';
          run.deliveryStage = undefined;
          if (typeof body.summary === 'string' && body.summary.trim()) {
            run.summary = body.summary.trim();
          }
          this.persist();
          return { status: 200, body: { ok: true } };
        }
      }

      // Workspace Files & Git
      if (segments[2] === 'files' && segments.length === 3 && upper === 'GET') {
        return {
          status: 200,
          body: {
            files: this.state.filesByThread[thread.id] ?? [],
            folders: this.state.foldersByThread[thread.id] ?? [],
          },
        };
      }

      if (segments[2] === 'files' && segments[3] && upper === 'PUT') {
        const filePath = segments.slice(3).join('/');
        const content = String(body.content ?? '');
        const files = this.state.filesByThread[thread.id] ?? [];
        const updatedFile: WorkspaceFile = {
          path: filePath,
          content,
          savedContent: content,
          updatedAt: nowShortClock(),
        };
        const exists = files.some((f) => f.path === filePath);
        this.state.filesByThread[thread.id] = exists
          ? files.map((f) => (f.path === filePath ? updatedFile : f))
          : [...files, updatedFile];
        this.persist();
        return { status: 200, body: updatedFile };
      }

      if (segments[2] === 'folders' && upper === 'POST') {
        const folderPath = String(body.path ?? '').trim();
        const cur = this.state.foldersByThread[thread.id] ?? [];
        if (folderPath && !cur.includes(folderPath)) {
          this.state.foldersByThread[thread.id] = [...cur, folderPath].sort();
        }
        this.persist();
        return { status: 200, body: { path: folderPath } };
      }

      if (segments[2] === 'files-rename' && upper === 'POST') {
        const fromPath = String(body.fromPath ?? '');
        const toPath = String(body.toPath ?? '');
        const files = this.state.filesByThread[thread.id] ?? [];
        this.state.filesByThread[thread.id] = files.map((f) => {
          if (f.path === fromPath) return { ...f, path: toPath };
          if (f.path.startsWith(`${fromPath}/`)) {
            return { ...f, path: `${toPath}${f.path.slice(fromPath.length)}` };
          }
          return f;
        });
        this.persist();
        return { status: 200, body: { fromPath, toPath } };
      }

      if (segments[2] === 'files' && segments.length === 3 && upper === 'DELETE') {
        const paths = Array.isArray(body.paths) ? body.paths.map(String) : [];
        const files = this.state.filesByThread[thread.id] ?? [];
        this.state.filesByThread[thread.id] = files.filter(
          (f) => !paths.some((p) => f.path === p || f.path.startsWith(`${p}/`)),
        );
        this.persist();
        return { status: 204 };
      }

      if (segments[2] === 'git' && segments[3] === 'status' && upper === 'GET') {
        const git: WorkspaceGitRepo = this.state.gitByThread[thread.id] ?? {
          branch: 'main',
          commit: '8f3a1c9',
          headFiles: {},
        };
        return { status: 200, body: git };
      }
    }

    // 8. Gate Policies, Holds, Resource Shares & Peer Pairing
    if (segments[0] === 'gate') {
      if (segments[1] === 'senders' && segments[2] && segments[3] === 'pause' && upper === 'POST') {
        this.state.mailGatePolicy.pausedSenders[segments[2]] = {
          paused: true,
          reason: String(body.reason ?? '由管理员在演示台手动暂停'),
        };
        this.persist();
        return { status: 200, body: { ok: true } };
      }
      if (
        segments[1] === 'senders' &&
        segments[2] &&
        segments[3] === 'resume' &&
        upper === 'POST'
      ) {
        delete this.state.mailGatePolicy.pausedSenders[segments[2]];
        this.persist();
        return { status: 200, body: { ok: true } };
      }
      if (segments[1] === 'inbound-policy' && upper === 'POST') {
        const target = String(body.target ?? '');
        const holdInbound = Boolean(body.holdInbound ?? body.hold_inbound);
        if (target) {
          this.state.mailGatePolicy.inboundHoldTargets[target] = holdInbound;
        }
        this.persist();
        return { status: 200, body: { ok: true } };
      }
    }

    if (
      segments[0] === 'studio' &&
      segments[1] === 'holds' &&
      segments[2] &&
      segments[3] === 'decision' &&
      upper === 'POST'
    ) {
      return this.handleHoldDecision(segments[2], body as unknown as HoldDecisionRequest);
    }

    if (segments[0] === 'resources' && segments[1] === 'shares') {
      if (upper === 'POST' && segments.length === 2) {
        const resourceAddress = String(body.resourceAddress ?? '');
        const granteeAddress = String(body.granteeAddress ?? '');
        const created: ResourceShare = {
          id: `share-${randomHex(6)}`,
          resourceAddress,
          grantorAddress: this.state.viewer,
          granteeAddress,
          policy: '1w',
          active: true,
          createdAt: nowIso(),
          updatedAt: nowIso(),
        };
        this.state.resourceShares.push(created);
        this.persist();
        return { status: 200, body: created };
      }
      if (segments[2] === 'policy' && upper === 'PUT') {
        const resourceAddress = String(body.resourceAddress ?? '');
        const granteeAddress = String(body.granteeAddress ?? '');
        const policy = (body.policy as ResourceSharePolicy) ?? 'always_ask';
        let matched = this.state.resourceShares.find(
          (s) =>
            sameDemoIdentity(s.resourceAddress, resourceAddress) &&
            sameDemoIdentity(s.granteeAddress, granteeAddress),
        );
        if (matched) {
          matched.policy = policy;
          matched.active = policy !== 'always_ask';
          matched.updatedAt = nowIso();
        } else {
          matched = {
            id: `share-${randomHex(6)}`,
            resourceAddress,
            grantorAddress: this.state.viewer,
            granteeAddress,
            policy,
            active: policy !== 'always_ask',
            createdAt: nowIso(),
            updatedAt: nowIso(),
          };
          this.state.resourceShares.push(matched);
        }
        this.persist();
        return { status: 200, body: matched };
      }
      if (segments[2] && upper === 'DELETE') {
        this.state.resourceShares = this.state.resourceShares.filter((s) => s.id !== segments[2]);
        this.persist();
        return { status: 204 };
      }
    }

    // 9. Studio Workers, Agents, Account Slots, Web PTY Login & Teams
    if (segments[0] === 'studio') {
      if (segments[1] === 'workers' && upper === 'GET') {
        return { status: 200, body: this.state.workerResources };
      }

      if (segments[1] === 'predict' && segments[2] === 'complete' && upper === 'POST') {
        return await this.handleWordPredictComplete(body);
      }

      if (segments[1] === 'agents') {
        if (upper === 'POST' && segments.length === 2) {
          return this.handleSpawnAgent(body as unknown as SpawnAgentInput);
        }
        if (segments[2] && segments.length === 3 && upper === 'PATCH') {
          return this.handleUpdateAgent(segments[2], body as unknown as UpdateAgentInput);
        }
        if (segments[2] && segments[3] === 'archive' && upper === 'POST') {
          const agent = this.state.identities.find((i) => sameDemoIdentity(i.address, segments[2]));
          if (!agent) return { status: 404, body: { error: 'Agent not found' } };
          agent.status = 'archived';
          agent.archived = true;
          agent.archivedAt = nowIso();
          this.persist();
          return { status: 200, body: agent };
        }
      }

      if (segments[1] === 'worker-accounts') {
        if (segments[2] === 'login-sessions') {
          return this.handleWorkerLoginRoute(upper, segments.slice(3), body);
        }
        return this.handleWorkerAccountsRoute(upper, segments.slice(2), body);
      }

      if (segments[1] === 'teams') {
        return this.handleTeamsRoute(upper, segments.slice(2), body);
      }
    }

    if (segments[0] === 'cronjobs') {
      return this.handleCronjobsRoute(upper, segments.slice(1), body);
    }

    return { status: 200, body: { ok: true } };
  }

  private personaPredictKey(viewer: string): string {
    const parsed = parseIdentityAddress(viewer);
    return `${parsed.name.toLowerCase()}@${parsed.site.toLowerCase()}`;
  }

  private async handleWordPredictComplete(
    body: Record<string, unknown>,
  ): Promise<VirtualHttpResponse> {
    const rawPrefix = typeof body.prefix === 'string' ? body.prefix : '';
    const before = typeof body.before === 'string' ? body.before : '';
    const viewer = this.state.viewer;
    const personaKey = this.personaPredictKey(viewer);

    const result = await this.predictRuntime.complete(
      personaKey,
      before,
      rawPrefix,
      () => {
        const authored: string[] = [];
        for (const th of this.state.threads) {
          for (const item of th.items) {
            if (item.type === 'post' && sameDemoIdentity(item.author, viewer)) {
              authored.push(item.body);
            }
          }
        }
        return authored;
      },
    );
    return { status: 200, body: result };
  }

  private handleCreateThread(body: Record<string, unknown>): VirtualHttpResponse {
    const prompt = String(body.prompt ?? '').trim();
    const rawTitle = String(body.title ?? '').trim();
    const title = rawTitle || prompt.slice(0, 64) || '新建演示话题';
    const projectId = (body.projectId as string | null) ?? null;
    const summaryAgent = (body.summaryAgent as string | null) ?? null;

    let spawnedAgent: Identity | undefined;
    if (body.spawnAgent && typeof body.spawnAgent === 'object') {
      const spawnRes = this.handleSpawnAgent(body.spawnAgent as SpawnAgentInput);
      if (spawnRes.status === 200 && spawnRes.body) {
        spawnedAgent = spawnRes.body as Identity;
      }
    }

    const maxIid = this.state.threads.reduce((m, t) => Math.max(m, t.iid), 58);
    const nextIid = maxIid + 1;
    const threadId = `th-${nextIid}`;
    const createdAt = nowShortClock();
    const mentions = extractMentions(prompt, this.state.identities);
    if (spawnedAgent && !mentions.includes(spawnedAgent.address)) {
      mentions.push(spawnedAgent.address);
    }

    const participants: Thread['participants'] = [
      { address: this.state.viewer, subscribed: true },
    ];
    for (const m of mentions) {
      if (sameDemoIdentity(m, this.state.viewer)) continue;
      const id = this.state.identities.find((i) => sameDemoIdentity(i.address, m));
      if (id?.kind === 'agent') {
        participants.push({ address: id.address, subscribed: true, triggerPolicy: 'mention' });
      } else if (id) {
        participants.push({ address: id.address, subscribed: true });
      }
    }

    const firstPost: ThreadPostItem = {
      type: 'post',
      id: `msg-${nextIid}-01`,
      seq: 1,
      author: this.state.viewer,
      createdAt,
      inReplyTo: null,
      body: prompt || title,
      mentions,
      attachments: [],
      triggeredRuns: [],
    };

    const thread: Thread = {
      id: threadId,
      iid: nextIid,
      projectId,
      hostSite: parseIdentityAddress(this.state.viewer).site || 'laptop',
      title,
      status: 'open',
      starter: this.state.viewer,
      createdAt,
      updatedAt: createdAt,
      labels: ['交互演示'],
      summaryAgent,
      summary: '',
      summaryUpdatedAt: null,
      participants,
      items: [firstPost],
    };

    const files: WorkspaceFile[] = [
      {
        path: 'README.md',
        content: `# ${title}\n\n由 @${this.state.viewer} 在 Chobits Studio 交互演示中创建。\n`,
        savedContent: `# ${title}\n\n由 @${this.state.viewer} 在 Chobits Studio 交互演示中创建。\n`,
        updatedAt: createdAt,
      },
    ];
    const git: WorkspaceGitRepo = {
      branch: 'main',
      commit: randomHex(7),
      headFiles: {
        'README.md': `# ${title}\n`,
      },
    };

    this.state.threads.unshift(thread);
    this.state.filesByThread[threadId] = files;
    this.state.foldersByThread[threadId] = [];
    this.state.gitByThread[threadId] = git;

    for (const m of mentions) {
      const id = this.state.identities.find((i) => sameDemoIdentity(i.address, m));
      if (id?.kind === 'agent') {
        const run = this.createRunningItem(thread, id.address, 1);
        firstPost.triggeredRuns.push(run.runId);
        thread.items.push(run);
        this.scheduleSimulatedAgentRun(threadId, run.runId, id.address, 1, firstPost.body);
      }
    }

    this.predictRuntime.observeIfHydrated(
      this.personaPredictKey(this.state.viewer),
      firstPost.body,
    );
    if (rawTitle && rawTitle !== firstPost.body) {
      this.predictRuntime.observeIfHydrated(
        this.personaPredictKey(this.state.viewer),
        rawTitle,
      );
    }

    this.persist();
    return { status: 200, body: { thread, files, git } };
  }

  private handleCreatePost(thread: Thread, body: Record<string, unknown>): VirtualHttpResponse {
    const postBody = String(body.body ?? '').trim();
    const inReplyTo =
      typeof body.inReplyTo === 'number' ? body.inReplyTo : null;
    const attachments = Array.isArray(body.attachments)
      ? (body.attachments as Attachment[])
      : [];
    const skippedTargets = Array.isArray(body.skippedTargets)
      ? body.skippedTargets.map(String)
      : [];
    const skippedMap: Record<string, boolean> = {};
    for (const s of skippedTargets) {
      skippedMap[s] = true;
    }

    const plan = computeWakePlan(
      thread,
      postBody,
      this.state.viewer,
      this.state.identities,
      skippedMap,
    );
    const mentions = extractMentions(postBody, this.state.identities);
    const nextSeq = getMaxPostSeq(thread) + 1;
    const createdAt = nowShortClock();

    const newPost: ThreadPostItem = {
      type: 'post',
      id: `msg-${randomHex(6)}`,
      seq: nextSeq,
      author: this.state.viewer,
      createdAt,
      inReplyTo,
      body: postBody,
      mentions,
      attachments,
      triggeredRuns: [],
      unreadFor: plan.humans.filter((h) => !h.skipped).map((h) => h.address),
      unhandledMentionFor: plan.humans
        .filter((h) => !h.skipped && h.reason === 'mention')
        .map((h) => h.address),
    };

    if (!thread.participants.some((p) => sameDemoIdentity(p.address, this.state.viewer))) {
      thread.participants.push({ address: this.state.viewer, subscribed: true });
    }

    const createdRuns: ThreadRunItem[] = [];
    const createdHolds: MailGateHold[] = [];

    for (const wakeAgent of plan.agents) {
      if (wakeAgent.skipped) continue;
      const agent = this.state.identities.find((id) =>
        sameDemoIdentity(id.address, wakeAgent.address),
      );
      if (!agent || agent.kind !== 'agent') continue;

      if (!thread.participants.some((p) => sameDemoIdentity(p.address, agent.address))) {
        thread.participants.push({
          address: agent.address,
          subscribed: true,
          triggerPolicy: 'mention',
        });
      }

      const gateCheck = this.shouldHoldAgentWake(this.state.viewer, agent);
      if (gateCheck.hold) {
        const worker = this.state.workerResources.find(
          (w) => w.address === agent.workerAddress,
        );
        const hold: MailGateHold = {
          id: `hold-${thread.iid}-${randomHex(4)}`,
          threadId: thread.id,
          triggeredBySeq: nextSeq,
          direction: 'outbound',
          messageId: `env-${randomHex(8)}`,
          sender: this.state.viewer,
          senderHarness: 'studio',
          senderSite: parseIdentityAddress(this.state.viewer).site || 'laptop',
          recipient: worker?.address ?? agent.address,
          recipientHarness: agent.harness ?? 'omp',
          recipientSite: agent.site,
          scope: 'resource-owner',
          payloadPreview: postBody.slice(0, 240),
          attachmentPaths: attachments.map((a) => a.path),
          revision: 1,
          contentHash: `sha256:${randomHex(12)}`,
          recipientsHash: `sha256:${randomHex(8)}`,
          attachmentsHash: `sha256:${randomHex(8)}`,
          reason: gateCheck.reason,
          status: 'pending',
          createdAt,
          approvers: worker?.owners.length ? worker.owners : [this.state.viewer],
        };
        this.state.mailHolds.push(hold);
        createdHolds.push(hold);
      } else {
        const run = this.createRunningItem(thread, agent.address, nextSeq);
        newPost.triggeredRuns.push(run.runId);
        createdRuns.push(run);
      }
    }

    thread.items.push(newPost, ...createdRuns);
    thread.updatedAt = createdAt;
    this.predictRuntime.observeIfHydrated(
      this.personaPredictKey(this.state.viewer),
      newPost.body,
    );
    this.persist();

    for (const hold of createdHolds) {
      this.emitSse('hold_created', { hold, thread }, thread.id);
    }
    for (const run of createdRuns) {
      this.scheduleSimulatedAgentRun(thread.id, run.runId, run.agent, nextSeq, postBody);
    }

    return {
      status: 200,
      body: {
        thread,
        post: newPost,
        runs: createdRuns,
        holds: createdHolds,
      },
    };
  }

  private handleHoldDecision(holdId: string, req: HoldDecisionRequest): VirtualHttpResponse {
    const hold = this.state.mailHolds.find((h) => h.id === holdId);
    if (!hold) {
      return { status: 404, body: { error: 'Hold not found' } };
    }
    const thread = this.state.threads.find((t) => t.id === hold.threadId);
    const decidedAt = nowShortClock();
    hold.status = req.action === 'release' ? 'released' : 'rejected';
    hold.decidedBy = this.state.viewer;
    hold.decidedAt = decidedAt;

    const policyApplied: ResourceSharePolicy =
      req.action === 'release' ? (req.grant_policy ?? 'always_ask') : 'always_ask';

    const record: ApprovalHistoryItem = {
      id: `aph-${randomHex(6)}`,
      holdId: hold.id,
      threadId: hold.threadId,
      threadIid: thread?.iid,
      threadTitle: thread?.title,
      resourceAddress: hold.recipient,
      requesterAddress: hold.sender,
      approverAddress: this.state.viewer,
      decision: req.action === 'release' ? 'approved' : 'rejected',
      policyApplied: req.action === 'release' ? policyApplied : undefined,
      reason: hold.reason,
      createdAt: nowIso(),
    };
    this.state.approvalHistory.unshift(record);

    if (req.action === 'release' && policyApplied !== 'always_ask') {
      const existing = this.state.resourceShares.find(
        (s) =>
          sameDemoIdentity(s.resourceAddress, hold.recipient) &&
          sameDemoIdentity(s.granteeAddress, hold.sender),
      );
      if (existing) {
        existing.policy = policyApplied;
        existing.active = true;
        existing.updatedAt = nowIso();
      } else {
        this.state.resourceShares.push({
          id: `share-${randomHex(6)}`,
          resourceAddress: hold.recipient,
          grantorAddress: this.state.viewer,
          granteeAddress: hold.sender,
          policy: policyApplied,
          active: true,
          createdAt: nowIso(),
          updatedAt: nowIso(),
        });
      }
    }

    if (thread) {
      const eventItem: ThreadEventItem = {
        type: 'event',
        id: `ev-hold-${randomHex(5)}`,
        createdAt: decidedAt,
        actor: this.state.viewer,
        action:
          req.action === 'release'
            ? `已放行 Mail Gate 门禁（资源 @${hold.recipient} · 策略：${policyApplied}）`
            : `已拒绝 Mail Gate 门禁请求（资源 @${hold.recipient}）`,
      };
      thread.items.push(eventItem);
      thread.updatedAt = decidedAt;

      if (req.action === 'release') {
        const targetAgent =
          this.state.identities.find(
            (id) =>
              id.kind === 'agent' &&
              (sameDemoIdentity(id.address, hold.recipient) ||
                sameDemoIdentity(id.workerAddress, hold.recipient)),
          ) ?? this.state.identities.find((id) => id.kind === 'agent');
        if (targetAgent) {
          const run = this.createRunningItem(thread, targetAgent.address, hold.triggeredBySeq);
          thread.items.push(run);
          this.scheduleSimulatedAgentRun(
            thread.id,
            run.runId,
            targetAgent.address,
            hold.triggeredBySeq,
            hold.payloadPreview,
          );
        }
      }
    }

    this.emitSse('hold_decided', { hold, thread, approvalRecord: record }, hold.threadId);
    return { status: 200, body: { hold, thread } };
  }

  private handleSpawnAgent(input: SpawnAgentInput): VirtualHttpResponse {
    const worker = this.state.workerResources.find((w) => w.address === input.workerAddress);
    if (!worker) {
      return { status: 400, body: { error: 'Worker resource not found' } };
    }
    const baseName =
      input.name?.trim() || `${worker.harness}-${randomHex(3)}`;
    const address = `${baseName}@${worker.site}`;
    const originThread = input.originThreadId
      ? this.state.threads.find((t) => t.id === input.originThreadId)
      : undefined;

    const created: Identity = {
      address,
      name: baseName,
      site: worker.site,
      kind: 'agent',
      displayName: input.displayName?.trim() || baseName,
      role: `由 @${this.state.viewer} 动态拉起的 ${worker.harness} 智能体实例`,
      harness: worker.harness,
      model: input.model?.trim() || worker.defaultModel || 'gpt-6.3-astra',
      contextWindow: 256_000,
      sandboxMode: input.sandboxMode || 'workspace-write',
      reasoningEffort:
        (input.reasoningEffort as Identity['reasoningEffort']) || 'high',
      status: 'online',
      workerAddress: worker.address,
      accountSlotId: input.accountSlotId,
      creator: this.state.viewer,
      archived: false,
      originThreadId: originThread?.id,
      originThreadIid: originThread?.iid,
      originThreadTitle: originThread?.title,
      workingThreads: originThread
        ? [{ id: originThread.id, iid: originThread.iid, title: originThread.title }]
        : [],
    };
    this.state.identities.push(created);
    this.emitSse('agent_spawned', { agent: created });
    return { status: 200, body: created };
  }

  private handleUpdateAgent(addr: string, input: UpdateAgentInput): VirtualHttpResponse {
    const agent = this.state.identities.find((id) => sameDemoIdentity(id.address, addr));
    if (!agent) {
      return { status: 404, body: { error: 'Agent not found' } };
    }
    const oldAddress = agent.address;
    if (input.name?.trim()) {
      agent.name = input.name.trim();
      agent.address = `${agent.name}@${agent.site}`;
    }
    if (input.displayName?.trim()) {
      agent.displayName = input.displayName.trim();
    }
    if (input.model?.trim()) {
      agent.model = input.model.trim();
    }
    if (input.reasoningEffort) {
      agent.reasoningEffort = input.reasoningEffort as Identity['reasoningEffort'];
    }
    if (input.sandboxMode?.trim()) {
      agent.sandboxMode = input.sandboxMode.trim();
    }
    if (agent.address !== oldAddress) {
      for (const thread of this.state.threads) {
        if (thread.summaryAgent === oldAddress) thread.summaryAgent = agent.address;
        thread.participants = thread.participants.map((p) =>
          p.address === oldAddress ? { ...p, address: agent.address } : p,
        );
      }
    }
    this.emitSse('agent_updated', { agent });
    return { status: 200, body: agent };
  }

  private handleWorkerAccountsRoute(
    method: string,
    sub: string[],
    body: Record<string, unknown>,
  ): VirtualHttpResponse {
    const viewer = this.state.viewer;
    const isAdmin = isDemoViewerSiteAdmin(viewer);

    if (method === 'GET' && sub.length === 0) {
      const computed = this.state.workerAccounts.map((s) =>
        computeAccountSlotForViewer(s, viewer, this.state.teams, isAdmin),
      );
      return { status: 200, body: computed };
    }

    const slotId = sub[0];
    const slot = slotId
      ? this.state.workerAccounts.find((s) => s.id === slotId)
      : undefined;
    if (!slot) {
      return { status: 404, body: { error: 'Worker account slot not found' } };
    }

    if (method === 'PATCH' && sub.length === 1) {
      const patch = body as UpdateWorkerAccountSlotPatch;
      if (typeof patch.label === 'string') slot.label = patch.label;
      if (patch.localPolicy) slot.localPolicy = patch.localPolicy;
      if (Array.isArray(patch.teamIds)) slot.teamIds = patch.teamIds;
      if (patch.externalPolicy) slot.externalPolicy = patch.externalPolicy;
      if (Array.isArray(patch.delegations)) slot.delegations = patch.delegations;
      slot.updatedAt = nowIso();
      const computed = computeAccountSlotForViewer(slot, viewer, this.state.teams, isAdmin);
      this.emitSse('worker_accounts_updated', {
        accounts: this.state.workerAccounts.map((s) =>
          computeAccountSlotForViewer(s, viewer, this.state.teams, isAdmin),
        ),
      });
      return { status: 200, body: computed };
    }

    if (method === 'POST' && sub[1] === 'logout') {
      slot.health = 'logged_out';
      slot.remainingPct = 0;
      slot.quotaHint = '已登出 CLI 凭据 — 可随时点击重新登录恢复';
      slot.updatedAt = nowIso();
      const computed = computeAccountSlotForViewer(slot, viewer, this.state.teams, isAdmin);
      this.emitSse('worker_accounts_updated', {
        accounts: this.state.workerAccounts.map((s) =>
          computeAccountSlotForViewer(s, viewer, this.state.teams, isAdmin),
        ),
      });
      return { status: 200, body: computed };
    }

    if (method === 'POST' && sub[1] === 'borrow') {
      const computed = computeAccountSlotForViewer(slot, viewer, this.state.teams, isAdmin);
      if (computed.viewerAccess === 'allow') {
        const res: BorrowWorkerAccountResponse = { status: 'already_allowed' };
        return { status: 200, body: res };
      }
      const targetThread = this.state.threads[0];
      const holdId = `hold-borrow-${randomHex(5)}`;
      if (targetThread) {
        const hold: MailGateHold = {
          id: holdId,
          threadId: targetThread.id,
          triggeredBySeq: getMaxPostSeq(targetThread) || 1,
          direction: 'outbound',
          messageId: `env-borrow-${randomHex(6)}`,
          sender: viewer,
          senderHarness: 'studio',
          senderSite: parseIdentityAddress(viewer).site || 'laptop',
          recipient: slot.resourceAddress,
          recipientHarness: slot.harness,
          recipientSite: slot.originSite,
          scope: 'resource-owner',
          payloadPreview:
            String(body.reason ?? '').trim() ||
            `请求临时借用账号槽位「${slot.label}」执行工作区验证任务`,
          attachmentPaths: [],
          revision: 1,
          contentHash: `sha256:${randomHex(10)}`,
          recipientsHash: `sha256:${randomHex(8)}`,
          attachmentsHash: `sha256:${randomHex(8)}`,
          reason: `@${viewer} 请求借用归属于 @${slot.ownerAddress} 的账号槽位 ${slot.label}`,
          status: 'pending',
          createdAt: nowShortClock(),
          approvers: [slot.ownerAddress],
        };
        this.state.mailHolds.push(hold);
        this.emitSse('hold_created', { hold, thread: targetThread }, targetThread.id);
      }
      const res: BorrowWorkerAccountResponse = { status: 'hold_created', holdId };
      return { status: 200, body: res };
    }

    return { status: 404, body: { error: 'Unknown worker-accounts route' } };
  }

  private commitDemoLoginSlot(
    session: WorkerLoginSession,
    viewer: string,
    isAdmin: boolean,
    quotaHint: string,
    accessOverride?: { localPolicy: SlotLocalPolicy; teamIds: string[] },
  ): WorkerAccountSlot {
    let slot = this.state.workerAccounts.find((s) => s.id === session.targetSlotId);
    if (slot) {
      slot.health = 'ready';
      slot.remainingPct = 100;
      slot.label = session.label || slot.label;
      slot.quotaHint = quotaHint;
      if (accessOverride) {
        slot.localPolicy = accessOverride.localPolicy;
        slot.teamIds =
          accessOverride.localPolicy === 'allow_team' ? accessOverride.teamIds : [];
      }
      slot.updatedAt = nowIso();
    } else {
      const originSite = parseIdentityAddress(session.workerAddress).site || 'laptop';
      const localPolicy = accessOverride?.localPolicy ?? 'allow_team';
      const defaultTeams = this.state.teams[0] ? [this.state.teams[0].id] : [];
      const teamIds =
        localPolicy === 'allow_team'
          ? (accessOverride?.teamIds ?? defaultTeams)
          : [];
      slot = {
        id: session.targetSlotId,
        resourceAddress: `${parseIdentityAddress(session.workerAddress).name}:${session.targetSlotId}@${originSite}`,
        originSite,
        workerAddress: session.workerAddress,
        harness: session.harness,
        ownerAddress: viewer,
        custodianAddress: null,
        label: session.label,
        health: 'ready',
        remainingPct: 100,
        resetAt: new Date(Date.now() + 5 * 3600_000).toISOString(),
        quotaHint,
        localPolicy,
        teamIds,
        externalPolicy: 'local_only',
        delegations: [],
        activeTurnCount: 0,
        boundAgentCount: 0,
        viewerAccess: 'allow',
        canManagePolicy: true,
        canLogout: true,
        createdAt: nowIso(),
        updatedAt: nowIso(),
      };
      this.state.workerAccounts.unshift(slot);
    }
    return computeAccountSlotForViewer(slot, viewer, this.state.teams, isAdmin);
  }

  private handleWorkerLoginRoute(
    method: string,
    sub: string[],
    body: Record<string, unknown>,
  ): VirtualHttpResponse {
    const viewer = this.state.viewer;
    const isAdmin = isDemoViewerSiteAdmin(viewer);

    if (method === 'POST' && sub.length === 0) {
      const input = body as unknown as StartWorkerLoginSessionInput;
      const rawMethod = input.authMethod ?? 'oauth';
      if (rawMethod !== 'oauth' && rawMethod !== 'api_key') {
        return { status: 400, body: { error: `Unsupported authMethod '${String(rawMethod)}'` } };
      }
      const authMethod: WorkerLoginAuthMethod = rawMethod;
      const worker =
        this.state.workerResources.find((w) => w.address === input.workerAddress) ??
        this.state.workerResources[0]!;

      if (authMethod === 'api_key' && worker.harness === 'agy') {
        return {
          status: 400,
          body: { error: "Harness 'agy' only supports OAuth authentication" },
        };
      }

      const loginId = `login-${randomHex(6)}`;
      const isRelogin = Boolean(input.reloginSlotId);
      const targetSlotId = input.reloginSlotId || `slot-${worker.harness}-${randomHex(4)}`;
      const defaultTeams = this.state.teams[0] ? [this.state.teams[0].id] : [];
      const access = {
        localPolicy: (input.localPolicy ?? 'allow_team') as SlotLocalPolicy,
        teamIds: input.teamIds ?? defaultTeams,
      };
      const sessionLabel =
        input.label?.trim() || `${worker.harness.toUpperCase()} · 安全连接槽位`;

      if (authMethod === 'api_key') {
        const apiKey = (input.apiKey ?? '').trim();
        if (!apiKey || apiKey.length < 4 || /[\r\n\0]/.test(apiKey)) {
          return { status: 400, body: { error: 'Valid API token is required' } };
        }
        const session: WorkerLoginSession = {
          id: loginId,
          workerAddress: worker.address,
          harness: worker.harness,
          authMethod: 'api_key',
          creatorAddress: viewer,
          targetSlotId,
          isRelogin,
          label: sessionLabel,
          status: 'completed',
          challenge: {
            phase: 'verifying',
            awaitingCode: false,
            codeSubmitted: true,
            exited: 0,
          },
          error: null,
          committedSlot: null,
          createdAt: nowIso(),
          expiresAt: new Date(Date.now() + 10 * 60_000).toISOString(),
        };
        const computedSlot = this.commitDemoLoginSlot(
          session,
          viewer,
          isAdmin,
          '刚刚通过 API Token 完成隔离槽位连接 · 额度 100%',
          access,
        );
        session.committedSlot = computedSlot;
        this.state.loginSessions[loginId] = session;
        this.emitSse('worker_login_updated', session);
        this.emitSse('worker_accounts_updated', {
          accounts: this.state.workerAccounts.map((s) =>
            computeAccountSlotForViewer(s, viewer, this.state.teams, isAdmin),
          ),
        });
        return { status: 200, body: session };
      }

      const challenge: WorkerLoginChallenge =
        worker.harness === 'agy' || worker.harness === 'claude'
          ? {
              phase: 'oauth_code',
              authUrl:
                worker.harness === 'agy'
                  ? 'https://accounts.google.com/o/oauth2/v2/auth?client_id=antigravity-demo'
                  : 'https://claude.ai/oauth/authorize?client_id=claude-code-demo',
              deviceCode: null,
              awaitingCode: true,
              codeSubmitted: false,
              exited: null,
            }
          : {
              phase: 'device_code',
              authUrl: `https://auth.chobits.example/${worker.harness}/device`,
              deviceCode: `CHOB-${randomHex(4).toUpperCase()}`,
              awaitingCode: false,
              codeSubmitted: false,
              exited: null,
            };

      const session: WorkerLoginSession = {
        id: loginId,
        workerAddress: worker.address,
        harness: worker.harness,
        authMethod: 'oauth',
        creatorAddress: viewer,
        targetSlotId,
        isRelogin,
        label: sessionLabel,
        status: 'running',
        challenge,
        error: null,
        committedSlot: null,
        createdAt: nowIso(),
        expiresAt: new Date(Date.now() + 10 * 60_000).toISOString(),
      };
      this.state.loginSessions[loginId] = session;
      this.loginInitialAccess.set(loginId, access);
      this.emitSse('worker_login_updated', session);
      return { status: 200, body: session };
    }

    const loginId = sub[0];
    const session = loginId ? this.state.loginSessions[loginId] : undefined;
    if (!session) {
      return { status: 404, body: { error: 'Login session not found' } };
    }

    if (method === 'GET' && sub.length === 1) {
      return { status: 200, body: session };
    }

    if (method === 'POST' && sub[1] === 'cancel') {
      session.status = 'cancelled';
      this.loginInitialAccess.delete(session.id);
      this.emitSse('worker_login_updated', session);
      return { status: 200, body: session };
    }

    if (method === 'POST' && sub[1] === 'submit') {
      const payload = body as SubmitWorkerLoginInput;
      if (session.authMethod !== 'oauth') {
        return { status: 400, body: { error: 'Submit is only valid for OAuth sessions' } };
      }
      if (session.status !== 'running') {
        return { status: 409, body: { error: 'Login session is not running' } };
      }
      if (session.challenge?.codeSubmitted) {
        return {
          status: 409,
          body: { error: 'Login confirmation has already been submitted for this session' },
        };
      }

      const hasCode = typeof payload.code === 'string' && payload.code.trim().length > 0;
      if (!hasCode && !payload.confirm) {
        return {
          status: 400,
          body: { error: 'Either authorization code or confirm=true is required' },
        };
      }
      if (session.challenge?.awaitingCode && !hasCode) {
        return {
          status: 400,
          body: { error: 'Authorization code or localhost callback URL is required' },
        };
      }
      if (hasCode && !isValidDemoOAuthCodeSubmission(payload.code!)) {
        return {
          status: 400,
          body: {
            error:
              'Invalid authorization code or callback URL (must be a single token without spaces or control characters)',
          },
        };
      }

      const access = this.loginInitialAccess.get(session.id);
      this.loginInitialAccess.delete(session.id);
      const computedSlot = this.commitDemoLoginSlot(
        session,
        viewer,
        isAdmin,
        '刚刚通过安全连接向导完成 OAuth 授权 · 额度 100%',
        access,
      );

      session.status = 'completed';
      session.committedSlot = computedSlot;
      session.challenge = {
        phase: 'verifying',
        authUrl: session.challenge?.authUrl ?? null,
        deviceCode: session.challenge?.deviceCode ?? null,
        awaitingCode: false,
        codeSubmitted: true,
        exited: 0,
      };

      this.emitSse('worker_login_updated', session);
      this.emitSse('worker_accounts_updated', {
        accounts: this.state.workerAccounts.map((s) =>
          computeAccountSlotForViewer(s, viewer, this.state.teams, isAdmin),
        ),
      });
      return { status: 200, body: session };
    }

    return { status: 404, body: { error: 'Unknown login-sessions route' } };
  }

  private handleTeamsRoute(
    method: string,
    sub: string[],
    body: Record<string, unknown>,
  ): VirtualHttpResponse {
    const viewer = this.state.viewer;
    const isAdmin = isDemoViewerSiteAdmin(viewer);

    if (method === 'GET' && sub.length === 0) {
      return {
        status: 200,
        body: this.state.teams.map((tm) => computeTeamForViewer(tm, viewer, isAdmin)),
      };
    }

    if (method === 'POST' && sub.length === 0) {
      const siteId = parseIdentityAddress(viewer).site || 'laptop';
      const memberAddresses = Array.isArray(body.memberAddresses)
        ? body.memberAddresses.map(String)
        : [];
      const uniqueMembers = new Map<string, StudioTeam['members'][number]>();
      uniqueMembers.set(viewer, { address: viewer, role: 'admin', addedAt: nowIso() });
      for (const addr of memberAddresses) {
        if (!sameDemoIdentity(addr, viewer)) {
          uniqueMembers.set(addr, { address: addr, role: 'member', addedAt: nowIso() });
        }
      }
      const created: StudioTeam = {
        id: `team-${randomHex(5)}`,
        siteId,
        name: String(body.name ?? '新建团队'),
        description: String(body.description ?? ''),
        creatorAddress: viewer,
        members: [...uniqueMembers.values()],
        canManage: true,
        createdAt: nowIso(),
        updatedAt: nowIso(),
      };
      this.state.teams.unshift(created);
      const computedTeams = this.state.teams.map((tm) => computeTeamForViewer(tm, viewer, isAdmin));
      this.emitSse('teams_updated', { teams: computedTeams });
      return { status: 200, body: computeTeamForViewer(created, viewer, isAdmin) };
    }

    const teamId = sub[0];
    const team = teamId ? this.state.teams.find((t) => t.id === teamId) : undefined;
    if (!team) {
      return { status: 404, body: { error: 'Team not found' } };
    }

    if (method === 'PATCH' && sub.length === 1) {
      if (typeof body.name === 'string') team.name = body.name;
      if (typeof body.description === 'string') team.description = body.description;
      team.updatedAt = nowIso();
      const computedTeams = this.state.teams.map((tm) => computeTeamForViewer(tm, viewer, isAdmin));
      this.emitSse('teams_updated', { teams: computedTeams });
      return { status: 200, body: computeTeamForViewer(team, viewer, isAdmin) };
    }

    if (method === 'DELETE' && sub.length === 1) {
      this.state.teams = this.state.teams.filter((t) => t.id !== teamId);
      const computedTeams = this.state.teams.map((tm) => computeTeamForViewer(tm, viewer, isAdmin));
      this.emitSse('teams_updated', { teams: computedTeams });
      return { status: 200, body: { deleted: true } };
    }

    if (sub[1] === 'members') {
      if (method === 'POST' && sub.length === 2) {
        const address = String(body.address ?? '');
        const role = body.role === 'admin' ? 'admin' : 'member';
        const existing = team.members.find((m) => sameDemoIdentity(m.address, address));
        if (existing) {
          existing.role = role;
        } else if (address) {
          team.members.push({ address, role, addedAt: nowIso() });
        }
        team.updatedAt = nowIso();
        const computedTeams = this.state.teams.map((tm) =>
          computeTeamForViewer(tm, viewer, isAdmin),
        );
        this.emitSse('teams_updated', { teams: computedTeams });
        return { status: 200, body: computeTeamForViewer(team, viewer, isAdmin) };
      }
      if (method === 'DELETE' && sub[2]) {
        const targetAddr = sub[2];
        team.members = team.members.filter((m) => !sameDemoIdentity(m.address, targetAddr));
        team.updatedAt = nowIso();
        const computedTeams = this.state.teams.map((tm) =>
          computeTeamForViewer(tm, viewer, isAdmin),
        );
        this.emitSse('teams_updated', { teams: computedTeams });
        return { status: 200, body: computeTeamForViewer(team, viewer, isAdmin) };
      }
    }

    return { status: 404, body: { error: 'Unknown teams route' } };
  }

  private handleCronjobsRoute(
    method: string,
    sub: string[],
    body: Record<string, unknown>,
  ): VirtualHttpResponse {
    const viewer = this.state.viewer;
    const isAdmin = isDemoViewerSiteAdmin(viewer);
    if (!Array.isArray(this.state.cronjobs)) {
      this.state.cronjobs = [];
    }
    if (!this.state.cronjobRunsByJob) {
      this.state.cronjobRunsByJob = {};
    }

    if (method === 'GET' && sub.length === 0) {
      const visible = this.state.cronjobs.filter(
        (j) => isAdmin || sameDemoIdentity(j.ownerAddress, viewer),
      );
      return { status: 200, body: { cronjobs: visible } };
    }

    if (method === 'POST' && sub.length === 0) {
      const name = String(body.name ?? '').trim();
      const promptTemplate = String(body.promptTemplate ?? '').trim();
      if (!name || !promptTemplate) {
        return { status: 400, body: { error: 'Name and promptTemplate are required' } };
      }
      const triggerKind: CronjobTriggerKind =
        body.triggerKind === 'url_poll' ? 'url_poll' : 'cron';
      const targetMode: CronjobTargetMode =
        body.targetMode === 'new_thread' ? 'new_thread' : 'existing_thread';
      const intervalSecs = Math.max(5, Number(body.intervalSecs ?? 60) || 60);
      const enabled = body.enabled !== false;
      const now = nowIso();
      const nextRunAt = enabled
        ? new Date(Date.now() + intervalSecs * 1000).toISOString()
        : null;
      const siteId = parseIdentityAddress(viewer).site || 'laptop';
      const created: Cronjob = {
        id: `cj-${randomHex(8)}`,
        siteId,
        ownerAddress: viewer,
        name,
        description: String(body.description ?? ''),
        enabled,
        triggerKind,
        cronExpr: String(body.cronExpr ?? (triggerKind === 'cron' ? '0 9 * * *' : '')),
        timezone: String(body.timezone ?? 'UTC'),
        intervalSecs,
        targetMode,
        threadId: typeof body.threadId === 'string' && body.threadId ? body.threadId : null,
        projectId: typeof body.projectId === 'string' && body.projectId ? body.projectId : null,
        threadTitleTemplate: String(body.threadTitleTemplate ?? ''),
        agentAddress:
          typeof body.agentAddress === 'string' && body.agentAddress ? body.agentAddress : null,
        promptTemplate,
        pollUrl: String(body.pollUrl ?? ''),
        pollMethod: body.pollMethod === 'POST' ? 'POST' : 'GET',
        pollHeaders:
          body.pollHeaders && typeof body.pollHeaders === 'object'
            ? (body.pollHeaders as Record<string, string>)
            : {},
        pollBody: String(body.pollBody ?? ''),
        pollTimeoutSecs: Number(body.pollTimeoutSecs ?? 15) || 15,
        pollCondition: (['on_change', 'non_empty_2xx', 'contains', 'json_match'].includes(
          String(body.pollCondition),
        )
          ? body.pollCondition
          : 'on_change') as CronjobPollCondition,
        pollMatchPattern: String(body.pollMatchPattern ?? ''),
        pollJsonPath: String(body.pollJsonPath ?? ''),
        pollFireOnInitial: Boolean(body.pollFireOnInitial),
        nextRunAt,
        running: false,
        lastRunAt: null,
        lastTriggeredAt: null,
        lastStatus: 'idle',
        lastError: null,
        lastThreadId: null,
        lastHttpStatus: null,
        lastResponsePreview: null,
        runCount: 0,
        triggerCount: 0,
        consecutiveFailures: 0,
        createdAt: now,
        updatedAt: now,
      };
      this.state.cronjobs.unshift(created);
      this.state.cronjobRunsByJob[created.id] = [];
      this.persist();
      this.emitSse('cronjob_updated', created);
      return { status: 201, body: created };
    }

    const jobId = sub[0];
    const job = jobId ? this.state.cronjobs.find((j) => j.id === jobId) : undefined;
    if (!job) {
      return { status: 404, body: { error: 'Cronjob not found' } };
    }
    if (!isAdmin && !sameDemoIdentity(job.ownerAddress, viewer)) {
      return { status: 403, body: { error: 'Forbidden' } };
    }

    if (method === 'GET' && sub.length === 1) {
      return {
        status: 200,
        body: {
          job,
          runs: this.state.cronjobRunsByJob[job.id] ?? [],
        },
      };
    }

    if (method === 'PATCH' && sub.length === 1) {
      if (typeof body.name === 'string' && body.name.trim()) job.name = body.name.trim();
      if (typeof body.description === 'string') job.description = body.description;
      if (typeof body.enabled === 'boolean') job.enabled = body.enabled;
      if (body.triggerKind === 'cron' || body.triggerKind === 'url_poll') {
        job.triggerKind = body.triggerKind;
      }
      if (typeof body.cronExpr === 'string') job.cronExpr = body.cronExpr;
      if (typeof body.timezone === 'string') job.timezone = body.timezone;
      if (typeof body.intervalSecs === 'number') job.intervalSecs = Math.max(5, body.intervalSecs);
      if (body.targetMode === 'existing_thread' || body.targetMode === 'new_thread') {
        job.targetMode = body.targetMode;
      }
      if ('threadId' in body) {
        job.threadId = typeof body.threadId === 'string' && body.threadId ? body.threadId : null;
      }
      if ('projectId' in body) {
        job.projectId =
          typeof body.projectId === 'string' && body.projectId ? body.projectId : null;
      }
      if (typeof body.threadTitleTemplate === 'string') {
        job.threadTitleTemplate = body.threadTitleTemplate;
      }
      if ('agentAddress' in body) {
        job.agentAddress =
          typeof body.agentAddress === 'string' && body.agentAddress ? body.agentAddress : null;
      }
      if (typeof body.promptTemplate === 'string' && body.promptTemplate.trim()) {
        job.promptTemplate = body.promptTemplate.trim();
      }
      if (typeof body.pollUrl === 'string') job.pollUrl = body.pollUrl;
      if (body.pollMethod === 'GET' || body.pollMethod === 'POST') job.pollMethod = body.pollMethod;
      if (body.pollHeaders && typeof body.pollHeaders === 'object') {
        job.pollHeaders = body.pollHeaders as Record<string, string>;
      }
      if (typeof body.pollBody === 'string') job.pollBody = body.pollBody;
      if (typeof body.pollTimeoutSecs === 'number') job.pollTimeoutSecs = body.pollTimeoutSecs;
      if (
        typeof body.pollCondition === 'string' &&
        ['on_change', 'non_empty_2xx', 'contains', 'json_match'].includes(body.pollCondition)
      ) {
        job.pollCondition = body.pollCondition as CronjobPollCondition;
      }
      if (typeof body.pollMatchPattern === 'string') job.pollMatchPattern = body.pollMatchPattern;
      if (typeof body.pollJsonPath === 'string') job.pollJsonPath = body.pollJsonPath;
      if (typeof body.pollFireOnInitial === 'boolean') {
        job.pollFireOnInitial = body.pollFireOnInitial;
      }
      job.nextRunAt = job.enabled
        ? new Date(Date.now() + job.intervalSecs * 1000).toISOString()
        : null;
      job.updatedAt = nowIso();
      this.persist();
      this.emitSse('cronjob_updated', job);
      return { status: 200, body: job };
    }

    if (method === 'DELETE' && sub.length === 1) {
      this.state.cronjobs = this.state.cronjobs.filter((j) => j.id !== job.id);
      delete this.state.cronjobRunsByJob[job.id];
      this.persist();
      this.emitSse('cronjob_deleted', { id: job.id, ownerAddress: job.ownerAddress });
      return { status: 200, body: { deleted: true, id: job.id } };
    }

    if (method === 'POST' && sub[1] === 'run') {
      const now = nowIso();
      const preview =
        job.triggerKind === 'url_poll'
          ? JSON.stringify({ status: 'ok', url: job.pollUrl, sampledAt: now }, null, 2)
          : null;
      const targetThreadId = job.threadId ?? this.state.threads[0]?.id ?? null;
      job.lastRunAt = now;
      job.lastTriggeredAt = now;
      job.lastStatus = 'triggered';
      job.lastThreadId = targetThreadId;
      job.lastHttpStatus = job.triggerKind === 'url_poll' ? 200 : null;
      job.lastResponsePreview = preview;
      job.runCount += 1;
      job.triggerCount += 1;
      job.updatedAt = now;
      const run: CronjobRun = {
        id: `cjr-${randomHex(8)}`,
        jobId: job.id,
        triggerSource: 'manual',
        outcome: 'triggered',
        startedAt: now,
        finishedAt: now,
        durationMs: 12,
        threadId: targetThreadId,
        postSeq: 1,
        httpStatus: job.triggerKind === 'url_poll' ? 200 : null,
        responseSha256: null,
        responsePreview: preview,
        detail:
          job.triggerKind === 'url_poll'
            ? `Simulated poll 200 OK (${job.pollUrl})`
            : 'Simulated scheduled prompt execution',
      };
      const existingRuns = this.state.cronjobRunsByJob[job.id] ?? [];
      this.state.cronjobRunsByJob[job.id] = [run, ...existingRuns].slice(0, 50);
      this.persist();
      this.emitSse('cronjob_updated', job);
      return { status: 200, body: { job, run } };
    }

    return { status: 404, body: { error: 'Unknown cronjobs route' } };
  }

  private handleDemoSecretsRoute(
    method: string,
    sub: string[],
    body: Record<string, unknown>,
  ): VirtualHttpResponse {
    const viewer = this.state.viewer;
    const secrets = this.state.secrets ?? (this.state.secrets = []);
    const leasesBySecret =
      this.state.secretLeasesBySecret ?? (this.state.secretLeasesBySecret = {});
    const accessesBySecret =
      this.state.secretAccessesBySecret ?? (this.state.secretAccessesBySecret = {});

    if (sub[0] === 'secret-leases' && sub[1] && sub[2] === 'revoke' && method === 'POST') {
      const leaseId = sub[1];
      for (const sec of secrets) {
        if (!sameDemoIdentity(sec.ownerAddress, viewer)) continue;
        const list = leasesBySecret[sec.id] ?? [];
        const lease = list.find((l) => l.id === leaseId);
        if (lease) {
          lease.revoked = true;
          lease.status = 'revoked';
          sec.activeLeaseCount = list.filter((l) => l.status === 'active').length;
          this.persist();
          this.emitSse('secret_updated', sec);
          return { status: 200, body: lease };
        }
      }
      return { status: 404, body: { error: 'Secret lease not found' } };
    }

    if (sub[0] !== 'secrets') {
      return { status: 404, body: { error: 'Not found' } };
    }

    if (method === 'GET' && sub.length === 1) {
      return {
        status: 200,
        body: {
          secrets: secrets
            .filter((s) => sameDemoIdentity(s.ownerAddress, viewer))
            .sort((a, b) => a.name.localeCompare(b.name)),
        },
      };
    }

    if (method === 'POST' && sub.length === 1) {
      const name = String(body.name ?? '').trim();
      const value = String(body.value ?? '');
      if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(name)) {
        return { status: 400, body: { error: 'Invalid secret name' } };
      }
      if (!value.trim()) {
        return { status: 400, body: { error: 'Secret value must not be empty' } };
      }
      if (secrets.some((s) => sameDemoIdentity(s.ownerAddress, viewer) && s.name === name)) {
        return { status: 409, body: { error: `A secret named '${name}' already exists` } };
      }
      const now = nowIso();
      const created: UserSecret = {
        id: `sec-${randomHex(8)}`,
        ownerAddress: viewer,
        name,
        description: String(body.description ?? '').trim(),
        needsUpdate: false,
        activeLeaseCount: 0,
        totalLeaseCount: 0,
        totalAccessCount: 0,
        lastAccessedAt: null,
        createdAt: now,
        updatedAt: now,
      };
      secrets.push(created);
      leasesBySecret[created.id] = [];
      accessesBySecret[created.id] = [];
      this.persist();
      this.emitSse('secret_updated', created);
      return { status: 201, body: created };
    }

    if (method === 'POST' && sub[1] === 'leases' && sub.length === 2) {
      const secretIds = Array.isArray(body.secretIds) ? body.secretIds.map(String) : [];
      const ttl = String(body.ttl ?? '1h').trim();
      const maxUses = Number(body.maxUses ?? 1);
      if (secretIds.length === 0 || !ttl || !Number.isInteger(maxUses) || maxUses < 1) {
        return { status: 400, body: { error: 'Invalid lease parameters' } };
      }
      const ttlMs = parseDemoFriendlyTtlMs(ttl);
      if (ttlMs === null) {
        return { status: 400, body: { error: `Invalid lease duration '${ttl}'` } };
      }
      const now = nowIso();
      const expiresAt = new Date(Date.now() + ttlMs).toISOString();
      const minted = [];
      for (const sid of secretIds) {
        const sec = secrets.find(
          (s) => s.id === sid && sameDemoIdentity(s.ownerAddress, viewer),
        );
        if (!sec) {
          return { status: 404, body: { error: `Secret '${sid}' not found` } };
        }
        const leaseId = `lease-${randomHex(8)}`;
        const token = `${randomHex(16)}${randomHex(16)}`;
        const lease: SecretLease = {
          id: leaseId,
          secretId: sec.id,
          secretName: sec.name,
          ttlSpec: ttl,
          maxUses,
          usedCount: 0,
          expiresAt,
          revoked: false,
          status: 'active',
          createdAt: now,
        };
        const list = leasesBySecret[sec.id] ?? (leasesBySecret[sec.id] = []);
        list.unshift(lease);
        sec.totalLeaseCount = list.length;
        sec.activeLeaseCount = list.filter((l) => l.status === 'active').length;
        this.emitSse('secret_updated', sec);
        minted.push({
          leaseId,
          secretId: sec.id,
          secretName: sec.name,
          uri: `chobits-secret://${token}/${sec.name}`,
          ttlSpec: ttl,
          maxUses,
          expiresAt,
        });
      }
      this.persist();
      return { status: 201, body: { leases: minted } };
    }

    const secretId = sub[1];
    const sec = secretId
      ? secrets.find((s) => s.id === secretId && sameDemoIdentity(s.ownerAddress, viewer))
      : undefined;
    if (!sec) {
      return { status: 404, body: { error: 'Secret not found' } };
    }

    if (method === 'GET' && sub[2] === 'accesses') {
      return {
        status: 200,
        body: {
          secretId: sec.id,
          leases: leasesBySecret[sec.id] ?? [],
          accesses: accessesBySecret[sec.id] ?? [],
        },
      };
    }

    if (method === 'PATCH' && sub.length === 2) {
      if (typeof body.name === 'string') {
        const nextName = body.name.trim();
        if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(nextName)) {
          return { status: 400, body: { error: 'Invalid secret name' } };
        }
        sec.name = nextName;
      }
      if (typeof body.description === 'string') {
        sec.description = body.description.trim();
      }
      if (typeof body.value === 'string' && body.value.trim()) {
        sec.needsUpdate = false;
      }
      sec.updatedAt = nowIso();
      this.persist();
      this.emitSse('secret_updated', sec);
      return { status: 200, body: sec };
    }

    if (method === 'DELETE' && sub.length === 2) {
      this.state.secrets = secrets.filter((s) => s.id !== sec.id);
      delete leasesBySecret[sec.id];
      delete accessesBySecret[sec.id];
      this.persist();
      this.emitSse('secret_deleted', { id: sec.id, ownerAddress: sec.ownerAddress });
      return { status: 200, body: { id: sec.id, deleted: true } };
    }

    return { status: 404, body: { error: 'Unknown secrets route' } };
  }
}

function parseDemoFriendlyTtlMs(raw: string): number | null {
  const re = /(\d+)\s*(mo|y|w|d|h|m|s)/g;
  let total = 0;
  let consumed = 0;
  const compact = raw.replace(/\s+/g, '');
  let match: RegExpExecArray | null;
  while ((match = re.exec(compact)) !== null) {
    if (match.index !== consumed) return null;
    consumed += match[0].length;
    const n = Number.parseInt(match[1] ?? '0', 10);
    const unit = match[2];
    const mult =
      unit === 's'
        ? 1000
        : unit === 'm'
          ? 60_000
          : unit === 'h'
            ? 3_600_000
            : unit === 'd'
              ? 86_400_000
              : unit === 'w'
                ? 7 * 86_400_000
                : unit === 'mo'
                  ? 30 * 86_400_000
                  : 365 * 86_400_000;
    total += n * mult;
  }
  return consumed === compact.length && total > 0 ? total : null;
}
