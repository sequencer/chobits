import {
  memo, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState,
  type MouseEvent as ReactMouseEvent, type Ref,
} from 'react';
import {
  Button, InlineLoading, InlineNotification, Layer, Tag, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTabs } from '../../components/FastCarbon';
import { FloatingContextMenu, menuAction, type ContextMenuAction } from '../../components/FloatingContextMenu';
import { matchesThreadIdentity } from '../../types/models';
import {
  Branch, Checkmark, ChevronDown, ChevronRight, Close, Edit,
  Launch, Layers, ListChecked, Quotes, Reply, StopFilled,
} from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { sameIdentity } from '../../api/studioPermissions';
import { timelineThread } from '../../lib/threadHistory';
import { useSafeTimeout } from '../../lib/useTimers';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatVisibleAddress, prettifyComposerText, prettifyPlainTextMentions, stripAddressUuids,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { InlineMentionText } from '../../lib/inlineMention';
import { MarkdownBody, extractSiteFromAddress } from '../../lib/markdownRenderer';
import { createProgrammaticScrollTracker, runProgrammaticScroll } from '../../lib/programmaticScroll';
import { RunProblem } from '../../components/RunProblem';
import { formatEventDuration, hasRunProblem, resolveEventStatus, RUN_STATUS_INDICATOR, summarizeRunActivity } from '../../lib/runStatus';
import {
  computeUnreadContextScrollTop, resolveInitialThreadLanding,
} from '../../lib/threadLanding';
import {
  LATEST_REPLIES, REVEAL_MORE_STEP, buildStreamUnits, createThreadStreamBuilder,
  moveReplyWindow, replyRange, windowAroundPost, type ReplyWindow,
  computeFusibleReplyChain, computeIsolatedChainEntries, formatStructuredQuoteBlock,
  isPostCompatibleWithFuseSelection, isValidFuseReplyChain,
  type PostReferenceRow, type StreamPostEntry, type ThreadStreamData,
} from '../../lib/threadStream';
import type {
  ComposerQuoteItem, Thread, ThreadEventItem, ThreadFuseDraft, ThreadPostItem, ThreadRunItem, TimelineFilter,
} from '../../types/models';
import { FuseReviewModal } from './FuseReviewModal';
import { FuseSelectBar } from './FuseSelectBar';
import { PostAttachments } from './PostAttachments';
import { PostEditForm } from './PostEditForm';
import { PostEditHistoryModal } from './PostEditHistoryModal';
import { ScrollAnchorBoundary } from './ScrollAnchorBoundary';
import { useFuseSelection } from './useFuseSelection';
import { ExecutionGateHoldCard } from './ExecutionGateHoldCard';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-tabs.scss';
import './thread.scss';

export interface ThreadNavigation {
  hasNewer: boolean;
  jumpLatest(): void;
}

export interface ThreadTimelineProps {
  thread: Thread;
  navigationRef?: Ref<ThreadNavigation>;
}

interface PendingSelectionQuote { seq: number; text: string; top: number; left: number; }
type FuseCompatibility = 'none' | 'compatible' | 'incompatible' | 'ineligible';
interface PostContextMenuState { position: { x: number; y: number }; actions: ContextMenuAction[]; }

interface TimelineError { title: string; message: string; }

interface TimelineTurnHandlers {
  registerRef: (seq: number, el: HTMLElement | null) => void;
  openChain: (seq: number) => void;
  focusSeq: (seq: number) => void;
  locateInMain: (seq: number) => void;
  reply: (post: ThreadPostItem, closeChain: boolean) => void;
  startEdit: (seq: number) => void;
  cancelEdit: () => void;
  openEditHistory: (seq: number) => void;
  contextMenu: (post: ThreadPostItem, chainCount: number, isChain: boolean, e: ReactMouseEvent<HTMLElement>) => void;
  selectClick: (seq: number, e: ReactMouseEvent<HTMLElement>) => void;
  toggleSelectSeq: (seq: number, shiftKey: boolean) => void;
  fuseChainFromPost: (seq: number) => void;
  onError: (err: TimelineError) => void;
}

function shouldAllowNativeContextMenu(e: ReactMouseEvent<HTMLElement>): boolean {
  if (e.shiftKey) return true;
  if ((e.target as HTMLElement | null)?.closest('a, img, audio, video')) return true;
  if (typeof window !== 'undefined' && typeof window.getSelection === 'function') {
    const sel = window.getSelection();
    if (sel && sel.rangeCount > 0 && !sel.isCollapsed && sel.toString().trim()) {
      const postEl = (e.currentTarget as HTMLElement | null) ?? null;
      if (postEl && sel.anchorNode && postEl.contains(sel.anchorNode)) return true;
    }
  }
  return false;
}

function computeFusibleChainLengthMap(
  data: Pick<ThreadStreamData, 'posts' | 'postsBySeq'>,
  seqs: readonly number[],
): Map<number, number> {
  const result = new Map<number, number>();
  if (seqs.length === 0) return result;
  const childrenByParent = new Map<number, number[]>();
  for (const post of data.posts) {
    if (post.fusedIntoSeq != null || post.inReplyTo == null) continue;
    const list = childrenByParent.get(post.inReplyTo);
    if (list) list.push(post.seq);
    else childrenByParent.set(post.inReplyTo, [post.seq]);
  }
  for (const seq of seqs) {
    const seed = data.postsBySeq.get(seq);
    if (!seed || seed.fusedIntoSeq != null) {
      result.set(seq, 0);
      continue;
    }
    const visited = new Set<number>([seq]);
    let count = 1;
    let curParent = seed.inReplyTo ?? null;
    while (curParent != null && !visited.has(curParent)) {
      const p = data.postsBySeq.get(curParent);
      if (!p || p.fusedIntoSeq != null) break;
      visited.add(curParent);
      count += 1;
      curParent = p.inReplyTo ?? null;
    }
    let tip = seq;
    while (true) {
      const nextChildren = (childrenByParent.get(tip) ?? []).filter((c) => !visited.has(c));
      if (nextChildren.length !== 1) break;
      const next = nextChildren[0]!;
      visited.add(next);
      count += 1;
      tip = next;
    }
    result.set(seq, count);
  }
  return result;
}

const EMPTY_QUOTES: ComposerQuoteItem[] = [];
const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;

