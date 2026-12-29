import {
  memo, startTransition, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type MouseEvent as ReactMouseEvent, type ReactNode,
} from 'react';
import {
  Button, InlineLoading, InlineNotification, Layer, Tag, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTabs } from '../../components/FastCarbon';
import { FloatingContextMenu, menuAction, type ContextMenuAction } from '../../components/FloatingContextMenu';
import { matchesThreadIdentity } from '../../types/models';
import {
  Branch, Checkmark, ChevronDown, ChevronRight, Close, Code, Download,
  Image as ImageIcon, Launch, Layers, ListChecked, Quotes, Reply, StopFilled,
} from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { downloadBlobFile } from '../editor/editorUtils';
import { useStudioDom } from '../../api/studioDomContext';
import { timelineThread } from '../../lib/threadHistory';
import { useSafeTimeout } from '../../lib/useTimers';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getBlobDownloadUrl } from '../../lib/blobUri';
import {
  formatVisibleAddress, formatVisibleName, prettifyComposerText, prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { InlineMentionText } from '../../lib/inlineMention';
import { MarkdownBody, extractSiteFromAddress } from '../../lib/markdownRenderer';
import { formatEventDuration, resolveEventStatus, RUN_STATUS_INDICATOR, summarizeRunActivity } from '../../lib/runStatus';
import {
  LATEST_REPLIES, REVEAL_MORE_STEP, buildStreamUnits, createThreadStreamBuilder,
  moveReplyWindow, replyRange, windowAroundPost, type ReplyWindow,
  computeFusibleReplyChain, computeIsolatedChainEntries, extractPlainSnippet, formatStructuredQuoteBlock,
  isPostCompatibleWithFuseSelection, isValidFuseReplyChain,
  type PostReferenceRow, type StreamPostEntry, type ThreadStreamData,
} from '../../lib/threadStream';
import type {
  ComposerQuoteItem, Thread, ThreadEventItem, ThreadFuseDraft, ThreadPostItem, ThreadRunItem, TimelineFilter,
} from '../../types/models';
import { FuseReviewModal } from './FuseReviewModal';
import { FuseSelectBar } from './FuseSelectBar';
import { useFuseSelection } from './useFuseSelection';
import { AgentSpawnRequestCard } from './AgentSpawnRequestCard';
import { ExecutionGateHoldCard } from './ExecutionGateHoldCard';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-tabs.scss';
import './thread.scss';

export interface ThreadTimelineProps { thread: Thread; }

interface PendingSelectionQuote { seq: number; text: string; top: number; left: number; }
type FuseCompatibility = 'none' | 'compatible' | 'incompatible' | 'ineligible';
interface PostContextMenuState { position: { x: number; y: number }; actions: ContextMenuAction[]; }

interface TimelineTurnHandlers {
  registerRef: (seq: number, el: HTMLElement | null) => void;
  openChain: (seq: number) => void;
  focusSeq: (seq: number) => void;
  locateInMain: (seq: number) => void;
  reply: (post: ThreadPostItem, closeChain: boolean) => void;
  quote: (post: ThreadPostItem, displayBody: string, closeChain: boolean) => void;
  contextMenu: (post: ThreadPostItem, displayBody: string, chainCount: number, isChain: boolean, e: ReactMouseEvent<HTMLElement>) => void;
  selectClick: (seq: number, e: ReactMouseEvent<HTMLElement>) => void;
  toggleSelectSeq: (seq: number, shiftKey: boolean) => void;
  fuseChainFromPost: (seq: number) => void;
}

function shouldAllowNativeContextMenu(e: ReactMouseEvent<HTMLElement>): boolean {
  if (e.shiftKey) return true;
  if ((e.target as HTMLElement | null)?.closest('a, img')) return true;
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
const INITIAL_EAGER_TAIL = 6;
const VIRTUALIZE_TURN_THRESHOLD = 14;
const HYDRATE_BATCH_PER_FRAME = 4;
const VIEWPORT_LOAD_MARGIN = '420px 0px 420px 0px';
const VIEWPORT_EVICT_MARGIN = '900px 0px 900px 0px';
const CAN_OBSERVE_VIEWPORT = typeof window !== 'undefined' && typeof IntersectionObserver !== 'undefined';

function estimateTurnHeight(
  entry: StreamPostEntry,
  hasRefRows: boolean,
  isSameSpeaker: boolean,
  charsPerLine = 72,
  hasStaticActionRow = false,
): number {
  const body = entry.extracted.displayBody;
  let lineBreaks = 0;
  let visualUnits = 0;
  for (let i = 0; i < body.length; i += 1) {
    const code = body.charCodeAt(i);
    if (code === 10) lineBreaks += 1;
    else visualUnits += code >= 0x2e80 ? 1.85 : 1;
  }
  const safeCpl = Math.max(18, charsPerLine);
  const approxLines = Math.max(1, Math.min(48, Math.ceil(visualUnits / safeCpl) + Math.floor(lineBreaks * 0.75)));
  const fenceCount = body.includes('```') ? (body.match(/```/g)?.length ?? 0) >>> 1 : 0;
  // On mobile/touch viewports (<= 41.99rem), .dl-actions moves from absolute overlay into flex flow (~36px).
  const base = (isSameSpeaker ? 44 : 84) + (hasRefRows ? 32 : 0) + (hasStaticActionRow ? 36 : 0);
  const holdHeight = entry.holds.reduce((sum, h) => sum + (h.status === 'pending' ? 240 : 54), 0);
  const sub = entry.post.attachments.length * 38 + holdHeight + entry.runs.length * 52;
  return Math.max(64, Math.min(1280, Math.round(base + approxLines * 26.5 + fenceCount * 68 + sub)));
}

interface ViewportTurnSlotProps {
  postKey: string;
  seq: number;
  turnClass: string;
  isSameSpeaker: boolean;
  hydrated: boolean;
  loading: boolean;
  estimatedHeight: number;
  registerSlot: (postKey: string, el: HTMLElement | null) => void;
  children: ReactNode;
}

const ViewportTurnSlot = memo(function ViewportTurnSlot({
  postKey, seq, turnClass, isSameSpeaker, hydrated, loading, estimatedHeight,
  registerSlot, children,
}: ViewportTurnSlotProps) {
  const [wasEverLazy, setWasEverLazy] = useState(!hydrated);
  if (!hydrated && !wasEverLazy) setWasEverLazy(true);

  const setRef = useCallback(
    (el: HTMLDivElement | null) => {
      registerSlot(postKey, el);
    },
    [postKey, registerSlot],
  );

  if (hydrated) {
    return (
      <div
        ref={setRef}
        className={`dl-turn-slot is-hydrated${wasEverLazy ? ' was-lazy' : ''}`}
        data-lazy-turn-key={postKey}
        data-lazy-state="hydrated"
      >
        {children}
      </div>
    );
  }


  const lineCount = estimatedHeight > 220 ? 3 : estimatedHeight > 120 ? 2 : 1;
  return (
    <div ref={setRef} className="dl-turn-slot is-lazy" data-lazy-turn-key={postKey} data-lazy-state={loading ? 'loading' : 'pending'}>
      <article
        className={`${turnClass} dl-turn-lazy-placeholder${loading ? ' is-loading' : ''}`}
        data-post-seq={seq}
        data-devtools-post-seq={seq}
        aria-busy={loading || undefined}
        style={{ minHeight: `${estimatedHeight}px` }}
      >
        <div className="dl-row">
          <div className="dl-avatar-col">
            {isSameSpeaker ? (
              <span className="dl-gutter-seq">#{seq}</span>
            ) : (
              <span className="cb-turn-skel-avatar" aria-hidden="true" />
            )}
          </div>
          <div className="dl-main-col">
            {!isSameSpeaker && (
              <div className="cb-turn-skel-head" aria-hidden="true">
                <span className="cb-turn-skel-bar is-author" />
                <span className="cb-turn-skel-seq mono">#{seq}</span>
              </div>
            )}
            <div className="cb-turn-skel-body" aria-hidden="true">
              <span className="cb-turn-skel-bar is-line-long" />
              {lineCount >= 2 && <span className="cb-turn-skel-bar is-line-med" />}
              {lineCount >= 3 && <span className="cb-turn-skel-bar is-line-short" />}
            </div>
          </div>
        </div>
      </article>
    </div>
  );
});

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
  run, threadId, canTalk, variant,
}: { run: ThreadRunItem; threadId: string; canTalk: boolean; variant: 'tile' | 'live' }) {
  const actions = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const [isExpanded, setIsExpanded] = useState(false);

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
            <Button kind="danger--tertiary" size="sm" renderIcon={StopFilled} onClick={() => actions.cancelAgentRun(threadId, run.runId)}>{t('cancelRun')}</Button>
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
          <IconIndicator kind="in-progress" label={translateRunStatus(run.status, tc)} compact />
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

  const metaText = activity.toolCount > 0
    ? t('runToolsMeta', { seq: run.triggeredBySeq, tools: activity.toolCount, duration: run.duration })
    : t('runInlineMeta', { seq: run.triggeredBySeq, events: activity.steps.length, duration: run.duration });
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
              <Button kind="danger--tertiary" size="sm" renderIcon={StopFilled} onClick={() => actions.cancelAgentRun(threadId, run.runId)}>{t('cancelRun')}</Button>
            )}
          </div>
        </div>
        {stepsPanel}
      </Tile>
    </Layer>
  );
});

const PostAttachments = memo(function PostAttachments({ post, threadId }: { post: ThreadPostItem; threadId: string }) {
  const actions = useStudioActions();
  const backendConnected = useStudioSelector((s) => s.backendConnected);
  const { locale } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  if (post.attachments.length === 0) return null;

  const handleDownloadBlobClick = (
    e: ReactMouseEvent<HTMLAnchorElement>,
    sha256: string | undefined,
    name: string,
  ) => {
    if (!backendConnected || !sha256) return;
    e.preventDefault();
    void apiDownloadBlob(sha256, threadId)
      .then((blob) => downloadBlobFile(name || 'attachment.bin', blob))
      .catch((err) => {
        actions.reportActionError(formatServiceErrorMessage(err, locale));
      });
  };

  const imageAttachments = post.attachments
    .map((att, idx) => {
      if (att.kind !== 'image') return null;
      const blobUrl = getBlobDownloadUrl(att.sha256);
      return blobUrl ? { att, blobUrl, key: `img-${att.sha256 ?? att.name}-${idx}` } : null;
    })
    .filter((x): x is { att: (typeof post.attachments)[number]; blobUrl: string; key: string } => x !== null);

  return (
    <div className="dl-atts">
      {imageAttachments.length > 0 && (
        <div className="cb-image-gallery">
          {imageAttachments.map(({ att, blobUrl, key }) => (
            <a
              key={key}
              href={blobUrl}
              target="_blank"
              rel="noreferrer"
              className="cb-image-card"
              title={att.name}
              onClick={(e) => handleDownloadBlobClick(e, att.sha256, att.name || 'image.bin')}
            >
              <img src={blobUrl} alt={att.name} className="cb-image-thumb" loading="lazy" />
            </a>
          ))}
        </div>
      )}
      <div className="cb-att-list">
        {post.attachments.map((att, idx) => {
          const blobUrl = getBlobDownloadUrl(att.sha256);
          const isSnapshot = Boolean(att.format || att.fileCount !== undefined || att.baseCommit);
          const key = `att-${att.sha256 ?? att.uri ?? att.name}-${idx}`;
          const label = (
            <>
              <span className="cb-att-name">{att.name || att.path}</span>
              <span className="cb-att-size">{att.size}</span>
              {att.format && <Tag size="sm" type="cool-gray">{att.format}</Tag>}
              {typeof att.fileCount === 'number' && <Tag size="sm" type="gray">{t('snapshotFileCountLabel', { count: att.fileCount })}</Tag>}
              {att.baseCommit && <Tag size="sm" type="teal">{t('snapshotBaseCommitLabel', { commit: att.baseCommit.slice(0, 7) })}</Tag>}
            </>
          );
          if (blobUrl) {
            return (
              <a
                key={key}
                href={blobUrl}
                target="_blank"
                rel="noreferrer"
                download={att.kind === 'image' ? undefined : att.name}
                className="gl-att-chip"
                title={isSnapshot ? `${att.name} (${att.format ?? 'archive'})` : att.name}
                data-blob-download={att.sha256 ?? blobUrl}
                onClick={(e) => handleDownloadBlobClick(e, att.sha256, att.name || att.path || 'attachment.bin')}
              >
                {att.kind === 'image' ? <ImageIcon size={14} aria-hidden="true" /> : <Download size={14} aria-hidden="true" />}{label}
              </a>
            );
          }
          if (att.isText) {
            return (
              <button key={key} type="button" className="gl-att-chip" title={t('openAttachmentTitle', { path: att.path })} onClick={() => actions.openAttachmentInEditor(threadId, att.path)}>
                <Code size={14} aria-hidden="true" />{label}
              </button>
            );
          }
          return <span key={key} className="gl-att-chip">{label}</span>;
        })}
      </div>
    </div>
  );
});

// Keep memoized rows independent of the stream's lazy child lookups. Retaining
// those getters would keep an old copy of the entire reply tree alive per row.
function turnContent(entry: StreamPostEntry, showDownstream: boolean) {
  const { post, extracted, runs, events, holds, spawnRequests, foldedPosts, foldedParentLinkSeq } = entry;
  return {
    post, extracted, runs, events, holds, spawnRequests, foldedPosts, foldedParentLinkSeq,
    nonAdjacentChildSeqs: showDownstream ? entry.nonAdjacentChildSeqs : [],
  };
}

interface TimelineTurnProps {
  mode: 'main' | 'chain';
  threadId: string;
  localSite: string | null;
  entry: ReturnType<typeof turnContent>;
  referenceRows: readonly PostReferenceRow[];
  timelineFilter: TimelineFilter;
  canTalk: boolean;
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

const TimelineTurn = memo(
  function TimelineTurn({
    mode, threadId, localSite, entry, referenceRows, timelineFilter, canTalk, turnClass,
    isSameSpeaker, isAdjacentReply, showDownstreamRefs, chainCount, omittedCount,
    selectMode, showSelectCheckbox, isFuseSelected, fuseCompatibility, fusibleChainCount,
    handlers,
  }: TimelineTurnProps) {
    const actions = useStudioActions();
    const t = useSliceT(THREAD_MESSAGES);
    const { post, extracted, runs, events, holds, spawnRequests, nonAdjacentChildSeqs, foldedPosts } = entry;
    const isChain = mode === 'chain';
    const [foldedOpen, setFoldedOpen] = useState(false);

    const handleDoubleClick = (e: ReactMouseEvent<HTMLElement>) => {
      if (selectMode || !canTalk || (e.target as HTMLElement | null)?.closest('button, a, input, textarea, pre, code')) return;
      const sel = typeof window !== 'undefined' && typeof window.getSelection === 'function' ? window.getSelection() : null;
      if (sel && !sel.isCollapsed && sel.toString().trim()) return;
      handlers.reply(post, isChain);
    };

    const activeRuns = timelineFilter === 'conversation' ? runs.filter((r) => r.status === 'running') : [];
    const hasSubItems = holds.length > 0 || spawnRequests.length > 0 || activeRuns.length > 0 || (timelineFilter === 'all' && (runs.length > 0 || events.length > 0));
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
        onContextMenu={(e) => handlers.contextMenu(post, extracted.displayBody, chainCount, isChain, e)}
      >
        {referenceRows.length > 0 && (
          <div className="dl-refs-stack">
            {referenceRows.map((ref, idx) => (
              <div key={`ref-${idx}-${ref.seq}`} className={`dl-ref-row ${idx === 0 ? 'is-first-ref' : 'is-mid-ref'}${ref.isOriginCollapsed ? ' is-collapsed-origin' : ''}`}>
                <button type="button" className="dl-ref-trigger" onClick={() => handlers.openChain(ref.seq)} title={`${t('viewChain')} (#${ref.seq} @${formatVisibleAddress(ref.author)})`}>
                  <Avatar address={ref.author} size="xs" disablePopover />
                  <span className="dl-ref-author">{formatVisibleName(ref.author)}</span>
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
            {canTalk && (
              <>
                <IconButton kind="ghost" size="sm" label={t('quoteReply')} onClick={() => handlers.quote(post, extracted.displayBody, isChain)}><Quotes size={16} /></IconButton>
                <IconButton kind="ghost" size="sm" label={`${t('reply')} (${t('doubleClickToReplyHint')})`} onClick={() => handlers.reply(post, isChain)}><Reply size={16} /></IconButton>
              </>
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
            {isSameSpeaker ? <span className="dl-gutter-seq">#{post.seq}</span> : <Avatar address={post.author} size="sm" />}
          </div>
          <div className="dl-main-col">
            {!isSameSpeaker && (
              <div className="dl-head">
                <div className="dl-author-line">
                  <IdentityBadge address={post.author} />
                  <span className="dl-meta-time">#{post.seq} &middot; {formatLocalDateTime(post.createdAt)}</span>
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

            <div className="dl-turn-prose">
              <MarkdownBody
                text={extracted.displayBody}
                attachments={post.attachments}
                authorSite={extractSiteFromAddress(post.author)}
                localSite={localSite}
                onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                onJumpSeq={isChain ? handlers.focusSeq : handlers.openChain}
                onOpenChain={isChain ? handlers.focusSeq : handlers.openChain}
                openChainLabel={t('viewChain')}
              />
            </div>

            {foldedPosts.length > 0 && (
              <div className="cb-fused-section" data-testid={`fused-section-${post.seq}`}>
                <div className="cb-fused-bar">
                  <Tag type="teal" size="sm">
                    {t('fuseAgreementTag', { count: foldedPosts.length })}
                  </Tag>
                  <button
                    type="button"
                    className="cb-fused-toggle-btn"
                    aria-expanded={foldedOpen}
                    data-testid={`fused-toggle-${post.seq}`}
                    onClick={() => setFoldedOpen((v) => !v)}
                  >
                    {foldedOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
                    <span>
                      {foldedOpen
                        ? t('fuseHideFoldedBtn')
                        : t('fuseShowFoldedBtn', {
                            count: foldedPosts.length,
                            start: foldedPosts[0]!.seq,
                            end: foldedPosts[foldedPosts.length - 1]!.seq,
                          })}
                    </span>
                  </button>
                </div>
                {foldedOpen && (
                  <div className="cb-folded-posts-box" data-testid={`folded-posts-${post.seq}`}>
                    {foldedPosts.map((fp) => (
                      <div key={`folded-${fp.id}`} className="cb-folded-post-item" data-testid={`folded-post-${fp.seq}`}>
                        <div className="cb-folded-post-head">
                          <Avatar address={fp.author} size="xs" disablePopover />
                          <IdentityBadge address={fp.author} />
                          <span className="dl-meta-time">#{fp.seq} &middot; {formatLocalDateTime(fp.createdAt)}</span>
                        </div>
                        <div className="cb-folded-post-body">
                          <MarkdownBody
                            text={fp.body}
                            attachments={fp.attachments}
                            authorSite={extractSiteFromAddress(fp.author)}
                            localSite={localSite}
                            onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}

            <PostAttachments post={post} threadId={threadId} />

            {hasSubItems && (
              <div className="dl-sub-items" aria-live="polite">
                {holds.map((hold) => <ExecutionGateHoldCard key={`hold:${hold.id}`} hold={hold} canDecide variant="thread" />)}
                {spawnRequests.map((req) => <AgentSpawnRequestCard key={`spawn:${req.id}`} request={req} canDecide variant="thread" />)}
                {activeRuns.map((run) => <RunActivityItem key={`live:${run.runId}`} run={run} threadId={threadId} canTalk={canTalk} variant="live" />)}
                {timelineFilter === 'all' && (
                  <>
                    {runs.map((run) => <RunActivityItem key={run.id} run={run} threadId={threadId} canTalk={canTalk} variant="tile" />)}
                    {events.map((ev) => <EventRow key={ev.id} item={ev} />)}
                  </>
                )}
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
    prev.mode === next.mode && prev.threadId === next.threadId && prev.localSite === next.localSite && prev.entry.post === next.entry.post &&
    prev.entry.extracted.displayBody === next.entry.extracted.displayBody && prev.timelineFilter === next.timelineFilter &&
    prev.canTalk === next.canTalk && prev.turnClass === next.turnClass && prev.isSameSpeaker === next.isSameSpeaker &&
    prev.isAdjacentReply === next.isAdjacentReply && prev.showDownstreamRefs === next.showDownstreamRefs &&
    prev.chainCount === next.chainCount && prev.omittedCount === next.omittedCount &&
    prev.selectMode === next.selectMode && prev.showSelectCheckbox === next.showSelectCheckbox &&
    prev.isFuseSelected === next.isFuseSelected && prev.fuseCompatibility === next.fuseCompatibility &&
    prev.fusibleChainCount === next.fusibleChainCount && prev.handlers === next.handlers &&
    arrayShallowEqual(prev.entry.runs, next.entry.runs) && arrayShallowEqual(prev.entry.events, next.entry.events) &&
    arrayShallowEqual(prev.entry.holds, next.entry.holds) && arrayShallowEqual(prev.entry.spawnRequests, next.entry.spawnRequests) &&
    (!next.showDownstreamRefs || arrayShallowEqual(prev.entry.nonAdjacentChildSeqs, next.entry.nonAdjacentChildSeqs)) &&
    arrayShallowEqual(prev.entry.foldedPosts, next.entry.foldedPosts) &&
    refRowsEqual(prev.referenceRows, next.referenceRows),
);

export const ThreadTimeline = memo(function ThreadTimeline({ thread }: ThreadTimelineProps) {
  return <ThreadStream key={thread.id} thread={thread} />;
});

function ThreadStream({ thread }: ThreadTimelineProps) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const { viewer, viewerSite, backendConnected, timelineFilter, executionHolds, spawnRequests, activeReplySeq, pendingQuotes, scrollTargetSeq, threadFocusSeq, canTalk } =
    useStudioSelector(
      (s) => ({
        viewer: s.viewer,
        viewerSite: s.getIdentity(s.viewer)?.site ?? null,
        backendConnected: s.backendConnected, timelineFilter: s.timelineFilter, executionHolds: s.executionHolds, spawnRequests: s.spawnRequests,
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
  const savedMainScrollRef = useRef<number | null>(null);
  const prevChainOpenRef = useRef(false);
  const flashTimerRef = useRef<number | null>(null);
  const handledScrollNonceRef = useRef<number | null>(null);
  const { scrollContainerRef, registerChatRoot } = useStudioDom();
  const selectionTimers = useSafeTimeout();

  useEffect(
    () => () => {
      if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    },
    [],
  );

  // Viewport slice-window state for lazy reply hydration and bounded DOM usage
  const slotElementsRef = useRef<Map<string, HTMLElement>>(new Map());
  const [measuredHeights, setMeasuredHeights] = useState<ReadonlyMap<string, number>>(() => new Map());
  const loadObserverRef = useRef<IntersectionObserver | null>(null);
  const evictObserverRef = useRef<IntersectionObserver | null>(null);
  const hydrationQueueRef = useRef<Set<string>>(new Set());
  const hydrationRafRef = useRef<number | null>(null);
  const earlierRef = useRef<HTMLDivElement | null>(null);
  const newerRef = useRef<HTMLDivElement | null>(null);
  const lastScrollTopRef = useRef(0);
  const jumpLatestRef = useRef(false);
  const scrollAnchorRef = useRef<{ key: string; topOffset: number } | null>(null);
  const wasNearBottomRef = useRef(false);
  const prevLatestSeqRef = useRef<number | undefined>(undefined);
  const [streamWidthBucket, setStreamWidthBucket] = useState(640);

  const [replyWindow, setReplyWindow] = useState<ReplyWindow>(LATEST_REPLIES);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);
  const [returningFromChain, setReturningFromChain] = useState(false);
  const [hydratedKeys, setHydratedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [loadingKeys, setLoadingKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [mainContextMenu, setMainContextMenu] = useState<PostContextMenuState | null>(null);
  const [includeFolded, setIncludeFolded] = useState(thread.postHistory?.includeFolded ?? false);
  const [pageError, setPageError] = useState(false);
  const [paging, setPaging] = useState(false);
  const pageRequest = useRef(0);
  const detached = thread.postHistory?.endSeq !== undefined;
  const [pageMove, setPageMove] = useState<{
    direction: 'earlier' | 'newer'; endSeq: number; previous: Thread['postHistory'];
  } | null>(null);


  const threadHolds = useMemo(() => executionHolds.filter((h) => matchesThreadIdentity(thread, h)), [executionHolds, thread]);
  const threadSpawnRequests = useMemo(() => spawnRequests.filter((r) => matchesThreadIdentity(thread, r)), [spawnRequests, thread]);
  const pendingHolds = useMemo(() => threadHolds.filter((h) => h.status === 'pending'), [threadHolds]);
  const [buildStream] = useState(createThreadStreamBuilder);
  const streamData = useMemo(
    () => buildStream(timelineThread(thread), threadHolds, threadSpawnRequests, includeFolded),
    [buildStream, thread, threadHolds, threadSpawnRequests, includeFolded],
  );
  // The store subscription can publish the page one render after the
  // request resolves. Move the fold only once the new posts are indexed.
  if (pageMove && thread.postHistory !== pageMove.previous) {
    setPageMove(null);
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

  useIsomorphicLayoutEffect(() => {
    const prev = prevLatestSeqRef.current;
    prevLatestSeqRef.current = latestSeq;
    const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll');
    if (!scroller || isInChain) return;
    const following = !paging && wasNearBottomRef.current && range.newer === 0 && prev !== undefined;
    if (detached) wasNearBottomRef.current = false;
    if (detached && following && latestSeq === prev && !jumpLatestRef.current) {
      // A full cache rolled over while the reader was following live posts.
      jumpLatestRef.current = true;
      actions.returnToLatest(thread.id);
    } else if (!detached && (jumpLatestRef.current || (following && latestSeq !== undefined && latestSeq > prev))) {
      jumpLatestRef.current = false;
      scroller.scrollTo({ top: scroller.scrollHeight, behavior: 'instant' });
      wasNearBottomRef.current = true;
    } else if (prev === undefined) {
      wasNearBottomRef.current = !detached && scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 120;
    }
  }, [actions, detached, paging, isInChain, latestSeq, range.newer, replyWindow, scrollContainerRef, thread.id]);

  useEffect(() => {
    const el = timelineWrapRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return undefined;
    const updateWidth = (w: number) => {
      if (w <= 0) return;
      const bucket = Math.max(192, Math.round(w / 48) * 48);
      setStreamWidthBucket((prev) => (prev === bucket ? prev : bucket));
    };
    updateWidth(el.clientWidth);
    const obs = new ResizeObserver((entries) => {
      const nextW = entries[0]?.contentRect.width ?? el.clientWidth;
      updateWidth(nextW);
    });
    obs.observe(el);
    return () => obs.disconnect();
  }, [thread.id]);

  const estimatedCharsPerLine = Math.max(20, Math.min(72, Math.floor(Math.max(160, streamWidthBucket - 64) / 8.5)));
  const hasStaticActionRow = streamWidthBucket <= 672;

  const captureScrollAnchor = useCallback((movingWindow = false) => {
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (!scroller || (!movingWindow && scroller.scrollTop <= 0)) {
      scrollAnchorRef.current = null;
      return;
    }
    const scrollerTop = scroller.getBoundingClientRect().top;
    let bestKey: string | null = null;
    let bestTopOffset = Number.POSITIVE_INFINITY;
    for (const [key, el] of slotElementsRef.current) {
      if (movingWindow && key === streamDataRef.current.posts[0]?.id) continue;
      if (!movingWindow && el.dataset.lazyState !== 'hydrated') continue;
      const rect = el.getBoundingClientRect();
      if (rect.bottom < scrollerTop) continue;
      const topOffset = rect.top - scrollerTop;
      if (topOffset < bestTopOffset) {
        bestTopOffset = topOffset;
        bestKey = key;
      }
    }
    scrollAnchorRef.current = bestKey !== null ? { key: bestKey, topOffset: bestTopOffset } : null;
  }, []);

  useEffect(() => () => {
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    if (hydrationRafRef.current !== null) window.cancelAnimationFrame(hydrationRafRef.current);
  }, []);

  const visibleTurnUnits = useMemo(() => units.filter((u) => u.kind === 'post'), [units]);
  const visibleTurnCount = visibleTurnUnits.length;
  const shouldVirtualize = CAN_OBSERVE_VIEWPORT && visibleTurnCount > INITIAL_EAGER_TAIL;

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
  const mainFuse = useFuseSelection({
    thread,
    canTalk,
    streamData,
    availableSeqs: availableMainSeqs,
    activeFuseDrafts,
    streamRef: mainStreamRef,
    contextMenuOpen: mainContextMenu !== null,
  });
  const selectedMainSeqSet = useMemo(() => new Set(mainFuse.selectedSeqs), [mainFuse.selectedSeqs]);

  const alwaysHydratedKeys = useMemo(() => {
    const keep = new Set<string>();
    if (!shouldVirtualize) {
      for (const u of visibleTurnUnits) keep.add(u.entry.post.id);
      return keep;
    }
    const tailStart = Math.max(0, visibleTurnUnits.length - INITIAL_EAGER_TAIL);
    for (let i = tailStart; i < visibleTurnUnits.length; i += 1) {
      keep.add(visibleTurnUnits[i]!.entry.post.id);
    }
    if (visibleTurnUnits.length > 0 && visibleTurnUnits.length <= VIRTUALIZE_TURN_THRESHOLD) {
      keep.add(visibleTurnUnits[0]!.entry.post.id);
    }
    for (const u of visibleTurnUnits) {
      const { post, runs, holds } = u.entry;
      if (
        post.seq === pendingScrollSeq ||
        post.seq === flashingSeq ||
        post.seq === activeReplySeq ||
        selectedMainSeqSet.has(post.seq) ||
        holds.some((h) => h.status === 'pending') ||
        runs.some((r) => r.status === 'running')
      ) {
        keep.add(post.id);
      }
    }
    return keep;
  }, [activeReplySeq, flashingSeq, pendingScrollSeq, selectedMainSeqSet, shouldVirtualize, visibleTurnUnits]);

  const alwaysHydratedKeysRef = useRef(alwaysHydratedKeys);
  const visibleTurnCountRef = useRef(visibleTurnCount);

  useIsomorphicLayoutEffect(() => {
    streamDataRef.current = streamData;
    threadFocusSeqRef.current = threadFocusSeq;
    alwaysHydratedKeysRef.current = alwaysHydratedKeys;
    visibleTurnCountRef.current = visibleTurnCount;
  });

  const scheduleHydrationDrain = useCallback(() => {
    if (hydrationRafRef.current !== null || typeof window === 'undefined') return;
    const drain = () => {
      hydrationRafRef.current = null;
      const batch: string[] = [];
      for (const key of hydrationQueueRef.current) {
        batch.push(key);
        hydrationQueueRef.current.delete(key);
        if (batch.length >= HYDRATE_BATCH_PER_FRAME) break;
      }
      if (batch.length > 0) {
        captureScrollAnchor();
        startTransition(() => {
          setHydratedKeys((prev) => {
            let changed = false;
            for (const key of batch) if (!prev.has(key)) { changed = true; break; }
            if (!changed) return prev;
            const next = new Set(prev);
            for (const key of batch) next.add(key);
            return next;
          });
          setLoadingKeys((prev) => {
            if (prev.size === 0) return prev;
            let changed = false;
            for (const key of batch) if (prev.has(key)) { changed = true; break; }
            if (!changed) return prev;
            const next = new Set(prev);
            for (const key of batch) next.delete(key);
            return next;
          });
        });
      }
      if (hydrationQueueRef.current.size > 0) {
        hydrationRafRef.current = window.requestAnimationFrame(drain);
      }
    };
    hydrationRafRef.current = window.requestAnimationFrame(drain);
  }, [captureScrollAnchor]);

  const registerSlot = useCallback((postKey: string, el: HTMLElement | null) => {
    const prev = slotElementsRef.current.get(postKey);
    if (prev && prev !== el) {
      loadObserverRef.current?.unobserve(prev);
      evictObserverRef.current?.unobserve(prev);
    }
    if (el) {
      slotElementsRef.current.set(postKey, el);
      loadObserverRef.current?.observe(el);
      evictObserverRef.current?.observe(el);
    } else {
      slotElementsRef.current.delete(postKey);
      hydrationQueueRef.current.delete(postKey);
    }
  }, []);

  // Measure hydrated turns on eviction, when their placeholders first need a height.
  useEffect(() => {
    if (!CAN_OBSERVE_VIEWPORT || !shouldVirtualize) return undefined;
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;

    const loadObs = new IntersectionObserver(
      (entries) => {
        const entering: string[] = [];
        const leavingPending: string[] = [];
        for (const entry of entries) {
          const key = (entry.target as HTMLElement).dataset.lazyTurnKey;
          if (!key || slotElementsRef.current.get(key) !== entry.target) continue;
          if (entry.isIntersecting) {
            // Track eager posts too. They can lose their eager status while
            // still on screen when a newer page displaces the previous tail.
            hydrationQueueRef.current.add(key);
            if (!alwaysHydratedKeysRef.current.has(key)) entering.push(key);
          } else if (hydrationQueueRef.current.delete(key)) {
            leavingPending.push(key);
          }
        }
        if (entering.length > 0 || leavingPending.length > 0) {
          setLoadingKeys((prev) => {
            const next = new Set(prev);
            for (const k of entering) next.add(k);
            for (const k of leavingPending) next.delete(k);
            return next;
          });
        }
        if (hydrationQueueRef.current.size > 0) scheduleHydrationDrain();
      },
      { root: scroller, rootMargin: VIEWPORT_LOAD_MARGIN, threshold: 0 },
    );

    const evictObs = new IntersectionObserver(
      (entries) => {
        if (visibleTurnCountRef.current <= VIRTUALIZE_TURN_THRESHOLD) return;
        const toEvict: string[] = [];
        const heights = new Map<string, number>();
        for (const entry of entries) {
          if (entry.isIntersecting) continue;
          const el = entry.target as HTMLElement;
          const key = el.dataset.lazyTurnKey;
          if (!key || slotElementsRef.current.get(key) !== el || el.dataset.lazyState !== 'hydrated') continue;
          const h = el.offsetHeight;
          if (h > 0) heights.set(key, h);
          toEvict.push(key);
        }
        if (toEvict.length > 0) {
          captureScrollAnchor();
          startTransition(() => {
            if (heights.size) setMeasuredHeights((prev) => new Map([...prev, ...heights]));
            setHydratedKeys((prev) => {
              let changed = false;
              for (const k of toEvict) if (prev.has(k)) { changed = true; break; }
              if (!changed) return prev;
              const next = new Set(prev);
              for (const k of toEvict) next.delete(k);
              return next;
            });
          });
        }
      },
      { root: scroller, rootMargin: VIEWPORT_EVICT_MARGIN, threshold: 0 },
    );

    loadObserverRef.current = loadObs;
    evictObserverRef.current = evictObs;
    for (const el of slotElementsRef.current.values()) {
      loadObs.observe(el);
      evictObs.observe(el);
    }

    return () => {
      loadObs.disconnect();
      evictObs.disconnect();
      if (loadObserverRef.current === loadObs) loadObserverRef.current = null;
      if (evictObserverRef.current === evictObs) evictObserverRef.current = null;
    };
  }, [captureScrollAnchor, scheduleHydrationDrain, shouldVirtualize, thread.id]);

  // Anchor reading position when above-viewport turns hydrate or evict.
  useIsomorphicLayoutEffect(() => {
    const anchor = scrollAnchorRef.current;
    scrollAnchorRef.current = null;
    if (!anchor) return;
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    const el = slotElementsRef.current.get(anchor.key);
    if (!scroller || !el) return;
    const delta = (el.getBoundingClientRect().top - scroller.getBoundingClientRect().top) - anchor.topOffset;
    if (Math.abs(delta) >= 1) scroller.scrollTop += delta;
    lastScrollTopRef.current = scroller.scrollTop;
  }, [hydratedKeys, units]);

  // Keep the observer state bounded as whole windows leave the DOM.
  const slotKeys = useMemo(() => new Set(visibleTurnUnits.map((u) => u.entry.post.id)), [visibleTurnUnits]);
  if ([...hydratedKeys].some((k) => !slotKeys.has(k))) {
    setHydratedKeys(new Set([...hydratedKeys].filter((k) => slotKeys.has(k))));
  }
  if ([...loadingKeys].some((k) => !slotKeys.has(k))) {
    setLoadingKeys(new Set([...loadingKeys].filter((k) => slotKeys.has(k))));
  }
  if ([...measuredHeights.keys()].some((k) => !slotKeys.has(k))) {
    setMeasuredHeights(new Map([...measuredHeights].filter(([k]) => slotKeys.has(k))));
  }

  const fetchPage = useCallback(async (
    direction: 'earlier' | 'newer' | 'replace', folded: boolean, target?: number,
  ) => {
    const request = ++pageRequest.current;
    wasNearBottomRef.current = false;
    setPaging(true);
    setPageError(false);
    const result = await actions.loadThreadPage(thread.id, direction, folded, target);
    if (pageRequest.current !== request) return;
    setPaging(false);
    if (result.error || (target !== undefined && !result.loaded)) {
      setPageError(true);
      return;
    }
    if (direction === 'replace') {
      setIncludeFolded(folded);
      setReplyWindow({ ...LATEST_REPLIES });
      setPendingScrollSeq(target ?? null);
    } else if (result.loaded && windowEnd) {
      captureScrollAnchor(true);
      setPageMove({ direction, endSeq: windowEnd, previous: thread.postHistory });
    }
  }, [actions, captureScrollAnchor, windowEnd, thread.id, thread.postHistory]);

  const moveWindow = useCallback((direction: 'earlier' | 'newer') => {
    if (paging) return;
    if (direction === 'earlier' ? canLoadEarlier : detached && range.newer === 0) {
      void fetchPage(direction, includeFolded);
      return;
    }
    captureScrollAnchor(true);
    setReplyWindow((prev) => moveReplyWindow(streamData, prev, direction));
  }, [canLoadEarlier, captureScrollAnchor, detached, fetchPage, includeFolded, paging, range.newer, streamData]);

  const jumpLatest = () => {
    pageRequest.current++;
    setPageMove(null);
    setPaging(false);
    setPageError(false);
    if (thread.postHistory || paging) actions.returnToLatest(thread.id);
    scrollAnchorRef.current = null;
    jumpLatestRef.current = true;
    setPendingScrollSeq(null);
    setReplyWindow({ ...LATEST_REPLIES });
  };

  // Only move in the reader's scroll direction. Programmatic anchor corrections
  // update lastScrollTopRef synchronously and cannot trigger a second page.
  useIsomorphicLayoutEffect(() => {
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll');
    if (!scroller || isInChain) return;
    lastScrollTopRef.current = scroller.scrollTop;
    let timer: number | undefined;
    const onScroll = () => {
      // Freeze the end by sequence while reading history. Never replace an
      // explicit older window with the live tail during a scroll correction.
      const nearBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 120;
      wasNearBottomRef.current = !detached && nearBottom && range.newer === 0;
      if (range.newer === 0 && latestSeq) {
        setReplyWindow((prev) => {
          if (!nearBottom && prev.endSeq === undefined) return { ...prev, endSeq: latestSeq };
          if (nearBottom && prev.endSeq === latestSeq) return { size: prev.size };
          return prev;
        });
      }
      const delta = scroller.scrollTop - lastScrollTopRef.current;
      lastScrollTopRef.current = scroller.scrollTop;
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
      scroller.removeEventListener('scroll', onScroll);
      window.clearTimeout(timer);
    };
  }, [detached, isInChain, latestSeq, moveWindow, range.newer, range.start, range.end]);

  const jumpToPostInMain = useCallback((seq: number) => {
    if (!seq) return;
    const data = streamDataRef.current;
    if (!data.entryBySeq.has(seq)) seq = data.resolvedAgreementBySeq.get(seq) ?? seq;
    if (!data.entryBySeq.has(seq)) {
      if (backendConnected) void fetchPage('replace', includeFolded, seq);
      return;
    }
    scrollAnchorRef.current = null;
    setReplyWindow(windowAroundPost(data, seq));
    setPendingScrollSeq(seq);
    setFlashingSeq(seq);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    flashTimerRef.current = window.setTimeout(() => setFlashingSeq((cur) => (cur === seq ? null : cur)), 1600);
  }, [backendConnected, fetchPage, includeFolded]);

  useEffect(() => {
    if (!scrollTargetSeq || handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    if (thread.detailLoaded === false) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostInMain(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostInMain, thread.detailLoaded]);

  const requestedFocusRef = useRef<number | null>(null);
  useEffect(() => {
    if (!backendConnected || thread.detailLoaded === false || requestedFocusRef.current === threadFocusSeq) return;
    requestedFocusRef.current = threadFocusSeq;
    if (threadFocusSeq !== null && !streamData.entryBySeq.has(threadFocusSeq)) {
      jumpToPostInMain(threadFocusSeq);
    }
  }, [backendConnected, jumpToPostInMain, streamData, thread.detailLoaded, threadFocusSeq]);

  const popupChainEntries = useMemo(
    () => (threadFocusSeq !== null ? computeIsolatedChainEntries(streamData, threadFocusSeq) : []),
    [streamData, threadFocusSeq],
  );
  const isChainOpen = threadFocusSeq !== null && popupChainEntries.length > 0;
  const exitMainSelectMode = mainFuse.exitSelectMode;
  useEffect(() => {
    if (isChainOpen) {
      setMainContextMenu(null);
      exitMainSelectMode();
    }
  }, [isChainOpen, exitMainSelectMode]);

  useEffect(() => {
    if (isChainOpen || pendingScrollSeq === null) return;
    const el = turnRefs.current.get(pendingScrollSeq);
    if (!el) return;
    const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (scroller) {
      scroller.scrollTo({ top: Math.max(0, Math.round(getOffsetTopWithinScroller(el, scroller) - Math.max(24, (scroller.clientHeight - el.offsetHeight) * 0.3))), behavior: 'auto' });
    } else if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ behavior: 'auto', block: 'center' });
    if (scroller) lastScrollTopRef.current = scroller.scrollTop;
    savedMainScrollRef.current = null;
    setPendingScrollSeq(null);
  }, [isChainOpen, pendingScrollSeq, scrollContainerRef, units, timelineFilter]);

  useIsomorphicLayoutEffect(() => {
    const wasOpen = prevChainOpenRef.current;
    prevChainOpenRef.current = isChainOpen;
    const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (!scroller) return;
    if (isChainOpen && threadFocusSeq !== null) {
      setReturningFromChain(false);
      const targetEl = popupTurnRefs.current.get(threadFocusSeq);
      if (targetEl) {
        const headerH = timelineWrapRef.current?.querySelector<HTMLElement>('.cb-activity-bar')?.offsetHeight ?? 48;
        const usableH = Math.max(140, scroller.clientHeight - headerH - 88);
        const targetTop = getOffsetTopWithinScroller(targetEl, scroller);
        const top = targetEl.offsetHeight <= usableH * 0.85
          ? targetTop - headerH - (usableH - targetEl.offsetHeight) / 2
          : targetTop - headerH - 24;
        scroller.scrollTo({ top: Math.max(0, Math.round(top)), behavior: 'instant' });
      }
    } else if (wasOpen && !isChainOpen) {
      setReturningFromChain(true);
      if (pendingScrollSeq === null && savedMainScrollRef.current !== null) {
        scroller.scrollTo({ top: savedMainScrollRef.current, behavior: 'instant' });
        savedMainScrollRef.current = null;
      }
    }
  }, [isChainOpen, pendingScrollSeq, popupChainEntries.length, scrollContainerRef, threadFocusSeq]);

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
    (post: ThreadPostItem, displayBody: string, explicitText?: string, closeChain = false) => {
      if (!canTalk) return;
      let selectedText = (explicitText ?? '').trim();
      if (!selectedText && typeof window.getSelection === 'function') {
        const sel = window.getSelection();
        if (sel && sel.rangeCount > 0 && !sel.isCollapsed) {
          const bodyEl = (closeChain ? popupTurnRefs.current : turnRefs.current).get(post.seq)?.querySelector('.dl-turn-prose');
          if (bodyEl && sel.anchorNode && sel.focusNode && bodyEl.contains(sel.anchorNode) && bodyEl.contains(sel.focusNode)) selectedText = sel.toString().trim();
        }
      }
      const rawBase = (displayBody || post.body).trim();
      const sourceText = prettifyComposerText(selectedText || (rawBase.length <= 200 && !rawBase.includes('```') ? rawBase : extractPlainSnippet(rawBase, 160)));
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
      displayBody: string,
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
        items.push(
          menuAction(
            'reply',
            t('reply'),
            () => actions.setReplyTarget(thread.id, { seq: post.seq, author: post.author }),
            Reply,
            { hasDivider: true },
          ),
          menuAction(
            'quote',
            t('quoteReply'),
            () => commitQuote(post, displayBody, undefined, isChain),
            Quotes,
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
                const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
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
    [actions, canTalk, commitQuote, jumpToPostInMain, mainFuse, scrollContainerRef, t, thread.id],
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
          const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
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
      quote: (post: ThreadPostItem, displayBody: string, closeChain: boolean) => commitQuote(post, displayBody, undefined, closeChain),
      contextMenu: openContextMenuForPost,
      selectClick: (seq: number, e: ReactMouseEvent<HTMLElement>) => mainFuse.handleTurnClick(seq, e),
      toggleSelectSeq: (seq: number, shiftKey: boolean) => mainFuse.toggleSeq(seq, { shiftKey }),
      fuseChainFromPost,
    };
    return {
      main: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) turnRefs.current.set(seq, el); else turnRefs.current.delete(seq); } },
      chain: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) popupTurnRefs.current.set(seq, el); else popupTurnRefs.current.delete(seq); } },
    };
  }, [actions, canTalk, commitQuote, fuseChainFromPost, jumpToPostInMain, mainFuse, openContextMenuForPost, scrollContainerRef, thread.id]);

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
            {canTalk && streamData.posts.length >= 2 && (
              <Button
                kind={mainFuse.selectMode ? 'tertiary' : 'ghost'}
                size="sm"
                renderIcon={ListChecked}
                aria-pressed={mainFuse.selectMode}
                data-testid="enter-fuse-select-btn"
                onClick={() => (mainFuse.selectMode ? mainFuse.exitSelectMode() : mainFuse.enterSelectMode())}
              >
                {t('fuseSelectModeBtn')}
              </Button>
            )}
            <Button
              kind={includeFolded ? 'tertiary' : 'ghost'}
              size="sm"
              disabled={paging}
              aria-pressed={includeFolded}
              data-testid="toggle-include-folded"
              onClick={() => {
                const next = !includeFolded;
                if (backendConnected) void fetchPage('replace', next, detached || range.newer ? windowEnd : undefined);
                else setIncludeFolded(next);
              }}
            >
              {t('fuseIncludeFoldedLabel')}
            </Button>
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
          popupChainEntries={popupChainEntries}
          streamData={streamData}
          activeFuseDrafts={activeFuseDrafts}
          baseHandlers={sharedTurnHandlers.chain}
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

          <div
            key="main-stream"
            ref={mainStreamRef}
            className={`dl-stream${mainFuse.selectMode ? ' is-fuse-select-mode' : ''}`}
            onPointerDown={mainFuse.selectMode ? mainFuse.handleStreamPointerDown : undefined}
          >
            {timelineFilter === 'all' && streamData.leadingEvents.length > 0 && (
              <div className="cb-activity-stack">{streamData.leadingEvents.map((ev) => <EventRow key={ev.id} item={ev} />)}</div>
            )}

            {pageError && (
              <InlineNotification kind="error" lowContrast title={t('historyLoadError')} onCloseButtonClick={() => setPageError(false)} />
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
              const turnNode = (
                <TimelineTurn
                  key={unit.key} mode="main" threadId={thread.id} localSite={localSite} entry={turnContent(entry, hasDownstream)} referenceRows={referenceRows}
                  timelineFilter={timelineFilter} canTalk={canTalk} turnClass={turnClass} isSameSpeaker={isSameSpeakerContinuation}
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

              if (!shouldVirtualize) return turnNode;

              const isHydrated = alwaysHydratedKeys.has(post.id) || hydratedKeys.has(post.id);
              const isLoading = !isHydrated && loadingKeys.has(post.id);
              const estimatedHeight =
                measuredHeights.get(post.id) ??
                estimateTurnHeight(entry, isRef, isSameSpeakerContinuation, estimatedCharsPerLine, hasStaticActionRow);

              return (
                <ViewportTurnSlot
                  key={unit.key}
                  postKey={post.id}
                  seq={post.seq}
                  turnClass={turnClass}
                  isSameSpeaker={isSameSpeakerContinuation}
                  hydrated={isHydrated}
                  loading={isLoading}
                  estimatedHeight={estimatedHeight}
                  registerSlot={registerSlot}
                >
                  {turnNode}
                </ViewportTurnSlot>
              );
            })}

            {detached && range.newer === 0 && (
              <div ref={newerRef} className="dl-collapsed-break">
                <Button kind="ghost" size="sm" data-testid="load-newer-posts-btn" disabled={paging}
                  onClick={() => moveWindow('newer')}>{t('loadNewerPostsBtn')}</Button>
              </div>
            )}
            {(detached || range.newer > 0) && (
              <div className="dl-jump-latest" aria-live="polite">
                <Button kind="primary" size="sm" onClick={jumpLatest} data-testid="jump-latest">
                  {detached ? t('jumpLatest') : t('jumpLatestCount', { count: range.newer })}
                </Button>
              </div>
            )}

            {(streamData.orphanHolds.length > 0 || streamData.orphanSpawnRequests.length > 0) && (
              <div className="cb-activity-stack">
                {streamData.orphanHolds.map((hold) => <ExecutionGateHoldCard key={hold.id} hold={hold} canDecide variant="thread" />)}
                {streamData.orphanSpawnRequests.map((req) => <AgentSpawnRequestCard key={req.id} request={req} canDecide variant="thread" />)}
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
                          <IdentityBadge address={sub.author} />
                          <span className="cb-run-meta">{sub.body || sub.kind}</span>
                        </div>
                        {sub.error && <span className="cb-run-meta">{sub.error}</span>}
                      </div>
                    </Tile>
                  </Layer>
                ))}
              </div>
            )}
            {timelineFilter === 'all' && streamData.orphanRuns.length > 0 && (
              <div className="cb-activity-stack">{streamData.orphanRuns.map((run) => <RunActivityItem key={run.id} run={run} threadId={thread.id} canTalk={canTalk} variant="tile" />)}</div>
            )}
          </div>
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
              commitQuote(entry.post, entry.extracted.displayBody, selectionQuote.text, isChainOpen);
            }}
          >
            {pendingQuotes.length > 0 ? t('addQuoteSelectionNext', { index: pendingQuotes.length + 1, seq: selectionQuote.seq }) : t('quoteSelection')}
          </Button>
        </div>
      )}
    </div>
  );
}

function ReplyChain({
  thread, threadFocusSeq, localSite, timelineFilter, canTalk, popupChainEntries,
  streamData, activeFuseDrafts, baseHandlers, onLocate,
}: {
  thread: Thread;
  threadFocusSeq: number;
  localSite: string | null;
  timelineFilter: TimelineFilter;
  canTalk: boolean;
  popupChainEntries: StreamPostEntry[];
  streamData: ThreadStreamData;
  activeFuseDrafts: ThreadFuseDraft[];
  baseHandlers: TimelineTurnHandlers;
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
      displayBody: string,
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
          menuAction(
            'quote',
            t('quoteReply'),
            () => baseHandlers.quote(post, displayBody, true),
            Quotes,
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
    [actions, baseHandlers, canTalk, chainFuse, streamData, t, thread.id],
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
              threadId={thread.id}
              localSite={localSite}
              entry={turnContent(entry, false)}
              referenceRows={popupQuoteRows}
              timelineFilter={timelineFilter}
              canTalk={canTalk}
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
