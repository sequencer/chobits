import { useSyncExternalStore } from 'react';
import { threadActivity } from './threadActivity';
import { parseIdentityAddress } from '../api/wakePlan';
import { matchesThreadIdentity, type ExecutionGateHold, type Identity, type Thread } from '../types/models';

export const AUTO_SUMMARY_SETTLE_MS = 450;
/** Idle / away threshold before automatic recap fires (matches Codex CLI's 3-minute idle window). */
export const AUTO_SUMMARY_IDLE_MS = 3 * 60_000;
/** Minimum cooldown between automatic summary refreshes. */
export const AUTO_SUMMARY_COOLDOWN_MS = 5 * 60_000;
/** Minimum uncovered posts or characters before refreshing an existing summary (matches Codex CLI's 3-turn gate). */
export const AUTO_SUMMARY_MIN_NEW_POSTS = 3;
export const AUTO_SUMMARY_MIN_NEW_CHARS = 400;

export interface ResolvedSummaryAgent { mode: 'auto' | 'pinned'; address: string | null; identity: Identity | null; }

function autoSummaryPreferenceKey(viewer: string) { return `chobits:auto-summary-off:${viewer}`; }
const AUTO_SUMMARY_PREF_EVENT = 'chobits:auto-summary-preference';

function subscribeAutoSummaryPreference(notify: () => void) {
  window.addEventListener(AUTO_SUMMARY_PREF_EVENT, notify);
  window.addEventListener('storage', notify);
  return () => {
    window.removeEventListener(AUTO_SUMMARY_PREF_EVENT, notify);
    window.removeEventListener('storage', notify);
  };
}

export function getAutoSummaryPreference(viewer: string): boolean {
  try { return localStorage.getItem(autoSummaryPreferenceKey(viewer)) !== '1'; }
  catch { return true; }
}

export function useAutoSummaryPreference(viewer: string): boolean {
  return useSyncExternalStore(
    subscribeAutoSummaryPreference,
    () => getAutoSummaryPreference(viewer),
    () => true,
  );
}

export function setAutoSummaryPreference(viewer: string, enabled: boolean) {
  try {
    if (enabled) localStorage.removeItem(autoSummaryPreferenceKey(viewer));
    else localStorage.setItem(autoSummaryPreferenceKey(viewer), '1');
  } catch { /* ignore storage errors */ }
  window.dispatchEvent(new Event(AUTO_SUMMARY_PREF_EVENT));
}

function sameCanonicalAccount(a: string, b: string): boolean {
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  const sameSite = pa.site.toLowerCase() === pb.site.toLowerCase();
  return sameSite && (pa.uuid && pb.uuid ? pa.uuid === pb.uuid : pa.name.toLowerCase() === pb.name.toLowerCase());
}

export function resolveEffectiveSummaryAgent(thread: Thread, identities: readonly Identity[]): ResolvedSummaryAgent {
  if (thread.summaryAgent) {
    const pinned = identities.find((id) => sameCanonicalAccount(id.address, thread.summaryAgent!)) ?? null;
    return { mode: 'pinned', address: thread.summaryAgent, identity: pinned };
  }

  let firstSeq = Infinity;
  let agent: Identity | null = null;
  for (const item of thread.items) {
    if (item.type !== 'post' || item.seq >= firstSeq) continue;
    for (const mention of item.mentions) {
      const candidate = identities.find((id) => id.kind === 'agent' && !id.archived &&
        id.status !== 'archived' && sameCanonicalAccount(id.address, mention));
      if (candidate && thread.participants.some((p) => sameCanonicalAccount(p.address, mention))) {
        firstSeq = item.seq;
        agent = candidate;
        break;
      }
    }
  }
  return { mode: 'auto', address: agent?.address ?? null, identity: agent };
}

export function isThreadSummaryRefreshing(thread: Thread): boolean {
  return threadActivity(thread.items).summaryRun !== null;
}

export function hasActiveThreadTurn(thread: Thread, executionHolds: readonly ExecutionGateHold[] = []): boolean {
  return threadActivity(thread.items).activeTurn ||
    executionHolds.some((h) => matchesThreadIdentity(thread, h) && h.status === 'pending');
}

export function getThreadMaxPostSeq(thread: Thread): number {
  return threadActivity(thread.items).maxPostSeq;
}

