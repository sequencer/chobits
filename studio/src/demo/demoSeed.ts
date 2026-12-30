import type { DemoPreview } from './previewPlugins';
import type { StudioBootstrapResponse } from '../api/httpClient';
import { parseIdentityAddress } from '../api/wakePlan';
import {
  INITIAL_APPROVAL_HISTORY, INITIAL_EXECUTION_GATE_POLICY, INITIAL_EXECUTION_HOLDS,
  INITIAL_FILES_BY_THREAD, INITIAL_GIT_BY_THREAD, INITIAL_GIT_CLONE_HISTORY, INITIAL_IDENTITIES,
  INITIAL_INVITATIONS, INITIAL_PROJECTS, INITIAL_RESOURCE_SHARES,
  INITIAL_SITES, INITIAL_THREAD_REPOSITORIES_BY_THREAD, INITIAL_THREADS, INITIAL_USER_PINNED_THREADS, INITIAL_USER_THREAD_DRAFTS,
  INITIAL_WIKI_BY_PROJECT, INITIAL_WORKER_RESOURCES, REMOTE_JOINED_THREAD_SEED,
} from '../__tests__/fixtures';
import type {
  ApprovalHistoryItem, Cronjob, CronjobRun, ExecutionGateHold, ExecutionGatePolicy, GitCloneHistoryEntry, Identity, NewThreadDraft,
  Project, ProjectWikiPage, ResourceShare, SecretAccessLog, SecretAuditEvent, SecretLease, SiteInfo, StudioTeam, Thread,
  ThreadInvitation, ThreadManagedRepository, ThreadPlan, ThreadRunFrame, ThreadRunItem, UserPreferences, UserSecret, WorkerAccountSlot, WorkerLoginSession,
  WorkerResource, WorkspaceFile, WorkspaceGitRepo,
} from '../types/models';

export type DemoAuthMode = { kind: 'ok' } | { kind: 'unmapped'; issuer: string; subject: string };

export interface DemoWorldState {
  bootId: string;
  currentSeq: number;
  authMode: DemoAuthMode;
  viewer: string;
  peeringEnabled: boolean;
  disabledPreviewPlugins?: string[];
  previews?: DemoPreview[];
  sites: SiteInfo[];
  identities: Identity[];
  workerResources: WorkerResource[];
  workerAccounts: WorkerAccountSlot[];
  teams: StudioTeam[];
  cronjobs: Cronjob[];
  cronjobRunsByJob: Record<string, CronjobRun[]>;
  secrets?: UserSecret[];
  secretEventsBySecret?: Record<string, SecretAuditEvent[]>;
  secretLeasesBySecret?: Record<string, SecretLease[]>;
  secretAccessesBySecret?: Record<string, SecretAccessLog[]>;
  projects: Project[];
  threads: Thread[];
  wikiByProject: Record<string, ProjectWikiPage[]>;
  executionHolds: ExecutionGateHold[];
  invitations?: ThreadInvitation[];
  executionGatePolicy: ExecutionGatePolicy;
  userPinnedByViewer: Record<string, string[]>;
  userThreadDraftsByViewer: Record<string, NewThreadDraft[]>;
  resourceShares: ResourceShare[];
  approvalHistory: ApprovalHistoryItem[];
  preferencesByViewer: Record<string, UserPreferences>;
  filesByThread: Record<string, WorkspaceFile[]>;
  foldersByThread: Record<string, string[]>;
  gitByThread: Record<string, WorkspaceGitRepo>;
  threadRepositoriesByThread?: Record<string, ThreadManagedRepository[]>;
  gitCloneHistoryByViewer?: Record<string, GitCloneHistoryEntry[]>;
  loginSessions: Record<string, WorkerLoginSession>;
}

const DEFAULT_PREFS: UserPreferences = { theme: 'light', locale: 'zh-CN', editorWordWrap: false, compareSideBySide: true };

