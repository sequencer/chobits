import { isDeletedSentinelAddress, parseIdentityAddress } from '../api/wakePlan';
import type { Identity } from '../types/models';

export const DELETED_ACCOUNT_LABEL = 'Deleted Account';
export interface PrettifyPlainTextMentionsOptions { mode?: 'name-only' | 'short-at-site'; }

const FENCED_CODE_RE = /```[\s\S]*?```/g;
const IDENT_CHAR_RE = /[A-Za-z0-9._-]/;
const MENTION_TOKEN_CHAR_RE = /[A-Za-z0-9._~@-]/;
const NAME_CONT_RE = /[A-Za-z0-9_~-]/;
const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const FENCE_CLOSE_RE = /^ {0,3}(`{3,}|~{3,})[ \t]*$/;
const REGEX_META_RE = /[.*+?^${}()|[\]\\]/g;
const ASCII_UPPER_RE = /[A-Z]/g;
const LEADING_AT_RE = /^@+/;

const TOK = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const HEX = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';
const PRE = '(^|[^A-Za-z0-9._~@-])';
const SUF = '(?![A-Za-z0-9_~@-])';
const DELETED_SENTINEL_RE = new RegExp(`${PRE}@?deleted@${TOK}~${HEX}${SUF}`, 'gi');
const V2_ADDR_RE = new RegExp(`(${TOK})@(${TOK})~${HEX}${SUF}`, 'g');
const V1_ADDR_RE = new RegExp(`(${TOK})~${HEX}@(${TOK})`, 'g');
const MENTION_V1_DISC_RE = new RegExp(`${PRE}@(${TOK})~[A-Za-z0-9._-]+@(${TOK})`, 'g');
const MENTION_BARE_HEX_RE = new RegExp(`${PRE}@(${TOK})~${HEX}${SUF}`, 'g');
const MENTION_FULL_RE = new RegExp(`${PRE}@(${TOK})(?:~[A-Za-z0-9._-]+)?@(${TOK})(?:~([A-Za-z0-9._-]+))?`, 'g');

export const formatVisibleAddress = (raw: string): string =>
  isDeletedSentinelAddress(raw) ? DELETED_ACCOUNT_LABEL : parseIdentityAddress(raw).shortAtSite;

export const formatMentionHandle = (raw: string): string => {
  if (isDeletedSentinelAddress(raw)) return DELETED_ACCOUNT_LABEL;
  const visible = formatVisibleAddress(raw);
  return visible ? `@${visible}` : '';
};

export const formatVisibleName = (raw: string): string =>
  isDeletedSentinelAddress(raw) ? DELETED_ACCOUNT_LABEL : parseIdentityAddress(raw).name;

export function stripAddressUuids(text: string): string {
  if (!text || !text.includes('~')) return text;
  return text
    .replace(DELETED_SENTINEL_RE, `$1${DELETED_ACCOUNT_LABEL}`)
    .replace(V2_ADDR_RE, '$1@$2')
    .replace(V1_ADDR_RE, '$1@$2')
    .replace(MENTION_V1_DISC_RE, '$1@$2@$3')
    .replace(MENTION_BARE_HEX_RE, '$1@$2');
}

function mapOutsideFencedCode(text: string, transform: (chunk: string) => string): string {
  if (!text) return text;
  if (!text.includes('```')) return transform(text);
  let out = '', last = 0;
  FENCED_CODE_RE.lastIndex = 0;
  for (let m: RegExpExecArray | null; (m = FENCED_CODE_RE.exec(text)) !== null; ) {
    if (m.index > last) out += transform(text.slice(last, m.index));
    out += m[0];
    last = FENCED_CODE_RE.lastIndex;
  }
  return last < text.length ? out + transform(text.slice(last)) : out;
}

export function prettifyPlainTextMentions(text: string, options?: PrettifyPlainTextMentionsOptions): string {
  if (!text || (!text.includes('@') && !text.includes('~'))) return text;
  const shortMode = options?.mode === 'short-at-site';
  return mapOutsideFencedCode(text, (chunk) =>
    stripAddressUuids(
      chunk.replace(MENTION_FULL_RE, (_f, pre: string, name: string, site: string, v2Id?: string) =>
        name.toLowerCase() === 'deleted' && v2Id
          ? `${pre}${DELETED_ACCOUNT_LABEL}`
          : shortMode ? `${pre}@${name}@${site}` : `${pre}@${name}`,
      ),
    ),
  );
}