export function computeSummaryRefreshAnchor(
  thread: Thread,
  identities: readonly Identity[],
  executionHolds: readonly ExecutionGateHold[] = [],
): number | null {
  if (hasActiveThreadTurn(thread, executionHolds)) return null;
  const { maxPostSeq, completedTurn, authors } = threadActivity(thread.items);
  if (maxPostSeq <= 0) return null;

  const hasSummary = thread.summary.trim().length > 0;
  const coveredSeq =
    typeof thread.summaryPostSeq === 'number' && thread.summaryPostSeq > 0
      ? thread.summaryPostSeq
      : hasSummary && thread.summaryPostSeq === undefined
        ? maxPostSeq
        : 0;
  if (maxPostSeq <= coveredSeq) return null;

  let hasAgentParticipation = completedTurn;
  if (!hasAgentParticipation) {
    for (const author of authors.keys()) {
      if (identities.some((id) => id.kind === 'agent' && sameCanonicalAccount(id.address, author))) {
        hasAgentParticipation = true;
        break;
      }
    }
  }
  if (!hasAgentParticipation) return null;

  // For subsequent refreshes when a summary already exists, require enough new
  // activity (delta gate) so trivial acknowledgments don't burn tokens.
  if (hasSummary) {
    let uncoveredPosts = 0;
    let uncoveredChars = 0;
    for (const item of thread.items) {
      if (item.type !== 'post' || item.seq <= coveredSeq) continue;
      uncoveredPosts++;
      uncoveredChars += item.body.trim().length;
    }
    if (uncoveredPosts < AUTO_SUMMARY_MIN_NEW_POSTS && uncoveredChars < AUTO_SUMMARY_MIN_NEW_CHARS) {
      return null;
    }
  }

  return maxPostSeq;
}

export interface AutoSummaryDelayOptions {
  nowMs?: number;
  isExpanded?: boolean;
  awayMs?: number;
}

/**
 * Computes how long to wait before triggering an automatic summary refresh.
 * - Initial summary (empty summary): settles quickly (`AUTO_SUMMARY_SETTLE_MS`) so auto-title stays responsive.
 * - Subsequent refreshes: respects a 5-minute cooldown and a 3-minute idle/away window unless the user
 *   explicitly expands the summary box or returns after being away >= 3 minutes.
 */
export function computeAutoSummaryDelayMs(
  thread: Thread,
  options: AutoSummaryDelayOptions = {},
): number {
  const hasSummary = thread.summary.trim().length > 0;
  if (!hasSummary) return AUTO_SUMMARY_SETTLE_MS;

  const nowMs = options.nowMs ?? Date.now();
  const updatedMs = thread.summaryUpdatedAt ? Date.parse(thread.summaryUpdatedAt) : Number.NaN;
  const cooldownRemaining = Number.isNaN(updatedMs)
    ? 0
    : Math.max(0, updatedMs + AUTO_SUMMARY_COOLDOWN_MS - nowMs);

  if (options.isExpanded || (options.awayMs ?? 0) >= AUTO_SUMMARY_IDLE_MS) {
    return Math.max(AUTO_SUMMARY_SETTLE_MS, cooldownRemaining);
  }

  let latestPostMs = Number.NaN;
  for (const item of thread.items) {
    if (item.type !== 'post') continue;
    const rawTs = item.editedAt || item.createdAt;
    const parsed = rawTs ? Date.parse(rawTs) : Number.NaN;
    if (!Number.isNaN(parsed) && (Number.isNaN(latestPostMs) || parsed > latestPostMs)) {
      latestPostMs = parsed;
    }
  }
  const idleRemaining = Number.isNaN(latestPostMs)
    ? AUTO_SUMMARY_IDLE_MS
    : Math.max(0, latestPostMs + AUTO_SUMMARY_IDLE_MS - nowMs);

  return Math.max(AUTO_SUMMARY_SETTLE_MS, cooldownRemaining, idleRemaining);
}

/** Resolves active enrolled agents for Fuse drafting/revision and picks the default agent. */
export function resolveThreadFuseAgents(
  thread: Thread,
  identities: readonly Identity[],
): { agents: Identity[]; defaultAgent: Identity | null } {
  const agents: Identity[] = [];
  const seen = new Set<string>();
  for (const participant of thread.participants) {
    if (!participant.address) continue;
    const id = identities.find(
      (candidate) =>
        candidate.kind === 'agent' &&
        !candidate.archived &&
        candidate.status !== 'archived' &&
        sameCanonicalAccount(candidate.address, participant.address),
    );
    if (id && !seen.has(id.address)) {
      seen.add(id.address);
      agents.push(id);
    }
  }
  const summaryAgent = resolveEffectiveSummaryAgent(thread, identities).identity;
  const defaultAgent =
    summaryAgent && agents.some((a) => sameCanonicalAccount(a.address, summaryAgent.address))
      ? summaryAgent
      : (agents[0] ?? null);
  return { agents, defaultAgent };
}
