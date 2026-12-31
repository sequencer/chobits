import { memo, useCallback, useState, type ComponentProps } from 'react';
import {
  Button, Column, Grid, InlineNotification, Layer, Modal,
  StructuredListBody, StructuredListCell, StructuredListHead, StructuredListRow, StructuredListWrapper,
  Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTabs, FastTag as Tag } from '../../components/FastCarbon';
import { Add, ArrowRight, Edit, EventSchedule, Flash, Play, RecentlyViewed, Renew, TrashCan, Webhook } from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import '../../lib/carbonSetup';
import { StudioPageHeader } from '../../components/StudioPageHeader';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import type { Cronjob, CronjobRun } from '../../types/models';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-modal.scss';
import '../../styles/carbon-structured-list.scss';
import '../../styles/carbon-tabs.scss';
import '../dashboard/dashboard.scss';
import './cronjobs.scss';


type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];
type CronMsgKey = keyof (typeof CRONJOB_MESSAGES)['en'];

const COND_KEY: Record<Cronjob['pollCondition'], CronMsgKey> = {
  non_empty_2xx: 'condNonEmpty2xx',
  contains: 'condContains',
  json_match: 'condJsonMatch',
  on_change: 'condOnChange',
};

function getJobIndicator(job: Cronjob, t: (k: CronMsgKey) => string): { kind: IconIndicatorKind; label: string } {
  if (job.running) return { kind: 'in-progress', label: t('statusRunning') };
  if (!job.enabled) return { kind: 'not-started', label: t('statusPaused') };
  if (job.lastStatus === 'triggered') return { kind: 'succeeded', label: t('statusTriggered') };
  if (job.lastStatus === 'polled_noop') return { kind: 'informative', label: t('statusPolledNoop') };
  if (job.lastStatus === 'error') return { kind: 'failed', label: t('statusError') };
  return { kind: 'pending', label: t('statusIdle') };
}

