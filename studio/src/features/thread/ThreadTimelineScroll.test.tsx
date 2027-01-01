// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  INITIAL_EXECUTION_HOLDS,
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { type StudioApi, useStudio, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioDomProvider } from '../../api/studioDomContext';
import { createStudioInputs, StudioSubscriptions } from '../../api/studioSubscriptions';
import { mergeThreadDetail, mergeThreadSnapshot } from '../../api/studioHelpers';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { scrollElementToTop } from '../../lib/programmaticScroll';
import type { StreamTimelineUnit } from '../../lib/threadStream';
import type { Thread, ThreadPostItem } from '../../types/models';
import { ScrollAnchorBoundary } from './ScrollAnchorBoundary';
import { ThreadTimeline, type ThreadNavigation } from './ThreadTimeline';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeDomRect(top: number, height: number): DOMRect {
  return {
    x: 0,
    y: top,
    left: 0,
    top,
    right: 400,
    bottom: top + height,
    width: 400,
    height,
    toJSON: () => ({}),
  } as DOMRect;
}

function makePost(seq: number, inReplyTo: number | null = seq > 1 ? seq - 1 : null): ThreadPostItem {
  return {
    id: `post-${seq}`,
    type: 'post',
    seq,
    author: seq % 2 === 0 ? 'bob@desktop' : 'alice@laptop',
    inReplyTo,
    body: `Message body ${seq} for scroll anchoring regression test.`,
    createdAt: `2026-12-28T00:${String(seq % 60).padStart(2, '0')}:00Z`,
    mentions: [],
    attachments: [],
    triggeredRuns: [],
  };
}

function makeThread(id: string, count: number): Thread {
  const items: ThreadPostItem[] = [];
  for (let seq = 1; seq <= count; seq += 1) {
    items.push(makePost(seq, seq === 1 ? null : seq - 1));
  }
  return {
    ...INITIAL_THREADS[0]!,
    id,
    iid: 901,
    title: `Scroll test thread ${id}`,
    status: 'open',
    detailLoaded: true,
    items,
  };
}

function makeUnit(id: string, seq: number): StreamTimelineUnit {
  return {
    kind: 'post',
    key: `post:${id}`,
    entry: {
      post: { ...makePost(seq, seq === 1 ? null : seq - 1), id },
      index: seq - 1,
      runs: [],
      events: [],
      holds: [],
      extracted: { stackedQuotes: [], allQuotedSeqs: [], displayBody: '' },
      causalParentSeqs: [],
      causalChildSeqs: [],
      nonAdjacentChildSeqs: [],
      foldedPosts: [],
    },
    chainCount: 0,
    referenceRows: [],
    isAdjacentReply: false,
    isDirectSend: false,
    isDirectBeat: true,
    hasAdjacentReplyBelow: false,
    isFirstVisibleUnit: false,
    isSameSpeakerContinuation: false,
  };
}

function OpenChainTrigger({ seq }: { seq: number }) {
  const actions = useStudioActions();
  return (
    <button
      type="button"
      data-testid="test-open-chain"
      onClick={() => actions.setThreadFocusSeq(seq)}
    />
  );
}

function defineScrollGeometry(
  el: HTMLElement,
  state: { scrollHeight: number; clientHeight: number; scrollTop: number },
  onScrollTo?: (top: number) => void,
) {
  Object.defineProperty(el, 'scrollHeight', {
    configurable: true,
    get: () => state.scrollHeight,
  });
  Object.defineProperty(el, 'clientHeight', {
    configurable: true,
    get: () => state.clientHeight,
  });
  Object.defineProperty(el, 'scrollTop', {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      state.scrollTop = v;
    },
  });
  el.scrollTo = ((arg?: ScrollToOptions | number, y?: number) => {
    const next = typeof arg === 'number' ? (y ?? arg) : (arg?.top ?? state.scrollTop);
    state.scrollTop = next;
    onScrollTo?.(next);
  }) as typeof el.scrollTo;
}

