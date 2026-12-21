import {
  ArrowRight,
  AtSign,
  BellOff,
  Eye,
  Paperclip,
  Quote,
  Zap,
} from 'lucide-react';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type KeyboardEvent,
} from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle,
  formatVisibleAddress,
  formatVisibleName,
  prettifyComposerChange,
  prettifyComposerText,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { MarkdownBody } from '../../lib/markdownLite';
import {
  extractPlainSnippet,
  extractPostQuotes,
  formatStructuredQuoteBlock,
} from '../../lib/threadStream';
import type {
  Attachment,
  ComposerQuoteItem,
  Thread,
  ThreadPostItem,
  WakeEntry,
  WorkspaceFile,
} from '../../types/models';

export interface ComposerProps {
  thread: Thread;
}

function detectAttachmentKind(filePath: string): Attachment['kind'] {
  const lower = filePath.toLowerCase();
  if (lower.endsWith('.diff') || lower.endsWith('.patch')) return 'diff';
  if (/\.(png|jpg|jpeg|gif|webp|svg)$/.test(lower)) return 'image';
  if (/\.(md|txt|log)$/.test(lower)) return 'text';
  return 'code';
}

function formatByteSize(text: string): string {
  const kb = Math.max(0.1, text.length / 1024);
  return `${kb.toFixed(1)} KB`;
}

