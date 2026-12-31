import { useCallback, useEffect, useRef, useState, type ImgHTMLAttributes, type ReactNode } from 'react';
import { Modal } from '@carbon/react';
import { ChevronLeft, ChevronRight, Download, ZoomIn, ZoomOut, ZoomReset } from '@carbon/icons-react';
import { FastIconButton as IconButton } from './FastCarbon';
import { useI18n, useSliceT } from '../i18n';
import { GALLERY_MESSAGES } from '../i18n/galleryMessages';
import '../styles/carbon-modal.scss';
import './MediaGallery.scss';

export interface GalleryItem {
  key: string;
  kind: 'image' | 'audio' | 'video';
  name: string;
  size?: string;
  thumbnail: ReactNode;
}

export interface MediaGalleryProps {
  items: readonly GalleryItem[];
  index: number;
  onSelect: (index: number) => void;
  onClose: () => void;
  onDownload?: () => void;
  /** Render the active media only. Use GalleryImage for zoom and pan. */
  children: (zoom: ImageZoom) => ReactNode;
}

export function MediaGallery({ items, index, onSelect, onClose, onDownload, children }: MediaGalleryProps) {
  const { tc } = useI18n();
  const t = useSliceT(GALLERY_MESSAGES);
  const current = items[index];
  const isImage = current?.kind === 'image';
  const multiple = items.length > 1;
  const zoom = useImageZoom();
  const stage = useRef<HTMLDivElement>(null);
  const selected = useRef<HTMLButtonElement>(null);
  const swipe = useRef<{ id: number; x: number; y: number } | null>(null);
  useEffect(() => {
    selected.current?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [index]);
  if (!current) return null;
  const move = (step: number) => onSelect((index + step + items.length) % items.length);

  return (
    <div onKeyDown={(event) => {
      if (!multiple || event.altKey || event.ctrlKey || event.metaKey || event.defaultPrevented) return;
      if (event.target instanceof HTMLMediaElement) return;
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
      event.preventDefault();
      event.stopPropagation();
      // The current slide's controls unmount when switching with the keyboard.
      if ((event.target as Element).closest('.cb-gallery-content, .cb-gallery-zoom')) stage.current?.focus();
      move(event.key === 'ArrowLeft' ? -1 : 1);
    }}>
      <Modal
        open
        passiveModal
        size="lg"
        className="cb-image-lightbox-modal cb-gallery"
        selectorPrimaryFocus=".cb-gallery-stage"
        modalHeading={
          <span className="cb-gallery-title" aria-live="polite">
            <span title={current.name}>{current.name}</span>
            {current.size && <span className="cb-gallery-size">{current.size}</span>}
          </span>
        }
        closeButtonLabel={tc('close')}
        onRequestClose={onClose}
      >
        <div ref={stage} className="cb-gallery-stage" tabIndex={-1}>
          <div
            className="cb-gallery-content"
            key={current.key}
            onPointerDown={(event) => {
              swipe.current = null;
              if (!multiple || !event.isPrimary || event.pointerType !== 'touch') return;
              if ((event.target as Element).closest('button, audio, video')) return;
              swipe.current = { id: event.pointerId, x: event.clientX, y: event.clientY };
              event.currentTarget.setPointerCapture(event.pointerId);
            }}
            onPointerCancel={() => { swipe.current = null; }}
            onPointerUp={(event) => {
              const start = swipe.current;
              swipe.current = null;
              if (start?.id !== event.pointerId) return;
              const dx = event.clientX - start.x;
              if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(event.clientY - start.y)) move(dx < 0 ? 1 : -1);
            }}
          >
            {children(zoom)}
          </div>
        </div>
        {multiple && (
          <div className="cb-gallery-strip">
            {items.map((item, i) => (
              <button
                type="button"
                key={item.key}
                ref={i === index ? selected : undefined}
                aria-current={i === index ? 'true' : undefined}
                aria-label={item.name}
                title={item.name}
                onClick={() => onSelect(i)}
              >
                {item.thumbnail}
              </button>
            ))}
          </div>
        )}
        {(multiple || isImage || onDownload) && (
          <div className="cb-gallery-toolbar" role="group" aria-label={t('galleryControls')}>
            {multiple && (
              <div className="cb-media-navigation">
                <IconButton kind="ghost" size="md" label={t('previousMedia')} onClick={() => move(-1)}>
                  <ChevronLeft size={20} />
                </IconButton>
                <span aria-live="polite">
                  <span className="cb-gallery-position" style={{ inlineSize: `${String(items.length).length}ch` }}>{index + 1}</span>
                  {' / '}{items.length}
                </span>
                <IconButton kind="ghost" size="md" label={t('nextMedia')} onClick={() => move(1)}>
                  <ChevronRight size={20} />
                </IconButton>
              </div>
            )}
            {isImage && <ZoomControls zoom={zoom} />}
            {onDownload && (
              <div>
                <IconButton className="cb-gallery-download" kind="ghost" size="md" label={t('download')} onClick={onDownload}>
                  <Download size={20} />
                </IconButton>
              </div>
            )}
          </div>
        )}
      </Modal>
    </div>
  );
}

