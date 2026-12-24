import { memo, useEffect, useLayoutEffect, useRef, type RefObject } from 'react';
import * as monaco from 'monaco-editor/editor/editor.api';
// Register only interactive code/diff editing contributions (omitting LSP-only features
// like codelens, rename, referenceSearch, documentSymbols, semanticTokens, inlineCompletions).
import 'monaco-editor/features/codicon/register';
import 'monaco-editor/editor/browser/widget/codeEditor/codeEditorWidget';
import 'monaco-editor/editor/browser/widget/diffEditor/diffEditor.contribution';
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
import { basename, language as detectLanguageId } from '../../files/paths';
import type { ThemeMode } from '../../types/models';
import { grammars, loadGrammar, loadThemes } from './highlighter';
import type { LanguageOptionInfo } from './LanguagePicker';
import { useTextZoom } from './textZoom';

if (typeof self !== 'undefined' && !self.MonacoEnvironment) {
  self.MonacoEnvironment = { getWorker: () => new EditorWorker() };
}

const THEMES = { light: 'github-light-default', dark: 'github-dark' } as const;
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

export function listEditorLanguages(): LanguageOptionInfo[] {
  return [{ id: 'plaintext', name: 'Plain text' }, ...grammars()].sort((a, b) => a.name.localeCompare(b.name));
}

function languageName(id: string): string {
  if (id === 'plaintext') return 'Plain text';
  return grammars().find((g) => g.id === id)?.name ?? monaco.languages.getLanguages().find((k) => k.id === id)?.aliases?.[0] ?? id;
}

const highlighting = new WeakMap<monaco.editor.ITextModel, number>();
let highlightSeq = 0;

function highlightAs(models: readonly (monaco.editor.ITextModel | undefined)[], name: string, chosen: string | undefined, named?: (name: string) => void) {
  const asked = ++highlightSeq;
  for (const m of models) if (m) highlighting.set(m, asked);
  void languageFor(name, chosen).then((id) => {
    const active = models.filter((m) => m && !m.isDisposed() && highlighting.get(m) === asked);
    for (const m of active) monaco.editor.setModelLanguage(m!, id);
    if (active.length) named?.(languageName(id));
  });
}

const modelCache = new Map<string, { model: monaco.editor.ITextModel; viewState: monaco.editor.ICodeEditorViewState | null }>();

function getOrCreateCachedModel(key: string, value: string): monaco.editor.ITextModel {
  let entry = modelCache.get(key);
  if (!entry || entry.model.isDisposed()) {
    entry = { model: monaco.editor.createModel(value, 'plaintext'), viewState: null };
    modelCache.set(key, entry);
  } else if (entry.model.getValue() !== value) {
    entry.model.pushEditOperations([], [{ range: entry.model.getFullModelRange(), text: value }], () => null);
  }
  return entry.model;
}

function editorOptions(fontSize: number, theme: ThemeMode, wrap: boolean): monaco.editor.IStandaloneEditorConstructionOptions {
  return {
    fontFamily: "'IBM Plex Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
    fontSize, wordWrap: wrap ? 'on' : 'off', fixedOverflowWidgets: true,
    scrollBeyondLastLine: true, renderWhitespace: 'selection', minimap: { enabled: false },
    theme: THEMES[theme === 'dark' ? 'dark' : 'light'],
  };
}

function followSize(el: HTMLElement, editor: monaco.editor.IStandaloneCodeEditor | monaco.editor.IStandaloneDiffEditor) {
  const observer = new ResizeObserver(() => {
    editor.layout({ width: el.clientWidth, height: el.clientHeight });
    const editors = 'getModifiedEditor' in editor ? [editor.getOriginalEditor(), editor.getModifiedEditor()] : [editor];
    for (const each of editors) each.render(true);
  });
  observer.observe(el);
  return observer;
}

function bindSaveAndChange(
  editor: monaco.editor.IStandaloneCodeEditor,
  syncingRef: RefObject<boolean>,
  cbRef: RefObject<{ onSave: () => void; onChange: (next: string) => void }>,
) {
  editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => cbRef.current.onSave());
  return editor.onDidChangeModelContent(() => {
    if (!syncingRef.current) { const m = editor.getModel(); if (m) cbRef.current.onChange(m.getValue()); }
  });
}