export const prettifyComposerText = (text: string): string =>
  !text || !text.includes('~') ? text : mapOutsideFencedCode(text, stripAddressUuids);

export function prettifyComposerChange(rawValue: string, selectionStart: number): { value: string; cursor: number } {
  const safeCursor = Math.max(0, Math.min(selectionStart, rawValue.length));
  if (!rawValue.includes('~')) return { value: rawValue, cursor: safeCursor };
  const value = prettifyComposerText(rawValue);
  return { value, cursor: Math.min(value.length, prettifyComposerText(rawValue.slice(0, safeCursor)).length) };
}

export function resolveUniqueBareMention(bareName: string, identities: readonly Identity[]): Identity | undefined {
  if (!bareName || identities.length === 0) return undefined;
  const lower = bareName.toLowerCase();
  let exact: Identity | undefined, ci: Identity | undefined;
  let exactCount = 0, ciCount = 0;
  for (const id of identities) {
    const parsedName = parseIdentityAddress(id.address).name;
    if (id.name === bareName || parsedName === bareName) { exact = id; exactCount++; }
    if (id.name.toLowerCase() === lower || parsedName.toLowerCase() === lower) { ci = id; ciCount++; }
  }
  return exactCount > 0 ? (exactCount === 1 ? exact : undefined) : ciCount === 1 ? ci : undefined;
}

export const isBoundaryBeforeMention = (ch: string | undefined): boolean =>
  !ch || (!IDENT_CHAR_RE.test(ch) && ch !== '@' && ch !== '~');

const escapeRegExp = (raw: string) => raw.replace(REGEX_META_RE, '\\$&');
const asciiLower = (value: string) => value.replace(ASCII_UPPER_RE, (ch) => String.fromCharCode(ch.charCodeAt(0) + 32));

export function replaceAgentMentionHandles(text: string, fromAddress: string, toAddress: string): string {
  if (!text || !text.includes('@') || !fromAddress || !toAddress || fromAddress === toAddress) return text;
  const parsedOld = parseIdentityAddress(fromAddress);
  const oldHandle = formatMentionHandle(fromAddress);
  const nextHandle = formatMentionHandle(toAddress);
  if (!parsedOld.name || !nextHandle) return text;

  let out = text.replace(new RegExp(`@${escapeRegExp(fromAddress)}(?![A-Za-z0-9._~-])`, 'g'), nextHandle);
  if (oldHandle) out = out.replace(new RegExp(`${escapeRegExp(oldHandle)}(?![A-Za-z0-9._-])`, 'g'), nextHandle);
  return out.replace(new RegExp(`@${escapeRegExp(parsedOld.name)}(?![A-Za-z0-9._~@-])`, 'g'), nextHandle);
}

