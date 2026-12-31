import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { ThreadNavigation } from './features/thread/ThreadTimeline';
import type { CSSProperties, JSX } from 'react';
import {
  Content,
  GlobalTheme,
  Loading,
  ToastNotification,
} from '@carbon/react';
import { Close } from '@carbon/icons-react';
import { previewThreadIds, PreviewSessions, useSessions } from './features/preview/PreviewSessions';
import { StopPreviews } from './features/preview/StopPreviews';
import { previewApi, type StudioBootstrapResponse } from './api/httpClient';
import { initStudioMediaStreaming } from './api/mediaStreaming';
import { SessionProvider, useSession } from './api/sessionStore';
import { StudioProvider } from './api/studioStore';
import { shallowEqual, useStudioActions, useStudioSelector } from './api/studioContext';
import { useStudioDom } from './api/studioDomContext';
import { AppErrorBoundary, ScopedErrorBoundary } from './components/AppErrorBoundary';
import { BootScreen, OnboardingScreen, UnauthorizedScreen } from './features/auth/AuthScreens';
import { STORE_MESSAGES } from './i18n/storeMessages';
import { I18nProvider, useI18n, useSliceT } from './i18n';
import { PANEL_MESSAGES } from './i18n/panelMessages';
import { SHELL_MESSAGES } from './i18n/shellMessages';
import { FastIconButton as IconButton } from './components/FastCarbon';
import { PanelResizeHandle } from './components/PanelResizeHandle';
import { StudioFeatureFlags } from './components/StudioFeatureFlags';
import { ActivityDashboard } from './features/dashboard/ActivityDashboard';
import { Topbar } from './features/shell/Topbar';
import { BrowserNotifications } from './features/shell/BrowserNotifications';
import { LeftSidebar } from './features/sidebar/LeftSidebar';
import {
  computeEffectiveShellWidths,
  getSessionRailWidth,
  isMobileViewport,
  isPhoneViewport,
  PANEL_SIZE_BOUNDS,
  usePanelSizes,
  useVisualViewportSync,
} from './lib/panelSizing';
import { scrollElementToTop } from './lib/programmaticScroll';
import { isUncategorizedProjectId } from './types/models';

