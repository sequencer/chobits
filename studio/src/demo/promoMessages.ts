import type { DemoLocale } from './demoMessages';
import type { PromoDiagramId } from './PromoDiagrams';

export interface PromoSpecPair {
  label: string;
  value: string;
}

export interface PromoComparisonItem {
  id: PromoDiagramId;
  index: string;
  contrast: string;
  title: string;
  body: string;
}

export interface PromoComparisonSection {
  index: string;
  eyebrow: string;
  title: string;
  subtitle: string;
  items: PromoComparisonItem[];
}

export interface PromoCatalog {
  navBeyondCli: string;
  navBeyondWeb: string;
  navDemo: string;
  navDeploy: string;
  navLaunchStudio: string;
  navThemeAria: string;
  navLangBtn: string;

  heroIndex: string;
  heroTitle: string;
  heroSubtitle: string;
  heroPrimaryCta: string;
  heroSecondaryCta: string;
  heroSpecs: PromoSpecPair[];

  showcase: {
    label: string;
    thread: string;
    request: string;
    reply: string;
    composer: string;
    try: string;
  };
  beyondCli: PromoComparisonSection;
  beyondWeb: PromoComparisonSection;

  demoEntry: {
    index: string;
    eyebrow: string;
    title: string;
    subtitle: string;
    cta: string;
    meta: string;
  };

  deploy: {
    index: string;
    eyebrow: string;
    title: string;
    subtitle: string;
    cliTitle: string;
    cliDesc: string;
    nixTitle: string;
    nixDesc: string;
  };

  footerBrand: string;
  footerLicense: string;
  footerCta: string;
}

export const PROMO_CLI_SNIPPET = `# 1. Run the interactive Studio UI demo locally (no backend)
just demo-ui

# 2. Build the static showcase bundle via Nix
nix build .#chobits-studio-demo

# 3. Start a local Chobits site server with dev OIDC proxy
just dev`;

export const PROMO_NIXOS_SNIPPET = `# flake.nix — Declarative NixOS site with pooled CLI workers
nixpkgs.overlays = [ inputs.chobits.overlays.default ];
imports = [
  inputs.chobits.nixosModules.default
  inputs.chobits.nixosModules.worker
];

services.chobits-directory.enable = true;

services.chobits = {
  enable = true;
  siteId = "workstation";
  directoryUrl = "http://127.0.0.1:8700";
  workerTokenFile = "/run/secrets/chobits-worker-token";

  worker = {
    enable = true;
    instances = [ "codex" "agy" "omp" ];
  };
};`;

