import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ChangeEvent, type CompositionEvent, type JSX, type KeyboardEvent, type RefObject } from 'react';
import { prettifyComposerChange } from '../lib/identityPrettifier';
import { phrasePrompt, usePhrasePreference } from '../lib/phraseCompletion';
import { completePhrase, completeWordPrediction } from '../api/httpClient';
import {
  WordCompletionController, extractWordCompletionQuery, settleProvisionalSpaceOnInput,
  type ProvisionalSpaceState, type WordCompleteFetcher,
} from '../lib/wordCompletion';

export interface UseGhostWordCompletionOptions {
  text: string;
  viewerScope: string;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  disabled?: boolean;
  onApplyText: (nextValue: string) => void;
  interceptChange?: (value: string, cursor: number) => boolean;
  customFetcher?: WordCompleteFetcher;
  completionModel?: string | null;
}

export interface GhostWordCompletionBinding {
  ghostSuffix: string | null;
  cursor: number;
  mirrorRef: RefObject<HTMLDivElement | null>;
  handleChange: (e: ChangeEvent<HTMLTextAreaElement>) => void;
  handleKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => boolean;
  handleSelect: () => void;
  handleFocus: () => void;
  handleBlur: () => void;
  handleCompositionStart: () => void;
  handleCompositionEnd: (e: CompositionEvent<HTMLTextAreaElement>) => void;
  handleScroll: () => void;
  clearGhost: () => void;
  acceptSuggestion?: () => void;
}

const defaultFetcher: WordCompleteFetcher = async (before, prefix) =>
  (await completeWordPrediction({ before, prefix })).suffix ?? null;

