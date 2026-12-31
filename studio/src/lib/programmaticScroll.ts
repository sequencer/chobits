export interface ProgrammaticScrollEvent {
  scroller: HTMLElement;
  smooth: boolean;
  targetTop: number | null;
}

type ProgrammaticScrollListener = (event: ProgrammaticScrollEvent) => void;
type CancelListener = (clampedTop: number) => void;

interface ScrollerRecord {
  depth: number;
  listeners: Set<ProgrammaticScrollListener>;
  cancelListeners: Set<CancelListener>;
  smoothTargetTop: number | null;
  lastSmoothTop: number;
  consumedEvents: WeakMap<Event, boolean>;
  detachCancelDomListeners: (() => void) | null;
}

const records = new WeakMap<HTMLElement, ScrollerRecord>();

const ARRIVAL_EPSILON_PX = 0.01;
const OVERSHOOT_SLACK_PX = 0.5;
const USER_CANCEL_EVENTS = ['scrollend', 'touchstart', 'wheel', 'pointerdown'] as const;

function clampScrollPosition(scrollTop: number, scrollHeight: number, clientHeight: number): number {
  const safeHeight = Number.isFinite(scrollHeight) ? Math.max(0, scrollHeight) : 0;
  const safeClient = Number.isFinite(clientHeight) ? Math.max(0, clientHeight) : 0;
  const maxScrollTop = Math.max(0, safeHeight - safeClient);
  const safeTop = Number.isFinite(scrollTop) ? scrollTop : 0;
  return Math.max(0, Math.min(maxScrollTop, safeTop));
}

function getOrCreateRecord(scroller: HTMLElement): ScrollerRecord {
  let rec = records.get(scroller);
  if (!rec) {
    rec = {
      depth: 0,
      listeners: new Set(),
      cancelListeners: new Set(),
      smoothTargetTop: null,
      lastSmoothTop: clampScrollPosition(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight),
      consumedEvents: new WeakMap(),
      detachCancelDomListeners: null,
    };
    records.set(scroller, rec);
  }
  return rec;
}

function detachCancelDomListeners(rec: ScrollerRecord): void {
  if (rec.detachCancelDomListeners) {
    rec.detachCancelDomListeners();
    rec.detachCancelDomListeners = null;
  }
}

