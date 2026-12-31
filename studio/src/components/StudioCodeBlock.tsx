import { Close, Maximize, TextWrap, ZoomIn, ZoomOut } from '@carbon/icons-react';
import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
} from 'react';
import { createPortal } from 'react-dom';
import {
  CodeBlock,
  CodeBlockCopyButton,
  CodeBlockDownloadButton,
  useIsCodeFenceIncomplete,
} from 'streamdown/core';
import { useTextZoom } from '../features/editor/textZoom';
import { useOptionalI18n } from '../i18n';
import { MARKDOWN_MESSAGES, type MarkdownMessageKey } from '../i18n/markdownMessages';
import { attachPinchZoom } from '../lib/pinchZoom';
import './studio-code-block.scss';

export const CODE_FONT_SIZE_STORAGE_KEY = 'chobits.codeBlockFontSize';
export const CODE_FONT_SIZE_MIN = 10;
export const CODE_FONT_SIZE_MAX = 24;
export const CODE_FONT_SIZE_DEFAULT = 14;
const CODE_FONT_SIZE_BUTTON_STEP = 2;
const CODE_FONT_SIZE_PINCH_STEP = 1;
const PINCH_PILL_HIDE_MS = 1200;

interface CodeBlockFontSizeState {
  fontSize: number;
  isCustom: boolean;
}

const DEFAULT_FONT_SIZE_STATE: CodeBlockFontSizeState = {
  fontSize: CODE_FONT_SIZE_DEFAULT,
  isCustom: false,
};

let currentState: CodeBlockFontSizeState = DEFAULT_FONT_SIZE_STATE;
let storeInitialized = false;
const listeners = new Set<() => void>();

function clampCodeFontSize(value: number): number {
  if (!Number.isFinite(value)) return CODE_FONT_SIZE_DEFAULT;
  return Math.max(CODE_FONT_SIZE_MIN, Math.min(CODE_FONT_SIZE_MAX, Math.round(value)));
}

function readPersistedFontSize(): CodeBlockFontSizeState {
  if (typeof window === 'undefined') return DEFAULT_FONT_SIZE_STATE;
  try {
    const raw = window.localStorage.getItem(CODE_FONT_SIZE_STORAGE_KEY);
    if (raw === null) return DEFAULT_FONT_SIZE_STATE;
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return DEFAULT_FONT_SIZE_STATE;
    const fontSize = clampCodeFontSize(parsed);
    if (fontSize === CODE_FONT_SIZE_DEFAULT) return DEFAULT_FONT_SIZE_STATE;
    return { fontSize, isCustom: true };
  } catch {
    return DEFAULT_FONT_SIZE_STATE;
  }
}

function ensureInitialized(): CodeBlockFontSizeState {
  if (!storeInitialized) {
    storeInitialized = true;
    currentState = readPersistedFontSize();
  }
  return currentState;
}

function notifyListeners(): void {
  for (const listener of listeners) listener();
}

function handleStorageEvent(event: StorageEvent): void {
  if (event.key !== CODE_FONT_SIZE_STORAGE_KEY && event.key !== null) return;
  const next = readPersistedFontSize();
  if (next.fontSize === currentState.fontSize && next.isCustom === currentState.isCustom) return;
  currentState = next;
  notifyListeners();
}

function subscribeCodeBlockFontSize(listener: () => void): () => void {
  if (listeners.size === 0 && typeof window !== 'undefined') {
    window.addEventListener('storage', handleStorageEvent);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && typeof window !== 'undefined') {
      window.removeEventListener('storage', handleStorageEvent);
    }
  };
}

function getFontSizeSnapshot(): CodeBlockFontSizeState {
  return ensureInitialized();
}

function getServerFontSizeSnapshot(): CodeBlockFontSizeState {
  return DEFAULT_FONT_SIZE_STATE;
}

export function getCodeBlockFontSize(): number {
  return ensureInitialized().fontSize;
}

