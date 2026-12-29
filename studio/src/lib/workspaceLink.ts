import { parseIdentityAddress } from '../api/wakePlan';

export interface ParsedWorkspaceLink {
  relPath: string;
  matchedRaw: string;
  trailing: string;
}

export interface ParseWorkspaceLinkOptions {
  trimTrailingSentencePeriod?: boolean;
}

const FILE_PREFIX = 'file:///';
const RAW_SEGMENT_RE = /^(?:[A-Za-z0-9._~-]|%[0-9A-Fa-f]{2})+$/;
const WINDOWS_DRIVE_PREFIX_RE = /^[A-Za-z]:/;
const UNRESERVED_CHAR_RE = /^[A-Za-z0-9._~-]$/;
const TRAILING_SENTENCE_PUNCT_RE = /[.,;:。，；：）]$/;
const utf8Encoder = new TextEncoder();

function countChar(input: string, ch: string): number {
  let count = 0;
  for (let i = 0; i < input.length; i += 1) {
    if (input[i] === ch) count += 1;
  }
  return count;
}

function splitTrailingSentencePunctuation(raw: string): { candidate: string; trailing: string } {
  let candidate = raw;
  let trailing = '';
  while (candidate.length > FILE_PREFIX.length) {
    const last = candidate[candidate.length - 1]!;
    if (TRAILING_SENTENCE_PUNCT_RE.test(last)) {
      candidate = candidate.slice(0, -1);
      trailing = last + trailing;
      continue;
    }
    if (last === ')' && countChar(candidate, ')') > countChar(candidate, '(')) {
      candidate = candidate.slice(0, -1);
      trailing = last + trailing;
      continue;
    }
    break;
  }
  return { candidate, trailing };
}

/**
 * Strictly parses a Chobits workspace link (`file:///<relative-path>`) according to
 * `docs/server-spec.md#workspace-links` and `§7.1`.
 *
 * Returns `null` on ANY violation so the caller keeps the entire token inert without
 * ever salvaging a valid prefix.
 */
export function parseWorkspaceLink(
  raw: string,
  opts?: ParseWorkspaceLinkOptions,
): ParsedWorkspaceLink | null {
  if (!raw || !raw.startsWith(FILE_PREFIX)) return null;

  const { candidate, trailing } = opts?.trimTrailingSentencePeriod
    ? splitTrailingSentencePunctuation(raw)
    : { candidate: raw, trailing: '' };

  if (!candidate.startsWith(FILE_PREFIX) || candidate.length <= FILE_PREFIX.length) return null;

  const rawPath = candidate.slice(FILE_PREFIX.length);
  // Reject 4th leading slash (e.g. `file:////server/a`) and query/fragment.
  if (rawPath.startsWith('/') || rawPath.includes('?') || rawPath.includes('#')) return null;

  const rawSegments = rawPath.split('/');
  if (rawSegments.length === 0) return null;

  const decodedSegments: string[] = [];
  for (let i = 0; i < rawSegments.length; i += 1) {
    const seg = rawSegments[i]!;
    if (!seg || !RAW_SEGMENT_RE.test(seg)) return null;

    let decoded: string;
    try {
      decoded = decodeURIComponent(seg);
    } catch {
      return null;
    }

    if (
      !decoded ||
      decoded === '.' ||
      decoded === '..' ||
      decoded.toLowerCase() === '.git' ||
      decoded.includes('/') ||
      decoded.includes('\\') ||
      decoded.includes('\0')
    ) {
      return null;
    }

    if (i === 0 && WINDOWS_DRIVE_PREFIX_RE.test(decoded)) {
      return null;
    }

    decodedSegments.push(decoded);
  }

  return {
    relPath: decodedSegments.join('/'),
    matchedRaw: candidate,
    trailing,
  };
}

function encodeWorkspaceSegment(segment: string, isLast: boolean): string {
  let out = '';
  for (const ch of segment) {
    if (UNRESERVED_CHAR_RE.test(ch)) {
      out += ch;
    } else {
      for (const byte of utf8Encoder.encode(ch)) {
        out += `%${byte.toString(16).toUpperCase().padStart(2, '0')}`;
      }
    }
  }
  if (isLast && out.endsWith('.')) {
    out = `${out.slice(0, -1)}%2E`;
  }
  return out;
}

/**
 * Formats a workspace-relative path as a canonical `file:///<relative-path>` link.
 * Normalizes slashes, percent-encodes characters outside `[A-Za-z0-9._~-]` per segment,
 * and encodes a trailing `.` on the final segment as `%2E`.
 */
export function formatWorkspaceLink(relPath: string): string {
  const normalized = relPath
    .trim()
    .replace(/\\/g, '/')
    .replace(/^\/+|\/+$/g, '')
    .replace(/\/{2,}/g, '/');
  const segments = normalized.split('/').filter(Boolean);
  if (segments.length === 0) return FILE_PREFIX;
  return `${FILE_PREFIX}${segments.map((seg, idx) => encodeWorkspaceSegment(seg, idx === segments.length - 1)).join('/')}`;
}

/**
 * Extracts the normalized lowercase site ID from a Chobits address (`name@site` or `name@site~uuid`).
 */
export function extractSiteFromAddress(addr?: string | null): string | null {
  if (!addr) return null;
  const site = parseIdentityAddress(addr).site.trim().toLowerCase();
  return site || null;
}

/**
 * Sanitizes a single client filename for default workspace upload placement.
 */
export function sanitizeUploadBasename(rawName: string): string {
  const stripped = rawName.replace(/\\/g, '/').split('/').pop()?.trim() ?? '';
  if (!stripped || stripped === '.' || stripped === '..' || stripped.toLowerCase() === '.git' || stripped.includes('\0')) {
    return 'upload.bin';
  }
  return stripped;
}

/**
 * Validates and normalizes a workspace-relative upload destination path.
 * Returns `null` if any path containment rule from §7.1 is violated.
 */
export function validateWorkspaceUploadPath(rawPath: string): string | null {
  const trimmed = rawPath.trim();
  if (!trimmed || trimmed.includes('\\') || trimmed.includes('\0')) return null;
  if (trimmed.startsWith('/') || trimmed.endsWith('/')) return null;
  const segments = trimmed.split('/');
  if (segments.length === 0) return null;
  for (let i = 0; i < segments.length; i += 1) {
    const seg = segments[i]!;
    if (!seg || seg === '.' || seg === '..' || seg.toLowerCase() === '.git') return null;
    if (i === 0 && WINDOWS_DRIVE_PREFIX_RE.test(seg)) return null;
  }
  return segments.join('/');
}
