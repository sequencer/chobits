import { describe, expect, it } from 'vitest';
import type { WorkspaceFile, WorkspaceGitRepo } from '../types/models';
import { gitMarks, LETTERS, markWords } from './git';
import { fileIconName, folderIconName, iconUrl } from './icons';
import { basename, crumbs, formatSize, join, language, movedTo, parent, parseFileLink, relative, within } from './paths';
import { compareNames, findByName, rangeOf, sortEntries, treeRows } from './tree-model';
import { buildWorkspaceListings, deriveWorkspaceGitRepos, deriveWorkspaceGitStatus, estimateLineCounts } from './workspaceGit';

describe('Material Icon Theme resolver', () => {
  it('resolves file and folder icons to bundled SVG URLs', () => {
    const svIcon = fileIconName('cache_ctrl.sv');
    const rsIcon = fileIconName('db.rs');
    const diffIcon = fileIconName('fix_axi_backpressure.diff');
    const mdIcon = fileIconName('README.md');
    const dirClosed = folderIconName('src', false);
    const dirOpen = folderIconName('src', true);

    expect(svIcon).not.toBe('');
    expect(rsIcon).toBe('rust');
    expect(diffIcon).toBe('diff');
    expect(mdIcon).toBe('readme');
    expect(dirOpen).not.toBe(dirClosed);

    expect(iconUrl(svIcon, false)).toBeTruthy();
    expect(iconUrl(rsIcon, true)).toBeTruthy();
    expect(iconUrl(diffIcon, false)).toBeTruthy();
    expect(iconUrl(dirClosed, false)).toBeTruthy();
    expect(iconUrl(dirOpen, true)).toBeTruthy();
  });
});

describe('paths helpers', () => {
  it('computes parent, join, within, relative, crumbs, and languages', () => {
    expect(join('/workspaces/th-42', 'rtl/cache_ctrl.sv')).toBe('/workspaces/th-42/rtl/cache_ctrl.sv');
    expect(parent('/workspaces/th-42/rtl/cache_ctrl.sv')).toBe('/workspaces/th-42/rtl');
    expect(within('/workspaces/th-42/rtl/cache_ctrl.sv', '/workspaces/th-42')).toBe(true);
    expect(within('/workspaces/th-42-other', '/workspaces/th-42')).toBe(false);
    expect(relative('/workspaces/th-42/rtl/cache_ctrl.sv', '/workspaces/th-42')).toBe('rtl/cache_ctrl.sv');
    expect(movedTo('rtl/a.sv', 'rtl', 'hdl')).toBe('hdl/a.sv');
    expect(basename('rtl/cache_ctrl.sv')).toBe('cache_ctrl.sv');
    expect(crumbs('/workspaces/th-42/rtl').map((c) => c.name)).toEqual(['/', 'workspaces', 'th-42', 'rtl']);
    expect(formatSize(1536)).toBe('1.5 KiB');
    expect(language('rtl/cache_ctrl.sv')).toBe('system-verilog');
    expect(language('patches/a.diff')).toBe('diff');
    expect(parseFileLink('rtl/cache_ctrl.sv#L12-L24')).toEqual({
      path: 'rtl/cache_ctrl.sv',
      line: 12,
      endLine: 24,
    });
  });
});

