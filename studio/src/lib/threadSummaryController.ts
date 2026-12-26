import { parseIdentityAddress } from '../api/wakePlan';
import { matchesThreadIdentity, type ExecutionGateHold, type Identity, type Thread, type ThreadRunItem } from '../types/models';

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

  const pickLast = <T,>(list: readonly T[], getAddr: (item: T) => string | null): ResolvedSummaryAgent | null => {
    for (let i = list.length - 1; i >= 0; i--) {
      const addr = getAddr(list[i]!);
      if (!addr) continue;
      const agent = findActiveLocalAgent(addr, thread.hostSite, identities);
      if (agent) return { mode: 'auto', address: agent.address, identity: agent };
    }
    return null;
  };

  return (
    pickLast(thread.items, (it) => (it.type === 'post' ? it.author : null)) ??
    pickLast(thread.items, (it) => (it.type === 'run' && it.kind !== 'summary_refresh' ? it.agent : null)) ??
    pickLast(thread.participants, (p) => (p.subscribed ? p.address : null)) ??
    { mode: 'auto', address: null, identity: null }
  );
}

export function isThreadSummaryRefreshing(thread: Thread): boolean {
  return thread.items.some((it): it is ThreadRunItem => it.type === 'run' && it.kind === 'summary_refresh' && it.status === 'running');
}

export function hasActiveThreadTurn(thread: Thread, executionHolds: readonly ExecutionGateHold[] = []): boolean {
  return (
    thread.items.some((it): it is ThreadRunItem => it.type === 'run' && it.status === 'running') ||
    executionHolds.some((h) => matchesThreadIdentity(thread, h) && h.status === 'pending')
  );
}

export function getThreadMaxPostSeq(thread: Thread): number {
  let maxSeq = 0;
  for (const item of thread.items) if (item.type === 'post' && item.seq > maxSeq) maxSeq = item.seq;
  return maxSeq;
}

export function computeSummaryRefreshAnchor(
  thread: Thread,
  identities: readonly Identity[],
  executionHolds: readonly ExecutionGateHold[] = [],
): number | null {
  if (hasActiveThreadTurn(thread, executionHolds)) return null;
  let maxPostSeq = 0;
  let hasAgentActivity = false;

  for (const item of thread.items) {
    if (item.type === 'post') {
      if (item.seq > maxPostSeq) maxPostSeq = item.seq;
      if (!hasAgentActivity && identities.some((id) => id.kind === 'agent' && sameCanonicalAccount(id.address, item.author))) {
        hasAgentActivity = true;
      }
    } else if (item.type === 'run' && item.kind !== 'summary_refresh' && item.status === 'completed') {
      hasAgentActivity = true;
    }
  }
  if (maxPostSeq <= 0 || !hasAgentActivity) return null;

  const coveredSeq =
    typeof thread.summaryPostSeq === 'number' && thread.summaryPostSeq > 0
      ? thread.summaryPostSeq
      : thread.summary.trim().length > 0 && thread.summaryPostSeq === undefined
        ? maxPostSeq
        : 0;
  return maxPostSeq > coveredSeq ? maxPostSeq : null;
}
