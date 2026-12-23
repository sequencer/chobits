import { useState } from 'react';
import {
  Button,
  Column,
  Grid,
  InlineNotification,
  Tab,
  TabList,
  Tabs,
  Tag,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  Attachment,
  Book,
  Bot,
  Chat,
  Pin,
  PinFilled,
  UserMultiple,
} from '@carbon/icons-react';
import { NoDataEmptyState, PageHeader } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import {
  CarbonDonutBreakdown,
  CarbonSimpleBarChart,
} from '../../components/CarbonCharts';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIconBadge } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import {
  isUncategorizedProjectId,
  type Project,
  type ThreadPostItem,
} from '../../types/models';
import '../dashboard/dashboard.scss';

type FeedSortMode = 'hot' | 'new' | 'open' | 'closed';
const SORT_MODES: FeedSortMode[] = ['hot', 'new', 'open', 'closed'];

type CarbonTagType =
  | 'blue'
  | 'purple'
  | 'teal'
  | 'warm-gray'
  | 'cool-gray';

function getViewerProjectRole(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; tagType: CarbonTagType; canTalk: boolean } {
  if (project.creator === viewer) {
    return {
      label: translateRoleLabel('Creator', tc),
      tagType: 'blue',
      canTalk: true,
    };
  }
  const member = project.members.find((m) => m.address === viewer);
  if (member?.permission === 'admin') {
    return {
      label: translateRoleLabel('Admin', tc),
      tagType: 'purple',
      canTalk: true,
    };
  }
  if (member?.permission === 'talk') {
    return {
      label: translateRoleLabel('Member · Talk', tc),
      tagType: 'teal',
      canTalk: true,
    };
  }
  return {
    label: translateRoleLabel('Member · Read-only', tc),
    tagType: 'warm-gray',
    canTalk: false,
  };
}

function getExcerptFromThread(thread: {
  items: { type: string; body?: string }[];
  summary: string;
}): string {
  const firstPost = thread.items.find(
    (i): i is ThreadPostItem => i.type === 'post',
  );
  const raw = firstPost?.body || thread.summary || '';
  const cleaned = prettifyPlainTextMentions(raw, { mode: 'name-only' })
    .replace(/\s+/g, ' ')
    .trim();
  if (cleaned.length <= 160) return cleaned;
  return `${cleaned.slice(0, 158)}…`;
}

/**
 * Project overview & community thread feed built with IBM Carbon Design System.
 */
