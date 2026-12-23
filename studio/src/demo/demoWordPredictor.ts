/**
 * Demo-only in-browser Norvig WebPrior decoder and per-persona interpolated
 * N-gram word completion engine.
 *
 * Adapted from `oh-my-pi` (`crates/predict/src/ngram`, MIT License) solely for
 * Studio's static browser sandbox (`vite --mode demo`). Dynamically imports
 * `./demoWebPriorData` so production `studio/dist` bundles include 0 bytes.
 */

import { isProseWord, maskNonProse } from '../lib/wordCompletion';

const DMW2_MAGIC = 'DMW2';
const BLOCK_SIZE = 64;
const MAX_GAP = 64;

// Interpolated absolute-discounting chain hyperparameters (matching server `Params::default()`).
const MU1 = 10_000.0;
const D2 = 0.9;
const MU2 = 2.0;
const D3 = 0.9;
const MU3 = 2.0;
const WEB_BIGRAM = 1.0;
const TOP_K = 6;
const MIN_PERSONAL_COUNT = 2;
const CASE_PRIOR = 0.97;
const CASE_STRENGTH = 2.0;
const CACHE_WEIGHT = 0.5;
const CACHE_DECAY = 500.0;
const CACHE_CONTEXT_BOOST = 4.0;
const CACHE_WINDOW = 4_000;
const SESSION_WEIGHT = 0.02;
const SESSION_CAPACITY = 20;
const SHOW_THRESHOLD = 0.15;
const PASTE_HYDRATE_WEIGHT = 0.6;

