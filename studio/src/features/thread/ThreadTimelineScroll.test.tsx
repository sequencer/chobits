// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  INITIAL_EXECUTION_HOLDS,
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioDomProvider } from '../../api/studioDomContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import type { StreamTimelineUnit } from '../../lib/threadStream';
import type { Thread, ThreadPostItem } from '../../types/models';
import { ScrollAnchorBoundary } from './ScrollAnchorBoundary';
import { ThreadTimeline } from './ThreadTimeline';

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

  it('clears the summary badge only after viewing the live tail in a focused tab', async () => {
    vi.useFakeTimers();
    const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    const thread = { ...makeThread('th-read', 10), unreadCount: 3, currentSeq: 10 };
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
    expect(initialScrollCalls).toBe(1);

    scrollState.scrollTop = 360;

    await act(async () => {
      activeRoot.render(renderChain(updatedThread));
    });
    expect(mountHost.querySelectorAll('.is-central-chain [data-post-seq]').length).toBe(5);
    expect(scrollToCalls.length).toBe(initialScrollCalls);
    expect(scrollState.scrollTop).toBe(360);
  });
});
