import '../lib/carbonSetup';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';

vi.mock('../features/editor/MonacoSurface', () => ({
  listEditorLanguages: () => [{ id: 'typescript', name: 'TypeScript' }],
  MonacoSurface: () => <div data-surface="monaco-mock" />,
}));
vi.mock('../features/editor/MonacoCompareSurface', () => ({
  MonacoCompareSurface: () => <div data-surface="monaco-compare-mock" />,
}));

import { StudioContext, useStudio } from '../api/studioContext';
import { StudioProvider } from '../api/studioStore';
import { Avatar } from '../components/Avatar';
import { IdentityPopover } from '../components/IdentityPopover';
import { StudioFeatureFlags } from '../components/StudioFeatureFlags';
import { CronjobsPage } from '../features/cronjobs/CronjobsPage';
import { I18nProvider } from '../i18n';
import App from '../App';
import { ActivityDashboard } from '../features/dashboard/ActivityDashboard';
import { ProjectDashboard } from '../features/projects/ProjectDashboard';
import { GlobalWikiDashboard } from '../features/projects/GlobalWikiDashboard';
import { ProjectWikiPage } from '../features/projects/ProjectWikiPage';
import { UserSettingsPage } from '../features/settings/UserSettingsPage';
import { AgentRunsSidebar } from '../features/right-panel/AgentRunsSidebar';
import { ExecutionGateHoldCard } from '../features/thread/ExecutionGateHoldCard';
import { SiteConsoleModal } from '../components/SiteConsoleModal';
import { DevtoolsSidebar } from '../features/right-panel/DevtoolsSidebar';
import { computeWakePlan } from '../api/wakePlan';
import type { ExecutionGateHold, Identity, Thread } from '../types/models';
import { ThreadInfoSidebar } from '../features/right-panel/ThreadInfoSidebar';
import { ThreadSecretsSidebar } from '../features/right-panel/ThreadSecretsSidebar';
import { ProjectSettings } from '../features/projects/ProjectSettings';
import { WikiTocSidebar } from '../features/right-panel/WikiTocSidebar';
import { StudioEditorPane } from '../features/editor/StudioEditorPane';
import { ProjectIconStylePicker } from '../components/ProjectIcon';
import { LeftSidebar } from '../features/sidebar/LeftSidebar';
import { UNCATEGORIZED_PROJECT_ID } from '../types/models';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
  INITIAL_WORKER_RESOURCES,
} from './fixtures';

const FULL_BOOTSTRAP = {
  viewer: 'alice@laptop',
  peeringEnabled: true,
  sites: INITIAL_SITES,
  identities: INITIAL_IDENTITIES,
  workerResources: INITIAL_WORKER_RESOURCES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
  executionHolds: INITIAL_EXECUTION_HOLDS,
};

