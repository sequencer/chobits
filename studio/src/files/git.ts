import type { Locale } from '../i18n/common';
import { relative } from './paths';

export type ChangeKind = 'modified' | 'added' | 'deleted' | 'renamed' | 'untracked' | 'conflicted' | 'ignored';

export interface GitChange { path: string; kind: ChangeKind; from?: string; }
export interface GitMark { kind: ChangeKind; own: boolean; }
export interface GitMarks {
  get(path: string, folder: boolean): GitMark | undefined;
  change(path: string): { kind: ChangeKind; from: string | undefined } | undefined;
}
export interface GitStatus {
  repo: string;
  branch?: string | null;
  commit?: string | null;
  upstream?: string | null;
  ahead?: number | null;
  behind?: number | null;
  too_many?: boolean;
  changes: GitChange[];
}

const RANK: Record<ChangeKind, number> = {
  conflicted: 5, modified: 4, deleted: 3, renamed: 2, added: 1, untracked: 1, ignored: 0,
};

export function stronger(a: GitMark | undefined, b: GitMark | undefined): GitMark | undefined {
  if (!a || !b) return a ?? b;
  if (RANK[a.kind] !== RANK[b.kind]) return RANK[a.kind] > RANK[b.kind] ? a : b;
  return a.own ? a : b;
}

const NONE: GitMarks = { get: () => undefined, change: () => undefined };
const made = new WeakMap<GitStatus, GitMarks>();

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

  for (const { path, kind, from } of status.changes) {
    const isDir = path.endsWith('/');
    const key = isDir ? path.slice(0, -1) : path;
    keep(isDir ? whole : files, key, kind);
    above(key, kind);
    if (from) { above(from, 'deleted'); renamed.set(path, from); }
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
    return stronger(own ? { kind: own, own: true } : undefined, held === undefined ? undefined : { kind: held, own: false });
  };

  const marks: GitMarks = {
    get,
    change(path) {
      const kind = get(path, false)?.kind;
      return kind && kind !== 'ignored' ? { kind, from: renamed.get(relative(path, status.repo) ?? '') } : undefined;
    },
  };
  made.set(status, marks);
  return marks;
}

export const LETTERS: Record<ChangeKind, string> = {
  modified: 'M', added: 'A', deleted: 'D', renamed: 'R', untracked: 'U', conflicted: '!', ignored: '',
};

const WORDS: Record<'en' | 'zh-CN', Record<ChangeKind, string>> = {
  en: { modified: 'Modified', added: 'Added', deleted: 'Deleted', renamed: 'Renamed', untracked: 'Untracked', conflicted: 'In conflict', ignored: 'Ignored by git' },
  'zh-CN': { modified: '已修改 (M)', added: '已暂存新增 (A)', deleted: '已删除 (D)', renamed: '已重命名 (R)', untracked: '未跟踪 (U)', conflicted: '存在冲突 (!)', ignored: '已被 Git 忽略' },
};

export function markWords(mark: GitMark, folder: boolean, locale: Locale = 'en'): string {
  const zh = locale === 'zh-CN';
  if (folder && !mark.own) return zh ? (mark.kind === 'conflicted' ? '包含冲突' : '包含变更') : (mark.kind === 'conflicted' ? 'Holds conflicts' : 'Holds changes');
  return WORDS[zh ? 'zh-CN' : 'en'][mark.kind];
}
