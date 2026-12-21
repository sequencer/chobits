export const CHOBITS_BLOB_URI_RE =
  /^chobits-blob:\/\/sha256\/([0-9a-f]{64})\/([^\s)]+)$/;

export interface ParsedChobitsBlobUri {
  sha256: string;
  name: string;
}

export interface ResolvedMarkdownImageSrc {
  src: string;
  isExternal: boolean;
  blobSha?: string;
}

export function parseChobitsBlobUri(uri: string): ParsedChobitsBlobUri | null {
  const match = CHOBITS_BLOB_URI_RE.exec(uri.trim());
  if (!match || !match[1] || !match[2]) {
    return null;
  }
  return {
    sha256: match[1],
    name: match[2],
  };
}

export function resolveBlobHttpUrl(
  uri: string,
  allowedShas?: ReadonlySet<string>,
): string | null {
  const parsed = parseChobitsBlobUri(uri);
  if (!parsed) {
    return null;
  }
  if (allowedShas !== undefined && !allowedShas.has(parsed.sha256)) {
    return null;
  }
  return `/fed/v1/blobs/${parsed.sha256}`;
}

export function resolveMarkdownImageSrc(
  rawSrc: string,
  allowedShas?: ReadonlySet<string>,
): ResolvedMarkdownImageSrc | null {
  const trimmed = rawSrc.trim();
  if (!trimmed) {
    return null;
  }
  if (trimmed.startsWith('chobits-blob://')) {
    const parsed = parseChobitsBlobUri(trimmed);
    if (!parsed) {
      return null;
    }
    const url = resolveBlobHttpUrl(trimmed, allowedShas);
    if (!url) {
      return null;
    }
    return {
      src: url,
      isExternal: false,
      blobSha: parsed.sha256,
    };
  }
  if (trimmed.startsWith('https://')) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol !== 'https:') {
        return null;
      }
      return {
        src: parsed.href,
        isExternal: true,
      };
    } catch {
      return null;
    }
  }
  return null;
}

function stripMarkdownCodeForScan(text: string): string {
  const normalized = (text || '').replace(/\r\n/g, '\n');
  const lines = normalized.split('\n');
  const outLines: string[] = [];
  let fenceChar: '`' | '~' | null = null;
  let fenceLen = 0;

  for (const line of lines) {
    const trimmedStart = line.replace(/^ {0,3}/, '');
    if (fenceChar !== null) {
      const re = new RegExp(`^${fenceChar}{${fenceLen},}[ \\t]*$`);
      if (re.test(trimmedStart)) {
        fenceChar = null;
        fenceLen = 0;
      }
      continue;
    }
    const openMatch = /^(`{3,}|~{3,})(.*)$/.exec(trimmedStart);
    if (openMatch && openMatch[1]) {
      const marker = openMatch[1];
      const ch = marker[0] as '`' | '~';
      const info = openMatch[2] ?? '';
      if (ch !== '`' || !info.includes('`')) {
        fenceChar = ch;
        fenceLen = marker.length;
        continue;
      }
    }
    outLines.push(line.replace(/`[^`]+`/g, ''));
  }

  return outLines.join('\n');
}

export function extractEmbeddedBlobShas(text: string): Set<string> {
  const shas = new Set<string>();
  const cleaned = stripMarkdownCodeForScan(text);
  const imgRe = /!\[[^\]]*\]\(\s*(chobits-blob:\/\/sha256\/([0-9a-f]{64})\/[^\s)]+)(?:\s+"[^"]*")?\s*\)/g;
  let match: RegExpExecArray | null;
  while ((match = imgRe.exec(cleaned)) !== null) {
    if (match[2]) {
      shas.add(match[2]);
    }
  }
  return shas;
}
