import { useCallback, useEffect, useRef, useState } from 'react';
import type { CSSProperties, JSX } from 'react';
import {
  Button,
  Content,
  Form,
  GlobalTheme,
  IconButton,
  InlineNotification,
  Stack,
  TextInput,
  Tile,
} from '@carbon/react';
import { Close } from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { StudioProvider } from './api/studioStore';
import { useStudio } from './api/studioContext';
import { I18nProvider, useI18n, useSliceT } from './i18n';
import { PANEL_MESSAGES } from './i18n/panelMessages';
import { SHELL_MESSAGES } from './i18n/shellMessages';
import { ArchivedThreadsModal } from './components/ArchivedThreadsModal';
import { DirectoryModal } from './components/DirectoryModal';
import { IdentityPopover } from './components/IdentityPopover';
import { PanelResizeHandle } from './components/PanelResizeHandle';
import { InboxDashboard } from './features/dashboard/InboxDashboard';
import { CronjobsPage } from './features/cronjobs/CronjobsPage';
import { StudioEditorPane } from './features/editor/StudioEditorPane';
import { CronjobModal } from './features/modals/CronjobModal';
import { NewProjectModal } from './features/modals/NewProjectModal';
import { NewThreadModal } from './features/modals/NewThreadModal';
import { SpawnAgentModal } from './features/modals/SpawnAgentModal';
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
  isMobileViewport,
  PANEL_SIZE_BOUNDS,
  usePanelSizes,
} from './lib/panelSizing';
import { isUncategorizedProjectId } from './types/models';

