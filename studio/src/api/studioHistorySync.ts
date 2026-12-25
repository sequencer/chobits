import { useEffect, type Dispatch, type RefObject, type SetStateAction } from 'react';
import {
  UNCATEGORIZED_PROJECT_ID,
  isUncategorizedProjectId,
  type CenterViewMode,
  type Project,
  type RightPanelMode,
  type SettingsSection,
  type Thread,
} from '../types/models';
import { buildStudioUrl, parseStudioLocation, resolveThreadFromRef } from '../lib/studioRouter';
import { defaultRightPanelOpen } from './studioHelpers';
import { canViewProjectHelper, getThreadAccessHelper } from './studioPermissions';

export interface HistorySyncLatest {
  bootstrapSettled: boolean;
  isSiteAdmin: boolean;
  viewer: string;
  threads: readonly Thread[];
  projectsById: ReadonlyMap<string, Project>;
}

export interface UseStudioHistorySyncInput {
  bootstrapSettled: boolean;
  centerView: CenterViewMode;
  settingsSection: SettingsSection;
  activeThreadId: string;
  activeProjectId: string | null;
  activeWikiSlugByProject: Record<string, string>;
  wikiByProject: Record<string, readonly { slug: string }[]>;
  rightPanelOpen: boolean;
  rightPanelMode: RightPanelMode;
  fileBrowserOpen: boolean;
  activeFileByThread: Record<string, string | null>;
  scrollTargetSeq: { seq: number; nonce: number } | null;
  threadFocusSeq: number | null;
  latestRef: RefObject<HistorySyncLatest>;
  backendConnectedRef: RefObject<boolean>;
  scrollNonceRef: RefObject<number>;
  optimisticSwapRef: RefObject<boolean>;
  skipNextHistoryWriteRef: RefObject<boolean>;
  hasSyncedInitialUrlRef: RefObject<boolean>;
  userNavigatedRef: RefObject<boolean>;
  lastWrittenPathRef: RefObject<string>;
  lastWrittenFocusRef: RefObject<number | null>;
  replaceNextFocusRef: RefObject<boolean>;
  loadThreadWorkspace: (threadId: string, force?: boolean) => Promise<void>;
  setCenterView: Dispatch<SetStateAction<CenterViewMode>>;
  setSettingsSection: Dispatch<SetStateAction<SettingsSection>>;
  setActiveProjectId: Dispatch<SetStateAction<string | null>>;
  setActiveThreadId: Dispatch<SetStateAction<string>>;
  setThreadFocusSeqState: Dispatch<SetStateAction<number | null>>;
  setRightPanelOpen: Dispatch<SetStateAction<boolean>>;
  setRightPanelMode: Dispatch<SetStateAction<RightPanelMode>>;
  setFileBrowserOpenState: Dispatch<SetStateAction<boolean>>;
  setOpenTabsByThread: Dispatch<SetStateAction<Record<string, string[]>>>;
  setActiveFileByThread: Dispatch<SetStateAction<Record<string, string | null>>>;
  setScrollTargetSeq: Dispatch<SetStateAction<{ seq: number; nonce: number } | null>>;
  setActiveWikiSlugByProject: Dispatch<SetStateAction<Record<string, string>>>;
  setWikiDraftMode: Dispatch<SetStateAction<'view' | 'edit' | 'new'>>;
}

