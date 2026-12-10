import type {
  Identity,
  RunUsageMetrics,
  Thread,
  ThreadPostItem,
  ThreadRunItem,
} from '../types/models';

export interface AgentSessionTelemetry {
  address: string;
  displayName: string;
  harness: string;
  model: string;
  sandboxMode: string;
  reasoningEffort: string;
  isRunning: boolean;
  isCompacted: boolean;
  contextUsedTokens: number;
  contextLimitTokens: number;
  contextPct: number;
  contextRemainingTokens: number;
  agentTotalTokens: number;
  agentFreshInputTokens: number;
  agentCachedInputTokens: number;
  agentCacheHitPct: number;
  agentReasoningTokens: number;
  agentOutputTokens: number;
  agentCostUsd: number;
  tokensPerSec?: number;
  runCount: number;
  toolCalls: number;
  blobOps: number;
  latestRunId?: string;
}

export interface ThreadHarnessTelemetry {
  workspaceSlug: string;
  gitBranch?: string;
  dirtyFileCount: number;
  totalTokens: number;
  freshInputTokens: number;
  cachedInputTokens: number;
  reasoningTokens: number;
  outputTokens: number;
  cacheHitPct: number;
  totalCostUsd: number;
  totalRuns: number;
  runningRuns: number;
  totalToolCalls: number;
  totalBlobOps: number;
  sessions: AgentSessionTelemetry[];
}