export function sameDemoIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a).shortAtSite.toLowerCase();
  return pa.includes('@') && pa === parseIdentityAddress(b).shortAtSite.toLowerCase();
}

const sampleToolResults: Record<string, Record<string, string>> = {
  'r-101': {
    read_file: 'let mut reader = store.reader(path).await?;\nlet mut digest = Sha256::new();\nwhile let Some(chunk) = reader.next().await { digest.update(chunk?); }',
    edit_file: 'Applied patch to src/federation/blobs.rs',
    write_file: 'Created rtl/cache_ctrl.sv',
    bash: 'running 26 tests\ntest result: ok. 26 passed; 0 failed; 0 ignored',
  },
  'r-103': {
    read_file: 'async def test_backpressure(dut):\n    for cycle in range(50000):\n        dut.rready.value = rng.getrandbits(1)\n        await RisingEdge(dut.clk)',
    bash: 'pytest collected 1 item\ntb/axi_stress_tb.py . [100%]',
  },
  'r-104': {
    read_file: 'let staging = root.join(".staging").join(format!(".part-{id}"));\nlet mut file = File::create(&staging).await?;',
    bash: 'test blobs::tests::partial_cleanup ... ok',
  },
};

function buildRunFramesForEvents(run: ThreadRunItem): ThreadRunFrame[] {
  const frames: ThreadRunFrame[] = [{
    frameSeq: 1,
    createdAt: run.startedAt,
    rawJson: JSON.stringify({
      event: 'init',
      conversation_id: run.sessionId ?? `sess-${run.runId}`,
      init: { cwd: `/var/lib/chobits/workspaces/${run.runId}`, harness: run.harness ?? 'codex' },
    }),
  }];
  let seq = 2;
  run.events.forEach((ev, idx) => {
    const stepType = ev.kind === 'thought' ? 'thought' : ev.kind === 'response' ? 'agent_response' : 'tool';
    frames.push({
      frameSeq: seq++,
      createdAt: ev.time,
      rawJson: JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: idx + 1, step_type: stepType,
          state: ev.status === 'running' ? 'running' : ev.status === 'error' ? 'failed' : 'completed',
          duration_seconds: ev.durationMs === undefined ? undefined : ev.durationMs / 1000,
          ...(stepType === 'tool' ? { tool_name: ev.label, detail: ev.detail } : {}),
          ...(ev.kind === 'tool' && ev.status !== 'running' ? { result: sampleToolResults[run.runId]?.[ev.label] } : {}),
          ...(stepType === 'thought' ? { thought: ev.detail || ev.label } : {}),
          ...(stepType === 'agent_response' ? { response: ev.detail } : {}),
        },
      }),
    });
  });
  if (run.status === 'completed' && run.summary) {
    frames.push({
      frameSeq: seq++,
      createdAt: run.finishedAt ?? run.startedAt,
      rawJson: JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: run.events.length + 1, step_type: 'agent_response', state: 'completed',
          duration_seconds: 1.8, response: run.summary,
          usage: {
            input_tokens: run.usage?.inputTokens ?? 18_420,
            cached_input_tokens: run.usage?.cachedInputTokens ?? 11_200,
            output_tokens: run.usage?.outputTokens ?? 1_640,
          },
        },
      }),
    });
  }
  return frames;
}

