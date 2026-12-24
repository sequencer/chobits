import { memo, useEffect, useMemo, useState, type ComponentType, type KeyboardEvent, type ReactNode } from 'react';
import {
  Accordion, AccordionItem, Button, InlineNotification, Layer, Select, SelectItem,
  Tab, TabList, Tabs, TextInput, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { Activity, Analytics, ChartBar, ChartColumn, Cut, Meter, Send, Stop, Time } from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { ACTIVITY_STATUS_INDICATOR, ActivityReplay, RUN_STATUS_INDICATOR } from './ActivityReplay';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { needsRunFrames } from '../../api/runStream';
import { resolveSelectedRunHelper } from '../../api/studioStore';
import { Avatar } from '../../components/Avatar';
import { CarbonDonutBreakdown, CarbonProportionalMeter, CarbonSimpleBarChart } from '../../components/CarbonCharts';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { parseHarnessFrame } from '../../lib/dshDevtools';
import { computeDshContextSnapshot, type DshContextCategoryKey, type DshTimingKey, type DshTokenRingKey } from '../../lib/dshContextTelemetry';
import { formatCompactTokens, formatUsd } from '../../lib/harnessTelemetry';
import { formatEventDuration, resolveEventStatus } from '../../lib/runStatus';
import { formatMentionHandle, formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import type { RunToolEvent, Thread, ThreadRunItem } from '../../types/models';
import '../../styles/carbon-accordion.scss';
import './workbench.scss';
import '../../lib/carbonSetup';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-tabs.scss';


export interface AgentRunsSidebarProps { thread: Thread }

type PanelKey = Extract<keyof (typeof PANEL_MESSAGES)['zh-CN'], string>;
type ThreadKey = Extract<keyof (typeof THREAD_MESSAGES)['zh-CN'], string>;

const EVENT_KIND_TAG: Record<RunToolEvent['kind'], 'blue' | 'purple' | 'warm-gray' | 'teal'> = {
  blob: 'blue', response: 'blue', mail: 'purple', thought: 'warm-gray', tool: 'teal',
};
const EVENT_KIND_LABEL: Record<RunToolEvent['kind'], ThreadKey> = {
  tool: 'eventKindTool', blob: 'eventKindBlob', thought: 'eventKindThought', response: 'eventKindResponse', mail: 'eventKindMail',
};
const CTX_LABEL_KEY: Record<DshContextCategoryKey | DshTokenRingKey, PanelKey> = {
  system: 'dshCatSystem', tools: 'dshCatTools', user: 'dshCatUser', inject: 'dshCatInject', skill: 'dshCatSkill',
  assistant: 'dshCatAssistant', tool: 'dshCatTool', toolCalls: 'dshCatToolCalls', thinking: 'dshCatThinking', answers: 'dshCatAnswers',
};
const TIMING_LABEL_KEY: Record<DshTimingKey, PanelKey> = {
  ttft: 'dshTimeTtft', reasoning: 'dshTimeReasoning', toolArgs: 'dshTimeToolArgs',
  toolRuns: 'dshTimeToolRuns', answers: 'dshTimeAnswers', overhead: 'dshTimeOverhead',
};
const RECONCILE_ACTIONS: readonly ['completed' | 'failed' | 'cancelled' | 'uncertain', 'primary' | 'danger' | 'secondary' | 'tertiary', ThreadKey][] = [
  ['completed', 'primary', 'reconcileCompleted'], ['failed', 'danger', 'reconcileFailed'],
  ['cancelled', 'secondary', 'reconcileCancelled'], ['uncertain', 'tertiary', 'reconcileUncertain'],
];

function TelemetryCard({ cardId, Icon, title, badge, right, children }: {
  cardId?: string; Icon?: ComponentType<{ size?: number; 'aria-hidden'?: boolean | 'true' }>;
  title: ReactNode; badge?: ReactNode; right?: ReactNode; children: ReactNode;
}) {
  return (
    <Tile className="cb-wb-card" data-dsh-card={cardId}>
      <div className="cb-wb-card-head">
        {Icon ? <div className="cb-wb-card-title"><Icon size={16} aria-hidden="true" /><span>{title}</span>{badge}</div> : <span className="cb-wb-card-title">{title}</span>}
        {right}
      </div>
      {children}
    </Tile>
  );
}

export const AgentRunsSidebar = memo(function AgentRunsSidebar({ thread }: AgentRunsSidebarProps) {
  const actions = useStudioActions();
  const { theme, identities, compactedMap, selectedRunId, backendConnected, getThreadAccess, getIdentity } = useStudioSelector(
    (s) => ({
      theme: s.theme, identities: s.identities, compactedMap: s.compactedContextByThread[thread.id],
      selectedRunId: s.selectedRunIdByThread[thread.id], backendConnected: s.backendConnected,
      getThreadAccess: s.getThreadAccess, getIdentity: s.getIdentity,
    }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const tp = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const { runs, runningCount, orderedRuns } = useMemo(() => {
    const list: ThreadRunItem[] = [];
    let running = 0;
    for (const item of thread.items) if (item.type === 'run') { list.push(item); if (item.status === 'running') running += 1; }
    return { runs: list, runningCount: running, orderedRuns: [...list].reverse() };
  }, [thread.items]);

  const selectedRun = resolveSelectedRunHelper(thread, selectedRunId);
  const [steerInput, setSteerInput] = useState('');
  const [timelineMode, setTimelineMode] = useState<'total' | 'delta'>('total');

  useEffect(() => setSteerInput(''), [selectedRun?.runId, thread.id]);
  useEffect(() => {
    if (selectedRun && needsRunFrames(selectedRun)) actions.hydrateRunFrames(thread.id, selectedRun.runId);
  }, [actions, selectedRun, thread.id]);

  const snapshot = useMemo(() => (selectedRun ? computeDshContextSnapshot(thread, selectedRun, identities, compactedMap) : null), [thread, selectedRun, identities, compactedMap]);
  const charts = useMemo(() => snapshot && ({
    contextMeter: snapshot.currentContext.categories.filter((c) => c.tokens > 0).map((c) => ({ group: tp(CTX_LABEL_KEY[c.key]), value: c.tokens })),
    tokenDonut: snapshot.tokenStats.ringParts.filter((p) => p.tokens > 0).map((p) => ({ group: tp(CTX_LABEL_KEY[p.key]), value: p.tokens })),
    timingBar: snapshot.timingStats.segments.map((seg) => ({ group: tp(TIMING_LABEL_KEY[seg.key]), key: tp(TIMING_LABEL_KEY[seg.key]), value: seg.pct })),
  }), [snapshot, tp]);
  const timelineBarData = useMemo(
    () => snapshot?.timelineSteps.map((step) => ({ group: tp(timelineMode === 'total' ? 'dshModeTotal' : 'dshModeDelta'), key: step.runId, value: timelineMode === 'total' ? step.totalTokens : Math.abs(step.deltaTokens) })) ?? [],
    [snapshot, timelineMode, tp],
  );

  if (runs.length === 0 || !selectedRun || !snapshot || !charts) {
    return (
      <Tile className="cb-wb-card">
        <NoDataEmptyState size="sm" illustrationTheme={theme === 'dark' ? 'dark' : 'light'} title={tp('runsSidebarTitle')} subtitle={tp('runsEmptyHint')} />
      </Tile>
    );
  }

  const access = getThreadAccess(thread);
  const agentInfo = getIdentity(selectedRun.agent);
  const { currentContext, stats, tokenStats, timingStats, timelineSteps } = snapshot;
  const selectedStep = timelineSteps.find((s) => s.runId === selectedRun.runId) ?? timelineSteps[timelineSteps.length - 1]!;
  const visibleAgentAddress = formatVisibleAddress(selectedRun.agent);
  const harnessSub = agentInfo ? `${agentInfo.harness ?? 'harness'} · ${agentInfo.model ?? 'default'}` : visibleAgentAddress;
  const selectedAgentName = agentInfo?.name ?? formatVisibleName(selectedRun.agent);

  const handleSendSteer = () => {
    const trimmed = steerInput.trim();
    if (!trimmed || !access.canTalk || selectedRun.status !== 'running') return;
    actions.steerAgentRun(thread.id, selectedRun.runId, trimmed);
    setSteerInput('');
  };

  const kpis: readonly [string | number, PanelKey][] = [
    [stats.turns, 'dshTurnsLabel'], [stats.steps, 'dshStepsLabel'],
    [stats.toolCalls, 'dshToolsLabel'], [formatUsd(stats.costUsd), 'dshCostLabel'],
  ];
  const briefRows: readonly [PanelKey, string, boolean][] = [
    ['dshBriefUser', selectedStep.userBrief, false], ['dshBriefIn', selectedStep.inBrief, true], ['dshBriefResponse', selectedStep.responseBrief, false],
  ];

  return (
    <div className="cb-wb-stack">
      <TelemetryCard
        Icon={Activity} title={tp('runsSidebarTitle')}
        right={runningCount > 0 ? <IconIndicator kind="in-progress" label={tp('runsRunningBadge', { count: runningCount })} /> : <Tag type="cool-gray" size="sm">{tp('runsTotalBadge', { count: runs.length })}</Tag>}
      >
        <Layer withBackground>
          <Select id={`agent-run-select-${thread.id}`} size="sm" labelText={tp('runsPickerHeading')} value={selectedRun.runId} onChange={(e) => actions.selectThreadRun(thread.id, e.target.value)}>
            {orderedRuns.map((run) => <SelectItem key={run.runId} value={run.runId} text={`${getIdentity(run.agent)?.name ?? formatVisibleName(run.agent)} · ${run.runId} (#${run.triggeredBySeq} · ${translateRunStatus(run.status, tc)})`} />)}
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
          <IconIndicator kind={RUN_STATUS_INDICATOR[selectedRun.status] ?? 'informative'} label={translateRunStatus(selectedRun.status, tc)} />
        </div>
      </TelemetryCard>

      <TelemetryCard
        cardId="current-context" Icon={Meter} title={tp('dshCurrentContext')}
        badge={currentContext.isCompacted && <Tag type="blue" size="sm">{tp('harnessCompactedBadge')}</Tag>}
        right={
          access.canTalk && (
            <Button
              kind="ghost" size="sm" renderIcon={Cut} title={tp('harnessCompactTitle', { address: visibleAgentAddress })}
              onClick={() => selectedRun.status === 'running' ? actions.steerAgentRun(thread.id, selectedRun.runId, '/compact') : actions.insertTextIntoComposer(thread.id, `${formatMentionHandle(selectedRun.agent)} /compact `)}
            >
              {tp('harnessCompactBtn')}
            </Button>
          )
        }
      >
        <div className="cb-wb-hero-row">
          <div className="cb-wb-hero-value">
            <strong className="cb-wb-hero-primary">{formatCompactTokens(currentContext.usedTokens)}</strong>
            <span className="cb-wb-hero-limit">/ {formatCompactTokens(currentContext.limitTokens)} {tp('dshTokensUnit')}</span>
          </div>
          <div className="cb-wb-hero-pct"><strong>{currentContext.usedPct}%</strong><span>{tp('dshOfContextUsed')}</span></div>
        </div>
        {charts.contextMeter.length > 0 && <div className="cb-wb-chart-box"><CarbonProportionalMeter segments={charts.contextMeter} total={currentContext.limitTokens} unit={tp('dshTokensUnit')} height="96px" /></div>}
        <div className="cb-wb-breakdown-grid">
          {currentContext.categories.map((cat) => (
            <div key={cat.key} className="cb-wb-breakdown-item"><span className="cb-wb-breakdown-name">{tp(CTX_LABEL_KEY[cat.key])}</span><span className="cb-wb-breakdown-val">≈{formatCompactTokens(cat.tokens)} ({cat.pct}%)</span></div>
          ))}
        </div>
      </TelemetryCard>

      <TelemetryCard cardId="context-stats" Icon={ChartBar} title={tp('dshContextStats')}>
        <div className="cb-wb-kpi-grid">
          {kpis.map(([val, key]) => (
            <div key={key} className="cb-wb-kpi-tile"><strong className="cb-wb-kpi-num">{val}</strong><span className="cb-wb-kpi-label">{tp(key)}</span></div>
          ))}
        </div>
        <div className="cb-wb-events-ribbon">{tp('dshEventsRibbon', { inject: stats.injections, compact: stats.compactions, prune: stats.prunes })}</div>
        {stats.topTools.length > 0 && (
          <div className="cb-wb-stack">
            <span className="cb-wb-section-label">{tp('dshTopToolsLabel')}</span>
            <div className="cb-wb-row-wrap">{stats.topTools.map((tool) => <Tag key={tool.name} type="cool-gray" size="sm">{tool.name} · {tool.count}</Tag>)}</div>
          </div>
        )}
      </TelemetryCard>

      <TelemetryCard cardId="token-stats" Icon={Analytics} title={tp('dshTokenStats')} right={<Tag type="teal" size="sm">{tp('dshCacheHit', { pct: tokenStats.cacheHitPct })}</Tag>}>
        <div className="cb-wb-row-between">
          <span className="cb-wb-helper">{tp('dshTotalLabel')}</span>
          <strong className="cb-wb-mono">{formatCompactTokens(tokenStats.totalBilledTokens)} {tp('dshTokensUnit')}</strong>
        </div>
        {charts.tokenDonut.length > 0 && <div className="cb-wb-chart-box"><CarbonDonutBreakdown data={charts.tokenDonut} centerLabel={tp('dshTotalLabel')} height="220px" /></div>}
      </TelemetryCard>

      <TelemetryCard cardId="timing-stats" Icon={Time} title={tp('dshTimingStats')} right={<span className="cb-wb-card-sub">{timingStats.tokensPerSec ? `${timingStats.tokensPerSec} tok/s` : timingStats.activeTimeLabel}</span>}>
        {charts.timingBar.length > 0 && <div className="cb-wb-chart-box"><CarbonSimpleBarChart data={charts.timingBar} horizontal height="185px" /></div>}
      </TelemetryCard>

      <TelemetryCard cardId="context-timeline" Icon={ChartColumn} title={tp('dshTimelineTitle')}>
        <Tabs selectedIndex={timelineMode === 'total' ? 0 : 1} onChange={({ selectedIndex }) => setTimelineMode(selectedIndex === 1 ? 'delta' : 'total')}>
          <TabList aria-label={tp('dshTimelineTitle')} size="sm"><Tab>{tp('dshModeTotal')}</Tab><Tab>{tp('dshModeDelta')}</Tab></TabList>
        </Tabs>
        {timelineBarData.length > 0 && <div className="cb-wb-chart-box"><CarbonSimpleBarChart data={timelineBarData} height="175px" /></div>}
        <div className="cb-wb-step-strip" role="group" aria-label={tp('runsPickerHeading')}>
          {timelineSteps.map((step) => {
            const isActive = step.runId === selectedRun.runId;
            return <Button key={step.runId} kind={isActive ? 'primary' : 'tertiary'} size="sm" aria-pressed={isActive} onClick={() => actions.selectThreadRun(thread.id, step.runId)}>{step.runId}</Button>;
          })}
        </div>
        <Layer withBackground>
          <div className="cb-wb-step-brief">
            <div className="cb-wb-row-between">
              <span className="cb-wb-mono"><strong>{selectedStep.runId}</strong> · {selectedStep.label}</span>
              <span className="cb-wb-card-sub">{formatLocalDateTime(selectedStep.startedAt)}</span>
            </div>
            <div className="cb-wb-row-wrap">
              <Tag type="cool-gray" size="sm">{tp('dshActualPill', { tokens: formatCompactTokens(selectedStep.totalTokens) })}</Tag>
              <Tag type="cool-gray" size="sm">{tp('dshOutputPill', { tokens: formatCompactTokens(selectedStep.outputTokens) })}</Tag>
              <Tag type="teal" size="sm">{tp('dshCachePill', { pct: selectedStep.cacheHitPct })}</Tag>
            </div>
            {briefRows.map(([key, val, mono]) => (
              <div key={key} className="cb-wb-brief-row">
                <span className="cb-wb-brief-key">{tp(key)}</span>
                <span className={mono ? 'cb-wb-brief-val cb-wb-mono' : 'cb-wb-brief-val'}>{val}</span>
              </div>
            ))}
          </div>
        </Layer>
      </TelemetryCard>

      {access.canTalk && selectedRun.status === 'running' && (
        <Tile className="cb-wb-card">
          {selectedRun.deliveryStage === 'reconciling' && (
            <div className="cb-wb-stack">
              <InlineNotification kind="warning" lowContrast hideCloseButton title={tt('reconcileTitle')} subtitle={tt('reconcileHint')} />
              <div className="cb-wb-row-wrap">
                {RECONCILE_ACTIONS.map(([outcome, kind, key]) => (
                  <Button key={outcome} kind={kind} size="sm" onClick={() => actions.reconcileAgentRun(thread.id, selectedRun.runId, outcome)}>{tt(key)}</Button>
                ))}
              </div>
            </div>
          )}
          <Layer withBackground>
            <div className="cb-wb-stack">
              <TextInput
                id={`agent-run-steer-${selectedRun.runId}`} size="sm" labelText={tt('steerTitle')} placeholder={tt('steerPlaceholder')}
                value={steerInput} onChange={(e) => setSteerInput(e.target.value)}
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

      {backendConnected && selectedRun.turnId && selectedRun.attemptId && (
        <ActivityReplay key={selectedRun.attemptId} turnId={selectedRun.turnId} attemptId={selectedRun.attemptId} />
      )}

      <TelemetryCard
        cardId="events"
        title={tt('eventsHeading', { count: selectedRun.events.length > 0 ? selectedRun.events.length : (selectedRun.rawFrames?.length ?? 0) })}
        right={selectedRun.workerId && <span className="cb-wb-card-sub">{selectedRun.workerId} · chk #{selectedRun.lastCheckpointSeq ?? 0}</span>}
      >
        {selectedRun.events.length === 0 ? (
          selectedRun.rawFrames?.length ? (
            <Layer withBackground>
              <Accordion size="sm" align="end">
                {selectedRun.rawFrames.slice(-40).map((frame) => {
                  const parsed = parseHarnessFrame(frame);
                  return (
                    <AccordionItem key={`frame-${frame.frameSeq}`} title={<div className="cb-wb-agent-title"><span className="cb-wb-mono">#{frame.frameSeq} {parsed.type}</span>{frame.createdAt && <Tag type="cool-gray" size="sm">{formatLocalTime(frame.createdAt)}</Tag>}</div>}>
                      <div className="cb-wb-event-detail">{parsed.summary}</div>
                    </AccordionItem>
                  );
                })}
              </Accordion>
            </Layer>
          ) : <p className="cb-wb-helper">{tt('eventsEmpty')}</p>
        ) : (
          <Layer withBackground>
            <Accordion size="sm" align="end">
              {selectedRun.events.map((ev, idx) => {
                const durText = formatEventDuration(ev.durationMs);
                return (
                  <AccordionItem key={ev.id ?? `${ev.time}-${ev.label}-${idx}`} open={idx === selectedRun.events.length - 1} title={<div className="cb-wb-agent-title"><IconIndicator kind={ACTIVITY_STATUS_INDICATOR[resolveEventStatus(ev, selectedRun.status)] ?? 'succeeded'} label={ev.label} /><Tag type={EVENT_KIND_TAG[ev.kind]} size="sm">{tt(EVENT_KIND_LABEL[ev.kind])}{durText ? ` · ${durText}` : ''} · {formatLocalTime(ev.time)}</Tag></div>}>
                    {ev.detail ? <div className="cb-wb-event-detail">{prettifyPlainTextMentions(ev.detail, { mode: 'name-only' })}</div> : <p className="cb-wb-helper">{formatLocalTime(ev.time)}</p>}
                  </AccordionItem>
                );
              })}
            </Accordion>
          </Layer>
        )}
      </TelemetryCard>
    </div>
  );
});

export default AgentRunsSidebar;