function arrayShallowEqual<T>(a: readonly T[], b: readonly T[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (!Object.is(a[i], b[i])) return false;
  return true;
}

function refRowsEqual(a: readonly PostReferenceRow[], b: readonly PostReferenceRow[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!; const y = b[i]!;
    if (x.seq !== y.seq || x.author !== y.author || x.snippet !== y.snippet || x.isExplicitQuote !== y.isExplicitQuote || x.isOriginCollapsed !== y.isOriginCollapsed) return false;
  }
  return true;
}

function getOffsetTopWithinScroller(el: HTMLElement, scroller: HTMLElement): number {
  let top = 0;
  for (let cur: HTMLElement | null = el; cur && cur !== scroller; cur = cur.offsetParent as HTMLElement | null) top += cur.offsetTop;
  return top;
}

function clampScrollTop(scroller: HTMLElement): number {
  const maxScrollTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  return Math.max(0, Math.min(maxScrollTop, scroller.scrollTop));
}

const EventRow = memo(function EventRow({ item }: { item: ThreadEventItem }) {
  return (
    <div className="cb-activity-event" data-devtools-event-id={item.id}>
      <div className="cb-activity-event-main">
        <IdentityBadge address={item.actor} />
        <InlineMentionText text={item.action} />
        {item.detail ? (<><span aria-hidden="true">&mdash;</span><InlineMentionText text={item.detail} /></>) : null}
      </div>
      <span className="cb-activity-event-time mono">{formatLocalDateTime(item.createdAt)}</span>
    </div>
  );
});

const RunActivityItem = memo(function RunActivityItem({
  run, threadId, canTalk, variant, onError,
}: { run: ThreadRunItem; threadId: string; canTalk: boolean; variant: 'tile' | 'live'; onError: (err: TimelineError) => void }) {
  const actions = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const [isExpanded, setIsExpanded] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const threadIdRef = useRef(threadId);
  useEffect(() => { threadIdRef.current = threadId; }, [threadId]);

  const handleCancelRun = async () => {
    if (cancelling) return;
    const reqThreadId = threadId;
    setCancelling(true);
    try {
      const res = await actions.cancelAgentRun(reqThreadId, run.runId);
      if (res.error && threadIdRef.current === reqThreadId) {
        onError({ title: tc('errorTitle'), message: res.error });
      }
    } finally {
      setCancelling(false);
    }
  };

  const activity = summarizeRunActivity(run);
  const hasSteps = activity.steps.length > 0;
  const stepsPanel = hasSteps && isExpanded && (
    <div className="cb-live-steps-panel">
      {run.events.map((ev, idx) => {
        const evStatus = resolveEventStatus(ev, run.status);
        const durText = formatEventDuration(ev.durationMs);
        const detailText = ev.detail.trim() ? prettifyPlainTextMentions(ev.detail.trim(), { mode: 'name-only' }) : '';
        return (
          <div key={ev.id ?? `${run.runId}-ev-${idx}`} className="cb-live-step-row" data-step-kind={ev.kind} data-step-status={evStatus}>
            {evStatus === 'running' ? <InlineLoading status="active" /> : evStatus === 'error' ? <Close size={14} aria-hidden="true" /> : <Checkmark size={14} aria-hidden="true" />}
            <span className="cb-live-step-label">{ev.label}</span>
            {detailText && <span className="cb-live-step-detail" title={detailText}>{detailText}</span>}
            {durText && <span className="cb-live-step-dur">{durText}</span>}
          </div>
        );
      })}
      {variant === 'live' && (
        <div className="cb-live-steps-footer">
          <Button kind="ghost" size="sm" onClick={() => actions.openRunInspector(run.runId, threadId)}>{t('inspectRun')}</Button>
          {canTalk && run.status === 'running' && (
            <Button kind="danger--tertiary" size="sm" disabled={cancelling} renderIcon={StopFilled} onClick={() => void handleCancelRun()}>{t('cancelRun')}</Button>
          )}
        </div>
      )}
    </div>
  );

  if (variant === 'live') {
    const stageText =
      run.deliveryStage === 'queued' ? t('silentStageQueued')
      : run.deliveryStage === 'claimed' ? t('silentStageClaimed')
      : run.deliveryStage === 'reconciling' ? t('silentStageReconciling')
      : activity.activeSummary ? prettifyPlainTextMentions(activity.activeSummary, { mode: 'name-only' })
      : run.deliveryStage === 'running' ? t('silentStageRunning') : t('silentStageDispatched');
    return (
      <div className="cb-live-run-wrap" data-devtools-run-id={run.runId}>
        <button
          type="button" className="cb-live-run-trigger" data-delivery-stage={run.deliveryStage ?? 'dispatched'}
          aria-expanded={hasSteps ? isExpanded : undefined}
          title={hasSteps ? (isExpanded ? t('collapseToolCalls') : t('expandToolCalls')) : t('inspectRun')}
          onClick={() => (hasSteps ? setIsExpanded((v) => !v) : actions.openRunInspector(run.runId, threadId))}
        >
          <IconIndicator kind="in-progress" label={translateRunStatus(run.status, tc)} />
          <Avatar address={run.agent} size="xs" disablePopover />
          <IdentityBadge address={run.agent} disablePopover />
          <span className="cb-live-run-text">{stageText}</span>
          {activity.toolCount > 0 && <span className="cb-live-run-count mono">{t('liveToolCount', { count: activity.toolCount })}</span>}
          {hasSteps && (isExpanded ? <ChevronDown size={16} aria-hidden="true" /> : <ChevronRight size={16} aria-hidden="true" />)}
        </button>
        {stepsPanel}
      </div>
    );
  }

  const batchedLabel = (run.coalescedPostSeqs?.length ?? 0) > 1
    ? ` (${t('runBatchedTriggers', { seqs: run.coalescedPostSeqs!.map((s) => `#${s}`).join(', ') })})`
    : '';
  const metaText = (activity.toolCount > 0
    ? t('runToolsMeta', { seq: run.triggeredBySeq, tools: activity.toolCount, duration: run.duration })
    : t('runInlineMeta', { seq: run.triggeredBySeq, events: activity.steps.length, duration: run.duration })) + batchedLabel;
  return (
    <Layer>
      <Tile className="cb-run-tile" data-devtools-run-id={run.runId}>
        <div className="cb-run-tile-row">
          <div className="cb-run-tile-info">
            <IconIndicator kind={RUN_STATUS_INDICATOR[run.status] ?? 'informative'} label={translateRunStatus(run.status, tc)} />
            <Avatar address={run.agent} size="xs" />
            <IdentityBadge address={run.agent} />
            <span className="cb-run-meta">{metaText}</span>
          </div>
          <div className="cb-run-tile-actions">
            {hasSteps && (
              <Button kind="ghost" size="sm" renderIcon={isExpanded ? ChevronDown : ChevronRight} aria-expanded={isExpanded} onClick={() => setIsExpanded((v) => !v)}>
                {isExpanded ? t('collapseToolCalls') : t('expandToolCalls')}
              </Button>
            )}
            <Button kind="tertiary" size="sm" onClick={() => actions.openRunInspector(run.runId, threadId)}>{t('inspectRun')}</Button>
            {canTalk && run.status === 'running' && (
              <Button kind="danger--tertiary" size="sm" disabled={cancelling} renderIcon={StopFilled} onClick={() => void handleCancelRun()}>{t('cancelRun')}</Button>
            )}
          </div>
        </div>
        <RunProblem run={run} />
        {stepsPanel}
      </Tile>
    </Layer>
  );
});

// Keep memoized rows independent of the stream's lazy child lookups. Retaining
// those getters would keep an old copy of the entire reply tree alive per row.
function turnContent(entry: StreamPostEntry, showDownstream: boolean) {
  const { post, extracted, runs, events, holds, foldedPosts, foldedParentLinkSeq } = entry;
  return {
    post, extracted, runs, events, holds, foldedPosts, foldedParentLinkSeq,
    nonAdjacentChildSeqs: showDownstream ? entry.nonAdjacentChildSeqs : [],
  };
}

interface TimelineTurnProps {
  mode: 'main' | 'chain';
  thread: Thread;
  threadId: string;
  localSite: string | null;
  entry: ReturnType<typeof turnContent>;
  referenceRows: readonly PostReferenceRow[];
  timelineFilter: TimelineFilter;
  canTalk: boolean;
  canEdit: boolean;
  isEditing: boolean;
  turnClass: string;
  isSameSpeaker: boolean;
  isAdjacentReply: boolean;
  showDownstreamRefs: boolean;
  chainCount: number;
  omittedCount: number;
  selectMode: boolean;
  showSelectCheckbox: boolean;
  isFuseSelected: boolean;
  fuseCompatibility: FuseCompatibility;
  fusibleChainCount: number;
  handlers: TimelineTurnHandlers;
}

function FoldedSources({ threadId, post, loaded, localSite, onError }: {
  threadId: string; post: ThreadPostItem; loaded: ThreadPostItem[]; localSite: string | null;
  onError: TimelineTurnHandlers['onError'];
}) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const [foldedOpen, setFoldedOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [fetched, setFetched] = useState<ThreadPostItem[]>([]);
  const seqs = [...new Set(post.fusedSourceSeqs)].sort((a, b) => a - b);
  const bySeq = new Map([...fetched, ...loaded].map((source) => [source.seq, source]));
  const foldedPosts = seqs.flatMap((seq) => bySeq.get(seq) ?? []);

  const toggleSources = async () => {
    setFoldedOpen(!foldedOpen);
    if (foldedOpen || loading || foldedPosts.length === seqs.length) return;
    setLoading(true);
    const { posts } = await actions.loadThreadPostSources(threadId, seqs.filter((seq) => !bySeq.has(seq)));
    if (posts) setFetched((prev) => [...prev, ...posts]);
    setLoading(false);
  };

  return (
    <div className="cb-fused-section" data-testid={`fused-section-${post.seq}`}>
      <div className="cb-fused-bar">
        <Tag type="teal" size="sm">
          {t('fuseAgreementTag', { count: seqs.length })}
        </Tag>
        <button
          type="button"
          className="cb-fused-toggle-btn"
          aria-expanded={foldedOpen}
          data-testid={`fused-toggle-${post.seq}`}
          onClick={toggleSources}
        >
          {foldedOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
          <span>
            {foldedOpen
              ? t('fuseHideFoldedBtn')
              : t('fuseShowFoldedBtn', {
                  count: seqs.length,
                  start: seqs[0]!,
                  end: seqs[seqs.length - 1]!,
                })}
          </span>
        </button>
      </div>
      {foldedOpen && (
        <div className="cb-folded-posts-box" data-testid={`folded-posts-${post.seq}`}>
          {loading && <InlineLoading description={t('fuseLoadingSources')} />}
          {!loading && foldedPosts.length < seqs.length && <span role="alert">{t('fuseMissingSources')}</span>}
          {foldedPosts.map((fp) => (
            <div key={`folded-${fp.id}`} className="cb-folded-post-item" data-testid={`folded-post-${fp.seq}`}>
              <div className="cb-folded-post-head">
                <Avatar address={fp.author} size="sm" disablePopover />
                <IdentityBadge address={fp.author} localSite={localSite} hideAt />
                <span className="dl-meta-time">#{fp.seq} &middot; {formatLocalDateTime(fp.createdAt)}</span>
              </div>
              <div className="cb-folded-post-body">
                <MarkdownBody
                  text={fp.body}
                  mentions={fp.mentions}
                  attachments={fp.attachments}
                  authorSite={extractSiteFromAddress(fp.author)}
                  localSite={localSite}
                  onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                />
                <PostAttachments attachments={fp.attachments} threadId={threadId} onError={onError} />
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

const TimelineTurn = memo(
  function TimelineTurn({
    mode, thread, threadId, localSite, entry, referenceRows, timelineFilter, canTalk, canEdit, isEditing, turnClass,
    isSameSpeaker, isAdjacentReply, showDownstreamRefs, chainCount, omittedCount,
    selectMode, showSelectCheckbox, isFuseSelected, fuseCompatibility, fusibleChainCount,
    handlers,
  }: TimelineTurnProps) {
    const actions = useStudioActions();
    const t = useSliceT(THREAD_MESSAGES);
    const { post, extracted, runs, events, holds, nonAdjacentChildSeqs, foldedPosts } = entry;
    const isChain = mode === 'chain';
    const handleDoubleClick = (e: ReactMouseEvent<HTMLElement>) => {
      if (isEditing || selectMode || !canTalk || (e.target as HTMLElement | null)?.closest('button, a, input, textarea, pre, code, img, audio, video')) return;
      const sel = typeof window !== 'undefined' && typeof window.getSelection === 'function' ? window.getSelection() : null;
      if (sel && !sel.isCollapsed && sel.toString().trim()) return;
      handlers.reply(post, isChain);
    };

    const visibleRuns = timelineFilter === 'conversation' ? runs.filter((r) => r.status === 'running' || hasRunProblem(r)) : runs;
    const hasSubItems = holds.length > 0 || visibleRuns.length > 0 || (timelineFilter === 'all' && events.length > 0);
    const effectiveTurnClass = [
      turnClass,
      selectMode ? 'is-fuse-selectable' : '',
      isFuseSelected ? 'is-fuse-selected' : '',
      selectMode && fuseCompatibility === 'incompatible' ? 'is-fuse-incompatible' : '',
      selectMode && fuseCompatibility === 'ineligible' ? 'is-fuse-ineligible' : '',
    ].filter(Boolean).join(' ');

    const article = (
      <article
        id={isChain ? undefined : `note-${post.id}`}
        ref={(el) => handlers.registerRef(post.seq, el)}
        data-post-seq={post.seq}
        data-devtools-post-seq={post.seq}
        className={effectiveTurnClass}
        onDoubleClick={handleDoubleClick}
        onClick={(e) => {
          if (selectMode) handlers.selectClick(post.seq, e);
        }}
        onContextMenu={(e) => handlers.contextMenu(post, chainCount, isChain, e)}
      >
        {referenceRows.length > 0 && (
          <div className="dl-refs-stack">
            {referenceRows.map((ref, idx) => (
              <div key={`ref-${idx}-${ref.seq}`} className={`dl-ref-row ${idx === 0 ? 'is-first-ref' : 'is-mid-ref'}${ref.isOriginCollapsed ? ' is-collapsed-origin' : ''}`}>
                <button type="button" className="dl-ref-trigger" onClick={() => handlers.openChain(ref.seq)} title={`${t('viewChain')} (#${ref.seq} @${formatVisibleAddress(ref.author)})`}>
                  <Avatar address={ref.author} size="xs" disablePopover />
                  <span className="dl-ref-author"><IdentityBadge address={ref.author} localSite={localSite} hideAt disablePopover /></span>
                  <span className="dl-ref-seq mono">#{ref.seq}</span>
                  <span className="dl-ref-quote-pill">
                    {ref.isExplicitQuote && <span className="dl-ref-quote-mark" aria-hidden="true">&ldquo;</span>}
                    <span className={`dl-ref-snippet${ref.isExplicitQuote ? ' is-explicit-quote' : ''}`}>{ref.snippet}</span>
                    {ref.isExplicitQuote && <span className="dl-ref-quote-mark" aria-hidden="true">&rdquo;</span>}
                  </span>
                </button>
              </div>
            ))}
          </div>
        )}

        {!selectMode && (isChain || canTalk || chainCount > 1) && (
          <div className="dl-actions">
            {isChain ? (
              <IconButton kind="ghost" size="sm" label={t('popupLocateInMain')} onClick={() => handlers.locateInMain(post.seq)}><Launch size={16} /></IconButton>
            ) : chainCount > 1 && (
              <Button kind="ghost" size="sm" renderIcon={Branch} onClick={() => handlers.openChain(post.seq)} title={`${t('viewChain')} (${chainCount})`}>{chainCount}</Button>
            )}
            {!isChain && canTalk && fusibleChainCount >= 2 && (
              <IconButton
                kind="ghost"
                size="sm"
                label={t('fusePostChainBtn')}
                data-testid={`fuse-turn-chain-${post.seq}`}
                onClick={() => handlers.fuseChainFromPost(post.seq)}
              >
                <Layers size={16} />
              </IconButton>
            )}
            {canEdit && !isEditing && (
              <IconButton
                kind="ghost"
                size="sm"
                label={t('editPost')}
                data-testid={`edit-post-btn-${post.seq}`}
                onClick={() => handlers.startEdit(post.seq)}
              >
                <Edit size={16} />
              </IconButton>
            )}
            {canTalk && !isEditing && (
              <IconButton kind="ghost" size="sm" label={`${t('reply')} (${t('doubleClickToReplyHint')})`} onClick={() => handlers.reply(post, isChain)}><Reply size={16} /></IconButton>
            )}
          </div>
        )}

        <div className="dl-row">
          {showSelectCheckbox && (
            <button
              type="button"
              role="checkbox"
              aria-checked={isFuseSelected}
              aria-label={t('fuseSelectPostAria', { seq: post.seq })}
              data-fuse-select-control="true"
              data-testid={`fuse-select-seq-${post.seq}`}
              disabled={fuseCompatibility === 'ineligible'}
              className={`cb-fuse-check-btn${isFuseSelected ? ' is-checked' : ''}${fuseCompatibility === 'incompatible' ? ' is-incompatible' : ''}`}
              onClick={(e) => {
                e.stopPropagation();
                handlers.toggleSelectSeq(post.seq, e.shiftKey);
              }}
            >
              {isFuseSelected && <Checkmark size={12} aria-hidden="true" />}
            </button>
          )}
          <div className="dl-avatar-col">
            {isSameSpeaker ? <span className="dl-gutter-seq">#{post.seq}</span> : <Avatar address={post.author} size="md" />}
          </div>
          <div className="dl-main-col">
            {!isSameSpeaker && (
              <div className="dl-head">
                <div className="dl-author-line">
                  <IdentityBadge address={post.author} localSite={localSite} />
                  <span className="dl-meta-time">#{post.seq} &middot; {formatLocalDateTime(post.createdAt)}</span>
                  {(post.editSeq ?? 0) > 0 && (
                    <button
                      type="button"
                      className="cb-post-edited-badge"
                      data-testid={`post-edited-badge-${post.seq}`}
                      title={t('editedBadgeTitle', {
                        count: post.editSeq ?? 1,
                        time: formatLocalDateTime(post.editedAt ?? post.createdAt),
                      })}
                      onClick={() => handlers.openEditHistory(post.seq)}
                    >
                      ({t('editedBadge')})
                    </button>
                  )}
                  {isAdjacentReply && typeof post.inReplyTo === 'number' && (
                    isChain ? (
                      <span className="dl-adj-pill"><span aria-hidden="true">&#8627;</span>#{post.inReplyTo}</span>
                    ) : (
                      <button type="button" className="dl-adj-pill" onClick={() => handlers.openChain(post.seq)} title={t('adjacentReplyTitle', { seq: post.inReplyTo })}>
                        <span aria-hidden="true">&#8627;</span>#{post.inReplyTo}
                      </button>
                    )
                  )}
                  {entry.foldedParentLinkSeq != null && (
                    <button
                      type="button"
                      className="dl-adj-pill"
                      onClick={() => handlers.openChain(entry.foldedParentLinkSeq!)}
                      title={`Reply to folded post #${entry.foldedParentLinkSeq}`}
                    >
                      <span aria-hidden="true">&#8627;</span>#{entry.foldedParentLinkSeq} (folded)
                    </button>
                  )}
                </div>
              </div>
            )}

            {isEditing ? (
              <PostEditForm thread={thread} post={post} onClose={handlers.cancelEdit} />
            ) : (
              <>
                <div className="dl-turn-prose">
                  <MarkdownBody
                    text={extracted.displayBody}
                    mentions={post.mentions}
                    attachments={post.attachments}
                    authorSite={extractSiteFromAddress(post.author)}
                    localSite={localSite}
                    onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                    onJumpSeq={isChain ? handlers.focusSeq : handlers.openChain}
                    onOpenChain={isChain ? handlers.focusSeq : handlers.openChain}
                    openChainLabel={t('viewChain')}
                  />
                  {isSameSpeaker && (post.editSeq ?? 0) > 0 && (
                    <button
                      type="button"
                      className="cb-post-edited-badge is-inline"
                      data-testid={`post-edited-badge-${post.seq}`}
                      title={t('editedBadgeTitle', {
                        count: post.editSeq ?? 1,
                        time: formatLocalDateTime(post.editedAt ?? post.createdAt),
                      })}
                      onClick={() => handlers.openEditHistory(post.seq)}
                    >
                      ({t('editedBadge')})
                    </button>
                  )}
                </div>

                {Boolean(post.fusedSourceSeqs?.length) && (
                  <FoldedSources threadId={threadId} post={post} loaded={foldedPosts} localSite={localSite} onError={handlers.onError} />
                )}

                <PostAttachments attachments={post.attachments} threadId={threadId} onError={handlers.onError} />
              </>
            )}

            {hasSubItems && (
              <div className="dl-sub-items" aria-live="polite">
                {holds.map((hold) => <ExecutionGateHoldCard key={`hold:${hold.id}`} hold={hold} canDecide variant="thread" />)}
                {visibleRuns.map((run) => (
                  <RunActivityItem
                    key={run.id}
                    run={run}
                    threadId={threadId}
                    canTalk={canTalk}
                    variant={timelineFilter === 'conversation' && run.status === 'running' ? 'live' : 'tile'}
                    onError={handlers.onError}
                  />
                ))}
                {timelineFilter === 'all' && events.map((ev) => <EventRow key={ev.id} item={ev} />)}
              </div>
            )}

            {showDownstreamRefs && (
              <div className="dl-downstream">
                <button type="button" className="dl-downstream-link" onClick={() => handlers.openChain(nonAdjacentChildSeqs[nonAdjacentChildSeqs.length - 1]!)}>
                  {nonAdjacentChildSeqs.length === 1
                    ? t('laterReferencesOne', { count: 1, seqs: `#${nonAdjacentChildSeqs[0]}` })
                    : t('laterReferencesMany', { count: nonAdjacentChildSeqs.length, seqs: nonAdjacentChildSeqs.slice(0, 4).map((s) => `#${s}`).join(', ') })}
                </button>
              </div>
            )}
          </div>
        </div>
      </article>
    );

    if (!isChain) return article;
    return (
      <div className="cb-central-chain-item">
        {omittedCount > 0 && (
          <div className="cb-chain-gap">
            {omittedCount === 1 ? t('popupOmittedTurnsOne', { count: 1 }) : t('popupOmittedTurnsMany', { count: omittedCount })}
          </div>
        )}
        {article}
      </div>
    );
  },
  (prev, next) =>
    prev.mode === next.mode && prev.thread === next.thread && prev.threadId === next.threadId && prev.localSite === next.localSite && prev.entry.post === next.entry.post &&
    prev.entry.extracted.displayBody === next.entry.extracted.displayBody && prev.timelineFilter === next.timelineFilter &&
    prev.canTalk === next.canTalk && prev.canEdit === next.canEdit && prev.isEditing === next.isEditing &&
    prev.turnClass === next.turnClass && prev.isSameSpeaker === next.isSameSpeaker &&
    prev.isAdjacentReply === next.isAdjacentReply && prev.showDownstreamRefs === next.showDownstreamRefs &&
    prev.chainCount === next.chainCount && prev.omittedCount === next.omittedCount &&
    prev.selectMode === next.selectMode && prev.showSelectCheckbox === next.showSelectCheckbox &&
    prev.isFuseSelected === next.isFuseSelected && prev.fuseCompatibility === next.fuseCompatibility &&
    prev.fusibleChainCount === next.fusibleChainCount && prev.handlers === next.handlers &&
    arrayShallowEqual(prev.entry.runs, next.entry.runs) && arrayShallowEqual(prev.entry.events, next.entry.events) &&
    arrayShallowEqual(prev.entry.holds, next.entry.holds) &&
    (!next.showDownstreamRefs || arrayShallowEqual(prev.entry.nonAdjacentChildSeqs, next.entry.nonAdjacentChildSeqs)) &&
    arrayShallowEqual(prev.entry.foldedPosts, next.entry.foldedPosts) &&
    refRowsEqual(prev.referenceRows, next.referenceRows),
);

const NEAR_BOTTOM_PX = 120;

function useMarkVisibleThreadRead(
  threadId: string,
  latestSeq: number | undefined,
  getScroller: () => HTMLElement | null,
) {
  const { markThreadRead } = useStudioActions();
  const lastAttempt = useRef<number | undefined>(undefined);
  useEffect(() => {
    if (latestSeq === undefined) return;
    const scroller = getScroller();
    if (!scroller) return;

    // Coalesce bursts of replies and let scroll restoration finish before
    // sampling the viewport. Never acknowledge a background or hidden pane.
    let timer: number | undefined;
    const schedule = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        if (document.visibilityState !== 'visible' || !document.hasFocus() || !scroller.clientHeight) return;
        if (scroller.scrollHeight - clampScrollTop(scroller) - scroller.clientHeight > NEAR_BOTTOM_PX) return;
        // Reconciliation after a failed request can restore the same badge.
        if (lastAttempt.current === latestSeq) return;
        lastAttempt.current = latestSeq;
        markThreadRead(threadId, latestSeq);
      }, 250);
    };
    const resume = () => {
      lastAttempt.current = undefined;
      schedule();
    };
    schedule();
    scroller.addEventListener('scroll', schedule, { passive: true });
    window.addEventListener('focus', resume);
    document.addEventListener('visibilitychange', resume);
    return () => {
      window.clearTimeout(timer);
      scroller.removeEventListener('scroll', schedule);
      window.removeEventListener('focus', resume);
      document.removeEventListener('visibilitychange', resume);
    };
  }, [getScroller, latestSeq, markThreadRead, threadId]);
}

export const ThreadTimeline = memo(function ThreadTimeline(props: ThreadTimelineProps) {
  return <ThreadStream key={props.thread.id} {...props} />;
});

function ThreadStream({ thread, navigationRef }: ThreadTimelineProps) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const { viewer, viewerSite, hasUnread, backendConnected, timelineFilter, executionHolds, activeReplySeq, pendingQuotes, scrollTargetSeq, threadFocusSeq, canTalk } =
    useStudioSelector(
      (s) => ({
        viewer: s.viewer,
        viewerSite: s.getIdentity(s.viewer)?.site ?? null,
        hasUnread: s.getUnreadCountForThread(thread) > 0,
        backendConnected: s.backendConnected, timelineFilter: s.timelineFilter, executionHolds: s.executionHolds,
        activeReplySeq: s.replyTargetByThread[thread.id]?.seq ?? null,
        pendingQuotes: s.composerQuotesByThread[thread.id] ?? EMPTY_QUOTES,
        scrollTargetSeq: s.scrollTargetSeq, threadFocusSeq: s.threadFocusSeq,
        canTalk: thread.status === 'open' && s.getThreadAccess(thread).canTalk,
      }),
      shallowEqual,
    );
  const localSite = viewerSite ?? extractSiteFromAddress(viewer);

  const timelineWrapRef = useRef<HTMLDivElement | null>(null);
  const mainStreamRef = useRef<HTMLDivElement | null>(null);
  const turnRefs = useRef<Map<number, HTMLElement>>(new Map());
  const popupTurnRefs = useRef<Map<number, HTMLElement>>(new Map());
  const [editingSeq, setEditingSeq] = useState<number | null>(null);
  const [historyPostSeq, setHistoryPostSeq] = useState<number | null>(null);
  const canEditPost = useCallback(
    (post: ThreadPostItem) =>
      canTalk && !post.isAgreement && post.fusedIntoSeq == null && sameIdentity(post.author, viewer),
    [canTalk, viewer],
  );
  const savedMainScrollRef = useRef<number | null>(null);
  const prevChainOpenRef = useRef(false);
  const lastScrolledChainFocusRef = useRef<number | null>(null);
  const flashTimerRef = useRef<number | null>(null);
  const handledScrollNonceRef = useRef<number | null>(null);
  const { scrollContainerRef, registerChatRoot } = useStudioDom();
  const getScroller = useCallback(
    () => scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null,
    [scrollContainerRef],
  );
  const selectionTimers = useSafeTimeout();

  useEffect(
    () => () => {
      if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    },
    [],
  );

  const earlierRef = useRef<HTMLDivElement | null>(null);
  const newerRef = useRef<HTMLDivElement | null>(null);
  const lastScrollTopRef = useRef(0);
  const jumpLatestRef = useRef(false);
  const wasNearBottomRef = useRef(false);
  const prevLatestSeqRef = useRef<number | undefined>(undefined);
  const landingStartedRef = useRef(false);
  const unreadLandingRef = useRef<number | null>(null);

  const [landingPending, setLandingPending] = useState(true);
  const [replyWindow, setReplyWindow] = useState<ReplyWindow>(LATEST_REPLIES);
  const [windowAnchorNonce, setWindowAnchorNonce] = useState(0);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);
  const [returningFromChain, setReturningFromChain] = useState(false);
  const [mainContextMenu, setMainContextMenu] = useState<PostContextMenuState | null>(null);
  const [pageError, setPageError] = useState<{
    message: string;
    retry: { direction: 'earlier' | 'newer' | 'replace'; target?: number };
  } | null>(null);
  const [timelineError, setTimelineError] = useState<TimelineError | null>(null);
  const [paging, setPaging] = useState(false);
  const pageRequest = useRef(0);
  const handleTimelineError = useCallback((err: TimelineError) => setTimelineError(err), []);
  const detached = thread.postHistory?.endSeq !== undefined;
  const [pageMove, setPageMove] = useState<{
    direction: 'earlier' | 'newer'; endSeq: number; previous: Thread['postHistory'];
  } | null>(null);


  const threadHolds = useMemo(() => executionHolds.filter((h) => matchesThreadIdentity(thread, h)), [executionHolds, thread]);
  const pendingHolds = useMemo(() => threadHolds.filter((h) => h.status === 'pending'), [threadHolds]);
  const [buildStream] = useState(createThreadStreamBuilder);
  const streamData = useMemo(
    () => buildStream(timelineThread(thread), threadHolds, false),
    [buildStream, thread, threadHolds],
  );
  // The store subscription can publish the page one render after the
  // request resolves. Move the fold only once the new posts are indexed.
  if (pageMove && thread.postHistory !== pageMove.previous) {
    setPageMove(null);
    setWindowAnchorNonce((n) => n + 1);
    setReplyWindow(moveReplyWindow(streamData, { ...replyWindow, endSeq: pageMove.endSeq }, pageMove.direction));
  }
  const range = replyRange(streamData, replyWindow);

  const streamDataRef = useRef(streamData);
  const threadFocusSeqRef = useRef(threadFocusSeq);

  const units = useMemo(
    () => buildStreamUnits(streamData, { viewer, window: replyWindow, includeAllActivity: timelineFilter === 'all' }),
    [replyWindow, streamData, timelineFilter, viewer],
  );

  const postsCount = streamData.posts.length;
  const latestSeq = streamData.posts.at(-1)?.seq;
  const windowEnd = streamData.posts[range.end - 1]?.seq;
  const earlierBoundary = streamData.posts[range.start - 1]?.seq;
  const canLoadEarlier = backendConnected && range.start <= 1 &&
    (thread.postHistory?.hasEarlier ?? (streamData.posts[0]?.seq ?? 1) > 1);
  const canFoldBack = postsCount > LATEST_REPLIES.size + 1 && replyWindow.size > LATEST_REPLIES.size;
  const isInChain = threadFocusSeq !== null;
  const readableTail = hasUnread && !isInChain && !detached && !paging && !landingPending && !pageError &&
    pendingScrollSeq === null && range.newer === 0 &&
    thread.detailLoaded !== false && latestSeq !== undefined && latestSeq >= (thread.currentSeq ?? 0);
  useMarkVisibleThreadRead(thread.id, readableTail ? latestSeq : undefined, getScroller);

  useIsomorphicLayoutEffect(() => {
    const prev = prevLatestSeqRef.current;
    prevLatestSeqRef.current = latestSeq;
    const scroller = getScroller();
    if (!scroller || isInChain) return;
    const following = !landingPending && !paging && wasNearBottomRef.current && range.newer === 0 && prev !== undefined;
    if (detached) wasNearBottomRef.current = false;
    if (detached && following && latestSeq === prev && !jumpLatestRef.current) {
      // A full cache rolled over while the reader was following live posts.
      jumpLatestRef.current = true;
      actions.returnToLatest(thread.id);
    } else if (!detached && (jumpLatestRef.current || (following && latestSeq !== undefined && latestSeq > prev))) {
      jumpLatestRef.current = false;
      runProgrammaticScroll(scroller, () => {
        scroller.scrollTo({ top: scroller.scrollHeight, behavior: 'instant' });
      });
      lastScrollTopRef.current = clampScrollTop(scroller);
      wasNearBottomRef.current = true;
    } else if (prev === undefined) {
      wasNearBottomRef.current = !detached && scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= NEAR_BOTTOM_PX;
    }
  }, [actions, detached, getScroller, landingPending, paging, isInChain, latestSeq, range.newer, replyWindow, thread.id]);

  const getTurnElements = useCallback(() => turnRefs.current, []);
  const handleScrollAdjusted = useCallback(
    (nextTop: number) => {
      const scroller = getScroller();
      lastScrollTopRef.current = scroller ? clampScrollTop(scroller) : Math.max(0, nextTop);
    },
    [getScroller],
  );

  const visibleTurnUnits = useMemo(() => units.filter((u) => u.kind === 'post'), [units]);

  const activeFuseDrafts = useMemo(
    () => (thread.fuseDrafts ?? []).filter((d) => d.status === 'drafting' || d.status === 'reviewing'),
    [thread.fuseDrafts],
  );
  const availableMainSeqs = useMemo(
    () => visibleTurnUnits.filter((u) => u.entry.post.fusedIntoSeq == null).map((u) => u.entry.post.seq),
    [visibleTurnUnits],
  );
  const fusibleChainLengths = useMemo(
    () => computeFusibleChainLengthMap(streamData, availableMainSeqs),
    [streamData, availableMainSeqs],
  );
  const popupChainEntries = useMemo(
    () => (threadFocusSeq !== null ? computeIsolatedChainEntries(streamData, threadFocusSeq) : []),
    [streamData, threadFocusSeq],
  );
  const isChainOpen = threadFocusSeq !== null && popupChainEntries.length > 0;
  if (isChainOpen && mainContextMenu) setMainContextMenu(null);

  const mainFuse = useFuseSelection({
    thread,
    canTalk,
    streamData,
    availableSeqs: availableMainSeqs,
    activeFuseDrafts,
    streamRef: mainStreamRef,
    contextMenuOpen: mainContextMenu !== null,
    enabled: !isChainOpen,
  });
  const selectedMainSeqSet = useMemo(() => new Set(mainFuse.selectedSeqs), [mainFuse.selectedSeqs]);

  useIsomorphicLayoutEffect(() => {
    streamDataRef.current = streamData;
    threadFocusSeqRef.current = threadFocusSeq;
  });

  const fetchPage = useCallback(async (
    direction: 'earlier' | 'newer' | 'replace', target?: number,
  ) => {
    const request = ++pageRequest.current;
    wasNearBottomRef.current = false;
    setPaging(true);
    setPageError(null);
    const unread = direction === 'replace' && target === unreadLandingRef.current;
    const result = await actions.loadThreadPage(thread.id, direction, false, target, unread);
    if (pageRequest.current !== request) return;
    setPaging(false);
    if (result.error || (target !== undefined && !result.loaded)) {
      if (unread) setLandingPending(false);
      setPageError({ message: result.error ?? '', retry: { direction, target } });
      return;
    }
    if (direction === 'replace') {
      setReplyWindow({ ...LATEST_REPLIES });
      setPendingScrollSeq(target ?? null);
    } else if (result.loaded && windowEnd) {
      setPageMove({ direction, endSeq: windowEnd, previous: thread.postHistory });
    }
  }, [actions, windowEnd, thread.id, thread.postHistory]);

  const moveWindow = useCallback((direction: 'earlier' | 'newer') => {
    if (paging) return;
    if (direction === 'earlier' ? canLoadEarlier : detached && range.newer === 0) {
      void fetchPage(direction);
      return;
    }
    setWindowAnchorNonce((n) => n + 1);
    setReplyWindow((prev) => moveReplyWindow(streamData, prev, direction));
  }, [canLoadEarlier, detached, fetchPage, paging, range.newer, streamData]);

  const jumpLatest = useCallback(() => {
    pageRequest.current++;
    landingStartedRef.current = true;
    unreadLandingRef.current = null;
    setLandingPending(false);
    setPageMove(null);
    setPaging(false);
    setPageError(null);
    if (thread.postHistory || paging) actions.returnToLatest(thread.id);
    jumpLatestRef.current = true;
    setPendingScrollSeq(null);
    setReplyWindow({ ...LATEST_REPLIES });
  }, [actions, paging, thread.id, thread.postHistory]);

  const hasNewer = detached || range.newer > 0;
  useImperativeHandle(navigationRef, () => ({ hasNewer, jumpLatest }), [hasNewer, jumpLatest]);

  // Only move in the reader's scroll direction. Programmatic anchor corrections
  // and programmatic jumps (such as scroll-to-top) update lastScrollTopRef
  // without triggering an unintended earlier/newer page load.
  useIsomorphicLayoutEffect(() => {
    const scroller = getScroller();
    if (!scroller || isInChain) return;
    lastScrollTopRef.current = clampScrollTop(scroller);
    let timer: number | undefined;

    const tracker = createProgrammaticScrollTracker(scroller, {
      onProgrammatic: (_event, clampedTop) => {
        window.clearTimeout(timer);
        lastScrollTopRef.current = clampedTop;
      },
    });

    const onScroll = (event: Event) => {
      // Freeze the end by sequence while reading history. Never replace an
      // explicit older window with the live tail during a scroll correction.
      const currentTop = clampScrollTop(scroller);
      const nearBottom = scroller.scrollHeight - currentTop - scroller.clientHeight <= NEAR_BOTTOM_PX;
      wasNearBottomRef.current = !detached && nearBottom && range.newer === 0;
      if (range.newer === 0 && latestSeq) {
        setReplyWindow((prev) => {
          if (!nearBottom && prev.endSeq === undefined) return { ...prev, endSeq: latestSeq };
          if (nearBottom && prev.endSeq === latestSeq) return { size: prev.size };
          return prev;
        });
      }
      const delta = currentTop - lastScrollTopRef.current;
      lastScrollTopRef.current = currentTop;
      if (tracker.consumeScroll(currentTop, event)) {
        window.clearTimeout(timer);
        return;
      }
      if (Math.abs(delta) < 1) return;
      const direction = delta < 0 ? 'earlier' : 'newer';
      window.clearTimeout(timer);
      const boundary = direction === 'earlier' ? earlierRef.current : newerRef.current;
      if (!boundary) return;
      const rect = boundary.getBoundingClientRect();
      const viewport = scroller.getBoundingClientRect();
      if (rect.bottom >= viewport.top - 160 && rect.top <= viewport.bottom + 160) {
        timer = window.setTimeout(() => moveWindow(direction), 90);
      }
    };
    scroller.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      tracker.dispose();
      scroller.removeEventListener('scroll', onScroll);
      window.clearTimeout(timer);
    };
  }, [detached, getScroller, isInChain, latestSeq, moveWindow, range.newer, range.start, range.end]);

  const cancelLanding = useCallback(() => {
    landingStartedRef.current = true;
    setLandingPending(false);
    if (unreadLandingRef.current !== null) {
      unreadLandingRef.current = null;
      setPendingScrollSeq(null);
      if (paging) {
        pageRequest.current++;
        setPaging(false);
        // Also invalidate the in-flight replace in the store before it can
        // swap out the page the user started reading.
        actions.returnToLatest(thread.id);
      }
    }
  }, [actions, paging, thread.id]);

  const jumpToPostInMain = useCallback((seq: number) => {
    if (!seq) return;
    cancelLanding();
    const data = streamDataRef.current;
    if (!data.entryBySeq.has(seq)) seq = data.resolvedAgreementBySeq.get(seq) ?? seq;
    if (!data.entryBySeq.has(seq)) {
      if (backendConnected) void fetchPage('replace', seq);
      return;
    }
    setReplyWindow(windowAroundPost(data, seq));
    setPendingScrollSeq(seq);
    setFlashingSeq(seq);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    flashTimerRef.current = window.setTimeout(() => setFlashingSeq((cur) => (cur === seq ? null : cur)), 1600);
  }, [backendConnected, cancelLanding, fetchPage]);

  useEffect(() => {
    if (!landingPending) return;
    const scroller = getScroller();
    if (!scroller) return;
    const events = ['touchmove', 'wheel', 'pointerdown', 'keydown'];
    for (const event of events) scroller.addEventListener(event, cancelLanding, { passive: true });
    return () => {
      for (const event of events) scroller.removeEventListener(event, cancelLanding);
    };
  }, [cancelLanding, getScroller, landingPending]);

  useIsomorphicLayoutEffect(() => {
    if (!landingPending) return;
    const decision = resolveInitialThreadLanding(thread, postsCount > 0, !!scrollTargetSeq || isInChain);
    if (decision.kind === 'skip') {
      cancelLanding();
      return;
    }
    if (landingStartedRef.current || decision.kind === 'wait') return;
    if (!getScroller()) return;
    landingStartedRef.current = true;
    if (decision.kind === 'post') {
      const seq = streamData.resolvedAgreementBySeq.get(decision.seq) ?? decision.seq;
      const loaded = streamData.entryBySeq.has(seq);
      if (loaded || backendConnected) {
        wasNearBottomRef.current = false;
        unreadLandingRef.current = seq;
        if (loaded) {
          setPendingScrollSeq(seq);
        } else {
          void fetchPage('replace', seq);
        }
        return;
      }
    }
    // Reuse the live-tail layout effect after the store restores the latest page.
    jumpLatestRef.current = true;
    if (detached) actions.returnToLatest(thread.id);
    setLandingPending(false);
  }, [actions, backendConnected, cancelLanding, detached, fetchPage, getScroller, isInChain,
    landingPending, postsCount, scrollTargetSeq, streamData, thread]);

  useIsomorphicLayoutEffect(() => {
    if (!scrollTargetSeq || handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    if (thread.detailLoaded === false) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostInMain(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostInMain, thread.detailLoaded]);

  const requestedFocusRef = useRef<number | null>(null);
  useIsomorphicLayoutEffect(() => {
    if (!backendConnected || thread.detailLoaded === false || requestedFocusRef.current === threadFocusSeq) return;
    requestedFocusRef.current = threadFocusSeq;
    if (threadFocusSeq !== null && !streamData.entryBySeq.has(threadFocusSeq)) {
      jumpToPostInMain(threadFocusSeq);
    }
  }, [backendConnected, jumpToPostInMain, streamData, thread.detailLoaded, threadFocusSeq]);

  useIsomorphicLayoutEffect(() => {
    if (isChainOpen || pendingScrollSeq === null) return;
    const unread = unreadLandingRef.current === pendingScrollSeq;
    // A replace can resolve before the store publishes its page. A pinned
    // mention may already have a DOM node even though its neighbors are folded.
    const index = streamData.entryBySeq.get(pendingScrollSeq)?.index;
    if (index === undefined) return;
    if (unread && index === 0 && range.start > 1) {
      // The first loaded post is always rendered separately from the reply window.
      setReplyWindow(windowAroundPost(streamData, streamData.posts[1]!.seq));
      return;
    }
    if (index > 0 && (index < range.start || index >= range.end)) {
      setReplyWindow(windowAroundPost(streamData, pendingScrollSeq));
      return;
    }
    const el = turnRefs.current.get(pendingScrollSeq);
    if (!el) return;
    if (unread) {
      unreadLandingRef.current = null;
      setLandingPending(false);
    }
    const scroller = getScroller();
    if (scroller) {
      const elTop = getOffsetTopWithinScroller(el, scroller);
      const nextTop = unread
        ? computeUnreadContextScrollTop(elTop, scroller.clientHeight)
        : Math.max(0, Math.round(elTop - Math.max(24, (scroller.clientHeight - el.offsetHeight) * 0.3)));
      runProgrammaticScroll(scroller, () => {
        scroller.scrollTo({ top: nextTop, behavior: 'auto' });
      });
      const clamped = clampScrollTop(scroller);
      lastScrollTopRef.current = clamped;
      wasNearBottomRef.current = !detached && range.newer === 0 &&
        scroller.scrollHeight - clamped - scroller.clientHeight <= NEAR_BOTTOM_PX;
    } else if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ behavior: 'auto', block: 'center' });
    savedMainScrollRef.current = null;
    setPendingScrollSeq(null);
  }, [detached, getScroller, isChainOpen, pendingScrollSeq, range.newer, range.start, range.end, streamData, units, timelineFilter]);

  useIsomorphicLayoutEffect(() => {
    const wasOpen = prevChainOpenRef.current;
    prevChainOpenRef.current = isChainOpen;
    const scroller = getScroller();
    if (!scroller) return;
    if (isChainOpen && threadFocusSeq !== null) {
      setReturningFromChain(false);
      if (!wasOpen || lastScrolledChainFocusRef.current !== threadFocusSeq) {
        lastScrolledChainFocusRef.current = threadFocusSeq;
        const targetEl = popupTurnRefs.current.get(threadFocusSeq);
        if (targetEl) {
          const headerH = timelineWrapRef.current?.querySelector<HTMLElement>('.cb-activity-bar')?.offsetHeight ?? 48;
          const usableH = Math.max(140, scroller.clientHeight - headerH - 88);
          const targetTop = getOffsetTopWithinScroller(targetEl, scroller);
          const top = targetEl.offsetHeight <= usableH * 0.85
            ? targetTop - headerH - (usableH - targetEl.offsetHeight) / 2
            : targetTop - headerH - 24;
          runProgrammaticScroll(scroller, () => {
            scroller.scrollTo({ top: Math.max(0, Math.round(top)), behavior: 'instant' });
          });
          lastScrollTopRef.current = clampScrollTop(scroller);
        }
      }
    } else if (wasOpen && !isChainOpen) {
      lastScrolledChainFocusRef.current = null;
      setReturningFromChain(true);
      if (pendingScrollSeq === null && savedMainScrollRef.current !== null) {
        const restoreTop = savedMainScrollRef.current;
        runProgrammaticScroll(scroller, () => {
          scroller.scrollTo({ top: restoreTop, behavior: 'instant' });
        });
        lastScrollTopRef.current = clampScrollTop(scroller);
        savedMainScrollRef.current = null;
      }
    }
  }, [getScroller, isChainOpen, pendingScrollSeq, popupChainEntries.length, threadFocusSeq]);

  if ((!canTalk || mainFuse.selectMode) && selectionQuote) setSelectionQuote(null);

  useEffect(() => {
    if (!canTalk || mainFuse.selectMode) return;
    const updateSel = () => {
      const sel = typeof window.getSelection === 'function' ? window.getSelection() : null;
      const text = sel && sel.rangeCount > 0 && !sel.isCollapsed ? sel.toString().trim() : '';
      if (!sel || !text) return setSelectionQuote(null);
      const anchorEl = sel.anchorNode?.nodeType === 1 ? (sel.anchorNode as Element) : sel.anchorNode?.parentElement ?? null;
      const proseBody = anchorEl?.closest('[data-post-seq] .dl-turn-prose') ?? null;
      const turnCard = proseBody?.closest('[data-post-seq]') ?? null;
      if (!turnCard || !proseBody || !sel.focusNode || !proseBody.contains(sel.focusNode)) return setSelectionQuote(null);
      const seq = Number(turnCard.getAttribute('data-post-seq'));
      const rect = sel.getRangeAt(0).getBoundingClientRect();
      if (!seq || !rect || (rect.width === 0 && rect.height === 0)) return setSelectionQuote(null);
      setSelectionQuote({
        seq, text, top: Math.max(8, rect.top - 40),
        left: Math.min(Math.max(12, rect.left + rect.width / 2 - 72), (window.innerWidth || 900) - 200),
      });
    };
    const onMouseUp = (e: MouseEvent) => { if (!(e.target as HTMLElement | null)?.closest('[data-selection-quote-btn="true"]')) selectionTimers.schedule(updateSel, 0); };
    const onKeyUp = () => selectionTimers.schedule(updateSel, 0);
    document.addEventListener('mouseup', onMouseUp);
    document.addEventListener('keyup', onKeyUp);
    return () => { document.removeEventListener('mouseup', onMouseUp); document.removeEventListener('keyup', onKeyUp); };
  }, [canTalk, mainFuse.selectMode, selectionTimers]);

  useEffect(() => {
    if (!selectionQuote) return undefined;
    const onScroll = () => setSelectionQuote(null);
    window.addEventListener('scroll', onScroll, { capture: true, passive: true });
    return () => window.removeEventListener('scroll', onScroll, true);
  }, [selectionQuote]);

  const commitQuote = useCallback(
    (post: ThreadPostItem, selectedText: string, closeChain = false) => {
      if (!canTalk) return;
      const sourceText = prettifyComposerText(selectedText.trim());
      if (!sourceText) return;
      const inlineBlock = `${formatStructuredQuoteBlock({ author: post.author, seq: post.seq, excerpt: sourceText }, ({ author, seq }) => t('quoteBlockHeader', { author, seq }))}\n\n`;
      actions.addComposerQuote(thread.id, { seq: post.seq, author: post.author, excerpt: sourceText }, inlineBlock);
      setSelectionQuote(null);
      if (closeChain) actions.setThreadFocusSeq(null);
    },
    [actions, canTalk, t, thread.id],
  );

  const openContextMenuForPost = useCallback(
    (
      post: ThreadPostItem,
      chainCount: number,
      isChain: boolean,
      e: ReactMouseEvent<HTMLElement>,
    ) => {
      if (shouldAllowNativeContextMenu(e)) return;
      const items: ContextMenuAction[] = [];
      if (canTalk) {
        items.push(
          menuAction('select-fuse', t('fuseContextSelect'), () => mainFuse.enterSelectMode(post.seq), ListChecked),
        );
        if (post.fusedIntoSeq == null) {
          const chain = computeFusibleReplyChain(post.seq, streamDataRef.current);
          if (chain.length >= 2) {
            items.push(
              menuAction(
                'fuse-chain',
                t('fuseContextFuseChain', { count: chain.length }),
                () => void mainFuse.startFuseForSeqs(chain),
                Layers,
              ),
            );
          }
        }
        if (mainFuse.selectMode && mainFuse.validation.valid) {
          items.push(
            menuAction(
              'compact-selected',
              t('fuseContextEnterCompact', { count: mainFuse.selectedSeqs.length }),
              () => void mainFuse.startFuseForSeqs(mainFuse.selectedSeqs),
              Layers,
            ),
          );
        }
        if (canEditPost(post)) {
          items.push(
            menuAction('edit-post', t('editPost'), () => setEditingSeq(post.seq), Edit),
          );
        }
        items.push(
          menuAction(
            'reply',
            t('reply'),
            () => actions.setReplyTarget(thread.id, { seq: post.seq, author: post.author }),
            Reply,
            { hasDivider: true },
          ),
        );
      }
      if (!isChain && chainCount > 1) {
        items.push(
          menuAction(
            'view-chain',
            t('viewChain'),
            () => {
              if (!streamDataRef.current.entryBySeq.has(post.seq)) {
                jumpToPostInMain(post.seq);
                return;
              }
              if (threadFocusSeqRef.current === null) {
                const scroller = getScroller();
                if (scroller) savedMainScrollRef.current = scroller.scrollTop;
              }
              actions.setThreadFocusSeq(post.seq);
            },
            Branch,
          ),
        );
      }
      if (mainFuse.selectMode) {
        items.push(
          menuAction('exit-select', t('fuseExitSelectModeBtn'), () => mainFuse.exitSelectMode(), Close, { hasDivider: true }),
        );
      }
      if (!items.length) return;
      e.preventDefault();
      setMainContextMenu({ position: { x: e.clientX, y: e.clientY }, actions: items });
    },
    [actions, canEditPost, canTalk, getScroller, jumpToPostInMain, mainFuse, t, thread.id],
  );

  const fuseChainFromPost = useCallback((seq: number) => {
    const chain = computeFusibleReplyChain(seq, streamDataRef.current);
    if (chain.length < 2) return;
    void mainFuse.startFuseForSeqs(chain);
  }, [mainFuse]);

  const sharedTurnHandlers = useMemo(() => {
    const common = {
      openChain: (seq: number) => {
        if (!seq) return;
        if (!streamDataRef.current.entryBySeq.has(seq)) {
          jumpToPostInMain(seq);
          return;
        }
        if (threadFocusSeqRef.current === null) {
          const scroller = getScroller();
          if (scroller) savedMainScrollRef.current = scroller.scrollTop;
        }
        actions.setThreadFocusSeq(seq);
      },
      focusSeq: (seq: number) => actions.setThreadFocusSeq(seq),
      locateInMain: (seq: number) => { actions.setThreadFocusSeq(null); jumpToPostInMain(seq); },
      reply: (post: ThreadPostItem, closeChain: boolean) => {
        if (!canTalk) return;
        actions.setReplyTarget(thread.id, { seq: post.seq, author: post.author });
        if (closeChain) actions.setThreadFocusSeq(null);
      },
      startEdit: (seq: number) => setEditingSeq(seq),
      cancelEdit: () => setEditingSeq(null),
      openEditHistory: (seq: number) => setHistoryPostSeq(seq),
      contextMenu: openContextMenuForPost,
      selectClick: (seq: number, e: ReactMouseEvent<HTMLElement>) => mainFuse.handleTurnClick(seq, e),
      toggleSelectSeq: (seq: number, shiftKey: boolean) => mainFuse.toggleSeq(seq, { shiftKey }),
      fuseChainFromPost,
      onError: handleTimelineError,
    };
    return {
      main: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) turnRefs.current.set(seq, el); else turnRefs.current.delete(seq); } },
      chain: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) popupTurnRefs.current.set(seq, el); else popupTurnRefs.current.delete(seq); } },
    };
  }, [actions, canTalk, fuseChainFromPost, getScroller, handleTimelineError, jumpToPostInMain, mainFuse, openContextMenuForPost, thread.id]);

  const pendingQuoteSeqs = useMemo(() => new Set(pendingQuotes.map((q) => q.seq)), [pendingQuotes]);
  const firstEntrySeq = streamData.posts[0]?.seq ?? 1;
  return (
    <div
      ref={(el) => {
        timelineWrapRef.current = el;
        registerChatRoot(el);
      }}
      className={`cb-timeline-root${isChainOpen ? ' is-chain-view' : returningFromChain ? ' is-returning-page' : ''}`}
      data-devtools-chat-root="true"
    >
      {!isChainOpen && (
        <div className="cb-activity-bar">
          <h2 className="cb-activity-heading">{t('activityHeading')}</h2>
          <div className="cb-activity-controls">
            {!detached && range.newer === 0 && canFoldBack && (
              <Button kind="ghost" size="sm" onClick={jumpLatest}>
                {t('foldEarlierTurns')}
              </Button>
            )}
            <div className="cb-activity-switcher">
              <FastTabs
                selectedIndex={timelineFilter === 'all' ? 1 : 0}
                onChange={({ selectedIndex }) => actions.setTimelineFilter(selectedIndex === 1 ? 'all' : 'conversation')}
                ariaLabel={t('activityHeading')}
                size="sm"
                tabs={[t('tabConversation', { count: postsCount }), t('tabAllActivity')]}
              />
            </div>
          </div>
        </div>
      )}

      {isChainOpen ? (
        <ReplyChain
          key={threadFocusSeq}
          thread={thread}
          threadFocusSeq={threadFocusSeq!}
          localSite={localSite}
          timelineFilter={timelineFilter}
          canTalk={canTalk}
          canEditPost={canEditPost}
          editingSeq={editingSeq}
          popupChainEntries={popupChainEntries}
          streamData={streamData}
          activeFuseDrafts={activeFuseDrafts}
          baseHandlers={sharedTurnHandlers.chain}
          timelineError={timelineError}
          onClearTimelineError={() => setTimelineError(null)}
          onLocate={() => {
            actions.setThreadFocusSeq(null);
            if (threadFocusSeq) jumpToPostInMain(threadFocusSeq);
          }}
        />
      ) : (
        <>
          {pendingHolds.length > 0 && (
            <div className="cb-gate-jump-strip" role="status">
              <div className="cb-gate-jump-info">
                <IconIndicator kind="pending" label={t('mailGateStatusPending')} />
                <span className="cb-gate-jump-text">{t('mailGateBannerDesc', { count: pendingHolds.length })}</span>
              </div>
              <button type="button" className="cb-gate-jump-btn mono" onClick={() => jumpToPostInMain(pendingHolds[0]!.triggerPostSeq)}>
                #{pendingHolds[0]!.triggerPostSeq} &rarr;
              </button>
            </div>
          )}

          {canTalk && activeFuseDrafts.length > 0 && (
            <div className="cb-fuse-resume-strip" role="status" data-testid="fuse-resume-strip">
              <div className="cb-fuse-resume-info">
                <Layers size={16} aria-hidden="true" />
                <span>{t('fuseResumeBanner', { round: activeFuseDrafts[0]!.round })}</span>
              </div>
              <Button
                kind="ghost"
                size="sm"
                data-testid="fuse-resume-btn"
                onClick={() => {
                  mainFuse.setActiveFuseDraftId(activeFuseDrafts[0]!.id);
                }}
              >
                {t('fuseResumeBtn')}
              </Button>
            </div>
          )}

          {mainFuse.selectMode && (
            <FuseSelectBar
              selectedSeqs={mainFuse.selectedSeqs}
              valid={mainFuse.validation.valid}
              skippedOffBranch={mainFuse.skippedOffBranch}
              singleChainSuggestion={mainFuse.singleChainSuggestion}
              bestSubset={mainFuse.bestSubset}
              busy={mainFuse.fuseBusy}
              onSelectSeqs={mainFuse.selectSeqs}
              onClear={mainFuse.clearSelection}
              onExit={mainFuse.exitSelectMode}
              onCompact={() => void mainFuse.startFuseForSeqs(mainFuse.selectedSeqs)}
            />
          )}

          {mainFuse.fuseError && (
            <div className="cb-timeline-fuse-error" data-testid="fuse-timeline-error">
              <InlineNotification
                kind="error"
                lowContrast
                title={t('fuseErrorTitle')}
                subtitle={mainFuse.fuseError}
                onCloseButtonClick={() => mainFuse.setFuseError(null)}
              />
            </div>
          )}

          {timelineError && (
            <div className="cb-timeline-fuse-error">
              <InlineNotification
                kind="error"
                lowContrast
                title={timelineError.title}
                subtitle={timelineError.message}
                onCloseButtonClick={() => setTimelineError(null)}
              />
            </div>
          )}

          <ScrollAnchorBoundary
            anchorNonce={windowAnchorNonce}
            units={units}
            active={!isChainOpen && pendingScrollSeq === null}
            getScroller={getScroller}
            getTurnElements={getTurnElements}
            onScrollAdjusted={handleScrollAdjusted}
          >
            <div
              key="main-stream"
              ref={mainStreamRef}
              className={`dl-stream${mainFuse.selectMode ? ' is-fuse-select-mode' : ''}`}
              onPointerDown={mainFuse.selectMode ? mainFuse.handleStreamPointerDown : undefined}
            >
            {timelineFilter === 'all' && streamData.leadingEvents.length > 0 && (
              <div className="cb-activity-stack">{streamData.leadingEvents.map((ev) => <EventRow key={ev.id} item={ev} />)}</div>
            )}

            {pageError !== null && (
              <div className="cb-composer-inline-notice">
                <InlineNotification
                  kind="error"
                  lowContrast
                  title={t('historyLoadError')}
                  subtitle={pageError.message || undefined}
                  onCloseButtonClick={() => setPageError(null)}
                />
                <Button
                  kind="ghost"
                  size="sm"
                  disabled={paging}
                  onClick={() => void fetchPage(pageError.retry.direction, pageError.retry.target)}
                >
                  {git('retry')}
                </Button>
              </div>
            )}
            {canLoadEarlier && (
              <div ref={earlierRef} className="dl-collapsed-break">
                <Button kind="ghost" size="sm" data-testid="load-earlier-posts-btn" disabled={paging}
                  onClick={() => moveWindow('earlier')}>{t('loadEarlierPostsBtn')}</Button>
              </div>
            )}
            {units.map((unit) => {
              if (unit.kind === 'fold') {
                const earlier = unit.direction === 'earlier';
                const adjacent = !earlier || unit.endSeq === earlierBoundary;
                return (
                  <div key={unit.key} ref={!adjacent ? undefined : earlier ? earlierRef : newerRef} className="dl-collapsed-break">
                    <div className="dl-collapsed-break-actions">
                      <Button kind="ghost" size="sm" data-testid={`show-${unit.direction}`}
                        onClick={() => adjacent ? moveWindow(unit.direction) : jumpToPostInMain(unit.endSeq)}>
                        {t(earlier ? 'earlierTurnsRange' : 'newerTurnsRange', { count: unit.count, start: unit.startSeq, end: unit.endSeq })}
                        {' · '}{adjacent ? t('showMoreTurns', { count: Math.min(REVEAL_MORE_STEP, unit.count) }) : t('showRange')}
                      </Button>
                    </div>
                  </div>
                );
              }
              const { entry, referenceRows, isAdjacentReply, isDirectBeat, hasAdjacentReplyBelow, isFirstVisibleUnit, isSameSpeakerContinuation } = unit;
              const { post } = entry;
              const degree = streamData.tree?.degree[entry.index] ?? entry.causalChildSeqs.length;
              const hasDownstream = post.seq !== firstEntrySeq && degree > 0 && entry.nonAdjacentChildSeqs.length > 0;
              const isRef = referenceRows.length > 0;
              const chainCount = isRef || isAdjacentReply || hasAdjacentReplyBelow || hasDownstream || (entry.index === 0 && degree > 0)
                ? unit.chainCount : 0;
              const turnClass = [
                'dl-turn', isFirstVisibleUnit ? 'is-first-visible' : '', isRef ? 'is-reference-turn' : '',
                isAdjacentReply ? 'is-adj-reply' : '', isDirectBeat ? 'is-direct-beat' : '',
                hasAdjacentReplyBelow ? 'has-adj-reply-below' : '', isSameSpeakerContinuation ? 'is-same-speaker' : '',
                activeReplySeq === post.seq || pendingQuoteSeqs.has(post.seq) ? 'is-replying-target' : '',
                post.mentions.includes(viewer) ? 'is-mention' : '', flashingSeq === post.seq ? 'is-target-flash' : '',
              ].filter(Boolean).join(' ');

              const isFuseSelected = selectedMainSeqSet.has(post.seq);
              const fuseCompatibility: FuseCompatibility = !mainFuse.selectMode
                ? 'none'
                : post.fusedIntoSeq != null
                  ? 'ineligible'
                  : isFuseSelected || isPostCompatibleWithFuseSelection(post.seq, mainFuse.selectedSeqs, streamData.postsBySeq)
                    ? 'compatible'
                    : 'incompatible';
              return (
                <TimelineTurn
                  key={unit.key} mode="main" thread={thread} threadId={thread.id} localSite={localSite} entry={turnContent(entry, hasDownstream)} referenceRows={referenceRows}
                  timelineFilter={timelineFilter} canTalk={canTalk} canEdit={canEditPost(post)} isEditing={editingSeq === post.seq}
                  turnClass={turnClass} isSameSpeaker={isSameSpeakerContinuation}
                  isAdjacentReply={isAdjacentReply} showDownstreamRefs={hasDownstream}
                  chainCount={chainCount} omittedCount={0}
                  selectMode={mainFuse.selectMode}
                  showSelectCheckbox={mainFuse.selectMode && canTalk}
                  isFuseSelected={isFuseSelected}
                  fuseCompatibility={fuseCompatibility}
                  fusibleChainCount={fusibleChainLengths.get(post.seq) ?? 0}
                  handlers={sharedTurnHandlers.main}
                />
              );
            })}

            {detached && range.newer === 0 && (
              <div ref={newerRef} className="dl-collapsed-break">
                <Button kind="ghost" size="sm" data-testid="load-newer-posts-btn" disabled={paging}
                  onClick={() => moveWindow('newer')}>{t('loadNewerPostsBtn')}</Button>
              </div>
            )}
            {hasNewer && (
              <div className="dl-jump-latest" aria-live="polite">
                <Button kind="primary" size="sm" onClick={jumpLatest} data-testid="jump-latest">
                  {detached ? t('jumpLatest') : t('jumpLatestCount', { count: range.newer })}
                </Button>
              </div>
            )}

            {streamData.orphanHolds.length > 0 && (
              <div className="cb-activity-stack">
                {streamData.orphanHolds.map((hold) => <ExecutionGateHoldCard key={hold.id} hold={hold} canDecide variant="thread" />)}
              </div>
            )}
            {(thread.pendingSubmissions?.length ?? 0) > 0 && (
              <div className="cb-activity-stack" data-testid="pending-remote-submissions">
                <InlineNotification
                  kind="info"
                  lowContrast
                  hideCloseButton
                  title={t('remotePendingSubmissionsTitle', { count: thread.pendingSubmissions!.length })}
                />
                {thread.pendingSubmissions!.map((sub) => (
                  <Layer key={sub.id}>
                    <Tile className="cb-run-tile" data-pending-submission-id={sub.id}>
                      <div className="cb-run-tile-row">
                        <div className="cb-run-tile-info">
                          <Tag size="sm" type={sub.status === 'rejected' ? 'red' : 'purple'}>
                            {sub.status === 'rejected' ? t('remotePendingRejectedBadge') : t('remotePendingBadge')}
                          </Tag>
                          <IdentityBadge address={sub.author} localSite={localSite} hideAt />
                          <span className="cb-run-meta">{stripAddressUuids(sub.body || sub.kind)}</span>
                        </div>
                        {sub.error && <span className="cb-run-meta">{sub.error}</span>}
                      </div>
                    </Tile>
                  </Layer>
                ))}
              </div>
            )}
            {(timelineFilter === 'all' ? streamData.orphanRuns : streamData.orphanRuns.filter(hasRunProblem)).length > 0 && (
              <div className="cb-activity-stack">
                {(timelineFilter === 'all' ? streamData.orphanRuns : streamData.orphanRuns.filter(hasRunProblem)).map((run) => (
                  <RunActivityItem key={run.id} run={run} threadId={thread.id} canTalk={canTalk} variant="tile" onError={handleTimelineError} />
                ))}
              </div>
            )}
            </div>
          </ScrollAnchorBoundary>
        </>
      )}

      {!isChainOpen && mainFuse.activeFuseDraftId && (
        <DraftReview
          thread={thread}
          drafts={activeFuseDrafts}
          id={mainFuse.activeFuseDraftId}
          onClose={() => mainFuse.setActiveFuseDraftId(null)}
          onCommitted={() => mainFuse.exitSelectMode()}
        />
      )}

      {!isChainOpen && mainFuse.dragRect && (
        <div
          className="cb-fuse-marquee"
          data-testid="fuse-drag-marquee"
          style={{
            left: `${mainFuse.dragRect.left}px`,
            top: `${mainFuse.dragRect.top}px`,
            width: `${mainFuse.dragRect.width}px`,
            height: `${mainFuse.dragRect.height}px`,
          }}
        />
      )}

      {!isChainOpen && (
        <FloatingContextMenu
          position={mainContextMenu?.position ?? null}
          actions={mainContextMenu?.actions ?? []}
          ariaLabel={t('fusePostMenuAria')}
          onClose={() => setMainContextMenu(null)}
        />
      )}

      {selectionQuote && (
        <div className="cb-selection-quote-float" data-selection-quote-btn="true" style={{ top: `${selectionQuote.top}px`, left: `${selectionQuote.left}px` }}>
          <Button
            kind="primary" size="sm" renderIcon={Quotes}
            onClick={(e) => {
              e.stopPropagation();
              const entry = streamData.entryBySeq.get(selectionQuote.seq);
              if (!entry) return;
              if (typeof window.getSelection === 'function') window.getSelection()?.removeAllRanges?.();
              commitQuote(entry.post, selectionQuote.text, isChainOpen);
            }}
          >
            {pendingQuotes.length > 0 ? t('addQuoteSelectionNext', { index: pendingQuotes.length + 1, seq: selectionQuote.seq }) : t('quoteSelection')}
          </Button>
        </div>
      )}
      {historyPostSeq !== null && (
        <PostEditHistoryModal
          threadId={thread.id}
          post={streamData.postsBySeq.get(historyPostSeq) ?? null}
          localSite={localSite ?? ''}
          onClose={() => setHistoryPostSeq(null)}
          onOpenFile={(path) => actions.openAttachmentInEditor(thread.id, path)}
          onError={handleTimelineError}
        />
      )}
    </div>
  );
}

