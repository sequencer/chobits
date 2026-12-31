// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useContext, useEffect, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  StudioStoreContext,
  useStudioActions,
  useStudioSelector,
  type StudioSelectorStore,
} from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { I18nProvider } from '../../i18n';
import type { ExecutionGateHold, Thread, ThreadInvitation, ThreadPostItem } from '../../types/models';
import {
  INITIAL_EXECUTION_HOLDS,
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { ActivityDashboard } from '../dashboard/ActivityDashboard';
import { Topbar } from './Topbar';
import {
  NOTIFICATION_PANEL_WIDTH,
  computeNotificationAnchorPosition,
  createSubscribedPostTracker,
  detectNewSubscribedPosts,
  groupNotifications,
  type GlobalNotificationItem,
} from './globalNotificationsModel';
import { NOTIFICATION_EXIT_ANIMATION_MS, NOTIFICATION_TIMEOUT_MS } from './useGlobalNotifications';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeMentionPost(seq: number, createdAt: string, body: string, author = 'bob@laptop'): ThreadPostItem {
  return {
    type: 'post',
    seq,
    id: `post-${seq}`,
    author,
    createdAt,
    inReplyTo: null,
    body,
    mentions: ['alice@laptop'],
    attachments: [],
    triggeredRuns: [],
    unreadFor: ['alice@laptop'],
    unhandledMentionFor: ['alice@laptop'],
  };
}

function makeThreadWithMentions(posts: ThreadPostItem[]): Thread {
  const base = INITIAL_THREADS[0]!;
  return {
    ...base,
    id: 'th-notif-test',
    iid: 88,
    title: 'Global Notification Test Thread',
    status: 'open',
    currentSeq: posts.reduce((max, p) => Math.max(max, p.seq), 0),
    unreadCount: posts.length,
    unhandledMentionSeqs: posts.map((p) => p.seq),
    unhandledMentions: posts,
    items: posts,
  };
}

function makeHold(id: string, createdAt: string, preview: string, threadId = 'th-notif-test'): ExecutionGateHold {
  const base = INITIAL_EXECUTION_HOLDS[0]!;
  return {
    ...base,
    id,
    threadId,
    triggerPostSeq: 1,
    requesterAddress: 'bob@laptop',
    targetAddress: 'codex-5.3@laptop',
    resourceKind: 'agent',
    scope: 'resource-owner',
    status: 'pending',
    reason: 'Needs owner approval',
    payloadPreview: preview,
    createdAt,
  };
}

function makeInvitation(id: string, createdAt: string): ThreadInvitation {
  return {
    id,
    threadId: 'th-remote-1',
    homeSite: 'idc',
    threadTitle: 'Cross-site review thread',
    inviterAddress: 'carol@idc',
    inviteeAddress: 'alice@laptop',
    role: 'talk',
    status: 'pending',
    createdAt,
  };
}

function StateProbe() {
  const centerView = useStudioSelector((s) => s.centerView);
  const expandedPane = useStudioSelector((s) => s.dashboardExpandedPane);
  const activeThreadId = useStudioSelector((s) => s.activeThreadId);
  const scrollSeq = useStudioSelector((s) => s.scrollTargetSeq?.seq ?? null);
  const actions = useStudioActions();
  return (
    <div>
      <span data-testid="probe-view">{centerView}</span>
      <span data-testid="probe-expanded">{expandedPane}</span>
      <span data-testid="probe-thread">{activeThreadId}</span>
      <span data-testid="probe-seq">{String(scrollSeq)}</span>
      <button type="button" data-testid="probe-open-thread" onClick={() => actions.openThread('th-notif-test')}>
        open thread
      </button>
    </div>
  );
}

function createLiveHoldStore(parentStore: StudioSelectorStore, initialThread: Thread, initialHolds: ExecutionGateHold[]) {
  let currentHolds = initialHolds;
  let currentMapped = initialHolds.map((hold) => ({ hold, thread: initialThread }));
  let cachedParentSnap: ReturnType<StudioSelectorStore['getSnapshot']> | null = null;
  let cachedHolds: ExecutionGateHold[] | null = null;
  let cachedSnap: ReturnType<StudioSelectorStore['getSnapshot']> | null = null;
  const listeners = new Set<() => void>();

  const store: StudioSelectorStore = {
    actions: parentStore.actions,
    getSnapshot: () => {
      const snap = parentStore.getSnapshot();
      if (cachedSnap && cachedParentSnap === snap && cachedHolds === currentHolds) {
        return cachedSnap;
      }
      cachedParentSnap = snap;
      cachedHolds = currentHolds;
      const baseAttention = snap.getViewerAttention();
      const mergedAttention = {
        ...baseAttention,
        visiblePendingHolds: currentMapped,
        actionablePendingHolds: currentMapped,
        actionableApprovalsCount: currentMapped.length + baseAttention.pendingInvitations.length,
        totalAttentionCount:
          currentMapped.length + baseAttention.pendingInvitations.length + baseAttention.unhandledMentionsCount,
      };
      cachedSnap = {
        ...snap,
        executionHolds: currentHolds,
        getVisiblePendingExecutionHolds: () => currentMapped,
        getViewerAttention: () => mergedAttention,
        getDashboardActionableCount: () => mergedAttention.totalAttentionCount,
      };
      return cachedSnap;
    },
    subscribe: (listener) => {
      listeners.add(listener);
      const unsub = parentStore.subscribe(listener);
      return () => {
        listeners.delete(listener);
        unsub();
      };
    },
  };

  return {
    store,
    setHolds(nextHolds: ExecutionGateHold[]) {
      currentHolds = nextHolds;
      currentMapped = nextHolds.map((hold) => ({ hold, thread: initialThread }));
      for (const fn of listeners) fn();
    },
  };
}

describe('GlobalNotifications and Topbar bell workflow', () => {
  let container: HTMLDivElement;
  let root: Root | null = null;
  const originalMatchMedia = window.matchMedia;

  beforeEach(() => {
    window.sessionStorage.clear();
    // Skip exit animation delays deterministically in happy-dom tests.
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query === '(prefers-reduced-motion: reduce)',
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    container = document.createElement('div');
    document.body.appendChild(container);
  });

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    container.remove();
    window.sessionStorage.clear();
    window.matchMedia = originalMatchMedia;
    vi.restoreAllMocks();
  });

  it('computes centered notification coordinates aligned to the bell center and clamps near viewport edges', () => {
    const centered = computeNotificationAnchorPosition(
      { left: 1000, right: 1048, top: 0, bottom: 48, width: 48, height: 48 },
      1440,
    );
    expect(centered.width).toBe(NOTIFICATION_PANEL_WIDTH);
    expect(centered.left + centered.width / 2).toBe(1024);
    expect(centered.top).toBe(56);

    const clampedRight = computeNotificationAnchorPosition(
      { left: 1360, right: 1408, top: 0, bottom: 48, width: 48, height: 48 },
      1440,
    );
    expect(clampedRight.left + clampedRight.width).toBe(1432);

    const narrow = computeNotificationAnchorPosition(
      { left: 20, right: 68, top: 0, bottom: 48, width: 48, height: 48 },
      360,
    );
    expect(narrow.left).toBe(8);
    expect(narrow.left + narrow.width).toBeLessThanOrEqual(352);
  });

  it('opens dashboard approvals for a wildcard approver without access to the thread', async () => {
    const hold = {
      ...makeHold('private', '2026-12-30T10:05:00Z', 'Approve wake'),
      approvers: ['alice@laptop~*'],
    };
    root = createRoot(container);
    await act(async () => root!.render(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: 'alice@laptop~1', isSiteAdmin: false, sites: INITIAL_SITES,
            identities: INITIAL_IDENTITIES, projects: [], threads: [], executionHolds: [hold],
          }}>
            <Topbar />
            <StateProbe />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    ));
    const notification = container.querySelector<HTMLButtonElement>('.cb-global-notif-card-hit');
    expect(notification).not.toBeNull();
    await act(async () => notification!.click());
    expect(container.querySelector('[data-testid="probe-expanded"]')?.textContent).toBe('approvals');
  });

  it('toggles notifications with the bell without leaving the current thread', async () => {
    const posts = [makeMentionPost(1, '2026-12-30T10:00:00Z', 'Please review the timing report @alice@laptop')];
    const thread = makeThreadWithMentions(posts);
    const hold = makeHold('hold-1', '2026-12-30T10:05:00Z', 'Approve wake for codex-5.3');

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-bell-1',
                currentSeq: 1,
                peeringEnabled: false,
                viewer: 'alice@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: [hold],
              }}
            >
              <Topbar />
              <ActivityDashboard />
              <StateProbe />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    // Earth Site Console icon is removed from Topbar; Bell button is present with count 2 (1 hold + 1 mention).
    expect(container.querySelector('header button[aria-label="站点管理"], header button[aria-label="Site"]')).toBeNull();
    const bellBtn = container.querySelector('[data-testid="topbar-notifications-btn"]') as HTMLButtonElement | null;
    expect(bellBtn).not.toBeNull();
    const badge = container.querySelector('[data-testid="topbar-notifications-badge"]');
    expect(badge?.textContent).toBe('2');
    expect(badge?.classList.contains('is-urgent')).toBe(true);


    await act(async () => {
      (container.querySelector('[data-testid="probe-open-thread"]') as HTMLButtonElement).click();
    });
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');

    await act(async () => {
      bellBtn!.click();
    });
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');
    expect(bellBtn!.getAttribute('aria-expanded')).toBe('true');
    await act(async () => bellBtn!.click());
    expect(bellBtn!.getAttribute('aria-expanded')).toBe('false');
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');
  });

  it('keeps six threads independent when a reply arrives and the older post times out', () => {
    const post = (threadId: string, seq: number): GlobalNotificationItem => ({
      id: `post:${threadId}:${seq}`, kind: 'post', carbonKind: 'info-square',
      title: threadId, subtitle: '', caption: '', createdAt: '',
      target: { type: 'thread', threadId, postSeq: seq },
    });
    const posts = Array.from({ length: 6 }, (_, i) => post(String(i), 1));
    const reply = post('5', 2);
    const keys = posts.map((item) => `thread:${item.title}`);
    expect(groupNotifications(posts).map((g) => g.key)).toEqual(keys);
    const incoming = [reply, ...posts];
    const groups = groupNotifications(incoming);
    expect(groups).toHaveLength(6);
    expect(groups[0]?.items).toEqual([reply, posts[5]]);
    expect(groupNotifications(incoming.slice(0, -1)).map((g) => g.key)).toEqual([
      'thread:5', ...keys.slice(0, -1),
    ]);
  });

  it('keeps approvals and invitations separate as a six-thread preview retracts', async () => {
    vi.useFakeTimers();
    try {
      const threads = Array.from({ length: 6 }, (_, i) => {
        const posts = [makeMentionPost(1, `2026-12-30T08:0${i}:00Z`, 'First')];
        if (i === 0) posts.push(makeMentionPost(2, '2026-12-30T08:06:00Z', 'Reply'));
        return { ...makeThreadWithMentions(posts), id: `t${i}`, iid: 80 + i };
      });
      root = createRoot(container);
      await act(async () => root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={{
              viewer: 'alice@laptop', isSiteAdmin: false, sites: INITIAL_SITES,
              identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads,
              executionHolds: [makeHold('approval', '2026-12-30T08:07:00Z', 'Approve', 't0')],
              invitations: [makeInvitation('invite', '2026-12-30T08:08:00Z')],
            }}>
              <Topbar />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      ));
      const groups = () => container.querySelectorAll('.cb-global-notif-group');
      expect(groups()).toHaveLength(8);
      expect(container.querySelectorAll('.cb-global-notif-deck [data-notification-kind="mention"]')).toHaveLength(2);
      await act(async () => { vi.advanceTimersByTime(NOTIFICATION_TIMEOUT_MS); });
      expect(groups()).toHaveLength(8);
      expect(container.querySelector('.cb-global-notif-deck')).toBeNull();
      expect(container.querySelectorAll('[data-notification-kind="mention"]')).toHaveLength(6);
      expect(container.querySelector('.cb-header-bell-badge')?.textContent).toBe('9');
    } finally {
      vi.useRealTimers();
    }
  });

  it('expands and collapses thread groups independently and hides all previews on a second bell click', async () => {
    const thread = makeThreadWithMentions([
      makeMentionPost(1, '2026-12-30T08:01:00Z', 'First'),
      makeMentionPost(2, '2026-12-30T08:02:00Z', 'Second'),
    ]);
    root = createRoot(container);
    await act(async () => root!.render(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: 'alice@laptop', isSiteAdmin: false, sites: INITIAL_SITES,
            identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
            threads: [thread, { ...thread, id: 'other', iid: 89 }],
          }}>
            <Topbar />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    ));
    const decks = () => container.querySelectorAll('.cb-global-notif-deck');
    const less = () => container.querySelectorAll<HTMLButtonElement>('[data-testid="global-notif-less-btn"]');
    const bell = container.querySelector<HTMLButtonElement>('.cb-header-bell')!;
    expect(decks()).toHaveLength(2);
    const front = decks()[0]!.querySelector<HTMLButtonElement>('.cb-global-notif-card-hit')!;
    await act(async () => front.click());
    expect(decks()).toHaveLength(1);
    expect(less()).toHaveLength(1);
    expect(less()[0]!.parentElement!.querySelectorAll('.cb-global-notif-slot')).toHaveLength(2);
    await act(async () => less()[0]!.click());
    expect(decks()).toHaveLength(2);
    expect(document.activeElement).toBe(front);
    await act(async () => bell.click());
    expect(less()).toHaveLength(2);
    const second = less()[1]!.parentElement!;
    const secondFront = second.querySelector<HTMLButtonElement>('.cb-global-notif-card-hit')!;
    const secondClose = second.querySelectorAll<HTMLButtonElement>('.cds--toast-notification__close-button')[1]!;
    await act(async () => {
      secondClose.focus();
      secondClose.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    expect(less()).toHaveLength(1);
    expect(document.activeElement).toBe(secondFront);
    expect(secondFront.getAttribute('aria-expanded')).toBe('false');
    expect(bell.getAttribute('aria-expanded')).toBe('true');
    await act(async () => bell.click());
    expect(container.querySelector('.cb-global-notif-tray')).toBeNull();
    await act(async () => bell.click());
    expect(less()).toHaveLength(2);
  });

  it('retracts previews one at a time and restores only uncleared notifications', async () => {
    vi.useFakeTimers();
    try {
      const thread = makeThreadWithMentions([
        makeMentionPost(1, '2026-12-30T08:01:00Z', 'Older'),
        makeMentionPost(2, '2026-12-30T08:02:00Z', 'Newer'),
      ]);
      root = createRoot(container);
      await act(async () => root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={{
              viewer: 'alice@laptop', isSiteAdmin: false, sites: INITIAL_SITES,
              identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread],
              executionHolds: [makeHold('separate', '2026-12-30T08:03:00Z', 'Approve')],
            }}>
              <Topbar />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      ));
      const slots = () => container.querySelectorAll('.cb-global-notif-slot');
      const tick = () => act(async () => { vi.advanceTimersByTime(NOTIFICATION_TIMEOUT_MS); });
      const bell = container.querySelector<HTMLButtonElement>('[data-testid="topbar-notifications-btn"]')!;
      expect(container.querySelectorAll('.cb-global-notif-deck .cb-global-notif-slot')).toHaveLength(2);
      const tray = container.querySelector('.cb-global-notif-tray')!;
      await act(async () => { tray.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })); });
      await tick();
      expect(slots()).toHaveLength(3);
      await act(async () => { tray.dispatchEvent(new MouseEvent('mouseout', { bubbles: true })); });
      await tick();
      expect(slots()).toHaveLength(2);
      expect(slots()[1]?.getAttribute('data-notification-id')).toBe('mention:th-notif-test:2');
      await tick();
      expect(slots()).toHaveLength(1);
      await tick();
      expect(slots()).toHaveLength(0);
      expect(container.querySelector('.cb-header-bell-badge')?.textContent).toBe('3');
      await act(async () => bell.click());
      await tick();
      expect(slots()).toHaveLength(3);
      await act(async () => container.querySelector<HTMLButtonElement>('.cds--toast-notification__close-button')!.click());
      expect(container.querySelector('.cb-header-bell-badge')?.textContent).toBe('2');
      expect(container.querySelector('.cb-header-bell-badge.is-urgent')).toBeNull();
      await act(async () => bell.click());
      expect(slots()).toHaveLength(0);
      await act(async () => bell.click());
      expect(slots()).toHaveLength(2);
      await act(async () => container.querySelector<HTMLButtonElement>('.cb-global-notif-clear-bar')!.click());
      await act(async () => bell.click());
      expect(slots()).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('orders newest Carbon ToastNotification at the top, aligns to the bell, and supports clear-all bar', async () => {
    const posts = [
      makeMentionPost(1, '2026-12-30T09:00:00Z', 'First mention'),
      makeMentionPost(2, '2026-12-30T09:10:00Z', 'Second mention'),
      makeMentionPost(3, '2026-12-30T09:20:00Z', 'Newest mention'),
    ];
    const thread = makeThreadWithMentions(posts);

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-notif-order',
                currentSeq: 3,
                peeringEnabled: false,
                viewer: 'alice@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: [],
              }}
            >
              <Topbar />
              <StateProbe />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    const tray = container.querySelector('[data-testid="global-notifications-tray"]') as HTMLElement | null;
    expect(tray).not.toBeNull();
    expect(tray!.getAttribute('data-stacked')).toBe('true');
    await act(async () => container.querySelector<HTMLButtonElement>('.cb-global-notif-card-hit')!.click());
    expect(tray!.getAttribute('data-count')).toBe('3');

    const slots = [...container.querySelectorAll('.cb-global-notif-slot')];
    expect(slots).toHaveLength(3);
    expect(slots.map((el) => el.getAttribute('data-notification-id'))).toEqual([
      'mention:th-notif-test:3',
      'mention:th-notif-test:2',
      'mention:th-notif-test:1',
    ]);
    // Uses IBM Carbon ToastNotification markup.
    expect(container.querySelectorAll('.cds--toast-notification')).toHaveLength(3);

    // Clicking the middle notification navigates to that post and dismisses only that card (no nested interactive buttons).
    expect(slots[1]!.querySelector('.cb-global-notif-card-hit button')).toBeNull();
    await act(async () => {
      (slots[1]!.querySelector('.cb-global-notif-card-hit') as HTMLButtonElement).click();
    });
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');
    expect(container.querySelector('[data-testid="probe-seq"]')?.textContent).toBe('2');
    expect(container.querySelectorAll('.cb-global-notif-slot')).toHaveLength(2);

    expect(container.querySelector('.cb-header-bell-badge')?.textContent).toBe('2');
    const clearBar = container.querySelector('[data-testid="global-notif-clear-all"]') as HTMLButtonElement | null;
    expect(clearBar).not.toBeNull();
    await act(async () => {
      clearBar!.click();
    });
    expect(container.querySelector('[data-testid="global-notifications-tray"]')).toBeNull();
    expect(container.querySelector('[data-testid="topbar-notifications-badge"]')).toBeNull();
  });

  it('keeps invitations separate from stacked replies and restores the deck on Escape', async () => {
    const posts = [
      makeMentionPost(1, '2026-12-30T08:01:00Z', 'Message 1'),
      makeMentionPost(2, '2026-12-30T08:02:00Z', 'Message 2'),
      makeMentionPost(3, '2026-12-30T08:03:00Z', 'Message 3'),
      makeMentionPost(4, '2026-12-30T08:04:00Z', 'Message 4'),
      makeMentionPost(5, '2026-12-30T08:05:00Z', 'Message 5'),
    ];
    const thread = makeThreadWithMentions(posts);
    const inv = makeInvitation('inv-6', '2026-12-30T08:06:00Z');

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-notif-stack',
                currentSeq: 6,
                peeringEnabled: true,
                viewer: 'alice@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: [],
                invitations: [inv],
              }}
            >
              <Topbar />
              <StateProbe />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    // The invitation stays separate from the five replies.
    const tray = container.querySelector('[data-testid="global-notifications-tray"]') as HTMLElement;
    expect(tray.getAttribute('data-stacked')).toBe('true');
    expect(tray.getAttribute('data-expanded')).toBe('false');
    expect(tray.getAttribute('data-count')).toBe('6');

    const stackedSlots = [...container.querySelectorAll('.cb-global-notif-slot')];
    expect(stackedSlots[0]!.getAttribute('data-notification-id')).toBe('inv:inv-6');
    expect(stackedSlots[0]!.getAttribute('data-stack-depth')).toBeNull();
    expect(stackedSlots[1]!.getAttribute('data-stack-depth')).toBe('0');
    expect(stackedSlots[2]!.getAttribute('data-stack-depth')).toBe('1');
    expect(stackedSlots[3]!.getAttribute('data-stack-depth')).toBe('2');
    expect(stackedSlots[4]!.getAttribute('data-stack-depth')).toBe('3');
    expect(stackedSlots[5]!.getAttribute('data-stack-depth')).toBe('4');

    expect(container.querySelector('[data-testid="global-notif-expand-btn"]')).toBeNull();
    expect(container.querySelector('[data-testid="global-notif-collapse-btn"]')).toBeNull();
    // Click the front card to expand just the replies.
    const expandBtn = container.querySelector('.cb-global-notif-deck .cb-global-notif-card-hit') as HTMLButtonElement | null;
    expect(expandBtn).not.toBeNull();
    await act(async () => {
      expandBtn!.click();
    });
    expect(tray.getAttribute('data-stacked')).toBe('false');
    expect(tray.getAttribute('data-expanded')).toBe('true');
    expect(container.querySelector('[data-testid="global-notif-less-btn"]')).not.toBeNull();

    // Pressing Escape collapses the expanded list back into the stack.
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    expect(tray.getAttribute('data-stacked')).toBe('true');
    expect(tray.getAttribute('data-expanded')).toBe('false');

    // Clicking directly on the stacked front card also expands the stack without immediately navigating away.
    await act(async () => {
      (container.querySelector('.cb-global-notif-deck .cb-global-notif-card-hit') as HTMLButtonElement).click();
    });
    expect(tray.getAttribute('data-expanded')).toBe('true');

    // Dismissing the invitation leaves the five replies expanded.
    const closeButtons = container.querySelectorAll('.cds--toast-notification__close-button');
    expect(closeButtons.length).toBe(6);
    await act(async () => {
      (closeButtons[0] as HTMLButtonElement).click();
    });
    expect(tray.getAttribute('data-count')).toBe('5');
    expect(tray.getAttribute('data-stacked')).toBe('false');
    expect(tray.getAttribute('data-expanded')).toBe('true');
  });

  it('pushes older notifications down as newer messages arrive dynamically and centers under the measured bell', async () => {
    const initialPosts = [makeMentionPost(1, '2026-12-30T11:00:00Z', 'Initial message')];
    const initialThread = makeThreadWithMentions(initialPosts);
    const bootstrapBase = {
      bootId: 'boot-dynamic',
      currentSeq: 1,
      peeringEnabled: true,
      viewer: 'alice@laptop',
      isSiteAdmin: false,
      sites: INITIAL_SITES,
      identities: INITIAL_IDENTITIES,
      projects: INITIAL_PROJECTS,
      executionHolds: [] as ExecutionGateHold[],
      invitations: [] as ThreadInvitation[],
    };

    function LiveOverride({ extraHolds }: { extraHolds: ExecutionGateHold[] }) {
      const parentStore = useContext(StudioStoreContext)!;
      const [controller] = useState(() => createLiveHoldStore(parentStore, initialThread, extraHolds));
      useEffect(() => {
        controller.setHolds(extraHolds);
      }, [controller, extraHolds]);
      return (
        <StudioStoreContext.Provider value={controller.store}>
          <Topbar />
        </StudioStoreContext.Provider>
      );
    }

    const renderWithHolds = (extraHolds: ExecutionGateHold[]) => (
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider initialBootstrap={{ ...bootstrapBase, threads: [initialThread] }}>
            <LiveOverride extraHolds={extraHolds} />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>
    );

    root = createRoot(container);
    await act(async () => {
      root!.render(renderWithHolds([]));
    });

    expect(
      [...container.querySelectorAll('.cb-global-notif-slot')].map((el) => el.getAttribute('data-notification-id')),
    ).toEqual(['mention:th-notif-test:1']);

    // New hold arrives dynamically -> pushed to top (index 0), pushing the older mention down to index 1.
    const holdA = makeHold('hold-dyn-a', '2026-12-30T11:01:00Z', 'Dynamic hold A');
    await act(async () => {
      root!.render(renderWithHolds([holdA]));
    });
    expect(
      [...container.querySelectorAll('.cb-global-notif-slot')].map((el) => el.getAttribute('data-notification-id')),
    ).toEqual(['hold:hold-dyn-a', 'mention:th-notif-test:1']);

    // Second hold arrives dynamically -> pushed to top (index 0), pushing hold A to index 1 and mention to index 2.
    const holdB = makeHold('hold-dyn-b', '2026-12-30T11:02:00Z', 'Dynamic hold B');
    await act(async () => {
      root!.render(renderWithHolds([holdA, holdB]));
    });
    expect(
      [...container.querySelectorAll('.cb-global-notif-slot')].map((el) => el.getAttribute('data-notification-id')),
    ).toEqual(['hold:hold-dyn-b', 'hold:hold-dyn-a', 'mention:th-notif-test:1']);

    // Additional holds stay independent of the mention, even above the old threshold.
    const moreHolds = [
      holdA,
      holdB,
      makeHold('hold-dyn-c', '2026-12-30T11:03:00Z', 'Dynamic hold C'),
      makeHold('hold-dyn-d', '2026-12-30T11:04:00Z', 'Dynamic hold D'),
      makeHold('hold-dyn-e', '2026-12-30T11:05:00Z', 'Dynamic hold E'),
    ];
    await act(async () => {
      root!.render(renderWithHolds(moreHolds));
    });
    const tray = container.querySelector('[data-testid="global-notifications-tray"]') as HTMLElement;
    expect(tray.getAttribute('data-count')).toBe('6');
    expect(tray.getAttribute('data-stacked')).toBe('false');
    expect(container.querySelectorAll('.cb-global-notif-group')).toHaveLength(6);
    expect(container.querySelector('.cb-global-notif-slot')?.getAttribute('data-notification-id')).toBe('hold:hold-dyn-e');

    // Verify bell alignment style updates when the bell reports a measured bounding box (within happy-dom 1024px width).
    const bellBtn = container.querySelector('[data-testid="topbar-notifications-btn"]') as HTMLButtonElement;
    vi.spyOn(bellBtn, 'getBoundingClientRect').mockReturnValue({
      left: 720,
      right: 768,
      top: 0,
      bottom: 48,
      width: 48,
      height: 48,
      x: 720,
      y: 0,
      toJSON: () => ({}),
    });
    await act(async () => {
      window.dispatchEvent(new Event('resize'));
    });

    const measuredLeft = Number.parseFloat(tray.style.left);
    const measuredWidth = Number.parseFloat(tray.style.width);
    expect(measuredWidth).toBe(NOTIFICATION_PANEL_WIDTH);
    expect(measuredLeft + measuredWidth / 2).toBe(744);
    expect(tray.style.getPropertyValue('--cb-notif-top')).toBe('56px');
  });

  it('does not show urgent bell badge, popup, or approval navigation for a requester who cannot decide a pending hold', async () => {
    const baseThread = INITIAL_THREADS[0]!;
    const bobThread: Thread = {
      ...baseThread,
      id: 'th-bob-wait',
      iid: 91,
      title: 'Bob Waiting Thread',
      starter: 'alice@laptop',
      projectId: null,
      participants: [
        { address: 'alice@laptop', subscribed: true, role: 'creator' },
        { address: 'bob@laptop', subscribed: true, role: 'talk' },
        { address: 'carol@idc', subscribed: true, role: 'admin' },
      ],
      status: 'open',
      currentSeq: 1,
      unreadCount: 0,
      unhandledMentionSeqs: [],
      unhandledMentions: [],
      items: [
        {
          type: 'post',
          seq: 1,
          id: 'post-bob-1',
          author: 'bob@laptop',
          createdAt: '2026-12-30T10:00:00Z',
          inReplyTo: null,
          body: 'Requesting Carol approval',
          mentions: [],
          attachments: [],
          triggeredRuns: [],
        },
      ],
    };
    const carolOnlyHold: ExecutionGateHold = {
      ...makeHold('hold-carol-only', '2026-12-30T10:01:00Z', 'Only Carol can approve this', 'th-bob-wait'),
      requesterAddress: 'bob@laptop',
      approvers: ['carol@idc'],
    };

    function ActionableCountProbe() {
      const actionableCount = useStudioSelector((s) => s.getDashboardActionableCount());
      const centerView = useStudioSelector((s) => s.centerView);
      const expandedPane = useStudioSelector((s) => s.dashboardExpandedPane);
      const actions = useStudioActions();
      return (
        <div>
          <span data-testid="probe-actionable-count">{actionableCount}</span>
          <span data-testid="probe-view">{centerView}</span>
          <span data-testid="probe-expanded">{expandedPane}</span>
          <button type="button" data-testid="probe-go-thread" onClick={() => actions.openThread('th-bob-wait')}>
            go thread
          </button>
        </div>
      );
    }

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-bob-wait',
                currentSeq: 1,
                peeringEnabled: true,
                viewer: 'bob@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [bobThread],
                executionHolds: [carolOnlyHold],
              }}
            >
              <Topbar />
              <ActivityDashboard />
              <ActionableCountProbe />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    // Bob sees the waiting hold card on Dashboard, but gets no red approval tag, no bell badge, no popup, and count 0.
    expect(container.querySelector('.cb-2x-waiting-note')).not.toBeNull();
    const approvalsTag = container.querySelector('.cb-central-cell--approvals .cds--tag');
    expect(approvalsTag?.classList.contains('cds--tag--cool-gray')).toBe(true);
    expect(approvalsTag?.classList.contains('cds--tag--red')).toBe(false);
    expect(container.querySelector('[data-testid="topbar-notifications-badge"]')).toBeNull();
    expect(container.querySelector('[data-testid="global-notifications-tray"]')).toBeNull();
    expect(container.querySelector('[data-testid="probe-actionable-count"]')?.textContent).toBe('0');

    // Navigating away and clicking the bell keeps Bob on the thread.
    await act(async () => {
      (container.querySelector('[data-testid="probe-go-thread"]') as HTMLButtonElement).click();
    });
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');
    await act(async () => {
      (container.querySelector('[data-testid="topbar-notifications-btn"]') as HTMLButtonElement).click();
    });
    expect(container.querySelector('[data-testid="probe-view"]')?.textContent).toBe('thread');
    expect(container.querySelector('[data-testid="probe-expanded"]')?.textContent).toBe('none');
  });

  it('detects a subscribed post once when summary arrives before the full post body and ignores duplicate syncs', () => {
    const baseThread = INITIAL_THREADS[0]!;
    const oldPost: ThreadPostItem = {
      type: 'post',
      seq: 5,
      id: 'post-5',
      author: 'bob@laptop',
      createdAt: '2026-12-30T09:00:00Z',
      inReplyTo: null,
      body: 'Earlier message',
      mentions: [],
      attachments: [],
      triggeredRuns: [],
    };
    const initialThread: Thread = {
      ...baseThread,
      id: 'th-sub-summary',
      iid: 99,
      title: 'Subscribed Summary Race Thread',
      status: 'open',
      viewerSubscribed: true,
      detailLoaded: true,
      currentSeq: 5,
      unreadCount: 0,
      items: [oldPost],
    };

    const seeded = createSubscribedPostTracker([initialThread], Date.parse('2026-12-30T09:05:00Z'));

    // 1. Summary update arrives first with currentSeq = 6, but post #6 body is not yet in items.
    const summaryUpdate: Thread = {
      ...initialThread,
      detailLoaded: false,
      currentSeq: 6,
      unreadCount: 1,
      items: [oldPost],
    };
    const afterSummary = detectNewSubscribedPosts({
      tracker: seeded,
      threads: [summaryUpdate],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterSummary.alerts).toHaveLength(0);
    expect(afterSummary.observedSeqs.get('th-sub-summary')).toBe(5);

    // 2. Full thread detail arrives later with the same currentSeq = 6 and post #6 body loaded.
    const newPost: ThreadPostItem = {
      type: 'post',
      seq: 6,
      id: 'post-6',
      author: 'bob@laptop',
      createdAt: '2026-12-30T09:10:00Z',
      inReplyTo: null,
      body: 'Body arrived after summary',
      mentions: [],
      attachments: [],
      triggeredRuns: [],
      unreadFor: ['alice@laptop'],
    };
    const detailUpdate: Thread = {
      ...initialThread,
      detailLoaded: true,
      currentSeq: 6,
      unreadCount: 1,
      items: [oldPost, newPost],
    };
    const afterDetail = detectNewSubscribedPosts({
      tracker: afterSummary,
      threads: [detailUpdate],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterDetail.alerts).toHaveLength(1);
    expect(afterDetail.alerts[0]!.id).toBe('post:th-sub-summary:6');
    expect(afterDetail.observedSeqs.get('th-sub-summary')).toBe(6);

    // 3. Repeated sync with identical seq = 6 must not duplicate or re-emit after clearing active alerts.
    const afterDuplicate = detectNewSubscribedPosts({
      tracker: { ...afterDetail, alerts: [] },
      threads: [{ ...detailUpdate }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterDuplicate.alerts).toHaveLength(0);
  });

  it('collapses only the expanded notification stack on Escape without closing Dashboard approvals and restores focus', async () => {
    const posts = [
      makeMentionPost(1, '2026-12-30T08:01:00Z', 'Msg 1'),
      makeMentionPost(2, '2026-12-30T08:02:00Z', 'Msg 2'),
      makeMentionPost(3, '2026-12-30T08:03:00Z', 'Msg 3'),
      makeMentionPost(4, '2026-12-30T08:04:00Z', 'Msg 4'),
      makeMentionPost(5, '2026-12-30T08:05:00Z', 'Msg 5'),
    ];
    const thread = makeThreadWithMentions(posts);
    const hold = makeHold('hold-esc-1', '2026-12-30T08:06:00Z', 'Actionable approval hold');

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-esc-focus',
                currentSeq: 6,
                peeringEnabled: true,
                viewer: 'alice@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: [hold],
              }}
            >
              <Topbar />
              <ActivityDashboard />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    // Expand Dashboard approvals pane first.
    await act(async () => {
      (container.querySelector('.cb-central-cell--approvals button') as HTMLButtonElement).click();
    });
    expect(container.querySelector('.cb-central-2x-matrix')?.getAttribute('data-expanded')).toBe('approvals');

    // Focus the top card before expanding.
    const expandBtn = container.querySelector('.cb-global-notif-deck .cb-global-notif-card-hit') as HTMLButtonElement;
    expect(expandBtn).not.toBeNull();
    await act(async () => {
      expandBtn.focus();
      expandBtn.click();
    });

    const tray = container.querySelector('[data-testid="global-notifications-tray"]') as HTMLElement;
    const collapseBtn = container.querySelector('[data-testid="global-notif-less-btn"]') as HTMLButtonElement;
    expect(tray.getAttribute('data-expanded')).toBe('true');
    expect(document.activeElement).toBe(collapseBtn);

    // Press Escape via keyboard event on the active element.
    await act(async () => {
      document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });

    // Notification stack collapsed, Dashboard approvals stayed expanded, and focus returned to the expand button.
    expect(tray.getAttribute('data-stacked')).toBe('true');
    expect(tray.getAttribute('data-expanded')).toBe('false');
    expect(container.querySelector('.cb-central-2x-matrix')?.getAttribute('data-expanded')).toBe('approvals');
    expect(document.activeElement).toBe(expandBtn);
  });

  it('schedules only one exit timer when closing a Carbon ToastNotification', async () => {
    vi.useFakeTimers();
    // Enable motion so the exit timer path runs.
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    const setTimeoutSpy = vi.spyOn(window, 'setTimeout');

    try {
      const posts = [makeMentionPost(1, '2026-12-30T12:00:00Z', 'Close once')];
      const thread = makeThreadWithMentions(posts);

      root = createRoot(container);
      await act(async () => {
        root!.render(
          <StudioFeatureFlags>
            <I18nProvider>
              <StudioProvider
                initialBootstrap={{
                  bootId: 'boot-single-timer',
                  currentSeq: 1,
                  peeringEnabled: false,
                  viewer: 'alice@laptop',
                  isSiteAdmin: false,
                  sites: INITIAL_SITES,
                  identities: INITIAL_IDENTITIES,
                  projects: INITIAL_PROJECTS,
                  threads: [thread],
                  executionHolds: [],
                }}
              >
                <Topbar />
              </StudioProvider>
            </I18nProvider>
          </StudioFeatureFlags>,
        );
      });

      setTimeoutSpy.mockClear();
      const closeBtn = container.querySelector('.cds--toast-notification__close-button') as HTMLButtonElement;
      expect(closeBtn).not.toBeNull();
      await act(async () => {
        closeBtn.click();
      });

      const exitTimerCalls = setTimeoutSpy.mock.calls.filter(([, delay]) => delay === NOTIFICATION_EXIT_ANIMATION_MS);
      expect(exitTimerCalls).toHaveLength(1);

      await act(async () => {
        vi.advanceTimersByTime(NOTIFICATION_EXIT_ANIMATION_MS);
      });
      expect(container.querySelector('[data-testid="global-notifications-tray"]')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('aligns red approval badge count with bell when actionable and waiting holds coexist, showing waiting count separately', async () => {
    const baseThread = INITIAL_THREADS[0]!;
    const bobThread: Thread = {
      ...baseThread,
      id: 'th-bob-mixed',
      iid: 92,
      title: 'Bob Mixed Approvals Thread',
      starter: 'alice@laptop',
      projectId: null,
      participants: [
        { address: 'alice@laptop', subscribed: true, role: 'creator' },
        { address: 'bob@laptop', subscribed: true, role: 'talk' },
        { address: 'carol@idc', subscribed: true, role: 'admin' },
      ],
      status: 'open',
      currentSeq: 1,
      unreadCount: 0,
      unhandledMentionSeqs: [],
      unhandledMentions: [],
      items: [
        {
          type: 'post',
          seq: 1,
          id: 'post-bob-mixed-1',
          author: 'bob@laptop',
          createdAt: '2026-12-30T10:00:00Z',
          inReplyTo: null,
          body: 'Mixed holds thread',
          mentions: [],
          attachments: [],
          triggeredRuns: [],
        },
      ],
    };
    const bobCanDecideHold: ExecutionGateHold = {
      ...makeHold('hold-bob-actionable', '2026-12-30T10:01:00Z', 'Bob can approve this', 'th-bob-mixed'),
      requesterAddress: 'alice@laptop',
      approvers: ['bob@laptop'],
    };
    const carolOnlyHold: ExecutionGateHold = {
      ...makeHold('hold-carol-waiting', '2026-12-30T10:02:00Z', 'Waiting on Carol', 'th-bob-mixed'),
      requesterAddress: 'bob@laptop',
      approvers: ['carol@idc'],
    };

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider
              initialBootstrap={{
                bootId: 'boot-bob-mixed',
                currentSeq: 1,
                peeringEnabled: true,
                viewer: 'bob@laptop',
                isSiteAdmin: false,
                sites: INITIAL_SITES,
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [bobThread],
                executionHolds: [bobCanDecideHold, carolOnlyHold],
              }}
            >
              <Topbar />
              <ActivityDashboard />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    // Bell shows 1, Dashboard red tag shows 1 (matching Bell), waiting tag separately shows 1 waiting, both cards render.
    expect(container.querySelector('[data-testid="topbar-notifications-badge"]')?.textContent).toBe('1');
    const redTag = container.querySelector('[data-testid="dashboard-approvals-actionable-tag"]');
    const waitingTag = container.querySelector('[data-testid="dashboard-approvals-waiting-tag"]');
    expect(redTag?.textContent).toBe('1');
    expect(redTag?.classList.contains('cds--tag--red')).toBe(true);
    expect(waitingTag?.textContent).toMatch(/等待 1|1 waiting/);
    expect(waitingTag?.classList.contains('cds--tag--cool-gray')).toBe(true);
    expect(container.querySelectorAll('.cb-central-cell--approvals .cb-fluid-feed-card')).toHaveLength(2);
    expect(container.querySelector('.cb-2x-waiting-note')).not.toBeNull();
    // Only the actionable hold pops up in the global notification tray.
    const notifIds = [...container.querySelectorAll('.cb-global-notif-slot')].map((el) => el.getAttribute('data-notification-id'));
    expect(notifIds).toEqual(['hold:hold-bob-actionable']);
    await act(async () => container.querySelector<HTMLButtonElement>('.cb-global-notif-clear-bar')!.click());
    expect(container.querySelector('.cb-header-bell-badge')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('.cb-header-bell')!.click());
    expect(container.querySelector('.cb-global-notif-tray')).toBeNull();
    expect(container.querySelector('[data-testid="dashboard-approvals-actionable-tag"]')?.textContent).toBe('1');
    expect(container.querySelectorAll('.cb-central-cell--approvals .cb-fluid-feed-card')).toHaveLength(2);
  });

  it('prunes read, fused, mention-converted, and unsubscribed subscribed-post alerts accurately when thread detail is loaded', () => {
    const baseThread = INITIAL_THREADS[0]!;
    const post7: ThreadPostItem = {
      type: 'post',
      seq: 7,
      id: 'sub-7',
      author: 'bob@laptop',
      createdAt: '2026-12-30T09:00:00Z',
      inReplyTo: null,
      body: 'Baseline post 7',
      mentions: [],
      attachments: [],
      triggeredRuns: [],
    };
    const baseSubThread: Thread = {
      ...baseThread,
      id: 'th-partial-read',
      iid: 105,
      title: 'Partial Read Thread',
      status: 'open',
      viewerSubscribed: true,
      detailLoaded: true,
      currentSeq: 7,
      unreadCount: 0,
      items: [post7],
    };

    const seeded = createSubscribedPostTracker([baseSubThread], Date.parse('2026-12-30T09:05:00Z'));

    // Posts #8 and #9 both arrive unread.
    const post8Unread: ThreadPostItem = {
      ...post7,
      seq: 8,
      id: 'sub-8',
      createdAt: '2026-12-30T09:08:00Z',
      body: 'Post 8 unread',
      unreadFor: ['alice@laptop'],
    };
    const post9Unread: ThreadPostItem = {
      ...post7,
      seq: 9,
      id: 'sub-9',
      createdAt: '2026-12-30T09:09:00Z',
      body: 'Post 9 unread',
      unreadFor: ['alice@laptop'],
    };
    const afterTwoNew = detectNewSubscribedPosts({
      tracker: seeded,
      threads: [{ ...baseSubThread, currentSeq: 9, unreadCount: 2, items: [post7, post8Unread, post9Unread] }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterTwoNew.alerts.map((a) => a.id)).toEqual(['post:th-partial-read:8', 'post:th-partial-read:9']);

    // Detail sync arrives: #8 is now read (unreadFor empty), #9 still unread, thread unreadCount = 1.
    const post8Read: ThreadPostItem = { ...post8Unread, unreadFor: [] };
    const afterPartialRead = detectNewSubscribedPosts({
      tracker: afterTwoNew,
      threads: [{ ...baseSubThread, currentSeq: 9, unreadCount: 1, items: [post7, post8Read, post9Unread] }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterPartialRead.alerts.map((a) => a.id)).toEqual(['post:th-partial-read:9']);

    // Summary-only refresh without items falls back to summary unreadCount = 1 and keeps #9.
    const afterSummaryFallback = detectNewSubscribedPosts({
      tracker: afterPartialRead,
      threads: [{ ...baseSubThread, detailLoaded: false, currentSeq: 9, unreadCount: 1, items: [] }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterSummaryFallback.alerts.map((a) => a.id)).toEqual(['post:th-partial-read:9']);

    // Unsubscribing drops residual subscribed-post alerts immediately even if still unread.
    const afterUnsub = detectNewSubscribedPosts({
      tracker: afterPartialRead,
      threads: [{ ...baseSubThread, viewerSubscribed: false, participants: [], currentSeq: 9, unreadCount: 1, items: [post7, post8Read, post9Unread] }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterUnsub.alerts).toHaveLength(0);

    // Fusing #9 drops the alert immediately even if unreadCount > 0.
    const afterFused = detectNewSubscribedPosts({
      tracker: afterPartialRead,
      threads: [{ ...baseSubThread, currentSeq: 9, unreadCount: 1, items: [post7, post8Read, { ...post9Unread, fusedIntoSeq: 10 }] }],
      viewer: 'alice@laptop',
      activeThreadId: 'th-other',
      centerView: 'dashboard',
    });
    expect(afterFused.alerts).toHaveLength(0);
  });

  it('clears subsequent exit timers on unmount even after an earlier close timer has already completed', async () => {
    vi.useFakeTimers();
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    const setTimeoutSpy = vi.spyOn(window, 'setTimeout');
    const clearTimeoutSpy = vi.spyOn(window, 'clearTimeout');

    try {
      const posts = [
        makeMentionPost(1, '2026-12-30T12:00:00Z', 'First close'),
        makeMentionPost(2, '2026-12-30T12:01:00Z', 'Second close before unmount'),
      ];
      const thread = makeThreadWithMentions(posts);

      root = createRoot(container);
      await act(async () => {
        root!.render(
          <StudioFeatureFlags>
            <I18nProvider>
              <StudioProvider
                initialBootstrap={{
                  bootId: 'boot-unmount-timer',
                  currentSeq: 2,
                  peeringEnabled: false,
                  viewer: 'alice@laptop',
                  isSiteAdmin: false,
                  sites: INITIAL_SITES,
                  identities: INITIAL_IDENTITIES,
                  projects: INITIAL_PROJECTS,
                  threads: [thread],
                  executionHolds: [],
                }}
              >
                <Topbar />
              </StudioProvider>
            </I18nProvider>
          </StudioFeatureFlags>,
        );
      });

      await act(async () => container.querySelector<HTMLButtonElement>('.cb-global-notif-card-hit')!.click());
      // 1. Complete the first close timer fully.
      const firstClose = container.querySelector('.cds--toast-notification__close-button') as HTMLButtonElement;
      await act(async () => {
        firstClose.click();
      });
      await act(async () => {
        vi.advanceTimersByTime(NOTIFICATION_EXIT_ANIMATION_MS);
      });
      expect(container.querySelectorAll('.cb-global-notif-slot')).toHaveLength(1);

      // 2. Trigger the second close timer, then immediately unmount before it fires.
      setTimeoutSpy.mockClear();
      clearTimeoutSpy.mockClear();
      const secondClose = container.querySelector('.cds--toast-notification__close-button') as HTMLButtonElement;
      await act(async () => {
        secondClose.click();
      });
      const secondTimerCallIndex = setTimeoutSpy.mock.calls.findIndex(([, delay]) => delay === NOTIFICATION_EXIT_ANIMATION_MS);
      expect(secondTimerCallIndex).toBeGreaterThanOrEqual(0);
      const secondTimerId = setTimeoutSpy.mock.results[secondTimerCallIndex]!.value as number;

      await act(async () => {
        root!.unmount();
      });
      root = null;

      expect(clearTimeoutSpy).toHaveBeenCalledWith(secondTimerId);
      // Advancing timers after unmount must not persist dismissal of the uncompleted second notification.
      vi.advanceTimersByTime(NOTIFICATION_EXIT_ANIMATION_MS * 2);
      const stored = JSON.parse(window.sessionStorage.getItem('chobits.studio.dismissedNotifications.alice@laptop') ?? '[]') as string[];
      expect(stored).toEqual(['mention:th-notif-test:2']);
    } finally {
      vi.useRealTimers();
    }
  });
});
