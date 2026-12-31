export interface PinchPoint {
  x: number;
  y: number;
}

export interface PinchUpdate {
  /** Clamped value computed from startValue * (currentDistance / startDistance). */
  value: number;
  /** Raw distance ratio relative to the gesture start distance. */
  ratio: number;
  /** Current midpoint between the two active touches (client coordinates). */
  midpoint: PinchPoint;
  /** Midpoint delta since the previous touchmove sample. */
  deltaMidpoint: PinchPoint;
}

export interface AttachPinchZoomOptions {
  /** Returns the current numeric value at gesture start (e.g. font size px or zoom scale). */
  getValue: () => number;
  min: number;
  max: number;
  /** Optional quantization step (e.g. 1 for integer font sizes, 0.01 for zoom factors). */
  step?: number;
  /** Minimum two-finger distance in px required to anchor a pinch gesture. Defaults to 12. */
  minDistancePx?: number;
  /** Optional capture flag for touch listeners (useful when wrapping widgets like Monaco). */
  capture?: boolean;
  /** Optional predicate restricting valid pinch touches to a specific sub-region of `element`. */
  shouldAcceptTarget?: (target: EventTarget | null) => boolean;
  /** Optional predicate to skip touches starting on interactive controls (e.g. buttons). */
  shouldIgnoreTarget?: (target: EventTarget | null) => boolean;
  onStart?: () => void;
  onChange: (update: PinchUpdate) => void;
  onEnd?: () => void;
}

const DEFAULT_MIN_DISTANCE_PX = 12;
const PINCH_HOST_ATTR = 'data-pinch-zoom-host';

export function computePinchDistance(a: PinchPoint, b: PinchPoint): number {
  return Math.hypot(b.x - a.x, b.y - a.y);
}

export function computePinchMidpoint(a: PinchPoint, b: PinchPoint): PinchPoint {
  return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
}

export function computePinchedValue(
  startValue: number,
  startDistance: number,
  currentDistance: number,
  min: number,
  max: number,
  step?: number,
): number {
  const safeMin = Math.min(min, max);
  const safeMax = Math.max(min, max);
  if (!Number.isFinite(startValue) || !Number.isFinite(startDistance) || startDistance <= 0) {
    return Math.max(safeMin, Math.min(safeMax, Number.isFinite(startValue) ? startValue : safeMin));
  }
  const safeDist = Number.isFinite(currentDistance) && currentDistance > 0 ? currentDistance : startDistance;
  let next = startValue * (safeDist / startDistance);
  if (step && Number.isFinite(step) && step > 0) {
    next = Math.round(next / step) * step;
    // Avoid IEEE-754 trailing decimals like 1.2000000000000002
    const decimals = Math.max(0, Math.ceil(-Math.log10(step)));
    next = Number(next.toFixed(decimals));
  }
  return Math.max(safeMin, Math.min(safeMax, next));
}

function isOwnedTouch(element: HTMLElement, touch: Touch, options: AttachPinchZoomOptions): boolean {
  const target = touch.target;
  if (!(target instanceof Node)) return false;
  const targetEl = target instanceof Element ? target : target.parentElement;
  const closestHost = targetEl?.closest(`[${PINCH_HOST_ATTR}]`);
  if (closestHost !== element) return false;

  if (options.shouldAcceptTarget && !options.shouldAcceptTarget(target)) return false;
  if (options.shouldIgnoreTarget?.(target)) return false;
  return true;
}

function findTrackedPair(
  touches: TouchList,
  ids: readonly [number, number],
): [PinchPoint, PinchPoint] | null {
  let first: PinchPoint | null = null;
  let second: PinchPoint | null = null;
  for (let i = 0; i < touches.length; i += 1) {
    const touch = touches.item(i);
    if (!touch) continue;
    if (touch.identifier === ids[0]) first = { x: touch.clientX, y: touch.clientY };
    else if (touch.identifier === ids[1]) second = { x: touch.clientX, y: touch.clientY };
  }
  return first && second ? [first, second] : null;
}

