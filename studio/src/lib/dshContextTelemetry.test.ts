import { describe, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../__tests__/fixtures';
import type { ThreadRunItem } from '../types/models';
import { computeDshContextSnapshot } from './dshContextTelemetry';

describe('dshContextTelemetry utilities', () => {
  const th42 = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
  const runs = th42.items.filter((i): i is ThreadRunItem => i.type === 'run');
  const r103 = runs.find((r) => r.runId === 'r-103')!;
  const r104 = runs.find((r) => r.runId === 'r-104')!;

  it('produces exact 7-category context sums, 8-part token ring sums, and 100% timing breakdown', () => {
    const snap = computeDshContextSnapshot(th42, r103, INITIAL_IDENTITIES);

    expect(snap.currentContext.categories).toHaveLength(7);
    const catSum = snap.currentContext.categories.reduce((acc, c) => acc + c.tokens, 0);
    expect(catSum).toBe(snap.currentContext.usedTokens);
    expect(snap.currentContext.usedPct).toBeGreaterThan(0);
    expect(snap.currentContext.usedPct).toBeLessThanOrEqual(100);

    const ringSum = snap.tokenStats.ringParts.reduce((acc, p) => acc + p.tokens, 0);
    expect(ringSum).toBe(snap.tokenStats.totalBilledTokens);
    expect(snap.tokenStats.cacheHitPct).toBeGreaterThan(50);

    const timingSum = snap.timingStats.segments.reduce((acc, s) => acc + s.pct, 0);
    expect(timingSum).toBe(100);
    expect(snap.timingStats.tokensPerSec).toBeGreaterThan(0);
  });

  it('tracks compaction overrides and timeline step briefs cleanly', () => {
    const baseline = computeDshContextSnapshot(th42, r104, INITIAL_IDENTITIES);
    const compacted = computeDshContextSnapshot(th42, r104, INITIAL_IDENTITIES, {
      'codex-5.3@laptop': 11_000,
    });

    expect(compacted.currentContext.isCompacted).toBe(true);
    expect(compacted.currentContext.usedTokens).toBe(11_000);
    expect(compacted.currentContext.usedPct).toBeLessThan(baseline.currentContext.usedPct);
    expect(compacted.stats.compactions).toBe(1);
    expect(compacted.stats.prunes).toBeGreaterThan(0);

    expect(compacted.timelineSteps).toHaveLength(runs.length);
    const step104 = compacted.timelineSteps.find((s) => s.runId === 'r-104')!;
    expect(step104.isCompacted).toBe(true);
    expect(step104.userBrief.length).toBeGreaterThan(0);
    expect(step104.inBrief.length).toBeGreaterThan(0);
    expect(step104.responseBrief.length).toBeGreaterThan(0);
  });
});
