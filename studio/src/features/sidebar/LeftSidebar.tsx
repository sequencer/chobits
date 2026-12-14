import { useState, type CSSProperties, type DragEvent, type ReactNode } from 'react';
import {
  Archive,
  BookOpen,
  Bookmark,
  Bug,
  ChevronDown,
  ChevronRight,
  Code2,
  Cpu,
  FilePenLine,
  Flame,
  Folder,
  FolderKanban,
  FolderOpen,
  FolderPlus,
  Globe,
  Inbox,
  MessageSquare,
  Palette,
  Pencil,
  Pin,
  Search,
  Shield,
  Sparkles,
  Star,
  Terminal,
  Trash2,
  type LucideIcon,
} from 'lucide-react';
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

const VDIR_ICON_OPTIONS: readonly { key: VirtualDirIconKey; Icon: LucideIcon }[] = [
  { key: 'folder', Icon: Folder },
  { key: 'star', Icon: Star },
  { key: 'bookmark', Icon: Bookmark },
  { key: 'cpu', Icon: Cpu },
  { key: 'terminal', Icon: Terminal },
  { key: 'code', Icon: Code2 },
  { key: 'bug', Icon: Bug },
  { key: 'shield', Icon: Shield },
  { key: 'archive', Icon: Archive },
  { key: 'book', Icon: BookOpen },
  { key: 'flame', Icon: Flame },
  { key: 'sparkles', Icon: Sparkles },
];

const VDIR_COLOR_OPTIONS: readonly (string | null)[] = [
  null,
  '#3b82f6',
  '#6366f1',
  '#a855f7',
  '#ec4899',
  '#ef4444',
  '#f59e0b',
  '#10b981',
  '#14b8a6',
];

