import { Close, TextWrap, ZoomIn, ZoomOut } from '@carbon/icons-react';
import { useCallback, useEffect, useMemo, useRef, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import {
  CodeBlock,
  CodeBlockCopyButton,
  CodeBlockDownloadButton,
} from 'streamdown/core';
import type { MarkdownMessageKey } from '../i18n/markdownMessages';
import {
  CODE_FONT_SIZE_BUTTON_STEP,
  CODE_FONT_SIZE_MAX,
  CODE_FONT_SIZE_MIN,
  CODE_FONT_SIZE_PINCH_STEP,
  getCodeBlockFontSizePreference,
  resetCodeBlockFontSize,
  setCodeBlockFontSize,
  useCodeBlockFontSizePreference,
} from '../lib/codeBlockFontSize';
import { attachPinchZoom } from '../lib/pinchZoom';
import { useTextZoom } from '../lib/textZoom';

function getTargetElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
}

export function shouldIgnoreInteractiveTarget(target: EventTarget | null): boolean {
  return Boolean(
    getTargetElement(target)?.closest('button, a, input, select, textarea, [role="button"]'),
  );
}

export interface CodeBlockFullscreenModalProps {
  code: string;
  language: string;
  isIncomplete: boolean;
  startLine?: number;
  lineNumbers: boolean;
  className?: string;
  wrapped: boolean;
  onToggleWrap: () => void;
  inheritedFontSize: number;
  onClose: () => void;
  t: (key: MarkdownMessageKey) => string;
}

export function CodeBlockFullscreenModal({
  code,
  language,
  isIncomplete,
  startLine,
  lineNumbers,
  className,
  wrapped,
  onToggleWrap,
  inheritedFontSize,
  onClose,
  t,
}: CodeBlockFullscreenModalProps) {
  const preference = useCodeBlockFontSizePreference();
  const effectiveFontSize = preference ?? inheritedFontSize;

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

  const adjustFontSize = useCallback(
    (delta: number) => {
      const current = getCodeBlockFontSizePreference() ?? inheritedFontSize;
      setCodeBlockFontSize(current + delta);
    },
    [inheritedFontSize],
  );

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
      getValue: () => getCodeBlockFontSizePreference() ?? inheritedFontSize,
      min: CODE_FONT_SIZE_MIN,
      max: CODE_FONT_SIZE_MAX,
      step: CODE_FONT_SIZE_PINCH_STEP,
      shouldIgnoreTarget: shouldIgnoreInteractiveTarget,
      onChange: ({ value }) => setCodeBlockFontSize(value),
    });
  }, [inheritedFontSize]);

  const stageStyle = useMemo<CSSProperties>(
    () => ({ '--cb-code-font-size': `${effectiveFontSize}px` }) as CSSProperties,
    [effectiveFontSize],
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
              disabled={effectiveFontSize <= CODE_FONT_SIZE_MIN}
              onClick={() => adjustFontSize(-CODE_FONT_SIZE_BUTTON_STEP)}
            >
              <ZoomOut size={14} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="cb-code-zoom-readout"
              aria-label={`${t('codeResetZoom')} (${effectiveFontSize}px)`}
              title={t('codeResetZoom')}
              onClick={resetCodeBlockFontSize}
            >
              {effectiveFontSize}px
            </button>
            <button
              type="button"
              className="cb-code-action-btn"
              aria-label={t('codeZoomIn')}
              title={t('codeZoomIn')}
              disabled={effectiveFontSize >= CODE_FONT_SIZE_MAX}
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
