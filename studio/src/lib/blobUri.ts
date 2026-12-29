export const BLOB_SHA256_RE = /^[0-9a-f]{64}$/i;

export interface ResolvedMarkdownImageSrc {
  src: string;
  isExternal: boolean;
}

/**
 * Returns the authenticated Studio download URL for a committed artifact manifest's SHA-256 digest.
 */
export function getBlobDownloadUrl(sha256?: string | null): string | null {
  if (!sha256) return null;
  const trimmed = sha256.trim();
  return BLOB_SHA256_RE.test(trimmed) ? `/fed/v1/blobs/${trimmed.toLowerCase()}` : null;
}

/**
 * Validates Markdown image sources in prose.
 * Only explicit `https://` external URLs are allowed; `file:///`, `chobits-blob://`,
 * `http://`, `javascript:`, and relative `/fed/v1/blobs/...` paths are kept inert.
 */
export function resolveMarkdownImageSrc(rawSrc: string): ResolvedMarkdownImageSrc | null {
  const trimmed = rawSrc.trim();
  if (!trimmed || !trimmed.startsWith('https://')) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === 'https:' ? { src: parsed.href, isExternal: true } : null;
  } catch {
    return null;
  }
}
