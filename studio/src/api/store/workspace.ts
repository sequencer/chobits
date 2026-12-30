import { parseFileLink } from '../../files/paths';
import { validateWorkspaceUploadPath } from '../../lib/workspaceLink';
import { nowTime } from '../studioHelpers';
import { remapPath } from '../editorTabs';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { WorkspaceFile } from '../../types/models';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'formatActionError' | 'handleMutationFailure' | 'loadThreadWorkspace' | 'showThread'
  | 'withCanTalk' | 'setRightPanelOpen' | 'setRightPanelMode' | 'setFileBrowserOpenState' | 'dispatchTabs'
  | 'setFilesByThread' | 'setFoldersByThread' | 'setGitByThread' | 'setCompareFileByThread'
  | 'setLanguageOverridesByThread' | 'setMarkdownPreviewByThread' | 'setRevealFileRequest'
  | 'setEditorWordWrapState' | 'setCompareSideBySideState' | 'setWorkspaceFileErrorByThread'
> & ReadState<
  | 'activeFileByThread' | 'filesByThread' | 'gitByThread' | 'openTabsByThread' | 'rightPanelMode'
  | 'rightPanelOpen'
>;

type Actions = Pick<StudioApi,
  | 'loadThreadWorkspace' | 'openThreadInfoPanel' | 'openStudioEditorAlone' | 'toggleRightPanelMode'
  | 'openWorkspaceFile' | 'clearWorkspaceFileError' | 'openAttachmentInEditor' | 'refreshWorkspaceFile' | 'uploadWorkspaceFile'
  | 'toggleFileBrowser' | 'setFileBrowserOpen'
  | 'pinEditorTab' | 'reorderEditorTabs' | 'closeEditorTabs' | 'closeEditorTab'
  | 'createWorkspaceFolder' | 'renameWorkspaceEntry'
  | 'deleteWorkspaceEntries' | 'setEditorWordWrap' | 'setCompareSideBySide' | 'setFileCompareMode'
  | 'setFileLanguageOverride' | 'setFileMarkdownPreview' | 'requestRevealInFiles'
>;

export function createWorkspaceActions({
  read, connected, formatActionError, handleMutationFailure, loadThreadWorkspace, showThread, withCanTalk,
  setRightPanelOpen, setRightPanelMode, setFileBrowserOpenState, dispatchTabs, setFilesByThread,
  setFoldersByThread, setGitByThread, setCompareFileByThread, setLanguageOverridesByThread,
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

  const actions: Actions = {
    loadThreadWorkspace,

    openThreadInfoPanel() { setRightPanelOpen(true); setRightPanelMode('info'); },
    openStudioEditorAlone(threadId) {
      const cur = read();
      setRightPanelOpen(true); setRightPanelMode('editor'); setFileBrowserOpenState(true);
      void loadThreadWorkspace(threadId);
      const files = cur.filesByThread[threadId] ?? [];
      if (!(cur.openTabsByThread[threadId]?.length) || !cur.activeFileByThread[threadId]) {
        const pref = files.find((f) => !f.path.startsWith('.chobits/')) ?? files[0];
        if (pref) actions.openWorkspaceFile(threadId, pref.path);
      }
    },
    toggleRightPanelMode(mode, threadId) {
      const cur = read();
      if (cur.rightPanelOpen && cur.rightPanelMode === mode) { setRightPanelOpen(false); return; }
      if (mode === 'editor' && threadId) { actions.openStudioEditorAlone(threadId); return; }
      setRightPanelOpen(true); setRightPanelMode(mode);
    },
    openWorkspaceFile(threadId, filePath, options) {
      const cur = read();
      const cleanPath = parseFileLink(filePath).path.replace(/^\/+|\/+$/g, '');
      if (!cleanPath) return;

      setWorkspaceFileErrorByThread((prev) => (prev[threadId] ? { ...prev, [threadId]: null } : prev));

      const existing = (cur.filesByThread[threadId] ?? []).find((f) => f.path === cleanPath);
      const repoHead = cur.gitByThread[threadId]?.headFiles;
      const inHead = Boolean(repoHead && Object.prototype.hasOwnProperty.call(repoHead, cleanPath));

      const openTab = () => {
        dispatchTabs({ type: 'open', threadId, path: cleanPath, preview: options?.preview });
        if (options?.compare !== undefined) {
          setCompareFileByThread((p) => ({
            ...p,
            [threadId]: { ...(p[threadId] ?? {}), [cleanPath]: options.compare === true },
          }));
        }
        setRightPanelOpen(true);
        setRightPanelMode('editor');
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

      if (!existing && inHead) {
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
          setRightPanelOpen(true);
          setRightPanelMode('editor');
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
    async uploadWorkspaceFile(threadId, relPath, file) {
      if (!withCanTalk(threadId)) {
        throw new api.ApiError(403, 'Workspace write permission required');
      }
      const validPath = validateWorkspaceUploadPath(relPath);
      if (!validPath) {
        throw new api.ApiError(400, 'Invalid workspace upload path');
      }
      const result = await api.apiUploadWorkspaceFile(threadId, validPath, file);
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
          const nextRenamed = { ...(repo.renamedFrom ?? {}) };
          for (const f of existingFiles) {
            const n = remap(f.path);
            if (n !== f.path) { const orig = nextRenamed[f.path] ?? (repo.headFiles[f.path] !== undefined ? f.path : undefined); delete nextRenamed[f.path]; if (orig && orig !== n) nextRenamed[n] = orig; }
          }
          return { ...p, [threadId]: { ...repo, renamedFrom: nextRenamed } };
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
      setFileBrowserOpenState(true); setRightPanelOpen(true); setRightPanelMode('editor'); void loadThreadWorkspace(threadId);
      setRevealFileRequest((p) => ({ threadId, path: clean, nonce: (p?.nonce ?? 0) + 1 }));
    },
  };
  return actions;
}
