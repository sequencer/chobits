import type { BundledLanguage, CodeHighlighterPlugin, HighlightOptions, HighlightResult } from 'streamdown/core';
import type * as HighlighterModule from '../features/editor/highlighter';
import type { LoadedGrammar } from '../features/editor/highlighter';
import { stripAddressUuids } from './identityPrettifier';

const LANG_TOKEN_RE = /^[a-z0-9_+#.-]+$/i;
const loadedByKey = new Map<string, LoadedGrammar>();
const unsupportedKeys = new Set<string>();
const pendingByKey = new Map<string, Promise<LoadedGrammar | undefined>>();
const tokenCache = new Map<string, HighlightResult>();
const MAX_TOKEN_CACHE_ENTRIES = 256;
const STUDIO_THEMES = { light: 'github-light-default', dark: 'github-dark' } as const;

let highlighterMod: typeof HighlighterModule | null = null;
let highlighterModPromise: Promise<typeof HighlighterModule> | null = null;

function loadHighlighterModule(): Promise<typeof HighlighterModule> {
  if (highlighterMod) return Promise.resolve(highlighterMod);
  // Code-split Shiki core, themes, and 200+ grammar registry until a fenced code block renders.
  return (highlighterModPromise ??= import('../features/editor/highlighter').then((mod) => {
    highlighterMod = mod;
    return mod;
  }));
}


function highlightLoaded(loaded: LoadedGrammar, code: string, cacheKey: string, isIncomplete?: boolean): HighlightResult {
  const result: HighlightResult = {
    tokens: loaded.engine.codeToTokens(code, { lang: loaded.id, themes: STUDIO_THEMES }).tokens,
  };
  if (!isIncomplete) {
    if (tokenCache.size >= MAX_TOKEN_CACHE_ENTRIES) {
      const oldest = tokenCache.keys().next().value;
      if (oldest !== undefined) tokenCache.delete(oldest);
    }
    tokenCache.set(cacheKey, result);
  }
  return result;
}

export const studioCodePlugin: CodeHighlighterPlugin = {
  name: 'shiki',
  type: 'code-highlighter',
  getThemes: () => ['github-light-default', 'github-dark'],
  getSupportedLanguages: () => (highlighterMod ? highlighterMod.grammars().map((g) => g.id as BundledLanguage) : []),
  supportsLanguage: (language) => {
    const langKey = String(language ?? '').trim().toLowerCase();
    if (!langKey || !LANG_TOKEN_RE.test(langKey) || unsupportedKeys.has(langKey)) return false;
    return highlighterMod ? highlighterMod.hasGrammar(langKey) : true;
  },
  highlight(options: HighlightOptions, callback?: (result: HighlightResult) => void): HighlightResult | null {
    const langKey = String(options.language ?? '').trim().toLowerCase();
    const cleaned = stripAddressUuids(options.code);
    const plain = (): HighlightResult => ({ tokens: cleaned.split('\n').map((content) => [{ content }]) });
    if (!langKey || !LANG_TOKEN_RE.test(langKey) || unsupportedKeys.has(langKey)) return plain();
    if (highlighterMod && !highlighterMod.hasGrammar(langKey)) {
      unsupportedKeys.add(langKey);
      return plain();
    }

    const cacheKey = `${langKey}\0${cleaned}`;
    if (!options.isIncomplete) {
      const cached = tokenCache.get(cacheKey);
      if (cached) return cached;
    }

    const loaded = loadedByKey.get(langKey);
    if (loaded) return highlightLoaded(loaded, cleaned, cacheKey, options.isIncomplete);

    let pending = pendingByKey.get(langKey);
    if (!pending) {
      pending = loadHighlighterModule()
        .then((mod) => {
          if (!mod.hasGrammar(langKey)) {
            unsupportedKeys.add(langKey);
            return undefined;
          }
          return mod.loadGrammar(langKey);
        })
        .then((res) => { if (res) loadedByKey.set(langKey, res); return res; })
        .catch(() => undefined)
        .finally(() => { pendingByKey.delete(langKey); });
      pendingByKey.set(langKey, pending);
    }

    if (callback) {
      void pending.then((res) => callback(res ? highlightLoaded(res, cleaned, cacheKey, options.isIncomplete) : plain()));
    }
    return null;
  },
};

