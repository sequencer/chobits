import { memo, useContext, type ReactNode } from 'react';
import { StudioStoreContext, useOptionalStudioSelector } from '../api/studioContext';
import { isDeletedSentinelAddress, parseIdentityAddress } from '../api/wakePlan';
import { IdentityBadge } from '../components/IdentityBadge';
import type { Identity } from '../types/models';
import {
  DELETED_ACCOUNT_LABEL,
  resolveUniqueBareMention,
  stripAddressUuids,
} from './identityPrettifier';

const MENTION_LOCAL_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const MENTION_SITE_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const HEX_UUID_PART = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

export const ACCOUNT_PART = `(?<![A-Za-z0-9._~@:/-])(?<account>${MENTION_LOCAL_PART}@${MENTION_SITE_PART}(?:~[A-Za-z0-9_-]+)?)`;

export const MENTION_PARTS = [
  `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~${MENTION_LOCAL_PART})?)`,
  `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
  `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
];

export const INLINE_MENTION_RE = new RegExp(['`(?<inlineCode>[^`]+)`', ...MENTION_PARTS].join('|'), 'g');
export const FAST_SKIP_RE = /[@#~`$]|chobits-(?:thread|secret):\/\/|file:\/\/\//;
export const EMPTY_IDENTITIES: readonly Identity[] = [];

const bareMentionCache = new WeakMap<readonly Identity[], Map<string, Identity | null>>();

export function resolveBareCached(bare: string, identities: readonly Identity[]): Identity | null {
  let map = bareMentionCache.get(identities);
  if (!map) {
    map = new Map<string, Identity | null>();
    bareMentionCache.set(identities, map);
  }
  const key = bare.toLowerCase();
  if (map.has(key)) return map.get(key) ?? null;
  const resolved = resolveUniqueBareMention(bare, identities) ?? null;
  map.set(key, resolved);
  return resolved;
}

export function renderMentionNode(
  rawAddress: string, key: string, hasStudio: boolean, localSite?: string | null, hideAt = false,
): ReactNode {
  if (hasStudio) return <IdentityBadge key={key} asMentionChip address={rawAddress} localSite={localSite} hideAt={hideAt} />;
  const { name, site } = parseIdentityAddress(rawAddress);
  if (isDeletedSentinelAddress(rawAddress)) {
    return (
      <span key={key} className="gl-id gl-mention-chip is-deleted">
        <span className="id-name">{DELETED_ACCOUNT_LABEL}</span>
      </span>
    );
  }
  return (
    <span key={key} className="gl-id gl-mention-chip">
      {!hideAt && <span className="id-at">@</span>}
      <span className="id-name">{name}</span>
      {site && site.toLowerCase() !== localSite?.toLowerCase() && <span className="id-site">@{site}</span>}
    </span>
  );
}

export const InlineMentionText = memo(function InlineMentionText({ text }: { text: string }) {
  const hasStudio = Boolean(useContext(StudioStoreContext));
  const identities = useOptionalStudioSelector((s) => s.identities, EMPTY_IDENTITIES);

  if (!FAST_SKIP_RE.test(text)) return <>{text}</>;
  INLINE_MENTION_RE.lastIndex = 0;
  let match = INLINE_MENTION_RE.exec(text);
  if (!match) return <>{stripAddressUuids(text)}</>;

  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  do {
    if (match.index > lastIndex) nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    const tokenKey = `inline-m-${tokenIdx++}`;
    const g = match.groups ?? {};
    if (g.inlineCode !== undefined) {
      nodes.push(<code key={tokenKey} className="md-inline-code">{stripAddressUuids(g.inlineCode)}</code>);
    } else if (g.mention !== undefined) {
      nodes.push(renderMentionNode(g.mention, tokenKey, hasStudio));
    } else if (g.uuidMention !== undefined) {
      nodes.push(renderMentionNode(g.uuidMention, tokenKey, hasStudio));
    } else if (g.bareMention !== undefined) {
      const resolved = resolveBareCached(g.bareMention, identities);
      nodes.push(resolved ? renderMentionNode(resolved.address, tokenKey, hasStudio) : `@${g.bareMention}`);
    }
    lastIndex = INLINE_MENTION_RE.lastIndex;
  } while ((match = INLINE_MENTION_RE.exec(text)) !== null);
  if (lastIndex < text.length) nodes.push(stripAddressUuids(text.slice(lastIndex)));
  return <>{nodes}</>;
});
