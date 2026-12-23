import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react';
import {
  Button,
  IconButton,
  InlineLoading,
  Layer,
  Tab,
  TabList,
  Tabs,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Branch,
  Checkmark,
  ChevronDown,
  ChevronRight,
  Close,
  Code,
  Download,
  Image as ImageIcon,
  Launch,
  Quotes,
  Reply,
  StopFilled,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  extractEmbeddedBlobShas,
  parseChobitsBlobUri,
  resolveBlobHttpUrl,
} from '../../lib/blobUri';
import {
  formatVisibleAddress,
  formatVisibleName,
  prettifyComposerText,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { InlineMentionText, MarkdownBody } from '../../lib/markdownLite';
import {
  formatEventDuration,
  resolveEventStatus,
  summarizeRunActivity,
} from '../../lib/runStatus';
import {
  DEFAULT_VISIBLE_TAIL_TURNS,
  REVEAL_MORE_STEP,
  buildStreamUnits,
  buildThreadStreamData,
  computeIsolatedChainEntries,
  extractPlainSnippet,
  formatStructuredQuoteBlock,
  type PostReferenceRow,
  type StreamPostEntry,
} from '../../lib/threadStream';
import type {
  Thread,
  ThreadEventItem,
  ThreadPostItem,
  ThreadRunItem,
} from '../../types/models';
import { MailGateHoldCard } from './MailGateHoldCard';
import './thread.scss';

export interface ThreadTimelineProps {
  thread: Thread;
}

interface PendingSelectionQuote {
  seq: number;
  text: string;
  top: number;
  left: number;
}

function runIndicatorKind(
  status: ThreadRunItem['status'],
): 'succeeded' | 'in-progress' | 'caution-minor' | 'failed' {
  if (status === 'completed') return 'succeeded';
  if (status === 'running') return 'in-progress';
  if (status === 'uncertain') return 'caution-minor';
  return 'failed';
}

const useIsomorphicLayoutEffect =
  typeof window !== 'undefined' ? useLayoutEffect : useEffect;

function getOffsetTopWithinScroller(
  el: HTMLElement,
  scroller: HTMLElement,
): number {
  let top = 0;
  let cur: HTMLElement | null = el;
  while (cur && cur !== scroller) {
    top += cur.offsetTop;
    cur = cur.offsetParent as HTMLElement | null;
  }
  return top;
}

export function ThreadTimeline({ thread }: ThreadTimelineProps) {
  const {
    viewer,
    timelineFilter,
    setTimelineFilter,
    mailHolds,
    getPendingMailHoldsForThread,
    canDecideMailHold,
    openAttachmentInEditor,
    setReplyTarget,
    replyTargetByThread,
    addComposerQuote,
    composerQuotesByThread,
    openRunInspector,
    cancelAgentRun,
    scrollTargetSeq,
    threadFocusSeq,
    setThreadFocusSeq,
    getThreadAccess,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const access = getThreadAccess(thread);
  const timelineWrapRef = useRef<HTMLDivElement | null>(null);
  const turnRefs = useRef<Map<number, HTMLElement>>(new Map());
  const popupTurnRefs = useRef<Map<number, HTMLElement>>(new Map());
  const savedMainScrollRef = useRef<number | null>(null);
  const prevChainOpenRef = useRef<boolean>(false);
  const flashTimerRef = useRef<number | null>(null);
  const handledScrollNonceRef = useRef<number | null>(null);

  const [tailKeepCount, setTailKeepCount] = useState<number>(DEFAULT_VISIBLE_TAIL_TURNS);
  const [expandAll, setExpandAll] = useState<boolean>(false);
  const [pinnedSeqs, setPinnedSeqs] = useState<number[]>([]);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);
  const [expandedRunIds, setExpandedRunIds] = useState<Record<string, boolean>>({});
  const [returningFromChain, setReturningFromChain] = useState<boolean>(false);

  const pendingQuotes = composerQuotesByThread[thread.id] ?? [];
  const activeReplyTarget = replyTargetByThread[thread.id] ?? null;

  const threadHolds = useMemo(
    () => mailHolds.filter((h) => h.threadId === thread.id),
    [mailHolds, thread.id],
  );
  const pendingHolds = getPendingMailHoldsForThread(thread.id);

  const streamData = useMemo(
    () => buildThreadStreamData(thread, threadHolds),
    [thread, threadHolds],
  );

  const pinnedSeqSet = useMemo(() => new Set<number>(pinnedSeqs), [pinnedSeqs]);

  const units = useMemo(
    () =>
      buildStreamUnits(streamData, {
        viewer,
        tailKeepCount,
        expandAll,
        pinnedSeqs: pinnedSeqSet,
        includeAllActivity: timelineFilter === 'all',
        coalesceSameSpeaker: true,
      }),
    [
      expandAll,
      pinnedSeqSet,
      streamData,
      tailKeepCount,
      timelineFilter,
      viewer,
    ],
  );

  const postsCount = streamData.entries.length;
  const hasFoldedUnits = useMemo(() => units.some((u) => u.kind === 'fold'), [units]);
  const canFoldBack =
    !hasFoldedUnits &&
    postsCount > DEFAULT_VISIBLE_TAIL_TURNS + 2 &&
    (expandAll || tailKeepCount > DEFAULT_VISIBLE_TAIL_TURNS || pinnedSeqs.length > 0);

  useEffect(() => {
    setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS);
    setExpandAll(false);
    setPinnedSeqs([]);
    setSelectionQuote(null);
    setExpandedRunIds({});
    setReturningFromChain(false);
    savedMainScrollRef.current = null;
  }, [thread.id]);

  useEffect(() => {
    return () => {
      if (flashTimerRef.current !== null) {
        window.clearTimeout(flashTimerRef.current);
      }
    };
  }, []);

  const jumpToPostInMain = useCallback((seq: number) => {
    if (!seq) return;
    setPinnedSeqs((prev) => (prev.includes(seq) ? prev : [...prev, seq]));
    setPendingScrollSeq(seq);
    setFlashingSeq(seq);
    if (flashTimerRef.current !== null) {
      window.clearTimeout(flashTimerRef.current);
    }
    flashTimerRef.current = window.setTimeout(() => {
      setFlashingSeq((cur) => (cur === seq ? null : cur));
    }, 1600);
  }, []);

  const openChainPopup = useCallback(
    (seq: number) => {
      if (!seq || !streamData.entryBySeq.has(seq)) return;
      if (
        threadFocusSeq === null &&
        typeof document !== 'undefined'
      ) {
        const scroller = document.querySelector<HTMLElement>(
          '.gl-center > .gl-scroll',
        );
        if (scroller) {
          savedMainScrollRef.current = scroller.scrollTop;
        }
      }
      setThreadFocusSeq(seq);
    },
    [setThreadFocusSeq, streamData.entryBySeq, threadFocusSeq],
  );

  const closeChainPopup = useCallback(() => {
    setThreadFocusSeq(null);
  }, [setThreadFocusSeq]);

  useEffect(() => {
    if (!scrollTargetSeq) return;
    if (handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostInMain(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostInMain]);

  const popupChainEntries = useMemo(
    () =>
      threadFocusSeq !== null
        ? computeIsolatedChainEntries(streamData, threadFocusSeq)
        : [],
    [streamData, threadFocusSeq],
  );

  const isChainOpen = threadFocusSeq !== null && popupChainEntries.length > 0;

  useEffect(() => {
    if (isChainOpen || pendingScrollSeq === null) return;
    const el = turnRefs.current.get(pendingScrollSeq);
    if (!el) return;
    const scroller =
      typeof document !== 'undefined'
        ? document.querySelector<HTMLElement>('.gl-center > .gl-scroll')
        : null;
    if (scroller) {
      const targetTop = getOffsetTopWithinScroller(el, scroller);
      const desiredTop = Math.max(
        0,
        Math.round(targetTop - Math.max(24, (scroller.clientHeight - el.offsetHeight) * 0.3)),
      );
      scroller.scrollTo({ top: desiredTop, behavior: 'auto' });
    } else if (typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'auto', block: 'center' });
    }
    savedMainScrollRef.current = null;
    setPendingScrollSeq(null);
  }, [isChainOpen, pendingScrollSeq, units, timelineFilter]);

  useIsomorphicLayoutEffect(() => {
    const wasChainOpen = prevChainOpenRef.current;
    prevChainOpenRef.current = isChainOpen;

    if (typeof document === 'undefined') return;
    const scroller = document.querySelector<HTMLElement>(
      '.gl-center > .gl-scroll',
    );
    if (!scroller) return;

    if (isChainOpen && threadFocusSeq !== null) {
      setReturningFromChain(false);
      const targetEl = popupTurnRefs.current.get(threadFocusSeq);
      if (targetEl) {
        const barEl = timelineWrapRef.current?.querySelector<HTMLElement>(
          '.cb-activity-bar',
        );
        const headerH = barEl?.offsetHeight ?? 48;
        const bottomReserve = 88;
        const usableH = Math.max(
          140,
          scroller.clientHeight - headerH - bottomReserve,
        );
        const targetTop = getOffsetTopWithinScroller(targetEl, scroller);
        const targetH = targetEl.offsetHeight;
        const desiredTop =
          targetH <= usableH * 0.85
            ? targetTop - headerH - (usableH - targetH) / 2
            : targetTop - headerH - 24;
        scroller.scrollTop = Math.max(0, Math.round(desiredTop));
      }
      return;
    }

    if (wasChainOpen && !isChainOpen) {
      setReturningFromChain(true);
      if (pendingScrollSeq === null && savedMainScrollRef.current !== null) {
        const restoreTop = savedMainScrollRef.current;
        savedMainScrollRef.current = null;
        scroller.scrollTop = restoreTop;
      }
    }
  }, [isChainOpen, pendingScrollSeq, popupChainEntries.length, threadFocusSeq]);

  const toggleRunExpanded = useCallback((runKey: string) => {
    setExpandedRunIds((prev) => ({
      ...prev,
      [runKey]: !prev[runKey],
    }));
  }, []);

  // Floating text-selection quote pill
  useEffect(() => {
    if (!access.canTalk) {
      setSelectionQuote(null);
      return;
    }

    const updateSelectionQuote = () => {
      if (typeof window.getSelection !== 'function') {
        setSelectionQuote(null);
        return;
      }
      const sel = window.getSelection();
      if (!sel || sel.rangeCount === 0 || sel.isCollapsed) {
        setSelectionQuote(null);
        return;
      }
      const text = sel.toString().trim();
      if (!text) {
        setSelectionQuote(null);
        return;
      }
      const anchorEl =
        sel.anchorNode && sel.anchorNode.nodeType === 1
          ? (sel.anchorNode as Element)
          : sel.anchorNode?.parentElement ?? null;
      const proseBody = anchorEl?.closest('[data-post-seq] .dl-turn-prose') ?? null;
      const turnCard = proseBody?.closest('[data-post-seq]') ?? null;
      if (
        !turnCard ||
        !proseBody ||
        !sel.focusNode ||
        !proseBody.contains(sel.focusNode)
      ) {
        setSelectionQuote(null);
        return;
      }
      const seq = Number(turnCard.getAttribute('data-post-seq'));
      const rect = sel.getRangeAt(0).getBoundingClientRect();
      if (!seq || !rect || (rect.width === 0 && rect.height === 0)) {
        setSelectionQuote(null);
        return;
      }
      const top = Math.max(8, rect.top - 40);
      const left = Math.min(
        Math.max(12, rect.left + rect.width / 2 - 72),
        (window.innerWidth || 900) - 200,
      );
      setSelectionQuote({ seq, text, top, left });
    };

    const handleMouseUp = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.closest('[data-selection-quote-btn="true"]')) return;
      window.setTimeout(updateSelectionQuote, 0);
    };
    const handleKeyUp = () => {
      window.setTimeout(updateSelectionQuote, 0);
    };
    const handleScroll = () => {
      setSelectionQuote(null);
    };

    document.addEventListener('mouseup', handleMouseUp);
    document.addEventListener('keyup', handleKeyUp);
    window.addEventListener('scroll', handleScroll, true);

    return () => {
      document.removeEventListener('mouseup', handleMouseUp);
      document.removeEventListener('keyup', handleKeyUp);
      window.removeEventListener('scroll', handleScroll, true);
    };
  }, [access.canTalk]);

  const handleReplyToPost = useCallback(
    (post: ThreadPostItem) => {
      if (!access.canTalk) return;
      setReplyTarget(thread.id, { seq: post.seq, author: post.author });
    },
    [access.canTalk, setReplyTarget, thread.id],
  );

  const handleAddQuoteFromPost = useCallback(
    (entry: StreamPostEntry, explicitText?: string) => {
      if (!access.canTalk) return;
      const { post, extracted } = entry;
      let selectedText = (explicitText ?? '').trim();
      if (!selectedText && typeof window.getSelection === 'function') {
        const sel = window.getSelection();
        if (sel && sel.rangeCount > 0 && !sel.isCollapsed) {
          const turnEl = turnRefs.current.get(post.seq);
          const bodyEl = turnEl?.querySelector('.dl-turn-prose');
          if (
            bodyEl &&
            sel.anchorNode &&
            sel.focusNode &&
            bodyEl.contains(sel.anchorNode) &&
            bodyEl.contains(sel.focusNode)
          ) {
            selectedText = sel.toString().trim();
          }
        }
      }

      const rawBase = (extracted.displayBody || post.body).trim();
      const fallback =
        rawBase.length <= 200 && !rawBase.includes('```')
          ? rawBase
          : extractPlainSnippet(rawBase, 160);
      const sourceText = prettifyComposerText(selectedText || fallback);
      if (!sourceText) return;

      const inlineBlock = `${formatStructuredQuoteBlock(
        { author: post.author, seq: post.seq, excerpt: sourceText },
        ({ author, seq }) => t('quoteBlockHeader', { author, seq }),
      )}\n\n`;

      addComposerQuote(
        thread.id,
        {
          seq: post.seq,
          author: post.author,
          excerpt: sourceText,
        },
        inlineBlock,
      );
      setSelectionQuote(null);
    },
    [access.canTalk, addComposerQuote, t, thread.id],
  );

  const renderEventRow = (item: ThreadEventItem): ReactNode => (
    <div
      key={item.id}
      className="cb-activity-event"
      data-devtools-event-id={item.id}
    >
      <div className="cb-activity-event-main">
        <IdentityBadge address={item.actor} />
        <InlineMentionText text={item.action} />
        {item.detail ? (
          <>
            <span aria-hidden="true">&mdash;</span>
            <InlineMentionText text={item.detail} />
          </>
        ) : null}
      </div>
      <span className="cb-activity-event-time mono">
        {formatLocalDateTime(item.createdAt)}
      </span>
    </div>
  );

  const renderInlineStepsList = (
    run: ThreadRunItem,
    showFooterActions: boolean,
  ): ReactNode => (
    <div className="cb-live-steps-panel">
      {run.events.map((ev, idx) => {
        const evStatus = resolveEventStatus(ev, run.status);
        const durText = formatEventDuration(ev.durationMs);
        const detailText = ev.detail.trim()
          ? prettifyPlainTextMentions(ev.detail.trim(), { mode: 'name-only' })
          : '';
        return (
          <div
            key={ev.id ?? `${run.runId}-ev-${idx}`}
            className="cb-live-step-row"
            data-step-kind={ev.kind}
            data-step-status={evStatus}
          >
            {evStatus === 'running' ? (
              <InlineLoading status="active" />
            ) : evStatus === 'error' ? (
              <Close size={14} aria-hidden="true" />
            ) : (
              <Checkmark size={14} aria-hidden="true" />
            )}
            <span className="cb-live-step-label">{ev.label}</span>
            {detailText && (
              <span className="cb-live-step-detail" title={detailText}>
                {detailText}
              </span>
            )}
            {durText && <span className="cb-live-step-dur">{durText}</span>}
          </div>
        );
      })}
      {showFooterActions && (
        <div className="cb-live-steps-footer">
          <Button
            kind="ghost"
            size="sm"
            onClick={() => openRunInspector(run.runId, thread.id)}
          >
            {t('inspectRun')}
          </Button>
          {access.canTalk && run.status === 'running' && (
            <Button
              kind="danger--tertiary"
              size="sm"
              renderIcon={StopFilled}
              onClick={() => cancelAgentRun(thread.id, run.runId)}
            >
              {t('cancelRun')}
            </Button>
          )}
        </div>
      )}
    </div>
  );

  const renderRunRow = (run: ThreadRunItem, scopePrefix = 'main'): ReactNode => {
    const activity = summarizeRunActivity(run);
    const hasSteps = activity.steps.length > 0;
    const runKey = `${scopePrefix}:${run.runId}`;
    const isExpanded = Boolean(expandedRunIds[runKey]);
    const metaText =
      activity.toolCount > 0
        ? t('runToolsMeta', {
            seq: run.triggeredBySeq,
            tools: activity.toolCount,
            duration: run.duration,
          })
        : t('runInlineMeta', {
            seq: run.triggeredBySeq,
            events: activity.steps.length,
            duration: run.duration,
          });

    return (
      <Layer key={run.id}>
        <Tile className="cb-run-tile" data-devtools-run-id={run.runId}>
          <div className="cb-run-tile-row">
            <div className="cb-run-tile-info">
              <IconIndicator
                kind={runIndicatorKind(run.status)}
                label={translateRunStatus(run.status, tc)}
              />
              <Avatar address={run.agent} size="xs" />
              <IdentityBadge address={run.agent} />
              <span className="cb-run-meta">{metaText}</span>
            </div>

            <div className="cb-run-tile-actions">
              {hasSteps && (
                <Button
                  kind="ghost"
                  size="sm"
                  renderIcon={isExpanded ? ChevronDown : ChevronRight}
                  aria-expanded={isExpanded}
                  onClick={() => toggleRunExpanded(runKey)}
                >
                  {isExpanded ? t('collapseToolCalls') : t('expandToolCalls')}
                </Button>
              )}
              <Button
                kind="tertiary"
                size="sm"
                onClick={() => openRunInspector(run.runId, thread.id)}
              >
                {t('inspectRun')}
              </Button>
              {access.canTalk && run.status === 'running' && (
                <Button
                  kind="danger--tertiary"
                  size="sm"
                  renderIcon={StopFilled}
                  onClick={() => cancelAgentRun(thread.id, run.runId)}
                >
                  {t('cancelRun')}
                </Button>
              )}
            </div>
          </div>

          {hasSteps && isExpanded && renderInlineStepsList(run, false)}
        </Tile>
      </Layer>
    );
  };

  const renderLiveRunStrip = (
    run: ThreadRunItem,
    scopePrefix: string,
  ): ReactNode => {
    const activity = summarizeRunActivity(run);
    const stageText =
      run.deliveryStage === 'queued'
        ? t('silentStageQueued')
        : run.deliveryStage === 'claimed'
          ? t('silentStageClaimed')
          : run.deliveryStage === 'reconciling'
            ? t('silentStageReconciling')
            : run.deliveryStage === 'running'
              ? activity.activeSummary
                ? prettifyPlainTextMentions(activity.activeSummary, {
                    mode: 'name-only',
                  })
                : t('silentStageRunning')
              : activity.activeSummary
                ? prettifyPlainTextMentions(activity.activeSummary, {
                    mode: 'name-only',
                  })
                : t('silentStageDispatched');
    const hasSteps = activity.steps.length > 0;
    const runKey = `${scopePrefix}:live:${run.runId}`;
    const isExpanded = Boolean(expandedRunIds[runKey]);

    return (
      <div
        key={runKey}
        className="cb-live-run-wrap"
        data-devtools-run-id={run.runId}
      >
        <button
          type="button"
          className="cb-live-run-trigger"
          data-delivery-stage={run.deliveryStage ?? 'dispatched'}
          aria-expanded={hasSteps ? isExpanded : undefined}
          title={
            hasSteps
              ? isExpanded
                ? t('collapseToolCalls')
                : t('expandToolCalls')
              : t('inspectRun')
          }
          onClick={() =>
            hasSteps
              ? toggleRunExpanded(runKey)
              : openRunInspector(run.runId, thread.id)
          }
        >
          <IconIndicator
            kind="in-progress"
            label={translateRunStatus(run.status, tc)}
            compact
          />
          <Avatar address={run.agent} size="xs" disablePopover />
          <IdentityBadge address={run.agent} disablePopover />
          <span className="cb-live-run-text">{stageText}</span>
          {activity.toolCount > 0 && (
            <span className="cb-live-run-count mono">
              {t('liveToolCount', { count: activity.toolCount })}
            </span>
          )}
          {hasSteps &&
            (isExpanded ? (
              <ChevronDown size={16} aria-hidden="true" />
            ) : (
              <ChevronRight size={16} aria-hidden="true" />
            ))}
        </button>
        {hasSteps && isExpanded && renderInlineStepsList(run, true)}
      </div>
    );
  };

  const renderAttachments = (
    post: ThreadPostItem,
    displayBody: string,
  ): ReactNode => {
    if (post.attachments.length === 0) return null;
    const embeddedShas = extractEmbeddedBlobShas(displayBody);
    const unembeddedImages = post.attachments
      .map((att) => {
        if (att.kind !== 'image') return null;
        const parsed = parseChobitsBlobUri(att.uri);
        const blobUrl = resolveBlobHttpUrl(att.uri);
        if (!parsed || !blobUrl || embeddedShas.has(parsed.sha256)) {
          return null;
        }
        return { att, blobUrl };
      })
      .filter(
        (
          entry,
        ): entry is { att: (typeof post.attachments)[number]; blobUrl: string } =>
          entry !== null,
      );

    return (
      <div className="dl-atts">
        {unembeddedImages.length > 0 && (
          <div className="cb-image-gallery">
            {unembeddedImages.map(({ att, blobUrl }) => (
              <a
                key={`img-${att.uri}`}
                href={blobUrl}
                target="_blank"
                rel="noreferrer"
                className="cb-image-card"
                title={att.name}
              >
                <img
                  src={blobUrl}
                  alt={att.name}
                  className="cb-image-thumb"
                  loading="lazy"
                />
              </a>
            ))}
          </div>
        )}
        <div className="cb-att-list">
          {post.attachments.map((att) => {
            if (att.isText) {
              return (
                <button
                  key={att.uri}
                  type="button"
                  className="gl-att-chip"
                  title={t('openAttachmentTitle', { path: att.path })}
                  onClick={() => openAttachmentInEditor(thread.id, att.path)}
                >
                  <Code size={14} aria-hidden="true" />
                  <span className="cb-att-name">{att.path}</span>
                  <span className="cb-att-size">{att.size}</span>
                </button>
              );
            }
            const blobUrl = resolveBlobHttpUrl(att.uri);
            if (att.kind === 'image' && blobUrl) {
              return (
                <a
                  key={att.uri}
                  href={blobUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="gl-att-chip"
                  title={att.name}
                >
                  <ImageIcon size={14} aria-hidden="true" />
                  <span className="cb-att-name">{att.path}</span>
                  <span className="cb-att-size">{att.size}</span>
                </a>
              );
            }
            if (blobUrl) {
              return (
                <a
                  key={att.uri}
                  href={blobUrl}
                  target="_blank"
                  rel="noreferrer"
                  download={att.name}
                  className="gl-att-chip"
                  title={att.name}
                >
                  <Download size={14} aria-hidden="true" />
                  <span className="cb-att-name">{att.path}</span>
                  <span className="cb-att-size">{att.size}</span>
                </a>
              );
            }
            return (
              <span key={att.uri} className="gl-att-chip">
                <span className="cb-att-name">{att.path}</span>
                <span className="cb-att-size">{att.size}</span>
              </span>
            );
          })}
        </div>
      </div>
    );
  };

  const renderReferenceStack = (referenceRows: PostReferenceRow[]): ReactNode => {
    if (referenceRows.length === 0) return null;
    return (
      <div className="dl-refs-stack">
        {referenceRows.map((ref, idx) => {
          const posCls = idx === 0 ? 'is-first-ref' : 'is-mid-ref';
          const colCls = ref.isOriginCollapsed ? ' is-collapsed-origin' : '';
          return (
            <div
              key={`ref-${idx}-${ref.seq}`}
              className={`dl-ref-row ${posCls}${colCls}`}
            >
              <button
                type="button"
                className="dl-ref-trigger"
                onClick={() => openChainPopup(ref.seq)}
                title={`${t('viewChain')} (#${ref.seq} @${formatVisibleAddress(ref.author)})`}
              >
                <Avatar address={ref.author} size="xs" disablePopover />
                <span className="dl-ref-author">
                  {formatVisibleName(ref.author)}
                </span>
                <span className="dl-ref-seq mono">#{ref.seq}</span>
                <span className="dl-ref-quote-pill">
                  {ref.isExplicitQuote && (
                    <span className="dl-ref-quote-mark" aria-hidden="true">
                      &ldquo;
                    </span>
                  )}
                  <span
                    className={`dl-ref-snippet${ref.isExplicitQuote ? ' is-explicit-quote' : ''}`}
                  >
                    {ref.snippet}
                  </span>
                  {ref.isExplicitQuote && (
                    <span className="dl-ref-quote-mark" aria-hidden="true">
                      &rdquo;
                    </span>
                  )}
                </span>
              </button>
            </div>
          );
        })}
      </div>
    );
  };

  const renderTurnSubItems = (
    entry: StreamPostEntry,
    scopePrefix: string,
  ): ReactNode => {
    const activeRuns =
      timelineFilter === 'conversation'
        ? entry.runs.filter((r) => r.status === 'running')
        : [];
    const hasHolds = entry.holds.length > 0;
    const hasLiveRuns = activeRuns.length > 0;
    const hasAllItems =
      timelineFilter === 'all' &&
      (entry.runs.length > 0 || entry.events.length > 0);

    if (!hasHolds && !hasLiveRuns && !hasAllItems) return null;

    return (
      <div className="dl-sub-items" aria-live="polite">
        {entry.holds.map((hold) => (
          <MailGateHoldCard
            key={`hold:${hold.id}`}
            hold={hold}
            canDecide={canDecideMailHold(hold)}
            variant="thread"
          />
        ))}
        {activeRuns.map((run) => renderLiveRunStrip(run, scopePrefix))}
        {timelineFilter === 'all' && (
          <>
            {entry.runs.map((run) => renderRunRow(run, scopePrefix))}
            {entry.events.map((ev) => renderEventRow(ev))}
          </>
        )}
      </div>
    );
  };

  const chainFirstSeq = isChainOpen ? popupChainEntries[0]!.post.seq : 0;
  const chainTipSeq = isChainOpen
    ? popupChainEntries[popupChainEntries.length - 1]!.post.seq
    : 0;
  const chainParticipants = useMemo(
    () =>
      isChainOpen
        ? Array.from(new Set(popupChainEntries.map((e) => e.post.author)))
        : [],
    [isChainOpen, popupChainEntries],
  );

  const renderCentralChainStream = (): ReactNode => {
    if (!isChainOpen) return null;

    return (
      <div
        key={`central-chain-${chainFirstSeq}-${chainTipSeq}`}
        className="dl-stream is-central-chain"
      >
        {popupChainEntries.map((entry, idx) => {
          const { post, extracted } = entry;
          const prevEntry = idx > 0 ? (popupChainEntries[idx - 1] ?? null) : null;
          const nextEntry =
            idx + 1 < popupChainEntries.length
              ? (popupChainEntries[idx + 1] ?? null)
              : null;
          const omittedCount = prevEntry
            ? Math.max(0, entry.index - prevEntry.index - 1)
            : 0;
          const nextOmittedCount = nextEntry
            ? Math.max(0, nextEntry.index - entry.index - 1)
            : 0;
          const isPopupAdjReply =
            prevEntry !== null &&
            omittedCount === 0 &&
            extracted.stackedQuotes.length === 0 &&
            post.inReplyTo === prevEntry.post.seq;
          const isContinuousSame =
            isPopupAdjReply &&
            prevEntry !== null &&
            prevEntry.post.author === post.author &&
            prevEntry.holds.length === 0 &&
            prevEntry.runs.length === 0;
          const hasPopupAdjBelow =
            nextEntry !== null &&
            nextOmittedCount === 0 &&
            nextEntry.extracted.stackedQuotes.length === 0 &&
            nextEntry.post.inReplyTo === post.seq &&
            nextEntry.post.author !== post.author;
          const isFocused = post.seq === threadFocusSeq;

          const popupQuoteRows: PostReferenceRow[] =
            extracted.stackedQuotes.length > 0
              ? extracted.stackedQuotes.map((q) => ({
                  seq: q.seq,
                  author:
                    streamData.postsBySeq.get(q.seq)?.author ?? q.author,
                  snippet: q.excerpt,
                  isExplicitQuote: true,
                  isOriginCollapsed: !popupChainEntries.some(
                    (ce) => ce.post.seq === q.seq,
                  ),
                }))
              : [];

          const handleChainTurnDoubleClick = (e: ReactMouseEvent<HTMLElement>) => {
            if (!access.canTalk) return;
            const target = e.target as HTMLElement | null;
            if (target?.closest('button, a, input, textarea, pre, code')) return;
            if (
              typeof window !== 'undefined' &&
              typeof window.getSelection === 'function'
            ) {
              const sel = window.getSelection();
              if (sel && !sel.isCollapsed && sel.toString().trim()) return;
            }
            handleReplyToPost(post);
            closeChainPopup();
          };

          return (
            <div key={`chain-${post.id}`} className="cb-central-chain-item">
              {omittedCount > 0 && (
                <div className="cb-chain-gap">
                  {omittedCount === 1
                    ? t('popupOmittedTurnsOne', { count: 1 })
                    : t('popupOmittedTurnsMany', { count: omittedCount })}
                </div>
              )}
              <article
                ref={(el) => {
                  if (el) {
                    popupTurnRefs.current.set(post.seq, el);
                  } else {
                    popupTurnRefs.current.delete(post.seq);
                  }
                }}
                data-post-seq={post.seq}
                data-devtools-post-seq={post.seq}
                className={`dl-turn${isFocused ? ' is-focus' : ''}${
                  isPopupAdjReply ? ' is-adj-reply' : ''
                }${hasPopupAdjBelow ? ' has-adj-reply-below' : ''}${
                  isContinuousSame ? ' is-same-speaker' : ''
                }`}
                onDoubleClick={handleChainTurnDoubleClick}
              >
                {renderReferenceStack(popupQuoteRows)}

                <div className="dl-actions">
                  <IconButton
                    kind="ghost"
                    size="sm"
                    label={t('popupLocateInMain')}
                    onClick={() => {
                      closeChainPopup();
                      jumpToPostInMain(post.seq);
                    }}
                  >
                    <Launch size={16} />
                  </IconButton>
                  {access.canTalk && (
                    <>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('quoteReply')}
                        onClick={() => {
                          handleAddQuoteFromPost(entry);
                          closeChainPopup();
                        }}
                      >
                        <Quotes size={16} />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={`${t('reply')} (${t('doubleClickToReplyHint')})`}
                        onClick={() => {
                          handleReplyToPost(post);
                          closeChainPopup();
                        }}
                      >
                        <Reply size={16} />
                      </IconButton>
                    </>
                  )}
                </div>

                <div className="dl-row">
                  <div className="dl-avatar-col">
                    {isContinuousSame ? (
                      <span className="dl-gutter-seq">#{post.seq}</span>
                    ) : (
                      <Avatar address={post.author} size="sm" />
                    )}
                  </div>
                  <div className="dl-main-col">
                    {!isContinuousSame && (
                      <div className="dl-head">
                        <div className="dl-author-line">
                          <IdentityBadge address={post.author} />
                          <span className="dl-meta-time">
                            #{post.seq} &middot;{' '}
                            {formatLocalDateTime(post.createdAt)}
                          </span>
                          {isPopupAdjReply && typeof post.inReplyTo === 'number' && (
                            <span className="dl-adj-pill">
                              <span aria-hidden="true">&#8627;</span>#{post.inReplyTo}
                            </span>
                          )}
                        </div>
                      </div>
                    )}
                    <div className="dl-turn-prose">
                      <MarkdownBody
                        text={extracted.displayBody}
                        attachments={post.attachments}
                        onOpenFile={(path) =>
                          openAttachmentInEditor(thread.id, path)
                        }
                        onJumpSeq={(s) => setThreadFocusSeq(s)}
                        onOpenChain={(s) => setThreadFocusSeq(s)}
                        openChainLabel={t('viewChain')}
                      />
                    </div>
                    {renderAttachments(post, extracted.displayBody)}
                    {renderTurnSubItems(entry, 'chain')}
                  </div>
                </div>
              </article>
            </div>
          );
        })}
      </div>
    );
  };

  return (
    <div
      ref={timelineWrapRef}
      className={`cb-timeline-root${
        isChainOpen
          ? ' is-chain-view'
          : returningFromChain
            ? ' is-returning-page'
            : ''
      }`}
      data-devtools-chat-root="true"
    >
      <div className="cb-activity-bar">
        {isChainOpen ? (
          <>
            <div className="cb-chain-bar-title">
              <Branch size={16} aria-hidden="true" />
              <h2 className="cb-activity-heading">{t('popupChainTitle')}</h2>
              <span className="cb-chain-thread-context" title={thread.title}>
                <span className="cb-chain-thread-iid mono">#{thread.iid}</span>
                <span className="cb-chain-thread-title">{thread.title}</span>
              </span>
              <span className="cb-chain-range mono">
                {t('popupChainTurnsRange', {
                  count: popupChainEntries.length,
                  start: chainFirstSeq,
                  end: chainTipSeq,
                })}
              </span>
              <span className="avatar-stack">
                {chainParticipants.slice(0, 5).map((addr) => (
                  <Avatar key={addr} address={addr} size="xs" disablePopover />
                ))}
              </span>
            </div>

            <div className="cb-activity-controls">
              <Button
                kind="ghost"
                size="sm"
                renderIcon={Launch}
                onClick={() => {
                  const target = threadFocusSeq;
                  closeChainPopup();
                  if (target) {
                    jumpToPostInMain(target);
                  }
                }}
              >
                {t('popupLocateInMain')}
              </Button>
            </div>
          </>
        ) : (
          <>
            <h2 className="cb-activity-heading">{t('activityHeading')}</h2>
            <div className="cb-activity-controls">
              {hasFoldedUnits && (
                <Button
                  kind="ghost"
                  size="sm"
                  onClick={() => setExpandAll(true)}
                >
                  {t('expandAllTurns')}
                </Button>
              )}
              {canFoldBack && (
                <Button
                  kind="ghost"
                  size="sm"
                  onClick={() => {
                    setExpandAll(false);
                    setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS);
                    setPinnedSeqs([]);
                  }}
                >
                  {t('foldEarlierTurns')}
                </Button>
              )}

              <div className="cb-activity-switcher">
                <Tabs
                  selectedIndex={timelineFilter === 'all' ? 1 : 0}
                  onChange={({ selectedIndex }) => {
                    setTimelineFilter(
                      selectedIndex === 1 ? 'all' : 'conversation',
                    );
                  }}
                >
                  <TabList aria-label={t('activityHeading')} size="sm">
                    <Tab>{t('tabConversation', { count: postsCount })}</Tab>
                    <Tab>{t('tabAllActivity')}</Tab>
                  </TabList>
                </Tabs>
              </div>
            </div>
          </>
        )}
      </div>

      {isChainOpen ? (
        renderCentralChainStream()
      ) : (
        <>
          {pendingHolds.length > 0 && (
            <div className="cb-gate-jump-strip" role="status">
              <div className="cb-gate-jump-info">
                <IconIndicator kind="pending" label={t('mailGateStatusPending')} />
                <span className="cb-gate-jump-text">
                  {t('mailGateBannerDesc', { count: pendingHolds.length })}
                </span>
              </div>
              <button
                type="button"
                className="cb-gate-jump-btn mono"
                onClick={() => jumpToPostInMain(pendingHolds[0]!.triggeredBySeq)}
              >
                #{pendingHolds[0]!.triggeredBySeq} &rarr;
              </button>
            </div>
          )}

          <div key="main-stream" className="dl-stream">
        {timelineFilter === 'all' && streamData.leadingEvents.length > 0 && (
          <div className="cb-activity-stack">
            {streamData.leadingEvents.map((ev) => renderEventRow(ev))}
          </div>
        )}

        {units.map((unit) => {
          if (unit.kind === 'fold') {
            return (
              <div key={unit.key} className="dl-collapsed-break">
                <div className="dl-collapsed-break-actions">
                  <Button
                    kind="ghost"
                    size="sm"
                    onClick={() =>
                      setTailKeepCount((cur) => cur + REVEAL_MORE_STEP)
                    }
                  >
                    {t('earlierTurnsRange', {
                      count: unit.entries.length,
                      start: unit.startSeq,
                      end: unit.endSeq,
                    })}{' '}
                    &middot; {t('showMoreTurns', { count: REVEAL_MORE_STEP })}
                  </Button>
                  <Button
                    kind="ghost"
                    size="sm"
                    onClick={() => setExpandAll(true)}
                  >
                    {t('expandAllTurns')}
                  </Button>
                </div>
              </div>
            );
          }

          const {
            entry,
            referenceRows,
            isAdjacentReply,
            isDirectBeat,
            hasAdjacentReplyBelow,
            isFirstVisibleUnit,
            isSameSpeakerContinuation,
          } = unit;
          const { post, extracted, nonAdjacentChildSeqs } = entry;
          const isViewerMentioned = post.mentions.includes(viewer);
          const isReferenceTurn = referenceRows.length > 0;
          const isBeingRepliedTo =
            activeReplyTarget?.seq === post.seq ||
            pendingQuotes.some((q) => q.seq === post.seq);
          const firstEntrySeq = streamData.entries[0]?.post.seq ?? 1;
          const showDownstreamRefs =
            post.seq !== firstEntrySeq && nonAdjacentChildSeqs.length > 0;
          const chainCount =
            isReferenceTurn ||
            isAdjacentReply ||
            hasAdjacentReplyBelow ||
            nonAdjacentChildSeqs.length > 0
              ? computeIsolatedChainEntries(streamData, post.seq).length
              : 0;

          const turnClass = [
            'dl-turn',
            isFirstVisibleUnit ? 'is-first-visible' : '',
            isReferenceTurn ? 'is-reference-turn' : '',
            isAdjacentReply ? 'is-adj-reply' : '',
            isDirectBeat ? 'is-direct-beat' : '',
            hasAdjacentReplyBelow ? 'has-adj-reply-below' : '',
            isSameSpeakerContinuation ? 'is-same-speaker' : '',
            isBeingRepliedTo ? 'is-replying-target' : '',
            isViewerMentioned ? 'is-mention' : '',
            flashingSeq === post.seq ? 'is-target-flash' : '',
          ]
            .filter(Boolean)
            .join(' ');

          const handleTurnDoubleClick = (e: ReactMouseEvent<HTMLElement>) => {
            if (!access.canTalk) return;
            const target = e.target as HTMLElement | null;
            if (target?.closest('button, a, input, textarea, pre, code')) return;
            if (
              typeof window !== 'undefined' &&
              typeof window.getSelection === 'function'
            ) {
              const sel = window.getSelection();
              if (sel && !sel.isCollapsed && sel.toString().trim()) return;
            }
            handleReplyToPost(post);
          };

          return (
            <article
              key={unit.key}
              id={`note-${post.id}`}
              ref={(el) => {
                if (el) {
                  turnRefs.current.set(post.seq, el);
                } else {
                  turnRefs.current.delete(post.seq);
                }
              }}
              data-post-seq={post.seq}
              data-devtools-post-seq={post.seq}
              className={turnClass}
              onDoubleClick={handleTurnDoubleClick}
            >
              {renderReferenceStack(referenceRows)}

              {(access.canTalk || chainCount > 1) && (
                <div className="dl-actions">
                  {chainCount > 1 && (
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={Branch}
                      onClick={() => openChainPopup(post.seq)}
                      title={`${t('viewChain')} (${chainCount})`}
                    >
                      {chainCount}
                    </Button>
                  )}
                  {access.canTalk && (
                    <>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('quoteReply')}
                        onClick={() => handleAddQuoteFromPost(entry)}
                      >
                        <Quotes size={16} />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={`${t('reply')} (${t('doubleClickToReplyHint')})`}
                        onClick={() => handleReplyToPost(post)}
                      >
                        <Reply size={16} />
                      </IconButton>
                    </>
                  )}
                </div>
              )}

              <div className="dl-row">
                <div className="dl-avatar-col">
                  {isSameSpeakerContinuation ? (
                    <span className="dl-gutter-seq">#{post.seq}</span>
                  ) : (
                    <Avatar address={post.author} size="sm" />
                  )}
                </div>

                <div className="dl-main-col">
                  {!isSameSpeakerContinuation && (
                    <div className="dl-head">
                      <div className="dl-author-line">
                        <IdentityBadge address={post.author} />
                        <span className="dl-meta-time">
                          #{post.seq} &middot; {formatLocalDateTime(post.createdAt)}
                        </span>
                        {isAdjacentReply && typeof post.inReplyTo === 'number' && (
                          <button
                            type="button"
                            className="dl-adj-pill"
                            onClick={() => openChainPopup(post.seq)}
                            title={t('adjacentReplyTitle', { seq: post.inReplyTo })}
                          >
                            <span aria-hidden="true">&#8627;</span>#{post.inReplyTo}
                          </button>
                        )}
                      </div>
                    </div>
                  )}

                  <div className="dl-turn-prose">
                    <MarkdownBody
                      text={extracted.displayBody}
                      attachments={post.attachments}
                      onOpenFile={(path) => openAttachmentInEditor(thread.id, path)}
                      onJumpSeq={openChainPopup}
                      onOpenChain={openChainPopup}
                      openChainLabel={t('viewChain')}
                    />
                  </div>

                  {renderAttachments(post, extracted.displayBody)}
                  {renderTurnSubItems(entry, 'main')}

                  {showDownstreamRefs && (
                    <div className="dl-downstream">
                      <button
                        type="button"
                        className="dl-downstream-link"
                        onClick={() =>
                          openChainPopup(
                            nonAdjacentChildSeqs[nonAdjacentChildSeqs.length - 1]!,
                          )
                        }
                      >
                        {nonAdjacentChildSeqs.length === 1
                          ? t('laterReferencesOne', {
                              count: 1,
                              seqs: `#${nonAdjacentChildSeqs[0]}`,
                            })
                          : t('laterReferencesMany', {
                              count: nonAdjacentChildSeqs.length,
                              seqs: nonAdjacentChildSeqs
                                .slice(0, 4)
                                .map((s) => `#${s}`)
                                .join(', '),
                            })}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            </article>
          );
        })}

        {streamData.orphanHolds.length > 0 && (
          <div className="cb-activity-stack">
            {streamData.orphanHolds.map((hold) => (
              <MailGateHoldCard
                key={hold.id}
                hold={hold}
                canDecide={canDecideMailHold(hold)}
                variant="thread"
              />
            ))}
          </div>
        )}

        {timelineFilter === 'all' && streamData.orphanRuns.length > 0 && (
          <div className="cb-activity-stack">
            {streamData.orphanRuns.map((run) => renderRunRow(run, 'orphan'))}
          </div>
        )}
          </div>
        </>
      )}

      {selectionQuote && (
        <div
          className="cb-selection-quote-float"
          data-selection-quote-btn="true"
          style={{
            top: `${selectionQuote.top}px`,
            left: `${selectionQuote.left}px`,
          }}
        >
          <Button
            kind="primary"
            size="sm"
            renderIcon={Quotes}
            onClick={(e) => {
              e.stopPropagation();
              const entry = streamData.entryBySeq.get(selectionQuote.seq);
              if (!entry) return;
              if (typeof window.getSelection === 'function') {
                const sel = window.getSelection();
                sel?.removeAllRanges?.();
              }
              handleAddQuoteFromPost(entry, selectionQuote.text);
              if (isChainOpen) {
                closeChainPopup();
              }
            }}
          >
            {pendingQuotes.length > 0
              ? t('addQuoteSelectionNext', {
                  index: pendingQuotes.length + 1,
                  seq: selectionQuote.seq,
                })
              : t('quoteSelection')}
          </Button>
        </div>
      )}
    </div>
  );
}
