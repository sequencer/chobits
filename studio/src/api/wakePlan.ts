import type { Identity, Thread, WakeEntry, WakePlan } from '../types/models';

import { parseIdentityAddress, sameIdentity } from '../lib/identity';
import { mentionExcludedRanges } from '../lib/mentionRanges';

export function isAgentReadyToMention(id: Identity): boolean {
  return id.kind !== 'agent' || id.readyToMention !== false;
}

// A qualified handle follows the account across renames. Short names
// resolve only when unique, regardless of roster order.
function mentionKey(token: string): string {
  const { site, uuid } = parseIdentityAddress(token);
  return (site && uuid ? `@${site}~${uuid}` : token).toLowerCase();
}

export function extractMentions(text: string, identities: readonly Pick<Identity, 'address'>[]): string[] {
  if (!text.includes('@') || !identities.length) return [];
  const handles = new Map<string, string | null>();
  for (const id of identities) {
    const { name, shortAtSite } = parseIdentityAddress(id.address);
    for (const handle of [id.address, shortAtSite, name]) {
      const key = mentionKey(handle);
      const previous = handles.get(key);
      handles.set(key, previous === undefined || previous === id.address ? id.address : null);
    }
  }

  const found = new Set<string>();
  const excluded = mentionExcludedRanges(text);
  let range = 0;
  for (const match of text.matchAll(/(?<![A-Za-z0-9._~@-])@([A-Za-z0-9._~@-]+)/g)) {
    while (range < excluded.length && match.index >= excluded[range]![1]) range++;
    if (range < excluded.length && match.index >= excluded[range]![0]) continue;
    const token = match[1]!.replace(/\.+$/, '');
    const address = handles.get(mentionKey(token));
    if (address) found.add(address);
  }
  return [...found];
}

export function parentAuthor(thread: Thread, seq?: number | null): string | undefined {
  if (seq == null) return undefined;
  const post = thread.items.find((item) => item.type === 'post' && item.seq === seq);
  return post?.type === 'post' ? post.author : undefined;
}

export function resolvePostMentions(thread: Thread, body: string, replyAuthor?: string): string[] {
  const mentions = extractMentions(body, thread.participants);
  if (replyAuthor) {
    const parent = thread.participants.find((p) => !p.reserved && sameIdentity(p.address, replyAuthor));
    if (parent && !mentions.includes(parent.address)) mentions.push(parent.address);
  }
  return mentions;
}

export function computeWakePlan(
  thread: Thread,
  draftText: string,
  authorAddress: string,
  identities: Identity[],
  skippedMap?: Record<string, boolean>,
  replyAuthor?: string,
): WakePlan & { mentions: string[] } {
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

  const mentions = resolvePostMentions(thread, draftText, replyAuthor);
  for (const addr of mentions) {
    const id = sameIdentity(addr, authorAddress) ? undefined : byAddr.get(addr);
    if (id && !id.archived) add(addr, id, 'mention');
  }
  for (const p of thread.participants) {
    const id = sameIdentity(p.address, authorAddress) ? undefined : byAddr.get(p.address);
    if (!id || id.archived) continue;
    if (id.kind === 'agent') {
      if (p.triggerPolicy === 'auto') add(p.address, id, 'auto-subscribe');
    } else if (p.subscribed) add(p.address, id, 'subscriber');
  }
  return { agents, humans, mentions };
}
