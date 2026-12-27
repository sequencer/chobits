import { parseFileLink } from '../../files/paths';
import { nowTime } from '../studioHelpers';
import { remapPath } from '../editorTabs';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'reportError' | 'loadThreadWorkspace' | 'showThread'
  | 'withCanTalk' | 'setRightPanelOpen' | 'setRightPanelMode' | 'setFileBrowserOpenState' | 'dispatchTabs'
  | 'setFilesByThread' | 'setFoldersByThread' | 'setGitByThread' | 'setCompareFileByThread'
  | 'setLanguageOverridesByThread' | 'setMarkdownPreviewByThread' | 'setRevealFileRequest'
  | 'setEditorWordWrapState' | 'setCompareSideBySideState'
> & ReadState<
  | 'activeFileByThread' | 'filesByThread' | 'gitByThread' | 'openTabsByThread' | 'rightPanelMode'
  | 'rightPanelOpen'
>;

type Actions = Pick<StudioApi,
  | 'loadThreadWorkspace' | 'openThreadInfoPanel' | 'openStudioEditorAlone' | 'toggleRightPanelMode'
  | 'openWorkspaceFile' | 'openAttachmentInEditor' | 'toggleFileBrowser' | 'setFileBrowserOpen'
  | 'pinEditorTab' | 'reorderEditorTabs' | 'closeEditorTabs' | 'closeEditorTab' | 'updateWorkspaceFileContent'
  | 'saveWorkspaceFile' | 'createWorkspaceFile' | 'createWorkspaceFolder' | 'renameWorkspaceEntry'
  | 'deleteWorkspaceEntries' | 'setEditorWordWrap' | 'setCompareSideBySide' | 'setFileCompareMode'
  | 'setFileLanguageOverride' | 'setFileMarkdownPreview' | 'requestRevealInFiles'
>;