describe('git marks and workspace git status', () => {
  it('computes M/A/U/D/ignored and propagates folder holding markers', () => {
    const files: WorkspaceFile[] = [
      { path: 'rtl/cache_ctrl.sv', content: 'new', contentLoaded: true, updatedAt: '10:00' },
      { path: 'patches/fix.diff', content: '+++', contentLoaded: true, updatedAt: '10:00' },
      { path: 'scratch.txt', content: 'wip', contentLoaded: true, updatedAt: '10:00' },
      { path: 'sim/run.log', content: 'ok', contentLoaded: true, updatedAt: '10:00' },
      { path: 'README.md', content: 'same', contentLoaded: true, updatedAt: '10:00' },
    ];
    const repo: WorkspaceGitRepo = {
      isGitRepo: true,
      branch: 'feat/test',
      commit: 'abc1234',
      headFiles: {
        'rtl/cache_ctrl.sv': 'old',
        'rtl/old_fifo.sv': 'gone',
        'README.md': 'same',
      },
      stagedAdded: ['patches/fix.diff'],
      ignoredPaths: ['*.log'],
    };

    const status = deriveWorkspaceGitStatus('/workspaces/th-42', files, repo);
    const marks = gitMarks(status);

    expect(marks.get('/workspaces/th-42/rtl/cache_ctrl.sv', false)).toEqual({
      kind: 'modified',
      own: true,
    });
    expect(marks.get('/workspaces/th-42/patches/fix.diff', false)).toEqual({
      kind: 'added',
      own: true,
    });
    expect(marks.get('/workspaces/th-42/scratch.txt', false)).toEqual({
      kind: 'untracked',
      own: true,
    });
    expect(marks.get('/workspaces/th-42/sim/run.log', false)).toEqual({
      kind: 'ignored',
      own: true,
    });
    expect(marks.get('/workspaces/th-42/README.md', false)).toBeUndefined();

    // Parent folder holds modified child (own: false, higher rank than deleted sibling in rtl -> modified)
    const rtlMark = marks.get('/workspaces/th-42/rtl', true);
    expect(rtlMark).toEqual({ kind: 'modified', own: false });
    expect(LETTERS.modified).toBe('M');
    expect(LETTERS.added).toBe('A');
    expect(LETTERS.deleted).toBe('D');
    expect(LETTERS.untracked).toBe('U');
    expect(markWords({ kind: 'modified', own: false }, true, 'zh-CN')).toBe('包含变更');

    expect(estimateLineCounts('a\nb\nc', 'a\nx\ny\nc')).toEqual({ added: 2, removed: 1 });
  });

  it('does not mark metadata-only files as modified against headFiles and uses sizeBytes in listings', () => {
    const metadataOnly: WorkspaceFile[] = [
      { path: 'README.md', content: '', sizeBytes: 1024, contentLoaded: false, updatedAt: '10:00', etag: '"e1"' },
    ];
    const repo: WorkspaceGitRepo = {
      isGitRepo: true,
      branch: 'main',
      commit: 'abc1234',
      headFiles: { 'README.md': '# Real heading' },
      statusByPath: {},
    };
    const status = deriveWorkspaceGitStatus('/workspaces/th-42', metadataOnly, repo);
    expect(status.changes).toEqual([]);

    const listings = buildWorkspaceListings('/workspaces/th-42', metadataOnly, []);
    const rootListing = listings.get('/workspaces/th-42');
    expect(Boolean(rootListing && 'entries' in rootListing && rootListing.entries[0]?.size === 1024)).toBe(true);
  });

  it('shows no git status on non-git workspaces and isolates nested git repos', () => {
    const plainFiles: WorkspaceFile[] = [
      { path: 'notes.txt', content: 'hello', contentLoaded: true, updatedAt: '10:00' },
      { path: 'scratch/tmp.txt', content: 'temp', contentLoaded: true, updatedAt: '10:00' },
    ];
    const nonGit = deriveWorkspaceGitRepos('/workspaces/plain', plainFiles, {
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [],
    });
    expect(nonGit.hasGitRepos).toBe(false);
    expect(nonGit.repos).toEqual([]);
    expect(nonGit.marks.get('/workspaces/plain/notes.txt', false)).toBeUndefined();
    expect(nonGit.marks.get('/workspaces/plain/scratch', true)).toBeUndefined();

    const multiFiles: WorkspaceFile[] = [
      ...plainFiles,
      { path: 'repo-a/a.txt', content: 'a2', contentLoaded: true, updatedAt: '10:00' },
      { path: 'repo-b/b.txt', content: 'b1', contentLoaded: true, updatedAt: '10:00' },
    ];
    const multi = deriveWorkspaceGitRepos('/workspaces/ws', multiFiles, {
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [
        {
          root: 'repo-a',
          branch: 'main',
          commit: '1111111',
          headFiles: { 'a.txt': 'a1' },
          statusByPath: { 'a.txt': 'modified' },
          lineStatsByPath: { 'a.txt': { added: 3, removed: 1 } },
        },
        {
          root: 'repo-b',
          branch: 'feat',
          commit: '2222222',
          headFiles: { 'b.txt': 'b1' },
          statusByPath: {},
        },
      ],
    });
    expect(multi.hasGitRepos).toBe(true);
    expect(multi.repos).toHaveLength(2);
    expect(multi.marks.get('/workspaces/ws/repo-a/a.txt', false)).toEqual({ kind: 'modified', own: true });
    expect(multi.marks.get('/workspaces/ws/repo-a', true)).toEqual({ kind: 'modified', own: false });
    expect(multi.marks.get('/workspaces/ws/repo-b/b.txt', false)).toBeUndefined();
    expect(multi.marks.get('/workspaces/ws/notes.txt', false)).toBeUndefined();
    expect(multi.marks.get('/workspaces/ws/scratch', true)).toBeUndefined();
    expect(multi.marks.get('/workspaces/ws/scratch/tmp.txt', false)).toBeUndefined();
    expect(multi.getLineStats(multi.repos[0]!, 'a.txt', 'a1', 'a2')).toEqual({ added: 3, removed: 1 });
  });

  it('does not synthesize phantom deleted entries when authoritative statusByPath is present', () => {
    // Simulate a newly attached repo whose files are empty or truncated at the 500-entry listing cap,
    // while headFiles contains tracked paths and statusByPath is authoritatively empty `{}`.
    const clean = deriveWorkspaceGitRepos('/workspaces/ws', [], {
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [
        {
          root: 'app',
          branch: 'main',
          commit: 'abcdef1',
          headFiles: {
            'README.md': '# App\n',
            'target/fixture.txt': 'tracked under target\n',
            'symlink.txt': 'README.md',
          },
          statusByPath: {},
        },
      ],
    });
    expect(clean.repos).toHaveLength(1);
    expect(clean.repos[0]!.status.changes).toEqual([]);
    expect(clean.marks.get('/workspaces/ws/app', true)).toBeUndefined();
    expect(clean.marks.get('/workspaces/ws/app/README.md', false)).toBeUndefined();
    expect(clean.isPathDeleted('app/README.md', false)).toBe(false);

    // Real server-reported deletion and rename still resolve properly.
    const dirty = deriveWorkspaceGitRepos('/workspaces/ws', [], {
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [
        {
          root: 'app',
          branch: 'main',
          commit: 'abcdef1',
          headFiles: {
            'deleted.rs': 'fn old() {}\n',
            'old.rs': 'fn moved() {}\n',
          },
          renamedFrom: { 'new.rs': 'old.rs' },
          statusByPath: {
            'deleted.rs': 'deleted',
            'new.rs': 'renamed',
          },
        },
      ],
    });
    expect(dirty.repos[0]!.status.changes).toEqual([
      { path: 'deleted.rs', kind: 'deleted' },
      { path: 'new.rs', kind: 'renamed', from: 'old.rs' },
    ]);
    expect(dirty.isPathDeleted('app/deleted.rs', false)).toBe(true);
    expect(dirty.isPathDeleted('app/new.rs', false)).toBe(false);
    expect(dirty.getHeadText('app/deleted.rs')).toBe('fn old() {}\n');
    expect(dirty.getHeadText('app/new.rs')).toBe('fn moved() {}\n');
  });
});

