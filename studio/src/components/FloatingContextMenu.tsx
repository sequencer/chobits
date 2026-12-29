import {
  Fragment, memo, useEffect, useLayoutEffect, useRef, useState,
  type ComponentType, type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import './floatingContextMenu.scss';

export interface ContextMenuAction {
  id: string;
  label: string;
  icon?: ReactNode;
  disabled?: boolean;
  danger?: boolean;
  hasDivider?: boolean;
  onSelect: () => void;
}

type IconComp = ComponentType<{ size?: number; 'aria-hidden'?: boolean | 'true' | 'false' }>;

/** Shared menu action builder used by FileBrowser, StudioEditorPane, and ThreadTimeline menus. */
export function menuAction(
  id: string,
  label: string,
  onSelect: () => void,
  Icon?: IconComp,
  opts?: Pick<ContextMenuAction, 'disabled' | 'danger' | 'hasDivider'>,
): ContextMenuAction {
  return { id, label, onSelect, icon: Icon ? <Icon size={16} aria-hidden="true" /> : undefined, ...opts };
}

/** Lightweight portal-based right-click context menu styled with Carbon tokens. */
export const FloatingContextMenu = memo(function FloatingContextMenu({
  position,
  actions,
  ariaLabel,
  onClose,
}: {
  position: { x: number; y: number } | null;
  actions: readonly ContextMenuAction[];
  ariaLabel: string;
  onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [coords, setCoords] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    if (!position || !actions.length) return;
    const w = menuRef.current?.offsetWidth || 220;
    const h = menuRef.current?.offsetHeight || actions.length * 34;
    setCoords({
      left: Math.min(position.x, Math.max(8, window.innerWidth - w - 8)),
      top: Math.min(position.y, Math.max(8, window.innerHeight - h - 8)),
    });
  }, [position, actions.length]);

  useEffect(() => {
    if (!position) return;
    const onDown = (e: Event) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: Event) => {
      if ((e as globalThis.KeyboardEvent).key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    const listeners: [string, EventListener, boolean?][] = [
      ['pointerdown', onDown, true],
      ['keydown', onKey, true],
      ['scroll', onClose, true],
      ['resize', onClose],
    ];
    listeners.forEach(([ev, fn, cap]) => window.addEventListener(ev, fn, cap));
    return () => listeners.forEach(([ev, fn, cap]) => window.removeEventListener(ev, fn, cap));
  }, [position, onClose]);

  useEffect(() => {
    if (position && coords) {
      menuRef.current?.querySelector<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')?.focus();
    }
  }, [position, coords]);

  if (!position || !actions.length || typeof document === 'undefined') return null;

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      aria-label={ariaLabel}
      className="cb-context-menu"
      style={{ left: `${coords ? coords.left : position.x}px`, top: `${coords ? coords.top : position.y}px` }}
      onKeyDown={(e) => {
        const items = [...(menuRef.current?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') ?? [])];
        if (!items.length) return;
        const idx = items.indexOf(document.activeElement as HTMLButtonElement);
        const next = e.key === 'ArrowDown' ? (idx + 1 + items.length) % items.length
          : e.key === 'ArrowUp' ? (idx - 1 + items.length) % items.length
          : e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : -1;
        if (next >= 0) {
          e.preventDefault();
          items[next]?.focus();
        }
      }}
    >
      {actions.map((a, i) => (
        <Fragment key={a.id}>
          {a.hasDivider && i > 0 && <div role="separator" className="cb-context-menu-divider" />}
          <button
            type="button"
            role="menuitem"
            disabled={a.disabled}
            className={`cb-context-menu-item${a.danger ? ' is-danger' : ''}`}
            onClick={() => {
              onClose();
              a.onSelect();
            }}
          >
            {a.icon}
            <span>{a.label}</span>
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
});
