import type { CSSProperties, JSX } from 'react';
import { StudioProvider } from './api/studioStore';
import { useStudio } from './api/studioContext';
import { I18nProvider, useI18n, useSliceT } from './i18n';
import { PANEL_MESSAGES } from './i18n/panelMessages';
import { ArchivedThreadsModal } from './components/ArchivedThreadsModal';
import { DirectoryModal } from './components/DirectoryModal';
import { IdentityPopover } from './components/IdentityPopover';
import { PanelResizeHandle } from './components/PanelResizeHandle';
import { InboxDashboard } from './features/dashboard/InboxDashboard';
import { StudioEditorPane } from './features/editor/StudioEditorPane';
import { NewProjectModal } from './features/modals/NewProjectModal';
import { NewThreadModal } from './features/modals/NewThreadModal';
import { GlobalWikiDashboard } from './features/projects/GlobalWikiDashboard';
import { ProjectDashboard } from './features/projects/ProjectDashboard';
import { ProjectWikiPage } from './features/projects/ProjectWikiPage';
import { UserSettingsPage } from './features/settings/UserSettingsPage';
import { AgentRunsSidebar } from './features/right-panel/AgentRunsSidebar';
import { DshDevtoolsSidebar } from './features/right-panel/DshDevtoolsSidebar';
import { ProjectMembersSidebar } from './features/right-panel/ProjectMembersSidebar';
import { RightRailSwitcher } from './features/right-panel/RightRailSwitcher';
import { ThreadInfoSidebar } from './features/right-panel/ThreadInfoSidebar';
import { WikiTocSidebar } from './features/right-panel/WikiTocSidebar';
import { Topbar } from './features/shell/Topbar';
import { LeftSidebar } from './features/sidebar/LeftSidebar';
import { WikiLeftSidebar } from './features/sidebar/WikiLeftSidebar';
import { Composer } from './features/thread/Composer';
import { ThreadHeader } from './features/thread/ThreadHeader';
import { ThreadSummaryBox } from './features/thread/ThreadSummaryBox';
import { ThreadTimeline } from './features/thread/ThreadTimeline';
import {
  computeEffectiveShellWidths,
  PANEL_SIZE_BOUNDS,
  usePanelSizes,
} from './lib/panelSizing';

function StudioShell(): JSX.Element {
  const {
    bootstrapSettled,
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
  const tp = useSliceT(PANEL_MESSAGES);
  const { sizes, viewportWidth, setPanelSize } = usePanelSizes();

  const activeProject = getProject(activeProjectId);
  const visibleThreads = getVisibleThreads();
  const matchedThread = threads.find(
    (t) => t.id === activeThreadId || String(t.iid) === activeThreadId,
  );
  const activeThread =
    matchedThread ?? (bootstrapSettled ? (visibleThreads[0] ?? threads[0]) : undefined);

  const isThreadView = centerView === 'thread' && Boolean(activeThread);
  const isProjectOverview = centerView === 'project' && Boolean(activeProject);
  const isProjectWikiView = centerView === 'project-wiki' && Boolean(activeProject);
  const hasRightPane =
    isProjectOverview || isProjectWikiView || (isThreadView && rightPanelOpen);
  const hasRightEditor = isThreadView && rightPanelOpen && rightPanelMode === 'editor';
  const hasRightDevtools = isThreadView && rightPanelOpen && rightPanelMode === 'devtools';
  const hasRightWide = hasRightEditor || hasRightDevtools;
  const hasEditorFiles = hasRightEditor && fileBrowserOpen;

  const { leftWidth, rightWidth } = computeEffectiveShellWidths(sizes, viewportWidth, {
    hasRightPane,
    isWideRight: hasRightWide,
    hasRail: isThreadView,
  });

  const leftBounds = PANEL_SIZE_BOUNDS.leftWidth;
  const rightSizeKey = hasRightWide ? 'rightWideWidth' : 'rightNarrowWidth';
  const rightBounds = PANEL_SIZE_BOUNDS[rightSizeKey];

  const leftResizeHandle = (
    <PanelResizeHandle
      orientation="vertical"
      edge="right"
      value={leftWidth}
      min={leftBounds.min}
      max={leftBounds.max}
      defaultValue={leftBounds.defaultValue}
      ariaLabel={tp('resizeLeftSidebarAria')}
      onChange={(next) => setPanelSize('leftWidth', next)}
    />
  );

  const rightResizeHandle = (
    <PanelResizeHandle
      orientation="vertical"
      edge="left"
      value={rightWidth}
      min={rightBounds.min}
      max={rightBounds.max}
      defaultValue={rightBounds.defaultValue}
      ariaLabel={tp('resizeRightSidebarAria')}
      onChange={(next) => setPanelSize(rightSizeKey, next)}
    />
  );

  const shellCls = [
    'gl-shell',
    hasRightPane ? 'has-right-pane' : '',
    isThreadView ? 'has-session-rail' : '',
    hasRightWide ? 'has-right-wide' : '',
    hasRightEditor ? 'has-right-editor' : '',
    hasRightDevtools ? 'has-right-devtools' : '',
    hasEditorFiles ? 'has-editor-files' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const shellStyle = {
    '--gl-left-width': `${leftWidth}px`,
    '--gl-right-width': `${rightWidth}px`,
  } as CSSProperties;

  return (
    <>
      <Topbar />
      <div
        className={shellCls}
        style={shellStyle}
        data-studio-settled={bootstrapSettled ? 'true' : 'false'}
      >
        {isProjectWikiView && activeProject ? (
          <WikiLeftSidebar project={activeProject} resizeHandle={leftResizeHandle} />
        ) : (
          <LeftSidebar resizeHandle={leftResizeHandle} />
        )}

        {centerView === 'dashboard' && <InboxDashboard />}
        {centerView === 'wiki' && <GlobalWikiDashboard />}
        {centerView === 'project' && <ProjectDashboard />}
        {centerView === 'project-wiki' && (
          <ProjectWikiPage
            splitPct={sizes.wikiSplitPct}
            onSplitPctChange={(next) => setPanelSize('wikiSplitPct', next)}
          />
        )}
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
            {rightResizeHandle}
            <div className="gl-right-scroll">
              <ProjectMembersSidebar project={activeProject} />
            </div>
          </aside>
        )}

        {hasRightPane && isProjectWikiView && activeProject && (
          <aside className="gl-right">
            {rightResizeHandle}
            <div className="gl-right-scroll">
              <WikiTocSidebar project={activeProject} />
            </div>
          </aside>
        )}

        {hasRightPane && isThreadView && activeThread && (
          <aside className="gl-right">
            {rightResizeHandle}
            {rightPanelMode === 'editor' ? (
              <StudioEditorPane
                thread={activeThread}
                fileBrowserWidth={sizes.fileBrowserWidth}
                rightPaneWidth={rightWidth}
                onFileBrowserWidthChange={(next) => setPanelSize('fileBrowserWidth', next)}
              />
            ) : rightPanelMode === 'devtools' ? (
              <DshDevtoolsSidebar
                thread={activeThread}
                detailHeight={sizes.devtoolsDetailHeight}
                onDetailHeightChange={(next) => setPanelSize('devtoolsDetailHeight', next)}
              />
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
      <ArchivedThreadsModal />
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
