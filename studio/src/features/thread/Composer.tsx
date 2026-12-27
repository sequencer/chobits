import {
  memo, useCallback, useEffect, useMemo, useRef, useState,
  type ChangeEvent, type FocusEvent, type KeyboardEvent, type ReactNode,
} from 'react';
import {
  Button, DismissibleTag, InlineNotification, Layer,
  Popover, PopoverContent,
} from '@carbon/react';
import { FastIconButton as IconButton, FastOperationalTag as OperationalTag, FastTag as Tag } from '../../components/FastCarbon';
import {
  Add, At, Attachment as AttachmentIcon, Checkmark, Close, Flash,
  Locked, NotificationOff, Quotes, Return, SendAlt, Upload,
} from '@carbon/icons-react';
import { apiUploadBlob } from '../../api/httpClient';
import { shallowEqual, useStudioActions, useStudioChannelSelector, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { useSafeTimeout } from '../../lib/useTimers';
import { computeWakePlan } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { focusNoScroll, useIsomorphicLayoutEffect } from '../../components/completionPopup';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { SlashCommandMenu, useSlashCommandWizard } from '../../components/SlashCommandWizard';
import { GhostMirrorOverlay, useGhostWordCompletion, type GhostWordCompletionBinding } from '../../components/useGhostWordCompletion';
import { useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle, formatVisibleAddress, formatVisibleName,
  prettifyComposerChange, prettifyComposerText, prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { isAgentReadyToMention, extractMentions } from '../../api/wakePlan';
import { findBlockIndexAtOffset, replaceBlockInDraft, splitMarkdownBlocks } from '../../lib/liveMarkdownBlocks';
import { MarkdownBody } from '../../lib/markdownRenderer';
import { extractPlainSnippet, extractPostQuotes, formatStructuredQuoteBlock } from '../../lib/threadStream';
import type { Attachment, ComposerQuoteItem, Thread, ThreadPostItem, WakeEntry, WorkspaceFile } from '../../types/models';
import '../../styles/carbon-tooltip.scss';
import './thread.scss';

export interface ComposerProps { thread: Thread; }

const EMPTY_ATTACHMENTS: Attachment[] = [];
const EMPTY_QUOTES: ComposerQuoteItem[] = [];
const EMPTY_FILES: WorkspaceFile[] = [];
const EMPTY_WHISPERS = { whisperAgents: [] as WakeEntry[], whisperHumans: [] as WakeEntry[] };
const WAKE_REASON_KEY: Record<WakeEntry['reason'], 'reasonMention' | 'reasonAutoSubscribe' | 'reasonSubscriber'> = {
  mention: 'reasonMention', 'auto-subscribe': 'reasonAutoSubscribe', subscriber: 'reasonSubscriber',
};

function detectAttachmentKind(filePath: string): Attachment['kind'] {
  const lower = filePath.toLowerCase();
  if (lower.endsWith('.diff') || lower.endsWith('.patch')) return 'diff';
  if (/\.(png|jpg|jpeg|gif|webp|svg)$/.test(lower)) return 'image';
  if (/\.(md|txt|log)$/.test(lower)) return 'text';
  return 'code';
}

export const Composer = memo(function Composer({ thread }: ComposerProps) {
  const draft = useStudioChannelSelector('draft', (s) => s.composerDraftByThread[thread.id] ?? '');
  const {
    viewer, identities, attachments, replyTarget, pendingQuotes,
    quoteMode, workspaceFiles, skippedMap, threadFocusSeq, canTalk, accessProject,
  } = useStudioSelector((s) => {
    const access = s.getThreadAccess(thread);
    return {
      viewer: s.viewer, identities: s.identities,
      attachments: s.composerAttachmentsByThread[thread.id] ?? EMPTY_ATTACHMENTS,
      replyTarget: s.replyTargetByThread[thread.id] ?? null,
      pendingQuotes: s.composerQuotesByThread[thread.id] ?? EMPTY_QUOTES,
      quoteMode: s.composerQuoteModeByThread[thread.id] ?? 'stacked',
      workspaceFiles: s.filesByThread[thread.id] ?? EMPTY_FILES,
      skippedMap: s.skippedWakeByThread[thread.id],
      threadFocusSeq: s.threadFocusSeq,
      canTalk: thread.status === 'open' && access.canTalk, accessProject: access.project,
    };
  }, shallowEqual);
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);

  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const capsuleRef = useRef<HTMLDivElement | null>(null);
  const composerInnerRef = useRef<HTMLDivElement | null>(null);
  const ghostRef = useRef<GhostWordCompletionBinding | null>(null);
  const isComposingRef = useRef(false);
  const pointerDownInCapsuleRef = useRef(false);
  const pendingLocalCaretRef = useRef<number | null>(null);
  const sizeStateRef = useRef({ height: -1, val: '', blockIdx: -1 });

  const [activeBlockIndex, setActiveBlockIndex] = useState(0);
  const [isEditorFocused, setIsEditorFocused] = useState(false);
  const [composingRawOverride, setComposingRawOverride] = useState<string | null>(null);
  const [attachOpen, setAttachOpen] = useState(false);
  const [uploadingFiles, setUploadingFiles] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [silentMode, setSilentMode] = useState(false);

  const blocks = useMemo(() => splitMarkdownBlocks(draft), [draft]);
  const clampedActiveIndex = Math.min(Math.max(0, activeBlockIndex), blocks.length - 1);
  const activeBlock = blocks[clampedActiveIndex]!;
  const isDraftEmpty = draft.trim().length === 0;
  const showActiveBlockAsTextarea = isDraftEmpty || isEditorFocused;
  const activeTextareaValue = composingRawOverride ?? activeBlock.raw;
  const isActiveCodeFence = /^\s*(`{3,}|~{3,}|\$\$)/.test(activeTextareaValue);
  const isChainMode = threadFocusSeq !== null;

  const applyActiveBlockText = useCallback(
    (nextBlockRaw: string, localCursor?: number, restoreCaret = true) => {
      const { nextDraft, nextGlobalOffset } = replaceBlockInDraft(draft, activeBlock, nextBlockRaw);
      if (isComposingRef.current) { setComposingRawOverride(nextBlockRaw); actions.setComposerDraft(thread.id, nextDraft); return; }
      setComposingRawOverride(null);
      const globalPos = nextGlobalOffset(localCursor ?? nextBlockRaw.length);
      const nextBlocks = splitMarkdownBlocks(nextDraft);
      const nextIdx = findBlockIndexAtOffset(nextBlocks, globalPos);
      setActiveBlockIndex(nextIdx);
      if (restoreCaret || nextIdx !== clampedActiveIndex) {
        pendingLocalCaretRef.current = Math.max(0, Math.min(globalPos - nextBlocks[nextIdx]!.start, nextBlocks[nextIdx]!.raw.length));
      }
      actions.setComposerDraft(thread.id, nextDraft);
    },
    [actions, activeBlock, clampedActiveIndex, draft, thread.id],
  );

  const mentionWizardRef = useRef<{ closeReset: () => void } | null>(null);
  const slashWizardRef = useRef<{ closeReset: () => void } | null>(null);
  const onCaretRestored = useCallback(() => { ghostRef.current?.handleSelect(); }, []);
  const beforeOpenWizard = (other: { closeReset: () => void } | null) => {
    other?.closeReset(); ghostRef.current?.clearGhost(); setAttachOpen(false); setIsEditorFocused(true);
  };
  const sharedWizardOpts = { text: activeTextareaValue, onChangeText: applyActiveBlockText, textareaRef, anchorContainerRef: capsuleRef, placement: 'above-container' as const, active: canTalk && !isChainMode, onCaretRestored };

  const mentionWizard = useMentionCompletionWizard({ ...sharedWizardOpts, originThread: thread, onBeforeOpen: () => beforeOpenWizard(slashWizardRef.current) });
  const slashWizard = useSlashCommandWizard({ ...sharedWizardOpts, onBeforeOpen: () => beforeOpenWizard(mentionWizardRef.current) });

  const ghostCompletion = useGhostWordCompletion({
    text: activeTextareaValue, viewerScope: viewer, textareaRef,
    disabled: mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease || attachOpen || !showActiveBlockAsTextarea || isChainMode,
    onApplyText: (nextVal, nextCur) => { applyActiveBlockText(nextVal, nextCur); mentionWizard.scheduleCaret(nextCur); },
  });

  useIsomorphicLayoutEffect(() => {
    mentionWizardRef.current = mentionWizard;
    slashWizardRef.current = slashWizard;
    ghostRef.current = ghostCompletion;
  });

  const { centerContainerRef, scrollContainerRef, registerComposerTextarea } = useStudioDom();
  const capsuleTimer = useSafeTimeout();
  const hasReplyTarget = Boolean(replyTarget);
  const replySeq = replyTarget?.seq;
  const replyQuoteText = replyTarget?.quoteText;
  const mentionOpen = mentionWizard.isOpen;
  const closeMention = mentionWizard.closeReset;
  const slashOpen = slashWizard.isOpen;
  const closeSlash = slashWizard.closeReset;

  useEffect(() => {
    setActiveBlockIndex(0); setIsEditorFocused(false); setComposingRawOverride(null);
    isComposingRef.current = false; pendingLocalCaretRef.current = null;
    sizeStateRef.current = { height: -1, val: '', blockIdx: -1 };
    closeMention(); closeSlash(); setAttachOpen(false); setSilentMode(false);
  }, [closeMention, closeSlash, thread.id]);

  // Layout-thrash-free textarea auto-resize + focus/caret restoration.
  useIsomorphicLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const sz = sizeStateRef.current;
    if (sz.blockIdx !== clampedActiveIndex) { sz.height = -1; sz.val = ''; sz.blockIdx = clampedActiveIndex; }
    if (!showActiveBlockAsTextarea) {
      if (sz.height !== 0) { el.style.height = '0px'; sz.height = 0; }
      return;
    }
    const val = activeTextareaValue;
    if (!val.includes('\n') && val.length < 60) {
      if (sz.height !== 32) { el.style.height = '32px'; sz.height = 32; }
      sz.val = val;
    } else {
      const shrank = val.length < sz.val.length;
      sz.val = val;
      if (shrank || sz.height < 208) {
        if (shrank && sz.height > 32) el.style.height = '32px';
        const nextH = Math.min(208, Math.max(32, el.scrollHeight));
        if (nextH !== sz.height || (shrank && sz.height > 32)) { el.style.height = `${nextH}px`; sz.height = nextH; }
      }
    }
    if (isEditorFocused && typeof document !== 'undefined' && document.activeElement !== el) focusNoScroll(el);
    if (pendingLocalCaretRef.current !== null) {
      const pos = Math.max(0, Math.min(pendingLocalCaretRef.current, el.value.length));
      pendingLocalCaretRef.current = null;
      if (el.selectionStart !== pos || el.selectionEnd !== pos) {
        try { el.setSelectionRange(pos, pos); } catch { /* synthetic env */ }
      }
    }
  }, [activeTextareaValue, clampedActiveIndex, isEditorFocused, showActiveBlockAsTextarea]);

  useEffect(() => {
    if ((hasReplyTarget || pendingQuotes.length > 0) && canTalk) {
      setIsEditorFocused(true);
      setActiveBlockIndex(Math.max(0, blocks.length - 1));
      focusNoScroll(textareaRef.current);
    }
  }, [hasReplyTarget, replySeq, replyQuoteText, pendingQuotes.length, canTalk, blocks.length]);

  useEffect(() => {
    if (!attachOpen && !mentionOpen && !slashOpen) return undefined;
    const onDocMouseDown = (e: MouseEvent) => {
      if (capsuleRef.current && !capsuleRef.current.contains(e.target as Node)) {
        setAttachOpen(false); closeMention(); closeSlash();
      }
    };
    document.addEventListener('mousedown', onDocMouseDown);
    return () => document.removeEventListener('mousedown', onDocMouseDown);
  }, [attachOpen, mentionOpen, closeMention, slashOpen, closeSlash]);

  // Keep .gl-scroll bottom clearance synced with real docked composer height so
  // growing multiline drafts, whisper bars, or reply headers never cover bottom posts.
  useEffect(() => {
    const inner = composerInnerRef.current;
    const center = centerContainerRef.current ?? inner?.closest<HTMLElement>('.gl-center') ?? null;
    if (!inner || !center) return undefined;
    let lastH = -1;
    const sync = () => {
      if (isChainMode) return;
      const nextH = Math.ceil(inner.getBoundingClientRect().height);
      if (nextH <= 0 || nextH === lastH) return;
      const delta = lastH > 0 ? nextH - lastH : 0;
      lastH = nextH;
      center.style.setProperty('--cb-composer-height', `${nextH}px`);
      const scroller = scrollContainerRef.current;
      if (delta > 0 && scroller) {
        const distFromBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
        if (distFromBottom <= delta + 48) {
          scroller.scrollTop += delta;
        }
      }
    };
    sync();
    if (typeof ResizeObserver === 'undefined') return undefined;
    const obs = new ResizeObserver(sync);
    obs.observe(inner);
    return () => {
      obs.disconnect();
      center.style.removeProperty('--cb-composer-height');
    };
  }, [canTalk, centerContainerRef, isChainMode, scrollContainerRef, thread.id]);

  useEffect(() => {
    if (!isChainMode) return undefined;
    closeMention(); closeSlash(); setAttachOpen(false);
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (!event.defaultPrevented && event.key === 'Escape') { event.preventDefault(); actions.setThreadFocusSeq(null); }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [actions, isChainMode, closeMention, closeSlash]);

  const { maxPostSeq, postBySeq } = useMemo(() => {
    let max = 0;
    const bySeq = new Map<number, ThreadPostItem>();
    for (const item of thread.items) if (item.type === 'post') { if (item.seq > max) max = item.seq; bySeq.set(item.seq, item); }
    return { maxPostSeq: max, postBySeq: bySeq };
  }, [thread.items]);

  const attachedPathSet = useMemo(() => new Set(attachments.map((a) => a.path)), [attachments]);
  const replyPingEnabled = Boolean(replyTarget && replyTarget.author !== viewer && (replyTarget.pingAuthor ?? true) && !silentMode);

  const { whisperAgents, whisperHumans } = useMemo(() => {
    if (!canTalk || silentMode) return EMPTY_WHISPERS;
    let plan;
    if (pendingQuotes.length > 0 && quoteMode === 'stacked') {
      const stacked = pendingQuotes.map((q) => formatStructuredQuoteBlock(q, ({ author, seq }) => t('quoteBlockHeader', { author, seq }))).join('\n\n');
      plan = computeWakePlan(thread, draft.trim() ? `${stacked}\n\n${draft}` : stacked, viewer, identities, skippedMap);
    } else if (pendingQuotes.length === 0 && replyTarget && replyPingEnabled) {
      const probe = computeWakePlan(thread, draft, viewer, identities, skippedMap);
      const routed = probe.agents.some((a) => a.address === replyTarget.author) || probe.humans.some((h) => h.address === replyTarget.author);
      plan = routed ? probe : computeWakePlan(thread, draft.trim() ? `${formatMentionHandle(replyTarget.author)} ${draft}` : formatMentionHandle(replyTarget.author), viewer, identities, skippedMap);
    } else {
      plan = computeWakePlan(thread, draft, viewer, identities, skippedMap);
    }
    const replyMuted = pendingQuotes.length === 0 && replyTarget !== null && replyTarget.author !== viewer && !(replyTarget.pingAuthor ?? true);
    return {
      whisperAgents: replyMuted ? plan.agents.map((a) => (a.address === replyTarget.author ? { ...a, skipped: true } : a)) : plan.agents,
      whisperHumans: plan.humans
        .filter((h) => h.address !== viewer && (h.reason === 'mention' || h.skipped || Boolean(skippedMap?.[h.address]) || (pendingQuotes.length === 0 && replyTarget?.author === h.address)))
        .map((h) => (replyMuted && replyTarget?.author === h.address ? { ...h, skipped: true } : h)),
    };
  }, [canTalk, draft, identities, pendingQuotes, quoteMode, replyPingEnabled, replyTarget, silentMode, skippedMap, t, thread, viewer]);

  const blockedMentionAgents = useMemo(() => {
    if (!canTalk || silentMode || !draft.trim()) return [];
    const byAddr = new Map(identities.map((id) => [id.address, id]));
    return extractMentions(draft, identities)
      .map((addr) => byAddr.get(addr))
      .filter((id): id is NonNullable<typeof id> => Boolean(id && !isAgentReadyToMention(id) && !skippedMap?.[id.address]));
  }, [canTalk, draft, identities, silentMode, skippedMap]);

  const crossThreadMentionAgents = useMemo(() => {
    if (!canTalk || silentMode || !draft.trim()) return [];
    const byAddr = new Map(identities.map((id) => [id.address, id]));
    return extractMentions(draft, identities)
      .map((addr) => byAddr.get(addr))
      .filter((id): id is NonNullable<typeof id> =>
        Boolean(id && id.kind === 'agent' && !id.archived && id.originThreadId && id.originThreadId !== thread.id),
      );
  }, [canTalk, draft, identities, silentMode, thread.id]);

  const attachTextareaRef = useCallback(
    (el: HTMLTextAreaElement | null) => {
      textareaRef.current = el;
      registerComposerTextarea(el);
    },
    [registerComposerTextarea],
  );

  const chainExitDock = (
    <div className="cb-chain-exit-dock" data-carbon-surface-state={isChainMode ? 'enter' : 'exit'} aria-hidden={!isChainMode}>
      <Button kind="primary" size="2xl" className="cb-chain-exit-btn" renderIcon={Return} tabIndex={isChainMode ? 0 : -1} title={t('exitReplyChainHint')} onClick={() => actions.setThreadFocusSeq(null)}>
        {t('exitReplyChain')}
      </Button>
    </div>
  );

  if (!canTalk) {
    return (
      <div className={`dl-composer-wrap sc-dock-outer${isChainMode ? ' is-chain-mode' : ''}`}>
        <div className="cb-composer-dock-shelf" aria-hidden="true" />
        <div ref={composerInnerRef} className="cb-composer-inner" aria-hidden={isChainMode}>
          <div className="cb-composer-readonly">
            <InlineNotification
              kind="info" lowContrast hideCloseButton title={t(thread.status === 'closed' ? 'closedThreadNotice' : 'readonlyTitle')}
              subtitle={thread.status === 'closed' ? undefined :
                accessProject
                  ? `${formatVisibleAddress(viewer)} ${t('readonlyProjectBefore')} ${accessProject.name} ${t('readonlyProjectMiddle')} ${formatVisibleAddress(accessProject.creator)}${t('readonlyProjectAfter')}`
                  : `${formatVisibleAddress(viewer)} ${t('readonlyNoProject')}`
              }
            />
            {thread.status === 'open' && accessProject && <Button kind="tertiary" size="sm" onClick={() => actions.openProjectDashboard(accessProject.id)}>{t('openProjectPermissions')}</Button>}
          </div>
        </div>
        {chainExitDock}
      </div>
    );
  }

  const targetPost = replyTarget ? (postBySeq.get(replyTarget.seq) ?? null) : null;
  const replySnippetSource = replyTarget?.quoteText ?? (targetPost ? extractPostQuotes(targetPost.body).displayBody || targetPost.body : '');
  const replySnippet = extractPlainSnippet(replySnippetSource, 78);
  const formatQuoteItemBlock = (q: ComposerQuoteItem) => formatStructuredQuoteBlock(q, ({ author, seq }) => t('quoteBlockHeader', { author, seq }));

  const handleDraftChange = (e: ChangeEvent<HTMLTextAreaElement>) => {
    const rawVal = e.target.value, rawCursor = e.target.selectionStart ?? rawVal.length;
    if (isComposingRef.current) { setComposingRawOverride(rawVal); actions.setComposerDraft(thread.id, replaceBlockInDraft(draft, activeBlock, rawVal).nextDraft); return; }
    if (mentionWizard.interceptTextareaChange(rawVal, rawCursor) || slashWizard.interceptTextareaChange(rawVal, rawCursor)) return;
    const settled = ghostCompletion.preprocessChange(rawVal, rawCursor);
    const prettified = prettifyComposerChange(settled.value, settled.cursor);
    const transformed = prettified.value !== rawVal || prettified.cursor !== rawCursor;
    applyActiveBlockText(prettified.value, prettified.cursor, transformed);
  };

  const activateBlock = (idx: number, placeAt: 'start' | 'end' = 'end') => {
    const safeIdx = Math.max(0, Math.min(idx, blocks.length - 1));
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    setComposingRawOverride(null); setActiveBlockIndex(safeIdx); setIsEditorFocused(true);
    pendingLocalCaretRef.current = placeAt === 'start' ? 0 : blocks[safeIdx]!.raw.length;
  };

  const handleTextareaBlur = (e: FocusEvent<HTMLTextAreaElement>) => {
    ghostCompletion.handleBlur();
    if (pointerDownInCapsuleRef.current) return;
    const next = e.relatedTarget as Node | null;
    if ((next && capsuleRef.current?.contains(next)) || mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease) return;
    setComposingRawOverride(null); setIsEditorFocused(false);
  };

  const handleAttachWorkspaceFile = (wf: WorkspaceFile) => {
    const uri = `chobits-file://${wf.path}`;
    const existing = attachments.find((a) => a.uri === uri || a.path === wf.path);
    if (existing) actions.removeComposerAttachment(thread.id, existing.uri);
    else {
      const kind = detectAttachmentKind(wf.path);
      const byteSize = new TextEncoder().encode(wf.content).length;
      actions.addComposerAttachment(thread.id, {
        name: wf.path.split('/').pop() || wf.path,
        uri,
        path: wf.path,
        size: byteSize < 1024 ? `${byteSize} B` : byteSize < 1024 * 1024 ? `${(byteSize / 1024).toFixed(1)} KB` : `${(byteSize / (1024 * 1024)).toFixed(1)} MB`,
        kind,
        isText: kind !== 'image' && kind !== 'binary',
      });
    }
    setAttachOpen(false);
  };

  const handleUploadLocalFiles = async (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return;
    setUploadError(null);
    setUploadingFiles(true);
    try {
      for (const file of Array.from(fileList)) {
        const uploaded = await apiUploadBlob(file, thread.id);
        actions.addComposerAttachment(thread.id, uploaded);
      }
    } catch (err) {
      setUploadError(err instanceof Error ? err.message : String(err));
    } finally {
      setUploadingFiles(false);
      if (fileInputRef.current) fileInputRef.current.value = '';
    }
  };

  const canSubmit = (Boolean(draft.trim()) || pendingQuotes.length > 0 || attachments.length > 0) && blockedMentionAgents.length === 0 && crossThreadMentionAgents.length === 0;

  const handleSubmit = (forceSilent = false) => {
    if (!canSubmit || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    if (!actions.submitPost(thread.id, { silent: forceSilent || silentMode })) return;
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    setComposingRawOverride(null); setActiveBlockIndex(0); setAttachOpen(false);
    if (typeof window !== 'undefined') {
      window.requestAnimationFrame(() => {
        const scroller = scrollContainerRef.current;
        if (!scroller) return;
        if (typeof scroller.scrollTo === 'function') scroller.scrollTo({ top: scroller.scrollHeight, behavior: 'smooth' });
        else scroller.scrollTop = scroller.scrollHeight;
      });
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionWizard.handleTextareaKeyDown(e) || slashWizard.handleTextareaKeyDown(e) || ghostCompletion.handleKeyDown(e)) return;
    if (e.altKey && e.key === 'Enter') { e.preventDefault(); if (canSubmit) handleSubmit(true); else setSilentMode((v) => !v); return; }
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); handleSubmit(false); return; }
    const el = e.currentTarget, selStart = el.selectionStart ?? 0, selEnd = el.selectionEnd ?? selStart;
    if (!isComposingRef.current && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
      if (e.key === 'Backspace' && selStart === 0 && selEnd === 0 && clampedActiveIndex > 0 && activeBlock.start > 0) {
        e.preventDefault(); ghostCompletion.clearGhost();
        const deleteAt = activeBlock.start - 1;
        const nextDraft = draft.slice(0, deleteAt) + draft.slice(activeBlock.start);
        const nextBlocks = splitMarkdownBlocks(nextDraft);
        const nextIdx = findBlockIndexAtOffset(nextBlocks, deleteAt);
        setActiveBlockIndex(nextIdx);
        pendingLocalCaretRef.current = Math.max(0, deleteAt - nextBlocks[nextIdx]!.start);
        actions.setComposerDraft(thread.id, nextDraft);
        return;
      }
      if (e.key === 'ArrowUp' && selStart === selEnd && clampedActiveIndex > 0 && !activeTextareaValue.slice(0, selStart).includes('\n')) {
        e.preventDefault(); activateBlock(clampedActiveIndex - 1, 'end'); return;
      }
      if (e.key === 'ArrowDown' && selStart === selEnd && clampedActiveIndex < blocks.length - 1 && !activeTextareaValue.slice(selStart).includes('\n')) {
        e.preventDefault(); activateBlock(clampedActiveIndex + 1, 'start'); return;
      }
    }
    if (e.key === 'Escape') {
      if (attachOpen) { e.preventDefault(); setAttachOpen(false); }
      else if (replyTarget) { e.preventDefault(); actions.setReplyTarget(thread.id, null); }
      else if (pendingQuotes.length > 0) { e.preventDefault(); actions.clearComposerQuotes(thread.id); }
      else if (silentMode) { e.preventDefault(); setSilentMode(false); }
      else if (!isDraftEmpty && isEditorFocused) { e.preventDefault(); el.blur(); setIsEditorFocused(false); }
    }
  };

  const toggleToolbarWizard = (which: 'mention' | 'slash') => {
    setAttachOpen(false);
    const [target, other] = which === 'mention' ? [mentionWizard, slashWizard] : [slashWizard, mentionWizard];
    other.closeReset();
    if (!showActiveBlockAsTextarea) { activateBlock(blocks.length - 1, 'end'); window.requestAnimationFrame(() => target.toggleAtCursor()); }
    else target.toggleAtCursor();
  };

  const renderWhisperWakeTag = (entry: WakeEntry, kind: 'wake' | 'notify') => {
    const visibleAddress = formatVisibleAddress(entry.address), visibleName = formatVisibleName(entry.address);
    const isReplyAuthorMuted = pendingQuotes.length === 0 && replyTarget?.author === entry.address && !(replyTarget.pingAuthor ?? true);
    const tooltip = entry.skipped
      ? t('unskipTurnTooltip', { address: visibleAddress })
      : `${t('wakeChipTooltip', { action: t(kind === 'wake' ? 'willWakeAction' : 'willNotifyAction'), address: visibleAddress, reason: t(WAKE_REASON_KEY[entry.reason]) })} · ${t('skipTurnTooltip', { address: visibleAddress })}`;
    return (
      <OperationalTag
        key={entry.address} size="sm" type={entry.skipped ? 'gray' : 'cool-gray'}
        text={entry.skipped ? `+ ${visibleName}` : `${visibleName} ×`} title={tooltip}
        onClick={() => isReplyAuthorMuted && replyTarget ? actions.setReplyTarget(thread.id, { ...replyTarget, pingAuthor: true }) : actions.toggleSkipWakeTarget(thread.id, entry.address)}
      />
    );
  };

  const renderRefRow = (key: string, rowCls: string, author: string, seq: number, body: ReactNode, controls: ReactNode) => (
    <div key={key} className={`dl-ref-row ${rowCls}`}>
      <button type="button" className="dl-ref-trigger" onClick={() => actions.setThreadFocusSeq(seq)} title={t('jumpToSeq', { seq })}>
        <Avatar address={author} size="xs" disablePopover />
        <span className="dl-ref-author">{formatVisibleName(author)}</span>
        <span className="dl-ref-seq mono">#{seq}</span>
        {body}
      </button>
      <div className="cb-composer-ref-controls">{controls}</div>
    </div>
  );

  const placeholderText = silentMode ? t('composerPlaceholderSilent', { iid: thread.iid })
    : pendingQuotes.length === 1 ? t('composerPlaceholderQuotesOne', { seq: pendingQuotes[0]!.seq })
      : pendingQuotes.length > 1 ? t('composerPlaceholderQuotesMany', { count: pendingQuotes.length })
        : replyTarget ? t('composerPlaceholderReply', { name: formatVisibleName(replyTarget.author), seq: replyTarget.seq })
          : t('composerPlaceholderDirect', { iid: thread.iid });
  const handleFocus = () => { if (!isEditorFocused) setIsEditorFocused(true); ghostCompletion.handleFocus(); };
  const baseTextareaProps = {
    ref: attachTextareaRef, 'data-composer-input': 'true', rows: 1, 'aria-label': placeholderText,
    value: activeTextareaValue, onChange: handleDraftChange, onKeyDown: handleKeyDown, onFocus: handleFocus, onBlur: handleTextareaBlur,
  };

  return (
    <Layer className={`dl-composer-wrap sc-dock-outer${isChainMode ? ' is-chain-mode' : ''}`}>
      <div className="cb-composer-dock-shelf" aria-hidden="true" />
      <div ref={composerInnerRef} className="cb-composer-inner" aria-hidden={isChainMode}>
        <div className={`cb-composer-shell${silentMode ? ' is-silent-mode' : ''}`}>
          {pendingQuotes.length > 0 ? (
            <div className="dl-refs-stack">
              {pendingQuotes.map((q, idx) =>
                renderRefRow(
                  q.id, idx === 0 ? 'is-first-ref' : 'is-mid-ref', q.author, q.seq,
                  <span className="dl-ref-quote-pill">
                    <span className="dl-ref-quote-mark" aria-hidden="true">&ldquo;</span>
                    <span className="dl-ref-snippet is-explicit-quote">{prettifyPlainTextMentions(q.excerpt, { mode: 'name-only' })}</span>
                    <span className="dl-ref-quote-mark" aria-hidden="true">&rdquo;</span>
                  </span>,
                  <>
                    {quoteMode === 'inline' && <Button kind="ghost" size="sm" renderIcon={Add} onClick={() => actions.insertTextIntoComposer(thread.id, `${formatQuoteItemBlock(q)}\n\n`)}>{t('insertQuoteAtCursor')}</Button>}
                    {idx === pendingQuotes.length - 1 && (
                      <>
                        <Button kind="tertiary" size="sm" onClick={() => actions.setComposerQuoteMode(thread.id, quoteMode === 'stacked' ? 'inline' : 'stacked', formatQuoteItemBlock)} title={t('quoteModeSwitchTitle')}>
                          {t(quoteMode === 'stacked' ? 'quoteModeStackedShort' : 'quoteModeInlineShort')}
                        </Button>
                        {pendingQuotes.length > 1 && <Button kind="ghost" size="sm" onClick={() => actions.clearComposerQuotes(thread.id)}>{t('clearAllQuotes')}</Button>}
                      </>
                    )}
                    <IconButton kind="ghost" size="sm" label={t('removeQuoteAria', { seq: q.seq })} onClick={() => actions.removeComposerQuote(thread.id, q.id)}><Close size={16} /></IconButton>
                  </>,
                ),
              )}
            </div>
          ) : replyTarget ? (
            <div className="dl-refs-stack">
              {renderRefRow(
                'reply-target', 'is-first-ref', replyTarget.author, replyTarget.seq,
                <>
                  {replySnippet && <span className="dl-ref-quote-pill"><span className="dl-ref-snippet">{replySnippet}</span></span>}
                  {replyTarget.seq === maxPostSeq && <Tag type="cool-gray" size="sm">{t('replyFlowAdjacentHint')}</Tag>}
                </>,
                <>
                  {replyTarget.author !== viewer && (
                    <Button
                      kind={replyPingEnabled ? 'tertiary' : 'ghost'} size="sm"
                      onClick={() => { const nextPing = !(replyTarget.pingAuthor ?? true); if (nextPing && silentMode) setSilentMode(false); actions.setReplyTarget(thread.id, { ...replyTarget, pingAuthor: nextPing }); }}
                      title={t('replyPingTooltip', { name: formatVisibleName(replyTarget.author) })}
                    >
                      {t(replyPingEnabled ? 'replyPingOn' : 'replyPingOff')}
                    </Button>
                  )}
                  <Button
                    kind="ghost" size="sm" renderIcon={Quotes} title={t('promoteReplyToQuoteTitle')}
                    onClick={() => {
                      const rawBase = replySnippetSource.trim();
                      const excerpt = prettifyComposerText((rawBase.length <= 180 && !rawBase.includes('```') ? rawBase : extractPlainSnippet(rawBase, 150)) || `#${replyTarget.seq}`);
                      actions.addComposerQuote(thread.id, { seq: replyTarget.seq, author: replyTarget.author, excerpt }, `${formatStructuredQuoteBlock({ author: replyTarget.author, seq: replyTarget.seq, excerpt }, ({ author, seq }) => t('quoteBlockHeader', { author, seq }))}\n\n`);
                    }}
                  >
                    {t('promoteReplyToQuote')}
                  </Button>
                  <IconButton kind="ghost" size="sm" label={t('clearReplyTarget')} onClick={() => actions.setReplyTarget(thread.id, null)}><Close size={16} /></IconButton>
                </>,
              )}
            </div>
          ) : null}

          <div className="dl-row">
            <div className="dl-avatar-col"><Avatar address={viewer} size="sm" disablePopover /></div>
            <div className="dl-main-col">
              <div
                ref={capsuleRef} className="sc-capsule"
                onMouseDownCapture={() => {
                  pointerDownInCapsuleRef.current = true;
                  capsuleTimer.schedule(() => { pointerDownInCapsuleRef.current = false; }, 0);
                }}
              >
                <MentionCompletionMenu {...mentionWizard.menuProps} testIdPrefix="reply-completion" />
                <SlashCommandMenu {...slashWizard.menuProps} testIdPrefix="reply-slash" />

                {attachments.length > 0 && (
                  <div className="cb-composer-atts">
                    {attachments.map((att) => (
                      <DismissibleTag
                        key={att.uri} size="sm" type="cool-gray" text={att.path}
                        title={t('removeAttachmentAria', { path: att.path })}
                        dismissTooltipLabel={t('removeAttachmentAria', { path: att.path })}
                        onClose={() => actions.removeComposerAttachment(thread.id, att.uri)}
                      />
                    ))}
                  </div>
                )}

                <div className={`cb-composer-input-row${blocks.length > 1 || draft.includes('\n') ? ' is-multiline' : ''}`}>
                  <div className="gl-editor-body" onClick={(e) => { if (e.target === e.currentTarget && !showActiveBlockAsTextarea) activateBlock(blocks.length - 1, 'end'); }}>
                    {blocks.map((blk) => {
                      if (showActiveBlockAsTextarea && blk.index === clampedActiveIndex) {
                        return (
                          <div key="active-editor-block" className="cb-live-active-block">
                            <GhostMirrorOverlay
                              text={activeTextareaValue} cursor={ghostCompletion.cursor} ghostSuffix={ghostCompletion.ghostSuffix}
                              mirrorRef={ghostCompletion.mirrorRef}
                              className={`cb-composer-ghost-mirror${isActiveCodeFence ? ' is-code-fence' : ''}`}
                              testId="reply-composer-ghost"
                            />
                            <textarea
                              {...baseTextareaProps}
                              className={`cb-composer-textarea${isActiveCodeFence ? ' is-code-fence' : ''}`}
                              onMouseDown={() => { if (mentionWizard.isOpen) mentionWizard.closeReset(); if (slashWizard.isOpen) slashWizard.closeReset(); }}
                              onSelect={ghostCompletion.handleSelect} onScroll={ghostCompletion.handleScroll}
                              onCompositionStart={() => { isComposingRef.current = true; ghostCompletion.handleCompositionStart(); }}
                              onCompositionEnd={(e) => {
                                isComposingRef.current = false; ghostCompletion.handleCompositionEnd();
                                const val = e.currentTarget.value;
                                const prettified = prettifyComposerChange(val, e.currentTarget.selectionStart ?? val.length);
                                applyActiveBlockText(prettified.value, prettified.cursor);
                              }}
                              placeholder={blk.index === 0 && blocks.length === 1 ? placeholderText : ''}
                            />
                          </div>
                        );
                      }
                      if (!blk.raw.trim()) return null;
                      return (
                        <div
                          key={`md-block-${blk.index}-${blk.start}`} className="cb-live-md-block" data-live-md-block={blk.index}
                          onClick={(e) => {
                            if ((e.target as HTMLElement | null)?.closest('a, button')) return;
                            if (typeof window !== 'undefined' && (window.getSelection()?.toString().length ?? 0) > 0) return;
                            activateBlock(blk.index, 'end');
                          }}
                        >
                          <MarkdownBody
                            text={blk.raw} attachments={attachments} mode="streaming"
                            onOpenFile={(path) => actions.openAttachmentInEditor(thread.id, path)}
                            onJumpSeq={(seq) => actions.setThreadFocusSeq(seq)}
                            onOpenChain={(seq) => actions.setThreadFocusSeq(seq)}
                            openChainLabel={t('viewChain')}
                          />
                        </div>
                      );
                    })}
                    {!showActiveBlockAsTextarea && (
                      <div className="cb-live-active-block is-dormant">
                        <textarea {...baseTextareaProps} className="cb-composer-textarea" />
                      </div>
                    )}
                  </div>

                  <div className="cb-composer-tools">
                    <input
                      ref={fileInputRef}
                      type="file"
                      multiple
                      hidden
                      aria-hidden="true"
                      onChange={(e) => void handleUploadLocalFiles(e.target.files)}
                    />
                    <IconButton kind={mentionWizard.isOpen ? 'tertiary' : 'ghost'} size="sm" label={t('btnMention')} onClick={() => toggleToolbarWizard('mention')}><At size={16} /></IconButton>
                    <IconButton kind={slashWizard.isOpen ? 'tertiary' : 'ghost'} size="sm" label={t('btnInsertSecret')} onClick={() => toggleToolbarWizard('slash')}><Locked size={16} /></IconButton>
                    <IconButton
                      kind="ghost"
                      size="sm"
                      disabled={uploadingFiles}
                      label={uploadingFiles ? t('uploadingFile') : t('btnUploadFile')}
                      onClick={() => fileInputRef.current?.click()}
                    >
                      <Upload size={16} />
                    </IconButton>
                    {attachOpen ? (
                      <Popover open align="top-end" onRequestClose={() => setAttachOpen(false)}>
                        <IconButton kind="tertiary" size="sm" label={t('btnAttachWorkspaceFile')} onClick={() => { mentionWizard.closeReset(); setAttachOpen(false); }}>
                          <AttachmentIcon size={16} />
                        </IconButton>
                        <PopoverContent>
                          <div className="cb-attach-popover-content">
                            {workspaceFiles.length === 0 ? (
                              <div className="cb-empty-hint">{t('noWorkspaceFiles')}</div>
                            ) : (
                              workspaceFiles.map((wf) => {
                                const attached = attachedPathSet.has(wf.path);
                                return (
                                  <button key={wf.path} type="button" className={`cb-attach-option${attached ? ' is-active' : ''}`} onClick={() => handleAttachWorkspaceFile(wf)}>
                                    <code className="cb-attach-path mono">chobits-file://{wf.path}</code>
                                    {attached && <Checkmark size={14} aria-hidden="true" />}
                                  </button>
                                );
                              })
                            )}
                          </div>
                        </PopoverContent>
                      </Popover>
                    ) : (
                      <IconButton kind={attachments.length > 0 ? 'tertiary' : 'ghost'} size="sm" label={t('btnAttachWorkspaceFile')} onClick={() => { mentionWizard.closeReset(); void actions.loadThreadWorkspace(thread.id); setAttachOpen(true); }}>
                        <AttachmentIcon size={16} />
                      </IconButton>
                    )}
                    <IconButton kind={silentMode ? 'tertiary' : 'ghost'} size="sm" label={t('silentModeTitle')} aria-pressed={silentMode} onClick={() => setSilentMode((v) => !v)}><NotificationOff size={16} /></IconButton>
                    <Button kind="primary" size="sm" renderIcon={SendAlt} disabled={!canSubmit || uploadingFiles} onClick={() => handleSubmit(false)}>{t('sendMessage')}</Button>
                  </div>
                </div>
                {blockedMentionAgents.length > 0 && (
                  <InlineNotification
                    kind="warning"
                    lowContrast
                    hideCloseButton
                    title={t('agentNotReadyMentionBlocked', { agents: blockedMentionAgents.map((a) => `@${a.displayName}`).join(', ') })}
                    subtitle={blockedMentionAgents.map((a) => a.readinessReason).filter(Boolean).join(' · ') || undefined}
                  />
                )}
                {crossThreadMentionAgents.length > 0 && (
                  <InlineNotification
                    kind="warning"
                    lowContrast
                    hideCloseButton
                    title={t('agentCrossThreadMentionBlocked', { agents: crossThreadMentionAgents.map((a) => `@${a.displayName}`).join(', ') })}
                  />
                )}
                {uploadError && (
                  <InlineNotification
                    kind="error"
                    lowContrast
                    title={t('uploadFileError', { error: uploadError })}
                    onCloseButtonClick={() => setUploadError(null)}
                  />
                )}
              </div>

              {silentMode ? (
                <div className="cb-whisper-bar">
                  <div className="cb-whisper-left is-silent-notice"><NotificationOff size={14} aria-hidden="true" /><span>{t('silentWhisperNotice')}</span></div>
                  <span className="cb-whisper-hint">{t('silentWhisperShortcut')}</span>
                </div>
              ) : (whisperAgents.length > 0 || whisperHumans.length > 0) ? (
                <div className="cb-whisper-bar">
                  <div className="cb-whisper-left">
                    {whisperAgents.length > 0 && (
                      <>
                        <span className="cb-whisper-label"><Flash size={14} aria-hidden="true" /><span>{t('wakesWhisperLabel')}</span></span>
                        {whisperAgents.map((entry) => renderWhisperWakeTag(entry, 'wake'))}
                      </>
                    )}
                    {whisperHumans.length > 0 && (
                      <>
                        <span className="cb-whisper-label">{t('pingsWhisperLabel')}</span>
                        {whisperHumans.map((entry) => renderWhisperWakeTag(entry, 'notify'))}
                      </>
                    )}
                  </div>
                  <span className="cb-whisper-hint">{t('composerShortcutWhisper')}</span>
                </div>
              ) : null}
            </div>
          </div>
        </div>
      </div>
      {chainExitDock}
    </Layer>
  );
});
