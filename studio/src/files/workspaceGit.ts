import type { WorkspaceFile, WorkspaceGitLineStats, WorkspaceGitRepo, WorkspaceGitRepoEntry } from '../types/models';
import { gitMarks, type ChangeKind, type GitChange, type GitMark, type GitMarks, type GitStatus } from './git';
import { join, relative, within } from './paths';
import type { Entry, Listed, Listings } from './tree-model';

const utf8Encoder = new TextEncoder();
export const utf8ByteLength = (text: string): number => utf8Encoder.encode(text).length;

export interface DerivedWorkspaceGitRepo {
  root: string; // "" for workspace root, or relative path e.g. "services/api"
  absRoot: string; // join(repoRoot, root)
  entry: WorkspaceGitRepoEntry;
  status: GitStatus;
  marks: GitMarks;
}

export interface WorkspaceGitModel {
  hasGitRepos: boolean;
  repos: DerivedWorkspaceGitRepo[];
  marks: GitMarks;
  findRepoForPath: (absOrRelPath: string) => DerivedWorkspaceGitRepo | undefined;
  getHeadText: (relPath: string) => string | undefined;
  isPathDeleted: (relPath: string, hasWorkspaceFile: boolean) => boolean;
  getLineStats: (repo: DerivedWorkspaceGitRepo, relInRepo: string, headText: string | undefined, content: string | undefined) => WorkspaceGitLineStats;
}

