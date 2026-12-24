import type { Identity, Thread, ThreadPostItem, ThreadRunItem } from '../types/models';
import { hashSeed, resolveRunUsage } from './harnessTelemetry';
import { prettifyPlainTextMentions } from './identityPrettifier';

export type DshContextCategoryKey = 'system' | 'tools' | 'user' | 'inject' | 'skill' | 'assistant' | 'tool';
export type DshTokenRingKey = 'system' | 'tools' | 'user' | 'inject' | 'skill' | 'toolCalls' | 'thinking' | 'answers';
export type DshTimingKey = 'ttft' | 'reasoning' | 'toolArgs' | 'toolRuns' | 'answers' | 'overhead';

export const DSH_CATEGORY_META: readonly { key: DshContextCategoryKey; color: string }[] = [
  { key: 'system', color: '#6366f1' }, { key: 'tools', color: '#f59e0b' }, { key: 'user', color: '#22c55e' },
  { key: 'inject', color: '#a855f7' }, { key: 'skill', color: '#f97316' }, { key: 'assistant', color: '#3b82f6' },
  { key: 'tool', color: '#14b8a6' },
];

export const DSH_RING_META: readonly { key: DshTokenRingKey; color: string }[] = [
  { key: 'system', color: '#6366f1' }, { key: 'tools', color: '#f59e0b' }, { key: 'user', color: '#22c55e' },
  { key: 'inject', color: '#a855f7' }, { key: 'skill', color: '#f97316' }, { key: 'toolCalls', color: '#14b8a6' },
  { key: 'thinking', color: '#8b5cf6' }, { key: 'answers', color: '#ec4899' },
];

export const DSH_TIMING_META: readonly { key: DshTimingKey; color: string }[] = [
  { key: 'ttft', color: '#3b82f6' }, { key: 'reasoning', color: '#8b5cf6' }, { key: 'toolArgs', color: '#f59e0b' },
  { key: 'toolRuns', color: '#14b8a6' }, { key: 'answers', color: '#ec4899' }, { key: 'overhead', color: '#94a3b8' },
];

export interface DshCategoryBreakdown { key: DshContextCategoryKey; color: string; tokens: number; pct: number; windowPct: number; }
export interface DshTokenRingPart { key: DshTokenRingKey; color: string; tokens: number; pct: number; }
export interface DshTimingSegment { key: DshTimingKey; color: string; pct: number; }

export interface DshTimelineStep {
  runId: string; agent: string; triggeredBySeq: number; startedAt: string;
  index: number; label: string; totalTokens: number; deltaTokens: number;
  outputTokens: number; cacheHitPct: number; isRunning: boolean; isCompacted: boolean;
  categories: DshCategoryBreakdown[]; userBrief: string; inBrief: string; responseBrief: string;
}

export interface DshContextSnapshot {
  currentContext: {
    usedTokens: number; limitTokens: number; usedPct: number; isCompacted: boolean;
    autoCompactReservePct: number; outputReservePct: number; categories: DshCategoryBreakdown[];
  };
  stats: {
    turns: number; steps: number; toolCalls: number; injections: number;
    compactions: number; prunes: number; costUsd: number;
    topTools: { name: string; count: number; color: string }[];
  };
  tokenStats: { totalBilledTokens: number; cacheHitPct: number; ringParts: DshTokenRingPart[]; };
  timingStats: { activeTimeLabel: string; tokensPerSec?: number; segments: DshTimingSegment[]; };
  timelineSteps: DshTimelineStep[];
}

const TOP_TOOL_COLORS = ['#14b8a6', '#3b82f6', '#f59e0b', '#a855f7', '#22c55e'];
const roundPct1 = (num: number, den: number) => (den > 0 ? Math.round((num / den) * 1000) / 10 : 0);

