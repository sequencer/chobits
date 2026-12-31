import { Maximize, TextWrap } from '@carbon/icons-react';
import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useContext,
  type CSSProperties,
} from 'react';
import {
  CodeBlock,
  CodeBlockCopyButton,
  CodeBlockDownloadButton,
  useIsCodeFenceIncomplete,
} from 'streamdown/core';
import { CodeBlockFullscreenModal, shouldIgnoreInteractiveTarget } from './CodeBlockFullscreenModal';
import {
  CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_PINCH_STEP, CodeFontSizeContext,
  getCodeBlockFontSizePreference, resetCodeBlockFontSize, setCodeBlockFontSize,
  useCodeBlockFontSizePreference,
} from '../lib/codeBlockFontSize';
import { useOptionalI18n } from '../i18n';
import { MARKDOWN_MESSAGES, type MarkdownMessageKey } from '../i18n/markdownMessages';
import { attachPinchZoom } from '../lib/pinchZoom';
import './studio-code-block.scss';

const PINCH_PILL_HIDE_MS = 1200;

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

  const inheritedFontSize = useContext(CodeFontSizeContext);
  const preference = useCodeBlockFontSizePreference();
  const fontSize = preference ?? inheritedFontSize;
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

    return attachPinchZoom(wrap, {
      getValue: () => getCodeBlockFontSizePreference() ?? inheritedFontSize,
      min: CODE_FONT_SIZE_MIN,
      max: CODE_FONT_SIZE_MAX,
      step: CODE_FONT_SIZE_PINCH_STEP,
      shouldAcceptTarget: (target) =>
        target instanceof Element && !!target.closest('[data-streamdown="code-block-body"]'),
      shouldIgnoreTarget: shouldIgnoreInteractiveTarget,
      onStart: () => {
        clearPillTimer();
        setShowZoomPill(true);
      },
      onChange: ({ value }) => setCodeBlockFontSize(value),
      onEnd: schedulePillHide,
    });
  }, [clearPillTimer, schedulePillHide, inheritedFontSize]);

  const handleCloseFullscreen = useCallback(() => {
    setFullscreenOpen(false);
    fullscreenBtnRef.current?.focus();
  }, []);

  const handleToggleWrap = useCallback(() => {
    setWrapped((prev) => !prev);
  }, []);

  const wrapStyle = useMemo<CSSProperties | undefined>(
    () => (preference !== null ? ({ '--cb-code-font-size': `${fontSize}px` } as CSSProperties) : undefined),
    [fontSize, preference],
  );

  return (
    <div
      ref={wrapRef}
      className="cb-code-block-wrap"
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
          inheritedFontSize={inheritedFontSize}
          onClose={handleCloseFullscreen}
          t={t}
        />
      )}
    </div>
  );
});
