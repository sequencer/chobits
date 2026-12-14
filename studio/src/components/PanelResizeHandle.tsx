import {
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from 'react';
import { clampPanelSize } from '../lib/panelSizing';

export interface PanelResizeHandleProps {
  orientation: 'vertical' | 'horizontal';
  edge: 'right' | 'left' | 'top' | 'bottom';
  value: number;
  min: number;
  max: number;
  defaultValue: number;
  unit?: 'px' | 'pct';
  containerRef?: RefObject<HTMLElement | null>;
  inlineSplit?: boolean;
  ariaLabel: string;
  title?: string;
  className?: string;
  onChange: (next: number) => void;
}

interface ActiveDragState {
  pointerId: number;
  startCoord: number;
  startValue: number;
  containerSize: number;
}

function clearGlobalResizingAttr() {
  if (typeof document !== 'undefined') {
    delete document.documentElement.dataset.panelResizing;
  }
}

/**
 * Accessible pointer & keyboard resize handle shared across all Studio panel borders.
 */
export function PanelResizeHandle({
  orientation,
  edge,
  value,
  min,
  max,
  defaultValue,
  unit = 'px',
  containerRef,
  inlineSplit = false,
  ariaLabel,
  title,
  className,
  onChange,
}: PanelResizeHandleProps) {
  const [dragging, setDragging] = useState(false);
  const dragRef = useRef<ActiveDragState | null>(null);

  useEffect(() => {
    return () => {
      dragRef.current = null;
      clearGlobalResizingAttr();
    };
  }, []);

  const directionSign = edge === 'right' || edge === 'bottom' ? 1 : -1;

  const commitValue = (rawNext: number) => {
    const rounded = unit === 'pct' ? Math.round(rawNext * 10) / 10 : Math.round(rawNext);
    const clamped = clampPanelSize(rounded, min, max);
    onChange(clamped);
  };

  const handlePointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();

    const startCoord = orientation === 'vertical' ? event.clientX : event.clientY;
    let containerSize = 1;
    if (unit === 'pct') {
      const el = containerRef?.current;
      const rect = el?.getBoundingClientRect();
      const rawSize = orientation === 'vertical' ? rect?.width : rect?.height;
      containerSize = rawSize && rawSize > 0 ? rawSize : 800;
    }

    dragRef.current = {
      pointerId: event.pointerId,
      startCoord,
      startValue: value,
      containerSize,
    };
    setDragging(true);

    if (typeof document !== 'undefined') {
      document.documentElement.dataset.panelResizing =
        orientation === 'vertical' ? 'col' : 'row';
    }

    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // Ignore if pointer capture is unsupported in synthetic test DOMs
    }
  };

  const handlePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const active = dragRef.current;
    if (!active || active.pointerId !== event.pointerId) return;
    const currentCoord = orientation === 'vertical' ? event.clientX : event.clientY;
    const deltaPx = (currentCoord - active.startCoord) * directionSign;
    const deltaValue = unit === 'pct' ? (deltaPx / active.containerSize) * 100 : deltaPx;
    commitValue(active.startValue + deltaValue);
  };

  const endDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const active = dragRef.current;
    if (!active || active.pointerId !== event.pointerId) return;
    dragRef.current = null;
    setDragging(false);
    clearGlobalResizingAttr();
    try {
      if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    } catch {
      // Ignore release errors
    }
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const stepBase = unit === 'pct' ? 3 : 16;
    const step = event.shiftKey ? stepBase * 3 : stepBase;

    if (orientation === 'vertical') {
      if (event.key === 'ArrowRight') {
        event.preventDefault();
        commitValue(value + step * directionSign);
      } else if (event.key === 'ArrowLeft') {
        event.preventDefault();
        commitValue(value - step * directionSign);
      } else if (event.key === 'Home') {
        event.preventDefault();
        commitValue(min);
      } else if (event.key === 'End') {
        event.preventDefault();
        commitValue(max);
      }
      return;
    }

    if (event.key === 'ArrowDown') {
      event.preventDefault();
      commitValue(value + step * directionSign);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      commitValue(value - step * directionSign);
    } else if (event.key === 'Home') {
      event.preventDefault();
      commitValue(min);
    } else if (event.key === 'End') {
      event.preventDefault();
      commitValue(max);
    }
  };

  const classes = [
    'gl-resize-handle',
    `is-${orientation}`,
    inlineSplit ? 'is-inline-split' : `edge-${edge}`,
    dragging ? 'is-dragging' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <div
      role="separator"
      tabIndex={0}
      aria-orientation={orientation}
      aria-label={ariaLabel}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={Math.round(value)}
      title={title ?? ariaLabel}
      className={classes}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        commitValue(defaultValue);
      }}
      onKeyDown={handleKeyDown}
    />
  );
}
