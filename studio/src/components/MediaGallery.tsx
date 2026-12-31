import { createPortal } from 'react-dom';
import { createContext, useContext, useEffect, useRef, useState, type ImgHTMLAttributes, type ReactNode } from 'react';
import { Modal } from '@carbon/react';
import { ChevronLeft, ChevronRight, Download, ZoomIn, ZoomOut, ZoomReset } from '@carbon/icons-react';
import { FastIconButton as IconButton } from './FastCarbon';
import { useI18n, useSliceT } from '../i18n';
import { GALLERY_MESSAGES } from '../i18n/galleryMessages';
import '../styles/carbon-modal.scss';
import './MediaGallery.scss';

// Keep zoom state local to the active image while placing its controls in the shared footer.
const GalleryControls = createContext<HTMLDivElement | null>(null);

export interface GalleryItem {
  key: string;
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
  children: ReactNode;
}

export function MediaGallery({ items, index, onSelect, onClose, onDownload, children }: MediaGalleryProps) {
  const { tc } = useI18n();
  const t = useSliceT(GALLERY_MESSAGES);
  const current = items[index];
  const multiple = items.length > 1;
  const [controls, setControls] = useState<HTMLDivElement | null>(null);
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
            <GalleryControls.Provider value={controls}>{children}</GalleryControls.Provider>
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
        <div className="cb-gallery-toolbar" role="group" aria-label={t('galleryControls')}>
          {multiple && (
            <div className="cb-media-navigation">
              <IconButton kind="ghost" size="md" label={t('previousMedia')} onClick={() => move(-1)}>
                <ChevronLeft size={20} />
              </IconButton>
              <span aria-live="polite">{index + 1} / {items.length}</span>
              <IconButton kind="ghost" size="md" label={t('nextMedia')} onClick={() => move(1)}>
                <ChevronRight size={20} />
              </IconButton>
            </div>
          )}
          <div className="cb-gallery-tools" ref={setControls} />
          {onDownload && (
            <IconButton className="cb-gallery-download" kind="ghost" size="md" label={t('download')} onClick={onDownload}>
              <Download size={20} />
            </IconButton>
          )}
        </div>
      </Modal>
    </div>
  );
}

const origin = { x: 0, y: 0 };

export function GalleryImage(props: ImgHTMLAttributes<HTMLImageElement>) {
  const t = useSliceT(GALLERY_MESSAGES);
  const controls = useContext(GalleryControls);
  const [scale, setScale] = useState(1);
  const [offset, setOffset] = useState(origin);
  const drag = useRef<{ id: number; x: number; y: number } | null>(null);
  const image = useRef<HTMLImageElement>(null);
  function zoom(next: number) {
    drag.current = null;
    setOffset(origin);
    setScale(next);
  }
  return (
    <>
      <div
        className={`cb-gallery-viewport${scale > 1 ? ' is-zoomed' : ''}`}
        onDoubleClick={() => zoom(scale > 1 ? 1 : 2)}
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
            x: limit(event.clientX - start.x, img.clientWidth * scale - bounds.clientWidth),
            y: limit(event.clientY - start.y, img.clientHeight * scale - bounds.clientHeight),
          });
        }}
      >
        <img {...props} ref={image} draggable={false} className="cb-image-lightbox-img"
          style={{ transform: `translate(${offset.x}px, ${offset.y}px) scale(${scale})` }} />
      </div>
      {controls && createPortal(
        <div className="cb-gallery-zoom">
          <IconButton kind="ghost" size="md" label={t('galleryZoomOut')} disabled={scale === 1} onClick={() => zoom(scale / 2)}>
            <ZoomOut size={20} />
          </IconButton>
          <IconButton kind="ghost" size="md" label={t('galleryReset')} disabled={scale === 1} onClick={() => zoom(1)}>
            <ZoomReset size={20} />
          </IconButton>
          <IconButton kind="ghost" size="md" label={t('galleryZoomIn')} disabled={scale === 8} onClick={() => zoom(scale * 2)}>
            <ZoomIn size={20} />
          </IconButton>
        </div>,
        controls,
      )}
    </>
  );
}
