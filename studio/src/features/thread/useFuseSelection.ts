import {
  useCallback, useEffect, useMemo, useRef, useState,
  type MouseEvent as ReactMouseEvent, type PointerEvent as ReactPointerEvent, type RefObject,
} from 'react';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useIsomorphicLayoutEffect } from '../../components/completionPopup';
import { useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { runProgrammaticScroll } from '../../lib/programmaticScroll';
import {
  computeFusibleReplyChain,
  findBestFuseChainSubset,
  isValidFuseReplyChain,
  resolveDragFuseSelection,
  type ThreadStreamData,
} from '../../lib/threadStream';
import { resolveThreadFuseAgents } from '../../lib/threadSummaryController';
import type { Thread, ThreadFuseDraft } from '../../types/models';

export interface FuseDragRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

const INTERACTIVE_TARGET_SELECTOR = 'a, button:not([data-fuse-select-control]), input, textarea, [role="menu"]';
const DRAG_THRESHOLD_PX = 6;
const AUTO_SCROLL_EDGE_PX = 48;
const AUTO_SCROLL_STEP_PX = 18;

export interface UseFuseSelectionOptions {
  thread: Thread;
  canTalk: boolean;
  streamData: ThreadStreamData;
  availableSeqs: readonly number[];
  activeFuseDrafts: readonly ThreadFuseDraft[];
  streamRef: RefObject<HTMLElement | null>;
  contextMenuOpen?: boolean;
  enabled?: boolean;
}

export function useFuseSelection({
  thread,
  canTalk,
  streamData,
  availableSeqs,
  activeFuseDrafts,
  streamRef,
  contextMenuOpen = false,
  enabled = true,
}: UseFuseSelectionOptions) {
  const actions = useStudioActions();
  const t = useSliceT(THREAD_MESSAGES);
  const identities = useStudioSelector((s) => s.identities);

  const [selectMode, setSelectMode] = useState(false);
  const [selectedSeqs, setSelectedSeqs] = useState<number[]>([]);
  const [lastAnchorSeq, setLastAnchorSeq] = useState<number | null>(null);
  const [dragRect, setDragRect] = useState<FuseDragRect | null>(null);
  const [skippedOffBranch, setSkippedOffBranch] = useState(0);
  const [fuseBusy, setFuseBusy] = useState(false);
  const [fuseError, setFuseError] = useState<string | null>(null);
  const [activeFuseDraftId, setActiveFuseDraftId] = useState<string | null>(null);

  const suppressClickRef = useRef(false);
  const suppressTimerRef = useRef<number | null>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const selectedSeqsRef = useRef(selectedSeqs);
  const lastAnchorSeqRef = useRef(lastAnchorSeq);
  const availableSeqsRef = useRef(availableSeqs);
  const postsBySeqRef = useRef(streamData.postsBySeq);
  useIsomorphicLayoutEffect(() => {
    selectedSeqsRef.current = selectedSeqs;
    lastAnchorSeqRef.current = lastAnchorSeq;
    availableSeqsRef.current = availableSeqs;
    postsBySeqRef.current = streamData.postsBySeq;
  }, [selectedSeqs, lastAnchorSeq, availableSeqs, streamData.postsBySeq]);

  if (
    !enabled &&
    (selectMode || selectedSeqs.length > 0 || lastAnchorSeq !== null || dragRect !== null || skippedOffBranch !== 0 || fuseError !== null)
  ) {
    setSelectMode(false);
    setSelectedSeqs([]);
    setLastAnchorSeq(null);
    setDragRect(null);
    setSkippedOffBranch(0);
    setFuseError(null);
  }

  useEffect(() => {
    if (!enabled || !selectMode) {
      dragCleanupRef.current?.();
    }
  }, [enabled, selectMode]);

  useEffect(() => () => {
    dragCleanupRef.current?.();
    if (suppressTimerRef.current !== null) {
      window.clearTimeout(suppressTimerRef.current);
      suppressTimerRef.current = null;
    }
  }, []);

  const defaultAgent = useMemo(
    () => resolveThreadFuseAgents(thread, identities).defaultAgent,
    [thread, identities],
  );

  const validation = useMemo(
    () => isValidFuseReplyChain(selectedSeqs, streamData.postsBySeq),
    [selectedSeqs, streamData.postsBySeq],
  );

  const singleChainSuggestion = useMemo(
    () => (selectedSeqs.length === 1 ? computeFusibleReplyChain(selectedSeqs[0]!, streamData) : []),
    [selectedSeqs, streamData],
  );

  const bestSubset = useMemo(
    () => (selectedSeqs.length >= 2 && !validation.valid ? findBestFuseChainSubset(selectedSeqs, streamData.postsBySeq) : []),
    [selectedSeqs, validation.valid, streamData.postsBySeq],
  );

  const isActiveSeq = useCallback((seq: number) => {
    const p = postsBySeqRef.current.get(seq);
    return Boolean(p && p.fusedIntoSeq == null);
  }, []);

  const enterSelectMode = useCallback((initialSeq?: number) => {
    if (!enabled || !canTalk) return;
    setSelectMode(true);
    setFuseError(null);
    setSkippedOffBranch(0);
    if (initialSeq !== undefined && isActiveSeq(initialSeq)) {
      setSelectedSeqs([initialSeq]);
      setLastAnchorSeq(initialSeq);
    }
  }, [canTalk, enabled, isActiveSeq]);

  const exitSelectMode = useCallback(() => {
    dragCleanupRef.current?.();
    setSelectMode(false);
    setSelectedSeqs([]);
    setLastAnchorSeq(null);
    setDragRect(null);
    setSkippedOffBranch(0);
    setFuseError(null);
  }, []);

  const clearSelection = useCallback(() => {
    setSelectedSeqs([]);
    setLastAnchorSeq(null);
    setSkippedOffBranch(0);
    setFuseError(null);
  }, []);

  const selectSeqs = useCallback((seqs: readonly number[]) => {
    const ordered = Array.from(new Set(seqs))
      .filter((s) => isActiveSeq(s))
      .sort((a, b) => a - b);
    setSelectedSeqs(ordered);
    setLastAnchorSeq(ordered[ordered.length - 1] ?? null);
    setSkippedOffBranch(0);
    setFuseError(null);
  }, [isActiveSeq]);

  const toggleSeq = useCallback((seq: number, opts?: { shiftKey?: boolean; enterMode?: boolean }) => {
    if (!enabled || !canTalk || !isActiveSeq(seq)) return;
    if (opts?.enterMode) setSelectMode(true);
    setFuseError(null);

    const anchor = lastAnchorSeqRef.current;
    if (opts?.shiftKey && anchor !== null && anchor !== seq) {
      const order = availableSeqsRef.current;
      const idxA = order.indexOf(anchor);
      const idxB = order.indexOf(seq);
      if (idxA >= 0 && idxB >= 0) {
        const lo = Math.min(idxA, idxB);
        const hi = Math.max(idxA, idxB);
        const swept = order.slice(lo, hi + 1);
        const resolved = resolveDragFuseSelection(anchor, swept, postsBySeqRef.current);
        setSelectedSeqs(resolved.seqs);
        setSkippedOffBranch(resolved.skippedOffBranch);
        setLastAnchorSeq(seq);
        return;
      }
    }

    setSkippedOffBranch(0);
    setSelectedSeqs((prev) =>
      prev.includes(seq) ? prev.filter((s) => s !== seq) : [...prev, seq].sort((a, b) => a - b),
    );
    setLastAnchorSeq(seq);
  }, [canTalk, enabled, isActiveSeq]);

  const startFuseForSeqs = useCallback(async (seqs: readonly number[]) => {
    if (!enabled || !canTalk || fuseBusy) return;
    const check = isValidFuseReplyChain(seqs, postsBySeqRef.current);
    if (!check.valid) {
      setFuseError(t('fuseChainInvalidHint'));
      return;
    }
    const sourceSeqs = check.orderedSeqs;
    const matching = activeFuseDrafts.find(
      (d) => d.sourceSeqs.length === sourceSeqs.length && d.sourceSeqs.every((s, idx) => s === sourceSeqs[idx]),
    );
    if (matching) {
      setFuseError(null);
      setActiveFuseDraftId(matching.id);
      return;
    }
    setFuseBusy(true);
    setFuseError(null);
    const res = await actions.createFuseDraft(thread.id, {
      sourceSeqs,
      ...(defaultAgent ? { agentAddress: defaultAgent.address } : {}),
    });
    setFuseBusy(false);
    if (res.draft) {
      setActiveFuseDraftId(res.draft.id);
    } else if (res.error) {
      setFuseError(res.error);
    }
  }, [actions, activeFuseDrafts, canTalk, defaultAgent, enabled, fuseBusy, t, thread.id]);

  const handleStreamPointerDown = useCallback((e: ReactPointerEvent<HTMLElement>) => {
    if (!enabled || !selectMode || !canTalk || e.button !== 0) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest(INTERACTIVE_TARGET_SELECTOR)) return;

    dragCleanupRef.current?.();

    const streamEl = streamRef.current;
    if (!streamEl) return;
    const scroller = streamEl.closest<HTMLElement>('.gl-scroll');
    const startX = e.clientX;
    const startY = e.clientY;
    const startScrollTop = scroller?.scrollTop ?? 0;
    const startPostEl = target?.closest<HTMLElement>('[data-post-seq]');
    const parsedStartSeq = startPostEl ? Number(startPostEl.dataset.postSeq) : NaN;
    const initialAnchor = Number.isFinite(parsedStartSeq) && isActiveSeq(parsedStartSeq) ? parsedStartSeq : null;
    const additive = e.shiftKey || e.ctrlKey || e.metaKey;
    const baseSelection = additive ? selectedSeqsRef.current : [];
    let dragging = false;
    let lastClientY = startY;

    const updateSweep = (clientX: number, clientY: number) => {
      const scrollDelta = (scroller?.scrollTop ?? 0) - startScrollTop;
      const adjustedStartY = startY - scrollDelta;
      const top = Math.min(adjustedStartY, clientY);
      const bottom = Math.max(adjustedStartY, clientY);
      const left = Math.min(startX, clientX);
      const right = Math.max(startX, clientX);
      setDragRect({ left, top, width: Math.max(1, right - left), height: Math.max(1, bottom - top) });

      const nodes = streamEl.querySelectorAll<HTMLElement>('[data-post-seq]');
      const sweptSeqs: number[] = [];
      for (const node of nodes) {
        const rect = node.getBoundingClientRect();
        if (rect.bottom >= top && rect.top <= bottom) {
          const seq = Number(node.dataset.postSeq);
          if (Number.isFinite(seq) && isActiveSeq(seq)) {
            sweptSeqs.push(seq);
          }
        }
      }
      if (sweptSeqs.length === 0) {
        if (!additive) {
          setSelectedSeqs([]);
          setSkippedOffBranch(0);
        }
        return;
      }
      const anchor = initialAnchor ?? sweptSeqs[0]!;
      const resolved = resolveDragFuseSelection(anchor, sweptSeqs, postsBySeqRef.current);
      if (additive) {
        const merged = Array.from(new Set([...baseSelection, ...resolved.seqs])).sort((a, b) => a - b);
        setSelectedSeqs(merged);
      } else {
        setSelectedSeqs(resolved.seqs);
      }
      setSkippedOffBranch(resolved.skippedOffBranch);
      setLastAnchorSeq(resolved.seqs[resolved.seqs.length - 1] ?? anchor);
      setFuseError(null);
    };

    const onPointerMove = (ev: PointerEvent) => {
      lastClientY = ev.clientY;
      if (!dragging) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) <= DRAG_THRESHOLD_PX) return;
        dragging = true;
      }
      if (scroller) {
        const viewportH = window.innerHeight || 900;
        if (ev.clientY < AUTO_SCROLL_EDGE_PX) {
          runProgrammaticScroll(scroller, () => {
            scroller.scrollTop = Math.max(0, scroller.scrollTop - AUTO_SCROLL_STEP_PX);
          });
        } else if (ev.clientY > viewportH - AUTO_SCROLL_EDGE_PX) {
          runProgrammaticScroll(scroller, () => {
            scroller.scrollTop = Math.min(scroller.scrollHeight, scroller.scrollTop + AUTO_SCROLL_STEP_PX);
          });
        }
      }
      updateSweep(ev.clientX, lastClientY);
    };

    const cleanup = () => {
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerup', onPointerUp);
      window.removeEventListener('pointercancel', onPointerUp);
      dragCleanupRef.current = null;
    };

    const onPointerUp = () => {
      cleanup();
      setDragRect(null);
      if (dragging) {
        suppressClickRef.current = true;
        if (suppressTimerRef.current !== null) window.clearTimeout(suppressTimerRef.current);
        suppressTimerRef.current = window.setTimeout(() => {
          suppressClickRef.current = false;
          suppressTimerRef.current = null;
        }, 0);
      }
    };

    dragCleanupRef.current = cleanup;
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('pointerup', onPointerUp);
    window.addEventListener('pointercancel', onPointerUp);
  }, [canTalk, enabled, isActiveSeq, selectMode, streamRef]);

  const handleTurnClick = useCallback((seq: number, e: ReactMouseEvent<HTMLElement>) => {
    if (!selectMode) return;
    if (suppressClickRef.current) {
      suppressClickRef.current = false;
      if (suppressTimerRef.current !== null) {
        window.clearTimeout(suppressTimerRef.current);
        suppressTimerRef.current = null;
      }
      return;
    }
    const target = e.target as HTMLElement | null;
    if (target?.closest(INTERACTIVE_TARGET_SELECTOR)) return;
    toggleSeq(seq, { shiftKey: e.shiftKey });
  }, [selectMode, toggleSeq]);

  useEffect(() => {
    if (!enabled || !selectMode || activeFuseDraftId || contextMenuOpen) return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (!e.defaultPrevented && e.key === 'Escape') {
        e.preventDefault();
        exitSelectMode();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [enabled, selectMode, activeFuseDraftId, contextMenuOpen, exitSelectMode]);

  return {
    selectMode,
    selectedSeqs,
    lastAnchorSeq,
    dragRect,
    skippedOffBranch,
    fuseBusy,
    fuseError,
    setFuseError,
    activeFuseDraftId,
    setActiveFuseDraftId,
    validation,
    singleChainSuggestion,
    bestSubset,
    enterSelectMode,
    exitSelectMode,
    clearSelection,
    selectSeqs,
    toggleSeq,
    startFuseForSeqs,
    handleStreamPointerDown,
    handleTurnClick,
  };
}
