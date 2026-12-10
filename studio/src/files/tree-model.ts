import { join } from './paths';

export interface Entry {
  name: string;
  kind: 'file' | 'folder' | 'symlink';
  size: number;
  hidden: boolean;
  modified?: string | null;
  target?: string | null;
}

/** Whether `entry` can be opened as a folder in the tree. */
export function isFolder(entry: Entry): boolean {
  return entry.kind === 'folder';
}

/** Alphabetical file/folder comparison (case-insensitive tie-break). */
export function compareNames(a: string, b: string): number {
  return a.localeCompare(b, undefined, { sensitivity: 'base' }) || a.localeCompare(b);
}

/** Folders first, then files, sorted by name; dot/ignored entries filtered when `!hidden`. */
export function sortEntries(entries: readonly Entry[], hidden: boolean): Entry[] {
  return entries
    .filter((entry) => hidden || !entry.hidden)
    .slice()
    .sort((a, b) => {
      if (isFolder(a) !== isFolder(b)) return isFolder(a) ? -1 : 1;
      return compareNames(a.name, b.name);
    });
}

export type Listed =
  | { entries: readonly Entry[]; repo?: string | null | undefined }
  | { error: unknown }
  | undefined;

export interface Listings {
  get(folder: string): Listed;
}

export type Row =
  | {
      kind: 'entry';
      path: string;
      parent: string;
      entry: Entry;
      depth: number;
      folder: boolean;
      open: boolean;
      position: number;
      siblings: number;
    }
  | { kind: 'loading'; parent: string; depth: number }
  | { kind: 'error'; parent: string; depth: number; error: unknown }
  | { kind: 'create'; parent: string; depth: number; folder: boolean };

/** Flattened tree rows for expanded folders. */
export function treeRows({
  root,
  listings,
  open,
  hidden,
  creating,
}: {
  root: string;
  listings: Listings;
  open: ReadonlySet<string>;
  hidden: boolean;
  creating?: { parent: string; folder: boolean } | undefined;
}): Row[] {
  const rows: Row[] = [];
  const add = (folder: string, depth: number) => {
    if (creating?.parent === folder) {
      rows.push({ kind: 'create', parent: folder, depth, folder: creating.folder });
    }
    const listed = listings.get(folder);
    if (!listed) {
      rows.push({ kind: 'loading', parent: folder, depth });
      return;
    }
    if ('error' in listed) {
      rows.push({ kind: 'error', parent: folder, depth, error: listed.error });
      return;
    }
    const entries = sortEntries(listed.entries, hidden);
    entries.forEach((entry, index) => {
      const path = join(folder, entry.name);
      const isOpen = isFolder(entry) && open.has(path);
      rows.push({
        kind: 'entry',
        path,
        parent: folder,
        entry,
        depth,
        folder: isFolder(entry),
        open: isOpen,
        position: index + 1,
        siblings: entries.length,
      });
      if (isOpen) add(path, depth + 1);
    });
  };
  add(root, 0);
  return rows;
}

/** All currently expanded folder paths reachable from `root`. */
export function shownFolders(
  root: string,
  listings: Listings,
  open: ReadonlySet<string>,
): string[] {
  const folders = [root];
  for (let index = 0; index < folders.length; index++) {
    const folder = folders[index];
    if (!folder) continue;
    const listed = listings.get(folder);
    if (!listed || 'error' in listed) continue;
    for (const entry of listed.entries) {
      const path = join(folder, entry.name);
      if (isFolder(entry) && open.has(path)) folders.push(path);
    }
  }
  return folders;
}

export type EntryRow = Extract<Row, { kind: 'entry' }>;

/** Entry rows within `rows`. */
export function entryRows(rows: readonly Row[]): EntryRow[] {
  return rows.filter((row): row is EntryRow => row.kind === 'entry');
}

/** Range of entry paths between `from` and `to` (inclusive) in display order. */
export function rangeOf(rows: readonly Row[], from: string, to: string): string[] {
  const paths = entryRows(rows).map((row) => row.path);
  const start = paths.indexOf(from);
  const end = paths.indexOf(to);
  if (start < 0 || end < 0) return end < 0 ? [] : [to];
  return paths.slice(Math.min(start, end), Math.max(start, end) + 1);
}

/** Finds the next row matching a typed prefix starting from `from`. */
export function findByName(rows: readonly Row[], from: string | undefined, prefix: string) {
  const entries = entryRows(rows);
  if (!entries.length) return undefined;
  const start = Math.max(
    0,
    entries.findIndex((row) => row.path === from),
  );
  const wanted = prefix.toLocaleLowerCase();
  const offset = prefix.length > 1 ? 0 : 1;
  for (let step = 0; step < entries.length; step++) {
    const row = entries[(start + offset + step) % entries.length];
    if (row && row.entry.name.toLocaleLowerCase().startsWith(wanted)) return row.path;
  }
  return undefined;
}
