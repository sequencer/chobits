import {
  useCallback, useEffect, useRef, useState,
  type MouseEvent as ReactMouseEvent, type RefObject,
} from 'react';
import { useStudioDom } from '../api/studioDomContext';
import { focusNoScroll, useIsomorphicLayoutEffect } from '../components/completionPopup';
import { isMobileViewport, useIsMobileViewport } from './panelSizing';
import { isInProgrammaticScroll, subscribeProgrammaticScroll } from './programmaticScroll';

export const MIN_COLLAPSE_SCROLL_PX = 160;
export const MAX_COLLAPSE_SCROLL_PX = 260;
export const COLLAPSE_VIEWPORT_RATIO = 0.28;
export const FALLBACK_COLLAPSE_SCROLL_PX = 200;
export const GESTURE_IDLE_RESET_MS = 450;
export const DIRECTION_REVERSAL_TOLERANCE_PX = 8;

const SMOOTH_ARRIVAL_TOLERANCE_PX = 2;

export interface MobileComposerScrollState {
  lastScrollTop: number;
  lastScrollHeight: number;
  lastTimestamp: number;
  direction: -1 | 0 | 1;
  anchorTop: number;
  extremumTop: number;
}

export interface MobileComposerScrollSample {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  timestamp: number;
}

export interface MobileComposerScrollStepResult {
  nextState: MobileComposerScrollState;
  shouldCollapse: boolean;
}

export function computeCollapseScrollThreshold(clientHeight: number): number {
  if (!Number.isFinite(clientHeight) || clientHeight <= 0) {
    return FALLBACK_COLLAPSE_SCROLL_PX;
  }
  return Math.round(
    Math.min(MAX_COLLAPSE_SCROLL_PX, Math.max(MIN_COLLAPSE_SCROLL_PX, clientHeight * COLLAPSE_VIEWPORT_RATIO)),
  );
}

export function createMobileComposerScrollState(
  initial?: Partial<Pick<MobileComposerScrollState, 'lastScrollTop' | 'lastScrollHeight' | 'lastTimestamp'>>,
): MobileComposerScrollState {
  const anchor = initial?.lastScrollTop ?? -1;
  return {
    lastScrollTop: anchor,
    lastScrollHeight: initial?.lastScrollHeight ?? -1,
    lastTimestamp: initial?.lastTimestamp ?? -1,
    direction: 0,
    anchorTop: anchor,
    extremumTop: anchor,
  };
}

function clampScroll(scrollTop: number, scrollHeight: number, clientHeight: number): {
  clampedTop: number;
  maxScrollTop: number;
} {
  const safeHeight = Number.isFinite(scrollHeight) ? Math.max(0, scrollHeight) : 0;
  const safeClient = Number.isFinite(clientHeight) ? Math.max(0, clientHeight) : 0;
  const maxScrollTop = Math.max(0, safeHeight - safeClient);
  const safeTop = Number.isFinite(scrollTop) ? scrollTop : 0;
  const clampedTop = Math.max(0, Math.min(maxScrollTop, safeTop));
  return { clampedTop, maxScrollTop };
}

/**
 * Pure step function that tracks net displacement from the gesture's anchor to its
 * furthest extremum. Direction reversal is judged by cumulative pullback from the
 * extremum (> DIRECTION_REVERSAL_TOLERANCE_PX), preventing sub-tolerance oscillation
 * from accumulating unboundedly while filtering out iOS overscroll, DOM height
 * mutations, and idle pauses.
 */
