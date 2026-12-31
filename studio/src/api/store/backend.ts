import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from 'react';
import type { Thread, NewThreadDraft, UserPreferences, WorkspaceFile } from '../../types/models';
import type { SiteReadinessResponse, StudioBootstrapResponse } from '../httpClient';
import { useOptionalI18n } from '../../i18n';
import type { Locale } from '../../i18n/common';
import { tStore } from '../../i18n/storeMessages';
import { getThreadAccessHelper } from '../studioPermissions';
import { formatServiceErrorMessage, mergeThreadSnapshot, normalizeThreadParticipants } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioUpdates } from './state';

export function mergeWorkspaceFiles(previous: WorkspaceFile[], serverFiles: WorkspaceFile[]): WorkspaceFile[] {
  const prevByPath = new Map(previous.map((file) => [file.path, file]));
  return serverFiles.map((serverFile) => {
    const prev = prevByPath.get(serverFile.path);
    if (
      prev &&
      prev.contentLoaded &&
      prev.etag &&
      prev.etag === serverFile.etag &&
      !serverFile.contentLoaded
    ) {
      return {
        ...serverFile,
        content: prev.content,
        contentLoaded: true,
      };
    }
    return serverFile;
  });
}

function useWorkspaceLoader(
  connected: boolean,
  loc: () => Locale,
  observeServiceError: (err: unknown) => void,
  { setFilesByThread, setFoldersByThread, setGitByThread, setWorkspaceLoad }: StudioUpdates,
) {
  const loadedWorkspacesRef = useRef(new Set<string>());
  const requestByThread = useRef(new Map<string, number>());
  return useCallback(async (threadId: string, force = false) => {
    if (!connected || !threadId) return;
    if (api.getStudioServiceOrigins().aigisOrigin === null) {
      setWorkspaceLoad((prev) => ({ ...prev, [threadId]: { pending: false, error: tStore(loc(), 'workspaceDisabledError') } }));
      return;
    }
    if (!force && loadedWorkspacesRef.current.has(threadId)) return;
    const request = (requestByThread.current.get(threadId) ?? 0) + 1;
    requestByThread.current.set(threadId, request);
    loadedWorkspacesRef.current.add(threadId);
    setWorkspaceLoad((prev) => ({ ...prev, [threadId]: { pending: true } }));
    const [filesRes, gitRes] = await Promise.allSettled([
      api.apiListWorkspaceFiles(threadId),
      api.apiGetWorkspaceGitStatus(threadId),
    ]);
    if (requestByThread.current.get(threadId) !== request) return;
    if (filesRes.status === 'fulfilled' && filesRes.value) {
      setWorkspaceLoad((prev) => ({ ...prev, [threadId]: { pending: false } }));
      const serverFiles = filesRes.value.files ?? [];
      setFilesByThread((prev) => ({ ...prev, [threadId]: mergeWorkspaceFiles(prev[threadId] ?? [], serverFiles) }));
      if (filesRes.value.folders) setFoldersByThread((prev) => ({ ...prev, [threadId]: filesRes.value.folders! }));
      if (gitRes.status === 'fulfilled' && gitRes.value) {
        setGitByThread((prev) => ({ ...prev, [threadId]: gitRes.value }));
      }
    } else {
      loadedWorkspacesRef.current.delete(threadId);
      if (filesRes.status === 'rejected') observeServiceError(filesRes.reason);
      const error = filesRes.status === 'rejected' ? formatServiceErrorMessage(filesRes.reason, loc()) : '';
      setWorkspaceLoad((prev) => ({ ...prev, [threadId]: { pending: false, error } }));
    }
  }, [connected, loc, observeServiceError, setFilesByThread, setFoldersByThread, setGitByThread, setWorkspaceLoad]);
}

const READINESS_POLL_INTERVAL_MS = 30_000;