export function Composer({ thread }: ComposerProps) {
  const {
    viewer,
    identities,
    filesByThread,
    composerDraftByThread,
    composerAttachmentsByThread,
    replyTargetByThread,
    composerQuotesByThread,
    composerQuoteModeByThread,
    skippedWakeByThread,
    getThreadAccess,
    computeThreadWakePlan,
    setComposerDraft,
    insertTextIntoComposer,
    addComposerAttachment,
    removeComposerAttachment,
    setReplyTarget,
    addComposerQuote,
    removeComposerQuote,
    clearComposerQuotes,
    setComposerQuoteMode,
    toggleSkipWakeTarget,
    submitPost,
    openProjectDashboard,
    openAttachmentInEditor,
    setThreadFocusSeq,
    spawnAndOpenAgentProfile,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const access = getThreadAccess(thread);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const capsuleRef = useRef<HTMLDivElement | null>(null);

  const [editorMode, setEditorMode] = useState<'write' | 'preview'>('write');
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const [attachOpen, setAttachOpen] = useState(false);
  const [silentMode, setSilentMode] = useState(false);

  const draft = composerDraftByThread[thread.id] ?? '';
  const attachments = composerAttachmentsByThread[thread.id] ?? [];
  const replyTarget = replyTargetByThread[thread.id] ?? null;
  const pendingQuotes = composerQuotesByThread[thread.id] ?? [];
  const quoteMode = composerQuoteModeByThread[thread.id] ?? 'stacked';
  const workspaceFiles = filesByThread[thread.id] ?? [];
  const skippedMap = skippedWakeByThread[thread.id];

  const syncTextareaHeight = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = '24px';
    const nextHeight = Math.min(196, Math.max(24, el.scrollHeight));
    el.style.height = `${nextHeight}px`;
  }, []);

  useEffect(() => {
    setEditorMode('write');
    setMentionQuery(null);
    setAttachOpen(false);
    setSilentMode(false);
  }, [thread.id]);

  useEffect(() => {
    if (editorMode === 'write') {
      syncTextareaHeight();
    }
  }, [draft, editorMode, syncTextareaHeight]);

  // Focus composer without yanking .gl-scroll when user clicks Reply or Quote mid-thread
  useEffect(() => {
    if ((replyTarget || pendingQuotes.length > 0) && access.canTalk) {
      setEditorMode('write');
      const el = textareaRef.current;
      if (el) {
        try {
          el.focus({ preventScroll: true });
        } catch {
          el.focus();
        }
      }
    }
  }, [replyTarget?.seq, replyTarget?.quoteText, pendingQuotes.length, access.canTalk]);

  useEffect(() => {
    if (!attachOpen && mentionQuery === null) return;
    const handleDocClick = (e: MouseEvent) => {
      if (capsuleRef.current && !capsuleRef.current.contains(e.target as Node)) {
        setAttachOpen(false);
        setMentionQuery(null);
      }
    };
    document.addEventListener('mousedown', handleDocClick);
    return () => document.removeEventListener('mousedown', handleDocClick);
  }, [attachOpen, mentionQuery]);

  const maxPostSeq = useMemo(() => {
    let max = 0;
    for (const item of thread.items) {
      if (item.type === 'post' && item.seq > max) max = item.seq;
    }
    return max;
  }, [thread.items]);

  const activeAgentCount = useMemo(
    () =>
      identities.filter(
        (id) => id.kind === 'agent' && !id.archived && id.status !== 'archived',
      ).length,
    [identities],
  );

  const mentionMatches = useMemo(() => {
    if (mentionQuery === null) return [];
    const q = mentionQuery.toLowerCase();
    const participantAddrs = new Set(
      thread.participants.filter((p) => p.subscribed).map((p) => p.address),
    );
    const filtered = identities.filter(
      (id) =>
        !(id.kind === 'agent' && (id.archived || id.status === 'archived')) &&
        (id.address.toLowerCase().includes(q) ||
          id.displayName.toLowerCase().includes(q) ||
          (id.model ?? '').toLowerCase().includes(q)),
    );
    const rank = (id: (typeof identities)[number]) => {
      if (id.kind === 'agent' && id.originThreadId === thread.id) return 0;
      if (id.kind === 'agent' && participantAddrs.has(id.address)) return 1;
      if (id.kind === 'agent') return 2;
      return 3;
    };
    return [...filtered].sort((a, b) => rank(a) - rank(b));
  }, [identities, mentionQuery, thread.id, thread.participants]);

  const replyPingEnabled = Boolean(
    replyTarget &&
      replyTarget.author !== viewer &&
      (replyTarget.pingAuthor ?? true) &&
      !silentMode,
  );

  // Build effective wire markdown (including stacked leading quote headers & implicit `@ ON` reply routing)
  const effectiveWireDraft = useMemo(() => {
    if (pendingQuotes.length > 0 && quoteMode === 'stacked') {
      const stacked = pendingQuotes
        .map((q) =>
          formatStructuredQuoteBlock(q, ({ author, seq }) =>
            t('quoteBlockHeader', { author, seq }),
          ),
        )
        .join('\n\n');
      return draft.trim() ? `${stacked}\n\n${draft}` : stacked;
    }
    if (pendingQuotes.length === 0 && replyTarget && replyPingEnabled) {
      const probe = computeThreadWakePlan(thread, draft);
      const alreadyRouted =
        probe.agents.some((a) => a.address === replyTarget.author) ||
        probe.humans.some((h) => h.address === replyTarget.author);
      if (!alreadyRouted) {
        const handleToken = formatMentionHandle(replyTarget.author);
        return draft.trim() ? `${handleToken} ${draft}` : handleToken;
      }
    }
    return draft;
  }, [
    computeThreadWakePlan,
    draft,
    pendingQuotes,
    quoteMode,
    replyPingEnabled,
    replyTarget,
    t,
    thread,
  ]);

  const wakePlan = useMemo(
    () => computeThreadWakePlan(thread, effectiveWireDraft),
    [computeThreadWakePlan, thread, effectiveWireDraft],
  );

  // Zero-Noise Wake Whisper entries:
  // - Always show active/skipped agents (since LLM wakes spawn compute runs).
  // - Show humans ONLY when explicitly @mentioned, explicitly replied-to (`replyTarget.author`), or manually muted,
  //   keeping idle Direct Sends at 0px footer noise!
  const whisperAgents = useMemo(() => {
    if (
      pendingQuotes.length === 0 &&
      replyTarget &&
      replyTarget.author !== viewer &&
      !(replyTarget.pingAuthor ?? true)
    ) {
      return wakePlan.agents.map((a) =>
        a.address === replyTarget.author ? { ...a, skipped: true } : a,
      );
    }
    return wakePlan.agents;
  }, [pendingQuotes.length, replyTarget, viewer, wakePlan.agents]);

  const whisperHumans = useMemo(
    () =>
      wakePlan.humans
        .filter(
          (h) =>
            h.address !== viewer &&
            (h.reason === 'mention' ||
              h.skipped ||
              Boolean(skippedMap?.[h.address]) ||
              (pendingQuotes.length === 0 && replyTarget?.author === h.address)),
        )
        .map((h) =>
          pendingQuotes.length === 0 &&
          replyTarget?.author === h.address &&
          !(replyTarget.pingAuthor ?? true)
            ? { ...h, skipped: true }
            : h,
        ),
    [pendingQuotes.length, replyTarget, skippedMap, viewer, wakePlan.humans],
  );

  if (!access.canTalk) {
    return (
      <div className="dl-composer-wrap sc-dock-outer">
        <div className="sc-dock-align">
          <div className="gl-container">
            <div className="gl-readonly-banner">
              <div>
                <strong>{t('readonlyTitle')}</strong> <IdentityBadge address={viewer} />{' '}
                {access.project ? (
                  <>
                    {t('readonlyProjectBefore')} <strong>{access.project.name}</strong>{' '}
                    {t('readonlyProjectMiddle')}{' '}
                    <IdentityBadge address={access.project.creator} />
                    {t('readonlyProjectAfter')}
                  </>
                ) : (
                  t('readonlyNoProject')
                )}
              </div>
              {access.project && (
                <button
                  type="button"
                  className="btn-sm"
                  onClick={() => openProjectDashboard(access.project!.id)}
                >
                  {t('openProjectPermissions')}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    );
  }

  const targetPost = replyTarget
    ? thread.items.find(
        (item): item is ThreadPostItem =>
          item.type === 'post' && item.seq === replyTarget.seq,
      ) ?? null
    : null;

  const replySnippetSource =
    replyTarget?.quoteText ??
    (targetPost
      ? extractPostQuotes(targetPost.body).displayBody || targetPost.body
      : '');
  const replySnippet = extractPlainSnippet(replySnippetSource, 78);

  const formatQuoteItemBlock = (q: ComposerQuoteItem) =>
    formatStructuredQuoteBlock(q, ({ author, seq }) =>
      t('quoteBlockHeader', { author, seq }),
    );

  const handleDraftChange = (e: ChangeEvent<HTMLTextAreaElement>) => {
    const rawVal = e.target.value;
    const rawCursor = e.target.selectionStart ?? rawVal.length;
    const prettified = prettifyComposerChange(rawVal, rawCursor);
    const val = prettified.value;
    setComposerDraft(thread.id, val);
    if (val !== rawVal && textareaRef.current) {
      const targetEl = textareaRef.current;
      window.requestAnimationFrame(() => {
        targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
      });
    }
    const beforeCursor = val.slice(0, prettified.cursor);
    const match = beforeCursor.match(/(?:^|\s)@([A-Za-z0-9._-]*)$/);
    if (match) {
      setMentionQuery(match[1] ?? '');
      setAttachOpen(false);
    } else {
      setMentionQuery(null);
    }
  };

  const handleInsertMention = (address: string) => {
    const el = textareaRef.current;
    const snippet = `${formatMentionHandle(address)} `;
    setEditorMode('write');

    if (el) {
      const start = el.selectionStart ?? draft.length;
      const end = el.selectionEnd ?? draft.length;
      const before = draft.slice(0, start);
      const replacedBefore = before.replace(/@[A-Za-z0-9._-]*$/, '');
      const nextValue = replacedBefore + snippet + draft.slice(end);
      setComposerDraft(thread.id, nextValue);
      setMentionQuery(null);
      window.requestAnimationFrame(() => {
        try {
          el.focus({ preventScroll: true });
        } catch {
          el.focus();
        }
        const pos = replacedBefore.length + snippet.length;
        el.setSelectionRange(pos, pos);
      });
    } else {
      const sep = draft.length === 0 || /[\s\n]$/.test(draft) ? '' : ' ';
      setComposerDraft(thread.id, draft + sep + snippet);
      setMentionQuery(null);
    }
  };

  const handleToggleReplyPing = () => {
    if (!replyTarget) return;
    const nextPing = !(replyTarget.pingAuthor ?? true);
    if (nextPing && silentMode) {
      setSilentMode(false);
    }
    setReplyTarget(thread.id, {
      ...replyTarget,
      pingAuthor: nextPing,
    });
  };

  const handlePromoteReplyToQuote = () => {
    if (!replyTarget) return;
    const rawBase = replySnippetSource.trim();
    const fallback =
      rawBase.length <= 180 && !rawBase.includes('```')
        ? rawBase
        : extractPlainSnippet(rawBase, 150);
    const excerpt = prettifyComposerText(fallback || `#${replyTarget.seq}`);
    const inlineBlock = `${formatStructuredQuoteBlock(
      { author: replyTarget.author, seq: replyTarget.seq, excerpt },
      ({ author, seq }) => t('quoteBlockHeader', { author, seq }),
    )}\n\n`;
    addComposerQuote(
      thread.id,
      { seq: replyTarget.seq, author: replyTarget.author, excerpt },
      inlineBlock,
    );
  };

  const handleAttachWorkspaceFile = (wf: WorkspaceFile) => {
    const uri = `chobits-file://${wf.path}`;
    const existing = attachments.find((a) => a.uri === uri || a.path === wf.path);
    if (existing) {
      removeComposerAttachment(thread.id, existing.uri);
    } else {
      const name = wf.path.split('/').pop() || wf.path;
      addComposerAttachment(thread.id, {
        name,
        uri,
        path: wf.path,
        size: formatByteSize(wf.content),
        kind: detectAttachmentKind(wf.path),
        isText: true,
      });
    }
    setAttachOpen(false);
  };

  const canSubmit =
    Boolean(draft.trim()) || pendingQuotes.length > 0 || attachments.length > 0;

  const handleSubmit = (forceSilent = false) => {
    if (!canSubmit) return;
    const sent = submitPost(thread.id, { silent: forceSilent || silentMode });
    if (sent) {
      setEditorMode('write');
      setMentionQuery(null);
      setAttachOpen(false);
      if (typeof document !== 'undefined') {
        window.requestAnimationFrame(() => {
          const scroller = document.querySelector<HTMLElement>('.gl-center > .gl-scroll');
          if (scroller) {
            if (typeof scroller.scrollTo === 'function') {
              scroller.scrollTo({ top: scroller.scrollHeight, behavior: 'smooth' });
            } else {
              scroller.scrollTop = scroller.scrollHeight;
            }
          }
        });
      }
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.altKey && e.key === 'Enter') {
      e.preventDefault();
      if (canSubmit) {
        handleSubmit(true);
      } else {
        setSilentMode((v) => !v);
      }
      return;
    }
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      handleSubmit(false);
      return;
    }
    if (e.key === 'Escape') {
      if (mentionQuery !== null) {
        e.preventDefault();
        setMentionQuery(null);
      } else if (attachOpen) {
        e.preventDefault();
        setAttachOpen(false);
      } else if (editorMode === 'preview') {
        e.preventDefault();
        setEditorMode('write');
      } else if (replyTarget) {
        e.preventDefault();
        setReplyTarget(thread.id, null);
      } else if (pendingQuotes.length > 0) {
        e.preventDefault();
        clearComposerQuotes(thread.id);
      } else if (silentMode) {
        e.preventDefault();
        setSilentMode(false);
      }
    }
  };

  const translateWakeReason = (reason: WakeEntry['reason']): string => {
    switch (reason) {
      case 'mention':
        return t('reasonMention');
      case 'auto-subscribe':
        return t('reasonAutoSubscribe');
      case 'subscriber':
        return t('reasonSubscriber');
    }
  };

  const renderWhisperWakePill = (entry: WakeEntry, kind: 'wake' | 'notify') => {
    const actionLabel = kind === 'wake' ? t('willWakeAction') : t('willNotifyAction');
    const visibleAddress = formatVisibleAddress(entry.address);
    const isReplyAuthorMuted =
      pendingQuotes.length === 0 &&
      replyTarget?.author === entry.address &&
      !(replyTarget.pingAuthor ?? true);

    const tooltip = entry.skipped
      ? t('unskipTurnTooltip', { address: visibleAddress })
      : `${t('wakeChipTooltip', {
          action: actionLabel,
          address: visibleAddress,
          reason: translateWakeReason(entry.reason),
        })} · ${t('skipTurnTooltip', { address: visibleAddress })}`;

    return (
      <button
        key={entry.address}
        type="button"
        className={`sc-wake-pill${kind === 'wake' ? ' is-agent' : ''}${
          entry.skipped ? ' is-skipped' : ''
        }`}
        onClick={() => {
          if (isReplyAuthorMuted && replyTarget) {
            setReplyTarget(thread.id, { ...replyTarget, pingAuthor: true });
          } else {
            toggleSkipWakeTarget(thread.id, entry.address);
          }
        }}
        title={tooltip}
      >
        <Avatar address={entry.address} size="xs" disablePopover />
        <span>{formatVisibleName(entry.address)}</span>
        <span className="sc-wake-x" aria-hidden="true">
          {entry.skipped ? '+' : '\u00d7'}
        </span>
      </button>
    );
  };

  const placeholderText = silentMode
    ? t('composerPlaceholderSilent', { iid: thread.iid })
    : pendingQuotes.length === 1
      ? t('composerPlaceholderQuotesOne', { seq: pendingQuotes[0]!.seq })
      : pendingQuotes.length > 1
        ? t('composerPlaceholderQuotesMany', { count: pendingQuotes.length })
        : replyTarget
          ? t('composerPlaceholderReply', {
              name: formatVisibleName(replyTarget.author),
              seq: replyTarget.seq,
            })
          : t('composerPlaceholderDirect', { iid: thread.iid });

  const hasWhisperItems = whisperAgents.length > 0 || whisperHumans.length > 0;

  return (
    <div className="dl-composer-wrap sc-dock-outer">
      <div className="sc-dock-align">
        <div className="gl-container">
          <div className={`sc-composer${silentMode ? ' is-silent-mode' : ''}`}>
            {/* WYSIWYG Under-Avatar `╭─` / `├─` Elbow Stack for Multi-Quote or Single Reply */}
            {pendingQuotes.length > 0 ? (
              <div className="dl-refs-stack">
                {pendingQuotes.map((q, idx) => {
                  const posCls = idx === 0 ? 'is-first-ref' : 'is-mid-ref';
                  const isLast = idx === pendingQuotes.length - 1;
                  return (
                    <div key={q.id} className={`dl-ref-row ${posCls}`}>
                      <button
                        type="button"
                        className="dl-ref-trigger"
                        onClick={() => setThreadFocusSeq(q.seq)}
                        title={t('jumpToSeq', { seq: q.seq })}
                      >
                        <Avatar address={q.author} size="xs" disablePopover />
                        <span className="dl-ref-author">{formatVisibleName(q.author)}</span>
                        <span className="dl-ref-seq mono">#{q.seq}</span>
                        <span className="dl-ref-quote-pill">
                          <span className="dl-ref-quote-mark" aria-hidden="true">
                            &ldquo;
                          </span>
                          <span className="dl-ref-snippet is-explicit-quote">
                            {prettifyPlainTextMentions(q.excerpt, { mode: 'name-only' })}
                          </span>
                          <span className="dl-ref-quote-mark" aria-hidden="true">
                            &rdquo;
                          </span>
                        </span>
                      </button>
                      <div className="sc-ref-controls">
                        {quoteMode === 'inline' && (
                          <button
                            type="button"
                            className="sc-ref-mini-btn"
                            onClick={() =>
                              insertTextIntoComposer(
                                thread.id,
                                `${formatQuoteItemBlock(q)}\n\n`,
                              )
                            }
                          >
                            +{t('insertQuoteAtCursor')}
                          </button>
                        )}
                        {isLast && (
                          <>
                            <button
                              type="button"
                              className="sc-ref-mini-btn is-active"
                              onClick={() =>
                                setComposerQuoteMode(
                                  thread.id,
                                  quoteMode === 'stacked' ? 'inline' : 'stacked',
                                  formatQuoteItemBlock,
                                )
                              }
                              title={t('quoteModeSwitchTitle')}
                            >
                              {quoteMode === 'stacked'
                                ? t('quoteModeStackedShort')
                                : t('quoteModeInlineShort')}
                            </button>
                            {pendingQuotes.length > 1 && (
                              <button
                                type="button"
                                className="sc-ref-mini-btn"
                                onClick={() => clearComposerQuotes(thread.id)}
                              >
                                {t('clearAllQuotes')}
                              </button>
                            )}
                          </>
                        )}
                        <button
                          type="button"
                          className="sc-ref-mini-btn"
                          onClick={() => removeComposerQuote(thread.id, q.id)}
                          aria-label={t('removeQuoteAria', { seq: q.seq })}
                          title={t('removeQuoteAria', { seq: q.seq })}
                        >
                          &times;
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : replyTarget ? (
              <div className="dl-refs-stack">
                <div className="dl-ref-row is-first-ref">
                  <button
                    type="button"
                    className="dl-ref-trigger"
                    onClick={() => setThreadFocusSeq(replyTarget.seq)}
                    title={t('jumpToSeq', { seq: replyTarget.seq })}
                  >
                    <Avatar address={replyTarget.author} size="xs" disablePopover />
                    <span className="dl-ref-author">
                      {formatVisibleName(replyTarget.author)}
                    </span>
                    <span className="dl-ref-seq mono">#{replyTarget.seq}</span>
                    {replySnippet && (
                      <span className="dl-ref-quote-pill">
                        <span className="dl-ref-snippet">{replySnippet}</span>
                      </span>
                    )}
                    {replyTarget.seq === maxPostSeq && (
                      <span className="sc-mode-whisper">
                        &middot; {t('replyFlowAdjacentHint')}
                      </span>
                    )}
                  </button>
                  <div className="sc-ref-controls">
                    {replyTarget.author !== viewer && (
                      <button
                        type="button"
                        className={`sc-ping-pill${replyPingEnabled ? ' is-on' : ''}`}
                        onClick={handleToggleReplyPing}
                        title={t('replyPingTooltip', {
                          name: formatVisibleName(replyTarget.author),
                        })}
                      >
                        {replyPingEnabled ? t('replyPingOn') : t('replyPingOff')}
                      </button>
                    )}
                    <button
                      type="button"
                      className="sc-ref-mini-btn"
                      onClick={handlePromoteReplyToQuote}
                      title={t('promoteReplyToQuoteTitle')}
                    >
                      <Quote size={10} aria-hidden="true" />
                      <span>{t('promoteReplyToQuote')}</span>
                    </button>
                    <button
                      type="button"
                      className="sc-ref-mini-btn"
                      onClick={() => setReplyTarget(thread.id, null)}
                      aria-label={t('clearReplyTarget')}
                      title={t('clearReplyTarget')}
                    >
                      &times;
                    </button>
                  </div>
                </div>
              </div>
            ) : null}

            <div className="dl-row">
              <div className="dl-avatar-col">
                <Avatar address={viewer} size="sm" disablePopover />
              </div>

              <div className="dl-main-col">
                <div ref={capsuleRef} className="sc-capsule">
                  {mentionQuery !== null &&
                    (mentionMatches.length > 0 || activeAgentCount === 0) && (
                      <div className="sc-up-popover">
                        {activeAgentCount === 0 && (
                          <div className="gl-mention-empty-spawn">
                            <div>
                              <strong>{t('mentionEmptyNoAgentsTitle')}</strong>
                              <div className="gl-mention-empty-desc">
                                {t('mentionEmptyNoAgentsDesc')}
                              </div>
                            </div>
                            <button
                              type="button"
                              className="btn-sm btn-confirm"
                              onClick={(e) => {
                                const anchor = e.currentTarget;
                                setMentionQuery(null);
                                void spawnAndOpenAgentProfile(anchor, {
                                  originThreadId: thread.id,
                                  onSpawned: (created) =>
                                    handleInsertMention(created.address),
                                });
                              }}
                            >
                              {t('mentionEmptySpawnBtn')}
                            </button>
                          </div>
                        )}
                        {mentionMatches.map((id) => (
                          <button
                            key={id.address}
                            type="button"
                            className="mention-option"
                            onClick={() => handleInsertMention(id.address)}
                          >
                            <span
                              style={{
                                display: 'inline-flex',
                                alignItems: 'center',
                                gap: 8,
                                minWidth: 0,
                              }}
                            >
                              <Avatar address={id.address} size="xs" disablePopover />
                              <IdentityBadge
                                address={id.address}
                                alwaysFull
                                disablePopover
                              />
                              {id.kind === 'agent' && id.originThreadId === thread.id && (
                                <span className="gl-mention-origin-badge">
                                  {t('mentionOriginThreadBadge')}
                                </span>
                              )}
                            </span>
                            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                              {id.kind === 'agent'
                                ? `${id.harness ?? tc('kindAgent')} · ${id.model ?? ''}`
                                : id.displayName}
                            </span>
                          </button>
                        ))}
                      </div>
                    )}

                  {attachOpen && (
                    <div className="sc-up-popover is-right">
                      {workspaceFiles.length === 0 ? (
                        <div
                          style={{
                            padding: '6px 10px',
                            fontSize: 12,
                            color: 'var(--text-muted)',
                          }}
                        >
                          {t('noWorkspaceFiles')}
                        </div>
                      ) : (
                        workspaceFiles.map((wf) => {
                          const alreadyAttached = attachments.some(
                            (a) => a.path === wf.path,
                          );
                          return (
                            <button
                              key={wf.path}
                              type="button"
                              className={`viewer-menu-item${alreadyAttached ? ' active' : ''}`}
                              onClick={() => handleAttachWorkspaceFile(wf)}
                            >
                              <code
                                className="mono"
                                style={{
                                  fontSize: 12,
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                }}
                              >
                                chobits-file://{wf.path}
                              </code>
                            </button>
                          );
                        })
                      )}
                    </div>
                  )}

                  {attachments.length > 0 && (
                    <div className="sc-atts-inline">
                      {attachments.map((att) => (
                        <span key={att.uri} className="sc-att-pill">
                          <code className="mono">{att.path}</code>
                          <button
                            type="button"
                            onClick={() => removeComposerAttachment(thread.id, att.uri)}
                            aria-label={t('removeAttachmentAria', { path: att.path })}
                            title={t('removeAttachmentAria', { path: att.path })}
                          >
                            &times;
                          </button>
                        </span>
                      ))}
                    </div>
                  )}

                  <div className="sc-input-row">
                    {editorMode === 'write' ? (
                      <textarea
                        ref={textareaRef}
                        className="sc-textarea"
                        rows={1}
                        value={draft}
                        onChange={handleDraftChange}
                        onKeyDown={handleKeyDown}
                        placeholder={placeholderText}
                      />
                    ) : (
                      <div className="sc-preview-inline gl-note-body">
                        {effectiveWireDraft.trim() ? (
                          <MarkdownBody
                            text={effectiveWireDraft}
                            onOpenFile={(path) => openAttachmentInEditor(thread.id, path)}
                            onJumpSeq={(seq) => setThreadFocusSeq(seq)}
                            onOpenChain={(seq) => setThreadFocusSeq(seq)}
                            openChainLabel={t('viewChain')}
                          />
                        ) : (
                          <span style={{ color: 'var(--text-muted)' }}>
                            {t('previewEmpty')}
                          </span>
                        )}
                      </div>
                    )}

                    <div className="sc-tools">
                      <button
                        type="button"
                        className={`sc-tool-btn${mentionQuery !== null ? ' is-active' : ''}`}
                        onClick={() => {
                          setAttachOpen(false);
                          setMentionQuery((q) => (q === null ? '' : null));
                        }}
                        title={t('btnMention')}
                        aria-label={t('btnMention')}
                      >
                        <AtSign size={14} aria-hidden="true" />
                      </button>

                      <button
                        type="button"
                        className={`sc-tool-btn${
                          attachOpen || attachments.length > 0 ? ' is-active' : ''
                        }`}
                        onClick={() => {
                          setMentionQuery(null);
                          setAttachOpen((v) => !v);
                        }}
                        title={t('btnAttachWorkspaceFile')}
                        aria-label={t('btnAttachWorkspaceFile')}
                      >
                        <Paperclip size={14} aria-hidden="true" />
                      </button>

                      {(Boolean(draft.trim()) ||
                        pendingQuotes.length > 0 ||
                        editorMode === 'preview') && (
                        <button
                          type="button"
                          className={`sc-tool-btn${
                            editorMode === 'preview' ? ' is-active' : ''
                          }`}
                          onClick={() =>
                            setEditorMode((m) => (m === 'write' ? 'preview' : 'write'))
                          }
                          title={t('togglePreviewTitle')}
                          aria-label={t('togglePreviewTitle')}
                        >
                          <Eye size={14} aria-hidden="true" />
                        </button>
                      )}

                      <button
                        type="button"
                        className={`sc-tool-btn${silentMode ? ' is-silent-on' : ''}`}
                        onClick={() => setSilentMode((v) => !v)}
                        title={t('silentModeTitle')}
                        aria-label={t('silentModeTitle')}
                        aria-pressed={silentMode}
                      >
                        <BellOff size={13} aria-hidden="true" />
                        {silentMode && <span>{t('silentModeLabel')}</span>}
                      </button>

                      <button
                        type="button"
                        className={`sc-send-btn${canSubmit ? ' is-ready' : ''}${
                          silentMode ? ' is-silent' : ''
                        }`}
                        disabled={!canSubmit}
                        onClick={() => handleSubmit(false)}
                        title={t('sendMessage')}
                        aria-label={t('sendMessage')}
                      >
                        <ArrowRight size={14} aria-hidden="true" />
                      </button>
                    </div>
                  </div>
                </div>

                {/* Zero-Noise Wake / Routing Whisper Row (0px when idle & no wakes) */}
                {silentMode ? (
                  <div className="sc-whisper">
                    <div className="sc-whisper-left is-silent-notice">
                      <BellOff size={11} aria-hidden="true" />
                      <span>{t('silentWhisperNotice')}</span>
                    </div>
                    <span className="sc-whisper-hint">{t('silentWhisperShortcut')}</span>
                  </div>
                ) : hasWhisperItems ? (
                  <div className="sc-whisper">
                    <div className="sc-whisper-left">
                      {whisperAgents.length > 0 && (
                        <>
                          <span className="sc-whisper-tag">
                            <Zap size={11} aria-hidden="true" />
                            <span>{t('wakesWhisperLabel')}</span>
                          </span>
                          {whisperAgents.map((entry) =>
                            renderWhisperWakePill(entry, 'wake'),
                          )}
                        </>
                      )}
                      {whisperAgents.length > 0 && whisperHumans.length > 0 && (
                        <span className="gl-wake-sep" aria-hidden="true">
                          &middot;
                        </span>
                      )}
                      {whisperHumans.length > 0 && (
                        <>
                          <span className="sc-whisper-tag">
                            {t('pingsWhisperLabel')}
                          </span>
                          {whisperHumans.map((entry) =>
                            renderWhisperWakePill(entry, 'notify'),
                          )}
                        </>
                      )}
                    </div>
                    <span className="sc-whisper-hint">
                      {t('composerShortcutWhisper')}
                    </span>
                  </div>
                ) : null}
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
