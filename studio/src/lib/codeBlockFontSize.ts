import { createContext, useSyncExternalStore } from 'react';

export const CODE_FONT_SIZE_DEFAULT = 14;
export const CODE_FONT_SIZE_MIN = 10;
export const CODE_FONT_SIZE_MAX = 28;
export const CODE_FONT_SIZE_BUTTON_STEP = 2;
export const CODE_FONT_SIZE_PINCH_STEP = 1;
export const CODE_FONT_SIZE_STORAGE_KEY = 'chobits.codeBlockFontSize';

export const CodeFontSizeContext = createContext(CODE_FONT_SIZE_DEFAULT);
/** `null` means inherit from CSS (`--editor-font-size` or default 14px); a number is an explicit override. */
let currentPreference = readStoredPreference();
const listeners = new Set<() => void>();

function clampCodeBlockFontSize(value: number): number {
  if (!Number.isFinite(value)) return CODE_FONT_SIZE_DEFAULT;
  return Math.max(CODE_FONT_SIZE_MIN, Math.min(CODE_FONT_SIZE_MAX, Math.round(value)));
}

function readStoredPreference(): number | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.localStorage.getItem(CODE_FONT_SIZE_STORAGE_KEY);
    if (raw === null) return null;
    const parsed = Number.parseInt(raw, 10);
    if (!Number.isFinite(parsed)) return null;
    return clampCodeBlockFontSize(parsed);
  } catch {
    return null;
  }
}


function emit(): void {
  for (const listener of listeners) listener();
}

function onStorage(event: StorageEvent) {
  if (event.key !== null && event.key !== CODE_FONT_SIZE_STORAGE_KEY) return;
  currentPreference = readStoredPreference();
  emit();
}

function subscribe(listener: () => void) {
  if (!listeners.size) window.addEventListener('storage', onStorage);
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (!listeners.size) window.removeEventListener('storage', onStorage);
  };
}

export function getCodeBlockFontSizePreference() {
  return currentPreference;
}

export function setCodeBlockFontSize(nextSize: number): void {
  const clamped = clampCodeBlockFontSize(nextSize);
  if (currentPreference === clamped) return;
  currentPreference = clamped;
  try {
    window.localStorage.setItem(CODE_FONT_SIZE_STORAGE_KEY, String(clamped));
  } catch {
    /* ignore storage errors */
  }
  emit();
}

export function resetCodeBlockFontSize(): void {
  const changed = currentPreference !== null;
  currentPreference = null;
  try {
    window.localStorage.removeItem(CODE_FONT_SIZE_STORAGE_KEY);
  } catch {
    /* ignore storage errors */
  }
  if (changed) emit();
}

export function useCodeBlockFontSizePreference(): number | null {
  return useSyncExternalStore(subscribe, getCodeBlockFontSizePreference, () => null);
}
