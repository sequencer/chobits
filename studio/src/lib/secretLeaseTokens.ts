import type { MintedSecretLease } from '../types/models';
import { registerSessionCleanup } from '../api/sessionCleanup';
import { findMarkdownCodeRanges } from './identityPrettifier';

export const SECRET_MAGIC_PREFIX = '🔒$';
const SECRET_IDENT_RE = /[A-Za-z_][A-Za-z0-9_]*/y;

export interface SecretLeaseRegistry {
  record(leases: readonly MintedSecretLease[]): void;
  consume(secretName: string): string | undefined;
  consumeLeaseId(secretName: string): string | undefined;
  clear(): void;
}

interface RecordedLeaseEntry {
  leaseId: string;
  uri: string;
}

export function createSecretLeaseRegistry(): SecretLeaseRegistry {
  const queues = new Map<string, RecordedLeaseEntry[]>();
  const latest = new Map<string, RecordedLeaseEntry>();
  return {
    record(leases) {
      for (const lease of leases) {
        const name = lease.secretName.trim();
        const leaseId = lease.leaseId.trim();
        const uri = lease.uri.trim();
        if (!name || (!leaseId && !uri)) continue;
        const entry: RecordedLeaseEntry = { leaseId, uri };
        const q = queues.get(name);
        if (q) q.push(entry); else queues.set(name, [entry]);
        latest.set(name, entry);
      }
    },
    consume: (secretName) => {
      const q = queues.get(secretName);
      return q && q.length > 0 ? q.shift()?.uri : latest.get(secretName)?.uri;
    },
    consumeLeaseId: (secretName) => {
      const q = queues.get(secretName);
      const entry = q && q.length > 0 ? q.shift() : latest.get(secretName);
      return entry?.leaseId || undefined;
    },
    clear: () => { queues.clear(); latest.clear(); },
  };
}

const defaultRegistry = createSecretLeaseRegistry();
export const recordMintedSecretLeases = (leases: readonly MintedSecretLease[]): void => defaultRegistry.record(leases);
export const clearMintedSecretLeases = (): void => defaultRegistry.clear();
registerSessionCleanup(clearMintedSecretLeases);
export const formatSecretMagicPlaceholder = (secretName: string): string => `${SECRET_MAGIC_PREFIX}${secretName}`;

/**
 * Scan `text` for `🔒$SECRET_NAME` placeholders outside Markdown code ranges and collect
 * their bound `leaseId`s in FIFO order without placing raw `chobits-secret://` URIs in text.
 */
export function collectSecretLeaseIdsForText(
  text: string,
  registry: SecretLeaseRegistry = defaultRegistry,
): string[] {
  if (!text || !text.includes(SECRET_MAGIC_PREFIX)) return [];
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
    const leaseId = match ? registry.consumeLeaseId(match[0]) : undefined;
    if (match && leaseId && !seen.has(leaseId)) {
      seen.add(leaseId);
      leaseIds.push(leaseId);
    }
    i = text.indexOf(SECRET_MAGIC_PREFIX, match ? nameStart + match[0].length : nameStart);
  }
  return leaseIds;
}

/**
 * Legacy helper retained as a safe pass-through: v3 forbids placing raw `chobits-secret://`
 * capability URIs inside shared post text. Use `collectSecretLeaseIdsForText` instead.
 */
export function expandSecretMagicTokensForWire(text: string, _registry: SecretLeaseRegistry = defaultRegistry): string {
  return text;
}
