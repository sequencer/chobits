import { useEffect, type RefObject } from 'react';

export type DrawerSide = 'left' | 'right';

export interface DrawerSwipeInput {
  side: DrawerSide;
  dx: number;
  dy: number;
  width: number;
  velocityPxPerMs: number;
}

export interface DrawerSwipeResult {
  offsetPx: number;
  progress: number;
  shouldDismiss: boolean;
}

const DISMISS_DISTANCE_RATIO = 0.32;
const DISMISS_VELOCITY_PX_PER_MS = 0.45;
const AXIS_LOCK_MIN_PX = 10;
const AXIS_LOCK_RATIO = 1.25;

const IGNORED_TOUCH_TARGET_SELECTOR = [
  'input',
  'textarea',
  'select',
  'pre',
  "[data-streamdown='code-block-body']",
  "[data-streamdown='table-wrapper']",
  '.cb-editor-tabs',
  '.monaco-editor',
  '.cb-path-bar',
].join(', ');

/** Evaluates horizontal swipe-to-dismiss displacement, backdrop progress, and commit threshold. */
export function evaluateDrawerSwipe(input: DrawerSwipeInput): DrawerSwipeResult {
  const safeWidth = Math.max(1, Number.isFinite(input.width) ? input.width : 1);
  const dx = Number.isFinite(input.dx) ? input.dx : 0;
  const velocity = Number.isFinite(input.velocityPxPerMs) ? input.velocityPxPerMs : 0;

  if (input.side === 'left') {
    const offsetPx = Math.max(-safeWidth, Math.min(0, dx));
    const progress = Math.min(1, Math.abs(offsetPx) / safeWidth);
    const shouldDismiss = -dx > safeWidth * DISMISS_DISTANCE_RATIO || velocity < -DISMISS_VELOCITY_PX_PER_MS;
    return { offsetPx, progress, shouldDismiss };
  }

  const offsetPx = Math.min(safeWidth, Math.max(0, dx));
  const progress = Math.min(1, Math.abs(offsetPx) / safeWidth);
  const shouldDismiss = dx > safeWidth * DISMISS_DISTANCE_RATIO || velocity > DISMISS_VELOCITY_PX_PER_MS;
  return { offsetPx, progress, shouldDismiss };
}

export interface UseMobileDrawerSwipeOptions {
  openSide: DrawerSide | null;
  shellRef: RefObject<HTMLDivElement | null>;
  onDismiss: () => void;
}

/**
 * Adds compositor-driven swipe-to-dismiss gestures on open mobile drawers
 * (`.gl-left` / `.gl-right`) and their backdrop without React re-renders during drag.
 */