function enrichSeedThreads(threads: Thread[], identities: readonly Identity[]): Thread[] {
  const plans: Record<string, ThreadPlan> = {
    'th-42': { stage: 'in_progress', priority: 'high', owner: 'alice@laptop' },
    'th-58': { stage: 'in_review', priority: 'medium', owner: 'bob@laptop' },
    'th-41': { stage: 'planned', priority: 'high', owner: 'carol@idc' },
  };
  return threads.map((thread) => ({
    ...thread,
    plan: plans[thread.id],
    items: thread.items.map((item, idx) => {
      if (item.type !== 'run') return item;
      const agentId = identities.find((id) => sameDemoIdentity(id.address, item.agent));
      const harness = item.harness ?? agentId?.harness ?? 'codex';
      const inputTokens = 16_800 + idx * 2_150;
      const outputTokens = item.status === 'running' ? 680 : 1_420 + (idx % 4) * 380;
      const enriched: ThreadRunItem = {
        ...item,
        // Use the same sample timings in the activity panel and the demo frames.
        events: item.events.map((event, index) => ({
          ...event, durationMs: event.durationMs ?? 1350 + index * 600,
        })),
        turnId: item.turnId ?? `turn-${thread.iid}-${item.runId}`,
        attemptId: item.attemptId ?? `att-${item.runId}-1`,
        harness,
        workerId: item.workerId ?? agentId?.workerAddress ?? 'codex-runner@laptop',
        sessionId: item.sessionId ?? `sess-${thread.id}-${agentId?.name ?? 'agent'}`,
        deliveryStage: item.status === 'running' ? (item.deliveryStage ?? 'running') : undefined,
        usage: item.usage ?? {
          inputTokens, cachedInputTokens: Math.round(inputTokens * 0.62), outputTokens,
          reasoningTokens: 540 + (idx % 3) * 290, contextUsedTokens: inputTokens + outputTokens,
          contextLimitTokens: agentId?.contextWindow ?? 200_000,
          costUsd: Number((inputTokens * 0.0000025 + outputTokens * 0.000012).toFixed(4)),
        },
      };
      const rawFrames = enriched.rawFrames?.length ? enriched.rawFrames : buildRunFramesForEvents(enriched);
      return { ...enriched, rawFrames, lastFrameSeq: rawFrames[rawFrames.length - 1]?.frameSeq ?? 1 };
    }),
  }));
}

function deriveFoldersByThread(filesByThread: Record<string, WorkspaceFile[]>): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const [threadId, files] of Object.entries(filesByThread)) {
    const set = new Set<string>();
    for (const file of files) {
      const parts = file.path.split('/').filter(Boolean);
      for (let i = 0, acc = ''; i < parts.length - 1; i += 1) set.add((acc = acc ? `${acc}/${parts[i]}` : parts[i]!));
    }
    out[threadId] = [...set].sort();
  }
  return out;
}

const mkTeam = (
  id: string, siteId: string, name: string, description: string, creatorAddress: string,
  members: [string, 'admin' | 'member', string][], canManage: boolean, createdAt: string, updatedAt: string,
): StudioTeam => ({
  id, siteId, name, description, creatorAddress,
  members: members.map(([address, role, addedAt]) => ({ address, role, addedAt })),
  canManage, createdAt, updatedAt,
});

const DEMO_INITIAL_TEAMS: StudioTeam[] = [
  mkTeam('team-rtl-verify', 'laptop', 'AXI & Verilator 硬件验证组',
    '共享本地 Codex Pro 与北京机房委托的 1TB Verilator Claude 算力槽位。', 'alice@laptop',
    [['alice@laptop', 'admin', '2026-12-20T09:00:00Z'], ['bob@laptop', 'member', '2026-12-20T09:05:00Z']],
    true, '2026-12-20T09:00:00Z', '2026-12-22T14:20:00Z'),
  mkTeam('team-fed-sec', 'laptop', 'SPIFFE 联邦与 OpenBao 核心组',
    '跨站点纯 ML-DSA-44 验签、mTLS 轮换与 OpenBao 门禁联调团队。', 'bob@laptop',
    [['bob@laptop', 'admin', '2026-12-19T11:00:00Z'], ['alice@laptop', 'admin', '2026-12-19T11:02:00Z']],
    true, '2026-12-19T11:00:00Z', '2026-12-21T18:10:00Z'),
  mkTeam('team-idc-ops', 'idc', 'IDC 核心机房基础设施组',
    '北京核心机房 Claude 算力集群与 HSM 安全飞地值守组。', 'carol@idc',
    [['carol@idc', 'admin', '2026-12-18T08:00:00Z']],
    false, '2026-12-18T08:00:00Z', '2026-12-21T10:00:00Z'),
];

