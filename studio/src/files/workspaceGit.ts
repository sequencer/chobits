import type { WorkspaceFile, WorkspaceGitRepo } from '../types/models';
import type { GitChange, GitStatus } from './git';
import { join, relative } from './paths';
import type { Entry, Listed, Listings } from './tree-model';

const utf8Encoder = new TextEncoder();
export const utf8ByteLength = (text: string): number => utf8Encoder.encode(text).length;

export function isPathIgnored(relPath: string, repo: WorkspaceGitRepo | undefined): boolean {
  if (!repo?.ignoredPaths?.length) return false;
  const clean = relPath.replace(/^\/+/, '');
  for (const pattern of repo.ignoredPaths) {
    const norm = pattern.replace(/^\/+/, '');
    if (!norm) continue;
    if (norm.endsWith('/') ? (clean.startsWith(norm) || `${clean}/` === norm)
      : norm.startsWith('*.') ? clean.endsWith(norm.slice(1))
      : (clean === norm || clean.startsWith(`${norm}/`))) return true;
  }
  return false;
}

export function deriveWorkspaceGitStatus(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  repo: WorkspaceGitRepo | undefined,
): GitStatus {
  if (!repo) return { repo: repoRoot, branch: 'main', commit: null, changes: [] };

  const fileMap = new Map(files.map((f) => [f.path, f]));
  const renamedTargets = new Set(Object.values(repo.renamedFrom ?? {}));
  const stagedSet = new Set(repo.stagedAdded ?? []);
  const changes: GitChange[] = [];

  for (const { path, content } of files) {
    if (isPathIgnored(path, repo)) { changes.push({ path, kind: 'ignored' }); continue; }
    const from = repo.renamedFrom?.[path];
    if (from && !fileMap.has(from)) { changes.push({ path, kind: 'renamed', from }); continue; }
    const headText = repo.headFiles[path];
    if (headText !== undefined) {
      if (content !== headText) changes.push({ path, kind: 'modified' });
    } else {
      changes.push({ path, kind: stagedSet.has(path) ? 'added' : 'untracked' });
    }
  }
  for (const headPath of Object.keys(repo.headFiles)) {
    if (!fileMap.has(headPath) && !renamedTargets.has(headPath) && !isPathIgnored(headPath, repo)) {
      changes.push({ path: headPath, kind: 'deleted' });
    }
  }
  return {
    repo: repoRoot, branch: repo.branch, commit: repo.commit,
    upstream: repo.upstream ?? null, ahead: repo.ahead ?? 0, behind: repo.behind ?? 0, changes,
  };
}

export function buildWorkspaceListings(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  extraFolders: readonly string[],
): Listings {
  const dirs = new Map<string, Map<string, Entry>>();
  const ensureDir = (abs: string) => dirs.get(abs) ?? (dirs.set(abs, new Map()), dirs.get(abs)!);
  ensureDir(repoRoot);

  const registerChain = (segments: string[]) => {
    let cursor = repoRoot;
    for (const seg of segments) {
      if (!seg) continue;
      const map = ensureDir(cursor);
      if (!map.has(seg)) map.set(seg, { name: seg, kind: 'folder', size: 0, hidden: seg.startsWith('.') });
      cursor = join(cursor, seg);
      ensureDir(cursor);
    }
    return cursor;
  };

  for (const rel of extraFolders) {
    const clean = rel.replace(/^\/+|\/+$/g, '');
    if (clean) registerChain(clean.split('/').filter(Boolean));
  }
  for (const file of files) {
    const segments = file.path.replace(/^\/+|\/+$/g, '').split('/').filter(Boolean);
    const fileName = segments.pop();
    if (!fileName) continue;
    ensureDir(registerChain(segments)).set(fileName, {
      name: fileName, kind: 'file', size: utf8ByteLength(file.content), hidden: fileName.startsWith('.'), modified: null,
    });
  }

  return {
    get(folder: string): Listed {
      const norm = folder === '/' ? repoRoot : folder.replace(/\/+$/, '') || '/';
      const map = dirs.get(norm);
      if (map) return { entries: Array.from(map.values()), repo: repoRoot };
      return relative(norm, repoRoot) !== undefined ? { entries: [], repo: repoRoot } : { error: new Error(`Unknown folder: ${folder}`) };
    },
  };
}

export function estimateLineCounts(
  original: string | undefined,
  modified: string | undefined,
): { added: number; removed: number } {
  const origLines = original === undefined ? [] : original.split('\n');
  const modLines = modified === undefined ? [] : modified.split('\n');
  if (original === undefined) return { added: modLines.length, removed: 0 };
  if (modified === undefined) return { added: 0, removed: origLines.length };

  let prefix = 0;
  while (prefix < origLines.length && prefix < modLines.length && origLines[prefix] === modLines[prefix]) prefix++;
  let origEnd = origLines.length - 1;
  let modEnd = modLines.length - 1;
  while (origEnd >= prefix && modEnd >= prefix && origLines[origEnd] === modLines[modEnd]) { origEnd--; modEnd--; }
  return { removed: Math.max(0, origEnd - prefix + 1), added: Math.max(0, modEnd - prefix + 1) };
}