const DRAFTS_FOLDER_ID = '__drafts__';
const DEFAULT_FOLDER_ID = '__default__';
const VDIR_DRAG_MIME = 'application/x-misakas-vdir-drag';
const VDIR_DRAG_PREFIX = 'misakas-vdir:';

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
    // Some synthetic DragEvent implementations throw on setData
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
        const parsed = JSON.parse(plainVal.slice(VDIR_DRAG_PREFIX.length)) as Partial<DragItemPayload>;
        if ((parsed.kind === 'thread' || parsed.kind === 'dir') && typeof parsed.id === 'string') {
          return { kind: parsed.kind, id: parsed.id };
        }
      }
    } catch {
      // Ignore malformed transfer data and fall back to state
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
      size={14}
      className="gl-vdir-icon"
      data-dir-icon={iconKey}
      style={color ? { color } : undefined}
      aria-hidden="true"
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
      <form
        className="gl-vdir-inline-form"
        style={{ paddingLeft: `${12 + depth * 12}px` }}
        onSubmit={(e) => {
          e.preventDefault();
          commitCreateFolder();
        }}
      >
        <input
          type="text"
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
        <button type="submit" className="btn-sm btn-confirm" disabled={!newFolderName.trim()}>
          {t('sidebarCreateConfirm')}
        </button>
      </form>
    );
  };

  const renderThreadRow = ({ thread, proj }: RankedThreadEntry, depth: number): ReactNode => {
    const isActive = centerView === 'thread' && thread.id === activeThreadId;
    const isDraggingThread = dragItem?.kind === 'thread' && dragItem.id === thread.id;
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
    const unreadTitle =
      unread === 1
        ? t('unreadCountOne', { count: unread })
        : t('unreadCountMany', { count: unread });

    const hoverActions = (
      <span className="gl-row-hover-actions">
        <span
          role="button"
          tabIndex={0}
          data-archive-thread-btn={thread.id}
          aria-label={t('sidebarArchiveThreadTitle')}
          title={t('sidebarArchiveThreadTitle')}
          className="gl-user-pin-btn"
          onClick={(e) => {
            e.stopPropagation();
            toggleUserThreadArchived(thread.id);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              e.stopPropagation();
              toggleUserThreadArchived(thread.id);
            }
          }}
        >
          <Archive size={12} aria-hidden="true" />
        </span>
        <span
          role="button"
          tabIndex={0}
          aria-pressed={userPinned}
          aria-label={
            userPinned ? t('sidebarUnpinThreadTitle') : t('sidebarPinThreadTitle')
          }
          title={userPinned ? t('sidebarUnpinThreadTitle') : t('sidebarPinThreadTitle')}
          className={`gl-user-pin-btn ${userPinned ? 'is-pinned' : ''}`}
          onClick={(e) => {
            e.stopPropagation();
            toggleUserThreadPinned(thread.id);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              e.stopPropagation();
              toggleUserThreadPinned(thread.id);
            }
          }}
        >
          <Pin size={12} aria-hidden="true" />
        </span>
      </span>
    );

    return (
      <button
        key={thread.id}
        type="button"
        draggable
        data-thread-id={thread.id}
        data-thread-status={thread.status}
        className={`gl-issue-row ${isActive ? 'active' : ''}${
          isClosed ? ' is-closed' : ''
        }${isDraggingThread ? ' is-dragging' : ''}`}
        style={{ paddingLeft: `${12 + Math.min(depth, 3) * 8}px` }}
        onClick={() => openThread(thread.id)}
        onDragStart={(e) => {
          e.stopPropagation();
          const payload: DragItemPayload = { kind: 'thread', id: thread.id };
          setDragItem(payload);
          serializeDragPayload(e.dataTransfer, payload);
        }}
        onDragEnd={clearDragState}
      >
        {isClosed ? (
          <div className="gl-issue-row-compact">
            <div className="gl-issue-row-title" title={thread.title}>
              {thread.title}
            </div>
            <div className="gl-issue-row-compact-right">
              {unread > 0 && (
                <span
                  className="gl-msg-count is-new"
                  title={unreadTitle}
                  aria-label={unreadTitle}
                >
                  <MessageSquare size={11} aria-hidden="true" />
                  <span>{unread}</span>
                </span>
              )}
              <span className="gl-badge closed gl-closed-silent-badge">
                {tc('statusClosed')}
              </span>
              {hoverActions}
            </div>
          </div>
        ) : (
          <>
            <div className="gl-issue-row-head">
              <div className="gl-issue-row-title">{thread.title}</div>
              {hoverActions}
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 5,
                flexWrap: 'wrap',
              }}
            >
              {thread.projectId !== null && proj && (
                <span
                  role={canOpenProj ? 'button' : undefined}
                  tabIndex={canOpenProj ? 0 : undefined}
                  className={`gl-project-pill ${canOpenProj ? 'is-clickable' : ''}`}
                  title={
                    canOpenProj
                      ? t('sidebarOpenProjectTitle', { name: proj.name })
                      : proj.name
                  }
                  onClick={(e) => {
                    if (!canOpenProj) return;
                    e.stopPropagation();
                    openProjectDashboard(proj.id);
                  }}
                  onKeyDown={(e) => {
                    if (!canOpenProj) return;
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      e.stopPropagation();
                      openProjectDashboard(proj.id);
                    }
                  }}
                >
                  <FolderKanban size={11} aria-hidden="true" />
                  <span>{proj.name}</span>
                </span>
              )}

              <span
                className="gl-badge open"
                style={{ padding: '0 6px', fontSize: 10.5 }}
              >
                {tc('statusOpen')}
              </span>

              {!access.canTalk && (
                <span
                  className="gl-badge warn"
                  style={{ padding: '0 6px', fontSize: 10.5 }}
                >
                  {tc('permRead')}
                </span>
              )}
            </div>

            <div className="gl-issue-row-meta">
              <span className="mono">
                #{thread.iid} ·{' '}
                {postCount === 1
                  ? t('messageCountOne', { count: postCount })
                  : t('messageCountMany', { count: postCount })}
              </span>

              <div
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 6,
                }}
              >
                {runningCount > 0 && (
                  <span
                    className="gl-left-silent-running"
                    data-running-count={runningCount}
                    title={tc('runRunning')}
                    aria-label={tc('runRunning')}
                  >
                    <span className="gl-silent-dots" aria-hidden="true">
                      <span />
                      <span />
                      <span />
                    </span>
                    {runningCount > 1 && <span>{runningCount}</span>}
                  </span>
                )}
                {unread > 0 && (
                  <span
                    className="gl-msg-count is-new"
                    title={unreadTitle}
                    aria-label={unreadTitle}
                  >
                    <MessageSquare size={12} aria-hidden="true" />
                    <span>{unread}</span>
                  </span>
                )}
                {subscribedAddrs.length > 0 && (
                  <span className="avatar-stack">
                    {subscribedAddrs.map((addr) => (
                      <Avatar key={addr} address={addr} size="xs" />
                    ))}
                  </span>
                )}
              </div>
            </div>
          </>
        )}
      </button>
    );
  };

  const renderDirectoryNode = (dir: VirtualThreadDirectory, depth: number): ReactNode => {
    const childDirs = (dirsByParent.get(dir.id) ?? []).filter(dirMatchesSearch);
    const dirThreads = threadsByDirId.get(dir.id) ?? [];
    const totalCount = getSubtreeThreadCount(dir.id);
    const isExpanded = trimmedQuery ? true : !dir.collapsed;
    const isDropTarget = dropTarget?.kind === 'dir' && dropTarget.id === dir.id;
    const isDraggingSelf = dragItem?.kind === 'dir' && dragItem.id === dir.id;
    const isRenaming = renamingDirId === dir.id;
    const isStyling = stylingDirId === dir.id;

    return (
      <div
        key={dir.id}
        className={`gl-vdir-node${isDraggingSelf ? ' is-dragging' : ''}`}
        data-vdir-id={dir.id}
      >
        <div
          className={`gl-vdir-head${dir.color ? ' has-color' : ''}${
            isDropTarget ? ' is-drop-target' : ''
          }`}
          style={
            {
              paddingLeft: `${12 + depth * 12}px`,
              ...(dir.color ? { '--vdir-accent': dir.color } : {}),
            } as CSSProperties
          }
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
            <form
              className="gl-vdir-inline-form is-rename"
              onSubmit={(e) => {
                e.preventDefault();
                commitRenameFolder(dir.id);
              }}
            >
              <input
                type="text"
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
          ) : (
            <button
              type="button"
              className="gl-vdir-toggle"
              aria-expanded={isExpanded}
              onClick={() => toggleVirtualDirectoryCollapsed(dir.id)}
            >
              {isExpanded ? (
                <ChevronDown size={13} className="gl-vdir-chevron" aria-hidden="true" />
              ) : (
                <ChevronRight size={13} className="gl-vdir-chevron" aria-hidden="true" />
              )}
              {renderFolderIcon(dir.icon, isExpanded, dir.color)}
              <span className="gl-vdir-name" title={dir.name}>
                {dir.name}
              </span>
              <span className="gl-vdir-count mono">{totalCount}</span>
            </button>
          )}

          {!isRenaming && (
            <div className="gl-vdir-actions">
              <button
                type="button"
                className={`gl-vdir-action-btn${isStyling ? ' is-active' : ''}`}
                title={t('sidebarCustomizeFolderTitle')}
                aria-label={t('sidebarCustomizeFolderTitle')}
                aria-expanded={isStyling}
                onClick={(e) => {
                  e.stopPropagation();
                  setStylingDirId((prev) => (prev === dir.id ? null : dir.id));
                  setCreatingParentId(undefined);
                  setRenamingDirId(null);
                }}
              >
                <Palette size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="gl-vdir-action-btn"
                title={t('sidebarNewSubfolderTitle')}
                aria-label={t('sidebarNewSubfolderTitle')}
                onClick={(e) => {
                  e.stopPropagation();
                  startCreateFolder(dir.id);
                }}
              >
                <FolderPlus size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="gl-vdir-action-btn"
                title={t('sidebarRenameFolderTitle')}
                aria-label={t('sidebarRenameFolderTitle')}
                onClick={(e) => {
                  e.stopPropagation();
                  startRenameFolder(dir);
                }}
              >
                <Pencil size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="gl-vdir-action-btn is-danger"
                title={t('sidebarDeleteFolderTitle')}
                aria-label={t('sidebarDeleteFolderTitle')}
                onClick={(e) => {
                  e.stopPropagation();
                  if (stylingDirId === dir.id) setStylingDirId(null);
                  deleteVirtualDirectory(dir.id);
                }}
              >
                <Trash2 size={12} aria-hidden="true" />
              </button>
            </div>
          )}
        </div>

        {isStyling && (
          <div
            className="gl-vdir-style-picker"
            data-vdir-picker={dir.id}
            style={{ marginLeft: `${12 + depth * 12}px` }}
          >
            <div className="gl-vdir-picker-section">
              <span className="gl-vdir-picker-label">{t('sidebarFolderIconLabel')}</span>
              <div className="gl-vdir-icon-grid">
                {VDIR_ICON_OPTIONS.map(({ key, Icon }) => {
                  const selected = (dir.icon ?? 'folder') === key;
                  return (
                    <button
                      key={key}
                      type="button"
                      className={`gl-vdir-icon-opt${selected ? ' is-active' : ''}`}
                      data-icon-opt={key}
                      aria-label={key}
                      aria-pressed={selected}
                      onClick={() => updateVirtualDirectoryStyle(dir.id, { icon: key })}
                    >
                      <Icon
                        size={13}
                        style={dir.color ? { color: dir.color } : undefined}
                        aria-hidden="true"
                      />
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="gl-vdir-picker-section">
              <span className="gl-vdir-picker-label">{t('sidebarFolderColorLabel')}</span>
              <div className="gl-vdir-color-row">
                {VDIR_COLOR_OPTIONS.map((hex) => {
                  const selected = (dir.color ?? null) === hex;
                  return (
                    <button
                      key={hex ?? 'default'}
                      type="button"
                      className={`gl-vdir-color-opt${hex === null ? ' is-default' : ''}${
                        selected ? ' is-active' : ''
                      }`}
                      data-color-opt={hex ?? 'default'}
                      title={hex ?? t('sidebarColorDefault')}
                      aria-label={hex ?? t('sidebarColorDefault')}
                      aria-pressed={selected}
                      style={hex ? { background: hex } : undefined}
                      onClick={() => updateVirtualDirectoryStyle(dir.id, { color: hex })}
                    />
                  );
                })}
              </div>
            </div>
          </div>
        )}

        {renderInlineCreateForm(dir.id, depth + 1)}

        {isExpanded && (
          <div
            className="gl-vdir-children"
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
              <div
                className="gl-vdir-empty-hint"
                style={{ paddingLeft: `${26 + depth * 12}px` }}
              >
                {t('sidebarEmptyFolder')}
              </div>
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
  const showDefaultFolder = !trimmedQuery || uncategorizedThreads.length > 0 || rootDirs.length === 0;
  const draftsIsExpanded = Boolean(trimmedQuery) || !draftsDirCollapsed;
  const showDraftsFolder = rankedDrafts.length > 0;

  return (
    <aside className="gl-left">
      <div className="gl-left-head">
        <div className="gl-left-title-row">
          <h2>{t('sidebarWorkspace')}</h2>
          <button
            type="button"
            className="btn-confirm btn-sm"
            onClick={() => openNewThreadModal()}
          >
            {t('sidebarNewThreadBtn')}
          </button>
        </div>

        <div className="gl-left-search-wrap">
          <span className="gl-left-search-icon">
            <Search size={13} aria-hidden="true" />
          </span>
          <input
            type="text"
            value={sidebarSearch}
            onChange={(e) => setSidebarSearch(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && sidebarSearch) {
                e.preventDefault();
                e.stopPropagation();
                setSidebarSearch('');
              }
            }}
            placeholder={t('sidebarSearchPlaceholder')}
            autoComplete="off"
            spellCheck={false}
          />
          {sidebarSearch && (
            <button
              type="button"
              className="gl-left-search-clear"
              title={t('sidebarClearSearch')}
              aria-label={t('sidebarClearSearch')}
              onClick={() => setSidebarSearch('')}
            >
              ×
            </button>
          )}
        </div>
      </div>

      <div className="gl-left-projects-block">
        <div className="gl-left-section-head">
          <span className="gl-left-section-label">
            <span>{t('sidebarProjects')}</span>
            <span className="gl-badge">{rankedProjects.length}</span>
          </span>
          <button
            type="button"
            className="btn-subtle"
            title={t('sidebarCreateProjectTitle')}
            onClick={() => setNewProjectModalOpen(true)}
          >
            {t('sidebarNewProjectBtn')}
          </button>
        </div>

        <div className="gl-left-proj-list">
          {rankedProjects.length > 0 ? (
            rankedProjects.map(({ proj }) => {
              const isActive =
                (centerView === 'project' || centerView === 'project-wiki') &&
                activeProjectId === proj.id;
              const isCreator = proj.creator === viewer;
              const viewerMember = proj.members.find((m) => m.address === viewer);
              const isAdmin = viewerMember?.permission === 'admin';
              const memberCount = new Set([
                proj.creator,
                ...proj.members.map((m) => m.address),
              ]).size;
              const threadCount = threads.filter((t) => t.projectId === proj.id).length;

              return (
                <button
                  key={proj.id}
                  type="button"
                  className={`gl-left-proj-row ${isActive ? 'active' : ''}`}
                  title={
                    proj.description
                      ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' })
                      : proj.name
                  }
                  onClick={() => openProjectDashboard(proj.id)}
                >
                  <div className="gl-left-proj-top">
                    <span className="gl-left-proj-name">
                      <FolderKanban size={13} aria-hidden="true" />
                      <span>{proj.name}</span>
                    </span>
                    <span
                      className={`gl-badge ${isCreator ? 'blue' : isAdmin ? 'purple' : ''}`}
                      style={{ padding: '0 5px', fontSize: 10 }}
                    >
                      {isCreator
                        ? tc('roleCreator')
                        : isAdmin
                          ? tc('roleAdmin')
                          : t('sidebarMemberRole')}
                    </span>
                  </div>
                  <div className="gl-left-proj-meta">
                    {memberCount === 1
                      ? t('memberCountOne', { count: memberCount })
                      : t('memberCountMany', { count: memberCount })}{' '}
                    ·{' '}
                    {threadCount === 1
                      ? t('threadCountOne', { count: threadCount })
                      : t('threadCountMany', { count: threadCount })}
                  </div>
                </button>
              );
            })
          ) : (
            <div className="gl-left-empty">
              {trimmedQuery
                ? t('sidebarNoMatchingProjects')
                : t('sidebarNoAccessibleProjects')}
            </div>
          )}
        </div>
      </div>

      <div
        className="gl-left-head"
        style={{
          borderBottom: '1px solid var(--border)',
          paddingTop: 9,
          paddingBottom: 10,
        }}
      >
        <div className="gl-left-title-row">
          <span className="gl-left-section-label">
            <span>{t('sidebarThreads')}</span>
            <span className="gl-badge">{rankedThreads.length}</span>
          </span>
          <button
            type="button"
            className="btn-subtle"
            title={t('sidebarNewFolderTitle')}
            onClick={() => startCreateFolder(null)}
          >
            {t('sidebarNewFolderBtn')}
          </button>
        </div>
      </div>

      <div className="gl-issue-list">
        {renderInlineCreateForm(null, 0)}

        {showPromoteHint && (
          <div
            className={`gl-vdir-promote-zone${isPromoteDropTarget ? ' is-drop-target' : ''}`}
            onDragOver={(e) => {
              if (dragItem?.kind !== 'dir') return;
              e.preventDefault();
              e.stopPropagation();
              if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
              if (!isPromoteDropTarget) setDropTarget({ kind: 'promote' });
            }}
            onDragLeave={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null) && isPromoteDropTarget) {
                setDropTarget(null);
              }
            }}
            onDrop={handleDropOnPromote}
          >
            {t('sidebarPromoteFolderHint')}
          </div>
        )}

        <div className="gl-vdir-tree">
          {showDraftsFolder && (
            <div
              className="gl-vdir-node is-drafts"
              data-vdir-id={DRAFTS_FOLDER_ID}
            >
              <div className="gl-vdir-head" style={{ paddingLeft: '12px' }}>
                <button
                  type="button"
                  className="gl-vdir-toggle"
                  aria-expanded={draftsIsExpanded}
                  onClick={() => setDraftsDirCollapsed((prev) => !prev)}
                >
                  {draftsIsExpanded ? (
                    <ChevronDown size={13} className="gl-vdir-chevron" aria-hidden="true" />
                  ) : (
                    <ChevronRight size={13} className="gl-vdir-chevron" aria-hidden="true" />
                  )}
                  <FilePenLine size={14} className="gl-vdir-icon" aria-hidden="true" />
                  <span className="gl-vdir-name" title={t('sidebarDraftsFolderName')}>
                    {t('sidebarDraftsFolderName')}
                  </span>
                  <span className="gl-vdir-count mono">{rankedDrafts.length}</span>
                </button>
              </div>

              {draftsIsExpanded && (
                <div className="gl-vdir-children">
                  {rankedDrafts.length > 0 ? (
                    rankedDrafts.map(({ draft, proj }) => {
                      const hasTitle = Boolean(draft.title.trim());
                      const previewText = prettifyPlainTextMentions(draft.prompt.trim(), {
                        mode: 'name-only',
                      }).replace(/\s+/g, ' ');
                      return (
                        <div
                          key={draft.id}
                          role="button"
                          tabIndex={0}
                          className="gl-draft-row"
                          data-draft-id={draft.id}
                          onClick={() => openThreadDraft(draft.id)}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              openThreadDraft(draft.id);
                            }
                          }}
                        >
                          <div className="gl-draft-row-head">
                            <span
                              className={`gl-draft-row-title${hasTitle ? '' : ' is-untitled'}`}
                            >
                              {hasTitle ? draft.title.trim() : t('sidebarDraftUntitled')}
                            </span>
                            <button
                              type="button"
                              className="gl-draft-delete-btn"
                              title={t('sidebarDeleteDraftTitle')}
                              aria-label={t('sidebarDeleteDraftTitle')}
                              onClick={(e) => {
                                e.stopPropagation();
                                deleteThreadDraft(draft.id);
                              }}
                            >
                              <Trash2 size={12} aria-hidden="true" />
                            </button>
                          </div>
                          {previewText && (
                            <div className="gl-draft-row-preview">{previewText}</div>
                          )}
                          <div className="gl-draft-row-meta">
                            <span>{proj ? proj.name : ''}</span>
                            <span className="mono">{formatLocalDateTime(draft.updatedAt)}</span>
                          </div>
                        </div>
                      );
                    })
                  ) : (
                    <div className="gl-vdir-empty-hint" style={{ paddingLeft: '26px' }}>
                      {t('sidebarNoDrafts')}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}

          {rootDirs.map((dir) => renderDirectoryNode(dir, 0))}

          {showDefaultFolder && (
            <div
              className="gl-vdir-node is-default"
              data-vdir-id={DEFAULT_FOLDER_ID}
            >
              <div
                className={`gl-vdir-head${isDefaultDropTarget ? ' is-drop-target' : ''}`}
                style={{ paddingLeft: '12px' }}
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
                  className="gl-vdir-toggle"
                  aria-expanded={defaultIsExpanded}
                  onClick={() => setDefaultDirCollapsed((prev) => !prev)}
                >
                  {defaultIsExpanded ? (
                    <ChevronDown size={13} className="gl-vdir-chevron" aria-hidden="true" />
                  ) : (
                    <ChevronRight size={13} className="gl-vdir-chevron" aria-hidden="true" />
                  )}
                  <Inbox size={14} className="gl-vdir-icon" aria-hidden="true" />
                  <span className="gl-vdir-name" title={t('sidebarDefaultFolderName')}>
                    {t('sidebarDefaultFolderName')}
                  </span>
                  <span className="gl-vdir-count mono">{uncategorizedThreads.length}</span>
                </button>
              </div>

              {defaultIsExpanded && (
                <div
                  className="gl-vdir-children"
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
                    <div className="gl-vdir-empty-hint" style={{ paddingLeft: '26px' }}>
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
        </div>
      </div>

      <div className="gl-left-footer">
        <button
          type="button"
          className={`gl-left-footer-icon-btn${directoryOpen ? ' active' : ''}`}
          title={t('sidebarDirectoryTitle')}
          aria-label={t('topbarDirectory')}
          aria-haspopup="dialog"
          aria-expanded={directoryOpen}
          onClick={() => setDirectoryOpen(true)}
        >
          <Globe size={15} aria-hidden="true" />
        </button>
        <button
          type="button"
          className={`gl-left-footer-icon-btn${archivedThreadsOpen ? ' active' : ''}`}
          title={t('sidebarArchivedThreadsTitle', { count: archivedCount })}
          aria-label={t('archivedThreadsModalTitle')}
          aria-haspopup="dialog"
          aria-expanded={archivedThreadsOpen}
          onClick={() => setArchivedThreadsOpen(true)}
        >
          <Archive size={15} aria-hidden="true" />
          {archivedCount > 0 && <span className="gl-footer-dot" aria-hidden="true" />}
        </button>
      </div>
      {resizeHandle}
    </aside>
  );
}
