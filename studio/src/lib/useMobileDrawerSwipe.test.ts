import { describe, expect, it } from 'vitest';
import { evaluateDrawerSwipe } from './useMobileDrawerSwipe';

describe('evaluateDrawerSwipe', () => {
  it('clamps wrong-direction drags to 0 without dismissing', () => {
    expect(
      evaluateDrawerSwipe({ side: 'left', dx: 80, dy: 0, width: 320, velocityPxPerMs: 0.8 }),
    ).toEqual({ offsetPx: 0, progress: 0, shouldDismiss: false });

    expect(
      evaluateDrawerSwipe({ side: 'right', dx: -80, dy: 0, width: 320, velocityPxPerMs: -0.8 }),
    ).toEqual({ offsetPx: 0, progress: 0, shouldDismiss: false });
  });

  it('tracks drag distance, clamps at drawer width, and dismisses past threshold', () => {
    expect(
      evaluateDrawerSwipe({ side: 'left', dx: -80, dy: 0, width: 320, velocityPxPerMs: -0.1 }),
    ).toEqual({ offsetPx: -80, progress: 0.25, shouldDismiss: false });

    expect(
      evaluateDrawerSwipe({ side: 'left', dx: -160, dy: 0, width: 320, velocityPxPerMs: 0 }),
    ).toEqual({ offsetPx: -160, progress: 0.5, shouldDismiss: true });

    expect(
      evaluateDrawerSwipe({ side: 'left', dx: -500, dy: 0, width: 320, velocityPxPerMs: 0 }),
    ).toEqual({ offsetPx: -320, progress: 1, shouldDismiss: true });

    expect(
      evaluateDrawerSwipe({ side: 'right', dx: 160, dy: 0, width: 320, velocityPxPerMs: 0 }),
    ).toEqual({ offsetPx: 160, progress: 0.5, shouldDismiss: true });

    expect(
      evaluateDrawerSwipe({ side: 'right', dx: 500, dy: 0, width: 320, velocityPxPerMs: 0 }),
    ).toEqual({ offsetPx: 320, progress: 1, shouldDismiss: true });
  });

  it('dismisses on fast flick velocity even before distance threshold', () => {
    expect(
      evaluateDrawerSwipe({ side: 'left', dx: -40, dy: 0, width: 320, velocityPxPerMs: -0.6 }),
    ).toEqual({ offsetPx: -40, progress: 0.125, shouldDismiss: true });

    expect(
      evaluateDrawerSwipe({ side: 'right', dx: 40, dy: 0, width: 320, velocityPxPerMs: 0.6 }),
    ).toEqual({ offsetPx: 40, progress: 0.125, shouldDismiss: true });
  });
});
