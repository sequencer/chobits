import type { WorkspaceFile } from '../../types/models';

export interface WorkspaceTreeNode {
  type: 'dir' | 'file';
  name: string;
  path: string;
  depth: number;
  file?: WorkspaceFile;
  children?: WorkspaceTreeNode[];
}

const EXTENSION_LANGUAGE_MAP: Record<string, string> = {
  '.rs': 'rust', '.go': 'go', '.java': 'java', '.rb': 'ruby', '.sql': 'sql', '.c': 'c',
  '.ts': 'typescript', '.tsx': 'typescript', '.mts': 'typescript', '.cts': 'typescript',
  '.js': 'javascript', '.jsx': 'javascript', '.mjs': 'javascript', '.cjs': 'javascript',
  '.py': 'python', '.pyi': 'python', '.sv': 'systemverilog', '.v': 'systemverilog', '.svh': 'systemverilog', '.vh': 'systemverilog',
  '.json': 'json', '.jsonc': 'json', '.yaml': 'yaml', '.yml': 'yaml', '.md': 'markdown', '.markdown': 'markdown', '.mdx': 'markdown',
  '.toml': 'ini', '.ini': 'ini', '.cfg': 'ini', '.conf': 'ini', '.sh': 'shell', '.bash': 'shell', '.zsh': 'shell', '.nix': 'shell',
  '.html': 'html', '.htm': 'html', '.css': 'css', '.scss': 'scss', '.less': 'less', '.xml': 'xml', '.svg': 'xml',
  '.h': 'cpp', '.hpp': 'cpp', '.hh': 'cpp', '.cpp': 'cpp', '.cc': 'cpp', '.cxx': 'cpp', '.cu': 'cpp', '.cuh': 'cpp',
  '.diff': 'plaintext', '.patch': 'plaintext', '.txt': 'plaintext', '.log': 'plaintext',
};

export function normalizeWorkspacePath(raw: string): string {
  const next = raw.trim().replace(/\\/g, '/').replace(/^(?:\.\/|\/)+/, '').replace(/\/{2,}/g, '/').replace(/\/+$/, '');
  return next === '.' ? '' : next;
}

export function detectMonacoLanguage(path: string): string {
  const base = (normalizeWorkspacePath(path).split('/').pop() ?? '').toLowerCase();
  if (!base) return 'plaintext';
  if (base === 'dockerfile' || base.startsWith('dockerfile.')) return 'dockerfile';
  const dot = base.lastIndexOf('.');
  return dot > 0 ? (EXTENSION_LANGUAGE_MAP[base.slice(dot)] ?? 'plaintext') : 'plaintext';
}

interface DirBucket {
  name: string;
  path: string;
  dirs: Map<string, DirBucket>;
  files: Map<string, { name: string; path: string; file: WorkspaceFile }>;
}

function toSortedNodes(bucket: DirBucket, depth: number): WorkspaceTreeNode[] {
  return [
    ...[...bucket.dirs.values()].sort((a, b) => a.name.localeCompare(b.name)).map((d): WorkspaceTreeNode => ({
      type: 'dir', name: d.name, path: d.path, depth, children: toSortedNodes(d, depth + 1),
    })),
    ...[...bucket.files.values()].sort((a, b) => a.name.localeCompare(b.name)).map((f): WorkspaceTreeNode => ({
      type: 'file', name: f.name, path: f.path, depth, file: f.file,
    })),
  ];
}

export function buildWorkspaceTree(files: WorkspaceFile[]): WorkspaceTreeNode[] {
  const root: DirBucket = { name: '', path: '', dirs: new Map(), files: new Map() };
  for (const file of files) {
    const normalized = normalizeWorkspacePath(file.path);
    const parts = normalized ? normalized.split('/').filter(Boolean) : [];
    const fileName = parts.pop();
    if (!fileName) continue;
    let cur = root;
    let dirPath = '';
    for (const dirName of parts) {
      dirPath = dirPath ? `${dirPath}/${dirName}` : dirName;
      let child = cur.dirs.get(dirName);
      if (!child) cur.dirs.set(dirName, (child = { name: dirName, path: dirPath, dirs: new Map(), files: new Map() }));
      cur = child;
    }
    cur.files.set(fileName, { name: fileName, path: normalized, file });
  }
  return toSortedNodes(root, 0);
}

export function downloadTextFile(filename: string, content: string): void {
  downloadBlobFile(filename, new Blob([content], { type: 'text/plain;charset=utf-8' }));
}

export function downloadBlobFile(filename: string, blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export async function copyToClipboard(text: string): Promise<void> {
  try { await navigator.clipboard?.writeText(text); } catch { /* ignore clipboard rejection */ }
}
