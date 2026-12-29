import { memo, useCallback, useEffect, useMemo, useRef, useState, type ComponentType, type ReactNode } from 'react';
import {
  Button, Dropdown, InlineNotification, Layer,
  Table, TableBody, TableCell, TableRow, TextInput, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import {
  Activity, Checkmark, Copy, Locked, Send, Stop, Time,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { matchesThreadIdentity } from '../../types/models';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { resolveSelectedRunHelper } from '../../api/studioHelpers';
import { CarbonSimpleBarChart } from '../../components/CarbonCharts';
import { Avatar } from '../../components/Avatar';
import { DROPDOWN_MESSAGES, translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatCompactTokens, formatUsd } from '../../lib/harnessTelemetry';
import { formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import {
  computeCacheHitPct, computeRunEventStats, computeRunTimings, formatDurationMs, type RunEventStats,
} from '../../lib/runMetrics';
import {
  ACTIVITY_STATUS_INDICATOR, formatEventDuration, resolveEventStatus, RUN_STATUS_INDICATOR,
} from '../../lib/runStatus';
import { useTransientValue } from '../../lib/useTimers';
import type { RunToolEvent, RunUsageMetrics, Thread, ThreadRunItem } from '../../types/models';
import '../../styles/carbon-data-table.scss';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../lib/carbonSetup';
import './workbench.scss';

export interface AgentRunsSidebarProps { thread: Thread }

type ThreadKey = Extract<keyof (typeof THREAD_MESSAGES)['zh-CN'], string>;
type EventFilter = 'all' | 'tool' | 'thought' | 'response';

const EVENT_KIND_LABEL: Record<RunToolEvent['kind'], ThreadKey> = {
  tool: 'eventKindTool', blob: 'eventKindBlob', thought: 'eventKindThought', response: 'eventKindResponse',
};
const RECONCILE_ACTIONS: readonly ['completed' | 'failed' | 'cancelled' | 'uncertain', 'primary' | 'danger' | 'secondary' | 'tertiary', ThreadKey][] = [
  ['completed', 'primary', 'reconcileCompleted'], ['failed', 'danger', 'reconcileFailed'],
  ['cancelled', 'secondary', 'reconcileCancelled'], ['uncertain', 'tertiary', 'reconcileUncertain'],
];

function SectionCard({ cardId, Icon, title, right, children }: {
  cardId?: string;
  Icon?: ComponentType<{ size?: number; 'aria-hidden'?: boolean | 'true' }>;
  title: ReactNode;
  right?: ReactNode;
  children: ReactNode;
}) {
  return (
    <Tile className="cb-wb-card" data-runs-card={cardId}>
      <div className="cb-wb-card-head">
        {Icon ? (
          <div className="cb-wb-card-title">
            <Icon size={16} aria-hidden="true" />
            <span>{title}</span>
          </div>
        ) : (
          <span className="cb-wb-card-title">{title}</span>
        )}
        {right}
      </div>
      {children}
    </Tile>
  );
}

function truncateSessionId(sid: string): string {
  return sid.length > 20 ? `${sid.slice(0, 10)}…${sid.slice(-6)}` : sid;
}

function RunPicker({ thread, selectedRun }: AgentRunsSidebarProps & { selectedRun: ThreadRunItem }) {
  const actions = useStudioActions();
  const getIdentity = useStudioSelector((s) => s.getIdentity);
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const td = useSliceT(DROPDOWN_MESSAGES);
  const runs = useMemo(() => thread.items.filter((item) => item.type === 'run').reverse(), [thread.items]);

  function describe(run: ThreadRunItem) {
    const agent = getIdentity(run.agent);
    const name = agent?.name || formatVisibleName(run.agent);
    const harness = run.harness || agent?.harness;
    const model = agent?.model;
    const status = translateRunStatus(run.status, tc);
    return { name, harness, model, status };
  }

  function renderRun(run: ThreadRunItem, showTrigger: boolean) {
    const { name, harness, model, status } = describe(run);
    return (
      <span className="cb-run-option" data-run-id={run.runId}>
        <Avatar address={run.agent} size="sm" alt="" disablePopover />
        <span className="cb-run-option-name">
          <span className="cb-wb-member-addr" title={formatVisibleAddress(run.agent)}>{name}</span>
          {showTrigger && <span className="cb-run-option-seq">#{run.triggeredBySeq}</span>}
        </span>
        <span className="cb-run-option-meta">
          {harness && <span>{harness}</span>}
          {model && <span title={model}>{model}</span>}
        </span>
        <IconIndicator className="cb-run-status" kind={RUN_STATUS_INDICATOR[run.status] ?? 'informative'} label={status} />
      </span>
    );
  }

  return (
    <Tile className="cb-wb-card cb-run-picker" data-runs-card="selector">
      <Layer withBackground>
        <Dropdown
          id={`agent-run-select-${thread.id}`}
          size="lg"
          autoAlign
          hideLabel
          titleText={tp('runsPickerHeading')}
          label={tp('runsPickerHeading')}
          translateWithId={(key) => td(key)}
          items={runs}
          selectedItem={selectedRun}
          itemToString={(run) => {
            if (!run) return '';
            const { name, harness, model, status } = describe(run);
            return [name, harness, model, status, tp('runTriggerPostLink', { seq: run.triggeredBySeq }), run.runId].filter(Boolean).join(' · ');
          }}
          renderSelectedItem={(run) => renderRun(run, false)}
          itemToElement={(run) => renderRun(run, true)}
          onChange={({ selectedItem }) => {
            if (selectedItem) actions.selectThreadRun(thread.id, selectedItem.runId);
          }}
        />
      </Layer>
    </Tile>
  );
}

function SteerControls({ threadId, runId, onActionError }: {
  threadId: string; runId: string; onActionError: (error: string | null) => void;
}) {
  const actions = useStudioActions();
  const tt = useSliceT(THREAD_MESSAGES);
  const [draft, setDraft] = useState('');
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const cancelButton = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!confirming) return;
    function dismiss(event: Event) {
      if (!cancelButton.current?.contains(event.target as Node)) setConfirming(false);
    }
    document.addEventListener('pointerdown', dismiss, true);
    document.addEventListener('click', dismiss, true);
    return () => {
      document.removeEventListener('pointerdown', dismiss, true);
      document.removeEventListener('click', dismiss, true);
    };
  }, [confirming]);

  async function steer() {
    const instruction = draft.trim();
    if (confirming || !instruction || busy) return;
    setBusy(true);
    onActionError(null);
    try {
      const res = await actions.steerAgentRun(threadId, runId, instruction);
      if (res.error) onActionError(res.error);
      else setDraft('');
    } finally {
      setBusy(false);
    }
  }

  async function cancelRun() {
    if (busy) return;
    setBusy(true);
    onActionError(null);
    try {
      const res = await actions.cancelAgentRun(threadId, runId);
      if (res.error) onActionError(res.error);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Layer withBackground>
      <div className="cb-run-steer">
        <TextInput
          id={`agent-run-steer-${runId}`}
          size="sm"
          hideLabel
          labelText={tt('steerTitle')}
          placeholder={tt('steerPlaceholder')}
          disabled={busy}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void steer();
            }
          }}
        />
        <div className="cb-wb-actions-stretch">
          {!confirming && <Button kind="primary" size="sm" renderIcon={Send} disabled={busy || !draft.trim()} onClick={() => void steer()}>{tt('steerSubmit')}</Button>}
          <Button
            ref={cancelButton}
            kind={confirming ? 'danger' : 'danger--tertiary'}
            size="sm"
            renderIcon={Stop}
            disabled={busy}
            onBlur={() => setConfirming(false)}
            onKeyDown={(e) => { if (e.key === 'Escape') setConfirming(false); }}
            onClick={() => {
              if (confirming) {
                setConfirming(false);
                void cancelRun();
              } else {
                setConfirming(true);
              }
            }}
          >
            {tt(confirming ? 'confirmCancelRun' : 'cancelRun')}
          </Button>
        </div>
      </div>
    </Layer>
  );
}

