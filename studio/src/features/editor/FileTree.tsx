import {
  Fragment, memo, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type ComponentType, type CSSProperties, type DragEvent, type KeyboardEvent,
  type MouseEvent as ReactMouseEvent, type PointerEvent as ReactPointerEvent, type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { MenuItem, MenuItemDivider, OverflowMenu } from '@carbon/react';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { ChevronRight, OverflowMenuHorizontal } from '@carbon/icons-react';
import { LETTERS, markWords, type GitMark } from '../../files/git';
import { fileIconName, folderIconName, iconUrl } from '../../files/icons';
import { formatSize, within } from '../../files/paths';
import { entryRows, findByName, type EntryRow, type Row } from '../../files/tree-model';
import { useI18n } from '../../i18n';
import type { Locale } from '../../i18n/common';
import { treeMeasures } from './fileTreeMeasures';
import { useTextZoom } from './textZoom';
import '../../styles/carbon-overflow-menu.scss';


export interface ContextMenuAction {
  id: string; label: string; icon?: ReactNode;
  disabled?: boolean; danger?: boolean; hasDivider?: boolean; onSelect: () => void;
}
export interface Choosing { toggle?: boolean; range?: boolean; }
type IconComp = ComponentType<{ size?: number; 'aria-hidden'?: boolean | 'true' | 'false' }>;

const WINDOW_FROM = 300;
const OVERSCAN = 20;
const HOVER_OPEN_MS = 700;
const TYPE_AHEAD_MS = 700;
export const DRAGGED_PATHS = 'application/x-chobits-paths';

/** Shared menu action builder used by FileBrowser and StudioEditorPane context/overflow menus. */
export function menuAction(
  id: string, label: string, onSelect: () => void, Icon?: IconComp,
  opts?: Pick<ContextMenuAction, 'disabled' | 'danger' | 'hasDivider'>,
): ContextMenuAction {
  return { id, label, onSelect, icon: Icon ? <Icon size={16} aria-hidden="true" /> : undefined, ...opts };
}

/** Shared Carbon ghost/primary sm IconButton used by editor & file browser toolbars. */
export const ToolBtn = memo(function ToolBtn({
  icon: Icon, label, kind = 'ghost', isSelected, disabled, onClick,
}: {
  icon: IconComp; label: string; kind?: 'ghost' | 'primary';
  isSelected?: boolean; disabled?: boolean; onClick: () => void;
}) {
  return (
    <IconButton kind={kind} size="sm" label={label} isSelected={isSelected} disabled={disabled} onClick={onClick}>
      <Icon size={16} aria-hidden="true" />
    </IconButton>
  );
});

/** Shared Carbon OverflowMenu rendering a list of `ContextMenuAction`s. */
export const ActionOverflowMenu = memo(function ActionOverflowMenu({
  actions, label, size = 'sm',
}: {
  actions: readonly ContextMenuAction[]; label: string; size?: 'xs' | 'sm' | 'md' | 'lg';
}) {
  return (
    <OverflowMenu size={size} menuAlignment="bottom-end" label={label} renderIcon={OverflowMenuHorizontal}>
      {actions.map((a, idx) => (
        <Fragment key={a.id}>
          {a.hasDivider && idx > 0 && <MenuItemDivider />}
          <MenuItem
            label={a.label}
            disabled={a.disabled}
            kind={a.danger ? 'danger' : 'default'}
            onClick={a.onSelect}
          />
        </Fragment>
      ))}
    </OverflowMenu>
  );
});

/** Lightweight portal-based right-click context menu styled with Carbon tokens. */
export const FloatingContextMenu = memo(function FloatingContextMenu({
  position, actions, ariaLabel, onClose,
}: {
  position: { x: number; y: number } | null; actions: readonly ContextMenuAction[];
  ariaLabel: string; onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [coords, setCoords] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    if (!position || !actions.length) return;
    const w = menuRef.current?.offsetWidth || 220;
    const h = menuRef.current?.offsetHeight || actions.length * 34;
    setCoords({ left: Math.min(position.x, Math.max(8, window.innerWidth - w - 8)), top: Math.min(position.y, Math.max(8, window.innerHeight - h - 8)) });
  }, [position, actions.length]);

  useEffect(() => {
    if (!position) return;
    const onDown = (e: Event) => { if (menuRef.current && !menuRef.current.contains(e.target as Node)) onClose(); };
    const onKey = (e: Event) => { if ((e as globalThis.KeyboardEvent).key === 'Escape') { e.preventDefault(); onClose(); } };
    const listeners: [string, EventListener, boolean?][] = [['pointerdown', onDown, true], ['keydown', onKey, true], ['scroll', onClose, true], ['resize', onClose]];
    listeners.forEach(([ev, fn, cap]) => window.addEventListener(ev, fn, cap));
    return () => listeners.forEach(([ev, fn, cap]) => window.removeEventListener(ev, fn, cap));
  }, [position, onClose]);

  useEffect(() => {
    if (position && coords) menuRef.current?.querySelector<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')?.focus();
  }, [position, coords]);

  if (!position || !actions.length || typeof document === 'undefined') return null;

  return createPortal(
    <div
      ref={menuRef} role="menu" aria-label={ariaLabel} className="cb-context-menu"
      style={{ left: `${coords ? coords.left : position.x}px`, top: `${coords ? coords.top : position.y}px` }}
      onKeyDown={(e) => {
        const items = [...(menuRef.current?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') ?? [])];
        if (!items.length) return;
        const idx = items.indexOf(document.activeElement as HTMLButtonElement);
        const next = e.key === 'ArrowDown' ? (idx + 1 + items.length) % items.length
          : e.key === 'ArrowUp' ? (idx - 1 + items.length) % items.length
          : e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : -1;
        if (next >= 0) { e.preventDefault(); items[next]?.focus(); }
      }}
    >
      {actions.map((a, i) => (
        <Fragment key={a.id}>
          {a.hasDivider && i > 0 && <div role="separator" className="cb-context-menu-divider" />}
          <button type="button" role="menuitem" disabled={a.disabled} className={`cb-context-menu-item${a.danger ? ' is-danger' : ''}`} onClick={() => { onClose(); a.onSelect(); }}>
            {a.icon}<span>{a.label}</span>
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
});

interface RowHandlers {
  ref: (path: string, el: HTMLElement | null) => void;
  dragStart: (e: DragEvent, row: EntryRow, isSelected: boolean) => void;
  dragEnd: () => void;
  dragOver: (e: DragEvent, row: EntryRow | undefined) => void;
  drop: (e: DragEvent) => void;
  focus: (path: string) => void;
  click: (e: ReactMouseEvent, row: EntryRow) => void;
  dblClick: (e: ReactMouseEvent, row: EntryRow) => void;
  moreDown: (e: ReactPointerEvent, path: string, isSelected: boolean) => void;
}

const FileTreeRow = memo(function FileTreeRow({
  row, isSelected, isCurrent, inDrop, mark, dark, locale, selectedForRow, menuActions, handlers,
}: {
  row: EntryRow; isSelected: boolean; isCurrent: boolean; inDrop: boolean;
  mark: GitMark | undefined; dark: boolean; locale: Locale;
  selectedForRow: readonly string[] | undefined;
  menuActions: (paths: string[]) => ContextMenuAction[]; handlers: RowHandlers;
}) {
  const { name } = row.entry;
  const icon = row.folder ? folderIconName(name, row.open) : fileIconName(name);
  const markSaid = mark && markWords(mark, row.folder, locale);
  const rowActions = useMemo(() => menuActions(selectedForRow ? [...selectedForRow] : [row.path]), [menuActions, selectedForRow, row.path]);

  return (
    <div
      ref={(el) => handlers.ref(row.path, el)} className="cb-file-tree-row" role="treeitem" data-path={row.path}
      aria-level={row.depth + 1} aria-posinset={row.position} aria-setsize={row.siblings}
      aria-expanded={row.folder ? row.open : undefined} aria-selected={isSelected} tabIndex={isCurrent ? 0 : -1}
      data-hidden={row.entry.hidden || mark?.kind === 'ignored' || undefined} data-git={mark?.kind} data-dropping={inDrop || undefined}
      style={{ '--depth': row.depth } as CSSProperties}
      title={[name, row.folder ? '' : formatSize(row.entry.size), markSaid ?? ''].filter(Boolean).join(' · ')}
      draggable
      onDragStart={(e) => handlers.dragStart(e, row, isSelected)} onDragEnd={handlers.dragEnd}
      onDragOver={(e) => handlers.dragOver(e, row)} onDrop={handlers.drop}
      onFocus={() => handlers.focus(row.path)} onClick={(e) => handlers.click(e, row)} onDoubleClick={(e) => handlers.dblClick(e, row)}
    >
      <span className="cb-file-tree-twisty" aria-hidden="true">{row.folder && <ChevronRight size={14} />}</span>
      <img className="cb-file-tree-icon" src={iconUrl(icon, dark)} alt="" draggable={false} />
      <span className="cb-file-tree-name">{name}</span>
      {mark && mark.kind !== 'ignored' && <span className="cb-file-tree-git" aria-hidden="true">{row.folder && !mark.own ? '•' : LETTERS[mark.kind]}</span>}
      {markSaid && <span className="cb-editor-sr-only">, {markSaid}</span>}
      {rowActions.length > 0 && (
        <span className="cb-file-tree-more" onClick={(e) => e.stopPropagation()} onPointerDown={(e) => handlers.moreDown(e, row.path, isSelected)}>
          <ActionOverflowMenu actions={rowActions} label={name} size="xs" />
        </span>
      )}
    </div>
  );
});

export interface FileTreeProps {
  rows: readonly Row[]; marks: ReadonlyMap<string, GitMark>; dark: boolean; fontSize: number;
  onZoom: (step: -1 | 0 | 1) => void; root: string; rootName: string;
  selected: ReadonlySet<string>; focused: string | undefined; renaming: string | undefined;
  dropTarget: string | undefined; reveal: { path: string; nonce: number } | undefined;
  menuActions: (paths: string[]) => ContextMenuAction[]; rootMenuActions: () => ContextMenuAction[];
  onChoose: (path: string, how: Choosing) => void; onClear: () => void; onSelectAll: () => void;
  onFocus: (path: string) => void; onToggle: (path: string, open: boolean) => void;
  onOpen: (row: EntryRow, how: { preview: boolean }) => void; onStartRename: (path: string) => void;
  onRename: (path: string, name: string) => boolean; onRenameDone: () => void;
  onCreate: (parent: string, name: string, folder: boolean) => boolean; onCreateDone: () => void;
  onDelete: (paths: string[]) => void; onDragPaths: (paths: string[] | undefined) => void;
  onDropTarget: (folder: string | undefined) => void; onDrop: (folder: string, event: DragEvent) => void;
  empty: ReactNode;
}

/** Virtualized workspace file tree with Material icons, Git marks, inline rename/create, keyboard nav, and DnD. */
export const FileTree = memo(function FileTree(p: FileTreeProps) {
  const { locale } = useI18n();
  const { rowHeight, style: measures } = treeMeasures(p.fontSize, false);
  const scroller = useRef<HTMLDivElement>(null);
  useTextZoom(scroller, p.onZoom, { whileOver: true });

  const elements = useRef(new Map<string, HTMLElement>());
  const [view, setView] = useState({ top: 0, height: 600 });
  const [contextMenu, setContextMenu] = useState<{ position: { x: number; y: number }; paths: string[] } | null>(null);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const measure = () => setView({ top: el.scrollTop, height: el.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const entries = useMemo(() => entryRows(p.rows), [p.rows]);
  const current = p.focused && entries.some((r) => r.path === p.focused) ? p.focused : entries[0]?.path;
  const selectedArray = useMemo(() => [...p.selected], [p.selected]);
  const liveRef = useRef({ p, current });
  useLayoutEffect(() => {
    liveRef.current = { p, current };
  });

  const pendingFocus = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    const el = pendingFocus.current ? elements.current.get(pendingFocus.current) : undefined;
    if (!el) return;
    pendingFocus.current = undefined;
    el.focus({ preventScroll: true });
    el.scrollIntoView({ block: 'nearest' });
  });

  function moveTo(path: string | undefined) {
    if (!path) return;
    p.onFocus(path);
    pendingFocus.current = path;
    const idx = p.rows.findIndex((r) => r.kind === 'entry' && r.path === path);
    const el = scroller.current;
    if (!el || idx < 0) return;
    const top = idx * rowHeight;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (top + rowHeight > el.scrollTop + el.clientHeight) el.scrollTop = top + rowHeight - el.clientHeight;
  }

  const lastRevealedNonce = useRef<number | undefined>(undefined);
  useLayoutEffect(() => {
    if (!p.reveal || lastRevealedNonce.current === p.reveal.nonce) return;
    const idx = p.rows.findIndex((r) => r.kind === 'entry' && r.path === p.reveal!.path);
    const el = scroller.current;
    if (idx >= 0 && el) { lastRevealedNonce.current = p.reveal.nonce; el.scrollTop = Math.max(0, idx * rowHeight - el.clientHeight / 2); }
  }, [p.reveal, p.rows, rowHeight]);

  const typed = useRef({ text: '', at: 0 });
  function onKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    if ((e.target as HTMLElement).closest('input')) return;
    const index = entries.findIndex((r) => r.path === current);
    const row = index >= 0 ? entries[index] : undefined;
    const mod = e.ctrlKey || e.metaKey;
    const step = (to: EntryRow | undefined) => {
      if (!to) return;
      e.preventDefault();
      if (e.shiftKey) p.onChoose(to.path, { range: true });
      moveTo(to.path);
    };
    const page = Math.max(1, Math.floor(view.height / rowHeight) - 1);
    switch (e.key) {
      case 'ArrowDown': return step(entries[index + 1] ?? (index < 0 ? entries[0] : undefined));
      case 'ArrowUp': return step(entries[index - 1]);
      case 'Home': return step(entries[0]);
      case 'End': return step(entries.at(-1));
      case 'PageDown': return step(entries[Math.min(entries.length - 1, index + page)]);
      case 'PageUp': return step(entries[Math.max(0, index - page)]);
      case 'ArrowRight':
        if (row?.folder) { e.preventDefault(); if (!row.open) p.onToggle(row.path, true); else if (entries[index + 1]?.parent === row.path) moveTo(entries[index + 1]!.path); }
        return;
      case 'ArrowLeft':
        if (row) { e.preventDefault(); if (row.folder && row.open) p.onToggle(row.path, false); else if (row.parent !== p.root) moveTo(row.parent); }
        return;
      case 'Enter':
        if (row && !mod && !e.shiftKey) { e.preventDefault(); if (row.folder) p.onToggle(row.path, !row.open); else p.onOpen(row, { preview: false }); }
        return;
      case ' ': if (row) { e.preventDefault(); p.onChoose(row.path, { toggle: mod }); } return;
      case 'F2': if (row) { e.preventDefault(); p.onStartRename(row.path); } return;
      case 'Delete':
        if (!row) return;
        e.preventDefault();
        if (p.selected.has(row.path)) p.onDelete([...p.selected]);
        else { p.onChoose(row.path, {}); p.onDelete([row.path]); }
        return;
      case 'Escape': if (p.selected.size) { e.stopPropagation(); p.onClear(); } return;
    }
    if (e.key === 'a' && mod) { e.preventDefault(); return p.onSelectAll(); }
    if (e.key.length === 1 && !mod && !e.altKey && e.key !== ' ') {
      const now = Date.now();
      const text = now - typed.current.at < TYPE_AHEAD_MS ? typed.current.text + e.key : e.key;
      typed.current = { text, at: now };
      const found = findByName(p.rows, current, text);
      if (found) { e.preventDefault(); moveTo(found); }
    }
  }

  const hover = useRef<{ path: string; timer: number } | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(hover.current?.timer), []);

  const handlers = useMemo<RowHandlers>(() => ({
    ref: (path, el) => { if (el) elements.current.set(path, el); else elements.current.delete(path); },
    dragStart(e, row, isSelected) {
      const { p: cur } = liveRef.current;
      const paths = isSelected ? [...cur.selected] : [row.path];
      if (!isSelected) cur.onChoose(row.path, {});
      e.dataTransfer.setData(DRAGGED_PATHS, JSON.stringify(paths));
      e.dataTransfer.setData('text/plain', paths.join('\n'));
      e.dataTransfer.effectAllowed = 'move';
      cur.onDragPaths(paths);
    },
    dragEnd: () => { liveRef.current.p.onDragPaths(undefined); liveRef.current.p.onDropTarget(undefined); },
    dragOver(e, row) {
      const hasInternal = e.dataTransfer.types.includes(DRAGGED_PATHS);
      const hasExternalFiles = !hasInternal && e.dataTransfer.types.includes('Files');
      if (!hasInternal && !hasExternalFiles) return;
      e.preventDefault(); e.stopPropagation(); e.dataTransfer.dropEffect = hasExternalFiles ? 'copy' : 'move';
      const { p: cur } = liveRef.current;
      const target = row ? (row.folder ? row.path : row.parent) : cur.root;
      if (target !== cur.dropTarget) cur.onDropTarget(target);
      if (row?.folder && !row.open) {
        if (hover.current?.path !== row.path) {
          window.clearTimeout(hover.current?.timer);
          hover.current = { path: row.path, timer: window.setTimeout(() => liveRef.current.p.onToggle(row.path, true), HOVER_OPEN_MS) };
        }
      } else { window.clearTimeout(hover.current?.timer); hover.current = undefined; }
    },
    drop(e) {
      e.preventDefault(); e.stopPropagation();
      window.clearTimeout(hover.current?.timer); hover.current = undefined;
      const { p: cur } = liveRef.current;
      const target = cur.dropTarget;
      cur.onDropTarget(undefined);
      if (target) cur.onDrop(target, e);
    },
    focus: (path) => { if (path !== liveRef.current.current) liveRef.current.p.onFocus(path); },
    click(e, row) {
      if ((e.target as HTMLElement).closest('.cb-file-tree-more')) return;
      const { p: cur } = liveRef.current;
      cur.onFocus(row.path);
      const toggle = e.ctrlKey || e.metaKey;
      cur.onChoose(row.path, { toggle, range: e.shiftKey });
      if (toggle || e.shiftKey || e.detail > 1) return;
      if (row.folder) cur.onToggle(row.path, !row.open); else cur.onOpen(row, { preview: true });
    },
    dblClick: (e, row) => { if (!row.folder && !e.ctrlKey && !e.metaKey) liveRef.current.p.onOpen(row, { preview: false }); },
    moreDown: (e, path, isSelected) => { if (!isSelected) liveRef.current.p.onChoose(path, {}); e.stopPropagation(); },
  }), []);

  const windowed = p.rows.length > WINDOW_FROM;
  const first = windowed ? Math.max(0, Math.floor(view.top / rowHeight) - OVERSCAN) : 0;
  const last = windowed ? Math.min(p.rows.length, Math.ceil((view.top + view.height) / rowHeight) + OVERSCAN) : p.rows.length;
  const drawn = p.rows.slice(first, last);
  const activeContextActions = contextMenu ? (contextMenu.paths.length ? p.menuActions(contextMenu.paths) : p.rootMenuActions()) : [];

  return (
    <>
      <div
        ref={scroller} className="cb-file-tree" role="tree" aria-label={p.rootName} aria-multiselectable="true"
        data-scrolled={view.top > 0 || undefined} data-dropping={p.dropTarget === p.root || undefined} style={measures}
        onScroll={(e) => setView({ top: e.currentTarget.scrollTop, height: e.currentTarget.clientHeight })}
        onKeyDown={onKeyDown}
        onClick={(e) => { if (!(e.target as HTMLElement).closest('[role="treeitem"]')) p.onClear(); }}
        onContextMenu={(e) => {
          const path = (e.target as HTMLElement).closest<HTMLElement>('[data-path]')?.dataset.path;
          let targetPaths: string[] = [];
          if (!path) p.onClear();
          else { if (!p.selected.has(path)) p.onChoose(path, {}); targetPaths = p.selected.has(path) ? [...p.selected] : [path]; }
          const items = targetPaths.length ? p.menuActions(targetPaths) : p.rootMenuActions();
          if (!items.length) return;
          e.preventDefault();
          setContextMenu({ position: { x: e.clientX, y: e.clientY }, paths: targetPaths });
        }}
        onDragOver={(e) => handlers.dragOver(e, undefined)}
        onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) p.onDropTarget(undefined); }}
        onDrop={handlers.drop}
      >
        {windowed && <div style={{ height: first * rowHeight }} aria-hidden="true" />}
        {drawn.map((row) => {
          if (row.kind === 'create' || (row.kind === 'entry' && row.path === p.renaming)) {
            const isCreate = row.kind === 'create';
            const name = isCreate ? '' : row.entry.name;
            const icon = row.folder ? folderIconName(name, !isCreate && row.open) : fileIconName(name || 'file.txt');
            return (
              <NameInput
                key={isCreate ? `create:${row.parent}:${row.folder ? 'dir' : 'file'}` : row.path}
                depth={row.depth} icon={iconUrl(icon, p.dark)}
                label={isCreate ? (row.folder ? 'New folder name' : 'New file name') : name}
                initial={name} stem={!isCreate && !row.folder}
                onDone={(next) => (isCreate ? (next ? p.onCreate(row.parent, next, row.folder) : (p.onCreateDone(), true)) : (next && next !== name ? p.onRename(row.path, next) : (p.onRenameDone(), true)))}
                onCancel={isCreate ? p.onCreateDone : p.onRenameDone}
              />
            );
          }
          if (row.kind !== 'entry') return null;
          const isSelected = p.selected.has(row.path);
          return (
            <FileTreeRow
              key={row.path} row={row} isSelected={isSelected} isCurrent={row.path === current}
              inDrop={p.dropTarget !== undefined && p.dropTarget !== p.root && within(row.path, p.dropTarget)}
              mark={p.marks.get(row.path)} dark={p.dark} locale={locale}
              selectedForRow={isSelected ? selectedArray : undefined} menuActions={p.menuActions} handlers={handlers}
            />
          );
        })}
        {windowed && <div style={{ height: (p.rows.length - last) * rowHeight }} aria-hidden="true" />}
        {!entries.length && !p.rows.some((r) => r.kind === 'create') && p.empty}
      </div>

      <FloatingContextMenu position={contextMenu?.position ?? null} actions={activeContextActions} ariaLabel={p.rootName} onClose={() => setContextMenu(null)} />
    </>
  );
});

function NameInput({ depth, icon, label, initial, stem = false, onDone, onCancel }: {
  depth: number; icon: string; label: string; initial: string; stem?: boolean; onDone: (name: string) => boolean; onCancel: () => void;
}) {
  const [name, setName] = useState(initial);
  const field = useRef<HTMLInputElement>(null);
  const busy = useRef(false);

  useLayoutEffect(() => {
    const input = field.current;
    if (!input) return;
    input.focus();
    const dot = initial.lastIndexOf('.');
    input.setSelectionRange(0, stem && dot > 0 ? dot : initial.length);
  }, [initial, stem]);

  const finish = () => {
    if (busy.current) return;
    busy.current = true;
    const taken = onDone(name.trim());
    busy.current = false;
    if (!taken) field.current?.focus();
  };

  return (
    <div className="cb-file-tree-row cb-file-tree-naming" style={{ '--depth': depth } as CSSProperties}>
      <span className="cb-file-tree-twisty" aria-hidden="true" />
      <img className="cb-file-tree-icon" src={icon} alt="" />
      <input
        ref={field} className="cb-file-tree-input" aria-label={label} value={name}
        onChange={(e) => setName(e.target.value)}
        onKeyDown={(e) => { e.stopPropagation(); if (e.key === 'Enter') { e.preventDefault(); finish(); } else if (e.key === 'Escape') { e.preventDefault(); onCancel(); } }}
        onBlur={finish} autoCapitalize="off" autoCorrect="off" spellCheck={false}
      />
    </div>
  );
}
