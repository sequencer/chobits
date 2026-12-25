import { useEffect, useRef, type RefObject } from 'react';
import * as monaco from 'monaco-editor/editor/editor.api';
// Register only interactive code editing contributions (diffEditor is loaded lazily
// by MonacoCompareSurface; LSP-only features remain omitted).
import 'monaco-editor/features/codicon/register';
import 'monaco-editor/editor/browser/widget/codeEditor/codeEditorWidget';
import 'monaco-editor/editor/contrib/bracketMatching/browser/bracketMatching';
import 'monaco-editor/editor/contrib/clipboard/browser/clipboard';
import 'monaco-editor/editor/contrib/comment/browser/comment';
import 'monaco-editor/editor/contrib/contextmenu/browser/contextmenu';
import 'monaco-editor/editor/contrib/cursorUndo/browser/cursorUndo';
import 'monaco-editor/editor/contrib/dnd/browser/dnd';
import 'monaco-editor/editor/contrib/dropOrPasteInto/browser/dropIntoEditorContribution';
import 'monaco-editor/features/find/register';
import 'monaco-editor/editor/contrib/folding/browser/folding';
import 'monaco-editor/editor/contrib/fontZoom/browser/fontZoom';
import 'monaco-editor/editor/contrib/indentation/browser/indentation';
import 'monaco-editor/editor/contrib/lineSelection/browser/lineSelection';
import 'monaco-editor/editor/contrib/linesOperations/browser/linesOperations';
import 'monaco-editor/editor/contrib/links/browser/links';
import 'monaco-editor/editor/contrib/longLinesHelper/browser/longLinesHelper';
import 'monaco-editor/editor/contrib/middleScroll/browser/middleScroll.contribution';
import 'monaco-editor/editor/contrib/multicursor/browser/multicursor';
import 'monaco-editor/editor/contrib/readOnlyMessage/browser/contribution';
import 'monaco-editor/editor/contrib/smartSelect/browser/smartSelect';
import 'monaco-editor/editor/contrib/stickyScroll/browser/stickyScrollContribution';
import 'monaco-editor/editor/contrib/tokenization/browser/tokenization';
import 'monaco-editor/editor/contrib/unicodeHighlighter/browser/unicodeHighlighter';
import 'monaco-editor/editor/contrib/unusualLineTerminators/browser/unusualLineTerminators';
import 'monaco-editor/editor/contrib/wordHighlighter/browser/wordHighlighter';
import 'monaco-editor/editor/contrib/wordOperations/browser/wordOperations';
import 'monaco-editor/editor/contrib/wordPartOperations/browser/wordPartOperations';
import 'monaco-editor/editor/standalone/browser/quickAccess/standaloneGotoLineQuickAccess';
import 'monaco-editor/languages/definitions/register.all';
import EditorWorker from 'monaco-editor/editor/editor.worker?worker';
import { shikiToMonaco, textmateThemeToMonacoTheme } from '@shikijs/monaco';
import { language as detectLanguageId } from '../../files/paths';
import type { ThemeMode } from '../../types/models';
import { registerSessionCleanup } from '../../api/sessionCleanup';
import { grammars, loadGrammar, loadThemes } from './highlighter';
import { useTextZoom } from './textZoom';

export { monaco };

if (typeof self !== 'undefined' && !self.MonacoEnvironment) {
  self.MonacoEnvironment = { getWorker: () => new EditorWorker() };
}

export const THEMES = { light: 'github-light-default', dark: 'github-dark' } as const;
const FRAME = { light: { bg: '#ffffff', line: '#f4f4f4' }, dark: { bg: '#161616', line: '#262626' } };

async function defineThemes() {
  const engine = await loadThemes();
  for (const shade of ['light', 'dark'] as const) {
    const theme = textmateThemeToMonacoTheme(engine.getTheme(THEMES[shade])) as unknown as monaco.editor.IStandaloneThemeData;
    const { bg, line } = FRAME[shade];
    monaco.editor.defineTheme(THEMES[shade], {
      ...theme,
      colors: { ...theme.colors, 'editor.background': bg, 'editorGutter.background': bg, 'minimap.background': bg, 'editorStickyScroll.background': bg, 'editor.lineHighlightBackground': line, 'editor.lineHighlightBorder': line },
    });
  }
}

let currentShade: 'light' | 'dark' = 'light';
const themesReady = defineThemes();
const bridged = new Set<string>();

async function languageFor(name: string, chosen: string | undefined): Promise<string> {
  const wanted = chosen ?? detectLanguageId(name);
  const grammar = wanted ? await loadGrammar(wanted).catch(() => undefined) : undefined;
  if (!grammar) return 'plaintext';
  const { engine, id } = grammar;
  if (!monaco.languages.getLanguages().some((k) => k.id === id)) monaco.languages.register({ id });
  if (!bridged.has(id)) {
    shikiToMonaco(engine, monaco as unknown as Parameters<typeof shikiToMonaco>[1]);
    for (const loaded of engine.getLoadedLanguages()) bridged.add(loaded);
    bridged.add(id);
    await defineThemes();
    monaco.editor.setTheme(THEMES[currentShade]);
  }
  return id;
}

