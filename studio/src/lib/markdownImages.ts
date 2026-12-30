import { resolveMarkdownImageSrc } from './blobUri';
import { stripAddressUuids } from './identityPrettifier';
import { classifyExternalHttpsMediaKind } from './mediaTypes';

export interface MarkdownImageEmbed {
  src: string;
  alt: string;
  title?: string;
  label: string;
}

const EMPTY_EMBEDS: MarkdownImageEmbed[] = [];
const REF_DEF_LINE_RE =
  /^[ \t]{0,3}\[([^\^\]\r\n]+)\]:[ \t]*(?:<([^>\r\n]+)>|([^\s\r\n]+))(?:[ \t]+(?:"([^"\r\n]*)"|'([^'\r\n]*)'|\(([^)\r\n]*)\)))?[ \t]*$/gm;

/**
 * Replace fenced code blocks (` ``` ` / ` ~~~ `) and inline code spans (`` `...` ``)
 * with spaces so image syntax inside code samples is never previewed.
 */
function stripCodeRegions(source: string): string {
  const chars = Array.from(source);
  const len = chars.length;
  let i = 0;
  let lineStart = true;

  while (i < len) {
    const ch = chars[i]!;

    if (lineStart) {
      let indent = 0;
      while (i + indent < len && (chars[i + indent] === ' ' || chars[i + indent] === '\t') && indent < 3) {
        indent += 1;
      }
      const fenceChar = chars[i + indent];
      if (fenceChar === '`' || fenceChar === '~') {
        let fenceLen = 0;
        while (i + indent + fenceLen < len && chars[i + indent + fenceLen] === fenceChar) {
          fenceLen += 1;
        }
        if (fenceLen >= 3) {
          // Consume opening fence line; backtick info strings cannot contain backticks.
          let infoValid = true;
          let lineEnd = i + indent + fenceLen;
          while (lineEnd < len && chars[lineEnd] !== '\n' && chars[lineEnd] !== '\r') {
            if (fenceChar === '`' && chars[lineEnd] === '`') infoValid = false;
            lineEnd += 1;
          }
          if (infoValid) {
            for (let k = i; k < lineEnd; k += 1) chars[k] = ' ';
            i = lineEnd;
            while (i < len) {
              if (chars[i] === '\r' || chars[i] === '\n') {
                i += 1;
                if (i - 1 >= 0 && chars[i - 1] === '\r' && chars[i] === '\n') i += 1;
              }
              let closeIndent = 0;
              while (i + closeIndent < len && (chars[i + closeIndent] === ' ' || chars[i + closeIndent] === '\t') && closeIndent < 3) {
                closeIndent += 1;
              }
              let closeRun = 0;
              while (i + closeIndent + closeRun < len && chars[i + closeIndent + closeRun] === fenceChar) {
                closeRun += 1;
              }
              let closeLineEnd = i + closeIndent + closeRun;
              let trailingOnlySpace = closeRun >= fenceLen;
              while (closeLineEnd < len && chars[closeLineEnd] !== '\n' && chars[closeLineEnd] !== '\r') {
                if (chars[closeLineEnd] !== ' ' && chars[closeLineEnd] !== '\t') trailingOnlySpace = false;
                closeLineEnd += 1;
              }
              for (let k = i; k < closeLineEnd; k += 1) chars[k] = ' ';
              i = closeLineEnd;
              if (trailingOnlySpace) break;
            }
            lineStart = true;
            continue;
          }
        }
      }
    }

    if (ch === '`') {
      let tickLen = 0;
      while (i + tickLen < len && chars[i + tickLen] === '`') tickLen += 1;
      let j = i + tickLen;
      let closedAt = -1;
      while (j < len) {
        if (chars[j] === '`') {
          let run = 0;
          while (j + run < len && chars[j + run] === '`') run += 1;
          if (run === tickLen) {
            closedAt = j + run;
            break;
          }
          j += run;
        } else {
          j += 1;
        }
      }
      if (closedAt !== -1) {
        for (let k = i; k < closedAt; k += 1) {
          if (chars[k] !== '\n' && chars[k] !== '\r') chars[k] = ' ';
        }
        i = closedAt;
        lineStart = false;
        continue;
      }
      i += tickLen;
      lineStart = false;
      continue;
    }

    if (ch === '\\' && i + 1 < len && chars[i + 1] !== '\n' && chars[i + 1] !== '\r') {
      // Mask escaped punctuation (e.g. `\![alt](url)`) so it is not parsed as an image.
      if (chars[i + 1] === '!' || chars[i + 1] === '[' || chars[i + 1] === ']' || chars[i + 1] === '(' || chars[i + 1] === ')') {
        chars[i] = ' ';
        chars[i + 1] = ' ';
      }
      i += 2;
      lineStart = false;
      continue;
    }

    lineStart = ch === '\n' || ch === '\r';
    i += 1;
  }

  return chars.join('');
}

