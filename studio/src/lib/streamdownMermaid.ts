import type { MermaidConfig } from 'mermaid';
import { stripAddressUuids } from './identityPrettifier';
import { isAllowedRenderedImageSrc, isAllowedRenderedLinkHref } from './markdownUrlPolicy';

export type MermaidThemeMode = 'light' | 'dark';

export interface MermaidRenderOutput {
  svg: string;
  width: number;
  height: number;
  diagramType: string;
}

const MAX_CACHE_ENTRIES = 128;
const MAX_SOURCE_CHARS = 100_000;
const SVG_NS = 'http://www.w3.org/2000/svg';
const MERMAID_FONT_FAMILY =
  'IBM Plex Sans, PingFang SC, Hiragino Sans GB, Noto Sans SC, Microsoft YaHei, sans-serif';

const DISALLOWED_SVG_TAGS = new Set([
  'script',
  'foreignobject',
  'iframe',
  'object',
  'embed',
  'meta',
  'link',
]);

const UNSAFE_CSS_VALUE_RE = /url\(\s*(?!["']?#)|image-set\s*\(|@import\b|expression\s*\(|\\/i;
const CSS_CHECKED_ATTRS = [
  'style',
  'fill',
  'stroke',
  'clip-path',
  'mask',
  'filter',
  'marker-start',
  'marker-mid',
  'marker-end',
  'cursor',
] as const;

const renderCache = new Map<string, MermaidRenderOutput>();
const pending = new Map<string, Promise<MermaidRenderOutput>>();

function cacheKey(source: string, theme: MermaidThemeMode): string {
  return `${theme}\0${source}`;
}

export function cleanMermaidSource(source: string): string {
  return stripAddressUuids(source).replace(/\r\n?/g, '\n');
}

export function getCachedMermaidDiagram(
  source: string,
  theme: MermaidThemeMode,
): MermaidRenderOutput | null {
  const key = cacheKey(cleanMermaidSource(source).trim(), theme);
  const hit = renderCache.get(key);
  if (!hit) return null;
  renderCache.delete(key);
  renderCache.set(key, hit);
  return hit;
}

// Keep diagram markup outside the page DOM. Each image has its own SVG id scope.
export function mermaidImageSrc(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function getHrefAttr(el: Element): string | null {
  return el.getAttribute('href') ?? el.getAttribute('xlink:href');
}

function removeHrefAttrs(el: Element): void {
  el.removeAttribute('href');
  el.removeAttribute('xlink:href');
}

function unwrapLinkElement(el: Element): void {
  const doc = el.ownerDocument;
  const replacement =
    el.namespaceURI === SVG_NS ? doc.createElementNS(SVG_NS, 'g') : doc.createElement('span');
  for (const attr of ['class', 'id', 'style', 'transform']) {
    const val = el.getAttribute(attr);
    if (val !== null) replacement.setAttribute(attr, val);
  }
  while (el.firstChild) replacement.appendChild(el.firstChild);
  el.parentNode?.replaceChild(replacement, el);
}

/**
 * Sanitizes Mermaid-generated SVG markup to match Chobits Studio's link/image/XSS policy.
 * Strips dangerous tags/event handlers, blocks external CSS `url()`/`@import`, unwraps
 * disallowed links (e.g. `javascript:`, `file://`, `/api/v1/blobs/`), and keeps only
 * explicit `https://` `<image>` elements.
 */
export function sanitizeMermaidSvg(rawSvg: string): string {
  const doc = new DOMParser().parseFromString(rawSvg, 'image/svg+xml');
  const svgEl = doc.documentElement;
  if (svgEl?.localName !== 'svg' || svgEl.namespaceURI !== SVG_NS || doc.querySelector('parsererror')) {
    throw new Error('Mermaid did not produce a valid SVG element');
  }

  const elements = [svgEl, ...Array.from(svgEl.querySelectorAll('*'))];
  for (const el of elements) {
    if (!svgEl.contains(el) && el !== svgEl) continue;
    const tag = el.localName.toLowerCase();

    if (DISALLOWED_SVG_TAGS.has(tag)) {
      el.remove();
      continue;
    }

    for (const attr of Array.from(el.attributes)) {
      if (attr.name.toLowerCase().startsWith('on')) {
        el.removeAttribute(attr.name);
      }
    }

    for (const attrName of CSS_CHECKED_ATTRS) {
      const val = el.getAttribute(attrName);
      if (val !== null && UNSAFE_CSS_VALUE_RE.test(val)) {
        el.removeAttribute(attrName);
      }
    }

    if (tag === 'style') {
      const cssText = el.textContent ?? '';
      if (UNSAFE_CSS_VALUE_RE.test(cssText)) {
        el.textContent = '';
      }
      continue;
    }

    if (tag === 'a') {
      const href = getHrefAttr(el)?.trim() ?? '';
      if (!href) {
        unwrapLinkElement(el);
      } else if (href.startsWith('#')) {
        el.removeAttribute('target');
      } else if (isAllowedRenderedLinkHref(href)) {
        el.setAttribute('href', href);
        el.removeAttribute('xlink:href');
        el.setAttribute('target', '_blank');
        el.setAttribute('rel', 'noopener noreferrer');
      } else {
        unwrapLinkElement(el);
      }
      continue;
    }

    if (tag === 'image') {
      const href = getHrefAttr(el)?.trim() ?? '';
      if (!href || !isAllowedRenderedImageSrc(href).allowed) {
        el.remove();
      } else {
        el.setAttribute('href', href);
        el.removeAttribute('xlink:href');
      }
      continue;
    }

    // Disallow external href/xlink:href on non-anchor SVG elements (e.g. <use href="https://...">).
    const otherHref = getHrefAttr(el)?.trim();
    if (otherHref && !otherHref.startsWith('#')) {
      removeHrefAttrs(el);
    }
  }

  return new XMLSerializer().serializeToString(svgEl);
}

function buildMermaidConfig(theme: MermaidThemeMode): MermaidConfig {
  return {
    startOnLoad: false,
    securityLevel: 'strict',
    theme: theme === 'dark' ? 'dark' : 'default',
    fontFamily: MERMAID_FONT_FAMILY,
  };
}

export async function renderMermaidDiagram(
  source: string,
  theme: MermaidThemeMode,
): Promise<MermaidRenderOutput> {
  const cleaned = cleanMermaidSource(source).trim();
  if (!cleaned) {
    throw new Error('Empty Mermaid diagram');
  }
  if (cleaned.length > MAX_SOURCE_CHARS) {
    throw new Error('Mermaid diagram exceeds maximum supported size');
  }

  const cached = getCachedMermaidDiagram(cleaned, theme);
  if (cached) return cached;
  const key = cacheKey(cleaned, theme);
  const existing = pending.get(key);
  if (existing) return existing;
  const request = renderSvg(cleaned, theme, key);
  pending.set(key, request);
  try {
    return await request;
  } finally {
    pending.delete(key);
  }
}

async function renderSvg(cleaned: string, theme: MermaidThemeMode, key: string): Promise<MermaidRenderOutput> {
  const { default: mermaid } = await import('mermaid');
  const result = await mermaid.render('cb-mermaid', cleaned, { config: buildMermaidConfig(theme) });
  const sanitizedSvg = sanitizeMermaidSvg(result.svg);
  const output: MermaidRenderOutput = {
    svg: sanitizedSvg,
    width: Number.isFinite(result.width) && result.width > 0 ? result.width : 0,
    height: Number.isFinite(result.height) && result.height > 0 ? result.height : 0,
    diagramType: result.diagramType || 'mermaid',
  };

  if (renderCache.size >= MAX_CACHE_ENTRIES) {
    const oldestKey = renderCache.keys().next().value;
    if (oldestKey !== undefined) renderCache.delete(oldestKey);
  }
  renderCache.set(key, output);
  return output;
}

export function clearMermaidCache(): void {
  renderCache.clear();
}

export function downloadTextFile(filename: string, content: string | Blob, mimeType: string): void {
  const blob = content instanceof Blob ? content : new Blob([content], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  URL.revokeObjectURL(url);
}

export function convertSvgToPngBlob(
  svg: string,
  width: number,
  height: number,
  backgroundColor: string,
  scale = 2,
): Promise<Blob> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.crossOrigin = 'anonymous';
    img.onload = () => {
      const w = width || img.naturalWidth || 800;
      const h = height || img.naturalHeight || 600;
      // Bound canvas allocation for unusually large diagrams.
      const ratio = Math.min(scale, 8192 / w, 8192 / h, Math.sqrt(16_000_000 / (w * h)));
      const targetW = Math.max(1, Math.round(w * ratio));
      const targetH = Math.max(1, Math.round(h * ratio));
      const canvas = document.createElement('canvas');
      canvas.width = targetW;
      canvas.height = targetH;
      const ctx = canvas.getContext('2d');
      if (!ctx) {
        reject(new Error('Failed to create 2D canvas context'));
        return;
      }
      if (backgroundColor) {
        ctx.fillStyle = backgroundColor;
        ctx.fillRect(0, 0, targetW, targetH);
      }
      ctx.drawImage(img, 0, 0, targetW, targetH);
      canvas.toBlob((blob) => {
        if (!blob) {
          reject(new Error('Failed to encode PNG'));
          return;
        }
        resolve(blob);
      }, 'image/png');
    };
    img.onerror = () => reject(new Error('Failed to decode SVG for PNG export'));
    img.src = mermaidImageSrc(svg);
  });
}
