import { memo, useState, type CSSProperties, type ReactNode } from 'react';
import { Button, Layer, Search } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { Add, Archive, ArrowLeft, Book, ChevronDown, ChevronRight, Document, Earth, EventSchedule, FolderOpen, Home } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { ProjectIconBadge } from '../../components/ProjectIcon';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { groupWikiPages } from '../../lib/wikiToc';
import type { Project, ProjectWikiPage } from '../../types/models';

export interface WikiLeftSidebarProps {
  project: Project;
  resizeHandle?: ReactNode;
}

const EMPTY_PAGES: ProjectWikiPage[] = [];

export const WikiLeftSidebar = memo(function WikiLeftSidebar({ project, resizeHandle }: WikiLeftSidebarProps) {
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { pages, activeSlug, wikiDraftMode, canEdit, archivedCount, directoryOpen, archivedThreadsOpen, actionableCount, enabledCronjobsCount, totalWikiPages } =
    useStudioSelector((s) => {
      const p = s.wikiByProject[project.id] ?? EMPTY_PAGES;
      const projects = s.getVisibleProjects();
      return {
        pages: p,
        activeSlug: s.activeWikiSlugByProject[project.id] ?? p[0]?.slug ?? '',
        wikiDraftMode: s.wikiDraftMode,
        canEdit: s.canTalkInProject(project),
        archivedCount: s.threads.reduce((n, th) => n + (s.isThreadUserArchived(th.id) && s.getThreadAccess(th).canRead ? 1 : 0), 0),
        directoryOpen: s.directoryOpen,
        archivedThreadsOpen: s.archivedThreadsOpen,
        actionableCount: s.getDashboardActionableCount(),
        enabledCronjobsCount: s.cronjobs.reduce((n, j) => n + (j.enabled ? 1 : 0), 0),
        totalWikiPages: projects.reduce((sum, proj) => sum + (s.wikiByProject[proj.id]?.length ?? 0), 0),
      };
    }, shallowEqual);

  const [query, setQuery] = useState('');
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const normalizedQuery = query.trim().toLowerCase();

  const filteredGroups = groupWikiPages(pages, t('wikiNavGeneralGroup'))
    .map((grp) =>
      !normalizedQuery || grp.group.toLowerCase().includes(normalizedQuery)
        ? grp
        : { ...grp, pages: grp.pages.filter((p) => p.title.toLowerCase().includes(normalizedQuery) || p.slug.toLowerCase().includes(normalizedQuery)) },
    )
    .filter((grp) => grp.pages.length > 0);

  return (
    <aside className="gl-left gl-wiki-left" aria-label={t('wikiPagesListAria')}>
      <div className="cb-sidebar-header">
        <div className="cb-row-between">
          <Button kind="ghost" size="sm" renderIcon={ArrowLeft} onClick={() => actions.openProjectDashboard(project.id)}>
            {t('wikiNavBackProject').replace(/^←\s*/, '')}
          </Button>
          {canEdit && (
            <Button kind="tertiary" size="sm" renderIcon={Add} onClick={() => actions.startNewWikiPage(project.id)}>
              {t('wikiNavNewPage').replace(/^\+\s*/, '')}
            </Button>
          )}
        </div>

        <div className="cb-row-between">
          <ProjectIconBadge project={project} size="sm" />
          <strong className="cb-sidebar-heading cb-flex-1-truncate">{project.name}</strong>
          <Tag size="sm" type="blue">Wiki · {pages.length}</Tag>
        </div>

        <Layer>
          <Search size="sm" labelText={t('wikiNavSearchPlaceholder')} placeholder={t('wikiNavSearchPlaceholder')} closeButtonLabelText={t('sidebarClearSearch')} value={query} onChange={(e) => setQuery(e.target.value)} onClear={() => setQuery('')} />
        </Layer>
      </div>

      <div className="cb-sidebar-scroll">
        <nav className="cb-mobile-nav-section" aria-label={t('topbarNavAria')}>
          <button type="button" className="cb-nav-item" onClick={() => actions.openDashboard()}>
            <Home size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarDashboard')}</span>
            {actionableCount > 0 && <Tag size="sm" type="blue">{actionableCount}</Tag>}
          </button>
          <button type="button" className="cb-nav-item is-active" onClick={() => actions.openGlobalWiki()}>
            <Book size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarWiki')}</span>
            {totalWikiPages > 0 && <Tag size="sm" type="gray">{totalWikiPages}</Tag>}
          </button>
          <button type="button" className="cb-nav-item" onClick={() => actions.openCronjobsPage()}>
            <EventSchedule size={16} className="cb-icon-fixed" aria-hidden="true" />
            <span className="cb-nav-item-main">{t('topbarCronjobs')}</span>
            {enabledCronjobsCount > 0 && <Tag size="sm" type="gray">{enabledCronjobsCount}</Tag>}
          </button>
        </nav>

        {filteredGroups.length > 0 ? (
          filteredGroups.map((grp) => {
            const isCollapsed = !normalizedQuery && Boolean(collapsedGroups[grp.group]);
            return (
              <section key={grp.group} className="cb-sidebar-section">
                <div className="cb-vdir-row">
                  <button type="button" className="cb-nav-item is-flex-1" aria-expanded={!isCollapsed} onClick={() => setCollapsedGroups((prev) => ({ ...prev, [grp.group]: !prev[grp.group] }))}>
                    {isCollapsed ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}
                    <FolderOpen size={16} aria-hidden="true" />
                    <span className="cb-nav-item-main">{grp.group}</span>
                    <span className="cb-helper-mono">{t('wikiNavGroupCount', { count: grp.pages.length })}</span>
                  </button>
                  {canEdit && (
                    <IconButton kind="ghost" size="sm" label={t('wikiNavNewInGroupTitle', { group: grp.group })} onClick={() => actions.startNewWikiPage(project.id, grp.group)}>
                      <Add size={14} />
                    </IconButton>
                  )}
                </div>

                {!isCollapsed && grp.pages.map((page) => (
                  <button key={page.slug} type="button" className={`cb-nav-item${wikiDraftMode !== 'new' && page.slug === activeSlug ? ' is-active' : ''}`} style={{ '--nav-indent': '16px' } as CSSProperties} onClick={() => actions.selectProjectWikiPage(project.id, page.slug)}>
                    <Document size={14} aria-hidden="true" />
                    <span className="cb-nav-item-main">{page.title}</span>
                  </button>
                ))}
              </section>
            );
          })
        ) : (
          <div className="cb-empty-hint">{t('wikiNavNoMatch')}</div>
        )}
      </div>

      <div className="cb-sidebar-footer">
        <Button kind={directoryOpen ? 'secondary' : 'ghost'} size="sm" renderIcon={Earth} onClick={() => actions.setDirectoryOpen(true)}>
          {t('topbarDirectory')}
        </Button>
        <IconButton kind={archivedThreadsOpen ? 'secondary' : 'ghost'} size="sm" label={t('sidebarArchivedThreadsTitle', { count: archivedCount })} onClick={() => actions.setArchivedThreadsOpen(true)}><Archive size={16} /></IconButton>
      </div>
      {resizeHandle}
    </aside>
  );
});
