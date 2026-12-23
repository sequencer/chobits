import { useEffect, useMemo, useRef, useState, type DragEvent } from 'react';
import {
  Breadcrumb,
  BreadcrumbItem,
  ContentSwitcher,
  IconButton,
  Switch,
} from '@carbon/react';
import {
  ArrowUp,
  At,
  CollapseAll,
  Compare,
  Copy,
  DocumentAdd,
  Download,
  Edit,
  FolderAdd,
  FolderOpen,
  TrashCan,
  View,
  ViewOff,
} from '@carbon/icons-react';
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
import {
  DRAGGED_PATHS,
  FileTree,
  type Choosing,
  type ContextMenuAction,
} from './FileTree';
import { GitBranchPopover } from './GitBranchPopover';
import { LineCounts } from './LineCounts';
import { treeMeasures } from './fileTreeMeasures';
import './editor.scss';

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
 * Carbon workspace FileBrowser with Breadcrumb path bar, ContentSwitcher (Files vs Changes),
 * Carbon IconButton toolbar, GitBranchPopover, Material Icon Theme icons, virtualized FileTree,
 * inline create/rename, drag-and-drop move, and Carbon OverflowMenu + portal context menu.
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

  useEffect(() => {
    if (!activeFile) return;
    const abs = join(repoRoot, activeFile);
    setFocused(abs);
  }, [activeFile, repoRoot]);

  const listings = useMemo(
    () => buildWorkspaceListings(repoRoot, files, extraFolders),
    [repoRoot, files, extraFolders],
  );

  const rows = useMemo(
    () =>
      treeRows({
        root: folder,
        listings,
        open: openFolders,
        hidden: showHidden,
        creating,
      }),
    [folder, listings, openFolders, showHidden, creating],
  );

  const visibleEntries = useMemo(() => entryRows(rows), [rows]);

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

  const buildRowMenuActions = (pathsAbs: string[]): ContextMenuAction[] => {
    const firstAbs = pathsAbs[0];
    const firstRow = firstAbs ? visibleEntries.find((r) => r.path === firstAbs) : undefined;
    const single = pathsAbs.length === 1 && firstRow !== undefined;
    const relPath = firstAbs ? relative(firstAbs, repoRoot) : undefined;
    const mark = single ? marks.get(firstRow.path, firstRow.folder) : undefined;
    const canCompare =
      single &&
      !firstRow.folder &&
      Boolean(mark && mark.kind !== 'ignored' && repo?.headFiles[relPath ?? ''] !== undefined);
    const singleFileObj =
      single && !firstRow.folder && relPath
        ? files.find((f) => f.path === relPath)
        : undefined;

    const actions: ContextMenuAction[] = [];

    if (single && !firstRow.folder && relPath) {
      actions.push({
        id: 'keep-open',
        label: t('ctxKeepOpen'),
        icon: <FolderOpen size={16} aria-hidden="true" />,
        onSelect: () => openWorkspaceFile(thread.id, relPath, { preview: false }),
      });
      if (canCompare) {
        actions.push({
          id: 'compare',
          label: t('ctxCompareChanges'),
          icon: <Compare size={16} aria-hidden="true" />,
          onSelect: () => openWorkspaceFile(thread.id, relPath, { preview: false, compare: true }),
        });
      }
    }

    if (single && firstRow.folder && canTalk) {
      actions.push({
        id: 'new-file',
        label: t('newFileBtn'),
        icon: <DocumentAdd size={16} aria-hidden="true" />,
        onSelect: () => startCreating(false, firstRow.path),
      });
      actions.push({
        id: 'new-folder',
        label: t('newFolderBtn'),
        icon: <FolderAdd size={16} aria-hidden="true" />,
        onSelect: () => startCreating(true, firstRow.path),
      });
    }

    if (single && relPath && canTalk) {
      actions.push({
        id: 'mention',
        label: t('ctxMention'),
        icon: <At size={16} aria-hidden="true" />,
        onSelect: () => insertTextIntoComposer(thread.id, `chobits-file://${relPath} `),
      });
    }

    let nextHasDivider = actions.length > 0;

    if (single && canTalk) {
      actions.push({
        id: 'rename',
        label: t('ctxRename'),
        icon: <Edit size={16} aria-hidden="true" />,
        hasDivider: nextHasDivider,
        onSelect: () => {
          setCreating(undefined);
          setRenaming(firstRow.path);
        },
      });
      nextHasDivider = false;
    }

    if (relPath) {
      actions.push({
        id: 'copy-path',
        label: t('ctxCopyPath'),
        icon: <Copy size={16} aria-hidden="true" />,
        hasDivider: nextHasDivider,
        onSelect: () => void copyTextSafe(relPath),
      });
      nextHasDivider = false;
    }

    if (singleFileObj) {
      actions.push({
        id: 'download',
        label: t('ctxDownload'),
        icon: <Download size={16} aria-hidden="true" />,
        hasDivider: nextHasDivider,
        onSelect: () => downloadText(basename(singleFileObj.path), singleFileObj.content),
      });
    }

    if (canTalk) {
      actions.push({
        id: 'delete',
        label: t('ctxDelete'),
        icon: <TrashCan size={16} aria-hidden="true" />,
        danger: true,
        hasDivider: actions.length > 0,
        onSelect: () => handleDelete(pathsAbs),
      });
    }

    return actions;
  };

  const buildRootMenuActions = (): ContextMenuAction[] =>
    canTalk
      ? [
          {
            id: 'root-new-file',
            label: t('newFileBtn'),
            icon: <DocumentAdd size={16} aria-hidden="true" />,
            onSelect: () => startCreating(false, folder),
          },
          {
            id: 'root-new-folder',
            label: t('newFolderBtn'),
            icon: <FolderAdd size={16} aria-hidden="true" />,
            onSelect: () => startCreating(true, folder),
          },
        ]
      : [];

  const { style: listMeasures } = treeMeasures(fontSize, false);
  const shownOpenCount = shownFolders(folder, listings, openFolders).length - 1;

  return (
    <aside className="cb-file-browser" aria-label={t('browseWorkdirTitle')}>
      <div className="cb-path-bar">
        {folder !== repoRoot && (
          <IconButton
            kind="ghost"
            size="sm"
            label={t('goParentFolder')}
            onClick={() => go(parent(folder))}
          >
            <ArrowUp size={16} aria-hidden="true" />
          </IconButton>
        )}
        <Breadcrumb noTrailingSlash aria-label={t('browseWorkdirTitle')}>
          {crumbChain.map((crumb, idx) => {
            const isCurrent = idx === crumbChain.length - 1;
            return (
              <BreadcrumbItem key={crumb.path} isCurrentPage={isCurrent}>
                {isCurrent ? (
                  <span className="cb-crumb-current">{crumb.name}</span>
                ) : (
                  <button
                    type="button"
                    className="cb-crumb-btn"
                    onClick={() => go(crumb.path)}
                  >
                    {crumb.name}
                  </button>
                )}
              </BreadcrumbItem>
            );
          })}
        </Breadcrumb>
      </div>

      <div className="cb-browser-switcher">
        <ContentSwitcher
          size="sm"
          selectedIndex={browserTab === 'files' ? 0 : 1}
          onChange={({ name }) => {
            if (name === 'files' || name === 'changes') {
              setBrowserTab(name);
            }
          }}
        >
          <Switch name="files" text={`${t('filesTabFiles')} (${files.length})`} />
          <Switch
            name="changes"
            text={
              visibleChanges.length > 0
                ? `${t('filesTabChanges')} (${visibleChanges.length})`
                : t('filesTabChanges')
            }
          />
        </ContentSwitcher>
      </div>

      <div className="cb-file-toolbar" role="toolbar" aria-label={t('filesTabFiles')}>
        {browserTab === 'files' && (
          <>
            {canTalk && (
              <>
                <IconButton
                  kind="ghost"
                  size="sm"
                  label={t('newFileBtn')}
                  onClick={() => startCreating(false)}
                >
                  <DocumentAdd size={16} aria-hidden="true" />
                </IconButton>
                <IconButton
                  kind="ghost"
                  size="sm"
                  label={t('newFolderBtn')}
                  onClick={() => startCreating(true)}
                >
                  <FolderAdd size={16} aria-hidden="true" />
                </IconButton>
              </>
            )}
            <IconButton
              kind="ghost"
              size="sm"
              label={showHidden ? t('hideHiddenFiles') : t('showHiddenFiles')}
              isSelected={showHidden}
              onClick={() => setShowHidden((prev) => !prev)}
            >
              {showHidden ? (
                <ViewOff size={16} aria-hidden="true" />
              ) : (
                <View size={16} aria-hidden="true" />
              )}
            </IconButton>
            <IconButton
              kind="ghost"
              size="sm"
              label={t('collapseFolders')}
              disabled={shownOpenCount <= 0}
              onClick={() => setOpenFolders(new Set())}
            >
              <CollapseAll size={16} aria-hidden="true" />
            </IconButton>
          </>
        )}
        <span className="cb-file-toolbar-spacer" />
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
          menuActions={buildRowMenuActions}
          rootMenuActions={buildRootMenuActions}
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
          empty={<p className="cb-empty-folder">{t('emptyWorkdir')}</p>}
        />
      ) : (
        <div className="cb-file-tree" style={listMeasures}>
          {visibleChanges.length > 0 ? (
            <ul className="cb-changes-list">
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
                    className="cb-file-tree-row cb-changes-row"
                    data-git={change.kind}
                    aria-selected={activeFile === change.path}
                    title={`${change.path} · ${markSaid}`}
                  >
                    <button
                      type="button"
                      className="cb-changes-entry"
                      onClick={() =>
                        openWorkspaceFile(thread.id, change.path, {
                          preview: false,
                          compare: hasHead,
                        })
                      }
                    >
                      <img
                        className="cb-file-tree-icon"
                        src={iconUrl(fileIconName(name), dark)}
                        alt=""
                        draggable={false}
                      />
                      <span className="cb-file-tree-name">
                        {name}
                        {dir ? <span className="cb-changes-folder">{dir}</span> : null}
                      </span>
                      {(counts.added > 0 || counts.removed > 0) && (
                        <LineCounts added={counts.added} removed={counts.removed} />
                      )}
                      <span className="cb-file-tree-git" aria-label={markSaid}>
                        {LETTERS[change.kind]}
                      </span>
                    </button>
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="cb-empty-folder">{t('gitCleanState')}</p>
          )}
        </div>
      )}
    </aside>
  );
}
