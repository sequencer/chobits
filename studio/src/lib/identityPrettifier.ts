import { isDeletedSentinelAddress, parseIdentityAddress } from '../api/wakePlan';
import type { Identity } from '../types/models';

export const DELETED_ACCOUNT_LABEL = 'Deleted Account';

export interface PrettifyPlainTextMentionsOptions {
  mode?: 'name-only' | 'short-at-site';
}

const FENCED_CODE_RE = /```[\s\S]*?```/g;
const IDENT_CHAR_RE = /[A-Za-z0-9._-]/;
const MENTION_TOKEN_CHAR_RE = /[A-Za-z0-9._~@-]/;
const NAME_CONT_RE = /[A-Za-z0-9_~-]/;

/**
 * Formats an identity address for visual display without any `~<uuid>` discriminator.
 * Example: `sh1marin~af17423b-5499-86f2-b35c-80ee61dd2617@local` -> `sh1marin@local`.
 */
export function formatVisibleAddress(raw: string): string {
  if (isDeletedSentinelAddress(raw)) {
    return DELETED_ACCOUNT_LABEL;
  }
  const parsed = parseIdentityAddress(raw);
  return parsed.shortAtSite;
}

/**
 * Formats an identity handle prefixed with `@` without any `~<uuid>` discriminator.
 * Example: `sh1marin@local~af17423b-5499-86f2-b35c-80ee61dd2617` -> `@sh1marin@local`.
 */
export function formatMentionHandle(raw: string): string {
  if (isDeletedSentinelAddress(raw)) {
    return DELETED_ACCOUNT_LABEL;
  }
  const visible = formatVisibleAddress(raw);
  return visible ? `@${visible}` : '';
}

/**
 * Formats an identity's short name without `~<uuid>` or `@<site>`.
 */
export function formatVisibleName(raw: string): string {
  if (isDeletedSentinelAddress(raw)) {
    return DELETED_ACCOUNT_LABEL;
  }
  return parseIdentityAddress(raw).name;
}

const MENTION_LOCAL_TOKEN = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const MENTION_SITE_TOKEN = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const HEX_UUID_TOKEN = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

/**
 * Strips `~<uuid>` discriminators from `<name>~<uuid>@<site>`, `@<name>~<disc>@<site>`,
 * and bare `@<name>~<hex_uuid>` tokens in text while leaving canonical API state untouched.
 */
export function stripAddressUuids(text: string): string {
  if (!text) return text;
  // v2 deleted sentinel (`@?deleted@<site>~<uuid>`) -> "Deleted Account"
  let out = text.replace(
    new RegExp(
      `(^|[^A-Za-z0-9._~@-])@?deleted@${MENTION_SITE_TOKEN}~${HEX_UUID_TOKEN}(?![A-Za-z0-9_~@-])`,
      'gi',
    ),
    `$1${DELETED_ACCOUNT_LABEL}`,
  );
  // v2 canonical `<name>@<site>~<uuid>` (preserving leading `@` if present)
  out = out.replace(
    new RegExp(
      `(${MENTION_LOCAL_TOKEN})@(${MENTION_SITE_TOKEN})~${HEX_UUID_TOKEN}(?![A-Za-z0-9_~@-])`,
      'g',
    ),
    '$1@$2',
  );
  // Legacy v1 `<name>~<uuid>@<site>`
  out = out.replace(
    new RegExp(
      `(${MENTION_LOCAL_TOKEN})~${HEX_UUID_TOKEN}@(${MENTION_SITE_TOKEN})`,
      'g',
    ),
    '$1@$2',
  );
  out = out.replace(
    new RegExp(
      `(^|[^A-Za-z0-9._~@-])@(${MENTION_LOCAL_TOKEN})~[A-Za-z0-9._-]+@(${MENTION_SITE_TOKEN})`,
      'g',
    ),
    '$1@$2@$3',
  );
  out = out.replace(
    new RegExp(
      `(^|[^A-Za-z0-9._~@-])@(${MENTION_LOCAL_TOKEN})~${HEX_UUID_TOKEN}(?![A-Za-z0-9_~@-])`,
      'g',
    ),
    '$1@$2',
  );
  return out;
}

