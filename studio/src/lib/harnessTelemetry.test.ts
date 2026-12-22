import { describe, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../__tests__/fixtures';
import {
  computeThreadHarnessTelemetry,
  formatCompactTokens,
  formatUsd,
  resolveRunUsage,
} from './harnessTelemetry';

describe('harnessTelemetry utilities', () => {
  it('formats token counts and USD cost cleanly', () => {
    expect(formatCompactTokens(840)).toBe('840');
    expect(formatCompactTokens(42_600)).toBe('42.6k');
    expect(formatCompactTokens(400_000)).toBe('400k');
    expect(formatCompactTokens(1_048_576)).toBe('1.05M');
    expect(formatUsd(0)).toBe('$0.00');
    expect(formatUsd(0.0042)).toBe('$0.004');
    expect(formatUsd(0.427)).toBe('$0.43');
  });

  it('computes thread-wide and per-agent context/token/cost telemetry for th-42', () => {
    const th42 = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const telemetry = computeThreadHarnessTelemetry(th42, INITIAL_IDENTITIES, {
      workspaceSlug: 'th-42',
      gitBranch: 'fix/axi-bresp-backpressure',
      dirtyFileCount: 2,
    });

    expect(telemetry.totalRuns).toBe(4);
    expect(telemetry.runningRuns).toBe(1);
    expect(telemetry.totalTokens).toBeGreaterThan(0);
    expect(telemetry.cacheHitPct).toBeGreaterThan(50);
    expect(telemetry.totalCostUsd).toBeGreaterThan(0);
    expect(telemetry.sessions.map((s) => s.address)).toEqual([
      'codex-5.3@laptop',
      'claude-opus@idc',
      'qwen-coder@laptop',
    ]);

    const qwen = telemetry.sessions.find((s) => s.address === 'qwen-coder@laptop')!;
    expect(qwen.isRunning).toBe(true);
    expect(qwen.contextLimitTokens).toBe(262_144);
    expect(qwen.contextUsedTokens).toBeGreaterThan(0);
    expect(qwen.tokensPerSec).toBeGreaterThan(0);
    expect(qwen.agentFreshInputTokens).toBeGreaterThan(0);
    expect(qwen.agentCachedInputTokens).toBeGreaterThan(0);
    expect(qwen.blobOps).toBe(1);
    expect(
      qwen.agentFreshInputTokens +
        qwen.agentCachedInputTokens +
        qwen.agentReasoningTokens +
        qwen.agentOutputTokens,
    ).toBe(qwen.agentTotalTokens);

    const r101 = th42.items.find((i) => i.type === 'run' && i.runId === 'r-101');
    expect(r101?.type).toBe('run');
    if (r101?.type === 'run') {
      const usage = resolveRunUsage(
        r101,
        INITIAL_IDENTITIES.find((id) => id.address === r101.agent),
      );
      expect(usage.cachedInputTokens).toBeGreaterThan(usage.inputTokens);
      expect(usage.contextUsedTokens).toBeLessThanOrEqual(usage.contextLimitTokens);
    }
  });

  it('applies context compaction overrides while keeping cumulative token totals intact', () => {
    const th42 = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const baseline = computeThreadHarnessTelemetry(th42, INITIAL_IDENTITIES, {
      workspaceSlug: 'th-42',
      dirtyFileCount: 0,
    });
    const compacted = computeThreadHarnessTelemetry(th42, INITIAL_IDENTITIES, {
      workspaceSlug: 'th-42',
      dirtyFileCount: 0,
      compactedTokensByAgent: { 'codex-5.3@laptop': 9_500 },
    });

    const codexBefore = baseline.sessions.find((s) => s.address === 'codex-5.3@laptop')!;
    const codexAfter = compacted.sessions.find((s) => s.address === 'codex-5.3@laptop')!;
    expect(codexAfter.isCompacted).toBe(true);
    expect(codexAfter.contextUsedTokens).toBe(9_500);
    expect(codexAfter.contextPct).toBeLessThan(codexBefore.contextPct);
    expect(compacted.totalTokens).toBe(baseline.totalTokens);
  });
});
