import {
  useCallback, useEffect, useLayoutEffect, useRef,
  type CSSProperties, type Dispatch, type KeyboardEvent as ReactKeyboardEvent,
  type RefObject, type SetStateAction,
} from 'react';

export type CompletionTransitionPhase = 'entering' | 'idle' | 'exiting';
export type CompletionPlacement = 'below-caret' | 'above-container';
export interface CompletionAnchorCoords { top: number; left: number; maxHeight?: number; }

export interface BasePopupState {
  anchorStart: number;
  anchorEnd: number;
  coords: CompletionAnchorCoords;
  fuzzyQuery: string;
  activeKey: string;
  transitionPhase: CompletionTransitionPhase;
  error: string | null;
}

export const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;

export function focusNoScroll(el: HTMLElement | null): void {
  if (!el) return;
  try { el.focus({ preventScroll: true }); } catch { el.focus(); }
}

export function getPopupPositionStyle(placement: CompletionPlacement, coords: CompletionAnchorCoords): CSSProperties {
  if (placement === 'above-container') {
    const style: CSSProperties & { '--cb-popup-max-h'?: string } = { left: `${coords.left}px` };
    if (typeof coords.maxHeight === 'number' && Number.isFinite(coords.maxHeight)) {
      style['--cb-popup-max-h'] = `${coords.maxHeight}px`;
    }
    return style;
  }
  return { top: `${coords.top}px`, left: `${coords.left}px` };
}

const MIRROR_PROPS = [
  'boxSizing', 'width', 'fontFamily', 'fontSize', 'fontWeight', 'fontStyle',
  'letterSpacing', 'lineHeight', 'textTransform', 'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft',
] as const;
type MirrorProp = (typeof MIRROR_PROPS)[number];
interface CachedMirrorStyles { clientWidth: number; className: string; lineH: number; styles: Record<MirrorProp, string>; }

const styleCache = new WeakMap<HTMLTextAreaElement, CachedMirrorStyles>();
let sharedMirror: { doc: Document; el: HTMLDivElement; text: Text; marker: HTMLSpanElement; lastStyles: CachedMirrorStyles | null } | null = null;