function allocateExactIntegers(total: number, weights: number[]): number[] {
  const cleanTotal = Math.max(0, Math.round(total));
  if (cleanTotal === 0 || weights.length === 0) return weights.map(() => 0);
  const safe = weights.map((w) => Math.max(0, w));
  const sum = safe.reduce((acc, w) => acc + w, 0);
  if (sum <= 0) return weights.map((_, i) => (i === 0 ? cleanTotal : 0));

  const raw = safe.map((w) => (cleanTotal * w) / sum);
  const floored = raw.map(Math.floor);
  const remainder = cleanTotal - floored.reduce((acc, v) => acc + v, 0);
  const byFrac = raw.map((v, idx) => ({ idx, frac: v - floored[idx]! })).sort((a, b) => b.frac - a.frac);
  for (let i = 0; i < remainder; i++) {
    const target = byFrac[i % byFrac.length];
    if (target) floored[target.idx] = (floored[target.idx] ?? 0) + 1;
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
  let toolCount = 0, blobCount = 0, mailCount = 0, thoughtCount = 0;
  for (const e of run.events) {
    if (e.kind === 'tool') toolCount += 1;
    else if (e.kind === 'blob') blobCount += 1;
    else if (e.kind === 'mail') mailCount += 1;
    else if (e.kind === 'thought') thoughtCount += 1;
  }
  const scale = isCompacted ? 0.55 : 1;
  const alloc = allocateExactIntegers(totalTokens, [
    12 + (seed % 5), 14 + (seed % 6), (6 + Math.min(8, run.triggeredBySeq) * 1.4) * scale,
    (11 + blobCount * 6 + mailCount * 5) * (isCompacted ? 1.25 : 1), 4 + mailCount * 3 + (seed % 4),
    (10 + thoughtCount * 4 + (run.producedPostSeq ? 6 : 2)) * scale, (14 + toolCount * 8) * scale,
  ]);
  const safeTotal = totalTokens || 1;
  const safeLimit = limitTokens || 1;
  return DSH_CATEGORY_META.map((meta, idx) => {
    const tokens = alloc[idx] ?? 0;
    return { ...meta, tokens, pct: Math.round((tokens / safeTotal) * 100), windowPct: (tokens / safeLimit) * 100 };
  });
}

function truncateBrief(text: string, maxLen = 78): string {
  const compact = prettifyPlainTextMentions(text, { mode: 'name-only' }).replace(/\s+/g, ' ').trim();
  return !compact ? '—' : compact.length <= maxLen ? compact : `${compact.slice(0, maxLen - 1)}…`;
}

/** Derives a dsh-context-inspired telemetry snapshot for the active agent run & thread timeline. */
export function computeDshContextSnapshot(
  thread: Thread,
  selectedRun: ThreadRunItem,
  identities: readonly Identity[],
  compactedTokensByAgent?: Record<string, number>,
): DshContextSnapshot {
  const byIdentity = new Map(identities.map((id) => [id.address, id]));
  const postBySeq = new Map<number, ThreadPostItem>();
  const runs: ThreadRunItem[] = [];
  const latestRunIdForAgent = new Map<string, string>();
  for (const item of thread.items) {
    if (item.type === 'post') postBySeq.set(item.seq, item);
    else if (item.type === 'run') {
      runs.push(item);
      latestRunIdForAgent.set(item.agent, item.runId);
    }
  }

  const prevTokensByAgent = new Map<string, number>();
  let prevGlobal = 0;
  const timelineSteps: DshTimelineStep[] = runs.map((run, idx) => {
    const usage = resolveRunUsage(run, byIdentity.get(run.agent));
    const compactedOverride = compactedTokensByAgent?.[run.agent];
    const isStepCompacted = Boolean(latestRunIdForAgent.get(run.agent) === run.runId && compactedOverride !== undefined);
    const totalTokens = isStepCompacted ? Math.min(usage.contextLimitTokens, compactedOverride!) : usage.contextUsedTokens;
    const prevBase = prevTokensByAgent.get(run.agent) ?? (idx > 0 ? Math.round(prevGlobal * 0.72) : 0);
    prevTokensByAgent.set(run.agent, totalTokens);
    prevGlobal = totalTokens;

    const triggerPost = postBySeq.get(run.triggeredBySeq);
    const firstInput = run.events.find((e) => e.kind === 'tool' || e.kind === 'blob' || e.kind === 'mail') ?? run.events[0];
    return {
      runId: run.runId, agent: run.agent, triggeredBySeq: run.triggeredBySeq, startedAt: run.startedAt,
      index: idx + 1, label: `#${run.triggeredBySeq}`, totalTokens, deltaTokens: idx === 0 ? totalTokens : totalTokens - prevBase,
      outputTokens: usage.outputTokens, cacheHitPct: roundPct1(usage.cachedInputTokens, usage.inputTokens + usage.cachedInputTokens),
      isRunning: run.status === 'running', isCompacted: isStepCompacted,
      categories: splitRunCategories(run, totalTokens, usage.contextLimitTokens, isStepCompacted),
      userBrief: truncateBrief(triggerPost ? triggerPost.body : thread.title),
      inBrief: truncateBrief(firstInput ? `${firstInput.label} · ${firstInput.detail}` : thread.title),
      responseBrief: truncateBrief(run.streamPreview ?? run.summary),
    };
  });

  const selectedUsage = resolveRunUsage(selectedRun, byIdentity.get(selectedRun.agent));
  const selectedStep = timelineSteps.find((s) => s.runId === selectedRun.runId) ?? timelineSteps[timelineSteps.length - 1];
  const isSelectedCompacted = compactedTokensByAgent?.[selectedRun.agent] !== undefined;
  const usedTokens = selectedStep?.totalTokens ?? (isSelectedCompacted
    ? Math.min(selectedUsage.contextLimitTokens, compactedTokensByAgent![selectedRun.agent]!)
    : selectedUsage.contextUsedTokens);
  const limitTokens = selectedUsage.contextLimitTokens || 1;
  const currentCategories = selectedStep?.categories ?? splitRunCategories(selectedRun, usedTokens, limitTokens, isSelectedCompacted);

  const agentRuns = runs.filter((r) => r.agent === selectedRun.agent);
  const statRuns = agentRuns.length > 0 ? agentRuns : runs;
  const toolCounts = new Map<string, number>();
  let toolCalls = 0, injections = 0, steps = 0, costUsd = 0;
  let billedFresh = 0, billedCached = 0, billedReasoning = 0, billedOutput = 0;

  for (const r of statRuns) {
    const u = resolveRunUsage(r, byIdentity.get(r.agent));
    billedFresh += u.inputTokens; billedCached += u.cachedInputTokens;
    billedReasoning += u.reasoningTokens; billedOutput += u.outputTokens;
    costUsd += u.costUsd; steps += Math.max(1, r.events.length);
    for (const ev of r.events) {
      if (ev.kind === 'tool') { toolCalls += 1; toolCounts.set(ev.label, (toolCounts.get(ev.label) ?? 0) + 1); }
      else if (ev.kind === 'blob' || ev.kind === 'mail') { injections += 1; toolCounts.set(ev.label, (toolCounts.get(ev.label) ?? 0) + 1); }
    }
  }

  const totalBilledTokens = billedFresh + billedCached + billedReasoning + billedOutput;
  const catTok = (k: DshContextCategoryKey) => currentCategories.find((c) => c.key === k)?.tokens ?? 1;
  const ringAlloc = allocateExactIntegers(totalBilledTokens, [
    catTok('system') + billedCached * 0.08, catTok('tools') + billedCached * 0.24,
    catTok('user') + billedFresh * 0.12, catTok('inject') + billedCached * 0.22,
    catTok('skill') + billedCached * 0.06, catTok('tool') + catTok('assistant') * 0.35 + billedFresh * 0.4,
    Math.max(1, billedReasoning), Math.max(1, billedOutput),
  ]);
  const timingSeed = hashSeed(`${selectedRun.runId}:timing`);
  const timingPcts = allocateExactIntegers(100, [
    10 + (timingSeed % 7), 24 + Math.min(24, Math.round((billedReasoning / Math.max(1, totalBilledTokens)) * 120)),
    7 + Math.min(14, toolCalls * 3), 16 + Math.min(28, (toolCalls + injections) * 5), 8 + (timingSeed % 6), 2,
  ]);

  return {
    currentContext: {
      usedTokens, limitTokens, usedPct: Math.min(100, roundPct1(usedTokens, limitTokens)),
      isCompacted: isSelectedCompacted, autoCompactReservePct: 12, outputReservePct: 8, categories: currentCategories,
    },
    stats: {
      turns: statRuns.length, steps, toolCalls, injections,
      compactions: isSelectedCompacted ? 1 : 0, prunes: isSelectedCompacted ? Math.max(1, toolCalls) : 0, costUsd,
      topTools: [...toolCounts.entries()]
        .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
        .slice(0, 5)
        .map(([name, count], idx) => ({ name, count, color: TOP_TOOL_COLORS[idx % TOP_TOOL_COLORS.length]! })),
    },
    tokenStats: {
      totalBilledTokens, cacheHitPct: roundPct1(billedCached, billedFresh + billedCached),
      ringParts: DSH_RING_META.map((meta, idx) => {
        const tokens = ringAlloc[idx] ?? 0;
        return { ...meta, tokens, pct: roundPct1(tokens, totalBilledTokens) };
      }),
    },
    timingStats: {
      activeTimeLabel: selectedRun.duration, tokensPerSec: selectedUsage.tokensPerSec,
      segments: DSH_TIMING_META.map((meta, idx) => ({ ...meta, pct: timingPcts[idx] ?? 0 })),
    },
    timelineSteps,
  };
}
