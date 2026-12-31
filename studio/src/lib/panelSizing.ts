import { useCallback, useEffect, useState } from 'react';

export type PanelSizeKey =
  | 'leftWidth' | 'rightNarrowWidth' | 'rightWideWidth'
  | 'fileBrowserWidth' | 'devtoolsDetailHeight' | 'wikiSplitPct';
export type PanelSizesState = Record<PanelSizeKey, number>;
export interface PanelSizeBound { min: number; max: number; defaultValue: number; }
export interface EffectiveShellWidthOptions { hasRightPane: boolean; isWideRight: boolean; hasRail: boolean; isLeftRail?: boolean; }
export interface EffectiveShellWidths { leftWidth: number; rightWidth: number; }

export const PANEL_SIZE_BOUNDS: Record<PanelSizeKey, PanelSizeBound> = {
  leftWidth: { min: 200, max: 520, defaultValue: 288 },
  rightNarrowWidth: { min: 248, max: 640, defaultValue: 308 },
  rightWideWidth: { min: 360, max: 1100, defaultValue: 560 },
  fileBrowserWidth: { min: 160, max: 460, defaultValue: 244 },
  devtoolsDetailHeight: { min: 110, max: 520, defaultValue: 220 },
  wikiSplitPct: { min: 25, max: 75, defaultValue: 50 },
};
export const DEFAULT_PANEL_SIZES: PanelSizesState = {
  leftWidth: 288, rightNarrowWidth: 308, rightWideWidth: 560,
  fileBrowserWidth: 244, devtoolsDetailHeight: 220, wikiSplitPct: 50,
};
export const PANEL_SIZES_STORAGE_KEY = 'chobits.panelSizes.v1';
export const MOBILE_BREAKPOINT_PX = 920;
export const PHONE_BREAKPOINT_PX = 540;
export const LEFT_RAIL_WIDTH_PX = 48;
export const RAIL_WIDTH_PX = 44;
export const PHONE_RAIL_WIDTH_PX = 36;

const MIN_CENTER_PX = 280, MIN_EDITOR_SURFACE_PX = 200, MIN_EFFECTIVE_BROWSER_PX = 150;

export const isMobileViewport = (viewportWidth: number): boolean =>
  Number.isFinite(viewportWidth) && viewportWidth <= MOBILE_BREAKPOINT_PX;

export const isPhoneViewport = (viewportWidth: number): boolean =>
  Number.isFinite(viewportWidth) && viewportWidth <= PHONE_BREAKPOINT_PX;

export const getSessionRailWidth = (viewportWidth: number): number =>
  isPhoneViewport(viewportWidth) ? PHONE_RAIL_WIDTH_PX : RAIL_WIDTH_PX;

export const clampPanelSize = (val: number, min: number, max: number): number =>
  !Number.isFinite(val) ? min : val < min ? min : val > max ? max : val;

export function sanitizePanelSizes(raw: Partial<PanelSizesState> | null | undefined): PanelSizesState {
  const src = raw ?? {};
  const out = { ...DEFAULT_PANEL_SIZES };
  for (const key of Object.keys(PANEL_SIZE_BOUNDS) as PanelSizeKey[]) {
    const b = PANEL_SIZE_BOUNDS[key], v = src[key];
    out[key] = typeof v === 'number' && Number.isFinite(v) ? clampPanelSize(v, b.min, b.max) : b.defaultValue;
  }
  return out;
}

export function loadPanelSizes(): PanelSizesState {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_PANEL_SIZES };
  try {
    const raw = localStorage.getItem(PANEL_SIZES_STORAGE_KEY);
    return raw ? sanitizePanelSizes(JSON.parse(raw) as Partial<PanelSizesState>) : { ...DEFAULT_PANEL_SIZES };
  } catch { return { ...DEFAULT_PANEL_SIZES }; }
}

