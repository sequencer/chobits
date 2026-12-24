import type * as FsPromises from 'node:fs/promises';
import { isProseWord, maskNonProse } from '../lib/wordCompletion';
import priorUrl from './demoWebPrior.bin?url';

const DMW2_MAGIC = 'DMW2', BLOCK_SIZE = 64, MAX_GAP = 64;
const MU1 = 10_000.0, D2 = 0.9, MU2 = 2.0, D3 = 0.9, MU3 = 2.0, WEB_BIGRAM = 1.0;
const TOP_K = 6, MIN_PERSONAL_COUNT = 2, CASE_PRIOR = 0.97, CASE_STRENGTH = 2.0;
const CACHE_WEIGHT = 0.5, CACHE_DECAY = 500.0, CACHE_CONTEXT_BOOST = 4.0, CACHE_WINDOW = 4_000;
const SESSION_WEIGHT = 0.02, SESSION_CAPACITY = 20, SHOW_THRESHOLD = 0.15, PASTE_HYDRATE_WEIGHT = 0.6;
const WORD_CHAR_RE = /^[\p{L}\p{M}']$/u, VALID_PREFIX_RE = /^[\p{L}\p{M}']+$/u;
const WORD_SCAN_RE = /[\p{L}\p{M}']+/gu, CAMEL_ASCII_RE = /[a-z][A-Z]/;
const SOFT_WRAPS = '()"*\u201C\u201D\u2018\u2019', JOIN_GAP = ` \t,;-\u2013\u2014${SOFT_WRAPS}`, STOP_GAP = '\n.!?:';

const bsearch = (lo: number, hi: number, goRight: (mid: number) => boolean): number => {
  while (lo < hi) { const mid = (lo + hi) >>> 1; if (goRight(mid)) lo = mid + 1; else hi = mid; }
  return lo;
};
const mkVarintReader = (bytes: Uint8Array, pos: number) => (): number => {
  let res = 0;
  for (let shift = 0; ; shift += 7) { const b = bytes[pos++]!; res |= (b & 0x7f) << shift; if ((b & 0x80) === 0) return res >>> 0; }
};
const incMap = <K>(map: Map<K, number>, key: K, delta: number): void => { map.set(key, (map.get(key) ?? 0) + delta); };
const incNestedMap = <K1, K2>(outer: Map<K1, Map<K2, number>>, k1: K1, k2: K2, delta: number): void => {
  let inner = outer.get(k1); if (!inner) outer.set(k1, (inner = new Map()));
  inner.set(k2, (inner.get(k2) ?? 0) + delta);
};

export class DemoWebPrior {
  readonly bosId: number;
  private constructor(
    readonly numWords: number, readonly words: readonly string[],
    readonly p0: Float32Array, readonly p0Cum: Float64Array, readonly blockMaxP0: Float32Array,
    readonly slotOfWord: Int32Array, readonly rowStart: Uint32Array,
    readonly followers: Uint16Array, readonly probs: Float32Array, readonly covered: Float32Array,
  ) { this.bosId = numWords; }

  static decode(bytes: Uint8Array): DemoWebPrior {
    if (bytes.byteLength < 32) throw new Error('DemoWebPrior: header truncated');
    const magic = String.fromCharCode(bytes[0]!, bytes[1]!, bytes[2]!, bytes[3]!);
    if (magic !== DMW2_MAGIC) throw new Error(`DemoWebPrior: unexpected magic ${magic}`);
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const numWords = view.getUint32(4, true), numContexts = view.getUint32(8, true), numRows = view.getUint32(12, true);
    const p0Start = 32 + view.getUint32(16, true), ctxStart = p0Start + numWords;
    const lenStart = ctxStart + view.getUint32(20, true), followerStart = lenStart + view.getUint32(24, true);
    const probStart = followerStart + view.getUint32(28, true);
    if (probStart + numRows > bytes.byteLength) throw new Error('DemoWebPrior: payload truncated');

    const decoder = new TextDecoder('utf-8'), scratch = new Uint8Array(256), words = new Array<string>(numWords);
    for (let i = 0, wPos = 32; i < numWords; i += 1) {
      const shared = bytes[wPos]!, suffixLen = bytes[wPos + 1]!;
      scratch.set(bytes.subarray(wPos + 2, wPos + 2 + suffixLen), shared);
      wPos += 2 + suffixLen; words[i] = decoder.decode(scratch.subarray(0, shared + suffixLen));
    }
    const lutP0 = Float64Array.from({ length: 256 }, (_, q) => Math.exp(-q * (18.0 / 255.0)));
    let rawTotalP0 = 0;
    for (let i = 0; i < numWords; i += 1) rawTotalP0 += lutP0[bytes[p0Start + i]!]!;
    const invTotalP0 = rawTotalP0 > 0 ? 1.0 / rawTotalP0 : 0;
    const p0 = new Float32Array(numWords), p0Cum = new Float64Array(numWords + 1), blockMaxP0 = new Float32Array(Math.ceil(numWords / BLOCK_SIZE));
    for (let i = 0, cum = 0; i < numWords; i += 1) {
      const fval = Math.fround(lutP0[bytes[p0Start + i]!]! * invTotalP0);
      p0[i] = fval; p0Cum[i + 1] = (cum += fval);
      if (fval > blockMaxP0[i >>> 6]!) blockMaxP0[i >>> 6] = fval;
    }
    const lutProb = Float32Array.from({ length: 256 }, (_, q) => Math.exp(-q * (7.5 / 255.0)));
    const slotOfWord = new Int32Array(numWords + 1).fill(-1), rowStart = new Uint32Array(numContexts + 1);
    const followers = new Uint16Array(numRows), probs = new Float32Array(numRows), covered = new Float32Array(numContexts);
    const nextCtx = mkVarintReader(bytes, ctxStart), nextLen = mkVarintReader(bytes, lenStart), nextFol = mkVarintReader(bytes, followerStart);
    for (let s = 0, cid = 0, row = 0; s < numContexts; s += 1) {
      cid = s === 0 ? nextCtx() : cid + nextCtx(); slotOfWord[cid] = s; rowStart[s] = row;
      const rLen = nextLen();
      let fid = 0, mass = 0;
      for (let j = 0; j < rLen; j += 1) {
        fid = j === 0 ? nextFol() : fid + nextFol(); followers[row + j] = fid;
        mass += (probs[row + j] = lutProb[bytes[probStart + row + j]!]!);
      }
      if (mass > 0.995) {
        const scale = 0.995 / mass; let scaled = 0;
        for (let j = 0; j < rLen; j += 1) scaled += (probs[row + j] = Math.fround(probs[row + j]! * scale));
        covered[s] = Math.min(0.995, scaled);
      } else covered[s] = mass;
      row += rLen;
      if (s === numContexts - 1) rowStart[numContexts] = row;
    }
    return new DemoWebPrior(numWords, words, p0, p0Cum, blockMaxP0, slotOfWord, rowStart, followers, probs, covered);
  }

  lowerBound(key: string): number { return bsearch(0, this.numWords, (m) => this.words[m]! < key); }
  findWord(word: string): number { const at = this.lowerBound(word); return at < this.numWords && this.words[at] === word ? at : -1; }
  wordRange(prefix: string): [number, number] { const lo = this.lowerBound(prefix); return [lo, bsearch(lo, this.numWords, (m) => this.words[m]!.startsWith(prefix))]; }
  lowerRow(slot: number, minFollowerId: number): number { return bsearch(this.rowStart[slot]!, this.rowStart[slot + 1]!, (m) => this.followers[m]! < minFollowerId); }
  probOf(slot: number, followerId: number): number {
    if (slot < 0 || followerId >= this.numWords) return 0;
    const at = this.lowerRow(slot, followerId);
    return at < this.rowStart[slot + 1]! && this.followers[at] === followerId ? this.probs[at]! : 0;
  }

  topUnigramsInRange(wlo: number, whi: number, k: number, outIds: number[]): void {
    outIds.length = 0; if (wlo >= whi || k <= 0) return;
    const scores: number[] = []; let minScore = 0;
    for (let blk = wlo >>> 6, endBlk = (whi - 1) >>> 6; blk <= endBlk; blk += 1) {
      if (outIds.length === k && this.blockMaxP0[blk]! <= minScore) continue;
      for (let i = Math.max(wlo, blk << 6), to = Math.min(whi, (blk + 1) << 6); i < to; i += 1) {
        const sc = this.p0[i]!; if (outIds.length === k && sc <= minScore) continue;
        let pos = outIds.length < k ? outIds.length : k - 1; outIds[pos] = i; scores[pos] = sc;
        while (pos > 0 && scores[pos]! > scores[pos - 1]!) { [scores[pos - 1], scores[pos]] = [scores[pos]!, scores[pos - 1]!]; [outIds[pos - 1], outIds[pos]] = [outIds[pos]!, outIds[pos - 1]!]; pos -= 1; }
        minScore = outIds.length === k ? scores[k - 1]! : 0;
      }
    }
  }
}
let resolvedPrior: DemoWebPrior | null = null, priorPromise: Promise<DemoWebPrior> | null = null;
async function fetchPriorBytes(): Promise<Uint8Array> {
  if (typeof window === 'undefined') {
    // Node-only fallback for Vitest/SSR; static import would break browser Vite bundle.
    const { readFile } = (await import(/* @vite-ignore */ 'node:fs/promises')) as typeof FsPromises;
    const buf = await readFile(new URL('./demoWebPrior.bin', import.meta.url));
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
  }
  const res = await fetch(priorUrl); if (!res.ok) throw new Error(`DemoWebPrior: HTTP ${res.status}`);
  return new Uint8Array(await res.arrayBuffer());
}
export const loadDemoWebPrior = (): Promise<DemoWebPrior> => resolvedPrior ? Promise.resolve(resolvedPrior) : (priorPromise ??= fetchPriorBytes().then((b) => (resolvedPrior = DemoWebPrior.decode(b))));
export const preloadDemoWebPrior = (): void => { void loadDemoWebPrior().catch(() => {}); };
type SlotKind = 'none' | 'bos' | 'word';
interface LeftContext { uKind: SlotKind; uWord: string; vKind: SlotKind; vWord: string; }
interface CandidateEntry { id: number; localSurface: string; c2: number; pw: number; c3: number; cache: number; session: number; score: number; }
export interface WordPredictionResult { suffix?: string; confidence: number; }
const isWordChar = (ch: string): boolean => ch === "'" || WORD_CHAR_RE.test(ch);
const caseTail = (s: string): string => (s ? s[0]!.toLowerCase() + s.slice(1) : '');
const classifyGap = (gap: string): 'join' | 'stop' | 'break' => {
  let kind: 'join' | 'stop' = 'join';
  for (const ch of gap) { if (JOIN_GAP.includes(ch)) continue; if (STOP_GAP.includes(ch)) { kind = 'stop'; continue; } return 'break'; }
  return kind;
};
const gapStart = (text: string, end: number): number => {
  let idx = end; for (let s = 0; idx > 0 && s < MAX_GAP && !isWordChar(text[idx - 1]!); s += 1) idx -= 1; return idx;
};
const wordEndingAt = (text: string, end: number): { start: number; lower: string } | null => {
  let start = end;
  while (start > 0 && isWordChar(text[start - 1]!)) start -= 1;
  while (start < end && text[start] === "'") start += 1;
  while (end > start && text[end - 1] === "'") end -= 1;
  if (start >= end || (start > 0 && !' \t\n-'.includes(text[start - 1]!) && !SOFT_WRAPS.includes(text[start - 1]!))) return null;
  const raw = text.slice(start, end);
  return CAMEL_ASCII_RE.test(raw) ? null : { start, lower: raw.toLowerCase() };
};
const plainSuffix = (rest: string, typed: string): string => {
  let letters = 0;
  for (const ch of typed) { const hi = ch.toUpperCase(); if (ch.toLowerCase() !== hi) { if (ch !== hi) return rest; letters += 1; } }
  return letters >= 2 ? rest.toUpperCase() : rest;
};

export function contextBefore(text: string, end: number): LeftContext {
  const g1 = gapStart(text, end), gap1 = g1 === 0 ? 'stop' : classifyGap(text.slice(g1, end));
  if (gap1 === 'stop') return { uKind: 'none', uWord: '', vKind: 'bos', vWord: '' };
  const prev = gap1 === 'break' ? null : wordEndingAt(text, g1);
  if (!prev) return { uKind: 'none', uWord: '', vKind: 'none', vWord: '' };
  const g2 = gapStart(text, prev.start), gap2 = g2 === 0 ? 'stop' : classifyGap(text.slice(g2, prev.start));
  if (gap2 === 'stop') return { uKind: 'bos', uWord: '', vKind: 'word', vWord: prev.lower };
  const prev2 = gap2 === 'break' ? null : wordEndingAt(text, g2);
  return prev2 ? { uKind: 'word', uWord: prev2.lower, vKind: 'word', vWord: prev.lower } : { uKind: 'none', uWord: '', vKind: 'word', vWord: prev.lower };
}

export class DemoPersonaPredictor {
  private readonly extraWords: string[] = []; private readonly extraLookup = new Map<string, number>();
  private readonly unigramCount = new Map<number, number>(); private readonly rawCount = new Map<number, number>();
  private totalUnigrams = 0; private readonly followers = new Map<number, Map<number, number>>();
  private readonly followerTotal = new Map<number, number>(); private readonly trigrams = new Map<string, Map<number, number>>();
  private readonly trigramTotal = new Map<string, number>(); private readonly caseTails = new Map<number, Map<string, number>>();
  private readonly sessionQueue: number[][] = []; private readonly sessionCounts = new Map<number, number>();
  private readonly topBuf: number[] = [];
  constructor(private readonly web: DemoWebPrior) {}
  private wordOf(id: number): string { return id < this.web.numWords ? this.web.words[id]! : id === this.web.bosId ? '<s>' : (this.extraWords[id - this.web.numWords - 1] ?? ''); }
  private isEligible(id: number): boolean { return id < this.web.numWords || (this.rawCount.get(id) ?? 0) >= MIN_PERSONAL_COUNT; }
  private resolveSlot(kind: SlotKind, word: string): number {
    if (kind === 'none') return -1; if (kind === 'bos') return this.web.bosId;
    const webId = this.web.findWord(word); return webId >= 0 ? webId : (this.extraLookup.get(word) ?? -1);
  }
  private internWord(lower: string): number {
    const webId = this.web.findWord(lower); if (webId >= 0) return webId;
    const existing = this.extraLookup.get(lower); if (existing !== undefined) return existing;
    const id = this.web.numWords + 1 + this.extraWords.length;
    this.extraWords.push(lower); this.extraLookup.set(lower, id); return id;
  }

  observe(text: string, weight = 1.0): void {
    if (!text || weight <= 0) return;
    const masked = maskNonProse(text), sessionIds: number[] = [];
    for (let lineStart = 0; lineStart <= text.length; ) {
      const nl = text.indexOf('\n', lineStart), lineEnd = nl < 0 ? text.length : nl;
      const line = text.slice(lineStart, lineEnd), maskedLine = masked.slice(lineStart, lineEnd);
      WORD_SCAN_RE.lastIndex = 0;
      for (let m: RegExpExecArray | null; (m = WORD_SCAN_RE.exec(line)) !== null; ) {
        let wStart = m.index, wEnd = wStart + m[0].length;
        while (wStart < wEnd && line[wStart] === "'") wStart += 1;
        while (wEnd > wStart && line[wEnd - 1] === "'") wEnd -= 1;
        if (wEnd - wStart < 2 || !isProseWord(line, maskedLine, wStart, wEnd)) continue;
        const surface = line.slice(wStart, wEnd), lower = surface.toLowerCase();
        if (lower.length !== surface.length) continue;
        const wid = this.internWord(lower), tail = caseTail(surface);
        incMap(this.unigramCount, wid, weight); incMap(this.rawCount, wid, 1);
        this.totalUnigrams += weight; sessionIds.push(wid);
        if (tail !== lower) incNestedMap(this.caseTails, wid, tail, weight);
        const left = contextBefore(text, lineStart + wStart), vid = this.resolveSlot(left.vKind, left.vWord);
        if (vid >= 0) {
          incNestedMap(this.followers, vid, wid, weight); incMap(this.followerTotal, vid, weight);
          const uid = this.resolveSlot(left.uKind, left.uWord);
          if (uid >= 0) { const pk = `${uid}:${vid}`; incNestedMap(this.trigrams, pk, wid, weight); incMap(this.trigramTotal, pk, weight); }
        }
      }
      if (nl < 0) break; lineStart = nl + 1;
    }
    if (sessionIds.length > 0) {
      for (const id of sessionIds) incMap(this.sessionCounts, id, 1);
      this.sessionQueue.push(sessionIds);
      while (this.sessionQueue.length > SESSION_CAPACITY) {
        for (const id of this.sessionQueue.shift()!) { const cur = (this.sessionCounts.get(id) ?? 0) - 1; if (cur <= 0) this.sessionCounts.delete(id); else this.sessionCounts.set(id, cur); }
      }
    }
  }

  private caseProb(id: number, tail: string, plain: boolean, prior: number): number {
    const tailMap = this.caseTails.get(id); if (!tailMap) return prior;
    let customSum = 0, exact = 0;
    for (const [form, cnt] of tailMap) { customSum += cnt; if (!plain && form === tail) exact = cnt; }
    const c1 = this.unigramCount.get(id) ?? 0;
    return ((plain ? Math.max(0, c1 - customSum) : exact) + CASE_STRENGTH * prior) / (c1 + CASE_STRENGTH);
  }
  private projectWordSuffix(id: number, typed: string, tail: string): string {
    const word = this.wordOf(id), tailMap = this.caseTails.get(id);
    if (tailMap) {
      const c1 = this.unigramCount.get(id) ?? 0; let customSum = 0, bestForm = '', bestCount = 0;
      for (const [form, cnt] of tailMap) { customSum += cnt; if (form.startsWith(tail) && cnt > bestCount) { bestForm = form; bestCount = cnt; } }
      if (bestForm && (tail !== word.slice(0, tail.length) || bestCount > Math.max(0, c1 - customSum) + CASE_STRENGTH * CASE_PRIOR)) return bestForm.slice(typed.length);
    }
    return plainSuffix(word.slice(typed.length), typed);
  }
  private interp(cv: number, tv: number, cuv: number, tuv: number, webSlot: number, webCovered: number, c1: number, p0: number, pw: number, disc2: number, disc3: number): number {
    const p1 = (c1 + MU1 * p0) / (this.totalUnigrams + MU1);
    const q2 = webSlot < 0 ? p1 : WEB_BIGRAM * pw + (1.0 - webCovered * WEB_BIGRAM) * p1;
    const p2 = cv > 0 ? (disc2 + (D2 * tv + MU2) * q2) / (cv + MU2) : q2;
    return cuv > 0 ? (disc3 + (D3 * tuv + MU3) * p2) / (cuv + MU3) : p2;
  }

  complete(before: string, rawPrefix: string): WordPredictionResult {
    if (!rawPrefix || rawPrefix.length > 64 || !VALID_PREFIX_RE.test(rawPrefix)) return { confidence: 0 };
    const key = rawPrefix.toLowerCase(); if (key.length !== rawPrefix.length) return { confidence: 0 };
    const left = contextBefore(before, before.length), vid = this.resolveSlot(left.vKind, left.vWord), uid = this.resolveSlot(left.uKind, left.uWord);
    const personalFollowers = vid >= 0 ? this.followers.get(vid) : undefined, cv = vid >= 0 ? (this.followerTotal.get(vid) ?? 0) : 0, tv = personalFollowers?.size ?? 0;
    const pairKey = uid >= 0 && vid >= 0 ? `${uid}:${vid}` : '', personalTrigrams = pairKey ? this.trigrams.get(pairKey) : undefined;
    const cuv = pairKey ? (this.trigramTotal.get(pairKey) ?? 0) : 0, tuv = personalTrigrams?.size ?? 0;
    const webSlot = vid >= 0 && vid <= this.web.bosId ? this.web.slotOfWord[vid]! : -1, webCovered = webSlot >= 0 ? this.web.covered[webSlot]! : 0;
    const [wlo, whi] = this.web.wordRange(key), candMap = new Map<number, CandidateEntry>();

    const ensure = (id: number, c2Opt?: number, pwOpt?: number): CandidateEntry => {
      let cand = candMap.get(id);
      if (cand) { if (c2Opt !== undefined && c2Opt > cand.c2) cand.c2 = c2Opt; if (pwOpt !== undefined && pwOpt > cand.pw) cand.pw = pwOpt; return cand; }
      const c2 = c2Opt ?? (personalFollowers?.get(id) ?? 0), pw = pwOpt ?? (webSlot >= 0 ? this.web.probOf(webSlot, id) : 0);
      cand = { id, localSurface: '', c2, pw, c3: c2 > 0 && personalTrigrams ? (personalTrigrams.get(id) ?? 0) : 0, cache: 0, session: 0, score: 0 };
      candMap.set(id, cand); return cand;
    };
    let sumPw = 0, disc2 = 0, disc3 = 0, sumC1 = 0;
    if (webSlot >= 0 && wlo < whi) for (let r = this.web.lowerRow(webSlot, wlo), rEnd = this.web.lowerRow(webSlot, whi); r < rEnd; r += 1) { const pw = this.web.probs[r]!; sumPw += pw; ensure(this.web.followers[r]!, undefined, pw); }
    if (personalFollowers) for (const [fid, c2] of personalFollowers) { if (!this.wordOf(fid).startsWith(key)) continue; const cand = ensure(fid, c2); disc2 += Math.max(0, c2 - D2); disc3 += Math.max(0, cand.c3 - D3); }
    this.web.topUnigramsInRange(wlo, whi, TOP_K, this.topBuf); for (const wid of this.topBuf) ensure(wid);
    for (const [wid, c1] of this.unigramCount) if (wid < this.web.numWords ? wid >= wlo && wid < whi : this.wordOf(wid).startsWith(key)) { sumC1 += c1; ensure(wid); }
    const mass = this.interp(cv, tv, cuv, tuv, webSlot, webCovered, sumC1, this.web.p0Cum[whi]! - this.web.p0Cum[wlo]!, sumPw, disc2, disc3);

    let cacheMass = 0; const localUnlisted = new Map<string, CandidateEntry>();
    const rawWin = before.slice(Math.max(0, before.length - CACHE_WINDOW)), lowerWin = rawWin.toLowerCase();
    if (rawWin.length > 0 && lowerWin.length === rawWin.length) {
      for (let lim = lowerWin.length; lim >= key.length; ) {
        const idx = lowerWin.lastIndexOf(key, lim - key.length); if (idx < 0) break;
        if (idx === 0 || !isWordChar(lowerWin[idx - 1]!)) {
          let end = idx + key.length; while (end < lowerWin.length && isWordChar(lowerWin[end]!)) end += 1;
          const nextCh = end < lowerWin.length ? lowerWin[end]! : ' ', isIdent = nextCh === '_' || (nextCh >= '0' && nextCh <= '9');
          while (end > idx + key.length && lowerWin[end - 1] === "'") end -= 1;
          if (!isIdent) {
            let w = Math.exp(-(lowerWin.length - idx) / CACHE_DECAY);
            if (left.vKind !== 'none') {
              const seen = contextBefore(lowerWin, idx);
              if (seen.vKind === left.vKind && (seen.vKind !== 'word' || seen.vWord === left.vWord)) w *= 1.0 + CACHE_CONTEXT_BOOST;
            }
            cacheMass += w;
            if (end > idx + key.length) {
              const wl = lowerWin.slice(idx, end), knownWeb = this.web.findWord(wl);
              const knownId = knownWeb >= 0 ? knownWeb : (this.extraLookup.get(wl) ?? -1);
              if (knownId >= 0) ensure(knownId).cache += w;
              else {
                let loc = localUnlisted.get(wl);
                if (!loc) localUnlisted.set(wl, (loc = { id: -1, localSurface: rawWin.slice(idx, end), c2: 0, pw: 0, c3: 0, cache: 0, session: 0, score: 0 }));
                loc.cache += w;
              }
            }
          }
        }
        if (idx === 0) break; lim = idx + key.length - 1;
      }
    }
    let sessionMass = 0;
    for (const [sid, sCount] of this.sessionCounts) {
      const w = this.wordOf(sid); if (!w.startsWith(key)) continue;
      sessionMass += sCount;
      if (candMap.has(sid) || (this.isEligible(sid) && w.length > key.length)) ensure(sid).session = sCount;
    }
    const tail = caseTail(rawPrefix), plain = tail === key, prior = plain ? CASE_PRIOR : 1.0 - CASE_PRIOR;
    let caseMass = prior * mass, scoreSum = 0;
    const allCandidates: CandidateEntry[] = [...candMap.values(), ...localUnlisted.values()];
    for (const c of allCandidates) {
      if (c.id < 0) continue;
      const rawScore = this.interp(cv, tv, cuv, tuv, webSlot, webCovered, this.unigramCount.get(c.id) ?? 0, c.id < this.web.numWords ? this.web.p0[c.id]! : 0, c.pw, Math.max(0, c.c2 - D2), Math.max(0, c.c3 - D3));
      const cp = this.caseProb(c.id, tail, plain, prior);
      caseMass += rawScore * (cp - prior); scoreSum += (c.score = rawScore * cp);
    }
    caseMass = Math.max(caseMass, scoreSum);
    const norm = 1.0 + CACHE_WEIGHT * cacheMass + SESSION_WEIGHT * sessionMass;
    let best: CandidateEntry | null = null, bestVal = 0;
    for (const c of allCandidates) {
      const w = c.id >= 0 ? this.wordOf(c.id) : c.localSurface.toLowerCase();
      if (w.length <= key.length || (c.id >= 0 && c.cache === 0 && !this.isEligible(c.id))) continue;
      const val = ((caseMass > 0 ? c.score / caseMass : 0) + CACHE_WEIGHT * c.cache + SESSION_WEIGHT * c.session) / norm;
      if (val > bestVal) { bestVal = val; best = c; }
    }
    if (!best || bestVal < SHOW_THRESHOLD) return { confidence: 0 };
    const suffix = best.id >= 0 ? this.projectWordSuffix(best.id, rawPrefix, tail) : caseTail(best.localSurface).startsWith(tail) ? caseTail(best.localSurface).slice(rawPrefix.length) : plainSuffix(best.localSurface.toLowerCase().slice(key.length), rawPrefix);
    return suffix ? { suffix, confidence: bestVal } : { confidence: 0 };
  }
}
export class DemoPredictRuntime {
  private readonly personas = new Map<string, { predictor: DemoPersonaPredictor; hydrated: boolean }>();
  reset(): void { this.personas.clear(); }
  private async ensurePersona(personaKey: string, getPosts: () => readonly string[]): Promise<DemoPersonaPredictor> {
    const web = await loadDemoWebPrior(); let entry = this.personas.get(personaKey);
    if (!entry) this.personas.set(personaKey, (entry = { predictor: new DemoPersonaPredictor(web), hydrated: false }));
    if (!entry.hydrated) { for (const body of getPosts()) entry.predictor.observe(body, PASTE_HYDRATE_WEIGHT); entry.hydrated = true; }
    return entry.predictor;
  }
  observeIfHydrated(personaKey: string, text: string): void { const e = this.personas.get(personaKey); if (e?.hydrated) e.predictor.observe(text, 1.0); }
  async complete(personaKey: string, before: string, prefix: string, getPosts: () => readonly string[]): Promise<WordPredictionResult> { return (await this.ensurePersona(personaKey, getPosts)).complete(before.slice(-CACHE_WINDOW), prefix); }
}
