import type { StudioBootstrapResponse } from '../api/httpClient';
import { parseIdentityAddress } from '../api/wakePlan';
import {
  INITIAL_APPROVAL_HISTORY,
  INITIAL_FILES_BY_THREAD,
  INITIAL_GIT_BY_THREAD,
  INITIAL_IDENTITIES,
  INITIAL_MAIL_GATE_POLICY,
  INITIAL_MAIL_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_RESOURCE_SHARES,
  INITIAL_SITES,
  INITIAL_THREADS,
  INITIAL_USER_PINNED_THREADS,
  INITIAL_USER_THREAD_DIRS,
  INITIAL_USER_THREAD_DRAFTS,
  INITIAL_USER_VIRTUAL_DIRS,
  INITIAL_WIKI_BY_PROJECT,
  INITIAL_WORKER_RESOURCES,
} from '../__tests__/fixtures';
import type {
  ApprovalHistoryItem,
  Identity,
  MailGateHold,
  MailGatePolicy,
  NewThreadDraft,
  PeerPairingRequest,
  Project,
  ProjectWikiPage,
  ResourceShare,
  SiteInfo,
  StudioTeam,
  Thread,
  ThreadRunFrame,
  ThreadRunItem,
  UserPreferences,
  VirtualThreadDirectory,
  WorkerAccountSlot,
  WorkerLoginSession,
  WorkerResource,
  WorkspaceFile,
  WorkspaceGitRepo,
} from '../types/models';

export type DemoAuthMode =
  | { kind: 'ok' }
  | { kind: 'unmapped'; issuer: string; subject: string };

export interface DemoWorldState {
  bootId: string;
  currentSeq: number;
  authMode: DemoAuthMode;
  viewer: string;
  peeringEnabled: boolean;
  sites: SiteInfo[];
  identities: Identity[];
  workerResources: WorkerResource[];
  workerAccounts: WorkerAccountSlot[];
  teams: StudioTeam[];
  projects: Project[];
  threads: Thread[];
  wikiByProject: Record<string, ProjectWikiPage[]>;
  mailHolds: MailGateHold[];
  mailGatePolicy: MailGatePolicy;
  userPinnedByViewer: Record<string, string[]>;
  userArchivedByViewer: Record<string, string[]>;
  userVirtualDirsByViewer: Record<string, VirtualThreadDirectory[]>;
  userThreadDirByViewer: Record<string, Record<string, string>>;
  userThreadDraftsByViewer: Record<string, NewThreadDraft[]>;
  resourceShares: ResourceShare[];
  approvalHistory: ApprovalHistoryItem[];
  peerRequests: PeerPairingRequest[];
  preferencesByViewer: Record<string, UserPreferences>;
  filesByThread: Record<string, WorkspaceFile[]>;
  foldersByThread: Record<string, string[]>;
  gitByThread: Record<string, WorkspaceGitRepo>;
  loginSessions: Record<string, WorkerLoginSession>;
}

function deepClone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

export function sameDemoIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  return (
    pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() &&
    pa.shortAtSite.includes('@')
  );
}

