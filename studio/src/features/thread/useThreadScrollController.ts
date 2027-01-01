import { useCallback, useLayoutEffect, useRef, type Dispatch, type RefObject, type SetStateAction } from 'react';
import { createProgrammaticScrollTracker, prefersReducedMotion, runProgrammaticScroll } from '../../lib/programmaticScroll';
import type { ReplyWindow } from '../../lib/threadStream';

export const NEAR_BOTTOM_PX = 120;

export function clampScrollTop(scroller: HTMLElement): number {
  const maxScrollTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  return Math.max(0, Math.min(maxScrollTop, scroller.scrollTop));
}

interface ScrollOptions {
  getScroller: () => HTMLElement | null;
  isInChain: boolean;
  detached: boolean;
  hasNewer: boolean;
  landingPending: boolean;
  paging: boolean;
  latestSeq: number | undefined;
  earlierRef: RefObject<HTMLElement | null>;
  newerRef: RefObject<HTMLElement | null>;
  moveWindow: (direction: 'earlier' | 'newer') => void;
  setReplyWindow: Dispatch<SetStateAction<ReplyWindow>>;
  restoreLatest: () => void;
}

export function useThreadScrollController({
  getScroller, isInChain, detached, hasNewer, landingPending, paging, latestSeq,
  earlierRef, newerRef, moveWindow, setReplyWindow, restoreLatest,
}: ScrollOptions) {
  const mode = useRef<'reading' | 'following' | 'jumping'>('reading');
  const pending = useRef<{ behavior: 'instant' | 'smooth'; localSeq?: number } | null>(null);
  const previousSeq = useRef<number | undefined>(undefined);
  const lastTop = useRef(0);

  const requestLatest = useCallback((behavior: 'instant' | 'smooth', localSeq?: number) => {
    pending.current = { behavior, localSeq };
  }, []);

  const recordTop = useCallback((top: number) => {
    lastTop.current = top;
  }, []);

  // React may commit the window reset before publishing the optimistic post.
  // Snapshot the old layout only on the commit that actually adds the post.
  const shouldAnchorAppend = useCallback(() => {
    const target = pending.current?.localSeq;
    return mode.current === 'following' && target !== undefined && latestSeq !== undefined && latestSeq >= target &&
      previousSeq.current !== undefined && previousSeq.current < target;
  }, [latestSeq]);

  const stopFollowing = useCallback(() => {
    mode.current = 'reading';
    pending.current = null;
  }, []);

  const syncPosition = useCallback((top: number) => {
    const scroller = getScroller();
    lastTop.current = top;
    mode.current = scroller && !hasNewer && scroller.scrollHeight - top - scroller.clientHeight <= NEAR_BOTTOM_PX
      ? 'following' : 'reading';
  }, [getScroller, hasNewer]);

  // Consume an explicit request once the live window has committed. A new
  // reply during a jump extends the same motion to the updated destination.
  useLayoutEffect(() => {
    const prev = previousSeq.current;
    previousSeq.current = latestSeq;
    const scroller = getScroller();
    if (!scroller || isInChain) return;
    const following = !landingPending && !paging && mode.current !== 'reading' && prev !== undefined;
    if (detached) {
      if (following && latestSeq === prev && !pending.current) {
        // A full history cache rolled over while following the live tail.
        pending.current = { behavior: 'instant' };
        restoreLatest();
      }
      mode.current = 'reading';
      return;
    }
    if (paging) mode.current = 'reading';
    if (hasNewer) return;
    const target = pending.current?.localSeq;
    if (target !== undefined && (latestSeq === undefined || latestSeq < target)) return;
    if (!pending.current && !(following && latestSeq !== undefined && latestSeq > prev)) {
      if (prev === undefined) syncPosition(clampScrollTop(scroller));
      return;
    }
    const behavior = pending.current?.behavior ?? (mode.current === 'jumping' ? 'smooth' : 'instant');
    pending.current = null;
    const smooth = behavior === 'smooth' && !prefersReducedMotion();
    const targetTop = scroller.scrollHeight;
    runProgrammaticScroll(scroller, () => {
      scroller.scrollTo({ top: targetTop, behavior: smooth ? 'smooth' : 'instant' });
    }, { smooth, targetTop });
    lastTop.current = clampScrollTop(scroller);
    mode.current = smooth && lastTop.current < targetTop - scroller.clientHeight ? 'jumping' : 'following';
  });

  useLayoutEffect(() => {
    const scroller = getScroller();
    if (!scroller || isInChain) return;
    lastTop.current = clampScrollTop(scroller);
    let timer: number | undefined;

    const readAt = (top: number) => {
      syncPosition(top);
      if (hasNewer || !latestSeq) return;
      const following = mode.current === 'following';
      setReplyWindow((prev) => {
        if (!following && prev.endSeq === undefined) return { ...prev, endSeq: latestSeq };
        if (following && prev.endSeq === latestSeq) return { size: prev.size };
        return prev;
      });
    };

    const tracker = createProgrammaticScrollTracker(scroller, {
      onProgrammatic: (event, top) => {
        window.clearTimeout(timer);
        lastTop.current = top;
        // Scroll-to-top explicitly leaves the tail before its first frame.
        if (event.smooth && event.targetTop === 0) readAt(0);
      },
      onCancel: readAt,
    });

    const onScroll = (event: Event) => {
      const top = clampScrollTop(scroller);
      const delta = top - lastTop.current;
      lastTop.current = top;
      if (tracker.consumeScroll(top, event)) {
        window.clearTimeout(timer);
        if (mode.current === 'jumping' && top >= scroller.scrollHeight - scroller.clientHeight) {
          mode.current = 'following';
        }
        return;
      }
      readAt(top);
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
  }, [earlierRef, getScroller, hasNewer, isInChain, latestSeq, moveWindow, newerRef, setReplyWindow, syncPosition]);

  return { requestLatest, stopFollowing, syncPosition, shouldAnchorAppend, recordTop };
}