export function isPathIgnored(relPath: string, repo: Pick<WorkspaceGitRepo, 'ignoredPaths'> | undefined): boolean {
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

function normalizeGitEntries(repo: WorkspaceGitRepo | undefined): WorkspaceGitRepoEntry[] {
  if (!repo) return [];
  if (Array.isArray(repo.repos) && repo.repos.length > 0) {
    return repo.repos;
  }
  if (!repo.isGitRepo) return [];
  return [{
    root: '',
    branch: repo.branch,
    commit: repo.commit,
    upstream: repo.upstream,
    ahead: repo.ahead,
    behind: repo.behind,
    headFiles: repo.headFiles,
    renamedFrom: repo.renamedFrom,
    statusByPath: repo.statusByPath,
    lineStatsByPath: repo.lineStatsByPath,
    ignoredPaths: repo.ignoredPaths,
    stagedAdded: repo.stagedAdded,
  }];
}

function deriveSingleRepoStatus(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  entry: WorkspaceGitRepoEntry,
): DerivedWorkspaceGitRepo {
  const cleanRoot = entry.root.replace(/^\/+|\/+$/g, '');
  const absRoot = cleanRoot ? join(repoRoot, cleanRoot) : repoRoot;
  const prefix = cleanRoot ? `${cleanRoot}/` : '';

  const scopedFiles = new Map<string, WorkspaceFile>();
  for (const f of files) {
    const norm = f.path.replace(/^\/+/, '');
    if (!prefix) {
      scopedFiles.set(norm, f);
    } else if (norm.startsWith(prefix)) {
      scopedFiles.set(norm.slice(prefix.length), f);
    }
  }

  const renamedTargets = new Set(Object.values(entry.renamedFrom ?? {}));
  const stagedSet = new Set(entry.stagedAdded ?? []);
  const seen = new Set<string>();
  const changes: GitChange[] = [];

  const pushChange = (relPath: string, kind: ChangeKind, from?: string) => {
    if (!relPath || seen.has(relPath)) return;
    seen.add(relPath);
    changes.push(from ? { path: relPath, kind, from } : { path: relPath, kind });
  };

  if (entry.statusByPath) {
    for (const [relPath, rawKind] of Object.entries(entry.statusByPath)) {
      const kind = (['modified', 'added', 'deleted', 'renamed', 'untracked', 'conflicted', 'ignored'].includes(rawKind)
        ? rawKind
        : 'modified') as ChangeKind;
      pushChange(relPath, kind, entry.renamedFrom?.[relPath]);
    }
  }

  for (const [relPath, file] of scopedFiles) {
    if (seen.has(relPath)) continue;
    if (isPathIgnored(relPath, entry)) { pushChange(relPath, 'ignored'); continue; }
    const from = entry.renamedFrom?.[relPath];
    if (from && !scopedFiles.has(from)) { pushChange(relPath, 'renamed', from); continue; }
    const headText = entry.headFiles[relPath];
    if (headText !== undefined) {
      if (file.contentLoaded === true && file.content !== headText) pushChange(relPath, 'modified');
    } else if (!entry.statusByPath) {
      pushChange(relPath, stagedSet.has(relPath) ? 'added' : 'untracked');
    }
  }

  if (!entry.statusByPath) {
    for (const headPath of Object.keys(entry.headFiles)) {
      if (!seen.has(headPath) && !scopedFiles.has(headPath) && !renamedTargets.has(headPath) && !isPathIgnored(headPath, entry)) {
        pushChange(headPath, 'deleted');
      }
    }
  }

  const status: GitStatus = {
    repo: absRoot,
    branch: entry.branch || null,
    commit: entry.commit || null,
    upstream: entry.upstream ?? null,
    ahead: entry.ahead ?? 0,
    behind: entry.behind ?? 0,
    too_many: entry.tooMany,
    changes,
  };

  return {
    root: cleanRoot,
    absRoot,
    entry,
    status,
    marks: gitMarks(status),
  };
}

const EMPTY_MARKS: GitMarks = {
  get: () => undefined,
  change: () => undefined,
};

export function deriveWorkspaceGitRepos(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  repo: WorkspaceGitRepo | undefined,
): WorkspaceGitModel {
  const entries = normalizeGitEntries(repo);
  if (entries.length === 0) {
    return {
      hasGitRepos: false,
      repos: [],
      marks: EMPTY_MARKS,
      findRepoForPath: () => undefined,
      getHeadText: () => undefined,
      isPathDeleted: () => false,
      getLineStats: (_r, _rel, orig, mod) => estimateLineCounts(orig, mod),
    };
  }

  // Sort deepest root first for accurate enclosing-repo lookup.
  const derived = entries.map((e) => deriveSingleRepoStatus(repoRoot, files, e));
  const byDepth = [...derived].sort((a, b) => b.absRoot.length - a.absRoot.length);

  const findRepoForAbsPath = (absPath: string): DerivedWorkspaceGitRepo | undefined =>
    byDepth.find((r) => absPath === r.absRoot || within(absPath, r.absRoot));

  const findRepoForPath = (absOrRelPath: string): DerivedWorkspaceGitRepo | undefined => {
    const abs = absOrRelPath.startsWith('/') ? absOrRelPath : join(repoRoot, absOrRelPath.replace(/^\/+/, ''));
    return findRepoForAbsPath(abs);
  };

  const marks: GitMarks = {
    get(path: string, isFolder: boolean): GitMark | undefined {
      const target = findRepoForAbsPath(path);
      return target ? target.marks.get(path, isFolder) : undefined;
    },
    change(path: string) {
      const target = findRepoForAbsPath(path);
      return target ? target.marks.change(path) : undefined;
    },
  };

  const getHeadText = (relPath: string): string | undefined => {
    const clean = relPath.replace(/^\/+/, '');
    const r = findRepoForPath(clean);
    if (!r) return undefined;
    const inner = r.root ? clean.slice(r.root.length + 1) : clean;
    const orig = r.entry.renamedFrom?.[inner];
    return r.entry.headFiles[inner] ?? (orig ? r.entry.headFiles[orig] : undefined);
  };

  const isPathDeleted = (relPath: string, hasWorkspaceFile: boolean): boolean => {
    if (hasWorkspaceFile) return false;
    const clean = relPath.replace(/^\/+/, '');
    const r = findRepoForPath(clean);
    if (!r) return false;
    if (r.entry.statusByPath !== undefined) {
      return r.marks.change(join(repoRoot, clean))?.kind === 'deleted';
    }
    return getHeadText(clean) !== undefined;
  };

  const getLineStats = (
    r: DerivedWorkspaceGitRepo,
    relInRepo: string,
    headText: string | undefined,
    content: string | undefined,
  ): WorkspaceGitLineStats => {
    const serverStats = r.entry.lineStatsByPath?.[relInRepo];
    if (serverStats) return serverStats;
    return estimateLineCounts(headText, content);
  };

  return {
    hasGitRepos: true,
    repos: derived,
    marks,
    findRepoForPath,
    getHeadText,
    isPathDeleted,
    getLineStats,
  };
}

export function deriveWorkspaceGitStatus(
  repoRoot: string,
  files: readonly WorkspaceFile[],
  repo: WorkspaceGitRepo | undefined,
): GitStatus {
  const model = deriveWorkspaceGitRepos(repoRoot, files, repo);
  const rootRepo = model.repos.find((r) => r.root === '');
  if (rootRepo) return rootRepo.status;
  return { repo: repoRoot, branch: null, commit: null, changes: [] };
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
      name: fileName, kind: 'file', size: file.sizeBytes ?? utf8ByteLength(file.content), hidden: fileName.startsWith('.'), modified: null,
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
