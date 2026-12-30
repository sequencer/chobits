import { useEffect, useMemo, useRef, type Dispatch, type SetStateAction } from 'react';
import {
  UNCATEGORIZED_PROJECT_ID,
  isUncategorizedProjectId,
  type CenterViewMode,
  type Project,
  type ProjectSection,
  type RightPanelMode,
  type SettingsSection,
  type Thread,
} from '../types/models';
import { buildStudioUrl, parseStudioLocation, resolveThreadFromRef } from '../lib/studioRouter';
import type { EditorTabAction } from './editorTabs';
import type { StudioApi } from './studioContext';
import type { NavigationAction } from './studioNavigation';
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
  projectSection?: ProjectSection;
  activeWikiSlugByProject: Record<string, string>;
  wikiByProject: Record<string, readonly { slug: string }[]>;
  rightPanelOpen: boolean;
  rightPanelMode: RightPanelMode;
  fileBrowserOpen: boolean;
  activeFileByThread: Record<string, string | null>;
  scrollTargetSeq: { seq: number; nonce: number } | null;
  threadFocusSeq: number | null;
  read: () => HistorySyncLatest;
  connected: boolean;
  loadThreadWorkspace: (threadId: string, force?: boolean) => Promise<void>;
  loadThreadRepositories: (threadId: string, force?: boolean) => Promise<void>;
  dispatchNavigation: Dispatch<NavigationAction>;
  setSettingsSection: Dispatch<SetStateAction<SettingsSection>>;
  setActiveThreadId: Dispatch<SetStateAction<string>>;
  setThreadFocusSeqState: Dispatch<SetStateAction<number | null>>;
  setRightPanelOpen: Dispatch<SetStateAction<boolean>>;
  setRightPanelMode: Dispatch<SetStateAction<RightPanelMode>>;
  setFileBrowserOpenState: Dispatch<SetStateAction<boolean>>;
  dispatchTabs: Dispatch<EditorTabAction>;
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
  projectSection,
  activeWikiSlugByProject,
  wikiByProject,
  rightPanelOpen,
  rightPanelMode,
  fileBrowserOpen,
  activeFileByThread,
  scrollTargetSeq,
  threadFocusSeq,
  read,
  connected,
  loadThreadWorkspace,
  loadThreadRepositories,
  dispatchNavigation,
  setSettingsSection,
  setActiveThreadId,
  setThreadFocusSeqState,
  setRightPanelOpen,
  setRightPanelMode,
  setFileBrowserOpenState,
  dispatchTabs,
  setScrollTargetSeq,
  setActiveWikiSlugByProject,
  setWikiDraftMode,
}: UseStudioHistorySyncInput) {
  const scrollNonceRef = useRef(scrollTargetSeq?.nonce ?? 0);
  const optimisticSwapRef = useRef(false);
  const skipNextHistoryWriteRef = useRef(false);
  const hasSyncedInitialUrlRef = useRef(false);
  const userNavigatedRef = useRef(false);
  const lastWrittenPathRef = useRef(typeof window !== 'undefined' ? window.location.pathname : '/');
  const lastWrittenFocusRef = useRef<number | null>(threadFocusSeq);
  const replaceNextFocusRef = useRef(false);

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handlePopState = () => {
      const route = parseStudioLocation(window.location);
      const cur = read();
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
          dispatchNavigation({ type: 'navigate', view: 'dashboard' });
          setThreadFocusSeqState(null);
          return;
        }
        const tid = matched?.id ?? route.threadRef!;
        setActiveThreadId(tid);
        dispatchNavigation({ type: 'navigate', view: 'thread' });
        setThreadFocusSeqState(nextFocus);
        setRightPanelOpen(route.rightPanelOpen ?? defaultRightPanelOpen());
        setRightPanelMode(route.rightPanelMode ?? 'info');
        setFileBrowserOpenState(route.fileBrowserOpen ?? false);
        if (cur.bootstrapSettled && matched) {
          if (route.editorFile) {
            const tf = route.editorFile;
            dispatchTabs({ type: 'open', threadId: matched.id, path: tf });
          }
          if (route.postSeq !== undefined) {
            setScrollTargetSeq({ seq: route.postSeq, nonce: ++scrollNonceRef.current });
          } else {
            setScrollTargetSeq(null);
          }
          if (connected && (route.rightPanelMode === 'editor' || route.rightPanelMode === 'git') && (route.rightPanelOpen ?? true)) {
            void loadThreadWorkspace(matched.id);
            if (route.rightPanelMode === 'git') void loadThreadRepositories(matched.id);
          }
        }
        return;
      }

      setThreadFocusSeqState(null);
      if (route.centerView === 'project' || route.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(route.projectId)) {
          setWikiDraftMode('view');
          dispatchNavigation({ type: 'navigate', view: 'project', projectId: UNCATEGORIZED_PROJECT_ID, projectSection: route.projectSection });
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
          if (route.wikiSlug) setActiveWikiSlugByProject((p) => ({ ...p, [resolvedId]: route.wikiSlug! }));
          setWikiDraftMode('view');
          dispatchNavigation({ type: 'navigate', view: route.centerView, projectId: resolvedId, projectSection: route.projectSection });
        } else {
          dispatchNavigation({ type: 'navigate', view: 'dashboard' });
        }
        return;
      }

      dispatchNavigation({ type: 'navigate', view: route.centerView });
      setSettingsSection(route.settingsSection ?? 'general');
      setWikiDraftMode('view');
    };
    window.addEventListener('popstate', handlePopState);
    return () => window.removeEventListener('popstate', handlePopState);
  }, [
    connected,
    read,
    loadThreadWorkspace,
    loadThreadRepositories,
    setActiveThreadId,
    setActiveWikiSlugByProject,
    dispatchNavigation,
    setFileBrowserOpenState,
    dispatchTabs,
    setRightPanelMode,
    setRightPanelOpen,
    setScrollTargetSeq,
    setSettingsSection,
    setThreadFocusSeqState,
    setWikiDraftMode,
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
      projectSection,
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
    projectSection,
    activeThreadId,
    activeWikiSlugByProject,
    bootstrapSettled,
    centerView,
    fileBrowserOpen,
    rightPanelMode,
    rightPanelOpen,
    scrollTargetSeq,
    settingsSection,
    threadFocusSeq,
    wikiByProject,
  ]);

  return useMemo(() => {
    const navigate = (action: Extract<NavigationAction, { type: 'navigate' }>) => {
      userNavigatedRef.current = true;
      dispatchNavigation(action);
    };
    const focusThread: StudioApi['setThreadFocusSeq'] = (seq, options) => {
      userNavigatedRef.current = true;
      replaceNextFocusRef.current = Boolean(options?.replace);
      setThreadFocusSeqState(seq);
    };
    return {
      navigate,
      focusThread,
      nextScrollNonce: () => ++scrollNonceRef.current,
      showThread(threadId: string) {
        setActiveThreadId(threadId);
        navigate({ type: 'navigate', view: 'thread' });
      },
      replaceThreadId(from: string, to: string) {
        if (from !== to) optimisticSwapRef.current = true;
        setActiveThreadId((current) => current === from ? to : current);
      },
      replaceProjectId(from: string, to: string) {
        if (from !== to) optimisticSwapRef.current = true;
        dispatchNavigation({ type: 'replaceProject', from, to });
      },
    };
  }, [dispatchNavigation, setActiveThreadId, setThreadFocusSeqState]);
}
