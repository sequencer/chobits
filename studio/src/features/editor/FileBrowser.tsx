import { useEffect, useMemo, useRef, useState, type DragEvent } from 'react';
import {
  ArrowUp,
  AtSign,
  ChevronsDownUp,
  Copy,
  Download,
  Eye,
  EyeOff,
  FilePlus,
  FolderOpen,
  FolderPlus,
  GitCompareArrows,
  Pencil,
  Trash2,
} from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { LETTERS, gitMarks, markWords, type GitMark } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, crumbs, join, parent, relative, within } from '../../files/paths';
import { entryRows, rangeOf, shownFolders, treeRows } from '../../files/tree-model';
import {
  buildWorkspaceListings,
  deriveWorkspaceGitStatus,
  estimateLineCounts,
} from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread, WorkspaceFile } from '../../types/models';
import { DRAGGED_PATHS, FileTree, type Choosing, type MenuParts } from './FileTree';
import { GitBranchPopover } from './GitBranchPopover';
import { LineCounts } from './LineCounts';
import { treeMeasures } from './fileTreeMeasures';

export interface FileBrowserProps {
  thread: Thread;
  files: WorkspaceFile[];
  activeFile: string | null;
  canTalk: boolean;
  fontSize: number;
  onZoom: (step: -1 | 0 | 1) => void;
}

type BrowserTab = 'files' | 'changes';

