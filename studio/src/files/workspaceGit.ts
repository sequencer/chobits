import type { WorkspaceFile, WorkspaceGitRepo } from '../types/models';
import type { GitChange, GitStatus } from './git';
import { join, relative } from './paths';
import type { Entry, Listed, Listings } from './tree-model';

const utf8Encoder = new TextEncoder();

export function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

/** Matches simple `.gitignore` rules or explicit repo `ignoredPaths`. */
export function isPathIgnored(relPath: string, repo: WorkspaceGitRepo | undefined): boolean {
  if (!repo) return false;
  const clean = relPath.replace(/^\/+/, '');
  for (const pattern of repo.ignoredPaths ?? []) {
    const norm = pattern.replace(/^\/+/, '');
    if (!norm) continue;
    if (norm.endsWith('/')) {
      if (clean.startsWith(norm) || `${clean}/` === norm) return true;
    } else if (norm.startsWith('*.')) {
      const ext = norm.slice(1);
      if (clean.endsWith(ext)) return true;
    } else if (clean === norm || clean.startsWith(`${norm}/`)) {
      return true;
    }
  }
  return false;
}

/**
 * Derives live Git status for a thread's virtual workspace root (`repoRoot = '/workspaces/' + slug`)
 * by comparing live editor/saved buffer contents against `repo.headFiles`.
 */
export function deriveWorkspaceGitStatus(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  repo: WorkspaceGitRepo | undefined,
): GitStatus {
  if (!repo) {
    return {
      repo: repoRoot,
      branch: 'main',
      commit: null,
      changes: [],
    };
  }

  const fileMap = new Map<string, WorkspaceFile>();
  for (const file of files) {
    fileMap.set(file.path, file);
  }

  const renamedTargets = new Set<string>(Object.values(repo.renamedFrom ?? {}));
  const stagedSet = new Set<string>(repo.stagedAdded ?? []);
  const changes: GitChange[] = [];

  for (const file of files) {
    const path = file.path;
    if (isPathIgnored(path, repo)) {
      changes.push({ path, kind: 'ignored' });
      continue;
    }

    const fromPath = repo.renamedFrom?.[path];
    if (fromPath && !fileMap.has(fromPath)) {
      changes.push({ path, kind: 'renamed', from: fromPath });
      continue;
    }

    const headText = repo.headFiles[path];
    if (headText !== undefined) {
      if (file.content !== headText) {
        changes.push({ path, kind: 'modified' });
      }
      continue;
    }

    changes.push({ path, kind: stagedSet.has(path) ? 'added' : 'untracked' });
  }

  for (const headPath of Object.keys(repo.headFiles)) {
    if (fileMap.has(headPath) || renamedTargets.has(headPath)) continue;
    if (!isPathIgnored(headPath, repo)) {
      changes.push({ path: headPath, kind: 'deleted' });
    }
  }

  return {
    repo: repoRoot,
    branch: repo.branch,
    commit: repo.commit,
    upstream: repo.upstream ?? null,
    ahead: repo.ahead ?? 0,
    behind: repo.behind ?? 0,
    changes,
  };
}

/** Builds a hierarchical `Listings` view compatible with `meka-studio` `treeRows`. */
export function buildWorkspaceListings(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  extraFolders: readonly string[],
): Listings {
  const dirs = new Map<string, Map<string, Entry>>();

  const ensureDir = (absDir: string): Map<string, Entry> => {
    let map = dirs.get(absDir);
    if (!map) {
      map = new Map<string, Entry>();
      dirs.set(absDir, map);
    }
    return map;
  };

  ensureDir(repoRoot);

  const registerFolderChain = (relSegments: string[]) => {
    let cursorAbs = repoRoot;
    for (const seg of relSegments) {
      if (!seg) continue;
      const parentMap = ensureDir(cursorAbs);
      const nextAbs = join(cursorAbs, seg);
      if (!parentMap.has(seg)) {
        parentMap.set(seg, {
          name: seg,
          kind: 'folder',
          size: 0,
          hidden: seg.startsWith('.'),
        });
      }
      ensureDir(nextAbs);
      cursorAbs = nextAbs;
    }
  };

  for (const folderRel of extraFolders) {
    const clean = folderRel.replace(/^\/+|\/+$/g, '');
    if (!clean) continue;
    registerFolderChain(clean.split('/').filter(Boolean));
  }

  for (const file of files) {
    const clean = file.path.replace(/^\/+|\/+$/g, '');
    if (!clean) continue;
    const segments = clean.split('/').filter(Boolean);
    if (segments.length === 0) continue;
    const folderSegments = segments.slice(0, -1);
    const fileName = segments[segments.length - 1];
    if (!fileName) continue;

    registerFolderChain(folderSegments);
    const parentAbs =
      folderSegments.length > 0 ? join(repoRoot, folderSegments.join('/')) : repoRoot;
    const parentMap = ensureDir(parentAbs);
    parentMap.set(fileName, {
      name: fileName,
      kind: 'file',
      size: utf8ByteLength(file.content),
      hidden: fileName.startsWith('.'),
      modified: null,
    });
  }

  return {
    get(folder: string): Listed {
      const normalized = folder === '/' ? repoRoot : folder.replace(/\/+$/, '') || '/';
      const map = dirs.get(normalized);
      if (!map) {
        if (relative(normalized, repoRoot) !== undefined) {
          return { entries: [], repo: repoRoot };
        }
        return { error: new Error(`Unknown folder: ${folder}`) };
      }
      return {
        entries: Array.from(map.values()),
        repo: repoRoot,
      };
    },
  };
}

/** Fast LCS-free line delta counter for file-list badges. */
export function estimateLineCounts(
  original: string | undefined,
  modified: string | undefined,
): { added: number; removed: number } {
  const origLines = original === undefined ? [] : original.split('\n');
  const modLines = modified === undefined ? [] : modified.split('\n');
  if (original === undefined) return { added: modLines.length, removed: 0 };
  if (modified === undefined) return { added: 0, removed: origLines.length };

  let prefix = 0;
  while (
    prefix < origLines.length &&
    prefix < modLines.length &&
    origLines[prefix] === modLines[prefix]
  ) {
    prefix++;
  }

  let origSuffix = origLines.length - 1;
  let modSuffix = modLines.length - 1;
  while (
    origSuffix >= prefix &&
    modSuffix >= prefix &&
    origLines[origSuffix] === modLines[modSuffix]
  ) {
    origSuffix--;
    modSuffix--;
  }

  return {
    removed: Math.max(0, origSuffix - prefix + 1),
    added: Math.max(0, modSuffix - prefix + 1),
  };
}