/** Measures `{ top, left }` of `charIndex` inside `textarea` relative to `container` via cached style mirror. */
export function measureTextareaCaretCoords(
  textarea: HTMLTextAreaElement | null, container: HTMLElement | null, charIndex: number, placement: CompletionPlacement,
): CompletionAnchorCoords {
  const minMargin = placement === 'above-container' ? 0 : 20;
  const fallback: CompletionAnchorCoords = { top: 64, left: placement === 'above-container' ? 0 : 32 };
  if (typeof document === 'undefined' || !textarea) return fallback;
  const doc = textarea.ownerDocument ?? document;
  const win = doc.defaultView;
  if (!win || !doc.body) return fallback;

  let entry = styleCache.get(textarea);
  if (!entry || entry.clientWidth !== textarea.clientWidth || entry.className !== textarea.className) {
    const computed = win.getComputedStyle(textarea);
    const styles = {} as Record<MirrorProp, string>;
    for (const prop of MIRROR_PROPS) styles[prop] = computed[prop];
    if (!styles.width || styles.width === '0px') styles.width = `${Math.max(240, textarea.clientWidth || 560)}px`;
    entry = { clientWidth: textarea.clientWidth, className: textarea.className, lineH: parseFloat(computed.lineHeight) || 24, styles };
    styleCache.set(textarea, entry);
  }
  if (!sharedMirror || sharedMirror.doc !== doc) {
    const el = doc.createElement('div');
    el.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;white-space:pre-wrap;word-wrap:break-word;overflow-wrap:break-word;top:0;left:-9999px;';
    const text = doc.createTextNode('');
    const marker = doc.createElement('span');
    marker.textContent = '@';
    el.append(text, marker);
    sharedMirror = { doc, el, text, marker, lastStyles: null };
  }
  if (sharedMirror.lastStyles !== entry) {
    for (const prop of MIRROR_PROPS) sharedMirror.el.style[prop] = entry.styles[prop];
    sharedMirror.lastStyles = entry;
  }

  const textBefore = textarea.value.slice(0, Math.max(0, charIndex));
  sharedMirror.text.nodeValue = textBefore;
  doc.body.appendChild(sharedMirror.el);
  let rawTop = 0, rawLeft = 0;
  try {
    rawTop = sharedMirror.marker.offsetTop - textarea.scrollTop;
    rawLeft = sharedMirror.marker.offsetLeft - textarea.scrollLeft;
  } finally {
    doc.body.removeChild(sharedMirror.el);
  }
  if (rawTop === 0 && rawLeft === 0 && textBefore.length > 0 && textarea.clientWidth === 0) return fallback;
  if (container && typeof textarea.getBoundingClientRect === 'function') {
    const taRect = textarea.getBoundingClientRect(), ctRect = container.getBoundingClientRect();
    if (ctRect.width > 0 && taRect.width > 0) rawLeft += taRect.left - ctRect.left;
  }

  const cw = container?.clientWidth || textarea.clientWidth || 640;
  const ch = container?.clientHeight || textarea.clientHeight || 340;
  let maxHeight: number | undefined;
  if (placement === 'above-container' && container && typeof container.getBoundingClientRect === 'function') {
    const ctTop = container.getBoundingClientRect().top;
    if (ctTop > 0) {
      const vvTop = typeof window !== 'undefined' ? (window.visualViewport?.offsetTop ?? 0) : 0;
      const header = doc.querySelector<HTMLElement>('.cds--header');
      const headerRect = header?.getBoundingClientRect();
      const headerClearance = headerRect && headerRect.height > 0 ? Math.max(0, headerRect.bottom - vvTop) + 12 : 12;
      // Reserve actual visible header clearance + ~56px menu header/borders/gap above capsule
      const availableList = Math.floor(ctTop - vvTop - headerClearance - 56);
      maxHeight = Math.max(88, Math.min(256, availableList));
    }
  }
  return {
    top: Math.round(Math.max(36, Math.min(rawTop + entry.lineH + 8, Math.max(56, ch - 48)))),
    left: Math.round(Math.max(minMargin, Math.min(rawLeft, Math.max(minMargin, cw - 368 - minMargin)))),
    maxHeight,
  };
}