export function stepMobileComposerScroll(
  state: MobileComposerScrollState,
  sample: MobileComposerScrollSample,
): MobileComposerScrollStepResult {
  const { clampedTop, maxScrollTop } = clampScroll(sample.scrollTop, sample.scrollHeight, sample.clientHeight);
  const timestamp = Number.isFinite(sample.timestamp) ? sample.timestamp : 0;

  if (maxScrollTop <= 0) {
    return {
      nextState: createMobileComposerScrollState({
        lastScrollTop: clampedTop,
        lastScrollHeight: sample.scrollHeight,
        lastTimestamp: timestamp,
      }),
      shouldCollapse: false,
    };
  }

  // First observation or layout height mutation: re-anchor without accumulating distance.
  const heightChanged = state.lastScrollHeight >= 0 && Math.abs(sample.scrollHeight - state.lastScrollHeight) > 1;
  if (state.lastScrollTop < 0 || heightChanged) {
    return {
      nextState: createMobileComposerScrollState({
        lastScrollTop: clampedTop,
        lastScrollHeight: sample.scrollHeight,
        lastTimestamp: timestamp,
      }),
      shouldCollapse: false,
    };
  }

  const delta = clampedTop - state.lastScrollTop;
  if (Math.abs(delta) < 1) {
    return {
      nextState: {
        ...state,
        lastScrollTop: clampedTop,
        lastScrollHeight: sample.scrollHeight,
      },
      shouldCollapse: false,
    };
  }

  const idleExpired = state.lastTimestamp >= 0 && timestamp - state.lastTimestamp > GESTURE_IDLE_RESET_MS;
  let direction: -1 | 0 | 1 = idleExpired ? 0 : state.direction;
  let anchorTop = idleExpired ? state.lastScrollTop : state.anchorTop;
  let extremumTop = idleExpired ? state.lastScrollTop : state.extremumTop;

  if (direction === 0) {
    direction = delta > 0 ? 1 : -1;
    anchorTop = state.lastScrollTop;
    extremumTop = clampedTop;
  } else if (direction === 1) {
    if (clampedTop > extremumTop) {
      extremumTop = clampedTop;
    } else if (extremumTop - clampedTop > DIRECTION_REVERSAL_TOLERANCE_PX) {
      direction = -1;
      anchorTop = extremumTop;
      extremumTop = clampedTop;
    }
  } else if (clampedTop < extremumTop) {
    extremumTop = clampedTop;
  } else if (clampedTop - extremumTop > DIRECTION_REVERSAL_TOLERANCE_PX) {
    direction = 1;
    anchorTop = extremumTop;
    extremumTop = clampedTop;
  }

  const netDisplacement = direction === 1 ? clampedTop - anchorTop : anchorTop - clampedTop;
  const threshold = computeCollapseScrollThreshold(sample.clientHeight);
  if (netDisplacement >= threshold) {
    return {
      nextState: createMobileComposerScrollState({
        lastScrollTop: clampedTop,
        lastScrollHeight: sample.scrollHeight,
        lastTimestamp: timestamp,
      }),
      shouldCollapse: true,
    };
  }

  return {
    nextState: {
      lastScrollTop: clampedTop,
      lastScrollHeight: sample.scrollHeight,
      lastTimestamp: timestamp,
      direction,
      anchorTop,
      extremumTop,
    },
    shouldCollapse: false,
  };
}

function nowMs(): number {
  return typeof performance !== 'undefined' && typeof performance.now === 'function'
    ? performance.now()
    : Date.now();
}

export interface UseMobileComposerCollapseOptions {
  threadId: string;
  canTalk: boolean;
  isChainMode: boolean;
  focusIntentNonce: number;
  getScroller: () => HTMLElement | null;
  composerInnerRef: RefObject<HTMLElement | null>;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  canAutoCollapse: () => boolean;
}

export interface MobileComposerCollapseBinding {
  isCollapsed: boolean;
  restore: (e?: ReactMouseEvent<HTMLButtonElement>) => void;
}

/**
 * Manages mobile composer auto-collapse on large continuous scrolls, programmatic
 * scroll re-anchoring, explicit reply/quote restore & focus intent, `inert` sync,
 * and manual restore via the floating action button.
 */