const WORD_CHAR_RE = /^[\p{L}\p{M}']$/u;
const VALID_PREFIX_RE = /^[\p{L}\p{M}']+$/u;
const WORD_SCAN_RE = /[\p{L}\p{M}']+/gu;
const CAMEL_ASCII_RE = /[a-z][A-Z]/;

const B64_LUT = (() => {
  const lut = new Int16Array(128).fill(-1);
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  for (let i = 0; i < alphabet.length; i += 1) {
    lut[alphabet.charCodeAt(i)] = i;
  }
  return lut;
})();

function decodeBase64(b64: string): Uint8Array {
  let len = b64.length;
  while (len > 0 && b64.charCodeAt(len - 1) === 61 /* '=' */) {
    len -= 1;
  }
  const outLen = Math.floor((len * 3) / 4);
  const out = new Uint8Array(outLen);
  let outPos = 0;
  let acc = 0;
  let bits = 0;
  for (let i = 0; i < len; i += 1) {
    const code = b64.charCodeAt(i);
    if (code >= 128) continue;
    const val = B64_LUT[code]!;
    if (val < 0) continue;
    acc = (acc << 6) | val;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out[outPos] = (acc >> bits) & 0xff;
      outPos += 1;
    }
  }
  return outPos === outLen ? out : out.subarray(0, outPos);
}

class VarintCursor {
  pos: number;
  readonly bytes: Uint8Array;

  constructor(bytes: Uint8Array, start: number) {
    this.bytes = bytes;
    this.pos = start;
  }

  next(): number {
    let result = 0;
    let shift = 0;
    while (true) {
      const byte = this.bytes[this.pos]!;
      this.pos += 1;
      result |= (byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) return result >>> 0;
      shift += 7;
    }
  }
}

export class DemoWebPrior {
  readonly numWords: number;
  readonly bosId: number;
  readonly words: readonly string[];
  readonly p0: Float32Array;
  readonly p0Cum: Float64Array;
  readonly blockMaxP0: Float32Array;
  readonly slotOfWord: Int32Array;
  readonly rowStart: Uint32Array;
  readonly followers: Uint16Array;
  readonly probs: Float32Array;
  readonly covered: Float32Array;

  private constructor(init: {
    numWords: number;
    words: string[];
    p0: Float32Array;
    p0Cum: Float64Array;
    blockMaxP0: Float32Array;
    slotOfWord: Int32Array;
    rowStart: Uint32Array;
    followers: Uint16Array;
    probs: Float32Array;
    covered: Float32Array;
  }) {
    this.numWords = init.numWords;
    this.bosId = init.numWords;
    this.words = init.words;
    this.p0 = init.p0;
    this.p0Cum = init.p0Cum;
    this.blockMaxP0 = init.blockMaxP0;
    this.slotOfWord = init.slotOfWord;
    this.rowStart = init.rowStart;
    this.followers = init.followers;
    this.probs = init.probs;
    this.covered = init.covered;
  }

  static decode(bytes: Uint8Array): DemoWebPrior {
    if (bytes.byteLength < 32) {
      throw new Error('DemoWebPrior: header truncated');
    }
    const magic = String.fromCharCode(bytes[0]!, bytes[1]!, bytes[2]!, bytes[3]!);
    if (magic !== DMW2_MAGIC) {
      throw new Error(`DemoWebPrior: unexpected magic ${magic}`);
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const numWords = view.getUint32(4, true);
    const numContexts = view.getUint32(8, true);
    const numRows = view.getUint32(12, true);
    const wordsByteLen = view.getUint32(16, true);
    const ctxByteLen = view.getUint32(20, true);
    const lenByteLen = view.getUint32(24, true);
    const followerByteLen = view.getUint32(28, true);

    let offset = 32;
    const wordsEnd = offset + wordsByteLen;
    const p0Start = wordsEnd;
    const ctxStart = p0Start + numWords;
    const lenStart = ctxStart + ctxByteLen;
    const followerStart = lenStart + lenByteLen;
    const probStart = followerStart + followerByteLen;
    if (probStart + numRows > bytes.byteLength) {
      throw new Error('DemoWebPrior: payload truncated');
    }

    // 1. Front-coded UTF-8 word list
    const decoder = new TextDecoder('utf-8');
    const scratch = new Uint8Array(256);
    const words = new Array<string>(numWords);
    let wPos = offset;
    for (let i = 0; i < numWords; i += 1) {
      const shared = bytes[wPos]!;
      const suffixLen = bytes[wPos + 1]!;
      wPos += 2;
      scratch.set(bytes.subarray(wPos, wPos + suffixLen), shared);
      wPos += suffixLen;
      words[i] = decoder.decode(scratch.subarray(0, shared + suffixLen));
    }

    // 2. Unigram prior p0, cumulative sum p0Cum, and 64-word block maxima
    const lutP0 = new Float64Array(256);
    for (let q = 0; q < 256; q += 1) {
      lutP0[q] = Math.exp(-q * (18.0 / 255.0));
    }
    let rawTotalP0 = 0;
    for (let i = 0; i < numWords; i += 1) {
      rawTotalP0 += lutP0[bytes[p0Start + i]!]!;
    }
    const invTotalP0 = rawTotalP0 > 0 ? 1.0 / rawTotalP0 : 0;
    const p0 = new Float32Array(numWords);
    const p0Cum = new Float64Array(numWords + 1);
    const numBlocks = Math.ceil(numWords / BLOCK_SIZE);
    const blockMaxP0 = new Float32Array(numBlocks);
    let cum = 0;
    for (let i = 0; i < numWords; i += 1) {
      const val = lutP0[bytes[p0Start + i]!]! * invTotalP0;
      const fval = Math.fround(val);
      p0[i] = fval;
      cum += fval;
      p0Cum[i + 1] = cum;
      const blk = i >>> 6;
      if (fval > blockMaxP0[blk]!) {
        blockMaxP0[blk] = fval;
      }
    }

    // 3. Bigram contexts, lengths, followers, probabilities, and exact covered mass
    const lutProb = new Float32Array(256);
    for (let q = 0; q < 256; q += 1) {
      lutProb[q] = Math.exp(-q * (7.5 / 255.0));
    }
    const slotOfWord = new Int32Array(numWords + 1).fill(-1);
    const rowStart = new Uint32Array(numContexts + 1);
    const followers = new Uint16Array(numRows);
    const probs = new Float32Array(numRows);
    const covered = new Float32Array(numContexts);

    const ctxCur = new VarintCursor(bytes, ctxStart);
    const lenCur = new VarintCursor(bytes, lenStart);
    const folCur = new VarintCursor(bytes, followerStart);

    let cid = 0;
    let row = 0;
    for (let s = 0; s < numContexts; s += 1) {
      const deltaC = ctxCur.next();
      cid = s === 0 ? deltaC : cid + deltaC;
      slotOfWord[cid] = s;
      rowStart[s] = row;
      const rLen = lenCur.next();
      let fid = 0;
      let mass = 0;
      for (let j = 0; j < rLen; j += 1) {
        const deltaF = folCur.next();
        fid = j === 0 ? deltaF : fid + deltaF;
        const p = lutProb[bytes[probStart + row + j]!]!;
        followers[row + j] = fid;
        probs[row + j] = p;
        mass += p;
      }
      if (mass > 0.995) {
        const scale = 0.995 / mass;
        let scaledMass = 0;
        for (let j = 0; j < rLen; j += 1) {
          const sp = Math.fround(probs[row + j]! * scale);
          probs[row + j] = sp;
          scaledMass += sp;
        }
        covered[s] = Math.min(0.995, scaledMass);
      } else {
        covered[s] = mass;
      }
      row += rLen;
    }
    rowStart[numContexts] = row;

    return new DemoWebPrior({
      numWords,
      words,
      p0,
      p0Cum,
      blockMaxP0,
      slotOfWord,
      rowStart,
      followers,
      probs,
      covered,
    });
  }

  lowerBound(key: string): number {
    let lo = 0;
    let hi = this.numWords;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.words[mid]! < key) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    return lo;
  }

  findWord(word: string): number {
    const at = this.lowerBound(word);
    return at < this.numWords && this.words[at] === word ? at : -1;
  }

  wordRange(prefix: string): [number, number] {
    const lo = this.lowerBound(prefix);
    let a = lo;
    let b = this.numWords;
    while (a < b) {
      const mid = (a + b) >>> 1;
      if (this.words[mid]!.startsWith(prefix)) {
        a = mid + 1;
      } else {
        b = mid;
      }
    }
    return [lo, a];
  }

  lowerRow(slot: number, minFollowerId: number): number {
    let lo = this.rowStart[slot]!;
    let hi = this.rowStart[slot + 1]!;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.followers[mid]! < minFollowerId) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    return lo;
  }

  probOf(slot: number, followerId: number): number {
    if (slot < 0 || followerId >= this.numWords) return 0;
    const end = this.rowStart[slot + 1]!;
    const at = this.lowerRow(slot, followerId);
    return at < end && this.followers[at] === followerId ? this.probs[at]! : 0;
  }

  topUnigramsInRange(wlo: number, whi: number, k: number, outIds: number[]): void {
    outIds.length = 0;
    if (wlo >= whi || k <= 0) return;
    const topScores: number[] = [];
    let minScore = 0;

    const consider = (id: number, score: number) => {
      if (outIds.length === k && score <= minScore) return;
      let pos = outIds.length;
      if (pos < k) {
        outIds.push(id);
        topScores.push(score);
      } else {
        pos = k - 1;
        outIds[pos] = id;
        topScores[pos] = score;
      }
      while (pos > 0 && topScores[pos]! > topScores[pos - 1]!) {
        const tmpS = topScores[pos - 1]!;
        topScores[pos - 1] = topScores[pos]!;
        topScores[pos] = tmpS;
        const tmpI = outIds[pos - 1]!;
        outIds[pos - 1] = outIds[pos]!;
        outIds[pos] = tmpI;
        pos -= 1;
      }
      minScore = outIds.length === k ? topScores[k - 1]! : 0;
    };

    const startBlock = wlo >>> 6;
    const endBlock = (whi - 1) >>> 6;
    for (let blk = startBlock; blk <= endBlock; blk += 1) {
      if (outIds.length === k && this.blockMaxP0[blk]! <= minScore) {
        continue;
      }
      const from = Math.max(wlo, blk << 6);
      const to = Math.min(whi, (blk + 1) << 6);
      for (let i = from; i < to; i += 1) {
        consider(i, this.p0[i]!);
      }
    }
  }
}

let resolvedPrior: DemoWebPrior | null = null;
let priorPromise: Promise<DemoWebPrior> | null = null;

export function loadDemoWebPrior(): Promise<DemoWebPrior> {
  if (resolvedPrior) return Promise.resolve(resolvedPrior);
  if (!priorPromise) {
    priorPromise = import('./demoWebPriorData').then((mod) => {
      const bytes = decodeBase64(mod.DEMO_WEB_PRIOR_B64);
      const decoded = DemoWebPrior.decode(bytes);
      resolvedPrior = decoded;
      return decoded;
    });
  }
  return priorPromise;
}

export function preloadDemoWebPrior(): void {
  void loadDemoWebPrior().catch(() => {
    // Non-fatal in constrained test mocks
  });
}

type SlotKind = 'none' | 'bos' | 'word';

interface LeftContext {
  uKind: SlotKind;
  uWord: string;
  vKind: SlotKind;
  vWord: string;
}

function isWordChar(ch: string): boolean {
  return ch === "'" || WORD_CHAR_RE.test(ch);
}

function isSoftWrap(ch: string): boolean {
  return (
    ch === '(' ||
    ch === ')' ||
    ch === '"' ||
    ch === '*' ||
    ch === '\u201C' ||
    ch === '\u201D' ||
    ch === '\u2018' ||
    ch === '\u2019'
  );
}

function classifyGap(gap: string): 'join' | 'stop' | 'break' {
  let kind: 'join' | 'stop' = 'join';
  for (const ch of gap) {
    if (
      ch === ' ' ||
      ch === '\t' ||
      ch === ',' ||
      ch === ';' ||
      ch === '-' ||
      ch === '\u2013' ||
      ch === '\u2014' ||
      isSoftWrap(ch)
    ) {
      continue;
    }
    if (ch === '\n' || ch === '.' || ch === '!' || ch === '?' || ch === ':') {
      kind = 'stop';
      continue;
    }
    return 'break';
  }
  return kind;
}

function gapStart(text: string, end: number): number {
  let idx = end;
  let steps = 0;
  while (idx > 0 && steps < MAX_GAP) {
    const ch = text[idx - 1]!;
    if (isWordChar(ch)) break;
    idx -= 1;
    steps += 1;
  }
  return idx;
}

function wordEndingAt(text: string, end: number): { start: number; lower: string } | null {
  let start = end;
  while (start > 0 && isWordChar(text[start - 1]!)) {
    start -= 1;
  }
  while (start < end && text[start] === "'") start += 1;
  while (end > start && text[end - 1] === "'") end -= 1;
  if (start >= end) return null;
  if (start > 0) {
    const before = text[start - 1]!;
    if (before !== ' ' && before !== '\t' && before !== '\n' && before !== '-' && !isSoftWrap(before)) {
      return null;
    }
  }
  const raw = text.slice(start, end);
  if (CAMEL_ASCII_RE.test(raw)) return null;
  return { start, lower: raw.toLowerCase() };
}

export function contextBefore(text: string, end: number): LeftContext {
  const g1 = gapStart(text, end);
  if (g1 === 0) {
    return { uKind: 'none', uWord: '', vKind: 'bos', vWord: '' };
  }
  const gap1 = classifyGap(text.slice(g1, end));
  if (gap1 === 'break') {
    return { uKind: 'none', uWord: '', vKind: 'none', vWord: '' };
  }
  if (gap1 === 'stop') {
    return { uKind: 'none', uWord: '', vKind: 'bos', vWord: '' };
  }
  const prev = wordEndingAt(text, g1);
  if (!prev) {
    return { uKind: 'none', uWord: '', vKind: 'none', vWord: '' };
  }
  const g2 = gapStart(text, prev.start);
  if (g2 === 0) {
    return { uKind: 'bos', uWord: '', vKind: 'word', vWord: prev.lower };
  }
  const gap2 = classifyGap(text.slice(g2, prev.start));
  if (gap2 === 'break') {
    return { uKind: 'none', uWord: '', vKind: 'word', vWord: prev.lower };
  }
  if (gap2 === 'stop') {
    return { uKind: 'bos', uWord: '', vKind: 'word', vWord: prev.lower };
  }
  const prev2 = wordEndingAt(text, g2);
  if (!prev2) {
    return { uKind: 'none', uWord: '', vKind: 'word', vWord: prev.lower };
  }
  return { uKind: 'word', uWord: prev2.lower, vKind: 'word', vWord: prev.lower };
}

function caseTail(surface: string): string {
  if (!surface) return '';
  const first = surface[0]!;
  return first.toLowerCase() + surface.slice(1);
}

function isAllCapsPrefix(typed: string): boolean {
  let letters = 0;
  for (const ch of typed) {
    const lo = ch.toLowerCase();
    const hi = ch.toUpperCase();
    if (lo !== hi) {
      if (ch !== hi) return false;
      letters += 1;
    }
  }
  return letters >= 2;
}

function plainSuffix(rest: string, typed: string): string {
  return isAllCapsPrefix(typed) ? rest.toUpperCase() : rest;
}

interface CandidateEntry {
  id: number; // -1 for prompt-local unlisted span
  localSurface: string;
  c2: number;
  pw: number;
  c3: number;
  cache: number;
  session: number;
  score: number;
}

export interface WordPredictionResult {
  suffix?: string;
  confidence: number;
}

export class DemoPersonaPredictor {
  private readonly web: DemoWebPrior;
  private readonly extraWords: string[] = [];
  private readonly extraLookup = new Map<string, number>();
  private readonly unigramCount = new Map<number, number>();
  private readonly rawCount = new Map<number, number>();
  private totalUnigrams = 0;
  private readonly followers = new Map<number, Map<number, number>>();
  private readonly followerTotal = new Map<number, number>();
  private readonly trigrams = new Map<string, Map<number, number>>();
  private readonly trigramTotal = new Map<string, number>();
  private readonly caseTails = new Map<number, Map<string, number>>();
  private readonly sessionQueue: number[][] = [];
  private readonly sessionCounts = new Map<number, number>();
  private readonly topBuf: number[] = [];

  constructor(web: DemoWebPrior) {
    this.web = web;
  }

  private wordOf(id: number): string {
    if (id < this.web.numWords) return this.web.words[id]!;
    if (id === this.web.bosId) return '<s>';
    return this.extraWords[id - this.web.numWords - 1] ?? '';
  }

  private resolveSlot(kind: SlotKind, word: string): number {
    if (kind === 'none') return -1;
    if (kind === 'bos') return this.web.bosId;
    const webId = this.web.findWord(word);
    if (webId >= 0) return webId;
    return this.extraLookup.get(word) ?? -1;
  }

  private internWord(lower: string): number {
    const webId = this.web.findWord(lower);
    if (webId >= 0) return webId;
    const existing = this.extraLookup.get(lower);
    if (existing !== undefined) return existing;
    const id = this.web.numWords + 1 + this.extraWords.length;
    this.extraWords.push(lower);
    this.extraLookup.set(lower, id);
    return id;
  }

  private isEligible(id: number): boolean {
    if (id < this.web.numWords) return true;
    return (this.rawCount.get(id) ?? 0) >= MIN_PERSONAL_COUNT;
  }

  private p0Of(id: number): number {
    return id >= 0 && id < this.web.numWords ? this.web.p0[id]! : 0;
  }

  observe(text: string, weight = 1.0): void {
    if (!text || weight <= 0) return;
    const masked = maskNonProse(text);
    const sessionIds: number[] = [];

    let lineStart = 0;
    while (lineStart <= text.length) {
      let nl = text.indexOf('\n', lineStart);
      if (nl < 0) nl = text.length;
      const line = text.slice(lineStart, nl);
      const maskedLine = masked.slice(lineStart, nl);

      WORD_SCAN_RE.lastIndex = 0;
      let match: RegExpExecArray | null;
      while ((match = WORD_SCAN_RE.exec(line)) !== null) {
        let wStart = match.index;
        let wEnd = wStart + match[0].length;
        while (wStart < wEnd && line[wStart] === "'") wStart += 1;
        while (wEnd > wStart && line[wEnd - 1] === "'") wEnd -= 1;
        if (wEnd - wStart < 2) continue;
        if (!isProseWord(line, maskedLine, wStart, wEnd)) continue;

        const surface = line.slice(wStart, wEnd);
        const lower = surface.toLowerCase();
        if (lower.length !== surface.length) continue;

        const wid = this.internWord(lower);
        this.unigramCount.set(wid, (this.unigramCount.get(wid) ?? 0) + weight);
        this.rawCount.set(wid, (this.rawCount.get(wid) ?? 0) + 1);
        this.totalUnigrams += weight;
        sessionIds.push(wid);

        const tail = caseTail(surface);
        if (tail !== lower) {
          let tailMap = this.caseTails.get(wid);
          if (!tailMap) {
            tailMap = new Map();
            this.caseTails.set(wid, tailMap);
          }
          tailMap.set(tail, (tailMap.get(tail) ?? 0) + weight);
        }

        const globalStart = lineStart + wStart;
        const left = contextBefore(text, globalStart);
        const vid = this.resolveSlot(left.vKind, left.vWord);
        if (vid >= 0) {
          let fmap = this.followers.get(vid);
          if (!fmap) {
            fmap = new Map();
            this.followers.set(vid, fmap);
          }
          fmap.set(wid, (fmap.get(wid) ?? 0) + weight);
          this.followerTotal.set(vid, (this.followerTotal.get(vid) ?? 0) + weight);

          const uid = this.resolveSlot(left.uKind, left.uWord);
          if (uid >= 0) {
            const pairKey = `${uid}:${vid}`;
            let tmap = this.trigrams.get(pairKey);
            if (!tmap) {
              tmap = new Map();
              this.trigrams.set(pairKey, tmap);
            }
            tmap.set(wid, (tmap.get(wid) ?? 0) + weight);
            this.trigramTotal.set(pairKey, (this.trigramTotal.get(pairKey) ?? 0) + weight);
          }
        }
      }

      if (nl === text.length) break;
      lineStart = nl + 1;
    }

    if (sessionIds.length > 0) {
      for (const id of sessionIds) {
        this.sessionCounts.set(id, (this.sessionCounts.get(id) ?? 0) + 1);
      }
      this.sessionQueue.push(sessionIds);
      while (this.sessionQueue.length > SESSION_CAPACITY) {
        const evicted = this.sessionQueue.shift()!;
        for (const id of evicted) {
          const cur = (this.sessionCounts.get(id) ?? 0) - 1;
          if (cur <= 0) {
            this.sessionCounts.delete(id);
          } else {
            this.sessionCounts.set(id, cur);
          }
        }
      }
    }
  }

  private caseProb(id: number, tail: string, plain: boolean, prior: number): number {
    const tailMap = this.caseTails.get(id);
    if (!tailMap) return prior;
    let customSum = 0;
    let exact = 0;
    for (const [form, cnt] of tailMap.entries()) {
      customSum += cnt;
      if (!plain && form === tail) exact = cnt;
    }
    const c1 = this.unigramCount.get(id) ?? 0;
    const matched = plain ? Math.max(0, c1 - customSum) : exact;
    return (matched + CASE_STRENGTH * prior) / (c1 + CASE_STRENGTH);
  }

  private projectWordSuffix(id: number, typed: string, tail: string): string {
    const word = this.wordOf(id);
    const tailMap = this.caseTails.get(id);
    if (tailMap) {
      const c1 = this.unigramCount.get(id) ?? 0;
      let customSum = 0;
      let bestForm = '';
      let bestCount = 0;
      for (const [form, cnt] of tailMap.entries()) {
        customSum += cnt;
        if (form.startsWith(tail) && cnt > bestCount) {
          bestForm = form;
          bestCount = cnt;
        }
      }
      if (bestForm) {
        if (tail !== word.slice(0, tail.length)) {
          return bestForm.slice(typed.length);
        }
        const plainMass = Math.max(0, c1 - customSum) + CASE_STRENGTH * CASE_PRIOR;
        if (bestCount > plainMass) {
          return bestForm.slice(typed.length);
        }
      }
    }
    return plainSuffix(word.slice(typed.length), typed);
  }

  private interp(
    cv: number,
    tv: number,
    cuv: number,
    tuv: number,
    webSlot: number,
    webCovered: number,
    c1: number,
    p0: number,
    pw: number,
    disc2: number,
    disc3: number,
  ): number {
    const p1 = (c1 + MU1 * p0) / (this.totalUnigrams + MU1);
    const q2 =
      webSlot < 0
        ? p1
        : WEB_BIGRAM * pw + (1.0 - webCovered * WEB_BIGRAM) * p1;
    const p2 = cv > 0 ? (disc2 + (D2 * tv + MU2) * q2) / (cv + MU2) : q2;
    return cuv > 0 ? (disc3 + (D3 * tuv + MU3) * p2) / (cuv + MU3) : p2;
  }

  complete(before: string, rawPrefix: string): WordPredictionResult {
    if (!rawPrefix || rawPrefix.length > 64 || !VALID_PREFIX_RE.test(rawPrefix)) {
      return { confidence: 0 };
    }
    const key = rawPrefix.toLowerCase();
    if (key.length !== rawPrefix.length) {
      return { confidence: 0 };
    }

    const left = contextBefore(before, before.length);
    const vid = this.resolveSlot(left.vKind, left.vWord);
    const uid = this.resolveSlot(left.uKind, left.uWord);

    const personalFollowers = vid >= 0 ? this.followers.get(vid) : undefined;
    const cv = vid >= 0 ? (this.followerTotal.get(vid) ?? 0) : 0;
    const tv = personalFollowers ? personalFollowers.size : 0;

    const pairKey = uid >= 0 && vid >= 0 ? `${uid}:${vid}` : '';
    const personalTrigrams = pairKey ? this.trigrams.get(pairKey) : undefined;
    const cuv = pairKey ? (this.trigramTotal.get(pairKey) ?? 0) : 0;
    const tuv = personalTrigrams ? personalTrigrams.size : 0;

    const webSlot =
      vid >= 0 && vid <= this.web.bosId ? this.web.slotOfWord[vid]! : -1;
    const webCovered = webSlot >= 0 ? this.web.covered[webSlot]! : 0;

    const [wlo, whi] = this.web.wordRange(key);
    const candMap = new Map<number, CandidateEntry>();

    const ensureCandidate = (id: number, c2Opt?: number, pwOpt?: number): CandidateEntry => {
      let existing = candMap.get(id);
      if (existing) {
        if (c2Opt !== undefined && c2Opt > existing.c2) existing.c2 = c2Opt;
        if (pwOpt !== undefined && pwOpt > existing.pw) existing.pw = pwOpt;
        return existing;
      }
      const c2 = c2Opt ?? (personalFollowers?.get(id) ?? 0);
      const pw = pwOpt ?? (webSlot >= 0 ? this.web.probOf(webSlot, id) : 0);
      const c3 = c2 > 0 && personalTrigrams ? (personalTrigrams.get(id) ?? 0) : 0;
      existing = {
        id,
        localSurface: '',
        c2,
        pw,
        c3,
        cache: 0,
        session: 0,
        score: 0,
      };
      candMap.set(id, existing);
      return existing;
    };

    let sumPw = 0;
    let disc2 = 0;
    let disc3 = 0;

    // 1. Web bigram followers in [wlo, whi)
    if (webSlot >= 0 && wlo < whi) {
      const rStart = this.web.lowerRow(webSlot, wlo);
      const rEnd = this.web.lowerRow(webSlot, whi);
      for (let r = rStart; r < rEnd; r += 1) {
        const fid = this.web.followers[r]!;
        const pw = this.web.probs[r]!;
        sumPw += pw;
        ensureCandidate(fid, undefined, pw);
      }
    }

    // 2. Personal bigram & trigram followers matching `key`
    if (personalFollowers) {
      for (const [fid, c2] of personalFollowers.entries()) {
        if (!this.wordOf(fid).startsWith(key)) continue;
        const cand = ensureCandidate(fid, c2);
        disc2 += Math.max(0, c2 - D2);
        disc3 += Math.max(0, cand.c3 - D3);
      }
    }

    // 3. Top-K web unigrams in [wlo, whi)
    this.web.topUnigramsInRange(wlo, whi, TOP_K, this.topBuf);
    for (const wid of this.topBuf) {
      ensureCandidate(wid);
    }

    // 4. Personal unigrams matching `key`
    let sumC1 = 0;
    for (const [wid, c1] of this.unigramCount.entries()) {
      if (wid < this.web.numWords) {
        if (wid >= wlo && wid < whi) {
          sumC1 += c1;
          ensureCandidate(wid);
        }
      } else if (this.wordOf(wid).startsWith(key)) {
        sumC1 += c1;
        ensureCandidate(wid);
      }
    }

    const sumP0 = this.web.p0Cum[whi]! - this.web.p0Cum[wlo]!;
    const mass = this.interp(
      cv,
      tv,
      cuv,
      tuv,
      webSlot,
      webCovered,
      sumC1,
      sumP0,
      sumPw,
      disc2,
      disc3,
    );

    // 5. Prompt-local recency cache (exponential decay + matching-context boost)
    let cacheMass = 0;
    const localUnlisted = new Map<string, CandidateEntry>();
    if (before.length > 0) {
      const winStart = Math.max(0, before.length - CACHE_WINDOW);
      const rawWin = before.slice(winStart);
      const lowerWin = rawWin.toLowerCase();
      if (lowerWin.length === rawWin.length) {
        let searchLimit = lowerWin.length;
        while (searchLimit >= key.length) {
          const idx = lowerWin.lastIndexOf(key, searchLimit - key.length);
          if (idx < 0) break;
          const boundaryBefore = idx === 0 || !isWordChar(lowerWin[idx - 1]!);
          if (boundaryBefore) {
            let end = idx + key.length;
            while (end < lowerWin.length && isWordChar(lowerWin[end]!)) {
              end += 1;
            }
            const nextCh = end < lowerWin.length ? lowerWin[end]! : ' ';
            const isIdentifier = nextCh === '_' || (nextCh >= '0' && nextCh <= '9');
            while (end > idx + key.length && lowerWin[end - 1] === "'") {
              end -= 1;
            }
            if (!isIdentifier) {
              let weight = Math.exp(-(lowerWin.length - idx) / CACHE_DECAY);
              if (left.vKind !== 'none') {
                const seen = contextBefore(lowerWin, idx);
                const sameCtx =
                  seen.vKind === left.vKind &&
                  (seen.vKind !== 'word' || seen.vWord === left.vWord);
                if (sameCtx) {
                  weight *= 1.0 + CACHE_CONTEXT_BOOST;
                }
              }
              cacheMass += weight;
              if (end > idx + key.length) {
                const wordLower = lowerWin.slice(idx, end);
                const surface = rawWin.slice(idx, end);
                const knownWeb = this.web.findWord(wordLower);
                const knownId =
                  knownWeb >= 0 ? knownWeb : (this.extraLookup.get(wordLower) ?? -1);
                if (knownId >= 0) {
                  const cand = ensureCandidate(knownId);
                  cand.cache += weight;
                } else {
                  let loc = localUnlisted.get(wordLower);
                  if (!loc) {
                    loc = {
                      id: -1,
                      localSurface: surface,
                      c2: 0,
                      pw: 0,
                      c3: 0,
                      cache: 0,
                      session: 0,
                      score: 0,
                    };
                    localUnlisted.set(wordLower, loc);
                  }
                  loc.cache += weight;
                }
              }
            }
          }
          if (idx === 0) break;
          searchLimit = idx + key.length - 1;
        }
      }
    }

    // 6. Session cache
    let sessionMass = 0;
    for (const [sid, sCount] of this.sessionCounts.entries()) {
      const w = this.wordOf(sid);
      if (!w.startsWith(key)) continue;
      sessionMass += sCount;
      if (candMap.has(sid) || (this.isEligible(sid) && w.length > key.length)) {
        const cand = ensureCandidate(sid);
        cand.session = sCount;
      }
    }

    // 7. Casing probability & posterior normalization
    const tail = caseTail(rawPrefix);
    const plain = tail === key;
    const prior = plain ? CASE_PRIOR : 1.0 - CASE_PRIOR;
    let caseMass = prior * mass;
    let scoreSum = 0;

    const allCandidates: CandidateEntry[] = [...candMap.values(), ...localUnlisted.values()];
    for (const cand of allCandidates) {
      if (cand.id < 0) continue;
      const c1 = this.unigramCount.get(cand.id) ?? 0;
      const rawScore = this.interp(
        cv,
        tv,
        cuv,
        tuv,
        webSlot,
        webCovered,
        c1,
        this.p0Of(cand.id),
        cand.pw,
        Math.max(0, cand.c2 - D2),
        Math.max(0, cand.c3 - D3),
      );
      const cp = this.caseProb(cand.id, tail, plain, prior);
      caseMass += rawScore * (cp - prior);
      cand.score = rawScore * cp;
      scoreSum += cand.score;
    }
    caseMass = Math.max(caseMass, scoreSum);
    const norm = 1.0 + CACHE_WEIGHT * cacheMass + SESSION_WEIGHT * sessionMass;

    let bestCand: CandidateEntry | null = null;
    let bestValue = 0;
    for (const cand of allCandidates) {
      const word = cand.id >= 0 ? this.wordOf(cand.id) : cand.localSurface.toLowerCase();
      if (word.length <= key.length) continue;
      if (cand.id >= 0 && cand.cache === 0 && !this.isEligible(cand.id)) continue;

      const post = caseMass > 0 ? cand.score / caseMass : 0;
      const value =
        (post + CACHE_WEIGHT * cand.cache + SESSION_WEIGHT * cand.session) / norm;
      if (value > bestValue) {
        bestValue = value;
        bestCand = cand;
      }
    }

    if (!bestCand || bestValue < SHOW_THRESHOLD) {
      return { confidence: 0 };
    }

    let suffix: string;
    if (bestCand.id >= 0) {
      suffix = this.projectWordSuffix(bestCand.id, rawPrefix, tail);
    } else {
      const localTail = caseTail(bestCand.localSurface);
      if (localTail.startsWith(tail)) {
        suffix = localTail.slice(rawPrefix.length);
      } else {
        suffix = plainSuffix(
          bestCand.localSurface.toLowerCase().slice(key.length),
          rawPrefix,
        );
      }
    }

    if (!suffix) {
      return { confidence: 0 };
    }
    return { suffix, confidence: bestValue };
  }
}

interface HydratedPersonaEntry {
  predictor: DemoPersonaPredictor;
  hydrated: boolean;
}

export class DemoPredictRuntime {
  private readonly personas = new Map<string, HydratedPersonaEntry>();

  reset(): void {
    this.personas.clear();
  }

  private async ensurePersona(
    personaKey: string,
    getHistoricalPosts: () => readonly string[],
  ): Promise<DemoPersonaPredictor> {
    const web = await loadDemoWebPrior();
    let entry = this.personas.get(personaKey);
    if (!entry) {
      entry = {
        predictor: new DemoPersonaPredictor(web),
        hydrated: false,
      };
      this.personas.set(personaKey, entry);
    }
    if (!entry.hydrated) {
      const posts = getHistoricalPosts();
      for (const body of posts) {
        entry.predictor.observe(body, PASTE_HYDRATE_WEIGHT);
      }
      entry.hydrated = true;
    }
    return entry.predictor;
  }

  observeIfHydrated(personaKey: string, text: string): void {
    const entry = this.personas.get(personaKey);
    if (entry?.hydrated) {
      entry.predictor.observe(text, 1.0);
    }
  }

  async complete(
    personaKey: string,
    before: string,
    prefix: string,
    getHistoricalPosts: () => readonly string[],
  ): Promise<WordPredictionResult> {
    const predictor = await this.ensurePersona(personaKey, getHistoricalPosts);
    return predictor.complete(before.slice(-CACHE_WINDOW), prefix);
  }
}
