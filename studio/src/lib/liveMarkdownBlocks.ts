export interface LiveMarkdownBlock { index: number; raw: string; start: number; end: number; }
interface OpenFence { char: '`' | '~' | '$'; len: number; }

const MATH_FENCE_RE = /^\s*\$\$\s*$/;
const CODE_FENCE_OPEN_RE = /^\s*(`{3,}|~{3,})(.*)$/;
const CODE_FENCE_CLOSE_RE = /^\s*(`{3,}|~{3,})\s*$/;
const ATX_HEADING_RE = /^\s*#{1,6}\s+\S/;

function matchOpeningFence(line: string): OpenFence | null {
  if (MATH_FENCE_RE.test(line)) return { char: '$', len: 2 };
  const m = CODE_FENCE_OPEN_RE.exec(line);
  if (!m || (m[1]![0] === '`' && (m[2] ?? '').includes('`'))) return null;
  return { char: m[1]![0] as '`' | '~', len: m[1]!.length };
}

export function splitMarkdownBlocks(draft: string): LiveMarkdownBlock[] {
  if (draft.length === 0) return [{ index: 0, raw: '', start: 0, end: 0 }];
  const blocks: LiveMarkdownBlock[] = [];
  let blockStart: number | null = null;
  let blockEnd = 0;
  let hasContent = false;
  let openFence: OpenFence | null = null;

  const commit = () => {
    if (blockStart !== null && hasContent) {
      blocks.push({ index: blocks.length, raw: draft.slice(blockStart, blockEnd), start: blockStart, end: blockEnd });
      blockStart = null;
      hasContent = false;
    }
  };

  for (let cursor = 0; cursor <= draft.length; ) {
    const nl = draft.indexOf('\n', cursor);
    const isLast = nl === -1;
    const end = isLast ? draft.length : nl;
    const text = draft.slice(cursor, end);

    if (openFence !== null) {
      if (blockStart === null) blockStart = cursor;
      blockEnd = end;
      if (text.trim()) hasContent = true;
      const closeMatch = openFence.char === '$' ? null : CODE_FENCE_CLOSE_RE.exec(text);
      const closed = openFence.char === '$'
        ? MATH_FENCE_RE.test(text)
        : Boolean(closeMatch && closeMatch[1]![0] === openFence.char && closeMatch[1]!.length >= openFence.len);
      if (closed) { openFence = null; if (!isLast) commit(); }
    } else if (!text.trim()) {
      if (hasContent) { if (!isLast) commit(); else blockEnd = end; }
      else if (blocks.length === 0) { if (blockStart === null) blockStart = cursor; blockEnd = end; }
    } else {
      const opening = matchOpeningFence(text);
      if (opening || ATX_HEADING_RE.test(text)) {
        if (hasContent) commit();
        blockStart = cursor;
        blockEnd = end;
        hasContent = true;
        if (opening) openFence = opening;
        else if (!isLast) commit();
      } else {
        if (blockStart === null) blockStart = cursor;
        blockEnd = end;
        hasContent = true;
      }
    }
    if (isLast) break;
    cursor = nl + 1;
  }

  if (blockStart !== null) {
    blocks.push({ index: blocks.length, raw: draft.slice(blockStart, blockEnd), start: blockStart, end: blockEnd });
  } else {
    blocks.push(
      blocks.length > 0
        ? { index: blocks.length, raw: '', start: draft.length, end: draft.length }
        : { index: 0, raw: draft, start: 0, end: draft.length },
    );
  }
  return blocks;
}

export function findBlockIndexAtOffset(blocks: readonly LiveMarkdownBlock[], globalOffset: number): number {
  for (let i = blocks.length - 1; i >= 0; i--) if (globalOffset >= blocks[i]!.start) return i;
  return 0;
}

export function replaceBlockInDraft(
  draft: string,
  block: LiveMarkdownBlock,
  nextBlockRaw: string,
): { nextDraft: string; nextGlobalOffset: (localCursor: number) => number } {
  return {
    nextDraft: draft.slice(0, block.start) + nextBlockRaw + draft.slice(block.end),
    nextGlobalOffset: (localCursor: number) => block.start + Math.max(0, Math.min(localCursor, nextBlockRaw.length)),
  };
}
