// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import {
  attachPinchZoom,
  computePinchDistance,
  computePinchMidpoint,
  computePinchedValue,
} from './pinchZoom';

interface TouchSpec {
  id?: number;
  x: number;
  y: number;
  target?: EventTarget;
}

function makeTouchList(points: TouchSpec[], defaultTarget: EventTarget): TouchList {
  const list = points.map((p, idx) => ({
    identifier: p.id ?? idx,
    clientX: p.x,
    clientY: p.y,
    target: p.target ?? defaultTarget,
  })) as unknown as Touch[];
  return Object.assign(list, {
    item: (index: number) => list[index] ?? null,
  }) as unknown as TouchList;
}

function dispatchTouch(
  el: HTMLElement,
  type: 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel',
  points: TouchSpec[],
  eventTarget: EventTarget = el,
): Event {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'touches', { value: makeTouchList(points, eventTarget) });
  el.dispatchEvent(event);
  return event;
}

describe('pinchZoom', () => {
  it('computes pinch distance, midpoint, and clamped stepped values', () => {
    expect(computePinchDistance({ x: 0, y: 0 }, { x: 30, y: 40 })).toBe(50);
    expect(computePinchMidpoint({ x: 10, y: 20 }, { x: 30, y: 60 })).toEqual({ x: 20, y: 40 });

    expect(computePinchedValue(14, 100, 150, 10, 24, 1)).toBe(21);
    expect(computePinchedValue(14, 100, 50, 10, 24, 1)).toBe(10);
    expect(computePinchedValue(14, 100, 300, 10, 24, 1)).toBe(24);
    expect(computePinchedValue(1, 100, 125, 0.25, 4, 0.01)).toBe(1.25);
    expect(computePinchedValue(1, 100, 10, 0.25, 4, 0.01)).toBe(0.25);
  });

  it('tracks two-finger pinch gestures and ignores single-finger touches', () => {
    const el = document.createElement('div');
    let current = 14;
    const onStart = vi.fn();
    const onChange = vi.fn((u) => {
      current = u.value;
    });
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

    dispatchTouch(el, 'touchstart', [{ x: 10, y: 10 }]);
    const singleMove = dispatchTouch(el, 'touchmove', [{ x: 20, y: 50 }]);
    expect(singleMove.defaultPrevented).toBe(false);
    expect(onStart).not.toHaveBeenCalled();
    expect(onChange).not.toHaveBeenCalled();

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

  it('does not trigger when two touches land in different sibling pinch containers', () => {
    const root = document.createElement('div');
    const left = document.createElement('div');
    const right = document.createElement('div');
    root.append(left, right);
    document.body.appendChild(root);

    const onLeft = vi.fn();
    const onRight = vi.fn();
    const detachLeft = attachPinchZoom(left, {
      getValue: () => 14,
      min: 10,
      max: 24,
      step: 1,
      onChange: onLeft,
    });
    const detachRight = attachPinchZoom(right, {
      getValue: () => 14,
      min: 10,
      max: 24,
      step: 1,
      onChange: onRight,
    });

    // Finger 0 touches `left`, finger 1 touches `right`, then both move.
    dispatchTouch(left, 'touchstart', [{ id: 1, x: 0, y: 0, target: left }]);
    dispatchTouch(right, 'touchstart', [
      { id: 1, x: 0, y: 0, target: left },
      { id: 2, x: 100, y: 0, target: right },
    ]);
    const leftMove = dispatchTouch(left, 'touchmove', [
      { id: 1, x: 0, y: 0, target: left },
      { id: 2, x: 160, y: 0, target: right },
    ]);
    const rightMove = dispatchTouch(right, 'touchmove', [
      { id: 1, x: 0, y: 0, target: left },
      { id: 2, x: 160, y: 0, target: right },
    ]);

    expect(leftMove.defaultPrevented).toBe(false);
    expect(rightMove.defaultPrevented).toBe(false);
    expect(onLeft).not.toHaveBeenCalled();
    expect(onRight).not.toHaveBeenCalled();

    detachLeft();
    detachRight();
    root.remove();
  });

  it('arbitrates nested pinch containers so only the innermost owned host handles the gesture', () => {
    const outer = document.createElement('div');
    const inner = document.createElement('div');
    const leaf = document.createElement('span');
    inner.appendChild(leaf);
    outer.appendChild(inner);
    document.body.appendChild(outer);

    const onOuter = vi.fn();
    const onInner = vi.fn();
    const detachOuter = attachPinchZoom(outer, {
      getValue: () => 14,
      min: 10,
      max: 24,
      step: 1,
      capture: true,
      onChange: onOuter,
    });
    const detachInner = attachPinchZoom(inner, {
      getValue: () => 14,
      min: 10,
      max: 24,
      step: 1,
      onChange: onInner,
    });

    dispatchTouch(leaf, 'touchstart', [
      { id: 1, x: 0, y: 0, target: leaf },
      { id: 2, x: 100, y: 0, target: leaf },
    ]);
    dispatchTouch(leaf, 'touchmove', [
      { id: 1, x: 0, y: 0, target: leaf },
      { id: 2, x: 150, y: 0, target: leaf },
    ]);
    dispatchTouch(leaf, 'touchend', []);

    expect(onInner).toHaveBeenCalled();
    expect(onOuter).not.toHaveBeenCalled();

    detachInner();
    detachOuter();
    outer.remove();
  });

  it('supports shouldAcceptTarget and shouldIgnoreTarget and tracks exact touch identifiers', () => {
    const wrap = document.createElement('div');
    const header = document.createElement('div');
    const body = document.createElement('div');
    const btn = document.createElement('button');
    body.appendChild(btn);
    wrap.append(header, body);

    const onChange = vi.fn();
    const onEnd = vi.fn();
    const detach = attachPinchZoom(wrap, {
      getValue: () => 14,
      min: 10,
      max: 24,
      step: 1,
      shouldAcceptTarget: (t) => t instanceof Node && body.contains(t),
      shouldIgnoreTarget: (t) => t instanceof Element && Boolean(t.closest('button')),
      onChange,
      onEnd,
    });

    // Touches in header or on button are rejected.
    dispatchTouch(header, 'touchstart', [
      { id: 1, x: 0, y: 0, target: header },
      { id: 2, x: 100, y: 0, target: header },
    ]);
    dispatchTouch(header, 'touchmove', [
      { id: 1, x: 0, y: 0, target: header },
      { id: 2, x: 150, y: 0, target: header },
    ]);
    expect(onChange).not.toHaveBeenCalled();

    dispatchTouch(btn, 'touchstart', [
      { id: 1, x: 0, y: 0, target: btn },
      { id: 2, x: 100, y: 0, target: btn },
    ]);
    dispatchTouch(btn, 'touchmove', [
      { id: 1, x: 0, y: 0, target: btn },
      { id: 2, x: 150, y: 0, target: btn },
    ]);
    expect(onChange).not.toHaveBeenCalled();

    // Valid touches in body start, and replacing a tracked touch identifier ends cleanly.
    dispatchTouch(body, 'touchstart', [
      { id: 10, x: 0, y: 0, target: body },
      { id: 20, x: 100, y: 0, target: body },
    ]);
    dispatchTouch(body, 'touchmove', [
      { id: 10, x: 0, y: 0, target: body },
      { id: 20, x: 150, y: 0, target: body },
    ]);
    expect(onChange).toHaveBeenCalledTimes(1);

    // Different identifier 30 replaces 20 -> gesture ends without jumping.
    dispatchTouch(body, 'touchmove', [
      { id: 10, x: 0, y: 0, target: body },
      { id: 30, x: 200, y: 0, target: body },
    ]);
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onEnd).toHaveBeenCalledTimes(1);

    detach();
  });
});
