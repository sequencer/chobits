/** As-you-type prose word completion controller, Markdown/code prose masking, and provisional-space settlement. */

const TAG_NAME = /[A-Za-z][A-Za-z0-9-]*/y;
const NON_PROSE_TOKEN = /[\\/@_=:{}[\]<>\d]|\p{Ll}\p{Lu}/u;
const WORD_SUFFIX = /[\p{L}\p{M}']+$/u;
const WORD_CONTINUES = /^[\p{L}\p{M}']/u;
const SPACE_ABSORBERS = /^[.,;:!?)\]}]/;
const MAX_PROSE_BUFFER = 20_000, MAX_PROSE_LINE = 1_000, BEFORE_LIMIT = 2_000, CACHE_LIMIT = 256;

function parseFenceRun(line: string, requiredChar?: string) {
  let indent = 0;
  while (indent < 4 && line[indent] === ' ') indent += 1;
  const ch = line[indent];
  if (indent > 3 || (requiredChar ? ch !== requiredChar : ch !== '`' && ch !== '~')) return null;
  let len = 0;
  while (line[indent + len] === ch) len += 1;
  return len >= 3 ? { char: ch!, len, rest: line.slice(indent + len) } : null;
}

function parseHtmlTag(text: string, i: number, n: number) {
  const isClose = text[i + 1] === '/';
  TAG_NAME.lastIndex = i + (isClose ? 2 : 1);
  const nm = TAG_NAME.exec(text);
  if (!nm) return null;
  let quote = '';
  for (let k = TAG_NAME.lastIndex; k < n; k += 1) {
    const ch = text[k];
    if (quote) { if (ch === quote) quote = ''; }
    else if (ch === '"' || ch === "'") quote = ch!;
    else if (ch === '>') return { end: k + 1, lname: nm[0].toLowerCase(), isClose, selfClosing: text[k - 1] === '/' };
    else if (ch === '<') return null;
  }
  return null;
}

/** Return a length-preserving copy of `text` with code fences, inline code, and HTML/XML replaced by spaces. */
export function maskNonProse(text: string): string {
  if (!text.includes('`') && !text.includes('<') && !text.includes('~~~')) return text;
  const n = text.length;
  const masked = new Uint8Array(n);
  let anyMasked = false, fenceChar = '', fenceLen = 0;
  const mark = (start: number, end: number) => { masked.fill(1, start, end); anyMasked = true; };

  for (let lineStart = 0; lineStart <= n; ) {
    const nl = text.indexOf('\n', lineStart);
    const lineEnd = nl < 0 ? n : nl;
    const line = text.slice(lineStart, lineEnd);
    if (fenceChar) {
      mark(lineStart, lineEnd);
      const close = parseFenceRun(line, fenceChar);
      if (close && close.len >= fenceLen && close.rest.trim().length === 0) { fenceChar = ''; fenceLen = 0; }
    } else {
      const open = parseFenceRun(line);
      if (open && !(open.char === '`' && open.rest.includes('`'))) {
        fenceChar = open.char;
        fenceLen = open.len;
        mark(lineStart, lineEnd);
      }
    }
    if (nl < 0) break;
    lineStart = nl + 1;
  }

  for (let i = 0; i < n; ) {
    if (masked[i]) { i += 1; continue; }
    const c = text[i];
    if (c === '`') {
      let runEnd = i;
      while (runEnd < n && text[runEnd] === '`') runEnd += 1;
      const runLen = runEnd - i;
      let close = -1;
      for (let k = runEnd; k < n; ) {
        if (masked[k] || text[k] !== '`') { k += 1; continue; }
        let e = k;
        while (e < n && text[e] === '`') e += 1;
        if (e - k === runLen) { close = e; break; }
        k = e;
      }
      if (close >= 0) { mark(i, close); i = close; } else i = runEnd;
    } else if (c === '<') {
      if (text.startsWith('<!--', i)) {
        const end = text.indexOf('-->', i + 4);
        const stop = end < 0 ? n : end + 3;
        mark(i, stop);
        i = stop;
        continue;
      }
      const tag = parseHtmlTag(text, i, n);
      if (!tag) { i += 1; continue; }
      let stop = tag.end;
      if (!tag.isClose && !tag.selfClosing) {
        for (let k = tag.end, depth = 1; k < n; ) {
          if (masked[k] || text[k] !== '<') { k += 1; continue; }
          const inner = parseHtmlTag(text, k, n);
          if (!inner) { k += 1; continue; }
          if (inner.lname === tag.lname) {
            if (inner.isClose && --depth === 0) { stop = inner.end; break; }
            if (!inner.isClose && !inner.selfClosing) depth += 1;
          }
          k = inner.end;
        }
      }
      mark(i, stop);
      i = stop;
    } else {
      i += 1;
    }
  }

  if (!anyMasked) return text;
  const out = new Array<string>(n);
  for (let p = 0; p < n; p += 1) out[p] = masked[p] && text[p] !== '\n' ? ' ' : text[p]!;
  return out.join('');
}

