import {
  Archive,
  ChevronDown,
  ChevronRight,
  FileText,
  FolderOpen,
  Globe,
  Plus,
  Search,
} from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { groupWikiPages } from '../../lib/wikiToc';
import type { Project } from '../../types/models';

export interface WikiLeftSidebarProps {
  project: Project;
  resizeHandle?: ReactNode;
}

/**
 * Left documentation sidebar displayed in Project Wiki view with collapsible Content Groups.
 */
export function WikiLeftSidebar({ project, resizeHandle }: WikiLeftSidebarProps) {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    wikiByProject,
    activeWikiSlugByProject,
    wikiDraftMode,
    canManageProject,
    openProjectDashboard,
    selectProjectWikiPage,
    startNewWikiPage,
    threads,
    getThreadAccess,
    isThreadUserArchived,
    directoryOpen,
    setDirectoryOpen,
    archivedThreadsOpen,
    setArchivedThreadsOpen,
  } = useStudio();

  const archivedCount = threads.filter(
    (th) => isThreadUserArchived(th.id) && getThreadAccess(th).canRead,
  ).length;

  const [query, setQuery] = useState('');
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});

  const pages = wikiByProject[project.id] ?? [];
  const activeSlug = activeWikiSlugByProject[project.id] ?? pages[0]?.slug ?? '';
  const canManage = canManageProject(project);
  const viewerPerm = project.members.find((m) => m.address === viewer)?.permission;
  const canEdit = canManage || viewerPerm === 'talk';

  const groups = groupWikiPages(pages, t('wikiNavGeneralGroup'));
  const normalizedQuery = query.trim().toLowerCase();

  const filteredGroups = groups
    .map((grp) => {
      if (!normalizedQuery) return grp;
      if (grp.group.toLowerCase().includes(normalizedQuery)) {
        return grp;
      }
      const matchingPages = grp.pages.filter(
        (p) =>
          p.title.toLowerCase().includes(normalizedQuery) ||
          p.slug.toLowerCase().includes(normalizedQuery),
      );
      return { ...grp, pages: matchingPages };
    })
    .filter((grp) => grp.pages.length > 0);

  const toggleGroup = (groupName: string) => {
    setCollapsedGroups((prev) => ({
      ...prev,
      [groupName]: !prev[groupName],
    }));
  };

  return (
    <aside className="gl-left gl-wiki-left" aria-label={t('wikiPagesListAria')}>
      <div className="gl-left-head">
        <div className="gl-wiki-left-top">
          <button
            type="button"
            className="btn-subtle"
            onClick={() => openProjectDashboard(project.id)}
          >
            {t('wikiNavBackProject')}
          </button>
          {canEdit && (
            <button
              type="button"
              className="btn-confirm btn-sm"
              onClick={() => startNewWikiPage(project.id)}
            >
              {t('wikiNavNewPage')}
            </button>
          )}
        </div>

        <div className="gl-wiki-left-project">
          <Avatar
            address={`project:${project.id}`}
            size="sm"
            disablePopover
            alt={project.name}
            className="gl-project-avatar"
          />
          <div className="gl-wiki-left-project-meta">
            <div className="gl-wiki-left-project-name">{project.name}</div>
            <div className="gl-wiki-left-project-sub">
              <span className="gl-badge blue" style={{ padding: '0 5px', fontSize: 10 }}>
                Wiki
              </span>
              <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                {pages.length}
              </span>
            </div>
          </div>
        </div>

        <div className="gl-left-search-wrap">
          <span className="gl-left-search-icon">
            <Search size={13} aria-hidden="true" />
          </span>
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape' && query) {
                e.preventDefault();
                e.stopPropagation();
                setQuery('');
              }
            }}
            placeholder={t('wikiNavSearchPlaceholder')}
            autoComplete="off"
            spellCheck={false}
          />
          {query && (
            <button
              type="button"
              className="gl-left-search-clear"
              title={t('sidebarClearSearch')}
              aria-label={t('sidebarClearSearch')}
              onClick={() => setQuery('')}
            >
              ×
            </button>
          )}
        </div>
      </div>

      <div className="gl-left-list gl-wiki-groups-scroll">
        {filteredGroups.length > 0 ? (
          filteredGroups.map((grp) => {
            const isCollapsed = !normalizedQuery && Boolean(collapsedGroups[grp.group]);
            return (
              <section key={grp.group} className="gl-wiki-group">
                <div className="gl-wiki-group-head">
                  <button
                    type="button"
                    className="gl-wiki-group-toggle"
                    aria-expanded={!isCollapsed}
                    onClick={() => toggleGroup(grp.group)}
                  >
                    {isCollapsed ? (
                      <ChevronRight size={13} aria-hidden="true" />
                    ) : (
                      <ChevronDown size={13} aria-hidden="true" />
                    )}
                    <FolderOpen size={13} aria-hidden="true" />
                    <span className="gl-wiki-group-name">{grp.group}</span>
                    <span className="gl-wiki-group-count">
                      {t('wikiNavGroupCount', { count: grp.pages.length })}
                    </span>
                  </button>

                  {canEdit && (
                    <button
                      type="button"
                      className="gl-wiki-group-add"
                      title={t('wikiNavNewInGroupTitle', { group: grp.group })}
                      aria-label={t('wikiNavNewInGroupTitle', { group: grp.group })}
                      onClick={() => startNewWikiPage(project.id, grp.group)}
                    >
                      <Plus size={12} aria-hidden="true" />
                    </button>
                  )}
                </div>

                {!isCollapsed && (
                  <div className="gl-wiki-group-pages">
                    {grp.pages.map((page) => {
                      const isActive = wikiDraftMode !== 'new' && page.slug === activeSlug;
                      return (
                        <button
                          key={page.slug}
                          type="button"
                          className={`gl-wiki-page-item${isActive ? ' active' : ''}`}
                          onClick={() => selectProjectWikiPage(project.id, page.slug)}
                        >
                          <FileText size={13} aria-hidden="true" />
                          <span className="gl-wiki-page-item-title">{page.title}</span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </section>
            );
          })
        ) : (
          <div className="gl-left-empty">{t('wikiNavNoMatch')}</div>
        )}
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
