import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent as ReactPointerEvent, type RefObject } from 'react';
import { clampPanelSize } from '../lib/panelSizing';

export interface PanelResizeHandleProps {
  orientation: 'vertical' | 'horizontal';
  edge: 'right' | 'left' | 'top' | 'bottom';
  value: number; min: number; max: number; defaultValue: number;
  unit?: 'px' | 'pct';
  containerRef?: RefObject<HTMLElement | null>;
  inlineSplit?: boolean;
  ariaLabel: string; title?: string; className?: string;
  onChange: (next: number) => void;
}

interface ActiveDragState { pointerId: number; startCoord: number; startValue: number; containerSize: number; }

export function PanelResizeHandle({
  orientation, edge, value, min, max, defaultValue, unit = 'px',
  containerRef, inlineSplit = false, ariaLabel, title, className, onChange,
}: PanelResizeHandleProps) {
  const [dragging, setDragging] = useState(false);
  const dragRef = useRef<ActiveDragState | null>(null);
  const isVert = orientation === 'vertical';
  const sign = edge === 'right' || edge === 'bottom' ? 1 : -1;

  useEffect(() => () => {
    dragRef.current = null;
    if (typeof document !== 'undefined') delete document.documentElement.dataset.panelResizing;
  }, []);

  const commit = (rawNext: number) =>
    onChange(clampPanelSize(unit === 'pct' ? Math.round(rawNext * 10) / 10 : Math.round(rawNext), min, max));

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const rect = unit === 'pct' ? containerRef?.current?.getBoundingClientRect() : undefined;
    const rawSize = isVert ? rect?.width : rect?.height;
    dragRef.current = {
      pointerId: e.pointerId,
      startCoord: isVert ? e.clientX : e.clientY,
      startValue: value,
      containerSize: unit === 'pct' ? (rawSize && rawSize > 0 ? rawSize : 800) : 1,
    };
    setDragging(true);
    if (typeof document !== 'undefined') document.documentElement.dataset.panelResizing = isVert ? 'col' : 'row';
    try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* synthetic DOM */ }
  };

  const handlePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const active = dragRef.current;
    if (!active || active.pointerId !== e.pointerId) return;
    const deltaPx = ((isVert ? e.clientX : e.clientY) - active.startCoord) * sign;
    commit(active.startValue + (unit === 'pct' ? (deltaPx / active.containerSize) * 100 : deltaPx));
  };

  const endDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    const active = dragRef.current;
    if (!active || active.pointerId !== e.pointerId) return;
    dragRef.current = null;
    setDragging(false);
    if (typeof document !== 'undefined') delete document.documentElement.dataset.panelResizing;
    try { if (e.currentTarget.hasPointerCapture?.(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId); } catch { /* ignore */ }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = (unit === 'pct' ? 3 : 16) * (e.shiftKey ? 3 : 1);
    const next =
      e.key === (isVert ? 'ArrowRight' : 'ArrowDown') ? value + step * sign
      : e.key === (isVert ? 'ArrowLeft' : 'ArrowUp') ? value - step * sign
      : e.key === 'Home' ? min : e.key === 'End' ? max : null;
    if (next !== null) { e.preventDefault(); commit(next); }
  };

  const classes = ['gl-resize-handle', `is-${orientation}`, inlineSplit ? 'is-inline-split' : `edge-${edge}`, dragging ? 'is-dragging' : '', className ?? ''].filter(Boolean).join(' ');

  return (
    <div
      role="separator" tabIndex={0} aria-orientation={orientation} aria-label={ariaLabel}
      aria-valuemin={min} aria-valuemax={max} aria-valuenow={Math.round(value)}
      title={title ?? ariaLabel} className={classes}
      onPointerDown={handlePointerDown} onPointerMove={handlePointerMove}
      onPointerUp={endDrag} onPointerCancel={endDrag}
      onDoubleClick={(e) => { e.preventDefault(); e.stopPropagation(); commit(defaultValue); }}
      onKeyDown={handleKeyDown}
    />
  );
}
