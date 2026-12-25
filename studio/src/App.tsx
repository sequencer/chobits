import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import type { CSSProperties, JSX } from 'react';
import {
  Button,
  Content,
  Form,
  GlobalTheme,
  InlineNotification,
  Loading,
  Stack,
  TextInput,
  Tile,
} from '@carbon/react';
import { Close } from '@carbon/icons-react';
import { StudioProvider } from './api/studioStore';
import { shallowEqual, useStudioActions, useStudioSelector } from './api/studioContext';
import { I18nProvider, useI18n, useSliceT } from './i18n';
import { PANEL_MESSAGES } from './i18n/panelMessages';
import { SHELL_MESSAGES } from './i18n/shellMessages';
import { FastIconButton as IconButton } from './components/FastCarbon';
import { PanelResizeHandle } from './components/PanelResizeHandle';
import { StudioFeatureFlags } from './components/StudioFeatureFlags';
import { InboxDashboard } from './features/dashboard/InboxDashboard';
import { Topbar } from './features/shell/Topbar';
import { LeftSidebar } from './features/sidebar/LeftSidebar';
import {
  computeEffectiveShellWidths,
  isMobileViewport,
  PANEL_SIZE_BOUNDS,
  usePanelSizes,
} from './lib/panelSizing';
import { isUncategorizedProjectId } from './types/models';

const LazyNoDataEmptyState = lazy(() =>
  import('./components/CarbonEmptyState').then((m) => ({ default: m.NoDataEmptyState })),
);
const ArchivedThreadsModal = lazy(() =>
  import('./components/ArchivedThreadsModal').then((m) => ({ default: m.ArchivedThreadsModal })),
);
const DirectoryModal = lazy(() =>
  import('./components/DirectoryModal').then((m) => ({ default: m.DirectoryModal })),
);
const IdentityPopover = lazy(() =>
  import('./components/IdentityPopover').then((m) => ({ default: m.IdentityPopover })),
);
const CronjobsPage = lazy(() =>
  import('./features/cronjobs/CronjobsPage').then((m) => ({ default: m.CronjobsPage })),
);
const StudioEditorPane = lazy(() =>
  import('./features/editor/StudioEditorPane').then((m) => ({ default: m.StudioEditorPane })),
);
const CronjobModal = lazy(() =>
  import('./features/modals/CronjobModal').then((m) => ({ default: m.CronjobModal })),
);
const NewProjectModal = lazy(() =>
  import('./features/modals/NewProjectModal').then((m) => ({ default: m.NewProjectModal })),
);
const NewThreadModal = lazy(() =>
  import('./features/modals/NewThreadModal').then((m) => ({ default: m.NewThreadModal })),
);
const SpawnAgentModal = lazy(() =>
  import('./features/modals/SpawnAgentModal').then((m) => ({ default: m.SpawnAgentModal })),
);
const GlobalWikiDashboard = lazy(() =>
  import('./features/projects/GlobalWikiDashboard').then((m) => ({ default: m.GlobalWikiDashboard })),
);
const ProjectDashboard = lazy(() =>
  import('./features/projects/ProjectDashboard').then((m) => ({ default: m.ProjectDashboard })),
);
const ProjectWikiPage = lazy(() =>
  import('./features/projects/ProjectWikiPage').then((m) => ({ default: m.ProjectWikiPage })),
);
const UserSettingsPage = lazy(() =>
  import('./features/settings/UserSettingsPage').then((m) => ({ default: m.UserSettingsPage })),
);
const AgentRunsSidebar = lazy(() =>
  import('./features/right-panel/AgentRunsSidebar').then((m) => ({ default: m.AgentRunsSidebar })),
);
const DevtoolsSidebar = lazy(() =>
  import('./features/right-panel/DevtoolsSidebar').then((m) => ({ default: m.DevtoolsSidebar })),
);
const ProjectMembersSidebar = lazy(() =>
  import('./features/right-panel/ProjectMembersSidebar').then((m) => ({ default: m.ProjectMembersSidebar })),
);
const RightRailSwitcher = lazy(() =>
  import('./features/right-panel/RightRailSwitcher').then((m) => ({ default: m.RightRailSwitcher })),
);
const ThreadInfoSidebar = lazy(() =>
  import('./features/right-panel/ThreadInfoSidebar').then((m) => ({ default: m.ThreadInfoSidebar })),
);
const WikiTocSidebar = lazy(() =>
  import('./features/right-panel/WikiTocSidebar').then((m) => ({ default: m.WikiTocSidebar })),
);
const WikiLeftSidebar = lazy(() =>
  import('./features/sidebar/WikiLeftSidebar').then((m) => ({ default: m.WikiLeftSidebar })),
);
const Composer = lazy(() =>
  import('./features/thread/Composer').then((m) => ({ default: m.Composer })),
);
const ThreadHeader = lazy(() =>
  import('./features/thread/ThreadHeader').then((m) => ({ default: m.ThreadHeader })),
);
const ThreadSummaryBox = lazy(() =>
  import('./features/thread/ThreadSummaryBox').then((m) => ({ default: m.ThreadSummaryBox })),
);
const ThreadTimeline = lazy(() =>
  import('./features/thread/ThreadTimeline').then((m) => ({ default: m.ThreadTimeline })),
);

