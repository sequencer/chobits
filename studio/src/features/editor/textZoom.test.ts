// @vitest-environment happy-dom
import { act, createElement, type RefObject } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { followZoomWheel, useTextZoom, zoomStep, type TextZoomPinchOptions } from './textZoom';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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
  el: EventTarget,
  type: 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel',
  points: Array<{ x: number; y: number }>,
): Event {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'touches', { value: makeTouchList(points) });
  el.dispatchEvent(event);
  return event;
}

function ZoomHost({
  hostRef,
  onZoom,
  pinch,
}: {
  hostRef: RefObject<HTMLElement | null>;
  onZoom: (step: -1 | 0 | 1) => void;
  pinch?: TextZoomPinchOptions;
}) {
  useTextZoom(hostRef, onZoom, pinch ? { pinch } : undefined);
  return null;
}

function createHostFixture() {
  const host = document.createElement('div');
  const inner = document.createElement('div');
  inner.textContent = 'code';
  const mermaidBlock = document.createElement('div');
  mermaidBlock.setAttribute('data-streamdown', 'mermaid-block');
  const mermaidChild = document.createElement('div');
  mermaidChild.textContent = 'diagram';
  mermaidBlock.appendChild(mermaidChild);
  host.append(inner, mermaidBlock);
  document.body.appendChild(host);
  return { host, inner, mermaidChild };
}

const container = document.createElement('div');
let root: ReturnType<typeof createRoot> | null = null;

afterEach(async () => {
  if (root && container.isConnected) {
    await act(async () => root!.unmount());
  }
  root = null;
  container.remove();
  vi.restoreAllMocks();
});

describe('zoomStep', () => {
  it('interprets Ctrl/Cmd with =, -, and 0 as zoom steps', () => {
    expect(zoomStep(new KeyboardEvent('keydown', { key: '=', ctrlKey: true }), false)).toBe(1);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '+', ctrlKey: true }), false)).toBe(1);
    expect(zoomStep(new KeyboardEvent('keydown', { code: 'NumpadAdd', ctrlKey: true }), false)).toBe(1);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '-', ctrlKey: true }), false)).toBe(-1);
    expect(zoomStep(new KeyboardEvent('keydown', { code: 'NumpadSubtract', ctrlKey: true }), false)).toBe(-1);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '0', ctrlKey: true }), false)).toBe(0);

    // Apple keyboards use Cmd (metaKey), not Ctrl
    expect(zoomStep(new KeyboardEvent('keydown', { key: '=', metaKey: true }), true)).toBe(1);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '-', metaKey: true }), true)).toBe(-1);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '0', metaKey: true }), true)).toBe(0);
    expect(zoomStep(new KeyboardEvent('keydown', { key: '=', ctrlKey: true }), true)).toBeUndefined();

    // Ignores wrong modifier or Alt combinations
    expect(zoomStep(new KeyboardEvent('keydown', { key: '=', metaKey: true }), false)).toBeUndefined();
    expect(zoomStep(new KeyboardEvent('keydown', { key: '=', ctrlKey: true, altKey: true }), false)).toBeUndefined();
    expect(zoomStep(new KeyboardEvent('keydown', { key: 'a', ctrlKey: true }), false)).toBeUndefined();
  });
});

function makeWheelEvent(init: {
  deltaY: number;
  deltaMode?: number;
  ctrlKey?: boolean;
  clientX?: number;
  clientY?: number;
}): WheelEvent {
  const event = new WheelEvent('wheel', {
    deltaY: init.deltaY,
    deltaMode: init.deltaMode ?? WheelEvent.DOM_DELTA_PIXEL,
    cancelable: true,
    bubbles: true,
  });
  Object.defineProperties(event, {
    ctrlKey: { value: Boolean(init.ctrlKey), configurable: true },
    clientX: { value: init.clientX ?? 0, configurable: true },
    clientY: { value: init.clientY ?? 0, configurable: true },
  });
  return event;
}