export function setCodeBlockFontSize(nextSize: number): void {
  const prev = ensureInitialized();
  const fontSize = clampCodeFontSize(nextSize);
  const isCustom = fontSize !== CODE_FONT_SIZE_DEFAULT;
  if (prev.fontSize === fontSize && prev.isCustom === isCustom) return;

  currentState = isCustom ? { fontSize, isCustom: true } : DEFAULT_FONT_SIZE_STATE;
  if (typeof window !== 'undefined') {
    try {
      if (isCustom) {
        window.localStorage.setItem(CODE_FONT_SIZE_STORAGE_KEY, String(fontSize));
      } else {
        window.localStorage.removeItem(CODE_FONT_SIZE_STORAGE_KEY);
      }
    } catch {
      // Ignore storage quota or private-mode restrictions.
    }
  }
  notifyListeners();
}

export function resetCodeBlockFontSize(): void {
  setCodeBlockFontSize(CODE_FONT_SIZE_DEFAULT);
}

export function resetCodeBlockFontSizeStoreForTests(): void {
  currentState = DEFAULT_FONT_SIZE_STATE;
  storeInitialized = false;
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.removeItem(CODE_FONT_SIZE_STORAGE_KEY);
    } catch {
      // Ignore storage errors in restricted environments.
    }
  }
  notifyListeners();
}

function useCodeBlockFontSize(): CodeBlockFontSizeState {
  return useSyncExternalStore(
    subscribeCodeBlockFontSize,
    getFontSizeSnapshot,
    getServerFontSizeSnapshot,
  );
}

function shouldIgnoreInteractiveTarget(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return Boolean(target.closest('button, a, input, [role="button"]'));
}

interface CodeBlockFullscreenModalProps {
  code: string;
  language: string;
  isIncomplete: boolean;
  startLine?: number;
  lineNumbers: boolean;
  className?: string;
  wrapped: boolean;
  onToggleWrap: () => void;
  fontSize: number;
  onClose: () => void;
  t: (key: MarkdownMessageKey) => string;
}

function CodeBlockFullscreenModal({
  code,
  language,
  isIncomplete,
  startLine,
  lineNumbers,
  className,
  wrapped,
  onToggleWrap,
  fontSize,
  onClose,
  t,
}: CodeBlockFullscreenModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    return () => {
      if (dialog.open) dialog.close();
    };
  }, []);

  const closeDialog = useCallback(() => {
    const dialog = dialogRef.current;
    if (dialog?.open) dialog.close();
    onClose();
  }, [onClose]);

  const adjustFontSize = useCallback((delta: number) => {
    setCodeBlockFontSize(getCodeBlockFontSize() + delta);
  }, []);

  useTextZoom(dialogRef, (step) => {
    if (step === 0) {
      resetCodeBlockFontSize();
    } else {
      adjustFontSize(step * CODE_FONT_SIZE_BUTTON_STEP);
    }
  });

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    return attachPinchZoom(stage, {
      getValue: getCodeBlockFontSize,
      min: CODE_FONT_SIZE_MIN,
      max: CODE_FONT_SIZE_MAX,
      step: CODE_FONT_SIZE_PINCH_STEP,
      shouldIgnoreTarget: shouldIgnoreInteractiveTarget,
      onChange: ({ value }) => setCodeBlockFontSize(value),
    });
  }, []);

  const stageStyle = useMemo<CSSProperties>(
    () => ({ '--cb-code-font-size': `${fontSize}px` }) as CSSProperties,
    [fontSize],
  );

  return createPortal(
    <dialog
      ref={dialogRef}
      className="cb-code-fullscreen"
      data-streamdown="code-fullscreen"
      aria-label={t('codeFullscreen')}
      onCancel={closeDialog}
      onClick={closeDialog}
    >
      <div className="cb-code-fullscreen-panel" onClick={(e) => e.stopPropagation()}>
        <div className="cb-code-fullscreen-header">
          <span className="cb-code-fullscreen-title">{language || t('codeLabel')}</span>
          <div className="cb-code-fullscreen-actions">
            <button
              type="button"
              className="cb-code-action-btn"
              aria-label={t('codeZoomOut')}
              title={t('codeZoomOut')}
              disabled={fontSize <= CODE_FONT_SIZE_MIN}
              onClick={() => adjustFontSize(-CODE_FONT_SIZE_BUTTON_STEP)}
            >
              <ZoomOut size={14} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="cb-code-zoom-readout"
              aria-label={`${t('codeResetZoom')} (${fontSize}px)`}
              title={t('codeResetZoom')}
              onClick={resetCodeBlockFontSize}
            >
              {fontSize}px
            </button>
            <button
              type="button"
              className="cb-code-action-btn"
              aria-label={t('codeZoomIn')}
              title={t('codeZoomIn')}
              disabled={fontSize >= CODE_FONT_SIZE_MAX}
              onClick={() => adjustFontSize(CODE_FONT_SIZE_BUTTON_STEP)}
            >
              <ZoomIn size={14} aria-hidden="true" />
            </button>
            <span className="cb-code-divider" aria-hidden="true" />
            <button
              type="button"
              className="cb-code-action-btn"
              aria-pressed={wrapped}
              aria-label={wrapped ? t('codeUnwrap') : t('codeWrap')}
              title={wrapped ? t('codeUnwrap') : t('codeWrap')}
              onClick={onToggleWrap}
            >
              <TextWrap size={14} aria-hidden="true" />
            </button>
            <CodeBlockDownloadButton
              code={code}
              language={language}
              className="cb-code-action-btn"
            />
            <CodeBlockCopyButton code={code} className="cb-code-action-btn" />
            <button
              autoFocus
              type="button"
              className="cb-code-action-btn"
              aria-label={t('codeExitFullscreen')}
              title={t('codeExitFullscreen')}
              onClick={closeDialog}
            >
              <Close size={16} aria-hidden="true" />
            </button>
          </div>
        </div>
        <div
          ref={stageRef}
          className="cb-code-fullscreen-stage"
          data-pinch-zoom="true"
          data-wrap={wrapped ? 'true' : undefined}
          data-line-numbers={lineNumbers ? undefined : 'false'}
          style={stageStyle}
        >
          <CodeBlock
            code={code}
            language={language}
            isIncomplete={isIncomplete}
            startLine={startLine}
            lineNumbers={lineNumbers}
            className={className}
          />
        </div>
      </div>
    </dialog>,
    document.body,
  );
}

