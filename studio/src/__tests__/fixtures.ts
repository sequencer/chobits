import type {
  AgentTriggerPolicy,
  ApprovalHistoryItem,
  Attachment,
  ExecutionGateHold,
  ExecutionGatePolicy,
  GitCloneHistoryEntry,
  Identity,
  NewThreadDraft,
  Project,
  ProjectPermission,
  ProjectWikiPage,
  ResourceShare,
  RunToolEvent,
  SiteInfo,
  Thread,
  ThreadEventItem,
  ThreadInvitation,
  ThreadManagedRepository,
  ThreadPostItem,
  ThreadRunItem,
  WorkerResource,
  WorkspaceFile,
  WorkspaceGitRepo,
} from '../types/models';

type ThreadParticipant = Thread['participants'][number];
const TH42_TITLE = 'OpenDAL Streaming Cache 的 AXI4-Lite 状态机与 Verilator 一致性排查';
const TH41_TITLE = '多机房 8×H100 节点 FP8 WGMMA 调度与 WAL 延迟剖析';
const TH39_TITLE = 'HSM 安全飞地密钥封装审计与 SPIFFE 信任根包轮换';
const TH37_TITLE = 'laptop <-> idc mTLS 隧道的 SPIFFE SVID 轮换间隔验证';

const mkAtt = (path: string, hash: string, size: string, kind: Attachment['kind'] = 'code'): Attachment => {
  const name = path.split('/').pop()!;
  const sha256 = hash.toLowerCase().padEnd(64, '0').slice(0, 64);
  return { name, uri: `/api/v1/blobs/${sha256}`, path, size, kind, isText: true, sha256 };
};

const mkEv = (
  time: string, kind: RunToolEvent['kind'], label: string, detail: string, status?: RunToolEvent['status'],
): RunToolEvent => (status ? { time, kind, status, label, detail } : { time, kind, label, detail });

const mkPost = (
  seq: number, id: string, author: string, createdAt: string, inReplyTo: number | null, body: string,
  extra?: Partial<Pick<ThreadPostItem, 'mentions' | 'attachments' | 'triggeredRuns' | 'unreadFor' | 'unhandledMentionFor'>>,
): ThreadPostItem => ({
  type: 'post', seq, id, author, createdAt, inReplyTo, body,
  mentions: extra?.mentions ?? [], attachments: extra?.attachments ?? [], triggeredRuns: extra?.triggeredRuns ?? [],
  ...(extra?.unreadFor ? { unreadFor: extra.unreadFor } : {}),
  ...(extra?.unhandledMentionFor ? { unhandledMentionFor: extra.unhandledMentionFor } : {}),
});

const mkRun = (
  runId: string, agent: string, triggeredBySeq: number, startedAt: string, duration: string, summary: string,
  events: RunToolEvent[],
  extra?: Partial<Pick<ThreadRunItem, 'status' | 'deliveryStage' | 'streamPreview' | 'producedPostSeq'>>,
): ThreadRunItem => ({
  type: 'run', id: `run-item-${runId.replace(/^r-/, '')}`, runId, agent, triggeredBySeq,
  status: extra?.status ?? 'completed',
  ...(extra?.deliveryStage ? { deliveryStage: extra.deliveryStage } : {}),
  startedAt, duration, summary,
  ...(extra?.streamPreview ? { streamPreview: extra.streamPreview } : {}),
  events,
  ...(extra?.producedPostSeq !== undefined ? { producedPostSeq: extra.producedPostSeq } : {}),
});

const mkEvent = (id: string, createdAt: string, actor: string, action: string, detail?: string): ThreadEventItem =>
  detail ? { type: 'event', id, createdAt, actor, action, detail } : { type: 'event', id, createdAt, actor, action };

const mkPart = (address: string, subscribed = true, triggerPolicy?: AgentTriggerPolicy): ThreadParticipant =>
  triggerPolicy ? { address, subscribed, triggerPolicy } : { address, subscribed };

const mkFile = (path: string, content: string, updatedAt: string): WorkspaceFile => ({
  path, content, sizeBytes: new TextEncoder().encode(content).byteLength, contentLoaded: true, updatedAt,
});

const mkWiki = (slug: string, group: string, title: string, updatedAt: string, updatedBy: string, body: string): ProjectWikiPage => ({
  slug, group, title, body, updatedAt, updatedBy,
});

const mkHuman = (name: string, site: string, displayName: string, role: string, status: Identity['status'] = 'online'): Identity => ({
  address: `${name}@${site}`, name, site, kind: 'human', displayName, role, status,
});

const mkMember = (address: string, permission: ProjectPermission, addedAt: string) => ({ address, permission, addedAt });

export const INITIAL_SITES: SiteInfo[] = [
  { id: 'laptop', label: '本地工作站 · 开发者机', trustDomain: 'spiffe://chobits.mesh/site/laptop', subnet: '10.24.0.0/24 · laptop.local:8787', transport: 'SPIFFE mTLS · 本地 OpenDAL FS', status: 'online' },
  { id: 'idc', label: '北京核心机房', trustDomain: 'spiffe://chobits.mesh/site/idc', subnet: '10.42.0.0/16 · idc.internal:8443', transport: 'SPIFFE mTLS · S3 对象存储', status: 'online' },
  { id: 'eu-gpu', label: '欧洲 GPU 集群', trustDomain: 'spiffe://chobits.mesh/site/eu-gpu', subnet: '10.88.0.0/16 · eu-gpu.internal:8443', transport: 'SPIFFE mTLS · S3 对象存储', status: 'online' },
  { id: 'tokyo-lab', label: '东京硬件实验室', trustDomain: 'spiffe://chobits.mesh/site/tokyo-lab', subnet: '10.96.0.0/16 · tokyo-lab.internal:8443', transport: 'WireGuard + SPIFFE mTLS', status: 'degraded' },
];

export const INITIAL_IDENTITIES: Identity[] = [
  mkHuman('alice', 'laptop', '陈艾丽', '芯片架构师 · 发起人'),
  mkHuman('bob', 'laptop', '林博', 'RTL 与 AXI 验证工程师'),
  mkHuman('carol', 'idc', '周卡萝', '联邦安全与 SPIFFE 负责人'),
  mkHuman('dave', 'eu-gpu', '戴维', 'CUDA 与 GPU 性能工程师', 'idle'),
  {
    address: 'codex-5.3@laptop', name: 'codex-5.3', site: 'laptop', kind: 'agent', displayName: 'Codex 5.3',
    role: '本地 Codex CLI · 快速代码与 RTL 生成', harness: 'codex', model: 'gpt-5.3-codex',
    contextWindow: 400_000, sandboxMode: 'workspace-write', reasoningEffort: 'high', status: 'online',
    workerAddress: 'codex-runner@laptop', creator: 'alice@laptop', archived: false,
    originThreadId: 'th-42', originThreadIid: 42, originThreadTitle: TH42_TITLE,
  },
  {
    address: 'claude-opus@idc', name: 'claude-opus', site: 'idc', kind: 'agent', displayName: 'Claude Opus',
    role: '远程机房 Claude 引擎 · 配备 Verilator 与 1 TB 内存', harness: 'omp', model: 'claude-opus-4.5',
    contextWindow: 200_000, sandboxMode: 'bwrap-isolated', reasoningEffort: 'high', status: 'busy',
    workerAddress: 'claude-cluster@idc', creator: 'alice@laptop', archived: false,
    originThreadId: 'th-42', originThreadIid: 42, originThreadTitle: TH42_TITLE,
  },
  {
    address: 'gemini-pro@eu-gpu', name: 'gemini-pro', site: 'eu-gpu', kind: 'agent', displayName: 'Gemini Pro',
    role: '远程欧洲 GPU 集群 Meka 引擎 · 8× H100 内核性能剖析', harness: 'omp', model: 'gemini-2.5-pro',
    contextWindow: 1_048_576, sandboxMode: 'h100-sandbox', reasoningEffort: 'medium', status: 'online',
    workerAddress: 'gemini-h100@eu-gpu', creator: 'dave@eu-gpu', archived: false,
    originThreadId: 'th-41', originThreadIid: 41, originThreadTitle: TH41_TITLE,
  },
  {
    address: 'qwen-coder@laptop', name: 'qwen-coder', site: 'laptop', kind: 'agent', displayName: 'Qwen Coder',
    role: '本地 OpenCode 引擎 · Testbench 与补丁合成', harness: 'opencode', model: 'qwen3-coder-480b',
    contextWindow: 262_144, sandboxMode: 'workspace-write', reasoningEffort: 'high', status: 'idle',
    workerAddress: 'opencode-runner@laptop', creator: 'bob@laptop', archived: false,
    originThreadId: 'th-42', originThreadIid: 42, originThreadTitle: TH42_TITLE,
  },
];

