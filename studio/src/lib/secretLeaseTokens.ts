import type { MintedSecretLease } from '../types/models';
import { findMarkdownCodeRanges } from './identityPrettifier';

export const SECRET_MAGIC_PREFIX = '🔒$';

export interface SecretLeaseRegistry {
  /** Record newly minted leases so subsequent composer submits expand `🔒$NAME` -> `chobits-secret://...`. */
  record(leases: readonly MintedSecretLease[]): void;
  /** Consume/resolve the next minted `chobits-secret://` URI for `secretName`, if registered. */
  consume(secretName: string): string | undefined;
  /** Clear recorded leases (useful for isolated unit tests). */
  clear(): void;
}

export function createSecretLeaseRegistry(): SecretLeaseRegistry {
  const queues = new Map<string, string[]>();
  const latest = new Map<string, string>();

  return {
    record(leases: readonly MintedSecretLease[]) {
      for (const lease of leases) {
        const name = lease.secretName.trim();
        const uri = lease.uri.trim();
        if (!name || !uri) continue;
        const q = queues.get(name) ?? [];
        q.push(uri);
        queues.set(name, q);
        latest.set(name, uri);
      }
    },
    consume(secretName: string): string | undefined {
      const q = queues.get(secretName);
      if (q && q.length > 0) {
        return q.shift();
      }
      return latest.get(secretName);
    },
    clear() {
      queues.clear();
      latest.clear();
    },
  };
}

const defaultRegistry = createSecretLeaseRegistry();

export function recordMintedSecretLeases(leases: readonly MintedSecretLease[]): void {
  defaultRegistry.record(leases);
}

export function clearMintedSecretLeases(): void {
  defaultRegistry.clear();
}

export function formatSecretMagicPlaceholder(secretName: string): string {
  return `${SECRET_MAGIC_PREFIX}${secretName}`;
}

const IDENT_FIRST_RE = /^[A-Za-z_]$/;
const IDENT_CONT_RE = /^[A-Za-z0-9_]$/;

/**
 * Expands `🔒$<SECRET_NAME>` composer magic placeholders outside Markdown fenced code blocks
 * and inline code spans into their minted `chobits-secret://<lease_token>/<SECRET_NAME>` URIs.
 */
export function expandSecretMagicTokensForWire(
  text: string,
  registry: SecretLeaseRegistry = defaultRegistry,
): string {
  if (!text || !text.includes(SECRET_MAGIC_PREFIX)) {
    return text;
  }

  const codeRanges = findMarkdownCodeRanges(text);
  const prefixLen = SECRET_MAGIC_PREFIX.length;
  let out = '';
  let cursor = 0;
  let rangeIdx = 0;
  let i = 0;

  while (i < text.length) {
    while (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![1]) {
      rangeIdx += 1;
    }
    if (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![0]) {
      const codeEnd = codeRanges[rangeIdx]![1];
      out += text.slice(cursor, codeEnd);
      i = codeEnd;
      cursor = codeEnd;
      continue;
    }

    if (text.startsWith(SECRET_MAGIC_PREFIX, i)) {
      const nameStart = i + prefixLen;
      const firstChar = text[nameStart];
      if (firstChar && IDENT_FIRST_RE.test(firstChar)) {
        let nameEnd = nameStart + 1;
        while (nameEnd < text.length && IDENT_CONT_RE.test(text[nameEnd]!)) {
          nameEnd += 1;
        }
        const secretName = text.slice(nameStart, nameEnd);
        const resolvedUri = registry.consume(secretName);
        if (resolvedUri) {
          out += text.slice(cursor, i);
          out += resolvedUri;
          i = nameEnd;
          cursor = nameEnd;
          continue;
        }
      }
    }

    i += 1;
  }

  if (cursor < text.length) {
    out += text.slice(cursor);
  }
  return out;
}
