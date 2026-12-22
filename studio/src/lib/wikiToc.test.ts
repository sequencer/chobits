import { describe, expect, it } from 'vitest';
import { INITIAL_WIKI_BY_PROJECT } from '../__tests__/fixtures';
import { extractWikiToc, groupWikiPages } from './wikiToc';

describe('wikiToc utilities', () => {
  it('extracts h1-h4 headings with unique IDs while ignoring headings inside code fences', () => {
    const md = [
      '# 总览 & Architecture',
      '',
      '```bash',
      '# shell comment inside fence must be ignored',
      '## also ignored',
      '```',
      '',
      '## Section **One**',
      '### Sub-item `code`',
      '## Section One',
      '##### Level 5 ignored',
    ].join('\n');

    const toc = extractWikiToc(md);
    expect(toc).toEqual([
      { id: 'wiki-h-总览-architecture', text: '总览 & Architecture', level: 1, line: 1 },
      { id: 'wiki-h-section-one', text: 'Section One', level: 2, line: 8 },
      { id: 'wiki-h-sub-item-code', text: 'Sub-item code', level: 3, line: 9 },
      { id: 'wiki-h-section-one-2', text: 'Section One', level: 2, line: 10 },
    ]);
  });

  it('groups project wiki pages by Content Group in order', () => {
    const axiPages = INITIAL_WIKI_BY_PROJECT['proj-axi'] ?? [];
    const groups = groupWikiPages(axiPages, 'General');
    expect(groups.map((g) => g.group)).toEqual([
      '概览与入门',
      '协议与形式化规范',
      '跨站点协作与附件',
    ]);
    expect(groups[0]?.pages.map((p) => p.slug)).toEqual(['home', 'quick-onboarding']);
    expect(groups[1]?.pages.map((p) => p.slug)).toEqual([
      'axi-handshake-spec',
      'verilator-runbook',
    ]);
  });
});
