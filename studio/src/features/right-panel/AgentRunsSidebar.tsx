import { useEffect, useMemo, useState, type ComponentProps, type KeyboardEvent } from 'react';
import {
  Accordion,
  AccordionItem,
  Button,
  InlineNotification,
  Layer,
  Select,
  SelectItem,
  Tab,
  TabList,
  Tabs,
  Tag,
  TextInput,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';

type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];
import {
  Activity,
  Analytics,
  ChartBar,
  ChartColumn,
  Cut,
  Meter,
  Send,
  Stop,
  Time,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { ActivityReplay } from './ActivityReplay';
import { useStudio } from '../../api/studioContext';
import { needsRunFrames } from '../../api/runStream';
import { resolveSelectedRunHelper } from '../../api/studioStore';
import { Avatar } from '../../components/Avatar';
import {
  CarbonDonutBreakdown,
  CarbonProportionalMeter,
  CarbonSimpleBarChart,
} from '../../components/CarbonCharts';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { parseHarnessFrame } from '../../lib/dshDevtools';
import {
  computeDshContextSnapshot,
  type DshContextCategoryKey,
  type DshTimingKey,
  type DshTokenRingKey,
} from '../../lib/dshContextTelemetry';
import { formatCompactTokens, formatUsd } from '../../lib/harnessTelemetry';
import { formatEventDuration, resolveEventStatus } from '../../lib/runStatus';
import {
  formatMentionHandle,
  formatVisibleAddress,
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import type { RunToolEvent, Thread, ThreadRunItem } from '../../types/models';
import './workbench.scss';

export interface AgentRunsSidebarProps {
  thread: Thread;
}

type EventKindTagType = 'blue' | 'purple' | 'warm-gray' | 'teal';

function eventKindTagType(kind: RunToolEvent['kind']): EventKindTagType {
  switch (kind) {
    case 'blob':
    case 'response':
      return 'blue';
    case 'mail':
      return 'purple';
    case 'thought':
      return 'warm-gray';
    case 'tool':
      return 'teal';
  }
}

function mapRunStatusToIndicator(status: ThreadRunItem['status']): IconIndicatorKind {
  switch (status) {
    case 'running':
      return 'in-progress';
    case 'completed':
      return 'succeeded';
    case 'failed':
    case 'session_lost':
    case 'expired':
      return 'failed';
    case 'cancelled':
    case 'uncertain':
      return 'caution-major';
    default:
      return 'informative';
  }
}

function mapEventStatusToIndicator(status: ReturnType<typeof resolveEventStatus>): IconIndicatorKind {
  if (status === 'running') return 'in-progress';
  if (status === 'error') return 'failed';
  return 'succeeded';
}

type PanelKey = Extract<keyof (typeof PANEL_MESSAGES)['zh-CN'], string>;

const CATEGORY_LABEL_KEY: Record<DshContextCategoryKey, PanelKey> = {
  system: 'dshCatSystem',
  tools: 'dshCatTools',
  user: 'dshCatUser',
  inject: 'dshCatInject',
  skill: 'dshCatSkill',
  assistant: 'dshCatAssistant',
  tool: 'dshCatTool',
};

const RING_LABEL_KEY: Record<DshTokenRingKey, PanelKey> = {
  system: 'dshCatSystem',
  tools: 'dshCatTools',
  user: 'dshCatUser',
  inject: 'dshCatInject',
  skill: 'dshCatSkill',
  toolCalls: 'dshCatToolCalls',
  thinking: 'dshCatThinking',
  answers: 'dshCatAnswers',
};

const TIMING_LABEL_KEY: Record<DshTimingKey, PanelKey> = {
  ttft: 'dshTimeTtft',
  reasoning: 'dshTimeReasoning',
  toolArgs: 'dshTimeToolArgs',
  toolRuns: 'dshTimeToolRuns',
  answers: 'dshTimeAnswers',
  overhead: 'dshTimeOverhead',
};

/**
 * Right-sidebar agent status & context telemetry workbench powered by IBM Carbon & Carbon Charts.
 */
export function AgentRunsSidebar({ thread }: AgentRunsSidebarProps) {
  const {
    theme,
    identities,
    compactedContextByThread,
    selectedRunIdByThread,
    selectThreadRun,
    steerAgentRun,
    cancelAgentRun,
    reconcileAgentRun,
    hydrateRunFrames,
    insertTextIntoComposer,
    backendConnected,
    getThreadAccess,
    getIdentity,
  } = useStudio();
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  const runningCount = runs.filter((run) => run.status === 'running').length;
  const selectedRun = resolveSelectedRunHelper(thread, selectedRunIdByThread[thread.id]);

  const [steerInput, setSteerInput] = useState('');
  const [timelineMode, setTimelineMode] = useState<'total' | 'delta'>('total');

  useEffect(() => {
    setSteerInput('');
  }, [selectedRun?.runId, thread.id]);

  useEffect(() => {
    if (selectedRun && needsRunFrames(selectedRun)) {
      hydrateRunFrames(thread.id, selectedRun.runId);
    }
  }, [hydrateRunFrames, selectedRun, thread.id]);

  const orderedRuns = useMemo(() => [...runs].reverse(), [runs]);

  const compactedMap = compactedContextByThread[thread.id];
  const snapshot = useMemo(() => {
    if (!selectedRun) return null;
    return computeDshContextSnapshot(thread, selectedRun, identities, compactedMap);
  }, [thread, selectedRun, identities, compactedMap]);

  const contextMeterSegments = useMemo(() => {
    if (!snapshot) return [];
    return snapshot.currentContext.categories
      .filter((cat) => cat.tokens > 0)
      .map((cat) => ({
        group: tp(CATEGORY_LABEL_KEY[cat.key]),
        value: cat.tokens,
      }));
  }, [snapshot, tp]);

  const tokenDonutData = useMemo(() => {
    if (!snapshot) return [];
    return snapshot.tokenStats.ringParts
      .filter((part) => part.tokens > 0)
      .map((part) => ({
        group: tp(RING_LABEL_KEY[part.key]),
        value: part.tokens,
      }));
  }, [snapshot, tp]);

  const timingBarData = useMemo(() => {
    if (!snapshot) return [];
    return snapshot.timingStats.segments.map((seg) => ({
      group: tp(TIMING_LABEL_KEY[seg.key]),
      key: tp(TIMING_LABEL_KEY[seg.key]),
      value: seg.pct,
    }));
  }, [snapshot, tp]);

  const timelineBarData = useMemo(() => {
    if (!snapshot) return [];
    return snapshot.timelineSteps.map((step) => ({
      group: timelineMode === 'total' ? tp('dshModeTotal') : tp('dshModeDelta'),
      key: step.runId,
      value: timelineMode === 'total' ? step.totalTokens : Math.abs(step.deltaTokens),
    }));
  }, [snapshot, timelineMode, tp]);

  const translateEventKind = (kind: RunToolEvent['kind']): string => {
    switch (kind) {
      case 'tool':
        return tt('eventKindTool');
      case 'blob':
        return tt('eventKindBlob');
      case 'thought':
        return tt('eventKindThought');
      case 'response':
        return tt('eventKindResponse');
      case 'mail':
        return tt('eventKindMail');
    }
  };

  if (runs.length === 0 || !selectedRun || !snapshot) {
    return (
      <Tile className="cb-wb-card">
        <NoDataEmptyState
          size="sm"
          illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
          title={tp('runsSidebarTitle')}
          subtitle={tp('runsEmptyHint')}
        />
      </Tile>
    );
  }

  const access = getThreadAccess(thread);
  const agentInfo = getIdentity(selectedRun.agent);
  const { currentContext, stats, tokenStats, timingStats, timelineSteps } = snapshot;

  const selectedStep =
    timelineSteps.find((s) => s.runId === selectedRun.runId) ??
    timelineSteps[timelineSteps.length - 1]!;

  const handleSendSteer = () => {
    const trimmed = steerInput.trim();
    if (!trimmed || !access.canTalk || selectedRun.status !== 'running') return;
    steerAgentRun(thread.id, selectedRun.runId, trimmed);
    setSteerInput('');
  };

  const handleSteerKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      handleSendSteer();
    }
  };

  const handleCompactContext = () => {
    if (!access.canTalk) return;
    if (selectedRun.status === 'running') {
      steerAgentRun(thread.id, selectedRun.runId, '/compact');
    } else {
      insertTextIntoComposer(thread.id, `${formatMentionHandle(selectedRun.agent)} /compact `);
    }
  };

  const visibleAgentAddress = formatVisibleAddress(selectedRun.agent);
  const harnessSub = agentInfo
    ? `${agentInfo.harness ?? 'harness'} · ${agentInfo.model ?? 'default'}`
    : visibleAgentAddress;
  const selectedAgentName = agentInfo?.name ?? formatVisibleName(selectedRun.agent);

  return (
    <div className="cb-wb-stack">
      {/* 1. Run Selector & Live Status */}
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <Activity size={16} aria-hidden="true" />
            <span>{tp('runsSidebarTitle')}</span>
          </div>
          {runningCount > 0 ? (
            <IconIndicator
              kind="in-progress"
              label={tp('runsRunningBadge', { count: runningCount })}
            />
          ) : (
            <Tag type="cool-gray" size="sm">
              {tp('runsTotalBadge', { count: runs.length })}
            </Tag>
          )}
        </div>

        <Layer withBackground>
          <Select
            id={`agent-run-select-${thread.id}`}
            size="sm"
            labelText={tp('runsPickerHeading')}
            value={selectedRun.runId}
            onChange={(e) => selectThreadRun(thread.id, e.target.value)}
          >
            {orderedRuns.map((run) => {
              const info = getIdentity(run.agent);
              const name = info?.name ?? formatVisibleName(run.agent);
              const statusText = translateRunStatus(run.status, tc);
              return (
                <SelectItem
                  key={run.runId}
                  value={run.runId}
                  text={`${name} · ${run.runId} (#${run.triggeredBySeq} · ${statusText})`}
                />
              );
            })}
          </Select>
        </Layer>

        <div className="cb-wb-row-between">
          <div className="cb-wb-member-id">
            <Avatar address={selectedRun.agent} size="xs" disablePopover />
            <div className="cb-wb-member-text">
              <span className="cb-wb-member-addr" title={visibleAgentAddress}>
                {selectedAgentName}
              </span>
              <span className="cb-wb-card-sub" title={harnessSub}>
                {harnessSub}
              </span>
            </div>
          </div>
          <IconIndicator
            kind={mapRunStatusToIndicator(selectedRun.status)}
            label={translateRunStatus(selectedRun.status, tc)}
          />
        </div>
      </Tile>

      {/* 2. Current Context Window (Carbon Proportional Meter) */}
      <Tile className="cb-wb-card" data-dsh-card="current-context">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <Meter size={16} aria-hidden="true" />
            <span>{tp('dshCurrentContext')}</span>
            {currentContext.isCompacted && (
              <Tag type="blue" size="sm">
                {tp('harnessCompactedBadge')}
              </Tag>
            )}
          </div>
          {access.canTalk && (
            <Button
              kind="ghost"
              size="sm"
              renderIcon={Cut}
              title={tp('harnessCompactTitle', { address: visibleAgentAddress })}
              onClick={handleCompactContext}
            >
              {tp('harnessCompactBtn')}
            </Button>
          )}
        </div>

        <div className="cb-wb-hero-row">
          <div className="cb-wb-hero-value">
            <strong className="cb-wb-hero-primary">
              {formatCompactTokens(currentContext.usedTokens)}
            </strong>
            <span className="cb-wb-hero-limit">
              / {formatCompactTokens(currentContext.limitTokens)} {tp('dshTokensUnit')}
            </span>
          </div>
          <div className="cb-wb-hero-pct">
            <strong>{currentContext.usedPct}%</strong>
            <span>{tp('dshOfContextUsed')}</span>
          </div>
        </div>

        {contextMeterSegments.length > 0 && (
          <div className="cb-wb-chart-box">
            <CarbonProportionalMeter
              segments={contextMeterSegments}
              total={currentContext.limitTokens}
              unit={tp('dshTokensUnit')}
              height="96px"
            />
          </div>
        )}

        <div className="cb-wb-breakdown-grid">
          {currentContext.categories.map((cat) => (
            <div key={cat.key} className="cb-wb-breakdown-item">
              <span className="cb-wb-breakdown-name">{tp(CATEGORY_LABEL_KEY[cat.key])}</span>
              <span className="cb-wb-breakdown-val">
                ≈{formatCompactTokens(cat.tokens)} ({cat.pct}%)
              </span>
            </div>
          ))}
        </div>
      </Tile>

      {/* 3. Context Stats KPI Grid */}
      <Tile className="cb-wb-card" data-dsh-card="context-stats">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <ChartBar size={16} aria-hidden="true" />
            <span>{tp('dshContextStats')}</span>
          </div>
        </div>

        <div className="cb-wb-kpi-grid">
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{stats.turns}</strong>
            <span className="cb-wb-kpi-label">{tp('dshTurnsLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{stats.steps}</strong>
            <span className="cb-wb-kpi-label">{tp('dshStepsLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{stats.toolCalls}</strong>
            <span className="cb-wb-kpi-label">{tp('dshToolsLabel')}</span>
          </div>
          <div className="cb-wb-kpi-tile">
            <strong className="cb-wb-kpi-num">{formatUsd(stats.costUsd)}</strong>
            <span className="cb-wb-kpi-label">{tp('dshCostLabel')}</span>
          </div>
        </div>

        <div className="cb-wb-events-ribbon">
          {tp('dshEventsRibbon', {
            inject: stats.injections,
            compact: stats.compactions,
            prune: stats.prunes,
          })}
        </div>

        {stats.topTools.length > 0 && (
          <div className="cb-wb-stack">
            <span className="cb-wb-section-label">{tp('dshTopToolsLabel')}</span>
            <div className="cb-wb-row-wrap">
              {stats.topTools.map((tool) => (
                <Tag key={tool.name} type="cool-gray" size="sm">
                  {tool.name} · {tool.count}
                </Tag>
              ))}
            </div>
          </div>
        )}
      </Tile>

      {/* 4. Token Stats (Carbon Donut Breakdown + Cache Hit) */}
      <Tile className="cb-wb-card" data-dsh-card="token-stats">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <Analytics size={16} aria-hidden="true" />
            <span>{tp('dshTokenStats')}</span>
          </div>
          <Tag type="teal" size="sm">
            {tp('dshCacheHit', { pct: tokenStats.cacheHitPct })}
          </Tag>
        </div>

        <div className="cb-wb-row-between">
          <span className="cb-wb-helper">{tp('dshTotalLabel')}</span>
          <strong className="cb-wb-mono">
            {formatCompactTokens(tokenStats.totalBilledTokens)} {tp('dshTokensUnit')}
          </strong>
        </div>

        {tokenDonutData.length > 0 && (
          <div className="cb-wb-chart-box">
            <CarbonDonutBreakdown
              data={tokenDonutData}
              centerLabel={tp('dshTotalLabel')}
              height="220px"
            />
          </div>
        )}
      </Tile>

      {/* 5. Timing Stats (Carbon Horizontal Bar Chart + TPS) */}
      <Tile className="cb-wb-card" data-dsh-card="timing-stats">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <Time size={16} aria-hidden="true" />
            <span>{tp('dshTimingStats')}</span>
          </div>
          <span className="cb-wb-card-sub">
            {timingStats.tokensPerSec
              ? `${timingStats.tokensPerSec} tok/s`
              : timingStats.activeTimeLabel}
          </span>
        </div>

        {timingBarData.length > 0 && (
          <div className="cb-wb-chart-box">
            <CarbonSimpleBarChart data={timingBarData} horizontal height="185px" />
          </div>
        )}
      </Tile>

      {/* 6. Context Timeline (Carbon Simple Bar Chart + ContentSwitcher Total/Delta) */}
      <Tile className="cb-wb-card" data-dsh-card="context-timeline">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <ChartColumn size={16} aria-hidden="true" />
            <span>{tp('dshTimelineTitle')}</span>
          </div>
        </div>

        <Tabs
          selectedIndex={timelineMode === 'total' ? 0 : 1}
          onChange={({ selectedIndex }) =>
            setTimelineMode(selectedIndex === 1 ? 'delta' : 'total')
          }
        >
          <TabList aria-label={tp('dshTimelineTitle')} size="sm">
            <Tab>{tp('dshModeTotal')}</Tab>
            <Tab>{tp('dshModeDelta')}</Tab>
          </TabList>
        </Tabs>

        {timelineBarData.length > 0 && (
          <div className="cb-wb-chart-box">
            <CarbonSimpleBarChart data={timelineBarData} height="175px" />
          </div>
        )}

        <div className="cb-wb-step-strip" role="group" aria-label={tp('runsPickerHeading')}>
          {timelineSteps.map((step) => {
            const isActive = step.runId === selectedRun.runId;
            return (
              <Button
                key={step.runId}
                kind={isActive ? 'primary' : 'tertiary'}
                size="sm"
                aria-pressed={isActive}
                onClick={() => selectThreadRun(thread.id, step.runId)}
              >
                {step.runId}
              </Button>
            );
          })}
        </div>

        <Layer withBackground>
          <div className="cb-wb-step-brief">
            <div className="cb-wb-row-between">
              <span className="cb-wb-mono">
                <strong>{selectedStep.runId}</strong> · {selectedStep.label}
              </span>
              <span className="cb-wb-card-sub">
                {formatLocalDateTime(selectedStep.startedAt)}
              </span>
            </div>

            <div className="cb-wb-row-wrap">
              <Tag type="cool-gray" size="sm">
                {tp('dshActualPill', { tokens: formatCompactTokens(selectedStep.totalTokens) })}
              </Tag>
              <Tag type="cool-gray" size="sm">
                {tp('dshOutputPill', { tokens: formatCompactTokens(selectedStep.outputTokens) })}
              </Tag>
              <Tag type="teal" size="sm">
                {tp('dshCachePill', { pct: selectedStep.cacheHitPct })}
              </Tag>
            </div>

            <div className="cb-wb-brief-row">
              <span className="cb-wb-brief-key">{tp('dshBriefUser')}</span>
              <span className="cb-wb-brief-val">{selectedStep.userBrief}</span>
            </div>
            <div className="cb-wb-brief-row">
              <span className="cb-wb-brief-key">{tp('dshBriefIn')}</span>
              <span className="cb-wb-brief-val cb-wb-mono">{selectedStep.inBrief}</span>
            </div>
            <div className="cb-wb-brief-row">
              <span className="cb-wb-brief-key">{tp('dshBriefResponse')}</span>
              <span className="cb-wb-brief-val">{selectedStep.responseBrief}</span>
            </div>
          </div>
        </Layer>
      </Tile>

      {/* 7. Live Steer, Reconcile & Cancel (when running & canTalk) */}
      {access.canTalk && selectedRun.status === 'running' && (
        <Tile className="cb-wb-card">
          {selectedRun.deliveryStage === 'reconciling' && (
            <div className="cb-wb-stack">
              <InlineNotification
                kind="warning"
                lowContrast
                hideCloseButton
                title={tt('reconcileTitle')}
                subtitle={tt('reconcileHint')}
              />
              <div className="cb-wb-row-wrap">
                <Button
                  kind="primary"
                  size="sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'completed')}
                >
                  {tt('reconcileCompleted')}
                </Button>
                <Button
                  kind="danger"
                  size="sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'failed')}
                >
                  {tt('reconcileFailed')}
                </Button>
                <Button
                  kind="secondary"
                  size="sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'cancelled')}
                >
                  {tt('reconcileCancelled')}
                </Button>
                <Button
                  kind="tertiary"
                  size="sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'uncertain')}
                >
                  {tt('reconcileUncertain')}
                </Button>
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
                onKeyDown={handleSteerKeyDown}
              />
              <div className="cb-wb-actions-stretch">
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={Send}
                  disabled={!steerInput.trim()}
                  onClick={handleSendSteer}
                >
                  {tt('steerSubmit')}
                </Button>
                <Button
                  kind="danger--tertiary"
                  size="sm"
                  renderIcon={Stop}
                  onClick={() => cancelAgentRun(thread.id, selectedRun.runId)}
                >
                  {tt('cancelRun')}
                </Button>
              </div>
            </div>
          </Layer>
        </Tile>
      )}

      {/* 8. Activity Replay */}
      {backendConnected && selectedRun.turnId && selectedRun.attemptId && (
        <ActivityReplay
          key={selectedRun.attemptId}
          turnId={selectedRun.turnId}
          attemptId={selectedRun.attemptId}
        />
      )}

      {/* 9. Context & Tool Events / Live Harness Frames */}
      <Tile className="cb-wb-card" data-dsh-card="events">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">
            {tt('eventsHeading', {
              count:
                selectedRun.events.length > 0
                  ? selectedRun.events.length
                  : (selectedRun.rawFrames?.length ?? 0),
            })}
          </span>
          {selectedRun.workerId && (
            <span className="cb-wb-card-sub">
              {selectedRun.workerId} · chk #{selectedRun.lastCheckpointSeq ?? 0}
            </span>
          )}
        </div>

        {selectedRun.events.length === 0 ? (
          selectedRun.rawFrames && selectedRun.rawFrames.length > 0 ? (
            <Layer withBackground>
              <Accordion size="sm" align="end">
                {selectedRun.rawFrames.slice(-40).map((frame) => {
                  const parsed = parseHarnessFrame(frame);
                  return (
                    <AccordionItem
                      key={`frame-${frame.frameSeq}`}
                      title={
                        <div className="cb-wb-agent-title">
                          <span className="cb-wb-mono">
                            #{frame.frameSeq} {parsed.type}
                          </span>
                          {frame.createdAt && (
                            <Tag type="cool-gray" size="sm">
                              {formatLocalTime(frame.createdAt)}
                            </Tag>
                          )}
                        </div>
                      }
                    >
                      <div className="cb-wb-event-detail">{parsed.summary}</div>
                    </AccordionItem>
                  );
                })}
              </Accordion>
            </Layer>
          ) : (
            <p className="cb-wb-helper">{tt('eventsEmpty')}</p>
          )
        ) : (
          <Layer withBackground>
            <Accordion size="sm" align="end">
              {selectedRun.events.map((ev, idx) => {
                const evStatus = resolveEventStatus(ev, selectedRun.status);
                const durText = formatEventDuration(ev.durationMs);
                return (
                  <AccordionItem
                    key={ev.id ?? `${ev.time}-${ev.label}-${idx}`}
                    open={idx === selectedRun.events.length - 1}
                    title={
                      <div className="cb-wb-agent-title">
                        <IconIndicator
                          kind={mapEventStatusToIndicator(evStatus)}
                          label={ev.label}
                        />
                        <Tag type={eventKindTagType(ev.kind)} size="sm">
                          {translateEventKind(ev.kind)}
                          {durText ? ` · ${durText}` : ''} · {formatLocalTime(ev.time)}
                        </Tag>
                      </div>
                    }
                  >
                    {ev.detail ? (
                      <div className="cb-wb-event-detail">
                        {prettifyPlainTextMentions(ev.detail, { mode: 'name-only' })}
                      </div>
                    ) : (
                      <p className="cb-wb-helper">{formatLocalTime(ev.time)}</p>
                    )}
                  </AccordionItem>
                );
              })}
            </Accordion>
          </Layer>
        )}
      </Tile>
    </div>
  );
}

export default AgentRunsSidebar;
