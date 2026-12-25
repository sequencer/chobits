import { describe, expect, it } from 'vitest';
import {
  clampPanelSize,
  computeEffectiveFileBrowserWidth,
  computeEffectiveShellWidths,
  DEFAULT_PANEL_SIZES,
  isMobileViewport,
  isPhoneViewport,
  LEFT_RAIL_WIDTH_PX,
  MOBILE_BREAKPOINT_PX,
  PHONE_BREAKPOINT_PX,
  PANEL_SIZE_BOUNDS,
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
  });
});
