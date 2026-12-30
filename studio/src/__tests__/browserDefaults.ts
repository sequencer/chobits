// Keep DOM fixtures that assert Chinese copy independent of the test browser's locale.
if (typeof window !== 'undefined') {
  Object.defineProperties(window.navigator, {
    language: { configurable: true, get: () => 'zh-CN' },
    languages: { configurable: true, get: () => ['zh-CN'] },
  });
}
