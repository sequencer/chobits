import type { MintedSecretLease } from '../types/models';
import { registerSessionCleanup } from '../api/sessionCleanup';
import { findMarkdownCodeRanges } from './identityPrettifier';

export const SECRET_MAGIC_PREFIX = '🔒$';
const SECRET_IDENT_RE = /[A-Za-z_][A-Za-z0-9_]*/y;

// Studio has one draft per local thread and one new-thread draft (null).
// Re-inserting a name replaces its pending lease so redemption is unambiguous.
const pending = new Map<string | null, Map<string, string>>();

export function recordMintedSecretLeases(threadId: string | null, leases: readonly MintedSecretLease[]): void {
  const byName = pending.get(threadId) ?? new Map<string, string>();
  for (const lease of leases) {
    const name = lease.secretName.trim();
    const id = lease.leaseId.trim();
    if (name && id) byName.set(name, id);
  }
  if (byName.size) pending.set(threadId, byName);
}

export function discardDraftSecretLeases(threadId: string | null): void {
  pending.delete(threadId);
}

export const clearMintedSecretLeases = (): void => pending.clear();
registerSessionCleanup(clearMintedSecretLeases);
export const formatSecretMagicPlaceholder = (secretName: string): string => `${SECRET_MAGIC_PREFIX}${secretName}`;

/** Detach a submitted draft. A retry must not resurrect grants after logout,
 * discard, or insertion into a newer draft while the request is in flight. */
export function submitDraftSecretLeases(threadId: string | null, ids: readonly string[] = []) {
  const previous = pending.get(threadId);
  if (!previous || !ids.length) {
    pending.delete(threadId);
    return undefined;
  }
  const next = new Map<string, string>();
  pending.set(threadId, next);
  return () => {
    if (pending.get(threadId) !== next || next.size) return;
    for (const [name, id] of previous) if (ids.includes(id)) next.set(name, id);
  };
}

/** Read only the grants referenced outside Markdown code in this draft. */
export function collectSecretLeaseIdsForText(threadId: string | null, text: string): string[] {
  const byName = pending.get(threadId);
  if (!byName || !text.includes(SECRET_MAGIC_PREFIX)) return [];
  const codeRanges = findMarkdownCodeRanges(text);
  const prefixLen = SECRET_MAGIC_PREFIX.length;
  const leaseIds: string[] = [];
  const seen = new Set<string>();

  for (let rangeIdx = 0, i = text.indexOf(SECRET_MAGIC_PREFIX); i !== -1; ) {
    while (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![1]) rangeIdx++;
    if (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![0]) {
      i = text.indexOf(SECRET_MAGIC_PREFIX, codeRanges[rangeIdx]![1]);
      continue;
    }
    const nameStart = i + prefixLen;
    SECRET_IDENT_RE.lastIndex = nameStart;
    const match = SECRET_IDENT_RE.exec(text);
    const leaseId = match ? byName.get(match[0]) : undefined;
    if (match && leaseId && !seen.has(leaseId)) {
      seen.add(leaseId);
      leaseIds.push(leaseId);
    }
    i = text.indexOf(SECRET_MAGIC_PREFIX, match ? nameStart + match[0].length : nameStart);
  }
  return leaseIds;
}
