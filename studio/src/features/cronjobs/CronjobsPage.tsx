import { useCallback, useState, type ComponentProps } from 'react';
import {
  Button,
  Column,
  Grid,
  IconButton,
  InlineNotification,
  Layer,
  StructuredListBody,
  StructuredListCell,
  StructuredListHead,
  StructuredListRow,
  StructuredListWrapper,
  Tab,
  TabList,
  Tabs,
  Tag,
  Tile,
  Toggle,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  ArrowRight,
  Edit,
  EventSchedule,
  Flash,
  Play,
  RecentlyViewed,
  Renew,
  TrashCan,
  Webhook,
} from '@carbon/icons-react';
import { NoDataEmptyState, PageHeader } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import type { Cronjob, CronjobRun } from '../../types/models';
import '../dashboard/dashboard.scss';
import './cronjobs.scss';

type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];

function getJobIndicator(
  job: Cronjob,
  t: (k: keyof (typeof CRONJOB_MESSAGES)['en']) => string,
): { kind: IconIndicatorKind; label: string } {
  if (job.running) {
    return { kind: 'in-progress', label: t('statusRunning') };
  }
  if (!job.enabled) {
    return { kind: 'not-started', label: t('statusPaused') };
  }
  switch (job.lastStatus) {
    case 'triggered':
      return { kind: 'succeeded', label: t('statusTriggered') };
    case 'polled_noop':
      return { kind: 'informative', label: t('statusPolledNoop') };
    case 'error':
      return { kind: 'failed', label: t('statusError') };
    default:
      return { kind: 'pending', label: t('statusIdle') };
  }
}