export function ProjectDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
    viewer,
    threads,
    wikiByProject,
    centerView,
    activeProjectId,
    openDashboard,
    openProjectWiki,
    openThread,
    openNewThreadModal,
    getIdentity,
    getVisibleThreads,
    canManageProject,
    canPinThread,
    toggleThreadPinned,
    getPendingMailHoldsForThread,
    getProject,
    canViewProject,
    getUnreadCountForThread,
  } = useStudio();

  const [sortMode, setSortMode] = useState<FeedSortMode>('hot');

  const isUncategorized = isUncategorizedProjectId(activeProjectId);
  const activeProject = isUncategorized ? null : getProject(activeProjectId);
  if (
    centerView !== 'project' ||
    (!isUncategorized && (!activeProject || !canViewProject(activeProject)))
  ) {
    return null;
  }

  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';
  const role: { label: string; tagType: CarbonTagType; canTalk: boolean } = isUncategorized
    ? {
        label: t('uncategorizedScopeTag'),
        tagType: 'teal',
        canTalk: true,
      }
    : getViewerProjectRole(activeProject!, viewer, tc);
  const canManage = activeProject ? canManageProject(activeProject) : false;
  const wikiPages = activeProject ? (wikiByProject[activeProject.id] ?? []) : [];

  const allProjectThreads = isUncategorized
    ? getVisibleThreads().filter((item) => item.projectId === null)
    : threads.filter((item) => item.projectId === activeProject!.id);
  const openCount = allProjectThreads.filter(
    (th) => th.status === 'open',
  ).length;
  const closedCount = allProjectThreads.filter(
    (th) => th.status === 'closed',
  ).length;

  const filteredThreads = allProjectThreads
    .filter((item) => {
      if (sortMode === 'open') return item.status === 'open';
      if (sortMode === 'closed') return item.status === 'closed';
      return true;
    })
    .slice()
    .sort((a, b) => {
      const closedDiff =
        Number(a.status === 'closed') - Number(b.status === 'closed');
      if (closedDiff !== 0) return closedDiff;
      const pinDiff = Number(Boolean(b.pinned)) - Number(Boolean(a.pinned));
      if (pinDiff !== 0) return pinDiff;
      if (sortMode === 'new') {
        return b.updatedAt.localeCompare(a.updatedAt) || b.iid - a.iid;
      }
      const aScore =
        getUnreadCountForThread(a) * 10 +
        getPendingMailHoldsForThread(a.id).length * 8 +
        (a.status === 'open' ? 4 : 0);
      const bScore =
        getUnreadCountForThread(b) * 10 +
        getPendingMailHoldsForThread(b.id).length * 8 +
        (b.status === 'open' ? 4 : 0);
      if (bScore !== aScore) return bScore - aScore;
      return b.updatedAt.localeCompare(a.updatedAt) || b.iid - a.iid;
    });

  const memberCount = isUncategorized
    ? new Set([
        viewer,
        ...allProjectThreads.flatMap((th) => [
          th.starter,
          ...th.participants.filter((p) => p.subscribed).map((p) => p.address),
        ]),
      ]).size
    : new Set([
        activeProject!.creator,
        ...activeProject!.members.map((m) => m.address),
      ]).size;

  const uncategorizedAgentCount = isUncategorized
    ? new Set(
        allProjectThreads.flatMap((th) =>
          th.participants
            .filter((p) => p.subscribed && getIdentity(p.address)?.kind === 'agent')
            .map((p) => p.address),
        ),
      ).size
    : 0;
  const uncategorizedRunningTurns = isUncategorized
    ? allProjectThreads.reduce(
        (sum, th) =>
          sum + th.items.filter((i) => i.type === 'run' && i.status === 'running').length,
        0,
      )
    : 0;

  const statusDonutData = [
    { group: tc('statusOpen'), value: openCount },
    { group: tc('statusClosed'), value: closedCount },
  ].filter((d) => d.value > 0);

  const topActiveThreadsData = allProjectThreads
    .map((th) => {
      const postsCount = th.items.filter((i) => i.type === 'post').length;
      const shortTitle =
        th.title.length > 26 ? `${th.title.slice(0, 24)}…` : th.title;
      return {
        group: t('projectThreadsTitle'),
        key: `#${th.iid} ${shortTitle}`,
        value: postsCount,
      };
    })
    .filter((d) => d.value > 0)
    .sort((a, b) => b.value - a.value)
    .slice(0, 6);

  return (
    <div className="gl-dashboard">
      <PageHeader
        className="cb-page-header"
        fullWidthGrid
        breadcrumbs={[
          {
            key: 'dashboard',
            label: t('topbarDashboard'),
            href: '/',
            ...({
              onClick: (e: React.MouseEvent<HTMLElement>) => {
                e.preventDefault();
                openDashboard();
              },
            } as Record<string, unknown>),
          },
        ]}
        breadcrumbOverflowAriaLabel={t('topbarNavAria')}
        title={isUncategorized ? t('sidebarDefaultFolderName') : activeProject!.name}
        subtitle={
          <span className="cb-inline-flex">
            <span>
              {isUncategorized
                ? t('uncategorizedProjectSubtitle')
                : activeProject!.description
                  ? prettifyPlainTextMentions(activeProject!.description, {
                      mode: 'name-only',
                    })
                  : t('sharedProjectWorkspace')}
            </span>
          </span>
        }
        tags={
          isUncategorized
            ? [{ label: role.label, type: role.tagType, size: 'sm' }]
            : [
                { label: role.label, type: role.tagType, size: 'sm' },
                { label: activeProject!.id, type: 'cool-gray', size: 'sm' },
              ]
        }
        pageActions={[
          {
            key: 'new-thread',
            kind: 'primary',
            label: t('projectNewThreadBtn').replace(/^\+\s*/, ''),
            renderIcon: Add,
            disabled: !role.canTalk,
            title: role.canTalk
              ? isUncategorized
                ? t('sidebarNewUncategorizedThreadTitle')
                : t('projectNewThreadTitle')
              : t('projectReadOnlyNotice'),
            onClick: () => openNewThreadModal(isUncategorized ? null : activeProject!.id),
          },
        ]}
        pageActionsOverflowLabel={t('projectNewThreadBtn').replace(/^\+\s*/, '')}
      />

      <div className="cb-page-body">
        {/* Logical Group 1: Project KPI & Identity Tiles */}
        <Grid fullWidth narrow className="cb-grid-narrow">
          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">
                  {isUncategorized ? t('inboxSignedInPrefix') : t('projectCreator')}
                </span>
                {isUncategorized ? (
                  <Avatar
                    address={viewer}
                    size="sm"
                    disablePopover
                    alt={viewer}
                    title={viewer}
                  />
                ) : (
                  <ProjectIconBadge project={activeProject!} size="sm" />
                )}
              </div>
              <div className="cb-project-ident">
                <IdentityBadge address={isUncategorized ? viewer : activeProject!.creator} />
              </div>
              <div className="cb-kpi-footer">
                <IconIndicator
                  kind={
                    isUncategorized || activeProject!.status === 'active'
                      ? 'succeeded'
                      : 'not-started'
                  }
                  label={
                    isUncategorized || activeProject!.status === 'active'
                      ? tc('statusActive')
                      : tc('statusArchived')
                  }
                />
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">
                  {isUncategorized
                    ? t('uncategorizedParticipantsTitle')
                    : t('topbarProjectMembersTitle')}
                </span>
                <UserMultiple
                  size={20}
                  className="cb-kpi-icon is-interactive"
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{memberCount}</p>
              <div className="cb-kpi-footer">
                <Tag type={role.tagType} size="sm">
                  {role.label}
                </Tag>
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">{t('projectThreadsTitle')}</span>
                <Chat
                  size={20}
                  className="cb-kpi-icon is-info"
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{allProjectThreads.length}</p>
              <div className="cb-kpi-footer">
                <span>
                  {tc('statusOpen')}: {openCount} · {tc('statusClosed')}:{' '}
                  {closedCount}
                </span>
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              {isUncategorized ? (
                <>
                  <div className="cb-kpi-header">
                    <span className="cb-kpi-label">{t('homeAgentStatusTitle')}</span>
                    <Bot
                      size={20}
                      className="cb-kpi-icon is-success"
                      aria-hidden="true"
                    />
                  </div>
                  <p className="cb-kpi-value">{uncategorizedAgentCount}</p>
                  <div className="cb-kpi-footer">
                    <IconIndicator
                      kind={uncategorizedRunningTurns > 0 ? 'in-progress' : 'normal'}
                      label={
                        uncategorizedRunningTurns > 0
                          ? t('projectRunningCount', { count: uncategorizedRunningTurns })
                          : tc('kindAgent')
                      }
                    />
                  </div>
                </>
              ) : (
                <>
                  <div className="cb-kpi-header">
                    <span className="cb-kpi-label">{t('wikiHeadingSuffix')}</span>
                    <Book
                      size={20}
                      className="cb-kpi-icon is-success"
                      aria-hidden="true"
                    />
                  </div>
                  <p className="cb-kpi-value">{wikiPages.length}</p>
                  <div className="cb-kpi-footer">
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={Book}
                      onClick={() => openProjectWiki(activeProject!.id)}
                    >
                      {t('globalWikiOpenProjectBtn')}
                    </Button>
                  </div>
                </>
              )}
            </Tile>
          </Column>
        </Grid>

        {/* Logical Group 2: Thread Status & Activity Charts */}
        {allProjectThreads.length > 0 &&
          (statusDonutData.length > 0 || topActiveThreadsData.length > 0) && (
            <Grid fullWidth narrow className="cb-grid-narrow">
              {statusDonutData.length > 0 && (
                <Column
                  sm={4}
                  md={topActiveThreadsData.length > 0 ? 4 : 8}
                  lg={topActiveThreadsData.length > 0 ? 6 : 16}
                >
                  <Tile className="cb-chart-tile">
                    <h2 className="cb-chart-heading">
                      {t('projectThreadsTitle')}
                    </h2>
                    <div className="cb-chart-body">
                      <CarbonDonutBreakdown
                        data={statusDonutData}
                        centerLabel={t('sidebarThreads')}
                        height="210px"
                      />
                    </div>
                  </Tile>
                </Column>
              )}

              {topActiveThreadsData.length > 0 && (
                <Column
                  sm={4}
                  md={statusDonutData.length > 0 ? 4 : 8}
                  lg={statusDonutData.length > 0 ? 10 : 16}
                >
                  <Tile className="cb-chart-tile">
                    <h2 className="cb-chart-heading">
                      {t('sidebarThreads')} · {t('redditCommentsCount', { count: topActiveThreadsData.reduce((s, d) => s + d.value, 0) })}
                    </h2>
                    <div className="cb-chart-body">
                      <CarbonSimpleBarChart
                        data={topActiveThreadsData}
                        horizontal
                        height="210px"
                      />
                    </div>
                  </Tile>
                </Column>
              )}
            </Grid>
          )}

        {/* Logical Group 3: Read-only Notice */}
        {!role.canTalk && (
          <Grid fullWidth className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <InlineNotification
                kind="info"
                lowContrast
                hideCloseButton
                title={t('projectReadOnlyNotice')}
              />
            </Column>
          </Grid>
        )}

        {/* Logical Group 4: Feed Sort Controls */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <div className="cb-feed-toolbar">
              <div className="cb-section-title-group">
                <h2 className="cb-section-title">{t('projectThreadsTitle')}</h2>
                <Tag type="cool-gray" size="sm">
                  {filteredThreads.length}
                </Tag>
              </div>

              <div className="cb-feed-switcher">
                <Tabs
                  selectedIndex={Math.max(0, SORT_MODES.indexOf(sortMode))}
                  onChange={({ selectedIndex }) => {
                    const next = SORT_MODES[selectedIndex];
                    if (next) setSortMode(next);
                  }}
                >
                  <TabList aria-label={t('projectThreadsTitle')} size="sm">
                    <Tab>{t('redditSortHot')}</Tab>
                    <Tab>{t('redditSortNew')}</Tab>
                    <Tab>{t('redditSortOpen')}</Tab>
                    <Tab>{t('redditSortClosed')}</Tab>
                  </TabList>
                </Tabs>
              </div>
            </div>
          </Column>
        </Grid>

        {/* Logical Group 5: Thread Feed Cards */}
        <Grid fullWidth narrow className="cb-grid-narrow">
          {filteredThreads.length > 0 ? (
            filteredThreads.map((thread) => {
              const unread = getUnreadCountForThread(thread);
              const posts = thread.items.filter(
                (i): i is ThreadPostItem => i.type === 'post',
              );
              const postCount = posts.length;
              const attachmentCount = posts.reduce(
                (acc, p) => acc + p.attachments.length,
                0,
              );
              const runningCount = thread.items.filter(
                (i) => i.type === 'run' && i.status === 'running',
              ).length;
              const participantCount = thread.participants.filter(
                (p) => p.subscribed,
              ).length;
              const pendingGates = getPendingMailHoldsForThread(thread.id);
              const excerpt = getExcerptFromThread(thread);
              const allowPin = canManage && canPinThread(thread);
              const isClosed = thread.status === 'closed';

              return (
                <Column key={thread.id} sm={4} md={8} lg={16}>
                  <Tile
                    data-thread-status={thread.status}
                    className={`cb-thread-card${thread.pinned ? ' is-pinned' : ''}${
                      isClosed ? ' is-closed' : ''
                    }`}
                  >
                    {isClosed ? (
                      <div className="cb-thread-closed-row">
                        <div className="cb-thread-closed-main">
                          <span className="cb-mono-meta">#{thread.iid}</span>
                          <IconIndicator
                            kind="not-started"
                            label={tc('statusClosed')}
                          />
                          <h3 className="cb-thread-heading is-closed">
                            <button
                              type="button"
                              className="cb-thread-title-btn"
                              onClick={() => openThread(thread.id)}
                            >
                              {thread.title}
                            </button>
                          </h3>
                        </div>

                        <div className="cb-action-tile-controls">
                          {unread > 0 && (
                            <Tag type="blue" size="sm">
                              +{unread}
                            </Tag>
                          )}
                          <span className="cb-thread-stat">
                            <Chat size={14} aria-hidden="true" />
                            <span>{postCount}</span>
                          </span>
                          {allowPin && (
                            <Button
                              kind="ghost"
                              size="sm"
                              renderIcon={thread.pinned ? PinFilled : Pin}
                              onClick={() => toggleThreadPinned(thread.id)}
                            >
                              {thread.pinned
                                ? t('unpinThreadBtn')
                                : t('pinThreadBtn')}
                            </Button>
                          )}
                        </div>
                      </div>
                    ) : (
                      <>
                        <div className="cb-thread-meta-row">
                          <IconIndicator
                            kind={
                              runningCount > 0
                                ? 'in-progress'
                                : pendingGates.length > 0
                                  ? 'caution-major'
                                  : 'succeeded'
                            }
                            label={
                              runningCount > 0
                                ? t('projectRunningCount', {
                                    count: runningCount,
                                  })
                                : pendingGates.length > 0
                                  ? t('redditPendingGateFlair', {
                                      count: pendingGates.length,
                                    })
                                  : tc('statusOpen')
                            }
                          />
                          {thread.pinned && (
                            <Tag type="teal" size="sm" renderIcon={PinFilled}>
                              {t('pinnedBadge')}
                            </Tag>
                          )}
                          <Avatar address={thread.starter} size="xs" />
                          <span>{t('redditPostedBy')}</span>
                          <IdentityBadge address={thread.starter} />
                          <span className="cb-mono-meta">#{thread.iid}</span>
                          <span>
                            {t('updatedAt', {
                              time: formatLocalDateTime(thread.updatedAt),
                            })}
                          </span>
                        </div>

                        <h3 className="cb-thread-heading">
                          <button
                            type="button"
                            className="cb-thread-title-btn"
                            onClick={() => openThread(thread.id)}
                          >
                            {thread.title}
                          </button>
                        </h3>

                        {(thread.labels.length > 0 ||
                          pendingGates.length > 0 ||
                          runningCount > 0) && (
                          <div className="cb-thread-tags-row">
                            {thread.labels.map((label) => (
                              <Tag key={label} type="cool-gray" size="sm">
                                {label}
                              </Tag>
                            ))}
                            {pendingGates.length > 0 && runningCount > 0 && (
                              <IconIndicator
                                kind="caution-major"
                                label={t('redditPendingGateFlair', {
                                  count: pendingGates.length,
                                })}
                              />
                            )}
                          </div>
                        )}

                        {excerpt && (
                          <p className="cb-thread-excerpt">{excerpt}</p>
                        )}

                        <div className="cb-thread-footer">
                          <div className="cb-thread-stats">
                            <span className="cb-thread-stat">
                              <Chat size={14} aria-hidden="true" />
                              <span>
                                {t('redditCommentsCount', { count: postCount })}
                              </span>
                              {unread > 0 && (
                                <Tag type="blue" size="sm">
                                  +{unread}
                                </Tag>
                              )}
                            </span>

                            <span className="cb-thread-stat">
                              <UserMultiple size={14} aria-hidden="true" />
                              <span>
                                {participantCount === 1
                                  ? t('participantCountOne', {
                                      count: participantCount,
                                    })
                                  : t('participantCountMany', {
                                      count: participantCount,
                                    })}
                              </span>
                            </span>

                            {attachmentCount > 0 && (
                              <span className="cb-thread-stat">
                                <Attachment size={14} aria-hidden="true" />
                                <span>
                                  {t('redditAttachmentsCount', {
                                    count: attachmentCount,
                                  })}
                                </span>
                              </span>
                            )}
                          </div>

                          <div className="cb-action-tile-controls">
                            {allowPin && (
                              <Button
                                kind="ghost"
                                size="sm"
                                renderIcon={thread.pinned ? PinFilled : Pin}
                                onClick={() => toggleThreadPinned(thread.id)}
                              >
                                {thread.pinned
                                  ? t('unpinThreadBtn')
                                  : t('pinThreadBtn')}
                              </Button>
                            )}
                          </div>
                        </div>
                      </>
                    )}
                  </Tile>
                </Column>
              );
            })
          ) : (
            <Column sm={4} md={8} lg={16}>
              <Tile className="cb-empty-tile">
                <NoDataEmptyState
                  size="sm"
                  illustrationTheme={illustrationTheme}
                  title={t('projectThreadsTitle')}
                  subtitle={t('projectEmptyThreads')}
                  action={
                    role.canTalk
                      ? {
                          text: t('projectNewThreadBtn').replace(/^\+\s*/, ''),
                          kind: 'primary',
                          onClick: () =>
                            openNewThreadModal(isUncategorized ? null : activeProject!.id),
                        }
                      : undefined
                  }
                />
              </Tile>
            </Column>
          )}
        </Grid>
      </div>
    </div>
  );
}