describe('followZoomWheel', () => {
  it('emits +1/-1 on Ctrl+wheel and ignores non-Ctrl wheel events', () => {
    const el = document.createElement('div');
    const onStep = vi.fn();
    const stop = followZoomWheel(el, onStep);

    expect(el.hasAttribute('data-text-zoom')).toBe(true);

    // Regular scroll without Ctrl should pass through untouched
    const regularWheel = makeWheelEvent({ deltaY: -120, ctrlKey: false });
    el.dispatchEvent(regularWheel);
    expect(regularWheel.defaultPrevented).toBe(false);
    expect(onStep).not.toHaveBeenCalled();

    // Ctrl+wheel up zooms in (+1)
    const zoomIn = makeWheelEvent({ deltaY: -60, ctrlKey: true, clientX: 120, clientY: 80 });
    el.dispatchEvent(zoomIn);
    expect(zoomIn.defaultPrevented).toBe(true);
    expect(onStep).toHaveBeenLastCalledWith(1, [120, 80]);

    // Ctrl+wheel down zooms out (-1)
    const zoomOut = makeWheelEvent({ deltaY: 60, ctrlKey: true, clientX: 40, clientY: 50 });
    el.dispatchEvent(zoomOut);
    expect(zoomOut.defaultPrevented).toBe(true);
    expect(onStep).toHaveBeenLastCalledWith(-1, [40, 50]);

    stop();
    expect(el.hasAttribute('data-text-zoom')).toBe(false);
  });
});

describe('useTextZoom touch pinch', () => {
  it('emits +1 and -1 steps on two-finger pinch-out/pinch-in and ignores single-finger touches', async () => {
    const onZoom = vi.fn();
    const { host, inner, mermaidChild } = createHostFixture();
    const hostRef: RefObject<HTMLElement | null> = { current: host };
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(createElement(ZoomHost, { hostRef, onZoom }));
    });

    // Single-finger scroll/tap passes straight through untouched
    dispatchTouch(inner, 'touchstart', [{ x: 20, y: 20 }]);
    const singleMove = dispatchTouch(inner, 'touchmove', [{ x: 20, y: 90 }]);
    expect(singleMove.defaultPrevented).toBe(false);
    expect(onZoom).not.toHaveBeenCalled();
    dispatchTouch(inner, 'touchend', []);

    // Two-finger pinch-out (spread 100px -> 115px => +2 steps)
    dispatchTouch(inner, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
    const spreadMove = dispatchTouch(inner, 'touchmove', [{ x: 0, y: 0 }, { x: 115, y: 0 }]);
    expect(spreadMove.defaultPrevented).toBe(true);
    expect(onZoom).toHaveBeenCalled();
    expect(onZoom.mock.calls.every(([step]) => step === 1)).toBe(true);
    expect(onZoom.mock.calls.length).toBeGreaterThanOrEqual(1);
    dispatchTouch(inner, 'touchend', [{ x: 0, y: 0 }]);

    // Two-finger pinch-in (compress 100px -> 80px => -1 steps)
    onZoom.mockClear();
    dispatchTouch(host, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
    const pinchInMove = dispatchTouch(host, 'touchmove', [{ x: 0, y: 0 }, { x: 80, y: 0 }]);
    expect(pinchInMove.defaultPrevented).toBe(true);
    expect(onZoom).toHaveBeenCalled();
    expect(onZoom.mock.calls.every(([step]) => step === -1)).toBe(true);
    dispatchTouch(host, 'touchend', []);

    // Touches inside nested mermaid block are ignored by outer text zoom host
    onZoom.mockClear();
    dispatchTouch(mermaidChild, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
    const mermaidMove = dispatchTouch(mermaidChild, 'touchmove', [{ x: 0, y: 0 }, { x: 150, y: 0 }]);
    expect(mermaidMove.defaultPrevented).toBe(false);
    expect(onZoom).not.toHaveBeenCalled();

    host.remove();
  });

  it('supports direct fontSize pinch option when provided', async () => {
    let fontSize = 13;
    const onZoom = vi.fn();
    const onSetFontSize = vi.fn((next: number) => {
      fontSize = next;
    });
    const { host } = createHostFixture();
    const hostRef: RefObject<HTMLElement | null> = { current: host };

    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(
        createElement(ZoomHost, {
          hostRef,
          onZoom,
          pinch: { getFontSize: () => fontSize, min: 10, max: 28, onSetFontSize },
        }),
      );
    });

    dispatchTouch(host, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
    dispatchTouch(host, 'touchmove', [{ x: 0, y: 0 }, { x: 150, y: 0 }]);
    expect(onSetFontSize).toHaveBeenLastCalledWith(20);
    expect(fontSize).toBe(20);
    expect(onZoom).not.toHaveBeenCalled();

    host.remove();
  });
});
