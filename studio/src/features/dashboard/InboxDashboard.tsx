import {
  Button,
  Column,
  Grid,
  OperationalTag,
  Tag,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  ArrowRight,
  At,
  Book,
  Chat,
  Checkmark,
  CheckmarkOutline,
  Folder,
  Notification,
  Security,
  UserMultiple,
  Workspace,
} from '@carbon/icons-react';
import {
  NoDataEmptyState,
  PageHeader,
  ProductiveCard,
} from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import {
  CarbonDonutBreakdown,
  CarbonSimpleBarChart,
} from '../../components/CarbonCharts';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel, type CommonKey } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import type { Project } from '../../types/models';
import { MailGateHoldCard } from '../thread/MailGateHoldCard';
import './dashboard.scss';

type CarbonTagType =
  | 'blue'
  | 'purple'
  | 'teal'
  | 'warm-gray'
  | 'cool-gray'
  | 'gray';

function formatMentionSnippet(body: string): string {
  const lines = body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(
      (line) =>
        line.length > 0 && !line.startsWith('>') && !line.startsWith('```'),
    );
  const raw = lines.length > 0 ? lines.join(' ') : body;
  return prettifyPlainTextMentions(
    raw
      .replace(/`([^`]+)`/g, '$1')
      .replace(/\*\*([^*]+)\*\*/g, '$1'),
    { mode: 'name-only' },
  )
    .replace(/\s+/g, ' ')
    .trim();
}

function getProjectViewerBadge(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; tagType: CarbonTagType } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), tagType: 'blue' };
  }
  const membership = project.members.find((m) => m.address === viewer);
  if (membership?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), tagType: 'purple' };
  }
  if (membership?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), tagType: 'teal' };
  }
  return {
    label: translateRoleLabel('Member · Read-only', tc),
    tagType: 'warm-gray',
  };
}

export function InboxDashboard() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
    viewer,
    threads,
    centerView,
    openThread,
    openProjectDashboard,
    openProjectWiki,
    openNewThreadModal,
    setNewProjectModalOpen,
    markMentionHandled,
    markAllMentionsHandled,
    markThreadRead,
    markAllThreadsRead,
    setViewerThreadSubscribed,
    getProject,
    canDecideMailHold,
    getVisibleProjects,
    getVisiblePendingMailHolds,
    getUnreadCountForThread,
    getUnhandledMentionsForViewer,
    getSubscribedUpdatesForViewer,
  } = useStudio();

  if (centerView !== 'dashboard') return null;

  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';
  const pendingMailHolds = getVisiblePendingMailHolds();
  const unhandledMentions = getUnhandledMentionsForViewer();
  const subscribedUpdates = getSubscribedUpdatesForViewer();
  const visibleProjects = getVisibleProjects();
  const hasUnreadSubscribed = subscribedUpdates.some((u) => u.unreadCount > 0);
  const totalUnreadSubscribed = subscribedUpdates.reduce(
    (sum, item) => sum + item.unreadCount,
    0,
  );

  const visibleProjectIds = new Set(visibleProjects.map((p) => p.id));
  const accessibleThreads = threads.filter(
    (th) => th.projectId === null || visibleProjectIds.has(th.projectId),
  );
  const openThreadsCount = accessibleThreads.filter(
    (th) => th.status === 'open',
  ).length;
  const closedThreadsCount = accessibleThreads.filter(
    (th) => th.status === 'closed',
  ).length;

  const actionableTotal =
    pendingMailHolds.length + unhandledMentions.length + totalUnreadSubscribed;

  const donutData =
    actionableTotal > 0
      ? [
          { group: t('inboxMailGatesHeading'), value: pendingMailHolds.length },
          { group: t('inboxUnhandledMentions'), value: unhandledMentions.length },
          { group: t('inboxSubscribedActivity'), value: totalUnreadSubscribed },
        ].filter((d) => d.value > 0)
      : [
          { group: tc('statusOpen'), value: openThreadsCount },
          { group: tc('statusClosed'), value: closedThreadsCount },
        ].filter((d) => d.value > 0);

  const projectActivityData = visibleProjects
    .map((proj) => ({
      group: t('sidebarThreads'),
      key: proj.name,
      value: threads.filter((th) => th.projectId === proj.id).length,
    }))
    .filter((entry) => entry.value > 0)
    .sort((a, b) => b.value - a.value)
    .slice(0, 6);

  const showCharts = donutData.length > 0 || projectActivityData.length > 0;

  return (
    <div className="gl-dashboard">
      <PageHeader
        className="cb-page-header"
        fullWidthGrid
        title={t('inboxTitle')}
        subtitle={
          <span className="cb-inline-flex">
            <span>{t('inboxSignedInPrefix')}</span>
            <IdentityBadge address={viewer} alwaysFull />
          </span>
        }
        pageActions={[
          {
            key: 'new-project',
            kind: 'secondary',
            label: t('inboxNewProject').replace(/^\+\s*/, ''),
            renderIcon: Folder,
            onClick: () => setNewProjectModalOpen(true),
          },
          {
            key: 'new-thread',
            kind: 'primary',
            label: t('inboxNewThread').replace(/^\+\s*/, ''),
            renderIcon: Add,
            onClick: () => openNewThreadModal(),
          },
        ]}
        pageActionsOverflowLabel={t('inboxTitle')}
      />

      <div className="cb-page-body">
        {/* Logical Group 1: KPI Metric Summary Tiles */}
        <Grid fullWidth narrow className="cb-grid-narrow">
          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">{t('inboxMailGatesHeading')}</span>
                <Security
                  size={20}
                  className={
                    pendingMailHolds.length > 0
                      ? 'cb-kpi-icon is-warning'
                      : 'cb-kpi-icon is-success'
                  }
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{pendingMailHolds.length}</p>
              <div className="cb-kpi-footer">
                <IconIndicator
                  kind={pendingMailHolds.length > 0 ? 'caution-major' : 'succeeded'}
                  label={
                    pendingMailHolds.length > 0
                      ? t('inboxMailGateCount', { count: pendingMailHolds.length })
                      : tc('statusActive')
                  }
                />
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">{t('inboxUnhandledMentions')}</span>
                <At
                  size={20}
                  className={
                    unhandledMentions.length > 0
                      ? 'cb-kpi-icon is-interactive'
                      : 'cb-kpi-icon is-success'
                  }
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{unhandledMentions.length}</p>
              <div className="cb-kpi-footer">
                <IconIndicator
                  kind={unhandledMentions.length > 0 ? 'informative' : 'succeeded'}
                  label={
                    unhandledMentions.length === 1
                      ? t('inboxMentionsOne', { count: unhandledMentions.length })
                      : t('inboxMentionsMany', { count: unhandledMentions.length })
                  }
                />
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">{t('inboxSubscribedActivity')}</span>
                <Notification
                  size={20}
                  className={
                    hasUnreadSubscribed
                      ? 'cb-kpi-icon is-info'
                      : 'cb-kpi-icon'
                  }
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{totalUnreadSubscribed}</p>
              <div className="cb-kpi-footer">
                <IconIndicator
                  kind={hasUnreadSubscribed ? 'in-progress' : 'normal'}
                  label={
                    subscribedUpdates.length === 1
                      ? t('inboxSubUpdatesOne', { count: subscribedUpdates.length })
                      : t('inboxSubUpdatesMany', { count: subscribedUpdates.length })
                  }
                />
              </div>
            </Tile>
          </Column>

          <Column sm={4} md={4} lg={4}>
            <Tile className="cb-kpi-tile">
              <div className="cb-kpi-header">
                <span className="cb-kpi-label">{t('inboxProjectsOverview')}</span>
                <Workspace
                  size={20}
                  className="cb-kpi-icon is-interactive"
                  aria-hidden="true"
                />
              </div>
              <p className="cb-kpi-value">{visibleProjects.length}</p>
              <div className="cb-kpi-footer">
                <span>
                  {accessibleThreads.length === 1
                    ? t('threadCountOne', { count: accessibleThreads.length })
                    : t('threadCountMany', { count: accessibleThreads.length })}
                </span>
              </div>
            </Tile>
          </Column>
        </Grid>

        {/* Logical Group 2: Enterprise Analytics Visualizations */}
        {showCharts && (
          <Grid fullWidth narrow className="cb-grid-narrow">
            {donutData.length > 0 && (
              <Column
                sm={4}
                md={projectActivityData.length > 0 ? 4 : 8}
                lg={projectActivityData.length > 0 ? 6 : 16}
              >
                <Tile className="cb-chart-tile">
                  <h2 className="cb-chart-heading">
                    {actionableTotal > 0
                      ? `${t('inboxUnhandledMentions')} · ${t('inboxSubscribedActivity')}`
                      : t('projectThreadsTitle')}
                  </h2>
                  <div className="cb-chart-body">
                    <CarbonDonutBreakdown
                      data={donutData}
                      centerLabel={
                        actionableTotal > 0
                          ? t('inboxTitle')
                          : t('sidebarThreads')
                      }
                      height="220px"
                    />
                  </div>
                </Tile>
              </Column>
            )}

            {projectActivityData.length > 0 && (
              <Column
                sm={4}
                md={donutData.length > 0 ? 4 : 8}
                lg={donutData.length > 0 ? 10 : 16}
              >
                <Tile className="cb-chart-tile">
                  <h2 className="cb-chart-heading">
                    {t('inboxProjectsOverview')}
                  </h2>
                  <div className="cb-chart-body">
                    <CarbonSimpleBarChart
                      data={projectActivityData}
                      horizontal
                      height="220px"
                    />
                  </div>
                </Tile>
              </Column>
            )}
          </Grid>
        )}

        {/* Logical Group 3: Pending Mail Gate Holds */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <section aria-labelledby="inbox-mail-gates-heading">
              <div className="cb-section-header">
                <div className="cb-section-title-group">
                  <h2 id="inbox-mail-gates-heading" className="cb-section-title">
                    {t('inboxMailGatesHeading')}
                  </h2>
                  <Tag type="cool-gray" size="sm">
                    {pendingMailHolds.length}
                  </Tag>
                </div>
              </div>

              {pendingMailHolds.length > 0 ? (
                <ul className="cb-action-list">
                  {pendingMailHolds.map(({ hold, thread: holdThread }) => (
                    <li key={hold.id}>
                      <MailGateHoldCard
                        hold={hold}
                        thread={holdThread}
                        canDecide={canDecideMailHold(hold)}
                        variant="dashboard"
                      />
                    </li>
                  ))}
                </ul>
              ) : (
                <Tile className="cb-empty-tile">
                  <NoDataEmptyState
                    size="sm"
                    illustrationTheme={illustrationTheme}
                    title={t('inboxMailGatesHeading')}
                    subtitle={t('inboxMailGatesZero')}
                  />
                </Tile>
              )}
            </section>
          </Column>
        </Grid>

        {/* Logical Group 4: Unhandled Mentions */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <section aria-labelledby="inbox-mentions-heading">
              <div className="cb-section-header">
                <div className="cb-section-title-group">
                  <h2 id="inbox-mentions-heading" className="cb-section-title">
                    {t('inboxUnhandledMentions')}
                  </h2>
                  <Tag type="blue" size="sm">
                    {unhandledMentions.length}
                  </Tag>
                </div>
                {unhandledMentions.length > 0 && (
                  <div className="cb-section-actions">
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={Checkmark}
                      onClick={markAllMentionsHandled}
                    >
                      {t('inboxMarkAllHandled')}
                    </Button>
                  </div>
                )}
              </div>

              {unhandledMentions.length > 0 ? (
                <ul className="cb-action-list">
                  {unhandledMentions.map(({ thread, post }) => {
                    const proj = getProject(thread.projectId);
                    const unread = getUnreadCountForThread(thread);
                    const unreadLabel =
                      unread === 1
                        ? t('inboxNewMsgOne', { count: unread })
                        : t('inboxNewMsgMany', { count: unread });
                    const mentionSnippet = formatMentionSnippet(post.body);

                    return (
                      <li key={`${thread.id}:${post.id}`}>
                        <Tile className="cb-action-tile">
                          <div className="cb-action-tile-main">
                            <div className="cb-mention-header">
                              <IdentityBadge address={post.author} alwaysFull />
                              <span>{t('inboxMentionedYou')}</span>
                            </div>

                            <button
                              type="button"
                              className="cb-mention-snippet-btn"
                              title={mentionSnippet}
                              onClick={() => openThread(thread.id, post.seq)}
                            >
                              {mentionSnippet}
                            </button>

                            <div className="cb-mention-source">
                              <button
                                type="button"
                                className="cb-thread-ref-btn"
                                onClick={() => openThread(thread.id, post.seq)}
                              >
                                <span className="mono">#{thread.iid}</span>
                                <span>{thread.title}</span>
                              </button>

                              {thread.projectId !== null && proj && (
                                <OperationalTag
                                  text={proj.name}
                                  type="cool-gray"
                                  size="sm"
                                  renderIcon={Folder}
                                  onClick={() => openProjectDashboard(proj.id)}
                                />
                              )}
                            </div>
                          </div>

                          <div className="cb-action-tile-controls">
                            {unread > 0 && (
                              <Tag
                                type="blue"
                                size="sm"
                                renderIcon={Chat}
                                title={unreadLabel}
                              >
                                {unread}
                              </Tag>
                            )}
                            <Button
                              kind="tertiary"
                              size="sm"
                              renderIcon={Checkmark}
                              onClick={() =>
                                markMentionHandled(thread.id, post.seq)
                              }
                            >
                              {t('inboxMarkHandled')}
                            </Button>
                          </div>
                        </Tile>
                      </li>
                    );
                  })}
                </ul>
              ) : (
                <Tile className="cb-empty-tile">
                  <NoDataEmptyState
                    size="sm"
                    illustrationTheme={illustrationTheme}
                    title={t('inboxUnhandledMentions')}
                    subtitle={
                      <span className="cb-inline-flex">
                        <span>{t('inboxAllMentionsHandledBefore')}</span>
                        <IdentityBadge address={viewer} />
                        <span>{t('inboxAllMentionsHandledAfter')}</span>
                      </span>
                    }
                  />
                </Tile>
              )}
            </section>
          </Column>
        </Grid>

        {/* Logical Group 5: Subscribed Activity */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <section aria-labelledby="inbox-subscribed-heading">
              <div className="cb-section-header">
                <div className="cb-section-title-group">
                  <h2 id="inbox-subscribed-heading" className="cb-section-title">
                    {t('inboxSubscribedActivity')}
                  </h2>
                  <Tag type="teal" size="sm">
                    {subscribedUpdates.length}
                  </Tag>
                </div>
                {hasUnreadSubscribed && (
                  <div className="cb-section-actions">
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={CheckmarkOutline}
                      onClick={markAllThreadsRead}
                    >
                      {t('inboxMarkAllRead')}
                    </Button>
                  </div>
                )}
              </div>

              {subscribedUpdates.length > 0 ? (
                <ul className="cb-action-list">
                  {subscribedUpdates.map(({ thread, unreadCount }) => {
                    const proj = getProject(thread.projectId);
                    const unreadLabel =
                      unreadCount === 1
                        ? t('inboxNewMsgOne', { count: unreadCount })
                        : t('inboxNewMsgMany', { count: unreadCount });

                    return (
                      <li key={thread.id}>
                        <Tile className="cb-action-tile">
                          <div className="cb-action-tile-main">
                            <div className="cb-mention-source">
                              <button
                                type="button"
                                className="cb-thread-title-btn"
                                onClick={() => openThread(thread.id)}
                              >
                                <span className="mono">#{thread.iid}</span>
                                <span>{thread.title}</span>
                              </button>

                              {thread.projectId !== null && proj && (
                                <OperationalTag
                                  text={proj.name}
                                  type="cool-gray"
                                  size="sm"
                                  renderIcon={Folder}
                                  onClick={() => openProjectDashboard(proj.id)}
                                />
                              )}
                            </div>
                          </div>

                          <div className="cb-action-tile-controls">
                            {unreadCount > 0 && (
                              <Tag
                                type="blue"
                                size="sm"
                                renderIcon={Chat}
                                title={unreadLabel}
                              >
                                {unreadCount}
                              </Tag>
                            )}
                            {unreadCount > 0 && (
                              <Button
                                kind="tertiary"
                                size="sm"
                                onClick={() => markThreadRead(thread.id)}
                              >
                                {t('inboxMarkRead')}
                              </Button>
                            )}
                            <Button
                              kind="ghost"
                              size="sm"
                              onClick={() =>
                                setViewerThreadSubscribed(thread.id, false)
                              }
                            >
                              {t('inboxUnsubscribe')}
                            </Button>
                          </div>
                        </Tile>
                      </li>
                    );
                  })}
                </ul>
              ) : (
                <Tile className="cb-empty-tile">
                  <NoDataEmptyState
                    size="sm"
                    illustrationTheme={illustrationTheme}
                    title={t('inboxSubscribedActivity')}
                    subtitle={
                      <span className="cb-inline-flex">
                        <span>{t('inboxNoSubActivityBefore')}</span>
                        <IdentityBadge address={viewer} />
                        <span>{t('inboxNoSubActivityAfter')}</span>
                      </span>
                    }
                  />
                </Tile>
              )}
            </section>
          </Column>
        </Grid>

        {/* Logical Group 6: Projects Overview Section Header */}
        <Grid fullWidth className="cb-grid-default">
          <Column sm={4} md={8} lg={16}>
            <div className="cb-section-header">
              <div className="cb-section-title-group">
                <h2 id="inbox-projects-heading" className="cb-section-title">
                  {t('inboxProjectsOverview')}
                </h2>
                <Tag type="cool-gray" size="sm">
                  {visibleProjects.length}
                </Tag>
              </div>
              <div className="cb-section-actions">
                <Button
                  kind="tertiary"
                  size="sm"
                  renderIcon={Add}
                  onClick={() => setNewProjectModalOpen(true)}
                >
                  {t('inboxNewProject').replace(/^\+\s*/, '')}
                </Button>
              </div>
            </div>
          </Column>
        </Grid>

        {/* Logical Group 7: Projects ProductiveCard Grid */}
        {visibleProjects.length > 0 ? (
          <Grid fullWidth narrow className="cb-grid-narrow">
            {visibleProjects.map((proj) => {
              const badge = getProjectViewerBadge(proj, viewer, tc);
              const memberCount = new Set([
                proj.creator,
                ...proj.members.map((m) => m.address),
              ]).size;
              const threadCount = threads.filter(
                (th) => th.projectId === proj.id,
              ).length;

              return (
                <Column key={proj.id} sm={4} md={4} lg={4}>
                  <ProductiveCard
                    className="cb-project-card"
                    title={proj.name}
                    label={proj.id}
                    primaryButtonText={t('globalWikiOpenBoardBtn', {
                      count: threadCount,
                    })}
                    primaryButtonIcon={ArrowRight}
                    onPrimaryButtonClick={() => openProjectDashboard(proj.id)}
                    secondaryButtonText={t('topbarWiki')}
                    secondaryButtonIcon={Book}
                    onSecondaryButtonClick={() => openProjectWiki(proj.id)}
                  >
                    <div className="cb-project-card-body">
                      <div className="cb-project-card-tags">
                        <Tag type={badge.tagType} size="sm">
                          {badge.label}
                        </Tag>
                        <IconIndicator
                          kind={
                            proj.status === 'active'
                              ? 'succeeded'
                              : 'not-started'
                          }
                          label={
                            proj.status === 'active'
                              ? tc('statusActive')
                              : tc('statusArchived')
                          }
                        />
                      </div>

                      <p className="cb-project-card-desc">
                        {proj.description
                          ? prettifyPlainTextMentions(proj.description, {
                              mode: 'name-only',
                            })
                          : t('sharedProjectWorkspace')}
                      </p>

                      <div className="cb-project-card-meta">
                        <span className="cb-inline-flex">
                          <UserMultiple size={14} aria-hidden="true" />
                          <span>
                            {memberCount === 1
                              ? t('memberCountOne', { count: memberCount })
                              : t('memberCountMany', { count: memberCount })}
                          </span>
                        </span>
                        <span className="cb-inline-flex">
                          <Chat size={14} aria-hidden="true" />
                          <span>
                            {threadCount === 1
                              ? t('threadCountOne', { count: threadCount })
                              : t('threadCountMany', { count: threadCount })}
                          </span>
                        </span>
                      </div>
                    </div>
                  </ProductiveCard>
                </Column>
              );
            })}
          </Grid>
        ) : (
          <Grid fullWidth className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <Tile className="cb-empty-tile">
                <NoDataEmptyState
                  size="sm"
                  illustrationTheme={illustrationTheme}
                  title={t('inboxProjectsOverview')}
                  subtitle={
                    <span className="cb-inline-flex">
                      <span>{t('inboxNoProjectsBefore')}</span>
                      <IdentityBadge address={viewer} />
                      <span>{t('inboxNoProjectsAfter')}</span>
                    </span>
                  }
                  action={{
                    text: t('inboxNewProject').replace(/^\+\s*/, ''),
                    kind: 'primary',
                    onClick: () => setNewProjectModalOpen(true),
                  }}
                />
              </Tile>
            </Column>
          </Grid>
        )}
      </div>
    </div>
  );
}
