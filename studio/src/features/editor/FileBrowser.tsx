import { memo, useCallback, useEffect, useId, useMemo, useRef, useState, type DragEvent } from 'react';
import { Breadcrumb, BreadcrumbItem, Button, InlineNotification, Modal, TextInput } from '@carbon/react';
import { FastTabs } from '../../components/FastCarbon';
import { ArrowUp, At, CollapseAll, Compare, Copy, Download, Edit, FolderAdd, FolderOpen, TrashCan, Upload, View, ViewOff } from '@carbon/icons-react';
import { ApiError, apiDownloadWorkspaceFile, apiUploadWorkspaceFile } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { LETTERS, markWords, type GitMark, type GitMarks, type GitStatus } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, crumbs, join, parent, relative, within } from '../../files/paths';
import { entryRows, rangeOf, shownFolders, treeRows } from '../../files/tree-model';
import { buildWorkspaceListings, deriveWorkspaceGitRepos } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { formatWorkspaceLink, sanitizeUploadBasename, validateWorkspaceUploadPath } from '../../lib/workspaceLink';
import type { Thread, WorkspaceFile } from '../../types/models';
import { copyToClipboard, downloadBlobFile, downloadTextFile } from './editorUtils';
import { DRAGGED_PATHS, FileTree, menuAction, ToolBtn, type Choosing, type ContextMenuAction } from './FileTree';
import { GitBranchPopover } from './GitBranchPopover';
import { LineCounts } from './LineCounts';
import { treeMeasures } from './fileTreeMeasures';
import '../../styles/carbon-breadcrumb.scss';
import '../../styles/carbon-modal.scss';
import '../../styles/carbon-tabs.scss';
import './editor.scss';

export interface FileBrowserProps {
  thread: Thread; files: WorkspaceFile[]; activeFile: string | null;
  canTalk: boolean; fontSize: number; onZoom: (step: -1 | 0 | 1) => void;
  gitStatus?: GitStatus; marks?: GitMarks;
}

interface CollisionPrompt {
  file: File;
  collidedPath: string;
  draftPath: string;
  remaining: { file: File; destPath: string }[];
  error?: string;
}

const EMPTY_FOLDERS: string[] = [];

