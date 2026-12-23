import { useCallback, useEffect, useState } from 'react';

export type PanelSizeKey =
  | 'leftWidth'
  | 'rightNarrowWidth'
  | 'rightWideWidth'
  | 'fileBrowserWidth'
  | 'devtoolsDetailHeight'
  | 'wikiSplitPct';

export interface PanelSizesState {
  leftWidth: number;
  rightNarrowWidth: number;
  rightWideWidth: number;
  fileBrowserWidth: number;
  devtoolsDetailHeight: number;
  wikiSplitPct: number;
}

export interface PanelSizeBound {
  min: number;
  max: number;
  defaultValue: number;
}

export const PANEL_SIZE_BOUNDS: Record<PanelSizeKey, PanelSizeBound> = {
  leftWidth: { min: 200, max: 520, defaultValue: 288 },
  rightNarrowWidth: { min: 248, max: 640, defaultValue: 308 },
  rightWideWidth: { min: 360, max: 1100, defaultValue: 560 },
  fileBrowserWidth: { min: 160, max: 460, defaultValue: 244 },
  devtoolsDetailHeight: { min: 110, max: 520, defaultValue: 220 },
  wikiSplitPct: { min: 25, max: 75, defaultValue: 50 },
};

export const DEFAULT_PANEL_SIZES: PanelSizesState = {
  leftWidth: PANEL_SIZE_BOUNDS.leftWidth.defaultValue,
  rightNarrowWidth: PANEL_SIZE_BOUNDS.rightNarrowWidth.defaultValue,
  rightWideWidth: PANEL_SIZE_BOUNDS.rightWideWidth.defaultValue,
  fileBrowserWidth: PANEL_SIZE_BOUNDS.fileBrowserWidth.defaultValue,
  devtoolsDetailHeight: PANEL_SIZE_BOUNDS.devtoolsDetailHeight.defaultValue,
  wikiSplitPct: PANEL_SIZE_BOUNDS.wikiSplitPct.defaultValue,
};

export const PANEL_SIZES_STORAGE_KEY = 'chobits.panelSizes.v1';
export const MOBILE_BREAKPOINT_PX = 920;

export function isMobileViewport(viewportWidth: number): boolean {
  return Number.isFinite(viewportWidth) && viewportWidth <= MOBILE_BREAKPOINT_PX;
}

const RAIL_WIDTH_PX = 44;
export const LEFT_RAIL_WIDTH_PX = 48;
const MIN_CENTER_PX = 280;
const MIN_EDITOR_SURFACE_PX = 200;
const MIN_EFFECTIVE_BROWSER_PX = 150;

export function clampPanelSize(val: number, min: number, max: number): number {
  if (!Number.isFinite(val)) return min;
  if (val < min) return min;
  if (val > max) return max;
  return val;
}

export function sanitizePanelSizes(raw: Partial<PanelSizesState> | null | undefined): PanelSizesState {
  const src = raw ?? {};
  const pick = (key: PanelSizeKey): number => {
    const bound = PANEL_SIZE_BOUNDS[key];
    const v = src[key];
    if (typeof v !== 'number' || !Number.isFinite(v)) {
      return bound.defaultValue;
    }
    return clampPanelSize(v, bound.min, bound.max);
  };
  return {
    leftWidth: pick('leftWidth'),
    rightNarrowWidth: pick('rightNarrowWidth'),
    rightWideWidth: pick('rightWideWidth'),
    fileBrowserWidth: pick('fileBrowserWidth'),
    devtoolsDetailHeight: pick('devtoolsDetailHeight'),
    wikiSplitPct: pick('wikiSplitPct'),
  };
}

export function loadPanelSizes(): PanelSizesState {
  if (typeof localStorage === 'undefined') {
    return { ...DEFAULT_PANEL_SIZES };
  }
  try {
    const raw = localStorage.getItem(PANEL_SIZES_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_PANEL_SIZES };
    const parsed = JSON.parse(raw) as Partial<PanelSizesState>;
    return sanitizePanelSizes(parsed);
  } catch {
    return { ...DEFAULT_PANEL_SIZES };
  }
}

export function savePanelSizes(sizes: PanelSizesState): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(PANEL_SIZES_STORAGE_KEY, JSON.stringify(sanitizePanelSizes(sizes)));
  } catch {
    // Ignore storage quota or sandbox errors
  }
}

export interface EffectiveShellWidthOptions {
  hasRightPane: boolean;
  isWideRight: boolean;
  hasRail: boolean;
  isLeftRail?: boolean;
}

export interface EffectiveShellWidths {
  leftWidth: number;
  rightWidth: number;
}

/**
 * Computes responsive clamped left/right widths so the center pane (>= 280px)
 * and 44px session rail never cause horizontal page overflow on desktop (> 920px).
 */
