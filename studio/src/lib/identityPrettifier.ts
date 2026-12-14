import { parseIdentityAddress } from '../api/wakePlan';
import type { Identity } from '../types/models';

export interface PrettifyPlainTextMentionsOptions {
  mode?: 'name-only' | 'short-at-site';
}

const FENCED_CODE_RE = /```[\s\S]*?```/g;
const IDENT_CHAR_RE = /[A-Za-z0-9._-]/;

/**
 * Formats an identity address for visual display without any `~<uuid>` discriminator.
 * Example: `sh1marin~af17423b-5499-86f2-b35c-80ee61dd2617@local` -> `sh1marin@local`.
 */
export function formatVisibleAddress(raw: string): string {
  const parsed = parseIdentityAddress(raw);
  return parsed.shortAtSite;
}

/**
 * Formats an identity handle prefixed with `@` without any `~<uuid>` discriminator.
 * Example: `sh1marin~af17423b-5499-86f2-b35c-80ee61dd2617@local` -> `@sh1marin@local`.
 */
export function formatMentionHandle(raw: string): string {
  const visible = formatVisibleAddress(raw);
  return visible ? `@${visible}` : '';
}

/**
 * Formats an identity's short name without `~<uuid>` or `@<site>`.
 */
export function formatVisibleName(raw: string): string {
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
  let out = text.replace(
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
        `(^|[^A-Za-z0-9._~@-])@(${MENTION_LOCAL_TOKEN})(?:~[A-Za-z0-9._-]+)?@(${MENTION_SITE_TOKEN})`,
        'g',
      ),
      (_full, prefix: string, name: string, site: string) =>
        mode === 'short-at-site' ? `${prefix}@${name}@${site}` : `${prefix}@${name}`,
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
