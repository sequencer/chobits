import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from 'react';
import { COMMON_MESSAGES, interpolate, type CommonKey, type Locale, type SliceCatalog, type TranslationParams } from './common';
import { useBrowserLocale } from '../lib/browserPreferences';
import type { UserPreferences } from '../types/models';

type LocalePreference = UserPreferences['locale'];

export interface I18nContextValue {
  localePreference: LocalePreference;
  locale: Locale;
  setLocale: (locale: LocalePreference) => void;
  syncLocale: (locale: LocalePreference) => void;
  toggleLocale: () => void;
  subscribeUserLocaleChange: (listener: (locale: LocalePreference) => void) => () => void;
  tc: (key: CommonKey, params?: TranslationParams) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [localePreference, setLocaleState] = useState<LocalePreference>('auto');
  const locale = useBrowserLocale(localePreference);
  const listenersRef = useRef(new Set<(locale: LocalePreference) => void>());

  const notifyUserChange = useCallback((next: LocalePreference) => {
    for (const listener of listenersRef.current) {
      try { listener(next); } catch { /* ignore listener errors */ }
    }
  }, []);

  const setLocale = useCallback((next: LocalePreference) => {
    setLocaleState(next);
    notifyUserChange(next);
  }, [notifyUserChange]);

  const syncLocale = useCallback((next: LocalePreference) => {
    setLocaleState(next);
  }, []);

  const toggleLocale = useCallback(() => {
    setLocale(locale === 'zh-CN' ? 'en' : 'zh-CN');
  }, [locale, setLocale]);

  const subscribeUserLocaleChange = useCallback((listener: (locale: LocalePreference) => void) => {
    listenersRef.current.add(listener);
    return () => { listenersRef.current.delete(listener); };
  }, []);

  const tc = useCallback((key: CommonKey, params?: TranslationParams): string => interpolate(COMMON_MESSAGES[locale][key], params), [locale]);
  const value = useMemo<I18nContextValue>(() => ({ locale, localePreference, setLocale, syncLocale, toggleLocale, subscribeUserLocaleChange, tc }), [locale, localePreference, setLocale, syncLocale, toggleLocale, subscribeUserLocaleChange, tc]);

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
