import {
  useState,
  type CSSProperties,
  type DragEvent,
  type ReactNode,
} from 'react';
import { Button, IconButton, Layer, Search, Tag } from '@carbon/react';
import {
  Add,
  Archive,
  Chat,
  ChevronDown,
  ChevronRight,
  Earth,
  Folder,
  FolderAdd,
  FolderOpen,
  InProgress,
  Pin,
  PinFilled,
  SidePanelClose,
  SidePanelOpen,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { ProjectIcon } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { fuzzyQueryScore } from '../../lib/fuzzy';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import {
  UNCATEGORIZED_PROJECT_ID,
  isUncategorizedProjectId,
  type Project,
  type Thread,
} from '../../types/models';

const THREAD_DRAG_MIME = 'application/x-chobits-thread-drag';
const THREAD_DRAG_PREFIX = 'chobits-thread:';

interface RankedThreadEntry {
  thread: Thread;
  proj: Project | null;
  score: number;
}

function sameViewerIdentity(a: string, b: string): boolean {
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return (
      pa.site.toLowerCase() === pb.site.toLowerCase() &&
      pa.uuid.toLowerCase() === pb.uuid.toLowerCase()
    );
  }
  return (
    pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() &&
    pa.shortAtSite.includes('@')
  );
}

function serializeThreadDrag(dt: DataTransfer | null, threadId: string): void {
  if (!dt) return;
  dt.effectAllowed = 'move';
  try {
    dt.setData(THREAD_DRAG_MIME, threadId);
    dt.setData('text/plain', `${THREAD_DRAG_PREFIX}${threadId}`);
  } catch {
    // Ignore synthetic DragEvent environments
  }
}

function readThreadDrag(dt: DataTransfer | null, fallback: string | null): string | null {
  if (dt) {
    try {
      const mimeVal = dt.getData(THREAD_DRAG_MIME);
      if (mimeVal) return mimeVal;
      const plainVal = dt.getData('text/plain');
      if (plainVal.startsWith(THREAD_DRAG_PREFIX)) {
        return plainVal.slice(THREAD_DRAG_PREFIX.length) || fallback;
      }
    } catch {
      // Fall back to state
    }
  }
  return fallback;
}

export interface LeftSidebarProps {
  collapsed?: boolean;
  onExpand?: () => void;
  onCollapse?: () => void;
  resizeHandle?: ReactNode;
}