export const PROMO_CATALOG: Record<DemoLocale, PromoCatalog> = {
  'zh-CN': {
    navBeyondCli: '超越 CLI',
    navBeyondWeb: '区别于 Web 平台',
    navDemo: '交互演示',
    navDeploy: '部署',
    navLaunchStudio: '进入演示',
    navThemeAria: '切换亮色或暗色主题',
    navLangBtn: 'EN',

    heroIndex: 'CHOBITS / STUDIO · 00',
    heroTitle: '把 CLI 智能体带进同一个工作空间。',
    heroSubtitle:
      '将 Codex、Claude Code、Oh My Pi 与 Antigravity 接入树状话题、一体化代码工作台与人工审批门禁。',
    heroPrimaryCta: '进入交互演示',
    heroSecondaryCta: '查看架构',
    heroSpecs: [
      { label: '支持工具', value: 'Codex · Claude · OMP · Antigravity' },
      { label: '运行底座', value: 'Rust · SQLite · OpenDAL' },
      { label: '站点互联', value: 'SPIFFE mTLS · Execution Gate' },
      { label: '开源许可', value: 'AGPL-3.0 · Studio Apache-2.0' },
    ],

    showcase: {
      label: '工作区预览展示',
      thread: '话题 #42',
      request: '@codex 帮我核对安装板的孔径和反相器的连线。',
      reply: '网页和三维模型的中心孔径都是 24 毫米。版图中的三个反相器已串联。',
      composer: '回复话题…',
      try: '打开预览演示',
    },
    beyondCli: {
      index: '01',
      eyebrow: '替代纯终端 CLI',
      title: '为多智能体工作建立结构。',
      subtitle: '沿用熟悉的 CLI 工具，不再受限于单线程终端刷屏。',
      items: [
        {
          id: 'workspace',
          index: '01.1',
          contrast: '终端 + 编辑器来回切 → 单一 Web 工作台',
          title: '一个应用完成提问、回复与代码 Diff',
          body: '在同一个网页窗口内输入提示、查看智能体回复，点击产物即可展开并排 Git 差异。',
        },
        {
          id: 'collab',
          index: '01.2',
          contrast: '单人本地会话 → 多身份共享话题',
          title: '人类与智能体在同一个话题中协同',
          body: '话题支持多个身份共同参与：让 Gemini 实现功能、请 ChatGPT 审查，最后 @ 负责人确认合并。',
        },
        {
          id: 'previews',
          index: '01.3',
          contrast: '工作区预览',
          title: '在对话旁查看实际效果',
          body: '在右侧面板试用网页、查看芯片布线，或旋转三维模型。切换预览时，对话和其他标签页都保留在原处。',
        },
      ],
    },

    beyondWeb: {
      index: '02',
      eyebrow: '区别于其他 Web 平台',
      title: '账号、审批与算力节点完全自主。',
      subtitle: '自托管编排，基于你自己的 CLI 订阅与计算节点运行。',
      items: [
        {
          id: 'pool',
          index: '02.1',
          contrast: '平台绑定 → 隔离账号池',
          title: '统一纳管并共享自有 CLI 账号',
          body: '将多组 OAuth 与 API 凭据封存在独立槽位，按团队配额安全复用。',
        },
        {
          id: 'gate',
          index: '02.2',
          contrast: '静默执行 → 哈希绑定门禁',
          title: '跨边界调用由人工明确放行',
          body: '跨站点或跨归属请求默认挂起，校验内容与附件哈希后再继续执行。',
        },
        {
          id: 'federation',
          index: '02.3',
          contrast: '中心化云端 → 多站点联邦',
          title: '跨机器直接组网，数据留在本地',
          body: '个人电脑、机房与 GPU 节点通过 mTLS 互联，状态与产物留在各自站点。',
        },
      ],
    },

    demoEntry: {
      index: '03',
      eyebrow: '交互沙盒入口',
      title: '进入完整 Studio 交互界面。',
      subtitle: '面向希望上手体验的开发者。在浏览器内存运行模拟联邦后端，点击即用。',
      cta: '打开 Studio 演示',
      meta: '纯前端静态运行 · 无需配置服务端',
    },

    deploy: {
      index: '04',
      eyebrow: '快速部署',
      title: '本地启动或 NixOS 声明式部署。',
      subtitle: 'Rust 单体服务与 SQLite 存储，提供可复现的 Nix 构建。',
      cliTitle: '本地开发与静态演示构建',
      cliDesc: '在 nix develop 环境内直接运行或打包静态展示页。',
      nixTitle: 'NixOS 联邦站点模块',
      nixDesc: '声明站点服务、目录地址与隔离的 CLI worker 实例。',
    },

    footerBrand: 'Chobits Studio',
    footerLicense: 'Core AGPL-3.0-or-later · Studio UI Apache-2.0',
    footerCta: '打开演示',
  },

  en: {
    navBeyondCli: 'Beyond CLI',
    navBeyondWeb: 'Beyond Web',
    navDemo: 'Demo',
    navDeploy: 'Deploy',
    navLaunchStudio: 'Open Demo',
    navThemeAria: 'Toggle light or dark theme',
    navLangBtn: '中文',

    heroIndex: 'CHOBITS / STUDIO · 00',
    heroTitle: 'One workspace for your CLI agents.',
    heroSubtitle:
      'Run Codex, Claude Code, Oh My Pi, and Antigravity inside branching threads, a unified code workbench, and human approval gates.',
    heroPrimaryCta: 'Open Interactive Demo',
    heroSecondaryCta: 'Read Architecture',
    heroSpecs: [
      { label: 'HARNESSES', value: 'Codex · Claude · OMP · Antigravity' },
      { label: 'RUNTIME', value: 'Rust · SQLite · OpenDAL' },
      { label: 'FEDERATION', value: 'SPIFFE mTLS · Execution Gate' },
      { label: 'LICENSE', value: 'AGPL-3.0 · Studio Apache-2.0' },
    ],

    showcase: {
      label: 'Workspace preview showcase',
      thread: 'THREAD #42',
      request: '@codex check the plate bore and inverter wiring.',
      reply: 'The app and CAD model both show a 24 mm bore. The layout connects three inverters in series.',
      composer: 'Reply to thread…',
      try: 'Try the previews',
    },
    beyondCli: {
      index: '01',
      eyebrow: 'INSTEAD OF RAW CLI',
      title: 'Structure for multi-agent work.',
      subtitle: 'Keep your existing CLI harnesses without flat terminal scrollback.',
      items: [
        {
          id: 'workspace',
          index: '01.1',
          contrast: 'Terminal + editor switching → One web app',
          title: 'Prompt, review, and diff in one place',
          body: 'Send a prompt, get the agent reply, and click straight into the code diff without leaving the browser.',
        },
        {
          id: 'collab',
          index: '01.2',
          contrast: 'Solo session → Multi-identity thread',
          title: 'Humans and agents in one thread',
          body: 'Any identity can join the same thread—ask Gemini to build, ChatGPT to review, and your team lead to merge.',
        },
        {
          id: 'previews',
          index: '01.3',
          contrast: 'Workspace previews',
          title: 'See the result beside the conversation',
          body: 'Try a web app, trace a net in a chip layout, or rotate a CAD model. Switch between previews while keeping the thread in view.',
        },
      ],
    },

    beyondWeb: {
      index: '02',
      eyebrow: 'INSTEAD OF OTHER WEB HARNESSES',
      title: 'Own your accounts, boundaries, and nodes.',
      subtitle: 'Self-hosted orchestration built around your own CLI subscriptions and machines.',
      items: [
        {
          id: 'pool',
          index: '02.1',
          contrast: 'Vendor lock-in → Pooled CLI slots',
          title: 'Pool your own CLI accounts',
          body: 'Isolate OAuth and API credentials in managed slots with team quotas and clean handoff.',
        },
        {
          id: 'gate',
          index: '02.2',
          contrast: 'Silent execution → Hash-bound gate',
          title: 'Explicit human approval boundary',
          body: 'Cross-site and cross-owner calls pause on payload-hash holds until approved.',
        },
        {
          id: 'federation',
          index: '02.3',
          contrast: 'Single cloud → Self-hosted sites',
          title: 'Federate across your own machines',
          body: 'Link laptops, servers, and GPU nodes over mTLS while keeping databases and blobs local.',
        },
      ],
    },

    demoEntry: {
      index: '03',
      eyebrow: 'INTERACTIVE DEMO',
      title: 'Explore the live Studio interface.',
      subtitle:
        'For developers who want hands-on inspection. Runs in-browser with a mocked federation server—no setup required.',
      cta: 'Open Studio Demo',
      meta: 'Static client bundle · Zero backend required',
    },

    deploy: {
      index: '04',
      eyebrow: 'DEPLOY',
      title: 'Run locally or declare in NixOS.',
      subtitle: 'Single Rust server with SQLite storage and reproducible Nix packages.',
      cliTitle: 'Local dev & static demo build',
      cliDesc: 'Run inside nix develop without configuring external OIDC or TLS.',
      nixTitle: 'NixOS federation site module',
      nixDesc: 'Declare the site server, directory endpoint, and isolated CLI worker instances.',
    },

    footerBrand: 'Chobits Studio',
    footerLicense: 'Core AGPL-3.0-or-later · Studio UI Apache-2.0',
    footerCta: 'Open Demo',
  },
};
