import { ArrowRight, BookOpen, FileText, FolderOpen, MessageSquare, Search } from 'lucide-react';
import { useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { fuzzyQueryScore } from '../../lib/fuzzy';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { groupWikiPages } from '../../lib/wikiToc';
import type { Project, ProjectWikiPage } from '../../types/models';

function getProjectViewerBadge(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; cls: string } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), cls: 'blue' };
  }
  const member = project.members.find((m) => m.address === viewer);
  if (member?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), cls: 'purple' };
  }
  if (member?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), cls: 'open' };
  }
  return { label: translateRoleLabel('Member · Read-only', tc), cls: 'warn' };
}

/**
 * Global Wiki directory listing accessible projects and their grouped Wiki pages.
 * Clicking any project Wiki or article jumps directly to that project's 3-pane Wiki view.
 */
export function GlobalWikiDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    threads,
    wikiByProject,
    centerView,
    openProjectWiki,
    openProjectDashboard,
    getVisibleProjects,
  } = useStudio();

  const [query, setQuery] = useState('');

  if (centerView !== 'wiki') return null;

  const visibleProjects = getVisibleProjects();
  const totalWikiPages = visibleProjects.reduce(
    (sum, proj) => sum + (wikiByProject[proj.id]?.length ?? 0),
    0,
  );
  const trimmedQuery = query.trim();

  const projectEntries = visibleProjects
    .map((proj) => {
      const allPages = wikiByProject[proj.id] ?? [];
      const projScore = fuzzyQueryScore(trimmedQuery, [
        proj.name,
        proj.description,
        proj.id,
        proj.creator,
      ]);

      const pageEntries: { page: ProjectWikiPage; score: number }[] = allPages.map((page) => ({
        page,
        score: fuzzyQueryScore(trimmedQuery, [page.title, page.group, page.slug, page.body]),
      }));

      const matchedPages = trimmedQuery
        ? projScore > 0
          ? allPages
          : pageEntries.filter((e) => e.score > 0).map((e) => e.page)
        : allPages;

      const bestPageScore = pageEntries.reduce((max, e) => Math.max(max, e.score), 0);
      const totalScore = trimmedQuery ? Math.max(projScore, bestPageScore) : 1;

      return {
        proj,
        allPages,
        pagesToShow: matchedPages,
        score: totalScore,
      };
    })
    .filter((entry) => !trimmedQuery || entry.pagesToShow.length > 0 || entry.score > 0);

  if (trimmedQuery) {
    projectEntries.sort((a, b) => b.score - a.score);
  }

  return (
    <main className="gl-dashboard">
      <div className="gl-dash-container">
        <div className="gl-dash-head">
          <div>
            <h1>{t('globalWikiTitle')}</h1>
            <div style={{ fontSize: 13, color: 'var(--text-muted)', marginTop: 2 }}>
              {t('globalWikiSubtitle', {
                projects: visibleProjects.length,
                pages: totalWikiPages,
              })}
            </div>
          </div>

          <div className="gl-gwiki-search-wrap">
            <span className="gl-left-search-icon">
              <Search size={14} aria-hidden="true" />
            </span>
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape' && query) {
                  e.preventDefault();
                  setQuery('');
                }
              }}
              placeholder={t('globalWikiSearchPlaceholder')}
              aria-label={t('globalWikiSearchPlaceholder')}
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

        {visibleProjects.length === 0 ? (
          <div className="gl-dash-empty">{t('globalWikiNoProjects')}</div>
        ) : projectEntries.length === 0 ? (
          <div className="gl-dash-empty">{t('globalWikiNoMatch', { query: trimmedQuery })}</div>
        ) : (
          <div className="gl-gwiki-list">
            {projectEntries.map(({ proj, allPages, pagesToShow }) => {
              const badge = getProjectViewerBadge(proj, viewer, tc);
              const groups = groupWikiPages(pagesToShow, t('wikiNavGeneralGroup'));
              const totalGroups = groupWikiPages(allPages, t('wikiNavGeneralGroup')).length;
              const threadCount = threads.filter((th) => th.projectId === proj.id).length;

              return (
                <section key={proj.id} className="gl-gwiki-card" aria-label={proj.name}>
                  <header className="gl-gwiki-card-head">
                    <div className="gl-gwiki-card-ident">
                      <Avatar
                        address={`project:${proj.id}`}
                        size="lg"
                        disablePopover
                        alt={proj.name}
                        title={proj.name}
                        className="gl-project-avatar"
                      />
                      <div className="gl-gwiki-card-meta">
                        <div className="gl-gwiki-card-title-row">
                          <button
                            type="button"
                            className="gl-gwiki-title-btn"
                            onClick={() => openProjectWiki(proj.id)}
                          >
                            <BookOpen size={16} aria-hidden="true" />
                            <span>{proj.name}</span>
                          </button>
                          <span className={`gl-badge ${badge.cls}`}>{badge.label}</span>
                          <span className="gl-badge">
                            {t('globalWikiGroupsAndPages', {
                              groups: totalGroups,
                              pages: allPages.length,
                            })}
                          </span>
                        </div>
                        <p className="gl-gwiki-card-desc">
                          {prettifyPlainTextMentions(proj.description, { mode: 'name-only' })}
                        </p>
                      </div>
                    </div>

                    <div className="gl-gwiki-card-actions">
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => openProjectDashboard(proj.id)}
                      >
                        <MessageSquare size={13} aria-hidden="true" />
                        <span>{t('globalWikiOpenBoardBtn', { count: threadCount })}</span>
                      </button>
                      <button
                        type="button"
                        className="btn-sm btn-primary"
                        onClick={() => openProjectWiki(proj.id)}
                      >
                        <span>{t('globalWikiOpenProjectBtn')}</span>
                        <ArrowRight size={13} aria-hidden="true" />
                      </button>
                    </div>
                  </header>

                  {groups.length > 0 ? (
                    <div className="gl-gwiki-groups">
                      {groups.map((group) => (
                        <div key={group.group} className="gl-gwiki-group">
                          <div className="gl-gwiki-group-title">
                            <FolderOpen size={13} aria-hidden="true" />
                            <span>{group.group}</span>
                            <span className="gl-badge">{group.pages.length}</span>
                          </div>
                          <div className="gl-gwiki-page-grid">
                            {group.pages.map((page) => (
                              <button
                                key={page.slug}
                                type="button"
                                className="gl-gwiki-page-btn"
                                onClick={() => openProjectWiki(proj.id, page.slug)}
                              >
                                <span className="gl-gwiki-page-main">
                                  <FileText size={13} aria-hidden="true" />
                                  <span className="gl-gwiki-page-title">{page.title}</span>
                                </span>
                                <span className="gl-gwiki-page-meta">
                                  <IdentityBadge address={page.updatedBy} disablePopover />
                                  <span>· {formatLocalDateTime(page.updatedAt)}</span>
                                </span>
                              </button>
                            ))}
                          </div>
                        </div>
                      ))}
                    </div>
                  ) : (
                    <div className="gl-dash-empty">{t('wikiEmptyBody')}</div>
                  )}
                </section>
              );
            })}
          </div>
        )}
      </div>
    </main>
  );
}
