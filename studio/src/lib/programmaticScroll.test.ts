// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createProgrammaticScrollTracker,
  runProgrammaticScroll,
  scrollElementToTop,
} from './programmaticScroll';

function makeScroller(initialTop: number, scrollHeight = 2000, clientHeight = 600) {
  const el = document.createElement('div');
  const state = { scrollTop: initialTop, scrollHeight, clientHeight };
  Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => state.scrollHeight });
  Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => state.clientHeight });
  Object.defineProperty(el, 'scrollTop', {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      state.scrollTop = v;
    },
  });
  const scrollTo = vi.fn();
  el.scrollTo = scrollTo as unknown as typeof el.scrollTo;
  return { el, state, scrollTo };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('createProgrammaticScrollTracker', () => {
  it('consumes every smooth scroll frame through exact arrival (1400 -> 500 -> 40 -> 2 -> 0) and then resumes manual tracking', () => {
    const { el, state } = makeScroller(1400);
    const onProgrammatic = vi.fn();
    const tracker = createProgrammaticScrollTracker(el, { onProgrammatic });

    try {
      scrollElementToTop(el);
      expect(onProgrammatic).toHaveBeenCalledTimes(1);

      for (const frameTop of [500, 40, 2, 0]) {
        state.scrollTop = frameTop;
        expect(tracker.consumeScroll(frameTop)).toBe(true);
      }

      // Subsequent manual scroll is no longer treated as programmatic.
      state.scrollTop = 120;
      expect(tracker.consumeScroll(120)).toBe(false);
    } finally {
      tracker.dispose();
    }
  });

  it('yields immediately when the user interrupts a smooth scroll or reverses direction', () => {
    const { el, state } = makeScroller(1400);
    const onCancel = vi.fn();
    const tracker = createProgrammaticScrollTracker(el, { onCancel });

    try {
      scrollElementToTop(el);
      state.scrollTop = 500;
      expect(tracker.consumeScroll(500)).toBe(true);

      // User wheel cancels smooth tracking immediately.
      el.dispatchEvent(new Event('wheel'));
      expect(onCancel).toHaveBeenCalledWith(500);

      state.scrollTop = 40;
      expect(tracker.consumeScroll(40)).toBe(false);

      // Direction reversal without a cancel event also yields immediately.
      state.scrollTop = 1000;
      runProgrammaticScroll(el, () => {}, { smooth: true, targetTop: 0 });
      state.scrollTop = 600;
      expect(tracker.consumeScroll(600)).toBe(true);
      state.scrollTop = 650;
      expect(tracker.consumeScroll(650)).toBe(false);

      // Overshooting past the target yields immediately.
      state.scrollTop = 100;
      runProgrammaticScroll(el, () => {}, { smooth: true, targetTop: 500 });
      state.scrollTop = 499;
      expect(tracker.consumeScroll(499)).toBe(true);
      state.scrollTop = 600;
      expect(tracker.consumeScroll(600)).toBe(false);
    } finally {
      tracker.dispose();
    }
  });

  it('preserves in-flight smooth scroll tracking across tracker disposal/recreation and shares same-event decisions across concurrent subscribers', () => {
    const { el, state } = makeScroller(1400);
    const first = createProgrammaticScrollTracker(el);
    const peer = createProgrammaticScrollTracker(el);

    try {
      scrollElementToTop(el);

      state.scrollTop = 500;
      const ev500 = new Event('scroll');
      expect(first.consumeScroll(500, ev500)).toBe(true);
      expect(peer.consumeScroll(500, ev500)).toBe(true);

      // Simulate an effect cleanup & re-subscription (e.g. live post arriving mid-scroll).
      first.dispose();
      const recreated = createProgrammaticScrollTracker(el);
      try {
        for (const frameTop of [40, 2, 0]) {
          state.scrollTop = frameTop;
          const ev = new Event('scroll');
          expect(recreated.consumeScroll(frameTop, ev)).toBe(true);
          expect(peer.consumeScroll(frameTop, ev)).toBe(true);
        }

        // Next scroll event after exact arrival is manual for both subscribers.
        state.scrollTop = 120;
        const manualEv = new Event('scroll');
        expect(recreated.consumeScroll(120, manualEv)).toBe(false);
        expect(peer.consumeScroll(120, manualEv)).toBe(false);
      } finally {
        recreated.dispose();
      }
    } finally {
      peer.dispose();
    }
  });

  it('respects prefers-reduced-motion: reduce in scrollElementToTop', () => {
    const { el, scrollTo } = makeScroller(1200);
    const prevMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockReturnValue({ matches: true }) as unknown as typeof window.matchMedia;
    try {
      scrollElementToTop(el);
      expect(scrollTo).toHaveBeenCalledWith({ top: 0, behavior: 'auto' });
    } finally {
      window.matchMedia = prevMatchMedia;
    }
  });
});
