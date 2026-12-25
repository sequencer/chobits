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
import { StudioFeatureFlags } from '../components/StudioFeatureFlags';
import { CronjobsPage } from '../features/cronjobs/CronjobsPage';
import { I18nProvider } from '../i18n';
import App from '../App';
import { InboxDashboard } from '../features/dashboard/InboxDashboard';
import { ProjectDashboard } from '../features/projects/ProjectDashboard';
import { GlobalWikiDashboard } from '../features/projects/GlobalWikiDashboard';
import { ProjectWikiPage } from '../features/projects/ProjectWikiPage';
import { UserSettingsPage } from '../features/settings/UserSettingsPage';
import { AgentRunsSidebar } from '../features/right-panel/AgentRunsSidebar';
import { DevtoolsSidebar } from '../features/right-panel/DevtoolsSidebar';
import { ThreadInfoSidebar } from '../features/right-panel/ThreadInfoSidebar';
import { ProjectMembersSidebar } from '../features/right-panel/ProjectMembersSidebar';
import { WikiTocSidebar } from '../features/right-panel/WikiTocSidebar';
import { StudioEditorPane } from '../features/editor/StudioEditorPane';
import { ProjectIconStylePicker } from '../components/ProjectIcon';
import { LeftSidebar } from '../features/sidebar/LeftSidebar';
import { UNCATEGORIZED_PROJECT_ID } from '../types/models';
import {
  INITIAL_IDENTITIES,
  INITIAL_MAIL_HOLDS,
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
  mailHolds: INITIAL_MAIL_HOLDS,
};

describe('Carbon UI full-stack SSR smoke suite', () => {
  it('renders booting auth screen when App has no initialBootstrap without mounting workspace shell', () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain('cb-auth-screen');
    expect(html).toContain('data-studio-settled="false"');
    expect(html).not.toContain('cds--header');
  });

  it('renders App shell with Carbon g100 Header, Content, and White GlobalTheme', () => {
    const html = renderToStaticMarkup(<App initialBootstrap={FULL_BOOTSTRAP} />);
    expect(html).toContain('cds--header');
    expect(html).toContain('cds--content');
    expect(html).toContain('Chobits');
    expect(html).toContain('Studio');
    expect(html).toContain('has-left-rail');
    expect(html).toContain('gl-left is-rail');
    expect(html).toContain('cds--g10');
    expect(html).toContain('cb-central-2x-matrix');
    expect(html).toContain('cb-poster-new-thread-btn');
    expect(html).toContain('cb-directory-black-btn');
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
            <InboxDashboard />
            <ProjectDashboard />
            <GlobalWikiDashboard />
            <ProjectWikiPage />
            <UserSettingsPage />
            <ThreadInfoSidebar thread={thread} />
            <AgentRunsSidebar thread={thread} />
            <DevtoolsSidebar
              thread={thread}
              detailHeight={220}
              onDetailHeightChange={() => {}}
            />
            <ProjectMembersSidebar project={project} />
            <WikiTocSidebar project={project} />
            <StudioEditorPane thread={thread} />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );

    expect(html.length).toBeGreaterThan(2000);
    expect(html).toContain('cds--');
    expect(html).toContain('cb-central-cell--new-thread');
    expect(html).toContain('cb-central-cell--directory');
    expect(html).toContain('cb-central-cell--approvals');
    expect(html).toContain('cb-central-cell--mentions');
    expect(html).toContain('cb-central-cell--recent');
    expect(html).toContain('cb-central-cell--projects');
    expect(html).toContain('cb-central-cell--agents');
    expect(html).toContain('cb-anim-feed-item');
    expect(html).toContain(`data-project-customize-icon-btn="${project.id}"`);
    expect(html).toContain(`data-project-rename-btn="${project.id}"`);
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
});
