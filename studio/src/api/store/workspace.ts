import { parseFileLink } from '../../files/paths';
import { deriveWorkspaceGitRepos } from '../../files/workspaceGit';
import { validateWorkspaceUploadPath } from '../../lib/workspaceLink';
import { nowTime } from '../studioHelpers';
import { remapPath } from '../editorTabs';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ThreadManagedRepository, WorkspaceFile } from '../../types/models';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'formatActionError' | 'handleMutationFailure' | 'loadThreadWorkspace' | 'loadThreadRepositories' | 'showThread'
  | 'withCanTalk' | 'setRightPanel' | 'setFileBrowserOpenState' | 'dispatchTabs'
  | 'setFilesByThread' | 'setFoldersByThread' | 'setGitByThread' | 'setGitCloneHistory' | 'setThreadRepositoriesByThread' | 'setCompareFileByThread'
  | 'setLanguageOverridesByThread' | 'setMarkdownPreviewByThread' | 'setRevealFileRequest'
  | 'setEditorWordWrapState' | 'setCompareSideBySideState' | 'setWorkspaceFileErrorByThread'
> & ReadState<
  | 'activeFileByThread' | 'filesByThread' | 'gitByThread' | 'openTabsByThread' | 'rightPanelMode' | 'panelsByThread' | 'activeThreadId'
  | 'rightPanelOpen' | 'viewer'
>;

type Actions = Pick<StudioApi,
  | 'loadThreadWorkspace' | 'loadThreadRepositories' | 'refreshGitCloneHistory' | 'deleteGitCloneHistoryEntry'
  | 'addThreadRepository' | 'updateThreadRepository' | 'removeThreadRepository' | 'cloneThreadRepository' | 'fetchThreadRepositoryRemote'
  | 'openThreadInfoPanel' | 'openStudioEditorAlone' | 'toggleRightPanelMode' | 'closeRightPanel'
  | 'openWorkspaceFile' | 'clearWorkspaceFileError' | 'openAttachmentInEditor' | 'refreshWorkspaceFile' | 'uploadWorkspaceFile'
  | 'toggleFileBrowser' | 'setFileBrowserOpen'
  | 'pinEditorTab' | 'reorderEditorTabs' | 'closeEditorTabs' | 'closeEditorTab'
  | 'createWorkspaceFolder' | 'renameWorkspaceEntry'
  | 'deleteWorkspaceEntries' | 'setEditorWordWrap' | 'setCompareSideBySide' | 'setFileCompareMode'
  | 'setFileLanguageOverride' | 'setFileMarkdownPreview' | 'requestRevealInFiles'
>;