const mkSlot = (
  id: string, resourceAddress: string, originSite: string, workerAddress: string,
  harness: WorkerAccountSlot['harness'], ownerAddress: string, label: string,
  health: WorkerAccountSlot['health'], remainingPct: number, resetAt: string, quotaHint: string,
  localPolicy: WorkerAccountSlot['localPolicy'], viewerAccess: WorkerAccountSlot['viewerAccess'],
  canManagePolicy: boolean, canLogout: boolean, createdAt: string, updatedAt: string,
  extra?: Partial<WorkerAccountSlot>,
): WorkerAccountSlot => ({
  id, resourceAddress, originSite, workerAddress, harness, ownerAddress, custodianAddress: null,
  label, health, remainingPct, resetAt, quotaHint, localPolicy, teamIds: [], externalPolicy: 'local_only',
  delegations: [], activeTurnCount: 0, boundAgentCount: 1, viewerAccess, canManagePolicy, canLogout,
  createdAt, updatedAt, ...extra,
});

const DEMO_INITIAL_WORKER_ACCOUNTS: WorkerAccountSlot[] = [
  mkSlot('slot-codex-alice-pro', 'codex-runner:slot-alice-pro@laptop', 'laptop', 'codex-runner@laptop',
    'codex', 'alice@laptop', 'Codex Pro · RTL & Rust 主力槽', 'ready', 84, '2026-12-23T23:30:00Z',
    '5h 窗口剩余 84% · 已授权硬件验证组直接使用', 'allow_team', 'allow', true, true,
    '2026-12-18T10:00:00Z', '2026-12-23T16:10:00Z', { teamIds: ['team-rtl-verify'] }),
  mkSlot('slot-codex-alice-expired', 'codex-runner:slot-alice-lab@laptop', 'laptop', 'codex-runner@laptop',
    'codex', 'alice@laptop', 'Codex 备用账号 · OAuth 待重登（可体验安全连接向导）', 'auth_expired', 32,
    '2026-12-24T02:00:00Z', 'CLI OAuth 令牌已过期 — 点击「重新登录」体验三步安全连接向导', 'owner_only',
    'allow', true, true, '2026-12-15T09:30:00Z', '2026-12-23T11:40:00Z', { boundAgentCount: 0 }),
  mkSlot('slot-opencode-bob-pool', 'opencode-runner:slot-bob-pool@laptop', 'laptop', 'opencode-runner@laptop',
    'opencode', 'bob@laptop', 'Qwen3-Coder 480B · Testbench 借用槽', 'ready', 67, '2026-12-24T00:00:00Z',
    '今日额度剩余 67% · allow_borrow（触发 Execution Gate 审批借用）', 'allow_borrow', 'borrowable', false, false,
    '2026-12-19T13:20:00Z', '2026-12-23T16:15:00Z', { activeTurnCount: 1 }),
  mkSlot('slot-claude-idc-delegated', 'claude-cluster:slot-idc-verilator@idc', 'idc', 'claude-cluster@idc',
    'claude', 'carol@idc', 'Claude Max · 北京机房 64 核 Verilator 委托槽', 'ready', 76, '2026-12-23T22:00:00Z',
    '跨站点 share_control 委托给 @alice@laptop 托管本地团队策略', 'allow_team', 'allow', true, false,
    '2026-12-17T15:00:00Z', '2026-12-23T16:12:00Z', {
      custodianAddress: 'alice@laptop', teamIds: ['team-rtl-verify'], externalPolicy: 'share_control',
      delegations: [{ peerSiteId: 'laptop', custodianAddress: 'alice@laptop' }],
    }),
  mkSlot('slot-gemini-eu-h100', 'gemini-h100:slot-dave-fp8@eu-gpu', 'eu-gpu', 'gemini-h100@eu-gpu',
    'omp', 'dave@eu-gpu', 'Gemini 2.5 Pro · 欧洲 8×H100 性能剖析槽', 'ready', 91, '2026-12-24T04:00:00Z',
    '1M 上下文窗口 · 跨站点调用由 @dave@eu-gpu 审批', 'allow_borrow', 'borrowable', false, false,
    '2026-12-16T14:00:00Z', '2026-12-23T15:50:00Z'),
];