/** Carbon workspace FileBrowser with Breadcrumb, Files/Changes tabs, toolbar, GitBranchPopover, create-only Upload, and virtualized FileTree. */
export const FileBrowser = memo(function FileBrowser({
  thread, files, activeFile, canTalk, fontSize, onZoom, gitStatus: propGitStatus, marks: propMarks,
}: FileBrowserProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const collisionInputId = useId();
  const s = useStudioSelector(
    (st) => ({
      load: st.workspaceLoad?.[thread.id],
      backendConnected: st.backendConnected,
      workspaceOrigin: st.workspaceOrigin,
      workspaceReadiness: st.serviceReadiness?.workspace,
      theme: st.theme, extraFolders: st.foldersByThread[thread.id] ?? EMPTY_FOLDERS,
      repo: st.gitByThread[thread.id], slug: st.getThreadWorkspaceSlug(thread),
      revealFileRequest: st.revealFileRequest?.threadId === thread.id ? st.revealFileRequest : null,
    }),
    shallowEqual,
  );
  const workspaceDisabled = s.workspaceOrigin === null || s.workspaceReadiness === 'disabled';
  const workspaceUnavailable = !workspaceDisabled && s.workspaceReadiness === 'unavailable';
  const canMutateWorkspace = canTalk && !workspaceDisabled;
  const actions = useStudioActions();
  const dark = s.theme === 'dark';
  const repoRoot = `/workspaces/${s.slug}`;

  const [folder, setFolder] = useState(repoRoot);
  const [browserTab, setBrowserTab] = useState<'files' | 'changes'>('files');
  const [openFolders, setOpenFolders] = useState<ReadonlySet<string>>(() => new Set());
  const [showHidden, setShowHidden] = useState(false);
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [anchor, setAnchor] = useState<string | undefined>(undefined);
  const [focused, setFocused] = useState<string | undefined>(undefined);
  const [creating, setCreating] = useState<{ parent: string; folder: boolean } | undefined>(undefined);
  const [renaming, setRenaming] = useState<string | undefined>(undefined);
  const [dropTarget, setDropTarget] = useState<string | undefined>(undefined);
  const [uploading, setUploading] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [failedUploads, setFailedUploads] = useState<{ file: File; destPath: string }[]>([]);
  const [collision, setCollision] = useState<CollisionPrompt | null>(null);
  const dragged = useRef<string[] | undefined>(undefined);
  const uploadInputRef = useRef<HTMLInputElement | null>(null);
  const uploadTargetDirRef = useRef<string>(repoRoot);

  useEffect(() => { setFolder(repoRoot); setCreating(undefined); setRenaming(undefined); setSelected(new Set()); setActionError(null); }, [repoRoot]);
  useEffect(() => { if (activeFile) setFocused(join(repoRoot, activeFile)); }, [activeFile, repoRoot]);

  const fileByPath = useMemo(() => new Map(files.map((f) => [f.path, f])), [files]);
  const gitModel = useMemo(() => deriveWorkspaceGitRepos(repoRoot, files, s.repo), [repoRoot, files, s.repo]);
  const activeGitRepo = useMemo(() => gitModel.findRepoForPath(folder), [gitModel, folder]);
  const activeGitStatus = propGitStatus ?? activeGitRepo?.status;
  const marks = propMarks ?? gitModel.marks;
  const hasAnyGit = Boolean(propGitStatus) || gitModel.hasGitRepos;
  const revealObj = useMemo(() => (s.revealFileRequest ? { path: join(repoRoot, s.revealFileRequest.path), nonce: s.revealFileRequest.nonce } : undefined), [repoRoot, s.revealFileRequest]);

  useEffect(() => {
    if (!hasAnyGit && browserTab === 'changes') setBrowserTab('files');
  }, [hasAnyGit, browserTab]);

  useEffect(() => {
    if (!revealObj) return;
    setBrowserTab('files');
    const target = revealObj.path;
    if (!within(target, folder)) setFolder(repoRoot);
    setOpenFolders((prev) => {
      const next = new Set(prev);
      for (let c = parent(target); c && c !== repoRoot && within(c, repoRoot); c = parent(c)) next.add(c);
      return next;
    });
    setSelected(new Set([target])); setAnchor(target); setFocused(target);
  }, [folder, repoRoot, revealObj]);

  const listings = useMemo(() => buildWorkspaceListings(repoRoot, files, s.extraFolders), [repoRoot, files, s.extraFolders]);
  const rows = useMemo(() => treeRows({ root: folder, listings, open: openFolders, hidden: showHidden, creating }), [folder, listings, openFolders, showHidden, creating]);
  const visibleEntries = useMemo(() => entryRows(rows), [rows]);
  const entryByPath = useMemo(() => new Map(visibleEntries.map((r) => [r.path, r])), [visibleEntries]);
  const rowMarksMap = useMemo(() => {
    const map = new Map<string, GitMark>();
    for (const row of visibleEntries) { const m = marks.get(row.path, row.folder); if (m) map.set(row.path, m); }
    return map;
  }, [marks, visibleEntries]);
  const visibleRepoGroups = useMemo(() => {
    if (propGitStatus) {
      const changes = propGitStatus.changes.filter((c) => c.kind !== 'ignored');
      return changes.length > 0 || gitModel.repos.length === 0 ? [{ key: '', root: '', status: propGitStatus, changes, repo: undefined }] : [];
    }
    return gitModel.repos.map((r) => ({
      key: r.root,
      root: r.root,
      status: r.status,
      changes: r.status.changes.filter((c) => c.kind !== 'ignored'),
      repo: r,
    }));
  }, [propGitStatus, gitModel.repos]);
  const totalVisibleChanges = useMemo(() => visibleRepoGroups.reduce((acc, g) => acc + g.changes.length, 0), [visibleRepoGroups]);
  const crumbChain = useMemo(() => {
    const rel = relative(folder, repoRoot) ?? '';
    return [{ name: s.slug, path: repoRoot }, ...(rel ? crumbs(rel) : []).map((c) => ({ name: c.name, path: join(repoRoot, c.path) }))];
  }, [folder, repoRoot, s.slug]);

  const go = (next: string) => { setFolder(within(next, repoRoot) ? next : repoRoot); setCreating(undefined); setRenaming(undefined); setSelected(new Set()); };
  const toggleFolder = (path: string, isOpen: boolean) => setOpenFolders((prev) => { const next = new Set(prev); if (isOpen) next.add(path); else next.delete(path); return next; });

  const choose = (path: string, how: Choosing) => {
    if (how.range) {
      const from = anchor ?? focused ?? path;
      const range = rangeOf(rows, from, path);
      setSelected(new Set(range.length ? range : [path]));
      if (!anchor) setAnchor(from);
    } else if (how.toggle) {
      setSelected((prev) => { const next = new Set(prev); if (next.has(path)) next.delete(path); else next.add(path); return next; });
      setAnchor(path);
    } else { setSelected(new Set([path])); setAnchor(path); }
  };

  const resolveSelectedDir = useCallback((targetParent?: string): string => {
    if (targetParent) return targetParent;
    const cur = focused && selected.has(focused) ? focused : [...selected][0];
    const row = cur ? entryByPath.get(cur) : undefined;
    return row ? (row.folder ? row.path : row.parent) : folder;
  }, [entryByPath, focused, folder, selected]);

  const startCreatingFolder = useCallback((targetParent?: string) => {
    if (!canTalk) return;
    setBrowserTab('files');
    const target = resolveSelectedDir(targetParent);
    if (target !== folder) setOpenFolders((prev) => new Set([...prev, target]));
    setRenaming(undefined); setCreating({ parent: target, folder: true });
  }, [canTalk, folder, resolveSelectedDir]);

  const uploadQueue = useCallback(async (items: { file: File; destPath: string }[]) => {
    if (!canMutateWorkspace || items.length === 0) return;
    setUploadError(null);
    setFailedUploads([]);
    setUploading(true);
    let uploadedAny = false;
    const failed: { file: File; destPath: string }[] = [];
    try {
      for (let i = 0; i < items.length; i += 1) {
        const entry = items[i]!;
        const validPath = validateWorkspaceUploadPath(entry.destPath);
        if (!validPath) {
          setUploadError(`${entry.destPath}: ${t('uploadInvalidPath')}`);
          continue;
        }
        try {
          await apiUploadWorkspaceFile(thread.id, validPath, entry.file);
          uploadedAny = true;
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) {
            if (uploadedAny) void actions.loadThreadWorkspace(thread.id, true);
            setCollision({
              file: entry.file,
              collidedPath: validPath,
              draftPath: validPath,
              remaining: items.slice(i + 1),
            });
            return;
          }
          failed.push(entry);
          setUploadError(formatServiceErrorMessage(err, locale));
        }
      }
      if (failed.length > 0) setFailedUploads(failed);
      if (uploadedAny) void actions.loadThreadWorkspace(thread.id, true);
    } finally {
      setUploading(false);
      if (uploadInputRef.current) uploadInputRef.current.value = '';
    }
  }, [actions, canMutateWorkspace, locale, t, thread.id]);

  const startUploadToFolder = useCallback((targetDir?: string) => {
    if (!canTalk || uploading) return;
    uploadTargetDirRef.current = resolveSelectedDir(targetDir);
    uploadInputRef.current?.click();
  }, [canTalk, resolveSelectedDir, uploading]);

  const handleUploadFilesToDir = useCallback((targetDirAbs: string, fileList: FileList | File[]) => {
    const relDir = relative(targetDirAbs, repoRoot) ?? '';
    const queue = Array.from(fileList).map((file) => {
      const safeName = sanitizeUploadBasename(file.name);
      return { file, destPath: relDir ? `${relDir}/${safeName}` : safeName };
    });
    if (targetDirAbs !== folder) setOpenFolders((prev) => new Set([...prev, targetDirAbs]));
    void uploadQueue(queue);
  }, [folder, repoRoot, uploadQueue]);

  const handleCollisionSubmit = async () => {
    if (!collision || uploading) return;
    const validPath = validateWorkspaceUploadPath(collision.draftPath);
    if (!validPath) {
      setCollision((prev) => (prev ? { ...prev, error: t('uploadInvalidPath') } : null));
      return;
    }
    setUploading(true);
    try {
      await apiUploadWorkspaceFile(thread.id, validPath, collision.file);
      const rest = collision.remaining;
      setCollision(null);
      void actions.loadThreadWorkspace(thread.id, true);
      if (rest.length > 0) {
        setUploading(false);
        void uploadQueue(rest);
        return;
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        setCollision((prev) => (prev ? { ...prev, collidedPath: validPath, error: t('uploadCollisionTitle') } : null));
      } else {
        setCollision((prev) => (prev ? { ...prev, error: formatServiceErrorMessage(err, locale) } : null));
      }
    } finally {
      setUploading(false);
    }
  };

  const handleCollisionSkip = () => {
    if (!collision) return;
    const rest = collision.remaining;
    setCollision(null);
    if (rest.length > 0) void uploadQueue(rest);
  };

  const handleDownloadFile = useCallback(async (file: WorkspaceFile) => {
    if (!s.backendConnected) {
      downloadTextFile(basename(file.path), file.content);
      return;
    }
    try {
      const blob = await apiDownloadWorkspaceFile(thread.id, file.path);
      downloadBlobFile(basename(file.path), blob);
    } catch (err) {
      setUploadError(formatServiceErrorMessage(err, locale));
    }
  }, [locale, s.backendConnected, thread.id]);

  const handleDelete = useCallback((pathsAbs: string[]) => {
    if (!canTalk || !pathsAbs.length) return;
    const rels = pathsAbs.map((p) => relative(p, repoRoot)).filter((p): p is string => Boolean(p));
    if (!rels.length) return;
    setActionError(null);
    void actions.deleteWorkspaceEntries(thread.id, rels).then((res) => {
      if (res.ok) setSelected(new Set());
      else if (res.error) setActionError(res.error);
    });
  }, [actions, canTalk, repoRoot, thread.id]);

  const handleCreate = async (parentAbs: string, name: string, isDir: boolean): Promise<boolean> => {
    if (!isDir) { setCreating(undefined); return false; }
    const targetAbs = join(parentAbs, name);
    const relPath = canTalk ? relative(targetAbs, repoRoot) : undefined;
    if (!relPath) return false;
    setActionError(null);
    const res = await actions.createWorkspaceFolder(thread.id, relPath);
    if (res.ok) {
      setCreating(undefined);
      setSelected(new Set([targetAbs]));
      setFocused(targetAbs);
      return true;
    }
    setActionError(res.error ?? t('workspaceActionErrorTitle'));
    return false;
  };

  const handleRename = async (pathAbs: string, newName: string): Promise<boolean> => {
    const targetAbs = join(parent(pathAbs), newName);
    const fromRel = canTalk ? relative(pathAbs, repoRoot) : undefined;
    const toRel = canTalk ? relative(targetAbs, repoRoot) : undefined;
    if (!fromRel || !toRel) return false;
    setActionError(null);
    const res = await actions.renameWorkspaceEntry(thread.id, fromRel, toRel);
    if (res.ok) {
      setRenaming(undefined);
      setSelected(new Set([targetAbs]));
      setFocused(targetAbs);
      return true;
    }
    setActionError(res.error ?? t('workspaceActionErrorTitle'));
    return false;
  };

  const handleDrop = (intoAbs: string, e: DragEvent) => {
    if (!canTalk) return;
    const raw = e.dataTransfer.getData(DRAGGED_PATHS);
    if (raw) {
      dragged.current = undefined;
      try {
        const items = JSON.parse(raw) as string[];
        setActionError(null);
        const moves: Promise<{ ok: boolean; error?: string }>[] = [];
        for (const p of items) {
          if (parent(p) === intoAbs || within(intoAbs, p)) continue;
          const fromRel = relative(p, repoRoot);
          const toRel = relative(join(intoAbs, basename(p)), repoRoot);
          if (fromRel && toRel) {
            moves.push(actions.renameWorkspaceEntry(thread.id, fromRel, toRel));
          }
        }
        if (moves.length > 0) {
          void Promise.all(moves).then((results) => {
            const errors = Array.from(
              new Set(results.filter((r) => !r.ok && r.error).map((r) => r.error!)),
            );
            if (errors.length > 0) setActionError(errors.join(' · '));
          });
        }
        if (intoAbs !== folder) setOpenFolders((prev) => new Set([...prev, intoAbs]));
      } catch { /* ignore invalid drag payload */ }
      return;
    }
    if (e.dataTransfer.files && e.dataTransfer.files.length > 0) {
      handleUploadFilesToDir(intoAbs, e.dataTransfer.files);
    }
  };

  const buildRowMenuActions = useCallback((pathsAbs: string[]): ContextMenuAction[] => {
    const firstAbs = pathsAbs[0];
    const firstRow = firstAbs ? entryByPath.get(firstAbs) : undefined;
    const single = pathsAbs.length === 1 && firstRow !== undefined;
    const relPath = firstAbs ? relative(firstAbs, repoRoot) : undefined;
    const mark = single ? marks.get(firstRow.path, firstRow.folder) : undefined;
    const singleFile = single && !firstRow.folder && relPath ? fileByPath.get(relPath) : undefined;
    const list: ContextMenuAction[] = [];

    if (single && !firstRow.folder && relPath) {
      list.push(menuAction('keep-open', t('ctxKeepOpen'), () => actions.openWorkspaceFile(thread.id, relPath, { preview: false }), FolderOpen));
      if (mark && mark.kind !== 'ignored' && !singleFile?.isBinary && !singleFile?.tooLarge && gitModel.getHeadText(relPath) !== undefined) {
        list.push(menuAction('compare', t('ctxCompareChanges'), () => actions.openWorkspaceFile(thread.id, relPath, { preview: false, compare: true }), Compare));
      }
    }
    if (single && firstRow.folder && canTalk) {
      list.push(
        menuAction('upload-here', t('ctxUploadHere'), () => startUploadToFolder(firstRow.path), Upload),
        menuAction('new-folder', t('newFolderBtn'), () => startCreatingFolder(firstRow.path), FolderAdd),
      );
    }
    if (single && relPath && canTalk) list.push(menuAction('mention', t('ctxMention'), () => actions.insertTextIntoComposer(thread.id, `${formatWorkspaceLink(relPath)} `), At));
    let div = list.length > 0;
    if (single && canTalk) { list.push(menuAction('rename', t('ctxRename'), () => { setCreating(undefined); setRenaming(firstRow.path); }, Edit, { hasDivider: div })); div = false; }
    if (relPath) { list.push(menuAction('copy-path', t('ctxCopyPath'), () => void copyToClipboard(relPath), Copy, { hasDivider: div })); div = false; }
    if (singleFile) list.push(menuAction('download', t('ctxDownload'), () => void handleDownloadFile(singleFile), Download, { hasDivider: div }));
    if (canTalk) list.push(menuAction('delete', t('ctxDelete'), () => handleDelete(pathsAbs), TrashCan, { danger: true, hasDivider: list.length > 0 }));
    return list;
  }, [actions, canTalk, entryByPath, fileByPath, gitModel, handleDelete, handleDownloadFile, marks, repoRoot, startCreatingFolder, startUploadToFolder, t, thread.id]);

  const buildRootMenuActions = (): ContextMenuAction[] =>
    canTalk ? [
      menuAction('root-upload', t('ctxUploadHere'), () => startUploadToFolder(folder), Upload),
      menuAction('root-new-folder', t('newFolderBtn'), () => startCreatingFolder(folder), FolderAdd),
    ] : [];

  const { style: listMeasures } = treeMeasures(fontSize, false);
  const shownOpenCount = useMemo(() => shownFolders(folder, listings, openFolders).length - 1, [folder, listings, openFolders]);

  return (
    <aside className="cb-file-browser" aria-label={t('browseWorkdirTitle')}>
      <input
        ref={uploadInputRef}
        type="file"
        multiple
        hidden
        aria-hidden="true"
        onChange={(e) => {
          if (e.target.files && e.target.files.length > 0) {
            handleUploadFilesToDir(uploadTargetDirRef.current, e.target.files);
          }
        }}
      />
      {workspaceDisabled && (
        <div className="cb-workspace-notice" data-testid="workspace-disabled-notice">
          <InlineNotification kind="info" lowContrast hideCloseButton title={tStore('serviceDisabledWorkspace')} subtitle={tStore('workspaceDisabledError')} />
        </div>
      )}
      {workspaceUnavailable && !s.load?.error && (
        <div className="cb-workspace-notice" data-testid="workspace-unavailable-notice">
          <InlineNotification kind="warning" lowContrast hideCloseButton title={tStore('serviceDegradedWorkspace')} subtitle={tStore('workspaceUnavailableError')} />
          <Button size="sm" kind="tertiary" onClick={() => void actions.loadThreadWorkspace(thread.id, true)}>{git('retry')}</Button>
        </div>
      )}
      {s.load?.pending && <p className="cb-workspace-notice" role="status">{git('loading')}</p>}
      {s.load?.error && !workspaceDisabled && (
        <div className="cb-workspace-notice" data-testid="workspace-load-error">
          <InlineNotification kind="error" lowContrast hideCloseButton title={git('failed')} subtitle={s.load.error} />
          <Button size="sm" kind="ghost" onClick={() => void actions.loadThreadWorkspace(thread.id, true)}>{git('retry')}</Button>
        </div>
      )}
      {actionError && (
        <div className="cb-workspace-notice" data-testid="workspace-action-error">
          <InlineNotification kind="error" lowContrast title={t('workspaceActionErrorTitle')} subtitle={actionError} onCloseButtonClick={() => setActionError(null)} />
        </div>
      )}
      {uploadError && (
        <div className="cb-workspace-notice" data-testid="workspace-upload-error">
          <InlineNotification kind="error" lowContrast title={uploadError} onCloseButtonClick={() => { setUploadError(null); setFailedUploads([]); }} />
          {failedUploads.length > 0 && (
            <Button size="sm" kind="tertiary" disabled={uploading} onClick={() => void uploadQueue(failedUploads)}>
              {tStore('retryUploadBtn')}
            </Button>
          )}
        </div>
      )}
      <div className="cb-path-bar">
        {folder !== repoRoot && <ToolBtn icon={ArrowUp} label={t('goParentFolder')} onClick={() => go(parent(folder))} />}
        <Breadcrumb noTrailingSlash aria-label={t('browseWorkdirTitle')}>
          {crumbChain.map((crumb, idx) => (
            <BreadcrumbItem key={crumb.path} isCurrentPage={idx === crumbChain.length - 1}>
              {idx === crumbChain.length - 1 ? <span className="cb-crumb-current">{crumb.name}</span> : <button type="button" className="cb-crumb-btn" onClick={() => go(crumb.path)}>{crumb.name}</button>}
            </BreadcrumbItem>
          ))}
        </Breadcrumb>
      </div>

      {hasAnyGit && (
        <div className="cb-browser-switcher">
          <FastTabs
            selectedIndex={browserTab === 'files' ? 0 : 1}
            onChange={({ selectedIndex }) => setBrowserTab(selectedIndex === 1 ? 'changes' : 'files')}
            ariaLabel={t('filesTabFiles')}
            size="sm"
            tabs={[
              `${t('filesTabFiles')} (${files.length})`,
              totalVisibleChanges > 0 ? `${t('filesTabChanges')} (${totalVisibleChanges})` : t('filesTabChanges'),
            ]}
          />
        </div>
      )}

      <div className="cb-file-toolbar" role="toolbar" aria-label={t('filesTabFiles')}>
        {browserTab === 'files' && (
          <>
            {canMutateWorkspace && (
              <>
                <ToolBtn icon={Upload} label={t('uploadToFolderBtn')} disabled={uploading} onClick={() => startUploadToFolder()} />
                <ToolBtn icon={FolderAdd} label={t('newFolderBtn')} onClick={() => startCreatingFolder()} />
              </>
            )}
            <ToolBtn icon={showHidden ? ViewOff : View} label={showHidden ? t('hideHiddenFiles') : t('showHiddenFiles')} isSelected={showHidden} onClick={() => setShowHidden((p) => !p)} />
            <ToolBtn icon={CollapseAll} label={t('collapseFolders')} disabled={shownOpenCount <= 0} onClick={() => setOpenFolders(new Set())} />
          </>
        )}
        <span className="cb-file-toolbar-spacer" />
        {activeGitStatus && <GitBranchPopover status={activeGitStatus} />}
      </div>

      {browserTab === 'files' ? (
        <FileTree
          rows={rows} marks={rowMarksMap} dark={dark} fontSize={fontSize} onZoom={onZoom}
          root={folder} rootName={basename(folder) || s.slug}
          selected={selected} focused={focused} renaming={renaming} dropTarget={dropTarget} reveal={revealObj}
          menuActions={buildRowMenuActions} rootMenuActions={buildRootMenuActions}
          onChoose={choose} onClear={() => setSelected(new Set())} onSelectAll={() => setSelected(new Set(visibleEntries.map((r) => r.path)))}
          onFocus={setFocused} onToggle={toggleFolder}
          onOpen={(row, how) => { const rel = relative(row.path, repoRoot); if (rel) actions.openWorkspaceFile(thread.id, rel, { preview: how.preview }); }}
          onStartRename={(pathAbs) => { if (canTalk) { setCreating(undefined); setRenaming(pathAbs); } }}
          onRename={handleRename} onRenameDone={() => setRenaming(undefined)}
          onCreate={handleCreate} onCreateDone={() => setCreating(undefined)} onDelete={handleDelete}
          onDragPaths={(paths) => { dragged.current = paths; }}
          onDropTarget={(into) => setDropTarget(into && dragged.current?.some((p) => within(into, p) || parent(p) === into) ? undefined : into)}
          onDrop={handleDrop} empty={<p className="cb-empty-folder">{t('emptyWorkdir')}</p>}
        />
      ) : (
        <div className="cb-file-tree" style={listMeasures}>
          {totalVisibleChanges > 0 ? (
            visibleRepoGroups.filter((g) => g.changes.length > 0).map((group) => (
              <div key={group.key || '__root__'} className="cb-changes-group">
                {visibleRepoGroups.length > 1 && (
                  <div className="cb-changes-group-header">
                    <span className="cb-changes-group-name">{group.root || s.slug}</span>
                    <GitBranchPopover status={group.status} />
                  </div>
                )}
                <ul className="cb-changes-list">
                  {group.changes.map((change) => {
                    const wsPath = group.root ? join(group.root, change.path) : change.path;
                    const headText = group.repo ? group.repo.entry.headFiles[change.from ?? change.path] : gitModel.getHeadText(change.from ?? wsPath);
                    const fileContent = fileByPath.get(wsPath)?.content;
                    const counts = group.repo
                      ? gitModel.getLineStats(group.repo, change.path, headText, fileContent)
                      : { added: 0, removed: 0 };
                    const name = basename(change.path);
                    const dir = parent(wsPath);
                    const markSaid = markWords({ kind: change.kind, own: true }, false, locale);
                    return (
                      <li key={wsPath} className="cb-file-tree-row cb-changes-row" data-git={change.kind} aria-selected={activeFile === wsPath} title={`${wsPath} · ${markSaid}`}>
                        <button type="button" className="cb-changes-entry" onClick={() => actions.openWorkspaceFile(thread.id, wsPath, { preview: false, compare: headText !== undefined })}>
                          <img className="cb-file-tree-icon" src={iconUrl(fileIconName(name), dark)} alt="" draggable={false} />
                          <span className="cb-file-tree-name">{name}{dir ? <span className="cb-changes-folder">{dir}</span> : null}</span>
                          {(counts.added > 0 || counts.removed > 0) && <LineCounts added={counts.added} removed={counts.removed} />}
                          <span className="cb-file-tree-git" aria-label={markSaid}>{LETTERS[change.kind]}</span>
                        </button>
                      </li>
                    );
                  })}
                </ul>
              </div>
            ))
          ) : (
            <p className="cb-empty-folder">{t('gitCleanState')}</p>
          )}
        </div>
      )}

      {collision && (
        <Modal
          open
          size="sm"
          modalHeading={t('uploadCollisionTitle')}
          primaryButtonText={t('uploadRetryBtn')}
          secondaryButtonText={t('uploadSkipBtn')}
          primaryButtonDisabled={uploading || !validateWorkspaceUploadPath(collision.draftPath)}
          shouldSubmitOnEnter
          onRequestClose={handleCollisionSkip}
          onSecondarySubmit={handleCollisionSkip}
          onRequestSubmit={() => void handleCollisionSubmit()}
        >
          <p className="cb-modal-desc">{t('uploadCollisionDesc', { path: collision.collidedPath })}</p>
          <TextInput
            data-modal-primary-focus
            id={collisionInputId}
            labelText={t('uploadDestPathLabel')}
            value={collision.draftPath}
            invalid={Boolean(collision.error)}
            invalidText={collision.error}
            onChange={(e) => setCollision((prev) => (prev ? { ...prev, draftPath: e.target.value, error: undefined } : null))}
          />
          <Button kind="ghost" size="sm" onClick={() => setCollision(null)}>{tc('cancel')}</Button>
        </Modal>
      )}
    </aside>
  );
});
