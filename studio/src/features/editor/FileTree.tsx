import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type DragEvent,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { OverflowMenu, OverflowMenuItem } from '@carbon/react';
import { ChevronRight, OverflowMenuHorizontal } from '@carbon/icons-react';
import { LETTERS, markWords, type GitMark } from '../../files/git';
import { fileIconName, folderIconName, iconUrl } from '../../files/icons';
import { formatSize, within } from '../../files/paths';
import { findByName, type EntryRow, type Row } from '../../files/tree-model';
import { useI18n } from '../../i18n';
import { treeMeasures } from './fileTreeMeasures';
import { useTextZoom } from './textZoom';

export interface ContextMenuAction {
  id: string;
  label: string;
  icon?: ReactNode;
  disabled?: boolean;
  danger?: boolean;
  hasDivider?: boolean;
  onSelect: () => void;
}

export interface Choosing {
  toggle?: boolean;
  range?: boolean;
}

const WINDOW_FROM = 300;
const OVERSCAN = 20;
const HOVER_OPEN_MS = 700;
const TYPE_AHEAD_MS = 700;
export const DRAGGED_PATHS = 'application/x-chobits-paths';

function indentStyle(depth: number): CSSProperties {
  return { '--depth': depth } as CSSProperties;
}

/** Lightweight portal-based right-click context menu styled with Carbon tokens. */
export function FloatingContextMenu({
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
    if (!position || !actions.length) {
      setCoords(null);
      return;
    }
    const menu = menuRef.current;
    const width = menu?.offsetWidth || 220;
    const height = menu?.offsetHeight || actions.length * 34;
    const maxLeft = Math.max(8, window.innerWidth - width - 8);
    const maxTop = Math.max(8, window.innerHeight - height - 8);
    setCoords({
      left: Math.min(position.x, maxLeft),
      top: Math.min(position.y, maxTop),
    });
  }, [position, actions.length]);

  useEffect(() => {
    if (!position) return;
    const close = (event: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(event.target as Node)) {
        onClose();
      }
    };
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
      }
    };
    const onScroll = () => onClose();
    window.addEventListener('pointerdown', close, true);
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('resize', onScroll);
    return () => {
      window.removeEventListener('pointerdown', close, true);
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('resize', onScroll);
    };
  }, [position, onClose]);

  useEffect(() => {
    if (!position || !coords) return;
    const first = menuRef.current?.querySelector<HTMLButtonElement>(
      'button[role="menuitem"]:not(:disabled)',
    );
    first?.focus();
  }, [position, coords]);

  if (!position || !actions.length || typeof document === 'undefined') return null;

  const menuStyle: CSSProperties = {
    left: coords ? `${coords.left}px` : `${position.x}px`,
    top: coords ? `${coords.top}px` : `${position.y}px`,
  };

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      aria-label={ariaLabel}
      className="cb-context-menu"
      style={menuStyle}
      onKeyDown={(event) => {
        const items = [
          ...(menuRef.current?.querySelectorAll<HTMLButtonElement>(
            'button[role="menuitem"]:not(:disabled)',
          ) ?? []),
        ];
        if (!items.length) return;
        const currentIndex = items.indexOf(document.activeElement as HTMLButtonElement);
        if (event.key === 'ArrowDown') {
          event.preventDefault();
          items[(currentIndex + 1 + items.length) % items.length]?.focus();
        } else if (event.key === 'ArrowUp') {
          event.preventDefault();
          items[(currentIndex - 1 + items.length) % items.length]?.focus();
        } else if (event.key === 'Home') {
          event.preventDefault();
          items[0]?.focus();
        } else if (event.key === 'End') {
          event.preventDefault();
          items[items.length - 1]?.focus();
        }
      }}
    >
      {actions.map((action, index) => (
        <Fragment key={action.id}>
          {action.hasDivider && index > 0 && (
            <div role="separator" className="cb-context-menu-divider" />
          )}
          <button
            type="button"
            role="menuitem"
            disabled={action.disabled}
            className={`cb-context-menu-item${action.danger ? ' is-danger' : ''}`}
            onClick={() => {
              onClose();
              action.onSelect();
            }}
          >
            {action.icon}
            <span>{action.label}</span>
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
}

/**
 * Virtualized workspace file tree with Material Icon Theme icons, Git status marks,
 * indent guides, inline rename/create, keyboard navigation, drag-and-drop move,
 * Carbon OverflowMenu row actions, and portal right-click context menu.
 */
export function FileTree({
  rows,
  marks,
  dark,
  fontSize,
  onZoom,
  root,
  rootName,
  selected,
  focused,
  renaming,
  dropTarget,
  reveal,
  menuActions,
  rootMenuActions,
  onChoose,
  onClear,
  onSelectAll,
  onFocus,
  onToggle,
  onOpen,
  onStartRename,
  onRename,
  onRenameDone,
  onCreate,
  onCreateDone,
  onDelete,
  onDragPaths,
  onDropTarget,
  onDrop,
  empty,
}: {
  rows: readonly Row[];
  marks: ReadonlyMap<string, GitMark>;
  dark: boolean;
  fontSize: number;
  onZoom: (step: -1 | 0 | 1) => void;
  root: string;
  rootName: string;
  selected: ReadonlySet<string>;
  focused: string | undefined;
  renaming: string | undefined;
  dropTarget: string | undefined;
  reveal: { path: string; nonce: number } | undefined;
  menuActions: (paths: string[]) => ContextMenuAction[];
  rootMenuActions: () => ContextMenuAction[];
  onChoose: (path: string, how: Choosing) => void;
  onClear: () => void;
  onSelectAll: () => void;
  onFocus: (path: string) => void;
  onToggle: (path: string, open: boolean) => void;
  onOpen: (row: EntryRow, how: { preview: boolean }) => void;
  onStartRename: (path: string) => void;
  onRename: (path: string, name: string) => boolean;
  onRenameDone: () => void;
  onCreate: (parent: string, name: string, folder: boolean) => boolean;
  onCreateDone: () => void;
  onDelete: (paths: string[]) => void;
  onDragPaths: (paths: string[] | undefined) => void;
  onDropTarget: (folder: string | undefined) => void;
  onDrop: (folder: string, event: DragEvent) => void;
  empty: ReactNode;
}) {
  const { locale } = useI18n();
  const { rowHeight, style: measures } = treeMeasures(fontSize, false);
  const scroller = useRef<HTMLDivElement>(null);
  useTextZoom(scroller, onZoom, { whileOver: true });

  const elements = useRef(new Map<string, HTMLElement>());
  const [view, setView] = useState({ top: 0, height: 600 });
  const [contextMenu, setContextMenu] = useState<{
    position: { x: number; y: number };
    paths: string[];
  } | null>(null);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const measure = () => setView({ top: element.scrollTop, height: element.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const entries = rows.filter((row): row is EntryRow => row.kind === 'entry');
  const current =
    focused && entries.some((row) => row.path === focused) ? focused : entries[0]?.path;

  const pendingFocus = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    const path = pendingFocus.current;
    if (!path) return;
    const element = elements.current.get(path);
    if (!element) return;
    pendingFocus.current = undefined;
    element.focus({ preventScroll: true });
    element.scrollIntoView({ block: 'nearest' });
  });

  function moveTo(path: string | undefined) {
    if (!path) return;
    onFocus(path);
    pendingFocus.current = path;
    const index = rows.findIndex((row) => row.kind === 'entry' && row.path === path);
    const element = scroller.current;
    if (element && index >= 0) {
      const top = index * rowHeight;
      if (top < element.scrollTop) element.scrollTop = top;
      else if (top + rowHeight > element.scrollTop + element.clientHeight) {
        element.scrollTop = top + rowHeight - element.clientHeight;
      }
    }
  }

  const lastRevealedNonce = useRef<number | undefined>(undefined);
  useLayoutEffect(() => {
    if (!reveal || lastRevealedNonce.current === reveal.nonce) return;
    const index = rows.findIndex((row) => row.kind === 'entry' && row.path === reveal.path);
    const element = scroller.current;
    if (index < 0 || !element) return;
    lastRevealedNonce.current = reveal.nonce;
    element.scrollTop = Math.max(0, index * rowHeight - element.clientHeight / 2);
  }, [reveal, rows, rowHeight]);

  const typed = useRef({ text: '', at: 0 });
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if ((event.target as HTMLElement).closest('input')) return;
    const index = entries.findIndex((row) => row.path === current);
    const row = index >= 0 ? entries[index] : undefined;
    const mod = event.ctrlKey || event.metaKey;
    const step = (to: EntryRow | undefined) => {
      if (!to) return;
      event.preventDefault();
      if (event.shiftKey) onChoose(to.path, { range: true });
      moveTo(to.path);
    };
    switch (event.key) {
      case 'ArrowDown':
        return step(entries[index + 1] ?? (index < 0 ? entries[0] : undefined));
      case 'ArrowUp':
        return step(entries[index - 1]);
      case 'Home':
        return step(entries[0]);
      case 'End':
        return step(entries.at(-1));
      case 'PageDown':
      case 'PageUp': {
        const page = Math.max(1, Math.floor(view.height / rowHeight) - 1);
        const to = event.key === 'PageDown' ? index + page : index - page;
        return step(entries[Math.max(0, Math.min(entries.length - 1, to))]);
      }
      case 'ArrowRight':
        if (!row?.folder) return;
        event.preventDefault();
        if (!row.open) onToggle(row.path, true);
        else {
          const next = entries[index + 1];
          if (next?.parent === row.path) moveTo(next.path);
        }
        return;
      case 'ArrowLeft':
        if (!row) return;
        event.preventDefault();
        if (row.folder && row.open) onToggle(row.path, false);
        else if (row.parent !== root) moveTo(row.parent);
        return;
      case 'Enter':
        if (!row || mod || event.shiftKey) return;
        event.preventDefault();
        if (row.folder) onToggle(row.path, !row.open);
        else onOpen(row, { preview: false });
        return;
      case ' ':
        if (!row) return;
        event.preventDefault();
        onChoose(row.path, { toggle: mod });
        return;
      case 'F2':
        if (!row) return;
        event.preventDefault();
        onStartRename(row.path);
        return;
      case 'Delete':
        if (!row) return;
        event.preventDefault();
        if (selected.has(row.path)) onDelete([...selected]);
        else {
          onChoose(row.path, {});
          onDelete([row.path]);
        }
        return;
      case 'Escape':
        if (!selected.size) return;
        event.stopPropagation();
        onClear();
        return;
    }
    if (event.key === 'a' && mod) {
      event.preventDefault();
      onSelectAll();
      return;
    }
    if (event.key.length === 1 && !mod && !event.altKey && event.key !== ' ') {
      const now = Date.now();
      const text =
        now - typed.current.at < TYPE_AHEAD_MS ? typed.current.text + event.key : event.key;
      typed.current = { text, at: now };
      const found = findByName(rows, current, text);
      if (found) {
        event.preventDefault();
        moveTo(found);
      }
    }
  }

  const hover = useRef<{ path: string; timer: number } | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(hover.current?.timer), []);

  function dragOver(event: DragEvent, row: EntryRow | undefined) {
    const moving = event.dataTransfer.types.includes(DRAGGED_PATHS);
    if (!moving) return;
    event.preventDefault();
    event.stopPropagation();
    event.dataTransfer.dropEffect = 'move';
    const target = row ? (row.folder ? row.path : row.parent) : root;
    if (target !== dropTarget) onDropTarget(target);
    if (row?.folder && !row.open) {
      if (hover.current?.path !== row.path) {
        window.clearTimeout(hover.current?.timer);
        hover.current = {
          path: row.path,
          timer: window.setTimeout(() => onToggle(row.path, true), HOVER_OPEN_MS),
        };
      }
    } else {
      window.clearTimeout(hover.current?.timer);
      hover.current = undefined;
    }
  }

  function drop(event: DragEvent) {
    event.preventDefault();
    event.stopPropagation();
    window.clearTimeout(hover.current?.timer);
    hover.current = undefined;
    const target = dropTarget;
    onDropTarget(undefined);
    if (target) onDrop(target, event);
  }

  const windowed = rows.length > WINDOW_FROM;
  const first = windowed ? Math.max(0, Math.floor(view.top / rowHeight) - OVERSCAN) : 0;
  const last = windowed
    ? Math.min(rows.length, Math.ceil((view.top + view.height) / rowHeight) + OVERSCAN)
    : rows.length;
  const drawn = rows.slice(first, last);

  const activeContextActions = contextMenu
    ? contextMenu.paths.length
      ? menuActions(contextMenu.paths)
      : rootMenuActions()
    : [];

  return (
    <>
      <div
        ref={scroller}
        className="cb-file-tree"
        data-scrolled={view.top > 0 || undefined}
        role="tree"
        aria-label={rootName}
        aria-multiselectable="true"
        style={measures}
        onScroll={(event) => {
          setView({
            top: event.currentTarget.scrollTop,
            height: event.currentTarget.clientHeight,
          });
        }}
        onKeyDown={onKeyDown}
        onClick={(event) => {
          if (!(event.target as HTMLElement).closest('[role="treeitem"]')) onClear();
        }}
        onContextMenu={(event) => {
          const path = (event.target as HTMLElement).closest<HTMLElement>('[data-path]')?.dataset
            .path;
          let targetPaths: string[] = [];
          if (!path) {
            onClear();
            targetPaths = [];
          } else {
            if (!selected.has(path)) onChoose(path, {});
            targetPaths = selected.has(path) ? [...selected] : [path];
          }
          const items = targetPaths.length ? menuActions(targetPaths) : rootMenuActions();
          if (!items.length) return;
          event.preventDefault();
          setContextMenu({
            position: { x: event.clientX, y: event.clientY },
            paths: targetPaths,
          });
        }}
        onDragOver={(event) => dragOver(event, undefined)}
        onDragLeave={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
            onDropTarget(undefined);
          }
        }}
        onDrop={drop}
        data-dropping={dropTarget === root || undefined}
      >
        {windowed && <div style={{ height: first * rowHeight }} aria-hidden="true" />}
        {drawn.map((row) => {
          if (row.kind === 'create') {
            return (
              <NameInput
                key={`create:${row.parent}:${row.folder ? 'dir' : 'file'}`}
                depth={row.depth}
                icon={iconUrl(
                  row.folder ? folderIconName('', false) : fileIconName('file.txt'),
                  dark,
                )}
                label={row.folder ? 'New folder name' : 'New file name'}
                initial=""
                onDone={(name) => {
                  if (!name) {
                    onCreateDone();
                    return true;
                  }
                  return onCreate(row.parent, name, row.folder);
                }}
                onCancel={onCreateDone}
              />
            );
          }
          if (row.kind !== 'entry') return null;

          const name = row.entry.name;
          const icon = row.folder ? folderIconName(name, row.open) : fileIconName(name);
          if (row.path === renaming) {
            return (
              <NameInput
                key={row.path}
                depth={row.depth}
                icon={iconUrl(icon, dark)}
                label={name}
                initial={name}
                stem={!row.folder}
                onDone={(next) => {
                  if (next && next !== name) return onRename(row.path, next);
                  onRenameDone();
                  return true;
                }}
                onCancel={onRenameDone}
              />
            );
          }

          const isSelected = selected.has(row.path);
          const mark = marks.get(row.path);
          const markSaid = mark && markWords(mark, row.folder, locale);
          const inDrop =
            dropTarget !== undefined && dropTarget !== root && within(row.path, dropTarget);
          const rowActions = menuActions(isSelected ? [...selected] : [row.path]);

          return (
            <div
              key={row.path}
              ref={(element) => {
                if (element) elements.current.set(row.path, element);
                else elements.current.delete(row.path);
              }}
              className="cb-file-tree-row"
              role="treeitem"
              data-path={row.path}
              aria-level={row.depth + 1}
              aria-posinset={row.position}
              aria-setsize={row.siblings}
              aria-expanded={row.folder ? row.open : undefined}
              aria-selected={isSelected}
              tabIndex={row.path === current ? 0 : -1}
              data-hidden={row.entry.hidden || mark?.kind === 'ignored' || undefined}
              data-git={mark?.kind}
              data-dropping={inDrop || undefined}
              style={indentStyle(row.depth)}
              title={[
                name,
                row.folder ? '' : formatSize(row.entry.size),
                markSaid ?? '',
              ]
                .filter(Boolean)
                .join(' · ')}
              draggable
              onDragStart={(event) => {
                const paths = isSelected ? [...selected] : [row.path];
                if (!isSelected) onChoose(row.path, {});
                event.dataTransfer.setData(DRAGGED_PATHS, JSON.stringify(paths));
                event.dataTransfer.setData('text/plain', paths.join('\n'));
                event.dataTransfer.effectAllowed = 'move';
                onDragPaths(paths);
              }}
              onDragEnd={() => {
                onDragPaths(undefined);
                onDropTarget(undefined);
              }}
              onDragOver={(event) => dragOver(event, row)}
              onDrop={drop}
              onFocus={() => {
                if (row.path !== current) onFocus(row.path);
              }}
              onClick={(event) => {
                if ((event.target as HTMLElement).closest('.cb-file-tree-more')) return;
                onFocus(row.path);
                const toggle = event.ctrlKey || event.metaKey;
                onChoose(row.path, { toggle, range: event.shiftKey });
                if (toggle || event.shiftKey || event.detail > 1) return;
                if (row.folder) onToggle(row.path, !row.open);
                else onOpen(row, { preview: true });
              }}
              onDoubleClick={(event) => {
                if (!row.folder && !event.ctrlKey && !event.metaKey) {
                  onOpen(row, { preview: false });
                }
              }}
            >
              <span className="cb-file-tree-twisty" aria-hidden="true">
                {row.folder && <ChevronRight size={14} />}
              </span>
              <img
                className="cb-file-tree-icon"
                src={iconUrl(icon, dark)}
                alt=""
                draggable={false}
              />
              <span className="cb-file-tree-name">{name}</span>
              {mark && mark.kind !== 'ignored' && (
                <span className="cb-file-tree-git" aria-hidden="true">
                  {row.folder && !mark.own ? '•' : LETTERS[mark.kind]}
                </span>
              )}
              {markSaid && <span className="cb-editor-sr-only">, {markSaid}</span>}

              {rowActions.length > 0 && (
                <span
                  className="cb-file-tree-more"
                  onClick={(event) => event.stopPropagation()}
                  onPointerDown={(event) => {
                    if (!isSelected) onChoose(row.path, {});
                    event.stopPropagation();
                  }}
                >
                  <OverflowMenu
                    size="xs"
                    flipped
                    iconDescription={name}
                    aria-label={name}
                    renderIcon={OverflowMenuHorizontal}
                  >
                    {rowActions.map((action) => (
                      <OverflowMenuItem
                        key={action.id}
                        itemText={action.label}
                        disabled={action.disabled}
                        isDelete={action.danger}
                        hasDivider={action.hasDivider}
                        onClick={action.onSelect}
                      />
                    ))}
                  </OverflowMenu>
                </span>
              )}
            </div>
          );
        })}
        {windowed && (
          <div style={{ height: (rows.length - last) * rowHeight }} aria-hidden="true" />
        )}
        {!entries.length && !rows.some((row) => row.kind === 'create') && empty}
      </div>

      <FloatingContextMenu
        position={contextMenu?.position ?? null}
        actions={activeContextActions}
        ariaLabel={rootName}
        onClose={() => setContextMenu(null)}
      />
    </>
  );
}

function NameInput({
  depth,
  icon,
  label,
  initial,
  stem = false,
  onDone,
  onCancel,
}: {
  depth: number;
  icon: string;
  label: string;
  initial: string;
  stem?: boolean;
  onDone: (name: string) => boolean;
  onCancel: () => void;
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

  function finish() {
    if (busy.current) return;
    busy.current = true;
    const taken = onDone(name.trim() === '' ? '' : name.trim());
    busy.current = false;
    if (!taken) field.current?.focus();
  }

  return (
    <div className="cb-file-tree-row cb-file-tree-naming" style={indentStyle(depth)}>
      <span className="cb-file-tree-twisty" aria-hidden="true" />
      <img className="cb-file-tree-icon" src={icon} alt="" />
      <input
        ref={field}
        className="cb-file-tree-input"
        aria-label={label}
        value={name}
        onChange={(event) => setName(event.target.value)}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === 'Enter') {
            event.preventDefault();
            finish();
          } else if (event.key === 'Escape') {
            event.preventDefault();
            onCancel();
          }
        }}
        onBlur={finish}
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
      />
    </div>
  );
}
