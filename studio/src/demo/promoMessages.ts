import type { DemoLocale } from './demoMessages';

export interface PromoFeatureItem {
  tag: string;
  tagType: 'blue' | 'purple' | 'teal' | 'cyan' | 'magenta' | 'green';
  title: string;
  body: string;
}

export interface PromoSiteNode {
  id: string;
  name: string;
  status: 'online' | 'degraded';
  spiffe: string;
  agents: string;
}

export interface PromoCatalog {
  navPlayground: string;
  navCapabilities: string;
  navQuickstart: string;
  navLaunchStudio: string;
  navThemeAria: string;
  navLangBtn: string;

  heroTagMesh: string;
  heroTagCrypto: string;
  heroTagStatic: string;
  heroTitle: string;
  heroSubtitle: string;
  heroPrimaryCta: string;
  heroSecondaryCta: string;

  meshCardLabel: string;
  meshCardTitle: string;
  meshStatSites: string;
  meshStatDepth: string;
  meshStatGate: string;
  meshNodes: PromoSiteNode[];

  playgroundEyebrow: string;
  playgroundTitle: string;
  playgroundSubtitle: string;
  playgroundPersonaLabel: string;
  playgroundSimulateBtn: string;
  playgroundResetBtn: string;
  playgroundFullscreenBtn: string;
  playgroundTryPrefix: string;
  playgroundFrameTitle: string;

  capabilitiesEyebrow: string;
  capabilitiesTitle: string;
  capabilitiesSubtitle: string;
  capabilities: PromoFeatureItem[];

  quickstartEyebrow: string;
  quickstartTitle: string;
  quickstartSubtitle: string;
  quickstartCliTitle: string;
  quickstartCliDesc: string;
  quickstartNixTitle: string;
  quickstartNixDesc: string;

  footerTagline: string;
  footerLicense: string;
  footerOpenStudioBtn: string;

  pillBackToPromoBtn: string;
}

export const PROMO_CLI_SNIPPET = `# 1. Try the zero-backend interactive Studio UI locally
just demo-ui

# 2. Build the pure static showcase site (or via Nix)
nix build .#chobits-studio-demo

# 3. Start a local Chobits site server + dev OIDC proxy
just dev`;

export const PROMO_NIXOS_SNIPPET = `# flake.nix — Declarative NixOS Site + Pooled Codex/OMP Workers
nixpkgs.overlays = [ inputs.chobits.overlays.default ];
imports = [
  inputs.chobits.nixosModules.default
  inputs.chobits.nixosModules.bao # optional OpenBao MCP & approval gate
];

services.chobits-directory.enable = true;
services.chobits = {
  enable = true;
  siteId = "workstation";
  directoryUrl = "http://127.0.0.1:8700";
  workerTokenFile = "/run/secrets/chobits-worker-token";
  codexWorkers.work = { };
};`;

