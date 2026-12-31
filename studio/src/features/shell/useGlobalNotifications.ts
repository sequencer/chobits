import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { durationFast01, durationFast02, durationModerate01 } from '@carbon/motion';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { Thread } from '../../types/models';
import {
  groupNotifications,
  collectGlobalNotifications,
  createArrivalOrder,
  createSubscribedPostTracker,
  detectNewSubscribedPosts,
  loadDismissedNotificationIds,
  reconcileArrivalOrder,
  saveDismissedNotificationIds,
  type GlobalNotificationItem,
  type SubscribedPostTrackerState,
} from './globalNotificationsModel';

export const NOTIFICATION_TIMEOUT_MS = 5000;
export const NOTIFICATION_EXIT_ANIMATION_MS =
  Number.parseInt(durationFast01, 10) + Number.parseInt(durationModerate01, 10);
export const NOTIFICATION_CLEAR_ALL_ANIMATION_MS =
  Number.parseInt(durationFast02, 10) + Number.parseInt(durationModerate01, 10);

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined'
    && typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

export interface GlobalNotificationQueueViewModel {
  count: number;
  urgent: boolean;
  groups: { key: string; items: GlobalNotificationItem[]; expanded: boolean }[];
  setPaused: (paused: boolean) => void;
  isStacked: boolean;
  isExpanded: boolean;
  exitingIds: ReadonlySet<string>;
  clearingAll: boolean;
  dismissOne: (id: string) => void;
  clearAll: () => void;
  activateNotification: (item: GlobalNotificationItem) => void;
  toggleStack: (key: string) => void;
}