const SEED_SLOT_BINDINGS: Record<string, string> = {
  'codex-5.3@laptop': 'slot-codex-alice-pro',
  'qwen-coder@laptop': 'slot-opencode-bob-pool',
  'claude-opus@idc': 'slot-claude-idc-delegated',
  'gemini-pro@eu-gpu': 'slot-gemini-eu-h100',
};

export function computeTeamForViewer(team: StudioTeam, viewer: string, isSiteAdmin: boolean): StudioTeam {
  return {
    ...team,
    canManage:
      sameDemoIdentity(team.creatorAddress, viewer) ||
      team.members.some((m) => sameDemoIdentity(m.address, viewer) && m.role === 'admin') ||
      (isSiteAdmin && parseIdentityAddress(viewer).site === team.siteId),
  };
}

export function computeAccountSlotForViewer(
  slot: WorkerAccountSlot, viewer: string, teams: readonly StudioTeam[], isSiteAdmin: boolean,
): WorkerAccountSlot {
  const viewerSite = parseIdentityAddress(viewer).site;
  const isOwner = sameDemoIdentity(slot.ownerAddress, viewer);
  const isCustodian = Boolean(slot.custodianAddress) && sameDemoIdentity(slot.custodianAddress, viewer);
  const isDelegated = slot.delegations.some((d) => d.peerSiteId === viewerSite && sameDemoIdentity(d.custodianAddress, viewer));
  const viewerAccess: WorkerAccountSlot['viewerAccess'] =
    isOwner || isCustodian || isDelegated || slot.localPolicy === 'allow_global' ? 'allow'
      : slot.localPolicy === 'allow_team'
        ? teams.some((tm) => slot.teamIds.includes(tm.id) && tm.members.some((m) => sameDemoIdentity(m.address, viewer))) ? 'allow' : 'borrowable'
        : slot.localPolicy === 'allow_borrow' ? 'borrowable' : 'denied';
  return {
    ...slot,
    custodianAddress: slot.custodianAddress ?? slot.delegations.find((d) => d.peerSiteId === viewerSite)?.custodianAddress ?? null,
    viewerAccess,
    canManagePolicy: isOwner || isCustodian || isDelegated || (isSiteAdmin && slot.originSite === viewerSite),
    canLogout: isOwner || (isSiteAdmin && slot.originSite === viewerSite),
  };
}

export function isDemoViewerSiteAdmin(viewer: string): boolean {
  return ['alice@laptop', 'carol@idc', 'dave@eu-gpu'].some((a) => sameDemoIdentity(viewer, a));
}

