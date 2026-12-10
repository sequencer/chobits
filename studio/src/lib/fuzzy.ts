const BOUNDARY_CHAR_RE = /[\s\-_/.#:]/;

/**
 * Computes a fuzzy match score for a single lowercase token against a candidate string.
 * Returns 0 when the token does not match.
 */
export function fuzzyTokenScore(token: string, rawCandidate: string): number {
  const tok = token.toLowerCase();
  if (!tok || !rawCandidate) return 0;

  const cand = rawCandidate.toLowerCase();
  const subIdx = cand.indexOf(tok);
  if (subIdx !== -1) {
    const prevChar = subIdx > 0 ? cand.charAt(subIdx - 1) : '';
    const boundaryBonus = subIdx === 0 || BOUNDARY_CHAR_RE.test(prevChar) ? 40 : 0;
    return 120 + boundaryBonus - Math.min(30, subIdx * 0.5);
  }

  let ti = 0;
  let firstIdx = -1;
  let lastIdx = -1;
  let consecutive = 0;
  let boundaryHits = 0;

  for (let ci = 0; ci < cand.length && ti < tok.length; ci++) {
    if (cand.charAt(ci) === tok.charAt(ti)) {
      if (firstIdx === -1) firstIdx = ci;
      if (lastIdx !== -1 && ci === lastIdx + 1) consecutive++;
      const prevChar = ci > 0 ? cand.charAt(ci - 1) : '';
      if (ci === 0 || BOUNDARY_CHAR_RE.test(prevChar)) boundaryHits++;
      lastIdx = ci;
      ti++;
    }
  }

  if (ti < tok.length) return 0;

  const span = lastIdx - firstIdx + 1;
  if (span > tok.length * 4 && boundaryHits < tok.length) return 0;

  return 30 + consecutive * 12 + boundaryHits * 15 - Math.max(0, span - tok.length) * 1.5;
}

/**
 * Computes a multi-token whitespace-split AND fuzzy query score across multiple candidate fields.
 * Empty/whitespace-only queries return 1 so unfiltered lists retain their natural order.
 */
export function fuzzyQueryScore(
  rawQuery: string,
  fields: readonly (string | null | undefined)[],
): number {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return 1;

  const tokens = q.split(/\s+/).filter(Boolean);
  let total = 0;

  for (const tok of tokens) {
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