export function LeftSidebar({
  collapsed = false,
  onExpand,
  onCollapse,
  resizeHandle,
}: LeftSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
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
    toggleProjectFolderCollapsed,
    moveThreadToProject,
    getVisibleProjects,
    getVisibleThreads,
    getProject,
    getThreadAccess,
    getUnreadCountForThread,
    canManageProject,
    canMoveThreadToProject,
    isThreadUserPinned,
    isThreadUserArchived,
    toggleUserThreadPinned,
    toggleUserThreadArchived,
    collapsedProjectsByViewer,
  } = useStudio();

  const [dragThreadId, setDragThreadId] = useState<string | null>(null);
  const [dropTargetProjectId, setDropTargetProjectId] = useState<string | null | undefined>(
    undefined,
  );

  const trimmedQuery = sidebarSearch.trim();
  const visibleProjects = getVisibleProjects();
  const visibleProjectIds = new Set(visibleProjects.map((p) => p.id));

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
          proj?.name ?? t('sidebarDefaultFolderName'),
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
    const userPinDiff =
      Number(isThreadUserPinned(b.thread.id)) - Number(isThreadUserPinned(a.thread.id));
    if (userPinDiff !== 0) return userPinDiff;
    return Number(Boolean(b.thread.pinned)) - Number(Boolean(a.thread.pinned));
  });

  const threadsByProjectId = new Map<string, RankedThreadEntry[]>();
  const uncategorizedThreads: RankedThreadEntry[] = [];
  for (const entry of rankedThreads) {
    const pid = entry.thread.projectId;
    if (pid && visibleProjectIds.has(pid)) {
      const bucket = threadsByProjectId.get(pid) ?? [];
      bucket.push(entry);
      threadsByProjectId.set(pid, bucket);
    } else {
      uncategorizedThreads.push(entry);
    }
  }

  const displayedProjects = visibleProjects
    .map((proj) => {
      const projThreads = threadsByProjectId.get(proj.id) ?? [];
      const projScore = fuzzyQueryScore(trimmedQuery, [
        proj.name,
        proj.description,
        proj.id,
        proj.creator,
      ]);
      const topThreadScore = projThreads[0]?.score ?? 0;
      return {
        proj,
        projThreads,
        score: Math.max(projScore, topThreadScore),
        matches: !trimmedQuery || projScore > 0 || projThreads.length > 0,
      };
    })
    .filter((entry) => entry.matches);

  if (trimmedQuery) {
    displayedProjects.sort((a, b) => b.score - a.score);
  }

  const viewerCollapsed = collapsedProjectsByViewer[viewer] ?? {};
  const draggedThread = dragThreadId
    ? visibleThreads.find((th) => th.id === dragThreadId) ?? null
    : null;

  const canDropOnTarget = (targetProjectId: string | null): boolean => {
    if (!draggedThread) return false;
    return canMoveThreadToProject(draggedThread, targetProjectId);
  };

  const clearDragState = () => {
    setDragThreadId(null);
    setDropTargetProjectId(undefined);
  };

  const handleDropOnProject = (e: DragEvent<HTMLElement>, targetProjectId: string | null) => {
    e.preventDefault();
    e.stopPropagation();
    const tid = readThreadDrag(e.dataTransfer, dragThreadId);
    const thread = tid ? visibleThreads.find((th) => th.id === tid) ?? null : null;
    if (thread && canMoveThreadToProject(thread, targetProjectId)) {
      moveThreadToProject(thread.id, targetProjectId);
    }
    clearDragState();
  };

  const canTalkInProject = (proj: Project): boolean => {
    if (proj.status === 'archived') return false;
    if (canManageProject(proj)) return true;
    return proj.members.some(
      (m) =>
        sameViewerIdentity(m.address, viewer) &&
        (m.permission === 'talk' || m.permission === 'admin'),
    );
  };

  const renderThreadRow = ({ thread }: RankedThreadEntry): ReactNode => {
    const isActive = centerView === 'thread' && thread.id === activeThreadId;
    const access = getThreadAccess(thread);
    const unread = getUnreadCountForThread(thread);
    const postCount = thread.items.filter((i) => i.type === 'post').length;
    const runningCount = thread.items.filter(
      (i) => i.type === 'run' && i.status === 'running',
    ).length;
    const userPinned = isThreadUserPinned(thread.id);
    const isClosed = thread.status === 'closed';

    return (
      <div
        key={thread.id}
        className="cb-thread-row-wrap"
        draggable={access.canTalk}
        data-thread-id={thread.id}
        data-thread-status={thread.status}
        onDragStart={(e) => {
          if (!access.canTalk) return;
          e.stopPropagation();
          setDragThreadId(thread.id);
          serializeThreadDrag(e.dataTransfer, thread.id);
        }}
        onDragEnd={clearDragState}
      >
        <button
          type="button"
          className={`cb-nav-item is-thread-card${isActive ? ' is-active' : ''}${
            isClosed ? ' is-closed' : ''
          }`}
          style={{ '--nav-indent': '14px' } as CSSProperties}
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
                #{thread.iid} ·{' '}
                {t(postCount === 1 ? 'messageCountOne' : 'messageCountMany', { count: postCount })}
                {!access.canTalk ? ` · ${tc('permRead')}` : ''}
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

  const renderProjectFolder = (proj: Project, projThreads: RankedThreadEntry[]): ReactNode => {
    const isExpanded = trimmedQuery ? true : !viewerCollapsed[proj.id];
    const isProjActive =
      (centerView === 'project' || centerView === 'project-wiki') && activeProjectId === proj.id;
    const isDropTarget = dropTargetProjectId === proj.id;
    const allowTalk = canTalkInProject(proj);

    return (
      <div key={proj.id} data-project-folder-id={proj.id}>
        <div
          className={`cb-vdir-row${isProjActive ? ' is-active' : ''}${
            isDropTarget ? ' is-drop-target' : ''
          }`}
          onDragOver={(e) => {
            if (!canDropOnTarget(proj.id)) return;
            e.preventDefault();
            e.stopPropagation();
            if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
            if (!isDropTarget) setDropTargetProjectId(proj.id);
          }}
          onDragLeave={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget as Node | null) && isDropTarget) {
              setDropTargetProjectId(undefined);
            }
          }}
          onDrop={(e) => handleDropOnProject(e, proj.id)}
        >
          <button
            type="button"
            className="cb-folder-collapse-btn"
            aria-expanded={isExpanded}
            aria-label={
              isExpanded
                ? t('sidebarCollapseProjectAria', { name: proj.name })
                : t('sidebarExpandProjectAria', { name: proj.name })
            }
            title={
              isExpanded
                ? t('sidebarCollapseProjectAria', { name: proj.name })
                : t('sidebarExpandProjectAria', { name: proj.name })
            }
            onClick={() => toggleProjectFolderCollapsed(proj.id)}
          >
            {isExpanded ? (
              <ChevronDown size={14} aria-hidden="true" />
            ) : (
              <ChevronRight size={14} aria-hidden="true" />
            )}
          </button>

          <button
            type="button"
            className="cb-nav-item cb-folder-title-btn is-flex-1"
            title={
              proj.description
                ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' })
                : t('sidebarOpenProjectTitle', { name: proj.name })
            }
            onClick={() => openProjectDashboard(proj.id)}
          >
            <ProjectIcon
              icon={proj.icon}
              color={proj.color}
              isExpanded={isExpanded}
              size={16}
              className="cb-icon-fixed"
            />
            <span className="cb-nav-item-main">{proj.name}</span>
            <span className="cb-helper-mono">{projThreads.length}</span>
          </button>

          {allowTalk && (
            <div className="cb-vdir-actions">
              <IconButton
                kind="ghost"
                size="sm"
                label={t('projectNewThreadTitle')}
                data-project-new-thread-btn={proj.id}
                onClick={() => openNewThreadModal(proj.id)}
              >
                <Add size={14} />
              </IconButton>
            </div>
          )}
        </div>

        {isExpanded && (
          <div
            onDragOver={(e) => {
              if (!canDropOnTarget(proj.id)) return;
              e.preventDefault();
              e.stopPropagation();
              if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
              if (!isDropTarget) setDropTargetProjectId(proj.id);
            }}
            onDrop={(e) => handleDropOnProject(e, proj.id)}
          >
            {projThreads.map((entry) => renderThreadRow(entry))}
            {projThreads.length === 0 && !trimmedQuery && (
              <div className="cb-empty-hint">{t('sidebarEmptyFolder')}</div>
            )}
          </div>
        )}
      </div>
    );
  };

  const uncategorizedLabel = t('sidebarDefaultFolderName');
  const uncategorizedIsExpanded = trimmedQuery
    ? true
    : !viewerCollapsed[UNCATEGORIZED_PROJECT_ID];
  const isUncategorizedActive =
    centerView === 'project' && isUncategorizedProjectId(activeProjectId);
  const isUncategorizedDropTarget = dropTargetProjectId === null;
  const showUncategorizedFolder =
    !trimmedQuery ||
    uncategorizedThreads.length > 0 ||
    fuzzyQueryScore(trimmedQuery, [uncategorizedLabel]) > 0 ||
    displayedProjects.length === 0;

  if (collapsed) {
    const activeNonArchivedThreads = visibleThreads.filter((th) => !isThreadUserArchived(th.id));
    const totalUnreadThreads = activeNonArchivedThreads.reduce(
      (sum, th) => sum + (getUnreadCountForThread(th) > 0 ? 1 : 0),
      0,
    );
    const hasRunningTurn = activeNonArchivedThreads.some((th) =>
      th.items.some((item) => item.type === 'run' && item.status === 'running'),
    );
    const latestThread =
      activeNonArchivedThreads.find((th) => th.id === activeThreadId) ??
      [...activeNonArchivedThreads].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))[0];

    return (
      <aside className="gl-left is-rail" aria-label={t('sidebarWorkspace')}>
        <div className="cb-left-rail-top">
          {onExpand && (
            <button
              type="button"
              className="cb-left-rail-btn"
              aria-label={t('sidebarExpandAria')}
              title={t('sidebarExpandAria')}
              onClick={onExpand}
            >
              <SidePanelOpen size={18} aria-hidden="true" />
            </button>
          )}
          <button
            type="button"
            className="cb-left-rail-btn is-accent"
            aria-label={t('sidebarNewThreadBtn').replace(/^\+\s*/, '')}
            title={t('sidebarNewThreadBtn').replace(/^\+\s*/, '')}
            onClick={() => openNewThreadModal()}
          >
            <Add size={18} aria-hidden="true" />
          </button>
        </div>

        <span className="cb-left-rail-divider" aria-hidden="true" />

        <div className="cb-left-rail-scroll">
          {visibleProjects.map((proj) => {
            const isProjActive =
              (centerView === 'project' || centerView === 'project-wiki') &&
              activeProjectId === proj.id;
            return (
              <button
                key={proj.id}
                type="button"
                className={`cb-left-rail-btn${isProjActive ? ' is-active' : ''}`}
                aria-label={t('sidebarOpenProjectTitle', { name: proj.name })}
                title={proj.name}
                onClick={() => openProjectDashboard(proj.id)}
              >
                <ProjectIcon icon={proj.icon} color={proj.color} size={18} fallbackDetails />
              </button>
            );
          })}

          <button
            type="button"
            className={`cb-left-rail-btn${isUncategorizedActive ? ' is-active' : ''}`}
            aria-label={t('sidebarOpenProjectTitle', { name: uncategorizedLabel })}
            title={uncategorizedLabel}
            onClick={() => openProjectDashboard(UNCATEGORIZED_PROJECT_ID)}
          >
            <Folder size={18} aria-hidden="true" />
          </button>

          <button
            type="button"
            className="cb-left-rail-btn"
            aria-label={t('sidebarCreateProjectTitle')}
            title={t('sidebarCreateProjectTitle')}
            onClick={() => setNewProjectModalOpen(true)}
          >
            <FolderAdd size={18} aria-hidden="true" />
          </button>

          <span className="cb-left-rail-divider" aria-hidden="true" />

          <button
            type="button"
            className="cb-left-rail-btn"
            aria-label={`${t('sidebarThreads')} (${activeNonArchivedThreads.length})`}
            title={`${t('sidebarThreads')} (${activeNonArchivedThreads.length})`}
            onClick={() => {
              if (latestThread) {
                openThread(latestThread.id);
              } else if (onExpand) {
                onExpand();
              } else {
                openNewThreadModal();
              }
            }}
          >
            <Chat size={18} aria-hidden="true" />
            {totalUnreadThreads > 0 && (
              <span className="cb-left-rail-count" aria-hidden="true">
                {totalUnreadThreads > 99 ? '99+' : totalUnreadThreads}
              </span>
            )}
            {hasRunningTurn && totalUnreadThreads === 0 && (
              <span className="cb-left-rail-dot" aria-hidden="true" />
            )}
          </button>
        </div>

        <div className="cb-left-rail-bottom">
          <span className="cb-left-rail-divider" aria-hidden="true" />
          <button
            type="button"
            className="cb-left-rail-btn"
            aria-pressed={directoryOpen}
            aria-label={t('topbarDirectory')}
            title={t('topbarDirectory')}
            onClick={() => setDirectoryOpen(!directoryOpen)}
          >
            <Earth size={18} aria-hidden="true" />
          </button>
          <button
            type="button"
            className="cb-left-rail-btn"
            aria-pressed={archivedThreadsOpen}
            aria-label={t('sidebarArchivedThreadsTitle', { count: archivedCount })}
            title={t('sidebarArchivedThreadsTitle', { count: archivedCount })}
            onClick={() => setArchivedThreadsOpen(!archivedThreadsOpen)}
          >
            <Archive size={18} aria-hidden="true" />
          </button>
        </div>
      </aside>
    );
  }

  return (
    <aside className="gl-left">
      <div className="cb-sidebar-header">
        <div className="cb-row-between">
          <span className="cb-row-inline">
            <strong className="cb-sidebar-heading">{t('sidebarWorkspace')}</strong>
            {onCollapse && (
              <IconButton
                kind="ghost"
                size="sm"
                label={t('sidebarCollapseAria')}
                onClick={onCollapse}
              >
                <SidePanelClose size={16} />
              </IconButton>
            )}
          </span>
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
        {/* Unified Projects (as folders) & Threads Section */}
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
              iconDescription={t('sidebarCreateProjectTitle')}
              onClick={() => setNewProjectModalOpen(true)}
            />
          </div>

          {displayedProjects.map(({ proj, projThreads }) => renderProjectFolder(proj, projThreads))}

          {/* Built-in Uncategorized Project Folder (projectId === null) */}
          {showUncategorizedFolder && (
            <div data-project-folder-id={UNCATEGORIZED_PROJECT_ID}>
              <div
                className={`cb-vdir-row${isUncategorizedActive ? ' is-active' : ''}${
                  isUncategorizedDropTarget ? ' is-drop-target' : ''
                }`}
                onDragOver={(e) => {
                  if (!canDropOnTarget(null)) return;
                  e.preventDefault();
                  e.stopPropagation();
                  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                  if (!isUncategorizedDropTarget) setDropTargetProjectId(null);
                }}
                onDragLeave={(e) => {
                  if (
                    !e.currentTarget.contains(e.relatedTarget as Node | null) &&
                    isUncategorizedDropTarget
                  ) {
                    setDropTargetProjectId(undefined);
                  }
                }}
                onDrop={(e) => handleDropOnProject(e, null)}
              >
                <button
                  type="button"
                  className="cb-folder-collapse-btn"
                  aria-expanded={uncategorizedIsExpanded}
                  aria-label={
                    uncategorizedIsExpanded
                      ? t('sidebarCollapseProjectAria', { name: uncategorizedLabel })
                      : t('sidebarExpandProjectAria', { name: uncategorizedLabel })
                  }
                  title={
                    uncategorizedIsExpanded
                      ? t('sidebarCollapseProjectAria', { name: uncategorizedLabel })
                      : t('sidebarExpandProjectAria', { name: uncategorizedLabel })
                  }
                  onClick={() => toggleProjectFolderCollapsed(UNCATEGORIZED_PROJECT_ID)}
                >
                  {uncategorizedIsExpanded ? (
                    <ChevronDown size={14} aria-hidden="true" />
                  ) : (
                    <ChevronRight size={14} aria-hidden="true" />
                  )}
                </button>

                <button
                  type="button"
                  className="cb-nav-item cb-folder-title-btn is-flex-1"
                  title={t('sidebarOpenProjectTitle', { name: uncategorizedLabel })}
                  onClick={() => openProjectDashboard(UNCATEGORIZED_PROJECT_ID)}
                >
                  {uncategorizedIsExpanded ? (
                    <FolderOpen size={16} className="cb-icon-fixed" aria-hidden="true" />
                  ) : (
                    <Folder size={16} className="cb-icon-fixed" aria-hidden="true" />
                  )}
                  <span className="cb-nav-item-main">{uncategorizedLabel}</span>
                  <span className="cb-helper-mono">{uncategorizedThreads.length}</span>
                </button>

                <div className="cb-vdir-actions">
                  <IconButton
                    kind="ghost"
                    size="sm"
                    label={t('sidebarNewUncategorizedThreadTitle')}
                    onClick={() => openNewThreadModal(null)}
                  >
                    <Add size={14} />
                  </IconButton>
                </div>
              </div>

              {uncategorizedIsExpanded && (
                <div
                  onDragOver={(e) => {
                    if (!canDropOnTarget(null)) return;
                    e.preventDefault();
                    e.stopPropagation();
                    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
                    if (!isUncategorizedDropTarget) setDropTargetProjectId(null);
                  }}
                  onDrop={(e) => handleDropOnProject(e, null)}
                >
                  {uncategorizedThreads.length > 0 ? (
                    uncategorizedThreads.map((entry) => renderThreadRow(entry))
                  ) : (
                    <div className="cb-empty-hint">
                      {trimmedQuery
                        ? t('sidebarNoMatchingThreads')
                        : displayedProjects.length === 0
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