function ReplyChain({
  thread, threadFocusSeq, localSite, timelineFilter, canTalk, canEditPost, editingSeq, popupChainEntries,
  streamData, activeFuseDrafts, baseHandlers, timelineError, onClearTimelineError, onLocate,
}: {
  thread: Thread;
  threadFocusSeq: number;
  localSite: string | null;
  timelineFilter: TimelineFilter;
  canTalk: boolean;
  canEditPost: (post: ThreadPostItem) => boolean;
  editingSeq: number | null;
  popupChainEntries: StreamPostEntry[];
  streamData: ThreadStreamData;
  activeFuseDrafts: ThreadFuseDraft[];
  baseHandlers: TimelineTurnHandlers;
  timelineError: TimelineError | null;
  onClearTimelineError: () => void;
  onLocate: () => void;
}) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const chainStreamRef = useRef<HTMLDivElement | null>(null);
  const [chainContextMenu, setChainContextMenu] = useState<PostContextMenuState | null>(null);
  const chainFirstSeq = popupChainEntries[0]!.post.seq;
  const chainTipSeq = popupChainEntries[popupChainEntries.length - 1]!.post.seq;
  const chainParticipants = Array.from(new Set(popupChainEntries.map((e) => e.post.author)));
  const availableChainSeqs = useMemo(
    () => popupChainEntries.filter((e) => e.post.fusedIntoSeq == null).map((e) => e.post.seq),
    [popupChainEntries],
  );

  const chainFuse = useFuseSelection({
    thread,
    canTalk,
    streamData,
    availableSeqs: availableChainSeqs,
    activeFuseDrafts,
    streamRef: chainStreamRef,
    contextMenuOpen: chainContextMenu !== null,
  });
  const selectedChainSeqSet = useMemo(() => new Set(chainFuse.selectedSeqs), [chainFuse.selectedSeqs]);

  const handleFuseChain = useCallback(() => {
    if (!canTalk || chainFuse.fuseBusy || popupChainEntries.length < 2) return;
    if (chainFuse.selectedSeqs.length > 0) {
      void chainFuse.startFuseForSeqs(chainFuse.selectedSeqs);
      return;
    }
    const allCheck = isValidFuseReplyChain(availableChainSeqs, streamData.postsBySeq);
    if (allCheck.valid) {
      void chainFuse.startFuseForSeqs(allCheck.orderedSeqs);
      return;
    }
    const focusChain = computeFusibleReplyChain(threadFocusSeq, streamData);
    if (focusChain.length >= 2) {
      void chainFuse.startFuseForSeqs(focusChain);
      return;
    }
    chainFuse.enterSelectMode();
    chainFuse.setFuseError(t('fuseForkChainHint'));
  }, [availableChainSeqs, canTalk, chainFuse, popupChainEntries.length, streamData, t, threadFocusSeq]);

  const openChainContextMenu = useCallback(
    (
      post: ThreadPostItem,
      _chainCount: number,
      _isChain: boolean,
      e: ReactMouseEvent<HTMLElement>,
    ) => {
      if (shouldAllowNativeContextMenu(e)) return;
      const items: ContextMenuAction[] = [];
      if (canTalk) {
        items.push(
          menuAction('select-fuse', t('fuseContextSelect'), () => chainFuse.enterSelectMode(post.seq), ListChecked),
        );
        if (post.fusedIntoSeq == null) {
          const chain = computeFusibleReplyChain(post.seq, streamData);
          if (chain.length >= 2) {
            items.push(
              menuAction(
                'fuse-chain',
                t('fuseContextFuseChain', { count: chain.length }),
                () => void chainFuse.startFuseForSeqs(chain),
                Layers,
              ),
            );
          }
        }
        if (chainFuse.selectMode && chainFuse.validation.valid) {
          items.push(
            menuAction(
              'compact-selected',
              t('fuseContextEnterCompact', { count: chainFuse.selectedSeqs.length }),
              () => void chainFuse.startFuseForSeqs(chainFuse.selectedSeqs),
              Layers,
            ),
          );
        }
        if (canEditPost(post)) {
          items.push(
            menuAction('edit-post', t('editPost'), () => baseHandlers.startEdit(post.seq), Edit),
          );
        }
        items.push(
          menuAction(
            'reply',
            t('reply'),
            () => {
              actions.setReplyTarget(thread.id, { seq: post.seq, author: post.author });
              actions.setThreadFocusSeq(null);
            },
            Reply,
            { hasDivider: true },
          ),
        );
      }
      if (chainFuse.selectMode) {
        items.push(
          menuAction('exit-select', t('fuseExitSelectModeBtn'), () => chainFuse.exitSelectMode(), Close, { hasDivider: true }),
        );
      }
      if (!items.length) return;
      e.preventDefault();
      setChainContextMenu({ position: { x: e.clientX, y: e.clientY }, actions: items });
    },
    [actions, baseHandlers, canEditPost, canTalk, chainFuse, streamData, t, thread.id],
  );

  const chainTurnHandlers = useMemo<TimelineTurnHandlers>(
    () => ({
      ...baseHandlers,
      contextMenu: openChainContextMenu,
      selectClick: (seq: number, e: ReactMouseEvent<HTMLElement>) => chainFuse.handleTurnClick(seq, e),
      toggleSelectSeq: (seq: number, shiftKey: boolean) => chainFuse.toggleSeq(seq, { shiftKey, enterMode: true }),
      fuseChainFromPost: (seq: number) => {
        const chain = computeFusibleReplyChain(seq, streamData);
        if (chain.length >= 2) void chainFuse.startFuseForSeqs(chain);
      },
    }),
    [baseHandlers, chainFuse, openChainContextMenu, streamData],
  );

  return (
    <>
      <div className="cb-chain-sticky-head">
        <div className="cb-activity-bar">
          <div className="cb-chain-bar-title">
            <Branch size={16} aria-hidden="true" />
            <h2 className="cb-activity-heading">{t('popupChainTitle')}</h2>
            <span className="cb-chain-thread-context" title={thread.title}>
              <span className="cb-chain-thread-iid mono">#{thread.iid}</span>
              <span className="cb-chain-thread-title">{thread.title}</span>
            </span>
            <span className="cb-chain-range mono">{t('popupChainTurnsRange', { count: popupChainEntries.length, start: chainFirstSeq, end: chainTipSeq })}</span>
            <span className="avatar-stack">{chainParticipants.slice(0, 5).map((addr) => <Avatar key={addr} address={addr} size="xs" disablePopover />)}</span>
          </div>
          <div className="cb-activity-controls">
            {canTalk && popupChainEntries.length >= 2 && (
              <Button
                kind="tertiary"
                size="sm"
                renderIcon={Layers}
                disabled={chainFuse.fuseBusy}
                data-testid="fuse-chain-btn"
                onClick={handleFuseChain}
              >
                {t('fuseChainBtn')}
              </Button>
            )}
            <Button kind="ghost" size="sm" renderIcon={Launch} onClick={onLocate}>
              {t('popupLocateInMain')}
            </Button>
          </div>
        </div>
        {chainFuse.selectMode && (
          <FuseSelectBar
            selectedSeqs={chainFuse.selectedSeqs}
            valid={chainFuse.validation.valid}
            skippedOffBranch={chainFuse.skippedOffBranch}
            singleChainSuggestion={chainFuse.singleChainSuggestion}
            bestSubset={chainFuse.bestSubset}
            busy={chainFuse.fuseBusy}
            onSelectSeqs={chainFuse.selectSeqs}
            onClear={chainFuse.clearSelection}
            onExit={chainFuse.exitSelectMode}
            onCompact={() => void chainFuse.startFuseForSeqs(chainFuse.selectedSeqs)}
          />
        )}
      </div>
      {chainFuse.fuseError && (
        <div className="cb-timeline-fuse-error" data-testid="fuse-timeline-error">
          <InlineNotification
            kind="error"
            lowContrast
            title={t('fuseErrorTitle')}
            subtitle={chainFuse.fuseError}
            onCloseButtonClick={() => chainFuse.setFuseError(null)}
          />
        </div>
      )}
      {timelineError && (
        <div className="cb-timeline-fuse-error">
          <InlineNotification
            kind="error"
            lowContrast
            title={timelineError.title}
            subtitle={timelineError.message}
            onCloseButtonClick={onClearTimelineError}
          />
        </div>
      )}

      <div
        ref={chainStreamRef}
        className={`dl-stream is-central-chain${chainFuse.selectMode ? ' is-fuse-select-mode' : ''}`}
        onPointerDown={chainFuse.selectMode ? chainFuse.handleStreamPointerDown : undefined}
      >
        {popupChainEntries.map((entry, idx) => {
          const { post, extracted } = entry;
          const prev = idx > 0 ? popupChainEntries[idx - 1]! : null;
          const next = idx + 1 < popupChainEntries.length ? popupChainEntries[idx + 1]! : null;
          const omittedCount = prev ? Math.max(0, entry.index - prev.index - 1) : 0;
          const isPopupAdjReply = prev !== null && omittedCount === 0 && extracted.stackedQuotes.length === 0 && post.inReplyTo === prev.post.seq;
          const isContinuousSame = isPopupAdjReply && prev !== null && prev.post.author === post.author && prev.holds.length === 0 && prev.runs.length === 0;
          const hasPopupAdjBelow = next !== null && Math.max(0, next.index - entry.index - 1) === 0 && next.extracted.stackedQuotes.length === 0 && next.post.inReplyTo === post.seq && next.post.author !== post.author;
          const popupQuoteRows: PostReferenceRow[] = extracted.stackedQuotes.map((q) => ({
            seq: q.seq, author: streamData.postsBySeq.get(q.seq)?.author ?? q.author, snippet: q.excerpt,
            isExplicitQuote: true, isOriginCollapsed: !popupChainEntries.some((ce) => ce.post.seq === q.seq),
          }));
          const turnClass = ['dl-turn', post.seq === threadFocusSeq ? 'is-focus' : '', isPopupAdjReply ? 'is-adj-reply' : '', hasPopupAdjBelow ? 'has-adj-reply-below' : '', isContinuousSame ? 'is-same-speaker' : ''].filter(Boolean).join(' ');
          const isFuseSelected = selectedChainSeqSet.has(post.seq);
          const fuseCompatibility: FuseCompatibility = post.fusedIntoSeq != null
            ? 'ineligible'
            : !chainFuse.selectMode
              ? 'none'
              : isFuseSelected || isPostCompatibleWithFuseSelection(post.seq, chainFuse.selectedSeqs, streamData.postsBySeq)
                ? 'compatible'
                : 'incompatible';
          return (
            <TimelineTurn
              key={`chain-${post.id}`}
              mode="chain"
              thread={thread}
              threadId={thread.id}
              localSite={localSite}
              entry={turnContent(entry, false)}
              referenceRows={popupQuoteRows}
              timelineFilter={timelineFilter}
              canTalk={canTalk}
              canEdit={canEditPost(post)}
              isEditing={editingSeq === post.seq}
              turnClass={turnClass}
              isSameSpeaker={isContinuousSame}
              isAdjacentReply={isPopupAdjReply}
              showDownstreamRefs={false}
              chainCount={0}
              omittedCount={omittedCount}
              selectMode={chainFuse.selectMode}
              showSelectCheckbox={canTalk && post.fusedIntoSeq == null}
              isFuseSelected={isFuseSelected}
              fuseCompatibility={fuseCompatibility}
              fusibleChainCount={0}
              handlers={chainTurnHandlers}
            />
          );
        })}
      </div>

      {chainFuse.dragRect && (
        <div
          className="cb-fuse-marquee"
          data-testid="fuse-drag-marquee"
          style={{
            left: `${chainFuse.dragRect.left}px`,
            top: `${chainFuse.dragRect.top}px`,
            width: `${chainFuse.dragRect.width}px`,
            height: `${chainFuse.dragRect.height}px`,
          }}
        />
      )}

      <FloatingContextMenu
        position={chainContextMenu?.position ?? null}
        actions={chainContextMenu?.actions ?? []}
        ariaLabel={t('fusePostMenuAria')}
        onClose={() => setChainContextMenu(null)}
      />

      {chainFuse.activeFuseDraftId && (
        <DraftReview
          thread={thread}
          drafts={activeFuseDrafts}
          id={chainFuse.activeFuseDraftId}
          onClose={() => chainFuse.setActiveFuseDraftId(null)}
          onCommitted={() => chainFuse.exitSelectMode()}
        />
      )}
    </>
  );
}

function DraftReview({ thread, drafts, id, onClose, onCommitted }: {
  thread: Thread;
  drafts: ThreadFuseDraft[];
  id: string;
  onClose: () => void;
  onCommitted?: () => void;
}) {
  const actions = useStudioActions();
  const draft = drafts.find((item) => item.id === id);
  if (!draft) return null;
  return (
    <FuseReviewModal
      open
      threadId={thread.id}
      draft={draft}
      onClose={onClose}
      onCommitted={() => {
        onCommitted?.();
        onClose();
        actions.setThreadFocusSeq(null);
      }}
    />
  );
}