export function useMobileComposerCollapse({
  threadId,
  canTalk,
  isChainMode,
  focusIntentNonce,
  getScroller,
  composerInnerRef,
  textareaRef,
  canAutoCollapse,
}: UseMobileComposerCollapseOptions): MobileComposerCollapseBinding {
  const { consumeComposerFocusRequest } = useStudioDom();
  const isMobile = useIsMobileViewport();
  const enabled = isMobile && canTalk && !isChainMode;

  const [collapsedAt, setCollapsedAt] = useState<{ threadId: string; intentNonce: number } | null>(null);
  const isCollapsed =
    enabled &&
    collapsedAt !== null &&
    collapsedAt.threadId === threadId &&
    collapsedAt.intentNonce === focusIntentNonce;

  const stateRef = useRef<MobileComposerScrollState>(createMobileComposerScrollState());
  const smoothTargetTopRef = useRef<number | null>(null);
  const threadIdRef = useRef(threadId);
  const intentNonceRef = useRef(focusIntentNonce);
  const isCollapsedRef = useRef(isCollapsed);
  const canAutoCollapseRef = useRef(canAutoCollapse);
  const pendingRestoreFocusRef = useRef(false);

  useIsomorphicLayoutEffect(() => {
    threadIdRef.current = threadId;
    intentNonceRef.current = focusIntentNonce;
    isCollapsedRef.current = isCollapsed;
    canAutoCollapseRef.current = canAutoCollapse;
  });

  // Clear stale collapsed state when leaving mobile widths so resizing back starts expanded.
  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onResize = () => {
      if (!isMobileViewport(window.innerWidth)) {
        setCollapsedAt(null);
      }
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  // Keep collapsed or chain-hidden composer inert and never trap focus inside aria-hidden.
  useIsomorphicLayoutEffect(() => {
    const inner = composerInnerRef.current;
    if (!inner) return;
    if (isChainMode || isCollapsed) {
      const active = typeof document !== 'undefined' ? document.activeElement : null;
      if (active instanceof HTMLElement && inner.contains(active)) {
        active.blur();
      }
      inner.setAttribute('inert', '');
    } else {
      inner.removeAttribute('inert');
    }
  }, [composerInnerRef, isChainMode, isCollapsed]);

  // Explicit reply/quote/insert intent restores the collapsed composer (via derived `isCollapsed`)
  // and consumes the focus request exactly once across Composer remounts.
  useEffect(() => {
    if (!canTalk || isChainMode || focusIntentNonce <= 0) return;
    const textarea = textareaRef.current;
    if (!textarea) return;
    if (consumeComposerFocusRequest(threadId, focusIntentNonce)) {
      focusNoScroll(textarea);
    }
  }, [canTalk, consumeComposerFocusRequest, focusIntentNonce, isChainMode, textareaRef, threadId]);

  useEffect(() => {
    if (!isCollapsed && pendingRestoreFocusRef.current) {
      pendingRestoreFocusRef.current = false;
      focusNoScroll(textareaRef.current);
    }
  }, [isCollapsed, textareaRef]);

  const restore = useCallback((e?: ReactMouseEvent<HTMLButtonElement>) => {
    if (e && e.detail === 0) {
      pendingRestoreFocusRef.current = true;
    } else {
      e?.currentTarget.blur();
    }
    setCollapsedAt(null);
  }, []);

  useEffect(() => {
    if (!enabled || typeof window === 'undefined') {
      stateRef.current = createMobileComposerScrollState();
      smoothTargetTopRef.current = null;
      return undefined;
    }

    const scroller = getScroller();
    if (!scroller) {
      stateRef.current = createMobileComposerScrollState();
      smoothTargetTopRef.current = null;
      return undefined;
    }

    const reanchor = (timestamp = nowMs()) => {
      const { clampedTop } = clampScroll(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
      stateRef.current = createMobileComposerScrollState({
        lastScrollTop: clampedTop,
        lastScrollHeight: scroller.scrollHeight,
        lastTimestamp: timestamp,
      });
    };

    reanchor();
    smoothTargetTopRef.current = null;

    const unsubscribeProgrammatic = subscribeProgrammaticScroll(scroller, (event) => {
      const timestamp = nowMs();
      const { clampedTop } = clampScroll(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
      stateRef.current = createMobileComposerScrollState({
        lastScrollTop: clampedTop,
        lastScrollHeight: scroller.scrollHeight,
        lastTimestamp: timestamp,
      });
      if (event.smooth && event.targetTop !== null) {
        const { clampedTop: clampedTarget } = clampScroll(
          event.targetTop,
          scroller.scrollHeight,
          scroller.clientHeight,
        );
        smoothTargetTopRef.current =
          Math.abs(clampedTop - clampedTarget) <= SMOOTH_ARRIVAL_TOLERANCE_PX ? null : clampedTarget;
      } else {
        smoothTargetTopRef.current = null;
      }
    });

    const cancelSmoothTracking = () => {
      if (smoothTargetTopRef.current !== null) {
        smoothTargetTopRef.current = null;
        reanchor();
      }
    };

    const onScroll = () => {
      const timestamp = nowMs();
      if (isInProgrammaticScroll(scroller)) {
        reanchor(timestamp);
        return;
      }

      const { clampedTop } = clampScroll(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
      const smoothTarget = smoothTargetTopRef.current;
      if (smoothTarget !== null) {
        const prevTop = stateRef.current.lastScrollTop;
        if (Math.abs(clampedTop - smoothTarget) <= SMOOTH_ARRIVAL_TOLERANCE_PX) {
          smoothTargetTopRef.current = null;
          reanchor(timestamp);
          return;
        }
        const movingTowardTarget = prevTop < 0 || (clampedTop - prevTop) * (smoothTarget - prevTop) >= 0;
        if (movingTowardTarget) {
          reanchor(timestamp);
          return;
        }
        smoothTargetTopRef.current = null;
      }

      if (isCollapsedRef.current || !canAutoCollapseRef.current()) {
        reanchor(timestamp);
        return;
      }

      const { nextState, shouldCollapse } = stepMobileComposerScroll(stateRef.current, {
        scrollTop: scroller.scrollTop,
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
        timestamp,
      });
      stateRef.current = nextState;
      if (shouldCollapse) {
        setCollapsedAt({ threadId: threadIdRef.current, intentNonce: intentNonceRef.current });
      }
    };

    scroller.addEventListener('scroll', onScroll, { passive: true });
    scroller.addEventListener('scrollend', cancelSmoothTracking, { passive: true });
    scroller.addEventListener('touchstart', cancelSmoothTracking, { passive: true });
    scroller.addEventListener('wheel', cancelSmoothTracking, { passive: true });
    scroller.addEventListener('pointerdown', cancelSmoothTracking, { passive: true });
    return () => {
      unsubscribeProgrammatic();
      scroller.removeEventListener('scroll', onScroll);
      scroller.removeEventListener('scrollend', cancelSmoothTracking);
      scroller.removeEventListener('touchstart', cancelSmoothTracking);
      scroller.removeEventListener('wheel', cancelSmoothTracking);
      scroller.removeEventListener('pointerdown', cancelSmoothTracking);
    };
  }, [enabled, getScroller, threadId]);

  return { isCollapsed, restore };
}
