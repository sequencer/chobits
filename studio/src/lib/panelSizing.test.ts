import { describe, expect, it } from 'vitest';
import {
  clampPanelSize,
  computeEffectiveFileBrowserWidth,
  computeEffectiveShellWidths,
  computeVisualViewportState,
  DEFAULT_PANEL_SIZES,
  getSessionRailWidth,
  isEditableElement,
  isMobileViewport,
  isPhoneViewport,
  LEFT_RAIL_WIDTH_PX,
  MOBILE_BREAKPOINT_PX,
  PHONE_BREAKPOINT_PX,
  PHONE_RAIL_WIDTH_PX,
  PANEL_SIZE_BOUNDS,
  RAIL_WIDTH_PX,
  sanitizePanelSizes,
} from './panelSizing';

describe('panelSizing helpers', () => {
  it('clamps numeric bounds and falls back cleanly on non-finite values', () => {
    expect(clampPanelSize(150, 200, 520)).toBe(200);
    expect(clampPanelSize(650, 200, 520)).toBe(520);
    expect(clampPanelSize(310, 200, 520)).toBe(310);
    expect(clampPanelSize(Number.NaN, 200, 520)).toBe(200);
  });

  it('sanitizes partial or corrupted stored panel sizes using defaults', () => {
    const clean = sanitizePanelSizes({
      leftWidth: 40,
      rightWideWidth: 9999,
      wikiSplitPct: 62,
      devtoolsDetailHeight: Number.POSITIVE_INFINITY,
    });
    expect(clean.leftWidth).toBe(PANEL_SIZE_BOUNDS.leftWidth.min);
    expect(clean.rightWideWidth).toBe(PANEL_SIZE_BOUNDS.rightWideWidth.max);
    expect(clean.wikiSplitPct).toBe(62);
    expect(clean.devtoolsDetailHeight).toBe(DEFAULT_PANEL_SIZES.devtoolsDetailHeight);
    expect(clean.rightNarrowWidth).toBe(DEFAULT_PANEL_SIZES.rightNarrowWidth);
  });

  it('dynamically clamps shell widths on narrow desktop viewports to protect >=280px center + 44px rail', () => {
    const wideViewport = computeEffectiveShellWidths(
      { ...DEFAULT_PANEL_SIZES, leftWidth: 480, rightWideWidth: 960 },
      1120,
      { hasRightPane: true, isWideRight: true, hasRail: true },
    );
    expect(wideViewport.leftWidth + wideViewport.rightWidth + 44 + 280).toBeLessThanOrEqual(1120);

    const standardViewport = computeEffectiveShellWidths(DEFAULT_PANEL_SIZES, 1440, {
      hasRightPane: true,
      isWideRight: true,
      hasRail: true,
    });
    expect(standardViewport.leftWidth).toBe(DEFAULT_PANEL_SIZES.leftWidth);
    expect(standardViewport.rightWidth).toBe(DEFAULT_PANEL_SIZES.rightWideWidth);

    const dashboardRailViewport = computeEffectiveShellWidths(DEFAULT_PANEL_SIZES, 1440, {
      hasRightPane: false,
      isWideRight: false,
      hasRail: false,
      isLeftRail: true,
    });
    expect(dashboardRailViewport.leftWidth).toBe(LEFT_RAIL_WIDTH_PX);
    expect(dashboardRailViewport.rightWidth).toBe(0);
  });

  it('keeps at least 200px for Monaco when FileBrowser is resized inside narrow editor widths', () => {
    expect(computeEffectiveFileBrowserWidth(440, 500)).toBe(300);
    expect(computeEffectiveFileBrowserWidth(244, 640)).toBe(244);
    expect(computeEffectiveFileBrowserWidth(90, 640)).toBe(PANEL_SIZE_BOUNDS.fileBrowserWidth.min);
  });

  it('detects mobile and phone viewports without altering desktop checks', () => {
    expect(MOBILE_BREAKPOINT_PX).toBe(920);
    expect(isMobileViewport(390)).toBe(true);
    expect(isMobileViewport(MOBILE_BREAKPOINT_PX)).toBe(true);
    expect(isMobileViewport(MOBILE_BREAKPOINT_PX + 1)).toBe(false);
    expect(isMobileViewport(Number.NaN)).toBe(false);

    expect(PHONE_BREAKPOINT_PX).toBe(540);
    expect(isPhoneViewport(360)).toBe(true);
    expect(isPhoneViewport(390)).toBe(true);
    expect(isPhoneViewport(PHONE_BREAKPOINT_PX)).toBe(true);
    expect(isPhoneViewport(PHONE_BREAKPOINT_PX + 1)).toBe(false);
    expect(isPhoneViewport(Number.NaN)).toBe(false);

    expect(PHONE_RAIL_WIDTH_PX).toBe(36);
    expect(RAIL_WIDTH_PX).toBe(44);
    expect(getSessionRailWidth(360)).toBe(PHONE_RAIL_WIDTH_PX);
    expect(getSessionRailWidth(PHONE_BREAKPOINT_PX)).toBe(PHONE_RAIL_WIDTH_PX);
    expect(getSessionRailWidth(PHONE_BREAKPOINT_PX + 1)).toBe(RAIL_WIDTH_PX);
    expect(getSessionRailWidth(1440)).toBe(RAIL_WIDTH_PX);
  });

  it('classifies editable elements accurately', () => {
    const fakeEl = (tagName: string, attrs: Record<string, string> = {}, isContentEditable = false) =>
      ({
        tagName,
        isContentEditable,
        getAttribute: (name: string) => attrs[name] ?? null,
      }) as unknown as Element;

    expect(isEditableElement(null)).toBe(false);
    expect(isEditableElement(fakeEl('DIV'))).toBe(false);
    expect(isEditableElement(fakeEl('DIV', {}, true))).toBe(true);
    expect(isEditableElement(fakeEl('TEXTAREA'))).toBe(true);
    expect(isEditableElement(fakeEl('SELECT'))).toBe(true);
    expect(isEditableElement(fakeEl('INPUT'))).toBe(true);
    expect(isEditableElement(fakeEl('INPUT', { type: 'search' }))).toBe(true);
    expect(isEditableElement(fakeEl('INPUT', { type: 'checkbox' }))).toBe(false);
    expect(isEditableElement(fakeEl('INPUT', { type: 'radio' }))).toBe(false);
    expect(isEditableElement(fakeEl('INPUT', { type: 'file' }))).toBe(false);
    expect(isEditableElement(fakeEl('INPUT', { type: 'range' }))).toBe(false);
    expect(isEditableElement(fakeEl('INPUT', { type: 'hidden' }))).toBe(false);
  });

  it('computes visual viewport keyboard state across resize, keyboard open, pinch-zoom, and close', () => {
    // Normal viewport
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 844, vvOffsetTop: 0, vvScale: 1, isEditableFocused: false }),
    ).toEqual({ height: 844, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: true });

    // Address-bar resize (~70px inset) is not a keyboard
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 774, vvOffsetTop: 0, vvScale: 1, isEditableFocused: true }),
    ).toEqual({ height: 774, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: true });

    // iOS keyboard open with focused input (~300px inset + viewport pan)
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 544, vvOffsetTop: 120, vvScale: 1, isEditableFocused: true }),
    ).toEqual({ height: 544, offsetTop: 120, shifted: true, keyboardOpen: true, keyboardInset: 300, useDynamicHeight: true });

    // Moderate 130px inset opens keyboard only when an editable control is focused
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 714, vvOffsetTop: 0, vvScale: 1, isEditableFocused: true }).keyboardOpen,
    ).toBe(true);
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 714, vvOffsetTop: 0, vvScale: 1, isEditableFocused: false }).keyboardOpen,
    ).toBe(false);

    // Pinch-zoom should never be mistaken for a virtual keyboard or collapse/shift the shell frame
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 500, vvOffsetTop: 40, vvScale: 1.5, isEditableFocused: true }),
    ).toEqual({ height: 844, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: false });

    // Keyboard dismissed
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 844, vvOffsetTop: 0, vvScale: 1, isEditableFocused: false }),
    ).toEqual({ height: 844, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: true });

    // iOS standalone PWA: ignore bogus URL-bar inset when keyboard is closed and viewport is unshifted
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 780, vvOffsetTop: 0, vvScale: 1, isEditableFocused: false, isStandalone: true }),
    ).toEqual({ height: 780, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: false });

    // iOS standalone PWA: re-enable dynamic visual viewport height while keyboard is open
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 520, vvOffsetTop: 0, vvScale: 1, isEditableFocused: true, isStandalone: true }),
    ).toEqual({ height: 520, offsetTop: 0, shifted: false, keyboardOpen: true, keyboardInset: 324, useDynamicHeight: true });

    // iOS standalone PWA: re-enable dynamic visual viewport height when viewport is panned
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 780, vvOffsetTop: 24, vvScale: 1, isEditableFocused: false, isStandalone: true }),
    ).toEqual({ height: 780, offsetTop: 24, shifted: true, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: true });

    // iOS standalone PWA: pinch-zoom keeps layout height stable without dynamic height or viewport shift
    expect(
      computeVisualViewportState({ innerHeight: 844, vvHeight: 500, vvOffsetTop: 40, vvScale: 1.5, isEditableFocused: false, isStandalone: true }),
    ).toEqual({ height: 844, offsetTop: 0, shifted: false, keyboardOpen: false, keyboardInset: 0, useDynamicHeight: false });
  });
});
