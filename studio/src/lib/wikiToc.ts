import type { ProjectWikiPage } from '../types/models';

export interface WikiTocItem { id: string; text: string; level: 1 | 2 | 3 | 4; line: number; }
export interface WikiContentGroup { group: string; pages: ProjectWikiPage[]; }

const LINK_RE = /\[([^\]]+)\]\([^)]+\)/g;
const CODE_RE = /`([^`]+)`/g;
const BOLD_RE = /\*\*([^*]+)\*\*/g;
const ITALIC_RE = /\*([^*]+)\*/g;
const STRIKE_RE = /~~([^~]+)~~/g;
const TRAILING_HASH_RE = /\s+#+\s*$/;
const SLUG_PARTS_RE = /[\p{L}\p{N}]+/gu;
const FENCE_RE = /^\s{0,3}(`{3,}|~{3,})/;
const FENCE_CLOSE_RE = /^\s{0,3}(?:`{3,}|~{3,})\s*$/;
const HEADING_RE = /^(#{1,4})\s+(.+?)\s*$/;

export function toHeadingSlug(text: string): string {
  const parts = text.toLowerCase().match(SLUG_PARTS_RE);
  return parts && parts.length > 0 ? parts.join('-') : 'section';
}

export function extractWikiToc(markdown: string): WikiTocItem[] {
  if (!markdown || !markdown.includes('#')) return [];
  const lines = markdown.replace(/\r\n/g, '\n').split('\n');
  const items: WikiTocItem[] = [];
  const usedIds = new Map<string, number>();
  let fenceChar: '`' | '~' | null = null;
  let fenceLen = 0;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const fence = FENCE_RE.exec(line);
    if (fence?.[1]) {
      const ch = fence[1][0] as '`' | '~';
      if (fenceChar === null) { fenceChar = ch; fenceLen = fence[1].length; continue; }
      if (ch === fenceChar && fence[1].length >= fenceLen && FENCE_CLOSE_RE.test(line)) { fenceChar = null; fenceLen = 0; continue; }
    }
    if (fenceChar !== null || line[0] !== '#') continue;

    const m = HEADING_RE.exec(line);
    if (!m?.[1] || !m[2]) continue;
    const text = m[2]
      .replace(LINK_RE, '$1').replace(CODE_RE, '$1').replace(BOLD_RE, '$1')
      .replace(ITALIC_RE, '$1').replace(STRIKE_RE, '$1').replace(TRAILING_HASH_RE, '').trim();
    if (!text) continue;

    const base = toHeadingSlug(text);
    const seen = usedIds.get(base) ?? 0;
    usedIds.set(base, seen + 1);
    items.push({ id: seen === 0 ? `wiki-h-${base}` : `wiki-h-${base}-${seen + 1}`, text, level: m[1].length as 1 | 2 | 3 | 4, line: i + 1 });
  }
  return items;
}

export function groupWikiPages(pages: readonly ProjectWikiPage[], fallbackGroup: string): WikiContentGroup[] {
  const groups: WikiContentGroup[] = [];
  const byName = new Map<string, WikiContentGroup>();
  for (const page of pages) {
    const group = page.group?.trim() || fallbackGroup;
    let bucket = byName.get(group);
    if (!bucket) { bucket = { group, pages: [] }; byName.set(group, bucket); groups.push(bucket); }
    bucket.pages.push(page);
  }
  return groups;
}