describe('ScrollAnchorBoundary & ThreadTimeline scroll stability', () => {
  let host: HTMLDivElement;
  let root: Root | null;

  function mountOn(target: HTMLElement): Root {
    const next = createRoot(target);
    root = next;
    return next;
  }

  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    root = null;
  });

  afterEach(async () => {
    if (root) {
      const toUnmount = root;
      root = null;
      await act(async () => {
        toUnmount.unmount();
      });
    }
    host.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  function landingFixture(thread: Thread, backend?: Partial<StudioApi>, post?: number) {
    const inputs = createStudioInputs();
    const navigation = createRef<ThreadNavigation>();
    function Timeline({ current }: { current: Thread }) {
      const state = useStudio();
      const actions = useStudioActions();
      return (
        <StudioSubscriptions inputs={inputs} actions={{ ...actions, ...backend }} state={{
          ...state, backendConnected: !!backend, scrollTargetSeq: post ? { nonce: 1, seq: post } : null,
        }}>
          <ThreadTimeline thread={current} navigationRef={navigation} />
        </StudioSubscriptions>
      );
    }
    const geometry = { scrollHeight: 5000, clientHeight: 600, scrollTop: 0 };
    const scrollTo = vi.fn();
    host.className = 'gl-scroll';
    defineScrollGeometry(host, geometry, scrollTo);
    const activeRoot = mountOn(host);
    const render = (next: Thread, send = false) => act(async () => {
      if (send) navigation.current!.jumpLatest(21);
      activeRoot.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: 'alice@laptop', identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
            threads: [thread],
          }}>
            <Timeline current={next} />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    return { render, geometry, scrollTo, navigation };
  }

  it.each([
    { readUpToSeq: 0, firstUnreadSeq: 2, unreadCount: 10 },
    { readUpToSeq: 30, firstUnreadSeq: null, unreadCount: 0 },
  ])('lands at the tail once after detail loads with progress $readUpToSeq', async (progress) => {
    const thread = { ...makeThread('th-tail', 30), ...progress };
    const { render, geometry, scrollTo } = landingFixture(thread);
    await render({ ...thread, detailLoaded: false });
    expect(scrollTo).not.toHaveBeenCalled();
    await render(thread);
    expect(scrollTo).toHaveBeenCalledWith(geometry.scrollHeight);
    geometry.scrollTop = 150;
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    await render({ ...thread, items: [...thread.items, makePost(31)] });
    expect(scrollTo).toHaveBeenCalledTimes(1);
    expect(geometry.scrollTop).toBe(150);
  });

  it('keeps the reading turn mounted through a summary refresh and detail reload', async () => {
    const thread = makeThread('th-refresh', 30);
    const { render, geometry, scrollTo } = landingFixture(thread);
    await render(thread);
    geometry.scrollTop = 600;
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    const reading = () => host.querySelector('[data-post-seq="26"]');
    const turn = reading();
    expect(turn).not.toBeNull();
    scrollTo.mockClear();

    const summary = { ...thread, detailLoaded: false, items: [], currentSeq: 31 };
    const pending = mergeThreadSnapshot(thread, summary, 'alice@laptop', {
      viewer: 'alice@laptop', getThreadAccess: () => ({ canRead: true }),
    });
    await render(pending);
    expect(reading() === turn).toBe(true);
    await render(mergeThreadDetail(pending, {
      ...thread, currentSeq: 31, items: [...thread.items, makePost(31)],
    }));
    expect(reading() === turn).toBe(true);
    expect(scrollTo).not.toHaveBeenCalled();
    expect(geometry.scrollTop).toBe(600);
  });

  it('restores the live page before scrolling a previously detached thread to latest', async () => {
    const full = { ...makeThread('th-detached', 100), readUpToSeq: 100, firstUnreadSeq: null };
    const returnToLatest = vi.fn();
    const { render, scrollTo, geometry } = landingFixture(full, { returnToLatest });
    await render({ ...full, postHistory: { hasEarlier: false, endSeq: 35, includeFolded: false } });
    expect(returnToLatest).toHaveBeenCalledExactlyOnceWith(full.id);
    expect(scrollTo).not.toHaveBeenCalled();
    await render(full);
    expect(scrollTo).toHaveBeenCalledExactlyOnceWith(geometry.scrollHeight);
  });

  it('lets the composer restore the live tail from an older page before scrolling', async () => {
    const full = { ...makeThread('th-mobile-jump', 100), readUpToSeq: 100, firstUnreadSeq: null };
    const returnToLatest = vi.fn();
    const { render, geometry, scrollTo, navigation } = landingFixture(full, { returnToLatest });
    await render(full);
    expect(navigation.current?.hasNewer).toBe(false);
    geometry.scrollTop = 0;
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    scrollTo.mockClear();
    await render({ ...full, postHistory: { hasEarlier: false, endSeq: 35, includeFolded: false } });
    expect(navigation.current?.hasNewer).toBe(true);
    expect(returnToLatest).not.toHaveBeenCalled();
    await act(async () => { navigation.current!.jumpLatest(); });
    expect(returnToLatest).toHaveBeenCalledExactlyOnceWith(full.id);
    expect(scrollTo).not.toHaveBeenCalled();
    await render(full);
    expect(scrollTo).toHaveBeenCalledExactlyOnceWith(geometry.scrollHeight);
    expect(navigation.current?.hasNewer).toBe(false);
  });

  it('reveals a sent post beyond a frozen reply window without reloading', async () => {
    const full = { ...makeThread('th-send', 20), readUpToSeq: 20, firstUnreadSeq: null };
    const { render, geometry, navigation } = landingFixture(full);
    await render(full);
    geometry.scrollTop = 2000;
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    await render({ ...full, items: [...full.items, makePost(21)] });
    expect(navigation.current?.hasNewer).toBe(true);
    expect(host.textContent).not.toContain('Message body 21');
    const scroll = vi.spyOn(host, 'scrollTo');
    await act(async () => { navigation.current!.jumpLatest(); });
    expect(host.textContent).toContain('Message body 21');
    expect(scroll).toHaveBeenCalledWith({ top: geometry.scrollHeight, behavior: 'smooth' });
  });

  it.each([false, true])('keeps #22 visible during a send unless interrupted (wheel: %s)', async (interrupt) => {
    const full = { ...makeThread('th-live-send', 20), readUpToSeq: 20, firstUnreadSeq: null };
    const { render, geometry, navigation } = landingFixture(full);
    await render(full);
    geometry.scrollTop = 4400;
    geometry.scrollHeight = 5600;
    const scroll = vi.spyOn(host, 'scrollTo').mockImplementation(() => {});
    const sent = { ...full, items: [...full.items, makePost(21)] };
    await act(async () => { navigation.current!.jumpLatest(21); });
    expect(scroll).not.toHaveBeenCalled();
    await render(sent);
    expect(scroll).toHaveBeenCalledExactlyOnceWith({ top: 5600, behavior: 'smooth' });
    geometry.scrollTop = 4600; // 400px from the bottom, outside the 120px threshold.
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    if (interrupt) {
      await act(async () => {
        host.dispatchEvent(new Event('wheel'));
        geometry.scrollTop = 4500;
        host.dispatchEvent(new Event('scroll'));
      });
    }
    geometry.scrollHeight = 5800;
    await render({ ...sent, items: [...sent.items, makePost(22)] });
    if (!interrupt) {
      expect(scroll).toHaveBeenLastCalledWith({ top: 5800, behavior: 'smooth' });
      geometry.scrollTop = 5200;
      await act(async () => { host.dispatchEvent(new Event('scroll')); });
    } else {
      expect(scroll).toHaveBeenCalledTimes(1);
    }
    expect(navigation.current?.hasNewer).toBe(interrupt);
    expect(!!host.querySelector('[data-post-seq="22"]')).toBe(!interrupt);
  });

  it('anchors a surviving turn across a send even when the total height stays constant', async () => {
    const full = { ...makeThread('th-anchor', 20), readUpToSeq: 20, firstUnreadSeq: null };
    const { render, geometry } = landingFixture(full);
    await render(full);
    geometry.scrollTop = 4400;
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
      if (this === host) return makeDomRect(0, 600);
      if (this.dataset.postSeq === '20') return makeDomRect(host.querySelector('[data-post-seq="21"]') ? 210 : 380, 80);
      return makeDomRect(-500, 20);
    });
    const scroll = vi.spyOn(host, 'scrollTo').mockImplementation(() => {});
    await render({ ...full, items: [...full.items, makePost(21)] }, true);
    expect(geometry.scrollTop).toBe(4230);
    expect(scroll).toHaveBeenCalledExactlyOnceWith({ top: 5000, behavior: 'smooth' });
  });

  it('respects reduced motion on send', async () => {
    const full = { ...makeThread('th-reduced', 20), readUpToSeq: 20, firstUnreadSeq: null };
    const { render } = landingFixture(full);
    await render(full);
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    try {
      const scroll = vi.spyOn(host, 'scrollTo');
      await render({ ...full, items: [...full.items, makePost(21)] }, true);
      expect(scroll).toHaveBeenCalledExactlyOnceWith({ top: 5000, behavior: 'instant' });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('reveals the first unread outside the default eight replies with context', async () => {
    const thread = { ...makeThread('th-unread', 40), readUpToSeq: 7, firstUnreadSeq: 10, unreadCount: 16 };
    const { render, scrollTo } = landingFixture(thread);
    vi.spyOn(HTMLElement.prototype, 'offsetTop', 'get').mockImplementation(function (this: HTMLElement) {
      return this.dataset.postSeq === '10' ? 1200 : 0;
    });
    await render(thread);
    expect(host.querySelector('[data-post-seq="10"]')).not.toBeNull();
    expect(scrollTo).toHaveBeenCalledExactlyOnceWith(1104);
  });

  it('keeps the replies after the first cached unread post visible at a page boundary', async () => {
    const full = makeThread('th-boundary', 100);
    const thread = { ...full, items: full.items.slice(-50), readUpToSeq: 50, firstUnreadSeq: 51, unreadCount: 50 };
    const { render, scrollTo } = landingFixture(thread);
    await render(thread);
    expect(host.querySelector('[data-post-seq="51"]')).not.toBeNull();
    expect(host.querySelector('[data-post-seq="52"]')).not.toBeNull();
    expect(scrollTo).toHaveBeenCalledTimes(1);
  });

  it('fetches the global unread page and waits for the store to publish it', async () => {
    const full = makeThread('th-paged', 200);
    const tail = { ...full, items: full.items.slice(-50), readUpToSeq: 65, firstUnreadSeq: 70 };
    const loadThreadPage = vi.fn().mockResolvedValue({ loaded: 50 });
    const { render, scrollTo } = landingFixture(tail, { loadThreadPage });
    await render(tail);
    expect(loadThreadPage).toHaveBeenCalledExactlyOnceWith(tail.id, 'replace', false, 70, true);
    expect(scrollTo).not.toHaveBeenCalled();
    await render({ ...tail, items: [...full.items.slice(45, 95), ...tail.items],
      postHistory: { hasEarlier: true, endSeq: 95, includeFolded: false } });
    expect(host.querySelector('[data-post-seq="70"]')).not.toBeNull();
    expect(host.querySelector('[data-post-seq="71"]')).not.toBeNull();
    expect(scrollTo).toHaveBeenCalledTimes(1);
  });

  it('cancels a pending unread replacement when the reader starts scrolling', async () => {
    const full = makeThread('th-cancel', 200);
    const tail = { ...full, items: full.items.slice(-50), readUpToSeq: 65, firstUnreadSeq: 70 };
    let finish!: (value: { loaded: number }) => void;
    const page = new Promise<{ loaded: number }>((resolve) => { finish = resolve; });
    const returnToLatest = vi.fn();
    const { render, scrollTo } = landingFixture(tail, { loadThreadPage: () => page, returnToLatest });
    await render(tail);
    await act(async () => { host.dispatchEvent(new Event('wheel')); });
    expect(returnToLatest).toHaveBeenCalledExactlyOnceWith(tail.id);
    await act(async () => { finish({ loaded: 50 }); });
    expect(scrollTo).not.toHaveBeenCalled();
  });

  it('gives a direct post link precedence over the first unread', async () => {
    const thread = { ...makeThread('th-link', 70), readUpToSeq: 5, firstUnreadSeq: 6 };
    const { render, scrollTo } = landingFixture(thread, undefined, 42);
    await render(thread);
    expect(host.querySelector('[data-post-seq="42"]')).not.toBeNull();
    expect(host.querySelector('[data-post-seq="6"]')).toBeNull();
    expect(scrollTo).toHaveBeenCalledTimes(1);
  });

  it('respects manual scrolling while waiting for detail', async () => {
    const thread = makeThread('th-manual', 12);
    const { render, scrollTo, geometry } = landingFixture(thread);
    await render({ ...thread, detailLoaded: false });
    await act(async () => { host.dispatchEvent(new Event('wheel')); });
    geometry.scrollTop = 440;
    await render(thread);
    expect(scrollTo).not.toHaveBeenCalled();
    expect(geometry.scrollTop).toBe(440);
  });

  it('clears the summary badge only after viewing the live tail in a focused tab', async () => {
    vi.useFakeTimers();
    const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    const thread = { ...makeThread('th-read', 10), readUpToSeq: 7, firstUnreadSeq: 8, unreadCount: 3, currentSeq: 10 };
    const geometry = { scrollHeight: 2000, clientHeight: 600, scrollTop: 0 };
    host.className = 'gl-scroll';
    defineScrollGeometry(host, geometry);
    function ConnectedTimeline() {
      const current = useStudioSelector((s) => s.threads[0]!);
      const count = useStudioSelector((s) => s.getUnreadCountForThread(current));
      return <><output>{count}</output><ThreadTimeline thread={current} /></>;
    }
    const activeRoot = mountOn(host);
    await act(async () => {
      activeRoot.render(
        <I18nProvider><StudioDomProvider>
          <StudioProvider initialBootstrap={{
            viewer: 'alice@laptop', identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
            threads: [thread], executionHolds: INITIAL_EXECUTION_HOLDS,
          }}>
            <ConnectedTimeline />
          </StudioProvider>
        </StudioDomProvider></I18nProvider>,
      );
    });
    const badge = () => host.querySelector('output')?.textContent;
    const settle = async () => { await act(async () => { vi.advanceTimersByTime(500); }); };
    await settle();
    expect(badge()).toBe('3');
    focus.mockReturnValue(false);
    geometry.scrollTop = 1400;
    await act(async () => { host.dispatchEvent(new Event('scroll')); });
    await settle();
    expect(badge()).toBe('3');
    focus.mockReturnValue(true);
    await act(async () => { window.dispatchEvent(new Event('focus')); });
    await settle();
    expect(badge()).toBe('0');
  });

  it('renders bounded turns directly without lazy placeholders and leaves scrollTop untouched on endSeq freeze', async () => {
    const thread = makeThread('th-direct-1', 30);
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 4000, clientHeight: 600, scrollTop: 3400 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const mountHost = document.createElement('div');
    scroller.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <I18nProvider>
          <StudioDomProvider>
            <StudioProvider
              initialBootstrap={{
                viewer: 'alice@laptop',
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: INITIAL_EXECUTION_HOLDS,
              }}
            >
              <ThreadTimeline thread={thread} />
            </StudioProvider>
          </StudioDomProvider>
        </I18nProvider>,
      );
    });

    // Root + latest 8 tail turns render directly with zero pseudo-virtualizer placeholders.
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(9);
    expect(mountHost.querySelectorAll('.dl-turn-lazy-placeholder').length).toBe(0);
    expect(mountHost.querySelectorAll('[data-lazy-turn-key]').length).toBe(0);

    // Scrolling past the 120px nearBottom threshold freezes replyWindow.endSeq without touching scrollTop.
    scrollState.scrollTop = 2800;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
    });
    expect(scrollState.scrollTop).toBe(2800);
  });

  it('does not adjust scrollTop when units change without incrementing anchorNonce', async () => {
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2400, clientHeight: 600, scrollTop: 50 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const turnMap = new Map<number, HTMLElement>();
    const makeTurn = (seq: number, top: number, height = 200) => {
      const el = document.createElement('article');
      el.dataset.postSeq = String(seq);
      el.getBoundingClientRect = () => makeDomRect(top - scrollState.scrollTop, height);
      scroller.appendChild(el);
      turnMap.set(seq, el);
    };
    makeTurn(1, 0, 180);
    makeTurn(2, 200, 200);
    makeTurn(3, 420, 200);

    const prevUnits = [makeUnit('post-1', 1), makeUnit('post-2', 2)];
    const nextUnits = [makeUnit('post-1', 1), makeUnit('post-3', 3)];
    const onScrollAdjusted = vi.fn();

    const mountHost = document.createElement('div');
    host.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={0}
          units={prevUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div />
        </ScrollAnchorBoundary>,
      );
    });

    // Simulate a live tail append sliding the window while user reads post #1.
    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={0}
          units={nextUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div />
        </ScrollAnchorBoundary>,
      );
    });

    expect(scrollState.scrollTop).toBe(50);
    expect(onScrollAdjusted).not.toHaveBeenCalled();
  });

  it('anchors on the first surviving non-root turn when explicitly prepending earlier turns at scrollTop === 0', async () => {
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2400, clientHeight: 600, scrollTop: 0 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    let insertedHeight = 0;
    const turnMap = new Map<number, HTMLElement>();
    const makeTurn = (seq: number, getTop: () => number, height = 200) => {
      const el = document.createElement('article');
      el.dataset.postSeq = String(seq);
      el.getBoundingClientRect = () => makeDomRect(getTop() - scrollState.scrollTop, height);
      scroller.appendChild(el);
      turnMap.set(seq, el);
    };
    makeTurn(1, () => 0, 150);
    makeTurn(20, () => 180 + insertedHeight, 200);

    const prevUnits = [makeUnit('post-1', 1), makeUnit('post-20', 20)];
    const nextUnits = [makeUnit('post-1', 1), makeUnit('post-10', 10), makeUnit('post-20', 20)];
    const onScrollAdjusted = vi.fn();

    const mountHost = document.createElement('div');
    host.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={0}
          units={prevUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div />
        </ScrollAnchorBoundary>,
      );
    });

    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={1}
          units={nextUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div
            ref={() => {
              makeTurn(10, () => 180, 320);
              insertedHeight = 320;
            }}
          />
        </ScrollAnchorBoundary>,
      );
    });

    expect(scrollState.scrollTop).toBe(320);
    expect(onScrollAdjusted).toHaveBeenCalledWith(320);
  });

  it('preserves mid-scroll reading position when earlier turns insert above the visible turn', async () => {
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 3000, clientHeight: 600, scrollTop: 600 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    let insertedHeight = 0;
    const turnMap = new Map<number, HTMLElement>();
    const makeTurn = (seq: number, getTop: () => number, height = 300) => {
      const el = document.createElement('article');
      el.dataset.postSeq = String(seq);
      el.getBoundingClientRect = () => makeDomRect(getTop() - scrollState.scrollTop, height);
      scroller.appendChild(el);
      turnMap.set(seq, el);
    };
    makeTurn(1, () => 0, 200);
    makeTurn(20, () => 620 + insertedHeight, 300);

    const prevUnits = [makeUnit('post-1', 1), makeUnit('post-20', 20)];
    const nextUnits = [makeUnit('post-1', 1), makeUnit('post-10', 10), makeUnit('post-20', 20)];
    const onScrollAdjusted = vi.fn();

    const mountHost = document.createElement('div');
    host.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={0}
          units={prevUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div />
        </ScrollAnchorBoundary>,
      );
    });

    await act(async () => {
      activeRoot.render(
        <ScrollAnchorBoundary
          anchorNonce={1}
          units={nextUnits}
          active
          getScroller={() => scroller}
          getTurnElements={() => turnMap}
          onScrollAdjusted={onScrollAdjusted}
        >
          <div
            ref={() => {
              makeTurn(10, () => 220, 320);
              insertedHeight = 320;
            }}
          />
        </ScrollAnchorBoundary>,
      );
    });

    expect(scrollState.scrollTop).toBe(920);
    expect(onScrollAdjusted).toHaveBeenCalledWith(920);
  });

  it('ignores iOS rubber-band overscroll (< 0 and > maxScrollTop) when detecting moveWindow direction', async () => {
    vi.useFakeTimers();
    const thread = makeThread('th-scroll-4', 30);
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2000, clientHeight: 600, scrollTop: 0 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const mountHost = document.createElement('div');
    scroller.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <I18nProvider>
          <StudioDomProvider>
            <StudioProvider
              initialBootstrap={{
                viewer: 'alice@laptop',
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: INITIAL_EXECUTION_HOLDS,
              }}
            >
              <ThreadTimeline thread={thread} />
            </StudioProvider>
          </StudioDomProvider>
        </I18nProvider>,
      );
    });

    const earlierBtn = mountHost.querySelector('[data-testid="show-earlier"]') as HTMLElement | null;
    expect(earlierBtn).toBeDefined();
    const earlierWrapper = earlierBtn!.closest('.dl-collapsed-break') as HTMLElement;
    earlierWrapper.getBoundingClientRect = () => makeDomRect(10, 40);

    const initialPosts = mountHost.querySelectorAll('[data-post-seq]').length;

    // Start at the upper bound after the initial jump to latest, away from the paging trigger.
    earlierWrapper.getBoundingClientRect = () => makeDomRect(-500, 40);
    scrollState.scrollTop = 0;
    await act(async () => { scroller.dispatchEvent(new Event('scroll')); });
    earlierWrapper.getBoundingClientRect = () => makeDomRect(10, 40);
    scrollState.scrollTop = -45;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);

    scrollState.scrollTop = 1400;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
    });
    scrollState.scrollTop = 1460;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    scrollState.scrollTop = 1400;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);
  });

  it('keeps the user scroll position in reply chain when a new reply arrives', async () => {
    const baseThread = makeThread('th-chain-5', 4);
    const updatedThread: Thread = {
      ...baseThread,
      items: [...baseThread.items, makePost(5, 4)],
    };

    const scrollToCalls: number[] = [];
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2000, clientHeight: 600, scrollTop: 0 };
    defineScrollGeometry(scroller, scrollState, (top) => scrollToCalls.push(top));
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const mountHost = document.createElement('div');
    scroller.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    const renderChain = (thread: Thread) => (
      <I18nProvider>
        <StudioDomProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
              executionHolds: INITIAL_EXECUTION_HOLDS,
            }}
          >
            <OpenChainTrigger seq={2} />
            <ThreadTimeline thread={thread} />
          </StudioProvider>
        </StudioDomProvider>
      </I18nProvider>
    );

    await act(async () => {
      activeRoot.render(renderChain(baseThread));
    });
    await act(async () => {
      (mountHost.querySelector('[data-testid="test-open-chain"]') as HTMLButtonElement).click();
    });
    expect(mountHost.querySelector('.is-central-chain')).not.toBeNull();
    expect(mountHost.querySelectorAll('.is-central-chain [data-post-seq]').length).toBe(4);
    const initialScrollCalls = scrollToCalls.length;
    expect(initialScrollCalls).toBe(2); // Initial tail landing, then the chain focus.

    scrollState.scrollTop = 360;

    await act(async () => {
      activeRoot.render(renderChain(updatedThread));
    });
    expect(mountHost.querySelectorAll('.is-central-chain [data-post-seq]').length).toBe(5);
    expect(scrollToCalls.length).toBe(initialScrollCalls);
    expect(scrollState.scrollTop).toBe(360);
  });

  it('does not trigger earlier history pagination across multi-frame smooth scroll-to-top (1400 -> 500 -> 40 -> 2 -> 0), and still paginates after user interruption', async () => {
    vi.useFakeTimers();
    const thread = makeThread('th-scroll-top-frames', 30);
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const mountHost = document.createElement('div');
    scroller.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    await act(async () => {
      activeRoot.render(
        <I18nProvider>
          <StudioDomProvider>
            <StudioProvider
              initialBootstrap={{
                viewer: 'alice@laptop',
                identities: INITIAL_IDENTITIES,
                projects: INITIAL_PROJECTS,
                threads: [thread],
                executionHolds: INITIAL_EXECUTION_HOLDS,
              }}
            >
              <ThreadTimeline thread={thread} />
            </StudioProvider>
          </StudioDomProvider>
        </I18nProvider>,
      );
    });

    const earlierBtn = mountHost.querySelector('[data-testid="show-earlier"]') as HTMLElement | null;
    expect(earlierBtn).not.toBeNull();
    const earlierWrapper = earlierBtn!.closest('.dl-collapsed-break') as HTMLElement;
    earlierWrapper.getBoundingClientRect = () => makeDomRect(10, 40);

    const initialPosts = mountHost.querySelectorAll('[data-post-seq]').length;
    expect(initialPosts).toBe(9);

    // Override scrollTo to simulate an async browser smooth scroll animation that does not jump synchronously.
    const smoothScrollTo = vi.fn();
    scroller.scrollTo = smoothScrollTo as unknown as typeof scroller.scrollTo;
    scrollState.scrollTop = 1400;

    await act(async () => {
      scrollElementToTop(scroller);
    });
    expect(smoothScrollTo).toHaveBeenCalledWith({ top: 0, behavior: 'smooth' });

    // Simulate multi-frame smooth scroll including near-target deceleration (2 -> 0).
    for (const frameTop of [500, 40, 2, 0]) {
      scrollState.scrollTop = frameTop;
      await act(async () => {
        scroller.dispatchEvent(new Event('scroll'));
        vi.advanceTimersByTime(150);
      });
    }
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);

    // Start another smooth scroll from 1400 -> 0, interrupt mid-way with user input,
    // and verify manual upward scroll into the earlier fold still paginates normally.
    scrollState.scrollTop = 1400;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    await act(async () => {
      scrollElementToTop(scroller);
    });
    scrollState.scrollTop = 500;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
    });
    await act(async () => {
      scroller.dispatchEvent(new Event('wheel'));
    });
    scrollState.scrollTop = 40;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBeGreaterThan(initialPosts);
  });

  it('preserves smooth scroll-to-top tracking when a new post arrives mid-scroll (1400 -> 500 -> new post -> 40 -> 2 -> 0) and still paginates after user interruption', async () => {
    vi.useFakeTimers();
    const baseThread = makeThread('th-scroll-top-live', 30);
    const scroller = document.createElement('div');
    scroller.className = 'gl-scroll';
    const scrollState = { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 };
    defineScrollGeometry(scroller, scrollState);
    scroller.getBoundingClientRect = () => makeDomRect(0, 600);
    host.appendChild(scroller);

    const mountHost = document.createElement('div');
    scroller.appendChild(mountHost);
    const activeRoot = mountOn(mountHost);

    const renderTimeline = (thread: Thread) => (
      <I18nProvider>
        <StudioDomProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
              executionHolds: INITIAL_EXECUTION_HOLDS,
            }}
          >
            <ThreadTimeline thread={thread} />
          </StudioProvider>
        </StudioDomProvider>
      </I18nProvider>
    );

    await act(async () => {
      activeRoot.render(renderTimeline(baseThread));
    });

    const pinEarlierInViewport = () => {
      const earlierBtn = mountHost.querySelector('[data-testid="show-earlier"]') as HTMLElement | null;
      expect(earlierBtn).not.toBeNull();
      const earlierWrapper = earlierBtn!.closest('.dl-collapsed-break') as HTMLElement;
      earlierWrapper.getBoundingClientRect = () => makeDomRect(10, 40);
    };
    pinEarlierInViewport();

    const initialPosts = mountHost.querySelectorAll('[data-post-seq]').length;
    expect(initialPosts).toBe(9);

    const smoothScrollTo = vi.fn();
    scroller.scrollTo = smoothScrollTo as unknown as typeof scroller.scrollTo;
    scrollState.scrollTop = 1400;

    await act(async () => {
      scrollElementToTop(scroller);
    });
    expect(smoothScrollTo).toHaveBeenCalledWith({ top: 0, behavior: 'smooth' });

    // First frame arrives at 500px.
    scrollState.scrollTop = 500;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);

    // A live post (#31) arrives mid-scroll, re-rendering ThreadTimeline and re-running its scroll effect.
    const threadWith31: Thread = {
      ...baseThread,
      items: [...baseThread.items, makePost(31)],
    };
    await act(async () => {
      activeRoot.render(renderTimeline(threadWith31));
    });
    pinEarlierInViewport();
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);

    // Remaining smooth scroll frames (40 -> 2 -> 0) must still not trigger earlier pagination.
    for (const frameTop of [40, 2, 0]) {
      scrollState.scrollTop = frameTop;
      await act(async () => {
        scroller.dispatchEvent(new Event('scroll'));
        vi.advanceTimersByTime(150);
      });
    }
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBe(initialPosts);

    // Interrupting mid-scroll after another live update still allows manual earlier pagination.
    scrollState.scrollTop = 1400;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    await act(async () => {
      scrollElementToTop(scroller);
    });
    scrollState.scrollTop = 500;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
    });
    const threadWith32: Thread = {
      ...threadWith31,
      items: [...threadWith31.items, makePost(32)],
    };
    await act(async () => {
      activeRoot.render(renderTimeline(threadWith32));
    });
    pinEarlierInViewport();
    await act(async () => {
      scroller.dispatchEvent(new Event('wheel'));
    });
    scrollState.scrollTop = 40;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
      vi.advanceTimersByTime(150);
    });
    expect(mountHost.querySelectorAll('[data-post-seq]').length).toBeGreaterThan(initialPosts);
  });
});
