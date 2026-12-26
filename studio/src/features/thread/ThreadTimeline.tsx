import {
  memo, startTransition, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type MouseEvent as ReactMouseEvent, type ReactNode,
} from 'react';
import {
  Button, InlineLoading, InlineNotification, Layer, Tag, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTabs } from '../../components/FastCarbon';
import { matchesThreadIdentity } from '../../types/models';
import {
  Branch, Checkmark, ChevronDown, ChevronRight, Close, Code, Download,
  Image as ImageIcon, Launch, Layers, Quotes, Reply, StopFilled,
} from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { useSafeTimeout } from '../../lib/useTimers';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { extractEmbeddedBlobShas, parseChobitsBlobUri, resolveBlobHttpUrl } from '../../lib/blobUri';
import {
  formatVisibleAddress, formatVisibleName, prettifyComposerText, prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { InlineMentionText } from '../../lib/inlineMention';
import { MarkdownBody } from '../../lib/markdownRenderer';
import { formatEventDuration, resolveEventStatus, RUN_STATUS_INDICATOR, summarizeRunActivity } from '../../lib/runStatus';
import {
  DEFAULT_VISIBLE_TAIL_TURNS, REVEAL_MORE_STEP, buildStreamUnits, buildThreadStreamData,
  computeIsolatedChainEntries, extractPlainSnippet, formatStructuredQuoteBlock,
  isValidFuseReplyChain,
  type PostReferenceRow, type StreamPostEntry,
} from '../../lib/threadStream';
import type {
  ComposerQuoteItem, Thread, ThreadEventItem, ThreadPostItem, ThreadRunItem, TimelineFilter,
} from '../../types/models';
import { FuseReviewModal } from './FuseReviewModal';
import { AgentSpawnRequestCard } from './AgentSpawnRequestCard';
import { ExecutionGateHoldCard } from './ExecutionGateHoldCard';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-tabs.scss';
import './thread.scss';

export interface ThreadTimelineProps { thread: Thread; }

interface PendingSelectionQuote { seq: number; text: string; top: number; left: number; }
interface TimelineTurnHandlers {
  registerRef: (seq: number, el: HTMLElement | null) => void;
  openChain: (seq: number) => void;
  focusSeq: (seq: number) => void;
  locateInMain: (seq: number) => void;
  reply: (post: ThreadPostItem, closeChain: boolean) => void;
  quote: (post: ThreadPostItem, displayBody: string, closeChain: boolean) => void;
}

const EMPTY_QUOTES: ComposerQuoteItem[] = [];
const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;
const INITIAL_EAGER_TAIL = 6;
const VIRTUALIZE_TURN_THRESHOLD = 14;
const HYDRATE_BATCH_PER_FRAME = 4;
const VIEWPORT_LOAD_MARGIN = '420px 0px 420px 0px';
const VIEWPORT_EVICT_MARGIN = '1800px 0px 1800px 0px';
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
  useEffect(() => {
    if (!hydrated && !wasEverLazy) setWasEverLazy(true);
  }, [hydrated, wasEverLazy]);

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

const PostAttachments = memo(function PostAttachments({ post, displayBody, threadId }: { post: ThreadPostItem; displayBody: string; threadId: string }) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  if (post.attachments.length === 0) return null;

  const embeddedShas = extractEmbeddedBlobShas(displayBody);
  const unembeddedImages = post.attachments
    .map((att) => {
      if (att.kind !== 'image') return null;
      const parsed = parseChobitsBlobUri(att.uri);
      const blobUrl = resolveBlobHttpUrl(att.uri);
      return parsed && blobUrl && !embeddedShas.has(parsed.sha256) ? { att, blobUrl } : null;
    })
    .filter((x): x is { att: (typeof post.attachments)[number]; blobUrl: string } => x !== null);

  return (
    <div className="dl-atts">
      {unembeddedImages.length > 0 && (
        <div className="cb-image-gallery">
          {unembeddedImages.map(({ att, blobUrl }) => (
            <a key={`img-${att.uri}`} href={blobUrl} target="_blank" rel="noreferrer" className="cb-image-card" title={att.name}>
              <img src={blobUrl} alt={att.name} className="cb-image-thumb" loading="lazy" />
            </a>
          ))}
        </div>
      )}
      <div className="cb-att-list">
        {post.attachments.map((att) => {
          const blobUrl = resolveBlobHttpUrl(att.uri) ?? (att.sha256 ? `/fed/v1/blobs/${att.sha256}` : null);
          const isSnapshot = Boolean(att.format || att.fileCount !== undefined || att.baseCommit);
          const label = (
            <>
              <span className="cb-att-name">{att.path}</span>
              <span className="cb-att-size">{att.size}</span>
              {att.format && <Tag size="sm" type="cool-gray">{att.format}</Tag>}
              {typeof att.fileCount === 'number' && <Tag size="sm" type="gray">{t('snapshotFileCountLabel', { count: att.fileCount })}</Tag>}
              {att.baseCommit && <Tag size="sm" type="teal">{t('snapshotBaseCommitLabel', { commit: att.baseCommit.slice(0, 7) })}</Tag>}
            </>
          );
          if (att.isText) {
            return (
              <span key={att.uri} className="cb-inline-flex">
                <button type="button" className="gl-att-chip" title={t('openAttachmentTitle', { path: att.path })} onClick={() => actions.openAttachmentInEditor(threadId, att.path)}>
                  <Code size={14} aria-hidden="true" />{label}
                </button>
                {blobUrl && (
                  <a
                    href={blobUrl}
                    target="_blank"
                    rel="noreferrer"
                    download={att.name}
                    className="gl-att-chip"
                    title={`${t('attachmentDownloadLabel')}: ${att.name}`}
                    aria-label={`${t('attachmentDownloadLabel')} ${att.name}`}
                    data-blob-download={att.sha256 ?? blobUrl}
                  >
                    <Download size={14} aria-hidden="true" />
                  </a>
                )}
              </span>
            );
          }
          if (blobUrl) {
            return (
              <a
                key={att.uri}
                href={blobUrl}
                target="_blank"
                rel="noreferrer"
                download={att.kind === 'image' ? undefined : att.name}
                className="gl-att-chip"
                title={isSnapshot ? `${att.name} (${att.format ?? 'archive'})` : att.name}
                data-blob-download={att.sha256 ?? blobUrl}
              >
                {att.kind === 'image' ? <ImageIcon size={14} aria-hidden="true" /> : <Download size={14} aria-hidden="true" />}{label}
              </a>
            );
          }
          return <span key={att.uri} className="gl-att-chip">{label}</span>;
        })}
      </div>
    </div>
  );
});

