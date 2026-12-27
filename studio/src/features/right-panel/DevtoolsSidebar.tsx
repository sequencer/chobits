import {
  memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type ComponentProps, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type ReactNode,
} from 'react';
import {
  Breadcrumb, BreadcrumbItem, Button, Checkbox, CodeSnippet, InlineNotification,
  Layer, Popover, PopoverContent, Search,
  Table, TableBody, TableCell, TableHead, TableHeader, TableRow, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { matchesThreadIdentity } from '../../types/models';
import { FastIconButton as IconButton, FastTabs, FastTag as Tag } from '../../components/FastCarbon';
import {
  CenterCircle, Checkmark, ChevronDown, ChevronRight, Close, Code, Copy, Debug,
  Filter, Pause, Play, Renew, TrashCan,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import '../../lib/carbonSetup';
import '../../styles/carbon-breadcrumb.scss';
import '../../styles/carbon-code-snippet.scss';
import '../../styles/carbon-data-table.scss';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-popover.scss';
import '../../styles/carbon-tabs.scss';

import {
  clearDevtoolsCapture, setDevtoolsCapturePaused, useDevtoolsCapture, type DevtoolsNetworkEntry,
} from '../../api/devtoolsRecorder';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { needsRunFrames } from '../../api/runStream';
import { useTransientValue } from '../../lib/useTimers';
import { CarbonStackedBarChart } from '../../components/CarbonCharts';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  buildChatNodeRows, buildProfilerSnapshot, buildRunMeta, buildSessionLogRows,
  filterInspectorRows, formatProfilerMs, resolvePickedRowKey, suggestInspectorTypes,
  type DevtoolsChatTarget, type InspectorObjectRef, type InspectorPresentation,
  type InspectorRowRecord, type ProfilerTurn,
} from '../../lib/devtools';
import { formatCompactTokens, formatUsd } from '../../lib/harnessTelemetry';
import { stripAddressUuids } from '../../lib/identityPrettifier';
import { formatLocalDateTime, isIsoTimestampString } from '../../lib/localTime';
import { PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import type { Thread, ThreadRunItem } from '../../types/models';
import './workbench.scss';

type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];
export interface DevtoolsSidebarProps {
  thread: Thread; detailHeight: number; onDetailHeightChange: (next: number) => void;
}
const DEVTOOLS_TABS = ['session-log', 'profiler', 'network'] as const;
type DevtoolsTab = (typeof DEVTOOLS_TABS)[number];
const NETWORK_FILTERS = ['all', 'fetch', 'sse', 'state'] as const;
type NetworkSubFilter = (typeof NETWORK_FILTERS)[number];
interface PickHighlightRect { top: number; left: number; width: number; height: number; }
interface ObjectBreadcrumb { label: string; rowKey?: string; data: unknown; }

const PROFILER_INDICATOR_MAP: Record<ProfilerTurn['status'], IconIndicatorKind> = {
  ok: 'succeeded', running: 'in-progress', error: 'failed', aborted: 'caution-major',
};
const rectStyle = (r: PickHighlightRect): CSSProperties => ({
  top: `${r.top}px`, left: `${r.left}px`, width: `${r.width}px`, height: `${r.height}px`,
});
const onActivateKey = (e: ReactKeyboardEvent, fn: () => void) => {
  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); fn(); }
};

function formatInspectString(val: string): string {
  const cleaned = stripAddressUuids(val);
  return isIsoTimestampString(cleaned) ? formatLocalDateTime(cleaned) : cleaned;
}

function safeJsonStringify(value: unknown): string {
  const seen = new WeakSet<object>();
  try {
    return JSON.stringify(value, (_k, val: unknown) => {
      if (typeof val === 'string') return formatInspectString(val);
      if (typeof val === 'bigint') return `${val.toString()}n`;
      if (typeof val === 'object' && val !== null) {
        if (seen.has(val)) return '[Circular]';
        seen.add(val);
      }
      return val;
    }, 2);
  } catch { return formatInspectString(String(value)); }
}

const JsonNodeView = memo(function JsonNodeView({ name, value, depth = 0 }: { name?: string; value: unknown; depth?: number }) {
  const [collapsed, setCollapsed] = useState(depth >= 2);
  if (value === null || typeof value !== 'object') {
    const valStr = typeof value === 'string' ? JSON.stringify(formatInspectString(value))
      : typeof value === 'bigint' ? `${value.toString()}n` : String(value);
    const valCls = value === null || value === undefined ? 'is-muted'
      : typeof value === 'number' || typeof value === 'bigint' ? 'is-num'
      : typeof value === 'boolean' ? 'is-bool' : 'is-str';
    return (
      <div className="cb-dt-tree-leaf" style={{ paddingLeft: `${depth * 14}px` }}>
        {name !== undefined && <span className="cb-dt-tree-key">{name}: </span>}
        <span className={`cb-dt-tree-val ${valCls}`}>{valStr}</span>
      </div>
    );
  }
  const isArr = Array.isArray(value);
  const entries = isArr ? value.map((item, idx) => [String(idx), item] as const) : Object.entries(value as Record<string, unknown>);
  return (
    <div className="cb-dt-tree-branch">
      <button type="button" className="cb-dt-tree-toggle" style={{ paddingLeft: `${depth * 14}px` }} aria-expanded={!collapsed} onClick={() => setCollapsed((c) => !c)}>
        {collapsed ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}
        {name !== undefined && <span className="cb-dt-tree-key">{name}: </span>}
        <span className="cb-dt-tree-meta">{isArr ? `Array(${entries.length})` : `{${entries.length}}`}</span>
      </button>
      {!collapsed && (entries.length === 0 ? (
        <div className="cb-dt-tree-leaf is-muted" style={{ paddingLeft: `${(depth + 1) * 14}px` }}>{isArr ? '[]' : '{}'}</div>
      ) : entries.map(([k, v]) => <JsonNodeView key={k} name={k} value={v} depth={depth + 1} />))}
    </div>
  );
});

function DevtoolsDetailPane({
  height, onHeightChange, resizeAriaLabel, testId, headerLeft, headerActions, subHeader, children,
}: {
  height: number; onHeightChange: (next: number) => void; resizeAriaLabel: string;
  testId?: string; headerLeft: ReactNode; headerActions: ReactNode; subHeader?: ReactNode; children: ReactNode;
}) {
  const b = PANEL_SIZE_BOUNDS.devtoolsDetailHeight;
  return (
    <div className="cb-dt-detail" style={{ height: `${height}px` }} data-testid={testId}>
      <PanelResizeHandle orientation="horizontal" edge="top" value={height} min={b.min} max={b.max} defaultValue={b.defaultValue} ariaLabel={resizeAriaLabel} onChange={onHeightChange} />
      <div className="cb-dt-detail-head">{headerLeft}<div className="cb-wb-inline-group">{headerActions}</div></div>
      {subHeader}
      <div className="cb-dt-detail-scroll">{children}</div>
    </div>
  );
}

