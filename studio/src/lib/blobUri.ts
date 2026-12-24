import { findMarkdownCodeRanges } from './identityPrettifier';

export const CHOBITS_BLOB_URI_RE = /^chobits-blob:\/\/sha256\/([0-9a-f]{64})\/([^\s)]+)$/;
const EMBEDDED_BLOB_IMG_RE = /!\[[^\]]*\]\(\s*(chobits-blob:\/\/sha256\/([0-9a-f]{64})\/[^\s)]+)(?:\s+"[^"]*")?\s*\)/g;

export interface ParsedChobitsBlobUri { sha256: string; name: string; }
export interface ResolvedMarkdownImageSrc { src: string; isExternal: boolean; blobSha?: string; }

export function parseChobitsBlobUri(uri: string): ParsedChobitsBlobUri | null {
  if (!uri.includes('chobits-blob://')) return null;
  const m = CHOBITS_BLOB_URI_RE.exec(uri.trim());
  return m?.[1] && m[2] ? { sha256: m[1], name: m[2] } : null;
}

export function resolveBlobHttpUrl(uri: string, allowedShas?: ReadonlySet<string>): string | null {
  const parsed = parseChobitsBlobUri(uri);
  return parsed && (allowedShas === undefined || allowedShas.has(parsed.sha256)) ? `/fed/v1/blobs/${parsed.sha256}` : null;
}

export function resolveMarkdownImageSrc(rawSrc: string, allowedShas?: ReadonlySet<string>): ResolvedMarkdownImageSrc | null {
  const trimmed = rawSrc.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('chobits-blob://')) {
    const parsed = parseChobitsBlobUri(trimmed);
    const url = parsed ? resolveBlobHttpUrl(trimmed, allowedShas) : null;
    return parsed && url ? { src: url, isExternal: false, blobSha: parsed.sha256 } : null;
  }
  if (trimmed.startsWith('https://')) {
    try {
      const parsed = new URL(trimmed);
      return parsed.protocol === 'https:' ? { src: parsed.href, isExternal: true } : null;
    } catch { return null; }
  }
  return null;
}

export function extractEmbeddedBlobShas(text: string): Set<string> {
  const shas = new Set<string>();
  if (!text || !text.includes('chobits-blob://')) return shas;
  const codeRanges = findMarkdownCodeRanges(text);
  EMBEDDED_BLOB_IMG_RE.lastIndex = 0;
  let rangeIdx = 0;
  for (let m: RegExpExecArray | null; (m = EMBEDDED_BLOB_IMG_RE.exec(text)) !== null; ) {
    const urlPos = m.index + m[0].indexOf('chobits-blob://');
    while (rangeIdx < codeRanges.length && urlPos >= codeRanges[rangeIdx]![1]) rangeIdx++;
    if (rangeIdx < codeRanges.length && urlPos >= codeRanges[rangeIdx]![0]) continue;
    if (m[2]) shas.add(m[2]);
  }
  return shas;
}
