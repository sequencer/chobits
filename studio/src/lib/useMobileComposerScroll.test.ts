import { describe, expect, it } from 'vitest';
import {
  computeCollapseScrollThreshold,
  createMobileComposerScrollState,
  FALLBACK_COLLAPSE_SCROLL_PX,
  GESTURE_IDLE_RESET_MS,
  MAX_COLLAPSE_SCROLL_PX,
  MIN_COLLAPSE_SCROLL_PX,
  stepMobileComposerScroll,
} from './useMobileComposerScroll';

describe('useMobileComposerScroll helpers', () => {
  it('computes bounded collapse thresholds across phone, tablet, and fallback heights', () => {
    expect(computeCollapseScrollThreshold(0)).toBe(FALLBACK_COLLAPSE_SCROLL_PX);
    expect(computeCollapseScrollThreshold(Number.NaN)).toBe(FALLBACK_COLLAPSE_SCROLL_PX);
    expect(computeCollapseScrollThreshold(420)).toBe(MIN_COLLAPSE_SCROLL_PX);
    expect(computeCollapseScrollThreshold(700)).toBe(196);
    expect(computeCollapseScrollThreshold(1200)).toBe(MAX_COLLAPSE_SCROLL_PX);
  });

  it('triggers collapse on large continuous scroll up or down, but not on small nudges', () => {
    const clientHeight = 700; // threshold = 196px
    const scrollHeight = 2600;

    // Anchor at bottom
    let state = createMobileComposerScrollState();
    let res = stepMobileComposerScroll(state, { scrollTop: 1900, scrollHeight, clientHeight, timestamp: 100 });
    expect(res.shouldCollapse).toBe(false);
    state = res.nextState;

    // Small upward scroll (100px < 196px) -> stays expanded
    res = stepMobileComposerScroll(state, { scrollTop: 1800, scrollHeight, clientHeight, timestamp: 132 });
    expect(res.shouldCollapse).toBe(false);
    state = res.nextState;

    // Continued upward scroll (+110px -> net 210px >= 196px) -> collapses
    res = stepMobileComposerScroll(state, { scrollTop: 1690, scrollHeight, clientHeight, timestamp: 164 });
    expect(res.shouldCollapse).toBe(true);
    state = res.nextState;

    // Large continuous downward scroll -> also collapses
    res = stepMobileComposerScroll(state, { scrollTop: 1800, scrollHeight, clientHeight, timestamp: 200 });
    expect(res.shouldCollapse).toBe(false);
    state = res.nextState;
    res = stepMobileComposerScroll(state, { scrollTop: 1900, scrollHeight, clientHeight, timestamp: 232 });
    expect(res.shouldCollapse).toBe(true);
  });

  it('never accumulates sub-tolerance back-and-forth jitter (e.g. 1000 <-> 1005 every 16ms)', () => {
    const clientHeight = 700; // threshold = 196px
    const scrollHeight = 2600;
    let state = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 1000,
      scrollHeight,
      clientHeight,
      timestamp: 0,
    }).nextState;

    for (let step = 1; step <= 200; step += 1) {
      const target = step % 2 === 1 ? 1005 : 1000;
      const res = stepMobileComposerScroll(state, {
        scrollTop: target,
        scrollHeight,
        clientHeight,
        timestamp: step * 16,
      });
      expect(res.shouldCollapse).toBe(false);
      state = res.nextState;
    }

    // Larger back-and-forth oscillation (+/- 90px) also never collapses
    let t = 4000;
    for (let i = 0; i < 8; i += 1) {
      t += 32;
      const target = i % 2 === 0 ? 910 : 1000;
      const res = stepMobileComposerScroll(state, {
        scrollTop: target,
        scrollHeight,
        clientHeight,
        timestamp: t,
      });
      expect(res.shouldCollapse).toBe(false);
      state = res.nextState;
    }
  });

  it('detects reversal from cumulative small reverse steps relative to gesture extremum', () => {
    const clientHeight = 700; // threshold = 196px
    const scrollHeight = 2600;

    // Initial downward move from 1000 -> 1050 (extremum = 1050)
    let state = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 1000,
      scrollHeight,
      clientHeight,
      timestamp: 0,
    }).nextState;
    let res = stepMobileComposerScroll(state, {
      scrollTop: 1050,
      scrollHeight,
      clientHeight,
      timestamp: 16,
    });
    expect(res.shouldCollapse).toBe(false);
    state = res.nextState;

    // Reversing in 3px steps: cumulative pullback crosses 8px at 1041, flips direction to -1
    // anchored at extremum 1050, and collapses only once 1050 - pos >= 196 (pos <= 854).
    let timestamp = 16;
    let pos = 1050;
    let collapsedAt: number | null = null;
    while (pos > 800) {
      timestamp += 16;
      pos -= 3;
      res = stepMobileComposerScroll(state, {
        scrollTop: pos,
        scrollHeight,
        clientHeight,
        timestamp,
      });
      state = res.nextState;
      if (res.shouldCollapse) {
        collapsedAt = pos;
        break;
      }
    }
    expect(collapsedAt).toBe(852); // 1050 - 852 = 198 >= 196; previous step 855 had 195 < 196

    // Symmetric case: initial upward move 1000 -> 950, then +3px reverse steps
    state = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 1000,
      scrollHeight,
      clientHeight,
      timestamp: 5000,
    }).nextState;
    state = stepMobileComposerScroll(state, {
      scrollTop: 950,
      scrollHeight,
      clientHeight,
      timestamp: 5016,
    }).nextState;

    timestamp = 5016;
    pos = 950;
    collapsedAt = null;
    while (pos < 1200) {
      timestamp += 16;
      pos += 3;
      res = stepMobileComposerScroll(state, {
        scrollTop: pos,
        scrollHeight,
        clientHeight,
        timestamp,
      });
      state = res.nextState;
      if (res.shouldCollapse) {
        collapsedAt = pos;
        break;
      }
    }
    expect(collapsedAt).toBe(1148); // 1148 - 950 = 198 >= 196; previous step 1145 had 195 < 196
  });

  it('resets gesture anchor after idle pauses and ignores overscroll, short threads, and height mutations', () => {
    const clientHeight = 700; // threshold = 196px
    const scrollHeight = 2600;
    let state = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 1000,
      scrollHeight,
      clientHeight,
      timestamp: 0,
    }).nextState;

    // Slow reading: 100px steps separated by > GESTURE_IDLE_RESET_MS should not collapse
    let t = 0;
    let pos = 1000;
    for (let i = 0; i < 4; i += 1) {
      t += GESTURE_IDLE_RESET_MS + 100;
      pos -= 100;
      const res = stepMobileComposerScroll(state, {
        scrollTop: pos,
        scrollHeight,
        clientHeight,
        timestamp: t,
      });
      expect(res.shouldCollapse).toBe(false);
      state = res.nextState;
    }

    // Short thread with maxScrollTop < threshold never collapses
    let shortState = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 0,
      scrollHeight: 820,
      clientHeight,
      timestamp: 0,
    }).nextState;
    let res = stepMobileComposerScroll(shortState, {
      scrollTop: 120,
      scrollHeight: 820,
      clientHeight,
      timestamp: 40,
    });
    expect(res.shouldCollapse).toBe(false);

    // Overscroll < 0 is clamped and ignored
    shortState = stepMobileComposerScroll(createMobileComposerScrollState(), {
      scrollTop: 0,
      scrollHeight: 2000,
      clientHeight,
      timestamp: 100,
    }).nextState;
    res = stepMobileComposerScroll(shortState, {
      scrollTop: -240,
      scrollHeight: 2000,
      clientHeight,
      timestamp: 120,
    });
    expect(res.shouldCollapse).toBe(false);

    // scrollHeight mutation (e.g. prepending earlier messages or composer resize) re-anchors without collapsing
    res = stepMobileComposerScroll(res.nextState, {
      scrollTop: 600,
      scrollHeight: 2600,
      clientHeight,
      timestamp: 140,
    });
    expect(res.shouldCollapse).toBe(false);
  });
});
