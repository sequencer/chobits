export type DemoLocale = 'zh-CN' | 'en';

export interface DemoScenarioCopy {
  id:
    | 'fanout'
    | 'execution-gate'
    | 'live-runs'
    | 'monaco-diff'
    | 'account-pool'
    | 'wiki-governance'
    | 'preview';
  badge: string;
  badgeType: 'blue' | 'purple' | 'teal' | 'cyan' | 'magenta' | 'green';
  title: string;
  summary: string;
  tryHint: string;
}

export interface DemoCatalog {
  demoBadge: string;
  pillGuideBtn: string;
  pillExpandAria: string;
  pillCollapseAria: string;
  pillHideAria: string;
  pillSimulateBtn: string;
  pillResetBtn: string;
  pillLangToggle: string;
  pillPersonaLabel: string;
  pillScenarioLabel: string;
  pillOnboardingOption: string;
  pillActiveRuns: string;
  pillPendingHolds: string;
  pillPrevStepAria: string;
  pillNextStepAria: string;
  pillPrevSceneBtn: string;
  pillNextSceneBtn: string;
  pillShortcutHint: string;

  modalLabel: string;
  modalTitle: string;
  modalSubtitle: string;
  modalTagZeroSetup: string;
  modalTagTopology: string;
  modalTagHarnesses: string;

  pillarsHeading: string;
  pillar1Title: string;
  pillar1Body: string;
  pillar2Title: string;
  pillar2Body: string;
  pillar3Title: string;
  pillar3Body: string;

  scenariosHeading: string;
  scenariosSubheading: string;
  scenarioTryLabel: string;
  scenarioLaunchBtn: string;

  designerNoteTitle: string;
  designerNoteBody: string;

  modalCloseBtn: string;
  modalStartTourBtn: string;

  scenarios: DemoScenarioCopy[];
}

