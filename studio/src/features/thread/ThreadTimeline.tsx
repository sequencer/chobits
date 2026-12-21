import {
  Check,
  ChevronDown,
  ChevronRight,
  CornerUpLeft,
  Download,
  FileCode2,
  GitBranch,
  Image as ImageIcon,
  Quote,
  ShieldAlert,
  X,
} from 'lucide-react';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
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

export interface ThreadTimelineProps {
  thread: Thread;
}

interface PendingSelectionQuote {
  seq: number;
  text: string;
  top: number;
  left: number;
}

type PopupLayoutMode = 'modal' | 'drawer';

function eventIconForAction(action: string): string {
  const lower = action.toLowerCase();
  if (
    lower.includes('unsub') ||
    lower.includes('remov') ||
    lower.includes('cancel') ||
    lower.includes('closed') ||
    lower.includes('reject')
  ) {
    return '−';
  }
  if (
    lower.includes('hop') ||
    lower.includes('resum') ||
    lower.includes('mention') ||
    lower.includes('wake') ||
    lower.includes('releas')
  ) {
    return '>';
  }
  if (
    lower.includes('policy') ||
    lower.includes('move') ||
    lower.includes('summar') ||
    lower.includes('skip') ||
    lower.includes('hold')
  ) {
    return '~';
  }
  return '+';
}

