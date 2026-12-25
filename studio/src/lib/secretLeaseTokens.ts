import type { MintedSecretLease } from '../types/models';
import { registerSessionCleanup } from '../api/sessionCleanup';
import { findMarkdownCodeRanges } from './identityPrettifier';

export const SECRET_MAGIC_PREFIX = '🔒$';
const SECRET_IDENT_RE = /[A-Za-z_][A-Za-z0-9_]*/y;

export interface SecretLeaseRegistry {
  record(leases: readonly MintedSecretLease[]): void;
  consume(secretName: string): string | undefined;
  clear(): void;
}

export function createSecretLeaseRegistry(): SecretLeaseRegistry {
  const queues = new Map<string, string[]>();
  const latest = new Map<string, string>();
  return {
    record(leases) {
      for (const lease of leases) {
        const name = lease.secretName.trim();
        const uri = lease.uri.trim();
        if (!name || !uri) continue;
        const q = queues.get(name);
        if (q) q.push(uri); else queues.set(name, [uri]);
        latest.set(name, uri);
      }
    },
    consume: (secretName) => {
      const q = queues.get(secretName);
      return q && q.length > 0 ? q.shift() : latest.get(secretName);
    },
    clear: () => { queues.clear(); latest.clear(); },
  };
}

const defaultRegistry = createSecretLeaseRegistry();
export const recordMintedSecretLeases = (leases: readonly MintedSecretLease[]): void => defaultRegistry.record(leases);
export const clearMintedSecretLeases = (): void => defaultRegistry.clear();
registerSessionCleanup(clearMintedSecretLeases);
export const formatSecretMagicPlaceholder = (secretName: string): string => `${SECRET_MAGIC_PREFIX}${secretName}`;

export function expandSecretMagicTokensForWire(text: string, registry: SecretLeaseRegistry = defaultRegistry): string {
  if (!text || !text.includes(SECRET_MAGIC_PREFIX)) return text;
  const codeRanges = findMarkdownCodeRanges(text);
  const prefixLen = SECRET_MAGIC_PREFIX.length;
  let out = '';
  let cursor = 0;

  for (let rangeIdx = 0, i = text.indexOf(SECRET_MAGIC_PREFIX); i !== -1; ) {
    while (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![1]) rangeIdx++;
    if (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![0]) {
      i = text.indexOf(SECRET_MAGIC_PREFIX, codeRanges[rangeIdx]![1]);
      continue;
    }
    const nameStart = i + prefixLen;
    SECRET_IDENT_RE.lastIndex = nameStart;
    const match = SECRET_IDENT_RE.exec(text);
    const resolvedUri = match ? registry.consume(match[0]) : undefined;
    if (match && resolvedUri) {
      out += text.slice(cursor, i) + resolvedUri;
      cursor = nameStart + match[0].length;
      i = text.indexOf(SECRET_MAGIC_PREFIX, cursor);
    } else {
      i = text.indexOf(SECRET_MAGIC_PREFIX, nameStart);
    }
  }
  return cursor === 0 ? text : out + text.slice(cursor);
}
