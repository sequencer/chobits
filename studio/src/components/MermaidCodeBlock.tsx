import {
  Checkmark,
  Close,
  Code,
  Copy,
  Diagram,
  Download,
  Maximize,
  Renew,
  Reset,
  WarningAlt,
  ZoomIn,
  ZoomOut,
} from '@carbon/icons-react';
import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type PointerEvent as ReactPointerEvent,
} from 'react';
import { createPortal } from 'react-dom';
import type { CustomRendererProps } from 'streamdown/core';
import { useOptionalStudioSelector } from '../api/studioContext';
import { useOptionalI18n } from '../i18n';
import { MARKDOWN_MESSAGES, type MarkdownMessageKey } from '../i18n/markdownMessages';
import { attachPinchZoom } from '../lib/pinchZoom';
import {
  cleanMermaidSource,
  convertSvgToPngBlob,
  downloadTextFile,
  getCachedMermaidDiagram,
  renderMermaidDiagram,
  mermaidImageSrc,
  type MermaidRenderOutput,
  type MermaidThemeMode,
} from '../lib/streamdownMermaid';

const STREAMING_DEBOUNCE_MS = 250;
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 4;
const ZOOM_STEP = 0.2;

function readDocumentTheme(): MermaidThemeMode {
  if (typeof document === 'undefined') return 'light';
  return document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
}

const noopUnsubscribe = () => () => {};
const getServerTheme = (): MermaidThemeMode => 'light';

function subscribeDocumentTheme(listener: () => void): () => void {
  if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') {
    return () => {};
  }
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['data-theme'],
  });
  return () => observer.disconnect();
}

function useMermaidTheme(): MermaidThemeMode {
  const studioTheme = useOptionalStudioSelector((s) => s.theme, null);
  const domTheme = useSyncExternalStore(
    studioTheme === null ? subscribeDocumentTheme : noopUnsubscribe,
    readDocumentTheme,
    getServerTheme,
  );
  return studioTheme ?? domTheme;
}

const DOWNLOAD_OPTIONS = [
  ['svg', 'mermaidDownloadSvg'],
  ['png', 'mermaidDownloadPng'],
  ['mmd', 'mermaidDownloadMmd'],
] as const;

interface DownloadMenuProps {
  canExportSvg: boolean;
  onDownload: (format: 'svg' | 'png' | 'mmd') => void;
  t: (key: MarkdownMessageKey) => string;
}