export function createWorkspaceActions({
  read, connected, handleMutationFailure, reportError, loadThreadWorkspace, showThread, withCanTalk,
  setRightPanelOpen, setRightPanelMode, setFileBrowserOpenState, dispatchTabs, setFilesByThread,
  setFoldersByThread, setGitByThread, setCompareFileByThread, setLanguageOverridesByThread,
  setMarkdownPreviewByThread, setRevealFileRequest, setEditorWordWrapState, setCompareSideBySideState,
}: Dependencies): Actions {
  const stripSlashes = (p: string) => p.trim().replace(/^\/+|\/+$/g, '');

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
        if (pref) dispatchTabs({ type: 'open', threadId, path: pref.path });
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
      const cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+|\/+$/g, '');
      if (!cleanPath) return;
      const repoHead = cur.gitByThread[threadId]?.headFiles;
      const inHead = Boolean(repoHead && Object.prototype.hasOwnProperty.call(repoHead, cleanPath));
      const updatedAt = nowTime();
      setFilesByThread((p) => { const list = p[threadId] ?? []; return list.some((f) => f.path === cleanPath) || inHead ? p : { ...p, [threadId]: [...list, { path: cleanPath, content: '', savedContent: '', updatedAt }] }; });
      dispatchTabs({ type: 'open', threadId, path: cleanPath, preview: options?.preview });
      if (options?.compare !== undefined) setCompareFileByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [cleanPath]: options.compare === true } }));
      setRightPanelOpen(true); setRightPanelMode('editor');
      void loadThreadWorkspace(threadId);
    },
    openAttachmentInEditor(threadId, filePath) {
      const cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+/, '');
      if (!cleanPath) return;
      const updatedAt = nowTime();
      setFilesByThread((p) => ((p[threadId] ?? []).some((f) => f.path === cleanPath) ? p : { ...p, [threadId]: [...(p[threadId] ?? []), { path: cleanPath, content: '', savedContent: '', updatedAt }] }));
      showThread(threadId);
      actions.openWorkspaceFile(threadId, cleanPath, { preview: false });
      void loadThreadWorkspace(threadId, true);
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
    updateWorkspaceFileContent(threadId, filePath, content) {
      if (!withCanTalk(threadId)) return;
      setFilesByThread((prev) => {
        const list = prev[threadId] ?? [];
        return list.some((f) => f.path === filePath) ? { ...prev, [threadId]: list.map((f) => (f.path === filePath ? { ...f, content } : f)) } : prev;
      });
      actions.pinEditorTab(threadId, filePath);
    },
    saveWorkspaceFile(threadId, filePath) {
      if (!withCanTalk(threadId)) return;
      const target = (read().filesByThread[threadId] ?? []).find((f) => f.path === filePath);
      if (!target) return;
      const previousSaved = target.savedContent;
      const updatedAt = nowTime();
      setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, savedContent: f.content, updatedAt } : f)) }));
      if (connected) {
        void api.apiPutWorkspaceFile(threadId, filePath, target.content, target.etag ? { ifMatch: target.etag, expectedVersion: target.etag } : undefined)
          .then((srv) => {
            if (srv?.etag) {
              setFilesByThread((prev) => ({
                ...prev,
                [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, etag: srv.etag } : f)),
              }));
            }
            return loadThreadWorkspace(threadId, true);
          })
          .catch((err) => {
            if (err instanceof api.ApiError && err.status === 409) {
              setFilesByThread((prev) => ({
                ...prev,
                [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, savedContent: previousSaved } : f)),
              }));
              reportError(`Conflict saving ${filePath}: file was modified on disk (409). Reloaded latest version.`);
              void loadThreadWorkspace(threadId, true);
              return;
            }
            handleMutationFailure(err);
          });
      }
    },
    createWorkspaceFile(threadId, filePath, initialContent) {
      const clean = stripSlashes(filePath);
      if (!withCanTalk(threadId) || !clean) return false;
      const exists = (read().filesByThread[threadId] ?? []).some((f) => f.path === clean);
      if (!exists) {
        const content = initialContent ?? '';
        const updatedAt = nowTime();
        setFilesByThread((prev) => ({ ...prev, [threadId]: [...(prev[threadId] ?? []), { path: clean, content, savedContent: content, updatedAt }] }));
        if (connected) {
          void api.apiPutWorkspaceFile(threadId, clean, content)
            .then(() => loadThreadWorkspace(threadId, true))
            .catch((err) => handleMutationFailure(err));
        }
      }
      actions.openWorkspaceFile(threadId, clean, { preview: false });
      return !exists;
    },
    createWorkspaceFolder(threadId, folderPath) {
      const clean = stripSlashes(folderPath);
      if (!withCanTalk(threadId) || !clean) return false;
      setFoldersByThread((prev) => { const list = prev[threadId] ?? []; return list.includes(clean) ? prev : { ...prev, [threadId]: [...list, clean] }; });
      if (connected) {
        void api.apiCreateWorkspaceFolder(threadId, clean)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch((err) => handleMutationFailure(err));
      }
      return true;
    },
    renameWorkspaceEntry(threadId, fromPath, toPath) {
      const from = stripSlashes(fromPath);
      const to = stripSlashes(toPath);
      if (!withCanTalk(threadId) || !from || !to || from === to) return false;
      const existingFiles = read().filesByThread[threadId] ?? [];
      if (existingFiles.some((f) => f.path === to || (f.path.startsWith(`${to}/`) && !f.path.startsWith(`${from}/`)))) return false;
      const remap = (path: string) => remapPath(path, from, to);
      const updatedAt = nowTime();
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
      if (connected) {
        void api.apiRenameWorkspaceEntry(threadId, from, to)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch((err) => handleMutationFailure(err));
      }
      return true;
    },
    deleteWorkspaceEntries(threadId, paths) {
      const targets = paths.map(stripSlashes).filter(Boolean);
      if (!withCanTalk(threadId) || !targets.length) return false;
      const matches = (c: string) => targets.some((t) => c === t || c.startsWith(`${t}/`));
      const removed = (read().filesByThread[threadId] ?? []).filter((f) => matches(f.path)).map((f) => f.path);
      setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((f) => !matches(f.path)) }));
      setFoldersByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((d) => !matches(d)) }));
      if (removed.length) actions.closeEditorTabs(threadId, removed);
      if (connected) {
        void api.apiDeleteWorkspaceEntries(threadId, targets)
          .then(() => loadThreadWorkspace(threadId, true))
          .catch((err) => handleMutationFailure(err));
      }
      return true;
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
