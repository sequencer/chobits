import type { Locale } from '../i18n/common';
import { relative } from './paths';

export type ChangeKind =
  | 'modified'
  | 'added'
  | 'deleted'
  | 'renamed'
  | 'untracked'
  | 'conflicted'
  | 'ignored';

export interface GitChange {
  /** Workspace-relative path (with trailing `/` if it stands for an entire folder). */
  path: string;
  kind: ChangeKind;
  /** Previous workspace-relative path when `kind === 'renamed'`. */
  from?: string;
}

export interface GitStatus {
  /** Absolute workspace repository root path (e.g. `/workspaces/th-42`). */
  repo: string;
  branch?: string | null;
  commit?: string | null;
  upstream?: string | null;
  ahead?: number | null;
  behind?: number | null;
  too_many?: boolean;
  changes: GitChange[];
}

/** What git says of an entry: its change kind, and whether it is the entry's own or held inside. */
export interface GitMark {
  kind: ChangeKind;
  /** True for the entry's own status; false when a folder holds changes underneath it. */
  own: boolean;
}

/** Where a folder holds changes of several kinds, the most urgent wins. */
const RANK: Record<ChangeKind, number> = {
  conflicted: 5,
  modified: 4,
  deleted: 3,
  renamed: 2,
  added: 1,
  untracked: 1,
  ignored: 0,
};

/** Stronger mark among two candidates. */
export function stronger(a: GitMark | undefined, b: GitMark | undefined): GitMark | undefined {
  if (!a) return b;
  if (!b) return a;
  if (RANK[a.kind] !== RANK[b.kind]) return RANK[a.kind] > RANK[b.kind] ? a : b;
  return a.own ? a : b;
}

export interface GitMarks {
  /** Mark for `path` (directory when `folder === true`). */
  get(path: string, folder: boolean): GitMark | undefined;
  /** Change details for a non-ignored file `path`. */
  change(path: string): { kind: ChangeKind; from: string | undefined } | undefined;
}

const NONE: GitMarks = {
  get: () => undefined,
  change: () => undefined,
};

const made = new WeakMap<GitStatus, GitMarks>();

/** Computes & caches tree mark lookup from `status`. */
export function gitMarks(status: GitStatus | undefined): GitMarks {
  if (!status) return NONE;
  const cached = made.get(status);
  if (cached) return cached;

  const files = new Map<string, ChangeKind>();
  const whole = new Map<string, ChangeKind>();
  const holding = new Map<string, ChangeKind>();
  const renamed = new Map<string, string>();

  const keep = (map: Map<string, ChangeKind>, path: string, kind: ChangeKind) => {
    const old = map.get(path);
    if (old === undefined || RANK[kind] > RANK[old]) map.set(path, kind);
  };

  const above = (path: string, kind: ChangeKind) => {
    if (kind === 'ignored') return;
    for (let end = path.lastIndexOf('/'); end > 0; end = path.lastIndexOf('/', end - 1)) {
      keep(holding, path.slice(0, end), kind);
    }
    keep(holding, '', kind);
  };

  for (const change of status.changes) {
    if (change.path.endsWith('/')) {
      const folder = change.path.slice(0, -1);
      keep(whole, folder, change.kind);
      above(folder, change.kind);
    } else {
      keep(files, change.path, change.kind);
      above(change.path, change.kind);
    }
    if (change.from) {
      above(change.from, 'deleted');
      renamed.set(change.path, change.from);
    }
  }

  const get = (path: string, folder: boolean): GitMark | undefined => {
    const at = relative(path, status.repo);
    if (at === undefined) return undefined;
    for (let end = at.length; end > 0; end = at.lastIndexOf('/', end - 1)) {
      const kind = whole.get(at.slice(0, end));
      if (kind) return { kind, own: true };
    }
    const own = files.get(at);
    const held = folder ? holding.get(at) : undefined;
    return stronger(
      own ? { kind: own, own: true } : undefined,
      held === undefined ? undefined : { kind: held, own: false },
    );
  };

  const marks: GitMarks = {
    get,
    change(path) {
      const kind = get(path, false)?.kind;
      if (kind === undefined || kind === 'ignored') return undefined;
      return { kind, from: renamed.get(relative(path, status.repo) ?? '') };
    },
  };

  made.set(status, marks);
  return marks;
}

/** VS Code-style status badge letters. */
export const LETTERS: Record<ChangeKind, string> = {
  modified: 'M',
  added: 'A',
  deleted: 'D',
  renamed: 'R',
  untracked: 'U',
  conflicted: '!',
  ignored: '',
};

/** Localized status description for accessibility & tooltips. */
export function markWords(mark: GitMark, folder: boolean, locale: Locale = 'en'): string {
  if (locale === 'zh-CN') {
    if (folder && !mark.own) return mark.kind === 'conflicted' ? '包含冲突' : '包含变更';
    return {
      modified: '已修改 (M)',
      added: '已暂存新增 (A)',
      deleted: '已删除 (D)',
      renamed: '已重命名 (R)',
      untracked: '未跟踪 (U)',
      conflicted: '存在冲突 (!)',
      ignored: '已被 Git 忽略',
    }[mark.kind];
  }
  if (folder && !mark.own) return mark.kind === 'conflicted' ? 'Holds conflicts' : 'Holds changes';
  return {
    modified: 'Modified',
    added: 'Added',
    deleted: 'Deleted',
    renamed: 'Renamed',
    untracked: 'Untracked',
    conflicted: 'In conflict',
    ignored: 'Ignored by git',
  }[mark.kind];
}