export function savePanelSizes(sizes: PanelSizesState): void {
  if (typeof localStorage === 'undefined') return;
  try { localStorage.setItem(PANEL_SIZES_STORAGE_KEY, JSON.stringify(sanitizePanelSizes(sizes))); } catch { /* ignore */ }
}

export function computeEffectiveShellWidths(
  sizes: PanelSizesState,
  viewportWidth: number,
  options: EffectiveShellWidthOptions,
): EffectiveShellWidths {
  const isDesktop = Number.isFinite(viewportWidth) && viewportWidth > MOBILE_BREAKPOINT_PX;
  const lb = PANEL_SIZE_BOUNDS.leftWidth;
  const rb = options.isWideRight ? PANEL_SIZE_BOUNDS.rightWideWidth : PANEL_SIZE_BOUNDS.rightNarrowWidth;
  let leftWidth = options.isLeftRail && isDesktop ? LEFT_RAIL_WIDTH_PX : clampPanelSize(Math.round(sizes.leftWidth), lb.min, lb.max);
  let rightWidth = options.hasRightPane
    ? clampPanelSize(Math.round(options.isWideRight ? sizes.rightWideWidth : sizes.rightNarrowWidth), rb.min, rb.max)
    : 0;
  if (!isDesktop) return { leftWidth, rightWidth };

  const maxCombined = Math.max(0, Math.floor(viewportWidth - (options.hasRail ? RAIL_WIDTH_PX : 0) - MIN_CENTER_PX));
  if (!options.hasRightPane) {
    return { leftWidth: options.isLeftRail ? LEFT_RAIL_WIDTH_PX : Math.min(leftWidth, Math.max(lb.min, maxCombined)), rightWidth: 0 };
  }
  if (leftWidth + rightWidth > maxCombined) {
    rightWidth = Math.min(rightWidth, Math.max(options.isWideRight ? 300 : lb.min, maxCombined - leftWidth));
    if (leftWidth + rightWidth > maxCombined) {
      const rem = Math.max(0, maxCombined - leftWidth);
      if (rem >= 220) rightWidth = rem;
      else {
        leftWidth = Math.min(leftWidth, Math.max(lb.min, maxCombined - rightWidth));
        if (leftWidth + rightWidth > maxCombined) rightWidth = Math.max(180, maxCombined - leftWidth);
      }
    }
  }
  return { leftWidth, rightWidth };
}

export function computeEffectiveFileBrowserWidth(fileBrowserWidth: number, rightPaneWidth: number): number {
  const b = PANEL_SIZE_BOUNDS.fileBrowserWidth;
  const desired = clampPanelSize(Math.round(fileBrowserWidth), b.min, b.max);
  if (!Number.isFinite(rightPaneWidth) || rightPaneWidth <= 0) return desired;
  return Math.max(MIN_EFFECTIVE_BROWSER_PX, Math.min(desired, Math.max(MIN_EFFECTIVE_BROWSER_PX, Math.floor(rightPaneWidth - MIN_EDITOR_SURFACE_PX))));
}

export function usePanelSizes() {
  const [sizes, setSizes] = useState<PanelSizesState>(loadPanelSizes);
  const [viewportWidth, setViewportWidth] = useState<number>(() => (typeof window !== 'undefined' ? window.innerWidth : 1440));

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  useEffect(() => savePanelSizes(sizes), [sizes]);

  const commit = useCallback((key: PanelSizeKey, next: number) => {
    setSizes((prev) => prev[key] === next ? prev : { ...prev, [key]: next });
  }, []);

  const setPanelSize = useCallback((key: PanelSizeKey, next: number) => {
    const b = PANEL_SIZE_BOUNDS[key];
    commit(key, clampPanelSize(key === 'wikiSplitPct' ? Math.round(next * 10) / 10 : Math.round(next), b.min, b.max));
  }, [commit]);

  const resetPanelSize = useCallback((key: PanelSizeKey) => commit(key, PANEL_SIZE_BOUNDS[key].defaultValue), [commit]);
  return { sizes, viewportWidth, setPanelSize, resetPanelSize };
}