export interface ImageZoom {
  active: boolean;
  bindViewport: (node: HTMLDivElement | null) => void;
  scale: number;
  zoomIn: () => void;
  zoomOut: () => void;
  reset: () => void;
}

const maxScale = 8;

function useImageZoom(): ImageZoom {
  const [active, setActive] = useState(false);
  const [scale, setScale] = useState(1);
  // A keyed slide mounts the viewport only when the image is available.
  const bindViewport = useCallback((node: HTMLDivElement | null) => {
    setActive(node !== null);
    if (!node) setScale(1);
  }, []);
  return {
    active,
    bindViewport,
    scale,
    zoomIn: () => setScale((value) => Math.min(maxScale, value * 2)),
    zoomOut: () => setScale((value) => Math.max(1, value / 2)),
    reset: () => setScale(1),
  };
}

function ZoomControls({ zoom }: { zoom: ImageZoom }) {
  const t = useSliceT(GALLERY_MESSAGES);
  return (
    <div className="cb-gallery-zoom">
      <IconButton kind="ghost" size="md" label={t('galleryZoomOut')} disabled={zoom.scale === 1} onClick={zoom.zoomOut}>
        <ZoomOut size={20} />
      </IconButton>
      <IconButton kind="ghost" size="md" label={t('galleryReset')} disabled={zoom.scale === 1} onClick={zoom.reset}>
        <ZoomReset size={20} />
      </IconButton>
      <IconButton kind="ghost" size="md" label={t('galleryZoomIn')} disabled={!zoom.active || zoom.scale === maxScale} onClick={zoom.zoomIn}>
        <ZoomIn size={20} />
      </IconButton>
    </div>
  );
}

type GalleryImageProps = ImgHTMLAttributes<HTMLImageElement> & { zoom: ImageZoom };

export function GalleryImage({ zoom, ...props }: GalleryImageProps) {
  const { scale, bindViewport, reset, zoomIn } = zoom;
  const [offset, setOffset] = useState({ scale, x: 0, y: 0 });
  // Recenter without reloading the image on each zoom change.
  if (offset.scale !== scale) setOffset({ scale, x: 0, y: 0 });
  const drag = useRef<{ id: number; x: number; y: number } | null>(null);
  const image = useRef<HTMLImageElement>(null);
  return (
    <div
      ref={bindViewport}
      className={`cb-gallery-viewport${scale > 1 ? ' is-zoomed' : ''}`}
      onDoubleClick={scale > 1 ? reset : zoomIn}
      onPointerDown={(event) => {
        if (scale === 1 || !event.isPrimary || event.button !== 0) return;
        event.stopPropagation();
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { id: event.pointerId, x: event.clientX - offset.x, y: event.clientY - offset.y };
      }}
      onLostPointerCapture={() => { drag.current = null; }}
      onPointerMove={(event) => {
        const start = drag.current;
        const img = image.current;
        if (!img || start?.id !== event.pointerId) return;
        const bounds = event.currentTarget;
        const limit = (value: number, overflow: number) => {
          const max = Math.max(0, overflow / 2);
          return Math.max(-max, Math.min(value, max));
        };
        setOffset({
          scale,
          x: limit(event.clientX - start.x, img.clientWidth * scale - bounds.clientWidth),
          y: limit(event.clientY - start.y, img.clientHeight * scale - bounds.clientHeight),
        });
      }}
    >
      <img {...props} ref={image} draggable={false} className="cb-image-lightbox-img"
        style={{ transform: `translate(${offset.x}px, ${offset.y}px) scale(${scale})` }} />
    </div>
  );
}