function StudioShell(): JSX.Element {
  const {
    theme,
    bootstrapSettled,
    authState,
    completeOnboarding,
    centerView,
    activeProjectId,
    activeThreadId,
    threads,
    rightPanelOpen,
    rightPanelMode,
    threadFocusSeq,
    fileBrowserOpen,
    archivedThreadsOpen,
    directoryOpen,
    newThreadModalOpen,
    newProjectModalOpen,
    spawnAgentModalOpen,
    cronjobModalState,
    getProject,
    getVisibleThreads,
    toggleRightPanelMode,
  } = useStudio();

  const carbonTheme = theme === 'dark' ? 'g100' : 'white';
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);
  const { sizes, viewportWidth, setPanelSize } = usePanelSizes();
  const isMobile = isMobileViewport(viewportWidth);
  const [mobileNavOpen, setMobileNavOpen] = useState(false);
  const [mobileAuxRightOpen, setMobileAuxRightOpen] = useState(false);
  const [dashboardNavExpanded, setDashboardNavExpanded] = useState(false);

  const isUncategorizedOverview =
    centerView === 'project' && isUncategorizedProjectId(activeProjectId);
  const activeProject = isUncategorizedOverview ? null : getProject(activeProjectId);
  const visibleThreads = getVisibleThreads();
  const matchedThread = threads.find(
    (t) => t.id === activeThreadId || String(t.iid) === activeThreadId,
  );
  const activeThread =
    matchedThread ?? (bootstrapSettled ? (visibleThreads[0] ?? threads[0]) : undefined);

  const isThreadView = centerView === 'thread' && Boolean(activeThread);
  const isProjectOverview =
    centerView === 'project' && (Boolean(activeProject) || isUncategorizedOverview);
  const isProjectWikiView = centerView === 'project-wiki' && Boolean(activeProject);
  const hasAuxRightTarget =
    (centerView === 'project' && Boolean(activeProject)) ||
    (isProjectWikiView && Boolean(activeProject));
  const hasThreadRightOpen = isThreadView && Boolean(activeThread) && rightPanelOpen;
  const isMobileRightOpen = isThreadView
    ? hasThreadRightOpen
    : hasAuxRightTarget && mobileAuxRightOpen;
  const hasRightPane =
    hasThreadRightOpen || (hasAuxRightTarget && (!isMobile || mobileAuxRightOpen));
  const hasRightEditor = isThreadView && rightPanelOpen && rightPanelMode === 'editor';
  const hasRightDevtools = isThreadView && rightPanelOpen && rightPanelMode === 'devtools';
  const hasRightWide = hasRightEditor || hasRightDevtools;
  const hasEditorFiles = hasRightEditor && fileBrowserOpen;

  const closeMobilePanels = useCallback(() => {
    setMobileNavOpen(false);
    setMobileAuxRightOpen(false);
    if (isMobile && isThreadView && activeThread && rightPanelOpen) {
      toggleRightPanelMode(rightPanelMode, activeThread.id);
    }
  }, [activeThread, isMobile, isThreadView, rightPanelMode, rightPanelOpen, toggleRightPanelMode]);

  useEffect(() => {
    setMobileNavOpen(false);
    setMobileAuxRightOpen(false);
    setDashboardNavExpanded(false);
  }, [centerView, activeProjectId, activeThreadId]);

  const prevIsMobileRef = useRef(isMobile);
  useEffect(() => {
    const crossedToMobile = !prevIsMobileRef.current && isMobile;
    prevIsMobileRef.current = isMobile;
    if (!isMobile) {
      setMobileNavOpen(false);
      setMobileAuxRightOpen(false);
    } else if (crossedToMobile && isThreadView && activeThread && rightPanelOpen) {
      toggleRightPanelMode(rightPanelMode, activeThread.id);
    }
  }, [activeThread, isMobile, isThreadView, rightPanelMode, rightPanelOpen, toggleRightPanelMode]);

  useEffect(() => {
    if (isMobile && isMobileRightOpen) {
      setMobileNavOpen(false);
    }
  }, [isMobile, isMobileRightOpen]);

  useEffect(() => {
    if (
      isMobile &&
      (archivedThreadsOpen ||
        directoryOpen ||
        newThreadModalOpen ||
        newProjectModalOpen ||
        spawnAgentModalOpen ||
        cronjobModalState.open)
    ) {
      setMobileNavOpen(false);
    }
  }, [
    archivedThreadsOpen,
    cronjobModalState.open,
    directoryOpen,
    isMobile,
    newProjectModalOpen,
    newThreadModalOpen,
    spawnAgentModalOpen,
  ]);

  useEffect(() => {
    if (!isMobile || (!mobileNavOpen && !isMobileRightOpen)) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        closeMobilePanels();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [closeMobilePanels, isMobile, isMobileRightOpen, mobileNavOpen]);

  const isDashboardView = centerView === 'dashboard';
  const isLeftRail = !isMobile && isDashboardView && !dashboardNavExpanded;

  const { leftWidth, rightWidth } = computeEffectiveShellWidths(sizes, viewportWidth, {
    hasRightPane,
    isWideRight: hasRightWide,
    hasRail: isThreadView,
    isLeftRail,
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
    isLeftRail ? 'has-left-rail' : '',
    hasRightPane ? 'has-right-pane' : '',
    isThreadView ? 'has-session-rail' : '',
    hasRightWide ? 'has-right-wide' : '',
    hasRightEditor ? 'has-right-editor' : '',
    hasRightDevtools ? 'has-right-devtools' : '',
    hasEditorFiles ? 'has-editor-files' : '',
    isMobile && mobileNavOpen ? 'mobile-nav-open' : '',
    isMobile && isMobileRightOpen ? 'mobile-right-open' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const shellStyle = {
    '--gl-left-width': `${leftWidth}px`,
    '--gl-right-width': `${rightWidth}px`,
  } as CSSProperties;

  const mobileSheetTitle = isProjectOverview
    ? ts('topbarProjectMembersTitle')
    : isProjectWikiView
      ? ts('topbarWikiTocTitle')
      : rightPanelMode === 'editor'
        ? tp('tabStudioEditor')
        : rightPanelMode === 'devtools'
          ? tp('dtTitle')
          : rightPanelMode === 'runs'
            ? tp('tabAgentRuns')
            : tp('tabThreadInfo');

  const mobileSheetBar = isMobile ? (
    <div className="gl-mobile-sheet-bar">
      <span className="gl-mobile-sheet-title">{mobileSheetTitle}</span>
      <IconButton
        kind="ghost"
        size="sm"
        label={ts('topbarClosePanel')}
        onClick={closeMobilePanels}
      >
        <Close size={16} />
      </IconButton>
    </div>
  ) : null;

  const handleToggleMobileNav = () => {
    setMobileNavOpen((open) => {
      const next = !open;
      if (next) {
        setMobileAuxRightOpen(false);
        if (isThreadView && activeThread && rightPanelOpen) {
          toggleRightPanelMode(rightPanelMode, activeThread.id);
        }
      }
      return next;
    });
  };

  const [onboardHandle, setOnboardHandle] = useState('');
  const [onboardDisplay, setOnboardDisplay] = useState('');
  const [onboardError, setOnboardError] = useState<string | null>(null);
  const [onboardBusy, setOnboardBusy] = useState(false);

  const handleToggleMobileRight = () => {
    setMobileNavOpen(false);
    if (isThreadView && activeThread) {
      toggleRightPanelMode(rightPanelMode, activeThread.id);
    } else if (hasAuxRightTarget) {
      setMobileAuxRightOpen((open) => !open);
    }
  };

  if (authState.kind === 'unmapped') {
    return (
      <GlobalTheme theme={carbonTheme}>
        <div
          className="gl-auth-screen cb-auth-screen"
          data-studio-settled={bootstrapSettled ? 'true' : 'false'}
        >
          <Tile className="cb-auth-tile">
            <Form
              onSubmit={async (e) => {
                e.preventDefault();
                setOnboardError(null);
                setOnboardBusy(true);
                const err = await completeOnboarding(onboardHandle, onboardDisplay);
                setOnboardBusy(false);
                if (err) {
                  setOnboardError(err);
                }
              }}
            >
              <Stack gap={5}>
                <div>
                  <h1 className="cb-auth-heading">Complete Your Chobits Account</h1>
                  <p className="cb-auth-subtitle">
                    Choose a local handle for this site. Your identity is verified by your site
                    proxy
                    {authState.subject ? ` (${authState.subject})` : ''}.
                  </p>
                </div>

                <TextInput
                  id="chobits-onboard-handle"
                  labelText="Handle"
                  placeholder="alice"
                  required
                  value={onboardHandle}
                  onChange={(e) => setOnboardHandle(e.target.value)}
                />

                <TextInput
                  id="chobits-onboard-display"
                  labelText="Display Name"
                  placeholder="Alice"
                  value={onboardDisplay}
                  onChange={(e) => setOnboardDisplay(e.target.value)}
                />

                {onboardError && (
                  <InlineNotification
                    kind="error"
                    lowContrast
                    hideCloseButton
                    title="Error"
                    subtitle={onboardError}
                  />
                )}

                <Button type="submit" disabled={onboardBusy}>
                  {onboardBusy ? 'Creating account...' : 'Create account'}
                </Button>
              </Stack>
            </Form>
          </Tile>
        </div>
      </GlobalTheme>
    );
  }

  if (authState.kind === 'unauthorized') {
    return (
      <GlobalTheme theme={carbonTheme}>
        <div
          className="gl-auth-screen cb-auth-screen"
          data-studio-settled={bootstrapSettled ? 'true' : 'false'}
        >
          <Tile className="cb-auth-tile">
            <Stack gap={5}>
              <h1 className="cb-auth-heading">Sign in required</h1>
              <p className="cb-auth-subtitle">
                {authState.message || 'Authentication is required to access Chobits Studio.'}
              </p>
              <Button type="button" onClick={() => window.location.reload()}>
                Sign in / Reload
              </Button>
            </Stack>
          </Tile>
        </div>
      </GlobalTheme>
    );
  }

  return (
    <GlobalTheme theme={carbonTheme}>
      <Topbar
        mobileNavAvailable={isMobile}
        mobileNavOpen={isMobile && mobileNavOpen}
        onToggleMobileNav={handleToggleMobileNav}
        mobileRightAvailable={
          isMobile && ((isThreadView && Boolean(activeThread)) || hasAuxRightTarget)
        }
        mobileRightOpen={isMobile && isMobileRightOpen}
        onToggleMobileRight={handleToggleMobileRight}
      />
      <Content className="cb-shell-content">
        <div
          className={shellCls}
          style={shellStyle}
          data-studio-settled={bootstrapSettled ? 'true' : 'false'}
        >
          {isMobile && (mobileNavOpen || isMobileRightOpen) && (
            <div className="gl-mobile-backdrop" aria-hidden="true" onClick={closeMobilePanels} />
          )}
          {isProjectWikiView && activeProject ? (
            <WikiLeftSidebar project={activeProject} resizeHandle={leftResizeHandle} />
          ) : (
            <LeftSidebar
              collapsed={isLeftRail}
              onExpand={() => setDashboardNavExpanded(true)}
              onCollapse={
                isDashboardView && !isMobile && dashboardNavExpanded
                  ? () => setDashboardNavExpanded(false)
                  : undefined
              }
              resizeHandle={isLeftRail ? undefined : leftResizeHandle}
            />
          )}

          {centerView === 'dashboard' && <InboxDashboard />}
          {centerView === 'wiki' && <GlobalWikiDashboard />}
          {centerView === 'cronjobs' && <CronjobsPage />}
          {centerView === 'project' && <ProjectDashboard />}
          {centerView === 'project-wiki' && (
            <ProjectWikiPage
              splitPct={sizes.wikiSplitPct}
              onSplitPctChange={(next) => setPanelSize('wikiSplitPct', next)}
            />
          )}
          {centerView === 'settings' && <UserSettingsPage />}
          {centerView === 'thread' && (
            <div
              className={`gl-center${
                activeThread && threadFocusSeq !== null ? ' is-chain-page' : ''
              }`}
            >
              <div className={`gl-scroll${activeThread ? ' has-docked-composer' : ''}`}>
                <div className="gl-container">
                  {activeThread ? (
                    <>
                      {threadFocusSeq === null && (
                        <div className="cb-main-thread-chromes">
                          <ThreadHeader thread={activeThread} />
                          <ThreadSummaryBox thread={activeThread} />
                        </div>
                      )}
                      <ThreadTimeline thread={activeThread} />
                    </>
                  ) : (
                    <NoDataEmptyState
                      size="sm"
                      illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                      title={tc('emptySelectThread')}
                    />
                  )}
                </div>
              </div>
              {activeThread && <Composer thread={activeThread} />}
            </div>
          )}

          {hasRightPane && isProjectOverview && activeProject && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <div className="gl-right-scroll">
                <ProjectMembersSidebar project={activeProject} />
              </div>
            </aside>
          )}

          {hasRightPane && isProjectWikiView && activeProject && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <div className="gl-right-scroll">
                <WikiTocSidebar project={activeProject} />
              </div>
            </aside>
          )}

          {hasRightPane && isThreadView && activeThread && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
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
      </Content>

      <IdentityPopover />
      <DirectoryModal />
      <ArchivedThreadsModal />
      <NewThreadModal />
      <NewProjectModal />
      <SpawnAgentModal />
      <CronjobModal />
    </GlobalTheme>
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