export function useMobileDrawerSwipe({
  openSide,
  shellRef,
  onDismiss,
}: UseMobileDrawerSwipeOptions): void {
  useEffect(() => {
    if (!openSide || typeof window === 'undefined') return undefined;
    const shell = shellRef.current;
    if (!shell) return undefined;

    const drawerSelector = openSide === 'left' ? ':scope > .gl-left' : ':scope > .gl-right';
    const drawer = shell.querySelector<HTMLElement>(drawerSelector);
    const backdrop = shell.querySelector<HTMLElement>(':scope > .gl-mobile-backdrop');
    if (!drawer) return undefined;

    let activeTouchId: number | null = null;
    let startX = 0;
    let startY = 0;
    let lastX = 0;
    let lastTime = 0;
    let velocity = 0;
    let axisLocked: 'horizontal' | 'vertical' | null = null;
    let drawerWidth = 0;

    const clearInlineStyles = () => {
      drawer.classList.remove('is-swiping');
      drawer.style.removeProperty('transform');
      if (backdrop) {
        backdrop.style.removeProperty('opacity');
        backdrop.style.removeProperty('transition');
      }
    };

    const findTouch = (list: TouchList, id: number): Touch | null => {
      for (let i = 0; i < list.length; i++) {
        const t = list.item(i);
        if (t && t.identifier === id) return t;
      }
      return null;
    };

    const resetGesture = () => {
      activeTouchId = null;
      axisLocked = null;
      velocity = 0;
      clearInlineStyles();
    };

    const onTouchStart = (e: TouchEvent) => {
      if (e.touches.length !== 1) return;
      const target = e.target;
      if (target instanceof Element && target.closest(IGNORED_TOUCH_TARGET_SELECTOR)) return;
      const touch = e.touches.item(0);
      if (!touch) return;
      activeTouchId = touch.identifier;
      startX = touch.clientX;
      startY = touch.clientY;
      lastX = touch.clientX;
      lastTime = e.timeStamp;
      velocity = 0;
      axisLocked = null;
      drawerWidth = drawer.getBoundingClientRect().width || window.innerWidth;
    };

    const onTouchMove = (e: TouchEvent) => {
      if (activeTouchId === null) return;
      const touch = findTouch(e.touches, activeTouchId);
      if (!touch) return;

      const dx = touch.clientX - startX;
      const dy = touch.clientY - startY;

      if (axisLocked === null) {
        if (Math.abs(dx) < AXIS_LOCK_MIN_PX && Math.abs(dy) < AXIS_LOCK_MIN_PX) return;
        if (Math.abs(dx) > Math.abs(dy) * AXIS_LOCK_RATIO) {
          axisLocked = 'horizontal';
          drawer.classList.add('is-swiping');
          if (backdrop) backdrop.style.transition = 'none';
        } else {
          axisLocked = 'vertical';
          activeTouchId = null;
          return;
        }
      }

      if (axisLocked !== 'horizontal') return;

      const dt = e.timeStamp - lastTime;
      if (dt > 0) {
        const instantVelocity = (touch.clientX - lastX) / dt;
        velocity = velocity === 0 ? instantVelocity : velocity * 0.6 + instantVelocity * 0.4;
        lastX = touch.clientX;
        lastTime = e.timeStamp;
      }

      const result = evaluateDrawerSwipe({
        side: openSide,
        dx,
        dy,
        width: drawerWidth,
        velocityPxPerMs: velocity,
      });

      if (result.offsetPx !== 0 && e.cancelable) {
        e.preventDefault();
      }
      drawer.style.transform = `translate3d(${result.offsetPx}px, 0, 0)`;
      if (backdrop) {
        backdrop.style.opacity = `${Math.max(0, 1 - result.progress)}`;
      }
    };

    const onTouchEnd = (e: TouchEvent) => {
      if (activeTouchId === null) return;
      const touch = findTouch(e.changedTouches, activeTouchId);
      if (!touch) return;

      const locked = axisLocked;
      const dx = touch.clientX - startX;
      const dy = touch.clientY - startY;
      const finalVelocity = velocity;
      const width = drawerWidth;
      resetGesture();

      if (locked !== 'horizontal') return;
      const result = evaluateDrawerSwipe({
        side: openSide,
        dx,
        dy,
        width,
        velocityPxPerMs: finalVelocity,
      });
      if (result.shouldDismiss) {
        onDismiss();
      }
    };

    const onTouchCancel = () => {
      if (activeTouchId === null) return;
      resetGesture();
    };

    const targets: HTMLElement[] = backdrop ? [drawer, backdrop] : [drawer];
    for (const el of targets) {
      el.addEventListener('touchstart', onTouchStart, { passive: true });
      el.addEventListener('touchmove', onTouchMove, { passive: false });
      el.addEventListener('touchend', onTouchEnd, { passive: true });
      el.addEventListener('touchcancel', onTouchCancel, { passive: true });
    }

    return () => {
      clearInlineStyles();
      for (const el of targets) {
        el.removeEventListener('touchstart', onTouchStart);
        el.removeEventListener('touchmove', onTouchMove);
        el.removeEventListener('touchend', onTouchEnd);
        el.removeEventListener('touchcancel', onTouchCancel);
      }
    };
  }, [onDismiss, openSide, shellRef]);
}
