import { createElement } from 'react';
import { describe, expect, it } from 'vitest';
import {
  extractStreamdownCodeBlockProps,
  isStreamdownCustomRendererLanguage,
} from './streamdownCodeAdapter';

describe('streamdownCodeAdapter', () => {
  it('identifies registered custom renderer languages case-insensitively', () => {
    expect(isStreamdownCustomRendererLanguage('mermaid')).toBe(true);
    expect(isStreamdownCustomRendererLanguage('MERMAID')).toBe(true);
    expect(isStreamdownCustomRendererLanguage('rust')).toBe(false);
    expect(isStreamdownCustomRendererLanguage('')).toBe(false);
  });

  it('extracts language, code text, startLine, and lineNumbers from Streamdown code props', () => {
    expect(
      extractStreamdownCodeBlockProps('hljs language-rust', 'fn main() {}\n', {
        properties: { metastring: 'startLine=12' },
      }),
    ).toEqual({
      code: 'fn main() {}\n',
      language: 'rust',
      startLine: 12,
      lineNumbers: true,
    });

    expect(
      extractStreamdownCodeBlockProps(
        'language-ts',
        createElement('span', null, 'const x = 1;'),
        { properties: { metastring: 'showLineNumbers=5 no-line-numbers' } },
      ),
    ).toEqual({
      code: 'const x = 1;',
      language: 'ts',
      startLine: 5,
      lineNumbers: false,
    });

    expect(extractStreamdownCodeBlockProps(undefined, 'plain', undefined)).toEqual({
      code: 'plain',
      language: '',
      startLine: undefined,
      lineNumbers: true,
    });
  });
});