function buildRunFramesForEvents(run: ThreadRunItem): ThreadRunFrame[] {
  const frames: ThreadRunFrame[] = [
    {
      frameSeq: 1,
      createdAt: run.startedAt,
      rawJson: JSON.stringify({
        event: 'init',
        conversation_id: run.sessionId ?? `sess-${run.runId}`,
        init: {
          cwd: `/var/lib/chobits/workspaces/${run.runId}`,
          harness: run.harness ?? 'codex',
        },
      }),
    },
  ];

  let seq = 2;
  run.events.forEach((ev, idx) => {
    const stepType =
      ev.kind === 'thought'
        ? 'thought'
        : ev.kind === 'response'
          ? 'agent_response'
          : 'tool';
    frames.push({
      frameSeq: seq++,
      createdAt: ev.time,
      rawJson: JSON.stringify({
        event: 'step_update',
        step_update: {
          step_index: idx + 1,
          step_type: stepType,
          state: ev.status === 'running' ? 'running' : ev.status === 'error' ? 'failed' : 'completed',
          duration_seconds: ev.durationMs ? ev.durationMs / 1000 : 1.35 + idx * 0.6,
          ...(stepType === 'tool' ? { tool_name: ev.label, detail: ev.detail } : {}),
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
          step_index: run.events.length + 1,
          step_type: 'agent_response',
          state: 'completed',
          duration_seconds: 1.8,
          response: run.summary,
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

function enrichSeedThreads(
  threads: Thread[],
  identities: readonly Identity[],
): Thread[] {
  return threads.map((thread) => ({
    ...thread,
    items: thread.items.map((item, idx) => {
      if (item.type !== 'run') return item;
      const agentId = identities.find((id) => sameDemoIdentity(id.address, item.agent));
      const harness = item.harness ?? agentId?.harness ?? 'codex';
      const contextLimit = agentId?.contextWindow ?? 200_000;
      const turnId = item.turnId ?? `turn-${thread.iid}-${item.runId}`;
      const attemptId = item.attemptId ?? `att-${item.runId}-1`;
      const inputTokens = 16_800 + idx * 2_150;
      const cachedInputTokens = Math.round(inputTokens * 0.62);
      const outputTokens = item.status === 'running' ? 680 : 1_420 + (idx % 4) * 380;
      const reasoningTokens = 540 + (idx % 3) * 290;
      const enriched: ThreadRunItem = {
        ...item,
        turnId,
        attemptId,
        harness,
        workerId: item.workerId ?? agentId?.workerAddress ?? 'codex-runner@laptop',
        sessionId: item.sessionId ?? `sess-${thread.id}-${agentId?.name ?? 'agent'}`,
        deliveryStage:
          item.status === 'running' ? (item.deliveryStage ?? 'running') : undefined,
        usage: item.usage ?? {
          inputTokens,
          cachedInputTokens,
          outputTokens,
          reasoningTokens,
          contextUsedTokens: inputTokens + outputTokens,
          contextLimitTokens: contextLimit,
          costUsd: Number(((inputTokens * 0.0000025 + outputTokens * 0.000012)).toFixed(4)),
          tokensPerSec: harness === 'codex' ? 94.2 : 68.5,
        },
      };
      const rawFrames =
        enriched.rawFrames && enriched.rawFrames.length > 0
          ? enriched.rawFrames
          : buildRunFramesForEvents(enriched);
      return {
        ...enriched,
        rawFrames,
        lastFrameSeq: rawFrames[rawFrames.length - 1]?.frameSeq ?? 1,
      };
    }),
  }));
}

function deriveFoldersByThread(
  filesByThread: Record<string, WorkspaceFile[]>,
): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const [threadId, files] of Object.entries(filesByThread)) {
    const set = new Set<string>();
    for (const file of files) {
      const parts = file.path.split('/').filter(Boolean);
      let acc = '';
      for (let i = 0; i < parts.length - 1; i += 1) {
        acc = acc ? `${acc}/${parts[i]}` : parts[i]!;
        set.add(acc);
      }
    }
    out[threadId] = [...set].sort();
  }
  return out;
}

const DEMO_INITIAL_TEAMS: StudioTeam[] = [
  {
    id: 'team-rtl-verify',
    siteId: 'laptop',
    name: 'AXI & Verilator 硬件验证组',
    description: '共享本地 Codex Pro 与北京机房委托的 1TB Verilator Claude 算力槽位。',
    creatorAddress: 'alice@laptop',
    members: [
      { address: 'alice@laptop', role: 'admin', addedAt: '2026-12-20T09:00:00Z' },
      { address: 'bob@laptop', role: 'member', addedAt: '2026-12-20T09:05:00Z' },
    ],
    canManage: true,
    createdAt: '2026-12-20T09:00:00Z',
    updatedAt: '2026-12-22T14:20:00Z',
  },
  {
    id: 'team-fed-sec',
    siteId: 'laptop',
    name: 'SPIFFE 联邦与 OpenBao 核心组',
    description: '跨站点 Envelope v2 验签、mTLS 轮换与 OpenBao 门禁联调团队。',
    creatorAddress: 'bob@laptop',
    members: [
      { address: 'bob@laptop', role: 'admin', addedAt: '2026-12-19T11:00:00Z' },
      { address: 'alice@laptop', role: 'admin', addedAt: '2026-12-19T11:02:00Z' },
    ],
    canManage: true,
    createdAt: '2026-12-19T11:00:00Z',
    updatedAt: '2026-12-21T18:10:00Z',
  },
  {
    id: 'team-idc-ops',
    siteId: 'idc',
    name: 'IDC 核心机房基础设施组',
    description: '北京核心机房 Claude 算力集群与 HSM 安全飞地值守组。',
    creatorAddress: 'carol@idc',
    members: [
      { address: 'carol@idc', role: 'admin', addedAt: '2026-12-18T08:00:00Z' },
    ],
    canManage: false,
    createdAt: '2026-12-18T08:00:00Z',
    updatedAt: '2026-12-21T10:00:00Z',
  },
];

const DEMO_INITIAL_WORKER_ACCOUNTS: WorkerAccountSlot[] = [
  {
    id: 'slot-codex-alice-pro',
    resourceAddress: 'codex-runner:slot-alice-pro@laptop',
    originSite: 'laptop',
    workerAddress: 'codex-runner@laptop',
    harness: 'codex',
    ownerAddress: 'alice@laptop',
    custodianAddress: null,
    label: 'Codex Pro · RTL & Rust 主力槽',
    health: 'ready',
    remainingPct: 84,
    resetAt: '2026-12-23T23:30:00Z',
    quotaHint: '5h 窗口剩余 84% · 已授权硬件验证组直接使用',
    localPolicy: 'allow_team',
    teamIds: ['team-rtl-verify'],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 1,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: true,
    createdAt: '2026-12-18T10:00:00Z',
    updatedAt: '2026-12-23T16:10:00Z',
  },
  {
    id: 'slot-opencode-bob-pool',
    resourceAddress: 'opencode-runner:slot-bob-pool@laptop',
    originSite: 'laptop',
    workerAddress: 'opencode-runner@laptop',
    harness: 'opencode',
    ownerAddress: 'bob@laptop',
    custodianAddress: null,
    label: 'Qwen3-Coder 480B · Testbench 借用槽',
    health: 'ready',
    remainingPct: 67,
    resetAt: '2026-12-24T00:00:00Z',
    quotaHint: '今日额度剩余 67% · allow_borrow（触发 Mail Gate 审批借用）',
    localPolicy: 'allow_borrow',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 1,
    boundAgentCount: 1,
    viewerAccess: 'borrowable',
    canManagePolicy: false,
    canLogout: false,
    createdAt: '2026-12-19T13:20:00Z',
    updatedAt: '2026-12-23T16:15:00Z',
  },
  {
    id: 'slot-claude-idc-delegated',
    resourceAddress: 'claude-cluster:slot-idc-verilator@idc',
    originSite: 'idc',
    workerAddress: 'claude-cluster@idc',
    harness: 'claude',
    ownerAddress: 'carol@idc',
    custodianAddress: 'alice@laptop',
    label: 'Claude Max · 北京机房 64 核 Verilator 委托槽',
    health: 'ready',
    remainingPct: 76,
    resetAt: '2026-12-23T22:00:00Z',
    quotaHint: '跨站点 share_control 委托给 @alice@laptop 托管本地团队策略',
    localPolicy: 'allow_team',
    teamIds: ['team-rtl-verify'],
    externalPolicy: 'share_control',
    delegations: [
      {
        peerSiteId: 'laptop',
        custodianAddress: 'alice@laptop',
      },
    ],
    activeTurnCount: 0,
    boundAgentCount: 1,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: false,
    createdAt: '2026-12-17T15:00:00Z',
    updatedAt: '2026-12-23T16:12:00Z',
  },
  {
    id: 'slot-codex-alice-expired',
    resourceAddress: 'codex-runner:slot-alice-lab@laptop',
    originSite: 'laptop',
    workerAddress: 'codex-runner@laptop',
    harness: 'codex',
    ownerAddress: 'alice@laptop',
    custodianAddress: null,
    label: 'Codex 备用账号 · OAuth 待重登（可体验 Web PTY 登录）',
    health: 'auth_expired',
    remainingPct: 32,
    resetAt: '2026-12-24T02:00:00Z',
    quotaHint: 'CLI OAuth 令牌已过期 — 点击「重新登录」体验浏览器 Web PTY 终端授权',
    localPolicy: 'owner_only',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 0,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: true,
    createdAt: '2026-12-15T09:30:00Z',
    updatedAt: '2026-12-23T11:40:00Z',
  },
  {
    id: 'slot-gemini-eu-h100',
    resourceAddress: 'gemini-h100:slot-dave-fp8@eu-gpu',
    originSite: 'eu-gpu',
    workerAddress: 'gemini-h100@eu-gpu',
    harness: 'omp',
    ownerAddress: 'dave@eu-gpu',
    custodianAddress: null,
    label: 'Gemini 2.5 Pro · 欧洲 8×H100 性能剖析槽',
    health: 'ready',
    remainingPct: 91,
    resetAt: '2026-12-24T04:00:00Z',
    quotaHint: '1M 上下文窗口 · 跨站点调用由 @dave@eu-gpu 审批',
    localPolicy: 'allow_borrow',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 1,
    viewerAccess: 'borrowable',
    canManagePolicy: false,
    canLogout: false,
    createdAt: '2026-12-16T14:00:00Z',
    updatedAt: '2026-12-23T15:50:00Z',
  },
];

const DEMO_INITIAL_PEER_REQUESTS: PeerPairingRequest[] = [
  {
    id: 'peer-req-osaka-01',
    peerSiteId: 'osaka-fpga',
    peerSiteUuid: '0193f4c8-7a12-7e00-9b1c-4488aa112233',
    peerSpiffeId: 'spiffe://chobits.mesh/site/osaka-fpga',
    peerPublicKeyB64: 'mldsa44+8fK29sLmN4pQ7xR1vT6wZ0yB3cE5gH8jK1mP4sV7xA==',
    peerEndpoint: 'https://osaka-fpga.chobits.mesh:8443',
    peerDescription: '大阪 FPGA 原型验证实验室 · 请求建立 SPIFFE X.509-SVID mTLS 与 Envelope v2 联邦互信',
    direction: 'inbound',
    status: 'pending',
    createdAt: '2026-12-23T16:05:00Z',
  },
  {
    id: 'peer-req-idc-00',
    peerSiteId: 'idc',
    peerSiteUuid: '0193e110-4b20-7c00-8a44-112233445566',
    peerSpiffeId: 'spiffe://chobits.mesh/site/idc',
    peerPublicKeyB64: 'mldsa44+2aB9dC4eF7gH1jK5mN8pQ3rS6tU9vW2xY5zA8bC1dE==',
    peerEndpoint: 'https://idc.internal:8443',
    peerDescription: '北京核心机房 · 64 核 Verilator 与 Claude 算力集群',
    direction: 'outbound',
    status: 'approved',
    decidedBy: 'alice@laptop',
    decidedAt: '2026-12-15T10:12:00Z',
    createdAt: '2026-12-15T10:10:00Z',
  },
];

export function computeTeamForViewer(
  team: StudioTeam,
  viewer: string,
  isSiteAdmin: boolean,
): StudioTeam {
  const viewerSite = parseIdentityAddress(viewer).site;
  const isCreator = sameDemoIdentity(team.creatorAddress, viewer);
  const isAdminMember = team.members.some(
    (m) => sameDemoIdentity(m.address, viewer) && m.role === 'admin',
  );
  return {
    ...team,
    canManage:
      isCreator || isAdminMember || (isSiteAdmin && viewerSite === team.siteId),
  };
}

export function computeAccountSlotForViewer(
  slot: WorkerAccountSlot,
  viewer: string,
  teams: readonly StudioTeam[],
  isSiteAdmin: boolean,
): WorkerAccountSlot {
  const viewerSite = parseIdentityAddress(viewer).site;
  const isOwner = sameDemoIdentity(slot.ownerAddress, viewer);
  const isCustodian =
    Boolean(slot.custodianAddress) && sameDemoIdentity(slot.custodianAddress, viewer);
  const isDelegatedCustodian = slot.delegations.some(
    (d) => d.peerSiteId === viewerSite && sameDemoIdentity(d.custodianAddress, viewer),
  );
  const canManagePolicy =
    isOwner ||
    isCustodian ||
    isDelegatedCustodian ||
    (isSiteAdmin && slot.originSite === viewerSite);
  const canLogout = isOwner || (isSiteAdmin && slot.originSite === viewerSite);

  let viewerAccess: WorkerAccountSlot['viewerAccess'] = 'denied';
  if (isOwner || isCustodian || isDelegatedCustodian) {
    viewerAccess = 'allow';
  } else if (slot.localPolicy === 'allow_global') {
    viewerAccess = 'allow';
  } else if (slot.localPolicy === 'allow_team') {
    const inAllowedTeam = teams.some(
      (tm) =>
        slot.teamIds.includes(tm.id) &&
        tm.members.some((m) => sameDemoIdentity(m.address, viewer)),
    );
    viewerAccess = inAllowedTeam ? 'allow' : 'borrowable';
  } else if (slot.localPolicy === 'allow_borrow') {
    viewerAccess = 'borrowable';
  } else {
    viewerAccess = 'denied';
  }

  return {
    ...slot,
    custodianAddress:
      slot.custodianAddress ??
      slot.delegations.find((d) => d.peerSiteId === viewerSite)?.custodianAddress ??
      null,
    viewerAccess,
    canManagePolicy,
    canLogout,
  };
}

export function isDemoViewerSiteAdmin(viewer: string): boolean {
  return (
    sameDemoIdentity(viewer, 'alice@laptop') ||
    sameDemoIdentity(viewer, 'carol@idc') ||
    sameDemoIdentity(viewer, 'dave@eu-gpu')
  );
}

export function createInitialDemoWorldState(): DemoWorldState {
  const identities = deepClone(INITIAL_IDENTITIES).map((id) => {
    if (id.address === 'codex-5.3@laptop') {
      return { ...id, accountSlotId: 'slot-codex-alice-pro' };
    }
    if (id.address === 'qwen-coder@laptop') {
      return { ...id, accountSlotId: 'slot-opencode-bob-pool' };
    }
    if (id.address === 'claude-opus@idc') {
      return { ...id, accountSlotId: 'slot-claude-idc-delegated' };
    }
    if (id.address === 'gemini-pro@eu-gpu') {
      return { ...id, accountSlotId: 'slot-gemini-eu-h100' };
    }
    return id;
  });

  const filesByThread = deepClone(INITIAL_FILES_BY_THREAD);
  const foldersByThread = deriveFoldersByThread(filesByThread);
  const threads = enrichSeedThreads(deepClone(INITIAL_THREADS), identities);

  return {
    bootId: 'demo-boot-v2',
    currentSeq: 100,
    authMode: { kind: 'ok' },
    viewer: 'alice@laptop',
    peeringEnabled: true,
    sites: deepClone(INITIAL_SITES),
    identities,
    workerResources: deepClone(INITIAL_WORKER_RESOURCES),
    workerAccounts: deepClone(DEMO_INITIAL_WORKER_ACCOUNTS),
    teams: deepClone(DEMO_INITIAL_TEAMS),
    projects: deepClone(INITIAL_PROJECTS),
    threads,
    wikiByProject: deepClone(INITIAL_WIKI_BY_PROJECT),
    mailHolds: deepClone(INITIAL_MAIL_HOLDS),
    mailGatePolicy: deepClone(INITIAL_MAIL_GATE_POLICY),
    userPinnedByViewer: deepClone(INITIAL_USER_PINNED_THREADS),
    userArchivedByViewer: {},
    userVirtualDirsByViewer: deepClone(INITIAL_USER_VIRTUAL_DIRS),
    userThreadDirByViewer: deepClone(INITIAL_USER_THREAD_DIRS),
    userThreadDraftsByViewer: deepClone(INITIAL_USER_THREAD_DRAFTS),
    resourceShares: deepClone(INITIAL_RESOURCE_SHARES),
    approvalHistory: deepClone(INITIAL_APPROVAL_HISTORY),
    peerRequests: deepClone(DEMO_INITIAL_PEER_REQUESTS),
    preferencesByViewer: {
      'alice@laptop': {
        theme: 'light',
        locale: 'zh-CN',
        editorWordWrap: false,
        compareSideBySide: true,
      },
    },
    filesByThread,
    foldersByThread,
    gitByThread: deepClone(INITIAL_GIT_BY_THREAD),
    loginSessions: {},
  };
}

export function buildBootstrapForWorld(state: DemoWorldState): StudioBootstrapResponse {
  const viewer = state.viewer;
  const isSiteAdmin = isDemoViewerSiteAdmin(viewer);
  const teams = state.teams.map((tm) => computeTeamForViewer(tm, viewer, isSiteAdmin));
  const workerAccounts = state.workerAccounts.map((slot) =>
    computeAccountSlotForViewer(slot, viewer, teams, isSiteAdmin),
  );
  const prefs = state.preferencesByViewer[viewer] ?? {
    theme: 'light',
    locale: 'zh-CN',
    editorWordWrap: false,
    compareSideBySide: true,
  };

  return deepClone({
    bootId: state.bootId,
    currentSeq: state.currentSeq,
    peeringEnabled: state.peeringEnabled,
    viewer,
    isSiteAdmin,
    sites: state.sites,
    identities: state.identities,
    workerResources: state.workerResources,
    workerAccounts,
    teams,
    projects: state.projects,
    threads: state.threads,
    wikiByProject: state.wikiByProject,
    mailHolds: state.mailHolds,
    mailGatePolicy: state.mailGatePolicy,
    userPinnedThreads: state.userPinnedByViewer[viewer] ?? [],
    userPinnedByViewer: state.userPinnedByViewer,
    userArchivedThreads: state.userArchivedByViewer[viewer] ?? [],
    userArchivedByViewer: state.userArchivedByViewer,
    userVirtualDirs: state.userVirtualDirsByViewer[viewer] ?? [],
    userVirtualDirsByViewer: state.userVirtualDirsByViewer,
    userThreadDirs: state.userThreadDirByViewer[viewer] ?? {},
    userThreadDirByViewer: state.userThreadDirByViewer,
    userThreadDrafts: state.userThreadDraftsByViewer[viewer] ?? [],
    userThreadDraftsByViewer: state.userThreadDraftsByViewer,
    resourceShares: state.resourceShares,
    approvalHistory: state.approvalHistory,
    peerRequests: state.peerRequests,
    preferences: prefs,
    filesByThread: state.filesByThread,
    foldersByThread: state.foldersByThread,
    gitByThread: state.gitByThread,
  });
}