describe('Carbon UI full-stack SSR smoke suite', () => {
  it('selects agent logos by harness and keeps generated avatars for humans and unknown harnesses', () => {
    const renderAvatar = (identity: Identity) => renderToStaticMarkup(
      <StudioProvider initialBootstrap={{ ...FULL_BOOTSTRAP, identities: [identity] }}>
        <Avatar address={identity.address} />
      </StudioProvider>,
    );
    const agent = INITIAL_IDENTITIES.find((id) => id.address === 'claude-opus@idc')!;
    expect(renderAvatar({ ...agent, harness: ' OMP ' })).toContain('/harnesses/avatars/omp.svg');
    expect(renderAvatar({ ...agent, harness: 'claude' })).toContain('/harnesses/avatars/claude.svg');
    expect(renderAvatar({ ...agent, harness: 'custom' })).toContain('data:image/svg+xml');
    expect(renderAvatar({ ...agent, kind: 'human', harness: 'codex' })).toContain('data:image/svg+xml');
  });

  it('shows identity details in rows and limits the inline editors to manageable agents', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    function Profile({ address }: { address: string }) {
      const ctx = useStudio();
      const identityPopover = { address, anchorRect: { top: 0, bottom: 0, left: 0, right: 0 } };
      return (
        <StudioContext.Provider value={{ ...ctx, centerView: 'thread', activeThreadId: 'th-42', identityPopover }}>
          <IdentityPopover />
        </StudioContext.Provider>
      );
    }
    const profile = (identity: Identity) => {
      const address = identity.address + '~' + uuid;
      return renderToStaticMarkup(
        <I18nProvider>
          <StudioProvider initialBootstrap={{ ...FULL_BOOTSTRAP, identities: [{ ...identity, address }] }}>
            <Profile address={address} />
          </StudioProvider>
        </I18nProvider>,
      );
    };
    const agent = INITIAL_IDENTITIES.find((id) => id.address === 'codex-5.3@laptop')!;
    const html = profile(agent);
    expect(html.split(uuid)).toHaveLength(2);
    expect(html).toContain('>UUID</dt>');
    expect(html).toContain('>@codex-5.3@laptop</span>');
    expect(html).toContain('>#42<');
    expect(html).not.toContain(agent.originThreadTitle);
    expect(html).not.toContain('cds--tag');
    expect(html.match(/aria-label="编辑/g)).toHaveLength(4);
    expect(profile({ ...agent, canManage: false })).not.toContain('aria-label="编辑');
    expect(profile(INITIAL_IDENTITIES[0]!)).not.toContain('aria-label="编辑');
  });

  it('renders booting auth screen when App has no initialBootstrap without mounting workspace shell', () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain('cb-auth-screen');
    expect(html).toContain('data-studio-settled="false"');
    expect(html).not.toContain('cds--header');
  });

  it('renders the Carbon g100 header and g10 light dashboard in the app shell', () => {
    const html = renderToStaticMarkup(<App initialBootstrap={FULL_BOOTSTRAP} />);
    expect(html).toContain('cds--header');
    expect(html).toContain('cds--content');
    expect(html).toContain('Chobits');
    expect(html).toContain('Studio');
    expect(html).toContain('has-left-rail');
    expect(html).toContain('gl-left is-rail');
    expect(html).toMatch(/\bcds--g100\b/);
    expect(html).toMatch(/\bcds--g10\b/);
    expect(html).toContain('cb-central-2x-matrix');
    expect(html).toContain('cb-poster-new-thread-btn');
    expect(html).toContain('cb-site-console-black-btn');
    expect(html).toContain('cb-pane-edge-handle');
    expect(html).toContain('cb-fluid-batch-bar');
    expect(html).toContain('cb-2x-rebus-svg');
    expect(html).not.toContain('cb-home-hero-avatar');
  });

  it('renders Dashboards, Projects, Wiki, Settings, Right Workbench, and Editor panes cleanly', () => {
    const thread = INITIAL_THREADS[0]!;
    const project = INITIAL_PROJECTS[0]!;

    const html = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={FULL_BOOTSTRAP}>
            <ActivityDashboard />
            <ProjectDashboard />
            <GlobalWikiDashboard />
            <ProjectWikiPage />
            <UserSettingsPage />
            <ThreadInfoSidebar thread={thread} />
            <ThreadSecretsSidebar thread={thread} />
            <AgentRunsSidebar thread={thread} />
            <DevtoolsSidebar
              thread={thread}
              detailHeight={220}
              onDetailHeightChange={() => {}}
            />
            <ProjectSettings project={project} />
            <WikiTocSidebar project={project} />
            <StudioEditorPane thread={thread} />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );

    expect(html.length).toBeGreaterThan(2000);
    expect(html).toContain('cds--');
    expect(html).toContain('cb-central-cell--new-thread');
    expect(html).toContain('cb-central-cell--site-console');
    expect(html).toContain('cb-central-cell--approvals');
    expect(html).toContain('cb-central-cell--mentions');
    expect(html).toContain('cb-central-cell--recent');
    expect(html).toContain('cb-central-cell--projects');
    expect(html).toContain('cb-central-cell--agents');
    expect(html).toContain('cb-anim-feed-item');
    expect(html).toContain('cb-project-settings');
    expect(html).toContain(`data-project-danger-zone="${project.id}"`);
  });

  it('renders unified LeftSidebar with collapsible project folders, only new-thread row action, and Uncategorized folder', () => {
    const sidebarOnlyHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={FULL_BOOTSTRAP}>
            <LeftSidebar />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );

    expect(sidebarOnlyHtml).toContain('cb-folder-collapse-btn');
    expect(sidebarOnlyHtml).toContain('cb-folder-title-btn');
    expect(sidebarOnlyHtml).toContain('cb-project-icon');
    expect(sidebarOnlyHtml).toContain('cb-proj-color--blue');
    expect(sidebarOnlyHtml).toContain('data-project-folder-id="proj-axi"');
    expect(sidebarOnlyHtml).toContain('data-project-new-thread-btn="proj-axi"');
    expect(sidebarOnlyHtml).toContain(`data-project-folder-id="${UNCATEGORIZED_PROJECT_ID}"`);
    expect(sidebarOnlyHtml).not.toContain('data-project-customize-icon-btn');
    expect(sidebarOnlyHtml).not.toContain('data-project-rename-btn');
    expect(sidebarOnlyHtml).not.toContain('cb-vdir-rename-form');
    expect(sidebarOnlyHtml).not.toContain('data-vdir-id');
    expect(sidebarOnlyHtml).not.toContain('data-draft-id');
    expect(sidebarOnlyHtml).not.toContain('__drafts__');

    const pickerHtml = renderToStaticMarkup(
      <ProjectIconStylePicker
        dataPickerId="proj-axi"
        icon="cpu"
        color="blue"
        iconLabel="Icon"
        colorLabel="Color"
        defaultColorLabel="Default"
        onSelectIcon={() => {}}
        onSelectColor={() => {}}
      />,
    );
    expect(pickerHtml).toContain('data-project-style-picker="proj-axi"');
    expect(pickerHtml).toContain('data-project-icon-opt="cpu"');
    expect(pickerHtml).toContain('data-project-color-opt="blue"');
  });

  it('emits no Carbon feature-flag notices or IBM Products TagSet deprecation warnings across all pages', () => {
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

    const thread = INITIAL_THREADS[0]!;
    const project = INITIAL_PROJECTS[0]!;

    function ViewOverride({
      centerView,
      activeProjectId,
      children,
    }: {
      centerView: 'project' | 'wiki' | 'settings';
      activeProjectId?: string;
      children: React.ReactNode;
    }) {
      const ctx = useStudio();
      return (
        <StudioContext.Provider
          value={{
            ...ctx,
            centerView,
            ...(activeProjectId ? { activeProjectId } : {}),
          }}
        >
          {children}
        </StudioContext.Provider>
      );
    }

    renderToStaticMarkup(<App />);

    const pagesHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={FULL_BOOTSTRAP}>
            <ViewOverride centerView="project" activeProjectId={project.id}>
              <ProjectDashboard />
            </ViewOverride>
            <ViewOverride centerView="wiki">
              <GlobalWikiDashboard />
            </ViewOverride>
            <ViewOverride centerView="settings">
              <UserSettingsPage />
            </ViewOverride>
            <CronjobsPage />
            <StudioEditorPane thread={thread} />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );

    expect(pagesHtml).toContain('cb-page-header');
    expect(pagesHtml).toContain('user-settings-page');
    expect(pagesHtml).toContain('cronjobs-page');

    const infoMessages = infoSpy.mock.calls.map((args) => args.map(String).join(' '));
    const warnMessages = warnSpy.mock.calls.map((args) => args.map(String).join(' '));

    expect(infoMessages.filter((m) => m.includes('[@carbon/feature-flags]'))).toEqual([]);
    expect(
      warnMessages.filter(
        (m) => m.includes('Carbon for IBM Products (WARNING)') || m.includes('TagSet'),
      ),
    ).toEqual([]);
  });

  it('scopes SiteConsoleModal, InboxDashboard running agents, SpawnRequest cards, UserSettingsPage cleanup, and wakePlan isolation', () => {
    const runningThread: Thread = {
      ...INITIAL_THREADS[0]!,
      items: [
        ...INITIAL_THREADS[0]!.items,
        {
          type: 'run',
          id: 'run-live-test',
          runId: 'run-live-test',
          agent: 'codex-5.3@laptop',
          triggeredBySeq: 1,
          status: 'running',
          startedAt: '16:15:00',
          duration: '2s',
          summary: 'Running',
          events: [],
        },
      ],
    };
    const archivedAgent: Identity = {
      address: 'retired-bot@laptop',
      name: 'retired-bot',
      site: 'laptop',
      kind: 'agent',
      displayName: 'Retired Bot',
      role: 'Retired agent',
      harness: 'codex',
      model: 'gpt-5.3-codex',
      creator: 'alice@laptop',
      status: 'archived',
      archived: true,
      originThreadId: 'th-42',
      originThreadIid: 42,
    };
    const pendingSpawnHold: ExecutionGateHold = {
      id: 'hold-spawn-ui-1',
      wakeId: 'wake-spawn-ui-1',
      homeSite: 'laptop',
      threadId: 'th-42',
      triggerPostSeq: 1,
      targetMembershipId: '',
      targetAddress: 'auditor-ui@laptop~b4a50aba-f266-4397-8cb5-1ff366366405',
      requesterAddress: 'codex-5.3@laptop',
      authorizedInputHash: 'hash-ui-1',
      permissionCeiling: 'workspace-write',
      payloadPreview: 'Inspect auth handlers',
      attachmentPaths: [],
      revision: 0,
      reason: 'Need security review',
      status: 'pending',
      createdAt: '2026-12-25T10:00:00Z',
      resourceKind: 'spawn',
      reservationId: 'res-ui-1',
      spawnConfig: {
        workerAddress: 'codex-runner@laptop',
        harness: 'codex',
        targetSite: 'laptop',
        model: 'gpt-6.3-astra',
        reasoningEffort: 'high',
        sandboxMode: 'workspace-write',
        requestedName: 'auditor-ui',
        reason: 'Need security review',
      },
    };
    const decidedSpawnHold: ExecutionGateHold = {
      ...pendingSpawnHold,
      id: 'hold-spawn-ui-2',
      status: 'released',
      decidedBy: 'alice@laptop',
      decidedAt: '2026-12-25T10:01:00Z',
    };

    const customBootstrap = {
      ...FULL_BOOTSTRAP,
      identities: [...INITIAL_IDENTITIES, archivedAgent],
      threads: [runningThread, ...INITIAL_THREADS.slice(1)],
      executionHolds: [pendingSpawnHold],
    };

    function StateOverride({
      overrides,
      children,
    }: {
      overrides: Partial<React.ComponentProps<typeof StudioContext.Provider>['value']>;
      children: React.ReactNode;
    }) {
      const ctx = useStudio();
      return <StudioContext.Provider value={{ ...ctx, ...overrides }}>{children}</StudioContext.Provider>;
    }

    // 1. SiteConsoleModal omits Agents section completely while rendering Sites & Humans
    const dirHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={customBootstrap}>
            <StateOverride overrides={{ siteConsoleOpen: true }}>
              <SiteConsoleModal />
            </StateOverride>
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(dirHtml).toContain('陈艾丽');
    expect(dirHtml).not.toContain('智能体（模型-Harness 身份）');

    // 2. ActivityDashboard shows only running agents (codex-5.3), omits non-running (gemini-pro) & '+' spawn button, and directs spawn review into thread (no 1-click approve bypass)
    const dashHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={customBootstrap}>
            <ActivityDashboard />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    const agentsPane = dashHtml.slice(dashHtml.indexOf('id="home-agents-heading"'));
    expect(agentsPane).toContain('Codex 5.3');
    expect(agentsPane).toContain('Qwen Coder');
    expect(agentsPane).not.toContain('Gemini Pro');
    expect(agentsPane).not.toContain('Claude Opus');

    // 3. Unified ExecutionGateHoldCard for spawn hold pending + decided rendering
    const reqCardsHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={customBootstrap}>
            <ExecutionGateHoldCard hold={pendingSpawnHold} canDecide variant="thread" />
            <ExecutionGateHoldCard hold={decidedSpawnHold} canDecide variant="thread" />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(reqCardsHtml).toContain('Need security review');
    expect(reqCardsHtml).toContain('Inspect auth handlers');
    expect(reqCardsHtml).toContain('spawn');
    expect(reqCardsHtml).toContain('status-released is-decided');

    // 4. UserSettingsPage shows lifecycle cleanup actions and omits '+ Spawn agent'
    const settingsHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={customBootstrap}>
            <StateOverride overrides={{ centerView: 'settings', settingsSection: 'general' }}>
              <UserSettingsPage />
            </StateOverride>
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(settingsHtml).toContain('retired-bot');
    expect(settingsHtml).toContain('取消归档');
    expect(settingsHtml).toContain('清理全部已归档');
    expect(settingsHtml).not.toContain('新建智能体');

    // 5. computeWakePlan skips agents bound to another originThreadId
    const wake = computeWakePlan(
      INITIAL_THREADS[0]!,
      '@gemini-pro@eu-gpu @codex-5.3@laptop check',
      'alice@laptop',
      INITIAL_IDENTITIES,
    );
    expect(wake.agents.map((a) => a.address)).toEqual(['codex-5.3@laptop', 'claude-opus@idc']);
    expect(wake.agents.map((a) => a.address)).not.toContain('gemini-pro@eu-gpu');
  });
});
