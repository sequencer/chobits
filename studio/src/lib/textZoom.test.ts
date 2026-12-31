// @vitest-environment happy-dom
import { act, createElement, type RefObject } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { followZoomWheel, useTextZoom, zoomStep, type TextZoomPinchOptions } from './textZoom';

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

function ZoomHost({
  hostRef,
  onZoom,
  pinch,
}: {
  hostRef: RefObject<HTMLDivElement | null>;
  onZoom: (step: -1 | 0 | 1) => void;
  pinch?: TextZoomPinchOptions;
}) {
  useTextZoom(hostRef, onZoom, pinch ? { pinch } : undefined);
  return createElement('div', { ref: hostRef, 'data-testid': 'zoom-host' });
}

describe('textZoom', () => {
  let container: HTMLDivElement;
  let root: Root | null = null;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
  });

  afterEach(() => {
    act(() => {
      root?.unmount();
    });
    root = null;
    container.remove();
  });

  it('interprets Ctrl/Cmd +, -, and 0 keyboard shortcuts', () => {
    const mk = (init: KeyboardEventInit) => new KeyboardEvent('keydown', init);

    expect(zoomStep(mk({ key: '=', ctrlKey: true }), false)).toBe(1);
    expect(zoomStep(mk({ key: '+', ctrlKey: true }), false)).toBe(1);
    expect(zoomStep(mk({ key: '-', ctrlKey: true }), false)).toBe(-1);
    expect(zoomStep(mk({ key: '0', ctrlKey: true }), false)).toBe(0);
    expect(zoomStep(mk({ key: '=', metaKey: true }), true)).toBe(1);
    expect(zoomStep(mk({ key: '-', metaKey: true }), true)).toBe(-1);
    expect(zoomStep(mk({ key: '0', metaKey: true }), true)).toBe(0);

    expect(zoomStep(mk({ key: '=', metaKey: true }), false)).toBeUndefined();
    expect(zoomStep(mk({ key: '=', ctrlKey: true }), true)).toBeUndefined();
    expect(zoomStep(mk({ key: '=', ctrlKey: true, altKey: true }), false)).toBeUndefined();
    expect(zoomStep(mk({ key: '=' }), false)).toBeUndefined();
  });

  it('handles Ctrl+wheel zoom steps and ignores plain wheel events', () => {
    const mkWheel = (deltaY: number, ctrlKey: boolean) => {
      const event = new WheelEvent('wheel', {
        deltaY,
        deltaMode: WheelEvent.DOM_DELTA_PIXEL,
        cancelable: true,
        bubbles: true,
      });
      Object.defineProperties(event, {
        ctrlKey: { value: ctrlKey, configurable: true },
        clientX: { value: 0, configurable: true },
        clientY: { value: 0, configurable: true },
      });
      return event;
    };

    const el = document.createElement('div');
    const onStep = vi.fn();
    const stop = followZoomWheel(el, onStep);

    const plain = mkWheel(-120, false);
    el.dispatchEvent(plain);
    expect(plain.defaultPrevented).toBe(false);
    expect(onStep).not.toHaveBeenCalled();

    const zoomIn = mkWheel(-60, true);
    el.dispatchEvent(zoomIn);
    expect(zoomIn.defaultPrevented).toBe(true);
    expect(onStep).toHaveBeenCalledWith(1, [0, 0]);

    const zoomOut = mkWheel(60, true);
    el.dispatchEvent(zoomOut);
    expect(zoomOut.defaultPrevented).toBe(true);
    expect(onStep).toHaveBeenCalledWith(-1, [0, 0]);

    stop();
  });

  it('pinch-zooms using real font size and returns to exact start size after hitting max clamp (26px -> 28px -> 26px)', () => {
    let fontSize = 26;
    const onZoom = vi.fn();
    const onSetFontSize = vi.fn((next: number) => {
      fontSize = next;
    });
    const hostRef: RefObject<HTMLDivElement | null> = { current: null };

    root = createRoot(container);
    act(() => {
      root!.render(
        createElement(ZoomHost, {
          hostRef,
          onZoom,
          pinch: {
            getFontSize: () => fontSize,
            min: 10,
            max: 28,
            onSetFontSize,
          },
        }),
      );
    });

    const host = hostRef.current!;

    // Single-finger drag must not trigger pinch.
    dispatchTouch(host, 'touchstart', [{ id: 1, x: 20, y: 20 }]);
    const singleMove = dispatchTouch(host, 'touchmove', [{ id: 1, x: 20, y: 90 }]);
    expect(singleMove.defaultPrevented).toBe(false);
    expect(onSetFontSize).not.toHaveBeenCalled();

    // Start at 26px, double pinch distance -> clamps at 28px.
    dispatchTouch(host, 'touchstart', [
      { id: 1, x: 0, y: 0 },
      { id: 2, x: 100, y: 0 },
    ]);
    const expandMove = dispatchTouch(host, 'touchmove', [
      { id: 1, x: 0, y: 0 },
      { id: 2, x: 200, y: 0 },
    ]);
    expect(expandMove.defaultPrevented).toBe(true);
    expect(fontSize).toBe(28);

    // Return fingers to original distance -> returns cleanly to 26px (not drifted to 14px).
    dispatchTouch(host, 'touchmove', [
      { id: 1, x: 0, y: 0 },
      { id: 2, x: 100, y: 0 },
    ]);
    expect(fontSize).toBe(26);

    dispatchTouch(host, 'touchend', []);
    expect(onZoom).not.toHaveBeenCalled();
  });

  it('does not attach touch pinch when pinch options are omitted', () => {
    const onZoom = vi.fn();
    const hostRef: RefObject<HTMLDivElement | null> = { current: null };

    root = createRoot(container);
    act(() => {
      root!.render(createElement(ZoomHost, { hostRef, onZoom }));
    });

    const host = hostRef.current!;
    dispatchTouch(host, 'touchstart', [
      { id: 1, x: 0, y: 0 },
      { id: 2, x: 100, y: 0 },
    ]);
    const move = dispatchTouch(host, 'touchmove', [
      { id: 1, x: 0, y: 0 },
      { id: 2, x: 180, y: 0 },
    ]);
    expect(move.defaultPrevented).toBe(false);
    expect(onZoom).not.toHaveBeenCalled();
  });

  it('handles keyboard reset on the same zoom host', () => {
    const onZoom = vi.fn();
    const hostRef: RefObject<HTMLDivElement | null> = { current: null };
    root = createRoot(container);
    act(() => {
      root!.render(createElement(ZoomHost, { hostRef, onZoom }));
    });

    hostRef.current!.dispatchEvent(
      new KeyboardEvent('keydown', { key: '0', ctrlKey: true, cancelable: true }),
    );
    expect(onZoom).toHaveBeenCalledWith(0);
  });
});
