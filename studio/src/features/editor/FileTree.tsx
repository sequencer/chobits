import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type DragEvent,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import * as ContextMenu from '@radix-ui/react-context-menu';
import * as DropdownMenu from '@radix-ui/react-dropdown-menu';
import { ChevronRight, MoreHorizontal } from 'lucide-react';
import { LETTERS, markWords, type GitMark } from '../../files/git';
import { fileIconName, folderIconName, iconUrl } from '../../files/icons';
import { formatSize, within } from '../../files/paths';
import { findByName, type EntryRow, type Row } from '../../files/tree-model';
import { useI18n } from '../../i18n';
import { treeMeasures } from './fileTreeMeasures';
import { useTextZoom } from './textZoom';

export type MenuParts = Pick<typeof DropdownMenu, 'Item' | 'Separator'>;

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

/**
 * VS Code-style virtualized workspace file tree with Material Icon Theme icons,
 * Git status colors/badges, indent guides, inline rename/create, keyboard navigation,
 * drag-and-drop move, and Radix context/dropdown menus.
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
  menu,
  rootMenu,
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
  menu: (paths: string[], parts: MenuParts) => ReactNode;
  rootMenu: (parts: MenuParts) => ReactNode;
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
  const [menuFor, setMenuFor] = useState<string[]>([]);

  return (
    <ContextMenu.Root modal={false}>
      <ContextMenu.Trigger asChild>
        <div
          ref={scroller}
          className="file-tree"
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
            if (!path) {
              onClear();
              setMenuFor([]);
              return;
            }
            if (!selected.has(path)) onChoose(path, {});
            setMenuFor(selected.has(path) ? [...selected] : [path]);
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
                  icon={iconUrl(row.folder ? folderIconName('', false) : fileIconName('file.txt'), dark)}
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

            return (
              <div
                key={row.path}
                ref={(element) => {
                  if (element) elements.current.set(row.path, element);
                  else elements.current.delete(row.path);
                }}
                className="file-tree-row"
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
                  if ((event.target as HTMLElement).closest('.file-tree-more')) return;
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
                <span className="file-tree-twisty" aria-hidden="true">
                  {row.folder && <ChevronRight size={14} />}
                </span>
                <img
                  className="file-tree-icon"
                  src={iconUrl(icon, dark)}
                  alt=""
                  draggable={false}
                />
                <span className="file-tree-name">{name}</span>
                {mark && mark.kind !== 'ignored' && (
                  <span className="file-tree-git" aria-hidden="true">
                    {row.folder && !mark.own ? '•' : LETTERS[mark.kind]}
                  </span>
                )}
                {markSaid && <span className="sr-only">, {markSaid}</span>}

                <DropdownMenu.Root
                  modal={false}
                  onOpenChange={(open) =>
                    open && setMenuFor(isSelected ? [...selected] : [row.path])
                  }
                >
                  <DropdownMenu.Trigger asChild>
                    <button
                      type="button"
                      className="file-tree-more"
                      tabIndex={-1}
                      aria-label={name}
                      onPointerDown={(event) => {
                        if (!isSelected) onChoose(row.path, {});
                        event.stopPropagation();
                      }}
                    >
                      <MoreHorizontal size={14} aria-hidden="true" />
                    </button>
                  </DropdownMenu.Trigger>
                  <DropdownMenu.Portal>
                    <DropdownMenu.Content
                      className="menu-panel"
                      align="end"
                      sideOffset={4}
                      collisionPadding={10}
                    >
                      {menu(menuFor.length ? menuFor : [row.path], DropdownMenu)}
                    </DropdownMenu.Content>
                  </DropdownMenu.Portal>
                </DropdownMenu.Root>
              </div>
            );
          })}
          {windowed && (
            <div style={{ height: (rows.length - last) * rowHeight }} aria-hidden="true" />
          )}
          {!entries.length && !rows.some((row) => row.kind === 'create') && empty}
        </div>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className="menu-panel" collisionPadding={10}>
          {menuFor.length ? menu(menuFor, ContextMenu) : rootMenu(ContextMenu)}
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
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
    <div className="file-tree-row file-tree-naming" style={indentStyle(depth)}>
      <span className="file-tree-twisty" aria-hidden="true" />
      <img className="file-tree-icon" src={icon} alt="" />
      <input
        ref={field}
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
