import type {
  Identity,
  Thread,
  ThreadPostItem,
  ThreadRunItem,
} from '../types/models';
import { resolveRunUsage } from './harnessTelemetry';
import { prettifyPlainTextMentions } from './identityPrettifier';

export type DshContextCategoryKey =
  | 'system'
  | 'tools'
  | 'user'
  | 'inject'
  | 'skill'
  | 'assistant'
  | 'tool';

export type DshTokenRingKey =
  | 'system'
  | 'tools'
  | 'user'
  | 'inject'
  | 'skill'
  | 'toolCalls'
  | 'thinking'
  | 'answers';

export type DshTimingKey =
  | 'ttft'
  | 'reasoning'
  | 'toolArgs'
  | 'toolRuns'
  | 'answers'
  | 'overhead';

export const DSH_CATEGORY_META: readonly {
  key: DshContextCategoryKey;
  color: string;
}[] = [
  { key: 'system', color: '#6366f1' },
  { key: 'tools', color: '#f59e0b' },
  { key: 'user', color: '#22c55e' },
  { key: 'inject', color: '#a855f7' },
  { key: 'skill', color: '#f97316' },
  { key: 'assistant', color: '#3b82f6' },
  { key: 'tool', color: '#14b8a6' },
];

export const DSH_RING_META: readonly {
  key: DshTokenRingKey;
  color: string;
}[] = [
  { key: 'system', color: '#6366f1' },
  { key: 'tools', color: '#f59e0b' },
  { key: 'user', color: '#22c55e' },
  { key: 'inject', color: '#a855f7' },
  { key: 'skill', color: '#f97316' },
  { key: 'toolCalls', color: '#14b8a6' },
  { key: 'thinking', color: '#8b5cf6' },
  { key: 'answers', color: '#ec4899' },
];

export const DSH_TIMING_META: readonly {
  key: DshTimingKey;
  color: string;
}[] = [
  { key: 'ttft', color: '#3b82f6' },
  { key: 'reasoning', color: '#8b5cf6' },
  { key: 'toolArgs', color: '#f59e0b' },
  { key: 'toolRuns', color: '#14b8a6' },
  { key: 'answers', color: '#ec4899' },
  { key: 'overhead', color: '#94a3b8' },
];

export interface DshCategoryBreakdown {
  key: DshContextCategoryKey;
  color: string;
  tokens: number;
  pct: number;
  windowPct: number;
}

export interface DshTokenRingPart {
  key: DshTokenRingKey;
  color: string;
  tokens: number;
  pct: number;
}

export interface DshTimingSegment {
  key: DshTimingKey;
  color: string;
  pct: number;
}

export interface DshTimelineStep {
  runId: string;
  agent: string;
  triggeredBySeq: number;
  startedAt: string;
  index: number;
  label: string;
  totalTokens: number;
  deltaTokens: number;
  outputTokens: number;
  cacheHitPct: number;
  isRunning: boolean;
  isCompacted: boolean;
  categories: DshCategoryBreakdown[];
  userBrief: string;
  inBrief: string;
  responseBrief: string;
}

export interface DshContextSnapshot {
  currentContext: {
    usedTokens: number;
    limitTokens: number;
    usedPct: number;
    isCompacted: boolean;
    autoCompactReservePct: number;
    outputReservePct: number;
    categories: DshCategoryBreakdown[];
  };
  stats: {
    turns: number;
    steps: number;
    toolCalls: number;
    injections: number;
    compactions: number;
    prunes: number;
    costUsd: number;
    topTools: { name: string; count: number; color: string }[];
  };
  tokenStats: {
    totalBilledTokens: number;
    cacheHitPct: number;
    ringParts: DshTokenRingPart[];
  };
  timingStats: {
    activeTimeLabel: string;
    tokensPerSec?: number;
    segments: DshTimingSegment[];
  };
  timelineSteps: DshTimelineStep[];
}

