import { useState, type CSSProperties, type ReactNode } from 'react';
import { Button, IconButton, Layer, Search, Tag } from '@carbon/react';
import {
  Add,
  Archive,
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  Document,
  Earth,
  FolderOpen,
} from '@carbon/icons-react';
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
      <div className="cb-sidebar-header">
        <div className="cb-row-between">
          <Button
            kind="ghost"
            size="sm"
            renderIcon={ArrowLeft}
            onClick={() => openProjectDashboard(project.id)}
          >
            {t('wikiNavBackProject').replace(/^←\s*/, '')}
          </Button>
          {canEdit && (
            <Button
              kind="tertiary"
              size="sm"
              renderIcon={Add}
              onClick={() => startNewWikiPage(project.id)}
            >
              {t('wikiNavNewPage').replace(/^\+\s*/, '')}
            </Button>
          )}
        </div>

        <div className="cb-row-between">
          <Avatar address={`project:${project.id}`} size="sm" disablePopover alt={project.name} />
          <strong className="cb-sidebar-heading cb-flex-1-truncate">{project.name}</strong>
          <Tag size="sm" type="blue">
            Wiki · {pages.length}
          </Tag>
        </div>

        <Layer>
          <Search
            size="sm"
            labelText={t('wikiNavSearchPlaceholder')}
            placeholder={t('wikiNavSearchPlaceholder')}
            closeButtonLabelText={t('sidebarClearSearch')}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onClear={() => setQuery('')}
          />
        </Layer>
      </div>

      <div className="cb-sidebar-scroll">
        {filteredGroups.length > 0 ? (
          filteredGroups.map((grp) => {
            const isCollapsed = !normalizedQuery && Boolean(collapsedGroups[grp.group]);
            return (
              <section key={grp.group} className="cb-sidebar-section">
                <div className="cb-vdir-row">
                  <button
                    type="button"
                    className="cb-nav-item is-flex-1"
                    aria-expanded={!isCollapsed}
                    onClick={() => toggleGroup(grp.group)}
                  >
                    {isCollapsed ? (
                      <ChevronRight size={14} aria-hidden="true" />
                    ) : (
                      <ChevronDown size={14} aria-hidden="true" />
                    )}
                    <FolderOpen size={16} aria-hidden="true" />
                    <span className="cb-nav-item-main">{grp.group}</span>
                    <span className="cb-helper-mono">
                      {t('wikiNavGroupCount', { count: grp.pages.length })}
                    </span>
                  </button>

                  {canEdit && (
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={t('wikiNavNewInGroupTitle', { group: grp.group })}
                      onClick={() => startNewWikiPage(project.id, grp.group)}
                    >
                      <Add size={14} />
                    </IconButton>
                  )}
                </div>

                {!isCollapsed &&
                  grp.pages.map((page) => {
                    const isActive = wikiDraftMode !== 'new' && page.slug === activeSlug;
                    return (
                      <button
                        key={page.slug}
                        type="button"
                        className={`cb-nav-item${isActive ? ' is-active' : ''}`}
                        style={{ '--nav-indent': '16px' } as CSSProperties}
                        onClick={() => selectProjectWikiPage(project.id, page.slug)}
                      >
                        <Document size={14} aria-hidden="true" />
                        <span className="cb-nav-item-main">{page.title}</span>
                      </button>
                    );
                  })}
              </section>
            );
          })
        ) : (
          <div className="cb-empty-hint">{t('wikiNavNoMatch')}</div>
        )}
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