function mapOutsideFencedCode(text: string, transform: (chunk: string) => string): string {
  if (!text) return text;
  let out = '';
  let lastIndex = 0;
  FENCED_CODE_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = FENCED_CODE_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      out += transform(text.slice(lastIndex, match.index));
    }
    out += match[0];
    lastIndex = FENCED_CODE_RE.lastIndex;
  }
  if (lastIndex < text.length) {
    out += transform(text.slice(lastIndex));
  }
  return out;
}

/**
 * Rewrites plain-text `@<name>~<uuid>@<site>` and `@<name>@<site>` mentions outside fenced
 * code blocks into compact `@<name>` (default `'name-only'`) or `@<name>@<site>` (`'short-at-site'`),
 * and strips any unprefixed `<name>~<uuid>@<site>` UUID discriminators.
 */
export function prettifyPlainTextMentions(
  text: string,
  options?: PrettifyPlainTextMentionsOptions,
): string {
  if (!text) return text;
  const mode = options?.mode ?? 'name-only';

  return mapOutsideFencedCode(text, (chunk) => {
    let out = chunk.replace(
      new RegExp(
        `(^|[^A-Za-z0-9._~@-])@(${MENTION_LOCAL_TOKEN})(?:~[A-Za-z0-9._-]+)?@(${MENTION_SITE_TOKEN})(?:~([A-Za-z0-9._-]+))?`,
        'g',
      ),
      (_full, prefix: string, name: string, site: string, v2Id?: string) => {
        if (name.toLowerCase() === 'deleted' && v2Id) {
          return `${prefix}${DELETED_ACCOUNT_LABEL}`;
        }
        return mode === 'short-at-site' ? `${prefix}@${name}@${site}` : `${prefix}@${name}`;
      },
    );
    out = out.replace(
      new RegExp(
        `(^|[^A-Za-z0-9._~@-])@(${MENTION_LOCAL_TOKEN})~${HEX_UUID_TOKEN}(?![A-Za-z0-9_~@-])`,
        'g',
      ),
      '$1@$2',
    );
    return stripAddressUuids(out);
  });
}

/**
 * Rewrites typed or pasted `@<name>~<disc>@<site>` -> `@<name>@<site>`,
 * `@<name>~<hex_uuid>` -> `@<name>`, and `<name>~<hex_uuid>@<site>` -> `<name>@<site>`
 * outside fenced code blocks so composer inputs stay clean and readable.
 */
export function prettifyComposerText(text: string): string {
  if (!text) return text;
  return mapOutsideFencedCode(text, (chunk) => stripAddressUuids(chunk));
}

/**
 * Applies `prettifyComposerText` while computing the adjusted caret offset so pasting or typing
 * a raw `@name~uuid@site` keeps the cursor right after the prettified token.
 */
export function prettifyComposerChange(
  rawValue: string,
  selectionStart: number,
): { value: string; cursor: number } {
  const safeCursor = Math.max(0, Math.min(selectionStart, rawValue.length));
  const value = prettifyComposerText(rawValue);
  const before = prettifyComposerText(rawValue.slice(0, safeCursor));
  return {
    value,
    cursor: Math.min(value.length, before.length),
  };
}

/**
 * Resolves a bare `@<name>` shorthand when `identities` contains a unique match
 * (matching `extractMentions` / backend `parse_studio_mentions` semantics).
 */
export function resolveUniqueBareMention(
  bareName: string,
  identities: readonly Identity[],
): Identity | undefined {
  if (!bareName || identities.length === 0) return undefined;

  const exactMatches = identities.filter((id) => {
    const parsedName = parseIdentityAddress(id.address).name;
    return id.name === bareName || parsedName === bareName;
  });
  if (exactMatches.length === 1) {
    return exactMatches[0];
  }
  if (exactMatches.length > 1) {
    return undefined;
  }

  const lower = bareName.toLowerCase();
  const ciMatches = identities.filter((id) => {
    const parsedName = parseIdentityAddress(id.address).name;
    return id.name.toLowerCase() === lower || parsedName.toLowerCase() === lower;
  });
  return ciMatches.length === 1 ? ciMatches[0] : undefined;
}