export function useGlobalNotifications(
  viewer: string,
  bellOpen: boolean,
  setBellOpen: (open: boolean) => void,
): GlobalNotificationQueueViewModel {
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { openThreads, workerAccounts, centerView, activeThreadId, viewerAttention } = useStudioSelector(
    (s) => ({
      openThreads: s.openThreads,
      workerAccounts: s.workerAccounts,
      centerView: s.centerView,
      activeThreadId: s.activeThreadId,
      viewerAttention: s.getViewerAttention(),
    }),
    shallowEqual,
  );

  // Track newly arriving subscribed-thread posts without prematurely advancing cursors on summary-only updates.
  const [threadState, setThreadState] = useState<{
    source: readonly Thread[];
    centerView: string;
    activeThreadId: string;
    tracker: SubscribedPostTrackerState;
  }>(() => ({
    source: openThreads,
    centerView,
    activeThreadId,
    tracker: createSubscribedPostTracker(openThreads),
  }));

  if (
    threadState.source !== openThreads
    || threadState.centerView !== centerView
    || threadState.activeThreadId !== activeThreadId
  ) {
    setThreadState({
      source: openThreads,
      centerView,
      activeThreadId,
      tracker: detectNewSubscribedPosts({
        tracker: threadState.tracker,
        threads: openThreads,
        viewer,
        activeThreadId,
        centerView,
      }),
    });
  }

  const textFormatters = useMemo(
    () => ({
      holdTitle: (requester: string, iid: number) => t('globalNotifHoldTitle', { requester, iid }),
      holdBorrowTitle: (requester: string) => t('globalNotifHoldBorrowTitle', { requester }),
      holdGenericTitle: (requester: string) => t('globalNotifHoldGenericTitle', { requester }),
      inviteTitle: (inviter: string) => t('globalNotifInviteTitle', { inviter }),
      mentionTitle: (author: string, iid: number) => t('globalNotifMentionTitle', { author, iid }),
      postTitle: (author: string, iid: number) => t('globalNotifPostTitle', { author, iid }),
    }),
    [t],
  );

  const candidates = useMemo(
    () =>
      collectGlobalNotifications({
        actionableHolds: viewerAttention.actionablePendingHolds,
        pendingInvitations: viewerAttention.pendingInvitations,
        unhandledMentions: viewerAttention.unhandledMentions,
        liveSubscribedPosts: threadState.tracker.alerts,
        workerAccounts,
        text: textFormatters,
      }),
    [
      viewerAttention.actionablePendingHolds,
      viewerAttention.pendingInvitations,
      viewerAttention.unhandledMentions,
      threadState.tracker.alerts,
      workerAccounts,
      textFormatters,
    ],
  );

  // Assign monotonic arrival sequence so newer items push older items downward.
  const [arrivalOrder, setArrivalOrder] = useState(() => createArrivalOrder(candidates));
  const reconciledOrder = reconcileArrivalOrder(arrivalOrder, candidates);
  if (reconciledOrder !== arrivalOrder) {
    setArrivalOrder(reconciledOrder);
  }

  const [dismissedIds, setDismissedIds] = useState<Set<string>>(() => loadDismissedNotificationIds(viewer));
  const [exitingIds, setExitingIds] = useState<Set<string>>(() => new Set());
  const [clearingAll, setClearingAll] = useState(false);
  const [toggled, setToggled] = useState<string[]>([]);

  // Synchronous guards prevent duplicate timers when Carbon invokes multiple close callbacks or rapid double-clicks.
  const pendingDismissIdsRef = useRef<Set<string>>(new Set());
  const clearingAllRef = useRef(false);
  const timersRef = useRef<Set<number>>(new Set());

  useEffect(() => {
    const timers = timersRef.current;
    const pendingIds = pendingDismissIdsRef.current;
    return () => {
      for (const id of timers) window.clearTimeout(id);
      timers.clear();
      pendingIds.clear();
      clearingAllRef.current = false;
    };
  }, []);

  const items = useMemo(() => {
    const filtered = candidates.filter((item) => !dismissedIds.has(item.id));
    filtered.sort((a, b) => {
      const seqDiff = (reconciledOrder.map[b.id] ?? 0) - (reconciledOrder.map[a.id] ?? 0);
      return seqDiff !== 0 ? seqDiff : b.createdAt.localeCompare(a.createdAt);
    });
    return filtered;
  }, [candidates, dismissedIds, reconciledOrder.map]);

  // A timeout advances the preview cursor only. The bell still has the full queue.
  const [hiddenThrough, setHiddenThrough] = useState(0);
  const [paused, setPaused] = useState(false);
  const [retracting, setRetracting] = useState<number | null>(null);
  // Opening the bell consumes current previews without dismissing their notifications.
  if (bellOpen && hiddenThrough !== reconciledOrder.seq) setHiddenThrough(reconciledOrder.seq);
  const visible = bellOpen ? items : items.filter((item) => reconciledOrder.map[item.id]! > hiddenThrough);
  const groups = groupNotifications(visible).map(({ key, items }) => ({
    key,
    items,
    expanded: items.length > 1 && bellOpen !== toggled.includes(key),
  }));
  const isExpanded = bellOpen || groups.some((group) => group.expanded);
  const isStacked = groups.some((group) => group.items.length > 1 && !group.expanded);
  const oldest = visible.at(-1);
  const oldestSeq = oldest && reconciledOrder.map[oldest.id];

  const [previousBellOpen, setPreviousBellOpen] = useState(bellOpen);
  if (bellOpen !== previousBellOpen) {
    setPreviousBellOpen(bellOpen);
    setToggled([]);
  } else if (toggled.length) {
    const active = toggled.filter((key) => groups.some((group) => group.key === key && group.items.length > 1));
    if (active.length !== toggled.length) setToggled(active);
  }
  if (paused && !visible.length) setPaused(false);
  useEffect(() => {
    if (bellOpen && !items.length) setBellOpen(false);
  }, [bellOpen, items.length, setBellOpen]);

  const timeoutSeq = paused || isExpanded || clearingAll || exitingIds.size ? undefined : oldestSeq;
  if (retracting !== null && retracting !== timeoutSeq) setRetracting(null);

  useEffect(() => {
    if (!timeoutSeq) return;
    const timer = window.setTimeout(() => {
      if (prefersReducedMotion()) setHiddenThrough(timeoutSeq);
      else setRetracting(timeoutSeq);
    }, NOTIFICATION_TIMEOUT_MS);
    return () => window.clearTimeout(timer);
  }, [timeoutSeq]);

  useEffect(() => {
    if (retracting === null) return;
    const timer = window.setTimeout(() => {
      setHiddenThrough(retracting);
      setRetracting(null);
    }, NOTIFICATION_EXIT_ANIMATION_MS);
    return () => window.clearTimeout(timer);
  }, [retracting]);

  const commitDismiss = useCallback(
    (ids: readonly string[]) => {
      if (ids.length === 0) return;
      for (const id of ids) pendingDismissIdsRef.current.delete(id);
      setDismissedIds((prev) => {
        const next = new Set(prev);
        for (const id of ids) next.add(id);
        saveDismissedNotificationIds(viewer, next);
        return next;
      });
      setExitingIds((prev) => {
        if (prev.size === 0) return prev;
        const next = new Set(prev);
        for (const id of ids) next.delete(id);
        return next;
      });
    },
    [viewer],
  );

  const scheduleTimer = useCallback((fn: () => void, ms: number) => {
    if (ms <= 0 || prefersReducedMotion()) {
      fn();
      return;
    }
    const timers = timersRef.current;
    const id = window.setTimeout(() => {
      timers.delete(id);
      fn();
    }, ms);
    timers.add(id);
  }, []);

  const dismissOne = useCallback(
    (id: string) => {
      if (clearingAllRef.current || pendingDismissIdsRef.current.has(id)) return;
      pendingDismissIdsRef.current.add(id);
      if (prefersReducedMotion()) {
        commitDismiss([id]);
        return;
      }
      setExitingIds((prev) => {
        const next = new Set(prev);
        next.add(id);
        return next;
      });
      scheduleTimer(() => commitDismiss([id]), NOTIFICATION_EXIT_ANIMATION_MS);
    },
    [commitDismiss, scheduleTimer],
  );

  const clearAll = useCallback(() => {
    if (clearingAllRef.current || items.length === 0) return;
    clearingAllRef.current = true;
    const ids = items.map((item) => item.id);
    if (prefersReducedMotion()) {
      clearingAllRef.current = false;
      commitDismiss(ids);
      return;
    }
    setClearingAll(true);
    scheduleTimer(() => {
      clearingAllRef.current = false;
      setClearingAll(false);
      commitDismiss(ids);
    }, NOTIFICATION_CLEAR_ALL_ANIMATION_MS);
  }, [commitDismiss, items, scheduleTimer]);

  const activateNotification = useCallback(
    (item: GlobalNotificationItem) => {
      if (clearingAllRef.current) return;
      setBellOpen(false);
      commitDismiss([item.id]);
      if (item.target.type === 'thread') {
        actions.openThread(item.target.threadId, item.target.postSeq);
      } else if (item.target.type === 'dashboard') {
        actions.openDashboard(item.target.pane);
      } else {
        actions.setSiteConsoleOpen(true);
      }
    },
    [actions, commitDismiss, setBellOpen],
  );

  const toggleStack = useCallback((key: string) => {
    setToggled((keys) => keys.includes(key) ? keys.filter((k) => k !== key) : [...keys, key]);
  }, []);

  return {
    count: items.length,
    urgent: items.some((item) => item.kind === 'hold' || item.kind === 'invitation'),
    groups,
    setPaused,
    isStacked,
    isExpanded,
    exitingIds: oldest && retracting === oldestSeq && !isExpanded ? new Set([...exitingIds, oldest.id]) : exitingIds,
    clearingAll,
    dismissOne,
    clearAll,
    activateNotification,
    toggleStack,
  };
}