function useMonacoHost<P extends BaseMonacoProps>(props: P) {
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

export interface CompareControls { next(): void; previous(): void; }

interface BaseMonacoProps {
  threadId: string; filePath: string; chosenLanguage: string | undefined; theme: ThemeMode;
  readOnly: boolean; fontSize: number; wordWrap: boolean;
  onChange: (next: string) => void; onSave: () => void;
  onZoom: (step: -1 | 0 | 1) => void; onLanguageName: (name: string) => void;
}
export interface MonacoSurfaceProps extends BaseMonacoProps {
  value: string; onWrapToggle: () => void;
  onCursorChange: (pos: { lineNumber: number; column: number; selectedLength: number }) => void;
  onIndentation: (label: string) => void; onEol: (eol: 'LF' | 'CRLF') => void;
}
export interface MonacoCompareProps extends BaseMonacoProps {
  original: string; modifiedValue: string; fileExists: boolean; sideBySide: boolean;
  controlsRef: RefObject<CompareControls | null>; onStats: (added: number, removed: number) => void;
}

/** Full Monaco editor surface with IBM Plex Mono, Shiki highlighting, model caching, and zoom. */
export const MonacoSurface = memo(function MonacoSurface(props: MonacoSurfaceProps) {
  const { threadId, filePath, value, chosenLanguage, theme, readOnly, fontSize, wordWrap } = props;
  const { hostRef, syncingRef, cbRef } = useMonacoHost(props);
  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | undefined>(undefined);
  const shownKeyRef = useRef<string | undefined>(undefined);
  const initRef = useRef({ fontSize, theme, wordWrap, readOnly });

  useLayoutEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const made = monaco.editor.create(el, { ...editorOptions(initRef.current.fontSize, initRef.current.theme, initRef.current.wordWrap), readOnly: initRef.current.readOnly });
    editorRef.current = made;
    const sized = followSize(el, made);
    made.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.KeyP, () => made.trigger('keyboard', 'editor.action.quickCommand', null));
    made.addAction({ id: 'chobits.toggleWordWrap', label: 'View: Toggle Word Wrap', keybindings: [monaco.KeyMod.Alt | monaco.KeyCode.KeyZ], run: () => cbRef.current.onWrapToggle() });

    const reportCursor = () => {
      const pos = made.getPosition();
      const model = made.getModel();
      const sel = made.getSelection();
      if (pos) cbRef.current.onCursorChange({ lineNumber: pos.lineNumber, column: pos.column, selectedLength: model && sel && !sel.isEmpty() ? model.getValueInRange(sel).length : 0 });
    };
    const subs = [made.onDidChangeCursorPosition(reportCursor), made.onDidChangeCursorSelection(reportCursor), bindSaveAndChange(made, syncingRef, cbRef)];
    void document.fonts?.ready.then(() => monaco.editor.remeasureFonts());

    return () => {
      const entry = shownKeyRef.current ? modelCache.get(shownKeyRef.current) : undefined;
      if (entry) entry.viewState = made.saveViewState();
      subs.forEach((s) => s.dispose());
      sized.disconnect(); shownKeyRef.current = undefined;
      made.setModel(null); made.dispose(); editorRef.current = undefined;
    };
  }, []);

  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;
    const key = `${threadId}::${filePath}`;
    if (shownKeyRef.current && shownKeyRef.current !== key) { const prev = modelCache.get(shownKeyRef.current); if (prev) prev.viewState = made.saveViewState(); }
    syncingRef.current = true;
    const model = getOrCreateCachedModel(key, value);
    if (made.getModel() !== model) {
      made.setModel(model);
      const cached = modelCache.get(key);
      if (cached?.viewState) { try { made.restoreViewState(cached.viewState); } catch { /* stale */ } }
    }
    syncingRef.current = false;
    shownKeyRef.current = key;

    const pos = made.getPosition();
    if (pos) cbRef.current.onCursorChange({ lineNumber: pos.lineNumber, column: pos.column, selectedLength: 0 });
    const tellLang = () => cbRef.current.onLanguageName(languageName(model.getLanguageId()));
    const tellIndent = () => {
      const opts = model.getOptions();
      cbRef.current.onIndentation(opts.insertSpaces ? `Spaces: ${opts.tabSize}` : `Tab size: ${opts.tabSize}`);
      cbRef.current.onEol(model.getEOL() === '\r\n' ? 'CRLF' : 'LF');
    };
    tellLang(); tellIndent();
    const langSub = model.onDidChangeLanguage(tellLang);
    const optsSub = model.onDidChangeOptions(tellIndent);
    return () => { langSub.dispose(); optsSub.dispose(); };
  }, [threadId, filePath, value]);

  useEffect(() => {
    const entry = modelCache.get(`${threadId}::${filePath}`);
    if (entry && !entry.model.isDisposed()) highlightAs([entry.model], basename(filePath), chosenLanguage, (n) => cbRef.current.onLanguageName(n));
  }, [threadId, filePath, chosenLanguage]);

  useEffect(() => { editorRef.current?.updateOptions({ readOnly, fontSize, wordWrap: wordWrap ? 'on' : 'off' }); }, [readOnly, fontSize, wordWrap]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco" />;
});