function cancelSmoothRecord(scroller: HTMLElement, rec: ScrollerRecord, notify: boolean): void {
  if (rec.smoothTargetTop === null) {
    detachCancelDomListeners(rec);
    return;
  }
  rec.smoothTargetTop = null;
  detachCancelDomListeners(rec);
  const currentTop = clampScrollPosition(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
  rec.lastSmoothTop = currentTop;
  if (notify) {
    for (const listener of rec.cancelListeners) {
      listener(currentTop);
    }
  }
}

function ensureCancelDomListeners(scroller: HTMLElement, rec: ScrollerRecord): void {
  if (rec.detachCancelDomListeners) return;
  const onUserCancel = () => {
    cancelSmoothRecord(scroller, rec, true);
  };
  for (const ev of USER_CANCEL_EVENTS) {
    scroller.addEventListener(ev, onUserCancel, { passive: true });
  }
  rec.detachCancelDomListeners = () => {
    for (const ev of USER_CANCEL_EVENTS) {
      scroller.removeEventListener(ev, onUserCancel);
    }
  };
}

export function isInProgrammaticScroll(scroller: HTMLElement): boolean {
  return (records.get(scroller)?.depth ?? 0) > 0;
}

export function subscribeProgrammaticScroll(
  scroller: HTMLElement,
  listener: ProgrammaticScrollListener,
): () => void {
  const rec = getOrCreateRecord(scroller);
  rec.listeners.add(listener);
  return () => {
    rec.listeners.delete(listener);
  };
}

export interface ProgrammaticScrollOptions {
  smooth?: boolean;
  targetTop?: number;
}

/**
 * Wraps a programmatic scroll mutation on `scroller` so scroll-reactive UI
 * (such as mobile composer auto-collapse or timeline auto-pagination)
 * re-anchors directly at the scroll site instead of guessing with fixed timeouts.
 */
export function runProgrammaticScroll(
  scroller: HTMLElement,
  mutate: () => void,
  options?: ProgrammaticScrollOptions,
): void {
  const rec = getOrCreateRecord(scroller);
  rec.depth += 1;
  try {
    mutate();
  } finally {
    rec.depth -= 1;
  }
  const event: ProgrammaticScrollEvent = {
    scroller,
    smooth: Boolean(options?.smooth),
    targetTop:
      options?.targetTop !== undefined && Number.isFinite(options.targetTop)
        ? options.targetTop
        : null,
  };
  const currentTop = clampScrollPosition(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
  rec.lastSmoothTop = currentTop;
  if (event.smooth && event.targetTop !== null) {
    const clampedTarget = clampScrollPosition(event.targetTop, scroller.scrollHeight, scroller.clientHeight);
    if (Math.abs(currentTop - clampedTarget) <= ARRIVAL_EPSILON_PX) {
      rec.smoothTargetTop = null;
      detachCancelDomListeners(rec);
    } else {
      rec.smoothTargetTop = clampedTarget;
      ensureCancelDomListeners(scroller, rec);
    }
  } else {
    rec.smoothTargetTop = null;
    detachCancelDomListeners(rec);
  }
  for (const listener of rec.listeners) {
    listener(event);
  }
}

export interface ProgrammaticScrollTrackerOptions {
  /** Called synchronously after `runProgrammaticScroll` finishes on `scroller`. */
  onProgrammatic?: (event: ProgrammaticScrollEvent, clampedTop: number) => void;
  /** Called when an in-flight smooth programmatic scroll is cancelled by user input or `scrollend`. */
  onCancel?: (clampedTop: number) => void;
}

export interface ProgrammaticScrollTracker {
  /**
   * Returns true if the current scroll event at `clampedTop` belongs to a
   * synchronous or in-flight smooth programmatic scroll, advancing shared
   * per-scroller tracking state until exact arrival (`<= 0.01px` from target),
   * user interruption, direction reversal, or overshoot.
   *
   * Passing the originating DOM `scrollEvent` ensures multiple subscribers on
   * the same `scroller` receive the same decision for a single scroll event
   * (including on the final arrival frame).
   */
  consumeScroll: (clampedTop: number, scrollEvent?: Event) => boolean;
  /** Cancels any active smooth programmatic scroll tracking on `scroller`. */
  cancel: () => void;
  /** Detaches this tracker's callbacks without discarding in-flight scroller state. */
  dispose: () => void;
}

/**
 * Shared programmatic-scroll lifecycle tracker for scroll-reactive features
 * (timeline pagination, mobile composer auto-collapse). State lives per
 * `scroller` DOM node so effect re-subscriptions (e.g. live messages arriving
 * mid-scroll) preserve an in-flight smooth scroll target through the final
 * arrival frame (`1400 -> 500 -> 40 -> 2 -> 0`) while immediately yielding back
 * to manual scrolling on arrival, user interruption, direction reversal, or
 * overshoot.
 */
export function createProgrammaticScrollTracker(
  scroller: HTMLElement,
  options?: ProgrammaticScrollTrackerOptions,
): ProgrammaticScrollTracker {
  const rec = getOrCreateRecord(scroller);

  const onProgrammatic = (event: ProgrammaticScrollEvent) => {
    const currentTop = clampScrollPosition(scroller.scrollTop, scroller.scrollHeight, scroller.clientHeight);
    options?.onProgrammatic?.(event, currentTop);
  };
  rec.listeners.add(onProgrammatic);

  const onCancel = options?.onCancel;
  if (onCancel) {
    rec.cancelListeners.add(onCancel);
  }

  const consumeScroll = (clampedTop: number, scrollEvent?: Event): boolean => {
    if (scrollEvent) {
      const cached = rec.consumedEvents.get(scrollEvent);
      if (cached !== undefined) return cached;
    }

    const recordAndReturn = (result: boolean): boolean => {
      if (scrollEvent) rec.consumedEvents.set(scrollEvent, result);
      return result;
    };

    if (rec.depth > 0) {
      rec.lastSmoothTop = clampedTop;
      return recordAndReturn(true);
    }
    if (rec.smoothTargetTop === null) {
      rec.lastSmoothTop = clampedTop;
      return recordAndReturn(false);
    }

    const prevTop = rec.lastSmoothTop;
    const target = clampScrollPosition(rec.smoothTargetTop, scroller.scrollHeight, scroller.clientHeight);
    if (Math.abs(prevTop - target) <= ARRIVAL_EPSILON_PX) {
      rec.smoothTargetTop = null;
      detachCancelDomListeners(rec);
      rec.lastSmoothTop = clampedTop;
      return recordAndReturn(false);
    }

    const animatingUp = prevTop > target;
    const withinPath = animatingUp
      ? clampedTop <= prevTop && clampedTop >= target - OVERSHOOT_SLACK_PX
      : clampedTop >= prevTop && clampedTop <= target + OVERSHOOT_SLACK_PX;
    if (!withinPath) {
      rec.smoothTargetTop = null;
      detachCancelDomListeners(rec);
      rec.lastSmoothTop = clampedTop;
      return recordAndReturn(false);
    }

    rec.lastSmoothTop = clampedTop;
    const arrived = animatingUp
      ? clampedTop <= target + ARRIVAL_EPSILON_PX
      : clampedTop >= target - ARRIVAL_EPSILON_PX;
    if (arrived) {
      rec.smoothTargetTop = null;
      detachCancelDomListeners(rec);
    }
    return recordAndReturn(true);
  };

  return {
    consumeScroll,
    cancel: () => cancelSmoothRecord(scroller, rec, true),
    dispose: () => {
      rec.listeners.delete(onProgrammatic);
      if (onCancel) rec.cancelListeners.delete(onCancel);
    },
  };
}

export function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

/**
 * Scrolls `scroller` to the very top (`top: 0`) inside a programmatic scroll
 * boundary so scroll-reactive UI (mobile composer auto-collapse, timeline
 * auto-pagination) does not misinterpret the jump as a manual scroll gesture.
 */
export function scrollElementToTop(scroller: HTMLElement): void {
  const smooth = !prefersReducedMotion() && typeof scroller.scrollTo === 'function';
  runProgrammaticScroll(
    scroller,
    () => {
      if (typeof scroller.scrollTo === 'function') {
        scroller.scrollTo({ top: 0, behavior: smooth ? 'smooth' : 'auto' });
      } else {
        scroller.scrollTop = 0;
      }
    },
    { smooth, targetTop: 0 },
  );
}
