import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from 'react';
import type { NewThreadDraft } from '../../types/models';
import type { StudioBootstrapResponse } from '../httpClient';
import { useOptionalI18n } from '../../i18n';
import { tStore } from '../../i18n/storeMessages';
import { getThreadAccessHelper } from '../studioPermissions';
import { errMessage, mergeThreadPreservingLiveRuns, normalizeThreadParticipants } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioUpdates } from './state';

function useWorkspaceLoader(connected: boolean, { setFilesByThread, setFoldersByThread, setGitByThread }: StudioUpdates) {
  const loadedWorkspacesRef = useRef<Set<string>>(new Set());
  return useCallback(async (threadId: string, force = false) => {
    if (!connected || !threadId) return;
    if (!force && loadedWorkspacesRef.current.has(threadId)) return;
    loadedWorkspacesRef.current.add(threadId);
    const [filesRes, gitRes] = await Promise.allSettled([api.apiListWorkspaceFiles(threadId), api.apiGetWorkspaceGitStatus(threadId)]);
    if (filesRes.status === 'fulfilled' && filesRes.value) {
      const serverFiles = filesRes.value.files ?? [];
      setFilesByThread((prev) => {
        const dirtyMap = new Map((prev[threadId] ?? []).filter((f) => f.content !== f.savedContent).map((f) => [f.path, f]));
        return { ...prev, [threadId]: serverFiles.map((sf) => { const d = dirtyMap.get(sf.path); return d ? { ...sf, content: d.content } : sf; }) };
      });
      if (filesRes.value.folders) setFoldersByThread((prev) => ({ ...prev, [threadId]: filesRes.value.folders! }));
    }
    if (gitRes.status === 'fulfilled' && gitRes.value) setGitByThread((prev) => ({ ...prev, [threadId]: gitRes.value }));
  }, [connected, setFilesByThread, setFoldersByThread, setGitByThread]);
}

export function useStudioBackend(
  connected: boolean,
  seedBootstrap: Partial<StudioBootstrapResponse>,
  updates: StudioUpdates,
) {
  const loadThreadWorkspace = useWorkspaceLoader(connected, updates);
  const adminRef = useRef(Boolean(seedBootstrap.isSiteAdmin));
  const actionErrorSeqRef = useRef(0);
  const i18n = useOptionalI18n();
  const i18nRef = useRef(i18n);
  useLayoutEffect(() => {
    i18nRef.current = i18n;
  }, [i18n]);
  const loc = useCallback(() => i18nRef.current?.locale ?? 'zh-CN', []);
  const syncLocale = useCallback((locale: 'zh-CN' | 'en') => i18nRef.current?.syncLocale(locale), []);
  const initialLocale = seedBootstrap.preferences?.locale;
  useEffect(() => {
    if (initialLocale === 'zh-CN' || initialLocale === 'en') syncLocale(initialLocale);
  }, [initialLocale, syncLocale]);

  useEffect(() => {
    if (!connected || !i18n) return;
    return i18n.subscribeUserLocaleChange((locale) => {
      void api.apiUpdatePreferences({ locale }).catch((err) => {
        console.warn('Failed to persist locale preference:', err);
      });
    });
  }, [i18n, connected]);

  const applyBootstrap = useCallback((data: StudioBootstrapResponse) => {
    const {
      setPeeringEnabled, setIsSiteAdmin, setResourceShares, setApprovalHistory, setWorkerResources,
      setWorkerAccounts, setTeams, setCronjobs, setSecrets, setThemeState, setViewerState, setSites,
      setIdentities, setProjects, setThreads, dispatchNavigation, setActiveThreadId, setFilesByThread,
      setFoldersByThread, setGitByThread, setEditorWordWrapState, setCompareSideBySideState, setWikiByProject,
      setUserPinnedByViewer, setUserThreadDraftsByViewer, setExecutionHolds, setInvitations, setSpawnRequests,
      setExecutionGatePolicy,
    } = updates;
    if (typeof data.peeringEnabled === 'boolean') setPeeringEnabled(data.peeringEnabled);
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
    if (Array.isArray(data.projects)) {
      setProjects(data.projects);
      dispatchNavigation({ type: 'refreshProjects', projects: data.projects });
    }
    if (Array.isArray(data.threads)) {
      const normalized = normalizeThreadParticipants(data.threads);
      setThreads((prev) => {
        const prevMap = new Map(prev.map((pt) => [pt.id, pt]));
        return normalized.map((nt) => mergeThreadPreservingLiveRuns(prevMap.get(nt.id), nt));
      });
      const nextProjMap = new Map((Array.isArray(data.projects) ? data.projects : []).map((pr) => [pr.id, pr]));
      const nextViewer = data.viewer || '';
      setActiveThreadId((prevId) => {
        if (prevId && normalized.some((t) => t.id === prevId)) return prevId;
        return (
          normalized.find((t) =>
            getThreadAccessHelper(t, t.projectId ? (nextProjMap.get(t.projectId) ?? null) : null, nextViewer, nextAdmin).canRead,
          )?.id ??
          normalized[0]?.id ??
          ''
        );
      });
    }
    if (data.wikiByProject) setWikiByProject(data.wikiByProject);
    if (data.executionHolds) setExecutionHolds(data.executionHolds);
    if (Array.isArray(data.invitations)) setInvitations(data.invitations);
    if (Array.isArray(data.spawnRequests)) setSpawnRequests(data.spawnRequests);
    if (data.executionGatePolicy) setExecutionGatePolicy(data.executionGatePolicy);
    if (data.resourceShares) setResourceShares(data.resourceShares);
    if (Array.isArray(data.approvalHistory)) setApprovalHistory(data.approvalHistory);
    if (data.filesByThread) setFilesByThread((prev) => ({ ...prev, ...data.filesByThread }));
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
    if (data.preferences?.locale === 'zh-CN' || data.preferences?.locale === 'en') {
      syncLocale(data.preferences.locale);
    }
    if (typeof data.preferences?.editorWordWrap === 'boolean') setEditorWordWrapState(data.preferences.editorWordWrap);
    if (typeof data.preferences?.compareSideBySide === 'boolean') setCompareSideBySideState(data.preferences.compareSideBySide);
  }, [updates, syncLocale]);

  const refreshBootstrapFromBackend = useCallback(async () => {
    try {
      applyBootstrap(await api.fetchStudioBootstrap());
    } catch (err) {
      if (!api.parseAuthErrorFromApiError(err)) {
        console.warn('Failed to refresh studio bootstrap:', err);
      }
    }
  }, [applyBootstrap]);

  const reportError = useCallback((message: string) => {
    updates.setActionError({ id: ++actionErrorSeqRef.current, message });
  }, [updates]);

  const handleMutationFailure = useCallback((err: unknown, options?: { reconcile?: boolean }) => {
    if (api.parseAuthErrorFromApiError(err)) return;
    reportError(errMessage(err, tStore(loc(), 'actionErrorFallback')));
    if (options?.reconcile !== false) void refreshBootstrapFromBackend();
  }, [loc, reportError, refreshBootstrapFromBackend]);

  return useMemo(() => ({
    connected, loc, loadThreadWorkspace, applyBootstrap, refreshBootstrapFromBackend, reportError, handleMutationFailure,
  }), [connected, loc, loadThreadWorkspace, applyBootstrap, refreshBootstrapFromBackend, reportError, handleMutationFailure]);
}