/** Whether `line[start, end)` is a completable prose word outside code, mentions, paths, and commands. */
export function isProseWord(line: string, maskedLine: string, start: number, end: number): boolean {
  if (start < 0 || end <= start || end > line.length || maskedLine.slice(start, end).trim().length === 0) return false;
  let tokenStart = start, tokenEnd = end;
  while (tokenStart > 0 && !/\s/.test(line[tokenStart - 1] ?? '')) tokenStart -= 1;
  while (tokenEnd < line.length && !/\s/.test(line[tokenEnd] ?? '')) tokenEnd += 1;
  if (NON_PROSE_TOKEN.test(line.slice(tokenStart, tokenEnd))) return false;
  const lead = line.trimStart();
  return !lead.startsWith('/') && !lead.startsWith('>') && !line.startsWith('->') && !line.startsWith('=>');
}

export class ProseSource {
  #text = '';
  #mask = '';
  #lineOffsets: number[] | null = null;

  isProse(fullText: string, lines: readonly string[], lineIdx: number, startCol: number, endCol: number): boolean {
    const line = lines[lineIdx];
    if (line === undefined || startCol < 0 || endCol > line.length) return false;
    this.#prepareMask(fullText);
    if (!this.#lineOffsets) {
      this.#lineOffsets = new Array<number>(lines.length);
      for (let i = 0, off = 0; i < lines.length; i += 1) { this.#lineOffsets[i] = off; off += (lines[i]?.length ?? 0) + 1; }
    }
    const base = this.#lineOffsets[lineIdx];
    return base !== undefined && this.isProseRange(fullText, base + startCol, base + endCol, line.length);
  }

  isProseRange(fullText: string, absStart: number, absEnd: number, lineLen: number): boolean {
    if (fullText.length > MAX_PROSE_BUFFER || lineLen > MAX_PROSE_LINE || absStart < 0 || absEnd <= absStart || absEnd > fullText.length) return false;
    this.#prepareMask(fullText);
    return this.#mask.slice(absStart, absEnd).trim().length > 0;
  }

  #prepareMask(fullText: string): void {
    if (this.#text === fullText) return;
    this.#text = fullText;
    this.#mask = maskNonProse(fullText);
    this.#lineOffsets = null;
  }
}

export interface WordCompletionQuery { before: string; prefix: string; }

/** Compute `{ before, prefix }` when `cursor` sits at line end right after a prose word prefix. */
export function extractWordCompletionQuery(text: string, cursor: number, prose: ProseSource = new ProseSource()): WordCompletionQuery | undefined {
  if (!text || cursor <= 0 || cursor > text.length) return undefined;
  const nextNl = text.indexOf('\n', cursor);
  if ((nextNl !== -1 && nextNl !== cursor) || (nextNl === -1 && cursor !== text.length)) return undefined;
  const lineStart = text.lastIndexOf('\n', cursor - 1) + 1;
  const fullLine = text.slice(lineStart, nextNl === -1 ? text.length : nextNl);
  const cursorCol = cursor - lineStart;
  if (WORD_CONTINUES.test(fullLine.slice(cursorCol))) return undefined;
  const match = WORD_SUFFIX.exec(fullLine.slice(0, cursorCol));
  if (!match) return undefined;
  const prefix = match[0], absWordStart = cursor - prefix.length;
  if (!isProseWord(fullLine, maskNonProse(fullLine), cursorCol - prefix.length, cursorCol) || !prose.isProseRange(text, absWordStart, cursor, fullLine.length)) {
    return undefined;
  }
  let before = text.slice(0, absWordStart);
  if (before.length > BEFORE_LIMIT) {
    let cut = before.length - BEFORE_LIMIT;
    const unit = before.charCodeAt(cut);
    if (unit >= 0xdc00 && unit <= 0xdfff) cut += 1;
    before = before.slice(cut);
  }
  return { before, prefix };
}

export interface ProvisionalSpaceState { readonly baseText: string; readonly spaceEnd: number; }

/** Settle a provisional Tab-inserted space when followed immediately by space or punctuation. */
export function settleProvisionalSpaceOnInput(
  provisional: ProvisionalSpaceState | null, nextValue: string, nextCursor: number,
): { value: string; cursor: number } | null {
  if (!provisional) return null;
  const { baseText, spaceEnd } = provisional;
  if (
    spaceEnd < 1 || baseText[spaceEnd - 1] !== ' ' ||
    nextValue.length !== baseText.length + 1 || nextCursor !== spaceEnd + 1 ||
    nextValue.slice(0, spaceEnd) !== baseText.slice(0, spaceEnd) ||
    nextValue.slice(spaceEnd + 1) !== baseText.slice(spaceEnd)
  ) return null;
  const ch = nextValue[spaceEnd] ?? '';
  if (ch === ' ') return { value: baseText, cursor: spaceEnd };
  if (SPACE_ABSORBERS.test(ch)) return { value: `${baseText.slice(0, spaceEnd - 1)}${ch}${baseText.slice(spaceEnd)}`, cursor: spaceEnd };
  return null;
}

export type WordCompleteFetcher = (before: string, prefix: string) => Promise<string | null>;
interface KeyedWordQuery extends WordCompletionQuery { readonly key: string; }

/** Single-flight, zero-flicker word completion controller with 256-entry cache and prefix projection. */
export class WordCompletionController {
  #fetchComplete: WordCompleteFetcher;
  readonly #listeners = new Set<() => void>();
  readonly #prose = new ProseSource();
  readonly #cache = new Map<string, string | null>();
  #scope = '';
  #generation = 0;
  #activeKey?: string;
  #queued?: KeyedWordQuery;
  #lastShown?: { before: string; word: string };
  #displayed?: { key: string; suffix: string | null };
  #dismissedKey?: string;

