import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  Activity,
  BarChart3,
  ChevronDown,
  Clock,
  Coins,
  Gauge,
  Scissors,
  Sparkles,
} from 'lucide-react';
import { ActivityReplay } from './ActivityReplay';
import { useStudio } from '../../api/studioContext';
import { needsRunFrames } from '../../api/runStream';
import { resolveSelectedRunHelper } from '../../api/studioStore';
import { Avatar } from '../../components/Avatar';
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
  formatVisibleAddress,
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime, formatLocalTime } from '../../lib/localTime';
import type { RunToolEvent, Thread, ThreadRunItem } from '../../types/models';

export interface AgentRunsSidebarProps {
  thread: Thread;
}

function eventKindBadgeClass(kind: RunToolEvent['kind']): string {
  switch (kind) {
    case 'blob':
    case 'response':
      return 'blue';
    case 'mail':
      return 'purple';
    case 'thought':
      return 'warn';
    case 'tool':
      return 'ok';
  }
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
 * Right-sidebar agent status & context inspector modeled after bowenliang123/dsh-context.
 */
export function AgentRunsSidebar({ thread }: AgentRunsSidebarProps) {
  const {
    identities,
    compactedContextByThread,
    selectedRunIdByThread,
    selectThreadRun,
    steerAgentRun,
    cancelAgentRun,
    reconcileAgentRun,
    hydrateRunFrames,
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
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const dropdownRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setSteerInput('');
  }, [selectedRun?.runId, thread.id]);

  useEffect(() => {
    setDropdownOpen(false);
  }, [thread.id]);

  useEffect(() => {
    if (selectedRun && needsRunFrames(selectedRun)) {
      hydrateRunFrames(thread.id, selectedRun.runId);
    }
  }, [hydrateRunFrames, selectedRun, thread.id]);

  useEffect(() => {
    if (!dropdownOpen) return;
    const handleMouseDown = (event: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(event.target as Node)) {
        setDropdownOpen(false);
      }
    };
    const handleKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === 'Escape') {
        setDropdownOpen(false);
      }
    };
    document.addEventListener('mousedown', handleMouseDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handleMouseDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [dropdownOpen]);

  const agentOptions = useMemo(() => {
    const byAgent = new Map<string, ThreadRunItem>();
    for (const run of runs) {
      const existing = byAgent.get(run.agent);
      if (!existing || !(existing.status === 'running' && run.status !== 'running')) {
        byAgent.set(run.agent, run);
      }
    }
    return [...byAgent.values()].reverse();
  }, [runs]);

  const compactedMap = compactedContextByThread[thread.id];
  const snapshot = useMemo(() => {
    if (!selectedRun) return null;
    return computeDshContextSnapshot(thread, selectedRun, identities, compactedMap);
  }, [thread, selectedRun, identities, compactedMap]);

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
      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{tp('runsSidebarTitle')}</span>
          <span className="gl-badge">{tp('runsTotalBadge', { count: 0 })}</span>
        </div>
        <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>{tp('runsEmptyHint')}</div>
      </div>
    );
  }

  const access = getThreadAccess(thread);
  const agentInfo = getIdentity(selectedRun.agent);
  const { currentContext, stats, tokenStats, timingStats, timelineSteps } = snapshot;

  const selectedStep =
    timelineSteps.find((s) => s.runId === selectedRun.runId) ??
    timelineSteps[timelineSteps.length - 1]!;

  // Free unreserved percentage between occupied categories and right-edge reserve bands
  const reserveTotalPct =
    currentContext.autoCompactReservePct + currentContext.outputReservePct;
  const occupiedBarPct = Math.min(100 - reserveTotalPct, currentContext.usedPct);
  const freeBarPct = Math.max(0, 100 - reserveTotalPct - occupiedBarPct);

  // SVG Donut ring geometry (radius 30, circumference ~ 188.496)
  const ringRadius = 30;
  const ringCirc = 2 * Math.PI * ringRadius;
  const totalRing = tokenStats.totalBilledTokens || 1;
  let cumRingLen = 0;

  // Timeline bar scaling
  const maxStepTokens = timelineSteps.reduce(
    (max, s) =>
      Math.max(
        max,
        timelineMode === 'total' ? s.totalTokens : Math.abs(s.deltaTokens),
      ),
    1,
  );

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

  const visibleAgentAddress = formatVisibleAddress(selectedRun.agent);
  const harnessSub = agentInfo
    ? `${agentInfo.harness ?? 'harness'} · ${agentInfo.model ?? 'default'}`
    : visibleAgentAddress;
  const selectedAgentName = agentInfo?.name ?? formatVisibleName(selectedRun.agent);

  return (
    <div className="dsh-stack">
      {/* 1. Run Selector Card */}
      <section className="dsh-card">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <Activity size={13} aria-hidden="true" />
            <span>{tp('runsSidebarTitle')}</span>
          </div>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
            {runningCount > 0 ? (
              <span className="gl-badge warn">
                <span className="gl-spinner" />
                {tp('runsRunningBadge', { count: runningCount })}
              </span>
            ) : (
              <span className="gl-badge blue">{tp('runsTotalBadge', { count: runs.length })}</span>
            )}
            {(selectedRun.status === 'session_lost' ||
              selectedRun.status === 'uncertain' ||
              selectedRun.status === 'expired') && (
              <span className={`gl-badge ${selectedRun.status === 'uncertain' ? 'warn' : 'err'}`}>
                {translateRunStatus(selectedRun.status, tc)}
              </span>
            )}
          </div>
        </div>

        <div className="gl-agent-dropdown" ref={dropdownRef}>
          <button
            type="button"
            className="gl-agent-dropdown-trigger"
            aria-haspopup="listbox"
            aria-expanded={dropdownOpen}
            aria-label={tp('runsPickerHeading')}
            onClick={() => setDropdownOpen((open) => !open)}
          >
            <span className="gl-agent-dropdown-label">
              <Avatar address={selectedRun.agent} size="xs" disablePopover />
              <span className="gl-agent-dropdown-name" title={visibleAgentAddress}>
                {selectedAgentName}
              </span>
            </span>
            <ChevronDown
              size={14}
              className={`gl-agent-dropdown-chevron${dropdownOpen ? ' is-open' : ''}`}
              aria-hidden="true"
            />
          </button>

          {dropdownOpen && (
            <div
              className="gl-agent-dropdown-menu"
              role="listbox"
              aria-label={tp('runsPickerHeading')}
            >
              {agentOptions.map((opt) => {
                const info = getIdentity(opt.agent);
                const optName = info?.name ?? formatVisibleName(opt.agent);
                const visibleOptAddr = formatVisibleAddress(opt.agent);
                const isSelected = opt.agent === selectedRun.agent;
                return (
                  <button
                    key={opt.agent}
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    className={`gl-agent-dropdown-option${isSelected ? ' is-active' : ''}`}
                    onClick={() => {
                      selectThreadRun(thread.id, opt.runId);
                      setDropdownOpen(false);
                    }}
                  >
                    <Avatar address={opt.agent} size="xs" disablePopover />
                    <span className="gl-agent-dropdown-name" title={visibleOptAddr}>
                      {optName}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </section>

      {/* 2. Current Context (dsh-context 7-category bar + hatched reserves) */}
      <section className="dsh-card" data-dsh-card="current-context">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <Gauge size={13} aria-hidden="true" />
            <span>{tp('dshCurrentContext')}</span>
            {currentContext.isCompacted && (
              <span className="gl-badge blue">{tp('harnessCompactedBadge')}</span>
            )}
          </div>
          <span className="dsh-card-sub mono" title={harnessSub}>
            {harnessSub}
          </span>
        </div>

        <div className="dsh-hero-row">
          <div className="dsh-hero-val">
            <strong className="mono">{formatCompactTokens(currentContext.usedTokens)}</strong>
            <span className="dsh-hero-limit mono">
              / {formatCompactTokens(currentContext.limitTokens)} {tp('dshTokensUnit')}
            </span>
          </div>
          <div className="dsh-hero-pct">
            <strong className="mono">{currentContext.usedPct}%</strong>
            <span>{tp('dshOfContextUsed')}</span>
          </div>
        </div>

        <div className="dsh-comp-bar" aria-label={tp('dshCurrentContext')}>
          {currentContext.categories.map((cat) => {
            const segWidth =
              currentContext.usedTokens > 0
                ? (cat.tokens / currentContext.usedTokens) * occupiedBarPct
                : 0;
            if (segWidth <= 0) return null;
            return (
              <span
                key={cat.key}
                className="dsh-comp-seg"
                style={{ width: `${segWidth}%`, background: cat.color }}
                title={`${tp(CATEGORY_LABEL_KEY[cat.key])}: ≈${formatCompactTokens(cat.tokens)} (${cat.pct}%)`}
              />
            );
          })}
          {freeBarPct > 0 && <span className="dsh-comp-free" style={{ width: `${freeBarPct}%` }} />}
          <span
            className="dsh-comp-reserve-compact"
            style={{ width: `${currentContext.autoCompactReservePct}%` }}
            title={`${tp('dshReserveCompact')} (${currentContext.autoCompactReservePct}%)`}
          />
          <span
            className="dsh-comp-reserve-output"
            style={{ width: `${currentContext.outputReservePct}%` }}
            title={`${tp('dshReserveOutput')} (${currentContext.outputReservePct}%)`}
          />
        </div>

        <div className="dsh-legend-grid">
          {currentContext.categories.map((cat) => (
            <div key={cat.key} className="dsh-legend-item">
              <span className="dsh-dot" style={{ background: cat.color }} />
              <span className="dsh-legend-name">{tp(CATEGORY_LABEL_KEY[cat.key])}</span>
              <span className="dsh-legend-val mono">
                ≈{formatCompactTokens(cat.tokens)} {cat.pct}%
              </span>
            </div>
          ))}
        </div>
      </section>

      {/* 3. Context Stats */}
      <section className="dsh-card" data-dsh-card="context-stats">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <BarChart3 size={13} aria-hidden="true" />
            <span>{tp('dshContextStats')}</span>
          </div>
        </div>

        <div className="dsh-stat-grid">
          <div className="dsh-stat-tile">
            <strong className="mono">{stats.turns}</strong>
            <span>{tp('dshTurnsLabel')}</span>
          </div>
          <div className="dsh-stat-tile">
            <strong className="mono">{stats.steps}</strong>
            <span>{tp('dshStepsLabel')}</span>
          </div>
          <div className="dsh-stat-tile">
            <strong className="mono">{stats.toolCalls}</strong>
            <span>{tp('dshToolsLabel')}</span>
          </div>
          <div className="dsh-stat-tile">
            <strong className="mono">{formatUsd(stats.costUsd)}</strong>
            <span>{tp('dshCostLabel')}</span>
          </div>
        </div>

        <div className="dsh-events-strip mono">
          <span>
            <i className="dsh-dot" style={{ background: '#a855f7' }} />
            {tp('dshEventsRibbon', {
              inject: stats.injections,
              compact: stats.compactions,
              prune: stats.prunes,
            })}
          </span>
        </div>

        {stats.topTools.length > 0 && (
          <div className="dsh-top-tools">
            <div className="dsh-sub-label">{tp('dshTopToolsLabel')}</div>
            <div className="dsh-tool-chips">
              {stats.topTools.map((tool) => (
                <span key={tool.name} className="dsh-tool-chip mono">
                  <span className="dsh-dot" style={{ background: tool.color }} />
                  <span>{tool.name}</span>
                  <strong>{tool.count}</strong>
                </span>
              ))}
            </div>
          </div>
        )}
      </section>

      {/* 4. Token Stats (SVG Donut + Cache Hit) */}
      <section className="dsh-card" data-dsh-card="token-stats">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <Coins size={13} aria-hidden="true" />
            <span>{tp('dshTokenStats')}</span>
          </div>
          <span className="gl-badge ok mono">
            {tp('dshCacheHit', { pct: tokenStats.cacheHitPct })}
          </span>
        </div>

        <div className="dsh-donut-layout">
          <svg
            className="dsh-donut-svg"
            viewBox="0 0 80 80"
            width="76"
            height="76"
            role="img"
            aria-label={tp('dshTokenStats')}
          >
            <circle
              cx="40"
              cy="40"
              r={ringRadius}
              fill="none"
              stroke="var(--bg-muted)"
              strokeWidth="10"
            />
            {tokenStats.ringParts.map((part) => {
              const segLen = (part.tokens / totalRing) * ringCirc;
              const offset = -cumRingLen;
              cumRingLen += segLen;
              if (segLen <= 0.2) return null;
              return (
                <circle
                  key={part.key}
                  cx="40"
                  cy="40"
                  r={ringRadius}
                  fill="none"
                  stroke={part.color}
                  strokeWidth="10"
                  strokeDasharray={`${segLen} ${ringCirc}`}
                  strokeDashoffset={offset}
                  transform="rotate(-90 40 40)"
                />
              );
            })}
            <text
              x="40"
              y="38"
              textAnchor="middle"
              className="dsh-donut-total mono"
            >
              {formatCompactTokens(tokenStats.totalBilledTokens)}
            </text>
            <text x="40" y="50" textAnchor="middle" className="dsh-donut-sub">
              {tp('dshTotalLabel')}
            </text>
          </svg>

          <div className="dsh-donut-legend">
            {tokenStats.ringParts.slice(0, 6).map((part) => (
              <div key={part.key} className="dsh-legend-item">
                <span className="dsh-dot" style={{ background: part.color }} />
                <span className="dsh-legend-name">{tp(RING_LABEL_KEY[part.key])}</span>
                <span className="dsh-legend-val mono">{part.pct}%</span>
              </div>
            ))}
          </div>
        </div>
      </section>

      {/* 5. Timing Stats (Activity Ribbon + TPS) */}
      <section className="dsh-card" data-dsh-card="timing-stats">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <Clock size={13} aria-hidden="true" />
            <span>{tp('dshTimingStats')}</span>
          </div>
          <span className="dsh-card-sub mono">
            {timingStats.tokensPerSec
              ? `${timingStats.tokensPerSec} tok/s`
              : timingStats.activeTimeLabel}
          </span>
        </div>

        <div className="dsh-timing-ribbon" aria-label={tp('dshTimingStats')}>
          {timingStats.segments.map((seg) =>
            seg.pct > 0 ? (
              <span
                key={seg.key}
                style={{ width: `${seg.pct}%`, background: seg.color }}
                title={`${tp(TIMING_LABEL_KEY[seg.key])}: ${seg.pct}%`}
              />
            ) : null,
          )}
        </div>

        <div className="dsh-legend-grid">
          {timingStats.segments.map((seg) => (
            <div key={seg.key} className="dsh-legend-item">
              <span className="dsh-dot" style={{ background: seg.color }} />
              <span className="dsh-legend-name">{tp(TIMING_LABEL_KEY[seg.key])}</span>
              <span className="dsh-legend-val mono">{seg.pct}%</span>
            </div>
          ))}
        </div>
      </section>

      {/* 6. Context Timeline + Step Brief (Total / Delta) */}
      <section className="dsh-card" data-dsh-card="context-timeline">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <Sparkles size={13} aria-hidden="true" />
            <span>{tp('dshTimelineTitle')}</span>
          </div>
          <div className="dsh-seg-group" role="group" aria-label={tp('dshTimelineTitle')}>
            <button
              type="button"
              className={`dsh-seg-btn${timelineMode === 'total' ? ' is-active' : ''}`}
              aria-pressed={timelineMode === 'total'}
              onClick={() => setTimelineMode('total')}
            >
              {tp('dshModeTotal')}
            </button>
            <button
              type="button"
              className={`dsh-seg-btn${timelineMode === 'delta' ? ' is-active' : ''}`}
              aria-pressed={timelineMode === 'delta'}
              onClick={() => setTimelineMode('delta')}
            >
              {tp('dshModeDelta')}
            </button>
          </div>
        </div>

        <div className="dsh-timeline-chart">
          {timelineSteps.map((step) => {
            const rawVal =
              timelineMode === 'total' ? step.totalTokens : Math.abs(step.deltaTokens);
            const heightPct = Math.max(18, Math.round((rawVal / maxStepTokens) * 100));
            const isActive = step.runId === selectedRun.runId;
            const isNegativeDelta = timelineMode === 'delta' && step.deltaTokens < 0;
            return (
              <button
                key={step.runId}
                type="button"
                className={`dsh-bar-col${isActive ? ' is-active' : ''}`}
                aria-pressed={isActive}
                title={`${step.runId} (${step.label}) · ${
                  timelineMode === 'total'
                    ? formatCompactTokens(step.totalTokens)
                    : `${step.deltaTokens >= 0 ? '+' : '-'}${formatCompactTokens(
                        Math.abs(step.deltaTokens),
                      )}`
                }`}
                onClick={() => selectThreadRun(thread.id, step.runId)}
              >
                <span className="dsh-bar-marker">
                  {step.isCompacted ? (
                    <Scissors size={10} aria-hidden="true" />
                  ) : step.isRunning ? (
                    <span className="gl-spinner" />
                  ) : null}
                </span>
                <span className="dsh-bar-track">
                  <span
                    className={`dsh-bar-stack${isNegativeDelta ? ' is-neg' : ''}`}
                    style={{ height: `${heightPct}%` }}
                  >
                    {isNegativeDelta ? (
                      <span
                        className="dsh-bar-seg"
                        style={{ flex: 1, background: '#10b981' }}
                      />
                    ) : (
                      step.categories.map((c) =>
                        c.tokens > 0 ? (
                          <span
                            key={c.key}
                            className="dsh-bar-seg"
                            style={{ flexGrow: c.tokens, background: c.color }}
                          />
                        ) : null,
                      )
                    )}
                  </span>
                </span>
                <span className="dsh-bar-label mono">{step.runId}</span>
              </button>
            );
          })}
        </div>

        <div className="dsh-step-brief">
          <div className="dsh-step-brief-head">
            <span className="mono">
              <strong>{selectedStep.runId}</strong> · {selectedStep.label}
            </span>
            <span className="mono" style={{ color: 'var(--text-muted)' }}>
              {formatLocalDateTime(selectedStep.startedAt)}
            </span>
          </div>

          <div className="dsh-brief-pills">
            <span className="dsh-brief-pill mono">
              {tp('dshActualPill', { tokens: formatCompactTokens(selectedStep.totalTokens) })}
            </span>
            <span className="dsh-brief-pill mono">
              {tp('dshOutputPill', { tokens: formatCompactTokens(selectedStep.outputTokens) })}
            </span>
            <span className="dsh-brief-pill mono">
              {tp('dshCachePill', { pct: selectedStep.cacheHitPct })}
            </span>
          </div>

          <div className="dsh-brief-row">
            <span className="dsh-brief-tag">{tp('dshBriefUser')}</span>
            <span className="dsh-brief-text">{selectedStep.userBrief}</span>
          </div>
          <div className="dsh-brief-row">
            <span className="dsh-brief-tag">{tp('dshBriefIn')}</span>
            <span className="dsh-brief-text mono">{selectedStep.inBrief}</span>
          </div>
          <div className="dsh-brief-row">
            <span className="dsh-brief-tag">{tp('dshBriefResponse')}</span>
            <span className="dsh-brief-text">{selectedStep.responseBrief}</span>
          </div>
        </div>
      </section>

      {/* 7. Live Steer, Reconcile & Cancel (only when running & canTalk) */}
      {access.canTalk && selectedRun.status === 'running' && (
        <section className="dsh-card">
          {selectedRun.deliveryStage === 'reconciling' && (
            <div
              className="gl-run-reconcile-box"
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
                marginBottom: 10,
                paddingBottom: 10,
                borderBottom: '1px solid var(--border-subtle)',
              }}
            >
              <strong style={{ fontSize: 12 }}>{tt('reconcileTitle')}</strong>
              <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                {tt('reconcileHint')}
              </span>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                <button
                  type="button"
                  className="btn-sm btn-confirm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'completed')}
                >
                  {tt('reconcileCompleted')}
                </button>
                <button
                  type="button"
                  className="btn-sm btn-danger"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'failed')}
                >
                  {tt('reconcileFailed')}
                </button>
                <button
                  type="button"
                  className="btn-sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'cancelled')}
                >
                  {tt('reconcileCancelled')}
                </button>
                <button
                  type="button"
                  className="btn-sm"
                  onClick={() => reconcileAgentRun(thread.id, selectedRun.runId, 'uncertain')}
                >
                  {tt('reconcileUncertain')}
                </button>
              </div>
            </div>
          )}
          <div className="gl-run-steer-box" style={{ border: 0, padding: 0, background: 'transparent' }}>
            <strong style={{ fontSize: 12 }}>{tt('steerTitle')}</strong>
            <input
              type="text"
              className="gl-run-steer-input"
              value={steerInput}
              onChange={(e) => setSteerInput(e.target.value)}
              onKeyDown={handleSteerKeyDown}
              style={{ padding: '5px 8px', fontSize: 12 }}
              placeholder={tt('steerPlaceholder')}
            />
            <div className="gl-run-steer-actions">
              <button
                type="button"
                className="btn-sm btn-confirm"
                style={{ flex: 1 }}
                disabled={!steerInput.trim()}
                onClick={handleSendSteer}
              >
                {tt('steerSubmit')}
              </button>
              <button
                type="button"
                className="btn-sm btn-danger"
                onClick={() => cancelAgentRun(thread.id, selectedRun.runId)}
              >
                {tt('cancelRun')}
              </button>
            </div>
          </div>
        </section>
      )}

      {backendConnected && selectedRun.turnId && selectedRun.attemptId && (
        <ActivityReplay
          key={selectedRun.attemptId}
          turnId={selectedRun.turnId}
          attemptId={selectedRun.attemptId}
        />
      )}

      {/* 8. Context & Tool Events / Live Harness Frames */}
      <section className="dsh-card" data-dsh-card="events">
        <div className="dsh-card-head">
          <div className="dsh-card-title">
            <span>
              {tt('eventsHeading', {
                count:
                  selectedRun.events.length > 0
                    ? selectedRun.events.length
                    : (selectedRun.rawFrames?.length ?? 0),
              })}
            </span>
          </div>
          {selectedRun.workerId && (
            <span className="dsh-card-sub mono">
              {selectedRun.workerId} · chk #{selectedRun.lastCheckpointSeq ?? 0}
            </span>
          )}
        </div>
        {selectedRun.events.length === 0 ? (
          selectedRun.rawFrames && selectedRun.rawFrames.length > 0 ? (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0 }}>
              {selectedRun.rawFrames.slice(-40).map((frame) => {
                const parsed = parseHarnessFrame(frame);
                return (
                  <div key={`frame-${frame.frameSeq}`} className="tool-item">
                    <div
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 6,
                        flexWrap: 'wrap',
                        minWidth: 0,
                      }}
                    >
                      <strong className="mono" style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
                        #{frame.frameSeq} {parsed.type}
                      </strong>
                      {frame.createdAt && (
                        <span className="gl-badge neutral mono" style={{ flexShrink: 0 }}>
                          {formatLocalTime(frame.createdAt)}
                        </span>
                      )}
                    </div>
                    <div className="mono" style={{ color: 'var(--text-secondary)' }}>
                      {parsed.summary}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>{tt('eventsEmpty')}</div>
          )
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0 }}>
            {selectedRun.events.map((ev, idx) => {
              const evStatus = resolveEventStatus(ev, selectedRun.status);
              const durText = formatEventDuration(ev.durationMs);
              return (
                <div key={ev.id ?? `${ev.time}-${ev.label}-${idx}`} className="tool-item">
                  <div
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 6,
                      flexWrap: 'wrap',
                      minWidth: 0,
                    }}
                  >
                    <strong className="mono" style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
                      {evStatus === 'running' ? '● ' : evStatus === 'error' ? '✕ ' : '✓ '}
                      {ev.label}
                    </strong>
                    <span
                      className={`gl-badge ${eventKindBadgeClass(ev.kind)}`}
                      style={{ flexShrink: 0 }}
                    >
                      {translateEventKind(ev.kind)}
                      {durText ? ` · ${durText}` : ''} &middot; {formatLocalTime(ev.time)}
                    </span>
                  </div>
                  {ev.detail && (
                    <div className="mono" style={{ color: 'var(--text-secondary)' }}>
                      {prettifyPlainTextMentions(ev.detail, { mode: 'name-only' })}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}

export default AgentRunsSidebar;