export const CronjobsPage = memo(function CronjobsPage() {
  const { tc } = useI18n();
  const t = useSliceT(CRONJOB_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);
  const { theme, cronjobs, threads } = useStudioSelector(
    (s) => ({ theme: s.theme, cronjobs: s.cronjobs, threads: s.threads }),
    shallowEqual,
  );
  const { openDashboard, openThread, openCronjobModal, updateCronjob, deleteCronjob, runCronjobNow, fetchCronjobRuns } = useStudioActions();
  const { registerScrollContainer } = useStudioDom();

  const [filterTab, setFilterTab] = useState(0);
  const [busyByJob, setBusyByJob] = useState<Record<string, boolean>>({});
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<Cronjob | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [expandedRunsByJob, setExpandedRunsByJob] = useState<Record<string, CronjobRun[] | null>>({});

  const filteredJobs = cronjobs.filter((job) => (filterTab === 1 ? job.triggerKind === 'cron' : filterTab === 2 ? job.triggerKind === 'url_poll' : true));
  const cronCount = cronjobs.filter((j) => j.triggerKind === 'cron').length;
  const pollCount = cronjobs.filter((j) => j.triggerKind === 'url_poll').length;

  const withJobBusy = useCallback(async <T extends { error?: string }>(jobId: string, fn: () => Promise<T>, clearErr = true): Promise<T | null> => {
    if (clearErr) setErrorMsg(null);
    setBusyByJob((prev) => ({ ...prev, [jobId]: true }));
    const res = await fn();
    setBusyByJob((prev) => ({ ...prev, [jobId]: false }));
    if (res.error) {
      setErrorMsg(res.error);
      return null;
    }
    return res;
  }, []);

  const handleToggleEnabled = useCallback((job: Cronjob) => void withJobBusy(job.id, () => updateCronjob(job.id, { enabled: !job.enabled })), [updateCronjob, withJobBusy]);

  const handleRunNow = useCallback(async (job: Cronjob, forcePrompt: boolean) => {
    const res = await withJobBusy(job.id, () => runCronjobNow(job.id, forcePrompt));
    if (res?.run) {
      const latestRun = res.run;
      setExpandedRunsByJob((prev) => {
        const existing = prev[job.id];
        return existing ? { ...prev, [job.id]: [latestRun, ...existing.filter((r) => r.id !== latestRun.id)] } : prev;
      });
    }
  }, [runCronjobNow, withJobBusy]);

  const handleToggleHistory = useCallback(async (job: Cronjob) => {
    if (expandedRunsByJob[job.id]) {
      setExpandedRunsByJob((prev) => ({ ...prev, [job.id]: null }));
      return;
    }
    const res = await withJobBusy(job.id, () => fetchCronjobRuns(job.id), false);
    if (res) setExpandedRunsByJob((prev) => ({ ...prev, [job.id]: res.runs ?? [] }));
  }, [expandedRunsByJob, fetchCronjobRuns, withJobBusy]);

  const handleConfirmDelete = useCallback(async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    setDeleteError(null);
    const res = await deleteCronjob(deleteTarget.id);
    setDeleting(false);
    if (res.error) {
      setDeleteError(res.error);
      return;
    }
    setDeleteTarget(null);
  }, [deleteCronjob, deleteTarget, deleting]);

  const renderJobCard = (job: Cronjob) => {
    const indicator = getJobIndicator(job, t);
    const isBusy = Boolean(busyByJob[job.id]) || job.running;
    const isPoll = job.triggerKind === 'url_poll';
    const boundThread = job.threadId ? threads.find((th) => th.id === job.threadId) : undefined;
    const runs = expandedRunsByJob[job.id];

    return (
      <Tile key={job.id} className="cb-cron-card" data-testid={`cronjob-card-${job.id}`}>
        <div className="cb-cron-card-head">
          <div className="cb-cron-title-col">
            <div className="cb-cron-title-row">
              <h3 className="cb-cron-title">{job.name}</h3>
              <Tag size="sm" type={isPoll ? 'teal' : 'purple'}>{isPoll ? t('kindUrlPollTag') : t('kindCronTag')}</Tag>
              {isPoll && <Tag size="sm" type="cool-gray">{t(COND_KEY[job.pollCondition] ?? 'condOnChange')}</Tag>}
              <Tag size="sm" type="blue">
                {job.targetMode === 'existing_thread'
                  ? boundThread ? t('targetExistingThread', { iid: boundThread.iid }) : t('targetExistingThreadId', { id: job.threadId ?? '' })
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
              onToggle={() => handleToggleEnabled(job)}
            />
          </div>
        </div>

        <div className="cb-cron-meta-grid">
          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">{isPoll ? t('kindUrlPollTag') : t('kindCronTag')}</span>
            <span className="cb-cron-meta-mono">
              {isPoll
                ? t('scheduleIntervalLabel', { secs: job.intervalSecs, method: job.pollMethod, url: job.pollUrl })
                : t('scheduleCronLabel', { expr: job.cronExpr, tz: job.timezone })}
            </span>
          </div>

          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">{t('statusIdle')}</span>
            <span className="cb-cron-meta-value">
              {job.enabled && job.nextRunAt ? t('nextRunLabel', { time: formatLocalDateTime(job.nextRunAt) }) : t('nextRunPaused')}
            </span>
          </div>

          <div className="cb-cron-meta-item">
            <span className="cb-cron-meta-label">{t('statsLabel', { runs: job.runCount, triggers: job.triggerCount })}</span>
            <span className="cb-cron-meta-value">
              {job.lastTriggeredAt
                ? t('lastTriggeredLabel', { time: formatLocalDateTime(job.lastTriggeredAt) })
                : job.lastRunAt ? t('lastRunLabel', { time: formatLocalDateTime(job.lastRunAt) }) : '—'}
            </span>
          </div>

          {job.agentAddress && (
            <div className="cb-cron-meta-item">
              <span className="cb-cron-meta-label">{t('targetAgentLabel')}</span>
              <div className="cb-inline-flex"><IdentityBadge address={job.agentAddress} /></div>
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
            <Button kind="tertiary" size="sm" renderIcon={isPoll ? Renew : Play} disabled={isBusy} onClick={() => void handleRunNow(job, false)}>
              {isPoll ? t('pollNowBtn') : t('runNowBtn')}
            </Button>
            {isPoll && (
              <Button kind="ghost" size="sm" renderIcon={Flash} disabled={isBusy} onClick={() => void handleRunNow(job, true)}>
                {t('forcePromptBtn')}
              </Button>
            )}
            <Button kind="ghost" size="sm" renderIcon={RecentlyViewed} disabled={isBusy} onClick={() => void handleToggleHistory(job)}>
              {runs ? t('hideHistoryBtn') : t('viewHistoryBtn')}
            </Button>
            {(job.lastThreadId || job.threadId) && (
              <Button kind="ghost" size="sm" renderIcon={ArrowRight} onClick={() => openThread((job.lastThreadId ?? job.threadId) as string)}>
                {t('openLastThreadBtn')}
              </Button>
            )}
          </div>

          <div className="cb-cron-actions-group">
            <IconButton kind="ghost" size="sm" label={t('editBtn')} disabled={isBusy} onClick={() => openCronjobModal({ editJob: job })}>
              <Edit size={16} />
            </IconButton>
            <IconButton kind="ghost" size="sm" label={t('deleteBtn')} disabled={isBusy} onClick={() => { setDeleteError(null); setDeleteTarget(job); }}>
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
                      {(['historyColTime', 'historyColSource', 'historyColOutcome', 'historyColDetail', 'historyColThread'] as const).map((k) => (
                        <StructuredListCell key={k} head>{t(k)}</StructuredListCell>
                      ))}
                    </StructuredListRow>
                  </StructuredListHead>
                  <StructuredListBody>
                    {runs.map((run) => (
                      <StructuredListRow key={run.id}>
                        <StructuredListCell>
                          <span className="cb-mono-meta">{formatLocalDateTime(run.startedAt)} ({run.durationMs}ms)</span>
                        </StructuredListCell>
                        <StructuredListCell>
                          <Tag size="sm" type="gray">{run.triggerSource === 'manual' ? t('sourceManual') : t('sourceScheduled')}</Tag>
                        </StructuredListCell>
                        <StructuredListCell>
                          <IconIndicator
                            kind={run.outcome === 'triggered' ? 'succeeded' : run.outcome === 'error' ? 'failed' : 'informative'}
                            label={run.outcome === 'triggered' ? t('outcomeTriggered') : run.outcome === 'error' ? t('outcomeError') : t('outcomePolledNoop')}
                          />
                        </StructuredListCell>
                        <StructuredListCell>
                          <div>{run.detail}</div>
                          {run.responsePreview && <pre className="cb-cron-history-preview">{run.responsePreview}</pre>}
                        </StructuredListCell>
                        <StructuredListCell>
                          {run.threadId ? (
                            <Button kind="ghost" size="sm" onClick={() => openThread(run.threadId as string, run.postSeq ?? undefined)}>
                              {run.threadId}{run.postSeq ? ` #${run.postSeq}` : ''}
                            </Button>
                          ) : '—'}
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
    <div ref={registerScrollContainer} className="gl-dashboard" data-testid="cronjobs-page">
      <StudioPageHeader
        breadcrumbs={[
          {
            key: 'dashboard',
            label: ts('topbarDashboard'),
            href: '/',
            onClick: (e) => { e.preventDefault(); openDashboard(); },
          },
          { key: 'cronjobs', label: t('breadcrumbTitle'), isCurrentPage: true },
        ]}
        breadcrumbAriaLabel={ts('topbarNavAria')}
        title={t('pageTitle')}
        subtitle={t('pageSubtitle')}
        pageActions={[
          { key: 'new-poll', kind: 'tertiary', label: t('newPollBtn'), renderIcon: Webhook, onClick: () => openCronjobModal({ defaultKind: 'url_poll' }) },
          { key: 'new-cron', kind: 'primary', label: t('newCronBtn'), renderIcon: Add, onClick: () => openCronjobModal({ defaultKind: 'cron' }) },
        ]}
      />

      <div className="cb-page-body">
        <Grid fullWidth>
          <Column sm={4} md={8} lg={16}>
            <FastTabs
              selectedIndex={filterTab}
              onChange={({ selectedIndex }) => setFilterTab(selectedIndex)}
              ariaLabel={t('pageTitle')}
              tabs={[
                `${t('tabAll')} (${cronjobs.length})`,
                `${t('tabCron')} (${cronCount})`,
                `${t('tabUrlPoll')} (${pollCount})`,
              ]}
            />
          </Column>
        </Grid>

        {errorMsg && (
          <Grid fullWidth>
            <Column sm={4} md={8} lg={16}>
              <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={errorMsg} onCloseButtonClick={() => setErrorMsg(null)} />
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
                  action={{ text: t('newJobBtn'), kind: 'primary', renderIcon: EventSchedule, onClick: () => openCronjobModal({ defaultKind: filterTab === 2 ? 'url_poll' : 'cron' }) }}
                />
              </Tile>
            ) : (
              <div className="cb-cron-list">{filteredJobs.map(renderJobCard)}</div>
            )}
          </Column>
        </Grid>
      </div>

      <Modal
        open={deleteTarget !== null}
        danger
        size="sm"
        modalHeading={t('deleteBtn')}
        primaryButtonText={t('deleteBtn')}
        secondaryButtonText={tc('cancel')}
        primaryButtonDisabled={deleting}
        onRequestClose={() => { if (!deleting) { setDeleteError(null); setDeleteTarget(null); } }}
        onRequestSubmit={() => void handleConfirmDelete()}
      >
        {deleteError && (
          <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={deleteError} onCloseButtonClick={() => setDeleteError(null)} />
        )}
        <p>{deleteTarget ? t('confirmDeleteMsg', { name: deleteTarget.name }) : ''}</p>
      </Modal>
    </div>
  );
});
