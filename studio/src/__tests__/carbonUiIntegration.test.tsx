import '../lib/carbonSetup';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';

vi.mock('../features/editor/MonacoSurface', () => ({
  listEditorLanguages: () => [{ id: 'typescript', name: 'TypeScript' }],
  MonacoSurface: () => <div data-surface="monaco-mock" />,
  MonacoCompareSurface: () => <div data-surface="monaco-compare-mock" />,
}));

import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import App from '../App';
import { InboxDashboard } from '../features/dashboard/InboxDashboard';
import { ProjectDashboard } from '../features/projects/ProjectDashboard';
import { GlobalWikiDashboard } from '../features/projects/GlobalWikiDashboard';
import { ProjectWikiPage } from '../features/projects/ProjectWikiPage';
import { UserSettingsPage } from '../features/settings/UserSettingsPage';
import { AgentRunsSidebar } from '../features/right-panel/AgentRunsSidebar';
import { DshDevtoolsSidebar } from '../features/right-panel/DshDevtoolsSidebar';
import { ThreadInfoSidebar } from '../features/right-panel/ThreadInfoSidebar';
import { ProjectMembersSidebar } from '../features/right-panel/ProjectMembersSidebar';
import { WikiTocSidebar } from '../features/right-panel/WikiTocSidebar';
import { StudioEditorPane } from '../features/editor/StudioEditorPane';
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
  it('renders App shell with Carbon g100 Header, Content, and White GlobalTheme', () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain('cds--header');
    expect(html).toContain('cds--content');
    expect(html).toContain('Chobits');
    expect(html).toContain('Studio');
  });

  it('renders Dashboards, Projects, Wiki, Settings, Right Workbench, and Editor panes cleanly', () => {
    const thread = INITIAL_THREADS[0]!;
    const project = INITIAL_PROJECTS[0]!;

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={FULL_BOOTSTRAP}>
          <InboxDashboard />
          <ProjectDashboard />
          <GlobalWikiDashboard />
          <ProjectWikiPage />
          <UserSettingsPage />
          <ThreadInfoSidebar thread={thread} />
          <AgentRunsSidebar thread={thread} />
          <DshDevtoolsSidebar
            thread={thread}
            detailHeight={220}
            onDetailHeightChange={() => {}}
          />
          <ProjectMembersSidebar project={project} />
          <WikiTocSidebar project={project} />
          <StudioEditorPane thread={thread} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html.length).toBeGreaterThan(2000);
    expect(html).toContain('cds--');
  });
});