function downloadText(filename: string, content: string) {
  const blob = new Blob([content], { type: 'text/plain;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function copyTextSafe(text: string) {
  try {
    await navigator.clipboard?.writeText(text);
  } catch {
    // Ignore clipboard rejection in restricted origins.
  }
}

/**
 * Full meka-studio workspace FileBrowser with breadcrumb PathBar, Material icons,
 * live Git status indicators (`M`/`A`/`U`/`R`/`D` + folder `•`), Files / Changes views,
 * Git branch popover, inline create/rename, drag-and-drop move, and context menu actions.
 */
export function FileBrowser({
  thread,
  files,
  activeFile,
  canTalk,
  fontSize,
  onZoom,
}: FileBrowserProps) {
  const { locale } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const {
    theme,
    foldersByThread,
    gitByThread,
    revealFileRequest,
    getThreadWorkspaceSlug,
    openWorkspaceFile,
    createWorkspaceFile,
    createWorkspaceFolder,
    renameWorkspaceEntry,
    deleteWorkspaceEntries,
    insertTextIntoComposer,
  } = useStudio();

  const dark = theme === 'dark';
  const slug = getThreadWorkspaceSlug(thread);
  const repoRoot = `/workspaces/${slug}`;

  const [folder, setFolder] = useState<string>(repoRoot);
  const [browserTab, setBrowserTab] = useState<BrowserTab>('files');
  const [openFolders, setOpenFolders] = useState<ReadonlySet<string>>(
    () => new Set([join(repoRoot, 'rtl'), join(repoRoot, 'patches'), join(repoRoot, 'src')]),
  );
  const [showHidden, setShowHidden] = useState(false);
  const [selected, setSelected] = useState<ReadonlySet<string>>(() => new Set());
  const [anchor, setAnchor] = useState<string | undefined>(undefined);
  const [focused, setFocused] = useState<string | undefined>(undefined);
  const [creating, setCreating] = useState<{ parent: string; folder: boolean } | undefined>(
    undefined,
  );
  const [renaming, setRenaming] = useState<string | undefined>(undefined);
  const [dropTarget, setDropTarget] = useState<string | undefined>(undefined);
  const dragged = useRef<string[] | undefined>(undefined);

  // Reset root when switching threads
  useEffect(() => {
    setFolder(repoRoot);
    setCreating(undefined);
    setRenaming(undefined);
    setSelected(new Set());
  }, [repoRoot]);

  const extraFolders = foldersByThread[thread.id] ?? [];
  const repo = gitByThread[thread.id];

  const gitStatus = useMemo(
    () => deriveWorkspaceGitStatus(repoRoot, files, repo),
    [repoRoot, files, repo],
  );
  const marks = useMemo(() => gitMarks(gitStatus), [gitStatus]);

  // Expand parent folders and select when revealed from Editor / external trigger
  const revealObj = useMemo(() => {
    if (!revealFileRequest || revealFileRequest.threadId !== thread.id) return undefined;
    return {
      path: join(repoRoot, revealFileRequest.path),
      nonce: revealFileRequest.nonce,
    };
  }, [repoRoot, revealFileRequest, thread.id]);

  useEffect(() => {
    if (!revealObj) return;
    setBrowserTab('files');
    const target = revealObj.path;
    if (!within(target, folder)) {
      setFolder(repoRoot);
    }
    setOpenFolders((prev) => {
      const next = new Set(prev);
      let cursor = parent(target);
      while (cursor && cursor !== repoRoot && within(cursor, repoRoot)) {
        next.add(cursor);
        cursor = parent(cursor);
      }
      return next;
    });
    setSelected(new Set([target]));
    setAnchor(target);
    setFocused(target);
  }, [folder, repoRoot, revealObj]);

  // Sync tree highlight when active editor file changes
  useEffect(() => {
    if (!activeFile) return;
    const abs = join(repoRoot, activeFile);
    setFocused(abs);
  }, [activeFile, repoRoot]);

  const listings = useMemo(
    () => buildWorkspaceListings(repoRoot, files, extraFolders),
    [repoRoot, files, extraFolders],
  );

  const effectiveHidden = showHidden;
  const rows = useMemo(
    () =>
      treeRows({
        root: folder,
        listings,
        open: openFolders,
        hidden: effectiveHidden,
        creating,
      }),
    [folder, listings, openFolders, effectiveHidden, creating],
  );

  const visibleEntries = useMemo(() => entryRows(rows), [rows]);

  // Precompute git marks Map keyed by absolute tree row path so FileTree lookups stay O(1)
  const rowMarksMap = useMemo(() => {
    const map = new Map<string, GitMark>();
    for (const row of visibleEntries) {
      const m = marks.get(row.path, row.folder);
      if (m) map.set(row.path, m);
    }
    return map;
  }, [marks, visibleEntries]);

  const visibleChanges = useMemo(
    () => gitStatus.changes.filter((c) => c.kind !== 'ignored'),
    [gitStatus.changes],
  );

  function go(nextFolder: string) {
    if (!within(nextFolder, repoRoot)) {
      setFolder(repoRoot);
    } else {
      setFolder(nextFolder);
    }
    setCreating(undefined);
    setRenaming(undefined);
    setSelected(new Set());
  }

  function toggleFolder(path: string, isOpen: boolean) {
    setOpenFolders((prev) => {
      const next = new Set(prev);
      if (isOpen) next.add(path);
      else next.delete(path);
      return next;
    });
  }

  function choose(path: string, how: Choosing) {
    if (how.range) {
      const from = anchor ?? focused ?? path;
      const range = rangeOf(rows, from, path);
      setSelected(new Set(range.length ? range : [path]));
      if (!anchor) setAnchor(from);
      return;
    }
    if (how.toggle) {
      setSelected((prev) => {
        const next = new Set(prev);
        if (next.has(path)) next.delete(path);
        else next.add(path);
        return next;
      });
      setAnchor(path);
      return;
    }
    setSelected(new Set([path]));
    setAnchor(path);
  }

  function newEntryFolder(): string {
    const current = focused && selected.has(focused) ? focused : [...selected][0];
    if (!current) return folder;
    const row = visibleEntries.find((r) => r.path === current);
    if (row) return row.folder ? row.path : row.parent;
    return folder;
  }

  function startCreating(isDir: boolean, targetParent?: string) {
    if (!canTalk) return;
    setBrowserTab('files');
    const target = targetParent ?? newEntryFolder();
    if (target !== folder) {
      setOpenFolders((prev) => new Set([...prev, target]));
    }
    setRenaming(undefined);
    setCreating({ parent: target, folder: isDir });
  }

  function handleCreate(parentAbs: string, name: string, isDir: boolean): boolean {
    if (!canTalk) return false;
    const targetAbs = join(parentAbs, name);
    const relPath = relative(targetAbs, repoRoot);
    if (!relPath) return false;
    const ok = isDir
      ? createWorkspaceFolder(thread.id, relPath)
      : createWorkspaceFile(thread.id, relPath, '');
    setCreating(undefined);
    if (ok) {
      setSelected(new Set([targetAbs]));
      setFocused(targetAbs);
    }
    return true;
  }

  function handleRename(pathAbs: string, newName: string): boolean {
    if (!canTalk) return false;
    const targetAbs = join(parent(pathAbs), newName);
    const fromRel = relative(pathAbs, repoRoot);
    const toRel = relative(targetAbs, repoRoot);
    if (!fromRel || !toRel) return false;
    const ok = renameWorkspaceEntry(thread.id, fromRel, toRel);
    if (ok) {
      setRenaming(undefined);
      setSelected(new Set([targetAbs]));
      setFocused(targetAbs);
    }
    return ok;
  }

  function handleDelete(pathsAbs: string[]) {
    if (!canTalk || !pathsAbs.length) return;
    const rels = pathsAbs
      .map((p) => relative(p, repoRoot))
      .filter((p): p is string => Boolean(p));
    if (rels.length) {
      deleteWorkspaceEntries(thread.id, rels);
      setSelected(new Set());
    }
  }

  function moveInto(intoAbs: string, pathsAbs: string[]) {
    if (!canTalk) return;
    for (const p of pathsAbs) {
      if (parent(p) === intoAbs || within(intoAbs, p)) continue;
      const fromRel = relative(p, repoRoot);
      const toRel = relative(join(intoAbs, basename(p)), repoRoot);
      if (fromRel && toRel) {
        renameWorkspaceEntry(thread.id, fromRel, toRel);
      }
    }
    if (intoAbs !== folder) {
      setOpenFolders((prev) => new Set([...prev, intoAbs]));
    }
  }

  function handleDrop(intoAbs: string, event: DragEvent) {
    const raw = event.dataTransfer.getData(DRAGGED_PATHS);
    if (!raw) return;
    dragged.current = undefined;
    try {
      const paths = JSON.parse(raw) as string[];
      moveInto(intoAbs, paths);
    } catch {
      // Ignore invalid drag payload
    }
  }

  const crumbChain = useMemo(() => {
    const rel = relative(folder, repoRoot) ?? '';
    const relCrumbs = rel ? crumbs(rel) : [];
    return [
      { name: slug, path: repoRoot },
      ...relCrumbs.map((c) => ({ name: c.name, path: join(repoRoot, c.path) })),
    ];
  }, [folder, repoRoot, slug]);

  const menu = (pathsAbs: string[], { Item, Separator }: MenuParts) => {
    const firstAbs = pathsAbs[0];
    const firstRow = firstAbs ? visibleEntries.find((r) => r.path === firstAbs) : undefined;
    const single = pathsAbs.length === 1 && firstRow !== undefined;
    const relPath = firstAbs ? relative(firstAbs, repoRoot) : undefined;
    const mark = single ? marks.get(firstRow.path, firstRow.folder) : undefined;
    const canCompare =
      single &&
      !firstRow.folder &&
      Boolean(
        mark && mark.kind !== 'ignored' && repo?.headFiles[relPath ?? ''] !== undefined,
      );
    const singleFileObj =
      single && !firstRow.folder && relPath
        ? files.find((f) => f.path === relPath)
        : undefined;

    return (
      <>
        {single && !firstRow.folder && relPath && (
          <>
            <Item
              className="menu-item"
              onSelect={() => openWorkspaceFile(thread.id, relPath, { preview: false })}
            >
              <FolderOpen size={14} aria-hidden="true" />
              {t('ctxKeepOpen')}
            </Item>
            {canCompare && (
              <Item
                className="menu-item"
                onSelect={() =>
                  openWorkspaceFile(thread.id, relPath, { preview: false, compare: true })
                }
              >
                <GitCompareArrows size={14} aria-hidden="true" />
                {t('ctxCompareChanges')}
              </Item>
            )}
          </>
        )}
        {single && firstRow.folder && canTalk && (
          <>
            <Item className="menu-item" onSelect={() => startCreating(false, firstRow.path)}>
              <FilePlus size={14} aria-hidden="true" />
              {t('newFileBtn')}
            </Item>
            <Item className="menu-item" onSelect={() => startCreating(true, firstRow.path)}>
              <FolderPlus size={14} aria-hidden="true" />
              {t('newFolderBtn')}
            </Item>
          </>
        )}
        {single && relPath && canTalk && (
          <Item
            className="menu-item"
            onSelect={() => insertTextIntoComposer(thread.id, `chobits-file://${relPath} `)}
          >
            <AtSign size={14} aria-hidden="true" />
            {t('ctxMention')}
          </Item>
        )}
        <Separator className="menu-separator" />
        {single && canTalk && (
          <Item
            className="menu-item"
            onSelect={() => {
              setCreating(undefined);
              setRenaming(firstRow.path);
            }}
          >
            <Pencil size={14} aria-hidden="true" />
            {t('ctxRename')}
          </Item>
        )}
        {relPath && (
          <Item className="menu-item" onSelect={() => void copyTextSafe(relPath)}>
            <Copy size={14} aria-hidden="true" />
            {t('ctxCopyPath')}
          </Item>
        )}
        {singleFileObj && (
          <Item
            className="menu-item"
            onSelect={() => downloadText(basename(singleFileObj.path), singleFileObj.content)}
          >
            <Download size={14} aria-hidden="true" />
            {t('ctxDownload')}
          </Item>
        )}
        {canTalk && (
          <>
            <Separator className="menu-separator" />
            <Item className="menu-item menu-item-danger" onSelect={() => handleDelete(pathsAbs)}>
              <Trash2 size={14} aria-hidden="true" />
              {t('ctxDelete')}
            </Item>
          </>
        )}
      </>
    );
  };

  const rootMenu = ({ Item }: MenuParts) =>
    canTalk ? (
      <>
        <Item className="menu-item" onSelect={() => startCreating(false, folder)}>
          <FilePlus size={14} aria-hidden="true" />
          {t('newFileBtn')}
        </Item>
        <Item className="menu-item" onSelect={() => startCreating(true, folder)}>
          <FolderPlus size={14} aria-hidden="true" />
          {t('newFolderBtn')}
        </Item>
      </>
    ) : null;

  const { style: listMeasures } = treeMeasures(fontSize, false);
  const shownOpenCount = shownFolders(folder, listings, openFolders).length - 1;

  return (
    <aside className="file-browser" aria-label={t('browseWorkdirTitle')}>
      <div className="path-bar">
        {folder !== repoRoot && (
          <button
            type="button"
            className="file-toolbar-btn"
            aria-label={t('goParentFolder')}
            title={t('goParentFolder')}
            onClick={() => go(parent(folder))}
          >
            <ArrowUp size={14} aria-hidden="true" />
          </button>
        )}
        <div className="path-trail">
          {crumbChain.map((crumb, idx) => (
            <span key={crumb.path} className="crumb-part">
              {idx > 0 && <span className="crumb-separator">/</span>}
              <button
                type="button"
                className="crumb mono"
                aria-current={idx === crumbChain.length - 1 ? 'page' : undefined}
                onClick={() => go(crumb.path)}
              >
                {crumb.name}
              </button>
            </span>
          ))}
        </div>
      </div>

      <div className="changes-views" role="tablist" aria-label={t('browseWorkdirTitle')}>
        <button
          type="button"
          role="tab"
          aria-selected={browserTab === 'files'}
          className={`changes-view-tab${browserTab === 'files' ? ' active' : ''}`}
          onClick={() => setBrowserTab('files')}
        >
          <span>{t('filesTabFiles')}</span>
          <span className="changes-count">{files.length}</span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={browserTab === 'changes'}
          className={`changes-view-tab${browserTab === 'changes' ? ' active' : ''}`}
          onClick={() => setBrowserTab('changes')}
        >
          <GitCompareArrows size={12} aria-hidden="true" />
          <span>{t('filesTabChanges')}</span>
          {visibleChanges.length > 0 && (
            <span className="changes-count">{visibleChanges.length}</span>
          )}
        </button>
      </div>

      <div className="file-toolbar" role="toolbar" aria-label={t('filesTabFiles')}>
        {browserTab === 'files' && (
          <>
            {canTalk && (
              <>
                <button
                  type="button"
                  className="file-toolbar-btn"
                  aria-label={t('newFileBtn')}
                  title={t('newFileBtn')}
                  onClick={() => startCreating(false)}
                >
                  <FilePlus size={15} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className="file-toolbar-btn"
                  aria-label={t('newFolderBtn')}
                  title={t('newFolderBtn')}
                  onClick={() => startCreating(true)}
                >
                  <FolderPlus size={15} aria-hidden="true" />
                </button>
              </>
            )}
            <button
              type="button"
              className={`file-toolbar-btn${showHidden ? ' active' : ''}`}
              aria-label={showHidden ? t('hideHiddenFiles') : t('showHiddenFiles')}
              title={showHidden ? t('hideHiddenFiles') : t('showHiddenFiles')}
              onClick={() => setShowHidden((prev) => !prev)}
            >
              {showHidden ? <EyeOff size={15} aria-hidden="true" /> : <Eye size={15} aria-hidden="true" />}
            </button>
            <button
              type="button"
              className="file-toolbar-btn"
              aria-label={t('collapseFolders')}
              title={t('collapseFolders')}
              disabled={shownOpenCount <= 0}
              onClick={() => setOpenFolders(new Set())}
            >
              <ChevronsDownUp size={15} aria-hidden="true" />
            </button>
          </>
        )}
        <GitBranchPopover status={gitStatus} />
      </div>

      {browserTab === 'files' ? (
        <FileTree
          rows={rows}
          marks={rowMarksMap}
          dark={dark}
          fontSize={fontSize}
          onZoom={onZoom}
          root={folder}
          rootName={basename(folder) || slug}
          selected={selected}
          focused={focused}
          renaming={renaming}
          dropTarget={dropTarget}
          reveal={revealObj}
          menu={menu}
          rootMenu={rootMenu}
          onChoose={choose}
          onClear={() => setSelected(new Set())}
          onSelectAll={() => setSelected(new Set(visibleEntries.map((r) => r.path)))}
          onFocus={setFocused}
          onToggle={toggleFolder}
          onOpen={(row, how) => {
            const relPath = relative(row.path, repoRoot);
            if (!relPath) return;
            openWorkspaceFile(thread.id, relPath, { preview: how.preview });
          }}
          onStartRename={(pathAbs) => {
            if (!canTalk) return;
            setCreating(undefined);
            setRenaming(pathAbs);
          }}
          onRename={handleRename}
          onRenameDone={() => setRenaming(undefined)}
          onCreate={handleCreate}
          onCreateDone={() => setCreating(undefined)}
          onDelete={handleDelete}
          onDragPaths={(paths) => {
            dragged.current = paths;
          }}
          onDropTarget={(into) => {
            const paths = dragged.current;
            if (into && paths?.some((p) => within(into, p) || parent(p) === into)) {
              setDropTarget(undefined);
            } else {
              setDropTarget(into);
            }
          }}
          onDrop={handleDrop}
          empty={<p className="empty-folder">{t('emptyWorkdir')}</p>}
        />
      ) : (
        <div className="file-tree changes-scroll" style={listMeasures}>
          {visibleChanges.length > 0 ? (
            <ul className="changes-list">
              {visibleChanges.map((change) => {
                const currentFile = files.find((f) => f.path === change.path);
                const headText = repo?.headFiles[change.from ?? change.path];
                const counts = estimateLineCounts(headText, currentFile?.content);
                const name = basename(change.path);
                const dir = parent(change.path);
                const markSaid = markWords({ kind: change.kind, own: true }, false, locale);
                const hasHead = headText !== undefined;

                return (
                  <li
                    key={change.path}
                    className="file-tree-row changes-row"
                    data-git={change.kind}
                    aria-selected={activeFile === change.path}
                    title={`${change.path} · ${markSaid}`}
                  >
                    <button
                      type="button"
                      className="changes-entry"
                      onClick={() =>
                        openWorkspaceFile(thread.id, change.path, {
                          preview: false,
                          compare: hasHead,
                        })
                      }
                    >
                      <img
                        className="file-tree-icon"
                        src={iconUrl(fileIconName(name), dark)}
                        alt=""
                        draggable={false}
                      />
                      <span className="file-tree-name">
                        {name}
                        {dir ? <span className="changes-folder">{dir}</span> : null}
                      </span>
                      {(counts.added > 0 || counts.removed > 0) && (
                        <LineCounts added={counts.added} removed={counts.removed} />
                      )}
                      <span className="file-tree-git" aria-label={markSaid}>
                        {LETTERS[change.kind]}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="empty-folder">{t('gitCleanState')}</p>
          )}
        </div>
      )}
    </aside>
  );
}