export function CronjobsPage() {
  const { tc } = useI18n();
  const t = useSliceT(CRONJOB_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);
  const {
    theme,
    cronjobs,
    threads,
    openDashboard,
    openThread,
    openCronjobModal,
    updateCronjob,
    deleteCronjob,
    runCronjobNow,
    fetchCronjobRuns,
  } = useStudio();

  const [filterTab, setFilterTab] = useState<number>(0);
  const [busyByJob, setBusyByJob] = useState<Record<string, boolean>>({});
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [expandedRunsByJob, setExpandedRunsByJob] = useState<Record<string, CronjobRun[] | null>>(
    {},
  );

  const filteredJobs = cronjobs.filter((job) => {
    if (filterTab === 1) return job.triggerKind === 'cron';
    if (filterTab === 2) return job.triggerKind === 'url_poll';
    return true;
  });

  const cronCount = cronjobs.filter((j) => j.triggerKind === 'cron').length;
  const pollCount = cronjobs.filter((j) => j.triggerKind === 'url_poll').length;

  const conditionLabel = (cond: Cronjob['pollCondition']): string => {
    switch (cond) {
      case 'non_empty_2xx':
        return t('condNonEmpty2xx');
      case 'contains':
        return t('condContains');
      case 'json_match':
        return t('condJsonMatch');
      case 'on_change':
      default:
        return t('condOnChange');
    }
  };

  const handleToggleEnabled = useCallback(
    async (job: Cronjob) => {
      setErrorMsg(null);
      setBusyByJob((prev) => ({ ...prev, [job.id]: true }));
      const res = await updateCronjob(job.id, { enabled: !job.enabled });
      setBusyByJob((prev) => ({ ...prev, [job.id]: false }));
      if (res.error) setErrorMsg(res.error);
    },
    [updateCronjob],
  );

  const handleRunNow = useCallback(
    async (job: Cronjob, forcePrompt: boolean) => {
      setErrorMsg(null);
      setBusyByJob((prev) => ({ ...prev, [job.id]: true }));
      const res = await runCronjobNow(job.id, forcePrompt);
      setBusyByJob((prev) => ({ ...prev, [job.id]: false }));
      if (res.error) {
        setErrorMsg(res.error);
        return;
      }
      if (res.run) {
        const latestRun = res.run;
        setExpandedRunsByJob((prev) => {
          const existing = prev[job.id];
          if (!existing) return prev;
          return {
            ...prev,
            [job.id]: [latestRun, ...existing.filter((r) => r.id !== latestRun.id)],
          };
        });
      }
    },
    [runCronjobNow],
  );

  const handleToggleHistory = useCallback(
    async (job: Cronjob) => {
      if (expandedRunsByJob[job.id]) {
        setExpandedRunsByJob((prev) => ({ ...prev, [job.id]: null }));
        return;
      }
      setBusyByJob((prev) => ({ ...prev, [job.id]: true }));
      const res = await fetchCronjobRuns(job.id);
      setBusyByJob((prev) => ({ ...prev, [job.id]: false }));
      if (res.error) {
        setErrorMsg(res.error);
        return;
      }
      setExpandedRunsByJob((prev) => ({ ...prev, [job.id]: res.runs ?? [] }));
    },
    [expandedRunsByJob, fetchCronjobRuns],
  );

  const handleDelete = useCallback(
    async (job: Cronjob) => {
      if (
        typeof window !== 'undefined' &&
        typeof window.confirm === 'function' &&
        !window.confirm(t('confirmDeleteMsg', { name: job.name }))
      ) {
        return;
      }
      setErrorMsg(null);
      setBusyByJob((prev) => ({ ...prev, [job.id]: true }));
      const res = await deleteCronjob(job.id);
      setBusyByJob((prev) => ({ ...prev, [job.id]: false }));
      if (res.error) setErrorMsg(res.error);
    },
    [deleteCronjob, t],
  );

  const renderJobCard = (job: Cronjob) => {
    const indicator = getJobIndicator(job, t);
    const isBusy = Boolean(busyByJob[job.id]) || job.running;
    const boundThread = job.threadId ? threads.find((th) => th.id === job.threadId) : undefined;
    const runs = expandedRunsByJob[job.id];

    return (
      <Tile key={job.id} className="cb-cron-card" data-testid={`cronjob-card-${job.id}`}>
        <div className="cb-cron-card-head">
          <div className="cb-cron-title-col">
            <div className="cb-cron-title-row">
              <h3 className="cb-cron-title">{job.name}</h3>
              <Tag size="sm" type={job.triggerKind === 'url_poll' ? 'teal' : 'purple'}>
                {job.triggerKind === 'url_poll' ? t('kindUrlPollTag') : t('kindCronTag')}
              </Tag>
              {job.triggerKind === 'url_poll' && (
                <Tag size="sm" type="cool-gray">
                  {conditionLabel(job.pollCondition)}
                </Tag>
              )}
              <Tag size="sm" type="blue">
                {job.targetMode === 'existing_thread'
                  ? boundThread
                    ? t('targetExistingThread', { iid: boundThread.iid })
                    : t('targetExistingThreadId', { id: job.threadId ?? '' })
                  : t('targetNewThread')}
              </Tag>
              <IconIndicator kind={indicator.kind} label={indicator.label} />
            </div>
            {job.description && <p className="cb-cron-desc">{job.description}</p>}
          </div>

          <div className="cb-cron-head-controls">
            <Toggle
              id={`cron-toggle-${job.id}`}
              size="sm"
              labelA={t('statusPaused')}
              labelB={tc('enabled')}
              aria-label={t('toggleEnabledAria', { name: job.name })}
              toggled={job.enabled}
              disabled={isBusy}
              onToggle={() => void handleToggleEnabled(job)}
            />
          </div>
        </div>

        <div className="cb-cron-meta-grid">
          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">
              {job.triggerKind === 'url_poll' ? t('kindUrlPollTag') : t('kindCronTag')}
            </span>
            <span className="cb-cron-meta-mono">
              {job.triggerKind === 'url_poll'
                ? t('scheduleIntervalLabel', {
                    secs: job.intervalSecs,
                    method: job.pollMethod,
                    url: job.pollUrl,
                  })
                : t('scheduleCronLabel', {
                    expr: job.cronExpr,
                    tz: job.timezone,
                  })}
            </span>
          </div>

          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">{t('statusIdle')}</span>
            <span className="cb-cron-meta-value">
              {job.enabled && job.nextRunAt
                ? t('nextRunLabel', { time: formatLocalDateTime(job.nextRunAt) })
                : t('nextRunPaused')}
            </span>
          </div>

          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">
              {t('statsLabel', { runs: job.runCount, triggers: job.triggerCount })}
            </span>
            <span className="cb-cron-meta-value">
              {job.lastTriggeredAt
                ? t('lastTriggeredLabel', { time: formatLocalDateTime(job.lastTriggeredAt) })
                : job.lastRunAt
                  ? t('lastRunLabel', { time: formatLocalDateTime(job.lastRunAt) })
                  : '—'}
            </span>
          </div>

          {job.agentAddress && (
            <div className="cb-cron-meta-item">
              <span className="cb-cron-meta-label">{t('targetAgentLabel')}</span>
              <div className="cb-inline-flex">
                <IdentityBadge address={job.agentAddress} />
              </div>
            </div>
          )}
        </div>

        <div className="cb-cron-prompt-box">
          <span className="cb-cron-meta-label">{t('promptPreviewLabel')}</span>
          <pre className="cb-cron-prompt-text">{job.promptTemplate}</pre>
        </div>

        {job.lastError && <div className="cb-cron-error-banner">{job.lastError}</div>}

        <div className="cb-cron-actions-bar">
          <div className="cb-cron-actions-group">
            <Button
              kind="tertiary"
              size="sm"
              renderIcon={job.triggerKind === 'url_poll' ? Renew : Play}
              disabled={isBusy}
              onClick={() => void handleRunNow(job, false)}
            >
              {job.triggerKind === 'url_poll' ? t('pollNowBtn') : t('runNowBtn')}
            </Button>

            {job.triggerKind === 'url_poll' && (
              <Button
                kind="ghost"
                size="sm"
                renderIcon={Flash}
                disabled={isBusy}
                onClick={() => void handleRunNow(job, true)}
              >
                {t('forcePromptBtn')}
              </Button>
            )}

            <Button
              kind="ghost"
              size="sm"
              renderIcon={RecentlyViewed}
              disabled={isBusy}
              onClick={() => void handleToggleHistory(job)}
            >
              {runs ? t('hideHistoryBtn') : t('viewHistoryBtn')}
            </Button>

            {(job.lastThreadId || job.threadId) && (
              <Button
                kind="ghost"
                size="sm"
                renderIcon={ArrowRight}
                onClick={() => openThread((job.lastThreadId ?? job.threadId) as string)}
              >
                {t('openLastThreadBtn')}
              </Button>
            )}
          </div>

          <div className="cb-cron-actions-group">
            <IconButton
              kind="ghost"
              size="sm"
              label={t('editBtn')}
              disabled={isBusy}
              onClick={() => openCronjobModal({ editJob: job })}
            >
              <Edit size={16} />
            </IconButton>

            <IconButton
              kind="ghost"
              size="sm"
              label={t('deleteBtn')}
              disabled={isBusy}
              onClick={() => void handleDelete(job)}
            >
              <TrashCan size={16} />
            </IconButton>
          </div>
        </div>

        {runs && (
          <Layer withBackground>
            <div className="cb-cron-history-panel">
              <h4 className="cb-cron-history-title">{t('historyTitle')}</h4>
              {runs.length === 0 ? (
                <p className="cb-text-secondary">{t('historyEmpty')}</p>
              ) : (
                <StructuredListWrapper isCondensed>
                  <StructuredListHead>
                    <StructuredListRow head>
                      <StructuredListCell head>{t('historyColTime')}</StructuredListCell>
                      <StructuredListCell head>{t('historyColSource')}</StructuredListCell>
                      <StructuredListCell head>{t('historyColOutcome')}</StructuredListCell>
                      <StructuredListCell head>{t('historyColDetail')}</StructuredListCell>
                      <StructuredListCell head>{t('historyColThread')}</StructuredListCell>
                    </StructuredListRow>
                  </StructuredListHead>
                  <StructuredListBody>
                    {runs.map((run) => (
                      <StructuredListRow key={run.id}>
                        <StructuredListCell>
                          <span className="cb-mono-meta">
                            {formatLocalDateTime(run.startedAt)} ({run.durationMs}ms)
                          </span>
                        </StructuredListCell>
                        <StructuredListCell>
                          <Tag size="sm" type="gray">
                            {run.triggerSource === 'manual'
                              ? t('sourceManual')
                              : t('sourceScheduled')}
                          </Tag>
                        </StructuredListCell>
                        <StructuredListCell>
                          <IconIndicator
                            kind={
                              run.outcome === 'triggered'
                                ? 'succeeded'
                                : run.outcome === 'error'
                                  ? 'failed'
                                  : 'informative'
                            }
                            label={
                              run.outcome === 'triggered'
                                ? t('outcomeTriggered')
                                : run.outcome === 'error'
                                  ? t('outcomeError')
                                  : t('outcomePolledNoop')
                            }
                          />
                        </StructuredListCell>
                        <StructuredListCell>
                          <div>{run.detail}</div>
                          {run.responsePreview && (
                            <pre className="cb-cron-history-preview">{run.responsePreview}</pre>
                          )}
                        </StructuredListCell>
                        <StructuredListCell>
                          {run.threadId ? (
                            <Button
                              kind="ghost"
                              size="sm"
                              onClick={() =>
                                openThread(run.threadId as string, run.postSeq ?? undefined)
                              }
                            >
                              {run.threadId}
                              {run.postSeq ? ` #${run.postSeq}` : ''}
                            </Button>
                          ) : (
                            '—'
                          )}
                        </StructuredListCell>
                      </StructuredListRow>
                    ))}
                  </StructuredListBody>
                </StructuredListWrapper>
              )}
            </div>
          </Layer>
        )}
      </Tile>
    );
  };

  return (
    <div className="gl-dashboard" data-testid="cronjobs-page">
      <PageHeader
        className="cb-page-header"
        fullWidthGrid
        breadcrumbs={[
          {
            key: 'dashboard',
            label: ts('topbarDashboard'),
            href: '/',
            ...({
              onClick: (e: React.MouseEvent<HTMLElement>) => {
                e.preventDefault();
                openDashboard();
              },
            } as Record<string, unknown>),
          },
          {
            key: 'cronjobs',
            label: t('breadcrumbTitle'),
            isCurrentPage: true,
          },
        ]}
        breadcrumbOverflowAriaLabel={ts('topbarNavAria')}
        title={t('pageTitle')}
        subtitle={t('pageSubtitle')}
        pageActions={[
          {
            key: 'new-poll',
            kind: 'tertiary',
            label: t('newPollBtn'),
            renderIcon: Webhook,
            onClick: () => openCronjobModal({ defaultKind: 'url_poll' }),
          },
          {
            key: 'new-cron',
            kind: 'primary',
            label: t('newCronBtn'),
            renderIcon: Add,
            onClick: () => openCronjobModal({ defaultKind: 'cron' }),
          },
        ]}
        pageActionsOverflowLabel={t('newJobBtn')}
      />

      <div className="cb-page-body">
        <Grid fullWidth>
          <Column sm={4} md={8} lg={16}>
            <Tabs
              selectedIndex={filterTab}
              onChange={({ selectedIndex }) => setFilterTab(selectedIndex)}
            >
              <TabList aria-label={t('pageTitle')}>
                <Tab>
                  {t('tabAll')} ({cronjobs.length})
                </Tab>
                <Tab>
                  {t('tabCron')} ({cronCount})
                </Tab>
                <Tab>
                  {t('tabUrlPoll')} ({pollCount})
                </Tab>
              </TabList>
            </Tabs>
          </Column>
        </Grid>

        {errorMsg && (
          <Grid fullWidth>
            <Column sm={4} md={8} lg={16}>
              <InlineNotification
                kind="error"
                lowContrast
                title="Error"
                subtitle={errorMsg}
                onCloseButtonClick={() => setErrorMsg(null)}
              />
            </Column>
          </Grid>
        )}

        <Grid fullWidth>
          <Column sm={4} md={8} lg={16}>
            {filteredJobs.length === 0 ? (
              <Tile className="cb-empty-tile">
                <NoDataEmptyState
                  size="sm"
                  illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                  title={t('emptyTitle')}
                  subtitle={t('emptySubtitle')}
                  action={{
                    text: t('newJobBtn'),
                    kind: 'primary',
                    renderIcon: EventSchedule,
                    onClick: () =>
                      openCronjobModal({
                        defaultKind: filterTab === 2 ? 'url_poll' : 'cron',
                      }),
                  }}
                />
              </Tile>
            ) : (
              <div className="cb-cron-list">{filteredJobs.map(renderJobCard)}</div>
            )}
          </Column>
        </Grid>
      </div>
    </div>
  );
}