export function useStudioBackend(
  connected: boolean,
  seedBootstrap: Partial<StudioBootstrapResponse>,
  updates: StudioUpdates,
) {
  const adminRef = useRef(Boolean(seedBootstrap.isSiteAdmin));
  const actionErrorSeqRef = useRef(0);
  const i18n = useOptionalI18n();
  const i18nRef = useRef(i18n);
  useLayoutEffect(() => {
    i18nRef.current = i18n;
  }, [i18n]);
  const loc = useCallback((): Locale => i18nRef.current?.locale ?? 'zh-CN', []);
  const syncLocale = useCallback((locale: UserPreferences['locale']) => i18nRef.current?.syncLocale(locale), []);
  const initialLocale = seedBootstrap.preferences?.locale;
  useLayoutEffect(() => {
    syncLocale(initialLocale ?? 'auto');
    return () => syncLocale('auto');
  }, [initialLocale, syncLocale]);

  useEffect(() => {
    if ('aigisOrigin' in seedBootstrap || 'babylonOrigin' in seedBootstrap) {
      api.setStudioServiceOrigins({
        aigisOrigin: seedBootstrap.aigisOrigin,
        babylonOrigin: seedBootstrap.babylonOrigin,
      });
    }
  }, [seedBootstrap.aigisOrigin, seedBootstrap.babylonOrigin, seedBootstrap]);

  const refreshServiceReadiness = useCallback(async (signal?: AbortSignal): Promise<SiteReadinessResponse | null> => {
    const next = await api.fetchSiteReadiness(signal);
    if (next && !signal?.aborted) {
      updates.setServiceReadiness(next);
    }
    return next;
  }, [updates]);

  useEffect(() => {
    if (!connected) return undefined;
    const controller = new AbortController();
    void refreshServiceReadiness(controller.signal);
    const timer = setInterval(() => {
      void refreshServiceReadiness(controller.signal);
    }, READINESS_POLL_INTERVAL_MS);
    return () => {
      controller.abort();
      clearInterval(timer);
    };
  }, [connected, refreshServiceReadiness]);

  const observeServiceError = useCallback((err: unknown) => {
    if (api.isAigisUnavailableError(err)) {
      const disabled =
        api.getStudioServiceOrigins().aigisOrigin === null ||
        (err instanceof Error && err.message.toLowerCase().includes('disabled'));
      updates.setServiceReadiness((prev) => ({
        ready: prev?.ready ?? true,
        status: disabled ? (prev?.babylon === 'unavailable' ? 'degraded' : 'ready') : 'degraded',
        database: prev?.database ?? 'ok',
        babylon: prev?.babylon ?? 'ok',
        aigis: disabled ? 'disabled' : 'unavailable',
      }));
      if (connected) void refreshServiceReadiness();
    } else if (api.isBabylonUnavailableError(err)) {
      updates.setServiceReadiness((prev) => ({
        ready: prev?.ready ?? true,
        status: 'degraded',
        database: prev?.database ?? 'ok',
        babylon: 'unavailable',
        aigis: prev?.aigis ?? (api.getStudioServiceOrigins().aigisOrigin === null ? 'disabled' : 'ok'),
      }));
      if (connected) void refreshServiceReadiness();
    }
  }, [connected, refreshServiceReadiness, updates]);

  const loadThreadWorkspace = useWorkspaceLoader(connected, loc, observeServiceError, updates);

  const loadedReposRef = useRef(new Set<string>());
  const repoRequestByThread = useRef(new Map<string, number>());
  const loadThreadRepositories = useCallback(async (threadId: string, force = false) => {
    if (!connected || !threadId) return;
    if (!force && loadedReposRef.current.has(threadId)) return;
    const req = (repoRequestByThread.current.get(threadId) ?? 0) + 1;
    repoRequestByThread.current.set(threadId, req);
    loadedReposRef.current.add(threadId);
    try {
      const repos = await api.fetchThreadRepositories(threadId);
      if (repoRequestByThread.current.get(threadId) !== req) return;
      updates.setThreadRepositoriesByThread((prev) => ({ ...prev, [threadId]: Array.isArray(repos) ? repos : [] }));
    } catch (err) {
      if (repoRequestByThread.current.get(threadId) !== req) return;
      loadedReposRef.current.delete(threadId);
      observeServiceError(err);
    }
  }, [connected, observeServiceError, updates]);

  const applyBootstrap = useCallback((data: StudioBootstrapResponse, snapshotWrites = updates.beginSnapshotRead()) => {
    const { setExecutionHolds, setInvitations, setWorkerAccounts } = snapshotWrites;
    const {
      setPeeringEnabled, setAigisOrigin, setBabylonOrigin, setServiceReadiness, setIsSiteAdmin,
      setResourceShares, setApprovalHistory, setWorkerResources,
      setTeams, setCronjobs, setSecrets, setGitCloneHistory, setThreadRepositoriesByThread, setThemeState, setViewerState, setSites,
      setIdentities, setProjects, setThreads, dispatchNavigation, setActiveThreadId, setFilesByThread,
      setFoldersByThread, setGitByThread, setEditorWordWrapState, setCompareSideBySideState, setWikiByProject,
      setUserPinnedByViewer, setUserThreadDraftsByViewer,
      setCompletionModel, setExecutionGatePolicy,
    } = updates;
    if (typeof data.peeringEnabled === 'boolean') setPeeringEnabled(data.peeringEnabled);
    if ('aigisOrigin' in data || 'babylonOrigin' in data) {
      api.setStudioServiceOrigins({
        aigisOrigin: data.aigisOrigin,
        babylonOrigin: data.babylonOrigin,
      });
    }
    if ('aigisOrigin' in data) setAigisOrigin(data.aigisOrigin);
    if ('babylonOrigin' in data) setBabylonOrigin(data.babylonOrigin);
    if (data.readiness) {
      setServiceReadiness(data.readiness);
    } else if (data.aigisOrigin === null) {
      setServiceReadiness((prev) => ({
        ready: prev?.ready ?? true,
        status: prev?.babylon === 'unavailable' ? 'degraded' : 'ready',
        database: prev?.database ?? 'ok',
        babylon: prev?.babylon ?? 'ok',
        aigis: 'disabled',
      }));
    }
    const nextAdmin = typeof data.isSiteAdmin === 'boolean' ? data.isSiteAdmin : adminRef.current;
    if (typeof data.isSiteAdmin === 'boolean') {
      adminRef.current = data.isSiteAdmin;
      setIsSiteAdmin(data.isSiteAdmin);
    }
    if (data.viewer) setViewerState(data.viewer);
    if (Array.isArray(data.sites)) setSites(data.sites);
    if (Array.isArray(data.identities)) setIdentities(data.identities);
    if (Array.isArray(data.workerResources)) setWorkerResources(data.workerResources);
    if (Array.isArray(data.workerAccounts)) setWorkerAccounts(data.workerAccounts);
    if (Array.isArray(data.teams)) setTeams(data.teams);
    if (Array.isArray(data.cronjobs)) setCronjobs(data.cronjobs);
    if (Array.isArray(data.secrets)) setSecrets(data.secrets);
    if (Array.isArray(data.gitCloneHistory)) setGitCloneHistory(data.gitCloneHistory);
    if (data.threadRepositoriesByThread) setThreadRepositoriesByThread((prev) => ({ ...prev, ...data.threadRepositoriesByThread }));
    if (Array.isArray(data.projects)) {
      setProjects(data.projects);
      dispatchNavigation({ type: 'refreshProjects', projects: data.projects });
    }
    if (Array.isArray(data.threads)) {
      const normalized = normalizeThreadParticipants(data.threads);
      const nextProjMap = new Map((Array.isArray(data.projects) ? data.projects : []).map((pr) => [pr.id, pr]));
      const nextViewer = data.viewer || '';
      const getThreadAccess = (t: Thread) => getThreadAccessHelper(
        t, t.projectId ? nextProjMap.get(t.projectId) ?? null : null, nextViewer, nextAdmin,
      );
      const access = { viewer: nextViewer, getThreadAccess };
      setThreads((prev) => {
        const prevMap = new Map(prev.map((pt) => [pt.id, pt]));
        return normalized.map((nt) => mergeThreadSnapshot(prevMap.get(nt.id), nt, seedBootstrap.viewer, access));
      });
      setActiveThreadId((prevId) => {
        if (prevId && normalized.some((t) => t.id === prevId)) return prevId;
        return (
          normalized.find((t) => getThreadAccess(t).canRead)?.id ??
          normalized[0]?.id ??
          ''
        );
      });
    }
    if (data.wikiByProject) setWikiByProject(data.wikiByProject);
    if (data.executionHolds) setExecutionHolds(data.executionHolds);
    if (Array.isArray(data.invitations)) setInvitations(data.invitations);
    setCompletionModel(data.completionModel);
    if (data.executionGatePolicy) setExecutionGatePolicy(data.executionGatePolicy);
    if (data.resourceShares) setResourceShares(data.resourceShares);
    if (Array.isArray(data.approvalHistory)) setApprovalHistory(data.approvalHistory);
    if (data.filesByThread) setFilesByThread((prev) => {
      const next = { ...prev };
      for (const [threadId, files] of Object.entries(data.filesByThread!)) next[threadId] = mergeWorkspaceFiles(prev[threadId] ?? [], files);
      return next;
    });
    if (data.foldersByThread) setFoldersByThread((prev) => ({ ...prev, ...data.foldersByThread }));
    if (data.gitByThread) setGitByThread((prev) => ({ ...prev, ...data.gitByThread }));
    if (data.userPinnedByViewer) setUserPinnedByViewer(data.userPinnedByViewer);
    else if (data.userPinnedThreads && data.viewer) setUserPinnedByViewer((prev) => ({ ...prev, [data.viewer]: data.userPinnedThreads! }));
    if (data.userThreadDraftsByViewer) {
      const clamped: Record<string, NewThreadDraft[]> = {};
      for (const [k, list] of Object.entries(data.userThreadDraftsByViewer)) clamped[k] = list.slice(0, 1);
      setUserThreadDraftsByViewer(clamped);
    } else if (data.userThreadDrafts && data.viewer) {
      setUserThreadDraftsByViewer((prev) => ({ ...prev, [data.viewer]: data.userThreadDrafts!.slice(0, 1) }));
    }
    if (data.preferences?.theme) setThemeState(data.preferences.theme);
    if (data.preferences?.locale) {
      syncLocale(data.preferences.locale);
    }
    if (typeof data.preferences?.editorWordWrap === 'boolean') setEditorWordWrapState(data.preferences.editorWordWrap);
    if (typeof data.preferences?.compareSideBySide === 'boolean') setCompareSideBySideState(data.preferences.compareSideBySide);
  }, [updates, syncLocale, seedBootstrap.viewer]);

  const refreshBootstrapFromBackend = useCallback(async () => {
    try {
      const snapshotWrites = updates.beginSnapshotRead();
      applyBootstrap(await api.fetchStudioBootstrap(), snapshotWrites);
    } catch (err) {
      if (!api.parseAuthErrorFromApiError(err)) {
        console.warn('Failed to refresh studio bootstrap:', err);
      }
    }
  }, [applyBootstrap, updates]);

  const reportError = useCallback((message: string) => {
    updates.setActionErrors((prev) => [
      ...prev.filter((e) => e.message !== message),
      { id: ++actionErrorSeqRef.current, message },
    ].slice(-3));
  }, [updates]);

  const formatActionError = useCallback((err: unknown, fallback?: string): string => {
    observeServiceError(err);
    return formatServiceErrorMessage(err, loc(), fallback ?? tStore(loc(), 'actionErrorFallback'));
  }, [loc, observeServiceError]);

  const handleMutationFailure = useCallback((err: unknown, options?: { reconcile?: boolean }) => {
    if (api.parseAuthErrorFromApiError(err)) return;
    reportError(formatActionError(err));
    if (options?.reconcile !== false) void refreshBootstrapFromBackend();
  }, [formatActionError, reportError, refreshBootstrapFromBackend]);

  useEffect(() => {
    if (!connected || !i18n) return;
    return i18n.subscribeUserLocaleChange((locale) => {
      void api.apiUpdatePreferences({ locale }).catch((err) => {
        handleMutationFailure(err, { reconcile: false });
      });
    });
  }, [i18n, connected, handleMutationFailure]);

  return useMemo(() => ({
    connected, loc, loadThreadWorkspace, loadThreadRepositories, applyBootstrap, refreshBootstrapFromBackend, refreshServiceReadiness, observeServiceError, reportError, formatActionError, handleMutationFailure,
  }), [connected, loc, loadThreadWorkspace, loadThreadRepositories, applyBootstrap, refreshBootstrapFromBackend, refreshServiceReadiness, observeServiceError, reportError, formatActionError, handleMutationFailure]);
}
