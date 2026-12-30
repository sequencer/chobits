import { sameIdentity } from '../api/studioPermissions';
import { parseIdentityAddress } from '../api/wakePlan';
import type { Thread, ThreadEventItem, ThreadPostItem, ThreadRunItem, ThreadTimelineItem } from '../types/models';

interface ViewerAttention {
  viewer: string;
  unreadCount: number;
  mentions: ThreadPostItem[];
}

interface ThreadActivity {
  maxPostSeq: number;
  postCount: number;
  runIndexes: number[];
  runningCount: number;
  runningAgents: string[];
  activeTurn: boolean;
  summaryRun: ThreadRunItem | null;
  completedTurn: boolean;
  // The last position preserves the order used to choose an automatic summary agent.
  authors: Map<string, number>;
  runAgents: Map<string, number>;
  flagged: number[];
  attention?: ViewerAttention;
}

// Studio replaces item arrays on edits, run updates, history loads and server
// refreshes. Key by that immutable snapshot, never by thread ID or post count.
const snapshots = new WeakMap<readonly ThreadTimelineItem[], ThreadActivity>();

function addPost(activity: ThreadActivity, post: ThreadPostItem, position: number) {
  activity.postCount++;
  if (post.seq > activity.maxPostSeq) activity.maxPostSeq = post.seq;
  activity.authors.set(post.author, position);
  if (post.unreadFor?.length || post.unhandledMentionFor?.length) activity.flagged.push(position);
}

export function threadActivity(items: readonly ThreadTimelineItem[]): ThreadActivity {
  const cached = snapshots.get(items);
  if (cached) return cached;
  const activity: ThreadActivity = {
    maxPostSeq: 0, postCount: 0, runIndexes: [], runningCount: 0, runningAgents: [], activeTurn: false, summaryRun: null, completedTurn: false,
    authors: new Map(), runAgents: new Map(), flagged: [],
  };
  for (let i = 0; i < items.length; i++) {
    const item = items[i]!;
    if (item.type === 'post') addPost(activity, item, i);
    if (item.type !== 'run') continue;
    activity.runIndexes.push(i);
    if (item.status === 'running') {
      activity.activeTurn = true;
      if (item.deliveryStage !== 'queued' && item.deliveryStage !== 'reconciling') {
        activity.runningCount++;
        activity.runningAgents.push(item.agent);
      }
    }
    if (item.kind === 'summary_refresh') {
      if (item.status === 'running') activity.summaryRun = item;
    } else {
      activity.runAgents.set(item.agent, i);
      if (item.status === 'completed') activity.completedTurn = true;
    }
  }
  snapshots.set(items, activity);
  return activity;
}

export function runningAgentsFor(thread: Thread): string[] {
  if (!thread.detailLoaded && thread.runningAgents) return thread.runningAgents;
  return threadActivity(thread.items).runningAgents;
}

export function mentionAddressKey(raw: string): string {
  const parsed = parseIdentityAddress(raw);
  return (parsed.shortAtSite || parsed.canonical).toLowerCase();
}

// Mention completion includes all runs (even summary refreshes). Multiple raw
// addresses may normalize to one attendee. Keep the latest activity of any alias.
export function mentionAttendees(thread: Thread | null) {
  const attendeeKeys = new Set<string>();
  const lastActivity = new Map<string, number>();
  if (thread) {
    if (thread.starter) attendeeKeys.add(mentionAddressKey(thread.starter));
    for (const p of thread.participants) if (p.subscribed) attendeeKeys.add(mentionAddressKey(p.address));
    const record = (addr: string, index: number) => {
      if (!addr) return;
      const key = mentionAddressKey(addr);
      attendeeKeys.add(key);
      lastActivity.set(key, Math.max(index, lastActivity.get(key) ?? -1));
    };
    const { authors, runIndexes } = threadActivity(thread.items);
    for (const [author, index] of authors) record(author, index);
    for (const index of runIndexes) {
      const item = thread.items[index]!;
      if (item.type === 'run') record(item.agent, index);
    }
  }
  return { attendeeKeys, lastActivity };
}

export function threadAttention(items: readonly ThreadTimelineItem[], viewer: string): ViewerAttention {
  const activity = threadActivity(items);
  if (activity.attention?.viewer === viewer) return activity.attention;

  const matches = new Map<string, boolean>();
  const isViewer = (address: string) => {
    let match = matches.get(address);
    if (match === undefined) {
      match = sameIdentity(address, viewer);
      matches.set(address, match);
    }
    return match;
  };
  const result: ViewerAttention = { viewer, unreadCount: 0, mentions: [] };
  for (const index of activity.flagged) {
    const post = items[index]!;
    if (post.type !== 'post' || isViewer(post.author)) continue;
    if (post.unreadFor?.some(isViewer)) result.unreadCount++;
    if (post.unhandledMentionFor?.some(isViewer)) result.mentions.push(post);
  }
  // Bound the cache even when querying many different viewer addresses.
  activity.attention = result;
  return result;
}

// Local acknowledgements only affect flagged posts. A local reply also
// acknowledges earlier notifications and appends one post plus optional events.
export function updateThreadActivity(
  items: ThreadTimelineItem[],
  viewer: string,
  change: { read?: boolean; upToSeq?: number; handleMentions?: 'all' | number; reply?: ThreadPostItem; events?: ThreadEventItem[] },
): ThreadTimelineItem[] {
  const prev = threadActivity(items);
  let next = items;
  const flagged: number[] = [];
  for (const i of prev.flagged) {
    const item = items[i]!;
    if (item.type !== 'post') continue;
    if (change.upToSeq !== undefined && item.seq > change.upToSeq) {
      flagged.push(i);
      continue;
    }
    const handle = (change.handleMentions === 'all' || change.handleMentions === item.seq)
      && item.unhandledMentionFor?.includes(viewer);
    const read = (change.read || handle) && item.unreadFor?.includes(viewer);
    let post = item;
    if (read || handle) {
      if (next === items) next = items.slice();
      post = { ...item };
      if (read) post.unreadFor = item.unreadFor!.filter((a) => a !== viewer);
      if (handle) post.unhandledMentionFor = item.unhandledMentionFor!.filter((a) => a !== viewer);
      next[i] = post;
    }
    if (post.unreadFor?.length || post.unhandledMentionFor?.length) flagged.push(i);
  }
  if (next === items && !change.reply) return items;

  const activity = { ...prev, flagged, attention: undefined };
  if (change.reply) {
    if (next === items) next = items.slice();
    activity.authors = new Map(prev.authors);
    addPost(activity, change.reply, next.length);
    next.push(change.reply, ...(change.events ?? []));
  }
  snapshots.set(next, activity);
  return next;
}
