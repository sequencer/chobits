import { useLayoutEffect, useSyncExternalStore } from 'react';
import type { Locale } from '../i18n/common';
import type { ThemeMode, UserPreferences } from '../types/models';

export function detectLocale(languages: readonly string[]): Locale {
  for (const tag of languages) {
    const language = tag.split('-')[0]?.toLowerCase();
    if (language === 'zh') return 'zh-CN';
    if (language === 'en') return 'en';
  }
  return 'zh-CN';
}

export function browserLocale(): Locale {
  if (typeof window === 'undefined') return 'zh-CN';
  const { languages, language } = window.navigator;
  return detectLocale(languages?.length ? languages : [language ?? '']);
}

function subscribeLanguage(update: () => void) {
  window.addEventListener('languagechange', update);
  return () => window.removeEventListener('languagechange', update);
}

export function useBrowserLocale(preference: UserPreferences['locale']): Locale {
  const detected = useSyncExternalStore(subscribeLanguage, browserLocale, () => 'zh-CN' as const);
  const locale = preference === 'en' || preference === 'zh-CN' ? preference : detected;
  useLayoutEffect(() => { document.documentElement.lang = locale; }, [locale]);
  return locale;
}

const darkQuery = '(prefers-color-scheme: dark)';

function subscribeScheme(update: () => void) {
  const media = window.matchMedia?.(darkQuery);
  media?.addEventListener('change', update);
  return () => media?.removeEventListener('change', update);
}

function browserTheme(): ThemeMode {
  return window.matchMedia?.(darkQuery).matches ? 'dark' : 'light';
}

export function useBrowserTheme(preference: UserPreferences['theme']): ThemeMode {
  const detected = useSyncExternalStore(subscribeScheme, browserTheme, () => 'light' as const);
  const theme = preference === 'light' || preference === 'dark' ? preference : detected;
  useLayoutEffect(() => { document.documentElement.dataset.theme = theme; }, [theme]);
  return theme;
}