export interface StudioCodeBlockProps {
  code: string;
  language: string;
  isIncomplete?: boolean;
  startLine?: number;
  lineNumbers?: boolean;
  className?: string;
}

export const StudioCodeBlock = memo(function StudioCodeBlock({
  code,
  language,
  isIncomplete: propIsIncomplete,
  startLine,
  lineNumbers = true,
  className,
}: StudioCodeBlockProps) {
  const fenceIncomplete = useIsCodeFenceIncomplete();
  const isIncomplete = propIsIncomplete ?? fenceIncomplete;

  const i18n = useOptionalI18n();
  const locale = i18n?.locale ?? 'en';
  const t = useCallback(
    (key: MarkdownMessageKey) => MARKDOWN_MESSAGES[locale][key],
    [locale],
  );

  const { fontSize, isCustom } = useCodeBlockFontSize();
  const [wrapped, setWrapped] = useState(false);
  const [fullscreenOpen, setFullscreenOpen] = useState(false);
  const [showZoomPill, setShowZoomPill] = useState(false);

  const wrapRef = useRef<HTMLDivElement>(null);
  const fullscreenBtnRef = useRef<HTMLButtonElement>(null);
  const pillTimerRef = useRef<number | null>(null);

  const clearPillTimer = useCallback(() => {
    if (pillTimerRef.current !== null) {
      window.clearTimeout(pillTimerRef.current);
      pillTimerRef.current = null;
    }
  }, []);

  const schedulePillHide = useCallback(() => {
    clearPillTimer();
    pillTimerRef.current = window.setTimeout(() => {
      pillTimerRef.current = null;
      setShowZoomPill(false);
    }, PINCH_PILL_HIDE_MS);
  }, [clearPillTimer]);

  useEffect(() => clearPillTimer, [clearPillTimer]);

  useEffect(() => {
    const wrap = wrapRef.current;
    if (!wrap) return;

    let currentBody: HTMLElement | null = null;
    let detachPinch: (() => void) | null = null;

    const bindToBody = () => {
      const nextBody = wrap.querySelector<HTMLElement>('[data-streamdown="code-block-body"]');
      if (nextBody === currentBody) return;
      detachPinch?.();
      detachPinch = null;
      currentBody = nextBody;
      if (!currentBody) return;
      detachPinch = attachPinchZoom(currentBody, {
        getValue: getCodeBlockFontSize,
        min: CODE_FONT_SIZE_MIN,
        max: CODE_FONT_SIZE_MAX,
        step: CODE_FONT_SIZE_PINCH_STEP,
        shouldIgnoreTarget: shouldIgnoreInteractiveTarget,
        onStart: () => {
          clearPillTimer();
          setShowZoomPill(true);
        },
        onChange: ({ value }) => {
          clearPillTimer();
          setShowZoomPill(true);
          setCodeBlockFontSize(value);
        },
        onEnd: () => {
          schedulePillHide();
        },
      });
    };

    bindToBody();

    let observer: MutationObserver | null = null;
    if (typeof MutationObserver !== 'undefined') {
      observer = new MutationObserver(bindToBody);
      observer.observe(wrap, { childList: true, subtree: true });
    }

    return () => {
      observer?.disconnect();
      detachPinch?.();
    };
  }, [clearPillTimer, schedulePillHide]);

  const handleCloseFullscreen = useCallback(() => {
    setFullscreenOpen(false);
    fullscreenBtnRef.current?.focus();
  }, []);

  const handleToggleWrap = useCallback(() => {
    setWrapped((prev) => !prev);
  }, []);

  const wrapStyle = useMemo<CSSProperties | undefined>(
    () => (isCustom ? ({ '--cb-code-font-size': `${fontSize}px` } as CSSProperties) : undefined),
    [fontSize, isCustom],
  );

  return (
    <div
      ref={wrapRef}
      className="cb-code-block-wrap"
      data-pinch-zoom="true"
      data-wrap={wrapped ? 'true' : undefined}
      data-line-numbers={lineNumbers ? undefined : 'false'}
      style={wrapStyle}
    >
      <CodeBlock
        code={code}
        language={language}
        isIncomplete={isIncomplete}
        startLine={startLine}
        lineNumbers={lineNumbers}
        className={className}
      >
        <button
          type="button"
          className="cb-code-action-btn"
          aria-pressed={wrapped}
          aria-label={wrapped ? t('codeUnwrap') : t('codeWrap')}
          title={wrapped ? t('codeUnwrap') : t('codeWrap')}
          onClick={handleToggleWrap}
        >
          <TextWrap size={14} aria-hidden="true" />
        </button>
        <CodeBlockDownloadButton
          code={code}
          language={language}
          className="cb-code-action-btn cb-code-download-btn"
        />
        <CodeBlockCopyButton code={code} className="cb-code-action-btn" />
        <button
          ref={fullscreenBtnRef}
          type="button"
          className="cb-code-action-btn"
          aria-label={t('codeFullscreen')}
          title={t('codeFullscreen')}
          onClick={() => setFullscreenOpen(true)}
        >
          <Maximize size={14} aria-hidden="true" />
        </button>
      </CodeBlock>

      {showZoomPill && (
        <button
          type="button"
          className="cb-code-zoom-pill"
          aria-label={`${t('codeResetZoom')} (${fontSize}px)`}
          title={t('codeResetZoom')}
          onClick={() => {
            resetCodeBlockFontSize();
            schedulePillHide();
          }}
        >
          {fontSize}px
        </button>
      )}

      {fullscreenOpen && typeof document !== 'undefined' && (
        <CodeBlockFullscreenModal
          code={code}
          language={language}
          isIncomplete={isIncomplete}
          startLine={startLine}
          lineNumbers={lineNumbers}
          className={className}
          wrapped={wrapped}
          onToggleWrap={handleToggleWrap}
          fontSize={fontSize}
          onClose={handleCloseFullscreen}
          t={t}
        />
      )}
    </div>
  );
});
