import { createHighlighterCore, type HighlighterCore } from 'shiki/core';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';
import { bundledLanguages, bundledLanguagesInfo } from 'shiki/langs';
import light from '@shikijs/themes/github-light-default';
import dark from '@shikijs/themes/github-dark';

export interface LoadedGrammar {
  engine: HighlighterCore;
  id: string;
}

const aliases: Record<string, string> = {
  patch: 'diff',
  golang: 'go',
  sv: 'system-verilog',
  systemverilog: 'system-verilog',
  v: 'verilog',
  sby: 'ini',
  cu: 'cuda-cpp',
};

let highlighterPromise: Promise<HighlighterCore> | null = null;
function getHighlighter(): Promise<HighlighterCore> {
  return (highlighterPromise ??= createHighlighterCore({
    themes: [light, dark],
    langs: [],
    engine: createJavaScriptRegexEngine(),
  }));
}

function languageName(language: string) {
  const normalized = language.toLowerCase();
  const name = (Object.hasOwn(aliases, normalized) ? aliases[normalized] : undefined) ?? normalized;
  return Object.hasOwn(bundledLanguages, name)
    ? (name as keyof typeof bundledLanguages)
    : undefined;
}

/**
 * Returns whether `language` (or a Studio alias) maps to a bundled Shiki grammar.
 */
export function hasGrammar(language: string): boolean {
  return Boolean(languageName(language));
}

/**
 * Loads the Shiki highlighter with the grammar for `language` and returns its canonical language ID.
 */
export async function loadGrammar(language: string): Promise<LoadedGrammar | undefined> {
  const name = languageName(language);
  if (!name) return undefined;
  const id =
    bundledLanguagesInfo.find((info) => info.id === name || info.aliases?.includes(name))?.id ??
    name;
  const engine = await getHighlighter();
  await engine.loadLanguage((await bundledLanguages[name]()).default);
  return { engine, id };
}

/** All Shiki bundled grammars, by ID and display name. */
export function grammars(): { id: string; name: string }[] {
  return bundledLanguagesInfo.map(({ id, name }) => ({ id, name }));
}

/** Sorted list of language options including plaintext for editor pickers. */
export function listEditorLanguages(): { id: string; name: string }[] {
  return [{ id: 'plaintext', name: 'Plain text' }, ...grammars()].sort((a, b) => a.name.localeCompare(b.name));
}

/** Shiki highlighter instance preloaded with light & dark GitHub themes. */
export function loadThemes() {
  return getHighlighter();
}