export function isBoundaryBeforeMention(ch: string | undefined): boolean {
  return !ch || (!IDENT_CHAR_RE.test(ch) && ch !== '@' && ch !== '~');
}

function escapeRegExp(raw: string): string {
  return raw.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/**
 * Rewrites `@<old>~<id>@<site>`, `@<old>@<site>`, and bare `@<old>` tokens in text
 * after renaming an agent identity, preserving trailing word boundaries.
 */
export function replaceAgentMentionHandles(
  text: string,
  fromAddress: string,
  toAddress: string,
): string {
  if (!text || !fromAddress || !toAddress || fromAddress === toAddress) return text;
  const parsedOld = parseIdentityAddress(fromAddress);
  const oldHandle = formatMentionHandle(fromAddress);
  const nextHandle = formatMentionHandle(toAddress);
  if (!parsedOld.name || !nextHandle) return text;

  const oldCanonicalRe = new RegExp(`@${escapeRegExp(fromAddress)}(?![A-Za-z0-9._~-])`, 'g');
  const oldHandleRe = oldHandle
    ? new RegExp(`${escapeRegExp(oldHandle)}(?![A-Za-z0-9._-])`, 'g')
    : null;
  const oldBareRe = new RegExp(`@${escapeRegExp(parsedOld.name)}(?![A-Za-z0-9._~@-])`, 'g');

  let updated = text.replace(oldCanonicalRe, nextHandle);
  if (oldHandleRe) {
    updated = updated.replace(oldHandleRe, nextHandle);
  }
  return updated.replace(oldBareRe, nextHandle);
}

function asciiLower(value: string): string {
  return value.replace(/[A-Z]/g, (ch) => String.fromCharCode(ch.charCodeAt(0) + 32));
}

function isValidAfterMentionToken(rest: string, len: number): boolean {
  if (len >= rest.length) return true;
  const next = rest[len];
  if (!next) return true;
  if (next === '@' || NAME_CONT_RE.test(next)) return false;
  if (next === '.') {
    const afterDot = rest[len + 1];
    if (afterDot && NAME_CONT_RE.test(afterDot)) {
      return false;
    }
  }
  return true;
}

/**
 * Computes `[start, end)` ranges for Markdown fenced code blocks (```` ``` ```` / `~~~`)
 * and inline code spans (`` `...` ``) outside fenced blocks.
 */
export function findMarkdownCodeRanges(text: string): Array<[number, number]> {
  const ranges: Array<[number, number]> = [];
  let pos = 0;
  let fenceChar: '`' | '~' | null = null;
  let fenceLen = 0;
  let fenceStart = 0;

  while (pos < text.length) {
    const lineStart = pos;
    const nlIdx = text.indexOf('\n', pos);
    const lineEnd = nlIdx === -1 ? text.length : nlIdx + 1;
    let lineNoNl = text.slice(lineStart, lineEnd);
    if (lineNoNl.endsWith('\n')) lineNoNl = lineNoNl.slice(0, -1);
    if (lineNoNl.endsWith('\r')) lineNoNl = lineNoNl.slice(0, -1);

    let spaces = 0;
    while (spaces < 3 && lineNoNl[spaces] === ' ') {
      spaces += 1;
    }
    const afterIndent = lineNoNl.slice(spaces);

    if (fenceChar !== null) {
      let count = 0;
      while (count < afterIndent.length && afterIndent[count] === fenceChar) {
        count += 1;
      }
      if (count >= fenceLen && /^[ \t]*$/.test(afterIndent.slice(count))) {
        ranges.push([fenceStart, lineEnd]);
        fenceChar = null;
        fenceLen = 0;
      }
    } else if (afterIndent[0] === '`' || afterIndent[0] === '~') {
      const fc = afterIndent[0];
      let count = 0;
      while (count < afterIndent.length && afterIndent[count] === fc) {
        count += 1;
      }
      if (count >= 3) {
        const info = afterIndent.slice(count);
        if (fc !== '`' || !info.includes('`')) {
          fenceChar = fc;
          fenceLen = count;
          fenceStart = lineStart;
        }
      }
    }

    pos = lineEnd;
  }

  if (fenceChar !== null) {
    ranges.push([fenceStart, text.length]);
  }

  let idx = 0;
  let fenceIdx = 0;
  const fenceCount = ranges.length;
  while (idx < text.length) {
    while (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![1]) {
      fenceIdx += 1;
    }
    if (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![0]) {
      idx = ranges[fenceIdx]![1];
      continue;
    }
    if (text[idx] === '`') {
      const runStart = idx;
      while (idx < text.length && text[idx] === '`') {
        idx += 1;
      }
      const openLen = idx - runStart;
      const limit = fenceIdx < fenceCount ? ranges[fenceIdx]![0] : text.length;
      let search = idx;
      let closedEnd: number | null = null;
      while (search < limit) {
        if (text[search] === '`') {
          const closeStart = search;
          while (search < limit && text[search] === '`') {
            search += 1;
          }
          if (search - closeStart === openLen) {
            closedEnd = search;
            break;
          }
        } else {
          search += 1;
        }
      }
      if (closedEnd !== null) {
        ranges.push([runStart, closedEnd]);
        idx = closedEnd;
      }
    } else {
      idx += 1;
    }
  }

  ranges.sort((a, b) => a[0] - b[0]);
  return ranges;
}

/**
 * Expands visual `@<name>@<site>` mentions outside fenced code blocks and inline code spans
 * to canonical `@<name>@<site>~<id>` addresses for wire transmission when uniquely matched
 * ASCII case-insensitively on `(name, site)` among active identities.
 */
export function canonicalizeMentionsForWire(
  text: string,
  identities: readonly Identity[],
): string {
  if (!text || identities.length === 0) return text;

  const byNameSite = new Map<string, string | null>();
  for (const id of identities) {
    if (id.archived || id.status === 'archived') continue;
    const parsed = parseIdentityAddress(id.address);
    const name = (id.name || parsed.name).trim();
    const site = (id.site || parsed.site).trim();
    const canonicalAddress = id.address.trim().replace(/^@+/, '');
    if (!name || !site || !canonicalAddress) continue;
    const key = `${asciiLower(name)}\0${asciiLower(site)}`;
    if (byNameSite.has(key)) {
      // Mark ambiguous `(name, site)` pairs with null so they are never expanded.
      byNameSite.set(key, null);
    } else {
      byNameSite.set(key, canonicalAddress);
    }
  }

  let hasUniqueTarget = false;
  for (const val of byNameSite.values()) {
    if (val !== null) {
      hasUniqueTarget = true;
      break;
    }
  }
  if (!hasUniqueTarget) return text;

  const codeRanges = findMarkdownCodeRanges(text);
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

    if (text[i] !== '@') {
      i += 1;
      continue;
    }

    const prev = i > 0 ? text[i - 1] : undefined;
    if (!isBoundaryBeforeMention(prev)) {
      i += 1;
      continue;
    }

    const rest = text.slice(i + 1);
    let tokenLen = 0;
    while (tokenLen < rest.length && MENTION_TOKEN_CHAR_RE.test(rest[tokenLen]!)) {
      tokenLen += 1;
    }
    let trimmedLen = tokenLen;
    while (trimmedLen > 0 && rest[trimmedLen - 1] === '.') {
      trimmedLen -= 1;
    }

    const token = rest.slice(0, trimmedLen);
    if (trimmedLen > 0 && !token.includes('~') && isValidAfterMentionToken(rest, trimmedLen)) {
      const atIdx = token.indexOf('@');
      if (atIdx > 0 && token.indexOf('@', atIdx + 1) === -1) {
        const tokName = token.slice(0, atIdx);
        const tokSite = token.slice(atIdx + 1);
        if (tokName.length > 0 && tokSite.length > 0) {
          const canonical = byNameSite.get(`${asciiLower(tokName)}\0${asciiLower(tokSite)}`);
          if (canonical) {
            out += text.slice(cursor, i);
            out += `@${canonical}`;
            i += 1 + trimmedLen;
            cursor = i;
            continue;
          }
        }
      }
    }

    i += trimmedLen > 0 ? 1 + trimmedLen : 1;
  }

  if (cursor < text.length) {
    out += text.slice(cursor);
  }
  return out;
}
