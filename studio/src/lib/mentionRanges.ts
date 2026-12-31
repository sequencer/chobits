const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const FENCE_CLOSE_RE = /^ {0,3}(`{3,}|~{3,})[ \t]*$/;

export function findMarkdownCodeRanges(text: string): Array<[number, number]> {
  if (!text || (!text.includes('`') && !text.includes('~'))) return [];
  const ranges: Array<[number, number]> = [];
  let fenceChar: '`' | '~' | null = null, fenceLen = 0, fenceStart = 0;

  for (let pos = 0; pos < text.length; ) {
    const nl = text.indexOf('\n', pos);
    const lineEnd = nl === -1 ? text.length : nl + 1;
    let trimEnd = nl === -1 ? text.length : nl;
    if (trimEnd > pos && text[trimEnd - 1] === '\r') trimEnd--;
    const line = text.slice(pos, trimEnd);
    if (fenceChar !== null) {
      const m = FENCE_CLOSE_RE.exec(line);
      if (m?.[1] && m[1][0] === fenceChar && m[1].length >= fenceLen) { ranges.push([fenceStart, lineEnd]); fenceChar = null; }
    } else {
      const m = FENCE_OPEN_RE.exec(line);
      if (m?.[1] && (m[1][0] !== '`' || !(m[2] ?? '').includes('`'))) {
        fenceChar = m[1][0] as '`' | '~'; fenceLen = m[1].length; fenceStart = pos;
      }
    }
    pos = lineEnd;
  }
  if (fenceChar !== null) ranges.push([fenceStart, text.length]);

  const fenceCount = ranges.length;
  for (let fenceIdx = 0, idx = text.indexOf('`'); idx !== -1; ) {
    while (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![1]) fenceIdx++;
    if (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![0]) { idx = text.indexOf('`', ranges[fenceIdx]![1]); continue; }
    const runStart = idx;
    while (idx < text.length && text[idx] === '`') idx++;
    const openLen = idx - runStart;
    const limit = fenceIdx < fenceCount ? ranges[fenceIdx]![0] : text.length;
    let closedEnd = -1;
    for (let s = text.indexOf('`', idx); s !== -1 && s < limit; s = text.indexOf('`', s)) {
      const closeStart = s;
      while (s < limit && text[s] === '`') s++;
      if (s - closeStart === openLen) { closedEnd = s; break; }
    }
    if (closedEnd !== -1) ranges.push([runStart, closedEnd]);
    idx = text.indexOf('`', closedEnd !== -1 ? closedEnd : idx);
  }
  return ranges.sort((a, b) => a[0] - b[0]);
}

// Ignore the same quote lines in the preview and on the wire.
export function mentionExcludedRanges(text: string): Array<[number, number]> {
  const ranges = findMarkdownCodeRanges(text);
  for (const match of text.matchAll(/^[^\S\r\n]*>.*$/gm)) {
    ranges.push([match.index, match.index + match[0].length]);
  }
  return ranges.sort((a, b) => a[0] - b[0]);
}
