import { describe, expect, it } from 'vitest';
import {
  extractSiteFromAddress,
  formatWorkspaceLink,
  parseWorkspaceLink,
  sanitizeUploadBasename,
  validateWorkspaceUploadPath,
} from './workspaceLink';

describe('workspaceLink strict parser & encoder', () => {
  it('parses valid file:///<relative-path> links and decodes percent-escapes once', () => {
    expect(parseWorkspaceLink('file:///src/client.rs')).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: '',
    });

    expect(parseWorkspaceLink('file:///src/a%20b.rs')).toEqual({
      relPath: 'src/a b.rs',
      matchedRaw: 'file:///src/a%20b.rs',
      trailing: '',
    });

    // %2E at the end remains part of the filename and decodes to '.'
    expect(parseWorkspaceLink('file:///notes%2E', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'notes.',
      matchedRaw: 'file:///notes%2E',
      trailing: '',
    });
    expect(parseWorkspaceLink('file:///notes%2E.', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'notes.',
      matchedRaw: 'file:///notes%2E',
      trailing: '.',
    });

    // UTF-8 percent-encoded non-ASCII filenames
    expect(parseWorkspaceLink('file:///docs/%E6%B5%8B%E8%AF%95.md')).toEqual({
      relPath: 'docs/测试.md',
      matchedRaw: 'file:///docs/%E6%B5%8B%E8%AF%95.md',
      trailing: '',
    });

    // Decoded exactly once (double-encoded %252e%252e stays literal '%2e%2e')
    expect(parseWorkspaceLink('file:///src/%252e%252e/file.txt')).toEqual({
      relPath: 'src/%2e%2e/file.txt',
      matchedRaw: 'file:///src/%252e%252e/file.txt',
      trailing: '',
    });
  });

  it('trims trailing sentence punctuation in bare prose tokens when trimTrailingSentencePeriod is enabled', () => {
    expect(parseWorkspaceLink('file:///src/client.rs.', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: '.',
    });
    expect(parseWorkspaceLink('file:///src/client.rs),', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: '),',
    });
    expect(parseWorkspaceLink('file:///src/client.rs;', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: ';',
    });
    expect(parseWorkspaceLink('file:///src/client.rs:', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: ':',
    });
    expect(parseWorkspaceLink('file:///src/client.rs。', { trimTrailingSentencePeriod: true })).toEqual({
      relPath: 'src/client.rs',
      matchedRaw: 'file:///src/client.rs',
      trailing: '。',
    });

    // Without trimTrailingSentencePeriod, trailing ')' is rejected because ')' is not an unreserved char.
    expect(parseWorkspaceLink('file:///src/client.rs)')).toBeNull();
  });

  it('rejects authorities, extra leading slashes, queries, fragments, traversal, .git, drive prefixes, and malformed escapes', () => {
    const invalid = [
      'file://',
      'file:///',
      'file://host/a',
      'file://localhost/src/client.rs',
      'file:////server/a',
      'file:///src//a.rs',
      'file:///src/a.rs/',
      'file:///../secret',
      'file:///a/../secret',
      'file:///./secret',
      'file:///a/./b',
      'file:///%2e%2e/secret',
      'file:///%2E/secret',
      'file:///a/%2e%2e/b',
      'file:///.git/config',
      'file:///.GIT/HEAD',
      'file:///sub/%2egit/config',
      'file:///a%2Fb',
      'file:///a%2fb',
      'file:///a%5Cb',
      'file:///a%00b',
      'file:///C:/foo',
      'file:///c:/foo',
      'file:///C%3A/foo',
      'file:///a?x=1',
      'file:///a?',
      'file:///a#L1',
      'file:///a#',
      'file:///src/a b.rs',
      'file:///src\\a.rs',
      'file:///src/%ZZ.rs',
      'file:///src/%2.rs',
      'file:///src/%FF.rs',
      'file:///src/中文.rs',
      'FILE:///src/client.rs',
      'chobits-file://src/client.rs',
    ];

    for (const raw of invalid) {
      expect(parseWorkspaceLink(raw), `expected null for ${raw}`).toBeNull();
      expect(parseWorkspaceLink(raw, { trimTrailingSentencePeriod: true }), `expected null (bare) for ${raw}`).toBeNull();
    }
  });

  it('formats workspace paths cleanly and round-trips through parseWorkspaceLink', () => {
    expect(formatWorkspaceLink('src/client.rs')).toBe('file:///src/client.rs');
    expect(formatWorkspaceLink('src/a b.rs')).toBe('file:///src/a%20b.rs');
    expect(formatWorkspaceLink('notes.')).toBe('file:///notes%2E');
    expect(formatWorkspaceLink('/src\\dir//my file (1).txt')).toBe('file:///src/dir/my%20file%20%281%29.txt');
    expect(formatWorkspaceLink('docs/测试.md')).toBe('file:///docs/%E6%B5%8B%E8%AF%95.md');

    const paths = ['src/client.rs', 'src/a b.rs', 'notes.', 'src/100%.txt', 'docs/测试.md'];
    for (const p of paths) {
      const formatted = formatWorkspaceLink(p);
      expect(parseWorkspaceLink(formatted, { trimTrailingSentencePeriod: true })?.relPath).toBe(p);
    }
  });

  it('extracts site from Chobits addresses and validates upload paths', () => {
    expect(extractSiteFromAddress('alice@laptop')).toBe('laptop');
    expect(extractSiteFromAddress('alice@Laptop~11111111-2222-4333-8444-555555555555')).toBe('laptop');
    expect(extractSiteFromAddress('@codex@site-b~abcdef01-2345-4678-9abc-def012345678')).toBe('site-b');
    expect(extractSiteFromAddress('alice')).toBeNull();
    expect(extractSiteFromAddress(null)).toBeNull();
    expect(extractSiteFromAddress('')).toBeNull();

    expect(sanitizeUploadBasename('dir/sub/report.pdf')).toBe('report.pdf');
    expect(sanitizeUploadBasename('..')).toBe('upload.bin');
    expect(sanitizeUploadBasename('.git')).toBe('upload.bin');

    expect(validateWorkspaceUploadPath('uploads/report.pdf')).toBe('uploads/report.pdf');
    expect(validateWorkspaceUploadPath('uploads/my file.png')).toBe('uploads/my file.png');
    expect(validateWorkspaceUploadPath('../secret')).toBeNull();
    expect(validateWorkspaceUploadPath('/abs/path')).toBeNull();
    expect(validateWorkspaceUploadPath('uploads/.git/config')).toBeNull();
    expect(validateWorkspaceUploadPath('C:/foo')).toBeNull();
  });
});
