import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { COMMON_MESSAGES, interpolate, type CommonKey, type Locale, type SliceCatalog, type TranslationParams } from './common';

export interface I18nContextValue {
  locale: Locale;
  setLocale: (locale: Locale) => void;
  syncLocale: (locale: Locale) => void;
  toggleLocale: () => void;
  subscribeUserLocaleChange: (listener: (locale: Locale) => void) => () => void;
  tc: (key: CommonKey, params?: TranslationParams) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>('zh-CN');
  const listenersRef = useRef(new Set<(locale: Locale) => void>());

  useEffect(() => {
    if (typeof document !== 'undefined') document.documentElement.lang = locale;
  }, [locale]);

  const notifyUserChange = useCallback((next: Locale) => {
    for (const listener of listenersRef.current) {
      try { listener(next); } catch { /* ignore listener errors */ }
    }
  }, []);

  const setLocale = useCallback((next: Locale) => {
    setLocaleState(next);
    notifyUserChange(next);
  }, [notifyUserChange]);

  const syncLocale = useCallback((next: Locale) => {
    setLocaleState(next);
  }, []);

  const toggleLocale = useCallback(() => {
    setLocaleState((prev) => {
      const next = prev === 'zh-CN' ? 'en' : 'zh-CN';
      notifyUserChange(next);
      return next;
    });
  }, [notifyUserChange]);

  const subscribeUserLocaleChange = useCallback((listener: (locale: Locale) => void) => {
    listenersRef.current.add(listener);
    return () => { listenersRef.current.delete(listener); };
  }, []);

  const tc = useCallback((key: CommonKey, params?: TranslationParams): string => interpolate(COMMON_MESSAGES[locale][key], params), [locale]);
  const value = useMemo<I18nContextValue>(() => ({ locale, setLocale, syncLocale, toggleLocale, subscribeUserLocaleChange, tc }), [locale, setLocale, syncLocale, toggleLocale, subscribeUserLocaleChange, tc]);

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useOptionalI18n(): I18nContextValue | null {
  return useContext(I18nContext);
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext);
  if (!ctx) throw new Error('useI18n must be used inside <I18nProvider>');
  return ctx;
}

export function useSliceT<K extends string>(catalog: SliceCatalog<K>): (key: K, params?: TranslationParams) => string {
  const { locale } = useI18n();
  return useCallback((key: K, params?: TranslationParams): string => interpolate(catalog[locale][key], params), [catalog, locale]);
}
