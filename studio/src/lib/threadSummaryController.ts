import { threadActivity } from './threadActivity';
import { parseIdentityAddress } from '../api/wakePlan';
import { matchesThreadIdentity, type ExecutionGateHold, type Identity, type Thread } from '../types/models';

export const AUTO_SUMMARY_SETTLE_MS = 450;
export interface ResolvedSummaryAgent { mode: 'auto' | 'pinned'; address: string | null; identity: Identity | null; }

function sameCanonicalAccount(a: string, b: string): boolean {
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  const sameSite = pa.site.toLowerCase() === pb.site.toLowerCase();
  return sameSite && (pa.uuid && pb.uuid ? pa.uuid === pb.uuid : pa.name.toLowerCase() === pb.name.toLowerCase());
}

function findActiveLocalAgent(address: string, hostSite: string, identities: readonly Identity[]): Identity | null {
  const hostLower = hostSite.toLowerCase();
  return identities.find(
    (id) =>
      id.kind === 'agent' &&
      !id.archived &&
      id.status !== 'archived' &&
      (!hostLower || !id.site || id.site.toLowerCase() === hostLower) &&
      sameCanonicalAccount(id.address, address),
  ) ?? null;
}

export function resolveEffectiveSummaryAgent(thread: Thread, identities: readonly Identity[]): ResolvedSummaryAgent {
  if (thread.summaryAgent) {
    const pinned = identities.find((id) => sameCanonicalAccount(id.address, thread.summaryAgent!)) ?? null;
    return { mode: 'pinned', address: thread.summaryAgent, identity: pinned };
  }

  const pickLast = (positions: ReadonlyMap<string, number>): Identity | null => {
    let latest = -1;
    let selected: Identity | null = null;
    for (const [address, position] of positions) {
      if (!address || position <= latest) continue;
      const agent = findActiveLocalAgent(address, thread.hostSite, identities);
      if (agent) {
        latest = position;
        selected = agent;
      }
    }
    return selected;
  };

  const { authors, runAgents } = threadActivity(thread.items);
  let agent = pickLast(authors) ?? pickLast(runAgents);
  for (let i = thread.participants.length - 1; !agent && i >= 0; i--) {
    const participant = thread.participants[i]!;
    if (participant.subscribed && participant.address) {
      agent = findActiveLocalAgent(participant.address, thread.hostSite, identities);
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

  const coveredSeq =
    typeof thread.summaryPostSeq === 'number' && thread.summaryPostSeq > 0
      ? thread.summaryPostSeq
      : thread.summary.trim().length > 0 && thread.summaryPostSeq === undefined
        ? maxPostSeq
        : 0;
  if (maxPostSeq <= coveredSeq) return null;
  if (completedTurn) return maxPostSeq;
  for (const author of authors.keys()) {
    if (identities.some((id) => id.kind === 'agent' && sameCanonicalAccount(id.address, author))) return maxPostSeq;
  }
  return null;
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