interface TimelineTurnProps {
  mode: 'main' | 'chain';
  threadId: string;
  entry: StreamPostEntry;
  referenceRows: readonly PostReferenceRow[];
  timelineFilter: TimelineFilter;
  canTalk: boolean;
  turnClass: string;
  isSameSpeaker: boolean;
  isAdjacentReply: boolean;
  showDownstreamRefs: boolean;
  chainCount: number;
  omittedCount: number;
  handlers: TimelineTurnHandlers;
}

const TimelineTurn = memo(
  function TimelineTurn({
    mode, threadId, entry, referenceRows, timelineFilter, canTalk, turnClass,
    isSameSpeaker, isAdjacentReply, showDownstreamRefs, chainCount, omittedCount, handlers,
  }: TimelineTurnProps) {
    const actions = useStudioActions();
    const t = useSliceT(THREAD_MESSAGES);
    const { post, extracted, runs, events, holds, spawnRequests, nonAdjacentChildSeqs, foldedPosts } = entry;
    const isChain = mode === 'chain';
    const [foldedOpen, setFoldedOpen] = useState(false);

    const handleDoubleClick = (e: ReactMouseEvent<HTMLElement>) => {
      if (!canTalk || (e.target as HTMLElement | null)?.closest('button, a, input, textarea, pre, code')) return;
      const sel = typeof window !== 'undefined' && typeof window.getSelection === 'function' ? window.getSelection() : null;
      if (sel && !sel.isCollapsed && sel.toString().trim()) return;
      handlers.reply(post, isChain);
    };

    const activeRuns = timelineFilter === 'conversation' ? runs.filter((r) => r.status === 'running') : [];
    const hasSubItems = holds.length > 0 || spawnRequests.length > 0 || activeRuns.length > 0 || (timelineFilter === 'all' && (runs.length > 0 || events.length > 0));

    const article = (
      <article id={isChain ? undefined : `note-${post.id}`} ref={(el) => handlers.registerRef(post.seq, el)} data-post-seq={post.seq} data-devtools-post-seq={post.seq} className={turnClass} onDoubleClick={handleDoubleClick}>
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

        {(isChain || canTalk || chainCount > 1) && (
          <div className="dl-actions">
            {isChain ? (
              <IconButton kind="ghost" size="sm" label={t('popupLocateInMain')} onClick={() => handlers.locateInMain(post.seq)}><Launch size={16} /></IconButton>
            ) : chainCount > 1 && (
              <Button kind="ghost" size="sm" renderIcon={Branch} onClick={() => handlers.openChain(post.seq)} title={`${t('viewChain')} (${chainCount})`}>{chainCount}</Button>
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
                            onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}

            <PostAttachments post={post} displayBody={extracted.displayBody} threadId={threadId} />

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
    prev.mode === next.mode && prev.threadId === next.threadId && prev.entry.post === next.entry.post &&
    prev.entry.extracted.displayBody === next.entry.extracted.displayBody && prev.timelineFilter === next.timelineFilter &&
    prev.canTalk === next.canTalk && prev.turnClass === next.turnClass && prev.isSameSpeaker === next.isSameSpeaker &&
    prev.isAdjacentReply === next.isAdjacentReply && prev.showDownstreamRefs === next.showDownstreamRefs &&
    prev.chainCount === next.chainCount && prev.omittedCount === next.omittedCount && prev.handlers === next.handlers &&
    arrayShallowEqual(prev.entry.runs, next.entry.runs) && arrayShallowEqual(prev.entry.events, next.entry.events) &&
    arrayShallowEqual(prev.entry.holds, next.entry.holds) && arrayShallowEqual(prev.entry.spawnRequests, next.entry.spawnRequests) && arrayShallowEqual(prev.entry.nonAdjacentChildSeqs, next.entry.nonAdjacentChildSeqs) &&
    arrayShallowEqual(prev.entry.foldedPosts, next.entry.foldedPosts) &&
    refRowsEqual(prev.referenceRows, next.referenceRows),
);

export const ThreadTimeline = memo(function ThreadTimeline({ thread }: ThreadTimelineProps) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const { viewer, timelineFilter, executionHolds, spawnRequests, activeReplySeq, pendingQuotes, scrollTargetSeq, threadFocusSeq, canTalk } =
    useStudioSelector(
      (s) => ({
        viewer: s.viewer, timelineFilter: s.timelineFilter, executionHolds: s.executionHolds, spawnRequests: s.spawnRequests,
        activeReplySeq: s.replyTargetByThread[thread.id]?.seq ?? null,
        pendingQuotes: s.composerQuotesByThread[thread.id] ?? EMPTY_QUOTES,
        scrollTargetSeq: s.scrollTargetSeq, threadFocusSeq: s.threadFocusSeq,
        canTalk: s.getThreadAccess(thread).canTalk,
      }),
      shallowEqual,
    );

  const timelineWrapRef = useRef<HTMLDivElement | null>(null);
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
  const measuredHeightsRef = useRef<Map<string, number>>(new Map());
  const loadObserverRef = useRef<IntersectionObserver | null>(null);
  const evictObserverRef = useRef<IntersectionObserver | null>(null);
  const resizeObserverRef = useRef<ResizeObserver | null>(null);
  const hydrationQueueRef = useRef<Set<string>>(new Set());
  const hydrationRafRef = useRef<number | null>(null);
  const foldSentinelRef = useRef<HTMLDivElement | null>(null);
  const userScrolledUpRef = useRef(false);
  const lastScrollTopRef = useRef(0);
  const preRevealScrollHeightRef = useRef<number | null>(null);
  const scrollAnchorRef = useRef<{ key: string; topOffset: number } | null>(null);
  const wasNearBottomRef = useRef(false);
  const prevPostsCountRef = useRef(0);
  const [streamWidthBucket, setStreamWidthBucket] = useState(640);

  const [tailKeepCount, setTailKeepCount] = useState(DEFAULT_VISIBLE_TAIL_TURNS);
  const [expandAll, setExpandAll] = useState(false);
  const [pinnedSeqs, setPinnedSeqs] = useState<number[]>([]);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);
  const [returningFromChain, setReturningFromChain] = useState(false);
  const [hydratedKeys, setHydratedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [loadingKeys, setLoadingKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [autoRevealingFold, setAutoRevealingFold] = useState(false);
  const [fuseModalOpen, setFuseModalOpen] = useState(false);
  const [activeFuseDraftId, setActiveFuseDraftId] = useState<string | null>(null);
  const [fuseBusy, setFuseBusy] = useState(false);
  const [fuseError, setFuseError] = useState<string | null>(null);
  const [includeFolded, setIncludeFolded] = useState(false);
  const [selectedFuseSeqs, setSelectedFuseSeqs] = useState<number[]>([]);

  const threadHolds = useMemo(() => executionHolds.filter((h) => matchesThreadIdentity(thread, h)), [executionHolds, thread]);
  const threadSpawnRequests = useMemo(() => spawnRequests.filter((r) => matchesThreadIdentity(thread, r)), [spawnRequests, thread]);
  const pendingHolds = useMemo(() => threadHolds.filter((h) => h.status === 'pending'), [threadHolds]);
  const streamData = useMemo(
    () => buildThreadStreamData(thread, threadHolds, threadSpawnRequests, { includeFolded }),
    [thread, threadHolds, threadSpawnRequests, includeFolded],
  );
  const pinnedSeqSet = useMemo(() => new Set<number>(pinnedSeqs), [pinnedSeqs]);

  const streamDataRef = useRef(streamData);
  const threadFocusSeqRef = useRef(threadFocusSeq);

  const units = useMemo(
    () => buildStreamUnits(streamData, { viewer, tailKeepCount, expandAll, pinnedSeqs: pinnedSeqSet, includeAllActivity: timelineFilter === 'all', coalesceSameSpeaker: true }),
    [expandAll, pinnedSeqSet, streamData, tailKeepCount, timelineFilter, viewer],
  );

  const postsCount = streamData.entries.length;
  const hasFoldedUnits = useMemo(() => units.some((u) => u.kind === 'fold'), [units]);
  const canFoldBack = !hasFoldedUnits && postsCount > DEFAULT_VISIBLE_TAIL_TURNS + 2 && (expandAll || tailKeepCount > DEFAULT_VISIBLE_TAIL_TURNS || pinnedSeqs.length > 0);

  useEffect(() => {
    setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS);
    setExpandAll(false);
    setPinnedSeqs([]);
    setSelectionQuote(null);
    setReturningFromChain(false);
    setHydratedKeys(new Set());
    setLoadingKeys(new Set());
    setAutoRevealingFold(false);
    setFuseError(null);
    savedMainScrollRef.current = null;
    measuredHeightsRef.current.clear();
    hydrationQueueRef.current.clear();
    userScrolledUpRef.current = false;
    preRevealScrollHeightRef.current = null;
    scrollAnchorRef.current = null;
    wasNearBottomRef.current = false;
    prevPostsCountRef.current = 0;
  }, [thread.id]);

  // Track whether the reader is pinned near the bottom so newly appended posts stay visible
  // above the docked composer instead of landing out of view beneath it.
  useEffect(() => {
    const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (!scroller) return undefined;
    const syncNearBottom = () => {
      const dist = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
      wasNearBottomRef.current = dist <= 120;
    };
    syncNearBottom();
    scroller.addEventListener('scroll', syncNearBottom, { passive: true });
    return () => scroller.removeEventListener('scroll', syncNearBottom);
  }, [scrollContainerRef, thread.id]);

  useIsomorphicLayoutEffect(() => {
    const prev = prevPostsCountRef.current;
    prevPostsCountRef.current = postsCount;
    if (prev > 0 && postsCount > prev && wasNearBottomRef.current && threadFocusSeqRef.current === null) {
      const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
      if (scroller) {
        scroller.scrollTop = scroller.scrollHeight;
      }
    }
  }, [postsCount, scrollContainerRef]);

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

  const captureScrollAnchor = useCallback(() => {
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (!scroller || scroller.scrollTop <= 0) {
      scrollAnchorRef.current = null;
      return;
    }
    const scrollerTop = scroller.getBoundingClientRect().top;
    let bestKey: string | null = null;
    let bestTopOffset = Number.POSITIVE_INFINITY;
    for (const [key, el] of slotElementsRef.current) {
      if (el.dataset.lazyState !== 'hydrated') continue;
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
        pinnedSeqSet.has(post.seq) ||
        holds.some((h) => h.status === 'pending') ||
        runs.some((r) => r.status === 'running')
      ) {
        keep.add(post.id);
      }
    }
    return keep;
  }, [activeReplySeq, flashingSeq, pendingScrollSeq, pinnedSeqSet, shouldVirtualize, visibleTurnUnits]);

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
      resizeObserverRef.current?.unobserve(prev);
    }
    if (el) {
      slotElementsRef.current.set(postKey, el);
      loadObserverRef.current?.observe(el);
      evictObserverRef.current?.observe(el);
      if (el.dataset.lazyState === 'hydrated') resizeObserverRef.current?.observe(el);
    } else {
      slotElementsRef.current.delete(postKey);
    }
  }, []);

  // Single shared IntersectionObserver pair + shared ResizeObserver for the viewport slice window
  useEffect(() => {
    if (!CAN_OBSERVE_VIEWPORT || !shouldVirtualize) return undefined;
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;

    const resizeObs = typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver((entries) => {
          for (const entry of entries) {
            const el = entry.target as HTMLElement;
            if (el.dataset.lazyState !== 'hydrated') continue;
            const key = el.dataset.lazyTurnKey;
            if (!key) continue;
            const nextH = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect.height;
            if (nextH > 0) measuredHeightsRef.current.set(key, Math.round(nextH));
          }
        })
      : null;

    const loadObs = new IntersectionObserver(
      (entries) => {
        const entering: string[] = [];
        const leavingPending: string[] = [];
        for (const entry of entries) {
          const key = (entry.target as HTMLElement).dataset.lazyTurnKey;
          if (!key) continue;
          if (entry.isIntersecting) {
            if (!alwaysHydratedKeysRef.current.has(key)) {
              hydrationQueueRef.current.add(key);
              entering.push(key);
            }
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
        for (const entry of entries) {
          if (entry.isIntersecting) continue;
          const el = entry.target as HTMLElement;
          const key = el.dataset.lazyTurnKey;
          if (!key || alwaysHydratedKeysRef.current.has(key)) continue;
          const h = el.offsetHeight;
          if (h > 0) measuredHeightsRef.current.set(key, h);
          toEvict.push(key);
        }
        if (toEvict.length > 0) {
          captureScrollAnchor();
          startTransition(() => {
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
    resizeObserverRef.current = resizeObs;
    for (const el of slotElementsRef.current.values()) {
      loadObs.observe(el);
      evictObs.observe(el);
      if (el.dataset.lazyState === 'hydrated') resizeObs?.observe(el);
    }

    return () => {
      loadObs.disconnect();
      evictObs.disconnect();
      resizeObs?.disconnect();
      if (loadObserverRef.current === loadObs) loadObserverRef.current = null;
      if (evictObserverRef.current === evictObs) evictObserverRef.current = null;
      if (resizeObserverRef.current === resizeObs) resizeObserverRef.current = null;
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
  }, [hydratedKeys]);

  // Keep shared ResizeObserver synced with newly hydrated slots.
  useEffect(() => {
    const resizeObs = resizeObserverRef.current;
    if (!resizeObs || !shouldVirtualize) return;
    for (const el of slotElementsRef.current.values()) {
      if (el.dataset.lazyState === 'hydrated') resizeObs.observe(el);
      else resizeObs.unobserve(el);
    }
  }, [alwaysHydratedKeys, hydratedKeys, shouldVirtualize]);

  // Preserve reading position when earlier folded turns are prepended
  useIsomorphicLayoutEffect(() => {
    if (preRevealScrollHeightRef.current === null) return;
    const prevHeight = preRevealScrollHeightRef.current;
    preRevealScrollHeightRef.current = null;
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (scroller) {
      const delta = scroller.scrollHeight - prevHeight;
      if (delta > 0) scroller.scrollTop += delta;
    }
    setAutoRevealingFold(false);
  }, [tailKeepCount, expandAll]);

  const revealMoreEarlier = useCallback((mode: 'step' | 'all') => {
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (scroller) preRevealScrollHeightRef.current = scroller.scrollHeight;
    if (mode === 'all') setExpandAll(true);
    else setTailKeepCount((cur) => cur + REVEAL_MORE_STEP);
  }, []);

  // Auto-reveal earlier folded replies when the user actively scrolls upward into the fold sentinel
  useEffect(() => {
    if (!CAN_OBSERVE_VIEWPORT || !hasFoldedUnits) return undefined;
    const scroller = timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    const sentinel = foldSentinelRef.current;
    if (!scroller || !sentinel) return undefined;

    lastScrollTopRef.current = scroller.scrollTop;
    const onScroll = () => {
      const cur = scroller.scrollTop;
      if (cur < lastScrollTopRef.current - 8) userScrolledUpRef.current = true;
      lastScrollTopRef.current = cur;
    };
    scroller.addEventListener('scroll', onScroll, { passive: true });

    let revealTimer: number | null = null;
    const obs = new IntersectionObserver(
      (entries) => {
        if (!userScrolledUpRef.current || !entries.some((e) => e.isIntersecting)) return;
        setAutoRevealingFold(true);
        if (revealTimer !== null) window.clearTimeout(revealTimer);
        revealTimer = window.setTimeout(() => {
          revealTimer = null;
          revealMoreEarlier('step');
        }, 90);
      },
      { root: scroller, rootMargin: '160px 0px 0px 0px', threshold: 0 },
    );
    obs.observe(sentinel);
    return () => {
      scroller.removeEventListener('scroll', onScroll);
      obs.disconnect();
      if (revealTimer !== null) window.clearTimeout(revealTimer);
    };
  }, [hasFoldedUnits, revealMoreEarlier, tailKeepCount, thread.id]);

  const jumpToPostInMain = useCallback((seq: number) => {
    if (!seq) return;
    setPinnedSeqs((prev) => (prev.includes(seq) ? prev : [...prev, seq]));
    setPendingScrollSeq(seq);
    setFlashingSeq(seq);
    if (flashTimerRef.current !== null) window.clearTimeout(flashTimerRef.current);
    flashTimerRef.current = window.setTimeout(() => setFlashingSeq((cur) => (cur === seq ? null : cur)), 1600);
  }, []);

  useEffect(() => {
    if (!scrollTargetSeq || handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostInMain(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostInMain]);

  const popupChainEntries = useMemo(
    () => (threadFocusSeq !== null ? computeIsolatedChainEntries(streamData, threadFocusSeq) : []),
    [streamData, threadFocusSeq],
  );
  const isChainOpen = threadFocusSeq !== null && popupChainEntries.length > 0;

  useEffect(() => {
    if (isChainOpen || pendingScrollSeq === null) return;
    const el = turnRefs.current.get(pendingScrollSeq);
    if (!el) return;
    const scroller = scrollContainerRef.current ?? timelineWrapRef.current?.closest<HTMLElement>('.gl-scroll') ?? null;
    if (scroller) {
      scroller.scrollTo({ top: Math.max(0, Math.round(getOffsetTopWithinScroller(el, scroller) - Math.max(24, (scroller.clientHeight - el.offsetHeight) * 0.3))), behavior: 'auto' });
    } else if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ behavior: 'auto', block: 'center' });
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
        scroller.scrollTop = Math.max(0, Math.round(targetEl.offsetHeight <= usableH * 0.85 ? targetTop - headerH - (usableH - targetEl.offsetHeight) / 2 : targetTop - headerH - 24));
      }
    } else if (wasOpen && !isChainOpen) {
      setReturningFromChain(true);
      if (pendingScrollSeq === null && savedMainScrollRef.current !== null) {
        scroller.scrollTop = savedMainScrollRef.current;
        savedMainScrollRef.current = null;
      }
    }
  }, [isChainOpen, pendingScrollSeq, popupChainEntries.length, scrollContainerRef, threadFocusSeq]);

  useEffect(() => {
    if (!canTalk) { setSelectionQuote(null); return; }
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
  }, [canTalk, selectionTimers]);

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

  const sharedTurnHandlers = useMemo(() => {
    const common = {
      openChain: (seq: number) => {
        if (!seq || !streamDataRef.current.entryBySeq.has(seq)) return;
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
    };
    return {
      main: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) turnRefs.current.set(seq, el); else turnRefs.current.delete(seq); } },
      chain: { ...common, registerRef: (seq: number, el: HTMLElement | null) => { if (el) popupTurnRefs.current.set(seq, el); else popupTurnRefs.current.delete(seq); } },
    };
  }, [actions, canTalk, commitQuote, jumpToPostInMain, scrollContainerRef, thread.id]);

  const chainFirstSeq = isChainOpen ? popupChainEntries[0]!.post.seq : 0;
  const chainTipSeq = isChainOpen ? popupChainEntries[popupChainEntries.length - 1]!.post.seq : 0;
  const chainParticipants = useMemo(() => (isChainOpen ? Array.from(new Set(popupChainEntries.map((e) => e.post.author))) : []), [isChainOpen, popupChainEntries]);
  const pendingQuoteSeqs = useMemo(() => new Set(pendingQuotes.map((q) => q.seq)), [pendingQuotes]);
  const firstEntrySeq = streamData.entries[0]?.post.seq ?? 1;
  const activeFuseDrafts = useMemo(
    () => (thread.fuseDrafts ?? []).filter((d) => d.status === 'drafting' || d.status === 'reviewing'),
    [thread.fuseDrafts],
  );
  const activeFuseDraft = useMemo(
    () => activeFuseDrafts.find((d) => d.id === activeFuseDraftId) ?? activeFuseDrafts[0] ?? null,
    [activeFuseDraftId, activeFuseDrafts],
  );

  const handleFuseChain = useCallback(async () => {
    if (!canTalk || fuseBusy || popupChainEntries.length < 2) return;
    const candidateSeqs = selectedFuseSeqs.length > 0
      ? selectedFuseSeqs
      : popupChainEntries.filter((e) => e.post.fusedIntoSeq == null).map((e) => e.post.seq);
    const check = isValidFuseReplyChain(candidateSeqs, streamData.postsBySeq);
    if (!check.valid) {
      setFuseError(t('fuseChainInvalidHint'));
      return;
    }
    const sourceSeqs = check.orderedSeqs;
    const matching = activeFuseDrafts.find(
      (d) => d.sourceSeqs.length === sourceSeqs.length && d.sourceSeqs.every((s, idx) => s === sourceSeqs[idx]),
    );
    if (matching) {
      setActiveFuseDraftId(matching.id);
      setFuseModalOpen(true);
      return;
    }
    setFuseBusy(true);
    setFuseError(null);
    const res = await actions.createFuseDraft(thread.id, { sourceSeqs });
    setFuseBusy(false);
    if (res.draft) {
      setActiveFuseDraftId(res.draft.id);
      setFuseModalOpen(true);
    } else if (res.error) {
      setFuseError(res.error);
    }
  }, [actions, activeFuseDrafts, canTalk, fuseBusy, popupChainEntries, selectedFuseSeqs, streamData.postsBySeq, t, thread.id]);

  return (
    <div
      ref={(el) => {
        timelineWrapRef.current = el;
        registerChatRoot(el);
      }}
      className={`cb-timeline-root${isChainOpen ? ' is-chain-view' : returningFromChain ? ' is-returning-page' : ''}`}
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
              <span className="cb-chain-range mono">{t('popupChainTurnsRange', { count: popupChainEntries.length, start: chainFirstSeq, end: chainTipSeq })}</span>
              <span className="avatar-stack">{chainParticipants.slice(0, 5).map((addr) => <Avatar key={addr} address={addr} size="xs" disablePopover />)}</span>
            </div>
            <div className="cb-activity-controls">
              {canTalk && popupChainEntries.length >= 2 && thread.status !== 'closed' && (
                <Button
                  kind="tertiary"
                  size="sm"
                  renderIcon={Layers}
                  disabled={fuseBusy}
                  data-testid="fuse-chain-btn"
                  onClick={() => void handleFuseChain()}
                >
                  {t('fuseChainBtn')}
                </Button>
              )}
              <Button kind="ghost" size="sm" renderIcon={Launch} onClick={() => { const target = threadFocusSeq; actions.setThreadFocusSeq(null); if (target) jumpToPostInMain(target); }}>
                {t('popupLocateInMain')}
              </Button>
            </div>
          </>
        ) : (
          <>
            <h2 className="cb-activity-heading">{t('activityHeading')}</h2>
            <div className="cb-activity-controls">
              <Button
                kind={includeFolded ? 'tertiary' : 'ghost'}
                size="sm"
                aria-pressed={includeFolded}
                data-testid="toggle-include-folded"
                onClick={() => {
                  const next = !includeFolded;
                  setIncludeFolded(next);
                  if (next) void actions.loadThreadPostsIncludingFolded(thread.id);
                }}
              >
                {t('fuseIncludeFoldedLabel')}
              </Button>
              {streamData.entries.length > 0 && streamData.entries[0]!.post.seq > 1 && (
                <Button
                  kind="ghost"
                  size="sm"
                  data-testid="load-earlier-posts-btn"
                  onClick={() => void actions.loadOlderThreadPosts(thread.id)}
                >
                  {t('loadEarlierPostsBtn')}
                </Button>
              )}
              {hasFoldedUnits && <Button kind="ghost" size="sm" onClick={() => setExpandAll(true)}>{t('expandAllTurns')}</Button>}
              {canFoldBack && <Button kind="ghost" size="sm" onClick={() => { setExpandAll(false); setTailKeepCount(DEFAULT_VISIBLE_TAIL_TURNS); setPinnedSeqs([]); }}>{t('foldEarlierTurns')}</Button>}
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
          </>
        )}
      </div>

      {fuseError && (
        <div className="cb-timeline-fuse-error" data-testid="fuse-timeline-error">
          <InlineNotification
            kind="error"
            lowContrast
            title={t('fuseErrorTitle')}
            subtitle={fuseError}
            onCloseButtonClick={() => setFuseError(null)}
          />
        </div>
      )}

      {isChainOpen ? (
        <div key={`central-chain-${chainFirstSeq}-${chainTipSeq}`} className="dl-stream is-central-chain">
          {canTalk && thread.status !== 'closed' && (
            <div className="cb-fused-bar" data-testid="fuse-chain-selector">
              {popupChainEntries.filter((e) => e.post.fusedIntoSeq == null).map((entry) => {
                const selected = selectedFuseSeqs.includes(entry.post.seq);
                return (
                  <Button
                    key={`sel-${entry.post.seq}`}
                    kind={selected ? 'primary' : 'ghost'}
                    size="sm"
                    aria-pressed={selected}
                    data-testid={`fuse-select-seq-${entry.post.seq}`}
                    onClick={() => {
                      setFuseError(null);
                      setSelectedFuseSeqs((prev) =>
                        prev.includes(entry.post.seq)
                          ? prev.filter((s) => s !== entry.post.seq)
                          : [...prev, entry.post.seq].sort((a, b) => a - b),
                      );
                    }}
                  >
                    #{entry.post.seq}
                  </Button>
                );
              })}
            </div>
          )}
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
            return (
              <TimelineTurn
                key={`chain-${post.id}`} mode="chain" threadId={thread.id} entry={entry} referenceRows={popupQuoteRows}
                timelineFilter={timelineFilter} canTalk={canTalk} turnClass={turnClass} isSameSpeaker={isContinuousSame}
                isAdjacentReply={isPopupAdjReply} showDownstreamRefs={false} chainCount={0} omittedCount={omittedCount} handlers={sharedTurnHandlers.chain}
              />
            );
          })}
        </div>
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
                  setActiveFuseDraftId(activeFuseDrafts[0]!.id);
                  setFuseModalOpen(true);
                }}
              >
                {t('fuseResumeBtn')}
              </Button>
            </div>
          )}

          <div key="main-stream" className="dl-stream">
            {timelineFilter === 'all' && streamData.leadingEvents.length > 0 && (
              <div className="cb-activity-stack">{streamData.leadingEvents.map((ev) => <EventRow key={ev.id} item={ev} />)}</div>
            )}

            {units.map((unit) => {
              if (unit.kind === 'fold') {
                return (
                  <div key={unit.key} ref={foldSentinelRef} className={`dl-collapsed-break${autoRevealingFold ? ' is-loading' : ''}`}>
                    <div className="dl-collapsed-break-actions">
                      {autoRevealingFold ? (
                        <div className="dl-collapsed-break-loading">
                          <InlineLoading
                            status="active"
                            description={t('earlierTurnsRange', { count: unit.entries.length, start: unit.startSeq, end: unit.endSeq })}
                          />
                        </div>
                      ) : (
                        <>
                          <Button kind="ghost" size="sm" onClick={() => revealMoreEarlier('step')}>
                            {t('earlierTurnsRange', { count: unit.entries.length, start: unit.startSeq, end: unit.endSeq })} &middot; {t('showMoreTurns', { count: REVEAL_MORE_STEP })}
                          </Button>
                          <Button kind="ghost" size="sm" onClick={() => revealMoreEarlier('all')}>{t('expandAllTurns')}</Button>
                        </>
                      )}
                    </div>
                  </div>
                );
              }
              const { entry, referenceRows, isAdjacentReply, isDirectBeat, hasAdjacentReplyBelow, isFirstVisibleUnit, isSameSpeakerContinuation } = unit;
              const { post, nonAdjacentChildSeqs } = entry;
              const isRef = referenceRows.length > 0;
              const chainCount = isRef || isAdjacentReply || hasAdjacentReplyBelow || nonAdjacentChildSeqs.length > 0
                ? computeIsolatedChainEntries(streamData, post.seq).length : 0;
              const turnClass = [
                'dl-turn', isFirstVisibleUnit ? 'is-first-visible' : '', isRef ? 'is-reference-turn' : '',
                isAdjacentReply ? 'is-adj-reply' : '', isDirectBeat ? 'is-direct-beat' : '',
                hasAdjacentReplyBelow ? 'has-adj-reply-below' : '', isSameSpeakerContinuation ? 'is-same-speaker' : '',
                activeReplySeq === post.seq || pendingQuoteSeqs.has(post.seq) ? 'is-replying-target' : '',
                post.mentions.includes(viewer) ? 'is-mention' : '', flashingSeq === post.seq ? 'is-target-flash' : '',
              ].filter(Boolean).join(' ');

              const turnNode = (
                <TimelineTurn
                  key={unit.key} mode="main" threadId={thread.id} entry={entry} referenceRows={referenceRows}
                  timelineFilter={timelineFilter} canTalk={canTalk} turnClass={turnClass} isSameSpeaker={isSameSpeakerContinuation}
                  isAdjacentReply={isAdjacentReply} showDownstreamRefs={post.seq !== firstEntrySeq && nonAdjacentChildSeqs.length > 0}
                  chainCount={chainCount} omittedCount={0} handlers={sharedTurnHandlers.main}
                />
              );

              if (!shouldVirtualize) return turnNode;

              const isHydrated = alwaysHydratedKeys.has(post.id) || hydratedKeys.has(post.id);
              const isLoading = !isHydrated && loadingKeys.has(post.id);
              const estimatedHeight =
                measuredHeightsRef.current.get(post.id) ??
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

      {fuseModalOpen && activeFuseDraft && (
        <FuseReviewModal
          open={fuseModalOpen}
          threadId={thread.id}
          draft={activeFuseDraft}
          onClose={() => setFuseModalOpen(false)}
          onCommitted={() => {
            setFuseModalOpen(false);
            setActiveFuseDraftId(null);
            actions.setThreadFocusSeq(null);
          }}
        />
      )}
    </div>
  );
});
