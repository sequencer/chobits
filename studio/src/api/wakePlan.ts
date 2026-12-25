import type { Identity, Thread, WakeEntry, WakePlan } from '../types/models';

const LEADING_AT_RE = /^@+/;
const IDENT_CHAR_RE = /[A-Za-z0-9._~-]/;
const NAME_CONT_RE = /[A-Za-z0-9_~-]/;
const FENCED_CODE_RE = /```[\s\S]*?```/g;
const INLINE_CODE_RE = /`[^`]*`/g;

export interface ParsedIdentityAddress {
  canonical: string; name: string; uuid: string | null; site: string; shortAtSite: string;
}

const splitTilde = (v: string): [string, string | null] => {
  const idx = v.indexOf('~');
  return idx === -1 ? [v, null] : [v.slice(0, idx), v.slice(idx + 1) || null];
};

export function parseIdentityAddress(raw: string): ParsedIdentityAddress {
  const canonical = raw.trim().replace(LEADING_AT_RE, '');
  const atIdx = canonical.indexOf('@');
  if (atIdx === -1) {
    const [name, uuid] = splitTilde(canonical);
    return { canonical, name, uuid, site: '', shortAtSite: name };
  }
  const local = canonical.slice(0, atIdx), rest = canonical.slice(atIdx + 1);
  const hasRestTilde = rest.includes('~');
  const [name, localUuid] = hasRestTilde ? [local, null] : splitTilde(local);
  const [site, restUuid] = hasRestTilde ? splitTilde(rest) : [rest, null];
  return { canonical, name, uuid: hasRestTilde ? restUuid : localUuid, site, shortAtSite: site ? `${name}@${site}` : name };
}

export function isDeletedSentinelAddress(raw: string): boolean {
  const p = parseIdentityAddress(raw);
  return p.name.toLowerCase() === 'deleted' && p.site.length > 0 && p.uuid !== null;
}

export function isAgentReadyToMention(id: Identity): boolean {
  return id.kind !== 'agent' || id.readyToMention !== false;
}

interface Candidate { id: Identity; val: string; lower: string; }

export function extractMentions(text: string, identities: Identity[]): string[] {
  if (!text || !text.includes('@') || identities.length === 0) return [];
  const stripped = text.includes('`') ? text.replace(FENCED_CODE_RE, ' ').replace(INLINE_CODE_RE, ' ') : text;
  if (!stripped.includes('@')) return [];

  const byAddress: Candidate[] = [], byShort: Candidate[] = [], byName: Candidate[] = [];
  const push = (list: Candidate[], id: Identity, val: string) => list.push({ id, val, lower: val.toLowerCase() });
  for (const id of identities) {
    push(byAddress, id, id.address);
    const parsed = parseIdentityAddress(id.address);
    const short = parsed.site ? `${parsed.name}@${parsed.site}` : parsed.name;
    if (short) push(byShort, id, short);
    if (id.name) push(byName, id, id.name);
    if (parsed.name && parsed.name !== id.name) push(byName, id, parsed.name);
  }

  const tiers = [byAddress, byShort, byName];
  let maxLen = 0;
  for (const tier of tiers) {
    tier.sort((a, b) => b.val.length - a.val.length);
    if (tier[0] && tier[0].val.length > maxLen) maxLen = tier[0].val.length;
  }

  const found: string[] = [];
  const seen = new Set<string>();
  for (let i = stripped.indexOf('@'); i !== -1; ) {
    const prev = i > 0 ? stripped[i - 1] : undefined;
    if (prev && (prev === '@' || IDENT_CHAR_RE.test(prev))) { i = stripped.indexOf('@', i + 1); continue; }

    const start = i + 1;
    const slice = stripped.slice(start, start + maxLen);
    const sliceLower = slice.toLowerCase();
    let matched: Candidate | undefined;
    outer: for (const tier of tiers) {
      for (const ci of [false, true]) {
        for (const c of tier) {
          if (!(ci ? sliceLower.startsWith(c.lower) : slice.startsWith(c.val))) continue;
          const endIdx = start + c.val.length, next = stripped[endIdx];
          if (!next || (next !== '@' && !NAME_CONT_RE.test(next) && !(next === '.' && stripped[endIdx + 1] && NAME_CONT_RE.test(stripped[endIdx + 1]!)))) {
            matched = c;
            break outer;
          }
        }
      }
    }
    if (matched) {
      if (!seen.has(matched.id.address)) { seen.add(matched.id.address); found.push(matched.id.address); }
      i = stripped.indexOf('@', start + matched.val.length);
    } else {
      i = stripped.indexOf('@', start);
    }
  }
  return found;
}

export function computeWakePlan(
  thread: Thread,
  draftText: string,
  authorAddress: string,
  identities: Identity[],
  skippedMap?: Record<string, boolean>,
): WakePlan {
  const byAddr = new Map(identities.map((id) => [id.address, id]));
  const agents: WakeEntry[] = [], humans: WakeEntry[] = [];
  const seenAgents = new Set<string>(), seenHumans = new Set<string>();

  const add = (addr: string, id: Identity, reason: WakeEntry['reason']) => {
    if (id.kind === 'agent' && id.originThreadId && id.originThreadId !== thread.id) return;
    const isAgent = id.kind === 'agent', seen = isAgent ? seenAgents : seenHumans;
    if (seen.has(addr)) return;
    seen.add(addr);
    (isAgent ? agents : humans).push({ address: addr, reason, skipped: Boolean(skippedMap?.[addr]) });
  };

  for (const addr of extractMentions(draftText, identities)) {
    const id = addr === authorAddress ? undefined : byAddr.get(addr);
    if (id && !id.archived) add(addr, id, 'mention');
  }
  for (const p of thread.participants) {
    const id = !p.subscribed || p.address === authorAddress ? undefined : byAddr.get(p.address);
    if (!id || id.archived) continue;
    if (id.kind === 'agent') {
      const policy = p.triggerPolicy as string | undefined;
      if (policy === 'auto' || policy === 'free') add(p.address, id, 'auto-subscribe');
    } else add(p.address, id, 'subscriber');
  }
  return { agents, humans };
}
