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
  '.rs': 'rust',
  '.ts': 'typescript',
  '.tsx': 'typescript',
  '.mts': 'typescript',
  '.cts': 'typescript',
  '.js': 'javascript',
  '.jsx': 'javascript',
  '.mjs': 'javascript',
  '.cjs': 'javascript',
  '.py': 'python',
  '.pyi': 'python',
  '.sv': 'systemverilog',
  '.v': 'systemverilog',
  '.svh': 'systemverilog',
  '.vh': 'systemverilog',
  '.json': 'json',
  '.jsonc': 'json',
  '.md': 'markdown',
  '.markdown': 'markdown',
  '.mdx': 'markdown',
  '.yaml': 'yaml',
  '.yml': 'yaml',
  '.toml': 'ini',
  '.ini': 'ini',
  '.cfg': 'ini',
  '.conf': 'ini',
  '.diff': 'plaintext',
  '.patch': 'plaintext',
  '.sh': 'shell',
  '.bash': 'shell',
  '.zsh': 'shell',
  '.nix': 'shell',
  '.sql': 'sql',
  '.html': 'html',
  '.htm': 'html',
  '.css': 'css',
  '.scss': 'scss',
  '.less': 'less',
  '.xml': 'xml',
  '.svg': 'xml',
  '.c': 'c',
  '.h': 'cpp',
  '.hpp': 'cpp',
  '.hh': 'cpp',
  '.cpp': 'cpp',
  '.cc': 'cpp',
  '.cxx': 'cpp',
  '.cu': 'cpp',
  '.cuh': 'cpp',
  '.go': 'go',
  '.java': 'java',
  '.rb': 'ruby',
  '.txt': 'plaintext',
  '.log': 'plaintext',
};

/** Normalize a workspace path by stripping `chobits-file://`, leading `./` or `/`, and redundant slashes. */
export function normalizeWorkspacePath(raw: string): string {
  let next = raw.trim().replace(/\\/g, '/');
  if (next.toLowerCase().startsWith('chobits-file://')) {
    next = next.slice('chobits-file://'.length);
  }
  while (next.startsWith('./') || next.startsWith('/')) {
    if (next.startsWith('./')) {
      next = next.slice(2);
    } else {
      next = next.slice(1);
    }
  }
  next = next.replace(/\/{2,}/g, '/').replace(/\/+$/, '');
  if (next === '.') {
    return '';
  }
  return next;
}

/** Detect the Monaco language identifier for a workspace file path. */
export function detectMonacoLanguage(path: string): string {
  const normalized = normalizeWorkspacePath(path);
  const segments = normalized.split('/');
  const basename = (segments[segments.length - 1] ?? '').toLowerCase();
  if (!basename) {
    return 'plaintext';
  }
  if (basename === 'dockerfile' || basename.startsWith('dockerfile.')) {
    return 'dockerfile';
  }
  const dotIdx = basename.lastIndexOf('.');
  if (dotIdx <= 0) {
    return 'plaintext';
  }
  const ext = basename.slice(dotIdx);
  return EXTENSION_LANGUAGE_MAP[ext] ?? 'plaintext';
}

interface MutableDirBucket {
  name: string;
  path: string;
  dirs: Map<string, MutableDirBucket>;
  files: Map<string, { name: string; path: string; file: WorkspaceFile }>;
}

function toSortedTreeNodes(bucket: MutableDirBucket, depth: number): WorkspaceTreeNode[] {
  const dirNodes: WorkspaceTreeNode[] = Array.from(bucket.dirs.values())
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((dir) => ({
      type: 'dir',
      name: dir.name,
      path: dir.path,
      depth,
      children: toSortedTreeNodes(dir, depth + 1),
    }));

  const fileNodes: WorkspaceTreeNode[] = Array.from(bucket.files.values())
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((entry) => ({
      type: 'file',
      name: entry.name,
      path: entry.path,
      depth,
      file: entry.file,
    }));

  return [...dirNodes, ...fileNodes];
}

/** Build a hierarchical workspace tree with directories sorted before files alphabetically. */
export function buildWorkspaceTree(files: WorkspaceFile[]): WorkspaceTreeNode[] {
  const root: MutableDirBucket = {
    name: '',
    path: '',
    dirs: new Map(),
    files: new Map(),
  };

  for (const file of files) {
    const normalized = normalizeWorkspacePath(file.path);
    if (!normalized) {
      continue;
    }
    const parts = normalized.split('/').filter(Boolean);
    if (parts.length === 0) {
      continue;
    }

    let current = root;
    for (let i = 0; i < parts.length - 1; i += 1) {
      const dirName = parts[i];
      if (!dirName) {
        continue;
      }
      const dirPath = parts.slice(0, i + 1).join('/');
      let childDir = current.dirs.get(dirName);
      if (!childDir) {
        childDir = {
          name: dirName,
          path: dirPath,
          dirs: new Map(),
          files: new Map(),
        };
        current.dirs.set(dirName, childDir);
      }
      current = childDir;
    }

    const fileName = parts[parts.length - 1];
    if (!fileName) {
      continue;
    }
    current.files.set(fileName, {
      name: fileName,
      path: normalized,
      file,
    });
  }

  return toSortedTreeNodes(root, 0);
}
