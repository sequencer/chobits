import { memo, useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from 'react';
import { Breadcrumb, BreadcrumbItem, Button } from '@carbon/react';
import { FastTabs } from '../../components/FastCarbon';
import { ArrowUp, At, CollapseAll, Compare, Copy, DocumentAdd, Download, Edit, FolderAdd, FolderOpen, TrashCan, View, ViewOff } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { LETTERS, markWords, type GitMark, type GitMarks, type GitStatus } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, crumbs, join, parent, relative, within } from '../../files/paths';
import { entryRows, rangeOf, shownFolders, treeRows } from '../../files/tree-model';
import { buildWorkspaceListings, deriveWorkspaceGitRepos } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread, WorkspaceFile } from '../../types/models';
import { copyToClipboard, downloadTextFile } from './editorUtils';
import { DRAGGED_PATHS, FileTree, menuAction, ToolBtn, type Choosing, type ContextMenuAction } from './FileTree';
import { GitBranchPopover } from './GitBranchPopover';
import { LineCounts } from './LineCounts';
import { treeMeasures } from './fileTreeMeasures';
import '../../styles/carbon-breadcrumb.scss';
import '../../styles/carbon-tabs.scss';
import './editor.scss';

export interface FileBrowserProps {

  thread: Thread; files: WorkspaceFile[]; activeFile: string | null;
  canTalk: boolean; fontSize: number; onZoom: (step: -1 | 0 | 1) => void;
  gitStatus?: GitStatus; marks?: GitMarks;
}

const EMPTY_FOLDERS: string[] = [];

