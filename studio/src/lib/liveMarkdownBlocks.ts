export interface LiveMarkdownBlock {
  /** 0-based index of the block */
  index: number;
  /** Exact raw slice `draft.slice(start, end)` */
  raw: string;
  /** Inclusive start character offset in `draft` */
  start: number;
  /** Exclusive end character offset in `draft` */
  end: number;
}

interface OpenFence {
  char: '`' | '~' | '$';
  len: number;
}

function matchOpeningFence(lineText: string): OpenFence | null {
  if (/^\s*\$\$\s*$/.test(lineText)) {
    return { char: '$', len: 2 };
  }
  const match = lineText.match(/^\s*(`{3,}|~{3,})(.*)$/);
  if (!match) return null;
  const marker = match[1]!;
  const rest = match[2] ?? '';
  const ch = marker[0] as '`' | '~';
  if (ch === '`' && rest.includes('`')) {
    return null;
  }
  return { char: ch, len: marker.length };
}

function isClosingFence(lineText: string, fence: OpenFence): boolean {
  if (fence.char === '$') {
    return /^\s*\$\$\s*$/.test(lineText);
  }
  const esc = fence.char === '`' ? '`' : '~';
  return new RegExp(`^\\s*${esc}{${fence.len},}\\s*$`).test(lineText);
}

function isAtxHeadingLine(lineText: string): boolean {
  return /^\s*#{1,6}\s+\S/.test(lineText);
}

/**
 * Splits a Markdown composer draft into exact `[start, end]` slice blocks for
 * Obsidian/Jupyter-style block-level live `<Streamdown>` rendering:
 * - Single `\n` inside paragraphs, lists, blockquotes, and tables stays unified.
 * - Blank line `\n\n` outside open fences commits the block above.
 * - Blank lines inside unclosed ``` / ~~~ / $$ fences never split the fence.
 * - Closing a fence or finishing an `# ATX Heading` followed by `\n` commits immediately.
 * - Every committed non-final block is guaranteed non-empty (`raw.trim().length > 0`).
 */
export function splitMarkdownBlocks(draft: string): LiveMarkdownBlock[] {
  if (draft.length === 0) {
    return [{ index: 0, raw: '', start: 0, end: 0 }];
  }

  const lines: { text: string; start: number; end: number }[] = [];
  let cursor = 0;
  while (cursor <= draft.length) {
    const nl = draft.indexOf('\n', cursor);
    if (nl === -1) {
      lines.push({ text: draft.slice(cursor), start: cursor, end: draft.length });
      break;
    }
    lines.push({ text: draft.slice(cursor, nl), start: cursor, end: nl });
    cursor = nl + 1;
  }

  const blocks: LiveMarkdownBlock[] = [];
  let blockStart: number | null = null;
  let blockEnd = 0;
  let blockHasContent = false;
  let openFence: OpenFence | null = null;

  const commitCurrentBlock = () => {
    if (blockStart !== null && blockHasContent) {
      blocks.push({
        index: blocks.length,
        raw: draft.slice(blockStart, blockEnd),
        start: blockStart,
        end: blockEnd,
      });
      blockStart = null;
      blockHasContent = false;
    }
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const isLastLine = i === lines.length - 1;

    if (openFence !== null) {
      if (blockStart === null) blockStart = line.start;
      blockEnd = line.end;
      if (line.text.trim().length > 0) blockHasContent = true;

      if (isClosingFence(line.text, openFence)) {
        openFence = null;
        if (!isLastLine) {
          commitCurrentBlock();
        }
      }
      continue;
    }

    if (line.text.trim().length === 0) {
      if (blockHasContent) {
        if (!isLastLine) {
          commitCurrentBlock();
        } else {
          // Single trailing newline at end of current block: keep inside block
          blockEnd = line.end;
        }
      } else if (blocks.length === 0) {
        // Leading blank lines before any non-empty block exists
        if (blockStart === null) blockStart = line.start;
        blockEnd = line.end;
      }
      continue;
    }

    const opening = matchOpeningFence(line.text);
    if (opening) {
      if (blockHasContent) {
        commitCurrentBlock();
      }
      blockStart = line.start;
      blockEnd = line.end;
      blockHasContent = true;
      openFence = opening;
      continue;
    }

    if (isAtxHeadingLine(line.text)) {
      if (blockHasContent) {
        commitCurrentBlock();
      }
      blockStart = line.start;
      blockEnd = line.end;
      blockHasContent = true;
      if (!isLastLine) {
        commitCurrentBlock();
      }
      continue;
    }

    if (blockStart === null) blockStart = line.start;
    blockEnd = line.end;
    blockHasContent = true;
  }

  if (blockStart !== null) {
    blocks.push({
      index: blocks.length,
      raw: draft.slice(blockStart, blockEnd),
      start: blockStart,
      end: blockEnd,
    });
  } else if (blocks.length > 0) {
    blocks.push({
      index: blocks.length,
      raw: '',
      start: draft.length,
      end: draft.length,
    });
  } else {
    blocks.push({ index: 0, raw: draft, start: 0, end: draft.length });
  }

  return blocks;
}

/**
 * Finds the index of the block containing `globalOffset` in `draft`.
 */
export function findBlockIndexAtOffset(
  blocks: readonly LiveMarkdownBlock[],
  globalOffset: number,
): number {
  for (let i = blocks.length - 1; i >= 0; i--) {
    if (globalOffset >= blocks[i]!.start) {
      return i;
    }
  }
  return 0;
}

/**
 * Splices an updated block string back into `draft` losslessly.
 */
export function replaceBlockInDraft(
  draft: string,
  block: LiveMarkdownBlock,
  nextBlockRaw: string,
): { nextDraft: string; nextGlobalOffset: (localCursor: number) => number } {
  const nextDraft =
    draft.slice(0, block.start) + nextBlockRaw + draft.slice(block.end);
  return {
    nextDraft,
    nextGlobalOffset: (localCursor: number) =>
      block.start + Math.max(0, Math.min(localCursor, nextBlockRaw.length)),
  };
}