/** Side-by-side / inline Monaco DiffEditor against Git HEAD snapshot. */
export const MonacoCompareSurface = memo(function MonacoCompareSurface(props: MonacoCompareProps) {
  const { threadId, filePath, original, modifiedValue, fileExists, chosenLanguage, theme, readOnly, fontSize, wordWrap, sideBySide, controlsRef } = props;
  const { hostRef, syncingRef, cbRef } = useMonacoHost(props);
  const editorRef = useRef<monaco.editor.IStandaloneDiffEditor | undefined>(undefined);
  const modelsRef = useRef<monaco.editor.ITextModel[]>([]);
  const initRef = useRef({ fontSize, theme, wordWrap, sideBySide, readOnly, fileExists });

  useLayoutEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const made = monaco.editor.createDiffEditor(el, {
      ...editorOptions(initRef.current.fontSize, initRef.current.theme, initRef.current.wordWrap),
      originalEditable: false, renderSideBySide: initRef.current.sideBySide,
      useInlineViewWhenSpaceIsLimited: true, renderSideBySideInlineBreakpoint: 560, hideUnchangedRegions: { enabled: true },
    });
    editorRef.current = made;
    const modEditor = made.getModifiedEditor();
    modEditor.updateOptions({ readOnly: initRef.current.readOnly || !initRef.current.fileExists });
    const changeSub = bindSaveAndChange(modEditor, syncingRef, cbRef);
    const counted = made.onDidUpdateDiff(() => {
      let added = 0; let removed = 0;
      for (const c of made.getLineChanges() ?? []) {
        if (c.modifiedEndLineNumber) added += c.modifiedEndLineNumber - c.modifiedStartLineNumber + 1;
        if (c.originalEndLineNumber) removed += c.originalEndLineNumber - c.originalStartLineNumber + 1;
      }
      cbRef.current.onStats(added, removed);
    });
    const sized = followSize(el, made);

    return () => {
      counted.dispose(); changeSub.dispose(); sized.disconnect();
      if (editorRef.current === made) made.setModel(null);
      made.dispose(); editorRef.current = undefined;
    };
  }, []);

  useEffect(() => {
    controlsRef.current = { next: () => editorRef.current?.goToDiff('next'), previous: () => editorRef.current?.goToDiff('previous') };
    return () => { controlsRef.current = null; };
  }, [controlsRef]);

  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;
    const left = monaco.editor.createModel(original, 'plaintext');
    syncingRef.current = true;
    const disposableRight = fileExists ? undefined : monaco.editor.createModel(modifiedValue, 'plaintext');
    const right = disposableRight ?? getOrCreateCachedModel(`${threadId}::${filePath}`, modifiedValue);
    modelsRef.current = [left, right];
    made.setModel({ original: left, modified: right });
    syncingRef.current = false;

    return () => {
      if (editorRef.current === made) made.setModel(null);
      modelsRef.current = [];
      left.dispose(); disposableRight?.dispose();
    };
  }, [threadId, filePath, original, fileExists, modifiedValue]);

  useLayoutEffect(() => {
    highlightAs(modelsRef.current, basename(filePath), chosenLanguage, (n) => cbRef.current.onLanguageName(n));
  }, [threadId, filePath, original, modifiedValue, chosenLanguage]);

  useEffect(() => {
    editorRef.current?.updateOptions({ fontSize, wordWrap: wordWrap ? 'on' : 'off', renderSideBySide: sideBySide });
    editorRef.current?.getModifiedEditor().updateOptions({ readOnly: readOnly || !fileExists });
  }, [fontSize, wordWrap, sideBySide, readOnly, fileExists]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco-diff" />;
});
