import { memo, useState, type CSSProperties, type DragEvent, type ReactNode } from 'react';
import { Button, Layer, Search } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import {
  Add, Archive, Book, Chat, ChevronDown, ChevronRight, Earth, EventSchedule, Folder, FolderAdd,
  FolderOpen, Home, InProgress, Pin, PinFilled, SidePanelClose, SidePanelOpen,
} from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioChannelSelector, useStudioSelector } from '../../api/studioContext';
import { ProjectIcon } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { fuzzyQueryScore } from '../../lib/fuzzy';
import { isRemoteThread } from '../../lib/studioRouter';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, type Project, type Thread } from '../../types/models';

const THREAD_DRAG_MIME = 'application/x-chobits-thread-drag';
const THREAD_DRAG_PREFIX = 'chobits-thread:';

interface RankedThreadEntry { thread: Thread; proj: Project | null; score: number; }

function readThreadDrag(dt: DataTransfer | null, fallback: string | null): string | null {
  try {
    const mimeVal = dt?.getData(THREAD_DRAG_MIME);
    if (mimeVal) return mimeVal;
    const plainVal = dt?.getData('text/plain');
    if (plainVal?.startsWith(THREAD_DRAG_PREFIX)) return plainVal.slice(THREAD_DRAG_PREFIX.length) || fallback;
  } catch { /* fallback */ }
  return fallback;
}

export interface LeftSidebarProps {
  collapsed?: boolean;
  onExpand?: () => void;
  onCollapse?: () => void;
  resizeHandle?: ReactNode;
}