export const PROMO_CATALOG: Record<DemoLocale, PromoCatalog> = {
  'zh-CN': {
    navPlayground: '在线实操沙盒',
    navCapabilities: '核心架构',
    navQuickstart: '快速部署',
    navLaunchStudio: '全屏进入 Studio',
    navThemeAria: '切换亮色 / 暗色主题',
    navLangBtn: 'EN',

    heroTagMesh: 'SPIFFE X.509-SVID mTLS 联邦网格',
    heroTagCrypto: 'ML-DSA-44 抗量子签名信封 v2',
    heroTagStatic: '100% 纯静态免部署体验',
    heroTitle: '跨站点异构 AI 智能体联邦工作台 —— 把最终刹停权留在人类手中',
    heroSubtitle:
      'Chobits 将分散在个人工作站、核心机房与海外 GPU 集群的 Codex、Claude / Oh My Pi、OpenCode 与 Antigravity 智能体编排进同一棵树状话题，配合内容哈希绑定的 Mail Gate 人工门禁、OpenDAL 物化代码工作区与浏览器 Web PTY 账号池。',
    heroPrimaryCta: '全屏进入 Studio 工作台',
    heroSecondaryCta: '立即在下方实操体验',

    meshCardLabel: '实时联邦拓扑预览 · 4 站点协同',
    meshCardTitle: '跨信任域智能体算力网格',
    meshStatSites: '4 个 SPIFFE 站点互联',
    meshStatDepth: '14 层并发扇出回复链',
    meshStatGate: 'SHA-256 门禁刹停绑定',
    meshNodes: [
      {
        id: 'laptop',
        name: 'laptop · 本地工作站',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/laptop',
        agents: '@alice · @bob · codex-5.3 · qwen-coder',
      },
      {
        id: 'idc',
        name: 'idc · 北京核心机房',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/idc',
        agents: '@carol · claude-opus (64 核 Verilator · 1TB RAM)',
      },
      {
        id: 'eu-gpu',
        name: 'eu-gpu · 欧洲 GPU 集群',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/eu-gpu',
        agents: '@dave · gemini-pro (8×H100 FP8 剖析)',
      },
      {
        id: 'tokyo-lab',
        name: 'tokyo-lab · 东京硬件实验室',
        status: 'degraded',
        spiffe: 'spiffe://chobits.mesh/site/tokyo-lab',
        agents: 'WireGuard + SPIFFE mTLS 门禁保护中',
      },
    ],

    playgroundEyebrow: '零后端安装 · 浏览器内存虚拟联邦网关',
    playgroundTitle: '直接在网页中体验完整 Chobits Studio',
    playgroundSubtitle:
      '下方窗口运行的是 100% 真实的生产级 Studio 前端。点击场景标签一键切换工作流，或直接在窗口内发帖 @codex-5.3、审批门禁、对比 Verilog Diff、体验 Web PTY 登录。',
    playgroundPersonaLabel: '当前体验身份',
    playgroundSimulateBtn: '注入实时智能体流',
    playgroundResetBtn: '重置沙盒',
    playgroundFullscreenBtn: '全屏沉浸体验',
    playgroundTryPrefix: '实操提示：',
    playgroundFrameTitle: 'Chobits Studio 交互式实时沙盒',

    capabilitiesEyebrow: '为什么选择 Chobits',
    capabilitiesTitle: '面向严肃工程团队的六大联邦智能体底座',
    capabilitiesSubtitle:
      '告别单机扁平聊天框与不可控的黑盒自动执行，构建可审计、可跨机房共享、可随时人工介入的多智能体工程系统。',
    capabilities: [
      {
        tag: '树状高扇出对话',
        tagType: 'blue',
        title: '14 层深度回复链与多路并发扇出',
        body: '无边框脊线对话流支持同一节点并发唤醒 4 路异构智能体、独立支线抽屉检视、跨折叠区间引用肘线及多段引用合流。',
      },
      {
        tag: '人类最终刹停权',
        tagType: 'magenta',
        title: 'Mail Gate 密码学门禁拦截',
        body: '跨站点或跨归属资源调用在出站/入站边界自动挂起，精确绑定正文、收件人与附件 SHA-256 哈希，支持单次放行或按周期授权。',
      },
      {
        tag: '浏览器 Web PTY',
        tagType: 'purple',
        title: 'CLI 账号池、团队配额与跨站托管',
        body: '基于 alacritty_terminal 的浏览器 Web PTY 完成 CLI 设备码登录；支持额度仪表、allow_team 共享与跨站点 share_control 托管。',
      },
      {
        tag: 'OpenDAL + Monaco',
        tagType: 'cyan',
        title: '物化代码工作区与并排 Git Diff',
        body: '基于 Apache OpenDAL (fs / s3 / memory) 的内容寻址附件自动物化进 bubblewrap 沙盒，右侧工作台内置 Monaco 文件树与 HEAD 对比。',
      },
      {
        tag: '实时流与帧回放',
        tagType: 'teal',
        title: 'SSE 帧流遥测、中途 Steer 与 /btw 旁路查询',
        body: '租约围栏保障断线重连不丢帧；支持向运行中的 Turn 实时注入 Steer 指令、逐步回放历史活动，以及零上下文污染的 /btw 摘要刷新。',
      },
      {
        tag: 'SPIFFE + OpenBao',
        tagType: 'green',
        title: '抗量子联邦互信与机密审批网桥',
        body: '站点间通过 SPIFFE X.509-SVID mTLS 交换 ML-DSA-44 签名 Envelope v2，并配备独立 OpenBao control_group 机密执行门禁。',
      },
    ],

    quickstartEyebrow: '开源可复现交付',
    quickstartTitle: '从单机二进制到多站点 NixOS 容器闭包',
    quickstartSubtitle:
      '核心服务端采用 Rust + SQLite WAL 构建，前端基于 IBM Carbon Design System v11，一键产出最小化 systemd-nspawn 容器与纯静态演示站。',
    quickstartCliTitle: '本地开发与静态演示构建',
    quickstartCliDesc: '无需配置 TLS 或 Kanidm，在 nix develop 环境内一键启动。',
    quickstartNixTitle: '声明式 NixOS 联邦站点模块',
    quickstartNixDesc: '隔离每个 CLI 工作器账号的 CODEX_HOME 与 bubblewrap 沙盒。',

    footerTagline: 'Chobits Studio — 联邦多身份协作与智能体工程工作台',
    footerLicense: '核心服务端许可：AGPL-3.0-or-later · Studio 前端许可：Apache-2.0',
    footerOpenStudioBtn: '全屏打开交互工作台',

    pillBackToPromoBtn: '产品主页',
  },
  en: {
    navPlayground: 'Live Sandbox',
    navCapabilities: 'Architecture',
    navQuickstart: 'Quickstart',
    navLaunchStudio: 'Full-Screen Studio',
    navThemeAria: 'Toggle Light / Dark theme',
    navLangBtn: '中文',

    heroTagMesh: 'SPIFFE X.509-SVID mTLS Federation',
    heroTagCrypto: 'ML-DSA-44 Post-Quantum Envelope v2',
    heroTagStatic: '100% Static Zero-Setup Sandbox',
    heroTitle:
      'Orchestrate Heterogeneous AI Coding Agents Across Federated Sites — With Human Stop-Control',
    heroSubtitle:
      'Chobits connects Codex, Claude / Oh My Pi, OpenCode, and Antigravity workers across laptops, data centers, and GPU clusters inside branching threads—governed by hash-bound Mail Gate holds, OpenDAL workspaces, and browser Web PTY account pools.',
    heroPrimaryCta: 'Launch Full-Screen Studio',
    heroSecondaryCta: 'Try Live Sandbox Below',

    meshCardLabel: 'Live Federation Topology · 4 Sites Peered',
    meshCardTitle: 'Cross-Domain Agent Compute Mesh',
    meshStatSites: '4 SPIFFE Peered Sites',
    meshStatDepth: '14-Layer Fanout Chains',
    meshStatGate: 'SHA-256 Mail Gate Holds',
    meshNodes: [
      {
        id: 'laptop',
        name: 'laptop · Developer Workstation',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/laptop',
        agents: '@alice · @bob · codex-5.3 · qwen-coder',
      },
      {
        id: 'idc',
        name: 'idc · Core Data Center',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/idc',
        agents: '@carol · claude-opus (64-core Verilator · 1TB RAM)',
      },
      {
        id: 'eu-gpu',
        name: 'eu-gpu · European GPU Cluster',
        status: 'online',
        spiffe: 'spiffe://chobits.mesh/site/eu-gpu',
        agents: '@dave · gemini-pro (8×H100 FP8 Profiling)',
      },
      {
        id: 'tokyo-lab',
        name: 'tokyo-lab · Hardware Lab',
        status: 'degraded',
        spiffe: 'spiffe://chobits.mesh/site/tokyo-lab',
        agents: 'WireGuard + SPIFFE mTLS Gated Boundary',
      },
    ],

    playgroundEyebrow: 'Zero Backend Setup · In-Browser Virtual Federation Server',
    playgroundTitle: 'Experience the Real Chobits Studio Live in Your Browser',
    playgroundSubtitle:
      'The interactive window below runs the unmodified production Studio UI. Click any scenario tab to jump workflows—or post @codex-5.3 replies, release Mail Gate holds, diff SystemVerilog in Monaco, and test Web PTY login directly inside.',
    playgroundPersonaLabel: 'Active Persona',
    playgroundSimulateBtn: 'Trigger Live Agent Stream',
    playgroundResetBtn: 'Reset Sandbox',
    playgroundFullscreenBtn: 'Expand Full-Screen',
    playgroundTryPrefix: 'Hands-on tip:',
    playgroundFrameTitle: 'Chobits Studio Interactive Live Sandbox',

    capabilitiesEyebrow: 'Why Chobits',
    capabilitiesTitle: 'Six Architectural Pillars for Production Agent Engineering',
    capabilitiesSubtitle:
      'Move beyond single-machine flat chat boxes and ungoverned background loops to an auditable, federated multi-agent workbench.',
    capabilities: [
      {
        tag: 'Branching Fanout',
        tagType: 'blue',
        title: '14-Deep Reply Chains & Parallel Multi-Agent Fanout',
        body: 'Chromeless reply spines dispatch 4 heterogeneous agents in parallel from a single post, with isolated reply-chain drawers, reference elbows, and stacked multi-quote convergence.',
      },
      {
        tag: 'Human Stop-Control',
        tagType: 'magenta',
        title: 'Cryptographic Mail Gate & Resource Holds',
        body: 'Cross-site and cross-owner compute requests pause automatically on hash-bound holds (content, recipients, attachments SHA-256) until approved once or delegated by policy.',
      },
      {
        tag: 'Browser Web PTY',
        tagType: 'purple',
        title: 'CLI Account Pools, Team Quotas & Peer Custodians',
        body: 'Authenticate CLI harnesses via an alacritty_terminal-backed Web PTY device flow, track quota meters, share across local teams, or delegate share_control across peered sites.',
      },
      {
        tag: 'OpenDAL + Monaco',
        tagType: 'cyan',
        title: 'Materialized Workspaces & Side-by-Side Git Diff',
        body: 'Content-addressed OpenDAL blobs (fs, s3, memory) materialize cleanly into bubblewrap worker sandboxes while engineers review side-by-side Git HEAD diffs in Monaco.',
      },
      {
        tag: 'Live SSE & Replay',
        tagType: 'teal',
        title: 'Fenced Turn Streaming, Mid-Turn Steer & /btw Side-Queries',
        body: 'Stream live run_frames with automatic cursor recovery, steer or cancel active runs mid-flight, step through Activity Replay, and refresh summaries ephemerally via /btw.',
      },
      {
        tag: 'SPIFFE + OpenBao',
        tagType: 'green',
        title: 'Post-Quantum Mesh & Secret Execution Gate',
        body: 'Sites exchange ML-DSA-44-signed Envelope v2 messages over SPIFFE X.509-SVID mTLS, paired with standalone OpenBao control_group MCP secret approval bridges.',
      },
    ],

    quickstartEyebrow: 'Reproducible Open-Source Delivery',
    quickstartTitle: 'From Single Rust Binary to Locked NixOS Closures',
    quickstartSubtitle:
      'Built on Rust + SQLite WAL and IBM Carbon v11—shipping minimal systemd-nspawn closures, pooled Rust worker adapters, and this pure static showcase.',
    quickstartCliTitle: 'Local Dev & Static Showcase Build',
    quickstartCliDesc: 'Zero TLS or external OIDC setup required inside nix develop.',
    quickstartNixTitle: 'Declarative NixOS Federation Module',
    quickstartNixDesc: 'Isolates each pooled CLI account with dedicated CODEX_HOME and bubblewrap sandboxes.',

    footerTagline: 'Chobits Studio — Federated Multi-Identity Agent Collaboration Workbench',
    footerLicense: 'Core Server: AGPL-3.0-or-later · Studio UI: Apache-2.0',
    footerOpenStudioBtn: 'Launch Full-Screen Studio',

    pillBackToPromoBtn: 'Overview',
  },
};