export function computeEffectiveShellWidths(
  sizes: PanelSizesState,
  viewportWidth: number,
  options: EffectiveShellWidthOptions,
): EffectiveShellWidths {
  const leftBound = PANEL_SIZE_BOUNDS.leftWidth;
  const rightBound = options.isWideRight
    ? PANEL_SIZE_BOUNDS.rightWideWidth
    : PANEL_SIZE_BOUNDS.rightNarrowWidth;

  let leftWidth =
    options.isLeftRail && Number.isFinite(viewportWidth) && viewportWidth > MOBILE_BREAKPOINT_PX
      ? LEFT_RAIL_WIDTH_PX
      : clampPanelSize(Math.round(sizes.leftWidth), leftBound.min, leftBound.max);
  let rightWidth = options.hasRightPane
    ? clampPanelSize(
        Math.round(options.isWideRight ? sizes.rightWideWidth : sizes.rightNarrowWidth),
        rightBound.min,
        rightBound.max,
      )
    : 0;

  if (!Number.isFinite(viewportWidth) || viewportWidth <= MOBILE_BREAKPOINT_PX) {
    return { leftWidth, rightWidth };
  }

  const railPx = options.hasRail ? RAIL_WIDTH_PX : 0;
  const maxCombined = Math.max(0, Math.floor(viewportWidth - railPx - MIN_CENTER_PX));

  if (!options.hasRightPane) {
    if (options.isLeftRail) {
      return { leftWidth: LEFT_RAIL_WIDTH_PX, rightWidth: 0 };
    }
    leftWidth = Math.min(leftWidth, Math.max(leftBound.min, maxCombined));
    return { leftWidth, rightWidth: 0 };
  }

  if (leftWidth + rightWidth > maxCombined) {
    // Cap rightWidth first, keeping at least a reasonable floor before shrinking leftWidth.
    const targetRightFloor = options.isWideRight ? 300 : leftBound.min;
    const availableForRight = Math.max(targetRightFloor, maxCombined - leftWidth);
    rightWidth = Math.min(rightWidth, availableForRight);

    if (leftWidth + rightWidth > maxCombined) {
      const remaining = Math.max(0, maxCombined - leftWidth);
      if (remaining >= 220) {
        rightWidth = remaining;
      } else {
        const availableLeft = Math.max(leftBound.min, maxCombined - rightWidth);
        leftWidth = Math.min(leftWidth, availableLeft);
        if (leftWidth + rightWidth > maxCombined) {
          rightWidth = Math.max(180, maxCombined - leftWidth);
        }
      }
    }
  }

  return { leftWidth, rightWidth };
}

/**
 * Clamps editor FileBrowser column width against the live right pane width
 * so Monaco always retains >= 200px of editing space.
 */
export function computeEffectiveFileBrowserWidth(
  fileBrowserWidth: number,
  rightPaneWidth: number,
): number {
  const bound = PANEL_SIZE_BOUNDS.fileBrowserWidth;
  const desired = clampPanelSize(Math.round(fileBrowserWidth), bound.min, bound.max);
  if (!Number.isFinite(rightPaneWidth) || rightPaneWidth <= 0) {
    return desired;
  }
  const maxAllowed = Math.max(MIN_EFFECTIVE_BROWSER_PX, Math.floor(rightPaneWidth - MIN_EDITOR_SURFACE_PX));
  return Math.max(MIN_EFFECTIVE_BROWSER_PX, Math.min(desired, maxAllowed));
}

export function usePanelSizes() {
  const [sizes, setSizes] = useState<PanelSizesState>(() => loadPanelSizes());
  const [viewportWidth, setViewportWidth] = useState<number>(() =>
    typeof window !== 'undefined' ? window.innerWidth : 1440,
  );

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handleResize = () => {
      setViewportWidth(window.innerWidth);
    };
    window.addEventListener('resize', handleResize);
    return () => window.removeEventListener('resize', handleResize);
  }, []);

  const setPanelSize = useCallback((key: PanelSizeKey, next: number) => {
    const bound = PANEL_SIZE_BOUNDS[key];
    const clamped =
      key === 'wikiSplitPct'
        ? clampPanelSize(Math.round(next * 10) / 10, bound.min, bound.max)
        : clampPanelSize(Math.round(next), bound.min, bound.max);
    setSizes((prev) => {
      if (prev[key] === clamped) return prev;
      const updated = { ...prev, [key]: clamped };
      savePanelSizes(updated);
      return updated;
    });
  }, []);

  const resetPanelSize = useCallback((key: PanelSizeKey) => {
    const defaultVal = PANEL_SIZE_BOUNDS[key].defaultValue;
    setSizes((prev) => {
      if (prev[key] === defaultVal) return prev;
      const updated = { ...prev, [key]: defaultVal };
      savePanelSizes(updated);
      return updated;
    });
  }, []);

  return {
    sizes,
    viewportWidth,
    setPanelSize,
    resetPanelSize,
  };
}
