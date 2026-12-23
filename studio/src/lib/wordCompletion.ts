/**
 * As-you-type prose word completion controller, Markdown/code prose masking,
 * prefix projection, and provisional-space settlement.
 *
 * Adapted from `oh-my-pi` (`markdown-prose.ts`, `prose-gate.ts`, `word-completion.ts`, MIT License)
 * for Chobits Studio's `<textarea>` composers.
 */

const TAG_NAME = /[A-Za-z][A-Za-z0-9-]*/y;
const CODEISH_CHARACTERS = '\\/@_=:{}[]<>';
const CAMEL_CASE = /\p{Ll}\p{Lu}/u;
const WORD_SUFFIX = /[\p{L}\p{M}']+$/u;
const WORD_CONTINUES = /^[\p{L}\p{M}']/u;
const SPACE_ABSORBERS = /^[.,;:!?)\]}]/;

const MAX_PROSE_BUFFER_LENGTH = 20_000;
const MAX_PROSE_LINE_LENGTH = 1_000;
const BEFORE_LIMIT = 2_000;
const CACHE_LIMIT = 256;

function openingFence(line: string): { char: string; len: number } | null {
  let indent = 0;
  while (indent < 4 && indent < line.length && line[indent] === ' ') {
    indent += 1;
  }
  if (indent > 3) return null;
  const ch = line[indent];
  if (ch !== '`' && ch !== '~') return null;
  let len = 0;
  while (indent + len < line.length && line[indent + len] === ch) {
    len += 1;
  }
  if (len < 3) return null;
  if (ch === '`' && line.slice(indent + len).includes('`')) {
    return null;
  }
  return { char: ch, len };
}

function closesFence(line: string, fenceChar: string, fenceLen: number): boolean {
  let indent = 0;
  while (indent < 4 && indent < line.length && line[indent] === ' ') {
    indent += 1;
  }
  if (indent > 3) return false;
  let len = 0;
  while (indent + len < line.length && line[indent + len] === fenceChar) {
    len += 1;
  }
  if (len < fenceLen) return false;
  return line.slice(indent + len).trim().length === 0;
}

function backtickRunEnd(text: string, i: number, n: number): number {
  let j = i;
  while (j < n && text[j] === '`') j += 1;
  return j;
}

function findBacktickClose(
  text: string,
  from: number,
  n: number,
  runLen: number,
  masked: Uint8Array,
): number {
  let k = from;
  while (k < n) {
    if (masked[k]) {
      k += 1;
      continue;
    }
    if (text[k] === '`') {
      const e = backtickRunEnd(text, k, n);
      if (e - k === runLen) return e;
      k = e;
      continue;
    }
    k += 1;
  }
  return -1;
}

function findTagEnd(text: string, j: number, n: number): number {
  let quote = '';
  for (let k = j; k < n; k += 1) {
    const ch = text[k];
    if (quote) {
      if (ch === quote) quote = '';
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === '>') return k;
    if (ch === '<') return -1;
  }
  return -1;
}

function findMatchingClose(
  text: string,
  start: number,
  n: number,
  name: string,
  masked: Uint8Array,
): number {
  const lname = name.toLowerCase();
  let depth = 1;
  let k = start;
  while (k < n) {
    if (masked[k] || text[k] !== '<') {
      k += 1;
      continue;
    }
    let m = k + 1;
    let isClose = false;
    if (text[m] === '/') {
      isClose = true;
      m += 1;
    }
    TAG_NAME.lastIndex = m;
    const nm = TAG_NAME.exec(text);
    if (!nm) {
      k += 1;
      continue;
    }
    const gt = findTagEnd(text, TAG_NAME.lastIndex, n);
    if (gt < 0) {
      k += 1;
      continue;
    }
    if (nm[0].toLowerCase() === lname) {
      if (isClose) {
        depth -= 1;
        if (depth === 0) return gt + 1;
      } else if (text[gt - 1] !== '/') {
        depth += 1;
      }
    }
    k = gt + 1;
  }
  return -1;
}

