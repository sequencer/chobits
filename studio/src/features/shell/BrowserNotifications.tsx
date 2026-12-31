import { sameIdentity } from '../../lib/identity';
import { useEffect, useRef, useSyncExternalStore } from 'react';
import { apiGetThread } from '../../api/httpClient';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { getMaxSeq } from '../../api/studioHelpers';
import { isViewerSubscribed } from '../../api/studioPermissions';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import type { Thread, ThreadPostItem } from '../../types/models';

const changeEvent = 'chobits:browser-notifications';
const preferenceKey = (viewer: string) => `chobits.studio.notifications.${viewer}`;
let constructorUnavailable = false;

function status(viewer: string) {
  if (window.isSecureContext === false || typeof Notification !== 'function'
    || !Notification.requestPermission || constructorUnavailable) return 'unsupported';
  if (Notification.permission === 'denied') return 'denied';
  try {
    return localStorage.getItem(preferenceKey(viewer)) === 'on' && Notification.permission === 'granted'
      ? 'on' : 'off';
  } catch {
    return 'unavailable';
  }
}

function subscribe(refresh: () => void) {
  // Same-tab changes, other tabs, and permissions changed in browser settings.
  window.addEventListener(changeEvent, refresh);
  window.addEventListener('storage', refresh);
  window.addEventListener('focus', refresh);
  document.addEventListener('visibilitychange', refresh);
  return () => {
    window.removeEventListener(changeEvent, refresh);
    window.removeEventListener('storage', refresh);
    window.removeEventListener('focus', refresh);
    document.removeEventListener('visibilitychange', refresh);
  };
}

export function useBrowserNotificationStatus(viewer: string) {
  return useSyncExternalStore(subscribe, () => status(viewer), () => 'unsupported' as const);
}

// Only call from a user gesture. Browser permission is shared across accounts.
export async function setBrowserNotifications(viewer: string, enabled: boolean) {
  try {
    if (enabled && Notification.permission !== 'granted') {
      const permission = await Notification.requestPermission();
      if (permission !== 'granted') return permission;
    }
    if (enabled) localStorage.setItem(preferenceKey(viewer), 'on');
    else localStorage.removeItem(preferenceKey(viewer));
    return 'saved';
  } catch {
    return 'failed';
  } finally {
    window.dispatchEvent(new Event(changeEvent));
  }
}

export function BrowserNotifications() {
  const viewer = useStudioSelector((s) => s.viewer);
  const enabled = useBrowserNotificationStatus(viewer) === 'on';
  return enabled && viewer ? <PostNotifications key={viewer} viewer={viewer} /> : null;
}

function latestAlert(thread: Thread, viewer: string, after: number) {
  const subscribed = isViewerSubscribed(thread, viewer);
  const isViewer = (address: string) => sameIdentity(address, viewer);
  let latest: { post: ThreadPostItem; mention: boolean } | undefined;
  for (const post of thread.items) {
    if (post.type !== 'post' || post.seq <= after || post.fusedIntoSeq || isViewer(post.author)
      || !post.unreadFor?.some(isViewer)) continue;
    const mention = Boolean(post.unhandledMentionFor?.some(isViewer));
    if (!mention && !subscribed) continue;
    // Coalesce a burst into one alert, preferring direct mentions.
    if (!latest || (mention && !latest.mention) || (mention === latest.mention && post.seq > latest.post.seq)) {
      latest = { post, mention };
    }
  }
  return latest;
}

interface ThreadCursor {
  seq: number;
  notification?: Notification;
}

function dismiss(cursor: ThreadCursor) {
  if (!cursor.notification) return;
  cursor.notification.onclick = null;
  cursor.notification.close();
  cursor.notification = undefined;
}

function inForeground() {
  return document.visibilityState === 'visible' && document.hasFocus();
}

function PostNotifications({ viewer }: { viewer: string }) {
  const threads = useStudioSelector((s) => s.openThreads);
  const { openThread } = useStudioActions();
  const t = useSliceT(SHELL_MESSAGES);
  // A null entry remembers a previously visible thread without retaining its alert.
  const cursors = useRef(new Map<string, ThreadCursor | null>());
  const startedAt = useRef<number | null>(null);

  useEffect(() => {
    const tracked = cursors.current;
    return () => {
      tracked.forEach((cursor) => { if (cursor) dismiss(cursor); });
      tracked.clear();
      startedAt.current = null;
    };
  }, []);

  useEffect(() => {
    const tracked = cursors.current;
    const visible = new Set<string>();
    for (const thread of threads) {
      if (thread.syncStatus === 'revoked') continue;
      const id = thread.id;
      visible.add(id);
      const seq = thread.currentSeq ?? getMaxSeq(thread.items);
      let prior = tracked.get(id);
      // Seed existing history from the summary, including when gaining access.
      // A thread created while listening can already mention us in its first post.
      if (!prior) {
        const isNew = prior === undefined && startedAt.current !== null && Date.parse(thread.createdAt) >= startedAt.current;
        prior = { seq: isNew ? 0 : seq };
        tracked.set(id, prior);
      }
      if (seq <= prior.seq) continue;
      const after = prior.seq;
      prior.seq = seq;
      if (inForeground()) continue;

      const show = (detail: Thread) => {
        if (tracked.get(id) !== prior || prior.seq !== seq || detail.id !== id || detail.status !== 'open'
          || detail.syncStatus === 'revoked' || inForeground() || status(viewer) !== 'on') return;
        const alert = latestAlert(detail, viewer, after);
        if (!alert || alert.post.seq > seq) return;
        const { post: { author, seq: postSeq }, mention } = alert;
        const title = t(mention ? 'browserMention' : 'browserPost', { author: formatVisibleAddress(author) });
        dismiss(prior);
        try {
          const notification = new Notification(title, {
            body: `#${detail.iid} ${detail.title}`,
            tag: JSON.stringify(['chobits', viewer, id]),
          });
          prior.notification = notification;
          notification.onclick = () => {
            dismiss(prior);
            window.focus();
            openThread(id, postSeq);
          };
        } catch (error) {
          // Some browsers expose the API but only support service worker notifications.
          if (error instanceof TypeError) constructorUnavailable = true;
          window.dispatchEvent(new Event(changeEvent));
        }
      };

      if (thread.detailLoaded !== false) {
        show(thread);
      } else if (thread.unhandledMentionSeqs?.some((n) => n > after)
        || (thread.viewerSubscribed && thread.unreadCount)) {
        // A full stream resync can deliver only summaries. Verify per-post receipts.
        void apiGetThread(id).then(show).catch(() => { /* best effort while reconnecting */ });
      }
    }
    startedAt.current ??= Date.now();
    for (const [id, cursor] of tracked) {
      if (!cursor || visible.has(id)) continue;
      dismiss(cursor);
      tracked.set(id, null);
    }
  }, [threads, viewer, openThread, t]);

  return null;
}