function MermaidDownloadMenu({ canExportSvg, onDownload, t }: DownloadMenuProps) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
        wrapRef.current?.querySelector('button')?.focus();
      }
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  const choose = (format: 'svg' | 'png' | 'mmd') => {
    setOpen(false);
    wrapRef.current?.querySelector('button')?.focus();
    onDownload(format);
  };

  return (
    <div className="cb-mermaid-menu-wrap" ref={wrapRef}>
      <button
        type="button"
        className="cb-mermaid-action-btn"
        aria-label={t('mermaidDownload')}
        aria-expanded={open}
        title={t('mermaidDownload')}
        onClick={() => setOpen((prev) => !prev)}
      >
        <Download size={14} aria-hidden="true" />
      </button>
      {open && (
        <div className="cb-mermaid-menu">
          {DOWNLOAD_OPTIONS.map(([format, label]) => (
            <button
              key={format}
              type="button"
              className="cb-mermaid-menu-item"
              disabled={format !== 'mmd' && !canExportSvg}
              onClick={() => choose(format)}
            >
              {t(label)}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

interface FullscreenModalProps {
  imageSrc: string;
  copied: boolean;
  onCopy: () => void;
  onDownload: (format: 'svg' | 'png' | 'mmd') => void;
  onClose: () => void;
  t: (key: MarkdownMessageKey) => string;
}

function MermaidFullscreenModal({
  imageSrc,
  copied,
  onCopy,
  onDownload,
  onClose,
  t,
}: FullscreenModalProps) {
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [dragging, setDragging] = useState(false);
  const zoomRef = useRef(zoom);
  const pinchingRef = useRef(false);
  const dragStartRef = useRef<{ x: number; y: number; panX: number; panY: number } | null>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    zoomRef.current = zoom;
  }, [zoom]);

  useEffect(() => {
    const dialog = dialogRef.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);

  const closeDialog = () => {
    dialogRef.current?.close();
    onClose();
  };

  const adjustZoom = useCallback((delta: number) => {
    setZoom((prev) => Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, Number((prev + delta).toFixed(2)))));
  }, []);

  const resetView = useCallback(() => {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  }, []);

  useEffect(() => {
    const stage = stageRef.current!;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      adjustZoom(e.deltaY > 0 ? -ZOOM_STEP : ZOOM_STEP);
    };
    stage.addEventListener('wheel', wheel, { passive: false });
    return () => stage.removeEventListener('wheel', wheel);
  }, [adjustZoom]);

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return undefined;
    return attachPinchZoom(stage, {
      getValue: () => zoomRef.current,
      min: MIN_ZOOM,
      max: MAX_ZOOM,
      step: 0.01,
      onStart: () => {
        dragStartRef.current = null;
        pinchingRef.current = true;
        setDragging(true);
      },
      onChange: ({ value, deltaMidpoint }) => {
        zoomRef.current = value;
        setZoom(value);
        if (deltaMidpoint.x !== 0 || deltaMidpoint.y !== 0) {
          setPan((prev) => ({
            x: prev.x + deltaMidpoint.x,
            y: prev.y + deltaMidpoint.y,
          }));
        }
      },
      onEnd: () => {
        pinchingRef.current = false;
        setDragging(false);
      },
    });
  }, []);

  const handlePointerDown = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      if (pinchingRef.current || e.button !== 0 || !e.isPrimary) return;
      dragStartRef.current = { x: e.clientX, y: e.clientY, panX: pan.x, panY: pan.y };
      setDragging(true);
      e.currentTarget.setPointerCapture?.(e.pointerId);
    },
    [pan.x, pan.y],
  );

  const handlePointerMove = useCallback((e: ReactPointerEvent<HTMLDivElement>) => {
    if (pinchingRef.current) return;
    const start = dragStartRef.current;
    if (!start) return;
    setPan({ x: start.panX + (e.clientX - start.x), y: start.panY + (e.clientY - start.y) });
  }, []);

  const handlePointerUp = useCallback((e: ReactPointerEvent<HTMLDivElement>) => {
    if (!dragStartRef.current) return;
    dragStartRef.current = null;
    if (!pinchingRef.current) setDragging(false);
    e.currentTarget.releasePointerCapture?.(e.pointerId);
  }, []);

  return createPortal(
    <dialog
      ref={dialogRef}
      className="cb-mermaid-fullscreen"
      data-streamdown="mermaid-fullscreen"
      onCancel={closeDialog}
      aria-label={t('mermaidFullscreen')}
      onClick={closeDialog}
    >
      <div className="cb-mermaid-fullscreen-panel" onClick={(e) => e.stopPropagation()}>
        <div className="cb-mermaid-fullscreen-header">
          <span className="cb-mermaid-title">{t('mermaidLabel')}</span>
          <div className="cb-mermaid-fullscreen-actions">
            <button
              type="button"
              className="cb-mermaid-action-btn"
              aria-label={t('mermaidZoomOut')}
              title={t('mermaidZoomOut')}
              disabled={zoom <= MIN_ZOOM}
              onClick={() => adjustZoom(-ZOOM_STEP)}
            >
              <ZoomOut size={14} aria-hidden="true" />
            </button>
            <span className="cb-mermaid-zoom-readout">{Math.round(zoom * 100)}%</span>
            <button
              type="button"
              className="cb-mermaid-action-btn"
              aria-label={t('mermaidZoomIn')}
              title={t('mermaidZoomIn')}
              disabled={zoom >= MAX_ZOOM}
              onClick={() => adjustZoom(ZOOM_STEP)}
            >
              <ZoomIn size={14} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="cb-mermaid-action-btn"
              aria-label={t('mermaidResetView')}
              title={t('mermaidResetView')}
              onClick={resetView}
            >
              <Reset size={14} aria-hidden="true" />
            </button>
            <span className="cb-mermaid-divider" aria-hidden="true" />
            <MermaidDownloadMenu canExportSvg={true} onDownload={onDownload} t={t} />
            <button
              type="button"
              className="cb-mermaid-action-btn"
              aria-label={copied ? t('mermaidCopied') : t('mermaidCopy')}
              title={copied ? t('mermaidCopied') : t('mermaidCopy')}
              onClick={onCopy}
            >
              {copied ? <Checkmark size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
            </button>
            <button
              autoFocus
              type="button"
              className="cb-mermaid-action-btn"
              aria-label={t('mermaidExitFullscreen')}
              title={t('mermaidExitFullscreen')}
              onClick={closeDialog}
            >
              <Close size={16} aria-hidden="true" />
            </button>
          </div>
        </div>
        <div
          className={dragging ? 'cb-mermaid-fullscreen-stage is-dragging' : 'cb-mermaid-fullscreen-stage'}
          ref={stageRef}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerUp}
          onPointerCancel={handlePointerUp}
        >
          <img
            className="cb-mermaid-fullscreen-canvas"
            style={{ transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})` }}
            alt={t('mermaidDiagramAria')}
            draggable={false}
            src={imageSrc}
          />
        </div>
      </div>
    </dialog>,
    document.body,
  );
}

interface RenderState {
  key: string;
  output: MermaidRenderOutput | null;
  error: string | null;
}

export const MermaidCodeBlock = memo(function MermaidCodeBlock({
  code,
  isIncomplete,
}: CustomRendererProps) {
  const theme = useMermaidTheme();
  const i18n = useOptionalI18n();
  const locale = i18n?.locale ?? 'en';
  const t = useCallback(
    (key: MarkdownMessageKey) => MARKDOWN_MESSAGES[locale][key],
    [locale],
  );

  const cleanedSource = useMemo(() => cleanMermaidSource(code), [code]);
  const trimmedSource = cleanedSource.trim();
  const cached = useMemo(
    () => (trimmedSource ? getCachedMermaidDiagram(trimmedSource, theme) : null),
    [trimmedSource, theme],
  );

  const [viewMode, setViewMode] = useState<'diagram' | 'source'>('diagram');
  const [renderState, setRenderState] = useState<RenderState | null>(null);
  const [intersected, setIntersected] = useState(
    () => Boolean(cached) || typeof window === 'undefined' || typeof IntersectionObserver === 'undefined',
  );
  const [retrySeq, setRetrySeq] = useState(0);
  const [copied, setCopied] = useState(false);
  const [fullscreenOpen, setFullscreenOpen] = useState(false);

  const containerRef = useRef<HTMLDivElement>(null);
  const fullscreenBtnRef = useRef<HTMLButtonElement>(null);
  const copyTimerRef = useRef<number | null>(null);
  const isVisible = intersected || Boolean(cached);
  const activeKey = `${theme}\0${trimmedSource}\0${retrySeq}`;

  useEffect(() => {
    if (isVisible || typeof window === 'undefined' || typeof IntersectionObserver === 'undefined') {
      return;
    }
    const node = containerRef.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setIntersected(true);
          observer.disconnect();
        }
      },
      { rootMargin: '200px' },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [isVisible]);

  useEffect(() => {
    if (!isVisible || viewMode !== 'diagram' || !trimmedSource || cached) return;

    let cancelled = false;
    const runRender = () => {
      void renderMermaidDiagram(trimmedSource, theme)
        .then((output) => {
          if (cancelled) return;
          setRenderState({ key: activeKey, output, error: null });
        })
        .catch((err: unknown) => {
          if (cancelled) return;
          if (isIncomplete) {
            // Suppress transient syntax errors while streaming an unfinished fence.
            return;
          }
          const msg = err instanceof Error ? err.message : t('mermaidErrorTitle');
          setRenderState({ key: activeKey, output: null, error: msg });
        });
    };

    if (isIncomplete) {
      const timer = window.setTimeout(runRender, STREAMING_DEBOUNCE_MS);
      return () => {
        cancelled = true;
        window.clearTimeout(timer);
      };
    }

    runRender();
    return () => {
      cancelled = true;
    };
  }, [isVisible, viewMode, trimmedSource, cached, theme, isIncomplete, activeKey, t]);

  useEffect(() => () => {
    if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
  }, []);

  const currentMatch = renderState?.key === activeKey ? renderState : null;
  const rendered: MermaidRenderOutput | null = cached
    ?? currentMatch?.output
    ?? (isIncomplete ? renderState?.output ?? null : null);
  const error: string | null = cached || isIncomplete ? null : currentMatch?.error ?? null;
  const isLoading = Boolean(
    viewMode === 'diagram' && trimmedSource && isVisible && !rendered && !error,
  );

  const handleCopy = useCallback(() => {
    if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) return;
    void navigator.clipboard.writeText(cleanedSource).then(() => {
      setCopied(true);
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => setCopied(false), 1800);
    }).catch(() => undefined);
  }, [cleanedSource]);

  const handleDownload = useCallback(
    (format: 'svg' | 'png' | 'mmd') => {
      if (format === 'mmd') {
        downloadTextFile('diagram.mmd', cleanedSource, 'text/plain;charset=utf-8');
        return;
      }
      if (!rendered) return;
      if (format === 'svg') {
        downloadTextFile('diagram.svg', rendered.svg, 'image/svg+xml;charset=utf-8');
        return;
      }
      const bg =
        typeof window !== 'undefined' && containerRef.current
          ? window.getComputedStyle(containerRef.current).backgroundColor || ''
          : '';
      void convertSvgToPngBlob(rendered.svg, rendered.width, rendered.height, bg)
        .then((blob) => downloadTextFile('diagram.png', blob, 'image/png'))
        .catch(() => undefined);
    },
    [cleanedSource, rendered],
  );

  const handleCloseFullscreen = useCallback(() => {
    setFullscreenOpen(false);
    fullscreenBtnRef.current?.focus();
  }, []);

  const imageSrc = useMemo(() => rendered ? mermaidImageSrc(rendered.svg) : '', [rendered]);
  const showingSource = viewMode === 'source';

  return (
    <div
      ref={containerRef}
      className="cb-mermaid-block"
      data-streamdown="mermaid-block"
      data-pinch-zoom-host=""
      data-language="mermaid"
      dir="ltr"
    >
      <div className="cb-mermaid-header" data-streamdown="code-block-header">
        <span className="cb-mermaid-title">{t('mermaidLabel')}</span>
        <div className="cb-mermaid-actions" data-streamdown="code-block-actions">
          <button
            type="button"
            className="cb-mermaid-action-btn"
            aria-label={showingSource ? t('mermaidShowDiagram') : t('mermaidShowSource')}
            aria-pressed={showingSource}
            title={showingSource ? t('mermaidShowDiagram') : t('mermaidShowSource')}
            onClick={() => setViewMode((prev) => (prev === 'diagram' ? 'source' : 'diagram'))}
          >
            {showingSource ? (
              <Diagram size={14} aria-hidden="true" />
            ) : (
              <Code size={14} aria-hidden="true" />
            )}
          </button>
          <MermaidDownloadMenu
            canExportSvg={Boolean(rendered)}
            onDownload={handleDownload}
            t={t}
          />
          <button
            type="button"
            className="cb-mermaid-action-btn"
            aria-label={copied ? t('mermaidCopied') : t('mermaidCopy')}
            title={copied ? t('mermaidCopied') : t('mermaidCopy')}
            onClick={handleCopy}
          >
            {copied ? <Checkmark size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}
          </button>
          {copied && (
            <output aria-live="polite" className="cb-mermaid-sr-only">
              {t('mermaidCopied')}
            </output>
          )}
          <button
            ref={fullscreenBtnRef}
            type="button"
            className="cb-mermaid-action-btn"
            aria-label={t('mermaidFullscreen')}
            title={t('mermaidFullscreen')}
            disabled={!rendered}
            onClick={() => setFullscreenOpen(true)}
          >
            <Maximize size={14} aria-hidden="true" />
          </button>
        </div>
      </div>

      {showingSource ? (
        <div className="cb-mermaid-source-wrap">
          <pre className="cb-mermaid-source">
            <code>{cleanedSource}</code>
          </pre>
        </div>
      ) : !trimmedSource && !isIncomplete ? (
        <div className="cb-mermaid-placeholder">{t('mermaidEmpty')}</div>
      ) : error ? (
        <div className="cb-mermaid-error" role="alert">
          <div className="cb-mermaid-error-head">
            <span className="cb-mermaid-error-title">
              <WarningAlt size={16} aria-hidden="true" />
              <span>{t('mermaidErrorTitle')}</span>
            </span>
            <button
              type="button"
              className="cb-mermaid-retry-btn"
              onClick={() => setRetrySeq((n) => n + 1)}
            >
              <Renew size={14} aria-hidden="true" />
              <span>{t('mermaidRetry')}</span>
            </button>
          </div>
          <p className="cb-mermaid-error-detail">{error}</p>
          <pre className="cb-mermaid-source">
            <code>{cleanedSource}</code>
          </pre>
        </div>
      ) : imageSrc ? (
        <div className="cb-mermaid-stage" data-streamdown="mermaid">
          <img
            className="cb-mermaid-svg"
            src={imageSrc}
            width={rendered?.width || undefined}
            alt={t('mermaidDiagramAria')}
          />
        </div>
      ) : (
        <div className="cb-mermaid-placeholder" aria-busy={isLoading || isIncomplete}>
          <div className="cb-mermaid-status">
            <span className="cb-mermaid-spinner" aria-hidden="true" />
            <span>{isIncomplete ? t('mermaidStreaming') : t('mermaidLoading')}</span>
          </div>
          {trimmedSource && (
            <pre className="cb-mermaid-source is-preview">
              <code>{cleanedSource}</code>
            </pre>
          )}
        </div>
      )}

      {fullscreenOpen && imageSrc && (
        <MermaidFullscreenModal
          imageSrc={imageSrc}
          copied={copied}
          onCopy={handleCopy}
          onDownload={handleDownload}
          onClose={handleCloseFullscreen}
          t={t}
        />
      )}
    </div>
  );
});