function maskTagAt(text: string, i: number, n: number, masked: Uint8Array): number {
  if (text.startsWith('<!--', i)) {
    const end = text.indexOf('-->', i + 4);
    const stop = end < 0 ? n : end + 3;
    for (let p = i; p < stop; p += 1) masked[p] = 1;
    return stop;
  }
  let j = i + 1;
  let closing = false;
  if (text[j] === '/') {
    closing = true;
    j += 1;
  }
  TAG_NAME.lastIndex = j;
  const nm = TAG_NAME.exec(text);
  if (!nm) return i;
  const gt = findTagEnd(text, TAG_NAME.lastIndex, n);
  if (gt < 0) return i;
  const tagEnd = gt + 1;
  const selfClosing = text[gt - 1] === '/';
  for (let p = i; p < tagEnd; p += 1) masked[p] = 1;
  if (closing || selfClosing) return tagEnd;
  const close = findMatchingClose(text, tagEnd, n, nm[0], masked);
  if (close < 0) return tagEnd;
  for (let p = tagEnd; p < close; p += 1) masked[p] = 1;
  return close;
}

/**
 * Return a length-preserving copy of `text` where fenced code blocks, inline
 * code spans, and HTML/XML sections are replaced with spaces (newlines kept).
 */
export function maskNonProse(text: string): string {
  if (!text.includes('`') && !text.includes('<') && !text.includes('~~~')) {
    return text;
  }
  const n = text.length;
  const masked = new Uint8Array(n);

  let fenceChar = '';
  let fenceLen = 0;
  let lineStart = 0;
  while (lineStart <= n) {
    let nl = text.indexOf('\n', lineStart);
    if (nl < 0) nl = n;
    const line = text.slice(lineStart, nl);
    if (fenceChar) {
      for (let p = lineStart; p < nl; p += 1) masked[p] = 1;
      if (closesFence(line, fenceChar, fenceLen)) {
        fenceChar = '';
        fenceLen = 0;
      }
    } else {
      const fence = openingFence(line);
      if (fence) {
        fenceChar = fence.char;
        fenceLen = fence.len;
        for (let p = lineStart; p < nl; p += 1) masked[p] = 1;
      }
    }
    if (nl === n) break;
    lineStart = nl + 1;
  }

  let i = 0;
  while (i < n) {
    if (masked[i]) {
      i += 1;
      continue;
    }
    const c = text[i];
    if (c === '`') {
      const runEnd = backtickRunEnd(text, i, n);
      const close = findBacktickClose(text, runEnd, n, runEnd - i, masked);
      if (close >= 0) {
        for (let p = i; p < close; p += 1) masked[p] = 1;
        i = close;
      } else {
        i = runEnd;
      }
      continue;
    }
    if (c === '<') {
      const end = maskTagAt(text, i, n, masked);
      i = end > i ? end : i + 1;
      continue;
    }
    i += 1;
  }

  const arr = text.split('');
  for (let p = 0; p < n; p += 1) {
    if (masked[p] && arr[p] !== '\n') arr[p] = ' ';
  }
  return arr.join('');
}

function tokenAt(text: string, start: number, end: number): string {
  let tokenStart = start;
  while (tokenStart > 0 && !/\s/.test(text[tokenStart - 1] ?? '')) tokenStart -= 1;
  let tokenEnd = end;
  while (tokenEnd < text.length && !/\s/.test(text[tokenEnd] ?? '')) tokenEnd += 1;
  return text.slice(tokenStart, tokenEnd);
}

/**
 * Whether `line[start, end)` is a completable prose word: unmasked by `maskNonProse`,
 * not touching `@mentions`, paths, URLs, digits, or `camelCase`, and not on a
 * `/command`, `->`, `=>`, or `>` blockquote line.
 */
export function isProseWord(line: string, maskedLine: string, start: number, end: number): boolean {
  if (start < 0 || end <= start || end > line.length) return false;
  if (maskedLine.slice(start, end).trim().length === 0) return false;
  const token = tokenAt(line, start, end);
  for (const char of token) {
    if (CODEISH_CHARACTERS.includes(char)) return false;
  }
  if (CAMEL_CASE.test(token) || /\d/.test(token)) return false;
  const trimmedLead = line.trimStart();
  return (
    !trimmedLead.startsWith('/') &&
    !trimmedLead.startsWith('>') &&
    !line.startsWith('->') &&
    !line.startsWith('=>')
  );
}

export class ProseSource {
  #text = '';
  #mask = '';
  #lineOffsets: number[] = [];

  isProse(
    fullText: string,
    lines: readonly string[],
    lineIdx: number,
    startCol: number,
    endCol: number,
  ): boolean {
    if (fullText.length > MAX_PROSE_BUFFER_LENGTH || startCol < 0 || endCol <= startCol) {
      return false;
    }
    const line = lines[lineIdx];
    if (line === undefined || line.length > MAX_PROSE_LINE_LENGTH || endCol > line.length) {
      return false;
    }
    this.#prepare(fullText, lines);
    const lineOffset = this.#lineOffsets[lineIdx];
    if (lineOffset === undefined) return false;
    return this.#mask.slice(lineOffset + startCol, lineOffset + endCol).trim().length > 0;
  }

