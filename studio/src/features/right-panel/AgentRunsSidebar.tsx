import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ComponentType, type ReactNode } from 'react';
import {
  Button, Dropdown, InlineNotification, Layer,
  DefinitionTooltip, ProgressBar, TextInput, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import {
  Activity, Checkmark, Copy, Locked, Stop, Time,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { matchesThreadIdentity } from '../../types/models';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { resolveSelectedRunHelper } from '../../api/studioHelpers';
import { CarbonTreemap } from '../../components/CarbonCharts';
import { RunProblem } from '../../components/RunProblem';
import { Avatar } from '../../components/Avatar';
import { DROPDOWN_MESSAGES, translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { needsRunFrames } from '../../api/runStream';
import { toolResultShares, toolSharesFromUsage } from '../../lib/toolResultUsage';
import { formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import {
  computeCacheHitPct, runDurationMs, formatDurationMs, promptTokens, tokenDistribution, tokenPercentage,
} from '../../lib/runMetrics';
import {
  ACTIVITY_STATUS_INDICATOR, formatEventDuration, resolveEventStatus, RUN_STATUS_INDICATOR,
} from '../../lib/runStatus';
import { useTransientValue } from '../../lib/useTimers';
import type {
  RunToolEvent, RunToolUsageEntry, RunUsageMetrics, Thread, ThreadRunFrame, ThreadRunItem,
} from '../../types/models';
import '../../styles/carbon-tooltip.scss';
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

function CancelRunControl({ threadId, runId, onActionError }: {
  threadId: string; runId: string; onActionError: (error: string | null) => void;
}) {
  const actions = useStudioActions();
  const tt = useSliceT(THREAD_MESSAGES);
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
    <div className="cb-wb-actions-stretch">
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

const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;

const TurnActivity = memo(function TurnActivity({ run }: { run: ThreadRunItem }) {
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const [filter, setFilter] = useState<EventFilter>('all');
  const listRef = useRef<HTMLOListElement>(null);
  const stickToBottomRef = useRef(true);
  const filters = [
    { key: 'all', label: tp('runFilterAll') },
    { key: 'tool', label: tp('runFilterTools') },
    { key: 'thought', label: tp('runFilterThoughts') },
    { key: 'response', label: tp('runFilterResponses') },
  ] as const;
  const category = (event: RunToolEvent) => event.kind === 'blob' ? 'tool' : event.kind;
  const available = filters.filter(({ key }) => key === 'all' || run.events.some((ev) => category(ev) === key));
  const active = available.some(({ key }) => key === filter) ? filter : 'all';
  const events = active === 'all' ? run.events : run.events.filter((ev) => category(ev) === active);
  const failed = run.status === 'failed' || run.status === 'session_lost' || run.status === 'expired';
  let info = run.summary.trim();
  if (run.status === 'running') {
    if (run.deliveryStage === 'queued') info = tt('silentStageQueued');
    else if (run.deliveryStage === 'claimed') info = tt('silentStageClaimed');
    else if (run.deliveryStage === 'reconciling') info = tt('silentStageReconciling');
    else info = run.streamPreview?.trim() || info;
  } else if (failed && !info) {
    for (let i = run.events.length - 1; i >= 0; i--) {
      const ev = run.events[i]!;
      if (ev.status === 'error' && ev.detail.trim()) {
        info = ev.detail;
        break;
      }
    }
  }

  const lastEventDetail = events[events.length - 1]?.detail;
  useIsomorphicLayoutEffect(() => {
    stickToBottomRef.current = true;
  }, [run.runId, active]);

  useIsomorphicLayoutEffect(() => {
    if (stickToBottomRef.current && listRef.current) {
      listRef.current.scrollTop = listRef.current.scrollHeight;
    }
  }, [events.length, lastEventDetail, active, run.runId]);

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
        <ol
          key={active}
          ref={listRef}
          className="cb-wb-list cb-turn-events"
          aria-label={tp('stepsLabel')}
          tabIndex={0}
          onScroll={(e) => {
            const el = e.currentTarget;
            stickToBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
          }}
        >
          {events.map((ev, idx) => {
            const duration = formatEventDuration(ev.durationMs);
            const label = ev.label.trim() || tt(EVENT_KIND_LABEL[ev.kind]);
            const title = /^[a-z]+(_[a-z]+)+$/.test(label) ? label.replaceAll('_', ' ') : turnText(label);
            return (
              <li key={ev.id ?? `${ev.time}-${ev.label}-${idx}`}>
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

function percentLabel(percent: number) {
  if (percent > 0 && percent < 0.1) return '<0.1%';
  return `${Math.round(percent * 10) / 10}%`;
}

function TokenShare({ label, percent, detail, meter = false }: {
  label: string; percent: number; detail: string; meter?: boolean;
}) {
  return (
    <div className="cb-run-share">
      <div className="cb-wb-row-between">
        <span>{label}</span>
        <DefinitionTooltip align="top-right" openOnHover definition={detail} triggerClassName="cb-run-percent">
          {percentLabel(percent)}
        </DefinitionTooltip>
      </div>
      {meter && <ProgressBar size="small" label={label} hideLabel value={percent} />}
    </div>
  );
}

const UsageSummary = memo(function UsageSummary({ usage, harness }: { usage: RunUsageMetrics; harness?: string }) {
  const tp = useSliceT(PANEL_MESSAGES);
  const { locale } = useI18n();
  const cache = computeCacheHitPct(usage, harness);
  const context = tokenPercentage(usage.contextUsedTokens, usage.contextLimitTokens);
  const distribution = tokenDistribution(usage, harness);
  const counts = (...values: number[]) => `${values.map((n) => n.toLocaleString(locale)).join(' / ')} ${tp('tokensUnit')}`;
  return (
    <>
      {context !== null && (
        <TokenShare label={tp('runContextLabel')} percent={context} meter
          detail={counts(usage.contextUsedTokens!, usage.contextLimitTokens!)} />
      )}
      {cache !== null && (
        <TokenShare label={tp('runCacheReuse')} percent={cache}
          detail={counts(usage.cachedInputTokens!, promptTokens(usage, harness)!)} />
      )}
      {distribution.length > 0 && (
        <figure className="cb-run-breakdown">
          <figcaption>{tp('runDistribution')}</figcaption>
          {distribution.map(({ key, percent, count }) => (
            <TokenShare key={key} label={tp(key)} percent={percent} detail={counts(count)} meter />
          ))}
        </figure>
      )}
    </>
  );
});

const ToolResults = memo(function ToolResults({ toolUsage, frames }: {
  toolUsage?: readonly RunToolUsageEntry[];
  frames?: readonly ThreadRunFrame[];
}) {
  const tp = useSliceT(PANEL_MESSAGES);
  const { locale } = useI18n();
  const rows = useMemo(() => (
    toolUsage?.length ? toolSharesFromUsage(toolUsage) : frames?.length ? toolResultShares(frames) : []
  ), [frames, toolUsage]);
  const totalTokens = useMemo(
    () => rows.reduce((sum, row) => sum + row.estimatedTokens, 0),
    [rows],
  );
  const data = useMemo(() => rows.map(({ name, percent, estimatedTokens }, index) => {
    // Small leaves share their rank with the full label in the list below.
    const rank = String(index + 1);
    const label = name ?? tp('runOtherTools');
    const fullLabel = `${rank}. ${label}`;
    const fits = percent >= 20 && label.length <= (percent >= 40 ? 14 : 6);
    const approx = tp('runToolTotalApprox', { tokens: estimatedTokens.toLocaleString(locale) });
    return {
      name: fits ? fullLabel : rank,
      group: fullLabel,
      label: fullLabel,
      value: percent,
      detail: `${percentLabel(percent)} · ${approx}`,
    };
  }), [locale, rows, tp]);
  if (!rows.length) return null;
  return (
    <figure className="cb-run-breakdown">
      <figcaption className="cb-wb-row-between">
        <span>{tp('runToolResults')}</span>
        <span className="cb-wb-mono cb-run-tool-total">
          {tp('runToolTotalApprox', { tokens: totalTokens.toLocaleString(locale) })}
        </span>
      </figcaption>
      <div aria-hidden="true"><CarbonTreemap data={data} /></div>
      <ol className="cb-wb-list">
        {rows.map((row, index) => (
          <li key={row.name ?? '__other__'} className="cb-wb-row-between">
            <span>
              <span className="cb-run-rank" aria-hidden="true">{index + 1}.</span>
              {row.name ?? tp('runOtherTools')}
            </span>
            <DefinitionTooltip
              align="top-right"
              openOnHover
              definition={tp('runToolTokenDetail', {
                total: row.estimatedTokens.toLocaleString(locale),
                call: row.callTokens.toLocaleString(locale),
                result: row.resultTokens.toLocaleString(locale),
                calls: row.calls,
              })}
              triggerClassName="cb-run-tool-share"
            >
              {percentLabel(row.percent)}
            </DefinitionTooltip>
          </li>
        ))}
      </ol>
      <p className="cb-wb-helper">{tp('runToolEstimate')}</p>
    </figure>
  );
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
  const harness = useStudioSelector((s) => selectedRun.harness ?? s.getIdentity(selectedRun.agent)?.harness);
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

  const wallMs = runDurationMs(selectedRun, isSelectedRunning ? nowMs : undefined);
  const { hydrateRunFrames } = actions;
  const hasStructuredToolUsage = Boolean(selectedRun.usage?.toolUsage?.length);
  const missingFrames = needsRunFrames(selectedRun);
  useEffect(() => {
    if (!hasStructuredToolUsage && missingFrames && selectedRun.events.some((event) => event.kind === 'tool')) {
      hydrateRunFrames(thread.id, selectedRun.runId);
    }
  }, [hasStructuredToolUsage, hydrateRunFrames, missingFrames, selectedRun, thread.id]);

  const handleCopySession = useCallback((sid: string) => {
    void navigator.clipboard?.writeText(sid).catch(() => {});
    triggerCopiedSession(true);
  }, [triggerCopiedSession]);

  const durationDisplay = wallMs !== null
    ? formatDurationMs(wallMs)
    : selectedRun.duration?.trim() || '—';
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
            {Array.from(
              new Set([
                ...(selectedRun.producedPostSeqs ?? []),
                ...(selectedRun.producedPostSeq == null ? [] : [selectedRun.producedPostSeq]),
              ]),
            ).map((seq) => (
              <Button key={seq} kind="ghost" size="sm" onClick={() => actions.openThread(thread.id, seq)}>
                {tp('runOutputPostLink', { seq })}
              </Button>
            ))}
          </div>
        }
      >
        <RunProblem run={selectedRun} detailed />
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
            <CancelRunControl threadId={thread.id} runId={selectedRun.runId} onActionError={onActionError} />
          </>
        )}
      </SectionCard>

      <SectionCard cardId="summary" Icon={Time} title={tp('runSummaryTitle')}>
        <div className="cb-wb-row-between cb-run-duration">
          <span>{tp('runDurationLabel')}</span>
          <strong className="cb-wb-mono">{durationDisplay}</strong>
        </div>
        {selectedRun.usage && <UsageSummary usage={selectedRun.usage} harness={harness} />}
        {(hasStructuredToolUsage || (!missingFrames && Boolean(selectedRun.rawFrames?.length))) ? (
          <ToolResults
            toolUsage={selectedRun.usage?.toolUsage}
            frames={!missingFrames ? selectedRun.rawFrames : undefined}
          />
        ) : null}
        <details className="cb-run-details">
          <summary>{tp('runDetails')}</summary>
          <dl className="cb-wb-meta-dl">
            {metaRows.map((row) => (
              <div key={row.label} className="cb-wb-meta-dl-row">
                <dt>{row.label}</dt>
                <dd>{row.value}</dd>
              </div>
            ))}
          </dl>
        </details>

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
                    <span className="cb-wb-mono">{formatVisibleAddress(hold.requesterAddress)} → {formatVisibleAddress(hold.resourceAddress ?? hold.targetAddress)}</span>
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