/** Carbon workspace FileBrowser with Breadcrumb, Files/Changes tabs, toolbar, GitBranchPopover, and virtualized FileTree. */
export const FileBrowser = memo(function FileBrowser({
  thread, files, activeFile, canTalk, fontSize, onZoom, gitStatus: propGitStatus, marks: propMarks,
}: FileBrowserProps) {
  const { locale } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const s = useStudioSelector(
    (st) => ({
      load: st.workspaceLoad?.[thread.id],
      theme: st.theme, extraFolders: st.foldersByThread[thread.id] ?? EMPTY_FOLDERS,
      repo: st.gitByThread[thread.id], slug: st.getThreadWorkspaceSlug(thread),
      revealFileRequest: st.revealFileRequest?.threadId === thread.id ? st.revealFileRequest : null,
    }),
    shallowEqual,
  );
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
  const dragged = useRef<string[] | undefined>(undefined);

  useEffect(() => { setFolder(repoRoot); setCreating(undefined); setRenaming(undefined); setSelected(new Set()); }, [repoRoot]);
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

  const startCreating = useCallback((isDir: boolean, targetParent?: string) => {
    if (!canTalk) return;
    setBrowserTab('files');
    let target = targetParent;
    if (!target) {
      const cur = focused && selected.has(focused) ? focused : [...selected][0];
      const row = cur ? entryByPath.get(cur) : undefined;
      target = row ? (row.folder ? row.path : row.parent) : folder;
    }
    if (target !== folder) setOpenFolders((prev) => new Set([...prev, target]));
    setRenaming(undefined); setCreating({ parent: target, folder: isDir });
  }, [canTalk, entryByPath, focused, folder, selected]);

  const handleDelete = useCallback((pathsAbs: string[]) => {
    if (!canTalk || !pathsAbs.length) return;
    const rels = pathsAbs.map((p) => relative(p, repoRoot)).filter((p): p is string => Boolean(p));
    if (rels.length) { actions.deleteWorkspaceEntries(thread.id, rels); setSelected(new Set()); }
  }, [actions, canTalk, repoRoot, thread.id]);

  const handleCreate = (parentAbs: string, name: string, isDir: boolean): boolean => {
    const targetAbs = join(parentAbs, name);
    const relPath = canTalk ? relative(targetAbs, repoRoot) : undefined;
    if (!relPath) return false;
    const ok = isDir ? actions.createWorkspaceFolder(thread.id, relPath) : actions.createWorkspaceFile(thread.id, relPath, '');
    setCreating(undefined);
    if (ok) { setSelected(new Set([targetAbs])); setFocused(targetAbs); }
    return true;
  };

  const handleRename = (pathAbs: string, newName: string): boolean => {
    const targetAbs = join(parent(pathAbs), newName);
    const fromRel = canTalk ? relative(pathAbs, repoRoot) : undefined;
    const toRel = canTalk ? relative(targetAbs, repoRoot) : undefined;
    if (!fromRel || !toRel) return false;
    const ok = actions.renameWorkspaceEntry(thread.id, fromRel, toRel);
    if (ok) { setRenaming(undefined); setSelected(new Set([targetAbs])); setFocused(targetAbs); }
    return ok;
  };

  const handleDrop = (intoAbs: string, e: DragEvent) => {
    const raw = canTalk ? e.dataTransfer.getData(DRAGGED_PATHS) : '';
    if (!raw) return;
    dragged.current = undefined;
    try {
      for (const p of JSON.parse(raw) as string[]) {
        if (parent(p) === intoAbs || within(intoAbs, p)) continue;
        const fromRel = relative(p, repoRoot);
        const toRel = relative(join(intoAbs, basename(p)), repoRoot);
        if (fromRel && toRel) actions.renameWorkspaceEntry(thread.id, fromRel, toRel);
      }
      if (intoAbs !== folder) setOpenFolders((prev) => new Set([...prev, intoAbs]));
    } catch { /* ignore invalid drag payload */ }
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
      if (mark && mark.kind !== 'ignored' && gitModel.getHeadText(relPath) !== undefined) {
        list.push(menuAction('compare', t('ctxCompareChanges'), () => actions.openWorkspaceFile(thread.id, relPath, { preview: false, compare: true }), Compare));
      }
    }
    if (single && firstRow.folder && canTalk) {
      list.push(
        menuAction('new-file', t('newFileBtn'), () => startCreating(false, firstRow.path), DocumentAdd),
        menuAction('new-folder', t('newFolderBtn'), () => startCreating(true, firstRow.path), FolderAdd),
      );
    }
    if (single && relPath && canTalk) list.push(menuAction('mention', t('ctxMention'), () => actions.insertTextIntoComposer(thread.id, `chobits-file://${relPath} `), At));
    let div = list.length > 0;
    if (single && canTalk) { list.push(menuAction('rename', t('ctxRename'), () => { setCreating(undefined); setRenaming(firstRow.path); }, Edit, { hasDivider: div })); div = false; }
    if (relPath) { list.push(menuAction('copy-path', t('ctxCopyPath'), () => void copyToClipboard(relPath), Copy, { hasDivider: div })); div = false; }
    if (singleFile) list.push(menuAction('download', t('ctxDownload'), () => downloadTextFile(basename(singleFile.path), singleFile.content), Download, { hasDivider: div }));
    if (canTalk) list.push(menuAction('delete', t('ctxDelete'), () => handleDelete(pathsAbs), TrashCan, { danger: true, hasDivider: list.length > 0 }));
    return list;
  }, [actions, canTalk, entryByPath, fileByPath, gitModel, handleDelete, marks, repoRoot, startCreating, t, thread.id]);

  const buildRootMenuActions = (): ContextMenuAction[] =>
    canTalk ? [
      menuAction('root-new-file', t('newFileBtn'), () => startCreating(false, folder), DocumentAdd),
      menuAction('root-new-folder', t('newFolderBtn'), () => startCreating(true, folder), FolderAdd),
    ] : [];

  const { style: listMeasures } = treeMeasures(fontSize, false);
  const shownOpenCount = useMemo(() => shownFolders(folder, listings, openFolders).length - 1, [folder, listings, openFolders]);

  return (
    <aside className="cb-file-browser" aria-label={t('browseWorkdirTitle')}>
      {s.load?.pending && <p className="cb-workspace-notice" role="status">{git('loading')}</p>}
      {s.load?.error && <div className="cb-workspace-notice">
        <p role="alert">{git('failed')} · {s.load.error}</p>
        <Button size="sm" kind="tertiary" onClick={() => void actions.loadThreadWorkspace(thread.id, true)}>{git('retry')}</Button>
      </div>}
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
            {canTalk && <><ToolBtn icon={DocumentAdd} label={t('newFileBtn')} onClick={() => startCreating(false)} /><ToolBtn icon={FolderAdd} label={t('newFolderBtn')} onClick={() => startCreating(true)} /></>}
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
    </aside>
  );
});
