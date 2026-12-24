const BOUNDARY_CHAR_RE = /[\s\-_/.#:]/;
const WS_SPLIT_RE = /\s+/;

export function fuzzyTokenScore(token: string, rawCandidate: string): number {
  const tok = token.toLowerCase();
  if (!tok || !rawCandidate) return 0;

  const cand = rawCandidate.toLowerCase();
  const subIdx = cand.indexOf(tok);
  if (subIdx !== -1) {
    return 120 + (subIdx === 0 || BOUNDARY_CHAR_RE.test(cand[subIdx - 1]!) ? 40 : 0) - Math.min(30, subIdx * 0.5);
  }

  let ti = 0, firstIdx = -1, lastIdx = -1, consecutive = 0, boundaryHits = 0;
  for (let ci = 0; ci < cand.length && ti < tok.length; ci++) {
    if (cand[ci] === tok[ti]) {
      if (firstIdx === -1) firstIdx = ci;
      if (lastIdx !== -1 && ci === lastIdx + 1) consecutive++;
      if (ci === 0 || BOUNDARY_CHAR_RE.test(cand[ci - 1]!)) boundaryHits++;
      lastIdx = ci;
      ti++;
    }
  }
  if (ti < tok.length) return 0;
  const span = lastIdx - firstIdx + 1;
  return span > tok.length * 4 && boundaryHits < tok.length
    ? 0
    : 30 + consecutive * 12 + boundaryHits * 15 - Math.max(0, span - tok.length) * 1.5;
}

export function fuzzyQueryScore(rawQuery: string, fields: readonly (string | null | undefined)[]): number {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return 1;
  let total = 0;
  for (const tok of q.split(WS_SPLIT_RE)) {
    let best = 0;
    for (const field of fields) {
      if (!field) continue;
      const sc = fuzzyTokenScore(tok, field);
      if (sc > best) best = sc;
    }
    if (best <= 0) return 0;
    total += best;
  }
  return total;
}
