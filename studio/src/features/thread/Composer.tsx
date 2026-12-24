import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type FocusEvent,
  type KeyboardEvent,
} from 'react';
import {
  Button,
  DismissibleTag,
  IconButton,
  InlineNotification,
  Layer,
  OperationalTag,
  Popover,
  PopoverContent,
  Tag,
} from '@carbon/react';
import {
  Add,
  At,
  Attachment as AttachmentIcon,
  Checkmark,
  Close,
  Flash,
  Locked,
  NotificationOff,
  Quotes,
  Return,
  SendAlt,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import {
  MentionCompletionMenu,
  useMentionCompletionWizard,
} from '../../components/MentionCompletionWizard';
import {
  SlashCommandMenu,
  useSlashCommandWizard,
} from '../../components/SlashCommandWizard';
import {
  GhostMirrorOverlay,
  useGhostWordCompletion,
  type GhostWordCompletionBinding,
} from '../../components/useGhostWordCompletion';
import { useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle,
  formatVisibleAddress,
  formatVisibleName,
  prettifyComposerChange,
  prettifyComposerText,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import {
  findBlockIndexAtOffset,
  replaceBlockInDraft,
  splitMarkdownBlocks,
  type LiveMarkdownBlock,
} from '../../lib/liveMarkdownBlocks';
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

const useIsomorphicLayoutEffect =
  typeof window !== 'undefined' ? useLayoutEffect : useEffect;

export function Composer({ thread }: ComposerProps) {
  const {
    viewer,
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
    threadFocusSeq,
    setThreadFocusSeq,
  } = useStudio();
  const t = useSliceT(THREAD_MESSAGES);

  const access = getThreadAccess(thread);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const capsuleRef = useRef<HTMLDivElement | null>(null);
  const ghostCompletionRef = useRef<GhostWordCompletionBinding | null>(null);
  const isComposingRef = useRef(false);
  const pointerDownInCapsuleRef = useRef(false);
  const pendingLocalCaretRef = useRef<number | null>(null);

  const [activeBlockIndex, setActiveBlockIndex] = useState<number>(0);
  const [isEditorFocused, setIsEditorFocused] = useState<boolean>(false);
  const [composingRawOverride, setComposingRawOverride] = useState<string | null>(null);
  const [attachOpen, setAttachOpen] = useState(false);
  const [silentMode, setSilentMode] = useState(false);

  const draft = composerDraftByThread[thread.id] ?? '';
  const attachments = composerAttachmentsByThread[thread.id] ?? [];
  const replyTarget = replyTargetByThread[thread.id] ?? null;
  const pendingQuotes = composerQuotesByThread[thread.id] ?? [];
  const quoteMode = composerQuoteModeByThread[thread.id] ?? 'stacked';
  const workspaceFiles = filesByThread[thread.id] ?? [];
  const skippedMap = skippedWakeByThread[thread.id];

  const blocks = useMemo(() => splitMarkdownBlocks(draft), [draft]);
  const clampedActiveIndex = Math.min(
    Math.max(0, activeBlockIndex),
    blocks.length - 1,
  );
  const activeBlock: LiveMarkdownBlock = blocks[clampedActiveIndex]!;
  const isDraftEmpty = draft.trim().length === 0;
  // When empty or actively focused, render the active block as editable textarea;
  // when blurred with content, render all non-empty blocks via Streamdown and keep a dormant textarea for focus hooks.
  const showActiveBlockAsTextarea = isDraftEmpty || isEditorFocused;
  const activeTextareaValue = composingRawOverride ?? activeBlock.raw;
  const isActiveCodeFence = /^\s*(`{3,}|~{3,}|\$\$)/.test(activeTextareaValue);

  const applyActiveBlockText = useCallback(
    (nextBlockRaw: string, localCursor?: number) => {
      const { nextDraft, nextGlobalOffset } = replaceBlockInDraft(
        draft,
        activeBlock,
        nextBlockRaw,
      );
      if (isComposingRef.current) {
        setComposingRawOverride(nextBlockRaw);
        setComposerDraft(thread.id, nextDraft);
        return;
      }
      setComposingRawOverride(null);
      const globalPos = nextGlobalOffset(localCursor ?? nextBlockRaw.length);
      const nextBlocks = splitMarkdownBlocks(nextDraft);
      const nextIdx = findBlockIndexAtOffset(nextBlocks, globalPos);
      const targetBlock = nextBlocks[nextIdx]!;
      const nextLocalPos = Math.max(
        0,
        Math.min(globalPos - targetBlock.start, targetBlock.raw.length),
      );
      setActiveBlockIndex(nextIdx);
      pendingLocalCaretRef.current = nextLocalPos;
      setComposerDraft(thread.id, nextDraft);
    },
    [activeBlock, draft, setComposerDraft, thread.id],
  );

  const mentionWizardRef = useRef<{ closeReset: () => void } | null>(null);
  const slashWizardRef = useRef<{ closeReset: () => void } | null>(null);

  const mentionWizard = useMentionCompletionWizard({
    text: activeTextareaValue,
    onChangeText: (nextBlockValue) => applyActiveBlockText(nextBlockValue),
    textareaRef,
    anchorContainerRef: capsuleRef,
    placement: 'above-container',
    originThread: thread,
    active: access.canTalk && threadFocusSeq === null,
    onBeforeOpen: () => {
      slashWizardRef.current?.closeReset();
      ghostCompletionRef.current?.clearGhost();
      setAttachOpen(false);
      setIsEditorFocused(true);
    },
    onCaretRestored: () => {
      ghostCompletionRef.current?.handleSelect();
    },
  });
  mentionWizardRef.current = mentionWizard;

  const slashWizard = useSlashCommandWizard({
    text: activeTextareaValue,
    onChangeText: (nextBlockValue) => applyActiveBlockText(nextBlockValue),
    textareaRef,
    anchorContainerRef: capsuleRef,
    placement: 'above-container',
    active: access.canTalk && threadFocusSeq === null,
    onBeforeOpen: () => {
      mentionWizardRef.current?.closeReset();
      ghostCompletionRef.current?.clearGhost();
      setAttachOpen(false);
      setIsEditorFocused(true);
    },
    onCaretRestored: () => {
      ghostCompletionRef.current?.handleSelect();
    },
  });
  slashWizardRef.current = slashWizard;

  const ghostCompletion = useGhostWordCompletion({
    text: activeTextareaValue,
    viewerScope: viewer,
    textareaRef,
    disabled:
      mentionWizard.isOpen ||
      mentionWizard.spawningAgent ||
      slashWizard.isOpen ||
      slashWizard.mintingLease ||
      attachOpen ||
      !showActiveBlockAsTextarea ||
      threadFocusSeq !== null,
    onApplyText: (nextBlockValue, nextLocalCursor) => {
      applyActiveBlockText(nextBlockValue, nextLocalCursor);
      mentionWizard.scheduleCaret(nextLocalCursor);
    },
  });
  ghostCompletionRef.current = ghostCompletion;

  const syncTextareaHeight = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    if (!showActiveBlockAsTextarea) {
      el.style.height = '0px';
      return;
    }
    el.style.height = '32px';
    const nextHeight = Math.min(208, Math.max(32, el.scrollHeight));
    el.style.height = `${nextHeight}px`;
  }, [showActiveBlockAsTextarea]);

  useEffect(() => {
    setActiveBlockIndex(0);
    setIsEditorFocused(false);
    setComposingRawOverride(null);
    isComposingRef.current = false;
    pendingLocalCaretRef.current = null;
    mentionWizard.closeReset();
    slashWizard.closeReset();
    setAttachOpen(false);
    setSilentMode(false);
    // Reset local composer UI state when switching threads.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [thread.id]);

  useIsomorphicLayoutEffect(() => {
    syncTextareaHeight();
    const el = textareaRef.current;
    if (!el || !showActiveBlockAsTextarea) return;
    if (
      isEditorFocused &&
      typeof document !== 'undefined' &&
      document.activeElement !== el
    ) {
      try {
        el.focus({ preventScroll: true });
      } catch {
        el.focus();
      }
    }
    if (pendingLocalCaretRef.current !== null) {
      const pos = Math.max(
        0,
        Math.min(pendingLocalCaretRef.current, el.value.length),
      );
      pendingLocalCaretRef.current = null;
      try {
        el.setSelectionRange(pos, pos);
      } catch {
        // Ignore non-interactive SSR / synthetic environments
      }
      ghostCompletionRef.current?.handleSelect();
    }
  }, [
    activeTextareaValue,
    clampedActiveIndex,
    isEditorFocused,
    showActiveBlockAsTextarea,
    syncTextareaHeight,
  ]);

  useEffect(() => {
    if ((replyTarget || pendingQuotes.length > 0) && access.canTalk) {
      setIsEditorFocused(true);
      setActiveBlockIndex(Math.max(0, blocks.length - 1));
      const el = textareaRef.current;
      if (el) {
        try {
          el.focus({ preventScroll: true });
        } catch {
          el.focus();
        }
      }
    }
  }, [
    replyTarget?.seq,
    replyTarget?.quoteText,
    pendingQuotes.length,
    access.canTalk,
    blocks.length,
  ]);

  useEffect(() => {
    if (!attachOpen && !mentionWizard.isOpen && !slashWizard.isOpen) return;
    const handleDocClick = (e: MouseEvent) => {
      if (capsuleRef.current && !capsuleRef.current.contains(e.target as Node)) {
        setAttachOpen(false);
        mentionWizard.closeReset();
        slashWizard.closeReset();
      }
    };
    document.addEventListener('mousedown', handleDocClick);
    return () => document.removeEventListener('mousedown', handleDocClick);
  }, [attachOpen, mentionWizard, slashWizard]);

  const maxPostSeq = useMemo(() => {
    let max = 0;
    for (const item of thread.items) {
      if (item.type === 'post' && item.seq > max) max = item.seq;
    }
    return max;
  }, [thread.items]);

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

  const isChainMode = threadFocusSeq !== null;

  useEffect(() => {
    if (!isChainMode) return undefined;
    mentionWizard.closeReset();
    slashWizard.closeReset();
    setAttachOpen(false);
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        setThreadFocusSeq(null);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isChainMode, setThreadFocusSeq]);

  const chainExitDock = (
    <div
      className="cb-chain-exit-dock"
      data-carbon-surface-state={isChainMode ? 'enter' : 'exit'}
      aria-hidden={!isChainMode}
    >
      <Button
        kind="primary"
        size="2xl"
        className="cb-chain-exit-btn"
        renderIcon={Return}
        tabIndex={isChainMode ? 0 : -1}
        title={t('exitReplyChainHint')}
        onClick={() => setThreadFocusSeq(null)}
      >
        {t('exitReplyChain')}
      </Button>
    </div>
  );

  if (!access.canTalk) {
    return (
      <div
        className={`dl-composer-wrap sc-dock-outer${
          isChainMode ? ' is-chain-mode' : ''
        }`}
      >
        <div className="cb-composer-dock-shelf" aria-hidden="true" />
        <div className="cb-composer-inner" aria-hidden={isChainMode}>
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
        {chainExitDock}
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
    if (isComposingRef.current) {
      setComposingRawOverride(rawVal);
      const { nextDraft } = replaceBlockInDraft(draft, activeBlock, rawVal);
      setComposerDraft(thread.id, nextDraft);
      return;
    }
    if (mentionWizard.interceptTextareaChange(rawVal, rawCursor)) {
      return;
    }
    if (slashWizard.interceptTextareaChange(rawVal, rawCursor)) {
      return;
    }
    const settled = ghostCompletion.preprocessChange(rawVal, rawCursor);
    const prettified = prettifyComposerChange(settled.value, settled.cursor);
    applyActiveBlockText(prettified.value, prettified.cursor);
  };

  const activateBlock = (idx: number, placeAt: 'start' | 'end' = 'end') => {
    const safeIdx = Math.max(0, Math.min(idx, blocks.length - 1));
    const target = blocks[safeIdx]!;
    ghostCompletion.clearGhost();
    mentionWizard.closeReset();
    slashWizard.closeReset();
    setComposingRawOverride(null);
    setActiveBlockIndex(safeIdx);
    setIsEditorFocused(true);
    pendingLocalCaretRef.current = placeAt === 'start' ? 0 : target.raw.length;
  };

  const handleTextareaFocus = () => {
    if (!isEditorFocused) {
      setIsEditorFocused(true);
    }
    ghostCompletion.handleFocus();
  };

  const handleTextareaBlur = (e: FocusEvent<HTMLTextAreaElement>) => {
    ghostCompletion.handleBlur();
    if (pointerDownInCapsuleRef.current) {
      return;
    }
    const nextFocused = e.relatedTarget as Node | null;
    if (nextFocused && capsuleRef.current?.contains(nextFocused)) {
      return;
    }
    if (
      mentionWizard.isOpen ||
      mentionWizard.spawningAgent ||
      slashWizard.isOpen ||
      slashWizard.mintingLease
    ) {
      return;
    }
    setComposingRawOverride(null);
    setIsEditorFocused(false);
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
    if (!canSubmit || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    const sent = submitPost(thread.id, { silent: forceSilent || silentMode });
    if (sent) {
      ghostCompletion.clearGhost();
      mentionWizard.closeReset();
      slashWizard.closeReset();
      setComposingRawOverride(null);
      setActiveBlockIndex(0);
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
    if (mentionWizard.handleTextareaKeyDown(e)) {
      return;
    }
    if (slashWizard.handleTextareaKeyDown(e)) {
      return;
    }
    if (ghostCompletion.handleKeyDown(e)) {
      return;
    }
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
    const el = e.currentTarget;
    const selStart = el.selectionStart ?? 0;
    const selEnd = el.selectionEnd ?? selStart;
    if (
      !isComposingRef.current &&
      !e.shiftKey &&
      !e.altKey &&
      !e.ctrlKey &&
      !e.metaKey
    ) {
      if (
        e.key === 'Backspace' &&
        selStart === 0 &&
        selEnd === 0 &&
        clampedActiveIndex > 0 &&
        activeBlock.start > 0
      ) {
        e.preventDefault();
        ghostCompletion.clearGhost();
        const deleteAt = activeBlock.start - 1;
        const nextDraft = draft.slice(0, deleteAt) + draft.slice(activeBlock.start);
        const nextBlocks = splitMarkdownBlocks(nextDraft);
        const nextIdx = findBlockIndexAtOffset(nextBlocks, deleteAt);
        const target = nextBlocks[nextIdx]!;
        setActiveBlockIndex(nextIdx);
        pendingLocalCaretRef.current = Math.max(0, deleteAt - target.start);
        setComposerDraft(thread.id, nextDraft);
        return;
      }
      if (
        e.key === 'ArrowUp' &&
        selStart === selEnd &&
        clampedActiveIndex > 0 &&
        !activeTextareaValue.slice(0, selStart).includes('\n')
      ) {
        e.preventDefault();
        activateBlock(clampedActiveIndex - 1, 'end');
        return;
      }
      if (
        e.key === 'ArrowDown' &&
        selStart === selEnd &&
        clampedActiveIndex < blocks.length - 1 &&
        !activeTextareaValue.slice(selStart).includes('\n')
      ) {
        e.preventDefault();
        activateBlock(clampedActiveIndex + 1, 'start');
        return;
      }
    }
    if (e.key === 'Escape') {
      if (attachOpen) {
        e.preventDefault();
        setAttachOpen(false);
      } else if (replyTarget) {
        e.preventDefault();
        setReplyTarget(thread.id, null);
      } else if (pendingQuotes.length > 0) {
        e.preventDefault();
        clearComposerQuotes(thread.id);
      } else if (silentMode) {
        e.preventDefault();
        setSilentMode(false);
      } else if (!isDraftEmpty && isEditorFocused) {
        e.preventDefault();
        el.blur();
        setIsEditorFocused(false);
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
        type={entry.skipped ? 'gray' : 'cool-gray'}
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

  return (
    <Layer
      className={`dl-composer-wrap sc-dock-outer${
        isChainMode ? ' is-chain-mode' : ''
      }`}
    >
      <div className="cb-composer-dock-shelf" aria-hidden="true" />
      <div className="cb-composer-inner" aria-hidden={isChainMode}>
        <div
          className={`cb-composer-shell${
            silentMode ? ' is-silent-mode' : ''
          }`}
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
              <div
                ref={capsuleRef}
                className="sc-capsule"
                onMouseDownCapture={() => {
                  pointerDownInCapsuleRef.current = true;
                  if (typeof window !== 'undefined') {
                    window.setTimeout(() => {
                      pointerDownInCapsuleRef.current = false;
                    }, 0);
                  } else {
                    pointerDownInCapsuleRef.current = false;
                  }
                }}
              >
                <MentionCompletionMenu
                  {...mentionWizard.menuProps}
                  testIdPrefix="reply-completion"
                />
                <SlashCommandMenu
                  {...slashWizard.menuProps}
                  testIdPrefix="reply-slash"
                />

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

                <div
                  className={`cb-composer-input-row${
                    blocks.length > 1 || draft.includes('\n')
                      ? ' is-multiline'
                      : ''
                  }`}
                >
                  <div
                    className="gl-editor-body"
                    onClick={(e) => {
                      if (e.target === e.currentTarget && !showActiveBlockAsTextarea) {
                        activateBlock(blocks.length - 1, 'end');
                      }
                    }}
                  >
                    {blocks.map((blk) => {
                      const isActiveBlk =
                        showActiveBlockAsTextarea && blk.index === clampedActiveIndex;
                      if (isActiveBlk) {
                        return (
                          <div
                            key="active-editor-block"
                            className="cb-live-active-block"
                          >
                            <GhostMirrorOverlay
                              text={activeTextareaValue}
                              cursor={ghostCompletion.cursor}
                              ghostSuffix={ghostCompletion.ghostSuffix}
                              mirrorRef={ghostCompletion.mirrorRef}
                              className={`cb-composer-ghost-mirror${
                                isActiveCodeFence ? ' is-code-fence' : ''
                              }`}
                              testId="reply-composer-ghost"
                            />
                            <textarea
                              ref={textareaRef}
                              data-composer-input="true"
                              className={`cb-composer-textarea${
                                isActiveCodeFence ? ' is-code-fence' : ''
                              }`}
                              rows={1}
                              aria-label={placeholderText}
                              value={activeTextareaValue}
                              onMouseDown={() => {
                                if (mentionWizard.isOpen) {
                                  mentionWizard.closeReset();
                                }
                                if (slashWizard.isOpen) {
                                  slashWizard.closeReset();
                                }
                              }}
                              onChange={handleDraftChange}
                              onKeyDown={handleKeyDown}
                              onSelect={ghostCompletion.handleSelect}
                              onFocus={handleTextareaFocus}
                              onBlur={handleTextareaBlur}
                              onCompositionStart={() => {
                                isComposingRef.current = true;
                                ghostCompletion.handleCompositionStart();
                              }}
                              onCompositionEnd={(e) => {
                                isComposingRef.current = false;
                                ghostCompletion.handleCompositionEnd();
                                const val = e.currentTarget.value;
                                const cur =
                                  e.currentTarget.selectionStart ?? val.length;
                                const prettified = prettifyComposerChange(val, cur);
                                applyActiveBlockText(
                                  prettified.value,
                                  prettified.cursor,
                                );
                              }}
                              onScroll={ghostCompletion.handleScroll}
                              placeholder={
                                blk.index === 0 && blocks.length === 1
                                  ? placeholderText
                                  : ''
                              }
                            />
                          </div>
                        );
                      }

                      if (!blk.raw.trim()) {
                        return null;
                      }

                      return (
                        <div
                          key={`md-block-${blk.index}-${blk.start}`}
                          className="cb-live-md-block"
                          data-live-md-block={blk.index}
                          onClick={(e) => {
                            const targetEl = e.target as HTMLElement | null;
                            if (targetEl?.closest('a, button')) {
                              return;
                            }
                            if (
                              typeof window !== 'undefined' &&
                              (window.getSelection()?.toString().length ?? 0) > 0
                            ) {
                              return;
                            }
                            activateBlock(blk.index, 'end');
                          }}
                        >
                          <MarkdownBody
                            text={blk.raw}
                            attachments={attachments}
                            mode="streaming"
                            onOpenFile={(path) =>
                              openAttachmentInEditor(thread.id, path)
                            }
                            onJumpSeq={(seq) => setThreadFocusSeq(seq)}
                            onOpenChain={(seq) => setThreadFocusSeq(seq)}
                            openChainLabel={t('viewChain')}
                          />
                        </div>
                      );
                    })}

                    {!showActiveBlockAsTextarea && (
                      <div className="cb-live-active-block is-dormant">
                        <textarea
                          ref={textareaRef}
                          data-composer-input="true"
                          className="cb-composer-textarea"
                          rows={1}
                          aria-label={placeholderText}
                          value={activeTextareaValue}
                          onChange={handleDraftChange}
                          onKeyDown={handleKeyDown}
                          onFocus={handleTextareaFocus}
                          onBlur={handleTextareaBlur}
                        />
                      </div>
                    )}
                  </div>

                  <div className="cb-composer-tools">
                    <IconButton
                      kind={mentionWizard.isOpen ? 'tertiary' : 'ghost'}
                      size="sm"
                      label={t('btnMention')}
                      onClick={() => {
                        setAttachOpen(false);
                        slashWizard.closeReset();
                        if (!showActiveBlockAsTextarea) {
                          activateBlock(blocks.length - 1, 'end');
                          window.requestAnimationFrame(() => {
                            mentionWizard.toggleAtCursor();
                          });
                        } else {
                          mentionWizard.toggleAtCursor();
                        }
                      }}
                    >
                      <At size={16} />
                    </IconButton>

                    <IconButton
                      kind={slashWizard.isOpen ? 'tertiary' : 'ghost'}
                      size="sm"
                      label={t('btnInsertSecret')}
                      onClick={() => {
                        setAttachOpen(false);
                        mentionWizard.closeReset();
                        if (!showActiveBlockAsTextarea) {
                          activateBlock(blocks.length - 1, 'end');
                          window.requestAnimationFrame(() => {
                            slashWizard.toggleAtCursor();
                          });
                        } else {
                          slashWizard.toggleAtCursor();
                        }
                      }}
                    >
                      <Locked size={16} />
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
                          mentionWizard.closeReset();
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
      {chainExitDock}
    </Layer>
  );
}
