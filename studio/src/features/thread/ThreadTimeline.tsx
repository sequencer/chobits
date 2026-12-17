import { FileCode2, Minus, Plus, ShieldAlert } from 'lucide-react';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { translateRunStatus } from '../../i18n/common';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatVisibleAddress,
  prettifyComposerText,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { InlineMentionText, MarkdownBody } from '../../lib/markdownLite';
import {
  ancestorSeqsOf,
  buildRedditCommentTree,
  type RedditCommentNode,
} from '../../lib/redditTree';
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

function plainSnippet(body: string, maxLen = 96): string {
  const line =
    body
      .split(/\r?\n/)
      .find((l) => l.trim() && !l.trim().startsWith('>')) ?? body;
  const cleaned = prettifyPlainTextMentions(line, { mode: 'name-only' })
    .replace(/\s+/g, ' ')
    .trim();
  if (cleaned.length <= maxLen) return cleaned;
  return `${cleaned.slice(0, maxLen - 3)}...`;
}

export function ThreadTimeline({ thread }: ThreadTimelineProps) {
  const {
    viewer,
    timelineFilter,
    setTimelineFilter,
    collapsedNodesByThread,
    toggleRedditCommentCollapsed,
    setAllRedditBranchesCollapsed,
    mailHolds,
    getPendingMailHoldsForThread,
    canDecideMailHold,
    openAttachmentInEditor,
    setReplyTarget,
    insertTextIntoComposer,
    openRunInspector,
    cancelAgentRun,
    scrollTargetSeq,
    getThreadAccess,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const access = getThreadAccess(thread);
  const timelineWrapRef = useRef<HTMLDivElement | null>(null);
  const cardRefs = useRef<Map<number, HTMLElement>>(new Map());
  const collapsedRefs = useRef<Map<number, HTMLElement>>(new Map());
  const flashTimerRef = useRef<number | null>(null);
  const handledScrollNonceRef = useRef<number | null>(null);

  const [hoveredBranchSeq, setHoveredBranchSeq] = useState<number | null>(null);
  const [flashingSeq, setFlashingSeq] = useState<number | null>(null);
  const [pendingScrollSeq, setPendingScrollSeq] = useState<number | null>(null);
  const [selectionQuote, setSelectionQuote] = useState<PendingSelectionQuote | null>(null);

  const threadHolds = useMemo(
    () => mailHolds.filter((h) => h.threadId === thread.id),
    [mailHolds, thread.id],
  );
  const pendingHolds = getPendingMailHoldsForThread(thread.id);

  const treeData = useMemo(
    () => buildRedditCommentTree(thread, threadHolds),
    [thread, threadHolds],
  );

  const nodeBySeq = useMemo(() => {
    const map = new Map<number, RedditCommentNode>();
    const visit = (node: RedditCommentNode) => {
      map.set(node.post.seq, node);
      for (const child of node.children) visit(child);
    };
    for (const root of treeData.roots) visit(root);
    return map;
  }, [treeData.roots]);

  const collapsedOverrides = collapsedNodesByThread[thread.id];

  const isNodeCollapsed = useCallback(
    (node: RedditCommentNode): boolean => {
      const ov = collapsedOverrides?.[node.post.seq];
      return ov !== undefined ? Boolean(ov) : node.defaultCollapsed;
    },
    [collapsedOverrides],
  );

  const postsCount = treeData.postsBySeq.size;

  const anyCollapsed = useMemo(() => {
    for (const node of nodeBySeq.values()) {
      if (isNodeCollapsed(node)) return true;
    }
    return false;
  }, [nodeBySeq, isNodeCollapsed]);

  const anyExpandedBranch = useMemo(
    () =>
      treeData.allBranchSeqs.some((seq) => {
        const node = nodeBySeq.get(seq);
        return node ? !isNodeCollapsed(node) : false;
      }),
    [treeData.allBranchSeqs, nodeBySeq, isNodeCollapsed],
  );

  const expandPathToSeq = useCallback(
    (seq: number) => {
      const pathSeqs = [seq, ...ancestorSeqsOf(treeData.parentBySeq, seq)];
      for (const s of pathSeqs) {
        const node = nodeBySeq.get(s);
        if (node && isNodeCollapsed(node)) {
          toggleRedditCommentCollapsed(thread.id, s, node.defaultCollapsed);
        }
      }
    },
    [
      isNodeCollapsed,
      nodeBySeq,
      thread.id,
      toggleRedditCommentCollapsed,
      treeData.parentBySeq,
    ],
  );

  const jumpToPostSeq = useCallback(
    (seq: number) => {
      if (!seq) return;
      expandPathToSeq(seq);
      setPendingScrollSeq(seq);
      setFlashingSeq(seq);
      if (flashTimerRef.current !== null) {
        window.clearTimeout(flashTimerRef.current);
      }
      flashTimerRef.current = window.setTimeout(() => {
        setFlashingSeq((cur) => (cur === seq ? null : cur));
      }, 1600);
    },
    [expandPathToSeq],
  );

  useEffect(() => {
    if (!scrollTargetSeq) return;
    if (handledScrollNonceRef.current === scrollTargetSeq.nonce) return;
    handledScrollNonceRef.current = scrollTargetSeq.nonce;
    jumpToPostSeq(scrollTargetSeq.seq);
  }, [scrollTargetSeq, jumpToPostSeq]);

  useEffect(() => {
    if (pendingScrollSeq === null) return;
    const el =
      cardRefs.current.get(pendingScrollSeq) ??
      collapsedRefs.current.get(pendingScrollSeq);
    if (!el) return;
    if (typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
    setPendingScrollSeq(null);
  }, [pendingScrollSeq, collapsedOverrides, timelineFilter]);

  useEffect(() => {
    return () => {
      if (flashTimerRef.current !== null) {
        window.clearTimeout(flashTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    setHoveredBranchSeq(null);
    setSelectionQuote(null);
  }, [thread.id]);

  // Floating "Quote selection" button listener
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
      const noteBody = anchorEl?.closest('.gl-note-card[data-post-seq] .gl-note-body') ?? null;
      const noteCard = noteBody?.closest('.gl-note-card[data-post-seq]') ?? null;
      if (
        !noteCard ||
        !noteBody ||
        !timelineWrapRef.current?.contains(noteCard) ||
        !sel.focusNode ||
        !noteBody.contains(sel.focusNode)
      ) {
        setSelectionQuote(null);
        return;
      }
      const seq = Number(noteCard.getAttribute('data-post-seq'));
      const rect = sel.getRangeAt(0).getBoundingClientRect();
      if (!seq || !rect || (rect.width === 0 && rect.height === 0)) {
        setSelectionQuote(null);
        return;
      }
      const top = Math.max(8, rect.top - 36);
      const left = Math.min(
        Math.max(12, rect.left + rect.width / 2 - 54),
        (window.innerWidth || 900) - 132,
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
      expandPathToSeq(post.seq);
      setReplyTarget(thread.id, { seq: post.seq, author: post.author });
    },
    [access.canTalk, expandPathToSeq, setReplyTarget, thread.id],
  );

  const handleQuotePost = useCallback(
    (post: ThreadPostItem, explicitText?: string) => {
      if (!access.canTalk) return;
      let selectedText = (explicitText ?? '').trim();
      if (!selectedText && typeof window.getSelection === 'function') {
        const sel = window.getSelection();
        if (sel && sel.rangeCount > 0 && !sel.isCollapsed) {
          const cardEl = cardRefs.current.get(post.seq);
          const bodyEl = cardEl?.querySelector('.gl-note-body');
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

      const sourceText = prettifyComposerText(selectedText || post.body.trim());
      const quotedLines = sourceText
        .split(/\r?\n/)
        .map((line) => (line.length ? `> ${line}` : '>'))
        .join('\n');
      const quoteHeader = t('quoteBlockHeader', {
        author: formatVisibleAddress(post.author),
        seq: post.seq,
      });
      const quoteBlock = `${quoteHeader}\n${quotedLines}\n\n`;

      expandPathToSeq(post.seq);
      setReplyTarget(thread.id, {
        seq: post.seq,
        author: post.author,
        quoteText: sourceText,
      });
      insertTextIntoComposer(thread.id, quoteBlock);
      setSelectionQuote(null);
    },
    [access.canTalk, expandPathToSeq, insertTextIntoComposer, setReplyTarget, t, thread.id],
  );

  const handleCollapseAllBranches = () => {
    const map: Record<number, boolean> = {};
    for (const seq of treeData.allBranchSeqs) {
      map[seq] = true;
    }
    setAllRedditBranchesCollapsed(thread.id, map);
  };

  const handleExpandAllBranches = () => {
    const map: Record<number, boolean> = {};
    for (const seq of nodeBySeq.keys()) {
      map[seq] = false;
    }
    setAllRedditBranchesCollapsed(thread.id, map);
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
        onClick={() => jumpToPostSeq(pendingHolds[0]!.triggeredBySeq)}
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

  const renderRunRow = (run: ThreadRunItem): ReactNode => {
    const dotCls = run.status === 'completed' ? 'ok' : run.status === 'running' ? 'running' : 'err';
    const badgeCls = runStatusBadgeClass(run.status);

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
        <div className="gl-run-widget">
          <div className="gl-run-widget-info">
            <span className={`gl-badge ${badgeCls}`}>{translateRunStatus(run.status, tc)}</span>
            <Avatar address={run.agent} size="xs" />
            <IdentityBadge address={run.agent} />
            <span style={{ color: 'var(--text-muted)' }}>
              {t('runInlineMeta', {
                seq: run.triggeredBySeq,
                events: run.events.length,
                duration: run.duration,
              })}
            </span>
          </div>
          <div className="gl-run-widget-actions">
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
      </div>
    );
  };

  const renderCommentNode = (node: RedditCommentNode): ReactNode => {
    const { post } = node;
    const collapsed = isNodeCollapsed(node);
    const totalSubtreeCount = 1 + node.descendantCount;
    const isViewerMentioned = post.mentions.includes(viewer);
    const cardClass = `gl-note-card${isViewerMentioned ? ' is-mention' : ''}${
      flashingSeq === post.seq ? ' is-target-flash' : ''
    }`;

    if (collapsed) {
      return (
        <div
          key={post.id}
          ref={(el) => {
            if (el) {
              collapsedRefs.current.set(post.seq, el);
            } else {
              collapsedRefs.current.delete(post.seq);
            }
          }}
          className={`rd-collapsed-bar${node.subtreeHasPendingHold ? ' has-pending-hold' : ''}`}
          data-post-seq={post.seq}
        >
          <button
            type="button"
            className="rd-collapse-btn is-collapsed"
            title={t('redditExpandBranch')}
            aria-label={t('redditExpandBranch')}
            onClick={() =>
              toggleRedditCommentCollapsed(thread.id, post.seq, node.defaultCollapsed)
            }
          >
            <Plus size={11} strokeWidth={2.5} aria-hidden="true" />
          </button>
          <Avatar address={post.author} size="xs" disablePopover />
          <IdentityBadge address={post.author} />
          <span className="gl-note-time">
            #{post.seq} &middot; {formatLocalDateTime(post.createdAt)}
          </span>
          <span className="rd-collapsed-snippet">{plainSnippet(post.body, 88)}</span>
          <span className="gl-badge neutral">
            {t('redditCollapsedCount', { count: totalSubtreeCount })}
          </span>
        </div>
      );
    }

    const activeNodeRuns =
      timelineFilter === 'conversation'
        ? node.runs.filter((r) => r.status === 'running')
        : [];
    const subItems: Array<{ key: string; element: ReactNode }> = [
      ...node.holds.map((hold) => ({
        key: `hold:${hold.id}`,
        element: (
          <MailGateHoldCard
            hold={hold}
            canDecide={canDecideMailHold(hold)}
            variant="thread"
          />
        ),
      })),
      ...activeNodeRuns.map((run) => {
        const stageText =
          run.deliveryStage === 'queued'
            ? t('silentStageQueued')
            : run.deliveryStage === 'claimed'
              ? t('silentStageClaimed')
              : run.deliveryStage === 'reconciling'
                ? t('silentStageReconciling')
                : run.deliveryStage === 'running'
                  ? run.streamPreview
                    ? prettifyPlainTextMentions(run.streamPreview, { mode: 'name-only' })
                    : t('silentStageRunning')
                  : run.streamPreview
                    ? prettifyPlainTextMentions(run.streamPreview, { mode: 'name-only' })
                    : t('silentStageDispatched');
        return {
          key: `silent:${run.runId}`,
          element: (
            <button
              type="button"
              className="rd-silent-delivery-row"
              data-delivery-stage={run.deliveryStage ?? 'dispatched'}
              title={t('inspectRun')}
              onClick={() => openRunInspector(run.runId, thread.id)}
            >
              <Avatar address={run.agent} size="xs" disablePopover />
              <IdentityBadge address={run.agent} disablePopover />
              <span className="gl-silent-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </span>
              <span className="rd-silent-delivery-text">{stageText}</span>
            </button>
          ),
        };
      }),
      ...(timelineFilter === 'all'
        ? [
            ...node.runs.map((run) => ({
              key: `run:${run.runId}`,
              element: renderRunRow(run),
            })),
            ...node.events.map((ev) => ({
              key: `ev:${ev.id}`,
              element: renderEventRow(ev),
            })),
          ]
        : []),
    ];
    const lineHovered = hoveredBranchSeq === post.seq;
    const hasChildren = node.children.length > 0;
    const hasSubItems = subItems.length > 0;

    return (
      <div
        key={post.id}
        className={`rd-comment${lineHovered ? ' is-line-hovered' : ''}`}
        data-comment-depth={node.depth}
      >
        <div className="rd-self-row">
          <div className="rd-rail-col">
            <Avatar address={post.author} size={node.depth === 0 ? 'md' : 'sm'} />
            <button
              type="button"
              className="rd-collapse-btn"
              title={t('redditCollapseBranch')}
              aria-label={t('redditCollapseBranch')}
              onMouseEnter={() => setHoveredBranchSeq(post.seq)}
              onMouseLeave={() =>
                setHoveredBranchSeq((cur) => (cur === post.seq ? null : cur))
              }
              onClick={() =>
                toggleRedditCommentCollapsed(thread.id, post.seq, node.defaultCollapsed)
              }
            >
              <Minus size={11} strokeWidth={2.5} aria-hidden="true" />
            </button>
            {(hasChildren || hasSubItems) && (
              <button
                type="button"
                className="rd-thread-line"
                title={t('redditCollapseBranch')}
                aria-label={t('redditCollapseBranch')}
                onMouseEnter={() => setHoveredBranchSeq(post.seq)}
                onMouseLeave={() =>
                  setHoveredBranchSeq((cur) => (cur === post.seq ? null : cur))
                }
                onClick={() =>
                  toggleRedditCommentCollapsed(thread.id, post.seq, node.defaultCollapsed)
                }
              />
            )}
          </div>

          <div className="rd-self-main">
            <article
              id={`note-${post.id}`}
              ref={(el) => {
                if (el) {
                  cardRefs.current.set(post.seq, el);
                } else {
                  cardRefs.current.delete(post.seq);
                }
              }}
              data-post-seq={post.seq}
              className={cardClass}
            >
              <div className="gl-note-head">
                <div className="gl-note-author">
                  <IdentityBadge address={post.author} />
                  {node.parentSeq === null && post.inReplyTo !== null && (
                    <a
                      href={`#post-${post.inReplyTo}`}
                      className="gl-reply-pill"
                      onClick={(e) => {
                        e.preventDefault();
                        jumpToPostSeq(post.inReplyTo!);
                      }}
                      title={t('jumpToSeq', { seq: post.inReplyTo })}
                    >
                      &#8617; #{post.inReplyTo}
                    </a>
                  )}
                  <span className="gl-note-time">
                    #{post.seq} &middot; {formatLocalDateTime(post.createdAt)}
                  </span>
                </div>

                {access.canTalk && (
                  <div className="gl-note-actions">
                    <button
                      type="button"
                      className="btn-subtle"
                      onClick={() => handleReplyToPost(post)}
                    >
                      {t('reply')}
                    </button>
                    <button
                      type="button"
                      className="btn-subtle"
                      onClick={() => handleQuotePost(post)}
                    >
                      {t('quoteReply')}
                    </button>
                  </div>
                )}
              </div>

              <div className="gl-note-body">
                <MarkdownBody
                  text={post.body}
                  onOpenFile={(path) => openAttachmentInEditor(thread.id, path)}
                  onJumpSeq={jumpToPostSeq}
                />
              </div>

              {post.attachments.length > 0 && (
                <div className="gl-note-attachments">
                  {post.attachments.map((att) =>
                    att.isText ? (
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
                    ) : (
                      <span key={att.uri} className="gl-att-chip">
                        <strong>{att.path}</strong>
                        <span className="gl-att-uri">{att.uri}</span>
                        <span className="gl-badge">{att.size}</span>
                      </span>
                    ),
                  )}
                </div>
              )}
            </article>
          </div>
        </div>

        {hasSubItems && (
          <div className="rd-sub-items" aria-live="polite">
            {subItems.map((item, idx) => {
              const continuesBelow = hasChildren || idx < subItems.length - 1;
              return (
                <div key={item.key} className="rd-sub-item-wrap">
                  {continuesBelow && <span className="rd-sub-trunk" aria-hidden="true" />}
                  <span className="rd-sub-elbow" aria-hidden="true" />
                  {item.element}
                </div>
              );
            })}
          </div>
        )}

        {hasChildren && (
          <div className="rd-children">
            {node.children.map((child, childIdx) => {
              const hasMoreSiblings = childIdx < node.children.length - 1;
              return (
                <div key={child.post.id} className="rd-child-wrap">
                  {hasMoreSiblings && (
                    <button
                      type="button"
                      className="rd-sibling-trunk"
                      title={t('redditCollapseBranch')}
                      aria-label={t('redditCollapseBranch')}
                      onMouseEnter={() => setHoveredBranchSeq(post.seq)}
                      onMouseLeave={() =>
                        setHoveredBranchSeq((cur) => (cur === post.seq ? null : cur))
                      }
                      onClick={() =>
                        toggleRedditCommentCollapsed(thread.id, post.seq, node.defaultCollapsed)
                      }
                    />
                  )}
                  <button
                    type="button"
                    className="rd-elbow"
                    title={t('redditCollapseBranch')}
                    aria-label={t('redditCollapseBranch')}
                    onMouseEnter={() => setHoveredBranchSeq(post.seq)}
                    onMouseLeave={() =>
                      setHoveredBranchSeq((cur) => (cur === post.seq ? null : cur))
                    }
                    onClick={() =>
                      toggleRedditCommentCollapsed(thread.id, post.seq, node.defaultCollapsed)
                    }
                  />
                  {renderCommentNode(child)}
                </div>
              );
            })}
          </div>
        )}
      </div>
    );
  };

  return (
    <div ref={timelineWrapRef} data-devtools-chat-root="true">
      <div className="gl-activity-bar">
        <h2>{t('activityHeading')}</h2>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          {postsCount > 0 && (
            <>
              {anyCollapsed && (
                <button
                  type="button"
                  className="btn-subtle"
                  onClick={handleExpandAllBranches}
                >
                  {t('redditExpandAll')}
                </button>
              )}
              {anyExpandedBranch && (
                <button
                  type="button"
                  className="btn-subtle"
                  onClick={handleCollapseAllBranches}
                >
                  {t('redditCollapseAll')}
                </button>
              )}
            </>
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

      <div className="rd-tree">
        {timelineFilter === 'all' &&
          treeData.leadingEvents.length > 0 && (
            <div className="rd-activity-stack">
              {treeData.leadingEvents.map((ev) => renderEventRow(ev))}
            </div>
          )}

        {treeData.roots.map((root) => renderCommentNode(root))}

        {treeData.orphanHolds.length > 0 && (
          <div className="rd-hold-stack">
            {treeData.orphanHolds.map((hold) => (
              <MailGateHoldCard
                key={hold.id}
                hold={hold}
                canDecide={canDecideMailHold(hold)}
                variant="thread"
              />
            ))}
          </div>
        )}

        {timelineFilter === 'all' && treeData.orphanRuns.length > 0 && (
          <div className="rd-activity-stack">
            {treeData.orphanRuns.map((run) => renderRunRow(run))}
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
            const post = treeData.postsBySeq.get(selectionQuote.seq);
            if (!post) return;
            if (typeof window.getSelection === 'function') {
              const sel = window.getSelection();
              sel?.removeAllRanges?.();
            }
            handleQuotePost(post, selectionQuote.text);
          }}
        >
          {t('quoteSelection')}
        </button>
      )}
    </div>
  );
}
