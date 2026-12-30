export type MediaPreviewKind = 'image' | 'audio' | 'video';

export interface SafeMediaInfo {
  kind: MediaPreviewKind;
  mimeType: string;
}

export const AUTO_INLINE_MEDIA_MAX_BYTES = 32 * 1024 * 1024;

const SAFE_VIDEO_MIME: Readonly<Record<string, string>> = {
  'video/mp4': 'video/mp4',
  'video/x-m4v': 'video/mp4',
  'video/webm': 'video/webm',
  'video/ogg': 'video/ogg',
  'video/quicktime': 'video/quicktime',
  'video/x-matroska': 'video/x-matroska',
};

const SAFE_AUDIO_MIME: Readonly<Record<string, string>> = {
  'audio/mpeg': 'audio/mpeg',
  'audio/mp3': 'audio/mpeg',
  'audio/wav': 'audio/wav',
  'audio/wave': 'audio/wav',
  'audio/x-wav': 'audio/wav',
  'audio/ogg': 'audio/ogg',
  'audio/opus': 'audio/opus',
  'audio/mp4': 'audio/mp4',
  'audio/m4a': 'audio/mp4',
  'audio/x-m4a': 'audio/mp4',
  'audio/aac': 'audio/aac',
  'audio/flac': 'audio/flac',
  'audio/x-flac': 'audio/flac',
  'audio/webm': 'audio/webm',
};

const SAFE_IMAGE_MIME: Readonly<Record<string, string>> = {
  'image/png': 'image/png',
  'image/jpeg': 'image/jpeg',
  'image/jpg': 'image/jpeg',
  'image/gif': 'image/gif',
  'image/webp': 'image/webp',
  'image/avif': 'image/avif',
  'image/apng': 'image/apng',
  'image/bmp': 'image/bmp',
  'image/x-icon': 'image/x-icon',
  'image/vnd.microsoft.icon': 'image/x-icon',
  'image/svg+xml': 'image/svg+xml',
};

const SAFE_VIDEO_EXT: Readonly<Record<string, string>> = {
  mp4: 'video/mp4',
  m4v: 'video/mp4',
  webm: 'video/webm',
  ogv: 'video/ogg',
  mov: 'video/quicktime',
  mkv: 'video/x-matroska',
};

const SAFE_AUDIO_EXT: Readonly<Record<string, string>> = {
  mp3: 'audio/mpeg',
  wav: 'audio/wav',
  ogg: 'audio/ogg',
  oga: 'audio/ogg',
  opus: 'audio/opus',
  m4a: 'audio/mp4',
  aac: 'audio/aac',
  flac: 'audio/flac',
  weba: 'audio/webm',
};

const SAFE_IMAGE_EXT: Readonly<Record<string, string>> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  jfif: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  avif: 'image/avif',
  apng: 'image/apng',
  bmp: 'image/bmp',
  ico: 'image/x-icon',
  svg: 'image/svg+xml',
};

/**
 * Canonical sorted list of browser-safe streamable media MIME types (excluding `image/svg+xml`).
 */
export function listAllowlistedStreamMimes(): string[] {
  const unique = new Set<string>([
    ...Object.values(SAFE_IMAGE_MIME),
    ...Object.values(SAFE_AUDIO_MIME),
    ...Object.values(SAFE_VIDEO_MIME),
  ]);
  unique.delete('image/svg+xml');
  return [...unique].sort();
}

export function normalizeBaseMimeType(raw?: string | null): string {
  if (!raw) return '';
  return raw.split(';')[0]?.trim().toLowerCase() ?? '';
}

function extractExtension(nameOrPath: string): string {
  const clean = nameOrPath.split(/[?#]/)[0]?.trim() ?? '';
  const base = clean.slice(Math.max(clean.lastIndexOf('/'), clean.lastIndexOf('\\')) + 1);
  const dot = base.lastIndexOf('.');
  if (dot <= 0 || dot === base.length - 1) return '';
  return base.slice(dot + 1).toLowerCase();
}

/**
 * Resolve a browser-safe renderable media classification and canonical MIME type from
 * filename/path and optional wire `mediaType`. Only allowlisted `image/*`, `audio/*`, and
 * `video/*` types are returned; active document types (`text/html`, `text/javascript`, etc.)
 * are always rejected.
 */
export function resolveSafeMediaInfo(
  nameOrPath: string,
  rawMediaType?: string | null,
): SafeMediaInfo | null {
  const baseMime = normalizeBaseMimeType(rawMediaType);

  if (baseMime) {
    const videoMime = SAFE_VIDEO_MIME[baseMime];
    if (videoMime) return { kind: 'video', mimeType: videoMime };
    const audioMime = SAFE_AUDIO_MIME[baseMime];
    if (audioMime) return { kind: 'audio', mimeType: audioMime };
    const imageMime = SAFE_IMAGE_MIME[baseMime];
    if (imageMime) return { kind: 'image', mimeType: imageMime };
  }

  const ext = extractExtension(nameOrPath);
  if (!ext) return null;

  const videoFromExt = SAFE_VIDEO_EXT[ext];
  if (videoFromExt) return { kind: 'video', mimeType: videoFromExt };
  const audioFromExt = SAFE_AUDIO_EXT[ext];
  if (audioFromExt) return { kind: 'audio', mimeType: audioFromExt };
  const imageFromExt = SAFE_IMAGE_EXT[ext];
  if (imageFromExt) return { kind: 'image', mimeType: imageFromExt };

  return null;
}

/**
 * Classify an external `https://` Markdown embed (`![alt](https://...)`) by URL path extension.
 * Defaults to `'image'` so extensionless image URLs keep rendering as `<img>`.
 */
export function classifyExternalHttpsMediaKind(httpsUrl: string): MediaPreviewKind {
  try {
    const parsed = new URL(httpsUrl);
    return resolveSafeMediaInfo(parsed.pathname)?.kind ?? 'image';
  } catch {
    return 'image';
  }
}