function StudioShell(): JSX.Element {
  const {
    theme,
    bootstrapSettled,
    isOfflineBlocked,
    authState,
    centerView,
    activeProjectId,
    activeThreadId,
    activeProject,
    activeThread,
    rightPanelOpen,
    rightPanelMode,
    threadFocusSeq,
    fileBrowserOpen,
    identityPopoverOpen,
    archivedThreadsOpen,
    directoryOpen,
    newThreadModalOpen,
    newProjectModalOpen,
    spawnAgentModalOpen,
    cronjobModalOpen,
  } = useStudioSelector((s) => {
    const isUncat = s.centerView === 'project' && isUncategorizedProjectId(s.activeProjectId);
    const proj = isUncat ? null : s.getProject(s.activeProjectId);
    const matched = s.threads.find(
      (t) => t.id === s.activeThreadId || String(t.iid) === s.activeThreadId,
    );
    const visible = matched || !s.bootstrapSettled ? null : s.getVisibleThreads();
    const thread = matched ?? (s.bootstrapSettled ? (visible?.[0] ?? s.threads[0]) : undefined);
    return {
      theme: s.theme,
      bootstrapSettled: s.bootstrapSettled,
      isOfflineBlocked: s.isOfflineBlocked,
      authState: s.authState,
      centerView: s.centerView,
      activeProjectId: s.activeProjectId,
      activeThreadId: s.activeThreadId,
      activeProject: proj,
      activeThread: thread,
      rightPanelOpen: s.rightPanelOpen,
      rightPanelMode: s.rightPanelMode,
      threadFocusSeq: s.threadFocusSeq,
      fileBrowserOpen: s.fileBrowserOpen,
      identityPopoverOpen: s.identityPopover !== null,
      archivedThreadsOpen: s.archivedThreadsOpen,
      directoryOpen: s.directoryOpen,
      newThreadModalOpen: s.newThreadModalOpen,
      newProjectModalOpen: s.newProjectModalOpen,
      spawnAgentModalOpen: s.spawnAgentModalOpen,
      cronjobModalOpen: s.cronjobModalState.open,
    };
  }, shallowEqual);
  const { completeOnboarding, toggleRightPanelMode } = useStudioActions();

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
  const isThreadView = centerView === 'thread' && Boolean(activeThread);
  const isProjectOverview =
    centerView === 'project' && (Boolean(activeProject) || isUncategorizedOverview);
  const isProjectWikiView = centerView === 'project-wiki' && Boolean(activeProject);
  const hasAuxRightTarget = (centerView === 'project' || isProjectWikiView) && Boolean(activeProject);
  const hasThreadRightOpen = isThreadView && Boolean(activeThread) && rightPanelOpen;
  const isMobileRightOpen = isThreadView ? hasThreadRightOpen : hasAuxRightTarget && mobileAuxRightOpen;
  const hasRightPane = hasThreadRightOpen || (hasAuxRightTarget && (!isMobile || mobileAuxRightOpen));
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
    if (isMobile && isMobileRightOpen) setMobileNavOpen(false);
  }, [isMobile, isMobileRightOpen]);

  useEffect(() => {
    if (
      isMobile &&
      (archivedThreadsOpen ||
        directoryOpen ||
        newThreadModalOpen ||
        newProjectModalOpen ||
        spawnAgentModalOpen ||
        cronjobModalOpen)
    ) {
      setMobileNavOpen(false);
    }
  }, [
    archivedThreadsOpen,
    cronjobModalOpen,
    directoryOpen,
    isMobile,
    newProjectModalOpen,
    newThreadModalOpen,
    spawnAgentModalOpen,
  ]);

  useEffect(() => {
    if (!isMobile || (!mobileNavOpen && !isMobileRightOpen)) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeMobilePanels();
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
      <IconButton kind="ghost" size="sm" label={ts('topbarClosePanel')} onClick={closeMobilePanels}>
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
        <div className="gl-auth-screen cb-auth-screen" data-studio-settled={bootstrapSettled ? 'true' : 'false'}>
          <Tile className="cb-auth-tile">
            <Form
              onSubmit={async (e) => {
                e.preventDefault();
                setOnboardError(null);
                setOnboardBusy(true);
                const err = await completeOnboarding(onboardHandle, onboardDisplay);
                setOnboardBusy(false);
                if (err) setOnboardError(err);
              }}
            >
              <Stack gap={5}>
                <div>
                  <h1 className="cb-auth-heading">Complete Your Chobits Account</h1>
                  <p className="cb-auth-subtitle">
                    Choose a local handle for this site. Your identity is verified by your site
                    proxy{authState.subject ? ` (${authState.subject})` : ''}.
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
                  <InlineNotification kind="error" lowContrast hideCloseButton title="Error" subtitle={onboardError} />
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
        <div className="gl-auth-screen cb-auth-screen" data-studio-settled={bootstrapSettled ? 'true' : 'false'}>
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

  const shellWrapperRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const el = shellWrapperRef.current;
    if (!el) return;
    if (isOfflineBlocked) el.setAttribute('inert', '');
    else el.removeAttribute('inert');
  }, [isOfflineBlocked]);

  return (
    <GlobalTheme theme={carbonTheme}>
      <div ref={shellWrapperRef} className={isOfflineBlocked ? 'cb-shell-blurred' : undefined}>
      <Topbar
        mobileNavAvailable={isMobile}
        mobileNavOpen={isMobile && mobileNavOpen}
        onToggleMobileNav={handleToggleMobileNav}
        mobileRightAvailable={isMobile && ((isThreadView && Boolean(activeThread)) || hasAuxRightTarget)}
        mobileRightOpen={isMobile && isMobileRightOpen}
        onToggleMobileRight={handleToggleMobileRight}
      />
      <Content className="cb-shell-content">
        <div className={shellCls} style={shellStyle} data-studio-settled={bootstrapSettled ? 'true' : 'false'}>
          {isMobile && (mobileNavOpen || isMobileRightOpen) && (
            <div className="gl-mobile-backdrop" aria-hidden="true" onClick={closeMobilePanels} />
          )}
          {isProjectWikiView && activeProject ? (
            <Suspense fallback={<aside className="gl-left cb-route-loading" aria-busy="true" />}>
              <WikiLeftSidebar project={activeProject} resizeHandle={leftResizeHandle} />
            </Suspense>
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
          {centerView !== 'dashboard' && (
            <Suspense fallback={<div className="gl-center cb-route-loading" aria-busy="true" />}>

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
                <div className={`gl-center${activeThread && threadFocusSeq !== null ? ' is-chain-page' : ''}`}>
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
                        <Suspense fallback={null}>
                          <LazyNoDataEmptyState
                            size="sm"
                            illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                            title={tc('emptySelectThread')}
                          />
                        </Suspense>
                      )}
                    </div>
                  </div>
                  {activeThread && <Composer thread={activeThread} />}
                </div>
              )}
            </Suspense>
          )}

          {hasRightPane && isProjectOverview && activeProject && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <div className="gl-right-scroll">
                <Suspense fallback={null}>
                  <ProjectMembersSidebar project={activeProject} />
                </Suspense>
              </div>
            </aside>
          )}

          {hasRightPane && isProjectWikiView && activeProject && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <div className="gl-right-scroll">
                <Suspense fallback={null}>
                  <WikiTocSidebar project={activeProject} />
                </Suspense>
              </div>
            </aside>
          )}

          {hasRightPane && isThreadView && activeThread && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <Suspense fallback={null}>
                {rightPanelMode === 'editor' ? (
                  <StudioEditorPane
                    thread={activeThread}
                    fileBrowserWidth={sizes.fileBrowserWidth}
                    rightPaneWidth={rightWidth}
                    onFileBrowserWidthChange={(next) => setPanelSize('fileBrowserWidth', next)}
                  />
                ) : rightPanelMode === 'devtools' ? (
                  <DevtoolsSidebar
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
              </Suspense>
            </aside>
          )}

          {isThreadView && activeThread && (
            <Suspense fallback={null}>
              <RightRailSwitcher thread={activeThread} />
            </Suspense>
          )}
        </div>
      </Content>

      <Suspense fallback={null}>
        {identityPopoverOpen && <IdentityPopover />}
        {directoryOpen && <DirectoryModal />}
        {archivedThreadsOpen && <ArchivedThreadsModal />}
        {newThreadModalOpen && <NewThreadModal />}
        {newProjectModalOpen && <NewProjectModal />}
        {spawnAgentModalOpen && <SpawnAgentModal />}
        {cronjobModalOpen && <CronjobModal />}
      </Suspense>
      </div>
      {isOfflineBlocked && (
        <div
          className="cb-offline-overlay"
          role="alertdialog"
          aria-modal="true"
          aria-live="assertive"
          aria-labelledby="cb-offline-title"
          aria-describedby="cb-offline-desc"
          data-testid="offline-blocking-overlay"
        >
          <div className="cb-offline-dialog">
            <Loading withOverlay={false} small={false} description={ts('offlineBlockingTitle')} />
            <h2 id="cb-offline-title" className="cb-offline-title">{ts('offlineBlockingTitle')}</h2>
            <p id="cb-offline-desc" className="cb-offline-desc">{ts('offlineBlockingDesc')}</p>
          </div>
        </div>
      )}
    </GlobalTheme>
  );
}

export default function App(): JSX.Element {
  return (
    <StudioFeatureFlags>
      <I18nProvider>
        <StudioProvider>
          <StudioShell />
        </StudioProvider>
      </I18nProvider>
    </StudioFeatureFlags>
  );
}