  #prepare(fullText: string, lines: readonly string[]): void {
    if (this.#text === fullText) return;
    this.#text = fullText;
    this.#mask = maskNonProse(fullText);
    this.#lineOffsets = new Array<number>(lines.length);
    let offset = 0;
    for (let i = 0; i < lines.length; i += 1) {
      this.#lineOffsets[i] = offset;
      offset += (lines[i]?.length ?? 0) + 1;
    }
  }
}

export interface WordCompletionQuery {
  before: string;
  prefix: string;
}

function truncateBeforeTail(text: string): string {
  if (text.length <= BEFORE_LIMIT) return text;
  let cut = text.length - BEFORE_LIMIT;
  const unit = text.charCodeAt(cut);
  if (unit >= 0xdc00 && unit <= 0xdfff) cut += 1;
  return text.slice(cut);
}

/**
 * Compute `{ before, prefix }` when `cursor` sits at the end of its line right
 * after a prose word prefix; returns `undefined` mid-line, inside code/mentions,
 * or when no word precedes the caret.
 */
export function extractWordCompletionQuery(
  text: string,
  cursor: number,
  prose: ProseSource = new ProseSource(),
): WordCompletionQuery | undefined {
  if (!text || cursor <= 0 || cursor > text.length) return undefined;
  const nextNl = text.indexOf('\n', cursor);
  if (nextNl !== -1 && nextNl !== cursor) return undefined;
  if (nextNl === -1 && cursor !== text.length) return undefined;

  const beforeSlices = text.slice(0, cursor).split('\n');
  const cursorLine = beforeSlices.length - 1;
  const lineHead = beforeSlices[cursorLine] ?? '';
  const cursorCol = lineHead.length;
  const lines = text.split('\n');
  const fullLine = lines[cursorLine] ?? '';

  if (WORD_CONTINUES.test(fullLine.slice(cursorCol))) return undefined;
  const match = WORD_SUFFIX.exec(lineHead);
  if (!match) return undefined;

  const prefix = match[0];
  const wordStartCol = cursorCol - prefix.length;
  if (!isProseWord(fullLine, maskNonProse(fullLine), wordStartCol, cursorCol)) {
    return undefined;
  }
  if (!prose.isProse(text, lines, cursorLine, wordStartCol, cursorCol)) {
    return undefined;
  }

  const absWordStart = cursor - prefix.length;
  return {
    before: truncateBeforeTail(text.slice(0, absWordStart)),
    prefix,
  };
}

export interface ProvisionalSpaceState {
  /** Expected full draft value right after Tab inserted `${suffix} `. */
  readonly baseText: string;
  /** Caret offset right after the provisional trailing space. */
  readonly spaceEnd: number;
}

/**
 * Settle a provisional trailing space added by a `Tab` word-accept when the user
 * immediately types a single character (` ` drops the duplicate space; punctuation
 * like `.`, `,`, `?`, `!`, `:`, `;`, `)` replaces the provisional space).
 */
export function settleProvisionalSpaceOnInput(
  provisional: ProvisionalSpaceState | null,
  nextValue: string,
  nextCursor: number,
): { value: string; cursor: number } | null {
  if (!provisional) return null;
  const { baseText, spaceEnd } = provisional;
  if (
    spaceEnd < 1 ||
    baseText[spaceEnd - 1] !== ' ' ||
    nextValue.length !== baseText.length + 1 ||
    nextCursor !== spaceEnd + 1
  ) {
    return null;
  }
  if (
    nextValue.slice(0, spaceEnd) !== baseText.slice(0, spaceEnd) ||
    nextValue.slice(spaceEnd + 1) !== baseText.slice(spaceEnd)
  ) {
    return null;
  }
  const typedChar = nextValue[spaceEnd] ?? '';
  if (typedChar === ' ') {
    return { value: baseText, cursor: spaceEnd };
  }
  if (SPACE_ABSORBERS.test(typedChar)) {
    const replaced = `${baseText.slice(0, spaceEnd - 1)}${typedChar}${baseText.slice(spaceEnd)}`;
    return { value: replaced, cursor: spaceEnd };
  }
  return null;
}

