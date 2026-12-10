import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import {
  COMMON_MESSAGES,
  interpolate,
  type CommonKey,
  type Locale,
  type SliceCatalog,
  type TranslationParams,
} from './common';

export interface I18nContextValue {
  locale: Locale;
  setLocale: (locale: Locale) => void;
  toggleLocale: () => void;
  tc: (key: CommonKey, params?: TranslationParams) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocale] = useState<Locale>('zh-CN');

  useEffect(() => {
    if (typeof document !== 'undefined') {
      document.documentElement.lang = locale;
    }
  }, [locale]);

  const toggleLocale = useCallback(() => {
    setLocale((prev) => (prev === 'zh-CN' ? 'en' : 'zh-CN'));
  }, []);

  const tc = useCallback(
    (key: CommonKey, params?: TranslationParams): string => {
      return interpolate(COMMON_MESSAGES[locale][key], params);
    },
    [locale],
  );

  const value = useMemo<I18nContextValue>(
    () => ({ locale, setLocale, toggleLocale, tc }),
    [locale, toggleLocale, tc],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext);
  if (!ctx) {
    throw new Error('useI18n must be used inside <I18nProvider>');
  }
  return ctx;
}

export function useSliceT<K extends string>(
  catalog: SliceCatalog<K>,
): (key: K, params?: TranslationParams) => string {
  const { locale } = useI18n();
  return useCallback(
    (key: K, params?: TranslationParams): string => {
      return interpolate(catalog[locale][key], params);
    },
    [catalog, locale],
  );
}
