import { useState } from 'react';
import {
  ClickableTile,
  Column,
  Grid,
  Layer,
  Search,
  Tag,
  Tile,
} from '@carbon/react';
import {
  ArrowRight,
  Chat,
  Document,
  FolderOpen,
} from '@carbon/icons-react';
import {
  NoDataEmptyState,
  NotFoundEmptyState,
  PageHeader,
  ProductiveCard,
} from '@carbon/ibm-products';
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
import '../dashboard/dashboard.scss';

type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray';

function getProjectViewerBadge(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; tagType: CarbonTagType } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), tagType: 'blue' };
  }
  const member = project.members.find((m) => m.address === viewer);
  if (member?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), tagType: 'purple' };
  }
  if (member?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), tagType: 'teal' };
  }
  return {
    label: translateRoleLabel('Member · Read-only', tc),
    tagType: 'warm-gray',
  };
}

/**
 * Global Wiki directory listing accessible projects and their grouped Wiki pages.
 */
export function GlobalWikiDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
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

  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';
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

      const pageEntries: { page: ProjectWikiPage; score: number }[] =
        allPages.map((page) => ({
          page,
          score: fuzzyQueryScore(trimmedQuery, [
            page.title,
            page.group,
            page.slug,
            page.body,
          ]),
        }));

      const matchedPages = trimmedQuery
        ? projScore > 0
          ? allPages
          : pageEntries.filter((e) => e.score > 0).map((e) => e.page)
        : allPages;

      const bestPageScore = pageEntries.reduce(
        (max, e) => Math.max(max, e.score),
        0,
      );
      const totalScore = trimmedQuery ? Math.max(projScore, bestPageScore) : 1;

      return {
        proj,
        allPages,
        pagesToShow: matchedPages,
        score: totalScore,
      };
    })
    .filter(
      (entry) =>
        !trimmedQuery || entry.pagesToShow.length > 0 || entry.score > 0,
    );

  if (trimmedQuery) {
    projectEntries.sort((a, b) => b.score - a.score);
  }

  return (
    <div className="gl-dashboard">
      <PageHeader
        className="cb-page-header"
        fullWidthGrid
        title={t('globalWikiTitle')}
        subtitle={t('globalWikiSubtitle', {
          projects: visibleProjects.length,
          pages: totalWikiPages,
        })}
      />

      <div className="cb-page-body">
        {/* Logical Group 1: Global Wiki Search Bar */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <Search
              id="global-wiki-search"
              size="lg"
              labelText={t('globalWikiSearchPlaceholder')}
              placeholder={t('globalWikiSearchPlaceholder')}
              closeButtonLabelText={t('sidebarClearSearch')}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onClear={() => setQuery('')}
            />
          </Column>
        </Grid>

        {/* Logical Group 2: Project Wiki Cards & Grouped Articles */}
        <Grid fullWidth narrow className="cb-grid-narrow">
          {visibleProjects.length === 0 ? (
            <Column sm={4} md={8} lg={16}>
              <Tile className="cb-empty-tile">
                <NoDataEmptyState
                  illustrationTheme={illustrationTheme}
                  title={t('globalWikiTitle')}
                  subtitle={t('globalWikiNoProjects')}
                />
              </Tile>
            </Column>
          ) : projectEntries.length === 0 ? (
            <Column sm={4} md={8} lg={16}>
              <Tile className="cb-empty-tile">
                <NotFoundEmptyState
                  illustrationTheme={illustrationTheme}
                  title={t('globalWikiTitle')}
                  subtitle={t('globalWikiNoMatch', { query: trimmedQuery })}
                  action={{
                    text: t('sidebarClearSearch'),
                    kind: 'tertiary',
                    onClick: () => setQuery(''),
                  }}
                />
              </Tile>
            </Column>
          ) : (
            projectEntries.map(({ proj, allPages, pagesToShow }) => {
              const badge = getProjectViewerBadge(proj, viewer, tc);
              const groups = groupWikiPages(
                pagesToShow,
                t('wikiNavGeneralGroup'),
              );
              const totalGroups = groupWikiPages(
                allPages,
                t('wikiNavGeneralGroup'),
              ).length;
              const threadCount = threads.filter(
                (th) => th.projectId === proj.id,
              ).length;

              return (
                <Column key={proj.id} sm={4} md={8} lg={16}>
                  <ProductiveCard
                    className="cb-gwiki-project-card"
                    title={proj.name}
                    label={t('globalWikiGroupsAndPages', {
                      groups: totalGroups,
                      pages: allPages.length,
                    })}
                    primaryButtonText={t('globalWikiOpenProjectBtn')}
                    primaryButtonIcon={ArrowRight}
                    onPrimaryButtonClick={() => openProjectWiki(proj.id)}
                    secondaryButtonText={t('globalWikiOpenBoardBtn', {
                      count: threadCount,
                    })}
                    secondaryButtonIcon={Chat}
                    onSecondaryButtonClick={() => openProjectDashboard(proj.id)}
                  >
                    <div className="cb-gwiki-project-head">
                      <div className="cb-gwiki-project-ident">
                        <Avatar
                          address={`project:${proj.id}`}
                          size="lg"
                          disablePopover
                          alt={proj.name}
                          title={proj.name}
                        />
                        <div className="cb-gwiki-project-meta">
                          <div className="cb-inline-flex">
                            <Tag type={badge.tagType} size="sm">
                              {badge.label}
                            </Tag>
                            <Tag type="cool-gray" size="sm">
                              {proj.id}
                            </Tag>
                          </div>
                          <p className="cb-project-card-desc">
                            {proj.description
                              ? prettifyPlainTextMentions(proj.description, {
                                  mode: 'name-only',
                                })
                              : t('sharedProjectWorkspace')}
                          </p>
                        </div>
                      </div>
                    </div>

                    {groups.length > 0 ? (
                      <div className="cb-gwiki-groups">
                        {groups.map((group) => (
                          <div key={group.group} className="cb-gwiki-group">
                            <div className="cb-gwiki-group-head">
                              <FolderOpen size={16} aria-hidden="true" />
                              <span>{group.group}</span>
                              <Tag type="cool-gray" size="sm">
                                {group.pages.length}
                              </Tag>
                            </div>

                            <Layer>
                              <Grid narrow className="cb-grid-narrow">
                                {group.pages.map((page) => (
                                  <Column key={page.slug} sm={4} md={4} lg={4}>
                                    <ClickableTile
                                      href={`#wiki-${proj.id}-${page.slug}`}
                                      className="cb-gwiki-article-tile"
                                      onClick={(e) => {
                                        e.preventDefault();
                                        openProjectWiki(proj.id, page.slug);
                                      }}
                                    >
                                      <span className="cb-gwiki-article-title-row">
                                        <Document size={16} aria-hidden="true" />
                                        <span>{page.title}</span>
                                      </span>
                                      <span className="cb-gwiki-article-meta">
                                        <IdentityBadge
                                          address={page.updatedBy}
                                          disablePopover
                                        />
                                        <span>
                                          · {formatLocalDateTime(page.updatedAt)}
                                        </span>
                                      </span>
                                    </ClickableTile>
                                  </Column>
                                ))}
                              </Grid>
                            </Layer>
                          </div>
                        ))}
                      </div>
                    ) : (
                      <NoDataEmptyState
                        size="sm"
                        illustrationTheme={illustrationTheme}
                        title={proj.name}
                        subtitle={t('wikiEmptyBody')}
                      />
                    )}
                  </ProductiveCard>
                </Column>
              );
            })
          )}
        </Grid>
      </div>
    </div>
  );
}