function hashSeed(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function inferDefaultContextWindow(identity?: Identity): number {
  if (identity?.contextWindow && identity.contextWindow > 0) {
    return identity.contextWindow;
  }
  const model = (identity?.model ?? '').toLowerCase();
  if (model.includes('gemini')) return 1_048_576;
  if (model.includes('claude')) return 200_000;
  if (model.includes('qwen')) return 262_144;
  return 400_000;
}

function inferModelPricingPerMillion(identity?: Identity): {
  input: number;
  cached: number;
  output: number;
} {
  const model = (identity?.model ?? '').toLowerCase();
  if (model.includes('claude-opus')) {
    return { input: 15.0, cached: 1.5, output: 75.0 };
  }
  if (model.includes('gemini')) {
    return { input: 1.25, cached: 0.31, output: 10.0 };
  }
  if (model.includes('qwen')) {
    return { input: 0.6, cached: 0.15, output: 2.4 };
  }
  return { input: 2.0, cached: 0.5, output: 8.0 };
}

/** Formats token counts compactly in CLI style (`840`, `42.6k`, `1.05M`). */
export function formatCompactTokens(tokens: number): string {
  const n = Math.max(0, Math.round(tokens));
  if (n < 1_000) return String(n);
  if (n < 1_000_000) {
    const k = n / 1_000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, '')}k`;
  }
  const m = n / 1_000_000;
  return `${m.toFixed(2).replace(/0$/, '').replace(/\.0$/, '')}M`;
}

/** Formats USD cost estimates cleanly (`$0.008`, `$0.42`). */
export function formatUsd(cost: number): string {
  if (cost <= 0) return '$0.00';
  if (cost < 0.01) return `$${cost.toFixed(3)}`;
  return `$${cost.toFixed(2)}`;
}

/**
 * Resolves explicit or deterministic CLI-style token, context, cost, and throughput metrics for a run.
 */
export function resolveRunUsage(
  run: ThreadRunItem,
  identity?: Identity,
): RunUsageMetrics {
  if (run.usage) return run.usage;

  const seed = hashSeed(`${run.runId}:${run.agent}`);
  const contextLimitTokens = inferDefaultContextWindow(identity);
  const eventFactor = Math.max(1, run.events.length);
  const seqFactor = Math.max(1, run.triggeredBySeq);

  const freshInputTokens = 3_600 + seqFactor * 1_450 + eventFactor * 680 + (seed % 1_200);
  const cachedInputTokens = Math.round(
    (18_400 + seqFactor * 9_800 + run.hop * 6_400 + eventFactor * 2_900) *
      (0.85 + ((seed % 30) / 100)),
  );
  const reasoningTokens =
    run.status === 'running'
      ? 1_900 + eventFactor * 620 + (seed % 480)
      : 2_600 + eventFactor * 940 + (seed % 850);
  const outputTokens =
    run.status === 'running'
      ? 420 + eventFactor * 180
      : 860 + eventFactor * 390 + (seed % 340);

  const contextUsedTokens = Math.min(
    Math.round(contextLimitTokens * 0.94),
    cachedInputTokens + freshInputTokens + reasoningTokens + outputTokens,
  );

  const price = inferModelPricingPerMillion(identity);
  const costUsd =
    (freshInputTokens * price.input +
      cachedInputTokens * price.cached +
      (reasoningTokens + outputTokens) * price.output) /
    1_000_000;

  const modelLower = (identity?.model ?? '').toLowerCase();
  const baseSpeed = modelLower.includes('claude')
    ? 64
    : modelLower.includes('qwen')
      ? 112
      : modelLower.includes('gemini')
        ? 98
        : 86;
  const tokensPerSec = baseSpeed + (seed % 19);

  return {
    inputTokens: freshInputTokens,
    cachedInputTokens,
    outputTokens,
    reasoningTokens,
    contextUsedTokens,
    contextLimitTokens,
    costUsd,
    tokensPerSec,
  };
}

/**
 * Aggregates thread-level and per-agent CLI telemetry (context window, token split, cache rate, cost, tools).
 */
export function computeThreadHarnessTelemetry(
  thread: Thread,
  identities: readonly Identity[],
  env: {
    workspaceSlug: string;
    gitBranch?: string;
    dirtyFileCount: number;
    compactedTokensByAgent?: Record<string, number>;
  },
): ThreadHarnessTelemetry {
  const byIdentity = new Map(identities.map((id) => [id.address, id]));
  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  const posts = thread.items.filter((item): item is ThreadPostItem => item.type === 'post');

  const agentOrder: string[] = [];
  const registerAgent = (addr: string) => {
    const info = byIdentity.get(addr);
    if (info?.kind === 'agent' && !agentOrder.includes(addr)) {
      agentOrder.push(addr);
    }
  };

  for (const r of runs) registerAgent(r.agent);
  for (const p of thread.participants) {
    if (p.subscribed) registerAgent(p.address);
  }
  if (thread.summaryAgent) registerAgent(thread.summaryAgent);

  let totalFresh = 0;
  let totalCached = 0;
  let totalReasoning = 0;
  let totalOutput = 0;
  let totalCostUsd = 0;
  let runningRuns = 0;
  let totalToolCalls = 0;
  let totalBlobOps = 0;

  interface AgentAccum {
    runs: ThreadRunItem[];
    fresh: number;
    cached: number;
    reasoning: number;
    output: number;
    cost: number;
    toolCalls: number;
    blobOps: number;
    latestContextUsed: number;
    latestContextLimit: number;
    latestSpeed?: number;
    isRunning: boolean;
  }

  const accByAgent = new Map<string, AgentAccum>();
  for (const addr of agentOrder) {
    const info = byIdentity.get(addr);
    accByAgent.set(addr, {
      runs: [],
      fresh: 0,
      cached: 0,
      reasoning: 0,
      output: 0,
      cost: 0,
      toolCalls: 0,
      blobOps: 0,
      latestContextUsed: Math.round(6_400 + posts.length * 1_900),
      latestContextLimit: inferDefaultContextWindow(info),
      isRunning: false,
    });
  }

  for (const run of runs) {
    const info = byIdentity.get(run.agent);
    const usage = resolveRunUsage(run, info);
    if (run.status === 'running') runningRuns += 1;

    const toolCount = run.events.filter((e) => e.kind === 'tool').length;
    const blobCount = run.events.filter((e) => e.kind === 'blob').length;
    totalToolCalls += toolCount;
    totalBlobOps += blobCount;

    totalFresh += usage.inputTokens;
    totalCached += usage.cachedInputTokens;
    totalReasoning += usage.reasoningTokens;
    totalOutput += usage.outputTokens;
    totalCostUsd += usage.costUsd;

    const acc = accByAgent.get(run.agent);
    if (acc) {
      acc.runs.push(run);
      acc.fresh += usage.inputTokens;
      acc.cached += usage.cachedInputTokens;
      acc.reasoning += usage.reasoningTokens;
      acc.output += usage.outputTokens;
      acc.cost += usage.costUsd;
      acc.toolCalls += toolCount;
      acc.blobOps += blobCount;
      acc.latestContextUsed = usage.contextUsedTokens;
      acc.latestContextLimit = usage.contextLimitTokens;
      if (usage.tokensPerSec !== undefined) {
        acc.latestSpeed = usage.tokensPerSec;
      }
      if (run.status === 'running') {
        acc.isRunning = true;
      }
    }
  }

  const sessions: AgentSessionTelemetry[] = agentOrder.map((addr) => {
    const info = byIdentity.get(addr);
    const acc = accByAgent.get(addr)!;
    const compactedOverride = env.compactedTokensByAgent?.[addr];
    const isCompacted = compactedOverride !== undefined;
    const contextUsedTokens = Math.min(
      acc.latestContextLimit,
      compactedOverride ?? acc.latestContextUsed,
    );
    const contextPct =
      acc.latestContextLimit > 0
        ? Math.min(100, Math.round((contextUsedTokens / acc.latestContextLimit) * 100))
        : 0;
    const contextRemainingTokens = Math.max(0, acc.latestContextLimit - contextUsedTokens);

    const agentTotalTokens = acc.fresh + acc.cached + acc.reasoning + acc.output;
    const agentPromptTotal = acc.fresh + acc.cached;
    const agentCacheHitPct =
      agentPromptTotal > 0 ? Math.round((acc.cached / agentPromptTotal) * 100) : 0;
    const latestRun = acc.runs[acc.runs.length - 1];

    return {
      address: addr,
      displayName: info?.displayName ?? addr,
      harness: info?.harness ?? 'harness',
      model: info?.model ?? 'default',
      sandboxMode: info?.sandboxMode ?? 'workspace-write',
      reasoningEffort: info?.reasoningEffort ?? 'high',
      isRunning: acc.isRunning,
      isCompacted,
      contextUsedTokens,
      contextLimitTokens: acc.latestContextLimit,
      contextPct,
      contextRemainingTokens,
      agentTotalTokens,
      agentFreshInputTokens: acc.fresh,
      agentCachedInputTokens: acc.cached,
      agentCacheHitPct,
      agentReasoningTokens: acc.reasoning,
      agentOutputTokens: acc.output,
      agentCostUsd: acc.cost,
      tokensPerSec: acc.latestSpeed,
      runCount: acc.runs.length,
      toolCalls: acc.toolCalls,
      blobOps: acc.blobOps,
      latestRunId: latestRun?.runId,
    };
  });

  const totalTokens = totalFresh + totalCached + totalReasoning + totalOutput;
  const totalPrompt = totalFresh + totalCached;
  const cacheHitPct = totalPrompt > 0 ? Math.round((totalCached / totalPrompt) * 100) : 0;

  return {
    workspaceSlug: env.workspaceSlug,
    gitBranch: env.gitBranch,
    dirtyFileCount: env.dirtyFileCount,
    totalTokens,
    freshInputTokens: totalFresh,
    cachedInputTokens: totalCached,
    reasoningTokens: totalReasoning,
    outputTokens: totalOutput,
    cacheHitPct,
    totalCostUsd,
    totalRuns: runs.length,
    runningRuns,
    totalToolCalls,
    totalBlobOps,
    sessions,
  };
}
