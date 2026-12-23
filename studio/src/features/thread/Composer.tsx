import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type KeyboardEvent,
} from 'react';
import {
  Button,
  ContentSwitcher,
  DismissibleTag,
  IconButton,
  InlineNotification,
  Layer,
  OperationalTag,
  Popover,
  PopoverContent,
  Switch,
  Tag,
} from '@carbon/react';
import {
  Add,
  At,
  Attachment as AttachmentIcon,
  Checkmark,
  Close,
  Flash,
  NotificationOff,
  Quotes,
  SendAlt,
  View,
  ViewOff,
} from '@carbon/icons-react';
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
import './thread.scss';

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
    el.style.height = '32px';
    const nextHeight = Math.min(192, Math.max(32, el.scrollHeight));
    el.style.height = `${nextHeight}px`;
  }, []);

  useEffect(() => {
    setEditorMode('write');
    setMentionQuery(null);
    setAttachOpen(false);
    setSilentMode(false);
  }, [thread.id]);

  useEffect(() => {
    syncTextareaHeight();
  }, [draft, editorMode, syncTextareaHeight]);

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
        <div className="cb-composer-inner">
          <div className="cb-composer-readonly">
            <InlineNotification
              kind="info"
              lowContrast
              hideCloseButton
              title={t('readonlyTitle')}
              subtitle={
                access.project
                  ? `${formatVisibleAddress(viewer)} ${t('readonlyProjectBefore')} ${access.project.name} ${t('readonlyProjectMiddle')} ${formatVisibleAddress(access.project.creator)}${t('readonlyProjectAfter')}`
                  : `${formatVisibleAddress(viewer)} ${t('readonlyNoProject')}`
              }
            />
            {access.project && (
              <Button
                kind="tertiary"
                size="sm"
                onClick={() => openProjectDashboard(access.project!.id)}
              >
                {t('openProjectPermissions')}
              </Button>
            )}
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
          const scroller = document.querySelector<HTMLElement>(
            '.gl-center > .gl-scroll',
          );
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

  const renderWhisperWakeTag = (entry: WakeEntry, kind: 'wake' | 'notify') => {
    const actionLabel =
      kind === 'wake' ? t('willWakeAction') : t('willNotifyAction');
    const visibleAddress = formatVisibleAddress(entry.address);
    const visibleName = formatVisibleName(entry.address);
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
      <OperationalTag
        key={entry.address}
        size="sm"
        type={entry.skipped ? 'gray' : kind === 'wake' ? 'purple' : 'blue'}
        text={entry.skipped ? `+ ${visibleName}` : `${visibleName} ×`}
        title={tooltip}
        onClick={() => {
          if (isReplyAuthorMuted && replyTarget) {
            setReplyTarget(thread.id, { ...replyTarget, pingAuthor: true });
          } else {
            toggleSkipWakeTarget(thread.id, entry.address);
          }
        }}
      />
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
  const showModeSwitcher =
    Boolean(draft.trim()) ||
    pendingQuotes.length > 0 ||
    editorMode === 'preview';

  return (
    <Layer className="dl-composer-wrap sc-dock-outer">
      <div className="cb-composer-inner">
        <div
          className={`cb-composer-shell${silentMode ? ' is-silent-mode' : ''}`}
        >
          {/* Under-avatar elbow stack for Multi-Quote or Single Reply */}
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
                      <span className="dl-ref-author">
                        {formatVisibleName(q.author)}
                      </span>
                      <span className="dl-ref-seq mono">#{q.seq}</span>
                      <span className="dl-ref-quote-pill">
                        <span className="dl-ref-quote-mark" aria-hidden="true">
                          &ldquo;
                        </span>
                        <span className="dl-ref-snippet is-explicit-quote">
                          {prettifyPlainTextMentions(q.excerpt, {
                            mode: 'name-only',
                          })}
                        </span>
                        <span className="dl-ref-quote-mark" aria-hidden="true">
                          &rdquo;
                        </span>
                      </span>
                    </button>
                    <div className="cb-composer-ref-controls">
                      {quoteMode === 'inline' && (
                        <Button
                          kind="ghost"
                          size="sm"
                          renderIcon={Add}
                          onClick={() =>
                            insertTextIntoComposer(
                              thread.id,
                              `${formatQuoteItemBlock(q)}\n\n`,
                            )
                          }
                        >
                          {t('insertQuoteAtCursor')}
                        </Button>
                      )}
                      {isLast && (
                        <>
                          <Button
                            kind="tertiary"
                            size="sm"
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
                          </Button>
                          {pendingQuotes.length > 1 && (
                            <Button
                              kind="ghost"
                              size="sm"
                              onClick={() => clearComposerQuotes(thread.id)}
                            >
                              {t('clearAllQuotes')}
                            </Button>
                          )}
                        </>
                      )}
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('removeQuoteAria', { seq: q.seq })}
                        onClick={() => removeComposerQuote(thread.id, q.id)}
                      >
                        <Close size={16} />
                      </IconButton>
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
                    <Tag type="cool-gray" size="sm">
                      {t('replyFlowAdjacentHint')}
                    </Tag>
                  )}
                </button>
                <div className="cb-composer-ref-controls">
                  {replyTarget.author !== viewer && (
                    <Button
                      kind={replyPingEnabled ? 'tertiary' : 'ghost'}
                      size="sm"
                      onClick={handleToggleReplyPing}
                      title={t('replyPingTooltip', {
                        name: formatVisibleName(replyTarget.author),
                      })}
                    >
                      {replyPingEnabled ? t('replyPingOn') : t('replyPingOff')}
                    </Button>
                  )}
                  <Button
                    kind="ghost"
                    size="sm"
                    renderIcon={Quotes}
                    onClick={handlePromoteReplyToQuote}
                    title={t('promoteReplyToQuoteTitle')}
                  >
                    {t('promoteReplyToQuote')}
                  </Button>
                  <IconButton
                    kind="ghost"
                    size="sm"
                    label={t('clearReplyTarget')}
                    onClick={() => setReplyTarget(thread.id, null)}
                  >
                    <Close size={16} />
                  </IconButton>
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
                    <div
                      className="cb-mention-popover"
                      role="listbox"
                      aria-label={t('btnMention')}
                    >
                      {activeAgentCount === 0 && (
                        <div className="cb-mention-empty">
                          <div>
                            <div className="cb-mention-empty-title">
                              {t('mentionEmptyNoAgentsTitle')}
                            </div>
                            <div className="cb-mention-empty-desc">
                              {t('mentionEmptyNoAgentsDesc')}
                            </div>
                          </div>
                          <Button
                            kind="primary"
                            size="sm"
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
                          </Button>
                        </div>
                      )}
                      {mentionMatches.map((id) => (
                        <button
                          key={id.address}
                          type="button"
                          role="option"
                          aria-selected={false}
                          className="cb-mention-option"
                          onClick={() => handleInsertMention(id.address)}
                        >
                          <span className="cb-mention-option-main">
                            <Avatar
                              address={id.address}
                              size="xs"
                              disablePopover
                            />
                            <IdentityBadge
                              address={id.address}
                              alwaysFull
                              disablePopover
                            />
                            {id.kind === 'agent' &&
                              id.originThreadId === thread.id && (
                                <Tag type="purple" size="sm">
                                  {t('mentionOriginThreadBadge')}
                                </Tag>
                              )}
                          </span>
                          <span className="cb-mention-option-meta">
                            {id.kind === 'agent'
                              ? `${id.harness ?? tc('kindAgent')} · ${id.model ?? ''}`
                              : id.displayName}
                          </span>
                        </button>
                      ))}
                    </div>
                  )}

                {showModeSwitcher && (
                  <div className="cb-composer-top-bar">
                    <div className="cb-composer-mode-switcher">
                      <ContentSwitcher
                        size="sm"
                        selectedIndex={editorMode === 'preview' ? 1 : 0}
                        onChange={(ev) => {
                          if (ev.name === 'write' || ev.name === 'preview') {
                            setEditorMode(ev.name);
                          }
                        }}
                      >
                        <Switch name="write" text={t('tabWrite')} />
                        <Switch name="preview" text={t('tabPreview')} />
                      </ContentSwitcher>
                    </div>
                    {silentMode && (
                      <Tag type="warm-gray" size="sm" renderIcon={NotificationOff}>
                        {t('silentModeLabel')}
                      </Tag>
                    )}
                  </div>
                )}

                {attachments.length > 0 && (
                  <div className="cb-composer-atts">
                    {attachments.map((att) => (
                      <DismissibleTag
                        key={att.uri}
                        size="sm"
                        type="cool-gray"
                        text={att.path}
                        title={t('removeAttachmentAria', { path: att.path })}
                        dismissTooltipLabel={t('removeAttachmentAria', {
                          path: att.path,
                        })}
                        onClose={() =>
                          removeComposerAttachment(thread.id, att.uri)
                        }
                      />
                    ))}
                  </div>
                )}

                {editorMode === 'preview' && (
                  <div className="cb-composer-preview">
                    {effectiveWireDraft.trim() ? (
                      <MarkdownBody
                        text={effectiveWireDraft}
                        attachments={attachments}
                        mode="streaming"
                        onOpenFile={(path) =>
                          openAttachmentInEditor(thread.id, path)
                        }
                        onJumpSeq={(seq) => setThreadFocusSeq(seq)}
                        onOpenChain={(seq) => setThreadFocusSeq(seq)}
                        openChainLabel={t('viewChain')}
                      />
                    ) : (
                      <span className="cb-composer-preview-empty">
                        {t('previewEmpty')}
                      </span>
                    )}
                  </div>
                )}

                <div className="cb-composer-input-row">
                  <div className="gl-editor-body">
                    <textarea
                      ref={textareaRef}
                      className="cb-composer-textarea"
                      rows={1}
                      aria-label={placeholderText}
                      value={draft}
                      onChange={handleDraftChange}
                      onKeyDown={handleKeyDown}
                      placeholder={placeholderText}
                    />
                  </div>

                  <div className="cb-composer-tools">
                    <IconButton
                      kind={mentionQuery !== null ? 'tertiary' : 'ghost'}
                      size="sm"
                      label={t('btnMention')}
                      onClick={() => {
                        setAttachOpen(false);
                        setMentionQuery((q) => (q === null ? '' : null));
                      }}
                    >
                      <At size={16} />
                    </IconButton>

                    <Popover
                      open={attachOpen}
                      align="top-end"
                      onRequestClose={() => setAttachOpen(false)}
                    >
                      <IconButton
                        kind={
                          attachOpen || attachments.length > 0
                            ? 'tertiary'
                            : 'ghost'
                        }
                        size="sm"
                        label={t('btnAttachWorkspaceFile')}
                        onClick={() => {
                          setMentionQuery(null);
                          setAttachOpen((v) => !v);
                        }}
                      >
                        <AttachmentIcon size={16} />
                      </IconButton>
                      <PopoverContent>
                        <div className="cb-attach-popover-content">
                          {workspaceFiles.length === 0 ? (
                            <div className="cb-empty-hint">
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
                                  className={`cb-attach-option${alreadyAttached ? ' is-active' : ''}`}
                                  onClick={() => handleAttachWorkspaceFile(wf)}
                                >
                                  <code className="cb-attach-path mono">
                                    chobits-file://{wf.path}
                                  </code>
                                  {alreadyAttached && (
                                    <Checkmark size={14} aria-hidden="true" />
                                  )}
                                </button>
                              );
                            })
                          )}
                        </div>
                      </PopoverContent>
                    </Popover>

                    {showModeSwitcher && (
                      <IconButton
                        kind={editorMode === 'preview' ? 'tertiary' : 'ghost'}
                        size="sm"
                        label={t('togglePreviewTitle')}
                        onClick={() =>
                          setEditorMode((m) =>
                            m === 'write' ? 'preview' : 'write',
                          )
                        }
                      >
                        {editorMode === 'preview' ? (
                          <ViewOff size={16} />
                        ) : (
                          <View size={16} />
                        )}
                      </IconButton>
                    )}

                    <IconButton
                      kind={silentMode ? 'tertiary' : 'ghost'}
                      size="sm"
                      label={t('silentModeTitle')}
                      aria-pressed={silentMode}
                      onClick={() => setSilentMode((v) => !v)}
                    >
                      <NotificationOff size={16} />
                    </IconButton>

                    <Button
                      kind="primary"
                      size="sm"
                      renderIcon={SendAlt}
                      disabled={!canSubmit}
                      onClick={() => handleSubmit(false)}
                    >
                      {t('sendMessage')}
                    </Button>
                  </div>
                </div>
              </div>

              {/* Wake-plan preview bar */}
              {silentMode ? (
                <div className="cb-whisper-bar">
                  <div className="cb-whisper-left is-silent-notice">
                    <NotificationOff size={14} aria-hidden="true" />
                    <span>{t('silentWhisperNotice')}</span>
                  </div>
                  <span className="cb-whisper-hint">
                    {t('silentWhisperShortcut')}
                  </span>
                </div>
              ) : hasWhisperItems ? (
                <div className="cb-whisper-bar">
                  <div className="cb-whisper-left">
                    {whisperAgents.length > 0 && (
                      <>
                        <span className="cb-whisper-label">
                          <Flash size={14} aria-hidden="true" />
                          <span>{t('wakesWhisperLabel')}</span>
                        </span>
                        {whisperAgents.map((entry) =>
                          renderWhisperWakeTag(entry, 'wake'),
                        )}
                      </>
                    )}
                    {whisperHumans.length > 0 && (
                      <>
                        <span className="cb-whisper-label">
                          {t('pingsWhisperLabel')}
                        </span>
                        {whisperHumans.map((entry) =>
                          renderWhisperWakeTag(entry, 'notify'),
                        )}
                      </>
                    )}
                  </div>
                  <span className="cb-whisper-hint">
                    {t('composerShortcutWhisper')}
                  </span>
                </div>
              ) : null}
            </div>
          </div>
        </div>
      </div>
    </Layer>
  );
}
