import { memo, useCallback, useEffect, useMemo, useState, type ComponentType, type KeyboardEvent, type ReactNode } from 'react';
import {
  Accordion, AccordionItem, Button, InlineNotification, Layer, Select, SelectItem,
  TextInput, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTabs, FastTag as Tag } from '../../components/FastCarbon';
import {
  Activity, ArrowRight, Checkmark, Copy, Debug, Locked, Send, Stop, Time,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { matchesThreadIdentity } from '../../types/models';
import { ActivityReplay } from './ActivityReplay';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { resolveSelectedRunHelper } from '../../api/studioHelpers';
import { Avatar } from '../../components/Avatar';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatCompactTokens, formatUsd } from '../../lib/harnessTelemetry';
import { formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import {
  computeCacheHitPct, computeRunEventStats, computeRunTimings, formatDurationMs,
} from '../../lib/runMetrics';
import {
  ACTIVITY_STATUS_INDICATOR, formatEventDuration, resolveEventStatus, RUN_STATUS_INDICATOR,
} from '../../lib/runStatus';
import { useTransientValue } from '../../lib/useTimers';
import type { RunToolEvent, Thread, ThreadRunItem } from '../../types/models';
import '../../styles/carbon-accordion.scss';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-tabs.scss';
import '../../lib/carbonSetup';
import './workbench.scss';

export interface AgentRunsSidebarProps { thread: Thread }

type ThreadKey = Extract<keyof (typeof THREAD_MESSAGES)['zh-CN'], string>;
type EventFilter = 'all' | 'tool' | 'thought' | 'other';

const EVENT_KIND_TAG: Record<RunToolEvent['kind'], 'blue' | 'purple' | 'warm-gray' | 'teal'> = {
  blob: 'blue', response: 'blue', thought: 'warm-gray', tool: 'teal',
};
const EVENT_KIND_LABEL: Record<RunToolEvent['kind'], ThreadKey> = {
  tool: 'eventKindTool', blob: 'eventKindBlob', thought: 'eventKindThought', response: 'eventKindResponse',
};
const RECONCILE_ACTIONS: readonly ['completed' | 'failed' | 'cancelled' | 'uncertain', 'primary' | 'danger' | 'secondary' | 'tertiary', ThreadKey][] = [
  ['completed', 'primary', 'reconcileCompleted'], ['failed', 'danger', 'reconcileFailed'],
  ['cancelled', 'secondary', 'reconcileCancelled'], ['uncertain', 'tertiary', 'reconcileUncertain'],
];
const EVENT_FILTERS: readonly EventFilter[] = ['all', 'tool', 'thought', 'other'];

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

export const AgentRunsSidebar = memo(function AgentRunsSidebar({ thread }: AgentRunsSidebarProps) {
  const selectedRunId = useStudioSelector((s) => s.selectedRunIdByThread[thread.id]);
  const selectedRun = resolveSelectedRunHelper(thread, selectedRunId);
  return <RunDetails key={JSON.stringify([thread.id, selectedRun?.runId])} thread={thread} selectedRun={selectedRun} />;
});

function RunDetails({ thread, selectedRun }: AgentRunsSidebarProps & { selectedRun: ThreadRunItem | null }) {
  const actions = useStudioActions();
  const { theme, backendConnected, executionHolds, getThreadAccess, getIdentity } = useStudioSelector(
    (s) => ({
      theme: s.theme,
      backendConnected: s.backendConnected,
      executionHolds: s.executionHolds,
      getThreadAccess: s.getThreadAccess,
      getIdentity: s.getIdentity,
    }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const { runs, runningCount, orderedRuns } = useMemo(() => {
    const list: ThreadRunItem[] = [];
    let running = 0;
    for (const item of thread.items) {
      if (item.type === 'run') {
        list.push(item);
        if (item.status === 'running') running += 1;
      }
    }
    return { runs: list, runningCount: running, orderedRuns: [...list].reverse() };
  }, [thread.items]);

  const [steerInput, setSteerInput] = useState('');
  const [reconcileNote, setReconcileNote] = useState('');
  const [eventFilter, setEventFilter] = useState<EventFilter>('all');
  const [activityTab, setActivityTab] = useState<'steps' | 'replay'>('steps');
  const [copiedSessionFlag, triggerCopiedSession] = useTransientValue<boolean>(1400);
  const copiedSession = Boolean(copiedSessionFlag);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const isSelectedRunning = selectedRun?.status === 'running';
  useEffect(() => {
    if (!isSelectedRunning) return undefined;
    const id = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [isSelectedRunning, selectedRun?.runId]);

  const canReplay = Boolean(backendConnected && selectedRun?.turnId && selectedRun?.attemptId);
  const activeTab: 'steps' | 'replay' = activityTab === 'replay' && canReplay ? 'replay' : 'steps';

  const linkedHolds = useMemo(
    () => (selectedRun ? executionHolds.filter((h) => matchesThreadIdentity(thread, h) && h.runId === selectedRun.runId) : []),
    [executionHolds, selectedRun, thread],
  );

  const timings = useMemo(
    () => (selectedRun ? computeRunTimings(selectedRun, isSelectedRunning ? nowMs : undefined) : null),
    [selectedRun, isSelectedRunning, nowMs],
  );
  const eventStats = useMemo(() => (selectedRun ? computeRunEventStats(selectedRun) : null), [selectedRun]);

  const filteredEvents = useMemo(() => {
    if (!selectedRun) return [];
    if (eventFilter === 'all') return selectedRun.events;
    if (eventFilter === 'tool') return selectedRun.events.filter((e) => e.kind === 'tool' || e.kind === 'blob');
    if (eventFilter === 'thought') return selectedRun.events.filter((e) => e.kind === 'thought');
    return selectedRun.events.filter((e) => e.kind === 'response');
  }, [selectedRun, eventFilter]);

  const handleCopySession = useCallback((sid: string) => {
    void navigator.clipboard?.writeText(sid).catch(() => {});
    triggerCopiedSession(true);
  }, [triggerCopiedSession]);

  if (runs.length === 0 || !selectedRun || !timings || !eventStats) {
    return (
      <Tile className="cb-wb-card">
        <NoDataEmptyState size="sm" illustrationTheme={theme === 'dark' ? 'dark' : 'light'} title={tp('runsSidebarTitle')} subtitle={tp('runsEmptyHint')} />
      </Tile>
    );
  }

  const access = getThreadAccess(thread);
  const agentInfo = getIdentity(selectedRun.agent);
  const visibleAgentAddress = formatVisibleAddress(selectedRun.agent);
  const selectedAgentName = agentInfo?.name ?? formatVisibleName(selectedRun.agent);
  const harnessLabel = selectedRun.harness ?? agentInfo?.harness ?? 'harness';
  const modelLabel = agentInfo?.model ?? null;
  const harnessSub = modelLabel ? `${harnessLabel} · ${modelLabel}` : harnessLabel;
  const loadedFrames = selectedRun.rawFrames?.length ?? 0;
  const totalFrames = selectedRun.lastFrameSeq ?? loadedFrames;
  const usage = selectedRun.usage;
  const cacheHitPct = usage ? computeCacheHitPct(usage) : null;

  const handleSendSteer = () => {
    const trimmed = steerInput.trim();
    if (!trimmed || !access.canTalk || selectedRun.status !== 'running') return;
    actions.steerAgentRun(thread.id, selectedRun.runId, trimmed);
    setSteerInput('');
  };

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

  const hasMixedKinds = [eventStats.toolCount + eventStats.blobCount, eventStats.thoughtCount, eventStats.responseCount]
    .filter((n) => n > 0).length > 1;
  const filterLabels: Record<EventFilter, string> = {
    all: tp('runFilterAll'),
    tool: tp('runFilterTools'),
    thought: tp('runFilterThoughts'),
    other: tp('runFilterOther'),
  };

  return (
    <div className="cb-wb-stack">
      {/* 1. Run Selector & Identity Header */}
      <SectionCard
        cardId="selector"
        Icon={Activity}
        title={tp('runsSidebarTitle')}
        right={
          runningCount > 0
            ? <IconIndicator kind="in-progress" label={tp('runsRunningBadge', { count: runningCount })} />
            : <Tag type="cool-gray" size="sm">{tp('runsTotalBadge', { count: runs.length })}</Tag>
        }
      >
        <Layer withBackground>
          <Select
            id={`agent-run-select-${thread.id}`}
            size="sm"
            labelText={tp('runsPickerHeading')}
            value={selectedRun.runId}
            onChange={(e) => actions.selectThreadRun(thread.id, e.target.value)}
          >
            {orderedRuns.map((run) => (
              <SelectItem
                key={run.runId}
                value={run.runId}
                text={`${getIdentity(run.agent)?.name ?? formatVisibleName(run.agent)} · ${run.runId} (#${run.triggeredBySeq} · ${translateRunStatus(run.status, tc)})`}
              />
            ))}
          </Select>
        </Layer>

        <div className="cb-wb-row-between">
          <div className="cb-wb-member-id">
            <Avatar address={selectedRun.agent} size="xs" disablePopover />
            <div className="cb-wb-member-text">
              <span className="cb-wb-member-addr" title={visibleAgentAddress}>{selectedAgentName}</span>
              <span className="cb-wb-card-sub" title={harnessSub}>{harnessSub}</span>
            </div>
          </div>
          <div className="cb-wb-inline-group">
            {selectedRun.status === 'running' && selectedRun.deliveryStage && (
              <Tag type={selectedRun.deliveryStage === 'reconciling' ? 'magenta' : 'blue'} size="sm">{selectedRun.deliveryStage}</Tag>
            )}
            <IconIndicator kind={RUN_STATUS_INDICATOR[selectedRun.status] ?? 'informative'} label={translateRunStatus(selectedRun.status, tc)} />
          </div>
        </div>

        <div className="cb-wb-row-wrap">
          <Button kind="ghost" size="sm" onClick={() => actions.openThread(thread.id, selectedRun.triggeredBySeq)}>
            {tp('runTriggerPostLink', { seq: selectedRun.triggeredBySeq })}
          </Button>
          {selectedRun.producedPostSeq !== undefined && (
            <Button kind="ghost" size="sm" renderIcon={ArrowRight} onClick={() => actions.openThread(thread.id, selectedRun.producedPostSeq!)}>
              {tp('runOutputPostLink', { seq: selectedRun.producedPostSeq })}
            </Button>
          )}
          <Button kind="ghost" size="sm" renderIcon={Debug} onClick={() => actions.toggleRightPanelMode('devtools', thread.id)}>
            {tp('runOpenDevtoolsBtn')}
          </Button>
        </div>
      </SectionCard>

      {/* 2. Active Run Controls (promoted above summary for immediate access) */}
      {access.canTalk && selectedRun.status === 'running' && (
        <Tile className="cb-wb-card" data-runs-card="controls">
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
                    onClick={() => {
                      actions.reconcileAgentRun(thread.id, selectedRun.runId, outcome, reconcileNote.trim() || undefined);
                      setReconcileNote('');
                    }}
                  >
                    {tt(key)}
                  </Button>
                ))}
              </div>
            </div>
          )}
          <Layer withBackground>
            <div className="cb-wb-stack">
              <TextInput
                id={`agent-run-steer-${selectedRun.runId}`}
                size="sm"
                labelText={tt('steerTitle')}
                placeholder={tt('steerPlaceholder')}
                value={steerInput}
                onChange={(e) => setSteerInput(e.target.value)}
                onKeyDown={(e: KeyboardEvent<HTMLInputElement>) => { if (e.key === 'Enter') { e.preventDefault(); handleSendSteer(); } }}
              />
              <div className="cb-wb-actions-stretch">
                <Button kind="primary" size="sm" renderIcon={Send} disabled={!steerInput.trim()} onClick={handleSendSteer}>{tt('steerSubmit')}</Button>
                <Button kind="danger--tertiary" size="sm" renderIcon={Stop} onClick={() => actions.cancelAgentRun(thread.id, selectedRun.runId)}>{tt('cancelRun')}</Button>
              </div>
            </div>
          </Layer>
        </Tile>
      )}

      {/* 3. Real Execution & Lifecycle Summary */}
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

        <dl className="cb-wb-meta-dl">
          {metaRows.map((row) => (
            <div key={row.label} className="cb-wb-meta-dl-row">
              <dt>{row.label}</dt>
              <dd>{row.value}</dd>
            </div>
          ))}
        </dl>

        {eventStats.topTools.length > 0 && (
          <div className="cb-wb-stack">
            <span className="cb-wb-section-label">{tp('topToolsLabel')}</span>
            <div className="cb-wb-row-wrap">
              {eventStats.topTools.map((tool) => (
                <Tag key={tool.name} type={tool.errorCount > 0 ? 'red' : 'cool-gray'} size="sm">
                  {tool.name} · {tool.count}
                  {tool.measuredDurationMs !== null ? ` · ${formatDurationMs(tool.measuredDurationMs)}` : ''}
                </Tag>
              ))}
            </div>
          </div>
        )}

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

      {/* 4. Real Usage Summary (strictly rendered only when reported by worker/backend) */}
      {usage && (
        <SectionCard
          cardId="usage"
          title={tp('runUsageTitle')}
          right={cacheHitPct !== null ? <Tag type="teal" size="sm">{tp('cacheHit', { pct: cacheHitPct })}</Tag> : undefined}
        >
          <dl className="cb-wb-meta-dl">
            <div className="cb-wb-meta-dl-row">
              <dt>{tp('dtInputLabel')}</dt>
              <dd>{formatCompactTokens(usage.inputTokens)} {tp('tokensUnit')}</dd>
            </div>
            <div className="cb-wb-meta-dl-row">
              <dt>{tp('dtCacheReadLabel')}</dt>
              <dd>{formatCompactTokens(usage.cachedInputTokens)} {tp('tokensUnit')}</dd>
            </div>
            <div className="cb-wb-meta-dl-row">
              <dt>{tp('dtOutputLabel')}</dt>
              <dd>{formatCompactTokens(usage.outputTokens)} {tp('tokensUnit')}</dd>
            </div>
            {usage.reasoningTokens > 0 && (
              <div className="cb-wb-meta-dl-row">
                <dt>{tp('runReasoningLabel')}</dt>
                <dd>{formatCompactTokens(usage.reasoningTokens)} {tp('tokensUnit')}</dd>
              </div>
            )}
            {usage.contextUsedTokens !== undefined && (
              <div className="cb-wb-meta-dl-row">
                <dt>{tp('runContextLabel')}</dt>
                <dd>
                  {formatCompactTokens(usage.contextUsedTokens)}
                  {usage.contextLimitTokens !== undefined ? ` / ${formatCompactTokens(usage.contextLimitTokens)}` : ''}
                </dd>
              </div>
            )}
            {usage.costUsd !== undefined && (
              <div className="cb-wb-meta-dl-row">
                <dt>{tp('costLabel')}</dt>
                <dd>{formatUsd(usage.costUsd)}</dd>
              </div>
            )}
          </dl>
        </SectionCard>
      )}

      {/* 5. Unified Activity Steps & History Replay */}
      <SectionCard
        cardId="events"
        title={tt('eventsHeading', { count: eventStats.totalEvents })}
      >
        {canReplay && (
          <FastTabs
            size="sm"
            selectedIndex={activeTab === 'replay' ? 1 : 0}
            onChange={({ selectedIndex }) => setActivityTab(selectedIndex === 1 ? 'replay' : 'steps')}
            ariaLabel={tp('runTabSteps')}
            tabs={[tp('runTabSteps'), tp('runTabReplay')]}
          />
        )}

        {activeTab === 'replay' && selectedRun.turnId && selectedRun.attemptId ? (
          <ActivityReplay
            key={selectedRun.attemptId}
            turnId={selectedRun.turnId}
            attemptId={selectedRun.attemptId}
            active
          />
        ) : (
          <div className="cb-wb-stack">
            {hasMixedKinds && (
              <div className="cb-wb-row-wrap" role="group" aria-label={tp('runFilterAll')}>
                {EVENT_FILTERS.map((f) => (
                  <Button
                    key={f}
                    kind={eventFilter === f ? 'primary' : 'ghost'}
                    size="sm"
                    aria-pressed={eventFilter === f}
                    onClick={() => setEventFilter(f)}
                  >
                    {filterLabels[f]}
                  </Button>
                ))}
              </div>
            )}

            {filteredEvents.length === 0 ? (
              <div className="cb-wb-stack">
                <p className="cb-wb-helper">{tt('eventsEmpty')}</p>
                {totalFrames > 0 && (
                  <Button kind="tertiary" size="sm" renderIcon={Debug} onClick={() => actions.toggleRightPanelMode('devtools', thread.id)}>
                    {tp('runFramesInDevtoolsHint', { count: totalFrames })}
                  </Button>
                )}
              </div>
            ) : (
              <Layer withBackground>
                <Accordion size="sm" align="end">
                  {filteredEvents.map((ev, idx) => {
                    const durText = formatEventDuration(ev.durationMs);
                    return (
                      <AccordionItem
                        key={ev.id ?? `${ev.time}-${ev.label}-${idx}`}
                        open={idx === filteredEvents.length - 1}
                        title={
                          <div className="cb-wb-agent-title">
                            <IconIndicator kind={ACTIVITY_STATUS_INDICATOR[resolveEventStatus(ev, selectedRun.status)] ?? 'succeeded'} label={ev.label} />
                            <Tag type={EVENT_KIND_TAG[ev.kind]} size="sm">
                              {tt(EVENT_KIND_LABEL[ev.kind])}{durText ? ` · ${durText}` : ''} · {formatLocalTime(ev.time)}
                            </Tag>
                          </div>
                        }
                      >
                        {ev.detail
                          ? <div className="cb-wb-event-detail">{prettifyPlainTextMentions(ev.detail, { mode: 'name-only' })}</div>
                          : <p className="cb-wb-helper">{formatLocalTime(ev.time)}</p>}
                      </AccordionItem>
                    );
                  })}
                </Accordion>
              </Layer>
            )}
          </div>
        )}
      </SectionCard>
    </div>
  );
}

export default AgentRunsSidebar;
