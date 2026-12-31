// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import {
  attachPinchZoom,
  computePinchDistance,
  computePinchMidpoint,
  computePinchedValue,
} from './pinchZoom';

function makeTouchList(points: Array<{ x: number; y: number }>): TouchList {
  const list = points.map((p, idx) => ({
    identifier: idx,
    clientX: p.x,
    clientY: p.y,
  })) as unknown as Touch[];
  return Object.assign(list, {
    item: (index: number) => list[index] ?? null,
  }) as unknown as TouchList;
}

function dispatchTouch(
  el: HTMLElement,
  type: 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel',
  points: Array<{ x: number; y: number }>,
  target?: EventTarget,
): Event {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'touches', { value: makeTouchList(points) });
  if (target) {
    Object.defineProperty(event, 'target', { value: target });
  }
  el.dispatchEvent(event);
  return event;
}

describe('pinchZoom', () => {
  it('computes pinch distance, midpoint, and clamped stepped values', () => {
    expect(computePinchDistance({ x: 0, y: 0 }, { x: 30, y: 40 })).toBe(50);
    expect(computePinchMidpoint({ x: 10, y: 20 }, { x: 30, y: 60 })).toEqual({ x: 20, y: 40 });

    // Integer font-size stepping
    expect(computePinchedValue(14, 100, 150, 10, 24, 1)).toBe(21);
    expect(computePinchedValue(14, 100, 50, 10, 24, 1)).toBe(10);
    expect(computePinchedValue(14, 100, 300, 10, 24, 1)).toBe(24);

    // Continuous zoom factor stepping
    expect(computePinchedValue(1, 100, 125, 0.25, 4, 0.01)).toBe(1.25);
    expect(computePinchedValue(1, 100, 10, 0.25, 4, 0.01)).toBe(0.25);
  });

  it('tracks two-finger pinch gestures and ignores single-finger touches', () => {
    const el = document.createElement('div');
    let current = 14;
    const onStart = vi.fn();
    const onChange = vi.fn((u) => { current = u.value; });
    const onEnd = vi.fn();

    const detach = attachPinchZoom(el, {
      getValue: () => current,
      min: 10,
      max: 24,
      step: 1,
      onStart,
      onChange,
      onEnd,
    });

    // Single finger should be completely ignored and not prevented.
    dispatchTouch(el, 'touchstart', [{ x: 10, y: 10 }]);
    const singleMove = dispatchTouch(el, 'touchmove', [{ x: 20, y: 50 }]);
    expect(singleMove.defaultPrevented).toBe(false);
    expect(onStart).not.toHaveBeenCalled();
    expect(onChange).not.toHaveBeenCalled();

    // Two-finger pinch zoom-in (distance 100 -> 150 => 14 -> 21)
    dispatchTouch(el, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
    expect(onStart).toHaveBeenCalledTimes(1);

    const pinchMove = dispatchTouch(el, 'touchmove', [{ x: 10, y: 20 }, { x: 160, y: 20 }]);
    expect(pinchMove.defaultPrevented).toBe(true);
    expect(onChange).toHaveBeenLastCalledWith({
      value: 21,
      ratio: 1.5,
      midpoint: { x: 85, y: 20 },
      deltaMidpoint: { x: 35, y: 20 },
    });

    dispatchTouch(el, 'touchend', [{ x: 10, y: 20 }]);
    expect(onEnd).toHaveBeenCalledTimes(1);

    detach();
  });

  it('skips touches matching shouldIgnoreTarget', () => {
    const el = document.createElement('div');
    const btn = document.createElement('button');
    el.appendChild(btn);
    const onChange = vi.fn();

    const detach = attachPinchZoom(el, {
      getValue: () => 14,
      min: 10,
      max: 24,
      shouldIgnoreTarget: (t) => t instanceof Element && Boolean(t.closest('button')),
      onChange,
    });

    dispatchTouch(el, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }], btn);
    const move = dispatchTouch(el, 'touchmove', [{ x: 0, y: 0 }, { x: 150, y: 0 }], btn);
    expect(move.defaultPrevented).toBe(false);
    expect(onChange).not.toHaveBeenCalled();

    detach();
  });
});
