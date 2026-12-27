import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type JSX, type KeyboardEvent, type RefObject } from 'react';
import { completeWordPrediction } from '../api/httpClient';
import {
  WordCompletionController, extractWordCompletionQuery, settleProvisionalSpaceOnInput,
  type ProvisionalSpaceState, type WordCompleteFetcher,
} from '../lib/wordCompletion';

export interface UseGhostWordCompletionOptions {
  text: string;
  viewerScope: string;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  disabled?: boolean;
  onApplyText: (nextValue: string, nextCursor: number) => void;
  customFetcher?: WordCompleteFetcher;
}

export interface GhostWordCompletionBinding {
  ghostSuffix: string | null;
  cursor: number;
  mirrorRef: RefObject<HTMLDivElement | null>;
  preprocessChange: (rawValue: string, rawCursor: number) => { value: string; cursor: number };
  handleKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => boolean;
  handleSelect: () => void;
  handleFocus: () => void;
  handleBlur: () => void;
  handleCompositionStart: () => void;
  handleCompositionEnd: () => void;
  handleScroll: () => void;
  clearGhost: () => void;
}

const defaultFetcher: WordCompleteFetcher = async (before, prefix) =>
  (await completeWordPrediction({ before, prefix })).suffix ?? null;

export function useGhostWordCompletion({
  text, viewerScope, textareaRef, disabled = false, onApplyText, customFetcher,
}: UseGhostWordCompletionOptions): GhostWordCompletionBinding {
  const [selection, setSelection] = useState({ start: text.length, end: text.length });
  const [focused, setFocused] = useState(false);
  const [composing, setComposing] = useState(false);

  const mirrorRef = useRef<HTMLDivElement | null>(null);
  const provisionalRef = useRef<ProvisionalSpaceState | null>(null);
  const controller = useMemo(() => {
    const instance = new WordCompletionController(defaultFetcher);
    instance.setScope(viewerScope);
    return instance;
  }, [viewerScope]);
  useLayoutEffect(() => {
    controller.setFetcher(customFetcher ?? defaultFetcher);
  }, [controller, customFetcher]);

  const syncSelectionFromDom = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    const start = el.selectionStart ?? el.value.length;
    const end = el.selectionEnd ?? start;
    setSelection((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
  }, [textareaRef]);

  const syncMirrorScroll = useCallback(() => {
    const el = textareaRef.current, mirror = mirrorRef.current;
    if (!el || !mirror) return;
    if (mirror.scrollTop !== el.scrollTop) mirror.scrollTop = el.scrollTop;
    if (mirror.scrollLeft !== el.scrollLeft) mirror.scrollLeft = el.scrollLeft;
  }, [textareaRef]);

  const hasRangeSelection = selection.start !== selection.end;
  const clampedCursor = Math.max(0, Math.min(selection.start, text.length));
  const enabled = !disabled && focused && !composing && !hasRangeSelection;
  const query = useMemo(() => enabled ? extractWordCompletionQuery(text, clampedCursor) : undefined,
    [enabled, text, clampedCursor]);
  const readSuffix = useCallback(() => controller.peek(query), [controller, query]);
  const ghostSuffix = useSyncExternalStore(controller.subscribe, readSuffix, readSuffix);
  useEffect(() => {
    controller.request(query);
    return () => { controller.request(undefined); };
  }, [controller, query, ghostSuffix]);

  // Sync mirror scroll in RAF only when a ghost completion is visible (zero forced sync layout).
  useEffect(() => {
    if (!ghostSuffix || typeof window === 'undefined') return undefined;
    const rafId = window.requestAnimationFrame(syncMirrorScroll);
    return () => window.cancelAnimationFrame(rafId);
  }, [ghostSuffix, syncMirrorScroll, text]);

  const preprocessChange = useCallback((rawValue: string, rawCursor: number) => {
    const settled = settleProvisionalSpaceOnInput(provisionalRef.current, rawValue, rawCursor);
    provisionalRef.current = null;
    const next = settled ?? { value: rawValue, cursor: rawCursor };
    setSelection({ start: next.cursor, end: next.cursor });
    return next;
  }, []);

  const acceptGhost = useCallback((withTrailingSpace: boolean): boolean => {
    if (!ghostSuffix) return false;
    const insert = withTrailingSpace ? `${ghostSuffix} ` : ghostSuffix;
    const nextValue = `${text.slice(0, clampedCursor)}${insert}${text.slice(clampedCursor)}`;
    const nextCursor = clampedCursor + insert.length;
    provisionalRef.current = withTrailingSpace ? { baseText: nextValue, spaceEnd: nextCursor } : null;
    setSelection({ start: nextCursor, end: nextCursor });
    onApplyText(nextValue, nextCursor);
    if (typeof window !== 'undefined') {
      window.requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (el) { el.setSelectionRange(nextCursor, nextCursor); syncMirrorScroll(); }
      });
    }
    return true;
  }, [clampedCursor, ghostSuffix, onApplyText, syncMirrorScroll, text, textareaRef]);

  const handleKeyDown = useCallback((e: KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if (disabled || composing || e.nativeEvent.isComposing) return false;
    if (!ghostSuffix) {
      if (!/^(Shift|Control|Alt|Meta)$/.test(e.key)) provisionalRef.current = null;
      return false;
    }
    if (e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return false;
    if (e.key === 'Tab') { e.preventDefault(); return acceptGhost(true); }
    if (e.key === 'ArrowRight' && !hasRangeSelection) { e.preventDefault(); return acceptGhost(false); }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      provisionalRef.current = null;
      controller.dismissCurrent(text, clampedCursor);
      return true;
    }
    return false;
  }, [acceptGhost, clampedCursor, composing, controller, disabled, ghostSuffix, hasRangeSelection, text]);

  const handleFocus = useCallback(() => {
    setFocused(true);
    syncSelectionFromDom();
    if (typeof window !== 'undefined') window.dispatchEvent(new Event('chobits:composer-focus'));
  }, [syncSelectionFromDom]);

  const handleBlur = useCallback(() => { setFocused(false); provisionalRef.current = null; }, []);
  const handleCompositionStart = useCallback(() => setComposing(true), []);
  const handleCompositionEnd = useCallback(() => { setComposing(false); syncSelectionFromDom(); }, [syncSelectionFromDom]);
  const clearGhost = useCallback(() => { provisionalRef.current = null; controller.reset(); }, [controller]);

  return {
    ghostSuffix, cursor: clampedCursor, mirrorRef, preprocessChange, handleKeyDown,
    handleSelect: syncSelectionFromDom, handleFocus, handleBlur,
    handleCompositionStart, handleCompositionEnd, handleScroll: syncMirrorScroll, clearGhost,
  };
}

export interface GhostMirrorOverlayProps {
  text: string;
  cursor: number;
  ghostSuffix: string | null;
  mirrorRef?: RefObject<HTMLDivElement | null>;
  className?: string;
  testId?: string;
}

export function GhostMirrorOverlay({
  text, cursor, ghostSuffix, mirrorRef, className = '', testId = 'ghost-word-overlay',
}: GhostMirrorOverlayProps): JSX.Element | null {
  if (!ghostSuffix) return null;
  const clamped = Math.max(0, Math.min(cursor, text.length));
  const before = text.slice(0, clamped), after = text.slice(clamped);
  const pad = after.endsWith('\n') || (after.length === 0 && before.endsWith('\n')) ? '\u200b' : '';
  return (
    <div ref={mirrorRef} aria-hidden="true" className={`cb-ghost-mirror ${className}`.trim()} data-testid={testId}>
      <span className="cb-ghost-mirror-hidden">{before}</span>
      <span className="cb-ghost-mirror-suffix" data-testid={`${testId}-suffix`}>{ghostSuffix}</span>
      <span className="cb-ghost-mirror-hidden">{after}{pad}</span>
    </div>
  );
}