/** Developer Tools & 100% real Runtime Profiler in the right sidebar workbench. */
export const DevtoolsSidebar = memo(function DevtoolsSidebar({ thread, detailHeight, onDetailHeightChange }: DevtoolsSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const {
    theme, viewer, peeringEnabled, backendConnected, identities, executionHolds,
    workerResources, threadFilesCount, threadGitBranch,
  } = useStudioSelector((s) => ({
    theme: s.theme, viewer: s.viewer, peeringEnabled: s.peeringEnabled, backendConnected: s.backendConnected,
    identities: s.identities, executionHolds: s.executionHolds, workerResources: s.workerResources,
    threadFilesCount: (s.filesByThread[thread.id] ?? []).length,
    threadGitBranch: (() => {
      const repo = s.gitByThread[thread.id];
      if (!repo) return null;
      if (repo.isGitRepo && repo.branch) return repo.branch;
      return repo.repos?.[0]?.branch || null;
    })(),
  }), shallowEqual);
  const { hydrateRunFrames, openThread } = useStudioActions();

  const [activeTab, setActiveTab] = useState<DevtoolsTab>('session-log');
  const [presentation, setPresentation] = useState<InspectorPresentation>('session-log');
  const [typeFilter, setTypeFilter] = useState('');
  const [filterDraft, setFilterDraft] = useState('');
  const [filterPopoverOpen, setFilterPopoverOpen] = useState(false);
  const [disclosures, setDisclosures] = useState<Record<string, boolean>>({});
  const [selectedRowKey, setSelectedRowKey] = useState<string | null>(null);
  const [breadcrumbs, setBreadcrumbs] = useState<ObjectBreadcrumb[]>([]);
  const [rawJsonMode, setRawJsonMode] = useState(false);
  const [followLatest, setFollowLatest] = useState(true);
  const [picking, setPicking] = useState(false);
  const [pickNotice, setPickNotice] = useState<string | null>(null);
  const [pickRect, setPickRect] = useState<PickHighlightRect | null>(null);
  const [revealRect, triggerRevealRect] = useTransientValue<PickHighlightRect>(900);
  const [copiedId, triggerCopiedId] = useTransientValue<string>(1400);
  const { chatRootRef, scrollContainerRef, centerContainerRef } = useStudioDom();

  const [turnOpenMap, setTurnOpenMap] = useState<Record<number, boolean>>({});
  const [showContextDelta, setShowContextDelta] = useState(false);
  const [showEventRows, setShowEventRows] = useState(false);
  const [profilerChartMetric, setProfilerChartMetric] = useState<'latency' | 'tokens'>('latency');

  const capture = useDevtoolsCapture();
  const [networkFilter, setNetworkFilter] = useState<NetworkSubFilter>('all');
  const [networkQuery, setNetworkQuery] = useState('');
  const [selectedNetId, setSelectedNetId] = useState<number | null>(null);
  const tableScrollerRef = useRef<HTMLDivElement | null>(null);

  const threadRuns = useMemo(() => thread.items.filter((it): it is ThreadRunItem => it.type === 'run'), [thread.items]);
  const latestTraceRun = threadRuns.find((r) => r.status === 'running') ?? threadRuns[threadRuns.length - 1] ?? null;

  useEffect(() => {
    if (!backendConnected) return;
    for (const run of threadRuns) if (needsRunFrames(run)) hydrateRunFrames(thread.id, run.runId);
  }, [backendConnected, hydrateRunFrames, thread.id, threadRuns]);

  const rawRows = useMemo(
    () => (presentation === 'session-log' ? buildSessionLogRows(thread, executionHolds) : buildChatNodeRows(thread, executionHolds)),
    [presentation, thread, executionHolds],
  );
  const rawByKey = useMemo(() => new Map(rawRows.map((r) => [r.key, r])), [rawRows]);
  const filteredResult = useMemo(() => filterInspectorRows(rawRows, typeFilter), [rawRows, typeFilter]);
  const typeSuggestions = useMemo(() => suggestInspectorTypes(rawRows, filterDraft), [rawRows, filterDraft]);

  const displayedRows = useMemo(() => {
    const items = filteredResult.visibleRows;
    const byKey = new Map(items.map((item) => [item.row.key, item.row]));
    const filterActive = Boolean(typeFilter.trim());
    const isExpanded = (row: InspectorRowRecord): boolean => {
      const manual = disclosures[row.key];
      return manual !== undefined ? !manual : (filterActive && row.hasChildren) || !row.defaultCollapsed;
    };
    const hiddenByAncestor = (row: InspectorRowRecord): boolean => {
      let pKey = row.parentKey;
      while (pKey) {
        const parentRow = byKey.get(pKey);
        if (!parentRow) break;
        if (!isExpanded(parentRow)) return true;
        pKey = parentRow.parentKey;
      }
      return false;
    };
    return items.filter(({ row }) => !hiddenByAncestor(row)).map((entry) => ({ ...entry, expanded: isExpanded(entry.row) }));
  }, [filteredResult.visibleRows, disclosures, typeFilter]);

  const selectedRow = selectedRowKey ? (rawByKey.get(selectedRowKey) ?? null) : null;

  useEffect(() => {
    if (!followLatest || activeTab !== 'session-log') return;
    if (tableScrollerRef.current) tableScrollerRef.current.scrollTop = tableScrollerRef.current.scrollHeight;
  }, [followLatest, displayedRows.length, activeTab]);

  const revealTargetInChat = useCallback((target: DevtoolsChatTarget | undefined) => {
    if (!target) return;
    const root = chatRootRef.current;
    if (!root) return;
    const sel = target.runId ? `[data-devtools-run-id="${CSS.escape(target.runId)}"]`
      : target.holdId ? `[data-execution-hold-id="${CSS.escape(target.holdId)}"]`
      : target.eventId ? `[data-devtools-event-id="${CSS.escape(target.eventId)}"]`
      : target.postSeq !== undefined ? `[data-post-seq="${target.postSeq}"]` : null;
    const el = sel ? root.querySelector<HTMLElement>(sel) : null;
    if (!el) { if (target.postSeq !== undefined) openThread(thread.id, target.postSeq); return; }
    const reduced = typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    el.scrollIntoView({ block: 'center', behavior: reduced ? 'auto' : 'smooth' });
    const box = el.getBoundingClientRect();
    if (box.width > 0 && box.height > 0) {
      triggerRevealRect({ top: box.top, left: box.left, width: box.width, height: box.height });
    }
  }, [chatRootRef, openThread, thread.id, triggerRevealRect]);

  const selectAndExpandAncestors = useCallback((rowKey: string, alsoRevealChat: boolean) => {
    const targetRow = rawByKey.get(rowKey);
    if (!targetRow) return;
    setDisclosures((prev) => {
      const next = { ...prev };
      let pKey = targetRow.parentKey;
      while (pKey) { next[pKey] = false; pKey = rawByKey.get(pKey)?.parentKey ?? null; }
      return next;
    });
    setSelectedRowKey(rowKey);
    setBreadcrumbs([{ label: `${targetRow.type} (${targetRow.indexLabel})`, rowKey: targetRow.key, data: targetRow.value }]);
    setFollowLatest(false);
    if (alsoRevealChat) revealTargetInChat(targetRow.chatTarget);
  }, [rawByKey, revealTargetInChat]);

  useEffect(() => {
    if (!picking) return;
    const extractTargetFromPoint = (clientX: number, clientY: number): { el: HTMLElement; target: DevtoolsChatTarget } | null => {
      const chatRoot = chatRootRef.current;
      if (!chatRoot) return null;
      for (const node of document.elementsFromPoint(clientX, clientY)) {
        if (!(node instanceof HTMLElement) || !chatRoot.contains(node)) continue;
        const runEl = node.closest<HTMLElement>('[data-devtools-run-id]');
        if (runEl?.dataset.devtoolsRunId && chatRoot.contains(runEl)) return { el: runEl, target: { runId: runEl.dataset.devtoolsRunId } };
        const holdEl = node.closest<HTMLElement>('[data-execution-hold-id]');
        if (holdEl?.dataset.executionHoldId && chatRoot.contains(holdEl)) return { el: holdEl, target: { holdId: holdEl.dataset.executionHoldId } };
        const evEl = node.closest<HTMLElement>('[data-devtools-event-id]');
        if (evEl?.dataset.devtoolsEventId && chatRoot.contains(evEl)) return { el: evEl, target: { eventId: evEl.dataset.devtoolsEventId } };
        const postEl = node.closest<HTMLElement>('[data-post-seq]');
        if (postEl?.dataset.postSeq && chatRoot.contains(postEl)) {
          const seq = Number.parseInt(postEl.dataset.postSeq, 10);
          if (Number.isFinite(seq)) return { el: postEl, target: { postSeq: seq } };
        }
      }
      return null;
    };
    const handleMove = (e: MouseEvent) => {
      const hit = extractTargetFromPoint(e.clientX, e.clientY);
      if (!hit) return setPickRect(null);
      const r = hit.el.getBoundingClientRect();
      setPickRect({ top: r.top, left: r.left, width: r.width, height: r.height });
    };
    const handleClick = (e: MouseEvent) => {
      const hit = extractTargetFromPoint(e.clientX, e.clientY);
      if (!hit) return;
      e.preventDefault(); e.stopPropagation();
      const matchedKey = resolvePickedRowKey(rawRows, hit.target);
      if (!matchedKey) return setPickNotice(t('dtPickerNoMatch'));
      setPicking(false); setPickNotice(null); setPickRect(null);
      selectAndExpandAncestors(matchedKey, false);
      window.requestAnimationFrame(() => {
        tableScrollerRef.current?.querySelector<HTMLElement>(`[data-inspector-key="${CSS.escape(matchedKey)}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' });
      });
    };
    const handleWheel = (e: WheelEvent) => {
      const scroller = scrollContainerRef.current;
      if (scroller && e.target instanceof HTMLElement && e.target.closest('.cb-dt-pick-mask')) scroller.scrollTop += e.deltaY;
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') { setPicking(false); setPickNotice(null); setPickRect(null); }
    };
    document.addEventListener('mousemove', handleMove, true);
    document.addEventListener('click', handleClick, true);
    document.addEventListener('wheel', handleWheel, { passive: true });
    document.addEventListener('keydown', handleKeyDown, true);
    return () => {
      document.removeEventListener('mousemove', handleMove, true);
      document.removeEventListener('click', handleClick, true);
      document.removeEventListener('wheel', handleWheel);
      document.removeEventListener('keydown', handleKeyDown, true);
    };
  }, [chatRootRef, picking, rawRows, scrollContainerRef, selectAndExpandAncestors, t]);

  const profiler = useMemo(
    () => buildProfilerSnapshot(thread, identities, executionHolds),
    [thread, identities, executionHolds],
  );
  const effectiveChartMetric: 'latency' | 'tokens' = profiler.tokens.hasUsage ? profilerChartMetric : 'latency';

  const profilerChartData = useMemo(() => {
    const out: { group: string; key: string; value: number }[] = [];
    for (const turn of profiler.turns) {
      const key = `T${turn.turnSeq}`;
      if (effectiveChartMetric === 'latency') {
        const wall = turn.steps.reduce((a, s) => a + (s.wallMs ?? 0), 0);
        const tool = turn.steps.reduce((a, s) => a + (s.measuredToolMs ?? 0), 0);
        if (wall <= 0 && tool <= 0) continue;
        if (tool > 0) {
          const nonTool = Math.max(0, wall - tool);
          out.push(
            { group: t('dtWallTimeLabel'), key, value: nonTool },
            { group: t('dtToolWallLabel'), key, value: tool },
          );
        } else {
          out.push({ group: t('dtWallTimeLabel'), key, value: wall });
        }
      } else {
        const inp = turn.steps.reduce((a, s) => a + (s.inputTokens ?? 0), 0);
        const cache = turn.steps.reduce((a, s) => a + (s.cachedTokens ?? 0), 0);
        const outTok = turn.steps.reduce((a, s) => a + (s.outputTokens ?? 0), 0);
        if (inp + cache + outTok <= 0) continue;
        out.push(
          { group: t('dtInputLabel'), key, value: inp },
          { group: t('dtCacheReadLabel'), key, value: cache },
          { group: t('dtOutputLabel'), key, value: outTok },
        );
      }
    }
    return out;
  }, [profiler.turns, effectiveChartMetric, t]);

  const networkEntries: DevtoolsNetworkEntry[] = useMemo(() => {
    const needle = networkQuery.trim().toLowerCase();
    return capture.entries.filter((item) => {
      if ((networkFilter === 'fetch' && item.kind !== 'fetch') || (networkFilter === 'sse' && item.kind !== 'sse')) return false;
      if (!needle) return true;
      return item.methodOrEvent.toLowerCase().includes(needle) || item.urlOrChannel.toLowerCase().includes(needle) || item.statusLabel.toLowerCase().includes(needle);
    });
  }, [capture.entries, networkFilter, networkQuery]);

  const selectedNetworkEntry = useMemo(
    () => networkEntries.find((e) => e.id === selectedNetId) ?? null,
    [networkEntries, selectedNetId],
  );

  const hostStatePayload = useMemo(() => ({
    peeringEnabled, backendConnected, viewer,
    activeThread: {
      id: thread.id, iid: thread.iid, hostSite: thread.hostSite, status: thread.status,
      participantsCount: thread.participants.length, itemsCount: thread.items.length,
    },
    pendingExecutionHolds: executionHolds.filter((h) => matchesThreadIdentity(thread, h) && h.status === 'pending').length,
    workers: workerResources,
    runs: threadRuns.map((r) => ({ ...buildRunMeta(r), agent: r.agent, loadedFrames: r.rawFrames?.length ?? 0 })),
    workspace: { filesCount: threadFilesCount, branch: threadGitBranch },
    capture: { paused: capture.paused, liveCount: capture.entries.length, totalRecorded: capture.totalRecorded },
  }), [peeringEnabled, backendConnected, viewer, thread, threadRuns, workerResources, executionHolds, threadFilesCount, threadGitBranch, capture]);

  const copyPayload = useCallback((id: string, payload: unknown) => {
    void navigator.clipboard?.writeText(safeJsonStringify(payload)).catch(() => {});
    triggerCopiedId(id);
  }, [triggerCopiedId]);

  const handleOpenReference = (refObj: InspectorObjectRef) => {
    setBreadcrumbs((prev) => [...prev, { label: refObj.label, rowKey: refObj.targetRowKey, data: refObj.data }]);
    if (refObj.targetRowKey) {
      setSelectedRowKey(refObj.targetRowKey);
      tableScrollerRef.current?.querySelector<HTMLElement>(`[data-inspector-key="${CSS.escape(refObj.targetRowKey)}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
    if (refObj.chatTarget) revealTargetInChat(refObj.chatTarget);
  };

  const inspectedDetailValue = breadcrumbs[breadcrumbs.length - 1]?.data ?? selectedRow?.value;
  const emptyTheme = theme === 'dark' ? 'dark' : 'light';
  const copyBtn = (id: string, payload: unknown) => (
    <IconButton kind="ghost" size="sm" label={t('dtCopyJson')} onClick={() => copyPayload(id, payload)}>
      {copiedId === id ? <Checkmark size={16} /> : <Copy size={16} />}
    </IconButton>
  );

  const summaryCards: { title: string; rows: [string, ReactNode][] }[] = [
    {
      title: t('dtSummaryExecution'),
      rows: [
        [t('turnsLabel'), profiler.execution.turns],
        [t('stepsLabel'), `${profiler.execution.steps}${profiler.execution.stepsRunning > 0 ? ` (${profiler.execution.stepsRunning}▶)` : ''}`],
        [t('toolsLabel'), `${profiler.execution.toolCalls}${profiler.execution.toolErrors > 0 ? ` (${profiler.execution.toolErrors}!)` : ''}`],
        [t('dtErrorsLabel'), profiler.execution.stepErrors + profiler.execution.toolErrors],
      ],
    },
    {
      title: t('dtSummaryPerformance'),
      rows: [
        [t('dtWallTimeLabel'), profiler.performance.wallMs !== null ? formatProfilerMs(profiler.performance.wallMs) : '—'],
        [t('dtToolWallLabel'), profiler.performance.measuredToolMs !== null ? formatProfilerMs(profiler.performance.measuredToolMs) : '—'],
        [t('runClaimLatencyLabel'), profiler.performance.avgClaimMs !== null ? formatProfilerMs(profiler.performance.avgClaimMs) : '—'],
        [t('runFirstFrameLabel'), profiler.performance.avgFirstFrameMs !== null ? formatProfilerMs(profiler.performance.avgFirstFrameMs) : '—'],
      ],
    },
  ];
  if (profiler.tokens.hasUsage) {
    const tokenRows: [string, ReactNode][] = [
      [t('dtInputLabel'), formatCompactTokens(profiler.tokens.input)],
      [t('dtOutputLabel'), formatCompactTokens(profiler.tokens.output)],
      [t('dtCacheReadLabel'), formatCompactTokens(profiler.tokens.cacheRead)],
      [t('dtCacheReuseLabel'), profiler.tokens.cacheReusePct !== null ? `${profiler.tokens.cacheReusePct}%` : '—'],
    ];
    if (profiler.tokens.costUsd !== null) {
      tokenRows.push([t('costLabel'), formatUsd(profiler.tokens.costUsd)]);
    }
    summaryCards.push({ title: t('dtSummaryTokens'), rows: tokenRows });
  }

  const [centerRect, setCenterRect] = useState<PickHighlightRect | null>(null);
  useLayoutEffect(() => {
    const el = centerContainerRef.current;
    if (!picking || !el) return;
    const measure = () => setCenterRect(el.getBoundingClientRect());
    measure();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure);
    observer?.observe(el);
    window.addEventListener('resize', measure);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, [centerContainerRef, picking]);

  return (
    <section className="cb-dt-root" aria-label={t('dtTitle')} data-testid="devtools-panel">
      <header className="cb-dt-header">
        <div className="cb-dt-brand">
          <Debug size={16} aria-hidden="true" />
          <span>{t('dtTitle')}</span>
          <Tag type="cool-gray" size="sm">#{thread.iid}</Tag>
        </div>
      </header>

      <div className="cb-dt-tabs-wrap">
        <FastTabs
          contained
          selectedIndex={DEVTOOLS_TABS.indexOf(activeTab)}
          onChange={({ selectedIndex }) => { const next = DEVTOOLS_TABS[selectedIndex]; if (next) setActiveTab(next); }}
          ariaLabel={t('dtTitle')}
          tabTestIds={['dt-tab-session-log', 'dt-tab-profiler', 'dt-tab-network']}
          tabs={[t('dtTabSessionLog'), t('dtTabProfiler'), t('dtTabNetwork')]}
        />

        <div className="cds--tab-content cb-dt-tab-panel" role="tabpanel">
          {activeTab === 'session-log' && (
            <>
              <div className="cb-dt-toolbar">
                <div className="cb-dt-toolbar-group">
                  <div className="cb-dt-switcher" data-testid="dt-presentation-select">
                    <FastTabs
                      size="sm"
                      selectedIndex={presentation === 'session-log' ? 0 : 1}
                      onChange={({ selectedIndex }) => {
                        setPresentation(selectedIndex === 1 ? 'chat-node' : 'session-log');
                        setSelectedRowKey(null); setBreadcrumbs([]); setPicking(false); setPickRect(null);
                      }}
                      ariaLabel={t('dtRawLogOption')}
                      tabs={[t('dtRawLogOption'), t('dtChatGroupOption')]}
                    />
                  </div>

                  <Tag type="cool-gray" size="sm" title={t('dtRowsCount')}>
                    {typeFilter.trim() ? `${filteredResult.matchCount} / ${rawRows.length}` : rawRows.length}
                  </Tag>

                  <IconButton kind={picking ? 'primary' : 'ghost'} size="sm" label={t('dtPickerBtnTitle')} data-testid="dt-picker-btn"
                    onClick={() => { setPickNotice(null); setPickRect(null); setPicking((p) => !p); }}>
                    <CenterCircle size={16} />
                  </IconButton>

                  {filterPopoverOpen ? (
                    <Popover open align="bottom-start" onRequestClose={() => setFilterPopoverOpen(false)}>
                      <IconButton kind={typeFilter.trim() ? 'primary' : 'ghost'} size="sm" label={t('dtFilterTitle')} data-testid="dt-type-filter-btn"
                        onClick={() => { setFilterDraft(typeFilter); setFilterPopoverOpen(false); }}>
                        <Filter size={16} />
                      </IconButton>
                      <PopoverContent>
                        <div className="cb-dt-popover-body">
                          <Search
                            size="sm" labelText={t('dtFilterTitle')} placeholder={t('dtFilterPlaceholder')}
                            value={filterDraft} data-testid="dt-type-filter-input"
                            onChange={(e) => setFilterDraft(e.target.value)} onClear={() => setFilterDraft('')}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') { e.preventDefault(); setTypeFilter(filterDraft.trim()); setFilterPopoverOpen(false); }
                              else if (e.key === 'Escape') setFilterPopoverOpen(false);
                            }}
                          />
                          {typeSuggestions.length > 0 && (
                            <div className="cb-dt-suggestions">
                              {typeSuggestions.map((cand) => (
                                <Button key={cand} kind={typeFilter === cand ? 'primary' : 'ghost'} size="sm"
                                  onClick={() => { setTypeFilter(cand); setFilterDraft(cand); setFilterPopoverOpen(false); }}>
                                  {cand}
                                </Button>
                              ))}
                            </div>
                          )}
                          <div className="cb-wb-actions-end">
                            <Button kind="secondary" size="sm" onClick={() => { setTypeFilter(''); setFilterDraft(''); setFilterPopoverOpen(false); }}>
                              {t('dtFilterClear')}
                            </Button>
                            <Button kind="primary" size="sm" onClick={() => { setTypeFilter(filterDraft.trim()); setFilterPopoverOpen(false); }}>
                              {t('dtFilterApply')}
                            </Button>
                          </div>
                        </div>
                      </PopoverContent>
                    </Popover>
                  ) : (
                    <IconButton kind={typeFilter.trim() ? 'primary' : 'ghost'} size="sm" label={t('dtFilterTitle')} data-testid="dt-type-filter-btn"
                      onClick={() => { setFilterDraft(typeFilter); setFilterPopoverOpen(true); }}>
                      <Filter size={16} />
                    </IconButton>
                  )}
                </div>

                <div className="cb-dt-toolbar-group">
                  {typeFilter.trim() && (
                    <Button kind="ghost" size="sm" onClick={() => { setTypeFilter(''); setFilterDraft(''); }}>{t('dtFilterClear')}</Button>
                  )}
                  <Button kind={followLatest ? 'primary' : 'ghost'} size="sm" onClick={() => {
                    setFollowLatest(true);
                    if (tableScrollerRef.current) tableScrollerRef.current.scrollTop = tableScrollerRef.current.scrollHeight;
                  }}>
                    {t('dtFollowLatest')}
                  </Button>
                </div>
              </div>

              {(picking || pickNotice) && <InlineNotification kind="info" lowContrast hideCloseButton title={pickNotice ?? t('dtPickerHint')} />}

              {latestTraceRun && (
                <div className="cb-dt-trace-strip">
                  <span>
                    {latestTraceRun.runId} · {latestTraceRun.deliveryStage ?? latestTraceRun.turnStatus ?? latestTraceRun.status} · worker=
                    {latestTraceRun.workerId ?? 'unclaimed'} · chk=#{latestTraceRun.lastCheckpointSeq ?? 0} · frames=
                    {latestTraceRun.rawFrames?.length ?? 0}/{latestTraceRun.lastFrameSeq ?? latestTraceRun.rawFrames?.length ?? 0}
                  </span>
                  {backendConnected && latestTraceRun.turnId && (
                    <Button kind="ghost" size="sm" renderIcon={Renew} onClick={() => hydrateRunFrames(thread.id, latestTraceRun.runId)}>
                      {t('refreshBtn')}
                    </Button>
                  )}
                </div>
              )}

              <div
                ref={tableScrollerRef}
                className="cb-dt-table-scroll"
                onScroll={(e) => {
                  const el = e.currentTarget;
                  if (el.scrollHeight - el.clientHeight - el.scrollTop > 28 && followLatest) setFollowLatest(false);
                }}
              >
                {displayedRows.length === 0 ? (
                  <div className="cb-dt-scroll">
                    <NoDataEmptyState size="sm" illustrationTheme={emptyTheme} title={t('dtTabSessionLog')} subtitle={t('dtNoRecords')} />
                  </div>
                ) : (
                  <Table size="xs">
                    <TableHead>
                      <TableRow>
                        <TableHeader>{t('dtColIndex')}</TableHeader>
                        <TableHeader>{t('dtColType')}</TableHeader>
                        <TableHeader>{t('dtColLoc')}</TableHeader>
                        {presentation === 'session-log' && <TableHeader>{t('dtColTime')}</TableHeader>}
                        <TableHeader>{t('dtColData')}</TableHeader>
                      </TableRow>
                    </TableHead>
                    <TableBody>
                      {displayedRows.map(({ row, isContextOnly, expanded }) => {
                        const shownSummary = !expanded && row.collapsedSummary ? row.collapsedSummary : row.summary;
                        const activate = () => selectAndExpandAncestors(row.key, true);
                        return (
                          <TableRow
                            key={row.key} data-inspector-key={row.key} tabIndex={0}
                            className={['cb-dt-row', row.key === selectedRowKey && 'is-selected', isContextOnly && 'is-context-only'].filter(Boolean).join(' ')}
                            onClick={activate} onKeyDown={(e) => onActivateKey(e, activate)}
                          >
                            <TableCell className="cb-dt-cell-mono">{row.indexLabel}</TableCell>
                            <TableCell className="cb-dt-cell-mono" style={{ paddingLeft: `${6 + row.depth * 14}px` }}>
                              <div className="cb-dt-type-cell">
                                {row.hasChildren ? (
                                  <button type="button" className="cb-dt-disclose-btn" aria-expanded={expanded}
                                    aria-label={expanded ? t('dtCollapseRow') : t('dtExpandRow')}
                                    onClick={(e) => { e.stopPropagation(); setDisclosures((prev) => ({ ...prev, [row.key]: expanded })); }}>
                                    {expanded ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
                                  </button>
                                ) : <span className="cb-dt-disclose-spacer" />}
                                <span title={row.type}>{row.type}</span>
                              </div>
                            </TableCell>
                            <TableCell className="cb-dt-cell-mono" title={row.location}>{row.location}</TableCell>
                            {presentation === 'session-log' && <TableCell className="cb-dt-cell-mono" title={row.time}>{row.time}</TableCell>}
                            <TableCell className="cb-dt-cell-data" title={shownSummary}>{shownSummary}</TableCell>
                          </TableRow>
                        );
                      })}
                    </TableBody>
                  </Table>
                )}
              </div>

              {selectedRow && (
                <DevtoolsDetailPane
                  height={detailHeight} onHeightChange={onDetailHeightChange}
                  resizeAriaLabel={t('resizeDevtoolsDetailAria')} testId="dt-detail-pane"
                  headerLeft={
                    <div className="cb-dt-detail-crumbs">
                      <Breadcrumb noTrailingSlash>
                        {breadcrumbs.length > 0 ? breadcrumbs.map((crumb, idx) =>
                          idx === breadcrumbs.length - 1 ? (
                            <BreadcrumbItem key={`${crumb.label}-${idx}`} isCurrentPage>{crumb.label}</BreadcrumbItem>
                          ) : (
                            <BreadcrumbItem key={`${crumb.label}-${idx}`} href={`#crumb-${idx}`} onClick={(e) => {
                              e.preventDefault(); setBreadcrumbs((prev) => prev.slice(0, idx + 1));
                              if (crumb.rowKey) setSelectedRowKey(crumb.rowKey);
                            }}>
                              {crumb.label}
                            </BreadcrumbItem>
                          ),
                        ) : <BreadcrumbItem isCurrentPage>{selectedRow.type}</BreadcrumbItem>}
                      </Breadcrumb>
                    </div>
                  }
                  headerActions={
                    <>
                      <IconButton kind={rawJsonMode ? 'primary' : 'ghost'} size="sm" label="JSON" onClick={() => setRawJsonMode((m) => !m)}>
                        <Code size={16} />
                      </IconButton>
                      {copyBtn(`row:${selectedRow.key}`, inspectedDetailValue)}
                      <IconButton kind="ghost" size="sm" label={t('dtCloseDetail')} onClick={() => { setSelectedRowKey(null); setBreadcrumbs([]); }}>
                        <Close size={16} />
                      </IconButton>
                    </>
                  }
                  subHeader={selectedRow.references.length > 0 && breadcrumbs.length <= 1 ? (
                    <div className="cb-dt-ref-strip">
                      {selectedRow.references.map((refItem, idx) => (
                        <Button key={`${refItem.label}-${idx}`} kind="ghost" size="sm" renderIcon={ChevronRight} onClick={() => handleOpenReference(refItem)}>
                          {refItem.label}
                        </Button>
                      ))}
                    </div>
                  ) : null}
                >
                  {rawJsonMode ? (
                    <CodeSnippet type="multi" wrapText copyButtonDescription={t('dtCopyJson')}>{safeJsonStringify(inspectedDetailValue)}</CodeSnippet>
                  ) : <JsonNodeView value={inspectedDetailValue} depth={0} />}
                </DevtoolsDetailPane>
              )}
            </>
          )}

          {/* TAB 2: 100% Real Runtime Profiler */}
          {activeTab === 'profiler' && (
            <div className="cb-dt-scroll">
              <div className="cb-dt-prof-bar">
                <IconIndicator kind={profiler.traceComplete ? 'succeeded' : 'in-progress'} label={profiler.traceComplete ? t('dtTraceComplete') : t('dtTraceLive')} />
                <div className="cb-dt-prof-toggles">
                  {profiler.tokens.hasUsage && (
                    <Checkbox id={`dt-show-delta-${thread.id}`} labelText={t('dtShowContextDelta')} checked={showContextDelta} onChange={(_, { checked }) => setShowContextDelta(checked)} />
                  )}
                  <Checkbox id={`dt-show-events-${thread.id}`} labelText={t('dtShowEventRows')} checked={showEventRows} onChange={(_, { checked }) => setShowEventRows(checked)} />
                </div>
              </div>

              {profiler.turns.length === 0 ? (
                <NoDataEmptyState size="sm" illustrationTheme={emptyTheme} title={t('dtTabProfiler')} subtitle={t('dtNoProfilerRuns')} />
              ) : (
                <>
                  <div className="cb-dt-summary-grid">
                    {summaryCards.map((card) => (
                      <Tile key={card.title} className="cb-wb-card">
                        <span className="cb-wb-section-label">{card.title}</span>
                        <div className="cb-dt-kv-list">
                          {card.rows.map(([label, val]) => (
                            <div key={label} className="cb-dt-kv-row"><span>{label}</span><strong>{val}</strong></div>
                          ))}
                        </div>
                      </Tile>
                    ))}
                  </div>

                  {profilerChartData.length > 0 && (
                    <Tile className="cb-wb-card">
                      <div className="cb-wb-card-head">
                        <span className="cb-wb-card-title">{effectiveChartMetric === 'latency' ? t('dtSummaryPerformance') : t('dtSummaryTokens')}</span>
                      </div>
                      {profiler.tokens.hasUsage && (
                        <FastTabs
                          size="sm"
                          selectedIndex={effectiveChartMetric === 'latency' ? 0 : 1}
                          onChange={({ selectedIndex }) => setProfilerChartMetric(selectedIndex === 1 ? 'tokens' : 'latency')}
                          ariaLabel={t('dtSummaryPerformance')}
                          tabs={[t('dtSummaryPerformance'), t('dtSummaryTokens')]}
                        />
                      )}
                      <div className="cb-wb-chart-box"><CarbonStackedBarChart data={profilerChartData} height="190px" /></div>
                    </Tile>
                  )}

                  <div className="cb-wb-stack">
                    {profiler.turns.map((turn) => {
                      const open = turnOpenMap[turn.turnSeq] ?? turn.defaultOpen;
                      return (
                        <section key={turn.turnSeq} className="cb-dt-turn-card">
                          <button type="button" className="cb-dt-turn-trigger" aria-expanded={open}
                            onClick={() => setTurnOpenMap((prev) => ({ ...prev, [turn.turnSeq]: !open }))}>
                            {open ? <ChevronDown size={16} aria-hidden="true" /> : <ChevronRight size={16} aria-hidden="true" />}
                            <strong className="cb-wb-mono">Turn {turn.turnSeq}{turn.triggerPostSeq !== null ? ` · #${turn.triggerPostSeq}` : ''}</strong>
                            <IconIndicator compact kind={PROFILER_INDICATOR_MAP[turn.status]} label={turn.status} />
                            <span className="cb-dt-turn-preview">{turn.triggerPreview}</span>
                            <span className="cb-dt-turn-meta">
                              {turn.stepCount}S · {turn.toolCount}T{turn.wallMs !== null ? ` · ${formatProfilerMs(turn.wallMs)}` : ''}
                            </span>
                          </button>

                          {open && (
                            <Layer withBackground>
                              <div className="cb-dt-turn-steps">
                                {turn.steps.map((step) => (
                                  <div key={step.runId} className={`cb-dt-step${step.status === 'running' ? ' is-running' : ''}`}>
                                    <div className="cb-wb-row-between">
                                      <div className="cb-wb-row-wrap">
                                        <Tag type="cool-gray" size="sm">S{step.stepNum}</Tag>
                                        <IconIndicator kind={PROFILER_INDICATOR_MAP[step.status]} label={step.agentName} />
                                        {step.model && <span className="cb-wb-card-sub">{step.model}</span>}
                                      </div>
                                      <span className="cb-wb-mono">{step.wallMs !== null ? formatProfilerMs(step.wallMs) : '—'}</span>
                                    </div>

                                    {step.laneItems.length > 0 && (
                                      <div className="cb-dt-timeline">
                                        <div className="cb-dt-ruler">
                                          <span>0ms</span>
                                          {step.ticks.map((tk) => <span key={tk.atMs} style={{ left: `${tk.pct}%` }}>{tk.label}</span>)}
                                        </div>
                                        <div className="cb-dt-lanes">
                                          {Array.from({ length: step.laneCount }).map((_, laneIdx) => (
                                            <div key={laneIdx} className="cb-dt-lane">
                                              {step.laneItems.filter((item) => item.lane === laneIdx).map((item) => (
                                                <div
                                                  key={item.span.id}
                                                  className={['cb-dt-span-bar', item.span.kind === 'tool' && 'is-tool', item.span.kind === 'queue' && 'is-queue', item.span.error && 'is-error'].filter(Boolean).join(' ')}
                                                  style={{ left: `${item.leftPct}%`, width: `${item.widthPct}%` }}
                                                  title={`${item.span.label} (${formatProfilerMs(item.span.durationMs)})`}
                                                >
                                                  <span>{item.span.label}</span>
                                                </div>
                                              ))}
                                            </div>
                                          ))}
                                        </div>
                                      </div>
                                    )}

                                    <div className="cb-dt-step-metrics">
                                      <span><b>{t('dtWallTimeLabel')}</b> {step.wallMs !== null ? formatProfilerMs(step.wallMs) : '—'}</span>
                                      {step.claimLatencyMs !== null && <span><b>{t('runClaimLatencyLabel')}</b> +{formatProfilerMs(step.claimLatencyMs)}</span>}
                                      {step.firstFrameLatencyMs !== null && <span><b>{t('runFirstFrameLabel')}</b> +{formatProfilerMs(step.firstFrameLatencyMs)}</span>}
                                      {step.measuredToolMs !== null && <span><b>{t('dtToolWallShort')}</b> {formatProfilerMs(step.measuredToolMs)}</span>}
                                      {step.contextTokens !== null && (
                                        <span>
                                          <b>Ctx</b> {formatCompactTokens(step.contextTokens)}
                                          {showContextDelta && step.contextDeltaTokens !== null && (
                                            <em className={step.contextDeltaTokens < 0 ? 'cb-dt-delta-neg' : 'cb-dt-delta-pos'}>
                                              {' '}({step.contextDeltaTokens >= 0 ? '+' : ''}{formatCompactTokens(step.contextDeltaTokens)})
                                            </em>
                                          )}
                                        </span>
                                      )}
                                      {step.outputTokens !== null && <span><b>Out</b> {formatCompactTokens(step.outputTokens)}</span>}
                                      {step.cacheReusePct !== null && <span><b>Cache</b> {step.cacheReusePct}%</span>}
                                      {step.costUsd !== null && <span><b>{t('costLabel')}</b> {formatUsd(step.costUsd)}</span>}
                                    </div>

                                    {step.tools.length > 0 && (
                                      <div className="cb-wb-row-wrap">
                                        {step.tools.map((tool) => (
                                          <Tag key={tool.id} type={tool.error ? 'red' : 'cool-gray'} size="sm">
                                            {tool.name}{tool.running ? ' · …' : tool.durationMs !== null ? ` · ${formatProfilerMs(tool.durationMs)}` : ''}
                                          </Tag>
                                        ))}
                                      </div>
                                    )}
                                  </div>
                                ))}
                              </div>
                            </Layer>
                          )}
                        </section>
                      );
                    })}
                  </div>

                  {showEventRows && profiler.nonStepEvents.length > 0 && (
                    <Tile className="cb-wb-card">
                      <span className="cb-wb-section-label">{t('dtNonStepEventsTitle')}</span>
                      <ul className="cb-wb-list">
                        {profiler.nonStepEvents.map((ev) => (
                          <li key={ev.id} className="cb-wb-event-card">
                            <div className="cb-wb-row-between">
                              <Tag type="cool-gray" size="sm">{ev.label}</Tag>
                              <span className="cb-wb-card-sub">{ev.time}</span>
                            </div>
                            <span className="cb-wb-event-detail">{ev.detail}</span>
                          </li>
                        ))}
                      </ul>
                    </Tile>
                  )}
                </>
              )}
            </div>
          )}

          {/* TAB 3: Captured Fetch + SSE + Runtime Host State */}
          {activeTab === 'network' && (
            <>
              <div className="cb-dt-toolbar">
                <div className="cb-dt-net-switcher">
                  <FastTabs
                    size="sm"
                    selectedIndex={NETWORK_FILTERS.indexOf(networkFilter)}
                    onChange={({ selectedIndex }) => { const next = NETWORK_FILTERS[selectedIndex ?? 0]; if (next) setNetworkFilter(next); }}
                    ariaLabel={t('dtNetAll')}
                    tabTestIds={['dt-net-filter-all', 'dt-net-filter-fetch', 'dt-net-filter-sse', 'dt-net-filter-state']}
                    tabs={[t('dtNetAll'), 'Fetch', 'SSE', t('dtHostStateTab')]}
                  />
                </div>

                {networkFilter !== 'state' && (
                  <div className="cb-dt-toolbar-group">
                    <div className="cb-dt-search-box">
                      <Search size="sm" labelText={t('dtNetFilterPlaceholder')} placeholder={t('dtNetFilterPlaceholder')}
                        value={networkQuery} onChange={(e) => setNetworkQuery(e.target.value)} onClear={() => setNetworkQuery('')} />
                    </div>
                    <IconButton kind={capture.paused ? 'primary' : 'ghost'} size="sm"
                      label={capture.paused ? t('dtResumeCapture') : t('dtPauseCapture')}
                      onClick={() => setDevtoolsCapturePaused(!capture.paused)}>
                      {capture.paused ? <Play size={16} /> : <Pause size={16} />}
                    </IconButton>
                    <IconButton kind="ghost" size="sm" label={t('dtClearCapture')} onClick={() => { clearDevtoolsCapture(); setSelectedNetId(null); }}>
                      <TrashCan size={16} />
                    </IconButton>
                  </div>
                )}
              </div>

              {networkFilter === 'state' ? (
                <div className="cb-dt-scroll">
                  <Tile className="cb-wb-card">
                    <div className="cb-wb-card-head">
                      <span className="cb-wb-card-title">{t('dtHostStateSummary')}</span>
                      {copyBtn('host-state', hostStatePayload)}
                    </div>
                    <JsonNodeView value={hostStatePayload} depth={0} />
                  </Tile>
                </div>
              ) : (
                <>
                  <div className="cb-dt-table-scroll">
                    {networkEntries.length === 0 ? (
                      <div className="cb-dt-scroll">
                        <NoDataEmptyState size="sm" illustrationTheme={emptyTheme} title={t('dtTabNetwork')} subtitle={t('dtNetEmpty')} />
                      </div>
                    ) : (
                      <Table size="xs">
                        <TableHead>
                          <TableRow>
                            <TableHeader>{t('dtNetMethod')}</TableHeader>
                            <TableHeader>{t('dtNetUrl')}</TableHeader>
                            <TableHeader>{t('dtNetStatus')}</TableHeader>
                            <TableHeader>{t('dtNetDuration')}</TableHeader>
                            <TableHeader>{t('dtColTime')}</TableHeader>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {networkEntries.map((entry) => (
                            <TableRow key={entry.id} tabIndex={0}
                              className={`cb-dt-row${entry.id === selectedNetId ? ' is-selected' : ''}`}
                              onClick={() => setSelectedNetId(entry.id)} onKeyDown={(e) => onActivateKey(e, () => setSelectedNetId(entry.id))}>
                              <TableCell className="cb-dt-cell-mono">
                                <Tag type={entry.kind === 'sse' ? 'purple' : 'blue'} size="sm">{entry.methodOrEvent}</Tag>
                              </TableCell>
                              <TableCell className="cb-dt-cell-data cb-dt-cell-mono" title={entry.urlOrChannel}>{entry.urlOrChannel}</TableCell>
                              <TableCell className={`cb-dt-cell-mono${!entry.ok ? ' cb-dt-cell-err' : ''}`} title={entry.statusLabel}>
                                <IconIndicator kind={entry.ok ? 'succeeded' : 'failed'} label={entry.statusLabel} />
                              </TableCell>
                              <TableCell className="cb-dt-cell-mono">
                                {entry.durationMs !== null ? `${entry.durationMs}ms` : `${entry.sizeBytes}B`}
                              </TableCell>
                              <TableCell className="cb-dt-cell-mono">{entry.timeShort}</TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    )}
                  </div>

                  {selectedNetworkEntry && (
                    <DevtoolsDetailPane
                      height={detailHeight} onHeightChange={onDetailHeightChange} resizeAriaLabel={t('resizeDevtoolsDetailAria')}
                      headerLeft={<span className="cb-wb-card-sub">{selectedNetworkEntry.methodOrEvent} {selectedNetworkEntry.urlOrChannel}</span>}
                      headerActions={
                        <>
                          {copyBtn(`net:${selectedNetworkEntry.id}`, {
                            requestHeaders: selectedNetworkEntry.requestHeaders,
                            requestBody: selectedNetworkEntry.requestBody,
                            responseBody: selectedNetworkEntry.responseBody,
                          })}
                          <IconButton kind="ghost" size="sm" label={t('dtCloseDetail')} onClick={() => setSelectedNetId(null)}>
                            <Close size={16} />
                          </IconButton>
                        </>
                      }
                    >
                      <JsonNodeView
                        value={{
                          status: selectedNetworkEntry.statusLabel,
                          durationMs: selectedNetworkEntry.durationMs,
                          sizeBytes: selectedNetworkEntry.sizeBytes,
                          requestHeaders: selectedNetworkEntry.requestHeaders ?? {},
                          requestBody: selectedNetworkEntry.requestBody ?? null,
                          responseBody: selectedNetworkEntry.responseBody ?? null,
                        }}
                        depth={0}
                      />
                    </DevtoolsDetailPane>
                  )}
                </>
              )}
            </>
          )}
        </div>
      </div>

      {picking && <div className="cb-dt-pick-mask" style={centerRect ? rectStyle(centerRect) : undefined} aria-hidden="true" />}
      {picking && pickRect && <div className="cb-dt-pick-box" style={rectStyle(pickRect)} aria-hidden="true" />}
      {revealRect && <div className="cb-dt-reveal-box" style={rectStyle(revealRect)} aria-hidden="true" />}
    </section>
  );
});

export default DevtoolsSidebar;