export const DEMO_CATALOG: Record<DemoLocale, DemoCatalog> = {
  'zh-CN': {
    demoBadge: '交互演示沙盒',
    pillGuideBtn: '产品导览',
    pillExpandAria: '展开演示控制台',
    pillCollapseAria: '收起演示控制台',
    pillHideAria: '隐藏浮层 (Alt+Shift+D 恢复)',
    pillSimulateBtn: '模拟实时运行',
    pillResetBtn: '重置数据',
    pillLangToggle: 'EN',
    pillPersonaLabel: '切换体验身份（实时同步权限与视角）',
    pillScenarioLabel: '功能导览场景',
    pillOnboardingOption: '新用户首次登录 (OIDC 账号映射页)',
    pillActiveRuns: '运行中',
    pillPendingHolds: '待审批门禁',
    pillPrevStepAria: '上一个导览场景',
    pillNextStepAria: '下一个导览场景',
    pillPrevSceneBtn: '上一场景',
    pillNextSceneBtn: '下一场景',
    pillShortcutHint: '按 Alt+Shift+D 可随时隐藏或唤出演示浮层，便于纯净截图与视觉走查。',

    modalLabel: 'Chobits Studio v3.0 · 免部署在线体验',
    modalTitle: '欢迎体验联邦多身份智能体协作工作台',
    modalSubtitle:
      '本页面运行在浏览器内存虚拟联邦网关之上，无需配置真实 Agent、OIDC 网关或 Rust 后端，即可完整交互体验跨站点智能体编排、Execution Gate 人工门禁、代码差异对比与安全账号池授权。',
    modalTagZeroSetup: '零后端依赖 · 全量交互可用',
    modalTagTopology: '4 个 SPIFFE 联邦站点 · 8 个协同身份',
    modalTagHarnesses: 'Codex · Claude / OMP · OpenCode · Antigravity',

    pillarsHeading: '核心产品能力',
    pillar1Title: '1. 跨站点多智能体树状协同',
    pillar1Body:
      '在同一话题中同时 `@` 本地与远端机房异构智能体，支持 4 路并发扇出、14 层深度回复链、独立支线抽屉与多段堆叠引用合流。',
    pillar2Title: '2. 人类最终刹停权（Execution Gate & 账号池）',
    pillar2Body:
      '跨站点或跨归属算力调用自动生成带内容哈希绑定的门禁拦截卡；支持按团队共享、跨站点托管（share_control）与三步向导式安全连接（OAuth 设备码 / API Token）。',
    pillar3Title: '3. 代码、运行状态与开发者工具',
    pillar3Body:
      '在右侧工作台查看文件与 Git 差异、跟踪执行步骤、引导或中止当前轮次，也可以在开发者工具中分析运行情况。',

    scenariosHeading: '七大交互体验场景（点击即可跳转实操）',
    scenariosSubheading: '在底部控制浮层中可随时切换前/后导览步骤、切换人员身份视角或一键重置沙盒。',
    scenarioTryLabel: '动手试试：',
    scenarioLaunchBtn: '前往体验',

    designerNoteTitle: '设计师与前端快速迭代提示',
    designerNoteBody:
      '当前页面直接渲染真实的生产级 Carbon 组件与 StudioProvider（零上下文污染）。修改 studio/src/ 下任意组件或 SCSS 均可毫秒级热更新；按 Alt+Shift+D 可彻底隐藏演示控制浮层以校验标准布局与截图。',

    modalCloseBtn: '自由探索',
    modalStartTourBtn: '开始第 1/7 步导览',

    scenarios: [
      {
        id: 'execution-gate',
        badge: 'Execution Gate 与动态',
        badgeType: 'magenta',
        title: '1. Execution Gate 跨站点门禁审批与动态分诊',
        summary:
          '查看动态控制台中的待审批算力请求、话题邀请、未处理 @提及与订阅更新，验证人类对智能体跨边界执行的绝对控制权。',
        tryHint:
          '点击 #42 门禁拦截卡上的「批准」（可选 1 周免审策略），观察远端智能体立即被唤醒并流式回传报告。',
      },
      {
        id: 'fanout',
        badge: '14 层深度回复链',
        badgeType: 'blue',
        title: '2. 四站点 4 路并发扇出与深度支线合流 (#58)',
        summary:
          '浏览 24 帖双级扇出拓扑：无边框脊线树、跨折叠区间引用肘线、同作者连续合并及三路引用合流。',
        tryHint:
          '点击任意楼层的回复链角标打开右侧「独立回复链」抽屉，或在底部输入框 @codex-5.3 发送新指令。',
      },
      {
        id: 'live-runs',
        badge: '智能体活动',
        badgeType: 'teal',
        title: '3. 跟踪和引导智能体运行',
        summary:
          '查看当前轮次的执行步骤、用量和耗时。运行期间可以随时发送引导指令。',
        tryHint:
          '点击控制栏的播放按钮模拟运行。在右侧「当前轮次」中发送引导指令，或点击「触发消息」跳转到对应帖子。',
      },
      {
        id: 'monaco-diff',
        badge: '工作区与 Git Diff',
        badgeType: 'cyan',
        title: '4. 内置 Monaco 代码工作区与 RTL 补丁对比 (#42)',
        summary:
          '直接检视智能体物化在话题工作区中的 Verilog / Python / Diff 产物，无需离开对话即可完成代码走查。',
        tryHint:
          '在右侧文件树切换 rtl/cache_ctrl.sv，点击工具栏「对比 HEAD」查看并排 Git 差异，或直接编辑保存。',
      },
      {
        id: 'account-pool',
        badge: '安全连接与账号池',
        badgeType: 'purple',
        title: '5. Worker 账号池额度、跨站委托与安全连接向导',
        summary:
          '管理多 CLI 账号额度仪表、本地团队共享与跨站点托管（share_control），并通过零终端暴露的三步安全连接向导完成 OAuth 或 API Token 授权。',
        tryHint:
          '在弹出的全局目录中找到「OAuth 待重登」槽位，点击「重新登录」，在三步安全连接向导中体验 OAuth 设备码或 API Token 即时授权入池。',
      },
      {
        id: 'wiki-governance',
        badge: '知识库与多身份权限',
        badgeType: 'green',
        title: '6. 项目知识库分屏编辑与多角色权限视角切换',
        summary:
          '支持 GFM、KaTeX 数学公式与 Shiki 语法高亮的项目 Wiki，配合 Creator / Admin / Talk / Read-only 细粒度权限。',
        tryHint:
          '点击「编辑此页」体验 GFM + KaTeX 实时分屏预览，或在左侧目录切换不同知识库页面查看治理结构。',
      },
      {
        id: 'preview',
        badge: '预览插件',
        badgeType: 'cyan',
        title: '7. 工作区预览',
        summary: '在右侧面板中试用网页、LEF/DEF Viewer 和 Offshape。静态演示加载内置数据，不会运行命令或重建模型。',
        tryHint: '选择插件并点击「启动预览」。试着调整孔径、检查芯片布线或旋转三维模型。点击加号打开另一个预览。',
      },
    ],
  },
  en: {
    demoBadge: 'Interactive Demo',
    pillGuideBtn: 'Product Tour',
    pillExpandAria: 'Expand demo controller',
    pillCollapseAria: 'Collapse demo controller',
    pillHideAria: 'Hide overlay (Alt+Shift+D to restore)',
    pillSimulateBtn: 'Simulate Live Run',
    pillResetBtn: 'Reset Data',
    pillLangToggle: '中文',
    pillPersonaLabel: 'Switch Persona (live ACL & perspective sync)',
    pillScenarioLabel: 'Guided Feature Scenario',
    pillOnboardingOption: 'New OIDC User (Account Onboarding Screen)',
    pillActiveRuns: 'running',
    pillPendingHolds: 'pending holds',
    pillPrevStepAria: 'Previous tour scenario',
    pillNextStepAria: 'Next tour scenario',
    pillPrevSceneBtn: 'Previous scene',
    pillNextSceneBtn: 'Next scene',
    pillShortcutHint: 'Press Alt+Shift+D anytime to hide/restore this overlay for clean UI screenshots.',

    modalLabel: 'Chobits Studio v3.0 · Zero-Setup Live Sandbox',
    modalTitle: 'Welcome to the Federated Multi-Agent Collaboration Workbench',
    modalSubtitle:
      'This sandbox runs against an in-browser virtual federation server—no real CLI agents, OIDC proxy, or Rust backend required. Explore cross-site agent fanout, Execution Gate human stop-control, Monaco Git diffs, and guided account pool connection.',
    modalTagZeroSetup: 'Zero Backend Setup · Fully Interactive',
    modalTagTopology: '4 SPIFFE Federated Sites · 8 Identities',
    modalTagHarnesses: 'Codex · Claude / OMP · OpenCode · Antigravity',

    pillarsHeading: 'Core Product Pillars',
    pillar1Title: '1. Federated Multi-Agent Branching Threads',
    pillar1Body:
      'Mention local and remote heterogeneous CLI harnesses in one thread with 4-way parallel fanout, 14-deep reply chains, isolated chain drawers, and multi-quote synthesis.',
    pillar2Title: '2. Human Stop-Control (Execution Gate & Account Pool)',
    pillar2Body:
      'Cross-site or cross-owner resource calls pause on hash-bound Execution Gate holds until approved; delegate CLI quota slots across teams or peers via guided OAuth / API token connection.',
    pillar3Title: '3. Unified Code, Telemetry & Protocol Workbench',
    pillar3Body:
      'Inspect files and Git diffs in Monaco, follow live steps, steer or cancel an active turn, and profile runs in DevTools.',

    scenariosHeading: '7 Guided Feature Walkthroughs (Click to Jump & Try)',
    scenariosSubheading:
      'Use the corner Demo Pill anytime to step Prev/Next, switch user personas, trigger live streaming runs, or reset sandbox data.',
    scenarioTryLabel: 'Try this:',
    scenarioLaunchBtn: 'Jump & Try',

    designerNoteTitle: 'Fast UI Iteration Note for Designers',
    designerNoteBody:
      'This demo renders the exact production Carbon components and StudioProvider with zero context pollution. Edit any component or SCSS under studio/src/ with instant HMR, and press Alt+Shift+D to hide the demo pill for pixel-accurate layout checks.',

    modalCloseBtn: 'Explore Freely',
    modalStartTourBtn: 'Start Guided Tour (1/7)',

    scenarios: [
      {
        id: 'execution-gate',
        badge: 'Execution Gate & Activity',
        badgeType: 'magenta',
        title: '1. Execution Gate Stop-Control & Activity Triage',
        summary:
          'Review pending cross-site resource holds, unhandled @mentions, and subscribed updates with cryptographic payload hash verification.',
        tryHint:
          'Release the pending hold on #42 (with a 1-week policy) and watch the remote agent immediately wake up and stream a reply.',
      },
      {
        id: 'fanout',
        badge: '14-Layer Deep Chain',
        badgeType: 'blue',
        title: '2. 4-Site Parallel Fanout & Deep Reply Synthesis (#58)',
        summary:
          'Explore a 24-post dual-fanout topology with chromeless reply spines, cross-fold reference elbows, and stacked multi-quote convergence.',
        tryHint:
          'Click any reply chain badge to open the isolated Chain SidePanel, or post a reply mentioning @codex-5.3.',
      },
      {
        id: 'live-runs',
        badge: 'Agent activity',
        badgeType: 'teal',
        title: '3. Monitor and steer an agent run',
        summary:
          'Follow the current turn, check reported usage and timing, and send guidance while the agent works.',
        tryHint:
          'Click Play in the dock to simulate a run. In Current turn, send guidance or click Trigger to jump to the post that started the run.',
      },
      {
        id: 'monaco-diff',
        badge: 'Monaco & Git Diff',
        badgeType: 'cyan',
        title: '4. Integrated Monaco Workspace & Side-by-Side Git Diff (#42)',
        summary:
          'Browse agent-materialized SystemVerilog, Python testbenches, and patches directly inside the right workbench.',
        tryHint:
          'Open rtl/cache_ctrl.sv in the file tree, toggle Compare with HEAD for side-by-side Git diff, or edit & save files in memory.',
      },
      {
        id: 'account-pool',
        badge: 'Account Pool & Connect',
        badgeType: 'purple',
        title: '5. Worker Account Pool, Federated Delegation & Guided Connect',
        summary:
          'Manage CLI quota meters, team sharing, cross-site share_control custodians, and zero-terminal guided OAuth / API token connection.',
        tryHint:
          'In the Site Console tearsheet, find the expired OAuth slot, click Re-login, and step through the Security Connect wizard to commit the slot.',
      },
      {
        id: 'wiki-governance',
        badge: 'Wiki & Personas',
        badgeType: 'green',
        title: '6. Split-Pane Project Wiki & Multi-Persona Access Control',
        summary:
          'Author GFM + KaTeX + Shiki project documentation and test Creator / Admin / Talk / Read-only permissions across identities.',
        tryHint:
          'Click Edit Page for live GFM + KaTeX split-pane preview, or switch wiki pages in the sidebar to inspect governance structure.',
      },
      {
        id: 'preview',
        badge: 'Preview plugins',
        badgeType: 'cyan',
        title: '7. Workspace previews',
        summary: 'Open a web app, LEF/DEF Viewer or Offshape in the right panel. The static demo loads bundled data without running commands or rebuilding models.',
        tryHint: 'Choose a plugin and click Start preview. Adjust the bore diameter, inspect a routed net or rotate the plate. Use + to open another preview.',
      },
    ],
  },
};
