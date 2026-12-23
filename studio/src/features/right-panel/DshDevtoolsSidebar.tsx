import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type CSSProperties,
} from 'react';
import {
  Breadcrumb,
  BreadcrumbItem,
  Button,
  Checkbox,
  CodeSnippet,
  IconButton,
  InlineNotification,
  Layer,
  Popover,
  PopoverContent,
  Search,
  Tab,
  TabList,
  TabPanel,
  TabPanels,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Tabs,
  Tag,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';

type IconIndicatorKind = ComponentProps<typeof IconIndicator>['kind'];
import {
  CenterCircle,
  Checkmark,
  ChevronDown,
  ChevronRight,
  Close,
  Code,
  Copy,
  Debug,
  Filter,
  Pause,
  Play,
  Renew,
  TrashCan,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import {
  clearDevtoolsCapture,
  setDevtoolsCapturePaused,
  useDevtoolsCapture,
  type DevtoolsNetworkEntry,
} from '../../api/devtoolsRecorder';
import { useStudio } from '../../api/studioContext';
import { needsRunFrames } from '../../api/runStream';
import { CarbonStackedBarChart } from '../../components/CarbonCharts';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  buildChatNodeRows,
  buildDshProfilerSnapshot,
  buildSessionLogRows,
  filterInspectorRows,
  formatProfilerMs,
  resolvePickedRowKey,
  suggestInspectorTypes,
  type DevtoolsChatTarget,
  type InspectorObjectRef,
  type InspectorPresentation,
  type InspectorRowRecord,
  type ProfilerTurn,
} from '../../lib/dshDevtools';
import { stripAddressUuids } from '../../lib/identityPrettifier';
import { formatLocalDateTime, isIsoTimestampString } from '../../lib/localTime';
import { formatCompactTokens } from '../../lib/harnessTelemetry';
import { PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import type { Thread, ThreadRunItem } from '../../types/models';
import './workbench.scss';

export interface DshDevtoolsSidebarProps {
  thread: Thread;
  detailHeight: number;
  onDetailHeightChange: (next: number) => void;
}

const DEVTOOLS_TABS = ['session-log', 'profiler', 'network'] as const;
type DevtoolsTab = (typeof DEVTOOLS_TABS)[number];

const NETWORK_FILTERS = ['all', 'fetch', 'sse', 'state'] as const;
type NetworkSubFilter = (typeof NETWORK_FILTERS)[number];

interface PickHighlightRect {
  top: number;
  left: number;
  width: number;
  height: number;
}

interface ObjectBreadcrumb {
  label: string;
  rowKey?: string;
  data: unknown;
}

function mapProfilerStatusToIndicator(status: ProfilerTurn['status']): IconIndicatorKind {
  switch (status) {
    case 'ok':
      return 'succeeded';
    case 'running':
      return 'in-progress';
    case 'error':
      return 'failed';
    case 'aborted':
      return 'caution-major';
  }
}

function formatInspectString(val: string): string {
  const cleaned = stripAddressUuids(val);
  return isIsoTimestampString(cleaned) ? formatLocalDateTime(cleaned) : cleaned;
}

function safeJsonStringify(value: unknown): string {
  const seen = new WeakSet<object>();
  try {
    return JSON.stringify(
      value,
      (_key, val: unknown) => {
        if (typeof val === 'string') return formatInspectString(val);
        if (typeof val === 'bigint') return `${val.toString()}n`;
        if (typeof val === 'object' && val !== null) {
          if (seen.has(val)) return '[Circular]';
          seen.add(val);
        }
        return val;
      },
      2,
    );
  } catch {
    return formatInspectString(String(value));
  }
}

function JsonNodeView({
  name,
  value,
  depth = 0,
}: {
  name?: string;
  value: unknown;
  depth?: number;
}) {
  const [collapsed, setCollapsed] = useState(depth >= 2);

  if (value === null || typeof value !== 'object') {
    const valStr =
      typeof value === 'string'
        ? JSON.stringify(formatInspectString(value))
        : typeof value === 'bigint'
          ? `${value.toString()}n`
          : String(value);
    const valCls =
      value === null || value === undefined
        ? 'is-muted'
        : typeof value === 'number' || typeof value === 'bigint'
          ? 'is-num'
          : typeof value === 'boolean'
            ? 'is-bool'
            : 'is-str';
    return (
      <div className="cb-dt-tree-leaf" style={{ paddingLeft: `${depth * 14}px` }}>
        {name !== undefined && <span className="cb-dt-tree-key">{name}: </span>}
        <span className={`cb-dt-tree-val ${valCls}`}>{valStr}</span>
      </div>
    );
  }

  const isArr = Array.isArray(value);
  const entries = isArr
    ? value.map((item, idx) => [String(idx), item] as const)
    : Object.entries(value as Record<string, unknown>);
  const summaryLabel = isArr ? `Array(${entries.length})` : `{${entries.length}}`;

  return (
    <div className="cb-dt-tree-branch">
      <button
        type="button"
        className="cb-dt-tree-toggle"
        style={{ paddingLeft: `${depth * 14}px` }}
        aria-expanded={!collapsed}
        onClick={() => setCollapsed((c) => !c)}
      >
        {collapsed ? (
          <ChevronRight size={14} aria-hidden="true" />
        ) : (
          <ChevronDown size={14} aria-hidden="true" />
        )}
        {name !== undefined && <span className="cb-dt-tree-key">{name}: </span>}
        <span className="cb-dt-tree-meta">{summaryLabel}</span>
      </button>
      {!collapsed &&
        (entries.length === 0 ? (
          <div
            className="cb-dt-tree-leaf is-muted"
            style={{ paddingLeft: `${(depth + 1) * 14}px` }}
          >
            {isArr ? '[]' : '{}'}
          </div>
        ) : (
          entries.map(([k, v]) => (
            <JsonNodeView key={`${k}`} name={k} value={v} depth={depth + 1} />
          ))
        ))}
    </div>
  );
}

/**
 * Combined Official DSH Developer Tools (`session-inspector` + `inspector` fetch/SSE/state)
 * & `izz-BLUE/dsh-devtools` Runtime Profiler in the right sidebar workbench.
 */
export function DshDevtoolsSidebar({
  thread,
  detailHeight,
  onDetailHeightChange,
}: DshDevtoolsSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const {
    theme,
    viewer,
    peeringEnabled,
    backendConnected,
    identities,
    mailHolds,
    workerResources,
    compactedContextByThread,
    filesByThread,
    gitByThread,
    hydrateRunFrames,
    openThread,
  } = useStudio();

  const [activeTab, setActiveTab] = useState<DevtoolsTab>('session-log');

  // --- Tab 1: Session Inspector State ---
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
  const [revealRect, setRevealRect] = useState<PickHighlightRect | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // --- Tab 2: Runtime Profiler State ---
  const [turnOpenMap, setTurnOpenMap] = useState<Record<number, boolean>>({});
  const [showContextDelta, setShowContextDelta] = useState(false);
  const [showEventRows, setShowEventRows] = useState(false);
  const [profilerChartMetric, setProfilerChartMetric] = useState<'latency' | 'tokens'>('latency');

  // --- Tab 3: Network & Host State ---
  const capture = useDevtoolsCapture();
  const [networkFilter, setNetworkFilter] = useState<NetworkSubFilter>('all');
  const [networkQuery, setNetworkQuery] = useState('');
  const [selectedNetId, setSelectedNetId] = useState<number | null>(null);

  const tableScrollerRef = useRef<HTMLDivElement | null>(null);

  // Reset transient selections on thread change
  useEffect(() => {
    setSelectedRowKey(null);
    setBreadcrumbs([]);
    setPicking(false);
    setPickNotice(null);
    setPickRect(null);
    setTurnOpenMap({});
    setSelectedNetId(null);
  }, [thread.id]);

  // Auto-hydrate backend harness frames for runs when DevTools is open
  const threadRuns = useMemo(
    () => thread.items.filter((it): it is ThreadRunItem => it.type === 'run'),
    [thread.items],
  );
  const latestTraceRun =
    threadRuns.find((r) => r.status === 'running') ??
    threadRuns[threadRuns.length - 1] ??
    null;

  useEffect(() => {
    if (!backendConnected) return;
    for (const run of threadRuns) {
      if (needsRunFrames(run)) {
        hydrateRunFrames(thread.id, run.runId);
      }
    }
  }, [backendConnected, hydrateRunFrames, thread.id, threadRuns]);

  const rawRows = useMemo(
    () =>
      presentation === 'session-log'
        ? buildSessionLogRows(thread, mailHolds)
        : buildChatNodeRows(thread, mailHolds),
    [presentation, thread, mailHolds],
  );

  const filteredResult = useMemo(
    () => filterInspectorRows(rawRows, typeFilter),
    [rawRows, typeFilter],
  );

  const typeSuggestions = useMemo(
    () => suggestInspectorTypes(rawRows, filterDraft),
    [rawRows, filterDraft],
  );

  // Compute displayed rows honoring parent disclosures (expanding ancestors when a filter is active)
  const displayedRows = useMemo(() => {
    const items = filteredResult.visibleRows;
    const byKey = new Map(items.map((item) => [item.row.key, item.row]));
    const filterActive = Boolean(typeFilter.trim());

    const isExpanded = (row: InspectorRowRecord): boolean => {
      const manual = disclosures[row.key];
      if (manual !== undefined) return !manual;
      if (filterActive && row.hasChildren) return true;
      return !row.defaultCollapsed;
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

    return items
      .filter(({ row }) => !hiddenByAncestor(row))
      .map((entry) => ({
        ...entry,
        expanded: isExpanded(entry.row),
      }));
  }, [filteredResult.visibleRows, disclosures, typeFilter]);

  const selectedRow = useMemo(
    () => rawRows.find((r) => r.key === selectedRowKey) ?? null,
    [rawRows, selectedRowKey],
  );

  // Follow latest when live rows append
  useEffect(() => {
    if (!followLatest || activeTab !== 'session-log') return;
    const scroller = tableScrollerRef.current;
    if (!scroller) return;
    scroller.scrollTop = scroller.scrollHeight;
  }, [followLatest, displayedRows.length, activeTab]);

  // Reveal target in main chat timeline
  const revealTargetInChat = useCallback(
    (target: DevtoolsChatTarget | undefined) => {
      if (!target) return;
      const root = document.querySelector<HTMLElement>('[data-devtools-chat-root="true"]');
      if (!root) return;

      let el: HTMLElement | null = null;
      if (target.runId) {
        el = root.querySelector<HTMLElement>(`[data-devtools-run-id="${CSS.escape(target.runId)}"]`);
      } else if (target.holdId) {
        el = root.querySelector<HTMLElement>(`[data-mail-hold-id="${CSS.escape(target.holdId)}"]`);
      } else if (target.eventId) {
        el = root.querySelector<HTMLElement>(`[data-devtools-event-id="${CSS.escape(target.eventId)}"]`);
      } else if (target.postSeq !== undefined) {
        el = root.querySelector<HTMLElement>(`[data-post-seq="${target.postSeq}"]`);
      }

      if (!el && target.postSeq !== undefined) {
        openThread(thread.id, target.postSeq);
        return;
      }
      if (!el) return;

      const reduced =
        typeof window.matchMedia === 'function' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      el.scrollIntoView({ block: 'center', behavior: reduced ? 'auto' : 'smooth' });

      const box = el.getBoundingClientRect();
      if (box.width > 0 && box.height > 0) {
        setRevealRect({
          top: box.top,
          left: box.left,
          width: box.width,
          height: box.height,
        });
        window.setTimeout(() => setRevealRect(null), 900);
      }
    },
    [openThread, thread.id],
  );

  const selectAndExpandAncestors = useCallback(
    (rowKey: string, alsoRevealChat: boolean) => {
      const byKey = new Map(rawRows.map((r) => [r.key, r]));
      const targetRow = byKey.get(rowKey);
      if (!targetRow) return;

      setDisclosures((prev) => {
        const next = { ...prev };
        let pKey = targetRow.parentKey;
        while (pKey) {
          next[pKey] = false;
          pKey = byKey.get(pKey)?.parentKey ?? null;
        }
        return next;
      });
      setSelectedRowKey(rowKey);
      setBreadcrumbs([
        {
          label: `${targetRow.type} (${targetRow.indexLabel})`,
          rowKey: targetRow.key,
          data: targetRow.value,
        },
      ]);
      setFollowLatest(false);
      if (alsoRevealChat) {
        revealTargetInChat(targetRow.chatTarget);
      }
    },
    [rawRows, revealTargetInChat],
  );

  // Crosshair Chat Element Picker (matching @deepseek-ai/dsh-experimental-session-inspector)
  useEffect(() => {
    if (!picking) {
      setPickRect(null);
      return undefined;
    }

    const extractTargetFromPoint = (
      clientX: number,
      clientY: number,
    ): { el: HTMLElement; target: DevtoolsChatTarget } | null => {
      const elements = document.elementsFromPoint(clientX, clientY);
      const chatRoot = document.querySelector<HTMLElement>('[data-devtools-chat-root="true"]');
      if (!chatRoot) return null;

      for (const node of elements) {
        if (!(node instanceof HTMLElement)) continue;
        if (!chatRoot.contains(node)) continue;

        const runEl = node.closest<HTMLElement>('[data-devtools-run-id]');
        if (runEl?.dataset.devtoolsRunId && chatRoot.contains(runEl)) {
          return { el: runEl, target: { runId: runEl.dataset.devtoolsRunId } };
        }
        const holdEl = node.closest<HTMLElement>('[data-mail-hold-id]');
        if (holdEl?.dataset.mailHoldId && chatRoot.contains(holdEl)) {
          return { el: holdEl, target: { holdId: holdEl.dataset.mailHoldId } };
        }
        const evEl = node.closest<HTMLElement>('[data-devtools-event-id]');
        if (evEl?.dataset.devtoolsEventId && chatRoot.contains(evEl)) {
          return { el: evEl, target: { eventId: evEl.dataset.devtoolsEventId } };
        }
        const postEl = node.closest<HTMLElement>('[data-post-seq]');
        if (postEl?.dataset.postSeq && chatRoot.contains(postEl)) {
          const seq = Number.parseInt(postEl.dataset.postSeq, 10);
          if (Number.isFinite(seq)) {
            return { el: postEl, target: { postSeq: seq } };
          }
        }
      }
      return null;
    };

    const handleMove = (e: MouseEvent) => {
      const hit = extractTargetFromPoint(e.clientX, e.clientY);
      if (!hit) {
        setPickRect(null);
        return;
      }
      const r = hit.el.getBoundingClientRect();
      setPickRect({ top: r.top, left: r.left, width: r.width, height: r.height });
    };

    const handleClick = (e: MouseEvent) => {
      const hit = extractTargetFromPoint(e.clientX, e.clientY);
      if (!hit) return;
      e.preventDefault();
      e.stopPropagation();

      const matchedKey = resolvePickedRowKey(rawRows, hit.target);
      if (!matchedKey) {
        setPickNotice(t('dtPickerNoMatch'));
        return;
      }
      setPicking(false);
      setPickNotice(null);
      setPickRect(null);
      selectAndExpandAncestors(matchedKey, false);

      window.requestAnimationFrame(() => {
        const rowEl = tableScrollerRef.current?.querySelector<HTMLElement>(
          `[data-inspector-key="${CSS.escape(matchedKey)}"]`,
        );
        rowEl?.scrollIntoView({ block: 'center', behavior: 'smooth' });
      });
    };

    const handleWheel = (e: WheelEvent) => {
      const scroller = document.querySelector<HTMLElement>('.gl-center > .gl-scroll');
      if (scroller && e.target instanceof HTMLElement && e.target.closest('.dsh-dt-pick-mask')) {
        scroller.scrollTop += e.deltaY;
      }
    };

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setPicking(false);
        setPickNotice(null);
        setPickRect(null);
      }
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
  }, [picking, rawRows, selectAndExpandAncestors, t]);

  // --- Tab 2 Profiler Data ---
  const compactedMap = compactedContextByThread[thread.id];
  const profiler = useMemo(
    () => buildDshProfilerSnapshot(thread, identities, mailHolds, compactedMap),
    [thread, identities, mailHolds, compactedMap],
  );

  const profilerChartData = useMemo(() => {
    const out: { group: string; key: string; value: number }[] = [];
    for (const turn of profiler.turns) {
      const turnKey = `T${turn.turnSeq}`;
      if (profilerChartMetric === 'latency') {
        const modelMs = turn.steps.reduce((acc, s) => acc + s.modelMs, 0);
        const toolMs = turn.steps.reduce((acc, s) => acc + s.toolMs, 0);
        out.push({ group: t('dtModelWallLabel'), key: turnKey, value: modelMs });
        out.push({ group: t('dtToolWallLabel'), key: turnKey, value: toolMs });
      } else {
        const input = turn.steps.reduce((acc, s) => acc + s.inputTokens, 0);
        const cacheRead = turn.steps.reduce((acc, s) => acc + s.cachedTokens, 0);
        const output = turn.steps.reduce((acc, s) => acc + s.outputTokens, 0);
        out.push({ group: t('dtInputLabel'), key: turnKey, value: input });
        out.push({ group: t('dtCacheReadLabel'), key: turnKey, value: cacheRead });
        out.push({ group: t('dtOutputLabel'), key: turnKey, value: output });
      }
    }
    return out;
  }, [profiler.turns, profilerChartMetric, t]);

  // --- Tab 3 Network Data ---
  const networkEntries: DevtoolsNetworkEntry[] = useMemo(() => {
    const needle = networkQuery.trim().toLowerCase();
    return capture.entries.filter((item) => {
      if (networkFilter === 'fetch' && item.kind !== 'fetch') return false;
      if (networkFilter === 'sse' && item.kind !== 'sse') return false;
      if (!needle) return true;
      return (
        item.methodOrEvent.toLowerCase().includes(needle) ||
        item.urlOrChannel.toLowerCase().includes(needle) ||
        item.statusLabel.toLowerCase().includes(needle)
      );
    });
  }, [capture.entries, networkFilter, networkQuery]);

  const selectedNetworkEntry = useMemo(
    () => networkEntries.find((e) => e.id === selectedNetId) ?? null,
    [networkEntries, selectedNetId],
  );

  const hostStatePayload = useMemo(
    () => ({
      peeringEnabled,
      backendConnected,
      viewer,
      activeThread: {
        id: thread.id,
        iid: thread.iid,
        hostSite: thread.hostSite,
        status: thread.status,
        participantsCount: thread.participants.length,
        itemsCount: thread.items.length,
      },
      pendingMailHolds: mailHolds.filter(
        (h) => h.threadId === thread.id && h.status === 'pending',
      ).length,
      workers: workerResources,
      runs: threadRuns.map((r) => ({
        runId: r.runId,
        turnId: r.turnId ?? null,
        attemptId: r.attemptId ?? null,
        agent: r.agent,
        status: r.status,
        deliveryStage: r.deliveryStage ?? null,
        turnStatus: r.turnStatus ?? null,
        attemptStatus: r.attemptStatus ?? null,
        workerId: r.workerId ?? null,
        harness: r.harness ?? null,
        sessionId: r.sessionId ?? null,
        lastCheckpointSeq: r.lastCheckpointSeq ?? null,
        lastFrameSeq: r.lastFrameSeq ?? null,
        loadedFrames: r.rawFrames?.length ?? 0,
        startedAt: r.startedAt,
        claimedAt: r.claimedAt ?? null,
        finishedAt: r.finishedAt ?? null,
        leaseExpiresAt: r.leaseExpiresAt ?? null,
        cancelRequestedAt: r.cancelRequestedAt ?? null,
      })),
      workspace: {
        filesCount: (filesByThread[thread.id] ?? []).length,
        branch: gitByThread[thread.id]?.branch ?? 'main',
      },
      capture: {
        paused: capture.paused,
        liveCount: capture.entries.length,
        totalRecorded: capture.totalRecorded,
      },
    }),
    [
      peeringEnabled,
      backendConnected,
      viewer,
      thread,
      threadRuns,
      workerResources,
      mailHolds,
      filesByThread,
      gitByThread,
      capture,
    ],
  );

  const copyPayload = (id: string, payload: unknown) => {
    const text = safeJsonStringify(payload);
    void navigator.clipboard?.writeText(text).catch(() => {});
    setCopiedId(id);
    window.setTimeout(() => setCopiedId((cur) => (cur === id ? null : cur)), 1400);
  };

  const handleOpenReference = (refObj: InspectorObjectRef) => {
    setBreadcrumbs((prev) => [
      ...prev,
      {
        label: refObj.label,
        rowKey: refObj.targetRowKey,
        data: refObj.data,
      },
    ]);
    if (refObj.targetRowKey) {
      setSelectedRowKey(refObj.targetRowKey);
      const rowEl = tableScrollerRef.current?.querySelector<HTMLElement>(
        `[data-inspector-key="${CSS.escape(refObj.targetRowKey)}"]`,
      );
      rowEl?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
    if (refObj.chatTarget) {
      revealTargetInChat(refObj.chatTarget);
    }
  };

  const activeBreadcrumb = breadcrumbs[breadcrumbs.length - 1];
  const inspectedDetailValue = activeBreadcrumb ? activeBreadcrumb.data : selectedRow?.value;

  const isTurnExpanded = (turn: ProfilerTurn) => {
    const override = turnOpenMap[turn.turnSeq];
    return override !== undefined ? override : turn.defaultOpen;
  };

  const detailBounds = PANEL_SIZE_BOUNDS.devtoolsDetailHeight;
  const activeTabIndex = DEVTOOLS_TABS.indexOf(activeTab);
  const activeNetIndex = NETWORK_FILTERS.indexOf(networkFilter);

  return (
    <section
      className="cb-dt-root"
      aria-label={t('dtTitle')}
      data-testid="dsh-devtools-panel"
    >
      <header className="cb-dt-header">
        <div className="cb-dt-brand">
          <Debug size={16} aria-hidden="true" />
          <span>{t('dtTitle')}</span>
          <Tag type="cool-gray" size="sm">
            #{thread.iid}
          </Tag>
        </div>
      </header>

      <div className="cb-dt-tabs-wrap">
        <Tabs
          selectedIndex={activeTabIndex}
          onChange={({ selectedIndex }) => {
            const next = DEVTOOLS_TABS[selectedIndex];
            if (next) setActiveTab(next);
          }}
        >
          <TabList aria-label={t('dtTitle')} contained>
            <Tab data-testid="dt-tab-session-log">{t('dtTabSessionLog')}</Tab>
            <Tab data-testid="dt-tab-profiler">{t('dtTabProfiler')}</Tab>
            <Tab data-testid="dt-tab-network">{t('dtTabNetwork')}</Tab>
          </TabList>

          <TabPanels>
            {/* =============================================================== */}
            {/* TAB 1: Official Session Inspector (Raw Log / Chat Group)        */}
            {/* =============================================================== */}
            <TabPanel className="cb-dt-tab-panel">
              <div className="cb-dt-toolbar">
                <div className="cb-dt-toolbar-group">
                  <div className="cb-dt-switcher" data-testid="dt-presentation-select">
                    <Tabs
                      selectedIndex={presentation === 'session-log' ? 0 : 1}
                      onChange={({ selectedIndex }) => {
                        setPresentation(
                          selectedIndex === 1 ? 'chat-node' : 'session-log',
                        );
                        setSelectedRowKey(null);
                        setBreadcrumbs([]);
                        setPicking(false);
                      }}
                    >
                      <TabList aria-label={t('dtRawLogOption')} size="sm">
                        <Tab>{t('dtRawLogOption')}</Tab>
                        <Tab>{t('dtChatGroupOption')}</Tab>
                      </TabList>
                    </Tabs>
                  </div>

                  <Tag type="cool-gray" size="sm" title={t('dtRowsCount')}>
                    {typeFilter.trim()
                      ? `${filteredResult.matchCount} / ${rawRows.length}`
                      : rawRows.length}
                  </Tag>

                  <IconButton
                    kind={picking ? 'primary' : 'ghost'}
                    size="sm"
                    label={t('dtPickerBtnTitle')}
                    data-testid="dt-picker-btn"
                    onClick={() => {
                      setPickNotice(null);
                      setPicking((p) => !p);
                    }}
                  >
                    <CenterCircle size={16} />
                  </IconButton>

                  <Popover
                    open={filterPopoverOpen}
                    align="bottom-start"
                    onRequestClose={() => setFilterPopoverOpen(false)}
                  >
                    <IconButton
                      kind={typeFilter.trim() ? 'primary' : 'ghost'}
                      size="sm"
                      label={t('dtFilterTitle')}
                      data-testid="dt-type-filter-btn"
                      onClick={() => {
                        setFilterDraft(typeFilter);
                        setFilterPopoverOpen((o) => !o);
                      }}
                    >
                      <Filter size={16} />
                    </IconButton>
                    <PopoverContent>
                      <div className="cb-dt-popover-body">
                        <Search
                          size="sm"
                          labelText={t('dtFilterTitle')}
                          placeholder={t('dtFilterPlaceholder')}
                          value={filterDraft}
                          data-testid="dt-type-filter-input"
                          onChange={(e) => setFilterDraft(e.target.value)}
                          onClear={() => setFilterDraft('')}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter') {
                              e.preventDefault();
                              setTypeFilter(filterDraft.trim());
                              setFilterPopoverOpen(false);
                            } else if (e.key === 'Escape') {
                              setFilterPopoverOpen(false);
                            }
                          }}
                        />

                        {typeSuggestions.length > 0 && (
                          <div className="cb-dt-suggestions">
                            {typeSuggestions.map((cand) => (
                              <Button
                                key={cand}
                                kind={typeFilter === cand ? 'primary' : 'ghost'}
                                size="sm"
                                onClick={() => {
                                  setTypeFilter(cand);
                                  setFilterDraft(cand);
                                  setFilterPopoverOpen(false);
                                }}
                              >
                                {cand}
                              </Button>
                            ))}
                          </div>
                        )}

                        <div className="cb-wb-actions-end">
                          <Button
                            kind="secondary"
                            size="sm"
                            onClick={() => {
                              setTypeFilter('');
                              setFilterDraft('');
                              setFilterPopoverOpen(false);
                            }}
                          >
                            {t('dtFilterClear')}
                          </Button>
                          <Button
                            kind="primary"
                            size="sm"
                            onClick={() => {
                              setTypeFilter(filterDraft.trim());
                              setFilterPopoverOpen(false);
                            }}
                          >
                            {t('dtFilterApply')}
                          </Button>
                        </div>
                      </div>
                    </PopoverContent>
                  </Popover>
                </div>

                <div className="cb-dt-toolbar-group">
                  {typeFilter.trim() && (
                    <Button
                      kind="ghost"
                      size="sm"
                      onClick={() => {
                        setTypeFilter('');
                        setFilterDraft('');
                      }}
                    >
                      {t('dtFilterClear')}
                    </Button>
                  )}
                  <Button
                    kind={followLatest ? 'primary' : 'ghost'}
                    size="sm"
                    onClick={() => {
                      setFollowLatest(true);
                      const scroller = tableScrollerRef.current;
                      if (scroller) scroller.scrollTop = scroller.scrollHeight;
                    }}
                  >
                    {t('dtFollowLatest')}
                  </Button>
                </div>
              </div>

              {(picking || pickNotice) && (
                <InlineNotification
                  kind="info"
                  lowContrast
                  hideCloseButton
                  title={pickNotice ?? t('dtPickerHint')}
                />
              )}

              {latestTraceRun && (
                <div className="cb-dt-trace-strip">
                  <span>
                    {latestTraceRun.runId} ·{' '}
                    {latestTraceRun.deliveryStage ??
                      latestTraceRun.turnStatus ??
                      latestTraceRun.status}{' '}
                    · worker={latestTraceRun.workerId ?? 'unclaimed'} · chk=#
                    {latestTraceRun.lastCheckpointSeq ?? 0} · frames=
                    {latestTraceRun.rawFrames?.length ?? 0}/
                    {latestTraceRun.lastFrameSeq ?? latestTraceRun.rawFrames?.length ?? 0}
                  </span>
                  {backendConnected && latestTraceRun.turnId && (
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={Renew}
                      onClick={() => hydrateRunFrames(thread.id, latestTraceRun.runId)}
                    >
                      Hydrate frames
                    </Button>
                  )}
                </div>
              )}

              <div
                ref={tableScrollerRef}
                className="cb-dt-table-scroll"
                onScroll={(e) => {
                  const el = e.currentTarget;
                  const atBottom = el.scrollHeight - el.clientHeight - el.scrollTop <= 28;
                  if (!atBottom && followLatest) {
                    setFollowLatest(false);
                  }
                }}
              >
                {displayedRows.length === 0 ? (
                  <div className="cb-dt-scroll">
                    <NoDataEmptyState
                      size="sm"
                      illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                      title={t('dtTabSessionLog')}
                      subtitle={t('dtNoRecords')}
                    />
                  </div>
                ) : (
                  <Table size="xs">
                    <TableHead>
                      <TableRow>
                        <TableHeader>{t('dtColIndex')}</TableHeader>
                        <TableHeader>{t('dtColType')}</TableHeader>
                        <TableHeader>{t('dtColLoc')}</TableHeader>
                        {presentation === 'session-log' && (
                          <TableHeader>{t('dtColTime')}</TableHeader>
                        )}
                        <TableHeader>{t('dtColData')}</TableHeader>
                      </TableRow>
                    </TableHead>
                    <TableBody>
                      {displayedRows.map(({ row, isContextOnly, expanded }) => {
                        const isSelected = row.key === selectedRowKey;
                        const shownSummary =
                          !expanded && row.collapsedSummary ? row.collapsedSummary : row.summary;
                        return (
                          <TableRow
                            key={row.key}
                            data-inspector-key={row.key}
                            tabIndex={0}
                            className={[
                              'cb-dt-row',
                              isSelected ? 'is-selected' : '',
                              isContextOnly ? 'is-context-only' : '',
                            ]
                              .filter(Boolean)
                              .join(' ')}
                            onClick={() => selectAndExpandAncestors(row.key, true)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter' || e.key === ' ') {
                                e.preventDefault();
                                selectAndExpandAncestors(row.key, true);
                              }
                            }}
                          >
                            <TableCell className="cb-dt-cell-mono">{row.indexLabel}</TableCell>
                            <TableCell
                              className="cb-dt-cell-mono"
                              style={{ paddingLeft: `${6 + row.depth * 14}px` }}
                            >
                              <div className="cb-dt-type-cell">
                                {row.hasChildren ? (
                                  <button
                                    type="button"
                                    className="cb-dt-disclose-btn"
                                    aria-expanded={expanded}
                                    aria-label={expanded ? t('dtCollapseRow') : t('dtExpandRow')}
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      setDisclosures((prev) => ({
                                        ...prev,
                                        [row.key]: expanded,
                                      }));
                                    }}
                                  >
                                    {expanded ? (
                                      <ChevronDown size={14} aria-hidden="true" />
                                    ) : (
                                      <ChevronRight size={14} aria-hidden="true" />
                                    )}
                                  </button>
                                ) : (
                                  <span className="cb-dt-disclose-spacer" />
                                )}
                                <span title={row.type}>{row.type}</span>
                              </div>
                            </TableCell>
                            <TableCell className="cb-dt-cell-mono" title={row.location}>
                              {row.location}
                            </TableCell>
                            {presentation === 'session-log' && (
                              <TableCell className="cb-dt-cell-mono" title={row.time}>
                                {row.time}
                              </TableCell>
                            )}
                            <TableCell className="cb-dt-cell-data" title={shownSummary}>
                              {shownSummary}
                            </TableCell>
                          </TableRow>
                        );
                      })}
                    </TableBody>
                  </Table>
                )}
              </div>

              {selectedRow && (
                <div
                  className="cb-dt-detail"
                  style={{ height: `${detailHeight}px` }}
                  data-testid="dt-detail-pane"
                >
                  <PanelResizeHandle
                    orientation="horizontal"
                    edge="top"
                    value={detailHeight}
                    min={detailBounds.min}
                    max={detailBounds.max}
                    defaultValue={detailBounds.defaultValue}
                    ariaLabel={t('resizeDevtoolsDetailAria')}
                    onChange={onDetailHeightChange}
                  />

                  <div className="cb-dt-detail-head">
                    <div className="cb-dt-detail-crumbs">
                      <Breadcrumb noTrailingSlash>
                        {breadcrumbs.length > 0 ? (
                          breadcrumbs.map((crumb, idx) => {
                            const isCurrent = idx === breadcrumbs.length - 1;
                            if (isCurrent) {
                              return (
                                <BreadcrumbItem key={`${crumb.label}-${idx}`} isCurrentPage>
                                  {crumb.label}
                                </BreadcrumbItem>
                              );
                            }
                            return (
                              <BreadcrumbItem
                                key={`${crumb.label}-${idx}`}
                                href={`#crumb-${idx}`}
                                onClick={(e) => {
                                  e.preventDefault();
                                  setBreadcrumbs((prev) => prev.slice(0, idx + 1));
                                  if (crumb.rowKey) setSelectedRowKey(crumb.rowKey);
                                }}
                              >
                                {crumb.label}
                              </BreadcrumbItem>
                            );
                          })
                        ) : (
                          <BreadcrumbItem isCurrentPage>{selectedRow.type}</BreadcrumbItem>
                        )}
                      </Breadcrumb>
                    </div>

                    <div className="cb-wb-inline-group">
                      <IconButton
                        kind={rawJsonMode ? 'primary' : 'ghost'}
                        size="sm"
                        label="JSON"
                        onClick={() => setRawJsonMode((m) => !m)}
                      >
                        <Code size={16} />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('dtCopyJson')}
                        onClick={() => copyPayload(`row:${selectedRow.key}`, inspectedDetailValue)}
                      >
                        {copiedId === `row:${selectedRow.key}` ? (
                          <Checkmark size={16} />
                        ) : (
                          <Copy size={16} />
                        )}
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('dtCloseDetail')}
                        onClick={() => {
                          setSelectedRowKey(null);
                          setBreadcrumbs([]);
                        }}
                      >
                        <Close size={16} />
                      </IconButton>
                    </div>
                  </div>

                  {selectedRow.references.length > 0 && breadcrumbs.length <= 1 && (
                    <div className="cb-dt-ref-strip">
                      {selectedRow.references.map((refItem, idx) => (
                        <Button
                          key={`${refItem.label}-${idx}`}
                          kind="ghost"
                          size="sm"
                          renderIcon={ChevronRight}
                          onClick={() => handleOpenReference(refItem)}
                        >
                          {refItem.label}
                        </Button>
                      ))}
                    </div>
                  )}

                  <div className="cb-dt-detail-scroll">
                    {rawJsonMode ? (
                      <CodeSnippet type="multi" wrapText copyButtonDescription={t('dtCopyJson')}>
                        {safeJsonStringify(inspectedDetailValue)}
                      </CodeSnippet>
                    ) : (
                      <JsonNodeView value={inspectedDetailValue} depth={0} />
                    )}
                  </div>
                </div>
              )}
            </TabPanel>

            {/* =============================================================== */}
            {/* TAB 2: Runtime Profiler + Carbon Stacked Bar Chart              */}
            {/* =============================================================== */}
            <TabPanel className="cb-dt-tab-panel">
              <div className="cb-dt-scroll">
                <div className="cb-dt-prof-bar">
                  <IconIndicator
                    kind={profiler.traceComplete ? 'succeeded' : 'in-progress'}
                    label={profiler.traceComplete ? t('dtTraceComplete') : t('dtTraceLive')}
                  />

                  <div className="cb-dt-prof-toggles">
                    <Checkbox
                      id={`dt-show-delta-${thread.id}`}
                      labelText={t('dtShowContextDelta')}
                      checked={showContextDelta}
                      onChange={(_, { checked }) => setShowContextDelta(checked)}
                    />
                    <Checkbox
                      id={`dt-show-events-${thread.id}`}
                      labelText={t('dtShowEventRows')}
                      checked={showEventRows}
                      onChange={(_, { checked }) => setShowEventRows(checked)}
                    />
                  </div>
                </div>

                {profiler.turns.length === 0 ? (
                  <NoDataEmptyState
                    size="sm"
                    illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                    title={t('dtTabProfiler')}
                    subtitle={t('dtNoProfilerRuns')}
                  />
                ) : (
                  <>
                    {/* Summary 3-Card Group */}
                    <div className="cb-dt-summary-grid">
                      <Tile className="cb-wb-card">
                        <span className="cb-wb-section-label">{t('dtSummaryExecution')}</span>
                        <div className="cb-dt-kv-list">
                          <div className="cb-dt-kv-row">
                            <span>{t('dshTurnsLabel')}</span>
                            <strong>{profiler.execution.turns}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dshStepsLabel')}</span>
                            <strong>
                              {profiler.execution.steps}
                              {profiler.execution.stepsRunning > 0
                                ? ` (${profiler.execution.stepsRunning}▶)`
                                : ''}
                            </strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dshToolsLabel')}</span>
                            <strong>
                              {profiler.execution.toolCalls}
                              {profiler.execution.toolErrors > 0
                                ? ` (${profiler.execution.toolErrors}!)`
                                : ''}
                            </strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtErrorsLabel')}</span>
                            <strong>
                              {profiler.execution.stepErrors + profiler.execution.toolErrors}
                            </strong>
                          </div>
                        </div>
                      </Tile>

                      <Tile className="cb-wb-card">
                        <span className="cb-wb-section-label">{t('dtSummaryPerformance')}</span>
                        <div className="cb-dt-kv-list">
                          <div className="cb-dt-kv-row">
                            <span>{t('dtModelWallLabel')}</span>
                            <strong>{formatProfilerMs(profiler.performance.modelMs)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtToolWallLabel')}</span>
                            <strong>{formatProfilerMs(profiler.performance.toolMs)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtAvgTtftLabel')}</span>
                            <strong>{formatProfilerMs(profiler.performance.avgFirstMs)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtWallTimeLabel')}</span>
                            <strong>{formatProfilerMs(profiler.performance.wallMs)}</strong>
                          </div>
                        </div>
                      </Tile>

                      <Tile className="cb-wb-card">
                        <span className="cb-wb-section-label">{t('dtSummaryTokens')}</span>
                        <div className="cb-dt-kv-list">
                          <div className="cb-dt-kv-row">
                            <span>{t('dtInputLabel')}</span>
                            <strong>{formatCompactTokens(profiler.tokens.input)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtOutputLabel')}</span>
                            <strong>{formatCompactTokens(profiler.tokens.output)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtCacheReadLabel')}</span>
                            <strong>{formatCompactTokens(profiler.tokens.cacheRead)}</strong>
                          </div>
                          <div className="cb-dt-kv-row">
                            <span>{t('dtCacheReuseLabel')}</span>
                            <strong>{profiler.tokens.cacheReusePct}%</strong>
                          </div>
                        </div>
                      </Tile>
                    </div>

                    {/* Profiled Turns Carbon Stacked Bar Chart */}
                    {profilerChartData.length > 0 && (
                      <Tile className="cb-wb-card">
                        <div className="cb-wb-card-head">
                          <span className="cb-wb-card-title">
                            {profilerChartMetric === 'latency'
                              ? t('dtSummaryPerformance')
                              : t('dtSummaryTokens')}
                          </span>
                        </div>
                        <Tabs
                          selectedIndex={profilerChartMetric === 'latency' ? 0 : 1}
                          onChange={({ selectedIndex }) =>
                            setProfilerChartMetric(
                              selectedIndex === 1 ? 'tokens' : 'latency',
                            )
                          }
                        >
                          <TabList
                            aria-label={t('dtSummaryPerformance')}
                            size="sm"
                          >
                            <Tab>{t('dtSummaryPerformance')}</Tab>
                            <Tab>{t('dtSummaryTokens')}</Tab>
                          </TabList>
                        </Tabs>
                        <div className="cb-wb-chart-box">
                          <CarbonStackedBarChart data={profilerChartData} height="190px" />
                        </div>
                      </Tile>
                    )}

                    {/* Expandable Turn / Step Rows */}
                    <div className="cb-wb-stack">
                      {profiler.turns.map((turn) => {
                        const open = isTurnExpanded(turn);
                        return (
                          <section key={turn.turnSeq} className="cb-dt-turn-card">
                            <button
                              type="button"
                              className="cb-dt-turn-trigger"
                              aria-expanded={open}
                              onClick={() =>
                                setTurnOpenMap((prev) => ({
                                  ...prev,
                                  [turn.turnSeq]: !open,
                                }))
                              }
                            >
                              {open ? (
                                <ChevronDown size={16} aria-hidden="true" />
                              ) : (
                                <ChevronRight size={16} aria-hidden="true" />
                              )}
                              <strong className="cb-wb-mono">
                                Turn {turn.turnSeq}
                                {turn.triggerPostSeq !== null ? ` · #${turn.triggerPostSeq}` : ''}
                              </strong>
                              <IconIndicator
                                compact
                                kind={mapProfilerStatusToIndicator(turn.status)}
                                label={turn.status}
                              />
                              <span className="cb-dt-turn-preview">{turn.triggerPreview}</span>
                              <span className="cb-dt-turn-meta">
                                {turn.stepCount}S · {turn.toolCount}T ·{' '}
                                {formatProfilerMs(turn.wallMs)}
                              </span>
                            </button>

                            {open && (
                              <Layer withBackground>
                                <div className="cb-dt-turn-steps">
                                  {turn.steps.map((step) => (
                                    <div
                                      key={step.runId}
                                      className={`cb-dt-step${step.status === 'running' ? ' is-running' : ''}`}
                                    >
                                      <div className="cb-wb-row-between">
                                        <div className="cb-wb-row-wrap">
                                          <Tag type="cool-gray" size="sm">
                                            S{step.stepNum}
                                          </Tag>
                                          <IconIndicator
                                            kind={mapProfilerStatusToIndicator(step.status)}
                                            label={step.agentName}
                                          />
                                          <span className="cb-wb-card-sub">{step.model}</span>
                                        </div>
                                        <span className="cb-wb-mono">
                                          {formatProfilerMs(step.wallMs)}
                                        </span>
                                      </div>

                                      {/* Multi-lane Model & Tool Timeline */}
                                      {step.laneItems.length > 0 && (
                                        <div className="cb-dt-timeline">
                                          <div className="cb-dt-ruler">
                                            <span>0ms</span>
                                            {step.ticks.map((tk) => (
                                              <span
                                                key={tk.atMs}
                                                style={{ left: `${tk.pct}%` } as CSSProperties}
                                              >
                                                {tk.label}
                                              </span>
                                            ))}
                                          </div>
                                          <div className="cb-dt-lanes">
                                            {Array.from({ length: step.laneCount }).map(
                                              (_, laneIdx) => (
                                                <div key={laneIdx} className="cb-dt-lane">
                                                  {step.laneItems
                                                    .filter((item) => item.lane === laneIdx)
                                                    .map((item) => (
                                                      <div
                                                        key={item.span.id}
                                                        className={[
                                                          'cb-dt-span-bar',
                                                          item.span.kind === 'tool'
                                                            ? 'is-tool'
                                                            : '',
                                                          item.span.error ? 'is-error' : '',
                                                        ]
                                                          .filter(Boolean)
                                                          .join(' ')}
                                                        style={{
                                                          left: `${item.leftPct}%`,
                                                          width: `${item.widthPct}%`,
                                                        }}
                                                        title={`${item.span.label} (${formatProfilerMs(item.span.durationMs)})`}
                                                      >
                                                        <span>{item.span.label}</span>
                                                      </div>
                                                    ))}
                                                </div>
                                              ),
                                            )}
                                          </div>
                                        </div>
                                      )}

                                      <div className="cb-dt-step-metrics">
                                        <span>
                                          <b>TTFT</b> {formatProfilerMs(step.ttftMs)}
                                        </span>
                                        <span>
                                          <b>{t('dtModelWallShort')}</b>{' '}
                                          {formatProfilerMs(step.modelMs)}
                                        </span>
                                        <span>
                                          <b>{t('dtToolWallShort')}</b>{' '}
                                          {formatProfilerMs(step.toolMs)}
                                        </span>
                                        <span>
                                          <b>Ctx</b> {formatCompactTokens(step.contextTokens)}
                                          {showContextDelta && (
                                            <em
                                              className={
                                                step.contextDeltaTokens < 0
                                                  ? 'cb-dt-delta-neg'
                                                  : 'cb-dt-delta-pos'
                                              }
                                            >
                                              {' '}
                                              ({step.contextDeltaTokens >= 0 ? '+' : ''}
                                              {formatCompactTokens(step.contextDeltaTokens)})
                                            </em>
                                          )}
                                        </span>
                                        <span>
                                          <b>Out</b> {formatCompactTokens(step.outputTokens)}
                                        </span>
                                        <span>
                                          <b>Cache</b> {step.cacheReusePct}%
                                        </span>
                                        {step.throughputTps !== null && (
                                          <span>
                                            <b>TPS</b> {step.throughputTps}
                                          </span>
                                        )}
                                      </div>

                                      {step.tools.length > 0 && (
                                        <div className="cb-wb-row-wrap">
                                          {step.tools.map((tool) => (
                                            <Tag
                                              key={tool.id}
                                              type={tool.error ? 'red' : 'cool-gray'}
                                              size="sm"
                                            >
                                              {tool.name} ·{' '}
                                              {tool.running
                                                ? '…'
                                                : formatProfilerMs(tool.durationMs)}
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
                                <Tag type="cool-gray" size="sm">
                                  {ev.label}
                                </Tag>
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
            </TabPanel>

            {/* =============================================================== */}
            {/* TAB 3: Captured Host/Client Fetch + SSE + Runtime Host State    */}
            {/* =============================================================== */}
            <TabPanel className="cb-dt-tab-panel">
              <div className="cb-dt-toolbar">
                <div className="cb-dt-net-switcher">
                  <Tabs
                    selectedIndex={activeNetIndex}
                    onChange={({ selectedIndex }) => {
                      const next = NETWORK_FILTERS[selectedIndex ?? 0];
                      if (next) setNetworkFilter(next);
                    }}
                  >
                    <TabList aria-label={t('dtNetAll')} size="sm">
                      <Tab data-testid="dt-net-filter-all">{t('dtNetAll')}</Tab>
                      <Tab data-testid="dt-net-filter-fetch">Fetch</Tab>
                      <Tab data-testid="dt-net-filter-sse">SSE</Tab>
                      <Tab data-testid="dt-net-filter-state">
                        {t('dtHostStateTab')}
                      </Tab>
                    </TabList>
                  </Tabs>
                </div>

                {networkFilter !== 'state' && (
                  <div className="cb-dt-toolbar-group">
                    <div className="cb-dt-search-box">
                      <Search
                        size="sm"
                        labelText={t('dtNetFilterPlaceholder')}
                        placeholder={t('dtNetFilterPlaceholder')}
                        value={networkQuery}
                        onChange={(e) => setNetworkQuery(e.target.value)}
                        onClear={() => setNetworkQuery('')}
                      />
                    </div>
                    <IconButton
                      kind={capture.paused ? 'primary' : 'ghost'}
                      size="sm"
                      label={capture.paused ? t('dtResumeCapture') : t('dtPauseCapture')}
                      onClick={() => setDevtoolsCapturePaused(!capture.paused)}
                    >
                      {capture.paused ? <Play size={16} /> : <Pause size={16} />}
                    </IconButton>
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={t('dtClearCapture')}
                      onClick={() => {
                        clearDevtoolsCapture();
                        setSelectedNetId(null);
                      }}
                    >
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
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('dtCopyJson')}
                        onClick={() => copyPayload('host-state', hostStatePayload)}
                      >
                        {copiedId === 'host-state' ? <Checkmark size={16} /> : <Copy size={16} />}
                      </IconButton>
                    </div>
                    <JsonNodeView value={hostStatePayload} depth={0} />
                  </Tile>
                </div>
              ) : (
                <>
                  <div className="cb-dt-table-scroll">
                    {networkEntries.length === 0 ? (
                      <div className="cb-dt-scroll">
                        <NoDataEmptyState
                          size="sm"
                          illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
                          title={t('dtTabNetwork')}
                          subtitle={t('dtNetEmpty')}
                        />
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
                            <TableRow
                              key={entry.id}
                              tabIndex={0}
                              className={`cb-dt-row${entry.id === selectedNetId ? ' is-selected' : ''}`}
                              onClick={() => setSelectedNetId(entry.id)}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter' || e.key === ' ') {
                                  e.preventDefault();
                                  setSelectedNetId(entry.id);
                                }
                              }}
                            >
                              <TableCell className="cb-dt-cell-mono">
                                <Tag
                                  type={entry.kind === 'sse' ? 'purple' : 'blue'}
                                  size="sm"
                                >
                                  {entry.methodOrEvent}
                                </Tag>
                              </TableCell>
                              <TableCell className="cb-dt-cell-data cb-dt-cell-mono" title={entry.urlOrChannel}>
                                {entry.urlOrChannel}
                              </TableCell>
                              <TableCell
                                className={`cb-dt-cell-mono${!entry.ok ? ' cb-dt-cell-err' : ''}`}
                                title={entry.statusLabel}
                              >
                                <IconIndicator
                                  kind={entry.ok ? 'succeeded' : 'failed'}
                                  label={entry.statusLabel}
                                />
                              </TableCell>
                              <TableCell className="cb-dt-cell-mono">
                                {entry.durationMs !== null
                                  ? `${entry.durationMs}ms`
                                  : `${entry.sizeBytes}B`}
                              </TableCell>
                              <TableCell className="cb-dt-cell-mono">{entry.timeShort}</TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    )}
                  </div>

                  {selectedNetworkEntry && (
                    <div className="cb-dt-detail" style={{ height: `${detailHeight}px` }}>
                      <PanelResizeHandle
                        orientation="horizontal"
                        edge="top"
                        value={detailHeight}
                        min={detailBounds.min}
                        max={detailBounds.max}
                        defaultValue={detailBounds.defaultValue}
                        ariaLabel={t('resizeDevtoolsDetailAria')}
                        onChange={onDetailHeightChange}
                      />
                      <div className="cb-dt-detail-head">
                        <span className="cb-wb-card-sub">
                          {selectedNetworkEntry.methodOrEvent} {selectedNetworkEntry.urlOrChannel}
                        </span>
                        <div className="cb-wb-inline-group">
                          <IconButton
                            kind="ghost"
                            size="sm"
                            label={t('dtCopyJson')}
                            onClick={() =>
                              copyPayload(`net:${selectedNetworkEntry.id}`, {
                                requestHeaders: selectedNetworkEntry.requestHeaders,
                                requestBody: selectedNetworkEntry.requestBody,
                                responseBody: selectedNetworkEntry.responseBody,
                              })
                            }
                          >
                            {copiedId === `net:${selectedNetworkEntry.id}` ? (
                              <Checkmark size={16} />
                            ) : (
                              <Copy size={16} />
                            )}
                          </IconButton>
                          <IconButton
                            kind="ghost"
                            size="sm"
                            label={t('dtCloseDetail')}
                            onClick={() => setSelectedNetId(null)}
                          >
                            <Close size={16} />
                          </IconButton>
                        </div>
                      </div>
                      <div className="cb-dt-detail-scroll">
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
                      </div>
                    </div>
                  )}
                </>
              )}
            </TabPanel>
          </TabPanels>
        </Tabs>
      </div>

      {/* Crosshair Picking Mask Over Center Chat Column */}
      {picking &&
        (() => {
          const centerRect =
            typeof document !== 'undefined'
              ? document.querySelector<HTMLElement>('.gl-center')?.getBoundingClientRect()
              : undefined;
          return (
            <div
              className="dsh-dt-pick-mask"
              style={
                centerRect
                  ? {
                      top: `${centerRect.top}px`,
                      left: `${centerRect.left}px`,
                      width: `${centerRect.width}px`,
                      height: `${centerRect.height}px`,
                    }
                  : undefined
              }
              aria-hidden="true"
            />
          );
        })()}
      {picking && pickRect && (
        <div
          className="dsh-dt-pick-box"
          style={{
            top: `${pickRect.top}px`,
            left: `${pickRect.left}px`,
            width: `${pickRect.width}px`,
            height: `${pickRect.height}px`,
          }}
          aria-hidden="true"
        />
      )}
      {revealRect && (
        <div
          className="dsh-dt-reveal-box"
          style={{
            top: `${revealRect.top}px`,
            left: `${revealRect.left}px`,
            width: `${revealRect.width}px`,
            height: `${revealRect.height}px`,
          }}
          aria-hidden="true"
        />
      )}
    </section>
  );
}

export default DshDevtoolsSidebar;