export function findMarkdownCodeRanges(text: string): Array<[number, number]> {
  if (!text || (!text.includes('`') && !text.includes('~'))) return [];
  const ranges: Array<[number, number]> = [];
  let fenceChar: '`' | '~' | null = null, fenceLen = 0, fenceStart = 0;

  for (let pos = 0; pos < text.length; ) {
    const nl = text.indexOf('\n', pos);
    const lineEnd = nl === -1 ? text.length : nl + 1;
    let trimEnd = nl === -1 ? text.length : nl;
    if (trimEnd > pos && text[trimEnd - 1] === '\r') trimEnd--;
    const line = text.slice(pos, trimEnd);
    if (fenceChar !== null) {
      const m = FENCE_CLOSE_RE.exec(line);
      if (m?.[1] && m[1][0] === fenceChar && m[1].length >= fenceLen) { ranges.push([fenceStart, lineEnd]); fenceChar = null; }
    } else {
      const m = FENCE_OPEN_RE.exec(line);
      if (m?.[1] && (m[1][0] !== '`' || !(m[2] ?? '').includes('`'))) {
        fenceChar = m[1][0] as '`' | '~'; fenceLen = m[1].length; fenceStart = pos;
      }
    }
    pos = lineEnd;
  }
  if (fenceChar !== null) ranges.push([fenceStart, text.length]);

  const fenceCount = ranges.length;
  for (let fenceIdx = 0, idx = text.indexOf('`'); idx !== -1; ) {
    while (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![1]) fenceIdx++;
    if (fenceIdx < fenceCount && idx >= ranges[fenceIdx]![0]) { idx = text.indexOf('`', ranges[fenceIdx]![1]); continue; }
    const runStart = idx;
    while (idx < text.length && text[idx] === '`') idx++;
    const openLen = idx - runStart;
    const limit = fenceIdx < fenceCount ? ranges[fenceIdx]![0] : text.length;
    let closedEnd = -1;
    for (let s = text.indexOf('`', idx); s !== -1 && s < limit; s = text.indexOf('`', s)) {
      const closeStart = s;
      while (s < limit && text[s] === '`') s++;
      if (s - closeStart === openLen) { closedEnd = s; break; }
    }
    if (closedEnd !== -1) ranges.push([runStart, closedEnd]);
    idx = text.indexOf('`', closedEnd !== -1 ? closedEnd : idx);
  }
  return ranges.sort((a, b) => a[0] - b[0]);
}

export function canonicalizeMentionsForWire(text: string, identities: readonly Identity[]): string {
  if (!text || !text.includes('@') || identities.length === 0) return text;
  const byNameSite = new Map<string, string | null>();
  let uniqueCount = 0;
  for (const id of identities) {
    if (id.archived || id.status === 'archived') continue;
    const parsed = parseIdentityAddress(id.address);
    const name = (id.name || parsed.name).trim(), site = (id.site || parsed.site).trim();
    const canonical = id.address.trim().replace(LEADING_AT_RE, '');
    if (!name || !site || !canonical) continue;
    const key = `${asciiLower(name)}\0${asciiLower(site)}`;
    const prev = byNameSite.get(key);
    if (prev === undefined) { byNameSite.set(key, canonical); uniqueCount++; }
    else if (prev !== null) { byNameSite.set(key, null); uniqueCount--; }
  }
  if (uniqueCount === 0) return text;

  const codeRanges = findMarkdownCodeRanges(text);
  let out = '', cursor = 0;
  for (let rangeIdx = 0, i = text.indexOf('@'); i !== -1; ) {
    while (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![1]) rangeIdx++;
    if (rangeIdx < codeRanges.length && i >= codeRanges[rangeIdx]![0]) { i = text.indexOf('@', codeRanges[rangeIdx]![1]); continue; }
    if (!isBoundaryBeforeMention(i > 0 ? text[i - 1] : undefined)) { i = text.indexOf('@', i + 1); continue; }

    const tokenStart = i + 1;
    let end = tokenStart;
    while (end < text.length && MENTION_TOKEN_CHAR_RE.test(text[end]!)) end++;
    while (end > tokenStart && text[end - 1] === '.') end--;
    const next = text[end];
    const validAfter =
      !next || (next !== '@' && !NAME_CONT_RE.test(next) && !(next === '.' && text[end + 1] && NAME_CONT_RE.test(text[end + 1]!)));
    if (end > tokenStart && validAfter) {
      const token = text.slice(tokenStart, end);
      const atIdx = token.includes('~') ? -1 : token.indexOf('@');
      if (atIdx > 0 && atIdx < token.length - 1 && token.indexOf('@', atIdx + 1) === -1) {
        const canonical = byNameSite.get(`${asciiLower(token.slice(0, atIdx))}\0${asciiLower(token.slice(atIdx + 1))}`);
        if (canonical) {
          out += text.slice(cursor, i) + `@${canonical}`;
          cursor = end;
          i = text.indexOf('@', end);
          continue;
        }
      }
    }
    i = text.indexOf('@', end > tokenStart ? end : tokenStart);
  }
  return cursor === 0 ? text : cursor < text.length ? out + text.slice(cursor) : out;
}