export function useIsMobileViewport(): boolean {
  const [mobile, setMobile] = useState<boolean>(() =>
    typeof window !== 'undefined' ? isMobileViewport(window.innerWidth) : false,
  );

  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const onResize = () => setMobile(isMobileViewport(window.innerWidth));
    onResize();
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  return mobile;
}

const NON_TEXT_INPUT_TYPES = new Set([
  'button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit',
]);

export interface VisualViewportInput {
  innerHeight: number;
  vvHeight?: number;
  vvOffsetTop?: number;
  vvScale?: number;
  isEditableFocused: boolean;
  isStandalone?: boolean;
}

export interface VisualViewportState {
  height: number;
  offsetTop: number;
  shifted: boolean;
  keyboardOpen: boolean;
  keyboardInset: number;
  useDynamicHeight: boolean;
}

export function isStandalonePwa(): boolean {
  if (typeof window === 'undefined') return false;
  const nav = window.navigator as Navigator & { standalone?: boolean };
  return Boolean(nav?.standalone) || Boolean(window.matchMedia?.('(display-mode: standalone)').matches);
}

export function isEditableElement(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName?.toUpperCase();
  if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if ((el as HTMLElement).isContentEditable) return true;
  if (tag === 'INPUT') {
    const type = (el.getAttribute('type') ?? 'text').toLowerCase();
    return !NON_TEXT_INPUT_TYPES.has(type);
  }
  return false;
}

export function computeVisualViewportState(input: VisualViewportInput): VisualViewportState {
  const scale = input.vvScale ?? 1;
  const isPinchZoomed = scale > 1.05;
  if (isPinchZoomed) {
    return {
      height: Math.max(200, Math.round(input.innerHeight)),
      offsetTop: 0,
      shifted: false,
      keyboardOpen: false,
      keyboardInset: 0,
      useDynamicHeight: false,
    };
  }
  const height = Math.max(200, Math.round(input.vvHeight ?? input.innerHeight));
  const offsetTop = Math.max(0, Math.round(input.vvOffsetTop ?? 0));
  const shifted = offsetTop > 0;
  const rawInset = input.vvHeight != null ? Math.max(0, Math.round(input.innerHeight - input.vvHeight)) : 0;
  const keyboardOpen = rawInset >= 120 && (input.isEditableFocused || rawInset >= 150);
  const keyboardInset = keyboardOpen ? rawInset : 0;
  const useDynamicHeight = !input.isStandalone || keyboardOpen || shifted;
  return { height, offsetTop, shifted, keyboardOpen, keyboardInset, useDynamicHeight };
}

/**
 * Syncs CSS custom properties (`--cb-vvh`, `--cb-vv-top`, `--cb-vv-kb-inset`) and
 * `data-vv-shifted` / `data-vv-keyboard` attributes with `window.visualViewport` via RAF
 * so mobile browsers (iOS Safari keyboard pan, Android address-bar resize) keep the
 * shell frame, header, modals, and docked composer stable without React re-renders.
 */