function hashSeed(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function allocateExactIntegers(total: number, weights: number[]): number[] {
  const cleanTotal = Math.max(0, Math.round(total));
  if (cleanTotal === 0 || weights.length === 0) {
    return weights.map(() => 0);
  }
  const safeWeights = weights.map((w) => Math.max(0, w));
  const sumWeights = safeWeights.reduce((acc, w) => acc + w, 0);
  if (sumWeights <= 0) {
    return weights.map((_, idx) => (idx === 0 ? cleanTotal : 0));
  }

  const raw = safeWeights.map((w) => (cleanTotal * w) / sumWeights);
  const floored = raw.map((v) => Math.floor(v));
  let remainder = cleanTotal - floored.reduce((acc, v) => acc + v, 0);

  const byFraction = raw
    .map((v, idx) => ({ idx, frac: v - floored[idx]! }))
    .sort((a, b) => b.frac - a.frac);

  for (let i = 0; i < remainder; i++) {
    const target = byFraction[i % byFraction.length];
    if (target) {
      floored[target.idx] = (floored[target.idx] ?? 0) + 1;
    }
  }
  return floored;
}

function splitRunCategories(
  run: ThreadRunItem,
  totalTokens: number,
  limitTokens: number,
  isCompacted: boolean,
): DshCategoryBreakdown[] {
  const seed = hashSeed(`${run.runId}:${run.agent}`);
  const toolCount = run.events.filter((e) => e.kind === 'tool').length;
  const blobCount = run.events.filter((e) => e.kind === 'blob').length;
  const mailCount = run.events.filter((e) => e.kind === 'mail').length;
  const thoughtCount = run.events.filter((e) => e.kind === 'thought').length;

  const scale = isCompacted ? 0.55 : 1;
  const weights = [
    12 + (seed % 5), // system
    14 + (seed % 6), // tools schemas
    (6 + Math.min(8, run.triggeredBySeq) * 1.4) * scale, // user
    (11 + blobCount * 6 + mailCount * 5) * (isCompacted ? 1.25 : 1), // inject
    4 + mailCount * 3 + (seed % 4), // skill
    (10 + thoughtCount * 4 + (run.producedPostSeq ? 6 : 2)) * scale, // assistant
    (14 + toolCount * 8) * scale, // tool results
  ];

  const allocations = allocateExactIntegers(totalTokens, weights);
  const safeTotal = totalTokens > 0 ? totalTokens : 1;
  const safeLimit = limitTokens > 0 ? limitTokens : 1;

  return DSH_CATEGORY_META.map((meta, idx) => {
    const tokens = allocations[idx] ?? 0;
    return {
      key: meta.key,
      color: meta.color,
      tokens,
      pct: Math.round((tokens / safeTotal) * 100),
      windowPct: (tokens / safeLimit) * 100,
    };
  });
}

function truncateBrief(text: string, maxLen = 78): string {
  const compact = prettifyPlainTextMentions(text, { mode: 'name-only' })
    .replace(/\s+/g, ' ')
    .trim();
  if (!compact) return '—';
  if (compact.length <= maxLen) return compact;
  return `${compact.slice(0, maxLen - 1)}…`;
}

/**
 * Derives a dsh-context-inspired telemetry snapshot for the active agent run & thread timeline.
 */
export function computeDshContextSnapshot(
  thread: Thread,
  selectedRun: ThreadRunItem,
  identities: readonly Identity[],
  compactedTokensByAgent?: Record<string, number>,
): DshContextSnapshot {
  const byIdentity = new Map(identities.map((id) => [id.address, id]));
  const postBySeq = new Map<number, ThreadPostItem>();
  for (const item of thread.items) {
    if (item.type === 'post') {
      postBySeq.set(item.seq, item);
    }
  }

  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  const latestRunIdForAgent = new Map<string, string>();
  for (const r of runs) {
    latestRunIdForAgent.set(r.agent, r.runId);
  }

  const prevTokensByAgent = new Map<string, number>();
  let previousGlobalTokens = 0;

  const timelineSteps: DshTimelineStep[] = runs.map((run, idx) => {
    const info = byIdentity.get(run.agent);
    const usage = resolveRunUsage(run, info);
    const compactedOverride = compactedTokensByAgent?.[run.agent];
    const isLatestForAgent = latestRunIdForAgent.get(run.agent) === run.runId;
    const isStepCompacted = Boolean(isLatestForAgent && compactedOverride !== undefined);

    const effectiveContextTokens = isStepCompacted
      ? Math.min(usage.contextLimitTokens, compactedOverride!)
      : usage.contextUsedTokens;

    const prevBaseline =
      prevTokensByAgent.get(run.agent) ??
      (idx > 0 ? Math.round(previousGlobalTokens * 0.72) : 0);
    const deltaTokens = idx === 0 ? effectiveContextTokens : effectiveContextTokens - prevBaseline;
    prevTokensByAgent.set(run.agent, effectiveContextTokens);
    previousGlobalTokens = effectiveContextTokens;

    const promptTotal = usage.inputTokens + usage.cachedInputTokens;
    const cacheHitPct =
      promptTotal > 0 ? Math.round((usage.cachedInputTokens / promptTotal) * 1000) / 10 : 0;

    const triggerPost = postBySeq.get(run.triggeredBySeq);
    const firstInputEvent =
      run.events.find((e) => e.kind === 'tool' || e.kind === 'blob' || e.kind === 'mail') ??
      run.events[0];

    return {
      runId: run.runId,
      agent: run.agent,
      triggeredBySeq: run.triggeredBySeq,
      startedAt: run.startedAt,
      index: idx + 1,
      label: `#${run.triggeredBySeq}`,
      totalTokens: effectiveContextTokens,
      deltaTokens,
      outputTokens: usage.outputTokens,
      cacheHitPct,
      isRunning: run.status === 'running',
      isCompacted: isStepCompacted,
      categories: splitRunCategories(
        run,
        effectiveContextTokens,
        usage.contextLimitTokens,
        isStepCompacted,
      ),
      userBrief: truncateBrief(triggerPost ? triggerPost.body : thread.title),
      inBrief: truncateBrief(
        firstInputEvent ? `${firstInputEvent.label} · ${firstInputEvent.detail}` : thread.title,
      ),
      responseBrief: truncateBrief(run.streamPreview ?? run.summary),
    };
  });

  const selectedAgentInfo = byIdentity.get(selectedRun.agent);
  const selectedUsage = resolveRunUsage(selectedRun, selectedAgentInfo);
  const selectedStep =
    timelineSteps.find((s) => s.runId === selectedRun.runId) ??
    timelineSteps[timelineSteps.length - 1];

  const isSelectedCompacted = Boolean(compactedTokensByAgent?.[selectedRun.agent] !== undefined);
  const usedTokens = selectedStep
    ? selectedStep.totalTokens
    : isSelectedCompacted
      ? Math.min(selectedUsage.contextLimitTokens, compactedTokensByAgent![selectedRun.agent]!)
      : selectedUsage.contextUsedTokens;
  const limitTokens = selectedUsage.contextLimitTokens || 1;
  const usedPct = Math.min(100, Math.round((usedTokens / limitTokens) * 1000) / 10);

  const currentCategories =
    selectedStep?.categories ??
    splitRunCategories(selectedRun, usedTokens, limitTokens, isSelectedCompacted);

  const runsForStats = runs.filter((r) => r.agent === selectedRun.agent);
  const statRuns = runsForStats.length > 0 ? runsForStats : runs;

  const toolCounts = new Map<string, number>();
  let toolCalls = 0;
  let injections = 0;
  let steps = 0;
  let totalCostUsd = 0;
  let billedInputFresh = 0;
  let billedInputCached = 0;
  let billedReasoning = 0;
  let billedOutput = 0;

  for (const r of statRuns) {
    const info = byIdentity.get(r.agent);
    const u = resolveRunUsage(r, info);
    billedInputFresh += u.inputTokens;
    billedInputCached += u.cachedInputTokens;
    billedReasoning += u.reasoningTokens;
    billedOutput += u.outputTokens;
    totalCostUsd += u.costUsd;
    steps += Math.max(1, r.events.length);

    for (const ev of r.events) {
      if (ev.kind === 'tool') {
        toolCalls += 1;
        toolCounts.set(ev.label, (toolCounts.get(ev.label) ?? 0) + 1);
      } else if (ev.kind === 'blob' || ev.kind === 'mail') {
        injections += 1;
        toolCounts.set(ev.label, (toolCounts.get(ev.label) ?? 0) + 1);
      }
    }
  }

  const topToolColors = ['#14b8a6', '#3b82f6', '#f59e0b', '#a855f7', '#22c55e'];
  const topTools = [...toolCounts.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, 5)
    .map(([name, count], idx) => ({
      name,
      count,
      color: topToolColors[idx % topToolColors.length]!,
    }));

  const compactions = isSelectedCompacted ? 1 : 0;
  const prunes = isSelectedCompacted ? Math.max(1, toolCalls) : 0;

  const totalBilledTokens = billedInputFresh + billedInputCached + billedReasoning + billedOutput;
  const billedPromptTotal = billedInputFresh + billedInputCached;
  const cacheHitPct =
    billedPromptTotal > 0 ? Math.round((billedInputCached / billedPromptTotal) * 1000) / 10 : 0;

  const catByKey = new Map(currentCategories.map((c) => [c.key, c.tokens]));
  const ringWeights = [
    (catByKey.get('system') ?? 1) + billedInputCached * 0.08,
    (catByKey.get('tools') ?? 1) + billedInputCached * 0.24,
    (catByKey.get('user') ?? 1) + billedInputFresh * 0.12,
    (catByKey.get('inject') ?? 1) + billedInputCached * 0.22,
    (catByKey.get('skill') ?? 1) + billedInputCached * 0.06,
    (catByKey.get('tool') ?? 1) + (catByKey.get('assistant') ?? 1) * 0.35 + billedInputFresh * 0.4,
    Math.max(1, billedReasoning),
    Math.max(1, billedOutput),
  ];
  const ringAllocations = allocateExactIntegers(totalBilledTokens, ringWeights);
  const safeRingTotal = totalBilledTokens > 0 ? totalBilledTokens : 1;
  const ringParts: DshTokenRingPart[] = DSH_RING_META.map((meta, idx) => {
    const tokens = ringAllocations[idx] ?? 0;
    return {
      key: meta.key,
      color: meta.color,
      tokens,
      pct: Math.round((tokens / safeRingTotal) * 1000) / 10,
    };
  });

  const timingSeed = hashSeed(`${selectedRun.runId}:timing`);
  const timingWeights = [
    10 + (timingSeed % 7), // ttft
    24 + Math.min(24, Math.round((billedReasoning / Math.max(1, totalBilledTokens)) * 120)), // reasoning
    7 + Math.min(14, toolCalls * 3), // toolArgs
    16 + Math.min(28, (toolCalls + injections) * 5), // toolRuns
    8 + (timingSeed % 6), // answers
    2, // overhead
  ];
  const timingPcts = allocateExactIntegers(100, timingWeights);
  const timingSegments: DshTimingSegment[] = DSH_TIMING_META.map((meta, idx) => ({
    key: meta.key,
    color: meta.color,
    pct: timingPcts[idx] ?? 0,
  }));

  return {
    currentContext: {
      usedTokens,
      limitTokens,
      usedPct,
      isCompacted: isSelectedCompacted,
      autoCompactReservePct: 12,
      outputReservePct: 8,
      categories: currentCategories,
    },
    stats: {
      turns: statRuns.length,
      steps,
      toolCalls,
      injections,
      compactions,
      prunes,
      costUsd: totalCostUsd,
      topTools,
    },
    tokenStats: {
      totalBilledTokens,
      cacheHitPct,
      ringParts,
    },
    timingStats: {
      activeTimeLabel: selectedRun.duration,
      tokensPerSec: selectedUsage.tokensPerSec,
      segments: timingSegments,
    },
    timelineSteps,
  };
}