function runStatusBadgeClass(status: ThreadRunItem['status']): string {
  if (status === 'completed') return 'ok';
  if (status === 'running' || status === 'uncertain') return 'warn';
  return 'err';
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
    submitPost,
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
  const popupScrollRef = useRef<HTMLDivElement | null>(null);
  const popupTurnRefs = useRef<Map<number, HTMLElement>>(new Map());
  const flashTimerRef = useRef<number | null>(null);
  const handledScrollNonceRef = useRef<number | null>(null);

  const [tailKeepCount, setTailKeepCount] = useState<number>(DEFAULT_VISIBLE_TAIL_TURNS);
  const [expandAll, setExpandAll] = useState<boolean>(false);
  const [pinnedSeqs, setPinnedSeqs] = useState<number[]>([]);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);
  const [expandedRunIds, setExpandedRunIds] = useState<Record<string, boolean>>({});
  const [popupLayout, setPopupLayout] = useState<PopupLayoutMode>('modal');
  const [popupDraft, setPopupDraft] = useState<string>('');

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

  // Reset per-thread transient UI state when switching threads
  useEffect(() => {
    setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS);
    setExpandAll(false);
    setPinnedSeqs([]);
    setSelectionQuote(null);
    setExpandedRunIds({});
    setPopupDraft('');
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
      setThreadFocusSeq(seq);
    },
    [setThreadFocusSeq, streamData.entryBySeq],
  );

  const closeChainPopup = useCallback(() => {
    setThreadFocusSeq(null);
  }, [setThreadFocusSeq]);

  // Handle incoming scroll requests (e.g. from Dashboard, Devtools, or Composer reply pill)
  useEffect(() => {
    if (!scrollTargetSeq) return;
    if (handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostInMain(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostInMain]);

  useEffect(() => {
    if (pendingScrollSeq === null) return;
    const el = turnRefs.current.get(pendingScrollSeq);
    if (!el) return;
    if (typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
    setPendingScrollSeq(null);
  }, [pendingScrollSeq, units, timelineFilter]);

  // Auto-scroll internal popup container (never main window!) when popup opens or changes target seq
  const popupChainEntries = useMemo(
    () =>
      threadFocusSeq !== null
        ? computeIsolatedChainEntries(streamData, threadFocusSeq)
        : [],
    [streamData, threadFocusSeq],
  );

  useEffect(() => {
    if (threadFocusSeq === null || popupChainEntries.length === 0) return;
    const run = () => {
      const scroller = popupScrollRef.current;
      const targetEl = popupTurnRefs.current.get(threadFocusSeq);
      if (scroller && targetEl) {
        scroller.scrollTop = Math.max(0, targetEl.offsetTop - 72);
      }
    };
    if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
      window.requestAnimationFrame(run);
    } else {
      run();
    }
  }, [threadFocusSeq, popupChainEntries.length]);

  // Escape key closes Standalone Popup Thread cleanly
  useEffect(() => {
    if (threadFocusSeq === null) return undefined;
    const onKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        closeChainPopup();
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [threadFocusSeq, closeChainPopup]);

  const toggleRunExpanded = useCallback((runKey: string) => {
    setExpandedRunIds((prev) => ({
      ...prev,
      [runKey]: !prev[runKey],
    }));
  }, []);

  // Floating "+ Quote selection" / "+ Add Quote #N" pill listener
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
      const top = Math.max(8, rect.top - 36);
      const left = Math.min(
        Math.max(12, rect.left + rect.width / 2 - 64),
        (window.innerWidth || 900) - 180,
      );
      setSelectionQuote({ seq, text, top, left });
    };

    const handleMouseUp = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (target?.dataset.selectionQuoteBtn === 'true') return;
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

  const handleSubmitPopupReply = useCallback(() => {
    const trimmed = popupDraft.trim();
    if (!trimmed || popupChainEntries.length === 0) return;
    const tipSeq = popupChainEntries[popupChainEntries.length - 1]!.post.seq;
    const nextExpectedSeq = streamData.maxSeq + 1;
    const ok = submitPost(thread.id, { body: trimmed, inReplyTo: tipSeq });
    if (ok) {
      setPopupDraft('');
      setThreadFocusSeq(nextExpectedSeq, { replace: true });
    }
  }, [
    popupChainEntries,
    popupDraft,
    setThreadFocusSeq,
    streamData.maxSeq,
    submitPost,
    thread.id,
  ]);

  const handlePopupKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      handleSubmitPopupReply();
    }
  };

  const mailGateBanner = pendingHolds.length > 0 && (
    <div className="gl-alert gl-gate-banner">
      <div className="gl-gate-banner-copy">
        <ShieldAlert size={15} aria-hidden="true" />
        <span>
          <strong>{t('mailGateBannerTitle')}</strong>{' '}
          {t('mailGateBannerDesc', { count: pendingHolds.length })}
        </span>
      </div>
      <button
        type="button"
        className="btn-sm btn-confirm"
        onClick={() => jumpToPostInMain(pendingHolds[0]!.triggeredBySeq)}
      >
        #{pendingHolds[0]!.triggeredBySeq}
      </button>
    </div>
  );

  const renderEventRow = (item: ThreadEventItem): ReactNode => (
    <div key={item.id} className="rd-activity-event" data-devtools-event-id={item.id}>
      <span className="gl-spine-dot">{eventIconForAction(item.action)}</span>
      <div className="gl-sys-content">
        <span>
          <IdentityBadge address={item.actor} /> <InlineMentionText text={item.action} />
          {item.detail ? (
            <>
              {' '}
              — <InlineMentionText text={item.detail} />
            </>
          ) : null}
        </span>
        <span style={{ whiteSpace: 'nowrap', color: 'var(--text-muted)' }}>
          {formatLocalDateTime(item.createdAt)}
        </span>
      </div>
    </div>
  );

  const renderInlineStepsList = (run: ThreadRunItem, showFooterActions: boolean): ReactNode => (
    <div className="rd-live-steps-panel">
      <div className="rd-live-steps-list">
        {run.events.map((ev, idx) => {
          const evStatus = resolveEventStatus(ev, run.status);
          const durText = formatEventDuration(ev.durationMs);
          const detailText = ev.detail.trim()
            ? prettifyPlainTextMentions(ev.detail.trim(), { mode: 'name-only' })
            : '';
          return (
            <div
              key={ev.id ?? `${run.runId}-ev-${idx}`}
              className="rd-live-step-row"
              data-step-kind={ev.kind}
              data-step-status={evStatus}
            >
              <span className={`rd-live-step-status is-${evStatus}`} aria-hidden="true">
                {evStatus === 'running' ? (
                  <span className="gl-spinner" />
                ) : evStatus === 'error' ? (
                  <X size={11} strokeWidth={2.5} />
                ) : (
                  <Check size={11} strokeWidth={2.5} />
                )}
              </span>
              <span className="rd-live-step-label">{ev.label}</span>
              {detailText && (
                <span className="rd-live-step-detail" title={detailText}>
                  {detailText}
                </span>
              )}
              {durText && <span className="rd-live-step-dur">{durText}</span>}
            </div>
          );
        })}
      </div>
      {showFooterActions && (
        <div className="rd-live-steps-footer">
          <button
            type="button"
            className="btn-sm"
            onClick={() => openRunInspector(run.runId, thread.id)}
          >
            {t('inspectRun')}
          </button>
          {access.canTalk && run.status === 'running' && (
            <button
              type="button"
              className="btn-sm btn-danger"
              onClick={() => cancelAgentRun(thread.id, run.runId)}
            >
              {t('cancelRun')}
            </button>
          )}
        </div>
      )}
    </div>
  );

  const renderRunRow = (run: ThreadRunItem, scopePrefix = 'main'): ReactNode => {
    const dotCls =
      run.status === 'completed' ? 'ok' : run.status === 'running' ? 'running' : 'err';
    const badgeCls = runStatusBadgeClass(run.status);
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
      <div key={run.id} className="rd-activity-run" data-devtools-run-id={run.runId}>
        <span className={`gl-spine-dot ${dotCls}`}>
          {run.status === 'running' ? (
            <span className="gl-spinner" />
          ) : run.status === 'completed' ? (
            '\u2713'
          ) : (
            '\u2715'
          )}
        </span>
        <div className="rd-run-widget-wrap">
          <div className="gl-run-widget">
            <div className="gl-run-widget-info">
              <span className={`gl-badge ${badgeCls}`}>
                {translateRunStatus(run.status, tc)}
              </span>
              <Avatar address={run.agent} size="xs" />
              <IdentityBadge address={run.agent} />
              <span style={{ color: 'var(--text-muted)' }}>{metaText}</span>
            </div>
            <div className="gl-run-widget-actions">
              {hasSteps && (
                <button
                  type="button"
                  className="btn-sm rd-run-expand-btn"
                  aria-expanded={isExpanded}
                  onClick={() => toggleRunExpanded(runKey)}
                >
                  {isExpanded ? (
                    <ChevronDown size={12} aria-hidden="true" />
                  ) : (
                    <ChevronRight size={12} aria-hidden="true" />
                  )}
                  <span>{isExpanded ? t('collapseToolCalls') : t('expandToolCalls')}</span>
                </button>
              )}
              <button
                type="button"
                className="btn-sm"
                onClick={() => openRunInspector(run.runId, thread.id)}
              >
                {t('inspectRun')}
              </button>
              {access.canTalk && run.status === 'running' && (
                <button
                  type="button"
                  className="btn-sm btn-danger"
                  onClick={() => cancelAgentRun(thread.id, run.runId)}
                >
                  {t('cancelRun')}
                </button>
              )}
            </div>
          </div>
          {hasSteps && isExpanded && renderInlineStepsList(run, false)}
        </div>
      </div>
    );
  };

  const renderLiveRunStrip = (run: ThreadRunItem, scopePrefix: string): ReactNode => {
    const activity = summarizeRunActivity(run);
    const stage = run.deliveryStage;
    const stageText =
      stage === 'held'
        ? t('silentStageHeld')
        : stage === 'waiting'
          ? t('silentStageWaiting')
          : stage === 'queued'
            ? t('silentStageQueued')
            : stage === 'claimed'
              ? t('silentStageClaimed')
              : stage === 'reconciling'
                ? t('silentStageReconciling')
                : activity.activeSummary
                  ? prettifyPlainTextMentions(activity.activeSummary, { mode: 'name-only' })
                  : stage === 'running'
                    ? t('silentStageRunning')
                    : t('silentStageDispatched');
    const hasSteps = activity.steps.length > 0;
    const runKey = `${scopePrefix}:live:${run.runId}`;
    const isExpanded = Boolean(expandedRunIds[runKey]);

    return (
      <div key={runKey} className="rd-live-run-wrap" data-devtools-run-id={run.runId}>
        <button
          type="button"
          className="rd-silent-delivery-row"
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
          <Avatar address={run.agent} size="xs" disablePopover />
          <IdentityBadge address={run.agent} disablePopover />
          <span className="gl-silent-dots" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
          <span className="rd-silent-delivery-text">{stageText}</span>
          {activity.toolCount > 0 && (
            <span className="rd-live-tool-count">
              {t('liveToolCount', { count: activity.toolCount })}
            </span>
          )}
          {hasSteps && (
            <span className="rd-live-chevron" aria-hidden="true">
              {isExpanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
            </span>
          )}
        </button>
        {hasSteps && isExpanded && renderInlineStepsList(run, true)}
      </div>
    );
  };

  const renderAttachments = (post: ThreadPostItem, displayBody: string): ReactNode => {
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
          <div className="gl-note-image-gallery">
            {unembeddedImages.map(({ att, blobUrl }) => (
              <a
                key={`img-${att.uri}`}
                href={blobUrl}
                target="_blank"
                rel="noreferrer"
                className="gl-note-image-card"
                title={att.name}
              >
                <img
                  src={blobUrl}
                  alt={att.name}
                  className="gl-note-image-thumb"
                  loading="lazy"
                />
              </a>
            ))}
          </div>
        )}
        {post.attachments.map((att) => {
          if (att.isText) {
            return (
              <button
                key={att.uri}
                type="button"
                className="gl-att-chip is-clickable"
                title={t('openAttachmentTitle', { path: att.path })}
                onClick={() => openAttachmentInEditor(thread.id, att.path)}
              >
                <FileCode2 size={13} aria-hidden="true" />
                <strong>{att.path}</strong>
                <span className="gl-att-uri">{att.uri}</span>
                <span className="gl-badge">{att.size}</span>
                <span className="gl-att-open-hint">{t('openAttachmentHint')}</span>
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
                className="gl-att-chip is-clickable"
                title={att.name}
              >
                <ImageIcon size={13} aria-hidden="true" />
                <strong>{att.path}</strong>
                <span className="gl-att-uri">{att.uri}</span>
                <span className="gl-badge">{att.size}</span>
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
                className="gl-att-chip is-clickable"
                title={att.name}
              >
                <Download size={13} aria-hidden="true" />
                <strong>{att.path}</strong>
                <span className="gl-att-uri">{att.uri}</span>
                <span className="gl-badge">{att.size}</span>
              </a>
            );
          }
          return (
            <span key={att.uri} className="gl-att-chip">
              <strong>{att.path}</strong>
              <span className="gl-att-uri">{att.uri}</span>
              <span className="gl-badge">{att.size}</span>
            </span>
          );
        })}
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
          const chainCount = computeIsolatedChainEntries(streamData, ref.seq).length;
          return (
            <div key={`ref-${idx}-${ref.seq}`} className={`dl-ref-row ${posCls}${colCls}`}>
              <button
                type="button"
                className="dl-ref-trigger"
                onClick={() => openChainPopup(ref.seq)}
                title={`${t('viewChain')} (#${ref.seq} @${formatVisibleAddress(ref.author)})`}
              >
                <Avatar address={ref.author} size="xs" disablePopover />
                <span className="dl-ref-author">{formatVisibleName(ref.author)}</span>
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
              {chainCount > 1 && (
                <button
                  type="button"
                  className="dl-chain-pill"
                  onClick={() => openChainPopup(ref.seq)}
                >
                  {t('viewChainCount', { count: chainCount })}
                </button>
              )}
            </div>
          );
        })}
      </div>
    );
  };

  const renderTurnSubItems = (entry: StreamPostEntry, scopePrefix: string): ReactNode => {
    const activeRuns =
      timelineFilter === 'conversation'
        ? entry.runs.filter((r) => r.status === 'running')
        : [];
    const hasHolds = entry.holds.length > 0;
    const hasLiveRuns = activeRuns.length > 0;
    const hasAllItems =
      timelineFilter === 'all' && (entry.runs.length > 0 || entry.events.length > 0);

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

  // Standalone Popup Thread Portal (rendered outside .gl-scroll so main page has 0px movement)
  const popupOverlay =
    typeof document !== 'undefined' &&
    threadFocusSeq !== null &&
    popupChainEntries.length > 0
      ? createPortal(
          (() => {
            const firstSeq = popupChainEntries[0]!.post.seq;
            const tipEntry = popupChainEntries[popupChainEntries.length - 1]!;
            const tipSeq = tipEntry.post.seq;
            const participants = Array.from(
              new Set(popupChainEntries.map((e) => e.post.author)),
            );
            const canReplyInPopup = access.canTalk && thread.status === 'open';

            return (
              <div
                className={`sp-popup-overlay ${popupLayout === 'drawer' ? 'is-drawer' : 'is-modal'}`}
                onClick={(e) => {
                  if (e.target === e.currentTarget) {
                    closeChainPopup();
                  }
                }}
              >
                <div
                  className="sp-popup-dialog"
                  role="dialog"
                  aria-modal="true"
                  aria-label={t('popupChainTitle')}
                >
                  <div className="sp-popup-head">
                    <div className="sp-popup-head-left">
                      <strong>{t('popupChainTitle')}</strong>
                      <span className="gl-badge blue">
                        {t('popupChainTurnsRange', {
                          count: popupChainEntries.length,
                          start: firstSeq,
                          end: tipSeq,
                        })}
                      </span>
                      <span className="avatar-stack">
                        {participants.slice(0, 5).map((addr) => (
                          <Avatar key={addr} address={addr} size="xs" disablePopover />
                        ))}
                      </span>
                    </div>
                    <div className="sp-popup-head-actions">
                      <div className="gl-seg-tabs">
                        <button
                          type="button"
                          className={popupLayout === 'modal' ? 'active' : undefined}
                          onClick={() => setPopupLayout('modal')}
                        >
                          {t('popupModeModal')}
                        </button>
                        <button
                          type="button"
                          className={popupLayout === 'drawer' ? 'active' : undefined}
                          onClick={() => setPopupLayout('drawer')}
                        >
                          {t('popupModeDrawer')}
                        </button>
                      </div>
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={closeChainPopup}
                      >
                        {tc('close')}
                      </button>
                    </div>
                  </div>

                  <div ref={popupScrollRef} className="sp-popup-scroll">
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

                      // Inside the linearized popup chain, show stacked quote rows ONLY if the post explicitly quoted multiple references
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

                      return (
                        <div key={`popup-${post.id}`}>
                          {omittedCount > 0 && (
                            <div className="sp-popup-gap">
                              {omittedCount === 1
                                ? t('popupOmittedTurnsOne', { count: 1 })
                                : t('popupOmittedTurnsMany', { count: omittedCount })}
                            </div>
                          )}
                          <div
                            ref={(el) => {
                              if (el) {
                                popupTurnRefs.current.set(post.seq, el);
                              } else {
                                popupTurnRefs.current.delete(post.seq);
                              }
                            }}
                            data-post-seq={post.seq}
                            className={`dl-turn sp-popup-turn${isFocused ? ' is-focus' : ''}${
                              isPopupAdjReply ? ' is-adj-reply' : ''
                            }${hasPopupAdjBelow ? ' has-adj-reply-below' : ''}${
                              isContinuousSame ? ' is-same-speaker' : ''
                            }`}
                          >
                            {renderReferenceStack(popupQuoteRows)}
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
                                    </div>
                                    <div className="sp-popup-turn-actions">
                                      {access.canTalk && (
                                        <button
                                          type="button"
                                          className="btn-subtle"
                                          onClick={() => {
                                            handleAddQuoteFromPost(entry);
                                            closeChainPopup();
                                          }}
                                        >
                                          {t('addQuote')}
                                        </button>
                                      )}
                                      <button
                                        type="button"
                                        className="btn-subtle"
                                        onClick={() => {
                                          closeChainPopup();
                                          jumpToPostInMain(post.seq);
                                        }}
                                      >
                                        {t('popupLocateInMain')}
                                      </button>
                                    </div>
                                  </div>
                                )}
                                <div className="dl-body dl-turn-prose gl-note-body">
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
                                {renderTurnSubItems(entry, 'popup')}
                              </div>
                            </div>
                          </div>
                        </div>
                      );
                    })}
                  </div>

                  {canReplyInPopup && (
                    <div className="sp-popup-foot">
                      <Avatar address={viewer} size="xs" disablePopover />
                      <input
                        type="text"
                        value={popupDraft}
                        onChange={(e) => setPopupDraft(e.target.value)}
                        onKeyDown={handlePopupKeyDown}
                        placeholder={t('popupReplyPlaceholder', { seq: tipSeq })}
                      />
                      <button
                        type="button"
                        className="btn-sm btn-confirm"
                        disabled={!popupDraft.trim()}
                        onClick={handleSubmitPopupReply}
                      >
                        {t('popupReplySubmit')}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            );
          })(),
          document.body,
        )
      : null;

  return (
    <div ref={timelineWrapRef} data-devtools-chat-root="true">
      <div className="gl-activity-bar">
        <h2>{t('activityHeading')}</h2>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          {hasFoldedUnits && (
            <button
              type="button"
              className="btn-subtle"
              onClick={() => setExpandAll(true)}
            >
              {t('expandAllTurns')}
            </button>
          )}
          {canFoldBack && (
            <button
              type="button"
              className="btn-subtle"
              onClick={() => {
                setExpandAll(false);
                setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS);
                setPinnedSeqs([]);
              }}
            >
              {t('foldEarlierTurns')}
            </button>
          )}

          <div className="gl-seg-tabs">
            <button
              type="button"
              className={timelineFilter === 'conversation' ? 'active' : undefined}
              onClick={() => setTimelineFilter('conversation')}
            >
              {t('tabConversation', { count: postsCount })}
            </button>
            <button
              type="button"
              className={timelineFilter === 'all' ? 'active' : undefined}
              onClick={() => setTimelineFilter('all')}
            >
              {t('tabAllActivity')}
            </button>
          </div>
        </div>
      </div>

      {mailGateBanner}

      <div className="dl-stream">
        {timelineFilter === 'all' && streamData.leadingEvents.length > 0 && (
          <div className="rd-activity-stack" style={{ marginBottom: 8 }}>
            {streamData.leadingEvents.map((ev) => renderEventRow(ev))}
          </div>
        )}

        {units.map((unit) => {
          if (unit.kind === 'fold') {
            return (
              <div key={unit.key} className="dl-collapsed-break">
                <button
                  type="button"
                  className="dl-break-btn"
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
                </button>
                <span className="dl-break-dot" aria-hidden="true">
                  &middot;
                </span>
                <button
                  type="button"
                  className="dl-break-btn is-secondary"
                  onClick={() => setExpandAll(true)}
                >
                  {t('expandAllTurns')}
                </button>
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
            if (typeof window !== 'undefined' && typeof window.getSelection === 'function') {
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
              className={turnClass}
              onDoubleClick={handleTurnDoubleClick}
            >
              {renderReferenceStack(referenceRows)}

              {(access.canTalk || chainCount > 1) && (
                <div className="dl-actions">
                  {chainCount > 1 && (
                    <button
                      type="button"
                      className="dl-act-btn"
                      onClick={() => openChainPopup(post.seq)}
                      title={`${t('viewChain')} (${chainCount})`}
                    >
                      <GitBranch size={12} aria-hidden="true" />
                      <span>{chainCount}</span>
                    </button>
                  )}
                  {access.canTalk && (
                    <>
                      <button
                        type="button"
                        className="dl-act-btn"
                        onClick={() => handleAddQuoteFromPost(entry)}
                        title={t('quoteReply')}
                      >
                        <Quote size={11} aria-hidden="true" />
                        <span>{t('quoteShort')}</span>
                      </button>
                      <button
                        type="button"
                        className="dl-act-btn"
                        onClick={() => handleReplyToPost(post)}
                        title={`${t('reply')} (${t('doubleClickToReplyHint')})`}
                      >
                        <CornerUpLeft size={12} aria-hidden="true" />
                        <span>{t('reply')}</span>
                      </button>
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
                            <span className="dl-adj-arrow" aria-hidden="true">
                              &#8627;
                            </span>
                            #{post.inReplyTo}
                          </button>
                        )}
                      </div>
                    </div>
                  )}

                  <div className="dl-body dl-turn-prose gl-note-body">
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
                      <span>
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
                      </span>
                      <button
                        type="button"
                        className="dl-chain-pill is-visible"
                        onClick={() =>
                          openChainPopup(
                            nonAdjacentChildSeqs[nonAdjacentChildSeqs.length - 1]!,
                          )
                        }
                      >
                        {t('viewChain')}
                      </button>
                    </div>
                  )}
                </div>
              </div>
            </article>
          );
        })}

        {streamData.orphanHolds.length > 0 && (
          <div className="rd-hold-stack" style={{ marginTop: 8 }}>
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
          <div className="rd-activity-stack" style={{ marginTop: 8 }}>
            {streamData.orphanRuns.map((run) => renderRunRow(run, 'orphan'))}
          </div>
        )}
      </div>

      {selectionQuote && (
        <button
          type="button"
          className="gl-selection-quote-btn"
          data-selection-quote-btn="true"
          style={{ top: `${selectionQuote.top}px`, left: `${selectionQuote.left}px` }}
          onClick={(e) => {
            e.stopPropagation();
            const entry = streamData.entryBySeq.get(selectionQuote.seq);
            if (!entry) return;
            if (typeof window.getSelection === 'function') {
              const sel = window.getSelection();
              sel?.removeAllRanges?.();
            }
            handleAddQuoteFromPost(entry, selectionQuote.text);
          }}
        >
          {pendingQuotes.length > 0
            ? t('addQuoteSelectionNext', {
                index: pendingQuotes.length + 1,
                seq: selectionQuote.seq,
              })
            : t('quoteSelection')}
        </button>
      )}

      {popupOverlay}
    </div>
  );
}
