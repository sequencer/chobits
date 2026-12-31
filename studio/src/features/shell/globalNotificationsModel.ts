import { sameIdentity } from '../../lib/identity';
import { getMaxSeq } from '../../api/studioHelpers';
import { isViewerSubscribed } from '../../api/studioPermissions';
import { formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type {
  DashboardExpandedPane,
  ExecutionGateHold,
  Thread,
  ThreadInvitation,
  ThreadPostItem,
  WorkerAccountSlot,
} from '../../types/models';

export const NOTIFICATION_PANEL_WIDTH = 352;
export const NOTIFICATION_VIEWPORT_MARGIN = 8;
const DISMISSED_STORAGE_PREFIX = 'chobits.studio.dismissedNotifications.';
const MAX_DISMISSED_IDS = 500;

export type GlobalNotificationKind = 'hold' | 'invitation' | 'mention' | 'post';

export type GlobalNotificationTarget =
  | { type: 'thread'; threadId: string; postSeq?: number }
  | { type: 'dashboard'; pane: Exclude<DashboardExpandedPane, 'none'> }
  | { type: 'site-console' };

export interface GlobalNotificationItem {
  id: string;
  kind: GlobalNotificationKind;
  carbonKind: 'warning' | 'info' | 'info-square';
  title: string;
  subtitle: string;
  caption: string;
  createdAt: string;
  target: GlobalNotificationTarget;
}

export interface LiveSubscribedPostAlert {
  id: string;
  threadId: string;
  threadIid: number;
  threadTitle: string;
  postSeq: number;
  author: string;
  body: string;
  createdAt: string;
}

export interface SubscribedPostTrackerState {
  startedAtMs: number;
  /** Highest post seq already observed/inspected for each thread (never advanced by summary-only seqs). */
  observedSeqs: Map<string, number>;
  /** Alert IDs already emitted during this session so repeated syncs never re-emit the same post. */
  emittedIds: Set<string>;
  alerts: LiveSubscribedPostAlert[];
}

export interface ArrivalOrderState {
  seq: number;
  map: Record<string, number>;
}

export interface NotificationAnchorRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
  width: number;
  height: number;
}

export interface NotificationAnchorPosition {
  left: number;
  top: number;
  width: number;
}