  constructor(fetchComplete: WordCompleteFetcher, onUpdate?: () => void) {
    this.#fetchComplete = fetchComplete;
    if (onUpdate) this.#listeners.add(onUpdate);
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => { this.#listeners.delete(listener); };
  };

  #notify(): void {
    for (const listener of this.#listeners) listener();
  }

  setFetcher(fetcher: WordCompleteFetcher): void { this.#fetchComplete = fetcher; }

  setScope(scope: string): void {
    if (this.#scope === scope) return;
    this.#scope = scope;
    this.#generation += 1;
    this.#cache.clear();
    this.#clear();
  }

  // Render can read the projected suffix without starting a request or publishing a selection.
  peek(query: WordCompletionQuery | undefined): string | null {
    if (!query) return null;
    const key = this.#key(query);
    if (this.#dismissedKey === key) return null;
    const cached = this.#cache.get(key);
    if (cached !== undefined) return cached;
    const shown = this.#lastShown;
    return shown && shown.before === query.before && shown.word.length > query.prefix.length &&
      shown.word.toLocaleLowerCase().startsWith(query.prefix.toLocaleLowerCase())
      ? shown.word.slice(query.prefix.length) : null;
  }

  request(query: WordCompletionQuery | undefined): string | null {
    this.#queued = undefined;
    if (!query) { this.#displayed = undefined; return null; }
    const key = this.#key(query);
    const suffix = this.peek(query);
    this.#displayed = { key, suffix };
    if (suffix) this.#lastShown = { before: query.before, word: query.prefix + suffix };
    if (this.#dismissedKey !== key && !this.#cache.has(key) && this.#activeKey !== key) {
      if (this.#activeKey !== undefined) this.#queued = { ...query, key };
      else void this.#run({ ...query, key });
    }
    return suffix;
  }

  getCompletion(text: string, cursor: number): string | null {
    return this.request(extractWordCompletionQuery(text, cursor, this.#prose));
  }

  dismissCurrent(text: string, cursor: number): void {
    const query = extractWordCompletionQuery(text, cursor, this.#prose);
    if (query) this.#dismissedKey = this.#key(query);
    this.#queued = this.#lastShown = this.#displayed = undefined;
    this.#notify();
  }

  reset(): void {
    this.#clear();
    this.#notify();
  }

  #clear(): void { this.#queued = this.#lastShown = this.#displayed = this.#dismissedKey = undefined; }

  #key(query: WordCompletionQuery): string {
    return `${this.#scope}\u0000${query.prefix}\u0000${query.before}`;
  }

  async #run(query: KeyedWordQuery): Promise<void> {
    this.#activeKey = query.key;
    const generation = this.#generation;
    let suffix: string | null = null;
    try { suffix = (await this.#fetchComplete(query.before, query.prefix)) || null; } catch { suffix = null; }
    if (this.#activeKey === query.key) this.#activeKey = undefined;
    const current = generation === this.#generation;
    if (current) {
      if (this.#cache.size >= CACHE_LIMIT) this.#cache.clear();
      this.#cache.set(query.key, suffix);
    }
    const queued = this.#queued;
    this.#queued = undefined;
    if (queued && !this.#cache.has(queued.key)) void this.#run(queued);
    if (current && this.#displayed?.key === query.key && this.#displayed.suffix !== suffix) this.#notify();
  }
}
