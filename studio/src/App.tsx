import type { JSX } from 'react';
import { StudioProvider } from './api/studioStore';
import { useStudio } from './api/studioContext';
import { I18nProvider, useI18n } from './i18n';
import { DirectoryModal } from './components/DirectoryModal';
import { IdentityPopover } from './components/IdentityPopover';
import { InboxDashboard } from './features/dashboard/InboxDashboard';
import { StudioEditorPane } from './features/editor/StudioEditorPane';
import { NewProjectModal } from './features/modals/NewProjectModal';
import { NewThreadModal } from './features/modals/NewThreadModal';
import { GlobalWikiDashboard } from './features/projects/GlobalWikiDashboard';
import { ProjectDashboard } from './features/projects/ProjectDashboard';
import { ProjectWikiPage } from './features/projects/ProjectWikiPage';
import { UserSettingsPage } from './features/settings/UserSettingsPage';
import { ProjectMembersSidebar } from './features/right-panel/ProjectMembersSidebar';
import { RightRailSwitcher } from './features/right-panel/RightRailSwitcher';
import { AgentRunsSidebar } from './features/right-panel/AgentRunsSidebar';
import { ThreadInfoSidebar } from './features/right-panel/ThreadInfoSidebar';
import { WikiTocSidebar } from './features/right-panel/WikiTocSidebar';
import { Topbar } from './features/shell/Topbar';
import { LeftSidebar } from './features/sidebar/LeftSidebar';
import { WikiLeftSidebar } from './features/sidebar/WikiLeftSidebar';
import { Composer } from './features/thread/Composer';
import { ThreadHeader } from './features/thread/ThreadHeader';
import { ThreadSummaryBox } from './features/thread/ThreadSummaryBox';
import { ThreadTimeline } from './features/thread/ThreadTimeline';

function StudioShell(): JSX.Element {
  const {
    centerView,
    activeProjectId,
    activeThreadId,
    threads,
    rightPanelOpen,
    rightPanelMode,
    fileBrowserOpen,
    getProject,
    getVisibleThreads,
  } = useStudio();

  const { tc } = useI18n();
  const activeProject = getProject(activeProjectId);
  const visibleThreads = getVisibleThreads();
  const activeThread =
    threads.find((t) => t.id === activeThreadId) ?? visibleThreads[0] ?? threads[0];

  const isThreadView = centerView === 'thread' && Boolean(activeThread);
  const isProjectOverview = centerView === 'project' && Boolean(activeProject);
  const isProjectWikiView = centerView === 'project-wiki' && Boolean(activeProject);
  const hasRightPane =
    isProjectOverview || isProjectWikiView || (isThreadView && rightPanelOpen);
  const hasRightEditor = isThreadView && rightPanelOpen && rightPanelMode === 'editor';
  const hasEditorFiles = hasRightEditor && fileBrowserOpen;

  const shellCls = [
    'gl-shell',
    hasRightPane ? 'has-right-pane' : '',
    isThreadView ? 'has-session-rail' : '',
    hasRightEditor ? 'has-right-editor' : '',
    hasEditorFiles ? 'has-editor-files' : '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <>
      <Topbar />
      <div className={shellCls}>
        {isProjectWikiView && activeProject ? (
          <WikiLeftSidebar project={activeProject} />
        ) : (
          <LeftSidebar />
        )}

        {centerView === 'dashboard' && <InboxDashboard />}
        {centerView === 'wiki' && <GlobalWikiDashboard />}
        {centerView === 'project' && <ProjectDashboard />}
        {centerView === 'project-wiki' && <ProjectWikiPage />}
        {centerView === 'settings' && <UserSettingsPage />}
        {centerView === 'thread' && (
          <main className="gl-center">
            <div className="gl-scroll">
              <div className="gl-container">
                {activeThread ? (
                  <>
                    <ThreadHeader thread={activeThread} />
                    <ThreadSummaryBox thread={activeThread} />
                    <ThreadTimeline thread={activeThread} />
                    <Composer thread={activeThread} />
                  </>
                ) : (
                  <div className="gl-dash-empty">{tc('emptySelectThread')}</div>
                )}
              </div>
            </div>
          </main>
        )}

        {hasRightPane && isProjectOverview && activeProject && (
          <aside className="gl-right">
            <div className="gl-right-scroll">
              <ProjectMembersSidebar project={activeProject} />
            </div>
          </aside>
        )}

        {hasRightPane && isProjectWikiView && activeProject && (
          <aside className="gl-right">
            <div className="gl-right-scroll">
              <WikiTocSidebar project={activeProject} />
            </div>
          </aside>
        )}

        {hasRightPane && isThreadView && activeThread && (
          <aside className="gl-right">
            {rightPanelMode === 'editor' ? (
              <StudioEditorPane thread={activeThread} />
            ) : rightPanelMode === 'runs' ? (
              <div className="gl-right-scroll">
                <AgentRunsSidebar thread={activeThread} />
              </div>
            ) : (
              <div className="gl-right-scroll">
                <ThreadInfoSidebar thread={activeThread} />
              </div>
            )}
          </aside>
        )}

        {isThreadView && activeThread && <RightRailSwitcher thread={activeThread} />}
      </div>

      <IdentityPopover />
      <DirectoryModal />
      <NewThreadModal />
      <NewProjectModal />
    </>
  );
}

export default function App(): JSX.Element {
  return (
    <I18nProvider>
      <StudioProvider>
        <StudioShell />
      </StudioProvider>
    </I18nProvider>
  );
}
