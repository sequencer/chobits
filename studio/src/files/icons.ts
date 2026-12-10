import manifest from './file-icons.json';

/**
 * File and folder icons from Material Icon Theme, matching VS Code: by exact filename first,
 * then longest compound extension (e.g. `.test.ts` before `.ts`), and for folders by name and
 * open/closed state.
 */
const urls = new Map(
  Object.entries(
    import.meta.glob<string>('../../node_modules/material-icon-theme/icons/*.svg', {
      query: '?url&no-inline',
      import: 'default',
      eager: true,
    }),
  ).map(([path, url]) => [path.slice(path.lastIndexOf('/') + 1, -'.svg'.length), url]),
);

function byName(grouped: Record<string, string[]>) {
  const names = new Map<string, string>();
  for (const [icon, list] of Object.entries(grouped)) {
    for (const name of list) {
      names.set(name, icon);
    }
  }
  return names;
}

const fileNames = byName(manifest.files);
const extensions = byName(manifest.extensions);
const folderNames = byName(manifest.folders);
const opened = new Map(Object.entries(manifest.opened as Record<string, string>));
const light = new Set(manifest.light);

/** Material Icon Theme icon name for file `name`. */
export function fileIconName(name: string): string {
  const lower = name.toLowerCase();
  const named = fileNames.get(lower);
  if (named) return named;
  for (let dot = lower.indexOf('.'); dot >= 0; dot = lower.indexOf('.', dot + 1)) {
    const icon = extensions.get(lower.slice(dot + 1));
    if (icon) return icon;
  }
  return manifest.file;
}

/** Material Icon Theme icon name for folder `name`. */
export function folderIconName(name: string, open: boolean, root = false): string {
  if (root) return open ? `${manifest.root}-open` : manifest.root;
  const lower = name.toLowerCase();
  const icon = folderNames.get(lower);
  if (!icon) return open ? `${manifest.folder}-open` : manifest.folder;
  return open ? (opened.get(lower) ?? `${icon}-open`) : icon;
}

/** Asset URL for Material icon `icon`, preferring `_light` variants on light theme when present. */
export function iconUrl(icon: string, dark: boolean): string {
  const shown = !dark && light.has(icon) ? `${icon}_light` : icon;
  return urls.get(shown) ?? urls.get(icon) ?? urls.get(manifest.file) ?? '';
}
