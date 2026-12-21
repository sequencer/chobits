/**
 * Paths across POSIX (`/`), Windows (`C:\` / `\\server\share\`), and `chobits-file://` URIs.
 */
export function isWindows(path: string): boolean {
  return /^[A-Za-z]:[\\/]/.test(path) || /^\\\\[^\\]/.test(path);
}

/** Whether `path` is absolute. */
export function isAbsolute(path: string): boolean {
  return path.startsWith('/') || isWindows(path);
}

/** The separator `path` is written with. */
export function separator(path: string): string {
  return isWindows(path) ? '\\' : '/';
}

function separates(path: string, char: string | undefined): boolean {
  return char === '/' || (char === '\\' && isWindows(path));
}

function root(path: string): string {
  const drive = /^[A-Za-z]:[\\/]/.exec(path);
  if (drive) return drive[0];
  const share = /^\\\\[^\\/]+[\\/][^\\/]+/.exec(path);
  if (share) return `${share[0]}\\`;
  return path.startsWith('/') ? '/' : '';
}

function trimmed(path: string, top: string): string {
  let end = path.length;
  while (end > top.length && separates(path, path[end - 1])) end--;
  return path.slice(0, end);
}

function lastSeparator(path: string, top: string): number {
  for (let index = path.length - 1; index >= top.length; index--) {
    if (separates(path, path[index])) return index;
  }
  return -1;
}

/** `name` within the folder `path`; handles relative or absolute folders cleanly. */
export function join(path: string, name: string): string {
  if (!path) return name.replace(/^\/+/, '');
  const between = separator(path);
  const parts = between === '/' ? name : name.replaceAll('/', between);
  return separates(path, path.at(-1)) ? `${path}${parts}` : `${path}${between}${parts}`;
}

/** The parent folder of `path`. A root folder returns itself. */
export function parent(path: string): string {
  const top = root(path);
  const rest = trimmed(path, top);
  if (rest.length <= top.length) return top || '';
  const index = lastSeparator(rest, top);
  return index < 0 ? top : rest.slice(0, index);
}

/** Whether `path` is `folder`, or inside `folder`. */
export function within(path: string, folder: string): boolean {
  if (path === folder) return true;
  if (!folder) return Boolean(path);
  const top = root(folder);
  const base = trimmed(folder, top);
  return (
    path.length > base.length &&
    path.startsWith(base) &&
    (base.length === top.length || separates(path, path[base.length]))
  );
}

/**
 * Relative path of `path` within `folder`, separated by `/` (empty string for `folder` itself,
 * `undefined` if outside `folder`).
 */
export function relative(path: string, folder: string): string | undefined {
  if (!within(path, folder)) return undefined;
  if (!folder) return path.replace(/^\/+/, '').replaceAll('\\', '/');
  const rest = path.slice(trimmed(folder, root(folder)).length);
  const names = rest.replace(isWindows(path) ? /^[\\/]+/ : /^\/+/, '');
  return isWindows(path) ? names.replaceAll('\\', '/') : names;
}

/** Where `path` lands once `from` (itself or a parent folder) moves to `to`. */
export function movedTo(path: string, from: string, to: string): string {
  return within(path, from) ? to + path.slice(from.length) : path;
}

/** Whether `path` is a filesystem root folder. */
export function isRoot(path: string): boolean {
  return parent(path) === path;
}

/** The final filename or directory segment of `path`. */
export function basename(path: string): string {
  const top = root(path);
  const rest = trimmed(path, top);
  return rest.slice(Math.max(lastSeparator(rest, top), top.length - 1) + 1);
}

/** Breadcrumb chain for `path`. */
export function crumbs(path: string): { name: string; path: string }[] {
  const top = root(path);
  const between = separator(path);
  const names = path
    .slice(top.length)
    .split(between === '/' ? '/' : /[\\/]/)
    .filter(Boolean);
  if (!top) {
    return names.map((name, index) => ({
      name,
      path: names.slice(0, index + 1).join('/'),
    }));
  }
  return [
    { name: top, path: top },
    ...names.map((name, index) => ({
      name,
      path: top + names.slice(0, index + 1).join(between),
    })),
  ];
}

/** Human-readable byte size. */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let value = bytes;
  let unit = -1;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit] ?? 'KiB'}`;
}

/** Shiki grammar id inferred from filename or extension, matching meka-studio. */
const LANGUAGES: Record<string, string> = {
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  tsx: 'tsx',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  jsx: 'jsx',
  py: 'python',
  pyi: 'python',
  rs: 'rust',
  go: 'go',
  sv: 'system-verilog',
  svh: 'system-verilog',
  v: 'verilog',
  vh: 'verilog',
  sby: 'ini',
  c: 'c',
  h: 'c',
  cpp: 'cpp',
  cc: 'cpp',
  cxx: 'cpp',
  hpp: 'cpp',
  hh: 'cpp',
  cu: 'cuda-cpp',
  cuh: 'cuda-cpp',
  java: 'java',
  kt: 'kotlin',
  kts: 'kotlin',
  rb: 'ruby',
  php: 'php',
  cs: 'csharp',
  swift: 'swift',
  sh: 'bash',
  bash: 'bash',
  zsh: 'zsh',
  fish: 'fish',
  nix: 'nix',
  ps1: 'powershell',
  sql: 'sql',
  json: 'json',
  jsonc: 'jsonc',
  yaml: 'yaml',
  yml: 'yaml',
  toml: 'toml',
  ini: 'ini',
  conf: 'ini',
  cfg: 'ini',
  xml: 'xml',
  svg: 'xml',
  html: 'html',
  htm: 'html',
  css: 'css',
  scss: 'scss',
  less: 'less',
  md: 'markdown',
  markdown: 'markdown',
  mdx: 'mdx',
  diff: 'diff',
  patch: 'diff',
  tex: 'latex',
  lua: 'lua',
  r: 'r',
  txt: 'text',
  log: 'log',
};

/** Shiki grammar id for `name`, or undefined if plaintext / unknown. */
export function language(name: string): string | undefined {
  const file = basename(name).toLowerCase();
  if (file === 'dockerfile' || file.startsWith('dockerfile.')) return 'dockerfile';
  if (file === 'makefile' || file === 'gnumakefile') return 'makefile';
  if (file === 'flake.lock') return 'json';
  if (file === '.gitignore' || file === '.dockerignore') return 'ini';
  const dot = file.lastIndexOf('.');
  if (dot <= 0) return undefined;
  return LANGUAGES[file.slice(dot + 1)];
}

/** Splits optional `#L10` or `#L10-L20` fragment from a file link. */
export function parseFileLink(raw: string): { path: string; line?: number; endLine?: number } {
  const match = /^([^#]+?)(?:#L(\d+)(?:-L?(\d+))?)?$/i.exec(raw.trim());
  if (!match || !match[1]) return { path: raw.trim() };
  const line = match[2] ? Number.parseInt(match[2], 10) : undefined;
  const endLine = match[3] ? Number.parseInt(match[3], 10) : undefined;
  return {
    path: match[1],
    line: Number.isFinite(line) ? line : undefined,
    endLine: Number.isFinite(endLine) ? endLine : undefined,
  };
}