function turnText(text: string): string {
  let value = text.trim();
  if (value.startsWith('{')) {
    try {
      const parsed = JSON.parse(value);
      const detail = [parsed.error?.message, parsed.error?.detail, parsed.error, parsed.message, parsed.detail, parsed.summary]
        .find((entry) => typeof entry === 'string' && entry.trim());
      if (detail) value = detail.trim();
    } catch { /* Partial streaming output can still be read as text. */ }
  }
  return prettifyPlainTextMentions(value, { mode: 'name-only' });
}

const TurnActivity = memo(function TurnActivity({ run }: { run: ThreadRunItem }) {
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const [filter, setFilter] = useState<EventFilter>('all');
  const filters = [
    { key: 'all', label: tp('runFilterAll') },
    { key: 'tool', label: tp('runFilterTools') },
    { key: 'thought', label: tp('runFilterThoughts') },
    { key: 'response', label: tp('runFilterResponses') },
  ] as const;
  const category = (event: RunToolEvent) => event.kind === 'blob' ? 'tool' : event.kind;
  const available = filters.filter(({ key }) => key === 'all' || run.events.some((ev) => category(ev) === key));
  const active = available.some(({ key }) => key === filter) ? filter : 'all';
  const newestFirst = [...run.events].reverse();
  const events = active === 'all' ? newestFirst : newestFirst.filter((ev) => category(ev) === active);
  const failed = run.status === 'failed' || run.status === 'session_lost' || run.status === 'expired';
  let info = run.summary.trim();
  if (run.status === 'running') {
    if (run.deliveryStage === 'queued') info = tt('silentStageQueued');
    else if (run.deliveryStage === 'claimed') info = tt('silentStageClaimed');
    else if (run.deliveryStage === 'reconciling') info = tt('silentStageReconciling');
    else info = run.streamPreview?.trim() || info;
  } else if (failed && !info) {
    info = newestFirst.find((ev) => ev.status === 'error' && ev.detail.trim())?.detail || '';
  }

  return (
    <div className="cb-turn-activity">
      {info && <p className="cb-turn-note" data-error={failed}>{turnText(info)}</p>}
      {available.length > 2 && (
        <div className="cb-turn-filters" role="group" aria-label={tp('stepsLabel')}>
          {available.map(({ key, label }) => (
            <Button key={key} kind="ghost" size="sm" aria-pressed={active === key} onClick={() => setFilter(key)}>
              {label}
            </Button>
          ))}
        </div>
      )}
      {events.length > 0 ? (
        <ol key={active} className="cb-wb-list cb-turn-events" aria-label={tp('stepsLabel')} tabIndex={0}>
          {events.map((ev, idx) => {
            const duration = formatEventDuration(ev.durationMs);
            const label = ev.label.trim() || tt(EVENT_KIND_LABEL[ev.kind]);
            const title = /^[a-z]+(_[a-z]+)+$/.test(label) ? label.replaceAll('_', ' ') : turnText(label);
            return (
              <li key={ev.id ?? `${ev.time}-${ev.label}-${events.length - idx}`}>
                <div className="cb-wb-row-between">
                  <IconIndicator kind={ACTIVITY_STATUS_INDICATOR[resolveEventStatus(ev, run.status)] ?? 'succeeded'} label={title} />
                  <span>{[duration, formatLocalTime(ev.time)].filter(Boolean).join(' · ')}</span>
                </div>
                {ev.detail && ev.detail !== info && <p className="cb-turn-note">{turnText(ev.detail)}</p>}
              </li>
            );
          })}
        </ol>
      ) : !info && <p className="cb-wb-helper">{failed ? tp('runNoErrorDetail') : tt('eventsEmpty')}</p>}
    </div>
  );
});