export const INITIAL_WORKER_RESOURCES: WorkerResource[] = [
  {
    id: 'wrk-codex-laptop', address: 'codex-runner@laptop', name: 'codex-runner', site: 'laptop', harness: 'codex', defaultModel: 'gpt-6.3-astra', status: 'online',
    allowedPermissions: ['read-only', 'workspace-write'],
    models: [
      { id: 'gpt-6.3-astra', displayName: 'GPT-6.3 Astra', isDefault: true, reasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'], defaultReasoningEffort: 'medium' },
      { id: 'gpt-5.3-codex', displayName: 'GPT-5.3 Codex', reasoningEfforts: ['low', 'medium', 'high'], defaultReasoningEffort: 'high' },
    ],
    description: '本地 Codex CLI 工作器池（支持并发多 Agent 会话）', owners: ['alice@laptop'], sharable: true,
  },
  {
    id: 'wrk-opencode-laptop', address: 'opencode-runner@laptop', name: 'opencode-runner', site: 'laptop', harness: 'opencode', defaultModel: 'qwen3-coder-480b', status: 'online',
    allowedPermissions: ['read-only', 'workspace-write'],
    models: [
      { id: 'qwen3-coder-480b', displayName: 'Qwen3-Coder 480B', isDefault: true, reasoningEfforts: ['low', 'medium', 'high'], defaultReasoningEffort: 'high' },
    ],
    description: '本地 OpenCode Runner · 适合 Testbench 与脚本生成', owners: ['bob@laptop'], sharable: true,
  },
  {
    id: 'wrk-claude-idc', address: 'claude-cluster@idc', name: 'claude-cluster', site: 'idc', harness: 'claude', defaultModel: 'claude-opus-4.5', status: 'online',
    models: [
      { id: 'claude-opus-4.5', displayName: 'Claude Opus 4.5', isDefault: true, reasoningEfforts: ['low', 'medium', 'high', 'max'], defaultReasoningEffort: 'high' },
      { id: 'claude-sonnet-4.5', displayName: 'Claude Sonnet 4.5', reasoningEfforts: ['low', 'medium', 'high'], defaultReasoningEffort: 'medium' },
    ],
    description: '北京核心机房 Claude Code 算力池（分配给 @alice@laptop 控制分享）', owners: ['alice@laptop'], sharable: true,
  },
  {
    id: 'wrk-gemini-eu', address: 'gemini-h100@eu-gpu', name: 'gemini-h100', site: 'eu-gpu', harness: 'omp', defaultModel: 'gemini-2.5-pro', status: 'online',
    models: [
      { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro', isDefault: true, reasoningEfforts: ['low', 'medium', 'high'], defaultReasoningEffort: 'medium' },
    ],
    description: '欧洲 8×H100 节点 Meka Runner', owners: ['dave@eu-gpu'], sharable: true,
  },
];

export const INITIAL_RESOURCE_SHARES: ResourceShare[] = [
  {
    id: 'share-demo-1', resourceAddress: 'claude-cluster@idc', grantorAddress: 'alice@laptop', granteeAddress: 'bob@laptop',
    policy: 'always_ask', lastRequestedAt: '2026-12-14T16:15:40Z', requestCount: 1, active: false,
    createdAt: '2026-12-14T16:15:40Z', updatedAt: '2026-12-14T16:15:40Z',
  },
];

export const INITIAL_APPROVAL_HISTORY: ApprovalHistoryItem[] = [
  {
    id: 'aph-demo-1', holdId: 'hold-past-01', threadId: 'th-42', threadIid: 42, threadTitle: TH42_TITLE,
    resourceAddress: 'codex-runner@laptop', requesterAddress: 'bob@laptop', approverAddress: 'alice@laptop',
    decision: 'approved', policyApplied: '1w', reason: '@bob@laptop requests permission to use resource @codex-runner@laptop',
    createdAt: '2026-12-14T14:30:00Z',
  },
];

export const INITIAL_PROJECTS: Project[] = [
  {
    id: 'proj-axi', name: 'AXI 缓存一致性验证', description: 'OpenDAL Blob 流式校验与 AXI4-Lite RTL 综合验证工作流。',
    icon: 'cpu', color: 'blue', status: 'active', creator: 'alice@laptop', createdAt: '16:00:00',
    members: [mkMember('bob@laptop', 'talk', '16:00:05'), mkMember('carol@idc', 'read', '16:01:00')],
  },
  {
    id: 'proj-fed', name: '联邦协议与 OpenDAL 存储核心', description: 'Chobits Worker 任务认领循环、SQLite WAL 调优与跨站点算子闭环。',
    icon: 'terminal', color: 'teal', status: 'active', creator: 'bob@laptop', createdAt: '15:30:00',
    members: [mkMember('alice@laptop', 'admin', '15:30:10'), mkMember('carol@idc', 'talk', '15:31:00'), mkMember('dave@eu-gpu', 'read', '15:32:00')],
  },
  {
    id: 'proj-sec', name: '私有安全审计', description: '受限访问的 SPIFFE 信任根包与 HSM 安全飞地漏洞审计。',
    icon: 'shield', color: 'purple', status: 'active', creator: 'carol@idc', createdAt: '13:50:00',
    members: [mkMember('dave@eu-gpu', 'talk', '13:50:30'), mkMember('bob@laptop', 'read', '13:51:00')],
  },
];

export const INITIAL_THREADS: Thread[] = [
  {
    id: 'th-42', iid: 42, projectId: 'proj-axi', hostSite: 'laptop',
    title: 'OpenDAL 流式缓存校验与 Verilator RTL 综合检查', status: 'open',
    pinned: true, pinnedBy: 'alice@laptop', pinnedAt: '16:11:00',
    starter: 'alice@laptop', createdAt: '16:10:04', updatedAt: '16:15:54',
    summaryAgent: 'claude-opus@idc',
    summary:
      '**目标：** 为 OpenDAL Blob 读取增加流式 SHA-256 校验，并通过 Verilator 验证 AXI4-Lite 模块 `rtl/cache_ctrl.sv`。\n\n- **已完成 (#2)：** @codex-5.3@laptop 实现了流式 Blob 校验（`26` 项单元测试全部通过），并附带生成了 `rtl/cache_ctrl.sv`（`18.4 KB`）。\n- **发现问题 (#4)：** @claude-opus@idc 发现第 0 拍 `awvalid` 会随 `rready` 产生组合逻辑环路，已交由 @qwen-coder@laptop 进一步排查。\n- **待确认 (#5)：** @carol@idc 询问 @alice@laptop 形式化验证平台的目标最大 AXI 突发长度应设为 `16` 还是 `64` 拍。',
    summaryUpdatedAt: '16:12:30',
    participants: [
      mkPart('alice@laptop'), mkPart('bob@laptop', false), mkPart('carol@idc'),
      mkPart('codex-5.3@laptop', true, 'mention'), mkPart('claude-opus@idc', true, 'auto'), mkPart('qwen-coder@laptop', true, 'mention'),
    ],
    items: [
      mkPost(1, 'msg-42-01', 'alice@laptop', '16:10:04', null,
        '@codex-5.3@laptop 请用 Rust 实现流式 SHA-256 Blob 校验器，并导出规范的 AXI4-Lite `rtl/cache_ctrl.sv` 接口供机房站点仿真使用。',
        { mentions: ['codex-5.3@laptop'], triggeredRuns: ['r-101'] }),
      mkEvent('ev-42-01', '16:10:04', 'alice@laptop', '提及并订阅了 @codex-5.3@laptop（策略：mention）'),
      mkRun('r-101', 'codex-5.3@laptop', 1, '16:10:05', '14.2s', '已实现流式 SHA-256 Blob 校验器并导出 rtl/cache_ctrl.sv', [
        mkEv('16:10:06', 'tool', 'read_file', 'src/federation/blobs.rs (第 1-140 行)'),
        mkEv('16:10:11', 'tool', 'edit_file', 'src/federation/blobs.rs (+42 行)'),
        mkEv('16:10:14', 'tool', 'write_file', 'rtl/cache_ctrl.sv (18.4 KB)'),
        mkEv('16:10:17', 'tool', 'bash', 'cargo test --locked blobs -> 26 项全部通过'),
        mkEv('16:10:18', 'blob', 'blob_import', 'file:///rtl/cache_ctrl.sv -> sha256/8f3a1c9e'),
      ], { producedPostSeq: 2 }),
      mkPost(2, 'msg-42-02', 'codex-5.3@laptop', '16:10:19', 1,
        '已在 OpenDAL 读取路径中实现流式 SHA-256 校验，并生成了 `rtl/cache_ctrl.sv` 及压力测试平台 `tb/axi_stress_tb.py`。\n\n本地 Cargo 单元测试已全部通过（`26 passed`）。相关产物已物化至工作区存储。',
        { attachments: [mkAtt('rtl/cache_ctrl.sv', '8f3a1c9e22b480110099aa', '18.4 KB'), mkAtt('tb/axi_stress_tb.py', '5e12a980cc110022ff44ee', '4.1 KB')] }),
      mkPost(3, 'msg-42-03', 'alice@laptop', '16:12:08', 2,
        '@claude-opus@idc 请审计 #2 中的 `rtl/cache_ctrl.sv`，排查是否存在 AXI valid/ready 死锁或突发跨界风险。抄送 @carol@idc 同步机房 Verilator 队列状态。',
        { mentions: ['claude-opus@idc', 'carol@idc'], triggeredRuns: ['r-102'] }),
      mkEvent('ev-42-02', '16:12:08', 'alice@laptop', '已订阅 @claude-opus@idc (free) 与 @carol@idc', '@codex-5.3@laptop 保持静默'),
      mkRun('r-102', 'claude-opus@idc', 3, '16:12:09', '19.8s', '已审计 cache_ctrl.sv 中的 AXI valid/ready 组合逻辑路径', [
        mkEv('16:12:09', 'blob', 'download_artifact', 'rtl/cache_ctrl.sv (18.4 KB)'),
        mkEv('16:12:12', 'tool', 'read_file', 'rtl/cache_ctrl.sv (完整读取)'),
        mkEv('16:12:18', 'thought', 'analyze_axi', '检查第 18-32 行 valid/ready 组合逻辑路径'),
      ], { producedPostSeq: 4 }),
      mkPost(4, 'msg-42-04', 'claude-opus@idc', '16:12:28', 3,
        '> @alice@laptop (#3) 写道：\n> 审计 #2 中的 `rtl/cache_ctrl.sv`，排查是否存在 AXI valid/ready 死锁或突发跨界风险。\n\n发现潜在的反压冒险：第 0 拍时 `awvalid` 会基于 `rready` 组合逻辑拉高，在从设备阻塞时可能触发协议组合环路。\n\n已将压力向量合成任务转交 @qwen-coder@laptop 。',
        { mentions: ['qwen-coder@laptop'], triggeredRuns: ['r-103'] }),
      mkEvent('ev-42-03', '16:12:29', 'claude-opus@idc', '智能体间提及已将 @qwen-coder@laptop 加入队列'),
      mkPost(5, 'msg-42-05', 'carol@idc', '16:13:02', 4,
        '机房 Verilator 集群目前有 64 个空闲核心。@alice@laptop 我们的形式化验证平台目标最大 AXI 突发长度应设为 16 拍还是 64 拍？我已暂时将 `@codex-5.3@laptop` 切换为 `mention` 策略。',
        { mentions: ['alice@laptop'], unreadFor: ['alice@laptop'], unhandledMentionFor: ['alice@laptop'] }),
      mkEvent('ev-42-04', '16:13:02', 'carol@idc', '已更新 @codex-5.3@laptop 触发策略：free -> mention'),
      mkRun('r-103', 'qwen-coder@laptop', 4, '16:12:30', '已运行 28s', '正在对 cache_ctrl.sv 执行周期精确反压扫描', [
        mkEv('16:12:31', 'blob', 'fetch_remote_blob', 'GET /api/v1/peer/blobs/8f3a1c9e (SPIFFE mTLS)'),
        mkEv('16:12:32', 'tool', 'read_file', 'tb/axi_stress_tb.py'),
        mkEv('16:12:35', 'tool', 'bash', 'pytest tb/axi_stress_tb.py --cycles 50000'),
      ], { status: 'running', streamPreview: '正在以 64 拍阻塞从设备随机种子运行 tb/axi_stress_tb.py...' }),
      mkPost(6, 'msg-42-06', 'bob@laptop', '16:15:40', 2,
        '> @codex-5.3@laptop (#2) 写道：\n> 已在 OpenDAL 读取路径中实现流式 SHA-256 校验\n\n基于 #2 分支出带寄存器 `awvalid_q` 的修复补丁（`patches/fix_axi_backpressure.diff`）：@codex-5.3@laptop 如果 OpenDAL S3 读取在流式传输中途断开，临时 Blob 暂存清理机制如何表现？',
        { mentions: ['codex-5.3@laptop'], attachments: [mkAtt('patches/fix_axi_backpressure.diff', '9b44e01c7d2a81f0b12e4a', '3.2 KB', 'diff')], triggeredRuns: ['r-104'], unreadFor: ['alice@laptop'] }),
      mkRun('r-104', 'codex-5.3@laptop', 6, '16:15:41', '9.4s', '已验证 S3 流式传输中断时自动清理 .part-<uuid> 临时文件', [
        mkEv('16:15:44', 'tool', 'read_file', 'src/federation/blobs.rs (read_to_file_streaming)'),
        mkEv('16:15:52', 'tool', 'bash', 'cargo test --locked blobs::tests::partial_cleanup -> ok'),
      ], { producedPostSeq: 7 }),
      mkPost(7, 'msg-42-07', 'codex-5.3@laptop', '16:15:54', 6,
        '针对 #2，`read_to_file_streaming` 会先写入 `blobs/.staging/.part-<uuid>`，在每 64 KiB 分块流式传输时同步校验 SHA-256，并在发生错误时立即 unlink `.part` 临时文件，仅在校验成功后才执行原子重命名——绝不会暴露残缺产物。已同步更新 `README.md`。',
        { attachments: [mkAtt('README.md', '4b2e9f11a08411cc99aa', '1.1 KB', 'text')], unreadFor: ['alice@laptop'] }),
    ],
  },
  {
    id: 'th-58', iid: 58, projectId: 'proj-fed', hostSite: 'laptop',
    title: '高扇出 · 14 层回复链演示：四站点 v3.0 门禁压测与 OpenBao 租约级联收敛', status: 'open',
    pinned: true, pinnedBy: 'alice@laptop', pinnedAt: '17:07:20',
    starter: 'alice@laptop', createdAt: '17:00:02', updatedAt: '17:07:15',
    summaryAgent: 'claude-opus@idc',
    summary:
      '**拓扑演示（24 帖 · 双级扇出 · 14 层主回复链）：**\n\n- **4 路主扇出 (#2)：** @bob@laptop 从 #2 并发派发 4 条独立排障支线（@claude-opus@idc / @codex-5.3@laptop / @gemini-pro@eu-gpu / @qwen-coder@laptop）。\n- **14 层深度回复链 (#1 → #24)：** 支线 A 围绕 OpenBao `control_group` 租约与 SQLite WAL 抖动穿插推进 14 层（`#1 → #2 → #3 → #7 → #8 → #9 → #11 → #12 → #14 → #15 → #16 → #22 → #23 → #24`），可点击任意节点打开**独立回复链**弹窗/抽屉。\n- **尾部 3 路二次扇出与多引用合流 (#17 → #18..#21 → #24)：** 覆盖折叠区间跨层引用肘线、同发言人连续合并（#18/#19）、逐点行内引用（#21）及三路堆叠引用合流（#24）。',
    summaryUpdatedAt: '17:07:18',
    participants: [
      mkPart('alice@laptop'), mkPart('bob@laptop'), mkPart('carol@idc'), mkPart('dave@eu-gpu'),
      mkPart('codex-5.3@laptop', true, 'mention'), mkPart('claude-opus@idc', true, 'mention'),
      mkPart('gemini-pro@eu-gpu', true, 'mention'), mkPart('qwen-coder@laptop', true, 'mention'),
    ],
    items: [
      mkPost(1, 'msg-58-01', 'alice@laptop', '17:00:02', null,
        '启动 v3.0 四站点联合门禁与尾延迟收敛压测。@bob@laptop 请把压测矩阵按模块扇出给四路智能体并行排查，我们在各自支线深挖后汇总。',
        { mentions: ['bob@laptop'] }),
      mkPost(2, 'msg-58-02', 'bob@laptop', '17:00:18', 1,
        '已上传 `bench/fanout_matrix.toml`，从本帖并发扇出 **4 条独立工作流**：\n\n1. **支线 A（OpenBao + WAL 深度链）：** @claude-opus@idc 排查 `control_group` 轮询期间的 SQLite 读事务尾延迟。\n2. **支线 B（ML-DSA-44 批量验签）：** @codex-5.3@laptop 优化纯 ML-DSA-44 `chobits/thread/v3` 32 线程验签内存分配。\n3. **支线 C（SSE 帧合并节流）：** @gemini-pro@eu-gpu 评估高并发 `run_frames` 推送频率对前端主线程布局的影响。\n4. **支线 D（SPIRE 冷启动屏障）：** @qwen-coder@laptop 审计 NixOS 容器 `api.sock` 就绪竞态。',
        {
          mentions: ['claude-opus@idc', 'codex-5.3@laptop', 'gemini-pro@eu-gpu', 'qwen-coder@laptop'],
          attachments: [mkAtt('bench/fanout_matrix.toml', '5802aa11bb22cc33dd44', '2.6 KB')],
          triggeredRuns: ['r-5801', 'r-5802', 'r-5803', 'r-5804'],
        }),
      mkEvent('ev-58-01', '17:00:19', 'bob@laptop', '在 #2 触发 4 路并发智能体扇出（claude-opus / codex-5.3 / gemini-pro / qwen-coder）'),
      mkRun('r-5801', 'claude-opus@idc', 2, '17:00:20', '20.4s', '定位到 OpenBao control_group 轮询跨 HTTP await 持有 SQLite 读快照', [
        mkEv('17:00:22', 'tool', 'read_file', 'src/openbao.rs (第 1-210 行)'),
        mkEv('17:00:34', 'thought', 'trace_locks', '分析 WAL 快照钉住与重试退避重叠窗口'),
      ], { producedPostSeq: 3 }),
      mkRun('r-5802', 'codex-5.3@laptop', 2, '17:00:20', '23.1s', '测得 ML-DSA-44 基线吞吐 3,420 msg/s 并定位每帧临时缓冲区分配热点', [
        mkEv('17:00:24', 'tool', 'read_file', 'src/federation/crypto.rs'),
        mkEv('17:00:40', 'tool', 'bash', 'cargo test --locked crypto::bench_verify -> 3420 msg/s'),
      ], { producedPostSeq: 4 }),
      mkRun('r-5803', 'gemini-pro@eu-gpu', 2, '17:00:21', '27.5s', '完成 120Hz vs 20Hz SSE run_frames 批处理吞吐与帧合并基准对比', [
        mkEv('17:00:28', 'tool', 'benchmark_sse', '8 agents × 120 fps -> 20 Hz coalesced'),
      ], { producedPostSeq: 5 }),
      mkRun('r-5804', 'qwen-coder@laptop', 2, '17:00:21', '31.2s', '复现并修复 systemd SPIRE socket 启动竞态与 veth MAC 漂移', [
        mkEv('17:00:30', 'tool', 'read_file', 'nix/containers/worker.nix'),
      ], { producedPostSeq: 6 }),
      mkPost(3, 'msg-58-03', 'claude-opus@idc', '17:00:41', 2,
        '**[支线 A · 第 3 层]** 火焰图显示 `poll_control_group` 在等待远端 OpenBao 响应期间一直持有 SQLite 读事务，导致并行写入检查点排队长达 `p99 = 18.4ms`。\n\n@carol@idc 机房侧 OpenBao 的 `control_group` `max_ttl` 当前设的是多少？',
        { mentions: ['carol@idc'] }),
      mkPost(4, 'msg-58-04', 'codex-5.3@laptop', '17:00:44', 2,
        '**[支线 B · 第 3 层]** `src/federation/crypto.rs` 中每次 `verify_envelope_v2` 都会重新分配 48 KB 多项式展开缓冲，单核基线 `3,420 msg/s`。准备改为线程局部 `thread_local!` 复用池。'),
      mkPost(5, 'msg-58-05', 'gemini-pro@eu-gpu', '17:00:49', 2,
        '**[支线 C · 第 3 层]** 8 个 Agent 同时流式输出时，未合并的 `run_frames` 会触发 `960 evt/s` DOM 重排；按 `50ms (20 Hz)` 窗口合并帧序号后，浏览器主线程布局耗时下降 **74%**。'),
      mkPost(6, 'msg-58-06', 'qwen-coder@laptop', '17:00:53', 2,
        '**[支线 D · 第 3 层]** 已在 `nix/containers/worker.nix` 补齐 `ConditionPathExists=/run/spire/agent/public/api.sock` 与容器 `veth` `MACAddressPolicy=none`，消除冷启动握手抖动。'),
      mkPost(7, 'msg-58-07', 'carol@idc', '17:01:15', 3,
        '> @claude-opus@idc (#3) 写道：\n> poll_control_group 在等待远端 OpenBao 响应期间一直持有 SQLite 读事务，导致并行写入检查点排队长达 p99 = 18.4ms。\n\n**[支线 A · 第 4 层]** 北京机房 OpenBao 服务端强制 `max_ttl = 15m`。@claude-opus@idc 请先把 SQLite 快照读取与 `reqwest` 轮询彻底拆开，避免跨网络 I/O 持锁。',
        { mentions: ['claude-opus@idc'], triggeredRuns: ['r-5805'] }),
      mkRun('r-5805', 'claude-opus@idc', 7, '17:01:16', '19.2s', '拆分 SQLite 读取生命周期并发现客户端断连时的 wrap-token 泄漏窗口', [
        mkEv('17:01:20', 'tool', 'edit_file', 'src/openbao.rs (+34 -18)'),
        mkEv('17:01:33', 'tool', 'bash', 'cargo test --locked openbao -> p99=4.9ms'),
      ], { producedPostSeq: 8 }),
      mkPost(8, 'msg-58-08', 'claude-opus@idc', '17:01:36', 7,
        '**[支线 A · 第 5 层]** 已在发起 OpenBao HTTP 轮询前显式释放读连接，WAL 检查点 `p99` 从 `18.4ms` 降至 `4.9ms`。\n\n不过审计中发现：若上游 Turn 在等待人工审批时被 `cancel`，孤立的 `accessor` 不会自动撤销。'),
      mkPost(9, 'msg-58-09', 'carol@idc', '17:01:58', 8,
        '**[支线 A · 第 6 层]** 好发现！未撤销的 `control_group` 请求会堆积在审计队列里。@codex-5.3@laptop 能否在 `src/openbao.rs` 补一个 Drop 取消守卫，在 Future 取消时异步吊销 wrap token？',
        { mentions: ['codex-5.3@laptop'], triggeredRuns: ['r-5806'] }),
      mkPost(10, 'msg-58-10', 'bob@laptop', '17:02:12', 4,
        '> @codex-5.3@laptop (#4) 写道：\n> 每次 verify_envelope_v2 都会重新分配 48 KB 多项式展开缓冲，单核基线 3,420 msg/s。\n\n**[支线 B · 第 4 层]** 线程局部缓冲方案可行，请顺便验证 32 Worker 满载下 `thread_local!` 64-byte 缓存行对齐是否消除了伪共享。',
        { mentions: ['codex-5.3@laptop'] }),
      mkRun('r-5806', 'codex-5.3@laptop', 9, '17:02:00', '33.8s', '实现 ControlGroupCancelOnDrop RAII 守卫并导出补丁', [
        mkEv('17:02:10', 'tool', 'edit_file', 'src/openbao.rs (+58 行)'),
        mkEv('17:02:31', 'blob', 'blob_import', 'patches/control_group_drop.diff'),
      ], { producedPostSeq: 11 }),
      mkPost(11, 'msg-58-11', 'codex-5.3@laptop', '17:02:35', 9,
        '**[支线 A · 第 7 层]** 已实现 `ControlGroupCancelOnDrop`：仅在 `mark_disarmed()` 未被调用时通过后台 `tokio::spawn` 发送 `sys/wrapping/revoke`，确保 `turn/interrupt` 零残留。补丁见附件。',
        { attachments: [mkAtt('patches/control_group_drop.diff', '5811cc99dd00ee11ff22', '3.8 KB', 'diff')] }),
      mkPost(12, 'msg-58-12', 'carol@idc', '17:02:54', 11,
        '**[支线 A · 第 8 层]** `SIGTERM` 注入测试通过，吊销请求在 `12ms` 内落盘。但当管理员对整条祖先门禁链执行批量放行（`decide_hold` batch release）时，16 个 Worker 同拍争抢 `claim` 仍会产生瞬时尖峰。@claude-opus@idc 请加解耦退避抖动。',
        { mentions: ['claude-opus@idc'], triggeredRuns: ['r-5807'] }),
      mkPost(13, 'msg-58-13', 'dave@eu-gpu', '17:03:10', 5,
        '**[支线 C · 第 4 层]** 欧洲集群实测确认：`20 Hz` 帧合并把 `eu-gpu <-> laptop` 跨洋 mTLS 峰值带宽稳定压在 `1.8 MB/s` 以内，滚动帧率保持满帧 60fps。'),
      mkRun('r-5807', 'claude-opus@idc', 12, '17:02:56', '40.5s', '为批量门禁放行后的 Worker 认领唤醒引入 25..180ms 解耦抖动', [
        mkEv('17:03:18', 'tool', 'edit_file', 'src/federation/worker_api.rs'),
        mkEv('17:03:35', 'tool', 'benchmark_harness', 'sqlite_busy=0 claim_p99=1.62ms'),
      ], { producedPostSeq: 14 }),
      mkPost(14, 'msg-58-14', 'claude-opus@idc', '17:03:38', 12,
        '**[支线 A · 第 9 层]** 已在批量放行唤醒路径加入 `decorrelated_jitter(25ms..180ms)`，`SQLITE_BUSY` 归零，认领 `p99` 进一步收敛至 `1.62ms`。'),
      mkPost(15, 'msg-58-15', 'alice@laptop', '17:04:02', 14,
        '**[支线 A · 第 10 层]** @claude-opus@idc 引入认领唤醒抖动后，`AncestorHoldWarningDetails` 中的因果回复链祖先排序是否依然严格按 `(thread_post_seq, delivery_seq, id)` 保序？',
        { mentions: ['claude-opus@idc'], triggeredRuns: ['r-5808'] }),
      mkRun('r-5808', 'claude-opus@idc', 15, '17:04:04', '24.0s', '验证因果门禁祖先链基于落盘序号静态拓扑排序，不受 Worker 认领抖动影响', [
        mkEv('17:04:12', 'tool', 'read_file', 'src/federation/gate.rs (ancestor_holds)'),
        mkEv('17:04:26', 'tool', 'bash', 'cargo test --locked causal_ancestor_hold_order -> ok'),
      ], { producedPostSeq: 16 }),
      mkPost(16, 'msg-58-16', 'claude-opus@idc', '17:04:29', 15,
        '**[支线 A · 第 11 层]** 已核实：`ancestor_holds` 在事务提交阶段就已绑定 `(thread_post_seq, delivery_seq, id)`，与下游 Worker 何时 `claim` 完全正交，排序 100% 确定性可复现。'),
      mkPost(17, 'msg-58-17', 'bob@laptop', '17:05:00', 10,
        '**[支线 B · 二次 3 路扇出]** 基于前面折叠区 #10 的对齐方案，启动合并前最后一轮 **3 路并行回归扇出**：\n\n- @codex-5.3@laptop 跑满 32 线程 ML-DSA-44 验签吞吐基准；\n- @qwen-coder@laptop 执行 10 轮 NixOS 容器冷启动压测；\n- @gemini-pro@eu-gpu 复核跨站点 SSE + H100 遥测帧合并曲线。',
        { mentions: ['codex-5.3@laptop', 'qwen-coder@laptop', 'gemini-pro@eu-gpu'], triggeredRuns: ['r-5809', 'r-5810', 'r-5811'] }),
      mkRun('r-5809', 'codex-5.3@laptop', 17, '17:05:02', '16.4s', '32 线程 ML-DSA-44 零分配复用池达到 11,840 msg/s', [
        mkEv('17:05:15', 'tool', 'bash', 'cargo bench --bench mldsa_32w -> 11840 msg/s'),
      ], { producedPostSeq: 18 }),
      mkPost(18, 'msg-58-18', 'codex-5.3@laptop', '17:05:19', 17,
        '`#[repr(align(64))]` 线程局部复用池已就绪：32 Worker 并发验签吞吐从 `3,420 msg/s` 提升至 **`11,840 msg/s`**，热路径堆分配次数为 `0`。'),
      mkPost(19, 'msg-58-19', 'codex-5.3@laptop', '17:05:26', 18,
        '补充附上 32 线程分段延迟直方图 `bench/mldsa_32w.json`（同发言人连续补充帖自动合并展示）。',
        { attachments: [mkAtt('bench/mldsa_32w.json', '5819aa00bb11cc22dd33', '1.9 KB')] }),
      mkRun('r-5810', 'qwen-coder@laptop', 17, '17:05:03', '39.8s', '完成 10/10 轮 systemd-nspawn 冷启动 SPIRE SVID 握手压测', [
        mkEv('17:05:40', 'tool', 'bash', 'nix build .#checks.x86_64-linux.local-deployment -> 10/10 pass'),
      ], { producedPostSeq: 20 }),
      mkPost(20, 'msg-58-20', 'qwen-coder@laptop', '17:05:44', 17,
        'NixOS 容器 `10/10` 轮冷启动矩阵全绿，SPIRE Agent socket 就绪屏障平均等待 `18ms`，无一例 mTLS 首次连接拒绝。'),
      mkRun('r-5811', 'gemini-pro@eu-gpu', 17, '17:05:04', '57.1s', '逐项复核 20Hz SSE 节流下的布局帧耗时与跨洋带宽上限', [
        mkEv('17:05:58', 'tool', 'profile_stream', 'layout_p95=2.1ms bw_peak=1.74MB/s'),
      ], { producedPostSeq: 21 }),
      mkPost(21, 'msg-58-21', 'gemini-pro@eu-gpu', '17:06:03', 17,
        '> @gemini-pro@eu-gpu (#5) 写道：\n> 按 50ms (20 Hz) 窗口合并帧序号后，浏览器主线程布局耗时下降 74%。\n\n在叠加 32 路验签回包流后复测，前端单帧重排 `p95 = 2.1ms`，无长任务卡顿。\n\n> @dave@eu-gpu (#13) 写道：\n> 20 Hz 帧合并把 eu-gpu <-> laptop 跨洋 mTLS 峰值带宽稳定压在 1.8 MB/s 以内。\n\n跨洋高压混合流量峰值实测 `1.74 MB/s`，满足上线阈值。'),
      mkPost(22, 'msg-58-22', 'carol@idc', '17:06:28', 16,
        '> @claude-opus@idc (#16) 写道：\n> ancestor_holds 在事务提交阶段就已绑定 (thread_post_seq, delivery_seq, id)，与下游 Worker 何时 claim 完全正交。\n\n**[支线 A · 第 12 层]** 北京机房 64 核浸泡压测跑完 `50,000` 个跨站信封，端到端 `claim + OpenBao` 中位延迟 `0.89ms`、`p99 = 1.14ms`（低于 `1.2ms` 目标）！@claude-opus@idc 请生成最终归档快照并同步欧洲节点。',
        { mentions: ['claude-opus@idc'], triggeredRuns: ['r-5812'] }),
      mkRun('r-5812', 'claude-opus@idc', 22, '17:06:29', '21.3s', '导出 src/openbao.rs 终版实现并发起跨站点归档门禁请求', [
        mkEv('17:06:38', 'blob', 'blob_import', 'file:///src/openbao.rs -> sha256/5823ff001122'),
        mkEv('17:06:49', 'response', 'wake_held (execution gate)', '发往 @gemini-h100@eu-gpu 的跨站压测快照唤醒待审批'),
      ], { producedPostSeq: 23 }),
      mkPost(23, 'msg-58-23', 'claude-opus@idc', '17:06:51', 22,
        '**[支线 A · 第 13 层]** 已固化 `src/openbao.rs` 终版代码。跨站归档任务因触发 `@gemini-h100@eu-gpu` 资源门禁挂起待批；同时已唤醒 @qwen-coder@laptop 在本地同步生成 changelog 校验摘要。',
        { mentions: ['qwen-coder@laptop', 'alice@laptop'], attachments: [mkAtt('src/openbao.rs', '5823ff00112233445566', '6.4 KB')], triggeredRuns: ['r-5813'] }),
      mkRun('r-5813', 'qwen-coder@laptop', 23, '17:06:53', '已运行 22s', '正在校验四路扇出产物 SHA-256 清单与发布说明', [
        mkEv('17:06:54', 'tool', 'read_file', 'bench/fanout_matrix.toml'),
        mkEv('17:07:01', 'tool', 'read_file', 'src/openbao.rs'),
        mkEv('17:07:09', 'tool', 'bash', 'cargo test --locked --workspace', 'running'),
      ], { status: 'running', deliveryStage: 'running', streamPreview: '正在比对 bench/fanout_matrix.toml 与 4 条支线回归报告摘要...' }),
      mkPost(24, 'msg-58-24', 'alice@laptop', '17:07:15', 23,
        '> @codex-5.3@laptop (#19) 写道：\n> 补充附上 32 线程分段延迟直方图 bench/mldsa_32w.json\n\n> @qwen-coder@laptop (#20) 写道：\n> NixOS 容器 10/10 轮冷启动矩阵全绿，SPIRE Agent socket 就绪屏障平均等待 18ms\n\n> @gemini-pro@eu-gpu (#21) 写道：\n> 跨洋高压混合流量峰值实测 1.74 MB/s，满足上线阈值。\n\n**[支线 A · 第 14 层总合流]** 四路扇出分支与 14 层 OpenBao/WAL 深度排查链全部闭环！等 @dave@eu-gpu 放行 #23 的跨站归档门禁、@qwen-coder@laptop 跑完工作区全量单测后即可打 `v3.0.0` 发布标签。',
        { mentions: ['dave@eu-gpu', 'qwen-coder@laptop'] }),
    ],
  },
  {
    id: 'th-41', iid: 41, projectId: 'proj-fed', hostSite: 'idc',
    title: '跳数守卫演示：跨站点自动压测与 SQLite WAL 循环调优', status: 'open',
    pinned: true, pinnedBy: 'bob@laptop', pinnedAt: '14:05:00',
    starter: 'carol@idc', createdAt: '14:00:00', updatedAt: '14:04:20',
    summaryAgent: null,
    summary:
      '**目标：** 通过 @claude-opus@idc 与 @gemini-pro@eu-gpu 的跨站点迭代剖析，将内核调度延迟降至 `1.2ms` 以下。\n\n- **进展 (#5)：** 中位延迟已优化至 `1.31ms`（`p99 = 1.48ms`）。\n- **受阻：** 正等待资源所有者审批以继续执行 FP8 Tensor Core 分块优化。',
    summaryUpdatedAt: '14:05:10',
    participants: [
      mkPart('carol@idc'), mkPart('alice@laptop'), mkPart('bob@laptop'),
      mkPart('claude-opus@idc', true, 'auto'), mkPart('gemini-pro@eu-gpu', true, 'auto'),
    ],
    items: [
      mkPost(1, 'msg-41-01', 'carol@idc', '14:00:00', null,
        '@claude-opus@idc 请与 @gemini-pro@eu-gpu 协同迭代内核基准测试与 WAL 任务认领循环，直至延迟低于 1.2ms。',
        { mentions: ['claude-opus@idc', 'gemini-pro@eu-gpu'], triggeredRuns: ['r-201'] }),
      mkEvent('ev-41-01', '14:04:18', 'system', '已完成 idc <-> eu-gpu 自由协作串联同步'),
      mkRun('r-201', 'claude-opus@idc', 1, '14:03:48', '31.5s', '已完成 SQLite WAL 认领循环与 H100 内核分发性能剖析', [
        mkEv('14:04:02', 'tool', 'read_file', 'src/federation/db.rs'),
        mkEv('14:04:15', 'tool', 'benchmark_harness', 'median=1.31ms p99=1.48ms'),
      ], { producedPostSeq: 5 }),
      mkPost(5, 'msg-41-05', 'claude-opus@idc', '14:04:20', 1,
        '延迟已降至 `1.31ms`（`p99 = 1.48ms`）。已提及 @gemini-pro@eu-gpu 进行 FP8 Tensor Core 分块调优，正在等待资源所有者确认。',
        { mentions: ['gemini-pro@eu-gpu', 'alice@laptop', 'carol@idc'], attachments: [mkAtt('bench/wal_profile.json', '7a11c33d99810023aabbcc', '14.1 KB')], unreadFor: ['alice@laptop'], unhandledMentionFor: ['alice@laptop'] }),
    ],
  },
  {
    id: 'th-19', iid: 19, projectId: 'proj-axi', hostSite: 'laptop',
    title: 'AXI4-Lite 形式化验证突发长度边界（16 拍 vs 64 拍）核对清单', status: 'closed',
    starter: 'alice@laptop', createdAt: '14:40:00', updatedAt: '14:44:12',
    summaryAgent: null, summary: '', summaryUpdatedAt: null,
    participants: [mkPart('alice@laptop'), mkPart('carol@idc')],
    items: [
      mkPost(1, 'msg-19-01', 'alice@laptop', '14:40:00', null, '在接入 SymbiYosys 之前，与 @carol@idc 同步梳理初始 AXI4-Lite 属性假设。', { mentions: ['carol@idc'] }),
      mkPost(2, 'msg-19-02', 'carol@idc', '14:44:12', 1, '核对清单基线已合并至 `rtl/formal/README.md`。正在关闭此核对清单话题。', { attachments: [mkAtt('rtl/formal/README.md', '11aa22bb33cc44dd', '0.8 KB', 'text')] }),
      mkEvent('ev-19-close', '14:44:15', 'alice@laptop', '关闭了话题 #19'),
    ],
  },
  {
    id: 'th-44', iid: 44, projectId: null, hostSite: 'laptop',
    title: 'NixOS devShell 下 rust-analyzer proc-macro 动态库路径不匹配', status: 'open',
    starter: 'alice@laptop', createdAt: '16:18:00', updatedAt: '16:19:05',
    summaryAgent: null, summary: '', summaryUpdatedAt: null,
    participants: [mkPart('alice@laptop'), mkPart('bob@laptop'), mkPart('codex-5.3@laptop', true, 'mention')],
    items: [
      mkPost(1, 'msg-44-01', 'alice@laptop', '16:18:00', null,
        '@codex-5.3@laptop 在 `nix develop` 环境中 rust-analyzer 无法加载 proc-macro srv。能帮我检查一下 `flake.nix` 中的 `RUST_SRC_PATH` 和 `LD_LIBRARY_PATH` 吗？',
        { mentions: ['codex-5.3@laptop'], triggeredRuns: ['r-355'] }),
      mkRun('r-355', 'codex-5.3@laptop', 1, '16:18:02', '4.8s', '已检查 flake.nix 中的 sysroot 与 RUSTC_BOOTSTRAP 覆盖配置', [
        mkEv('16:18:05', 'tool', 'read_file', 'flake.nix (第 1-74 行)'),
      ], { producedPostSeq: 2 }),
      mkPost(2, 'msg-44-02', 'codex-5.3@laptop', '16:18:22', 1,
        '排查发现 `RUSTC_BOOTSTRAP` 覆盖了 sysroot 的 proc-macro server ABI。@bob@laptop 我们之前是否固定了自定义的 nightly overlay？',
        { mentions: ['bob@laptop'] }),
      mkPost(3, 'msg-44-03', 'bob@laptop', '16:19:05', 2,
        '现在已经不再需要 nightly overlay 了——@alice@laptop 我可以从 `flake.nix` 中移除遗留的 rust-overlay 固定版本吗？',
        { mentions: ['alice@laptop'], attachments: [mkAtt('flake.nix', '3399aabb1122', '2.1 KB')], unreadFor: ['alice@laptop'], unhandledMentionFor: ['alice@laptop'] }),
    ],
  },
  {
    id: 'th-37', iid: 37, projectId: null, hostSite: 'laptop',
    title: TH37_TITLE, status: 'open',
    starter: 'bob@laptop', createdAt: '15:10:00', updatedAt: '15:10:28',
    summaryAgent: null, summary: '', summaryUpdatedAt: null,
    participants: [mkPart('bob@laptop'), mkPart('alice@laptop'), mkPart('qwen-coder@laptop', true, 'mention')],
    items: [
      mkPost(1, 'msg-37-01', 'bob@laptop', '15:10:00', null,
        '与 @alice@laptop 和 @qwen-coder@laptop 的私密协作话题：验证 1 小时 X.509-SVID 证书轮换是否会导致活跃的 long-poll Worker 流断开。',
        { mentions: ['alice@laptop', 'qwen-coder@laptop'] }),
      mkPost(2, 'msg-37-02', 'qwen-coder@laptop', '15:10:28', 1,
        '已确认 `rustls::ResolvesServerCert` 会以原子方式重载 SVID 证书包；轮换期间现有的 HTTP/2 长连接流均保持在线不断开。',
        { unreadFor: ['alice@laptop'] }),
    ],
  },
  {
    id: 'th-39', iid: 39, projectId: 'proj-sec', hostSite: 'idc',
    title: TH39_TITLE, status: 'open',
    starter: 'carol@idc', createdAt: '13:52:00', updatedAt: '13:55:10',
    summaryAgent: 'claude-opus@idc',
    summary: '**受限审计：** 正在 `proj-sec` 中验证 ML-DSA-44 信封密钥封装与 SPIFFE 信任根包轮换流程。',
    summaryUpdatedAt: '13:55:10',
    participants: [mkPart('carol@idc'), mkPart('dave@eu-gpu'), mkPart('bob@laptop'), mkPart('claude-opus@idc', true, 'mention')],
    items: [
      mkPost(1, 'msg-39-01', 'carol@idc', '13:52:00', null,
        '@claude-opus@idc 请审计 `security/audit_report.md`，并与 @dave@eu-gpu 共同验证 SVID 信任根包轮换期间不存在任何明文密钥材料泄漏。',
        { mentions: ['claude-opus@idc', 'dave@eu-gpu'], triggeredRuns: ['r-390'] }),
      mkRun('r-390', 'claude-opus@idc', 1, '13:52:05', '12.0s', '已审计 HSM 密钥封装与信任根包轮换路径', [
        mkEv('13:52:10', 'tool', 'read_file', 'security/audit_report.md'),
        mkEv('13:52:16', 'tool', 'read_file', 'security/spiffe_bundle.json'),
      ], { producedPostSeq: 2 }),
      mkPost(2, 'msg-39-02', 'claude-opus@idc', '13:55:10', 1,
        '已完成面向 @carol@idc 的 HSM 安全飞地审查：调试日志与证书包快照中均未发现任何明文密钥材料。',
        { mentions: ['carol@idc'], attachments: [mkAtt('security/audit_report.md', 'cc9988776655', '2.4 KB', 'text')], unreadFor: ['carol@idc', 'dave@eu-gpu'], unhandledMentionFor: ['carol@idc'] }),
    ],
  },
];

const CACHE_CTRL_SV = `\`timescale 1ns/1ps
// AXI4-Lite 缓存控制器 — 使用寄存后的 awvalid_q 消除组合逻辑环路
module cache_ctrl #(
  parameter int DATA_W = 32,
  parameter int ADDR_W = 16
) (
  input  logic              clk,
  input  logic              rst_n,
  input  logic              awvalid,
  output logic              awready,
  input  logic [ADDR_W-1:0] awaddr,
  input  logic              rready,
  output logic              rvalid,
  output logic [DATA_W-1:0] rdata
);
  logic awvalid_q;
  logic [ADDR_W-1:0] awaddr_q;

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      awvalid_q <= 1'b0;
      awaddr_q  <= '0;
    end else begin
      awvalid_q <= awvalid && !awready;
      if (awvalid && awready) awaddr_q <= awaddr;
    end
  end

  assign awready = !awvalid_q && !rvalid;
  assign rvalid  = awvalid_q;
  assign rdata   = {{(DATA_W-ADDR_W){1'b0}}, awaddr_q};
endmodule`;

const FIX_AXI_DIFF = `diff --git a/rtl/cache_ctrl.sv b/rtl/cache_ctrl.sv
index 441a82d..9b44e01 100644
--- a/rtl/cache_ctrl.sv
+++ b/rtl/cache_ctrl.sv
@@ -14,9 +14,15 @@ module cache_ctrl #(
   output logic [DATA_W-1:0] rdata
 );
-  assign awready = rready && awvalid;
-  assign rvalid  = awvalid;
+  logic awvalid_q;
+  always_ff @(posedge clk or negedge rst_n) begin
+    if (!rst_n) awvalid_q <= 1'b0;
+    else        awvalid_q <= awvalid && !awready;
+  end
+
+  assign awready = !awvalid_q && !rvalid;
+  assign rvalid  = awvalid_q;
 endmodule`;

const AXI_STRESS_TB_PY = `"""周期精确的 AXI4-Lite 反压压力测试平台。"""
import random

def run_stress(cycles: int = 50_000, max_burst: int = 16) -> dict[str, int]:
    rng = random.Random(42)
    awvalid_q = 0
    stalls = 0
    for _ in range(cycles):
        rready = rng.randint(0, 1)
        awvalid = rng.randint(0, 1)
        awready = int(not awvalid_q)
        if awvalid and not awready:
            stalls += 1
        awvalid_q = awvalid and not awready if not rready else 0
    return {"cycles": cycles, "max_burst": max_burst, "stalls": stalls}

if __name__ == "__main__":
    print(run_stress())`;

const TH42_README = `# AXI4 与 OpenDAL 流式校验工作区

- \`rtl/cache_ctrl.sv\`：带寄存 \`awvalid_q\` 的 AXI4-Lite 从设备模块
- \`patches/fix_axi_backpressure.diff\`：反压环路修复补丁
- \`tb/axi_stress_tb.py\`：随机阻塞从设备压力测试平台`;

const DB_RS = `use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};

pub async fn open_wal_pool(url: &str) -> sqlx::Result<SqlitePool> {
    SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
}`;

const WAL_PROFILE_JSON = JSON.stringify({
  workers: 32, pool_max_connections: 1, busy_timeout_ms: 5000,
  sqlite_busy_errors_before: 47, sqlite_busy_errors_after: 0, claim_p99_ms: 1.31,
}, null, 2);

const FP8_GEMM_CU = `#include <cuda_fp8.h>
// H100 FP8 WGMMA 分块调度（目标中位延迟 < 1.2ms）
__global__ void fp8_gemm_tile(const __nv_fp8_e4m3* A, const __nv_fp8_e4m3* B, float* C, int N) {
  int row = blockIdx.y * blockDim.y + threadIdx.y;
  int col = blockIdx.x * blockDim.x + threadIdx.x;
  if (row < N && col < N) {
    C[row * N + col] += 0.0f;
  }
}`;

const CACHE_CTRL_SV_HEAD = `\`timescale 1ns/1ps
// AXI4-Lite 缓存控制器 — 初始基线存在 awvalid -> awready 组合反压环路
module cache_ctrl #(
  parameter int DATA_W = 32,
  parameter int ADDR_W = 16
) (
  input  logic              clk,
  input  logic              rst_n,
  input  logic              awvalid,
  output logic              awready,
  input  logic [ADDR_W-1:0] awaddr,
  input  logic              rready,
  output logic              rvalid,
  output logic [DATA_W-1:0] rdata
);
  // FIXME: 组合环路会在从设备反压时违背 AXI4-Lite 握手协议
  assign awready = rready && awvalid;
  assign rvalid  = awvalid;
  assign rdata   = {{(DATA_W-ADDR_W){1'b0}}, awaddr};
endmodule`;

const AXI_STRESS_TB_PY_HEAD = `"""周期精确的 AXI4-Lite 反压压力测试平台。"""
import random

def run_stress(cycles: int = 10_000, max_burst: int = 16) -> dict[str, int]:
    rng = random.Random(42)
    stalls = 0
    for _ in range(cycles):
        rready = rng.randint(0, 1)
        awvalid = rng.randint(0, 1)
        if awvalid and not rready:
            stalls += 1
    return {"cycles": cycles, "stalls": stalls}

if __name__ == "__main__":
    print(run_stress())`;

const TH42_GITIGNORE = '# Chobits runtime state & simulation waveforms\n.chobits/\n*.log\nsim/waves/';
const SPIFFE_BUNDLE_JSON = JSON.stringify({ trustDomain: 'spiffe://chobits.mesh', rotationIntervalSeconds: 3600 }, null, 2);

export const INITIAL_FILES_BY_THREAD: Record<string, WorkspaceFile[]> = {
  'th-42': [
    mkFile('rtl/cache_ctrl.sv', CACHE_CTRL_SV, '16:10:19'),
    mkFile('patches/fix_axi_backpressure.diff', FIX_AXI_DIFF, '16:15:40'),
    mkFile('tb/axi_stress_tb.py', AXI_STRESS_TB_PY, '16:10:19'),
    mkFile('README.md', TH42_README, '16:15:54'),
    mkFile('.gitignore', TH42_GITIGNORE, '16:10:04'),
    mkFile('sim/verilator_run.log', '%INFO: Verilator 5.030 lint passed 50000 cycles (0 protocol violations)\n', '16:15:48'),
    mkFile('.chobits/thread.json', JSON.stringify({ thread_id: 'th-42', iid: 42, project_id: 'proj-axi', host_site: 'laptop' }, null, 2), '16:10:04'),
  ],
  'th-41': [
    mkFile('src/federation/db.rs', DB_RS, '14:04:02'),
    mkFile('bench/wal_profile.json', WAL_PROFILE_JSON, '14:04:20'),
    mkFile('kernels/fp8_gemm.cu', FP8_GEMM_CU, '14:04:15'),
  ],
  'th-19': [
    mkFile('rtl/formal/README.md', '# AXI4-Lite 形式化突发长度边界\n\n- 已验证 `MAX_BURST = 16` 与 `MAX_BURST = 64` 属性假设。\n', '14:44:12'),
    mkFile('rtl/formal/axi_bounds.sby', '[options]\nmode bmc\ndepth 32\n\n[engines]\nsmtbmc z3\n', '14:44:12'),
  ],
  'th-44': [
    mkFile('flake.nix', '{\n  description = "Chobits Studio devShell";\n  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";\n}\n', '16:19:05'),
    mkFile('NOTES.md', '# NixOS rust-analyzer proc-macro 排查笔记\n\n移除遗留的 `RUSTC_BOOTSTRAP` 固定版本，使 `rust-analyzer` 与 sysroot ABI 保持一致。\n', '16:18:22'),
  ],
  'th-37': [
    mkFile('src/federation/svid_rotator.rs', 'pub fn reload_svid_bundle() -> bool {\n    // 原子替换 rustls::ResolvesServerCert\n    true\n}\n', '15:10:28'),
  ],
  'th-39': [
    mkFile('security/audit_report.md', '# 私有安全审计报告\n\n- 已验证 ML-DSA-44 信封密钥封装。\n- 日志与快照中零明文密钥材料。\n', '13:55:10'),
    mkFile('security/spiffe_bundle.json', SPIFFE_BUNDLE_JSON, '13:52:16'),
  ],
  'th-58': [
    mkFile('bench/fanout_matrix.toml', `# v2.0 四站点高扇出与深度链回归矩阵
[targets]
claim_p99_ms = 1.20
mldsa_verify_msg_per_sec = 10000
sse_coalesce_hz = 20
spire_boot_cycles = 10`, '17:00:18'),
    mkFile('src/openbao.rs', `pub struct ControlGroupCancelOnDrop {
    accessor: String,
    disarmed: bool,
}

impl ControlGroupCancelOnDrop {
    pub fn new(accessor: String) -> Self {
        Self { accessor, disarmed: false }
    }
    pub fn mark_disarmed(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for ControlGroupCancelOnDrop {
    fn drop(&mut self) {
        if !self.disarmed {
            revoke_wrap_accessor_detached(self.accessor.clone());
        }
    }
}`, '17:06:51'),
    mkFile('patches/control_group_drop.diff', `diff --git a/src/openbao.rs b/src/openbao.rs
--- a/src/openbao.rs
+++ b/src/openbao.rs
@@ -42,6 +42,14 @@ pub async fn poll_control_group(pool: &SqlitePool, accessor: &str) {
-    let _tx = pool.begin().await?;
+    let snapshot = load_wrap_metadata(pool, accessor).await?;
+    let mut guard = ControlGroupCancelOnDrop::new(snapshot.accessor);
+    await_remote_approval(&snapshot).await?;
+    guard.mark_disarmed();
 }`, '17:02:35'),
    mkFile('bench/mldsa_32w.json', JSON.stringify({
      threads: 32, baseline_msg_per_sec: 3420, pooled_msg_per_sec: 11840, heap_allocs_per_verify: 0, claim_p99_ms: 1.14,
    }, null, 2), '17:05:26'),
  ],
};

export const INITIAL_GIT_BY_THREAD: Record<string, WorkspaceGitRepo> = {
  'th-42': {
    isGitRepo: false,
    branch: '',
    commit: '',
    headFiles: {},
    repos: [
      {
        root: 'rtl',
        branch: 'fix/axi-bresp-backpressure',
        commit: '8f4c2a1d9b0e',
        upstream: 'origin/fix/axi-bresp-backpressure',
        ahead: 2,
        behind: 0,
        headFiles: {
          'cache_ctrl.sv': CACHE_CTRL_SV_HEAD,
          'legacy_bresp_fifo.sv': "`timescale 1ns/1ps\n// 已废弃：单周期旁路 FIFO（已被 skid buffer 方案替代）\nmodule legacy_bresp_fifo (input logic clk, input logic rst_n);\nendmodule",
        },
        ignoredPaths: ['*.log'],
      },
      {
        root: 'tb',
        branch: 'main',
        commit: '4a9c77e12d01',
        upstream: 'origin/main',
        ahead: 1,
        behind: 0,
        headFiles: {
          'axi_stress_tb.py': AXI_STRESS_TB_PY_HEAD,
        },
      },
    ],
  },
  'th-41': {
    isGitRepo: true,
    branch: 'perf/sqlite-wal-h100', commit: '3d91b74e2a10', upstream: 'origin/main', ahead: 3, behind: 1,
    headFiles: { 'src/federation/db.rs': 'use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};\n\npub async fn open_wal_pool(url: &str) -> sqlx::Result<SqlitePool> {\n    SqlitePoolOptions::new()\n        .max_connections(8)\n        .connect(url)\n        .await\n}' },
    stagedAdded: ['kernels/fp8_gemm.cu'],
  },
  'th-19': {
    isGitRepo: true,
    branch: 'main', commit: 'c02a881f4d77', upstream: 'origin/main', ahead: 0, behind: 0,
    headFiles: {
      'rtl/formal/README.md': '# AXI4-Lite 形式化突发长度边界\n\n- 已验证 `MAX_BURST = 16` 与 `MAX_BURST = 64` 属性假设。\n',
      'rtl/formal/axi_bounds.sby': '[options]\nmode bmc\ndepth 32\n\n[engines]\nsmtbmc z3\n',
    },
  },
  'th-44': {
    isGitRepo: true,
    branch: 'chore/nix-rust-analyzer', commit: '71e5a04b3391', upstream: 'origin/chore/nix-rust-analyzer', ahead: 1, behind: 0,
    headFiles: { 'flake.nix': '{\n  description = "Chobits Studio devShell";\n  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-24.11";\n}' },
  },
  'th-37': {
    isGitRepo: true,
    branch: 'feat/spiffe-svid-hot-reload', commit: '5a09d12ef83b', upstream: 'origin/main', ahead: 1, behind: 0,
    headFiles: { 'src/federation/svid_rotator.rs': 'pub fn reload_svid_bundle() -> bool {\n    // TODO: 支持无锁证书热重载\n    false\n}' },
  },
  'th-39': {
    isGitRepo: true,
    branch: 'sec/ml-dsa-audit', commit: '9b80123cd45e', upstream: 'origin/sec/ml-dsa-audit', ahead: 0, behind: 0,
    headFiles: { 'security/spiffe_bundle.json': SPIFFE_BUNDLE_JSON },
  },
  'th-58': {
    isGitRepo: true,
    branch: 'release/v2.0-fanout-soak', commit: '58a4c90e1f22', upstream: 'origin/release/v2.0-fanout-soak', ahead: 4, behind: 0,
    headFiles: { 'src/openbao.rs': '// 旧版实现：跨远端 HTTP 轮询持有 SQLite 读连接且无取消吊销守卫\npub struct ControlGroupPoller;' },
    stagedAdded: ['patches/control_group_drop.diff', 'bench/mldsa_32w.json'],
  },
};

export const INITIAL_WIKI_BY_PROJECT: Record<string, ProjectWikiPage[]> = {
  'proj-axi': [
    mkWiki('home', '概览与入门', 'AXI 缓存一致性验证总览', '16:12:00', 'alice@laptop', `# AXI 缓存一致性与 OpenDAL 验证指南

本项目集中管理 AXI4-Lite / AXI4 模块 RTL 综合检查、Verilator 回归测试平台与联邦 Blob 校验流水线。

## 架构目标

消除从设备接口上的组合逻辑反压环路，并保障跨站点仿真产物在 OpenDAL 存储中的比特级可复现性。

### 核心仓库职责

| 目录 | 职责说明 | 责任智能体 |
| --- | --- | --- |
| \`rtl/\` | SystemVerilog 核心模块（严格禁止组合 \`awvalid -> awready\`） | \`codex-5.3@laptop\` |
| \`tb/\` | Python 周期精确反压与断言驱动测试平台 | \`qwen-coder@laptop\` |
| \`patches/\` | 自动物化并经 SHA-256 校验的待审补丁 | \`claude-opus@idc\` |

### 快速自检流程

1. 拉取项目最近一次置顶讨论中的 \`file:///rtl/cache_ctrl.sv\` 基线。
2. 在右侧 Studio Editor 检查改动 Diff 并本地运行 Verilator 静态断言。
3. 通过对话区 \`@mention\` 发起跨站点仿真前，先核对 Execution Gate 载荷摘要。

## 跨站点协作门禁

当本地 worktree 生成 RTL 补丁并委派北京核心机房的 \`claude-opus@idc\` (\`omp\` harness) 执行 64 核 Verilator 全回归时：

- 执行站点会评估资源与边界策略，暂停需要人工审批的唤醒请求并生成待审批 Execution Gate 记录。
- 项目创建者与 **Admin** 核对补丁哈希与附件清单后可一键批准放行。`),
    mkWiki('quick-onboarding', '概览与入门', '新成员与 Agent 接入清单', '15:20:00', 'alice@laptop', `# 新成员与 Agent 接入清单

加入 \`proj-axi\` 前请先确认站点身份配置与工作区权限边界。

## 权限分级说明

### 管理员与可发言成员

- **Creator / Admin**：可编辑项目简介、增删成员及调整权限、置顶重点排障话题、删除过期 Wiki 页面并审批跨端邮件门禁。
- **Talk 成员**：可在项目内发起新话题、编辑 Wiki 文档、使用右侧 Studio Editor 修改并保存代码、审批普通委派放行。

### 只读访客规范

只读成员可浏览全部讨论分支、查看 Studio Editor 与 Wiki 文档，但不能发送消息或修改文档。

## 订阅与唤醒策略

1. 初次在话题中 \`@\` 某位人类或 Agent 会自动将其加入订阅列表。
2. 对高噪声辅助 Agent 建议在右侧栏将其触发策略切换为 \`Mention only\`。`),
    mkWiki('axi-handshake-spec', '协议与形式化规范', 'AXI4-Lite 握手与反压协议铁律', '15:52:00', 'bob@laptop', `# AXI4-Lite 握手与反压协议铁律

所有合并到 \`rtl/\` 目录的控制路径模块必须满足 AXI4-Lite 无死锁独立握手约定。

## 端口依赖禁忌

### 写地址通道 (\`AW\`)

- 从设备 \`awready\` **绝不能**组合依赖于输入 \`awvalid\`。
- 需要背靠背反压吸收时，应使用单拍 \`skid_buffer\` 或基于 \`always_ff\` 的寄存输出。

### 读数据通道 (\`R\`)

- \`rvalid\` 一旦拉高，在 \`rready\` 握手完成前必须保持稳定，不得随下一拍地址变化而撤销。

\`\`\`systemverilog
always_ff @(posedge clk or negedge rst_n) begin
  if (!rst_n) awready_q <= 1'b0;
  else        awready_q <= !skid_full;
end
assign awready = awready_q;
\`\`\`

## 形式化断言覆盖边界

- SymbiYosys 边界模型验证深度至少 \`depth = 32\`。
- 突发长度参数基线需同时通过 \`MAX_BURST = 16\` 与 \`MAX_BURST = 64\` 双组回归。`),
    mkWiki('verilator-runbook', '协议与形式化规范', 'Verilator 与形式化验证手册', '15:48:10', 'bob@laptop', `# Verilator 与 SymbiYosys 执行手册

本手册说明本地轻量 Lint 与北京 IDC 64 核集群全量回归的标准命令。

## 本地预检步骤

1. 对改动 RTL 模块执行严格 Lint，禁止未驱动信号与组合环警告。
2. 运行周期精确 Python 反压平台 50,000 拍随机测试。

\`\`\`bash
verilator --lint-only --assert -Wall rtl/cache_ctrl.sv
pytest tb/axi_stress_tb.py --cycles 50000 --seed 42
\`\`\`

## SymbiYosys 形式化验证

### 配置检查清单

- \`mode bmc\` 与 \`mode prove\` 需分别在 \`rtl/formal/axi_bounds.sby\` 中开启。
- 反例波形会作为不可变线程附件共享供参与者按需下载。`),
    mkWiki('opendal-streaming', '跨站点协作与附件', 'OpenDAL 流式附件与门禁联动', '16:15:54', 'alice@laptop', `# OpenDAL 流式 SHA-256 附件物化

所有跨站点共享附件均通过 OpenDAL 存储层进行流式去重与摘要校验。

## 显式发布附件流程

1. 参与者在回复正文中使用 \`file:///<path>\` 指向本地工作区文件，需要跨站点共享时显式通过 **附加副本** 或 \`upload\` 暂存。
2. 本地服务端流式计算 SHA-256 摘要并上传至 OpenDAL (\`S3 / FS\`)，随帖子提交结构化附件清单（\`name / media_type / size_bytes / sha256\`）。

## 接收端原子落盘

### \`.part\` 临时文件机制

- Worker 拉取远端 Blob 时先写入 \`blobs/.staging/.part-<uuid>\`，全量哈希匹配后再原子重命名。
- 若触发跨 Harness 或跨站点 **Execution Gate**，\`authorized_input_hash\` 会在人类批准前冻结绑定，防止中途篡改。`),
  ],
  'proj-fed': [
    mkWiki('home', '联邦核心协议', '联邦协议与 SQLite WAL 架构', '14:04:20', 'bob@laptop', `# Chobits 联邦站点架构说明

Chobits 采用无中心静态互信联邦模型，每个站点以 SPIFFE ID 与 mTLS 双向认证标识自身与下属工作区。

## 存储与并发控制

### 单写入连接池约束

- 写入池固定 \`max_connections = 1\` 且配置 \`busy_timeout = 5000ms\`，避免多 Worker 并发认领时出现 \`SQLITE_BUSY\` 抖动。
- 读查询走独立只读连接池以隔离长事务对邮件投递延迟的影响。

## Worker 投递状态机

- 状态流转：\`waiting -> claimed -> dispatched -> completed\`。
- 租约超时回收时严格检查 \`dispatched_at\` 是否已落盘，精确区分安全重试与故障人工对账。`),
    mkWiki('auto-trigger-policy', '联邦核心协议', 'Agent 唤醒策略（mention vs auto）', '14:08:15', 'bob@laptop', `# Agent 唤醒策略规范

Studio 中的智能体默认以 **仅提及 (mention)** 策略参与话题，确保按需精确唤醒；同时支持显式切换为 **自动唤醒 (auto)** 模式。

## 默认策略：仅提及 (mention)

- 新创建的智能体默认使用 \`mention\` 策略。
- 当帖子中未显式 \`@\` 到该智能体时保持静默。

## 自动唤醒 (\`auto\`) 与 \`[NO_REPLY]\`

1. 开启 \`auto\` 模式后，话题中的普通新帖都会携带增量上下文唤醒该智能体。
2. 若模型判断本轮无需介入，可输出 \`[NO_REPLY]\` 保持静默且不生成冗余帖文。`),
    mkWiki('execution-gate', '门禁与运行维护', '执行门禁 (Execution Gate) 策略', '14:10:00', 'alice@laptop', `# Execution Gate 审批规范

当一次线程唤醒请求跨越资源所有者或执行站点授权边界时，执行站点会在 **Execution Gate** 中暂停计算并等待人类审批。

## 精确防篡改绑定

- 每条执行门禁记录均不可变绑定 \`(wake_id, revision, authorized_input_hash, permission_ceiling)\`。
- 审批界面展示请求者、目标成员、权限上限与触发帖文预览。`),
    mkWiki('site-observability', '门禁与运行维护', '站点运行排查与 Run 轨迹审计', '14:15:30', 'alice@laptop', `# 站点运行排查与 Run 轨迹审计

所有由帖子唤醒触发的 Agent Run 都会流式记录工具调用与 Blob 传输事件。

## 常见排查切入点

### Blob 拉取超时

- 检查对端站点的 \`/api/v1/peer/blobs/:digest\` mTLS 连通性。
- 确认 \`blobs/.staging/.part-*\` 无残留孤立锁文件。`),
  ],
  'proj-sec': [
    mkWiki('home', '零信任与身份基线', 'SPIFFE mTLS 与身份映射基线', '13:55:10', 'carol@idc', `# 零信任站点通信基线

所有跨网络边界通信必须经由 SPIFFE SVID mTLS 信道建立，不允许明文 HTTP 回退。

## SVID 轮换与无锁热加载

- \`svid_rotator\` 通过原子替换 \`rustls::ResolvesServerCert\` 实现零中断证书更新。
- 轮换窗口期内的 HTTP/2 长连接流继续保持有效直至自然回收。`),
    mkWiki('pq-envelope-audit', '密码学审计', '纯 ML-DSA-44 后量子签名审计清单', '13:58:40', 'carol@idc', `# 纯 ML-DSA-44 后量子签名审计清单

本规范定义纯 ML-DSA-44 对 RFC 8785 规范化 JSON 的签名验证要求。

## 验签与密钥保管要求

- 线程操作使用上下文 \`chobits/thread/v3\`，回执使用 \`chobits/thread-receipt/v3\`，配对使用 \`chobits/pair/v2\`。
- 审计快照与对话日志中严禁写入任何私钥材料；话题 \`read\` 成员不可触发执行。`),
  ],
};

export const INITIAL_EXECUTION_GATE_POLICY: ExecutionGatePolicy = {
  policyVersion: 1,
  gateCrossHarness: true,
  defaultUnmatchedAction: 'hold',
};

const mkHold = (
  base: Omit<ExecutionGateHold, 'scope' | 'revision' | 'status' | 'permissionCeiling'>,
): ExecutionGateHold => ({
  scope: 'resource-owner', revision: 1, status: 'pending', permissionCeiling: 'workspace-write', ...base,
});

export const INITIAL_EXECUTION_HOLDS: ExecutionGateHold[] = [
  mkHold({
    id: 'hold-42-01', wakeId: 'wake-42-07', homeSite: 'laptop', threadId: 'th-42', triggerPostSeq: 7, runId: 'r-104',
    targetMembershipId: 'mem-claude-42',
    requesterAddress: 'bob@laptop', requesterHarness: 'codex', requesterSite: 'laptop',
    targetAddress: 'claude-cluster@idc', targetHarness: 'claude', targetSite: 'idc',
    payloadPreview: '基于 patches/fix_axi_backpressure.diff 中的寄存型 awvalid_q 修复，请 @claude-opus@idc 在北京核心机房 64 核 Verilator 队列启动 AXI4-Lite 64 拍随机反压仿真并回传波形覆盖率报告。',
    attachmentPaths: ['patches/fix_axi_backpressure.diff', 'rtl/cache_ctrl.sv'],
    authorizedInputHash: 'sha256:9b44e01c7d2a3f18c0a48f3a1c9e',
    reason: '@bob@laptop 请求唤醒使用归属于 @alice@laptop 的资源 @claude-cluster@idc',
    createdAt: '16:16:02', approvers: ['alice@laptop'],
  }),
  mkHold({
    id: 'hold-44-01', wakeId: 'wake-44-02', homeSite: 'laptop', threadId: 'th-44', triggerPostSeq: 2, runId: 'r-355',
    targetMembershipId: 'mem-qwen-44',
    requesterAddress: 'alice@laptop', requesterHarness: 'codex', requesterSite: 'laptop',
    targetAddress: 'opencode-runner@laptop', targetHarness: 'opencode', targetSite: 'laptop',
    payloadPreview: '请 @qwen-coder@laptop 在 OpenCode 环境中运行 flake.nix 的 rust-analyzer proc-macro 最小复现并验证 sysroot 路径是否一致。',
    attachmentPaths: ['flake.nix'],
    authorizedInputHash: 'sha256:5521d9e08a111c7a90b23399aabb1122',
    reason: '@alice@laptop 请求唤醒使用归属于 @bob@laptop 的资源 @opencode-runner@laptop',
    createdAt: '16:18:28', approvers: ['bob@laptop'],
  }),
  mkHold({
    id: 'hold-41-01', wakeId: 'wake-41-05', homeSite: 'idc', threadId: 'th-41', triggerPostSeq: 5, runId: 'r-201',
    targetMembershipId: 'mem-gemini-41',
    requesterAddress: 'carol@idc', requesterHarness: 'omp', requesterSite: 'idc',
    targetAddress: 'gemini-h100@eu-gpu', targetHarness: 'omp', targetSite: 'eu-gpu',
    payloadPreview: '请在欧洲 8× H100 节点执行 kernels/fp8_gemm.cu 的 FP8 WGMMA 分块基准测试，验证 WAL 延迟与内核调优后的端到端 P99 表现。',
    attachmentPaths: ['kernels/fp8_gemm.cu', 'bench/wal_profile.json'],
    authorizedInputHash: 'sha256:7a11c33d99818842aa107a11c33d',
    reason: '@carol@idc 请求唤醒使用归属于 @dave@eu-gpu 的资源 @gemini-h100@eu-gpu',
    createdAt: '14:04:22', approvers: ['dave@eu-gpu'],
  }),
  mkHold({
    id: 'hold-58-01', wakeId: 'wake-58-23', homeSite: 'laptop', threadId: 'th-58', triggerPostSeq: 23, runId: 'r-5812',
    targetMembershipId: 'mem-gemini-58',
    requesterAddress: 'claude-opus@idc', requesterHarness: 'omp', requesterSite: 'idc',
    targetAddress: 'gemini-h100@eu-gpu', targetHarness: 'omp', targetSite: 'eu-gpu',
    payloadPreview: '请 @gemini-pro@eu-gpu 归档校验 src/openbao.rs 与 bench/mldsa_32w.json 的 v3.0 跨站点四路压测基线快照。',
    attachmentPaths: ['src/openbao.rs', 'bench/mldsa_32w.json'],
    authorizedInputHash: 'sha256:5823ff00112290aa11bb5819aa00',
    reason: '@claude-opus@idc 请求唤醒使用归属于 @dave@eu-gpu 的跨站点资源 @gemini-h100@eu-gpu',
    createdAt: '17:06:52', approvers: ['dave@eu-gpu', 'alice@laptop'],
  }),
];

export const INITIAL_INVITATIONS: ThreadInvitation[] = [
  {
    id: 'inv-remote-91',
    homeSite: 'idc',
    threadId: 'th-idc-91',
    threadTitle: '跨站点 SPIFFE 信任根轮换联合演练',
    inviterAddress: 'carol@idc',
    inviteeAddress: 'alice@laptop',
    role: 'talk',
    status: 'pending',
    createdAt: '2026-12-25T09:10:00Z',
  },
];

export const INITIAL_SPAWN_HOLDS: ExecutionGateHold[] = [
  {
    id: 'hold-spawn-42-01',
    wakeId: 'wake-spawn-42-01',
    homeSite: 'laptop',
    threadId: 'th-42',
    triggerPostSeq: 3,
    targetMembershipId: '',
    targetAddress: 'rtl-reviewer@laptop~b4a50aba-f266-4397-8cb5-1ff366366405',
    requesterAddress: 'codex-5.3@laptop',
    authorizedInputHash: 'spawn-hash-42-01',
    permissionCeiling: 'workspace-write',
    payloadPreview: '请复核补丁并通知 @bob@laptop 查看覆盖率报告。',
    attachmentPaths: [],
    revision: 0,
    reason: '需要专用审查智能体复核 AXI4-Lite 反压补丁并跑通 Verilator 覆盖率',
    status: 'pending',
    createdAt: '2026-12-25T09:15:00Z',
    resourceKind: 'spawn',
    reservationId: 'res-42-01',
    spawnConfig: {
      workerAddress: 'codex-runner@laptop',
      harness: 'codex',
      targetSite: 'laptop',
      model: 'gpt-5.3-codex',
      reasoningEffort: 'high',
      sandboxMode: 'workspace-write',
      requestedName: 'rtl-reviewer',
      reason: '需要专用审查智能体复核 AXI4-Lite 反压补丁并跑通 Verilator 覆盖率',
    },
  },
];

export const REMOTE_JOINED_THREAD_SEED: Thread = {
  id: 'th-remote-90',
  iid: 90,
  projectId: null,
  hostSite: 'idc',
  localSiteId: 'laptop',
  title: 'IDC 托管话题：ML-DSA-44 跨站点吞吐调优',
  status: 'open',
  revision: 12,
  syncStatus: 'stale',
  pendingSubmissions: [
    {
      id: 'pend-90-1',
      operationId: 'op-90-abc123',
      kind: 'post',
      author: 'alice@laptop',
      inReplyTo: 2,
      body: '本地工作站已复现延迟抖动，等待主站重连提交。',
      createdAt: '2026-12-25T09:20:00Z',
      status: 'pending',
    },
  ],
  starter: 'carol@idc',
  createdAt: '2026-12-25T08:00:00Z',
  updatedAt: '2026-12-25T09:05:00Z',
  summaryAgent: null,
  summary: '已同步 IDC 主站前 2 帖；当前视图可能已过期。',
  summaryUpdatedAt: '2026-12-25T09:05:00Z',
  summaryRevision: 10,
  participants: [
    { address: 'carol@idc', subscribed: true, role: 'creator', membershipId: 'mem-carol-90' },
    { address: 'alice@laptop', subscribed: true, role: 'talk', membershipId: 'mem-alice-90' },
  ],
  items: [
    {
      type: 'post', id: 'rem-90-p1', seq: 1, author: 'carol@idc', createdAt: '2026-12-25T08:00:00Z', inReplyTo: null,
      body: '共享纯 ML-DSA-44 压测快照，请各站点复核基准延迟。', mentions: ['alice@laptop'],
      attachments: [
        {
          name: 'bench-snapshot.tar.zst',
          uri: '/api/v1/blobs/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
          path: 'bench-snapshot.tar.zst',
          size: '2.4 MB',
          kind: 'binary',
          isText: false,
          sha256: '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
          mediaType: 'application/zstd',
          sizeBytes: 2516582,
          format: 'tar.zst',
          fileCount: 42,
          baseCommit: '82de141abcdef',
        },
      ],
      triggeredRuns: [],
      fusedIntoSeq: 3,
    },
    {
      type: 'post', id: 'rem-90-p2', seq: 2, author: 'alice@laptop', createdAt: '2026-12-25T08:30:00Z', inReplyTo: 1,
      body: '已下载快照并验证 32 线程批验签内存开销下降 18%。', mentions: [], attachments: [], triggeredRuns: [],
      fusedIntoSeq: 3,
    },
    {
      type: 'post', id: 'rem-90-p3', seq: 3, author: 'carol@idc', createdAt: '2026-12-25T09:00:00Z', inReplyTo: null,
      body: '**共识结论**：确认采用批量验签路径，保持纯 ML-DSA-44 上下文 `chobits/thread/v3`。',
      mentions: [], attachments: [], triggeredRuns: [],
      fusedSourceSeqs: [1, 2],
    },
  ],
};

export const INITIAL_USER_PINNED_THREADS: Record<string, string[]> = {
  'alice@laptop': ['th-44'],
  'bob@laptop': ['th-37'],
  'carol@idc': ['th-39'],
};

export const INITIAL_USER_THREAD_DRAFTS: Record<string, NewThreadDraft[]> = {};

export const INITIAL_THREAD_REPOSITORIES_BY_THREAD: Record<string, ThreadManagedRepository[]> = {
  'th-42': [
    {
      dir: 'rtl',
      repoUrl: 'https://git.chobits.internal/silicon/axi-cache-rtl.git',
      baseRef: 'fix/axi-bresp-backpressure',
      resolvedRef: 'fix/axi-bresp-backpressure',
      headCommit: '8f4c2a1d9b0e',
      shallow: true,
      auth: 'token',
      hasCredential: true,
      credentialHealthy: true,
      ownerAddress: 'alice@laptop',
      isCredentialOwner: true,
      accessMode: 'push',
      allowForcePush: false,
      autoClone: true,
      cloneStatus: 'cloned',
      lastError: null,
      updatedAt: 1766505600000,
      username: 'alice',
      secretId: null,
    },
    {
      dir: 'tb',
      repoUrl: 'https://git.chobits.internal/silicon/axi-verilator-tb.git',
      baseRef: 'main',
      resolvedRef: 'main',
      headCommit: '4a9c77e12d01',
      shallow: true,
      auth: 'none',
      hasCredential: false,
      credentialHealthy: true,
      ownerAddress: 'alice@laptop',
      isCredentialOwner: true,
      accessMode: 'readOnly',
      allowForcePush: false,
      autoClone: true,
      cloneStatus: 'cloned',
      lastError: null,
      updatedAt: 1766505600000,
    },
  ],
};

export const INITIAL_GIT_CLONE_HISTORY: Record<string, GitCloneHistoryEntry[]> = {
  'alice@laptop': [
    {
      repoUrl: 'https://git.chobits.internal/silicon/axi-cache-rtl.git',
      dir: 'rtl',
      baseRef: 'fix/axi-bresp-backpressure',
      shallow: true,
      auth: 'none',
      username: '',
      secretId: null,
      secretMissing: false,
      accessMode: 'readOnly',
      allowForcePush: false,
      useCount: 4,
      lastUsedAt: 1766505600000,
    },
    {
      repoUrl: 'https://git.chobits.internal/silicon/axi-verilator-tb.git',
      dir: 'tb',
      baseRef: 'main',
      shallow: true,
      auth: 'none',
      username: '',
      secretId: null,
      secretMissing: false,
      accessMode: 'readOnly',
      allowForcePush: false,
      useCount: 2,
      lastUsedAt: 1766502000000,
    },
  ],
};
