import { useEffect, useRef, type RefObject } from 'react';

export function appleKeyboard(): boolean {
  if (typeof navigator === 'undefined') return false;
  return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);
}

/** Interprets Ctrl (Cmd on macOS) with `=`, `-`, or `0` as zoom step. */
export function zoomStep(event: KeyboardEvent, apple: boolean): -1 | 0 | 1 | undefined {
  const modifier = apple ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
  if (!modifier || event.altKey) return undefined;
  if (
    event.key === '=' ||
    event.key === '+' ||
    event.code === 'Equal' ||
    event.code === 'NumpadAdd'
  ) {
    return 1;
  }
  if (event.key === '-' || event.code === 'Minus' || event.code === 'NumpadSubtract') return -1;
  if (event.key === '0' || event.code === 'Digit0' || event.code === 'Numpad0') return 0;
  return undefined;
}

const SIZES_ITS_TEXT = 'data-text-zoom';

/** Handles Ctrl+wheel / pinch zoom over an editor or tree host element. */
export function followZoomWheel(
  element: HTMLElement,
  onStep: (step: -1 | 1, at: [number, number]) => void,
) {
  let scrolled = 0;
  const wheel = (event: WheelEvent) => {
    if (!event.ctrlKey) return;
    event.preventDefault();
    event.stopPropagation();
    scrolled += event.deltaMode === WheelEvent.DOM_DELTA_PIXEL ? event.deltaY : event.deltaY * 40;
    if (Math.abs(scrolled) < 50) return;
    onStep(scrolled < 0 ? 1 : -1, [event.clientX, event.clientY]);
    scrolled = 0;
  };
  element.setAttribute(SIZES_ITS_TEXT, '');
  element.addEventListener('wheel', wheel, { passive: false, capture: true });
  return () => {
    element.removeAttribute(SIZES_ITS_TEXT);
    element.removeEventListener('wheel', wheel, { capture: true });
  };
}

/** Hooks Ctrl/Cmd `=`, `-`, `0` and Ctrl+wheel text zooming onto `host`. */
export function useTextZoom(
  host: RefObject<HTMLElement | null>,
  onZoom: (step: -1 | 0 | 1) => void,
  { whileOver = false }: { whileOver?: boolean } = {},
) {
  const zoom = useRef(onZoom);
  useEffect(() => {
    zoom.current = onZoom;
  });

  useEffect(() => {
    const element = host.current;
    if (!element) return;
    let over = false;
    const enter = () => {
      over = true;
    };
    const leave = () => {
      over = false;
    };
    const key = (event: KeyboardEvent) => {
      if (
        event.currentTarget === document &&
        (!over || (event.target instanceof Element && event.target.closest(`[${SIZES_ITS_TEXT}]`)))
      ) {
        return;
      }
      const step = zoomStep(event, appleKeyboard());
      if (step === undefined) return;
      event.preventDefault();
      event.stopPropagation();
      zoom.current(step);
    };
    element.addEventListener('keydown', key, { capture: true });
    if (whileOver) {
      element.addEventListener('pointerenter', enter);
      element.addEventListener('pointerleave', leave);
      document.addEventListener('keydown', key, { capture: true });
    }
    const stopWheel = followZoomWheel(element, (step) => zoom.current(step));
    return () => {
      element.removeEventListener('keydown', key, { capture: true });
      element.removeEventListener('pointerenter', enter);
      element.removeEventListener('pointerleave', leave);
      document.removeEventListener('keydown', key, { capture: true });
      stopWheel();
    };
  }, [host, whileOver]);
}