/** Shared popup lifecycle: enter/idle/exit timers, RAF scroll/resize clamping, focus capture & caret restore. */
export function useCompletionPopupCore<S extends BasePopupState>({
  state, setState, active, paused, text, onChangeText, textareaRef, anchorContainerRef,
  placement, enterSettleMs, focusTargetRef, focusGuardSelector, onBeforeOpen, onCaretRestored, onResetExtra,
}: {
  state: S | null; setState: Dispatch<SetStateAction<S | null>>;
  active: boolean; paused: boolean; text: string; onChangeText: (nextValue: string) => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>; anchorContainerRef?: RefObject<HTMLElement | null>;
  placement: CompletionPlacement; enterSettleMs: number;
  focusTargetRef: RefObject<HTMLElement | null>; focusGuardSelector?: string;
  onBeforeOpen?: () => void; onCaretRestored?: () => void; onResetExtra?: () => void;
}) {
  const timersRef = useRef<{ exit: number | null; settle: number | null }>({ exit: null, settle: null });
  const pendingCaretRef = useRef<number | null>(null);
  const onResetExtraRef = useRef(onResetExtra);
  useIsomorphicLayoutEffect(() => { onResetExtraRef.current = onResetExtra; }, [onResetExtra]);

  const clearTimers = useCallback(() => {
    if (typeof window === 'undefined') return;
    if (timersRef.current.exit !== null) { window.clearTimeout(timersRef.current.exit); timersRef.current.exit = null; }
    if (timersRef.current.settle !== null) { window.clearTimeout(timersRef.current.settle); timersRef.current.settle = null; }
  }, []);
  useEffect(() => clearTimers, [clearTimers]);

  const closeReset = useCallback(() => {
    clearTimers(); setState(null); pendingCaretRef.current = null; onResetExtraRef.current?.();
  }, [clearTimers, setState]);
  useEffect(() => { if (!active) closeReset(); }, [active, closeReset]);

  const phase = state?.transitionPhase ?? null;
  useEffect(() => {
    if (phase !== 'entering' || typeof window === 'undefined') return undefined;
    const timers = timersRef.current;
    if (timers.settle !== null) window.clearTimeout(timers.settle);
    timers.settle = window.setTimeout(() => {
      timers.settle = null;
      setState((prev) => (prev && prev.transitionPhase === 'entering' ? { ...prev, transitionPhase: 'idle' } : prev));
    }, enterSettleMs);
    return () => { if (timers.settle !== null) { window.clearTimeout(timers.settle); timers.settle = null; } };
  }, [enterSettleMs, phase, setState]);

  const isOpen = state !== null;
  useIsomorphicLayoutEffect(() => {
    if (!active || !isOpen || paused) return;
    const input = focusTargetRef.current;
    if (!input || typeof document === 'undefined' || document.activeElement === input) return;
    if (focusGuardSelector && input.closest(focusGuardSelector)?.contains(document.activeElement)) return;
    focusNoScroll(input);
  }, [active, focusGuardSelector, focusTargetRef, isOpen, paused, state]);

  useIsomorphicLayoutEffect(() => {
    if (!active || isOpen || paused || pendingCaretRef.current === null) return undefined;
    const targetCaret = pendingCaretRef.current;
    pendingCaretRef.current = null;
    const el = textareaRef.current;
    if (!el) return undefined;
    const expectedVal = el.value;
    const clamped = Math.max(0, Math.min(targetCaret, expectedVal.length));
    focusNoScroll(el);
    el.setSelectionRange(clamped, clamped);
    onCaretRestored?.();
    if (typeof window === 'undefined') return undefined;
    const rafId = window.requestAnimationFrame(() => {
      if (textareaRef.current === el && el.value === expectedVal) {
        if (typeof document !== 'undefined' && document.activeElement !== el) focusNoScroll(el);
        el.setSelectionRange(clamped, clamped);
        onCaretRestored?.();
      }
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [active, isOpen, onCaretRestored, paused, text, textareaRef]);

  const anchorStart = state?.anchorStart ?? 0;
  useEffect(() => {
    if (!isOpen || typeof window === 'undefined') return undefined;
    const ta = textareaRef.current;
    let rafId: number | null = null;
    const schedule = () => {
      if (rafId !== null) return;
      rafId = window.requestAnimationFrame(() => {
        rafId = null;
        const next = measureTextareaCaretCoords(textareaRef.current, anchorContainerRef?.current ?? null, anchorStart, placement);
        setState((prev) => (
          prev && (prev.coords.top !== next.top || prev.coords.left !== next.left || prev.coords.maxHeight !== next.maxHeight)
            ? { ...prev, coords: next }
            : prev
        ));
      });
    };
    const vv = window.visualViewport;
    ta?.addEventListener('scroll', schedule, { passive: true });
    window.addEventListener('resize', schedule, { passive: true });
    vv?.addEventListener('resize', schedule, { passive: true });
    vv?.addEventListener('scroll', schedule, { passive: true });
    return () => {
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      ta?.removeEventListener('scroll', schedule);
      window.removeEventListener('resize', schedule);
      vv?.removeEventListener('resize', schedule);
      vv?.removeEventListener('scroll', schedule);
    };
  }, [anchorContainerRef, anchorStart, isOpen, placement, setState, textareaRef]);

  const scheduleExit = useCallback(
    (durationMs: number, onDone: () => void, syncIfNoWindow = false) => {
      clearTimers();
      if (typeof window === 'undefined') { if (syncIfNoWindow) onDone(); return; }
      timersRef.current.exit = window.setTimeout(() => { timersRef.current.exit = null; onDone(); }, durationMs);
    },
    [clearTimers],
  );

  const scheduleCaret = useCallback(
    (caretPos?: number | null) => {
      if (caretPos === null) { pendingCaretRef.current = null; return; }
      const el = textareaRef.current;
      const targetPos = typeof caretPos === 'number' ? caretPos : (el ? el.value.length : text.length);
      pendingCaretRef.current = targetPos;
      if (typeof window !== 'undefined') {
        window.requestAnimationFrame(() => {
          const target = textareaRef.current;
          if (!target) return;
          focusNoScroll(target);
          const clamped = Math.max(0, Math.min(targetPos, target.value.length));
          target.setSelectionRange(clamped, clamped);
          onCaretRestored?.();
        });
      }
    },
    [onCaretRestored, text.length, textareaRef],
  );

  const replaceRangeAndClose = (rangeStart: number, rangeEnd: number, replacement: string, preferDomText = false) => {
    clearTimers();
    const base = preferDomText ? (textareaRef.current?.value ?? text) : text;
    const start = Math.max(0, Math.min(rangeStart, base.length));
    const end = Math.max(start, Math.min(rangeEnd, base.length));
    pendingCaretRef.current = start + replacement.length;
    setState(null);
    onChangeText(`${base.slice(0, start)}${replacement}${base.slice(end)}`);
  };

  const measureAnchor = (charIdx: number, el?: HTMLTextAreaElement | null) =>
    measureTextareaCaretCoords(el ?? textareaRef.current, anchorContainerRef?.current ?? null, charIdx, placement);

  const interceptTrigger = (
    rawVal: string, rawCursor: number, trigger: string,
    onOpen: (start: number, end: number) => void,
    onAppendWhileOpen?: (added: string) => void,
  ): boolean => {
    if (state) {
      if (rawVal.length > text.length) {
        onAppendWhileOpen?.(rawVal.slice(Math.max(0, rawCursor - (rawVal.length - text.length)), rawCursor));
      }
      return true;
    }
    if (rawVal.length > text.length && rawCursor > 0 && rawVal[rawCursor - 1] === trigger && (rawCursor === 1 || /\s/.test(rawVal[rawCursor - 2] ?? ''))) {
      onBeforeOpen?.();
      onChangeText(rawVal);
      onOpen(rawCursor - 1, rawCursor);
      return true;
    }
    return false;
  };

  const toggleTrigger = (trigger: string, onAlreadyOpen: () => void, onOpen: (start: number, end: number, el: HTMLTextAreaElement | null) => void) => {
    if (state) { onAlreadyOpen(); return; }
    onBeforeOpen?.();
    const el = textareaRef.current;
    const base = el?.value ?? text;
    const cursor = el?.selectionStart ?? base.length;
    const end = el?.selectionEnd ?? cursor;
    const needsSpace = cursor > 0 && !/\s/.test(base[cursor - 1] ?? '');
    const anchorStart = cursor + (needsSpace ? 1 : 0);
    onChangeText(`${base.slice(0, cursor)}${needsSpace ? ` ${trigger}` : trigger}${base.slice(end)}`);
    onOpen(anchorStart, anchorStart + trigger.length, el);
  };

  const patchState = useCallback((patch: Partial<S>) => setState((prev) => (prev ? { ...prev, ...patch } : null)), [setState]);
  const onHoverItem = useCallback((key: string) => patchState({ activeKey: key } as Partial<S>), [patchState]);

  const dismissAt = (position: number) => {
    clearTimers();
    pendingCaretRef.current = position;
    setState(null);
  };

  return { clearTimers, closeReset, dismissAt, scheduleExit, scheduleCaret, replaceRangeAndClose, measureAnchor, interceptTrigger, toggleTrigger, patchState, onHoverItem };
}

export function cycleListKey<T extends { key: string }>(items: readonly T[], currentKey: string, delta: number): string | null {
  if (items.length === 0) return null;
  const idx = items.findIndex((it) => it.key === currentKey);
  return items[((idx === -1 ? 0 : idx) + delta + items.length) % items.length]?.key ?? null;
}

export function resolveActiveListKey<T extends { key: string }>(items: readonly T[], explicitKey: string, fallbackKey?: string): string {
  if (items.length === 0) return '';
  if (explicitKey && items.some((it) => it.key === explicitKey)) return explicitKey;
  return fallbackKey || items[0]!.key;
}

export function handlePopupNavKey(
  e: ReactKeyboardEvent<HTMLElement>,
  h: { queryEmpty: boolean; onCycle: (d: number) => void; onEnter: () => void; onBackspaceEmpty: () => void; onEscape: () => void; onSpace?: () => boolean },
): boolean {
  if (e.nativeEvent.isComposing) return true;
  if (e.key === 'Tab') { e.preventDefault(); h.onCycle(e.shiftKey ? -1 : 1); return true; }
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); h.onCycle(e.key === 'ArrowDown' ? 1 : -1); return true; }
  if (e.key === ' ' && h.onSpace?.()) { e.preventDefault(); return true; }
  if (e.key === 'Enter' && !e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); h.onEnter(); return true; }
  if (e.key === 'Backspace' && h.queryEmpty) { e.preventDefault(); h.onBackspaceEmpty(); return true; }
  if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); h.onEscape(); return true; }
  return false;
}

