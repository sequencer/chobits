/**
 * Zero-config automatic thread summary controller.
 *
 * Ported from Oh My Pi's `ComposerPredictionController` & `IdleMaintenance`
 * (`packages/coding-agent/src/modes/controllers/composer-prediction-controller.ts`):
 * once an agent turn settles on a thread, piggybacks an ephemeral read-only `/btw`
 * side turn onto the active session agent (reusing its warm bound session & prompt
 * cache) without requiring manual `summaryAgent` setup, superseding/skipping while
 * turns are still streaming or held at Mail Gate.
 */

import { parseIdentityAddress } from '../api/wakePlan';
import type {
  Identity,
  MailGateHold,
  Thread,
  ThreadPostItem,
  ThreadRunItem,
} from '../types/models';

export const AUTO_SUMMARY_SETTLE_MS = 450;

export interface ResolvedSummaryAgent {
  mode: 'auto' | 'pinned';
  address: string | null;
  identity: Identity | null;
}

function sameCanonicalAccount(a: string, b: string): boolean {
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return pa.uuid === pb.uuid && pa.site.toLowerCase() === pb.site.toLowerCase();
  }
  return (
    pa.name.toLowerCase() === pb.name.toLowerCase() &&
    pa.site.toLowerCase() === pb.site.toLowerCase()
  );
}

function findActiveLocalAgent(
  address: string,
  hostSite: string,
  identities: readonly Identity[],
): Identity | null {
  const hostLower = hostSite.toLowerCase();
  for (const id of identities) {
    if (id.kind !== 'agent' || id.archived || id.status === 'archived') continue;
    if (hostLower && id.site && id.site.toLowerCase() !== hostLower) continue;
    if (sameCanonicalAccount(id.address, address)) {
      return id;
    }
  }
  return null;
}

/**
 * Resolve the effective summary agent for `thread`:
 * - `'pinned'` when `thread.summaryAgent` is explicitly set by the user;
 * - `'auto'` when `thread.summaryAgent === null`, automatically picking the
 *   most recent active local agent that posted or ran in the thread (or any
 *   subscribed local active agent participant).
 */
export function resolveEffectiveSummaryAgent(
  thread: Thread,
  identities: readonly Identity[],
): ResolvedSummaryAgent {
  if (thread.summaryAgent) {
    const pinned =
      identities.find((id) => sameCanonicalAccount(id.address, thread.summaryAgent!)) ??
      null;
    return {
      mode: 'pinned',
      address: thread.summaryAgent,
      identity: pinned,
    };
  }

  for (let i = thread.items.length - 1; i >= 0; i -= 1) {
    const item = thread.items[i]!;
    if (item.type === 'post') {
      const agent = findActiveLocalAgent(item.author, thread.hostSite, identities);
      if (agent) {
        return { mode: 'auto', address: agent.address, identity: agent };
      }
    }
  }

  for (let i = thread.items.length - 1; i >= 0; i -= 1) {
    const item = thread.items[i]!;
    if (item.type === 'run' && item.kind !== 'summary_refresh') {
      const agent = findActiveLocalAgent(item.agent, thread.hostSite, identities);
      if (agent) {
        return { mode: 'auto', address: agent.address, identity: agent };
      }
    }
  }

  for (let i = thread.participants.length - 1; i >= 0; i -= 1) {
    const part = thread.participants[i]!;
    if (!part.subscribed) continue;
    const agent = findActiveLocalAgent(part.address, thread.hostSite, identities);
    if (agent) {
      return { mode: 'auto', address: agent.address, identity: agent };
    }
  }

  return { mode: 'auto', address: null, identity: null };
}

export function isThreadSummaryRefreshing(thread: Thread): boolean {
  return thread.items.some(
    (item): item is ThreadRunItem =>
      item.type === 'run' &&
      item.kind === 'summary_refresh' &&
      item.status === 'running',
  );
}

export function hasActiveThreadTurn(
  thread: Thread,
  mailHolds: readonly MailGateHold[] = [],
): boolean {
  const runningRun = thread.items.some(
    (item): item is ThreadRunItem =>
      item.type === 'run' && item.status === 'running',
  );
  if (runningRun) return true;
  return mailHolds.some(
    (hold) => hold.threadId === thread.id && hold.status === 'pending',
  );
}

export function getThreadMaxPostSeq(thread: Thread): number {
  let maxSeq = 0;
  for (const item of thread.items) {
    if (item.type === 'post' && item.seq > maxSeq) {
      maxSeq = item.seq;
    }
  }
  return maxSeq;
}

/**
 * Determine the settled post-sequence anchor that requires an automatic
 * `/btw` summary refresh, or `null` if the thread is still streaming, held,
 * has no completed agent turn yet, or its summary already covers `maxPostSeq`.
 */
export function computeSummaryRefreshAnchor(
  thread: Thread,
  identities: readonly Identity[],
  mailHolds: readonly MailGateHold[] = [],
): number | null {
  if (hasActiveThreadTurn(thread, mailHolds)) {
    return null;
  }

  let maxPostSeq = 0;
  let hasAgentActivity = false;

  for (const item of thread.items) {
    if (item.type === 'post') {
      const post = item as ThreadPostItem;
      if (post.seq > maxPostSeq) maxPostSeq = post.seq;
      if (
        !hasAgentActivity &&
        identities.some(
          (id) => id.kind === 'agent' && sameCanonicalAccount(id.address, post.author),
        )
      ) {
        hasAgentActivity = true;
      }
    } else if (
      item.type === 'run' &&
      item.kind !== 'summary_refresh' &&
      item.status === 'completed'
    ) {
      hasAgentActivity = true;
    }
  }

  if (maxPostSeq <= 0 || !hasAgentActivity) {
    return null;
  }

  let coveredSeq = 0;
  if (typeof thread.summaryPostSeq === 'number' && thread.summaryPostSeq > 0) {
    coveredSeq = thread.summaryPostSeq;
  } else if (thread.summary.trim().length > 0 && thread.summaryPostSeq === undefined) {
    // Pre-seeded fixtures with an initial summary without explicit summaryPostSeq
    // are treated as covering their seeded posts until a new post lands.
    coveredSeq = maxPostSeq;
  }

  return maxPostSeq > coveredSeq ? maxPostSeq : null;
}
