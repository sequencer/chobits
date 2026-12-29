/** Paths across POSIX (`/`), Windows (`C:\` / `\\server\share\`), and workspace-relative paths. */
export const isWindows = (p: string): boolean => /^[A-Za-z]:[\\/]/.test(p) || /^\\\\[^\\]/.test(p);
export const isAbsolute = (p: string): boolean => p.startsWith('/') || isWindows(p);
export const separator = (p: string): string => (isWindows(p) ? '\\' : '/');
const separates = (p: string, ch: string | undefined): boolean => ch === '/' || (ch === '\\' && isWindows(p));

function root(p: string): string {
  const drive = /^[A-Za-z]:[\\/]/.exec(p);
  if (drive) return drive[0];
  const share = /^\\\\[^\\/]+[\\/][^\\/]+/.exec(p);
  return share ? `${share[0]}\\` : p.startsWith('/') ? '/' : '';
}

function trimmed(p: string, top: string): string {
  let end = p.length;
  while (end > top.length && separates(p, p[end - 1])) end--;
  return p.slice(0, end);
}

function lastSep(p: string, top: string): number {
  for (let i = p.length - 1; i >= top.length; i--) if (separates(p, p[i])) return i;
  return -1;
}

export function join(p: string, name: string): string {
  if (!p) return name.replace(/^\/+/, '');
  const sep = separator(p);
  const parts = sep === '/' ? name : name.replaceAll('/', sep);
  return separates(p, p.at(-1)) ? `${p}${parts}` : `${p}${sep}${parts}`;
}

export function parent(p: string): string {
  const top = root(p);
  const rest = trimmed(p, top);
  if (rest.length <= top.length) return top || '';
  const idx = lastSep(rest, top);
  return idx < 0 ? top : rest.slice(0, idx);
}

export function within(p: string, folder: string): boolean {
  if (p === folder) return true;
  if (!folder) return Boolean(p);
  const top = root(folder);
  const base = trimmed(folder, top);
  return p.length > base.length && p.startsWith(base) && (base.length === top.length || separates(p, p[base.length]));
}

export function relative(p: string, folder: string): string | undefined {
  if (!within(p, folder)) return undefined;
  if (!folder) return p.replace(/^\/+/, '').replaceAll('\\', '/');
  const win = isWindows(p);
  const names = p.slice(trimmed(folder, root(folder)).length).replace(win ? /^[\\/]+/ : /^\/+/, '');
  return win ? names.replaceAll('\\', '/') : names;
}

export const movedTo = (p: string, from: string, to: string): string => (within(p, from) ? to + p.slice(from.length) : p);
export const isRoot = (p: string): boolean => parent(p) === p;

export function basename(p: string): string {
  const top = root(p);
  const rest = trimmed(p, top);
  return rest.slice(Math.max(lastSep(rest, top), top.length - 1) + 1);
}

export function crumbs(p: string): { name: string; path: string }[] {
  const top = root(p);
  const sep = separator(p);
  const names = p.slice(top.length).split(sep === '/' ? '/' : /[\\/]/).filter(Boolean);
  const rest = names.map((name, i) => ({ name, path: (top || '') + names.slice(0, i + 1).join(top ? sep : '/') }));
  return top ? [{ name: top, path: top }, ...rest] : rest;
}

const SIZE_UNITS = ['KiB', 'MiB', 'GiB', 'TiB'];
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  let value = bytes;
  let unit = -1;
  while (value >= 1024 && unit < SIZE_UNITS.length - 1) { value /= 1024; unit++; }
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${SIZE_UNITS[unit] ?? 'KiB'}`;
}

const LANGUAGES: Record<string, string> = {
  ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'tsx', js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'jsx',
  py: 'python', pyi: 'python', rs: 'rust', go: 'go', sv: 'system-verilog', svh: 'system-verilog', v: 'verilog', vh: 'verilog',
  c: 'c', h: 'c', cpp: 'cpp', cc: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp', cu: 'cuda-cpp', cuh: 'cuda-cpp',
  java: 'java', kt: 'kotlin', kts: 'kotlin', rb: 'ruby', php: 'php', cs: 'csharp', swift: 'swift',
  sh: 'bash', bash: 'bash', zsh: 'zsh', fish: 'fish', nix: 'nix', ps1: 'powershell', sql: 'sql',
  json: 'json', jsonc: 'jsonc', yaml: 'yaml', yml: 'yaml', toml: 'toml', sby: 'ini', ini: 'ini', conf: 'ini', cfg: 'ini',
  xml: 'xml', svg: 'xml', html: 'html', htm: 'html', css: 'css', scss: 'scss', less: 'less',
  md: 'markdown', markdown: 'markdown', mdx: 'mdx', diff: 'diff', patch: 'diff', tex: 'latex', lua: 'lua', r: 'r', txt: 'text', log: 'log',
};

export function language(name: string): string | undefined {
  const file = basename(name).toLowerCase();
  if (file === 'dockerfile' || file.startsWith('dockerfile.')) return 'dockerfile';
  if (file === 'makefile' || file === 'gnumakefile') return 'makefile';
  if (file === 'flake.lock') return 'json';
  if (file === '.gitignore' || file === '.dockerignore') return 'ini';
  const dot = file.lastIndexOf('.');
  return dot > 0 ? LANGUAGES[file.slice(dot + 1)] : undefined;
}

export function parseFileLink(raw: string): { path: string; line?: number; endLine?: number } {
  const m = /^([^#]+?)(?:#L(\d+)(?:-L?(\d+))?)?$/i.exec(raw.trim());
  if (!m?.[1]) return { path: raw.trim() };
  const line = m[2] ? Number.parseInt(m[2], 10) : undefined;
  const endLine = m[3] ? Number.parseInt(m[3], 10) : undefined;
  return { path: m[1], line: Number.isFinite(line) ? line : undefined, endLine: Number.isFinite(endLine) ? endLine : undefined };
}