function parseInlineDestinationAndTitle(
  text: string,
  openParenIdx: number,
): { endIdx: number; url: string; title?: string } | null {
  const len = text.length;
  let i = openParenIdx + 1;
  while (i < len && (text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')) i += 1;
  if (i >= len || text[i] === ')') return null;

  let url = '';
  if (text[i] === '<') {
    const closeAngle = text.indexOf('>', i + 1);
    if (closeAngle === -1) return null;
    const rawDest = text.slice(i + 1, closeAngle);
    if (rawDest.includes('\n') || rawDest.includes('\r')) return null;
    url = rawDest.trim();
    i = closeAngle + 1;
  } else {
    const start = i;
    let depth = 0;
    while (i < len) {
      const ch = text[i]!;
      if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r') break;
      if (ch === '(') {
        depth += 1;
      } else if (ch === ')') {
        if (depth === 0) break;
        depth -= 1;
      }
      i += 1;
    }
    if (depth !== 0) return null;
    url = text.slice(start, i);
  }

  while (i < len && (text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')) i += 1;
  if (i >= len) return null;

  let title: string | undefined;
  if (text[i] === '"' || text[i] === '\'' || text[i] === '(') {
    const openQuote = text[i]!;
    const closeQuote = openQuote === '(' ? ')' : openQuote;
    const titleStart = i + 1;
    const closeIdx = text.indexOf(closeQuote, titleStart);
    if (closeIdx === -1) return null;
    title = text.slice(titleStart, closeIdx);
    i = closeIdx + 1;
    while (i < len && (text[i] === ' ' || text[i] === '\t' || text[i] === '\n' || text[i] === '\r')) i += 1;
  }

  if (i >= len || text[i] !== ')') return null;
  return { endIdx: i + 1, url, title };
}

function deriveImageLabel(alt: string, title: string | undefined, src: string): string {
  const trimmedAlt = alt.trim();
  if (trimmedAlt) return trimmedAlt;
  const trimmedTitle = title?.trim();
  if (trimmedTitle) return trimmedTitle;
  try {
    const parsed = new URL(src);
    const seg = parsed.pathname.split('/').filter(Boolean).pop();
    if (seg) return decodeURIComponent(seg);
    return parsed.hostname;
  } catch {
    return src;
  }
}

/**
 * Extract allowlisted external `https://` Markdown image embeds (`![alt](https://...)` and
 * reference-style `![alt][id]` + `[id]: https://...`) from composer draft prose, mirroring
 * the security policy of `MarkdownBody` (`resolveMarkdownImageSrc` + `classifyExternalHttpsMediaKind`).
 */
export function extractMarkdownImageEmbeds(text: string): MarkdownImageEmbed[] {
  if (!text || !text.includes('![')) return EMPTY_EMBEDS;

  const masked = stripCodeRegions(text);
  if (!masked.includes('![')) return EMPTY_EMBEDS;

  const defs = new Map<string, { url: string; title?: string }>();
  REF_DEF_LINE_RE.lastIndex = 0;
  let defMatch: RegExpExecArray | null;
  while ((defMatch = REF_DEF_LINE_RE.exec(masked)) !== null) {
    const key = defMatch[1]?.trim().toLowerCase();
    const url = (defMatch[2] ?? defMatch[3] ?? '').trim();
    const title = defMatch[4] ?? defMatch[5] ?? defMatch[6];
    if (key && url && !defs.has(key)) {
      defs.set(key, { url, ...(title ? { title } : {}) });
    }
  }

  const results: MarkdownImageEmbed[] = [];
  const seenSrc = new Set<string>();
  const len = masked.length;
  let idx = 0;

  while (idx < len) {
    const bangIdx = masked.indexOf('![', idx);
    if (bangIdx === -1) break;

    let closeBracket = -1;
    let bracketDepth = 1;
    for (let j = bangIdx + 2; j < len; j += 1) {
      const ch = masked[j]!;
      if (ch === '\n' || ch === '\r') break;
      if (ch === '[') bracketDepth += 1;
      else if (ch === ']') {
        bracketDepth -= 1;
        if (bracketDepth === 0) {
          closeBracket = j;
          break;
        }
      }
    }

    if (closeBracket === -1) {
      idx = bangIdx + 2;
      continue;
    }

    const rawAlt = masked.slice(bangIdx + 2, closeBracket);
    const nextChar = masked[closeBracket + 1];
    let rawUrl: string | undefined;
    let rawTitle: string | undefined;
    let nextIdx = closeBracket + 1;

    if (nextChar === '(') {
      const parsed = parseInlineDestinationAndTitle(masked, closeBracket + 1);
      if (parsed) {
        rawUrl = parsed.url;
        rawTitle = parsed.title;
        nextIdx = parsed.endIdx;
      }
    } else if (nextChar === '[') {
      const closeRef = masked.indexOf(']', closeBracket + 2);
      if (closeRef !== -1 && !masked.slice(closeBracket + 2, closeRef).includes('\n')) {
        const refLabel = masked.slice(closeBracket + 2, closeRef).trim() || rawAlt.trim();
        const def = refLabel ? defs.get(refLabel.toLowerCase()) : undefined;
        if (def) {
          rawUrl = def.url;
          rawTitle = def.title;
        }
        nextIdx = closeRef + 1;
      }
    } else {
      const shortcutDef = rawAlt.trim() ? defs.get(rawAlt.trim().toLowerCase()) : undefined;
      if (shortcutDef) {
        rawUrl = shortcutDef.url;
        rawTitle = shortcutDef.title;
      }
    }

    if (rawUrl) {
      const resolved = resolveMarkdownImageSrc(rawUrl);
      if (
        resolved &&
        !seenSrc.has(resolved.src) &&
        classifyExternalHttpsMediaKind(resolved.src) === 'image'
      ) {
        seenSrc.add(resolved.src);
        const cleanAlt = stripAddressUuids(rawAlt);
        const cleanTitle = rawTitle ? stripAddressUuids(rawTitle) : undefined;
        results.push({
          src: resolved.src,
          alt: cleanAlt,
          ...(cleanTitle ? { title: cleanTitle } : {}),
          label: deriveImageLabel(cleanAlt, cleanTitle, resolved.src),
        });
      }
    }

    idx = Math.max(nextIdx, bangIdx + 2);
  }

  return results.length > 0 ? results : EMPTY_EMBEDS;
}
