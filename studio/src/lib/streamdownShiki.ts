import type { BundledLanguage, CodeHighlighterPlugin, HighlightOptions, HighlightResult } from 'streamdown/core';
import {
  grammars,
  hasGrammar,
  loadGrammar,
  type LoadedGrammar,
} from '../features/editor/highlighter';
import { stripAddressUuids } from './identityPrettifier';

const loadedByKey = new Map<string, LoadedGrammar>();
const pendingByKey = new Map<string, Promise<LoadedGrammar | undefined>>();
const tokenCache = new Map<string, HighlightResult>();
const MAX_TOKEN_CACHE_ENTRIES = 256;

const STUDIO_THEMES = {
  light: 'github-light-default',
  dark: 'github-dark',
} as const;

function tokenizeWithLoaded(loaded: LoadedGrammar, code: string): HighlightResult {
  const res = loaded.engine.codeToTokens(code, {
    lang: loaded.id,
    themes: STUDIO_THEMES,
  });
  return {
    tokens: res.tokens,
  };
}

function cacheTokenResult(key: string, value: HighlightResult): void {
  if (tokenCache.size >= MAX_TOKEN_CACHE_ENTRIES) {
    const oldest = tokenCache.keys().next().value;
    if (oldest !== undefined) {
      tokenCache.delete(oldest);
    }
  }
  tokenCache.set(key, value);
}

/**
 * Streamdown CodeHighlighterPlugin backed by Studio's shared Shiki core highlighter,
 * preserving HDL/CUDA aliases (`sv`, `systemverilog`, `v`, `verilog`, `sby`, `cu`)
 * and stripping Chobits `~<uuid>` suffixes from highlighted code.
 */
export const studioCodePlugin: CodeHighlighterPlugin = {
  name: 'shiki',
  type: 'code-highlighter',
  getThemes: () => ['github-light-default', 'github-dark'],
  getSupportedLanguages: () =>
    grammars().map((g) => g.id as BundledLanguage),
  supportsLanguage: (language) => hasGrammar(String(language)),
  highlight(
    options: HighlightOptions,
    callback?: (result: HighlightResult) => void,
  ): HighlightResult | null {
    const langKey = String(options.language ?? '').trim().toLowerCase();
    const cleaned = stripAddressUuids(options.code);
    if (!langKey || !hasGrammar(langKey)) {
      return {
        tokens: cleaned.split('\n').map((line) => [{ content: line }]),
      };
    }

    const cacheKey = `${langKey}\0${cleaned}`;
    if (!options.isIncomplete) {
      const cached = tokenCache.get(cacheKey);
      if (cached) {
        return cached;
      }
    }

    const loaded = loadedByKey.get(langKey);
    if (loaded) {
      const result = tokenizeWithLoaded(loaded, cleaned);
      if (!options.isIncomplete) {
        cacheTokenResult(cacheKey, result);
      }
      return result;
    }

    let pending = pendingByKey.get(langKey);
    if (!pending) {
      pending = loadGrammar(langKey)
        .then((res) => {
          if (res) {
            loadedByKey.set(langKey, res);
          }
          return res;
        })
        .catch(() => undefined)
        .finally(() => {
          pendingByKey.delete(langKey);
        });
      pendingByKey.set(langKey, pending);
    }

    if (callback) {
      void pending.then((res) => {
        if (!res) {
          callback({
            tokens: cleaned.split('\n').map((line) => [{ content: line }]),
          });
          return;
        }
        const result = tokenizeWithLoaded(res, cleaned);
        if (!options.isIncomplete) {
          cacheTokenResult(cacheKey, result);
        }
        callback(result);
      });
    }

    return null;
  },
};
