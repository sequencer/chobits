import { describe, expect, it } from 'vitest';
import {
  findBlockIndexAtOffset,
  replaceBlockInDraft,
  splitMarkdownBlocks,
} from './liveMarkdownBlocks';

describe('liveMarkdownBlocks', () => {
  it('keeps single newline inside the active block and splits on double newline', () => {
    const single = 'Hello **world**\n';
    const singleBlocks = splitMarkdownBlocks(single);
    expect(singleBlocks).toHaveLength(1);
    expect(singleBlocks[0]?.raw).toBe('Hello **world**\n');

    const double = 'Hello **world**\n\n';
    const doubleBlocks = splitMarkdownBlocks(double);
    expect(doubleBlocks).toHaveLength(2);
    expect(doubleBlocks[0]).toEqual({
      index: 0,
      raw: 'Hello **world**',
      start: 0,
      end: 15,
    });
    expect(doubleBlocks[1]).toEqual({
      index: 1,
      raw: '',
      start: 17,
      end: 17,
    });
    expect(findBlockIndexAtOffset(doubleBlocks, 17)).toBe(1);
  });

  it('keeps multi-line lists and tables unified until a blank line', () => {
    const draft = '- item 1\n- item 2\n- item 3\n\nNext paragraph';
    const blocks = splitMarkdownBlocks(draft);
    expect(blocks).toHaveLength(2);
    expect(blocks[0]?.raw).toBe('- item 1\n- item 2\n- item 3');
    expect(blocks[1]?.raw).toBe('Next paragraph');
  });

  it('preserves blank lines inside unclosed code and math fences and splits on fence close + newline', () => {
    const unclosed = '```rust\nfn main() {\n\n  println!("hi");\n}';
    expect(splitMarkdownBlocks(unclosed)).toHaveLength(1);

    const closed = '```rust\nfn main() {\n\n  println!("hi");\n}\n```\nAfter code';
    const blocks = splitMarkdownBlocks(closed);
    expect(blocks).toHaveLength(2);
    expect(blocks[0]?.raw).toBe('```rust\nfn main() {\n\n  println!("hi");\n}\n```');
    expect(blocks[1]?.raw).toBe('After code');

    const mathClosed = '$$\nE = mc^2\n\n\\nabla \\cdot B = 0\n$$\n';
    const mathBlocks = splitMarkdownBlocks(mathClosed);
    expect(mathBlocks).toHaveLength(2);
    expect(mathBlocks[0]?.raw).toBe('$$\nE = mc^2\n\n\\nabla \\cdot B = 0\n$$');
    expect(mathBlocks[1]?.raw).toBe('');
  });

  it('commits ATX headings immediately when pressing Enter and round-trips edits losslessly', () => {
    const draft = '# Architecture Plan\nChecking @codex-5.3 cache coherency';
    const blocks = splitMarkdownBlocks(draft);
    expect(blocks).toHaveLength(2);
    expect(blocks[0]?.raw).toBe('# Architecture Plan');
    expect(blocks[1]?.raw).toBe('Checking @codex-5.3 cache coherency');

    const edited = replaceBlockInDraft(draft, blocks[1]!, 'Updated line');
    expect(edited.nextDraft).toBe('# Architecture Plan\nUpdated line');
  });
});