export const LeftSidebar = memo(function LeftSidebar({
  collapsed = false, onExpand, onCollapse, resizeHandle,
}: LeftSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const sidebarSearch = useStudioChannelSelector('search', (s) => s.sidebarSearch);
  const {
    centerView, activeProjectId, activeThreadId,
    directoryOpen, archivedThreadsOpen, viewerCollapsed, visibleProjects, visibleThreads,
    actionableCount, enabledCronjobsCount, totalWikiPages,
    getProject, getThreadAccess, getUnreadCountForThread, canTalkInProject,
    canMoveThreadToProject, isThreadUserPinned, isThreadUserArchived,
  } = useStudioSelector(
    (s) => {
      const projects = s.getVisibleProjects();
      return {
        centerView: s.centerView, activeProjectId: s.activeProjectId,
        activeThreadId: s.activeThreadId, directoryOpen: s.directoryOpen,
        archivedThreadsOpen: s.archivedThreadsOpen, viewerCollapsed: s.collapsedProjectsByViewer[s.viewer],
        visibleProjects: projects, visibleThreads: s.getVisibleThreads(),
        actionableCount: s.getDashboardActionableCount(),
        enabledCronjobsCount: s.cronjobs.reduce((n, j) => n + (j.enabled ? 1 : 0), 0),
        totalWikiPages: projects.reduce((sum, proj) => sum + (s.wikiByProject[proj.id]?.length ?? 0), 0),
        getProject: s.getProject, getThreadAccess: s.getThreadAccess,
        getUnreadCountForThread: s.getUnreadCountForThread, canTalkInProject: s.canTalkInProject,
        canMoveThreadToProject: s.canMoveThreadToProject, isThreadUserPinned: s.isThreadUserPinned,
        isThreadUserArchived: s.isThreadUserArchived,
      };
    },
    shallowEqual,
  );

  const [dragThreadId, setDragThreadId] = useState<string | null>(null);
  const [dropTargetProjectId, setDropTargetProjectId] = useState<string | null | undefined>(undefined);

  const trimmedQuery = sidebarSearch.trim();
  const uncategorizedLabel = t('sidebarDefaultFolderName');
  const isUncategorizedActive = centerView === 'project' && isUncategorizedProjectId(activeProjectId);
  const archivedCount = visibleThreads.reduce((n, th) => n + (isThreadUserArchived(th.id) ? 1 : 0), 0);

  if (collapsed) {
    const activeThreads = visibleThreads.filter((th) => !isThreadUserArchived(th.id));
    const totalUnread = activeThreads.reduce((sum, th) => sum + (getUnreadCountForThread(th) > 0 ? 1 : 0), 0);
    const hasRunning = activeThreads.some((th) => th.items.some((it) => it.type === 'run' && it.status === 'running'));
    const latestThread = activeThreads.find((th) => th.id === activeThreadId) ?? [...activeThreads].sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))[0];
    const newThreadLabel = t('sidebarNewThreadBtn').replace(/^\+\s*/, '');
    const threadsLabel = `${t('sidebarThreads')} (${activeThreads.length})`;
    const archivedLabel = t('sidebarArchivedThreadsTitle', { count: archivedCount });

    return (
      <aside className="gl-left is-rail" aria-label={t('sidebarWorkspace')}>
        <div className="cb-left-rail-top">
          {onExpand && <button type="button" className="cb-left-rail-btn" aria-label={t('sidebarExpandAria')} title={t('sidebarExpandAria')} onClick={onExpand}><SidePanelOpen size={18} aria-hidden="true" /></button>}
          <button type="button" className="cb-left-rail-btn is-accent" aria-label={newThreadLabel} title={newThreadLabel} onClick={() => actions.openNewThreadModal()}><Add size={18} aria-hidden="true" /></button>
        </div>
        <span className="cb-left-rail-divider" aria-hidden="true" />
        <div className="cb-left-rail-scroll">
          {visibleProjects.map((proj) => (
            <button key={proj.id} type="button" className={`cb-left-rail-btn${(centerView === 'project' || centerView === 'project-wiki') && activeProjectId === proj.id ? ' is-active' : ''}`} aria-label={t('sidebarOpenProjectTitle', { name: proj.name })} title={proj.name} onClick={() => actions.openProjectDashboard(proj.id)}>
              <ProjectIcon icon={proj.icon} color={proj.color} size={18} fallbackDetails />
            </button>
          ))}
          <button type="button" className={`cb-left-rail-btn${isUncategorizedActive ? ' is-active' : ''}`} aria-label={t('sidebarOpenProjectTitle', { name: uncategorizedLabel })} title={uncategorizedLabel} onClick={() => actions.openProjectDashboard(UNCATEGORIZED_PROJECT_ID)}><Folder size={18} aria-hidden="true" /></button>
          <button type="button" className="cb-left-rail-btn" aria-label={t('sidebarCreateProjectTitle')} title={t('sidebarCreateProjectTitle')} onClick={() => actions.setNewProjectModalOpen(true)}><FolderAdd size={18} aria-hidden="true" /></button>
          <span className="cb-left-rail-divider" aria-hidden="true" />
          <button type="button" className="cb-left-rail-btn" aria-label={threadsLabel} title={threadsLabel} onClick={() => { if (latestThread) actions.openThread(latestThread.id); else if (onExpand) onExpand(); else actions.openNewThreadModal(); }}>
            <Chat size={18} aria-hidden="true" />
            {totalUnread > 0 && <span className="cb-left-rail-count" aria-hidden="true">{totalUnread > 99 ? '99+' : totalUnread}</span>}
            {hasRunning && totalUnread === 0 && <span className="cb-left-rail-dot" aria-hidden="true" />}
          </button>
        </div>
        <div className="cb-left-rail-bottom">
          <span className="cb-left-rail-divider" aria-hidden="true" />
          <button type="button" className="cb-left-rail-btn" aria-pressed={directoryOpen} aria-label={t('topbarDirectory')} title={t('topbarDirectory')} onClick={() => actions.setDirectoryOpen(!directoryOpen)}><Earth size={18} aria-hidden="true" /></button>
          <button type="button" className="cb-left-rail-btn" aria-pressed={archivedThreadsOpen} aria-label={archivedLabel} title={archivedLabel} onClick={() => actions.setArchivedThreadsOpen(!archivedThreadsOpen)}><Archive size={18} aria-hidden="true" /></button>
        </div>
      </aside>
    );
  }

  const visibleProjectIds = new Set(visibleProjects.map((p) => p.id));
  const rankedThreads: RankedThreadEntry[] = visibleThreads
    .filter((thread) => !isThreadUserArchived(thread.id))
    .map((thread) => {
      const proj = getProject(thread.projectId);
      return {
        thread, proj,
        score: fuzzyQueryScore(trimmedQuery, [`#${thread.iid}`, String(thread.iid), thread.title, proj?.name ?? uncategorizedLabel, thread.hostSite]),
      };
    })
    .filter((e) => e.score > 0)
    .sort((a, b) => {
      const closedDiff = Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed');
      if (closedDiff !== 0) return closedDiff;
      if (trimmedQuery) return b.score - a.score;
      const pinDiff = Number(isThreadUserPinned(b.thread.id)) - Number(isThreadUserPinned(a.thread.id));
      return pinDiff !== 0 ? pinDiff : Number(Boolean(b.thread.pinned)) - Number(Boolean(a.thread.pinned));
    });

  const threadsByProjectId = new Map<string, RankedThreadEntry[]>();
  const uncategorizedThreads: RankedThreadEntry[] = [];
  for (const entry of rankedThreads) {
    const pid = entry.thread.projectId;
    if (pid && visibleProjectIds.has(pid)) {
      const bucket = threadsByProjectId.get(pid);
      if (bucket) bucket.push(entry); else threadsByProjectId.set(pid, [entry]);
    } else uncategorizedThreads.push(entry);
  }

  const displayedProjects = visibleProjects
    .map((proj) => {
      const projThreads = threadsByProjectId.get(proj.id) ?? [];
      const projScore = fuzzyQueryScore(trimmedQuery, [proj.name, proj.description, proj.id, proj.creator]);
      return { proj, projThreads, score: Math.max(projScore, projThreads[0]?.score ?? 0), matches: !trimmedQuery || projScore > 0 || projThreads.length > 0 };
    })
    .filter((e) => e.matches);
  if (trimmedQuery) displayedProjects.sort((a, b) => b.score - a.score);

  const draggedThread = dragThreadId ? visibleThreads.find((th) => th.id === dragThreadId) ?? null : null;
  const clearDrag = () => { setDragThreadId(null); setDropTargetProjectId(undefined); };
  const handleDrop = (e: DragEvent<HTMLElement>, targetProjectId: string | null) => {
    e.preventDefault(); e.stopPropagation();
    const tid = readThreadDrag(e.dataTransfer, dragThreadId);
    const thread = tid ? visibleThreads.find((th) => th.id === tid) ?? null : null;
    if (thread && canMoveThreadToProject(thread, targetProjectId)) actions.moveThreadToProject(thread.id, targetProjectId);
    clearDrag();
  };

  const renderThreadRow = ({ thread }: RankedThreadEntry): ReactNode => {
    const access = getThreadAccess(thread);
    const unread = getUnreadCountForThread(thread);
    let postCount = 0; let runningCount = 0;
    for (const it of thread.items) { if (it.type === 'post') postCount++; else if (it.type === 'run' && it.status === 'running') runningCount++; }
    const userPinned = isThreadUserPinned(thread.id);
    const isClosed = thread.status === 'closed';

    return (
      <div
        key={thread.id} className="cb-thread-row-wrap" draggable={access.canTalk} data-thread-id={thread.id} data-thread-status={thread.status}
        onDragStart={(e) => {
          if (!access.canTalk) return;
          e.stopPropagation();
          setDragThreadId(thread.id);
          if (e.dataTransfer) {
            e.dataTransfer.effectAllowed = 'move';
            try { e.dataTransfer.setData(THREAD_DRAG_MIME, thread.id); e.dataTransfer.setData('text/plain', `${THREAD_DRAG_PREFIX}${thread.id}`); } catch { /* synthetic */ }
          }
        }}
        onDragEnd={clearDrag}
      >
        <button type="button" className={`cb-nav-item is-thread-card${centerView === 'thread' && thread.id === activeThreadId ? ' is-active' : ''}${isClosed ? ' is-closed' : ''}`} style={{ '--nav-indent': '14px' } as CSSProperties} onClick={() => actions.openThread(thread.id)}>
          <div className="cb-row-between">
            <span className="cb-nav-item-main" title={thread.title}>
              {userPinned && <PinFilled size={12} className="cb-pin-inline" aria-hidden="true" />}{thread.title}
            </span>
            <span className="cb-nav-item-meta">
              {runningCount > 0 && <InProgress size={14} className="cb-running-icon" aria-label={tc('runRunning')} />}
              {unread > 0 && <Tag size="sm" type="blue">{unread}</Tag>}
              {isClosed && <Tag size="sm" type="gray">{tc('statusClosed')}</Tag>}
            </span>
          </div>
          {!isClosed && (
            <div className="cb-thread-subrow">
              <span className="mono cb-flex-1-truncate">
                #{thread.iid} · {t(postCount === 1 ? 'messageCountOne' : 'messageCountMany', { count: postCount })}{!access.canTalk ? ` · ${tc('permRead')}` : ''}
              </span>
              {isRemoteThread(thread) && <Tag size="sm" type="blue">{thread.hostSite}</Tag>}
              {thread.syncStatus === 'stale' && <Tag size="sm" type="warm-gray">stale</Tag>}
              {(thread.pendingSubmissions?.length ?? 0) > 0 && <Tag size="sm" type="purple">{thread.pendingSubmissions!.length}</Tag>}
            </div>
          )}
        </button>
        <div className="cb-thread-quick-actions">
          <IconButton kind="ghost" size="sm" label={userPinned ? t('sidebarUnpinThreadTitle') : t('sidebarPinThreadTitle')} onClick={() => actions.toggleUserThreadPinned(thread.id)}>
            {userPinned ? <PinFilled size={14} /> : <Pin size={14} />}
          </IconButton>
          <IconButton kind="ghost" size="sm" label={t('sidebarArchiveThreadTitle')} data-archive-thread-btn={thread.id} onClick={() => actions.toggleUserThreadArchived(thread.id)}>
            <Archive size={14} />
          </IconButton>
        </div>
      </div>
    );
  };

  const renderFolder = (opts: {
    folderId: string; targetProjectId: string | null; name: string; title: string; icon: ReactNode;
    threads: RankedThreadEntry[]; isActive: boolean; allowNewThread: boolean;
    newThreadLabel: string; newThreadDataAttr?: string; emptyHint: string | null;
  }): ReactNode => {
    const isExpanded = trimmedQuery ? true : !viewerCollapsed?.[opts.folderId];
    const isDropTarget = dropTargetProjectId === opts.targetProjectId;
    const toggleAria = isExpanded ? t('sidebarCollapseProjectAria', { name: opts.name }) : t('sidebarExpandProjectAria', { name: opts.name });
    const onDragOver = (e: DragEvent<HTMLElement>) => {
      if (!draggedThread || !canMoveThreadToProject(draggedThread, opts.targetProjectId)) return;
      e.preventDefault(); e.stopPropagation();
      if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
      if (!isDropTarget) setDropTargetProjectId(opts.targetProjectId);
    };

    return (
      <div key={opts.folderId} data-project-folder-id={opts.folderId}>
        <div
          className={`cb-vdir-row${opts.isActive ? ' is-active' : ''}${isDropTarget ? ' is-drop-target' : ''}`}
          onDragOver={onDragOver}
          onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null) && isDropTarget) setDropTargetProjectId(undefined); }}
          onDrop={(e) => handleDrop(e, opts.targetProjectId)}
        >
          <button type="button" className="cb-folder-collapse-btn" aria-expanded={isExpanded} aria-label={toggleAria} title={toggleAria} onClick={() => actions.toggleProjectFolderCollapsed(opts.folderId)}>
            {isExpanded ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
          </button>
          <button type="button" className="cb-nav-item cb-folder-title-btn is-flex-1" title={opts.title} onClick={() => actions.openProjectDashboard(opts.folderId)}>
            {opts.icon}<span className="cb-nav-item-main">{opts.name}</span><span className="cb-helper-mono">{opts.threads.length}</span>
          </button>
          {opts.allowNewThread && (
            <div className="cb-vdir-actions">
              <IconButton kind="ghost" size="sm" label={opts.newThreadLabel} {...(opts.newThreadDataAttr ? { 'data-project-new-thread-btn': opts.newThreadDataAttr } : {})} onClick={() => actions.openNewThreadModal(opts.targetProjectId)}>
                <Add size={14} />
              </IconButton>
            </div>
          )}
        </div>
        {isExpanded && (
          <div onDragOver={onDragOver} onDrop={(e) => handleDrop(e, opts.targetProjectId)}>
            {opts.threads.map(renderThreadRow)}
            {opts.threads.length === 0 && opts.emptyHint && <div className="cb-empty-hint">{opts.emptyHint}</div>}
          </div>
        )}
      </div>
    );
  };

  const showUncategorized = !trimmedQuery || uncategorizedThreads.length > 0 || fuzzyQueryScore(trimmedQuery, [uncategorizedLabel]) > 0 || displayedProjects.length === 0;
  const uncategorizedExpanded = trimmedQuery ? true : !viewerCollapsed?.[UNCATEGORIZED_PROJECT_ID];

  return (
    <aside className="gl-left">
      <div className="cb-sidebar-header">
        <div className="cb-row-between">
          <span className="cb-row-inline">
            <strong className="cb-sidebar-heading">{t('sidebarWorkspace')}</strong>
            {onCollapse && <IconButton kind="ghost" size="sm" label={t('sidebarCollapseAria')} onClick={onCollapse}><SidePanelClose size={16} /></IconButton>}
          </span>
          <Button kind="tertiary" size="sm" renderIcon={Add} onClick={() => actions.openNewThreadModal()}>{t('sidebarNewThreadBtn').replace(/^\+\s*/, '')}</Button>
        </div>
        <Layer>
          <Search size="sm" labelText={t('sidebarSearchPlaceholder')} placeholder={t('sidebarSearchPlaceholder')} closeButtonLabelText={t('sidebarClearSearch')} value={sidebarSearch} onChange={(e) => actions.setSidebarSearch(e.target.value)} onClear={() => actions.setSidebarSearch('')} />
        </Layer>
      </div>

      <div className="cb-sidebar-scroll">
        <nav className="cb-mobile-nav-section" aria-label={t('topbarNavAria')}>
          <button type="button" className={`cb-nav-item${centerView === 'dashboard' ? ' is-active' : ''}`} onClick={() => actions.openDashboard()}>
            <Home size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarDashboard')}</span>
            {actionableCount > 0 && <Tag size="sm" type="blue">{actionableCount}</Tag>}
          </button>
          <button type="button" className={`cb-nav-item${centerView === 'wiki' ? ' is-active' : ''}`} onClick={() => actions.openGlobalWiki()}>
            <Book size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarWiki')}</span>
            {totalWikiPages > 0 && <Tag size="sm" type="gray">{totalWikiPages}</Tag>}
          </button>
          <button type="button" className={`cb-nav-item${centerView === 'cronjobs' ? ' is-active' : ''}`} onClick={() => actions.openCronjobsPage()}>
            <EventSchedule size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarCronjobs')}</span>
            {enabledCronjobsCount > 0 && <Tag size="sm" type="gray">{enabledCronjobsCount}</Tag>}
          </button>
        </nav>

        <section className="cb-sidebar-section">
          <div className="cb-sidebar-section-head">
            <span className="cb-row-inline"><span>{t('sidebarThreads')}</span><Tag size="sm" type="gray">{rankedThreads.length}</Tag></span>
            <IconButton kind="ghost" size="sm" label={t('sidebarCreateProjectTitle')} onClick={() => actions.setNewProjectModalOpen(true)}><FolderAdd size={16} /></IconButton>
          </div>

          {displayedProjects.map(({ proj, projThreads }) => {
            const isExpanded = trimmedQuery ? true : !viewerCollapsed?.[proj.id];
            const allowTalk = proj.status !== 'archived' && canTalkInProject(proj);
            return renderFolder({
              folderId: proj.id, targetProjectId: proj.id, name: proj.name,
              title: proj.description ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' }) : t('sidebarOpenProjectTitle', { name: proj.name }),
              icon: <ProjectIcon icon={proj.icon} color={proj.color} isExpanded={isExpanded} size={16} className="cb-icon-fixed" />,
              threads: projThreads, isActive: (centerView === 'project' || centerView === 'project-wiki') && activeProjectId === proj.id,
              allowNewThread: allowTalk, newThreadLabel: t('projectNewThreadTitle'), newThreadDataAttr: proj.id, emptyHint: !trimmedQuery ? t('sidebarEmptyFolder') : null,
            });
          })}

          {showUncategorized && renderFolder({
            folderId: UNCATEGORIZED_PROJECT_ID, targetProjectId: null, name: uncategorizedLabel,
            title: t('sidebarOpenProjectTitle', { name: uncategorizedLabel }),
            icon: uncategorizedExpanded ? <FolderOpen size={16} className="cb-icon-fixed" aria-hidden="true" /> : <Folder size={16} className="cb-icon-fixed" aria-hidden="true" />,
            threads: uncategorizedThreads, isActive: isUncategorizedActive, allowNewThread: true,
            newThreadLabel: t('sidebarNewUncategorizedThreadTitle'),
            emptyHint: trimmedQuery ? t('sidebarNoMatchingThreads') : displayedProjects.length === 0 ? t('sidebarNoFilteredThreads') : t('sidebarEmptyFolder'),
          })}
        </section>
      </div>

      <div className="cb-sidebar-footer">
        <Button kind={directoryOpen ? 'secondary' : 'ghost'} size="sm" renderIcon={Earth} onClick={() => actions.setDirectoryOpen(true)}>{t('topbarDirectory')}</Button>
        <IconButton kind={archivedThreadsOpen ? 'secondary' : 'ghost'} size="sm" label={t('sidebarArchivedThreadsTitle', { count: archivedCount })} onClick={() => actions.setArchivedThreadsOpen(true)}><Archive size={16} /></IconButton>
      </div>
      {resizeHandle}
    </aside>
  );
});
