import {
  memo, useCallback, useEffect, useMemo, useRef, useState,
  type ClipboardEvent, type DragEvent, type KeyboardEvent, type MouseEvent as ReactMouseEvent, type ReactNode,
} from 'react';
import {
  Button, InlineNotification, Layer,
  Popover, PopoverContent,
} from '@carbon/react';
import { FastIconButton as IconButton, FastOperationalTag as OperationalTag } from '../../components/FastCarbon';
import {
  Add, ArrowUp, At, Attachment as AttachmentIcon, ChevronUp, Close, Flash, FolderOpen,
  Locked, NotificationOff, Return, SendAlt, View,
} from '@carbon/icons-react';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { apiUploadBlob } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { shallowEqual, useStudioActions, useStudioChannelSelector, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { computeWakePlan, extractMentions, isAgentReadyToMention } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { focusNoScroll, useIsomorphicLayoutEffect } from '../../components/completionPopup';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { DraftSecretGrants, SlashCommandMenu, useSlashCommandWizard } from '../../components/SlashCommandWizard';
import { useDraftSecretGrants } from '../../lib/secretLeaseTokens';
import { GhostMirrorOverlay, useGhostWordCompletion, type GhostWordCompletionBinding } from '../../components/useGhostWordCompletion';
import { buildBatchProgress, UploadProgressBar, type UploadBatchProgress } from '../../components/UploadProgressBar';
import { formatSize } from '../../files/paths';
import { useI18n, useSliceT } from '../../i18n/index';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle, formatVisibleAddress, formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { MarkdownBody } from '../../lib/markdownRenderer';
import { rememberStagedMediaBlob } from '../../lib/mediaPreview';
import { runProgrammaticScroll, scrollElementToTop } from '../../lib/programmaticScroll';
import { extractPlainSnippet, extractPostQuotes, formatStructuredQuoteBlock } from '../../lib/threadStream';
import type { ThreadNavigation } from './ThreadTimeline';
import { useIsMobileViewport } from '../../lib/panelSizing';
import { useComposerTypeToFocus } from '../../lib/useComposerTypeToFocus';
import { useComposerCollapse } from '../../lib/useComposerCollapse';
import { extractSiteFromAddress, formatWorkspaceLink } from '../../lib/workspaceLink';
import type { Attachment, ComposerQuoteItem, Thread, WakeEntry, WorkspaceFile } from '../../types/models';
import { ComposerAttachments } from './ComposerAttachments';
import { PostAttachments } from './PostAttachments';
import '../../styles/carbon-tooltip.scss';
import './thread.scss';

export interface ComposerProps { thread: Thread; navigation?: ThreadNavigation | null; }

const EMPTY_ATTACHMENTS: Attachment[] = [];
const EMPTY_QUOTES: ComposerQuoteItem[] = [];
const EMPTY_FILES: WorkspaceFile[] = [];
const EMPTY_WHISPERS = { whisperAgents: [] as WakeEntry[], whisperHumans: [] as WakeEntry[] };
const MIN_TEXTAREA_HEIGHT = 80;
const MAX_TEXTAREA_HEIGHT = 208;
const COLLAPSED_RESTORE_FALLBACK_PX = 64;
const WAKE_REASON_KEY: Record<WakeEntry['reason'], 'reasonMention' | 'reasonAutoSubscribe' | 'reasonSubscriber'> = {
  mention: 'reasonMention', 'auto-subscribe': 'reasonAutoSubscribe', subscriber: 'reasonSubscriber',
};

export const Composer = memo(function Composer({ thread, navigation }: ComposerProps) {
  const draft = useStudioChannelSelector('draft', (s) => s.composerDraftByThread[thread.id] ?? '');
  const {
    viewer, completionModel, identities, attachments, replyTarget, pendingQuotes,
    quoteMode, workspaceFiles, skippedMap, threadFocusSeq, composerFocusNonce, canTalk, accessProject,
  } = useStudioSelector((s) => {
    const access = s.getThreadAccess(thread);
    return {
      viewer: s.viewer, completionModel: s.completionModel, identities: s.identities,
      attachments: s.composerAttachmentsByThread[thread.id] ?? EMPTY_ATTACHMENTS,
      replyTarget: s.replyTargetByThread[thread.id] ?? null,
      pendingQuotes: s.composerQuotesByThread[thread.id] ?? EMPTY_QUOTES,
      quoteMode: s.composerQuoteModeByThread[thread.id] ?? 'stacked',
      workspaceFiles: s.filesByThread[thread.id] ?? EMPTY_FILES,
      skippedMap: s.skippedWakeByThread[thread.id],
      threadFocusSeq: s.threadFocusSeq,
      composerFocusNonce: s.composerFocusRequestByThread[thread.id] ?? 0,
      canTalk: thread.status === 'open' && access.canTalk, accessProject: access.project,
    };
  }, shallowEqual);
  const actions = useStudioActions();
  const { locale, tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const workspacePending = useStudioSelector((s) => s.workspaceLoad?.[thread.id]?.pending);
  const workspaceError = useStudioSelector((s) => s.workspaceLoad?.[thread.id]?.error);

  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const capsuleRef = useRef<HTMLDivElement | null>(null);
  const composerInnerRef = useRef<HTMLDivElement | null>(null);
  const restoreDockRef = useRef<HTMLDivElement | null>(null);
  const lastComposerHeightRef = useRef(-1);
  const isComposingRef = useRef(false);
  const ghostRef = useRef<GhostWordCompletionBinding | null>(null);
  const sizeStateRef = useRef({ height: -1, val: '' });
  const submitSeqRef = useRef(0);
  const [previewOpen, setPreviewOpen] = useState(false);
  const [wsLinkOpen, setWsLinkOpen] = useState(false);
  const [uploadingFiles, setUploadingFiles] = useState(false);
  const [uploadProgress, setUploadProgress] = useState<UploadBatchProgress | null>(null);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [failedAttachFiles, setFailedAttachFiles] = useState<File[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);
  const attachDeviceInputRef = useRef<HTMLInputElement | null>(null);
  const [silentMode, setSilentMode] = useState(false);

  const isChainMode = threadFocusSeq !== null;
  const grants = useDraftSecretGrants(thread.id);
  const setDraft = useCallback((text: string) => actions.setComposerDraft(thread.id, text), [actions, thread.id]);

  const mentionWizardRef = useRef<{ closeReset: () => void } | null>(null);
  const slashWizardRef = useRef<{ closeReset: () => void } | null>(null);
  const onCaretRestored = useCallback(() => { ghostRef.current?.handleSelect(); }, []);
  const beforeOpenWizard = (other: { closeReset: () => void } | null) => {
    other?.closeReset(); ghostRef.current?.clearGhost(); setWsLinkOpen(false); setPreviewOpen(false);
  };
  const sharedWizardOpts = { text: draft, onChangeText: setDraft, textareaRef, anchorContainerRef: capsuleRef, placement: 'above-container' as const, active: canTalk && !isChainMode, onCaretRestored };

  const mentionWizard = useMentionCompletionWizard({ ...sharedWizardOpts, originThread: thread, onBeforeOpen: () => beforeOpenWizard(slashWizardRef.current) });
  const slashWizard = useSlashCommandWizard({ ...sharedWizardOpts, threadId: thread.id, onBeforeOpen: () => beforeOpenWizard(mentionWizardRef.current) });

  const ghostCompletion = useGhostWordCompletion({
    text: draft, viewerScope: viewer, completionModel, textareaRef,
    disabled: mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease || wsLinkOpen || previewOpen || isChainMode,
    onApplyText: setDraft,
    interceptChange: (value, cursor) => mentionWizard.interceptTextareaChange(value, cursor) || slashWizard.interceptTextareaChange(value, cursor),
  });

  useIsomorphicLayoutEffect(() => {
    mentionWizardRef.current = mentionWizard;
    slashWizardRef.current = slashWizard;
    ghostRef.current = ghostCompletion;
  });

  const { centerContainerRef, scrollContainerRef } = useStudioDom();
  const hasReplyTarget = Boolean(replyTarget);
  const replySeq = replyTarget?.seq;
  const mentionOpen = mentionWizard.isOpen;
  const closeMention = mentionWizard.closeReset;
  const slashOpen = slashWizard.isOpen;
  const closeSlash = slashWizard.closeReset;

  const getScroller = useCallback(
    () =>
      scrollContainerRef.current ??
      centerContainerRef.current?.querySelector<HTMLElement>(':scope > .gl-scroll') ??
      composerInnerRef.current?.closest<HTMLElement>('.gl-center')?.querySelector<HTMLElement>(':scope > .gl-scroll') ??
      null,
    [centerContainerRef, scrollContainerRef],
  );

  const isMobile = useIsMobileViewport();
  const {
    isCollapsed,
    destination,
    restore: handleRestoreComposer,
  } = useComposerCollapse({
    hasNewer: navigation?.hasNewer ?? false,
    threadId: thread.id,
    canTalk,
    isChainMode,
    focusIntentNonce: composerFocusNonce,
    getScroller,
    composerInnerRef,
    textareaRef,
    canAutoCollapse: () => {
      if (!isMobile && textareaRef.current === document.activeElement) return false;
      if (
        mentionOpen ||
        slashOpen ||
        wsLinkOpen ||
        previewOpen ||
        uploadingFiles ||
        submitting ||
        dragActive ||
        isComposingRef.current
      ) {
        return false;
      }
      if (typeof document !== 'undefined' && document.documentElement.getAttribute('data-vv-keyboard') === 'true') {
        return false;
      }
      return true;
    },
  });

  useComposerTypeToFocus({ enabled: !isMobile && isCollapsed, restore: handleRestoreComposer });

  useIsomorphicLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const sz = sizeStateRef.current;
    const val = draft;
    if (!val.includes('\n') && val.length < 45) {
      if (sz.height !== MIN_TEXTAREA_HEIGHT) {
        el.style.height = `${MIN_TEXTAREA_HEIGHT}px`;
        sz.height = MIN_TEXTAREA_HEIGHT;
      }
      sz.val = val;
    } else {
      const shrank = val.length < sz.val.length;
      sz.val = val;
      if (shrank || sz.height < MAX_TEXTAREA_HEIGHT) {
        if (shrank && sz.height > MIN_TEXTAREA_HEIGHT) el.style.height = `${MIN_TEXTAREA_HEIGHT}px`;
        const nextH = Math.min(MAX_TEXTAREA_HEIGHT, Math.max(MIN_TEXTAREA_HEIGHT, el.scrollHeight));
        if (nextH !== sz.height || (shrank && sz.height > MIN_TEXTAREA_HEIGHT)) {
          el.style.height = `${nextH}px`;
          sz.height = nextH;
        }
      }
    }
  }, [draft]);

  useEffect(() => {
    submitSeqRef.current += 1;
    setSubmitError(null);
    setSubmitting(false);
  }, [thread.id]);

  useEffect(() => {
    if (!wsLinkOpen && !mentionOpen && !slashOpen) return undefined;
    const onDocMouseDown = (e: MouseEvent) => {
      if (capsuleRef.current && !capsuleRef.current.contains(e.target as Node)) {
        setWsLinkOpen(false); closeMention(); closeSlash();
      }
    };
    document.addEventListener('mousedown', onDocMouseDown);
    return () => document.removeEventListener('mousedown', onDocMouseDown);
  }, [wsLinkOpen, mentionOpen, closeMention, slashOpen, closeSlash]);

  useEffect(() => {
    const inner = composerInnerRef.current;
    const center = centerContainerRef.current ?? inner?.closest<HTMLElement>('.gl-center') ?? null;
    if (!inner || !center) return undefined;
    const sync = () => {
      if (isChainMode) return;
      const nextH = isCollapsed
        ? restoreDockRef.current?.offsetHeight || COLLAPSED_RESTORE_FALLBACK_PX
        : inner.offsetHeight;
      if (nextH <= 0 || nextH === lastComposerHeightRef.current) return;
      const prevH = lastComposerHeightRef.current;
      const delta = prevH > 0 ? nextH - prevH : 0;
      lastComposerHeightRef.current = nextH;
      center.style.setProperty('--cb-composer-height', `${nextH}px`);
      const scroller = getScroller();
      if (!isCollapsed && delta > 0 && scroller) {
        const distFromBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight;
        if (distFromBottom <= delta + 48) {
          runProgrammaticScroll(scroller, () => {
            scroller.scrollTop += delta;
          });
        }
      }
    };
    sync();
    if (typeof ResizeObserver === 'undefined') return undefined;
    const obs = new ResizeObserver(sync);
    obs.observe(inner);
    if (restoreDockRef.current) obs.observe(restoreDockRef.current);
    return () => {
      obs.disconnect();
    };
  }, [canTalk, centerContainerRef, getScroller, isChainMode, isCollapsed, thread.id]);

  useEffect(() => {
    const center = centerContainerRef.current ?? composerInnerRef.current?.closest<HTMLElement>('.gl-center') ?? null;
    return () => {
      lastComposerHeightRef.current = -1;
      center?.style.removeProperty('--cb-composer-height');
    };
  }, [centerContainerRef, thread.id]);

  useEffect(() => {
    if (!isChainMode) return undefined;
    closeMention(); closeSlash(); setWsLinkOpen(false);
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (!event.defaultPrevented && event.key === 'Escape') { event.preventDefault(); actions.setThreadFocusSeq(null); }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [actions, isChainMode, closeMention, closeSlash]);

  const targetPost = useMemo(() => {
    if (replySeq == null) return null;
    const direct = thread.items[replySeq - 1];
    if (direct?.type === 'post' && direct.seq === replySeq) return direct;
    for (let i = thread.items.length - 1; i >= 0; i--) {
      const item = thread.items[i]!;
      if (item.type === 'post' && item.seq === replySeq) return item;
    }
    return null;
  }, [thread.items, replySeq]);

  const { whisperAgents, whisperHumans } = useMemo(() => {
    if (!canTalk || silentMode) return EMPTY_WHISPERS;
    let plan;
    if (pendingQuotes.length > 0 && quoteMode === 'stacked') {
      const stacked = pendingQuotes.map((q) => formatStructuredQuoteBlock(q, ({ author, seq }) => t('quoteBlockHeader', { author, seq }))).join('\n\n');
      plan = computeWakePlan(thread, draft.trim() ? `${stacked}\n\n${draft}` : stacked, viewer, identities, skippedMap);
    } else if (pendingQuotes.length === 0 && replyTarget && replyTarget.author !== viewer) {
      const probe = computeWakePlan(thread, draft, viewer, identities, skippedMap);
      const routed = probe.agents.some((a) => a.address === replyTarget.author) || probe.humans.some((h) => h.address === replyTarget.author);
      plan = routed ? probe : computeWakePlan(thread, draft.trim() ? `${formatMentionHandle(replyTarget.author)} ${draft}` : formatMentionHandle(replyTarget.author), viewer, identities, skippedMap);
    } else {
      plan = computeWakePlan(thread, draft, viewer, identities, skippedMap);
    }
    return {
      whisperAgents: plan.agents,
      whisperHumans: plan.humans.filter(
        (h) => h.address !== viewer && (h.reason === 'mention' || h.skipped || Boolean(skippedMap?.[h.address]) || (pendingQuotes.length === 0 && replyTarget?.author === h.address)),
      ),
    };
  }, [canTalk, draft, identities, pendingQuotes, quoteMode, replyTarget, silentMode, skippedMap, t, thread, viewer]);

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

  const handleJump = useCallback((e: ReactMouseEvent<HTMLButtonElement>) => {
    if (destination === 'latest' && navigation) {
      navigation.jumpLatest();
      if (e.detail > 0) e.currentTarget.blur();
      handleRestoreComposer({ focus: e.detail === 0 });
      return;
    }
    if (destination !== 'top') return;
    if (e.detail > 0) e.currentTarget.blur();
    const scroller = getScroller();
    if (scroller) scrollElementToTop(scroller);
  }, [destination, getScroller, handleRestoreComposer, navigation]);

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

  const replySnippetSource = replyTarget?.quoteText ?? (targetPost ? extractPostQuotes(targetPost.body).displayBody || targetPost.body : '');
  const replySnippet = extractPlainSnippet(replySnippetSource, 78);
  const formatQuoteItemBlock = (q: ComposerQuoteItem) => formatStructuredQuoteBlock(q, ({ author, seq }) => t('quoteBlockHeader', { author, seq }));

  /** Insert a live `file:///<relative-path>` workspace link into the draft (zero copy / zero Share Server call). */
  const handleInsertWorkspaceLink = (wf: WorkspaceFile) => {
    setWsLinkOpen(false);
    actions.insertTextIntoComposer(thread.id, `${formatWorkspaceLink(wf.path)} `);
  };

  /** Stage device files as immutable thread attachments on the Share Server (`POST /api/v1/blobs`). */
  const handleAttachDeviceFiles = async (files: readonly File[] | FileList | null) => {
    const list = files ? Array.from(files) : [];
    if (uploadingFiles || list.length === 0) return;
    setWsLinkOpen(false);
    setUploadError(null);
    setFailedAttachFiles([]);
    setUploadingFiles(true);
    const failed: File[] = [];
    let firstErr: unknown = null;
    const totalBatchBytes = list.reduce((sum, file) => sum + file.size, 0);
    let completedBytes = 0;
    try {
      for (let i = 0; i < list.length; i += 1) {
        const file = list[i]!;
        const fileName = file.name || 'upload.bin';
        const baseCompleted = completedBytes;
        setUploadProgress(buildBatchProgress({
          fileName,
          fileIndex: i + 1,
          totalFiles: list.length,
          completedBytes: baseCompleted,
          totalBatchBytes,
          fileProgress: { phase: 'hashing', loaded: 0, total: file.size, percent: 0 },
        }));
        try {
          const uploaded = await apiUploadBlob(file, thread.id, {
            onProgress: (fileProgress) => {
              setUploadProgress(buildBatchProgress({
                fileName,
                fileIndex: i + 1,
                totalFiles: list.length,
                completedBytes: baseCompleted,
                totalBatchBytes,
                fileProgress,
              }));
            },
          });
          if (uploaded.sha256) rememberStagedMediaBlob(uploaded.sha256, file);
          actions.addComposerAttachment(thread.id, uploaded);
        } catch (err) {
          if (!firstErr) firstErr = err;
          failed.push(file);
        } finally {
          completedBytes += file.size;
        }
      }
      if (failed.length > 0 && firstErr) {
        setFailedAttachFiles(failed);
        setUploadError(formatServiceErrorMessage(firstErr, locale));
      }
    } finally {
      setUploadingFiles(false);
      setUploadProgress(null);
      if (attachDeviceInputRef.current) attachDeviceInputRef.current.value = '';
    }
  };

  const handleCapsuleDragOver = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.types.includes('Files')) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
    if (!dragActive) setDragActive(true);
  };

  const handleCapsuleDragLeave = (e: DragEvent<HTMLDivElement>) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDragActive(false);
  };

  const handleCapsuleDrop = (e: DragEvent<HTMLDivElement>) => {
    setDragActive(false);
    if (!e.dataTransfer.files || e.dataTransfer.files.length === 0) return;
    e.preventDefault();
    void handleAttachDeviceFiles(e.dataTransfer.files);
  };

  const handleTextareaPaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const pastedFiles: File[] = [];
    if (e.clipboardData?.files?.length) {
      pastedFiles.push(...Array.from(e.clipboardData.files));
    } else if (e.clipboardData?.items?.length) {
      for (const item of Array.from(e.clipboardData.items)) {
        if (item.kind === 'file') {
          const f = item.getAsFile();
          if (f) pastedFiles.push(f);
        }
      }
    }
    if (pastedFiles.length > 0) {
      e.preventDefault();
      void handleAttachDeviceFiles(pastedFiles);
    }
  };

  const canSubmit = (Boolean(draft.trim()) || pendingQuotes.length > 0 || attachments.length > 0 || grants.length > 0) && blockedMentionAgents.length === 0 && crossThreadMentionAgents.length === 0;

  const handleSubmit = async (forceSilent = false) => {
    if (!canSubmit || submitting || uploadingFiles || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    const reqId = ++submitSeqRef.current;
    setSubmitting(true);
    setSubmitError(null);
    const res = await actions.submitPost(thread.id, { silent: forceSilent || silentMode });
    if (submitSeqRef.current !== reqId) return;
    setSubmitting(false);
    if (!res.ok) {
      if (res.error) setSubmitError(res.error);
      return;
    }
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    setPreviewOpen(false); setWsLinkOpen(false);
    if (typeof window !== 'undefined') {
      window.requestAnimationFrame(() => {
        const scroller = getScroller();
        if (!scroller) return;
        const targetTop = scroller.scrollHeight;
        runProgrammaticScroll(
          scroller,
          () => {
            if (typeof scroller.scrollTo === 'function') scroller.scrollTo({ top: targetTop, behavior: 'smooth' });
            else scroller.scrollTop = targetTop;
          },
          { smooth: typeof scroller.scrollTo === 'function', targetTop },
        );
      });
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (ghostCompletion.handleKeyDown(e) || mentionWizard.handleTextareaKeyDown(e) || slashWizard.handleTextareaKeyDown(e)) return;
    if (e.altKey && e.key === 'Enter') { e.preventDefault(); if (canSubmit) void handleSubmit(true); else setSilentMode((v) => !v); return; }
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); void handleSubmit(false); return; }
    if (e.key === 'Escape') {
      if (wsLinkOpen) { e.preventDefault(); setWsLinkOpen(false); }
      else if (replyTarget) { e.preventDefault(); actions.setReplyTarget(thread.id, null); }
      else if (pendingQuotes.length > 0) { e.preventDefault(); actions.clearComposerQuotes(thread.id); }
      else if (silentMode) { e.preventDefault(); setSilentMode(false); }
      else if (!isMobile || draft.trim()) { e.preventDefault(); e.currentTarget.blur(); }
    }
  };

  const toggleToolbarWizard = (which: 'mention' | 'slash') => {
    setWsLinkOpen(false);
    const [target, other] = which === 'mention' ? [mentionWizard, slashWizard] : [slashWizard, mentionWizard];
    other.closeReset();
    target.toggleAtCursor();
  };

  const renderWhisperWakeTag = (entry: WakeEntry, kind: 'wake' | 'notify') => {
    const visibleAddress = formatVisibleAddress(entry.address), visibleName = formatVisibleName(entry.address);
    const tooltip = entry.skipped
      ? t('unskipTurnTooltip', { address: visibleAddress })
      : `${t('wakeChipTooltip', { action: t(kind === 'wake' ? 'willWakeAction' : 'willNotifyAction'), address: visibleAddress, reason: t(WAKE_REASON_KEY[entry.reason]) })} · ${t('skipTurnTooltip', { address: visibleAddress })}`;
    return (
      <OperationalTag
        key={entry.address} size="sm" type={entry.skipped ? 'gray' : 'cool-gray'}
        text={entry.skipped ? `+ ${visibleName}` : `${visibleName} ×`} title={tooltip}
        onClick={() => actions.toggleSkipWakeTarget(thread.id, entry.address)}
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
  const viewerSite = extractSiteFromAddress(viewer);
  const hasUnsentContent =
    Boolean(draft.trim()) ||
    attachments.length > 0 ||
    grants.length > 0 ||
    hasReplyTarget ||
    pendingQuotes.length > 0;

  const showJump = destination === 'top' || (destination === 'latest' && !!navigation);
  const jumpLabel = t(destination === 'latest' ? 'jumpLatest' : 'scrollToTopBtn');

  const restoreDock = (
    <div
      ref={restoreDockRef}
      className={`cb-composer-restore-dock${isMobile ? '' : ' is-wide'}`}
      data-carbon-surface-state={isCollapsed ? 'enter' : 'exit'}
      aria-hidden={!isCollapsed}
    >
      <div className="cb-composer-restore-island">
        {!isMobile && (
          <div className="dl-avatar-col" aria-hidden="true"><Avatar address={viewer} size="md" disablePopover /></div>
        )}
        <button
          type="button"
          className="cb-composer-restore-btn"
          aria-label={t(hasUnsentContent ? 'restoreComposerDraftBtn' : 'restoreComposerHint')}
          tabIndex={isCollapsed ? 0 : -1}
          title={t('restoreComposerHint')}
          data-testid="composer-restore-btn"
          onClick={(e) => {
            const focus = !isMobile || e.detail === 0;
            if (!focus) e.currentTarget.blur();
            handleRestoreComposer({ focus });
          }}
        >
          {hasUnsentContent && <span className="cb-composer-restore-dot" aria-hidden="true" />}
          {isMobile ? (
            <><ChevronUp size={16} aria-hidden="true" />{t('restoreComposerBtn')}</>
          ) : (
            <span className={draft.trim() ? 'has-draft' : undefined}>{draft.trim() || t('collapsedComposerPlaceholder')}</span>
          )}
        </button>
        <div
          className={`cb-composer-jump-slot${showJump ? '' : ' is-hidden'}`}
          aria-hidden={!showJump}
        >
          <button
            type="button"
            className="cb-composer-jump-btn"
            aria-label={jumpLabel}
            tabIndex={showJump ? 0 : -1}
            title={jumpLabel}
            data-destination={destination}
            data-testid="composer-jump-btn"
            onClick={handleJump}
          >
            <ArrowUp size={18} aria-hidden="true" />
          </button>
        </div>
      </div>
    </div>
  );

  return (
    <Layer className={`dl-composer-wrap sc-dock-outer${isChainMode ? ' is-chain-mode' : ''}${isCollapsed ? (isMobile ? ' is-mobile-collapsed' : ' is-desktop-collapsed') : ''}`}>
      <div className="cb-composer-dock-shelf" aria-hidden="true" />
      <div ref={composerInnerRef} className="cb-composer-inner" aria-hidden={isChainMode || isCollapsed}>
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
                replySnippet ? <span className="dl-ref-quote-pill"><span className="dl-ref-snippet">{replySnippet}</span></span> : null,
                <IconButton kind="ghost" size="sm" label={t('clearReplyTarget')} onClick={() => actions.setReplyTarget(thread.id, null)}><Close size={16} /></IconButton>,
              )}
            </div>
          ) : null}

          <div className="dl-row">
            <div className="dl-avatar-col"><Avatar address={viewer} size="md" disablePopover /></div>
            <div className="dl-main-col">
              <div
                ref={capsuleRef}
                className={`sc-capsule${dragActive ? ' is-drag-over' : ''}`}
                onDragOver={handleCapsuleDragOver}
                onDragLeave={handleCapsuleDragLeave}
                onDrop={handleCapsuleDrop}
              >
                <MentionCompletionMenu {...mentionWizard.menuProps} testIdPrefix="reply-completion" />
                <SlashCommandMenu {...slashWizard.menuProps} testIdPrefix="reply-slash" />
                <DraftSecretGrants threadId={thread.id} grants={grants} />

                <ComposerAttachments
                  attachments={attachments}
                  draftText={draft}
                  threadId={thread.id}
                  showImagePreviews={!previewOpen}
                  tagLabel="path"
                  className="cb-composer-atts"
                  onRemoveAttachment={(uri) => actions.removeComposerAttachment(thread.id, uri)}
                  onError={(err) => setUploadError(err.message)}
                />

                {previewOpen && (
                  <div className="cb-composer-preview" role="region" aria-label={t('tabPreview')} tabIndex={0}>
                    <MarkdownBody text={draft} attachments={attachments} authorSite={viewerSite} localSite={viewerSite} mode="static" />
                    <PostAttachments attachments={attachments} threadId={thread.id} onError={(err) => setUploadError(err.message)} />
                  </div>
                )}
                {submitError && (
                  <InlineNotification
                    kind="error"
                    lowContrast
                    title={t('postSendFailedTitle')}
                    subtitle={submitError}
                    onCloseButtonClick={() => setSubmitError(null)}
                  />
                )}
                <div
                  className="cb-composer-input-row"
                  onMouseDown={(e) => {
                    if (e.target === e.currentTarget) {
                      e.preventDefault();
                      focusNoScroll(textareaRef.current);
                    }
                  }}
                >
                  <div className="gl-editor-body">
                    <GhostMirrorOverlay
                      text={draft} cursor={ghostCompletion.cursor} ghostSuffix={ghostCompletion.ghostSuffix}
                      onAccept={ghostCompletion.acceptSuggestion} mirrorRef={ghostCompletion.mirrorRef} className="cb-composer-ghost-mirror" testId="reply-composer-ghost"
                    />
                    <textarea
                      ref={textareaRef} data-composer-input="true" rows={3} className="cb-composer-textarea"
                      aria-label={placeholderText} placeholder={`${placeholderText} ${t('composerShortcutHint')}`} value={draft}
                      onChange={ghostCompletion.handleChange} onKeyDown={handleKeyDown} onPaste={handleTextareaPaste}
                      onFocus={() => { setPreviewOpen(false); ghostCompletion.handleFocus(); }}
                      onBlur={ghostCompletion.handleBlur} onSelect={ghostCompletion.handleSelect} onScroll={ghostCompletion.handleScroll}
                      onCompositionStart={() => { isComposingRef.current = true; ghostCompletion.handleCompositionStart(); }}
                      onCompositionEnd={(e) => { isComposingRef.current = false; ghostCompletion.handleCompositionEnd(e); }}
                      onMouseDown={() => { if (mentionOpen) closeMention(); if (slashOpen) closeSlash(); }}
                    />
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
                {uploadProgress && (
                  <UploadProgressBar
                    progress={uploadProgress}
                    testId="composer-upload-progress"
                  />
                )}
                {uploadError && (
                  <div className="cb-composer-upload-error" data-testid="composer-upload-error">
                    <InlineNotification
                      kind="error"
                      lowContrast
                      title={t('uploadFileError', { error: uploadError })}
                      onCloseButtonClick={() => { setUploadError(null); setFailedAttachFiles([]); }}
                    />
                    {failedAttachFiles.length > 0 && (
                      <Button
                        kind="tertiary"
                        size="sm"
                        disabled={uploadingFiles}
                        onClick={() => void handleAttachDeviceFiles(failedAttachFiles)}
                      >
                        {tStore('retryUploadBtn')}
                      </Button>
                    )}
                  </div>
                )}

                <div className="cb-composer-bottom-bar" data-testid="composer-bottom-bar">
                  <div className="cb-composer-tools">
                    <input
                      ref={attachDeviceInputRef}
                      type="file"
                      multiple
                      hidden
                      aria-hidden="true"
                      data-testid="composer-attach-copy-input"
                      onChange={(e) => void handleAttachDeviceFiles(e.target.files)}
                    />
                    <IconButton kind={mentionWizard.isOpen ? 'tertiary' : 'ghost'} size="sm" label={t('btnMention')} onClick={() => toggleToolbarWizard('mention')}><At size={16} /></IconButton>
                    <IconButton kind={slashWizard.isOpen ? 'tertiary' : 'ghost'} size="sm" label={t('btnInsertSecret')} onClick={() => toggleToolbarWizard('slash')}><Locked size={16} /></IconButton>
                    <IconButton
                      kind={attachments.length > 0 ? 'tertiary' : 'ghost'}
                      size="sm"
                      disabled={uploadingFiles}
                      label={uploadingFiles ? t('uploadingFile') : t('btnAttachFile')}
                      onClick={() => attachDeviceInputRef.current?.click()}
                    >
                      <AttachmentIcon size={16} />
                    </IconButton>
                    {wsLinkOpen ? (
                      <Popover open align="top-start" onRequestClose={() => setWsLinkOpen(false)}>
                        <IconButton kind="tertiary" size="sm" label={t('btnInsertWorkspaceLink')} onClick={() => { mentionWizard.closeReset(); setWsLinkOpen(false); }}>
                          <FolderOpen size={16} />
                        </IconButton>
                        <PopoverContent>
                          <div className="cb-attach-popover-content">
                            <div className="cb-attach-section-head">{t('insertWorkspaceLinkHeading')}</div>
                            {workspaceError && (
                              <div className="cb-composer-inline-notice">
                                <InlineNotification kind="error" lowContrast hideCloseButton title={tc('errorTitle')} subtitle={workspaceError} />
                                <Button size="sm" kind="ghost" disabled={workspacePending} onClick={() => void actions.loadThreadWorkspace(thread.id, true)}>
                                  {git(workspacePending ? 'loading' : 'retry')}
                                </Button>
                              </div>
                            )}
                            {workspaceFiles.length === 0 ? (
                              !workspaceError && <div className="cb-empty-hint">{t('noWorkspaceFiles')}</div>
                            ) : (
                              workspaceFiles.map((wf) => (
                                <button key={wf.path} type="button" className="cb-attach-option" onClick={() => handleInsertWorkspaceLink(wf)}>
                                  <code className="cb-attach-path mono">{wf.path}</code>
                                  {wf.sizeBytes !== undefined && <span className="cb-attach-size mono">{formatSize(wf.sizeBytes)}</span>}
                                </button>
                              ))
                            )}
                          </div>
                        </PopoverContent>
                      </Popover>
                    ) : (
                      <IconButton kind="ghost" size="sm" label={t('btnInsertWorkspaceLink')} disabled={uploadingFiles} onClick={() => { mentionWizard.closeReset(); void actions.loadThreadWorkspace(thread.id, true); setWsLinkOpen(true); }}>
                        <FolderOpen size={16} />
                      </IconButton>
                    )}
                    <span className="cb-composer-tool-sep" aria-hidden="true" />
                    <IconButton kind={previewOpen ? 'tertiary' : 'ghost'} size="sm" label={t('togglePreviewTitle')}
                      disabled={!draft.trim() && attachments.length === 0} aria-pressed={previewOpen} onClick={() => setPreviewOpen((open) => !open)}>
                      <View size={16} />
                    </IconButton>
                    <IconButton kind={silentMode ? 'tertiary' : 'ghost'} size="sm" label={t('silentModeTitle')} aria-pressed={silentMode} onClick={() => setSilentMode((v) => !v)}><NotificationOff size={16} /></IconButton>
                  </div>

                  <div className="cb-composer-send-slot">
                    <IconButton
                      kind="primary"
                      size="sm"
                      className="cb-composer-send-btn"
                      label={t('sendMessage')}
                      disabled={!canSubmit || uploadingFiles || submitting}
                      onClick={() => void handleSubmit(false)}
                    >
                      <SendAlt size={16} />
                    </IconButton>
                  </div>
                </div>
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
      {restoreDock}
      {chainExitDock}
    </Layer>
  );
});
