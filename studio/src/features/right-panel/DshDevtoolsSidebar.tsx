import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from 'react';
import {
  Activity,
  Bug,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Crosshair,
  Filter,
  ListTree,
  Network,
  Pause,
  Play,
  Trash2,
  X,
} from 'lucide-react';
import {
  buildDemoCaptureFallback,
  clearDevtoolsCapture,
  setDevtoolsCapturePaused,
  useDevtoolsCapture,
  type DevtoolsNetworkEntry,
} from '../../api/devtoolsRecorder';
import { useStudio } from '../../api/studioContext';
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

export interface DshDevtoolsSidebarProps {
  thread: Thread;
  detailHeight: number;
  onDetailHeightChange: (next: number) => void;
}

type DevtoolsTab = 'session-log' | 'profiler' | 'network';
type NetworkSubFilter = 'all' | 'fetch' | 'sse' | 'state';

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
      <div className="dsh-dt-tree-leaf" style={{ paddingLeft: `${depth * 14}px` }}>
        {name !== undefined && <span className="dsh-dt-tree-key">{name}: </span>}
        <span className={`dsh-dt-tree-val ${valCls}`}>{valStr}</span>
      </div>
    );
  }

  const isArr = Array.isArray(value);
  const entries = isArr
    ? value.map((item, idx) => [String(idx), item] as const)
    : Object.entries(value as Record<string, unknown>);
  const summaryLabel = isArr ? `Array(${entries.length})` : `{${entries.length}}`;

  return (
    <div className="dsh-dt-tree-branch">
      <button
        type="button"
        className="dsh-dt-tree-toggle"
        style={{ paddingLeft: `${depth * 14}px` }}
        aria-expanded={!collapsed}
        onClick={() => setCollapsed((c) => !c)}
      >
        {collapsed ? (
          <ChevronRight size={11} aria-hidden="true" />
        ) : (
          <ChevronDown size={11} aria-hidden="true" />
        )}
        {name !== undefined && <span className="dsh-dt-tree-key">{name}: </span>}
        <span className="dsh-dt-tree-meta">{summaryLabel}</span>
      </button>
      {!collapsed &&
        (entries.length === 0 ? (
          <div
            className="dsh-dt-tree-leaf is-muted"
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

  // --- Tab 3: Network & Host State ---
  const capture = useDevtoolsCapture();
  const [networkFilter, setNetworkFilter] = useState<NetworkSubFilter>('all');
  const [networkQuery, setNetworkQuery] = useState('');
  const [selectedNetId, setSelectedNetId] = useState<number | null>(null);

  const tableScrollerRef = useRef<HTMLDivElement | null>(null);
  const filterWrapRef = useRef<HTMLDivElement | null>(null);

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
      if (!run.turnId) continue;
      const loaded = run.rawFrames?.length ?? 0;
      const knownTotal = run.lastFrameSeq ?? 0;
      if (loaded < knownTotal || (run.status === 'running' && loaded === 0)) {
        hydrateRunFrames(thread.id, run.runId);
      }
    }
  }, [backendConnected, hydrateRunFrames, thread.id, threadRuns]);

  // Close Type Filter popover on outside click / Escape
  useEffect(() => {
    if (!filterPopoverOpen) return;
    const onDown = (e: MouseEvent) => {
      if (filterWrapRef.current && !filterWrapRef.current.contains(e.target as Node)) {
        setFilterPopoverOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setFilterPopoverOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [filterPopoverOpen]);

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
          next[pKey] = false; // false => not collapsed => expanded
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

  // --- Tab 3 Network Data ---
  const networkEntries: DevtoolsNetworkEntry[] = useMemo(() => {
    const base =
      capture.entries.length > 0 || backendConnected || !import.meta.env.DEV
        ? [...capture.entries]
        : buildDemoCaptureFallback(thread, viewer);
    const needle = networkQuery.trim().toLowerCase();
    return base.filter((item) => {
      if (networkFilter === 'fetch' && item.kind !== 'fetch') return false;
      if (networkFilter === 'sse' && item.kind !== 'sse') return false;
      if (!needle) return true;
      return (
        item.methodOrEvent.toLowerCase().includes(needle) ||
        item.urlOrChannel.toLowerCase().includes(needle) ||
        item.statusLabel.toLowerCase().includes(needle)
      );
    });
  }, [capture.entries, backendConnected, thread, viewer, networkFilter, networkQuery]);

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

  return (
    <section
      className="dsh-dt-root"
      aria-label={t('dtTitle')}
      data-testid="dsh-devtools-panel"
    >
      {/* Top DevTools Header + Segmented View Tabs */}
      <header className="dsh-dt-head">
        <div className="dsh-dt-brand">
          <Bug size={14} aria-hidden="true" />
          <strong>{t('dtTitle')}</strong>
          <span className="gl-badge neutral mono">#{thread.iid}</span>
        </div>

        <div className="dsh-dt-tabs" role="tablist" aria-label={t('dtTitle')}>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === 'session-log'}
            className={`dsh-dt-tab${activeTab === 'session-log' ? ' is-active' : ''}`}
            data-testid="dt-tab-session-log"
            onClick={() => setActiveTab('session-log')}
          >
            <ListTree size={12} aria-hidden="true" />
            <span>{t('dtTabSessionLog')}</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={activeTab === 'profiler'}
            className={`dsh-dt-tab${activeTab === 'profiler' ? ' is-active' : ''}`}
            data-testid="dt-tab-profiler"
            onClick={() => setActiveTab('profiler')}
          >
            <Activity size={12} aria-hidden="true" />
            <span>{t('dtTabProfiler')}</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={activeTab === 'network'}
            className={`dsh-dt-tab${activeTab === 'network' ? ' is-active' : ''}`}
            data-testid="dt-tab-network"
            onClick={() => setActiveTab('network')}
          >
            <Network size={12} aria-hidden="true" />
            <span>{t('dtTabNetwork')}</span>
          </button>
        </div>
      </header>

      {/* ===================================================================== */}
      {/* TAB 1: Official Session Inspector (Raw Log / Chat Group + Details)    */}
      {/* ===================================================================== */}
      {activeTab === 'session-log' && (
        <div className="dsh-dt-body">
          <div className="dsh-dt-toolbar">
            <div className="dsh-dt-toolbar-left">
              <select
                className="dsh-dt-select"
                aria-label={t('dtViewPresentation')}
                data-testid="dt-presentation-select"
                value={presentation}
                onChange={(e) => {
                  setPresentation(
                    e.target.value === 'chat-node' ? 'chat-node' : 'session-log',
                  );
                  setSelectedRowKey(null);
                  setBreadcrumbs([]);
                  setPicking(false);
                }}
              >
                <option value="session-log">{t('dtRawLogOption')}</option>
                <option value="chat-node">{t('dtChatGroupOption')}</option>
              </select>

              <span className="gl-badge mono" title={t('dtRowsCount')}>
                {typeFilter.trim()
                  ? `${filteredResult.matchCount} / ${rawRows.length}`
                  : rawRows.length}
              </span>

              <button
                type="button"
                className={`dsh-dt-icon-btn${picking ? ' is-active' : ''}`}
                aria-pressed={picking}
                aria-label={t('dtPickerBtnTitle')}
                title={t('dtPickerBtnTitle')}
                data-testid="dt-picker-btn"
                onClick={() => {
                  setPickNotice(null);
                  setPicking((p) => !p);
                }}
              >
                <Crosshair size={13} aria-hidden="true" />
              </button>
            </div>

            <div className="dsh-dt-toolbar-right">
              {typeFilter.trim() && (
                <button
                  type="button"
                  className="dsh-dt-mini-btn"
                  onClick={() => {
                    setTypeFilter('');
                    setFilterDraft('');
                  }}
                >
                  {t('dtFilterClear')}
                </button>
              )}
              <button
                type="button"
                className={`dsh-dt-mini-btn${followLatest ? ' is-active' : ''}`}
                onClick={() => {
                  setFollowLatest(true);
                  const scroller = tableScrollerRef.current;
                  if (scroller) scroller.scrollTop = scroller.scrollHeight;
                }}
              >
                {t('dtFollowLatest')}
              </button>
            </div>
          </div>

          {(picking || pickNotice) && (
            <div className="dsh-dt-notice" role="status">
              {pickNotice ?? t('dtPickerHint')}
            </div>
          )}

          {latestTraceRun && (
            <div
              className="dsh-dt-notice mono"
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                flexWrap: 'wrap',
              }}
            >
              <span>
                {latestTraceRun.runId} ·{' '}
                {latestTraceRun.deliveryStage ??
                  latestTraceRun.turnStatus ??
                  latestTraceRun.status}{' '}
                · worker={latestTraceRun.workerId ?? 'unclaimed'} · chk=#
                {latestTraceRun.lastCheckpointSeq ?? 0} · frames=
                {latestTraceRun.rawFrames?.length ?? 0}/
                {latestTraceRun.lastFrameSeq ??
                  latestTraceRun.rawFrames?.length ??
                  0}
              </span>
              {backendConnected && latestTraceRun.turnId && (
                <button
                  type="button"
                  className="dsh-dt-mini-btn"
                  onClick={() => hydrateRunFrames(thread.id, latestTraceRun.runId)}
                >
                  Hydrate frames
                </button>
              )}
            </div>
          )}

          <div
            ref={tableScrollerRef}
            className="dsh-dt-table-scroll"
            onScroll={(e) => {
              const el = e.currentTarget;
              const atBottom = el.scrollHeight - el.clientHeight - el.scrollTop <= 28;
              if (!atBottom && followLatest) {
                setFollowLatest(false);
              }
            }}
          >
            {displayedRows.length === 0 ? (
              <div className="dsh-dt-empty">{t('dtNoRecords')}</div>
            ) : (
              <table className="dsh-dt-table">
                <thead>
                  <tr>
                    <th className="col-idx">{t('dtColIndex')}</th>
                    <th className="col-type">
                      <div className="dsh-dt-type-th" ref={filterWrapRef}>
                        <span>{t('dtColType')}</span>
                        <button
                          type="button"
                          className={`dsh-dt-filter-btn${typeFilter.trim() ? ' is-active' : ''}`}
                          aria-expanded={filterPopoverOpen}
                          aria-label={t('dtFilterTitle')}
                          title={t('dtFilterTitle')}
                          data-testid="dt-type-filter-btn"
                          onClick={() => {
                            setFilterDraft(typeFilter);
                            setFilterPopoverOpen((o) => !o);
                          }}
                        >
                          <Filter size={11} aria-hidden="true" />
                        </button>

                        {filterPopoverOpen && (
                          <div
                            className="dsh-dt-filter-pop"
                            role="dialog"
                            aria-label={t('dtFilterTitle')}
                          >
                            <input
                              type="text"
                              className="dsh-dt-filter-input mono"
                              value={filterDraft}
                              placeholder={t('dtFilterPlaceholder')}
                              data-testid="dt-type-filter-input"
                              autoFocus
                              onChange={(e) => setFilterDraft(e.target.value)}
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
                              <div className="dsh-dt-filter-list">
                                {typeSuggestions.map((cand) => (
                                  <button
                                    key={cand}
                                    type="button"
                                    className="dsh-dt-filter-cand mono"
                                    onClick={() => {
                                      setTypeFilter(cand);
                                      setFilterDraft(cand);
                                      setFilterPopoverOpen(false);
                                    }}
                                  >
                                    {cand}
                                  </button>
                                ))}
                              </div>
                            )}
                            <div className="dsh-dt-filter-actions">
                              <button
                                type="button"
                                className="dsh-dt-mini-btn"
                                onClick={() => {
                                  setTypeFilter('');
                                  setFilterDraft('');
                                  setFilterPopoverOpen(false);
                                }}
                              >
                                {t('dtFilterClear')}
                              </button>
                              <button
                                type="button"
                                className="dsh-dt-mini-btn is-active"
                                onClick={() => {
                                  setTypeFilter(filterDraft.trim());
                                  setFilterPopoverOpen(false);
                                }}
                              >
                                {t('dtFilterApply')}
                              </button>
                            </div>
                          </div>
                        )}
                      </div>
                    </th>
                    <th className="col-loc">{t('dtColLoc')}</th>
                    {presentation === 'session-log' && (
                      <th className="col-time">{t('dtColTime')}</th>
                    )}
                    <th className="col-data">{t('dtColData')}</th>
                  </tr>
                </thead>
                <tbody>
                  {displayedRows.map(({ row, isContextOnly, expanded }) => {
                    const isSelected = row.key === selectedRowKey;
                    const shownSummary =
                      !expanded && row.collapsedSummary ? row.collapsedSummary : row.summary;
                    return (
                      <tr
                        key={row.key}
                        data-inspector-key={row.key}
                        className={[
                          isSelected ? 'is-selected' : '',
                          isContextOnly ? 'is-context-only' : '',
                        ]
                          .filter(Boolean)
                          .join(' ')}
                        onClick={() => selectAndExpandAncestors(row.key, true)}
                      >
                        <td className="col-idx mono">{row.indexLabel}</td>
                        <td
                          className="col-type mono"
                          style={{ paddingLeft: `${6 + row.depth * 14}px` }}
                        >
                          <div className="dsh-dt-type-cell">
                            {row.hasChildren ? (
                              <button
                                type="button"
                                className="dsh-dt-disclose"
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
                                {expanded ? '▾' : '▸'}
                              </button>
                            ) : (
                              <span className="dsh-dt-disclose-spacer" />
                            )}
                            <span className="dsh-dt-type-label" title={row.type}>
                              {row.type}
                            </span>
                          </div>
                        </td>
                        <td className="col-loc mono" title={row.location}>
                          {row.location}
                        </td>
                        {presentation === 'session-log' && (
                          <td className="col-time mono" title={row.time}>
                            {row.time}
                          </td>
                        )}
                        <td className="col-data" title={shownSummary}>
                          {shownSummary}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>

          {selectedRow && (
            <div
              className="dsh-dt-detail"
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

              <div className="dsh-dt-detail-head">
                <div className="dsh-dt-breadcrumbs">
                  {breadcrumbs.length > 0 ? (
                    breadcrumbs.map((crumb, idx) => (
                      <Fragment key={`${crumb.label}-${idx}`}>
                        {idx > 0 && <span className="dsh-dt-crumb-sep">/</span>}
                        <button
                          type="button"
                          className={`dsh-dt-crumb${idx === breadcrumbs.length - 1 ? ' is-current' : ''}`}
                          disabled={idx === breadcrumbs.length - 1}
                          onClick={() => {
                            setBreadcrumbs((prev) => prev.slice(0, idx + 1));
                            if (crumb.rowKey) setSelectedRowKey(crumb.rowKey);
                          }}
                        >
                          {crumb.label}
                        </button>
                      </Fragment>
                    ))
                  ) : (
                    <span className="mono">{selectedRow.type}</span>
                  )}
                </div>

                <div className="dsh-dt-detail-actions">
                  <button
                    type="button"
                    className="dsh-dt-icon-btn"
                    title={t('dtCopyJson')}
                    aria-label={t('dtCopyJson')}
                    onClick={() => copyPayload(`row:${selectedRow.key}`, inspectedDetailValue)}
                  >
                    {copiedId === `row:${selectedRow.key}` ? (
                      <Check size={12} aria-hidden="true" />
                    ) : (
                      <Copy size={12} aria-hidden="true" />
                    )}
                  </button>
                  <button
                    type="button"
                    className="dsh-dt-icon-btn"
                    title={t('dtCloseDetail')}
                    aria-label={t('dtCloseDetail')}
                    onClick={() => {
                      setSelectedRowKey(null);
                      setBreadcrumbs([]);
                    }}
                  >
                    <X size={13} aria-hidden="true" />
                  </button>
                </div>
              </div>

              {selectedRow.references.length > 0 && breadcrumbs.length <= 1 && (
                <div className="dsh-dt-ref-strip">
                  {selectedRow.references.map((refItem, idx) => (
                    <button
                      key={`${refItem.label}-${idx}`}
                      type="button"
                      className="dsh-dt-ref-chip mono"
                      onClick={() => handleOpenReference(refItem)}
                    >
                      <span>{refItem.label}</span>
                      <ChevronRight size={10} aria-hidden="true" />
                    </button>
                  ))}
                </div>
              )}

              <div className="dsh-dt-detail-scroll mono">
                <JsonNodeView value={inspectedDetailValue} depth={0} />
              </div>
            </div>
          )}
        </div>
      )}

      {/* ===================================================================== */}
      {/* TAB 2: izz-BLUE/dsh-devtools + client-ui-stats Runtime Profiler        */}
      {/* ===================================================================== */}
      {activeTab === 'profiler' && (
        <div className="dsh-dt-scroll">
          <div className="dsh-dt-prof-bar">
            <span className={`dsh-dt-trace-pill${profiler.traceComplete ? ' is-complete' : ' is-live'}`}>
              <span className="dsh-dt-trace-dot" />
              {profiler.traceComplete ? t('dtTraceComplete') : t('dtTraceLive')}
            </span>

            <div className="dsh-dt-prof-toggles">
              <label className="dsh-dt-check">
                <input
                  type="checkbox"
                  checked={showContextDelta}
                  onChange={(e) => setShowContextDelta(e.target.checked)}
                />
                <span>{t('dtShowContextDelta')}</span>
              </label>
              <label className="dsh-dt-check">
                <input
                  type="checkbox"
                  checked={showEventRows}
                  onChange={(e) => setShowEventRows(e.target.checked)}
                />
                <span>{t('dtShowEventRows')}</span>
              </label>
            </div>
          </div>

          {profiler.turns.length === 0 ? (
            <div className="dsh-dt-empty">{t('dtNoProfilerRuns')}</div>
          ) : (
            <>
              {/* Summary 3-Card Group: Execution / Performance / Tokens */}
              <div className="dsh-dt-summary-grid">
                <section className="dsh-dt-summary-card">
                  <div className="dsh-dt-summary-title">{t('dtSummaryExecution')}</div>
                  <div className="dsh-dt-kv-list mono">
                    <div>
                      <span>{t('dshTurnsLabel')}</span>
                      <strong>{profiler.execution.turns}</strong>
                    </div>
                    <div>
                      <span>{t('dshStepsLabel')}</span>
                      <strong>
                        {profiler.execution.steps}
                        {profiler.execution.stepsRunning > 0
                          ? ` (${profiler.execution.stepsRunning}▶)`
                          : ''}
                      </strong>
                    </div>
                    <div>
                      <span>{t('dshToolsLabel')}</span>
                      <strong>
                        {profiler.execution.toolCalls}
                        {profiler.execution.toolErrors > 0
                          ? ` (${profiler.execution.toolErrors}!)`
                          : ''}
                      </strong>
                    </div>
                    <div>
                      <span>{t('dtErrorsLabel')}</span>
                      <strong>
                        {profiler.execution.stepErrors + profiler.execution.toolErrors}
                      </strong>
                    </div>
                  </div>
                </section>

                <section className="dsh-dt-summary-card">
                  <div className="dsh-dt-summary-title">{t('dtSummaryPerformance')}</div>
                  <div className="dsh-dt-kv-list mono">
                    <div>
                      <span>{t('dtModelWallLabel')}</span>
                      <strong>{formatProfilerMs(profiler.performance.modelMs)}</strong>
                    </div>
                    <div>
                      <span>{t('dtToolWallLabel')}</span>
                      <strong>{formatProfilerMs(profiler.performance.toolMs)}</strong>
                    </div>
                    <div>
                      <span>{t('dtAvgTtftLabel')}</span>
                      <strong>{formatProfilerMs(profiler.performance.avgFirstMs)}</strong>
                    </div>
                    <div>
                      <span>{t('dtWallTimeLabel')}</span>
                      <strong>{formatProfilerMs(profiler.performance.wallMs)}</strong>
                    </div>
                  </div>
                </section>

                <section className="dsh-dt-summary-card">
                  <div className="dsh-dt-summary-title">{t('dtSummaryTokens')}</div>
                  <div className="dsh-dt-kv-list mono">
                    <div>
                      <span>{t('dtInputLabel')}</span>
                      <strong>{formatCompactTokens(profiler.tokens.input)}</strong>
                    </div>
                    <div>
                      <span>{t('dtOutputLabel')}</span>
                      <strong>{formatCompactTokens(profiler.tokens.output)}</strong>
                    </div>
                    <div>
                      <span>{t('dtCacheReadLabel')}</span>
                      <strong>{formatCompactTokens(profiler.tokens.cacheRead)}</strong>
                    </div>
                    <div>
                      <span>{t('dtCacheReuseLabel')}</span>
                      <strong>{profiler.tokens.cacheReusePct}%</strong>
                    </div>
                  </div>
                </section>
              </div>

              {/* Turn / Step Runtime Timeline */}
              <div className="dsh-dt-turns">
                {profiler.turns.map((turn) => {
                  const open = isTurnExpanded(turn);
                  return (
                    <section key={turn.turnSeq} className="dsh-dt-turn-card">
                      <button
                        type="button"
                        className="dsh-dt-turn-head"
                        aria-expanded={open}
                        onClick={() =>
                          setTurnOpenMap((prev) => ({
                            ...prev,
                            [turn.turnSeq]: !open,
                          }))
                        }
                      >
                        <span className="dsh-dt-turn-caret">
                          {open ? (
                            <ChevronDown size={13} aria-hidden="true" />
                          ) : (
                            <ChevronRight size={13} aria-hidden="true" />
                          )}
                        </span>
                        <strong className="mono">
                          Turn {turn.turnSeq}
                          {turn.triggerPostSeq !== null ? ` · #${turn.triggerPostSeq}` : ''}
                        </strong>
                        <span className={`dsh-dt-status-pill is-${turn.status}`}>
                          {turn.status}
                        </span>
                        <span className="dsh-dt-turn-preview">{turn.triggerPreview}</span>
                        <span className="dsh-dt-turn-meta mono">
                          {turn.stepCount}S · {turn.toolCount}T · {formatProfilerMs(turn.wallMs)}
                        </span>
                      </button>

                      {open && (
                        <div className="dsh-dt-turn-steps">
                          {turn.steps.map((step) => (
                            <div
                              key={step.runId}
                              className={`dsh-dt-step${step.status === 'running' ? ' is-running' : ''}`}
                            >
                              <div className="dsh-dt-step-head">
                                <span className="dsh-dt-step-id mono">S{step.stepNum}</span>
                                <span className={`dsh-dt-status-pill is-${step.status}`}>
                                  {step.status}
                                </span>
                                <span className="dsh-dt-step-agent">{step.agentName}</span>
                                <span className="dsh-dt-step-model mono">{step.model}</span>
                                <span className="dsh-dt-step-dur mono">
                                  {formatProfilerMs(step.wallMs)}
                                </span>
                              </div>

                              {/* Multi-lane Model & Tool Timeline */}
                              {step.laneItems.length > 0 && (
                                <div className="dsh-dt-timeline">
                                  <div className="dsh-dt-ruler mono">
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
                                  <div className="dsh-dt-lanes">
                                    {Array.from({ length: step.laneCount }).map((_, laneIdx) => (
                                      <div key={laneIdx} className="dsh-dt-lane">
                                        {step.laneItems
                                          .filter((item) => item.lane === laneIdx)
                                          .map((item) => (
                                            <div
                                              key={item.span.id}
                                              className={[
                                                'dsh-dt-bar',
                                                item.span.kind === 'model' ? 'is-model' : 'is-tool',
                                                item.span.running ? 'is-running' : '',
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
                                    ))}
                                  </div>
                                </div>
                              )}

                              {/* Per-step single-line stats */}
                              <div className="dsh-dt-step-metrics mono">
                                <span>
                                  <b>TTFT</b> {formatProfilerMs(step.ttftMs)}
                                </span>
                                <span>
                                  <b>{t('dtModelWallShort')}</b> {formatProfilerMs(step.modelMs)}
                                </span>
                                <span>
                                  <b>{t('dtToolWallShort')}</b> {formatProfilerMs(step.toolMs)}
                                </span>
                                <span>
                                  <b>Ctx</b> {formatCompactTokens(step.contextTokens)}
                                  {showContextDelta && (
                                    <em
                                      className={
                                        step.contextDeltaTokens < 0
                                          ? 'is-neg-delta'
                                          : 'is-pos-delta'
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
                                <div className="dsh-dt-tool-chips">
                                  {step.tools.map((tool) => (
                                    <span
                                      key={tool.id}
                                      className={`dsh-dt-tool-chip mono${tool.error ? ' is-error' : ''}`}
                                    >
                                      <span>{tool.name}</span>
                                      <em>{tool.running ? '…' : formatProfilerMs(tool.durationMs)}</em>
                                    </span>
                                  ))}
                                </div>
                              )}
                            </div>
                          ))}
                        </div>
                      )}
                    </section>
                  );
                })}
              </div>

              {showEventRows && profiler.nonStepEvents.length > 0 && (
                <section className="dsh-dt-events-card">
                  <div className="dsh-dt-summary-title">{t('dtNonStepEventsTitle')}</div>
                  <div className="dsh-dt-events-list">
                    {profiler.nonStepEvents.map((ev) => (
                      <div key={ev.id} className="dsh-dt-event-row mono">
                        <span className={`dsh-dt-event-kind is-${ev.kind}`}>{ev.label}</span>
                        <span className="dsh-dt-event-detail">{ev.detail}</span>
                        <span className="dsh-dt-event-time">{ev.time}</span>
                      </div>
                    ))}
                  </div>
                </section>
              )}
            </>
          )}
        </div>
      )}

      {/* ===================================================================== */}
      {/* TAB 3: Captured Host/Client Fetch + SSE + Runtime Host State          */}
      {/* ===================================================================== */}
      {activeTab === 'network' && (
        <div className="dsh-dt-body">
          <div className="dsh-dt-toolbar">
            <div className="dsh-dt-filter-pills" role="group" aria-label={t('dtTabNetwork')}>
              {(['all', 'fetch', 'sse', 'state'] as const).map((sub) => (
                <button
                  key={sub}
                  type="button"
                  className={`dsh-dt-mini-btn${networkFilter === sub ? ' is-active' : ''}`}
                  data-testid={`dt-net-filter-${sub}`}
                  onClick={() => setNetworkFilter(sub)}
                >
                  {sub === 'all'
                    ? t('dtNetAll')
                    : sub === 'fetch'
                      ? 'Fetch'
                      : sub === 'sse'
                        ? 'SSE'
                        : t('dtHostStateTab')}
                </button>
              ))}
            </div>

            {networkFilter !== 'state' && (
              <div className="dsh-dt-toolbar-right">
                <input
                  type="text"
                  className="dsh-dt-search mono"
                  value={networkQuery}
                  onChange={(e) => setNetworkQuery(e.target.value)}
                  placeholder={t('dtNetFilterPlaceholder')}
                />
                <button
                  type="button"
                  className={`dsh-dt-icon-btn${capture.paused ? ' is-active' : ''}`}
                  title={capture.paused ? t('dtResumeCapture') : t('dtPauseCapture')}
                  aria-label={capture.paused ? t('dtResumeCapture') : t('dtPauseCapture')}
                  onClick={() => setDevtoolsCapturePaused(!capture.paused)}
                >
                  {capture.paused ? <Play size={12} /> : <Pause size={12} />}
                </button>
                <button
                  type="button"
                  className="dsh-dt-icon-btn"
                  title={t('dtClearCapture')}
                  aria-label={t('dtClearCapture')}
                  onClick={() => {
                    clearDevtoolsCapture();
                    setSelectedNetId(null);
                  }}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            )}
          </div>

          {networkFilter === 'state' ? (
            <div className="dsh-dt-scroll mono">
              <div className="dsh-dt-detail-head" style={{ marginBottom: 8 }}>
                <span>{t('dtHostStateSummary')}</span>
                <button
                  type="button"
                  className="dsh-dt-icon-btn"
                  title={t('dtCopyJson')}
                  onClick={() => copyPayload('host-state', hostStatePayload)}
                >
                  {copiedId === 'host-state' ? <Check size={12} /> : <Copy size={12} />}
                </button>
              </div>
              <JsonNodeView value={hostStatePayload} depth={0} />
            </div>
          ) : (
            <>
              <div className="dsh-dt-table-scroll">
                {networkEntries.length === 0 ? (
                  <div className="dsh-dt-empty">{t('dtNetEmpty')}</div>
                ) : (
                  <table className="dsh-dt-table">
                    <thead>
                      <tr>
                        <th className="col-method">{t('dtNetMethod')}</th>
                        <th className="col-url">{t('dtNetUrl')}</th>
                        <th className="col-status">{t('dtNetStatus')}</th>
                        <th className="col-dur">{t('dtNetDuration')}</th>
                        <th className="col-time">{t('dtColTime')}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {networkEntries.map((entry) => (
                        <tr
                          key={entry.id}
                          className={entry.id === selectedNetId ? 'is-selected' : undefined}
                          onClick={() => setSelectedNetId(entry.id)}
                        >
                          <td className="col-method mono">
                            <span className={`dsh-dt-net-kind is-${entry.kind}`}>
                              {entry.methodOrEvent}
                            </span>
                          </td>
                          <td className="col-url mono" title={entry.urlOrChannel}>
                            {entry.urlOrChannel}
                          </td>
                          <td
                            className={`col-status mono${!entry.ok ? ' is-err' : ''}`}
                            title={entry.statusLabel}
                          >
                            {entry.statusLabel}
                          </td>
                          <td className="col-dur mono">
                            {entry.durationMs !== null
                              ? `${entry.durationMs}ms`
                              : `${entry.sizeBytes}B`}
                          </td>
                          <td className="col-time mono">{entry.timeShort}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
              </div>

              {selectedNetworkEntry && (
                <div className="dsh-dt-detail" style={{ height: `${detailHeight}px` }}>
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
                  <div className="dsh-dt-detail-head">
                    <span className="mono">
                      {selectedNetworkEntry.methodOrEvent} {selectedNetworkEntry.urlOrChannel}
                    </span>
                    <div className="dsh-dt-detail-actions">
                      <button
                        type="button"
                        className="dsh-dt-icon-btn"
                        title={t('dtCopyJson')}
                        onClick={() =>
                          copyPayload(`net:${selectedNetworkEntry.id}`, {
                            requestHeaders: selectedNetworkEntry.requestHeaders,
                            requestBody: selectedNetworkEntry.requestBody,
                            responseBody: selectedNetworkEntry.responseBody,
                          })
                        }
                      >
                        {copiedId === `net:${selectedNetworkEntry.id}` ? (
                          <Check size={12} />
                        ) : (
                          <Copy size={12} />
                        )}
                      </button>
                      <button
                        type="button"
                        className="dsh-dt-icon-btn"
                        title={t('dtCloseDetail')}
                        onClick={() => setSelectedNetId(null)}
                      >
                        <X size={13} />
                      </button>
                    </div>
                  </div>
                  <div className="dsh-dt-detail-scroll mono">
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
        </div>
      )}

      {/* Crosshair Picking Mask Over Center Chat Column */}
      {picking && (() => {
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