export function useGhostWordCompletion({
  text, viewerScope, textareaRef, disabled = false, onApplyText, interceptChange, customFetcher, completionModel,
}: UseGhostWordCompletionOptions): GhostWordCompletionBinding {
  const [selection, setSelection] = useState({ start: text.length, end: text.length });
  const [focused, setFocused] = useState(false);
  const [composing, setComposing] = useState(false);
  const composition = useRef<'explicit' | 'implicit' | null>(null);
  const pendingCaret = useRef<{ value: string; cursor: number } | null>(null);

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
  const wordSuffix = useSyncExternalStore(controller.subscribe, readSuffix, readSuffix);
  useEffect(() => {
    controller.request(query);
    return () => { controller.request(undefined); };
  }, [controller, query, wordSuffix]);

  // Only an edit after enablement can trigger an external request. Focusing a
  // saved draft, moving the caret, or receiving an SSE update cannot send it.
  const allowRemote = usePhrasePreference(viewerScope);
  const model = allowRemote ? completionModel : null;
  const [edit, setEdit] = useState<{ value: string; model: string; viewer: string } | null>(null);
  const [phrase, setPhrase] = useState<{ edit: typeof edit; suffix: string } | null>(null);
  const eligible = enabled && model && edit?.model === model && edit.viewer === viewerScope &&
    edit.value === text && !wordSuffix && clampedCursor === text.length;
  useEffect(() => {
    if (!enabled || !model || (edit && (edit.model !== model || edit.viewer !== viewerScope ||
      edit.value !== text || clampedCursor !== text.length))) {
      setEdit(null);
      setPhrase(null);
    }
  }, [enabled, model, viewerScope, edit, text, clampedCursor]);
  const remoteSuffix = eligible && phrase?.edit === edit ? phrase.suffix : null;
  const ghostSuffix = wordSuffix || remoteSuffix;
  useEffect(() => {
    if (!eligible || !edit || remoteSuffix) return;
    const prompt = phrasePrompt(edit.value, clampedCursor);
    if (!prompt) return;
    const request = new AbortController();
    const timer = window.setTimeout(() => {
      void completePhrase(prompt, request.signal).then(({ suffix }) => {
        if (suffix && !request.signal.aborted) setPhrase({ edit, suffix });
      }).catch(() => { /* Local word completion remains available. */ });
    }, 250);
    return () => { window.clearTimeout(timer); request.abort(); };
  }, [eligible, edit, clampedCursor, remoteSuffix]);

  // Sync mirror scroll in RAF only when a ghost completion is visible (zero forced sync layout).
  useEffect(() => {
    if (!ghostSuffix || typeof window === 'undefined') return undefined;
    const rafId = window.requestAnimationFrame(syncMirrorScroll);
    return () => window.cancelAnimationFrame(rafId);
  }, [ghostSuffix, syncMirrorScroll, text]);

  // Only a deliberate replacement may move the caret. Never replay it on a later frame.
  useLayoutEffect(() => {
    const pending = pendingCaret.current;
    pendingCaret.current = null;
    const el = textareaRef.current;
    if (!pending || composition.current || !el || el.value !== pending.value || el.ownerDocument.activeElement !== el) return;
    el.setSelectionRange(pending.cursor, pending.cursor);
    syncMirrorScroll();
  });

  const beginComposition = useCallback((source: 'explicit' | 'implicit') => {
    setEdit(null);
    composition.current = source;
    provisionalRef.current = null;
    pendingCaret.current = null;
    setComposing(true);
  }, []);

  const commitInput = (el: HTMLTextAreaElement) => {
    const { value, selectionStart: start, selectionEnd: end } = el;
    const settled = settleProvisionalSpaceOnInput(provisionalRef.current, value, start);
    provisionalRef.current = null;
    const next = prettifyComposerChange(settled?.value ?? value, settled?.cursor ?? start);
    if (next.value !== value) {
      pendingCaret.current = next;
      setSelection({ start: next.cursor, end: next.cursor });
    } else {
      setSelection({ start, end });
    }
    setEdit(model && next.cursor === next.value.length && start === end
      ? { value: next.value, model, viewer: viewerScope } : null);
    onApplyText(next.value);
  };

  const handleChange = (e: ChangeEvent<HTMLTextAreaElement>) => {
    const el = e.currentTarget;
    const event = e.nativeEvent as InputEvent;
    // Some keyboards only signal composition on input. Recover on the next ordinary edit.
    if (composition.current === 'explicit' || event.isComposing ||
        event.inputType === 'insertCompositionText' || event.inputType === 'deleteCompositionText') {
      if (!composition.current) beginComposition('implicit');
      onApplyText(el.value);
      return;
    }
    if (composition.current) {
      composition.current = null;
      setComposing(false);
    }
    if (!interceptChange?.(el.value, el.selectionStart)) commitInput(el);
  };

  const acceptGhost = useCallback((withTrailingSpace: boolean): boolean => {
    const el = textareaRef.current;
    if (!ghostSuffix || !el || el.value !== text || el.selectionStart !== clampedCursor || el.selectionEnd !== clampedCursor) return false;
    setEdit(null);
    const insert = withTrailingSpace ? `${ghostSuffix} ` : ghostSuffix;
    const nextValue = `${text.slice(0, clampedCursor)}${insert}${text.slice(clampedCursor)}`;
    const nextCursor = clampedCursor + insert.length;
    provisionalRef.current = withTrailingSpace ? { baseText: nextValue, spaceEnd: nextCursor } : null;
    setSelection({ start: nextCursor, end: nextCursor });
    pendingCaret.current = { value: nextValue, cursor: nextCursor };
    onApplyText(nextValue);
    return true;
  }, [clampedCursor, ghostSuffix, onApplyText, text, textareaRef]);

  const handleKeyDown = useCallback((e: KeyboardEvent<HTMLTextAreaElement>): boolean => {
    // Leave IME navigation/confirmation to the browser, including legacy Process keys.
    if (composition.current || e.nativeEvent.isComposing || e.keyCode === 229 || e.key === 'Process') return true;
    if (disabled) return false;
    if (!ghostSuffix) {
      if (!/^(Shift|Control|Alt|Meta)$/.test(e.key)) provisionalRef.current = null;
      return false;
    }
    if (e.shiftKey || e.ctrlKey || e.metaKey || e.altKey) return false;
    if (e.key === 'Tab' || e.key === 'ArrowRight') {
      if (!acceptGhost(e.key === 'Tab' && !remoteSuffix)) return false;
      e.preventDefault();
      return true;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      provisionalRef.current = null;
      setEdit(null);
      controller.dismissCurrent(text, clampedCursor);
      return true;
    }
    return false;
  }, [acceptGhost, clampedCursor, controller, disabled, ghostSuffix, text]);

  const handleFocus = useCallback(() => {
    setFocused(true);
    syncSelectionFromDom();
    if (typeof window !== 'undefined') window.dispatchEvent(new Event('chobits:composer-focus'));
  }, [syncSelectionFromDom]);

  const handleBlur = useCallback(() => {
    setEdit(null);
    setFocused(false);
    composition.current = null;
    setComposing(false);
    provisionalRef.current = null;
    pendingCaret.current = null;
  }, []);
  const handleCompositionStart = () => beginComposition('explicit');
  const handleCompositionEnd = (e: CompositionEvent<HTMLTextAreaElement>) => {
    composition.current = null;
    setComposing(false);
    commitInput(e.currentTarget);
  };
  const clearGhost = useCallback(() => { setEdit(null); provisionalRef.current = null; controller.reset(); }, [controller]);

  return {
    acceptSuggestion: remoteSuffix ? () => acceptGhost(false) : undefined,
    ghostSuffix, cursor: clampedCursor, mirrorRef, handleChange, handleKeyDown,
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
  onAccept?: () => void;
}

export function GhostMirrorOverlay({
  text, cursor, ghostSuffix, mirrorRef, onAccept, className = '', testId = 'ghost-word-overlay',
}: GhostMirrorOverlayProps): JSX.Element | null {
  if (!ghostSuffix) return null;
  const clamped = Math.max(0, Math.min(cursor, text.length));
  const before = text.slice(0, clamped), after = text.slice(clamped);
  const pad = after.endsWith('\n') || (after.length === 0 && before.endsWith('\n')) ? '\u200b' : '';
  return (
    <div ref={mirrorRef} aria-hidden="true" className={`cb-ghost-mirror ${onAccept ? 'cb-ghost-tappable' : ''} ${className}`.trim()} data-testid={testId}>
      <span className="cb-ghost-mirror-hidden">{before}</span>
      <span className="cb-ghost-mirror-suffix" onPointerDown={onAccept ? (e) => e.preventDefault() : undefined} onClick={onAccept} data-testid={`${testId}-suffix`}>{ghostSuffix}</span>
      <span className="cb-ghost-mirror-hidden">{after}{pad}</span>
    </div>
  );
}
