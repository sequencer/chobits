import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type JSX,
  type KeyboardEvent,
  type RefObject,
} from 'react';
import { completeWordPrediction } from '../api/httpClient';
import {
  WordCompletionController,
  settleProvisionalSpaceOnInput,
  type ProvisionalSpaceState,
  type WordCompleteFetcher,
} from '../lib/wordCompletion';

const useIsomorphicLayoutEffect =
  typeof window !== 'undefined' ? useLayoutEffect : useEffect;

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
  /** Settle provisional Tab-space on raw textarea input before prettifying. */
  preprocessChange: (rawValue: string, rawCursor: number) => {
    value: string;
    cursor: number;
  };
  /** Handle Tab / ArrowRight / Escape for active ghost completion. Returns true if consumed. */
  handleKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => boolean;
  handleSelect: () => void;
  handleFocus: () => void;
  handleBlur: () => void;
  handleCompositionStart: () => void;
  handleCompositionEnd: () => void;
  handleScroll: () => void;
  clearGhost: () => void;
}

const defaultFetcher: WordCompleteFetcher = async (before, prefix) => {
  const res = await completeWordPrediction({ before, prefix });
  return res.suffix ?? null;
};

export function useGhostWordCompletion({
  text,
  viewerScope,
  textareaRef,
  disabled = false,
  onApplyText,
  customFetcher,
}: UseGhostWordCompletionOptions): GhostWordCompletionBinding {
  const [, setRevision] = useState(0);
  const [selection, setSelection] = useState<{ start: number; end: number }>({
    start: text.length,
    end: text.length,
  });
  const [focused, setFocused] = useState(false);
  const [composing, setComposing] = useState(false);

  const mirrorRef = useRef<HTMLDivElement | null>(null);
  const provisionalRef = useRef<ProvisionalSpaceState | null>(null);
  const fetcherRef = useRef<WordCompleteFetcher>(customFetcher ?? defaultFetcher);
  fetcherRef.current = customFetcher ?? defaultFetcher;

  const controllerRef = useRef<WordCompletionController | null>(null);
  if (!controllerRef.current) {
    controllerRef.current = new WordCompletionController(
      (before, prefix) => fetcherRef.current(before, prefix),
      () => setRevision((n) => n + 1),
    );
  }

  useEffect(() => {
    controllerRef.current?.setScope(viewerScope);
  }, [viewerScope]);

  const syncSelectionFromDom = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    const start = el.selectionStart ?? el.value.length;
    const end = el.selectionEnd ?? start;
    setSelection((prev) =>
      prev.start === start && prev.end === end ? prev : { start, end },
    );
  }, [textareaRef]);

  const syncMirrorScroll = useCallback(() => {
    const el = textareaRef.current;
    const mirror = mirrorRef.current;
    if (!el || !mirror) return;
    mirror.scrollTop = el.scrollTop;
    mirror.scrollLeft = el.scrollLeft;
  }, [textareaRef]);

  const hasRangeSelection = selection.start !== selection.end;
  const clampedCursor = Math.max(0, Math.min(selection.start, text.length));

  const ghostSuffix =
    disabled || !focused || composing || hasRangeSelection
      ? null
      : controllerRef.current.getCompletion(text, clampedCursor);

  useIsomorphicLayoutEffect(() => {
    syncMirrorScroll();
  }, [text, ghostSuffix, syncMirrorScroll]);

  const preprocessChange = useCallback((rawValue: string, rawCursor: number) => {
    const settled = settleProvisionalSpaceOnInput(
      provisionalRef.current,
      rawValue,
      rawCursor,
    );
    provisionalRef.current = null;
    const next = settled ?? { value: rawValue, cursor: rawCursor };
    setSelection({ start: next.cursor, end: next.cursor });
    return next;
  }, []);

  const acceptGhost = useCallback(
    (withTrailingSpace: boolean): boolean => {
      if (!ghostSuffix) return false;
      const insert = withTrailingSpace ? `${ghostSuffix} ` : ghostSuffix;
      const nextValue = `${text.slice(0, clampedCursor)}${insert}${text.slice(clampedCursor)}`;
      const nextCursor = clampedCursor + insert.length;
      if (withTrailingSpace) {
        provisionalRef.current = {
          baseText: nextValue,
          spaceEnd: nextCursor,
        };
      } else {
        provisionalRef.current = null;
      }
      setSelection({ start: nextCursor, end: nextCursor });
      onApplyText(nextValue, nextCursor);
      if (typeof window !== 'undefined') {
        window.requestAnimationFrame(() => {
          const el = textareaRef.current;
          if (el) {
            el.setSelectionRange(nextCursor, nextCursor);
            syncMirrorScroll();
          }
        });
      }
      return true;
    },
    [clampedCursor, ghostSuffix, onApplyText, syncMirrorScroll, text, textareaRef],
  );

  const handleKeyDown = useCallback(
    (e: KeyboardEvent<HTMLTextAreaElement>): boolean => {
      if (disabled || composing || e.nativeEvent.isComposing) return false;
      if (!ghostSuffix) {
        if (
          e.key !== 'Shift' &&
          e.key !== 'Control' &&
          e.key !== 'Alt' &&
          e.key !== 'Meta'
        ) {
          provisionalRef.current = null;
        }
        return false;
      }

      if (
        e.key === 'Tab' &&
        !e.shiftKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey
      ) {
        e.preventDefault();
        return acceptGhost(true);
      }

      if (
        e.key === 'ArrowRight' &&
        !e.shiftKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey &&
        !hasRangeSelection
      ) {
        e.preventDefault();
        return acceptGhost(false);
      }

      if (
        e.key === 'Escape' &&
        !e.shiftKey &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey
      ) {
        e.preventDefault();
        e.stopPropagation();
        provisionalRef.current = null;
        controllerRef.current?.dismissCurrent(text, clampedCursor);
        setRevision((n) => n + 1);
        return true;
      }

      return false;
    },
    [acceptGhost, clampedCursor, composing, disabled, ghostSuffix, hasRangeSelection, text],
  );

  const clearGhost = useCallback(() => {
    provisionalRef.current = null;
    controllerRef.current?.reset();
    setRevision((n) => n + 1);
  }, []);

  return {
    ghostSuffix,
    cursor: clampedCursor,
    mirrorRef,
    preprocessChange,
    handleKeyDown,
    handleSelect: syncSelectionFromDom,
    handleFocus: () => {
      setFocused(true);
      syncSelectionFromDom();
    },
    handleBlur: () => {
      setFocused(false);
      provisionalRef.current = null;
    },
    handleCompositionStart: () => setComposing(true),
    handleCompositionEnd: () => {
      setComposing(false);
      syncSelectionFromDom();
    },
    handleScroll: syncMirrorScroll,
    clearGhost,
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
  text,
  cursor,
  ghostSuffix,
  mirrorRef,
  className = '',
  testId = 'ghost-word-overlay',
}: GhostMirrorOverlayProps): JSX.Element | null {
  if (!ghostSuffix) return null;
  const clamped = Math.max(0, Math.min(cursor, text.length));
  const before = text.slice(0, clamped);
  const after = text.slice(clamped);

  return (
    <div
      ref={mirrorRef}
      aria-hidden="true"
      className={`cb-ghost-mirror ${className}`.trim()}
      data-testid={testId}
    >
      <span className="cb-ghost-mirror-hidden">{before}</span>
      <span className="cb-ghost-mirror-suffix" data-testid={`${testId}-suffix`}>
        {ghostSuffix}
      </span>
      <span className="cb-ghost-mirror-hidden">
        {after}
        {after.endsWith('\n') || (after.length === 0 && before.endsWith('\n'))
          ? '\u200b'
          : ''}
      </span>
    </div>
  );
}
