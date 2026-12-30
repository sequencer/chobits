import type { Thread, ThreadPostItem } from '../types/models';

export const POST_PAGE_SIZE = 50;
export const HISTORY_LIMIT = 4 * POST_PAGE_SIZE;

// The store also serves the composer and unread indicators. Keep the live
// tail available to them, but never render a gap as consecutive replies.
export function timelineThread(thread: Thread): Thread {
  const end = thread.postHistory?.endSeq;
  if (end === undefined) return thread;
  return { ...thread, items: thread.items.filter((item) => item.type !== 'post' || item.seq <= end) };
}

export function postsOf(thread: Pick<Thread, 'items'>) {
  return thread.items.filter((item): item is ThreadPostItem => item.type === 'post');
}

function ordered(...groups: ThreadPostItem[][]) {
  const bySeq = new Map<number, ThreadPostItem>();
  for (const group of groups) for (const post of group) bySeq.set(post.seq, post);
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
}

// Preserve the position of runs and events relative to surviving posts.
function withPosts(items: Thread['items'], posts: ThreadPostItem[]) {
  const result: Thread['items'] = [];
  let index = 0;
  for (const item of items) {
    if (item.type !== 'post') result.push(item);
    else while (index < posts.length && posts[index]!.seq <= item.seq) result.push(posts[index++]!);
  }
  return result.concat(posts.slice(index));
}

export function latestPage(thread: Thread): Thread {
  return { ...thread, postHistory: undefined, items: withPosts(thread.items, postsOf(thread).slice(-POST_PAGE_SIZE)) };
}

export type PageDirection = 'earlier' | 'newer' | 'replace';

export function mergeHistoryPage(
  thread: Thread, page: ThreadPostItem[], direction: PageDirection, includeFolded: boolean,
  fullPage = page.length === POST_PAGE_SIZE,
): Thread {
  const current = postsOf(timelineThread(thread));
  const previous = thread.postHistory;
  const posts = direction === 'replace' ? page : ordered(page, current);
  const window = direction === 'earlier' ? posts.slice(0, HISTORY_LIMIT) : posts.slice(-HISTORY_LIMIT);
  const tail = postsOf(thread).slice(-POST_PAGE_SIZE);
  const last = window.at(-1)?.seq;
  const detached = last !== undefined && last < (tail.at(-1)?.seq ?? 0);
  const hasEarlier = (window[0]?.seq ?? 1) > 1 && (direction === 'newer'
    ? posts.length > HISTORY_LIMIT || (previous?.hasEarlier ?? true)
    : fullPage);
  return {
    ...thread,
    postHistory: { hasEarlier, includeFolded, endSeq: detached ? last : undefined },
    items: withPosts(thread.items, detached ? ordered(tail, window) : window),
  };
}

export function refreshHistory(previous: Thread, items: Thread['items']): Pick<Thread, 'items' | 'postHistory'> {
  const incoming = postsOf({ items });
  const history = previous.postHistory;
  const cached = postsOf(previous);
  const reading = history?.endSeq === undefined
    ? cached.slice(-HISTORY_LIMIT)
    : cached.filter((post) => post.seq <= history.endSeq!);
  const last = reading.at(-1)?.seq;
  const disconnected = last !== undefined && incoming.length >= POST_PAGE_SIZE && incoming[0]!.seq > last + 1;
  const combined = ordered(reading, incoming);
  // A burst of live replies must not displace the reader's oldest page.
  if (history && last !== undefined && (history.endSeq !== undefined || disconnected || combined.length > HISTORY_LIMIT)) {
    const tail = ordered(cached.slice(-POST_PAGE_SIZE), incoming).slice(-POST_PAGE_SIZE);
    const updated = combined.filter((post) => post.seq <= last).slice(-HISTORY_LIMIT);
    return { items: withPosts(items, ordered(updated, tail)), postHistory: { ...history, endSeq: last } };
  }
  const posts = disconnected ? incoming : combined;
  if (!history && posts.length <= HISTORY_LIMIT && posts.length === incoming.length && posts.every((post, i) => post === incoming[i])) return { items };
  return { items: withPosts(items, posts.slice(-HISTORY_LIMIT)), postHistory: history };
}