export function createInitialDemoWorldState(): DemoWorldState {
  const identities = structuredClone(INITIAL_IDENTITIES).map((id) =>
    SEED_SLOT_BINDINGS[id.address] ? { ...id, accountSlotId: SEED_SLOT_BINDINGS[id.address] } : id,
  );
  const filesByThread = structuredClone(INITIAL_FILES_BY_THREAD);
  return structuredClone({
    bootId: 'demo-boot-v3', currentSeq: 100, authMode: { kind: 'ok' as const }, viewer: 'alice@laptop', peeringEnabled: true,
    sites: INITIAL_SITES, identities, workerResources: INITIAL_WORKER_RESOURCES,
    workerAccounts: DEMO_INITIAL_WORKER_ACCOUNTS, teams: DEMO_INITIAL_TEAMS,
    cronjobs: [], cronjobRunsByJob: {}, secrets: [], secretLeasesBySecret: {}, secretAccessesBySecret: {},
    projects: INITIAL_PROJECTS, threads: [...enrichSeedThreads(structuredClone(INITIAL_THREADS), identities), structuredClone(REMOTE_JOINED_THREAD_SEED)],
    wikiByProject: INITIAL_WIKI_BY_PROJECT, executionHolds: INITIAL_EXECUTION_HOLDS, invitations: INITIAL_INVITATIONS,
    executionGatePolicy: INITIAL_EXECUTION_GATE_POLICY,
    userPinnedByViewer: INITIAL_USER_PINNED_THREADS, userThreadDraftsByViewer: INITIAL_USER_THREAD_DRAFTS,
    resourceShares: INITIAL_RESOURCE_SHARES, approvalHistory: INITIAL_APPROVAL_HISTORY,
    preferencesByViewer: { 'alice@laptop': { ...DEFAULT_PREFS } },
    filesByThread, foldersByThread: deriveFoldersByThread(filesByThread), gitByThread: INITIAL_GIT_BY_THREAD,
    threadRepositoriesByThread: INITIAL_THREAD_REPOSITORIES_BY_THREAD,
    gitCloneHistoryByViewer: INITIAL_GIT_CLONE_HISTORY,
    loginSessions: {},
  });
}

export function buildBootstrapForWorld(
  state: DemoWorldState,
  origins?: { aigisOrigin?: string | null; babylonOrigin?: string | null },
): StudioBootstrapResponse {
  const { viewer } = state;
  const isSiteAdmin = isDemoViewerSiteAdmin(viewer);
  const teams = state.teams.map((tm) => computeTeamForViewer(tm, viewer, isSiteAdmin));
  const aigisOrigin = origins && 'aigisOrigin' in origins ? origins.aigisOrigin : '';
  const babylonOrigin = origins && 'babylonOrigin' in origins ? origins.babylonOrigin : '';
  return structuredClone({
    previewsConfigured: aigisOrigin !== null,
    bootId: state.bootId,
    currentSeq: state.currentSeq,
    peeringEnabled: state.peeringEnabled,
    aigisOrigin,
    babylonOrigin,
    viewer,
    isSiteAdmin,
    sites: state.sites, identities: state.identities, workerResources: state.workerResources,
    workerAccounts: state.workerAccounts.map((s) => computeAccountSlotForViewer(s, viewer, teams, isSiteAdmin)),
    teams, projects: state.projects, threads: state.threads, wikiByProject: state.wikiByProject,
    executionHolds: state.executionHolds, invitations: state.invitations ?? [], executionGatePolicy: state.executionGatePolicy,
    userPinnedThreads: state.userPinnedByViewer[viewer] ?? [], userPinnedByViewer: state.userPinnedByViewer,
    userThreadDrafts: state.userThreadDraftsByViewer[viewer] ?? [], userThreadDraftsByViewer: state.userThreadDraftsByViewer,
    resourceShares: state.resourceShares, approvalHistory: state.approvalHistory,
    cronjobs: (state.cronjobs ?? []).filter((j) => isSiteAdmin || sameDemoIdentity(j.ownerAddress, viewer)),
    secrets: (state.secrets ?? []).filter((s) => sameDemoIdentity(s.ownerAddress, viewer)),
    gitCloneHistory: state.gitCloneHistoryByViewer?.[viewer] ?? [],
    threadRepositoriesByThread: state.threadRepositoriesByThread ?? {},
    preferences: state.preferencesByViewer[viewer] ?? { ...DEFAULT_PREFS },
    filesByThread: state.filesByThread, foldersByThread: state.foldersByThread, gitByThread: state.gitByThread,
  });
}