describe('tree-model & workspace listings', () => {
  it('builds folder-first sorted treeRows, supports rangeOf & findByName', () => {
    const files: WorkspaceFile[] = [
      { path: 'README.md', content: '# Hi', contentLoaded: true, updatedAt: '10:00' },
      { path: 'rtl/cache.sv', content: 'module c; endmodule', contentLoaded: true, updatedAt: '10:00' },
      { path: '.gitignore', content: '*.log', contentLoaded: true, updatedAt: '10:00' },
    ];
    const listings = buildWorkspaceListings('/workspaces/th-42', files, ['empty_dir']);
    const open = new Set<string>(['/workspaces/th-42/rtl']);
    const rows = treeRows({
      root: '/workspaces/th-42',
      listings,
      open,
      hidden: false,
    });

    expect(
      rows.map((r) => (r.kind === 'entry' ? `${r.depth}:${r.folder ? 'dir' : 'file'}:${r.entry.name}` : r.kind)),
    ).toEqual([
      '0:dir:empty_dir',
      '0:dir:rtl',
      '1:file:cache.sv',
      '0:file:README.md',
    ]);

    expect(
      findByName(rows, '/workspaces/th-42/empty_dir', 'r'),
    ).toBe('/workspaces/th-42/rtl');

    expect(
      rangeOf(rows, '/workspaces/th-42/rtl/cache.sv', '/workspaces/th-42/empty_dir'),
    ).toEqual([
      '/workspaces/th-42/empty_dir',
      '/workspaces/th-42/rtl',
      '/workspaces/th-42/rtl/cache.sv',
    ]);

    expect(compareNames('alpha', 'Beta')).toBeLessThan(0);
    expect(sortEntries([{ name: '.hidden', kind: 'file', size: 1, hidden: true }], false)).toEqual([]);
  });
});
