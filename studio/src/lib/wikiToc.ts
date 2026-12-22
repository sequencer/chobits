import type { ProjectWikiPage } from '../types/models';

export interface WikiTocItem {
  id: string;
  text: string;
  level: 1 | 2 | 3 | 4;
  line: number;
}

export interface WikiContentGroup {
  group: string;
  pages: ProjectWikiPage[];
}

function stripInlineFormatting(raw: string): string {
  return raw
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/\*([^*]+)\*/g, '$1')
    .replace(/~~([^~]+)~~/g, '$1')
    .replace(/\s+#+\s*$/, '')
    .trim();
}

export function toHeadingSlug(text: string): string {
  const parts = text.toLowerCase().match(/[\p{L}\p{N}]+/gu);
  return parts && parts.length > 0 ? parts.join('-') : 'section';
}

/**
 * Extracts h1-h4 table-of-contents entries with 1-based source line numbers and unique anchor IDs,
 * skipping headings inside fenced code blocks.
 */
export function extractWikiToc(markdown: string): WikiTocItem[] {
  const normalized = (markdown || '').replace(/\r\n/g, '\n');
  if (!normalized.trim()) return [];

  const lines = normalized.split('\n');
  const items: WikiTocItem[] = [];
  const usedIds = new Map<string, number>();

  let fenceChar: '`' | '~' | null = null;
  let fenceLen = 0;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i] ?? '';
    const fenceMatch = /^\s{0,3}(`{3,}|~{3,})/.exec(line);
    if (fenceMatch && fenceMatch[1]) {
      const marker = fenceMatch[1];
      const ch = marker[0] as '`' | '~';
      if (fenceChar === null) {
        fenceChar = ch;
        fenceLen = marker.length;
        continue;
      }
      if (ch === fenceChar && marker.length >= fenceLen && /^\s{0,3}(?:`{3,}|~{3,})\s*$/.test(line)) {
        fenceChar = null;
        fenceLen = 0;
        continue;
      }
    }

    if (fenceChar !== null) continue;

    const headingMatch = /^(#{1,4})\s+(.+?)\s*$/.exec(line);
    if (!headingMatch || !headingMatch[1] || !headingMatch[2]) continue;

    const cleanText = stripInlineFormatting(headingMatch[2]);
    if (!cleanText) continue;

    const base = toHeadingSlug(cleanText);
    const seen = usedIds.get(base) ?? 0;
    usedIds.set(base, seen + 1);
    const id = seen === 0 ? `wiki-h-${base}` : `wiki-h-${base}-${seen + 1}`;

    items.push({
      id,
      text: cleanText,
      level: headingMatch[1].length as 1 | 2 | 3 | 4,
      line: i + 1,
    });
  }

  return items;
}

/**
 * Groups Wiki pages by their Content Group in first-appearance order.
 */
export function groupWikiPages(
  pages: readonly ProjectWikiPage[],
  fallbackGroup: string,
): WikiContentGroup[] {
  const groups: WikiContentGroup[] = [];
  const byName = new Map<string, WikiContentGroup>();

  for (const page of pages) {
    const groupName = page.group?.trim() || fallbackGroup;
    let bucket = byName.get(groupName);
    if (!bucket) {
      bucket = { group: groupName, pages: [] };
      byName.set(groupName, bucket);
      groups.push(bucket);
    }
    bucket.pages.push(page);
  }

  return groups;
}
