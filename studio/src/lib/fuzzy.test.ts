import { describe, expect, it } from 'vitest';
import { fuzzyQueryScore, fuzzyTokenScore } from './fuzzy';

describe('fuzzyTokenScore', () => {
  it('returns 0 for empty token or empty candidate', () => {
    expect(fuzzyTokenScore('', 'hello')).toBe(0);
    expect(fuzzyTokenScore('hello', '')).toBe(0);
    expect(fuzzyTokenScore('', '')).toBe(0);
  });

  it('gives higher score to start/word-boundary substring matches than mid-word matches', () => {
    const startScore = fuzzyTokenScore('cache', 'cache_ctrl.sv');
    const boundaryScore = fuzzyTokenScore('ctrl', 'cache_ctrl.sv');
    const midWordScore = fuzzyTokenScore('che', 'cache_ctrl.sv');

    expect(startScore).toBe(160);
    expect(boundaryScore).toBeGreaterThan(140);
    expect(midWordScore).toBeLessThanOrEqual(120);
    expect(startScore).toBeGreaterThan(boundaryScore);
    expect(boundaryScore).toBeGreaterThan(midWordScore);
  });

  it('matches case-insensitively', () => {
    expect(fuzzyTokenScore('AXI', 'axi4-lite')).toBe(160);
    expect(fuzzyTokenScore('axi', 'AXI4-Lite')).toBe(160);
  });

  it('matches ordered character subsequences with consecutive & boundary bonuses', () => {
    const bothBoundary = fuzzyTokenScore('ac', 'axi_cache');
    const oneBoundary = fuzzyTokenScore('ac', 'a_xxc');
    const consecutiveBonus = fuzzyTokenScore('abc', 'abxzc');
    const nonConsecutive = fuzzyTokenScore('abc', 'axbzc');

    expect(bothBoundary).toBeGreaterThan(0);
    expect(oneBoundary).toBeGreaterThan(0);
    expect(bothBoundary).toBeGreaterThan(oneBoundary);
    expect(consecutiveBonus).toBeGreaterThan(nonConsecutive);
  });

  it('rejects overly sparse non-boundary subsequences', () => {
    expect(fuzzyTokenScore('az', 'abcdefghijklmnopqrstuvwxz')).toBe(0);
  });

  it('allows sparse initials when every character hits a word boundary', () => {
    expect(fuzzyTokenScore('fv', 'formal-verification-and-long-workspace-title')).toBeGreaterThan(0);
  });

  it('returns 0 when characters are out of order', () => {
    expect(fuzzyTokenScore('ba', 'abc')).toBe(0);
  });
});

describe('fuzzyQueryScore', () => {
  it('returns 1 for empty or whitespace-only queries', () => {
    expect(fuzzyQueryScore('', ['anything'])).toBe(1);
    expect(fuzzyQueryScore('   \t\n ', ['anything'])).toBe(1);
  });

  it('performs whitespace-split multi-token AND matching across multiple fields', () => {
    const fields = ['#42', 'AXI4-Lite backpressure loop', 'Formal Verification', 'laptop'];
    expect(fuzzyQueryScore('axi formal', fields)).toBeGreaterThan(0);
    expect(fuzzyQueryScore('42 laptop', fields)).toBeGreaterThan(0);
    expect(fuzzyQueryScore('axi nonexistent', fields)).toBe(0);
  });

  it('ignores null and undefined fields safely', () => {
    expect(fuzzyQueryScore('wal', [null, undefined, 'SQLite WAL tuning'])).toBeGreaterThan(0);
    expect(fuzzyQueryScore('wal', [null, undefined])).toBe(0);
  });

  it('ranks exact/prefix matches above subsequence matches', () => {
    const exact = fuzzyQueryScore('wal', ['SQLite WAL pool']);
    const subseq = fuzzyQueryScore('wal', ['write ahead logging']);
    expect(exact).toBeGreaterThan(subseq);
  });
});