export function createWorkspaceActions({
  read, connected, formatActionError, handleMutationFailure, loadThreadWorkspace, loadThreadRepositories, showThread, withCanTalk,
  setRightPanel, setFileBrowserOpenState, dispatchTabs, setFilesByThread,
  setFoldersByThread, setGitByThread, setGitCloneHistory, setThreadRepositoriesByThread, setCompareFileByThread, setLanguageOverridesByThread,
  setMarkdownPreviewByThread, setRevealFileRequest, setEditorWordWrapState, setCompareSideBySideState,
  setWorkspaceFileErrorByThread,
}: Dependencies): Actions {
  const stripSlashes = (p: string) => p.trim().replace(/^\/+|\/+$/g, '');
  const fetchSeqByFile = new Map<string, number>();
  const fileKey = (threadId: string, path: string) => `${threadId}\0${path}`;

  const upsertWorkspaceFile = (threadId: string, nextFile: WorkspaceFile) => {
    setFilesByThread((prev) => {
      const list = prev[threadId] ?? [];
      const exists = list.some((f) => f.path === nextFile.path);
      return {
        ...prev,
        [threadId]: exists
          ? list.map((f) => (f.path === nextFile.path ? { ...f, ...nextFile } : f))
          : [...list, nextFile],
      };
    });
  };

  const upsertThreadRepo = (threadId: string, repo: ThreadManagedRepository) => {
    setThreadRepositoriesByThread((prev) => {
      const list = prev[threadId] ?? [];
      const idx = list.findIndex((r) => r.dir.toLowerCase() === repo.dir.toLowerCase());
      const next = idx === -1 ? [...list, repo] : list.map((r, i) => (i === idx ? repo : r));
      next.sort((a, b) => a.dir.localeCompare(b.dir));
      return { ...prev, [threadId]: next };
    });
  };

  const actions: Actions = {
    loadThreadWorkspace,
    loadThreadRepositories,

    async refreshGitCloneHistory() {
      if (!connected) return;
      try {
        const list = await api.fetchGitCloneHistory();
        if (Array.isArray(list)) setGitCloneHistory(list);
      } catch { /* ignore history refresh failure */ }
    },

    async deleteGitCloneHistoryEntry(repoUrl) {
      const clean = repoUrl.trim();
      if (!clean) return {};
      if (!connected) {
        setGitCloneHistory((prev) => prev.filter((h) => h.repoUrl !== clean));
        return {};
      }
      try {
        await api.deleteGitCloneHistory(clean);
        setGitCloneHistory((prev) => prev.filter((h) => h.repoUrl !== clean));
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },

    async addThreadRepository(threadId, input) {
      if (!withCanTalk(threadId)) return { error: 'Talk permission required' };
      if (!connected) {
        const dir = (input.dir?.trim() || input.repoUrl.split('/').pop()?.replace(/\.git$/i, '') || 'repo').trim();
        const repo: ThreadManagedRepository = {
          dir,
          repoUrl: input.repoUrl.trim(),
          baseRef: input.baseRef?.trim() ?? '',
          resolvedRef: input.baseRef?.trim() || 'main',
          headCommit: null,
          shallow: input.shallow ?? true,
          auth: input.auth ?? 'none',
          hasCredential: (input.auth ?? 'none') !== 'none',
          credentialHealthy: true,
          ownerAddress: read().viewer,
          isCredentialOwner: true,
          accessMode: input.accessMode ?? 'readOnly',
          allowForcePush: Boolean(input.allowForcePush),
          autoClone: input.autoClone ?? true,
          cloneStatus: input.autoClone === false ? 'registered' : 'cloned',
          lastError: null,
          updatedAt: Date.now(),
          username: input.username ?? '',
          secretId: input.secretId ?? null,
        };
        upsertThreadRepo(threadId, repo);
        return { repo };
      }
      try {
        const repo = await api.addThreadRepository(threadId, input);
        upsertThreadRepo(threadId, repo);
        void actions.refreshGitCloneHistory();
        if (input.autoClone !== false) void loadThreadWorkspace(threadId, true);
        return { repo };
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },

    async updateThreadRepository(threadId, dir, patchInput) {
      if (!withCanTalk(threadId)) return { error: 'Talk permission required' };
      if (!connected) {
        let updated: ThreadManagedRepository | undefined;
        setThreadRepositoriesByThread((prev) => ({
          ...prev,
          [threadId]: (prev[threadId] ?? []).map((r) => {
            if (r.dir.toLowerCase() !== dir.toLowerCase()) return r;
            updated = {
              ...r,
              ...(patchInput.repoUrl !== undefined ? { repoUrl: patchInput.repoUrl } : {}),
              ...(patchInput.baseRef !== undefined ? { baseRef: patchInput.baseRef } : {}),
              ...(patchInput.shallow !== undefined ? { shallow: patchInput.shallow } : {}),
              ...(patchInput.auth !== undefined ? { auth: patchInput.auth, hasCredential: patchInput.auth !== 'none' } : {}),
              ...(patchInput.username !== undefined ? { username: patchInput.username } : {}),
              ...(patchInput.secretId !== undefined ? { secretId: patchInput.secretId } : {}),
              ...(patchInput.accessMode !== undefined ? { accessMode: patchInput.accessMode } : {}),
              ...(patchInput.allowForcePush !== undefined ? { allowForcePush: patchInput.allowForcePush } : {}),
              ...(patchInput.autoClone !== undefined ? { autoClone: patchInput.autoClone } : {}),
              updatedAt: Date.now(),
            };
            return updated;
          }),
        }));
        return { repo: updated };
      }
      try {
        const repo = await api.updateThreadRepository(threadId, dir, patchInput);
        upsertThreadRepo(threadId, repo);
        void actions.refreshGitCloneHistory();
        return { repo };
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },

    async removeThreadRepository(threadId, dir) {
      if (!withCanTalk(threadId)) return { error: 'Talk permission required' };
      if (!connected) {
        setThreadRepositoriesByThread((prev) => ({
          ...prev,
          [threadId]: (prev[threadId] ?? []).filter((r) => r.dir.toLowerCase() !== dir.toLowerCase()),
        }));
        return {};
      }
      try {
        await api.removeThreadRepository(threadId, dir);
        setThreadRepositoriesByThread((prev) => ({
          ...prev,
          [threadId]: (prev[threadId] ?? []).filter((r) => r.dir.toLowerCase() !== dir.toLowerCase()),
        }));
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },

    async cloneThreadRepository(threadId, dir) {
      if (!withCanTalk(threadId)) return { error: 'Talk permission required' };
      if (!connected) {
        let updated: ThreadManagedRepository | undefined;
        setThreadRepositoriesByThread((prev) => ({
          ...prev,
          [threadId]: (prev[threadId] ?? []).map((r) => {
            if (r.dir.toLowerCase() !== dir.toLowerCase()) return r;
            updated = { ...r, cloneStatus: 'cloned', lastError: null, updatedAt: Date.now() };
            return updated;
          }),
        }));
        return { repo: updated };
      }
      setThreadRepositoriesByThread((prev) => ({
        ...prev,
        [threadId]: (prev[threadId] ?? []).map((r) =>
          r.dir.toLowerCase() === dir.toLowerCase()
            ? { ...r, cloneStatus: 'cloning', lastError: null }
            : r,
        ),
      }));
      try {
        const repo = await api.cloneThreadRepository(threadId, dir);
        upsertThreadRepo(threadId, repo);
        void loadThreadWorkspace(threadId, true);
        return { repo };
      } catch (err) {
        void loadThreadRepositories(threadId, true);
        return { error: formatActionError(err) };
      }
    },

    async fetchThreadRepositoryRemote(threadId, dir, unshallow = false) {
      if (!withCanTalk(threadId)) return { error: 'Talk permission required' };
      if (!connected) return {};
      try {
        await api.fetchThreadRepositoryRemote(threadId, dir, unshallow);
        void loadThreadRepositories(threadId, true);
        void loadThreadWorkspace(threadId, true);
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },

    openThreadInfoPanel() { setRightPanel(true, 'info'); },
    openStudioEditorAlone(threadId) {
      const cur = read();
      setRightPanel(true, 'editor', threadId); setFileBrowserOpenState(true, threadId);
      void loadThreadWorkspace(threadId);
      const files = cur.filesByThread[threadId] ?? [];
      if (!(cur.openTabsByThread[threadId]?.length) || !cur.activeFileByThread[threadId]) {
        const pref = files.find((f) => !f.path.startsWith('.chobits/')) ?? files[0];
        if (pref) actions.openWorkspaceFile(threadId, pref.path);
      }
    },
    closeRightPanel(threadId, mode) {
      const cur = read();
      const panel = threadId === cur.activeThreadId ? cur : cur.panelsByThread.get(threadId);
      if (panel?.rightPanelOpen && panel.rightPanelMode === mode) setRightPanel(false, mode, threadId);
    },
    toggleRightPanelMode(mode, threadId) {
      const cur = read();
      const panel = threadId && threadId !== cur.activeThreadId ? cur.panelsByThread.get(threadId) : cur;
      if (panel?.rightPanelOpen && panel.rightPanelMode === mode) { setRightPanel(false, mode, threadId); return; }
      if (mode === 'editor' && threadId) { actions.openStudioEditorAlone(threadId); return; }
      if (mode === 'git' && threadId) {
        setRightPanel(true, 'git', threadId);
        void loadThreadRepositories(threadId);
        void loadThreadWorkspace(threadId);
        return;
      }
      setRightPanel(true, mode, threadId);
    },
    openWorkspaceFile(threadId, filePath, options) {
      const cur = read();
      const cleanPath = parseFileLink(filePath).path.replace(/^\/+|\/+$/g, '');
      if (!cleanPath) return;

      setWorkspaceFileErrorByThread((prev) => (prev[threadId] ? { ...prev, [threadId]: null } : prev));

      const existing = (cur.filesByThread[threadId] ?? []).find((f) => f.path === cleanPath);
      const gitModel = deriveWorkspaceGitRepos('/workspaces', cur.filesByThread[threadId] ?? [], cur.gitByThread[threadId]);
      const knownDeleted = gitModel.isPathDeleted(cleanPath, Boolean(existing));

      const openTab = () => {
        dispatchTabs({ type: 'open', threadId, path: cleanPath, preview: options?.preview });
        if (options?.compare !== undefined) {
          setCompareFileByThread((p) => ({
            ...p,
            [threadId]: { ...(p[threadId] ?? {}), [cleanPath]: options.compare === true },
          }));
        }
        setRightPanel(true, 'editor', threadId);
      };

      if (!connected) {
        openTab();
        return;
      }

      if (existing && (existing.isBinary || existing.tooLarge)) {
        openTab();
        void loadThreadWorkspace(threadId);
        return;
      }

      if (knownDeleted) {
        openTab();
        void loadThreadWorkspace(threadId);
        return;
      }

      if (existing) {
        openTab();
      }

      const key = fileKey(threadId, cleanPath);
      const seq = (fetchSeqByFile.get(key) ?? 0) + 1;
      fetchSeqByFile.set(key, seq);

      void api.apiGetWorkspaceFile(threadId, cleanPath)
        .then((fetched) => {
          if (fetchSeqByFile.get(key) !== seq) return;
          setWorkspaceFileErrorByThread((prev) => (prev[threadId] ? { ...prev, [threadId]: null } : prev));
          upsertWorkspaceFile(threadId, { ...fetched, contentLoaded: true });
          if (!existing) openTab();
          void loadThreadWorkspace(threadId);
        })
        .catch((err) => {
          if (fetchSeqByFile.get(key) !== seq) return;
          if (err instanceof api.ApiError && (err.status === 400 || err.status === 413)) {
            upsertWorkspaceFile(threadId, {
              path: cleanPath,
              content: '',
              updatedAt: existing?.updatedAt ?? nowTime(),
              ...(existing?.etag ? { etag: existing.etag } : {}),
              ...(existing?.sizeBytes !== undefined ? { sizeBytes: existing.sizeBytes } : {}),
              isBinary: err.status === 400 ? true : Boolean(existing?.isBinary),
              tooLarge: err.status === 413 ? true : Boolean(existing?.tooLarge),
              contentLoaded: false,
            });
            openTab();
            void loadThreadWorkspace(threadId);
            return;
          }
          setWorkspaceFileErrorByThread((prev) => ({
            ...prev,
            [threadId]: { path: cleanPath, message: formatActionError(err) },
          }));
          setRightPanel(true, 'editor', threadId);
        });
    },
    clearWorkspaceFileError(threadId) {
      setWorkspaceFileErrorByThread((prev) => (prev[threadId] ? { ...prev, [threadId]: null } : prev));
    },
    openAttachmentInEditor(threadId, filePath) {
      const cleanPath = parseFileLink(filePath).path.replace(/^\/+|\/+$/g, '');
      if (!cleanPath) return;
      showThread(threadId);
      actions.openWorkspaceFile(threadId, cleanPath, { preview: false });
    },
    async refreshWorkspaceFile(threadId, filePath) {
      const cleanPath = stripSlashes(filePath);
      if (!cleanPath || !connected) return {};
      const existing = (read().filesByThread[threadId] ?? []).find((f) => f.path === cleanPath);
      await loadThreadWorkspace(threadId, true);
      const refreshedEntry = (read().filesByThread[threadId] ?? []).find((f) => f.path === cleanPath) ?? existing;
      if (refreshedEntry && (refreshedEntry.isBinary || refreshedEntry.tooLarge)) return {};
      const key = fileKey(threadId, cleanPath);
      const seq = (fetchSeqByFile.get(key) ?? 0) + 1;
      fetchSeqByFile.set(key, seq);
      try {
        const fetched = await api.apiGetWorkspaceFile(threadId, cleanPath);
        if (fetchSeqByFile.get(key) !== seq) return {};
        upsertWorkspaceFile(threadId, { ...fetched, contentLoaded: true });
        return {};
      } catch (err) {
        if (fetchSeqByFile.get(key) !== seq) return {};
        if (err instanceof api.ApiError && (err.status === 400 || err.status === 413)) {
          upsertWorkspaceFile(threadId, {
            path: cleanPath,
            content: '',
            updatedAt: refreshedEntry?.updatedAt ?? nowTime(),
            ...(refreshedEntry?.etag ? { etag: refreshedEntry.etag } : {}),
            ...(refreshedEntry?.sizeBytes !== undefined ? { sizeBytes: refreshedEntry.sizeBytes } : {}),
            isBinary: err.status === 400 ? true : Boolean(refreshedEntry?.isBinary),
            tooLarge: err.status === 413 ? true : Boolean(refreshedEntry?.tooLarge),
            contentLoaded: false,
          });
          return {};
        }
        return { error: formatActionError(err) };
      }
    },
    async uploadWorkspaceFile(threadId, relPath, file, options) {
      if (!withCanTalk(threadId)) {
        throw new api.ApiError(403, 'Workspace write permission required');
      }
      const validPath = validateWorkspaceUploadPath(relPath);
      if (!validPath) {
        throw new api.ApiError(400, 'Invalid workspace upload path');
      }
      const result = await api.apiUploadWorkspaceFile(threadId, validPath, file, options);
      void loadThreadWorkspace(threadId, true);
      return result;
    },
    toggleFileBrowser() { setFileBrowserOpenState((p) => !p); },
    setFileBrowserOpen: setFileBrowserOpenState,
    pinEditorTab(threadId, filePath) { dispatchTabs({ type: 'pin', threadId, path: filePath }); },
    reorderEditorTabs(threadId, key, toIndex) {
      dispatchTabs({ type: 'reorder', threadId, path: key, toIndex });
    },
    closeEditorTabs(threadId, filePaths) {
      dispatchTabs({ type: 'close', threadId, paths: filePaths });
    },
    closeEditorTab(threadId, filePath) { actions.closeEditorTabs(threadId, [filePath]); },
    async createWorkspaceFolder(threadId, folderPath) {
      const clean = stripSlashes(folderPath);
      if (!withCanTalk(threadId) || !clean) return { ok: false };
      const addFolder = () => setFoldersByThread((prev) => { const list = prev[threadId] ?? []; return list.includes(clean) ? prev : { ...prev, [threadId]: [...list, clean] }; });
      if (!connected) {
        addFolder();
        return { ok: true };
      }
      try {
        await api.apiCreateWorkspaceFolder(threadId, clean);
        addFolder();
        void loadThreadWorkspace(threadId, true);
        return { ok: true };
      } catch (err) {
        void loadThreadWorkspace(threadId, true);
        return { ok: false, error: formatActionError(err) };
      }
    },
    async renameWorkspaceEntry(threadId, fromPath, toPath) {
      const from = stripSlashes(fromPath);
      const to = stripSlashes(toPath);
      if (!withCanTalk(threadId) || !from || !to || from === to) return { ok: false };
      const existingFiles = read().filesByThread[threadId] ?? [];
      if (existingFiles.some((f) => f.path === to || (f.path.startsWith(`${to}/`) && !f.path.startsWith(`${from}/`)))) return { ok: false };
      const remap = (path: string) => remapPath(path, from, to);
      const updatedAt = nowTime();
      const applyRename = () => {
        setFilesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).map((f) => { const n = remap(f.path); return n === f.path ? f : { ...f, path: n, updatedAt }; }) }));
        setFoldersByThread((p) => (p[threadId]?.length ? { ...p, [threadId]: p[threadId]!.map(remap) } : p));
        setGitByThread((p) => {
          const repo = p[threadId];
          if (!repo) return p;
          const remapRenamed = (
            renamed: Record<string, string> | undefined,
            headFiles: Record<string, string>,
            rootPrefix: string,
          ) => {
            const nextRenamed = { ...(renamed ?? {}) };
            for (const f of existingFiles) {
              const n = remap(f.path);
              if (n === f.path) continue;
              if (rootPrefix) {
                if (!f.path.startsWith(rootPrefix) || !n.startsWith(rootPrefix)) continue;
                const oldInner = f.path.slice(rootPrefix.length);
                const newInner = n.slice(rootPrefix.length);
                const orig = nextRenamed[oldInner] ?? (headFiles[oldInner] !== undefined ? oldInner : undefined);
                delete nextRenamed[oldInner];
                if (orig && orig !== newInner) nextRenamed[newInner] = orig;
              } else {
                const orig = nextRenamed[f.path] ?? (headFiles[f.path] !== undefined ? f.path : undefined);
                delete nextRenamed[f.path];
                if (orig && orig !== n) nextRenamed[n] = orig;
              }
            }
            return nextRenamed;
          };
          const nextRenamed = remapRenamed(repo.renamedFrom, repo.headFiles, '');
          const nextRepos = repo.repos?.map((entry) => {
            const cleanRoot = entry.root.replace(/^\/+|\/+$/g, '');
            const prefix = cleanRoot ? `${cleanRoot}/` : '';
            return {
              ...entry,
              renamedFrom: remapRenamed(entry.renamedFrom, entry.headFiles, prefix),
            };
          });
          return {
            ...p,
            [threadId]: {
              ...repo,
              renamedFrom: nextRenamed,
              ...(nextRepos ? { repos: nextRepos } : {}),
            },
          };
        });
        dispatchTabs({ type: 'rename', threadId, from, to });
      };
      if (!connected) {
        applyRename();
        return { ok: true };
      }
      try {
        await api.apiRenameWorkspaceEntry(threadId, from, to);
        applyRename();
        void loadThreadWorkspace(threadId, true);
        return { ok: true };
      } catch (err) {
        void loadThreadWorkspace(threadId, true);
        return { ok: false, error: formatActionError(err) };
      }
    },
    async deleteWorkspaceEntries(threadId, paths) {
      const targets = paths.map(stripSlashes).filter(Boolean);
      if (!withCanTalk(threadId) || !targets.length) return { ok: false };
      const matches = (c: string) => targets.some((t) => c === t || c.startsWith(`${t}/`));
      const removed = (read().filesByThread[threadId] ?? []).filter((f) => matches(f.path)).map((f) => f.path);
      const applyDeletion = () => {
        setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((f) => !matches(f.path)) }));
        setFoldersByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((d) => !matches(d)) }));
        if (removed.length) actions.closeEditorTabs(threadId, removed);
      };
      if (!connected) {
        applyDeletion();
        return { ok: true };
      }
      try {
        await api.apiDeleteWorkspaceEntries(threadId, targets);
        applyDeletion();
        void loadThreadWorkspace(threadId, true);
        return { ok: true };
      } catch (err) {
        void loadThreadWorkspace(threadId, true);
        return { ok: false, error: formatActionError(err) };
      }
    },
    setEditorWordWrap(wrap) {
      setEditorWordWrapState(wrap);
      if (connected) {
        void api.apiUpdatePreferences({ editorWordWrap: wrap }).catch((err) => handleMutationFailure(err));
      }
    },
    setCompareSideBySide(sideBySide) {
      setCompareSideBySideState(sideBySide);
      if (connected) {
        void api.apiUpdatePreferences({ compareSideBySide: sideBySide }).catch((err) => handleMutationFailure(err));
      }
    },
    setFileCompareMode(threadId, filePath, comparing) { setCompareFileByThread((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? {}), [filePath]: comparing } })); },
    setFileLanguageOverride(threadId, filePath, languageId) { setLanguageOverridesByThread((p) => { const m = { ...(p[threadId] ?? {}) }; if (languageId === undefined) delete m[filePath]; else m[filePath] = languageId; return { ...p, [threadId]: m }; }); },
    setFileMarkdownPreview(threadId, filePath, previewing) { setMarkdownPreviewByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [filePath]: previewing } })); },
    requestRevealInFiles(threadId, filePath) {
      const clean = filePath.trim().replace(/^\/+/, '');
      if (!clean) return;
      setFileBrowserOpenState(true, threadId); setRightPanel(true, 'editor', threadId); void loadThreadWorkspace(threadId);
      setRevealFileRequest((p) => ({ threadId, path: clean, nonce: (p?.nonce ?? 0) + 1 }));
    },
  };
  return actions;
}