const LazyNoDataEmptyState = lazy(() =>
  import('./components/CarbonEmptyState').then((m) => ({ default: m.NoDataEmptyState })),
);
const SiteConsoleModal = lazy(() =>
  import('./components/SiteConsoleModal').then((m) => ({ default: m.SiteConsoleModal })),
);
const IdentityPopover = lazy(() =>
  import('./components/IdentityPopover').then((m) => ({ default: m.IdentityPopover })),
);
const CronjobsPage = lazy(() =>
  import('./features/cronjobs/CronjobsPage').then((m) => ({ default: m.CronjobsPage })),
);
const PreviewPane = lazy(() => import('./features/preview/PreviewPane'));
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
const GitSidebar = lazy(() =>
  import('./features/right-panel/GitSidebar').then((m) => ({ default: m.GitSidebar })),
);
const DevtoolsSidebar = lazy(() =>
  import('./features/right-panel/DevtoolsSidebar').then((m) => ({ default: m.DevtoolsSidebar })),
);
const RightRailSwitcher = lazy(() =>
  import('./features/right-panel/RightRailSwitcher').then((m) => ({ default: m.RightRailSwitcher })),
);
const ThreadInfoSidebar = lazy(() =>
  import('./features/right-panel/ThreadInfoSidebar').then((m) => ({ default: m.ThreadInfoSidebar })),
);
const ThreadSecretsSidebar = lazy(() =>
  import('./features/right-panel/ThreadSecretsSidebar').then((m) => ({ default: m.ThreadSecretsSidebar })),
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
const ThreadNotices = lazy(() =>
  import('./features/thread/ThreadNotices').then((m) => ({ default: m.ThreadNotices })),
);
const ThreadSummaryBox = lazy(() =>
  import('./features/thread/ThreadSummaryBox').then((m) => ({ default: m.ThreadSummaryBox })),
);
const ThreadTimeline = lazy(() =>
  import('./features/thread/ThreadTimeline').then((m) => ({ default: m.ThreadTimeline })),
);

function StudioWorkspaceShell(): JSX.Element {
  // AuthGate remounts this shell for each authenticated session.
  useLayoutEffect(initStudioMediaStreaming, []);

  const {
    theme,
    bootstrapSettled,
    isOfflineBlocked,
    actionError,
    actionErrors,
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
    siteConsoleOpen,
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
      actionError: s.actionError,
      actionErrors: s.actionErrors ?? [],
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
      siteConsoleOpen: s.siteConsoleOpen,
      newThreadModalOpen: s.newThreadModalOpen,
      newProjectModalOpen: s.newProjectModalOpen,
      spawnAgentModalOpen: s.spawnAgentModalOpen,
      cronjobModalOpen: s.cronjobModalState.open,
    };
  }, shallowEqual);
  const {
    dismissActionError,
    toggleRightPanelMode, closeRightPanel,
    setIdentityPopover,
    setSiteConsoleOpen,
    closeNewThreadModal,
    setNewProjectModalOpen,
    closeSpawnAgentModal,
    closeCronjobModal,
  } = useStudioActions();
  const { scrollContainerRef, registerCenterContainer, registerScrollContainer } = useStudioDom();

  const carbonTheme = theme === 'dark' ? 'g100' : 'g10';
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);
  const tStoreSlice = useSliceT(STORE_MESSAGES);
  useVisualViewportSync();
  const { sizes, viewportWidth, setPanelSize } = usePanelSizes();
  const isMobile = isMobileViewport(viewportWidth);
  const isPhone = isPhoneViewport(viewportWidth);
  const [panel, setPanel] = useState<{
    kind: 'navigation' | 'wiki-toc' | 'dashboard';
    coveredMode?: typeof rightPanelMode;
    view: typeof centerView;
    project: typeof activeProjectId;
    thread: string;
  } | null>(null);
  const panelRoute = { view: centerView, project: activeProjectId, thread: activeThreadId };

  const isThreadView = centerView === 'thread' && Boolean(activeThread);
  const isProjectWikiView = centerView === 'project-wiki' && Boolean(activeProject);
  const mobileNavOpen = panel?.kind === 'navigation';
  const hasThreadRightOpen = isThreadView && rightPanelOpen && !mobileNavOpen;
  const modalOpen = siteConsoleOpen || newThreadModalOpen || newProjectModalOpen || spawnAgentModalOpen || cronjobModalOpen;
  // Discard transient panels when their route or available space changes.
  if (panel && (
    panel.view !== centerView || panel.project !== activeProjectId || panel.thread !== activeThreadId ||
    (panel.kind === 'dashboard' ? isMobile : !isMobile) ||
    (panel.kind === 'navigation' && (modalOpen || (rightPanelOpen && isThreadView && panel.coveredMode !== rightPanelMode)))
  )) {
    setPanel(null);
  }
  const mobileAuxRightOpen = panel?.kind === 'wiki-toc';
  const dashboardNavExpanded = panel?.kind === 'dashboard';
  const isMobileRightOpen = isThreadView ? hasThreadRightOpen : isProjectWikiView && mobileAuxRightOpen;
  const hasRightPane = hasThreadRightOpen || (isProjectWikiView && (!isMobile || mobileAuxRightOpen));
  const hasRightEditor = hasThreadRightOpen && rightPanelMode === 'editor';
  const hasRightDevtools = hasThreadRightOpen && rightPanelMode === 'devtools';
  const hasRightPreview = hasThreadRightOpen && rightPanelMode === 'preview';
  const hasRightWide = hasRightEditor || hasRightDevtools || hasRightPreview;
  const previewConfigured = useStudioSelector((s) => s.isLiveSession && s.previewsConfigured);
  const [previewAvailable, setPreviewAvailable] = useState(false);
  const [sessions] = useState(() => new PreviewSessions());
  const snapshot = useSessions(sessions);
  const { items, pending } = snapshot;
  const [closing, setClosing] = useState<{ id: string; mode: typeof rightPanelMode }>();
  const previewProject = useStudioSelector((s) => activeThread && s.getProject(activeThread.projectId)?.name);
  const previewThreads = useStudioSelector((s) => {
    if (!previewConfigured) return [];
    return previewThreadIds(snapshot, hasRightPreview ? activeThread?.id : undefined).filter((id) => {
      const thread = s.threads.find((t) => t.id === id);
      return thread && s.getThreadAccess(thread).canRead;
    });
  }, shallowEqual);
  useEffect(() => {
    if (bootstrapSettled && previewConfigured) sessions.retain((item) => previewThreads.includes(item.threadId));
  }, [sessions, previewThreads, items, bootstrapSettled, previewConfigured]);

  const togglePanel = useCallback((mode: typeof rightPanelMode) => {
    if (!activeThread) return;
    const id = activeThread.id;
    if (rightPanelOpen && rightPanelMode === mode && (pending === id || items.some((s) => s.threadId === id))) {
      setClosing({ id, mode });
      return;
    }
    toggleRightPanelMode(mode, id);
  }, [activeThread, rightPanelOpen, rightPanelMode, items, pending, toggleRightPanelMode]);
  useEffect(() => {
    if (!previewConfigured || !isThreadView) return;
    const controller = new AbortController();
    void previewApi.catalog(controller.signal).then(({ plugins }) => {
      if (!controller.signal.aborted) setPreviewAvailable(plugins.some((p) => p.enabled));
    }).catch(() => { if (!controller.signal.aborted) setPreviewAvailable(false); });
    return () => controller.abort();
  }, [previewConfigured, isThreadView]);
  const hasEditorFiles = hasRightEditor && fileBrowserOpen;

  const closeMobilePanels = useCallback(() => {
    setPanel(null);
    if (isMobile && hasThreadRightOpen && activeThread) {
      void togglePanel(rightPanelMode);
    }
  }, [activeThread, hasThreadRightOpen, isMobile, rightPanelMode, togglePanel]);

  const prevIsMobileRef = useRef(isMobile);
  useEffect(() => {
    const crossedToMobile = !prevIsMobileRef.current && isMobile;
    prevIsMobileRef.current = isMobile;
    if (crossedToMobile && isThreadView && activeThread && rightPanelOpen) {
      closeRightPanel(activeThread.id, rightPanelMode);
    }
  }, [activeThread, isMobile, isThreadView, rightPanelMode, rightPanelOpen, closeRightPanel]);

  useEffect(() => {
    if (!isMobile || (!mobileNavOpen && !isMobileRightOpen)) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (event.target instanceof Element && event.target.closest('[aria-modal="true"]')) return;
      closeMobilePanels();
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
  const railWidth = getSessionRailWidth(viewportWidth);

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
    isPhone ? 'is-phone' : '',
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
    '--rail-width': `${railWidth}px`,
  } as CSSProperties;

  const mobileSheetTitle = isProjectWikiView
    ? ts('topbarWikiTocTitle')
    : hasRightPreview ? tp('tabPreview')
    : rightPanelMode === 'git'
      ? tp('tabGit')
      : rightPanelMode === 'editor'
      ? tp('tabStudioEditor')
      : rightPanelMode === 'devtools'
        ? tp('dtTitle')
        : rightPanelMode === 'runs'
          ? tp('tabAgentRuns')
          : rightPanelMode === 'secrets'
            ? tp('tabThreadSecrets')
            : tp('tabThreadInfo');

  const mobileSheetBar = isMobile ? (
    <div className="gl-mobile-sheet-bar">
      <span className="gl-mobile-sheet-title">{mobileSheetTitle}</span>
      <div className="gl-mobile-sheet-bar-actions">
        <IconButton kind="ghost" size="sm" label={ts('topbarClosePanel')} onClick={closeMobilePanels}>
          <Close size={16} />
        </IconButton>
      </div>
    </div>
  ) : null;

  const handleToggleMobileNav = () => {
    // Cover the panel temporarily without closing the thread's live preview.
    setPanel(mobileNavOpen ? null : {
      ...panelRoute, kind: 'navigation', coveredMode: hasThreadRightOpen ? rightPanelMode : undefined,
    });
  };

  const handleToggleMobileWikiToc = () => {
    if (!isProjectWikiView) return;
    setPanel(mobileAuxRightOpen ? null : { ...panelRoute, kind: 'wiki-toc' });
  };

  const [threadNavigation, setThreadNavigation] = useState<ThreadNavigation | null>(null);
  const leftScrollRef = useRef<HTMLDivElement | null>(null);
  const rightScrollRef = useRef<HTMLDivElement | null>(null);

  const handleScrollToTop = useCallback(() => {
    const scroller: HTMLElement | null =
      isMobile && mobileNavOpen
        ? leftScrollRef.current
        : isMobile && isMobileRightOpen
          ? rightScrollRef.current
          : scrollContainerRef.current;
    if (scroller?.isConnected) scrollElementToTop(scroller);
  }, [isMobile, isMobileRightOpen, mobileNavOpen, scrollContainerRef]);

  const shellWrapperRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const el = shellWrapperRef.current;
    if (!el) return;
    if (isOfflineBlocked) el.setAttribute('inert', '');
    else el.removeAttribute('inert');
  }, [isOfflineBlocked]);

  const visibleErrors = actionErrors.length > 0 ? actionErrors : actionError ? [actionError] : [];

  return (
    <GlobalTheme theme={carbonTheme}>
      <div ref={shellWrapperRef} className={isOfflineBlocked ? 'cb-shell-frame cb-shell-blurred' : 'cb-shell-frame'}>
      <Topbar
        threadTitle={isThreadView ? activeThread?.title : undefined}
        mobileNavAvailable={isMobile}
        mobileNavOpen={isMobile && mobileNavOpen}
        onToggleMobileNav={handleToggleMobileNav}
        mobileRightAvailable={isMobile && isProjectWikiView}
        mobileRightOpen={isMobile && isMobileRightOpen}
        onToggleMobileRight={handleToggleMobileWikiToc}
        onScrollToTop={handleScrollToTop}
      />
      <Content className="cb-shell-content">
        <div className={shellCls} style={shellStyle} data-studio-settled={bootstrapSettled ? 'true' : 'false'}>
          {isMobile && (mobileNavOpen || isMobileRightOpen) && (
            <div className="gl-mobile-backdrop" aria-hidden="true" onClick={closeMobilePanels} />
          )}
          {isProjectWikiView && activeProject ? (
            <ScopedErrorBoundary className="gl-left" resetKey={activeProject.id}>
              <Suspense fallback={<aside className="gl-left cb-route-loading" aria-busy="true" />}>
                <WikiLeftSidebar project={activeProject} resizeHandle={leftResizeHandle} scrollRef={leftScrollRef} />
              </Suspense>
            </ScopedErrorBoundary>
          ) : (
            <LeftSidebar
              collapsed={isLeftRail}
              onNavigate={mobileNavOpen ? closeMobilePanels : undefined}
              onExpand={() => setPanel({ ...panelRoute, kind: 'dashboard' })}
              onCollapse={
                isDashboardView && !isMobile && dashboardNavExpanded
                  ? () => setPanel(null)
                  : undefined
              }
              resizeHandle={isLeftRail ? undefined : leftResizeHandle}
              scrollRef={leftScrollRef}
            />
          )}

          {centerView === 'dashboard' && <ActivityDashboard />}
          {centerView !== 'dashboard' && (
            <ScopedErrorBoundary
              className="gl-center"
              resetKey={`${centerView}:${activeProjectId ?? ''}:${activeThreadId}`}
            >
              <Suspense fallback={<div className="gl-center cb-route-loading" aria-busy="true" />}>

              {centerView === 'wiki' && <GlobalWikiDashboard />}
              {centerView === 'cronjobs' && <CronjobsPage />}
              {centerView === 'project' && <ProjectDashboard key={activeProjectId} />}
              {centerView === 'project-wiki' && (
                <ProjectWikiPage
                  splitPct={sizes.wikiSplitPct}
                  onSplitPctChange={(next) => setPanelSize('wikiSplitPct', next)}
                />
              )}
              {centerView === 'settings' && <UserSettingsPage />}
              {centerView === 'thread' && (
                <div
                  ref={registerCenterContainer}
                  className={`gl-center${activeThread && threadFocusSeq !== null ? ' is-chain-page' : ''}`}
                >
                  <div
                    ref={registerScrollContainer}
                    className={`gl-scroll${activeThread ? ' has-docked-composer' : ''}`}
                  >
                    <div className="gl-container">
                      {activeThread ? (
                        <>
                          {threadFocusSeq === null && (
                            <div className="cb-main-thread-chromes">
                              <ThreadNotices thread={activeThread} />
                              <ThreadSummaryBox key={activeThread.id} thread={activeThread} />
                            </div>
                          )}
                          <ThreadTimeline thread={activeThread} navigationRef={setThreadNavigation} />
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
                  {activeThread && <Composer key={activeThread.id} thread={activeThread} navigation={threadNavigation} />}
                </div>
              )}
              </Suspense>
            </ScopedErrorBoundary>
          )}

          {hasRightPane && isProjectWikiView && activeProject && (
            <aside className="gl-right">
              {rightResizeHandle}
              {mobileSheetBar}
              <div ref={rightScrollRef} className="gl-right-scroll">
                <ScopedErrorBoundary resetKey={`${activeProject.id}:wiki-toc`}>
                  <Suspense fallback={null}>
                    <WikiTocSidebar project={activeProject} />
                  </Suspense>
                </ScopedErrorBoundary>
              </div>
            </aside>
          )}

          {(hasThreadRightOpen || previewThreads.length > 0) && (
            <aside className="gl-right" hidden={!hasThreadRightOpen}>
              {hasThreadRightOpen && rightResizeHandle}
              {hasThreadRightOpen && mobileSheetBar}
              {previewThreads.map((id) => (
                <ScopedErrorBoundary key={id} resetKey={id}>
                  <Suspense fallback={null}>
                    <PreviewPane sessions={sessions} label={activeThread?.id === id
                      ? [previewProject, activeThread.title].filter(Boolean).join(' / ') : id} threadId={id} visible={hasRightPreview && activeThread?.id === id} />
                  </Suspense>
                </ScopedErrorBoundary>
              ))}
              {hasThreadRightOpen && activeThread && (
                <ScopedErrorBoundary
                  className="gl-right-scroll"
                  resetKey={`${activeThread.id}:${rightPanelMode}`}
                >
                  <Suspense fallback={null}>
                    {hasRightPreview && !previewConfigured && <div ref={rightScrollRef} className="gl-right-scroll">{tp('previewDisabled')}</div>}
                    {hasRightPreview ? null : rightPanelMode === 'editor' ? (
                      <StudioEditorPane
                        key={activeThread.id}
                        thread={activeThread}
                        compact={isMobile}
                        fileBrowserWidth={sizes.fileBrowserWidth}
                        rightPaneWidth={isMobile ? undefined : rightWidth}
                        onFileBrowserWidthChange={(next) => setPanelSize('fileBrowserWidth', next)}
                      />
                    ) : rightPanelMode === 'devtools' ? (
                      <DevtoolsSidebar
                        key={activeThread.id}
                        thread={activeThread}
                        detailHeight={sizes.devtoolsDetailHeight}
                        onDetailHeightChange={(next) => setPanelSize('devtoolsDetailHeight', next)}
                      />
                    ) : rightPanelMode === 'git' ? (
                      <div ref={rightScrollRef} className="gl-right-scroll">
                        <GitSidebar key={activeThread.id} thread={activeThread} />
                      </div>
                    ) : rightPanelMode === 'runs' ? (
                      <div ref={rightScrollRef} className="gl-right-scroll">
                        <AgentRunsSidebar thread={activeThread} />
                      </div>
                    ) : rightPanelMode === 'secrets' ? (
                      <div ref={rightScrollRef} className="gl-right-scroll">
                        <ThreadSecretsSidebar key={activeThread.id} thread={activeThread} />
                      </div>
                    ) : (
                      <div ref={rightScrollRef} className="gl-right-scroll">
                        <ThreadInfoSidebar key={activeThread.id} thread={activeThread} />
                      </div>
                    )}
                  </Suspense>
                </ScopedErrorBoundary>
              )}
            </aside>
          )}

          {isThreadView && activeThread && (
            <Suspense fallback={null}>
              <RightRailSwitcher onToggle={togglePanel} previewAvailable={previewAvailable} thread={activeThread} />
            </Suspense>
          )}
        </div>
      </Content>
      {closing && <StopPreviews sessions={sessions} targets={items.filter((s) => s.threadId === closing.id)}
        cancel={() => setClosing(undefined)} onStopped={() => closeRightPanel(closing.id, closing.mode)} />}

      <ScopedErrorBoundary
        className="cb-scoped-error-overlay"
        resetKey={`${identityPopoverOpen}:${siteConsoleOpen}:${newThreadModalOpen}:${newProjectModalOpen}:${spawnAgentModalOpen}:${cronjobModalOpen}`}
        onDismiss={() => {
          setIdentityPopover(null);
          setSiteConsoleOpen(false);
          closeNewThreadModal();
          setNewProjectModalOpen(false);
          closeSpawnAgentModal();
          closeCronjobModal();
        }}
      >
        <Suspense fallback={null}>
          {identityPopoverOpen && <IdentityPopover />}
          {siteConsoleOpen && <SiteConsoleModal />}
          {newThreadModalOpen && <NewThreadModal />}
          {newProjectModalOpen && <NewProjectModal />}
          {spawnAgentModalOpen && <SpawnAgentModal />}
          {cronjobModalOpen && <CronjobModal />}
        </Suspense>
      </ScopedErrorBoundary>
      </div>
      {visibleErrors.length > 0 && !isOfflineBlocked && (
        <div className="cb-action-toast" data-testid="action-error-toast">
          {visibleErrors.map((err) => (
            <ToastNotification
              key={err.id}
              kind="error"
              role="alert"
              lowContrast
              title={tStoreSlice('actionErrorTitle')}
              subtitle={err.message}
              onCloseButtonClick={() => dismissActionError(err.id)}
            />
          ))}
        </div>
      )}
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

export function AuthGate(): JSX.Element {
  const { state, retryBootstrap, completeOnboarding, switchSession } = useSession();

  switch (state.kind) {
    case 'booting':
      return (
        <BootScreen
          reconnecting={state.reconnecting}
          errorMessage={state.errorMessage}
          onRetry={retryBootstrap}
        />
      );
    case 'unmapped':
      return <OnboardingScreen subject={state.subject} onSubmit={completeOnboarding} />;
    case 'unauthorized':
      return <UnauthorizedScreen message={state.message} />;
    case 'authenticated':
      return (
        <StudioProvider
          key={state.session.sessionKey}
          session={state.session}
          onSessionSwitch={switchSession}
        >
          <BrowserNotifications />
          <StudioWorkspaceShell />
        </StudioProvider>
      );
  }
}

export interface AppProps {
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

export default function App({ initialBootstrap }: AppProps = {}): JSX.Element {
  return (
    <StudioFeatureFlags>
      <I18nProvider>
        <AppErrorBoundary>
          <SessionProvider initialBootstrap={initialBootstrap}>
            <AuthGate />
          </SessionProvider>
        </AppErrorBoundary>
      </I18nProvider>
    </StudioFeatureFlags>
  );
}