export type WordCompleteFetcher = (
  before: string,
  prefix: string,
) => Promise<string | null>;

interface KeyedWordQuery extends WordCompletionQuery {
  readonly key: string;
}

/**
 * Single-flight, zero-flicker word completion state machine:
 * - Answers synchronously from an in-memory cache (`256` entries)
 * - Projects the remaining tail of the last shown word while typing matching letters
 * - Keeps at most 1 backend request in flight and queues only the latest query
 */
export class WordCompletionController {
  readonly #fetchComplete: WordCompleteFetcher;
  readonly #onUpdate: () => void;
  readonly #prose = new ProseSource();
  readonly #cache = new Map<string, string | null>();
  #scope = '';
  #generation = 0;
  #activeKey: string | undefined;
  #queued: KeyedWordQuery | undefined;
  #lastShown: { before: string; word: string } | undefined;
  #displayed: { key: string; suffix: string | null } | undefined;
  #dismissedKey: string | undefined;

  constructor(fetchComplete: WordCompleteFetcher, onUpdate: () => void) {
    this.#fetchComplete = fetchComplete;
    this.#onUpdate = onUpdate;
  }

  setScope(scope: string): void {
    if (this.#scope === scope) return;
    this.#scope = scope;
    this.#generation += 1;
    this.#cache.clear();
    this.#queued = undefined;
    this.#lastShown = undefined;
    this.#displayed = undefined;
    this.#dismissedKey = undefined;
  }

  getCompletion(text: string, cursor: number): string | null {
    const query = this.#buildQuery(text, cursor);
    if (!query) {
      this.#displayed = undefined;
      return null;
    }
    if (this.#dismissedKey === query.key) {
      this.#displayed = { key: query.key, suffix: null };
      return null;
    }
    if (!this.#cache.has(query.key)) {
      this.#schedule(query);
    }
    const cached = this.#cache.get(query.key);
    const suffix = cached !== undefined ? cached : this.#project(query);
    this.#displayed = { key: query.key, suffix };
    if (suffix) {
      this.#lastShown = { before: query.before, word: query.prefix + suffix };
    }
    return suffix;
  }

  dismissCurrent(text: string, cursor: number): void {
    const query = this.#buildQuery(text, cursor);
    if (query) {
      this.#dismissedKey = query.key;
    }
    this.#lastShown = undefined;
    this.#displayed = undefined;
  }

  reset(): void {
    this.#queued = undefined;
    this.#lastShown = undefined;
    this.#displayed = undefined;
    this.#dismissedKey = undefined;
  }

  #buildQuery(text: string, cursor: number): KeyedWordQuery | undefined {
    const raw = extractWordCompletionQuery(text, cursor, this.#prose);
    if (!raw) return undefined;
    return {
      ...raw,
      key: `${this.#scope}\u0000${raw.prefix}\u0000${raw.before}`,
    };
  }

  #project(query: KeyedWordQuery): string | null {
    const shown = this.#lastShown;
    if (!shown || shown.before !== query.before || shown.word.length <= query.prefix.length) {
      return null;
    }
    if (!shown.word.toLocaleLowerCase().startsWith(query.prefix.toLocaleLowerCase())) {
      return null;
    }
    return shown.word.slice(query.prefix.length);
  }

  #schedule(query: KeyedWordQuery): void {
    if (this.#activeKey === query.key || this.#queued?.key === query.key) return;
    if (this.#activeKey !== undefined) {
      this.#queued = query;
      return;
    }
    void this.#run(query);
  }

  async #run(query: KeyedWordQuery): Promise<void> {
    this.#activeKey = query.key;
    const generation = this.#generation;
    let suffix: string | null = null;
    try {
      suffix = (await this.#fetchComplete(query.before, query.prefix)) || null;
    } catch {
      suffix = null;
    }
    if (this.#activeKey === query.key) {
      this.#activeKey = undefined;
    }
    const current = generation === this.#generation;
    if (current) {
      if (this.#cache.size >= CACHE_LIMIT) {
        this.#cache.clear();
      }
      this.#cache.set(query.key, suffix);
    }
    const queued = this.#queued;
    this.#queued = undefined;
    if (queued && !this.#cache.has(queued.key)) {
      void this.#run(queued);
    }
    const displayed = this.#displayed;
    if (
      current &&
      displayed?.key === query.key &&
      displayed.suffix !== suffix
    ) {
      this.#onUpdate();
    }
  }
}