export function formatNotificationSnippet(body: string): string {
  const lines = body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith('>') && !line.startsWith('```'));
  const raw = lines.length > 0 ? lines.join(' ') : body;
  return prettifyPlainTextMentions(
    raw.replace(/`([^`]+)`/g, '$1').replace(/\*\*([^*]+)\*\*/g, '$1'),
    { mode: 'name-only' },
  )
    .replace(/\s+/g, ' ')
    .trim();
}

export function computeNotificationAnchorPosition(
  anchorRect: NotificationAnchorRect,
  viewportWidth: number,
  panelWidth = NOTIFICATION_PANEL_WIDTH,
  margin = NOTIFICATION_VIEWPORT_MARGIN,
): NotificationAnchorPosition {
  const safeViewportWidth = Math.max(viewportWidth, margin * 2 + 240);
  const width = Math.min(panelWidth, safeViewportWidth - margin * 2);
  const bellCenterX = anchorRect.left + anchorRect.width / 2;
  const idealLeft = bellCenterX - width / 2;
  const left = Math.max(margin, Math.min(idealLeft, safeViewportWidth - width - margin));
  const top = Math.max(48, Math.round(anchorRect.bottom)) + margin;
  return {
    left: Math.round(left),
    top,
    width: Math.round(width),
  };
}

export function createSubscribedPostTracker(
  threads: readonly Thread[],
  startedAtMs = Date.now(),
): SubscribedPostTrackerState {
  const observedSeqs = new Map<string, number>();
  for (const thread of threads) {
    if (thread.syncStatus === 'revoked') continue;
    // Seed existing history at mount so opening an existing thread later never replays historical posts.
    observedSeqs.set(thread.id, Math.max(thread.currentSeq ?? 0, getMaxSeq(thread.items)));
  }
  return {
    startedAtMs,
    observedSeqs,
    emittedIds: new Set(),
    alerts: [],
  };
}

export function detectNewSubscribedPosts(params: {
  tracker: SubscribedPostTrackerState;
  threads: readonly Thread[];
  viewer: string;
  activeThreadId: string;
  centerView: string;
}): SubscribedPostTrackerState {
  const { tracker, threads, viewer, activeThreadId, centerView } = params;
  const nextObservedSeqs = new Map<string, number>();
  const nextEmittedIds = new Set(tracker.emittedIds);
  const threadMap = new Map<string, Thread>();
  const isViewer = (addr: string) => sameIdentity(addr, viewer);
  const added: LiveSubscribedPostAlert[] = [];

  for (const thread of threads) {
    if (thread.syncStatus === 'revoked') continue;
    threadMap.set(thread.id, thread);
    const loadedMaxSeq = getMaxSeq(thread.items);
    let priorObserved = tracker.observedSeqs.get(thread.id);

    if (priorObserved === undefined) {
      const createdAtMs = Date.parse(thread.createdAt);
      const isCreatedAfterStart = Number.isFinite(createdAtMs) && createdAtMs >= tracker.startedAtMs;
      // Newly created threads start at 0 so their first loaded post notifies; pre-existing threads seed to existing seq.
      priorObserved = isCreatedAfterStart ? 0 : Math.max(thread.currentSeq ?? 0, loadedMaxSeq);
    }

    // Only advance the observed cursor when actual post bodies with higher seqs have loaded.
    // Summary-only updates (where thread.currentSeq > loadedMaxSeq) keep priorObserved intact
    // so when the full post body arrives later at the same seq, it is still detected once.
    const nextObserved = Math.max(priorObserved, loadedMaxSeq);
    nextObservedSeqs.set(thread.id, nextObserved);

    if (loadedMaxSeq <= priorObserved) continue;
    if (centerView === 'thread' && activeThreadId === thread.id) continue;
    if (!isViewerSubscribed(thread, viewer)) continue;

    for (const item of thread.items) {
      if (
        item.type !== 'post'
        || item.seq <= priorObserved
        || item.fusedIntoSeq
        || isViewer(item.author)
        || !item.unreadFor?.some(isViewer)
        || item.unhandledMentionFor?.some(isViewer)
      ) {
        continue;
      }
      const id = `post:${thread.id}:${item.seq}`;
      if (nextEmittedIds.has(id)) continue;
      nextEmittedIds.add(id);
      added.push({
        id,
        threadId: thread.id,
        threadIid: thread.iid,
        threadTitle: thread.title,
        postSeq: item.seq,
        author: item.author,
        body: item.body,
        createdAt: item.createdAt,
      });
    }
  }

  // Keep previous live alerts only while their thread is still open, subscribed, not actively viewed,
  // and the specific post remains unread/unfused/non-mention (falling back to summary only when post detail is absent).
  const kept: LiveSubscribedPostAlert[] = [];
  const seenIds = new Set<string>();
  for (const alert of tracker.alerts) {
    const th = threadMap.get(alert.threadId);
    if (!th || th.status !== 'open') continue;
    if (!isViewerSubscribed(th, viewer)) continue;
    if (centerView === 'thread' && activeThreadId === th.id) continue;

    const loadedPost = th.items.find(
      (item): item is ThreadPostItem => item.type === 'post' && item.seq === alert.postSeq,
    );
    if (loadedPost) {
      const stillEligible =
        !loadedPost.fusedIntoSeq
        && Boolean(loadedPost.unreadFor?.some(isViewer))
        && !loadedPost.unhandledMentionFor?.some(isViewer);
      if (!stillEligible) continue;
    } else {
      const summaryOnly = th.detailLoaded === false || th.items.length === 0;
      const summaryStillUnread =
        summaryOnly
        && typeof th.unreadCount === 'number'
        && th.unreadCount > 0
        && !th.unhandledMentionSeqs?.includes(alert.postSeq);
      if (!summaryStillUnread) continue;
    }

    seenIds.add(alert.id);
    kept.push(alert);
  }
  for (const alert of added) {
    if (!seenIds.has(alert.id)) {
      seenIds.add(alert.id);
      kept.push(alert);
    }
  }

  return {
    startedAtMs: tracker.startedAtMs,
    observedSeqs: nextObservedSeqs,
    emittedIds: nextEmittedIds,
    alerts: kept,
  };
}

export function createArrivalOrder(candidates: readonly GlobalNotificationItem[]): ArrivalOrderState {
  const sorted = [...candidates].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  const map: Record<string, number> = {};
  let seq = 0;
  for (const item of sorted) {
    seq += 1;
    map[item.id] = seq;
  }
  return { seq, map };
}

export function reconcileArrivalOrder(
  prev: ArrivalOrderState,
  candidates: readonly GlobalNotificationItem[],
): ArrivalOrderState {
  const missing = candidates.filter((item) => prev.map[item.id] === undefined);
  if (missing.length === 0) return prev;
  const activeIds = new Set(candidates.map((item) => item.id));
  const nextMap: Record<string, number> = {};
  for (const [id, seq] of Object.entries(prev.map)) {
    if (activeIds.has(id)) nextMap[id] = seq;
  }
  let nextSeq = prev.seq;
  const sortedMissing = [...missing].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  for (const item of sortedMissing) {
    nextSeq += 1;
    nextMap[item.id] = nextSeq;
  }
  return { seq: nextSeq, map: nextMap };
}

export interface NotificationTextFormatter {
  holdTitle: (requester: string, iid: number) => string;
  holdBorrowTitle: (requester: string) => string;
  holdGenericTitle: (requester: string) => string;
  inviteTitle: (inviter: string) => string;
  mentionTitle: (author: string, iid: number) => string;
  postTitle: (author: string, iid: number) => string;
}

export function collectGlobalNotifications(params: {
  actionableHolds: readonly { hold: ExecutionGateHold; thread?: Thread }[];
  pendingInvitations: readonly ThreadInvitation[];
  unhandledMentions: readonly { thread: Thread; post: ThreadPostItem }[];
  liveSubscribedPosts: readonly LiveSubscribedPostAlert[];
  workerAccounts: readonly WorkerAccountSlot[];
  text: NotificationTextFormatter;
}): GlobalNotificationItem[] {
  const { actionableHolds, pendingInvitations, unhandledMentions, liveSubscribedPosts, workerAccounts, text } = params;
  const out: GlobalNotificationItem[] = [];
  const mentionPostKeys = new Set<string>();

  for (const { hold, thread } of actionableHolds) {
    const requester = formatVisibleName(hold.requesterAddress);
    const slot = hold.accountBorrow
      ? workerAccounts.find((s) => s.resourceAddress === hold.targetAddress)
      : undefined;
    const rawDetail = hold.payloadPreview.trim() || hold.reason || slot?.label || formatVisibleName(hold.targetAddress);
    const subtitle = prettifyPlainTextMentions(rawDetail, { mode: 'name-only' }).replace(/\s+/g, ' ').trim();
    const title = hold.accountBorrow
      ? text.holdBorrowTitle(requester)
      : thread
        ? text.holdTitle(requester, thread.iid)
        : text.holdGenericTitle(requester);
    out.push({
      id: `hold:${hold.id}`,
      kind: 'hold',
      carbonKind: 'warning',
      title,
      subtitle,
      caption: formatLocalDateTime(hold.createdAt),
      createdAt: hold.createdAt,
      target: thread
        ? { type: 'thread', threadId: thread.id, postSeq: hold.triggerPostSeq }
        : hold.accountBorrow ? { type: 'site-console' } : { type: 'dashboard', pane: 'approvals' },
    });
  }

  for (const inv of pendingInvitations) {
    out.push({
      id: `inv:${inv.id}`,
      kind: 'invitation',
      carbonKind: 'warning',
      title: text.inviteTitle(formatVisibleName(inv.inviterAddress)),
      subtitle: inv.homeSite ? `${inv.threadTitle} · ${inv.homeSite}` : inv.threadTitle,
      caption: formatLocalDateTime(inv.createdAt),
      createdAt: inv.createdAt,
      target: { type: 'dashboard', pane: 'approvals' },
    });
  }

  for (const { thread, post } of unhandledMentions) {
    mentionPostKeys.add(`${thread.id}:${post.seq}`);
    const snippet = formatNotificationSnippet(post.body) || thread.title;
    out.push({
      id: `mention:${thread.id}:${post.seq}`,
      kind: 'mention',
      carbonKind: 'info',
      title: text.mentionTitle(formatVisibleName(post.author), thread.iid),
      subtitle: snippet,
      caption: formatLocalDateTime(post.createdAt),
      createdAt: post.createdAt,
      target: { type: 'thread', threadId: thread.id, postSeq: post.seq },
    });
  }

  for (const alert of liveSubscribedPosts) {
    if (mentionPostKeys.has(`${alert.threadId}:${alert.postSeq}`)) continue;
    const snippet = formatNotificationSnippet(alert.body) || alert.threadTitle;
    out.push({
      id: alert.id,
      kind: 'post',
      carbonKind: 'info-square',
      title: text.postTitle(formatVisibleName(alert.author), alert.threadIid),
      subtitle: snippet,
      caption: formatLocalDateTime(alert.createdAt),
      createdAt: alert.createdAt,
      target: { type: 'thread', threadId: alert.threadId, postSeq: alert.postSeq },
    });
  }

  return out;
}

export function loadDismissedNotificationIds(viewer: string): Set<string> {
  if (!viewer || typeof window === 'undefined') return new Set();
  try {
    const raw = window.sessionStorage.getItem(`${DISMISSED_STORAGE_PREFIX}${viewer}`);
    if (!raw) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((item): item is string => typeof item === 'string'));
  } catch {
    return new Set();
  }
}

export function saveDismissedNotificationIds(viewer: string, ids: ReadonlySet<string>): void {
  if (!viewer || typeof window === 'undefined') return;
  try {
    const trimmed = [...ids].slice(-MAX_DISMISSED_IDS);
    window.sessionStorage.setItem(`${DISMISSED_STORAGE_PREFIX}${viewer}`, JSON.stringify(trimmed));
  } catch {
    /* ignore storage quota or private mode errors */
  }
}

export function groupNotifications(items: GlobalNotificationItem[]) {
  const groups = new Map<string, GlobalNotificationItem[]>();
  for (const item of items) {
    const key = (item.kind === 'mention' || item.kind === 'post') && item.target.type === 'thread'
      ? `thread:${item.target.threadId}`
      : item.id;
    const group = groups.get(key);
    if (group) group.push(item);
    else groups.set(key, [item]);
  }
  return Array.from(groups, ([key, items]) => ({ key, items }));
}