export function useStudioHistorySync({
  bootstrapSettled,
  centerView,
  settingsSection,
  activeThreadId,
  activeProjectId,
  activeWikiSlugByProject,
  wikiByProject,
  rightPanelOpen,
  rightPanelMode,
  fileBrowserOpen,
  activeFileByThread,
  scrollTargetSeq,
  threadFocusSeq,
  latestRef,
  backendConnectedRef,
  scrollNonceRef,
  optimisticSwapRef,
  skipNextHistoryWriteRef,
  hasSyncedInitialUrlRef,
  userNavigatedRef,
  lastWrittenPathRef,
  lastWrittenFocusRef,
  replaceNextFocusRef,
  loadThreadWorkspace,
  setCenterView,
  setSettingsSection,
  setActiveProjectId,
  setActiveThreadId,
  setThreadFocusSeqState,
  setRightPanelOpen,
  setRightPanelMode,
  setFileBrowserOpenState,
  setOpenTabsByThread,
  setActiveFileByThread,
  setScrollTargetSeq,
  setActiveWikiSlugByProject,
  setWikiDraftMode,
}: UseStudioHistorySyncInput): void {
  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handlePopState = () => {
      const route = parseStudioLocation(window.location);
      const cur = latestRef.current;
      userNavigatedRef.current = true;
      skipNextHistoryWriteRef.current = true;
      lastWrittenPathRef.current = window.location.pathname;
      const nextFocus = route.centerView === 'thread' ? (route.focusSeq ?? null) : null;
      lastWrittenFocusRef.current = nextFocus;
      replaceNextFocusRef.current = false;

      if (route.centerView === 'thread') {
        const matched = resolveThreadFromRef(cur.threads, route.threadRef);
        const proj = matched?.projectId ? (cur.projectsById.get(matched.projectId) ?? null) : null;
        const canOpen =
          (!cur.bootstrapSettled && Boolean(route.threadRef)) ||
          Boolean(matched && getThreadAccessHelper(matched, proj, cur.viewer, cur.isSiteAdmin).canRead);
        if (!canOpen) {
          setCenterView('dashboard');
          setActiveProjectId(null);
          setThreadFocusSeqState(null);
          return;
        }
        const tid = matched?.id ?? route.threadRef!;
        setActiveThreadId(tid);
        setActiveProjectId(null);
        setCenterView('thread');
        setThreadFocusSeqState(nextFocus);
        setRightPanelOpen(route.rightPanelOpen ?? defaultRightPanelOpen());
        setRightPanelMode(route.rightPanelMode ?? 'info');
        setFileBrowserOpenState(route.fileBrowserOpen ?? false);
        if (cur.bootstrapSettled && matched) {
          if (route.editorFile) {
            const tf = route.editorFile;
            setOpenTabsByThread((p) =>
              (p[matched.id] ?? []).includes(tf) ? p : { ...p, [matched.id]: [...(p[matched.id] ?? []), tf] },
            );
            setActiveFileByThread((p) => ({ ...p, [matched.id]: tf }));
          }
          if (route.postSeq !== undefined) {
            setScrollTargetSeq({ seq: route.postSeq, nonce: ++scrollNonceRef.current });
          } else {
            setScrollTargetSeq(null);
          }
          if (backendConnectedRef.current && route.rightPanelMode === 'editor' && (route.rightPanelOpen ?? true)) {
            void loadThreadWorkspace(matched.id);
          }
        }
        return;
      }

      setThreadFocusSeqState(null);
      if (route.centerView === 'project' || route.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(route.projectId)) {
          setActiveProjectId(UNCATEGORIZED_PROJECT_ID);
          setWikiDraftMode('view');
          setCenterView('project');
          return;
        }
        const proj = route.projectId ? cur.projectsById.get(route.projectId) : undefined;
        const resolvedId =
          !cur.bootstrapSettled && route.projectId
            ? route.projectId
            : proj && canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)
              ? proj.id
              : null;
        if (resolvedId) {
          setActiveProjectId(resolvedId);
          if (route.wikiSlug) setActiveWikiSlugByProject((p) => ({ ...p, [resolvedId]: route.wikiSlug! }));
          setWikiDraftMode('view');
          setCenterView(route.centerView);
        } else {
          setCenterView('dashboard');
          setActiveProjectId(null);
        }
        return;
      }

      setCenterView(route.centerView);
      setSettingsSection(route.settingsSection ?? 'general');
      setActiveProjectId(null);
      setWikiDraftMode('view');
    };
    window.addEventListener('popstate', handlePopState);
    return () => window.removeEventListener('popstate', handlePopState);
  }, [
    backendConnectedRef,
    lastWrittenFocusRef,
    lastWrittenPathRef,
    latestRef,
    loadThreadWorkspace,
    replaceNextFocusRef,
    scrollNonceRef,
    setActiveFileByThread,
    setActiveProjectId,
    setActiveThreadId,
    setActiveWikiSlugByProject,
    setCenterView,
    setFileBrowserOpenState,
    setOpenTabsByThread,
    setRightPanelMode,
    setRightPanelOpen,
    setScrollTargetSeq,
    setSettingsSection,
    setThreadFocusSeqState,
    setWikiDraftMode,
    skipNextHistoryWriteRef,
    userNavigatedRef,
  ]);

  useEffect(() => {
    if (!bootstrapSettled || typeof window === 'undefined') return;
    const projectWikiSlug = activeProjectId
      ? (activeWikiSlugByProject[activeProjectId] ?? wikiByProject[activeProjectId]?.[0]?.slug ?? null)
      : null;
    let nextUrl = buildStudioUrl({
      centerView,
      settingsSection,
      threadId: activeThreadId,
      projectId: activeProjectId,
      wikiSlug: projectWikiSlug,
      rightPanelOpen,
      rightPanelMode,
      fileBrowserOpen,
      activeEditorFile: activeThreadId ? (activeFileByThread[activeThreadId] ?? null) : null,
      scrollPostSeq: centerView === 'thread' ? scrollTargetSeq?.seq : undefined,
      focusPostSeq: centerView === 'thread' && threadFocusSeq !== null ? threadFocusSeq : undefined,
    });
    const nextPathname = nextUrl.split(/[?#]/)[0] || '/';
    const nextFocus = centerView === 'thread' ? threadFocusSeq : null;
    const focusChanged = nextFocus !== lastWrittenFocusRef.current;
    if (
      centerView === 'project-wiki' &&
      window.location.pathname === nextPathname &&
      window.location.hash &&
      !window.location.hash.startsWith('#post-')
    ) {
      nextUrl = `${nextUrl}${window.location.hash}`;
    }

    const currentUrl = `${window.location.pathname}${window.location.search}${window.location.hash}`;
    const finishSync = () => {
      hasSyncedInitialUrlRef.current = true;
      skipNextHistoryWriteRef.current = false;
      optimisticSwapRef.current = false;
      replaceNextFocusRef.current = false;
      lastWrittenPathRef.current = nextPathname;
      lastWrittenFocusRef.current = nextFocus;
    };
    if (nextUrl === currentUrl || skipNextHistoryWriteRef.current) {
      finishSync();
      return;
    }
    const shouldReplace =
      (!hasSyncedInitialUrlRef.current && !userNavigatedRef.current) ||
      optimisticSwapRef.current ||
      (nextPathname === lastWrittenPathRef.current && (!focusChanged || replaceNextFocusRef.current));
    try {
      window.history[shouldReplace ? 'replaceState' : 'pushState'](null, '', nextUrl);
    } catch {
      /* iframe */
    }
    finishSync();
  }, [
    activeFileByThread,
    activeProjectId,
    activeThreadId,
    activeWikiSlugByProject,
    bootstrapSettled,
    centerView,
    fileBrowserOpen,
    hasSyncedInitialUrlRef,
    lastWrittenFocusRef,
    lastWrittenPathRef,
    optimisticSwapRef,
    replaceNextFocusRef,
    rightPanelMode,
    rightPanelOpen,
    scrollTargetSeq,
    settingsSection,
    skipNextHistoryWriteRef,
    threadFocusSeq,
    userNavigatedRef,
    wikiByProject,
  ]);
}