export function languageName(id: string): string {
  if (id === 'plaintext') return 'Plain text';
  return grammars().find((g) => g.id === id)?.name ?? monaco.languages.getLanguages().find((k) => k.id === id)?.aliases?.[0] ?? id;
}

const highlighting = new WeakMap<monaco.editor.ITextModel, number>();
let highlightSeq = 0;

export function highlightAs(
  models: readonly (monaco.editor.ITextModel | undefined)[],
  name: string,
  chosen: string | undefined,
  named?: (name: string) => void,
) {
  const asked = ++highlightSeq;
  for (const m of models) if (m) highlighting.set(m, asked);
  void languageFor(name, chosen).then((id) => {
    const active = models.filter((m) => m && !m.isDisposed() && highlighting.get(m) === asked);
    for (const m of active) monaco.editor.setModelLanguage(m!, id);
    if (active.length) named?.(languageName(id));
  });
}

const MAX_CACHED_MODELS = 24;
export const modelCache = new Map<string, { model: monaco.editor.ITextModel; viewState: monaco.editor.ICodeEditorViewState | null }>();

export function clearMonacoModelCache(): void {
  for (const entry of modelCache.values()) {
    if (!entry.model.isDisposed()) entry.model.dispose();
  }
  modelCache.clear();
}
registerSessionCleanup(clearMonacoModelCache);

function evictOldModels(): void {
  if (modelCache.size <= MAX_CACHED_MODELS) return;
  const activeModels = new Set(monaco.editor.getEditors().map((ed) => ed.getModel()));
  for (const [k, entry] of modelCache) {
    if (modelCache.size <= MAX_CACHED_MODELS) break;
    if (entry.model.isDisposed()) {
      modelCache.delete(k);
    } else if (!activeModels.has(entry.model)) {
      entry.model.dispose();
      modelCache.delete(k);
    }
  }
}

export function getOrCreateCachedModel(key: string, value: string): monaco.editor.ITextModel {
  let entry = modelCache.get(key);
  if (!entry || entry.model.isDisposed()) {
    entry = { model: monaco.editor.createModel(value, 'plaintext'), viewState: null };
    modelCache.set(key, entry);
    evictOldModels();
  } else {
    // Refresh LRU position.
    modelCache.delete(key);
    modelCache.set(key, entry);
    if (entry.model.getValue() !== value) {
      entry.model.pushEditOperations([], [{ range: entry.model.getFullModelRange(), text: value }], () => null);
    }
  }
  return entry.model;
}

export function editorOptions(fontSize: number, theme: ThemeMode, wrap: boolean): monaco.editor.IStandaloneEditorConstructionOptions {
  return {
    fontFamily: "'IBM Plex Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
    fontSize, wordWrap: wrap ? 'on' : 'off', fixedOverflowWidgets: true,
    scrollBeyondLastLine: true, renderWhitespace: 'selection', minimap: { enabled: false },
    theme: THEMES[theme === 'dark' ? 'dark' : 'light'],
  };
}

export function followSize(el: HTMLElement, editor: monaco.editor.IStandaloneCodeEditor | monaco.editor.IStandaloneDiffEditor) {
  const observer = new ResizeObserver(() => {
    editor.layout({ width: el.clientWidth, height: el.clientHeight });
    const editors = 'getModifiedEditor' in editor ? [editor.getOriginalEditor(), editor.getModifiedEditor()] : [editor];
    for (const each of editors) each.render(true);
  });
  observer.observe(el);
  return observer;
}

export function bindSaveAndChange(
  editor: monaco.editor.IStandaloneCodeEditor,
  syncingRef: RefObject<boolean>,
  cbRef: RefObject<{ onSave: () => void; onChange: (next: string) => void }>,
): monaco.IDisposable {
  // Use disposable onKeyDown instead of addCommand(), which permanently leaks
  // closures capturing the editor instance in Monaco's global CommandsRegistry.
  const keySub = editor.onKeyDown((e) => {
    if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.keyCode === monaco.KeyCode.KeyS) {
      e.preventDefault();
      e.stopPropagation();
      cbRef.current.onSave();
    }
  });
  const changeSub = editor.onDidChangeModelContent(() => {
    if (!syncingRef.current) { const m = editor.getModel(); if (m) cbRef.current.onChange(m.getValue()); }
  });
  return {
    dispose() {
      keySub.dispose();
      changeSub.dispose();
    },
  };
}

export interface BaseMonacoProps {
  threadId: string; filePath: string; chosenLanguage: string | undefined; theme: ThemeMode;
  readOnly: boolean; fontSize: number; wordWrap: boolean;
  onChange: (next: string) => void; onSave: () => void;
  onZoom: (step: -1 | 0 | 1) => void; onLanguageName: (name: string) => void;
}

export function useMonacoHost<P extends BaseMonacoProps>(props: P) {
  const hostRef = useRef<HTMLDivElement>(null);
  const syncingRef = useRef(false);
  const cbRef = useRef(props);
  useEffect(() => { cbRef.current = props; });
  useTextZoom(hostRef, props.onZoom);
  useEffect(() => {
    currentShade = props.theme === 'dark' ? 'dark' : 'light';
    void themesReady.then(() => monaco.editor.setTheme(THEMES[currentShade]));
  }, [props.theme]);
  return { hostRef, syncingRef, cbRef };
}