function ReportedUsage({ usage }: { usage: RunUsageMetrics }) {
  const tp = useSliceT(PANEL_MESSAGES);
  const tokens = (count?: number) => count === undefined ? '—' : `${formatCompactTokens(count)} ${tp('tokensUnit')}`;
  const cacheHit = computeCacheHitPct(usage);
  const rows: [string, string][] = [
    [tp('dtInputLabel'), tokens(usage.inputTokens)],
    [tp('dtCacheReadLabel'), tokens(usage.cachedInputTokens)],
    [tp('cacheHit'), cacheHit === null ? '—' : `${cacheHit}%`],
    [tp('dtOutputLabel'), tokens(usage.outputTokens)],
  ];
  if (usage.reasoningTokens !== undefined && usage.reasoningTokens > 0) rows.push([tp('runReasoningLabel'), tokens(usage.reasoningTokens)]);
  if (usage.contextUsedTokens !== undefined) {
    const limit = usage.contextLimitTokens === undefined ? '' : ` / ${formatCompactTokens(usage.contextLimitTokens)}`;
    rows.push([tp('runContextLabel'), formatCompactTokens(usage.contextUsedTokens) + limit]);
  }
  if (usage.costUsd !== undefined) rows.push([tp('costLabel'), formatUsd(usage.costUsd)]);

  return (
    <SectionCard cardId="usage" title={tp('runUsageTitle')}>
      <Table size="xs" className="cb-run-usage" aria-label={tp('runUsageTitle')}>
        <TableBody>
          {rows.map(([label, value]) => (
            <TableRow key={label}>
              <th scope="row">{label}</th>
              <TableCell>{value}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </SectionCard>
  );
}

const ToolCharts = memo(function ToolCharts({ stats }: { stats: RunEventStats }) {
  const tp = useSliceT(PANEL_MESSAGES);
  const calls = tp('topToolsLabel');
  const time = tp('runToolTimeChart');
  const charts = [
    {
      label: calls,
      data: stats.topTools.map((tool) => ({ group: calls, key: tool.name, value: tool.count })),
    },
    {
      label: time,
      data: stats.topToolsByTime.map((tool) => ({ group: time, key: tool.name, value: tool.measuredDurationMs })),
      formatValue: formatDurationMs,
    },
  ];

  return charts.map(({ label, data, formatValue }) => {
    if (!data.length) return null;
    return (
      <figure key={label} className="cb-wb-chart-box">
        <figcaption className="cb-wb-section-label">{label}</figcaption>
        <span className="cds--visually-hidden">
          {data.map(({ key, value }) => `${key} ${formatValue ? formatValue(value) : value}`).join(', ')}
        </span>
        {/* Carbon places the first horizontal bar at the bottom. */}
        <CarbonSimpleBarChart horizontal data={[...data].reverse()} formatValue={formatValue} height={`${data.length * 28 + 40}px`} />
      </figure>
    );
  });
});

export const AgentRunsSidebar = memo(function AgentRunsSidebar({ thread }: AgentRunsSidebarProps) {
  const selectedRunId = useStudioSelector((s) => s.selectedRunIdByThread[thread.id]);
  const theme = useStudioSelector((s) => s.theme);
  const tp = useSliceT(PANEL_MESSAGES);
  const [errorState, setErrorState] = useState<{ key: string; message: string } | null>(null);
  const selectedRun = resolveSelectedRunHelper(thread, selectedRunId);
  const runKey = selectedRun ? `${thread.id}:${selectedRun.runId}` : thread.id;
  const activeRunKeyRef = useRef(runKey);
  useEffect(() => { activeRunKeyRef.current = runKey; }, [runKey]);
  const runActionError = errorState?.key === runKey ? errorState.message : null;
  if (!selectedRun) {
    return (
      <Tile className="cb-wb-card">
        <NoDataEmptyState size="sm" illustrationTheme={theme === 'dark' ? 'dark' : 'light'} title={tp('runsSidebarTitle')} subtitle={tp('runsEmptyHint')} />
      </Tile>
    );
  }
  const setScopedError = (message: string | null) => {
    if (activeRunKeyRef.current !== runKey) return;
    setErrorState(message ? { key: runKey, message } : null);
  };
  return (
    <div className="cb-wb-stack">
      {runActionError && (
        <InlineNotification
          kind="error"
          lowContrast
          title={tp('runActionErrorTitle')}
          subtitle={runActionError}
          onCloseButtonClick={() => setErrorState(null)}
        />
      )}
      <RunPicker thread={thread} selectedRun={selectedRun} />
      <RunDetails
        key={runKey}
        thread={thread}
        selectedRun={selectedRun}
        onActionError={setScopedError}
      />
    </div>
  );
});

function RunDetails({ thread, selectedRun, onActionError }: AgentRunsSidebarProps & {
  selectedRun: ThreadRunItem;
  onActionError: (error: string | null) => void;
}) {
  const actions = useStudioActions();
  const { executionHolds, getThreadAccess } = useStudioSelector(
    (s) => ({ executionHolds: s.executionHolds, getThreadAccess: s.getThreadAccess }),
    shallowEqual,
  );
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const access = getThreadAccess(thread);
  const [reconcileNote, setReconcileNote] = useState('');
  const [reconciling, setReconciling] = useState(false);
  const [copiedSessionFlag, triggerCopiedSession] = useTransientValue<boolean>(1400);
  const copiedSession = Boolean(copiedSessionFlag);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const isSelectedRunning = selectedRun.status === 'running';
  useEffect(() => {
    if (!isSelectedRunning) return undefined;
    const id = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [isSelectedRunning, selectedRun.runId]);

  const linkedHolds = useMemo(
    () => executionHolds.filter((h) => matchesThreadIdentity(thread, h) && h.runId === selectedRun.runId),
    [executionHolds, selectedRun, thread],
  );

  const timings = useMemo(
    () => computeRunTimings(selectedRun, isSelectedRunning ? nowMs : undefined),
    [selectedRun, isSelectedRunning, nowMs],
  );
  const eventStats = useMemo(() => computeRunEventStats(selectedRun), [selectedRun]);

  const handleCopySession = useCallback((sid: string) => {
    void navigator.clipboard?.writeText(sid).catch(() => {});
    triggerCopiedSession(true);
  }, [triggerCopiedSession]);

  const loadedFrames = selectedRun.rawFrames?.length ?? 0;
  const totalFrames = selectedRun.lastFrameSeq ?? loadedFrames;

  const durationDisplay = timings.wallMs !== null
    ? formatDurationMs(timings.wallMs)
    : selectedRun.duration?.trim() || '—';
  const claimDisplay = timings.claimLatencyMs !== null ? `+${formatDurationMs(timings.claimLatencyMs)}` : '—';
  const firstFrameDisplay = timings.firstFrameLatencyMs !== null ? `+${formatDurationMs(timings.firstFrameLatencyMs)}` : null;

  const metaRows: { label: string; value: ReactNode }[] = [];
  if (selectedRun.workerId) metaRows.push({ label: tp('runWorkerLabel'), value: selectedRun.workerId });
  if (selectedRun.sessionId) {
    metaRows.push({
      label: tp('runSessionLabel'),
      value: (
        <span className="cb-wb-meta-copy">
          <span title={selectedRun.sessionId}>{truncateSessionId(selectedRun.sessionId)}</span>
          <IconButton kind="ghost" size="sm" label={tp('dtCopyJson')} onClick={() => handleCopySession(selectedRun.sessionId!)}>
            {copiedSession ? <Checkmark size={14} /> : <Copy size={14} />}
          </IconButton>
        </span>
      ),
    });
  }
  metaRows.push({ label: tp('runStartedLabel'), value: formatLocalDateTime(selectedRun.startedAt) });
  if (selectedRun.finishedAt) {
    metaRows.push({ label: tp('runFinishedLabel'), value: formatLocalDateTime(selectedRun.finishedAt) });
  } else if (selectedRun.leaseExpiresAt && selectedRun.status === 'running') {
    metaRows.push({ label: tp('runLeaseExpiresLabel'), value: formatLocalDateTime(selectedRun.leaseExpiresAt) });
  }
  if (firstFrameDisplay !== null) metaRows.push({ label: tp('runFirstFrameLabel'), value: firstFrameDisplay });
  if (timings.measuredToolMs !== null) metaRows.push({ label: tp('runToolTimeLabel'), value: formatDurationMs(timings.measuredToolMs) });
  if (selectedRun.lastCheckpointSeq !== undefined || totalFrames > 0) {
    metaRows.push({
      label: tp('runCheckpointLabel'),
      value: `#${selectedRun.lastCheckpointSeq ?? 0} · ${tp('runFramesCount', { loaded: loadedFrames, total: totalFrames })}`,
    });
  }

  return (
    <>
      <SectionCard
        cardId="turn"
        Icon={Activity}
        title={tp('runCurrentTurn')}
        right={
          <div className="cb-wb-row-wrap cb-turn-links">
            <Button kind="ghost" size="sm" onClick={() => actions.openThread(thread.id, selectedRun.triggeredBySeq)}>
              {tp('runTriggerPostLink', { seq: selectedRun.triggeredBySeq })}
            </Button>
            {selectedRun.producedPostSeq !== undefined && (
              <Button kind="ghost" size="sm" onClick={() => actions.openThread(thread.id, selectedRun.producedPostSeq!)}>
                {tp('runOutputPostLink', { seq: selectedRun.producedPostSeq })}
              </Button>
            )}
          </div>
        }
      >
        <TurnActivity run={selectedRun} />
        {access.canTalk && isSelectedRunning && (
          <>
            {access.canAdmin && selectedRun.deliveryStage === 'reconciling' && (
              <div className="cb-wb-stack">
                <InlineNotification kind="warning" lowContrast hideCloseButton title={tt('reconcileTitle')} subtitle={tt('reconcileHint')} />
                <TextInput
                  id={`agent-run-reconcile-note-${selectedRun.runId}`}
                  size="sm"
                  labelText={tt('reconcileSummaryLabel')}
                  placeholder={tt('reconcileSummaryPlaceholder')}
                  value={reconcileNote}
                  onChange={(e) => setReconcileNote(e.target.value)}
                />
                <div className="cb-wb-row-wrap">
                  {RECONCILE_ACTIONS.map(([outcome, kind, key]) => (
                    <Button
                      key={outcome}
                      kind={kind}
                      size="sm"
                      disabled={reconciling}
                      onClick={() => {
                        if (reconciling) return;
                        setReconciling(true);
                        onActionError(null);
                        void actions.reconcileAgentRun(thread.id, selectedRun.runId, outcome, reconcileNote.trim() || undefined)
                          .then((res) => {
                            if (res.error) onActionError(res.error);
                            else setReconcileNote('');
                          })
                          .finally(() => setReconciling(false));
                      }}
                    >
                      {tt(key)}
                    </Button>
                  ))}
                </div>
              </div>
            )}
            <SteerControls threadId={thread.id} runId={selectedRun.runId} onActionError={onActionError} />
          </>
        )}
      </SectionCard>

      {selectedRun.usage && <ReportedUsage usage={selectedRun.usage} />}

      <SectionCard cardId="summary" Icon={Time} title={tp('runSummaryTitle')}>
        <div className="cb-wb-kpi-grid">
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{durationDisplay}</strong>
            <span className="cb-wb-kpi-label">{tp('runDurationLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{claimDisplay}</strong>
            <span className="cb-wb-kpi-label">{tp('runClaimLatencyLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">
              {eventStats.toolCount + eventStats.blobCount}
              {eventStats.errorCount > 0 ? ` (${eventStats.errorCount}!)` : ''}
            </strong>
            <span className="cb-wb-kpi-label">{tp('toolsLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{eventStats.totalEvents}</strong>
            <span className="cb-wb-kpi-label">{tp('stepsLabel')}</span>
          </div>
        </div>

        {eventStats.topTools.length > 0 && <ToolCharts stats={eventStats} />}

        <dl className="cb-wb-meta-dl">
          {metaRows.map((row) => (
            <div key={row.label} className="cb-wb-meta-dl-row">
              <dt>{row.label}</dt>
              <dd>{row.value}</dd>
            </div>
          ))}
        </dl>

        {linkedHolds.length > 0 && (
          <div className="cb-wb-stack">
            <div className="cb-wb-section-head">
              <span className="cb-wb-section-label">
                <Locked size={14} aria-hidden="true" /> {tp('runLinkedHoldsTitle')}
              </span>
            </div>
            <ul className="cb-wb-list">
              {linkedHolds.map((hold) => (
                <li key={hold.id} className="cb-wb-event-card">
                  <div className="cb-wb-row-between">
                    <span className="cb-wb-mono">{formatVisibleAddress(hold.requesterAddress)} → {formatVisibleAddress(hold.targetAddress)}</span>
                    <Tag type={hold.status === 'pending' ? 'magenta' : hold.status === 'released' ? 'green' : 'cool-gray'} size="sm">{hold.status}</Tag>
                  </div>
                  <span className="cb-wb-helper">{hold.scope}{hold.reason ? ` · ${hold.reason}` : ''}</span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </SectionCard>
    </>
  );
}

export default AgentRunsSidebar;