/**
 * Attaches two-finger pinch-to-zoom touch listeners to an element while enforcing
 * strict per-touch ownership, touch identifier tracking, and single-owner arbitration
 * across nested or sibling pinch containers.
 */
export function attachPinchZoom(element: HTMLElement, options: AttachPinchZoomOptions): () => void {
  const minDistancePx = options.minDistancePx ?? DEFAULT_MIN_DISTANCE_PX;
  const capture = options.capture ?? false;
  element.setAttribute(PINCH_HOST_ATTR, '');

  let trackedIds: [number, number] | null = null;
  let active = false;
  let startValue = 0;
  let startDistance = 0;
  let lastMidpoint: PinchPoint = { x: 0, y: 0 };

  const anchor = (pair: [PinchPoint, PinchPoint]): boolean => {
    const dist = computePinchDistance(pair[0], pair[1]);
    if (dist < minDistancePx) return false;
    active = true;
    startValue = options.getValue();
    startDistance = dist;
    lastMidpoint = computePinchMidpoint(pair[0], pair[1]);
    options.onStart?.();
    return true;
  };

  const finish = () => {
    const wasActive = active;
    trackedIds = null;
    active = false;
    startDistance = 0;
    if (wasActive) {
      options.onEnd?.();
    }
  };

  const onTouchStart = (event: TouchEvent) => {
    if (event.touches.length !== 2) {
      if (trackedIds !== null) finish();
      return;
    }
    const first = event.touches.item(0);
    const second = event.touches.item(1);
    if (!first || !second || first.identifier === second.identifier) return;

    if (
      !isOwnedTouch(element, first, options) ||
      !isOwnedTouch(element, second, options)
    ) {
      if (trackedIds !== null) finish();
      return;
    }

    trackedIds = [first.identifier, second.identifier];
    active = false;
    startDistance = 0;

    anchor([
      { x: first.clientX, y: first.clientY },
      { x: second.clientX, y: second.clientY },
    ]);
  };

  const onTouchMove = (event: TouchEvent) => {
    if (trackedIds === null) return;
    if (event.touches.length !== 2) {
      finish();
      return;
    }

    const pair = findTrackedPair(event.touches, trackedIds);
    if (!pair) {
      finish();
      return;
    }

    if (!active) {
      if (!anchor(pair)) return;
    }

    if (event.cancelable) event.preventDefault();
    const curDistance = computePinchDistance(pair[0], pair[1]);
    if (curDistance <= 0 || startDistance <= 0) return;

    const midpoint = computePinchMidpoint(pair[0], pair[1]);
    const deltaMidpoint = {
      x: midpoint.x - lastMidpoint.x,
      y: midpoint.y - lastMidpoint.y,
    };
    lastMidpoint = midpoint;

    const value = computePinchedValue(
      startValue,
      startDistance,
      curDistance,
      options.min,
      options.max,
      options.step,
    );
    options.onChange({
      value,
      ratio: curDistance / startDistance,
      midpoint,
      deltaMidpoint,
    });
  };

  const onTouchEnd = (event: TouchEvent) => {
    if (trackedIds === null) return;
    if (event.touches.length < 2 || !findTrackedPair(event.touches, trackedIds)) {
      finish();
    }
  };

  const onTouchCancel = () => {
    if (trackedIds !== null) finish();
  };

  element.addEventListener('touchstart', onTouchStart, { passive: true, capture });
  element.addEventListener('touchmove', onTouchMove, { passive: false, capture });
  element.addEventListener('touchend', onTouchEnd, { passive: true, capture });
  element.addEventListener('touchcancel', onTouchCancel, { passive: true, capture });

  return () => {
    finish();
    element.removeAttribute(PINCH_HOST_ATTR);
    element.removeEventListener('touchstart', onTouchStart, { capture });
    element.removeEventListener('touchmove', onTouchMove, { capture });
    element.removeEventListener('touchend', onTouchEnd, { capture });
    element.removeEventListener('touchcancel', onTouchCancel, { capture });
  };
}
