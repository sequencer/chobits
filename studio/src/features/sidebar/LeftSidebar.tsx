import {
  useState,
  type CSSProperties,
  type ComponentType,
  type DragEvent,
  type ReactNode,
} from 'react';
import { Button, IconButton, Layer, Search, Tag, TextInput } from '@carbon/react';
import {
  Add,
  Archive,
  Book,
  Bookmark,
  Chat,
  ChevronDown,
  ChevronRight,
  Chip,
  Code,
  ColorPalette,
  Debug,
  Document,
  Earth,
  Edit,
  Fire,
  Folder,
  FolderAdd,
  FolderDetails,
  FolderOpen,
  InProgress,
  MagicWand,
  Pin,
  PinFilled,
  Security,
  Star,
  Terminal,
  TrashCan,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { isVirtualDirDescendantHelper } from '../../api/studioStore';
import { Avatar } from '../../components/Avatar';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { fuzzyQueryScore } from '../../lib/fuzzy';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type {
  Project,
  Thread,
  VirtualDirIconKey,
  VirtualThreadDirectory,
} from '../../types/models';

type CarbonIconComp = ComponentType<{ size?: number; style?: CSSProperties; className?: string }>;

const VDIR_ICON_OPTIONS: readonly { key: VirtualDirIconKey; Icon: CarbonIconComp }[] = [
  { key: 'folder', Icon: Folder },
  { key: 'star', Icon: Star },
  { key: 'bookmark', Icon: Bookmark },
  { key: 'cpu', Icon: Chip },
  { key: 'terminal', Icon: Terminal },
  { key: 'code', Icon: Code },
  { key: 'bug', Icon: Debug },
  { key: 'shield', Icon: Security },
  { key: 'archive', Icon: Archive },
  { key: 'book', Icon: Book },
  { key: 'flame', Icon: Fire },
  { key: 'sparkles', Icon: MagicWand },
];

const VDIR_COLOR_OPTIONS: readonly (string | null)[] = [
  null,
  '#0f62fe',
  '#4589ff',
  '#8a3ffc',
  '#d02670',
  '#da1e28',
  '#f1c21b',
  '#24a148',
  '#009d9a',
];

const DRAFTS_FOLDER_ID = '__drafts__';
const DEFAULT_FOLDER_ID = '__default__';
const VDIR_DRAG_MIME = 'application/x-chobits-vdir-drag';
const VDIR_DRAG_PREFIX = 'chobits-vdir:';

interface DragItemPayload {
  kind: 'thread' | 'dir';
  id: string;
}

interface RankedThreadEntry {
  thread: Thread;
  proj: Project | null;
  score: number;
}

function serializeDragPayload(dt: DataTransfer | null, payload: DragItemPayload): void {
  if (!dt) return;
  const encoded = JSON.stringify(payload);
  dt.effectAllowed = 'move';
  try {
    dt.setData(VDIR_DRAG_MIME, encoded);
    dt.setData('text/plain', `${VDIR_DRAG_PREFIX}${encoded}`);
  } catch {
    // Ignore synthetic DragEvent environments
  }
}

function readDragPayload(
  dt: DataTransfer | null,
  fallback: DragItemPayload | null,
): DragItemPayload | null {
  if (dt) {
    try {
      const mimeVal = dt.getData(VDIR_DRAG_MIME);
      if (mimeVal) {
        const parsed = JSON.parse(mimeVal) as Partial<DragItemPayload>;
        if ((parsed.kind === 'thread' || parsed.kind === 'dir') && typeof parsed.id === 'string') {
          return { kind: parsed.kind, id: parsed.id };
        }
      }
      const plainVal = dt.getData('text/plain');
      if (plainVal.startsWith(VDIR_DRAG_PREFIX)) {
        const parsed = JSON.parse(
          plainVal.slice(VDIR_DRAG_PREFIX.length),
        ) as Partial<DragItemPayload>;
        if ((parsed.kind === 'thread' || parsed.kind === 'dir') && typeof parsed.id === 'string') {
          return { kind: parsed.kind, id: parsed.id };
        }
      }
    } catch {
      // Fall back to state
    }
  }
  return fallback;
}

function renderFolderIcon(
  icon: VirtualDirIconKey | undefined,
  isExpanded: boolean,
  color?: string,
): ReactNode {
  const iconKey: VirtualDirIconKey = icon ?? 'folder';
  const IconComp =
    iconKey === 'folder' && isExpanded
      ? FolderOpen
      : (VDIR_ICON_OPTIONS.find((opt) => opt.key === iconKey)?.Icon ?? Folder);
  return (
    <IconComp
      size={16}
      className="cb-vdir-folder-icon"
      style={color ? ({ '--vdir-color': color } as CSSProperties) : undefined}
    />
  );
}

export interface LeftSidebarProps {
  resizeHandle?: ReactNode;
}

export function LeftSidebar({ resizeHandle }: LeftSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    threads,
    centerView,
    activeProjectId,
    activeThreadId,
    sidebarSearch,
    setSidebarSearch,
    directoryOpen,
    setDirectoryOpen,
    archivedThreadsOpen,
    setArchivedThreadsOpen,
    openProjectDashboard,
    openThread,
    openNewThreadModal,
    setNewProjectModalOpen,
    getVisibleProjects,
    getVisibleThreads,
    getProject,
    getThreadAccess,
    getUnreadCountForThread,
    canViewProject,
    isThreadUserPinned,
    isThreadUserArchived,
    toggleUserThreadPinned,
    toggleUserThreadArchived,
    userVirtualDirsByViewer,
    userThreadDirByViewer,
    userThreadDraftsByViewer,
    createVirtualDirectory,
    renameVirtualDirectory,
    deleteVirtualDirectory,
    toggleVirtualDirectoryCollapsed,
    moveThreadToVirtualDirectory,
    moveVirtualDirectory,
    updateVirtualDirectoryStyle,
    openThreadDraft,
    deleteThreadDraft,
  } = useStudio();

  const [creatingParentId, setCreatingParentId] = useState<string | null | undefined>(undefined);
  const [newFolderName, setNewFolderName] = useState('');
  const [renamingDirId, setRenamingDirId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState('');
  const [stylingDirId, setStylingDirId] = useState<string | null>(null);
  const [defaultDirCollapsed, setDefaultDirCollapsed] = useState<boolean>(false);
  const [draftsDirCollapsed, setDraftsDirCollapsed] = useState<boolean>(false);
  const [dragItem, setDragItem] = useState<DragItemPayload | null>(null);
  const [dropTarget, setDropTarget] = useState<
    { kind: 'dir'; id: string } | { kind: 'default' } | { kind: 'promote' } | null
  >(null);

  const trimmedQuery = sidebarSearch.trim();
  const visibleProjects = getVisibleProjects();
  const rankedProjects = visibleProjects
    .map((proj) => ({
      proj,
      score: fuzzyQueryScore(trimmedQuery, [proj.name, proj.description, proj.id, proj.creator]),
    }))
    .filter((entry) => entry.score > 0);

  if (trimmedQuery) {
    rankedProjects.sort((a, b) => b.score - a.score);
  }

  const visibleThreads = getVisibleThreads();
  const archivedCount = visibleThreads.filter((th) => isThreadUserArchived(th.id)).length;
  const rankedThreads: RankedThreadEntry[] = visibleThreads
    .filter((thread) => !isThreadUserArchived(thread.id))
    .map((thread) => {
      const proj = getProject(thread.projectId);
      return {
        thread,
        proj,
        score: fuzzyQueryScore(trimmedQuery, [
          `#${thread.iid}`,
          String(thread.iid),
          thread.title,
          proj?.name,
          thread.hostSite,
          ...thread.labels,
        ]),
      };
    })
    .filter((entry) => entry.score > 0);

  rankedThreads.sort((a, b) => {
    const closedDiff =
      Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed');
    if (closedDiff !== 0) return closedDiff;
    if (trimmedQuery) {
      return b.score - a.score;
    }
    return Number(isThreadUserPinned(b.thread.id)) - Number(isThreadUserPinned(a.thread.id));
  });

  const viewerDrafts = userThreadDraftsByViewer[viewer] ?? [];
  const rankedDrafts = viewerDrafts
    .map((draft) => {
      const proj = getProject(draft.projectId);
      return {
        draft,
        proj,
        score: fuzzyQueryScore(trimmedQuery, [
          draft.title,
          draft.prompt,
          proj?.name,
          draft.updatedAt,
        ]),
      };
    })
    .filter((entry) => entry.score > 0);
  if (trimmedQuery) {
    rankedDrafts.sort((a, b) => b.score - a.score);
  }

  const viewerDirs = userVirtualDirsByViewer[viewer] ?? [];
  const viewerDirMap = userThreadDirByViewer[viewer] ?? {};
  const validDirIds = new Set(viewerDirs.map((d) => d.id));

  const dirsByParent = new Map<string | null, VirtualThreadDirectory[]>();
  for (const dir of viewerDirs) {
    const parentKey = dir.parentId && validDirIds.has(dir.parentId) ? dir.parentId : null;
    const bucket = dirsByParent.get(parentKey) ?? [];
    bucket.push(dir);
    dirsByParent.set(parentKey, bucket);
  }

  const threadsByDirId = new Map<string, RankedThreadEntry[]>();
  const uncategorizedThreads: RankedThreadEntry[] = [];
  for (const entry of rankedThreads) {
    const assignedDirId = viewerDirMap[entry.thread.id];
    if (assignedDirId && validDirIds.has(assignedDirId)) {
      const bucket = threadsByDirId.get(assignedDirId) ?? [];
      bucket.push(entry);
      threadsByDirId.set(assignedDirId, bucket);
    } else {
      uncategorizedThreads.push(entry);
    }
  }

  const subtreeCountCache = new Map<string, number>();
  const getSubtreeThreadCount = (dirId: string): number => {
    const cached = subtreeCountCache.get(dirId);
    if (cached !== undefined) return cached;
    let total = (threadsByDirId.get(dirId) ?? []).length;
    for (const child of dirsByParent.get(dirId) ?? []) {
      total += getSubtreeThreadCount(child.id);
    }
    subtreeCountCache.set(dirId, total);
    return total;
  };

  const dirMatchesSearch = (dir: VirtualThreadDirectory): boolean => {
    if (!trimmedQuery) return true;
    if (fuzzyQueryScore(trimmedQuery, [dir.name]) > 0) return true;
    if ((threadsByDirId.get(dir.id) ?? []).length > 0) return true;
    return (dirsByParent.get(dir.id) ?? []).some((child) => dirMatchesSearch(child));
  };

  const rootDirs = (dirsByParent.get(null) ?? []).filter(dirMatchesSearch);

  const canDropIntoDir = (payload: DragItemPayload | null, targetDirId: string): boolean => {
    if (!payload) return false;
    if (payload.kind === 'thread') return true;
    if (payload.id === targetDirId) return false;
    return !isVirtualDirDescendantHelper(viewerDirs, targetDirId, payload.id);
  };

  const clearDragState = () => {
    setDragItem(null);
    setDropTarget(null);
  };

  const handleDropOnDir = (e: DragEvent<HTMLElement>, targetDirId: string) => {
    e.preventDefault();
    e.stopPropagation();
    const payload = readDragPayload(e.dataTransfer, dragItem);
    if (payload && canDropIntoDir(payload, targetDirId)) {
      if (payload.kind === 'thread') {
        moveThreadToVirtualDirectory(payload.id, targetDirId);
      } else {
        moveVirtualDirectory(payload.id, targetDirId);
      }
    }
    clearDragState();
  };

  const handleDropOnDefault = (e: DragEvent<HTMLElement>) => {
    e.preventDefault();
    e.stopPropagation();
    const payload = readDragPayload(e.dataTransfer, dragItem);
    if (payload) {
      if (payload.kind === 'thread') {
        moveThreadToVirtualDirectory(payload.id, null);
      } else {
        moveVirtualDirectory(payload.id, null);
      }
    }
    clearDragState();
  };

  const handleDropOnPromote = (e: DragEvent<HTMLElement>) => {
    e.preventDefault();
    e.stopPropagation();
    const payload = readDragPayload(e.dataTransfer, dragItem);
    if (payload && payload.kind === 'dir') {
      moveVirtualDirectory(payload.id, null);
    }
    clearDragState();
  };

  const startCreateFolder = (parentId: string | null) => {
    setCreatingParentId(parentId);
    setNewFolderName('');
    setRenamingDirId(null);
    setStylingDirId(null);
  };

  const commitCreateFolder = () => {
    if (creatingParentId === undefined) return;
    const createdId = createVirtualDirectory(newFolderName, creatingParentId);
    if (createdId) {
      setCreatingParentId(undefined);
      setNewFolderName('');
    }
  };

  const startRenameFolder = (dir: VirtualThreadDirectory) => {
    setRenamingDirId(dir.id);
    setRenameDraft(dir.name);
    setCreatingParentId(undefined);
    setStylingDirId(null);
  };

  const commitRenameFolder = (dirId: string) => {
    if (renameDraft.trim()) {
      renameVirtualDirectory(dirId, renameDraft);
    }
    setRenamingDirId(null);
    setRenameDraft('');
  };

  const renderInlineCreateForm = (parentId: string | null, depth: number) => {
    if (creatingParentId !== parentId) return null;
    return (
      <Layer>
        <form
          className="cb-vdir-inline-form"
          style={{ '--vdir-indent': `${depth * 12}px` } as CSSProperties}
          onSubmit={(e) => {
            e.preventDefault();
            commitCreateFolder();
          }}
        >
          <TextInput
            id={`vdir-create-${parentId ?? 'root'}`}
            size="sm"
            labelText={t('sidebarFolderNamePlaceholder')}
            hideLabel
            value={newFolderName}
            placeholder={t('sidebarFolderNamePlaceholder')}
            autoFocus
            onChange={(e) => setNewFolderName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
                setCreatingParentId(undefined);
                setNewFolderName('');
              }
            }}
          />
          <Button type="submit" size="sm" disabled={!newFolderName.trim()}>
            {t('sidebarCreateConfirm')}
          </Button>
        </form>
      </Layer>
    );
  };

  const renderThreadRow = ({ thread, proj }: RankedThreadEntry, depth: number): ReactNode => {
    const isActive = centerView === 'thread' && thread.id === activeThreadId;
    const access = getThreadAccess(thread);
    const unread = getUnreadCountForThread(thread);
    const postCount = thread.items.filter((i) => i.type === 'post').length;
    const runningCount = thread.items.filter(
      (i) => i.type === 'run' && i.status === 'running',
    ).length;
    const subscribedAddrs = thread.participants
      .filter((p) => p.subscribed)
      .map((p) => p.address)
      .slice(0, 3);
    const canOpenProj = proj !== null && canViewProject(proj);
    const userPinned = isThreadUserPinned(thread.id);
    const isClosed = thread.status === 'closed';

    return (
      <div
        key={thread.id}
        className="cb-thread-row-wrap"
        draggable
        data-thread-id={thread.id}
        data-thread-status={thread.status}
        onDragStart={(e) => {
          e.stopPropagation();
          const payload: DragItemPayload = { kind: 'thread', id: thread.id };
          setDragItem(payload);
          serializeDragPayload(e.dataTransfer, payload);
        }}
        onDragEnd={clearDragState}
      >
        <button
          type="button"
          className={`cb-nav-item is-thread-card${isActive ? ' is-active' : ''}${
            isClosed ? ' is-closed' : ''
          }`}
          style={{ '--nav-indent': `${Math.min(depth, 3) * 10}px` } as CSSProperties}
          onClick={() => openThread(thread.id)}
        >
          <div className="cb-row-between">
            <span className="cb-nav-item-main" title={thread.title}>
              {userPinned && <PinFilled size={12} className="cb-pin-inline" aria-hidden="true" />}
              {thread.title}
            </span>

            <span className="cb-nav-item-meta">
              {runningCount > 0 && (
                <InProgress
                  size={14}
                  className="cb-running-icon"
                  aria-label={tc('runRunning')}
                />
              )}
              {unread > 0 && (
                <Tag size="sm" type="blue">
                  {unread}
                </Tag>
              )}
              {isClosed && (
                <Tag size="sm" type="gray">
                  {tc('statusClosed')}
                </Tag>
              )}
            </span>
          </div>

          {!isClosed && (
            <div className="cb-thread-subrow">
              <span className="mono cb-flex-1-truncate">
                #{thread.iid} · {postCount}
                {proj ? ` · ${proj.name}` : ''}
                {!access.canTalk ? ` · ${tc('permRead')}` : ''}
              </span>

              <span className="cb-nav-item-meta">
                {canOpenProj && proj && (
                  <span
                    role="button"
                    tabIndex={0}
                    className="cb-proj-jump"
                    title={t('sidebarOpenProjectTitle', { name: proj.name })}
                    onClick={(e) => {
                      e.stopPropagation();
                      openProjectDashboard(proj.id);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        e.stopPropagation();
                        openProjectDashboard(proj.id);
                      }
                    }}
                  >
                    <FolderDetails size={12} aria-hidden="true" />
                  </span>
                )}
                {subscribedAddrs.length > 0 && (
                  <span className="avatar-stack">
                    {subscribedAddrs.map((addr) => (
                      <Avatar key={addr} address={addr} size="xs" disablePopover />
                    ))}
                  </span>
                )}
              </span>
            </div>
          )}
        </button>

        <div className="cb-thread-quick-actions">
          <IconButton
            kind="ghost"
            size="sm"
            label={userPinned ? t('sidebarUnpinThreadTitle') : t('sidebarPinThreadTitle')}
            onClick={() => toggleUserThreadPinned(thread.id)}
          >
            {userPinned ? <PinFilled size={14} /> : <Pin size={14} />}
          </IconButton>
          <IconButton
            kind="ghost"
            size="sm"
            label={t('sidebarArchiveThreadTitle')}
            data-archive-thread-btn={thread.id}
            onClick={() => toggleUserThreadArchived(thread.id)}
          >
            <Archive size={14} />
          </IconButton>
        </div>
      </div>
    );
  };

  const renderDirectoryNode = (dir: VirtualThreadDirectory, depth: number): ReactNode => {
    const childDirs = (dirsByParent.get(dir.id) ?? []).filter(dirMatchesSearch);
    const dirThreads = threadsByDirId.get(dir.id) ?? [];
    const totalCount = getSubtreeThreadCount(dir.id);
    const isExpanded = trimmedQuery ? true : !dir.collapsed;
    const isDropTarget = dropTarget?.kind === 'dir' && dropTarget.id === dir.id;
    const isRenaming = renamingDirId === dir.id;
    const isStyling = stylingDirId === dir.id;

    return (
      <div key={dir.id} data-vdir-id={dir.id}>
        <div
          className={`cb-vdir-row${isDropTarget ? ' is-drop-target' : ''}`}
          style={{ '--vdir-indent': `${depth * 12}px` } as CSSProperties}
          draggable={!isRenaming && !isStyling}
          onDragStart={(e) => {
            e.stopPropagation();
            const payload: DragItemPayload = { kind: 'dir', id: dir.id };
            setDragItem(payload);
            serializeDragPayload(e.dataTransfer, payload);
          }}
          onDragEnd={clearDragState}
          onDragOver={(e) => {
            if (!canDropIntoDir(dragItem, dir.id)) return;
            e.preventDefault();
            e.stopPropagation();
            if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
            if (!isDropTarget) setDropTarget({ kind: 'dir', id: dir.id });
          }}
          onDragLeave={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget as Node | null) && isDropTarget) {
              setDropTarget(null);
            }
          }}
          onDrop={(e) => handleDropOnDir(e, dir.id)}
        >
          {isRenaming ? (
            <Layer>
              <form
                className="cb-vdir-rename-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  commitRenameFolder(dir.id);
                }}
              >
                <TextInput
                  id={`vdir-rename-${dir.id}`}
                  size="sm"
                  labelText={t('sidebarRenameFolderTitle')}
                  hideLabel
                  value={renameDraft}
                  autoFocus
                  onChange={(e) => setRenameDraft(e.target.value)}
                  onBlur={() => commitRenameFolder(dir.id)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape') {
                      e.preventDefault();
                      setRenamingDirId(null);
                      setRenameDraft('');
                    }
                  }}
                />
              </form>
            </Layer>
          ) : (
            <button
              type="button"
              className="cb-nav-item is-flex-1"
              aria-expanded={isExpanded}
              onClick={() => toggleVirtualDirectoryCollapsed(dir.id)}
            >
              {isExpanded ? (
                <ChevronDown size={14} aria-hidden="true" />
              ) : (
                <ChevronRight size={14} aria-hidden="true" />
              )}
              {renderFolderIcon(dir.icon, isExpanded, dir.color)}
              <span className="cb-nav-item-main" title={dir.name}>
                {dir.name}
              </span>
              <span className="cb-helper-mono">{totalCount}</span>
            </button>
          )}

          {!isRenaming && (
            <div className="cb-vdir-actions">
              <IconButton
                kind="ghost"
                size="sm"
                label={t('sidebarCustomizeFolderTitle')}
                onClick={() => {
                  setStylingDirId((prev) => (prev === dir.id ? null : dir.id));
                  setCreatingParentId(undefined);
                  setRenamingDirId(null);
                }}
              >
                <ColorPalette size={14} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                label={t('sidebarNewSubfolderTitle')}
                onClick={() => startCreateFolder(dir.id)}
              >
                <FolderAdd size={14} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                label={t('sidebarRenameFolderTitle')}
                onClick={() => startRenameFolder(dir)}
              >
                <Edit size={14} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="sm"
                label={t('sidebarDeleteFolderTitle')}
                onClick={() => {
                  if (stylingDirId === dir.id) setStylingDirId(null);
                  deleteVirtualDirectory(dir.id);
                }}
              >
                <TrashCan size={14} />
              </IconButton>
            </div>
          )}
        </div>

        {isStyling && (
          <div
            data-vdir-picker={dir.id}
            className="cb-vdir-style-popover"
            style={
              {
                '--vdir-indent': `${depth * 12}px`,
                ...(dir.color ? { '--vdir-color': dir.color } : {}),
              } as CSSProperties
            }
          >
            <div className="cb-vdir-picker-label">{t('sidebarFolderIconLabel')}</div>
            <div className="cb-vdir-icon-grid">
              {VDIR_ICON_OPTIONS.map(({ key, Icon }) => {
                const selected = (dir.icon ?? 'folder') === key;
                return (
                  <button
                    key={key}
                    type="button"
                    data-icon-opt={key}
                    aria-label={key}
                    aria-pressed={selected}
                    className={`cb-vdir-icon-btn${selected ? ' is-selected' : ''}`}
                    onClick={() => updateVirtualDirectoryStyle(dir.id, { icon: key })}
                  >
                    <Icon size={14} />
                  </button>
                );
              })}
            </div>

            <div className="cb-vdir-picker-label">{t('sidebarFolderColorLabel')}</div>
            <div className="cb-vdir-color-list">
              {VDIR_COLOR_OPTIONS.map((hex) => {
                const selected = (dir.color ?? null) === hex;
                return (
                  <button
                    key={hex ?? 'default'}
                    type="button"
                    data-color-opt={hex ?? 'default'}
                    title={hex ?? t('sidebarColorDefault')}
                    aria-label={hex ?? t('sidebarColorDefault')}
                    aria-pressed={selected}
                    className={`cb-vdir-color-swatch${selected ? ' is-selected' : ''}`}
                    style={hex ? ({ '--swatch-bg': hex } as CSSProperties) : undefined}
                    onClick={() => updateVirtualDirectoryStyle(dir.id, { color: hex })}
                  />
                );
              })}
            </div>
          </div>
        )}

        {renderInlineCreateForm(dir.id, depth + 1)}

        {isExpanded && (
          <div
            onDragOver={(e) => {
              if (!canDropIntoDir(dragItem, dir.id)) return;
              e.preventDefault();
              e.stopPropagation();
              if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
              if (!isDropTarget) setDropTarget({ kind: 'dir', id: dir.id });
            }}
            onDrop={(e) => handleDropOnDir(e, dir.id)}
          >
            {childDirs.map((child) => renderDirectoryNode(child, depth + 1))}
            {dirThreads.map((entry) => renderThreadRow(entry, depth + 1))}
            {childDirs.length === 0 && dirThreads.length === 0 && !trimmedQuery && (
              <div className="cb-empty-hint">{t('sidebarEmptyFolder')}</div>
            )}
          </div>
        )}
      </div>
    );
  };

  const defaultIsExpanded = trimmedQuery ? true : !defaultDirCollapsed;
  const isDefaultDropTarget = dropTarget?.kind === 'default';
  const isPromoteDropTarget = dropTarget?.kind === 'promote';
  const showPromoteHint = Boolean(
    dragItem?.kind === 'dir' &&
      viewerDirs.some((d) => d.id === dragItem.id && d.parentId !== null),
  );
  const showDefaultFolder =
    !trimmedQuery || uncategorizedThreads.length > 0 || rootDirs.length === 0;
  const draftsIsExpanded = Boolean(trimmedQuery) || !draftsDirCollapsed;
  const showDraftsFolder = rankedDrafts.length > 0;

  return (
    <aside className="gl-left">
      <div className="cb-sidebar-header">
        <div className="cb-row-between">
          <strong className="cb-sidebar-heading">{t('sidebarWorkspace')}</strong>
          <Button
            kind="tertiary"
            size="sm"
            renderIcon={Add}
            onClick={() => openNewThreadModal()}
          >
            {t('sidebarNewThreadBtn').replace(/^\+\s*/, '')}
          </Button>
        </div>

        <Layer>
          <Search
            size="sm"
            labelText={t('sidebarSearchPlaceholder')}
            placeholder={t('sidebarSearchPlaceholder')}
            closeButtonLabelText={t('sidebarClearSearch')}
            value={sidebarSearch}
            onChange={(e) => setSidebarSearch(e.target.value)}
            onClear={() => setSidebarSearch('')}
          />
        </Layer>
      </div>

      <div className="cb-sidebar-scroll">
        {/* Projects Section */}
        <section className="cb-sidebar-section">
          <div className="cb-sidebar-section-head">
            <span className="cb-row-inline">
              <span>{t('sidebarProjects')}</span>
              <Tag size="sm" type="gray">
                {rankedProjects.length}
              </Tag>
            </span>
            <Button
              kind="ghost"
              size="sm"
              hasIconOnly
              renderIcon={Add}
              iconDescription={t('sidebarCreateProjectTitle')}
              onClick={() => setNewProjectModalOpen(true)}
            />
          </div>

          {rankedProjects.length > 0 ? (
            rankedProjects.map(({ proj }) => {
              const isActive =
                (centerView === 'project' || centerView === 'project-wiki') &&
                activeProjectId === proj.id;
              const isCreator = proj.creator === viewer;
              const viewerMember = proj.members.find((m) => m.address === viewer);
              const isAdmin = viewerMember?.permission === 'admin';
              const threadCount = threads.filter((th) => th.projectId === proj.id).length;

              return (
                <button
                  key={proj.id}
                  type="button"
                  className={`cb-nav-item${isActive ? ' is-active' : ''}`}
                  title={
                    proj.description
                      ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' })
                      : proj.name
                  }
                  onClick={() => openProjectDashboard(proj.id)}
                >
                  <FolderDetails size={16} className="cb-icon-fixed" aria-hidden="true" />
                  <span className="cb-nav-item-main">{proj.name}</span>
                  <span className="cb-nav-item-meta">
                    <Tag size="sm" type={isCreator ? 'blue' : isAdmin ? 'purple' : 'cool-gray'}>
                      {isCreator
                        ? tc('roleCreator')
                        : isAdmin
                          ? tc('roleAdmin')
                          : t('sidebarMemberRole')}
                    </Tag>
                    <span className="cb-helper-mono">{threadCount}</span>
                  </span>
                </button>
              );
            })
          ) : (
            <div className="cb-empty-hint">
              {trimmedQuery ? t('sidebarNoMatchingProjects') : t('sidebarNoAccessibleProjects')}
            </div>
          )}
        </section>

        {/* Threads & Virtual Directories Section */}
        <section className="cb-sidebar-section">
          <div className="cb-sidebar-section-head">
            <span className="cb-row-inline">
              <span>{t('sidebarThreads')}</span>
              <Tag size="sm" type="gray">
                {rankedThreads.length}
              </Tag>
            </span>
            <Button
              kind="ghost"
              size="sm"
              hasIconOnly
              renderIcon={FolderAdd}
              iconDescription={t('sidebarNewFolderTitle')}
              onClick={() => startCreateFolder(null)}
            />
          </div>

          {renderInlineCreateForm(null, 0)}

          {showPromoteHint && (
            <div
              className={`cb-vdir-row cb-vdir-promote${
                isPromoteDropTarget ? ' is-drop-target' : ''
              }`}
              onDragOver={(e) => {
                if (dragItem?.kind !== 'dir') return;
                e.preventDefault();
                e.stopPropagation();
                if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                if (!isPromoteDropTarget) setDropTarget({ kind: 'promote' });
              }}
              onDragLeave={(e) => {
                if (
                  !e.currentTarget.contains(e.relatedTarget as Node | null) &&
                  isPromoteDropTarget
                ) {
                  setDropTarget(null);
                }
              }}
              onDrop={handleDropOnPromote}
            >
              {t('sidebarPromoteFolderHint')}
            </div>
          )}

          {/* Drafts Folder */}
          {showDraftsFolder && (
            <div data-vdir-id={DRAFTS_FOLDER_ID}>
              <button
                type="button"
                className="cb-nav-item"
                aria-expanded={draftsIsExpanded}
                onClick={() => setDraftsDirCollapsed((prev) => !prev)}
              >
                {draftsIsExpanded ? (
                  <ChevronDown size={14} aria-hidden="true" />
                ) : (
                  <ChevronRight size={14} aria-hidden="true" />
                )}
                <Document size={16} aria-hidden="true" />
                <span className="cb-nav-item-main">{t('sidebarDraftsFolderName')}</span>
                <span className="cb-helper-mono">{rankedDrafts.length}</span>
              </button>

              {draftsIsExpanded &&
                rankedDrafts.map(({ draft, proj }) => {
                  const hasTitle = Boolean(draft.title.trim());
                  return (
                    <div key={draft.id} className="cb-thread-row-wrap" data-draft-id={draft.id}>
                      <button
                        type="button"
                        className="cb-nav-item is-flex-1"
                        style={{ '--nav-indent': '16px' } as CSSProperties}
                        onClick={() => openThreadDraft(draft.id)}
                      >
                        <span className="cb-nav-item-main">
                          {hasTitle ? draft.title.trim() : t('sidebarDraftUntitled')}
                        </span>
                        <span className="cb-helper-mono">
                          {proj ? proj.name : formatLocalDateTime(draft.updatedAt)}
                        </span>
                      </button>
                      <div className="cb-thread-quick-actions">
                        <IconButton
                          kind="ghost"
                          size="sm"
                          label={t('sidebarDeleteDraftTitle')}
                          onClick={() => deleteThreadDraft(draft.id)}
                        >
                          <TrashCan size={14} />
                        </IconButton>
                      </div>
                    </div>
                  );
                })}
            </div>
          )}

          {rootDirs.map((dir) => renderDirectoryNode(dir, 0))}

          {showDefaultFolder && (
            <div data-vdir-id={DEFAULT_FOLDER_ID}>
              <div
                className={`cb-vdir-row${isDefaultDropTarget ? ' is-drop-target' : ''}`}
                onDragOver={(e) => {
                  if (!dragItem) return;
                  e.preventDefault();
                  e.stopPropagation();
                  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                  if (!isDefaultDropTarget) setDropTarget({ kind: 'default' });
                }}
                onDragLeave={(e) => {
                  if (
                    !e.currentTarget.contains(e.relatedTarget as Node | null) &&
                    isDefaultDropTarget
                  ) {
                    setDropTarget(null);
                  }
                }}
                onDrop={handleDropOnDefault}
              >
                <button
                  type="button"
                  className="cb-nav-item is-flex-1"
                  aria-expanded={defaultIsExpanded}
                  onClick={() => setDefaultDirCollapsed((prev) => !prev)}
                >
                  {defaultIsExpanded ? (
                    <ChevronDown size={14} aria-hidden="true" />
                  ) : (
                    <ChevronRight size={14} aria-hidden="true" />
                  )}
                  <Chat size={16} aria-hidden="true" />
                  <span className="cb-nav-item-main">{t('sidebarDefaultFolderName')}</span>
                  <span className="cb-helper-mono">{uncategorizedThreads.length}</span>
                </button>
              </div>

              {defaultIsExpanded && (
                <div
                  onDragOver={(e) => {
                    if (!dragItem) return;
                    e.preventDefault();
                    e.stopPropagation();
                    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                    if (!isDefaultDropTarget) setDropTarget({ kind: 'default' });
                  }}
                  onDrop={handleDropOnDefault}
                >
                  {uncategorizedThreads.length > 0 ? (
                    uncategorizedThreads.map((entry) => renderThreadRow(entry, 0))
                  ) : (
                    <div className="cb-empty-hint">
                      {trimmedQuery
                        ? t('sidebarNoMatchingThreads')
                        : rootDirs.length === 0
                          ? t('sidebarNoFilteredThreads')
                          : t('sidebarEmptyFolder')}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </section>
      </div>

      <div className="cb-sidebar-footer">
        <Button
          kind={directoryOpen ? 'secondary' : 'ghost'}
          size="sm"
          renderIcon={Earth}
          onClick={() => setDirectoryOpen(true)}
        >
          {t('topbarDirectory')}
        </Button>

        <Button
          kind={archivedThreadsOpen ? 'secondary' : 'ghost'}
          size="sm"
          hasIconOnly
          renderIcon={Archive}
          iconDescription={t('sidebarArchivedThreadsTitle', { count: archivedCount })}
          onClick={() => setArchivedThreadsOpen(true)}
        />
      </div>
      {resizeHandle}
    </aside>
  );
}
