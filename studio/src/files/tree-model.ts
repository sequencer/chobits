import { join } from './paths';

export interface Entry {
  name: string;
  kind: 'file' | 'folder' | 'symlink';
  size: number;
  hidden: boolean;
  modified?: string | null;
  target?: string | null;
}

export type Listed = { entries: readonly Entry[]; repo?: string | null | undefined } | { error: unknown } | undefined;
export interface Listings { get(folder: string): Listed; }

export type Row =
  | { kind: 'entry'; path: string; parent: string; entry: Entry; depth: number; folder: boolean; open: boolean; position: number; siblings: number }
  | { kind: 'loading'; parent: string; depth: number }
  | { kind: 'error'; parent: string; depth: number; error: unknown }
  | { kind: 'create'; parent: string; depth: number; folder: boolean };

export type EntryRow = Extract<Row, { kind: 'entry' }>;

export const isFolder = (entry: Entry): boolean => entry.kind === 'folder';
export const compareNames = (a: string, b: string): number => a.localeCompare(b, undefined, { sensitivity: 'base' }) || a.localeCompare(b);
export const entryRows = (rows: readonly Row[]): EntryRow[] => rows.filter((row): row is EntryRow => row.kind === 'entry');

export function sortEntries(entries: readonly Entry[], hidden: boolean): Entry[] {
  return entries
    .filter((entry) => hidden || !entry.hidden)
    .sort((a, b) => (isFolder(a) !== isFolder(b) ? (isFolder(a) ? -1 : 1) : compareNames(a.name, b.name)));
}

export function treeRows({
  root, listings, open, hidden, creating,
}: {
  root: string; listings: Listings; open: ReadonlySet<string>; hidden: boolean;
  creating?: { parent: string; folder: boolean } | undefined;
}): Row[] {
  const rows: Row[] = [];
  const add = (folder: string, depth: number) => {
    if (creating?.parent === folder) rows.push({ kind: 'create', parent: folder, depth, folder: creating.folder });
    const listed = listings.get(folder);
    if (!listed) return void rows.push({ kind: 'loading', parent: folder, depth });
    if ('error' in listed) return void rows.push({ kind: 'error', parent: folder, depth, error: listed.error });

    const entries = sortEntries(listed.entries, hidden);
    entries.forEach((entry, index) => {
      const path = join(folder, entry.name);
      const folderFlag = isFolder(entry);
      const isOpen = folderFlag && open.has(path);
      rows.push({ kind: 'entry', path, parent: folder, entry, depth, folder: folderFlag, open: isOpen, position: index + 1, siblings: entries.length });
      if (isOpen) add(path, depth + 1);
    });
  };
  add(root, 0);
  return rows;
}

export function shownFolders(root: string, listings: Listings, open: ReadonlySet<string>): string[] {
  const folders = [root];
  for (let i = 0; i < folders.length; i++) {
    const folder = folders[i];
    const listed = folder ? listings.get(folder) : undefined;
    if (!listed || 'error' in listed) continue;
    for (const entry of listed.entries) {
      const path = join(folder!, entry.name);
      if (isFolder(entry) && open.has(path)) folders.push(path);
    }
  }
  return folders;
}

export function rangeOf(rows: readonly Row[], from: string, to: string): string[] {
  const paths = entryRows(rows).map((r) => r.path);
  const start = paths.indexOf(from);
  const end = paths.indexOf(to);
  if (start < 0 || end < 0) return end < 0 ? [] : [to];
  return paths.slice(Math.min(start, end), Math.max(start, end) + 1);
}

export function findByName(rows: readonly Row[], from: string | undefined, prefix: string) {
  const entries = entryRows(rows);
  if (!entries.length) return undefined;
  const start = Math.max(0, entries.findIndex((r) => r.path === from));
  const wanted = prefix.toLocaleLowerCase();
  const offset = prefix.length > 1 ? 0 : 1;
  for (let step = 0; step < entries.length; step++) {
    const row = entries[(start + offset + step) % entries.length];
    if (row?.entry.name.toLocaleLowerCase().startsWith(wanted)) return row.path;
  }
  return undefined;
}