export interface PreindexedEntry<T> { item: T; fields: string[]; }

export function normalizeSearchFields(fields: readonly (string | null | undefined)[]): string[] {
  const out: string[] = [];
  for (const field of fields) if (field) out.push(field.toLowerCase());
  return out;
}

const BOUNDARY_CHARS = '-_.@/: ';

/** Exact pre-lowercased fuzzy scorer matching `fuzzyMatchScore` without per-keystroke allocations. */
export function bestPreindexedScore(q: string, lowerFields: readonly string[]): number | null {
  if (!q) return 1;
  let best: number | null = null;
  for (let i = 0; i < lowerFields.length; i += 1) {
    const target = lowerFields[i]!;
    if (!target || q.length > target.length) continue;
    let score: number | null;
    if (target === q) score = 1000;
    else if (target.startsWith(q)) score = 850 - Math.min(200, target.length);
    else {
      const subIdx = target.indexOf(q);
      if (subIdx !== -1) {
        score = 650 + (subIdx === 0 || BOUNDARY_CHARS.includes(target[subIdx - 1] ?? '') ? 60 : 0) - subIdx * 4 - Math.min(120, target.length);
      } else {
        let qi = 0, s = 200, prev = -2;
        for (let ti = 0; ti < target.length && qi < q.length; ti += 1) {
          if (target[ti] === q[qi]) {
            s += ti === prev + 1 ? 20 : prev >= 0 ? -Math.min(24, (ti - prev - 1) * 2) : 0;
            if (ti === 0 || BOUNDARY_CHARS.includes(target[ti - 1] ?? '')) s += 26;
            prev = ti;
            qi += 1;
          }
        }
        score = qi < q.length ? null : Math.max(1, s - Math.min(80, target.length));
      }
    }
    if (score !== null && (best === null || score > best)) best = score;
  }
  return best;
}

export function filterPreindexed<T>(entries: readonly PreindexedEntry<T>[], lowerQuery: string): Array<{ item: T; score: number }> {
  if (!lowerQuery) return entries.map((e) => ({ item: e.item, score: 1 }));
  const matched: Array<{ item: T; score: number }> = [];
  for (let i = 0; i < entries.length; i += 1) {
    const score = bestPreindexedScore(lowerQuery, entries[i]!.fields);
    if (score !== null) matched.push({ item: entries[i]!.item, score });
  }
  matched.sort((a, b) => b.score - a.score);
  return matched;
}
