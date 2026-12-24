import type { Identity, RunUsageMetrics, Thread, ThreadRunItem } from '../types/models';

export interface AgentSessionTelemetry {
  address: string; displayName: string; harness: string; model: string;
  sandboxMode: string; reasoningEffort: string; isRunning: boolean; isCompacted: boolean;
  contextUsedTokens: number; contextLimitTokens: number; contextPct: number; contextRemainingTokens: number;
  agentTotalTokens: number; agentFreshInputTokens: number; agentCachedInputTokens: number;
  agentCacheHitPct: number; agentReasoningTokens: number; agentOutputTokens: number;
  agentCostUsd: number; tokensPerSec?: number; runCount: number; toolCalls: number; blobOps: number; latestRunId?: string;
}

export interface ThreadHarnessTelemetry {
  workspaceSlug: string; gitBranch?: string; dirtyFileCount: number;
  totalTokens: number; freshInputTokens: number; cachedInputTokens: number;
  reasoningTokens: number; outputTokens: number; cacheHitPct: number; totalCostUsd: number;
  totalRuns: number; runningRuns: number; totalToolCalls: number; totalBlobOps: number;
  sessions: AgentSessionTelemetry[];
}

export function hashSeed(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function inferModelProfile(identity?: Identity) {
  const m = (identity?.model ?? '').toLowerCase();
  const contextWindow =
    identity?.contextWindow && identity.contextWindow > 0 ? identity.contextWindow
      : m.includes('gemini') ? 1_048_576 : m.includes('claude') ? 200_000 : m.includes('qwen') ? 262_144 : 400_000;
  const price = m.includes('claude-opus') ? { input: 15.0, cached: 1.5, output: 75.0 }
    : m.includes('gemini') ? { input: 1.25, cached: 0.31, output: 10.0 }
    : m.includes('qwen') ? { input: 0.6, cached: 0.15, output: 2.4 }
    : { input: 2.0, cached: 0.5, output: 8.0 };
  const baseSpeed = m.includes('claude') ? 64 : m.includes('qwen') ? 112 : m.includes('gemini') ? 98 : 86;
  return { contextWindow, price, baseSpeed };
}

/** Formats token counts compactly in CLI style (`840`, `42.6k`, `1.05M`). */
export function formatCompactTokens(tokens: number): string {
  const n = Math.max(0, Math.round(tokens));
  if (n < 1_000) return String(n);
  if (n < 1_000_000) {
    const k = n / 1_000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, '')}k`;
  }
  return `${(n / 1_000_000).toFixed(2).replace(/0$/, '').replace(/\.0$/, '')}M`;
}

/** Formats USD cost estimates cleanly (`$0.008`, `$0.42`). */
export function formatUsd(cost: number): string {
  return cost <= 0 ? '$0.00' : `$${cost.toFixed(cost < 0.01 ? 3 : 2)}`;
}

/** Resolves explicit or deterministic CLI-style token, context, cost, and throughput metrics for a run. */
export function resolveRunUsage(run: ThreadRunItem, identity?: Identity): RunUsageMetrics {
  if (run.usage) return run.usage;
  const seed = hashSeed(`${run.runId}:${run.agent}`);
  const { contextWindow: contextLimitTokens, price, baseSpeed } = inferModelProfile(identity);
  const evF = Math.max(1, run.events.length);
  const seqF = Math.max(1, run.triggeredBySeq);
  const running = run.status === 'running';

  const inputTokens = 3_600 + seqF * 1_450 + evF * 680 + (seed % 1_200);
  const cachedInputTokens = Math.round((18_400 + seqF * 9_800 + evF * 2_900) * (0.85 + (seed % 30) / 100));
  const reasoningTokens = running ? 1_900 + evF * 620 + (seed % 480) : 2_600 + evF * 940 + (seed % 850);
  const outputTokens = running ? 420 + evF * 180 : 860 + evF * 390 + (seed % 340);

  return {
    inputTokens, cachedInputTokens, outputTokens, reasoningTokens,
    contextUsedTokens: Math.min(Math.round(contextLimitTokens * 0.94), cachedInputTokens + inputTokens + reasoningTokens + outputTokens),
    contextLimitTokens,
    costUsd: (inputTokens * price.input + cachedInputTokens * price.cached + (reasoningTokens + outputTokens) * price.output) / 1_000_000,
    tokensPerSec: baseSpeed + (seed % 19),
  };
}

/** Aggregates thread-level and per-agent CLI telemetry (context window, token split, cache rate, cost, tools). */
export function computeThreadHarnessTelemetry(
  thread: Thread,
  identities: readonly Identity[],
  env: { workspaceSlug: string; gitBranch?: string; dirtyFileCount: number; compactedTokensByAgent?: Record<string, number> },
): ThreadHarnessTelemetry {
  const byIdentity = new Map(identities.map((id) => [id.address, id]));
  const runs: ThreadRunItem[] = [];
  let postCount = 0;
  for (const item of thread.items) {
    if (item.type === 'run') runs.push(item);
    else if (item.type === 'post') postCount += 1;
  }

  const agentOrder: string[] = [];
  const registerAgent = (addr: string) => {
    if (byIdentity.get(addr)?.kind === 'agent' && !agentOrder.includes(addr)) agentOrder.push(addr);
  };
  for (const r of runs) registerAgent(r.agent);
  for (const p of thread.participants) if (p.subscribed) registerAgent(p.address);
  if (thread.summaryAgent) registerAgent(thread.summaryAgent);

  const accByAgent = new Map(agentOrder.map((addr) => [addr, {
    runs: [] as ThreadRunItem[], fresh: 0, cached: 0, reasoning: 0, output: 0, cost: 0, toolCalls: 0, blobOps: 0,
    latestContextUsed: Math.round(6_400 + postCount * 1_900),
    latestContextLimit: inferModelProfile(byIdentity.get(addr)).contextWindow,
    latestSpeed: undefined as number | undefined, isRunning: false,
  }]));

  let freshInputTokens = 0, cachedInputTokens = 0, reasoningTokens = 0, outputTokens = 0;
  let totalCostUsd = 0, runningRuns = 0, totalToolCalls = 0, totalBlobOps = 0;

  for (const run of runs) {
    const usage = resolveRunUsage(run, byIdentity.get(run.agent));
    if (run.status === 'running') runningRuns += 1;
    let toolCount = 0, blobCount = 0;
    for (const e of run.events) {
      if (e.kind === 'tool') toolCount += 1;
      else if (e.kind === 'blob') blobCount += 1;
    }
    totalToolCalls += toolCount; totalBlobOps += blobCount;
    freshInputTokens += usage.inputTokens; cachedInputTokens += usage.cachedInputTokens;
    reasoningTokens += usage.reasoningTokens; outputTokens += usage.outputTokens;
    totalCostUsd += usage.costUsd;

    const acc = accByAgent.get(run.agent);
    if (acc) {
      acc.runs.push(run);
      acc.fresh += usage.inputTokens; acc.cached += usage.cachedInputTokens;
      acc.reasoning += usage.reasoningTokens; acc.output += usage.outputTokens;
      acc.cost += usage.costUsd; acc.toolCalls += toolCount; acc.blobOps += blobCount;
      acc.latestContextUsed = usage.contextUsedTokens; acc.latestContextLimit = usage.contextLimitTokens;
      if (usage.tokensPerSec !== undefined) acc.latestSpeed = usage.tokensPerSec;
      if (run.status === 'running') acc.isRunning = true;
    }
  }

  const sessions: AgentSessionTelemetry[] = agentOrder.map((addr) => {
    const info = byIdentity.get(addr);
    const acc = accByAgent.get(addr)!;
    const compactedOverride = env.compactedTokensByAgent?.[addr];
    const contextUsedTokens = Math.min(acc.latestContextLimit, compactedOverride ?? acc.latestContextUsed);
    const promptTotal = acc.fresh + acc.cached;
    return {
      address: addr, displayName: info?.displayName ?? addr, harness: info?.harness ?? 'harness',
      model: info?.model ?? 'default', sandboxMode: info?.sandboxMode ?? 'read-only',
      reasoningEffort: info?.reasoningEffort ?? 'high', isRunning: acc.isRunning,
      isCompacted: compactedOverride !== undefined, contextUsedTokens, contextLimitTokens: acc.latestContextLimit,
      contextPct: acc.latestContextLimit > 0 ? Math.min(100, Math.round((contextUsedTokens / acc.latestContextLimit) * 100)) : 0,
      contextRemainingTokens: Math.max(0, acc.latestContextLimit - contextUsedTokens),
      agentTotalTokens: acc.fresh + acc.cached + acc.reasoning + acc.output,
      agentFreshInputTokens: acc.fresh, agentCachedInputTokens: acc.cached,
      agentCacheHitPct: promptTotal > 0 ? Math.round((acc.cached / promptTotal) * 100) : 0,
      agentReasoningTokens: acc.reasoning, agentOutputTokens: acc.output, agentCostUsd: acc.cost,
      tokensPerSec: acc.latestSpeed, runCount: acc.runs.length, toolCalls: acc.toolCalls,
      blobOps: acc.blobOps, latestRunId: acc.runs[acc.runs.length - 1]?.runId,
    };
  });

  const totalPrompt = freshInputTokens + cachedInputTokens;
  return {
    workspaceSlug: env.workspaceSlug, gitBranch: env.gitBranch, dirtyFileCount: env.dirtyFileCount,
    totalTokens: freshInputTokens + cachedInputTokens + reasoningTokens + outputTokens,
    freshInputTokens, cachedInputTokens, reasoningTokens, outputTokens,
    cacheHitPct: totalPrompt > 0 ? Math.round((cachedInputTokens / totalPrompt) * 100) : 0,
    totalCostUsd, totalRuns: runs.length, runningRuns, totalToolCalls, totalBlobOps, sessions,
  };
}