export function useVisualViewportSync(): void {
  useEffect(() => {
    if (typeof window === 'undefined' || typeof document === 'undefined') return undefined;
    const root = document.documentElement;
    const vv = window.visualViewport;
    const displayModeQuery = typeof window.matchMedia === 'function'
      ? window.matchMedia('(display-mode: standalone)')
      : null;
    let rafId: number | null = null;
    let scrollResetRafId: number | null = null;
    let lastH = -1;
    let lastTop = -1;
    let lastKbInset = -1;
    let lastKeyboardOpen = false;
    let lastStandalone: boolean | null = null;
    let lastUseDynamicHeight: boolean | null = null;

    const scheduleScrollReset = () => {
      if (scrollResetRafId !== null) return;
      scrollResetRafId = window.requestAnimationFrame(() => {
        scrollResetRafId = null;
        if (window.scrollY > 0 || window.scrollX > 0) {
          window.scrollTo(0, 0);
        }
      });
    };

    const apply = () => {
      rafId = null;
      const standalone = isStandalonePwa();
      if (standalone !== lastStandalone) {
        lastStandalone = standalone;
        if (standalone) root.setAttribute('data-pwa-standalone', 'true');
        else root.removeAttribute('data-pwa-standalone');
      }

      const isEditableFocused = isEditableElement(document.activeElement);
      const next = computeVisualViewportState({
        innerHeight: window.innerHeight,
        vvHeight: vv?.height,
        vvOffsetTop: vv?.offsetTop,
        vvScale: vv?.scale,
        isEditableFocused,
        isStandalone: standalone,
      });

      if (next.useDynamicHeight) {
        if (next.height !== lastH || lastUseDynamicHeight !== true) {
          lastH = next.height;
          root.style.setProperty('--cb-vvh', `${next.height}px`);
        }
      } else if (lastUseDynamicHeight !== false) {
        lastH = -1;
        root.style.removeProperty('--cb-vvh');
      }
      lastUseDynamicHeight = next.useDynamicHeight;

      if (next.offsetTop !== lastTop) {
        lastTop = next.offsetTop;
        root.style.setProperty('--cb-vv-top', `${next.offsetTop}px`);
        if (next.shifted) root.setAttribute('data-vv-shifted', 'true');
        else root.removeAttribute('data-vv-shifted');
      }
      if (next.keyboardInset !== lastKbInset) {
        lastKbInset = next.keyboardInset;
        root.style.setProperty('--cb-vv-kb-inset', `${next.keyboardInset}px`);
      }
      if (next.keyboardOpen !== lastKeyboardOpen) {
        const wasOpen = lastKeyboardOpen;
        lastKeyboardOpen = next.keyboardOpen;
        if (next.keyboardOpen) root.setAttribute('data-vv-keyboard', 'true');
        else {
          root.removeAttribute('data-vv-keyboard');
          if (wasOpen) scheduleScrollReset();
        }
      }
    };

    const schedule = () => {
      if (rafId !== null) return;
      rafId = window.requestAnimationFrame(apply);
    };

    const handleFocusOut = () => {
      schedule();
      if (!isEditableElement(document.activeElement) && (window.scrollY > 0 || window.scrollX > 0)) {
        scheduleScrollReset();
      }
    };

    apply();
    window.addEventListener('resize', schedule, { passive: true });
    window.addEventListener('orientationchange', schedule, { passive: true });
    window.addEventListener('pageshow', schedule, { passive: true });
    displayModeQuery?.addEventListener?.('change', schedule);
    vv?.addEventListener('resize', schedule, { passive: true });
    vv?.addEventListener('scroll', schedule, { passive: true });
    document.addEventListener('focusin', schedule, { passive: true });
    document.addEventListener('focusout', handleFocusOut, { passive: true });
    return () => {
      if (rafId !== null) window.cancelAnimationFrame(rafId);
      if (scrollResetRafId !== null) window.cancelAnimationFrame(scrollResetRafId);
      window.removeEventListener('resize', schedule);
      window.removeEventListener('orientationchange', schedule);
      window.removeEventListener('pageshow', schedule);
      displayModeQuery?.removeEventListener?.('change', schedule);
      vv?.removeEventListener('resize', schedule);
      vv?.removeEventListener('scroll', schedule);
      document.removeEventListener('focusin', schedule);
      document.removeEventListener('focusout', handleFocusOut);
      root.style.removeProperty('--cb-vvh');
      root.style.removeProperty('--cb-vv-top');
      root.style.removeProperty('--cb-vv-kb-inset');
      root.removeAttribute('data-vv-shifted');
      root.removeAttribute('data-vv-keyboard');
      root.removeAttribute('data-pwa-standalone');
    };
  }, []);
}
