import { describe, expect, it } from 'vitest';
import type { WorkspaceFile } from '../../types/models';
import {
  buildWorkspaceTree,
  detectMonacoLanguage,
  normalizeWorkspacePath,
} from './editorUtils';

function makeFile(path: string, content = ''): WorkspaceFile {
  return {
    path,
    content,
    savedContent: content,
    updatedAt: '2026-12-09T00:00:00Z',
  };
}

describe('normalizeWorkspacePath', () => {
  it('strips chobits-file:// prefix and leading slashes or ./', () => {
    expect(normalizeWorkspacePath('chobits-file://rtl/cache_ctrl.sv')).toBe('rtl/cache_ctrl.sv');
    expect(normalizeWorkspacePath('chobits-file:///rtl/cache_ctrl.sv')).toBe('rtl/cache_ctrl.sv');
    expect(normalizeWorkspacePath('chobits-file://./src/lib.rs')).toBe('src/lib.rs');
    expect(normalizeWorkspacePath('./rtl/cache_ctrl.sv')).toBe('rtl/cache_ctrl.sv');
    expect(normalizeWorkspacePath('/rtl/cache_ctrl.sv')).toBe('rtl/cache_ctrl.sv');
    expect(normalizeWorkspacePath('///././src//main.ts')).toBe('src/main.ts');
  });

  it('preserves dot-directories and handles empty or whitespace inputs', () => {
    expect(normalizeWorkspacePath('.chobits/thread.json')).toBe('.chobits/thread.json');
    expect(normalizeWorkspacePath('  chobits-file://.chobits/thread.json  ')).toBe('.chobits/thread.json');
    expect(normalizeWorkspacePath('   ')).toBe('');
    expect(normalizeWorkspacePath('chobits-file://')).toBe('');
    expect(normalizeWorkspacePath('./')).toBe('');
  });

  it('normalizes Windows backslashes and trailing slashes', () => {
    expect(normalizeWorkspacePath('src\\federation\\blobs.rs')).toBe('src/federation/blobs.rs');
    expect(normalizeWorkspacePath('rtl/cache_ctrl.sv/')).toBe('rtl/cache_ctrl.sv');
  });
});

describe('detectMonacoLanguage', () => {
  it('maps common source, HDL, config, and patch extensions', () => {
    expect(detectMonacoLanguage('src/federation/blobs.rs')).toBe('rust');
    expect(detectMonacoLanguage('app/index.ts')).toBe('typescript');
    expect(detectMonacoLanguage('app/Pane.tsx')).toBe('typescript');
    expect(detectMonacoLanguage('scripts/build.js')).toBe('javascript');
    expect(detectMonacoLanguage('scripts/widget.jsx')).toBe('javascript');
    expect(detectMonacoLanguage('bench/run.py')).toBe('python');
    expect(detectMonacoLanguage('rtl/cache_ctrl.sv')).toBe('systemverilog');
    expect(detectMonacoLanguage('rtl/legacy_fifo.v')).toBe('systemverilog');
    expect(detectMonacoLanguage('rtl/defs.svh')).toBe('systemverilog');
    expect(detectMonacoLanguage('.chobits/thread.json')).toBe('json');
    expect(detectMonacoLanguage('README.md')).toBe('markdown');
    expect(detectMonacoLanguage('ci/pipeline.yaml')).toBe('yaml');
    expect(detectMonacoLanguage('ci/pipeline.yml')).toBe('yaml');
    expect(detectMonacoLanguage('Cargo.toml')).toBe('ini');
    expect(detectMonacoLanguage('patches/fix.diff')).toBe('plaintext');
    expect(detectMonacoLanguage('patches/fix.patch')).toBe('plaintext');
    expect(detectMonacoLanguage('scripts/check.sh')).toBe('shell');
    expect(detectMonacoLanguage('scripts/check.bash')).toBe('shell');
    expect(detectMonacoLanguage('sql/002_schema.sql')).toBe('sql');
    expect(detectMonacoLanguage('web/index.html')).toBe('html');
    expect(detectMonacoLanguage('web/styles.css')).toBe('css');
  });

  it('handles chobits-file:// prefixes, uppercase extensions, dotfiles, and unknown extensions', () => {
    expect(detectMonacoLanguage('chobits-file://RTL/CACHE.SV')).toBe('systemverilog');
    expect(detectMonacoLanguage('Dockerfile')).toBe('dockerfile');
    expect(detectMonacoLanguage('.gitignore')).toBe('plaintext');
    expect(detectMonacoLanguage('data/archive.bin')).toBe('plaintext');
    expect(detectMonacoLanguage('')).toBe('plaintext');
  });
});

describe('buildWorkspaceTree', () => {
  it('returns an empty array when given no files', () => {
    expect(buildWorkspaceTree([])).toEqual([]);
  });

  it('builds nested directories and sorts directories before files alphabetically', () => {
    const files: WorkspaceFile[] = [
      makeFile('README.md', '# readme'),
      makeFile('src/federation/blobs.rs', 'fn main() {}'),
      makeFile('src/lib.rs', 'pub mod federation;'),
      makeFile('rtl/cache_tb.sv', 'module tb; endmodule'),
      makeFile('rtl/cache_ctrl.sv', 'module ctrl; endmodule'),
      makeFile('.chobits/thread.json', '{}'),
      makeFile('Cargo.toml', '[package]'),
    ];

    const tree = buildWorkspaceTree(files);

    expect(tree.map((node) => `${node.type}:${node.name}`)).toEqual([
      'dir:.chobits',
      'dir:rtl',
      'dir:src',
      'file:Cargo.toml',
      'file:README.md',
    ]);

    const chobitsDir = tree[0];
    expect(chobitsDir?.depth).toBe(0);
    expect(chobitsDir?.children?.map((n) => `${n.type}:${n.name}:${n.depth}`)).toEqual([
      'file:thread.json:1',
    ]);

    const rtlDir = tree[1];
    expect(rtlDir?.children?.map((n) => `${n.name}:${n.path}`)).toEqual([
      'cache_ctrl.sv:rtl/cache_ctrl.sv',
      'cache_tb.sv:rtl/cache_tb.sv',
    ]);

    const srcDir = tree[2];
    expect(srcDir?.children?.map((n) => `${n.type}:${n.name}:${n.depth}`)).toEqual([
      'dir:federation:1',
      'file:lib.rs:1',
    ]);

    const fedDir = srcDir?.children?.[0];
    expect(fedDir?.path).toBe('src/federation');
    expect(fedDir?.children?.map((n) => `${n.type}:${n.name}:${n.depth}:${n.path}`)).toEqual([
      'file:blobs.rs:2:src/federation/blobs.rs',
    ]);
  });

  it('normalizes dirty input paths when building the tree', () => {
    const files: WorkspaceFile[] = [
      makeFile('chobits-file:///src/main.ts', 'export {};'),
      makeFile('./NOTES.md', '# Notes'),
      makeFile('   ', 'ignored'),
    ];

    const tree = buildWorkspaceTree(files);
    expect(tree.map((n) => `${n.type}:${n.path}`)).toEqual([
      'dir:src',
      'file:NOTES.md',
    ]);
    expect(tree[0]?.children?.[0]?.path).toBe('src/main.ts');
  });
});
