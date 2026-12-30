// @vitest-environment happy-dom
import { act, useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { I18nProvider, useI18n } from '../i18n';
import type { UserPreferences } from '../types/models';
import { detectLocale, useBrowserTheme } from './browserPreferences';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('uses the first supported language, including regional variants', () => {
  expect(detectLocale(['fr', 'en-GB', 'zh'])).toBe('en');
  expect(detectLocale(['ZH-Hant-TW', 'en'])).toBe('zh-CN');
  expect(detectLocale(['de'])).toBe('zh-CN');
  expect(detectLocale([])).toBe('zh-CN');
});

it('tracks system changes without saving them and respects independent overrides', () => {
  const media = window.matchMedia('(prefers-color-scheme: dark)');
  const scheme = vi.spyOn(media, 'matches', 'get').mockReturnValue(true);
  vi.spyOn(window, 'matchMedia').mockReturnValue(media);
  const languages = vi.spyOn(window.navigator, 'languages', 'get').mockReturnValue(['en-US']);
  const saved = vi.fn();
  const root = createRoot(document.createElement('div'));
  let setLocale: ReturnType<typeof useI18n>['setLocale'];
  function Probe({ theme }: { theme: UserPreferences['theme'] }) {
    useBrowserTheme(theme);
    const i18n = useI18n();
    setLocale = i18n.setLocale;
    useEffect(() => i18n.subscribeUserLocaleChange(saved), [i18n]);
    return null;
  }
  const render = (theme: UserPreferences['theme']) => {
    act(() => root.render(<I18nProvider><Probe theme={theme} /></I18nProvider>));
  };
  const html = document.documentElement;
  try {
    render('auto');
    expect([html.dataset.theme, html.lang]).toEqual(['dark', 'en']);
    scheme.mockReturnValue(false);
    languages.mockReturnValue(['zh-CN']);
    act(() => {
      media.dispatchEvent(new Event('change'));
      window.dispatchEvent(new Event('languagechange'));
    });
    expect([html.dataset.theme, html.lang]).toEqual(['light', 'zh-CN']);
    expect(saved).not.toHaveBeenCalled();

    render('dark');
    act(() => setLocale('en'));
    expect([html.dataset.theme, html.lang]).toEqual(['dark', 'en']);
    render('auto');
    expect([html.dataset.theme, html.lang]).toEqual(['light', 'en']);
    act(() => setLocale('auto'));
    expect(html.lang).toBe('zh-CN');
    expect(saved.mock.calls).toEqual([['en'], ['auto']]);
  } finally {
    act(() => root.unmount());
  }
});
