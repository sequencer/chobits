const LEADING_AT_RE = /^@+/;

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

export function sameIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return pa.site.toLowerCase() === pb.site.toLowerCase() && pa.uuid.toLowerCase() === pb.uuid.toLowerCase();
  }
  return pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() && pa.shortAtSite.includes('@');
}
