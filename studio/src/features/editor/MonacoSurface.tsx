import { useEffect, useLayoutEffect, useRef, type RefObject } from 'react';
import * as monaco from 'monaco-editor/editor/editor.api';
import 'monaco-editor/features/register.all';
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

/* Carbon White & Gray 100 surface frames for Monaco canvas theming */
const FRAME = {
  light: { background: '#ffffff', gutter: '#ffffff', line: '#f4f4f4' },
  dark: { background: '#161616', gutter: '#161616', line: '#262626' },
};

async function defineThemes() {
  const engine = await loadThemes();
  for (const shade of ['light', 'dark'] as const) {
    const theme = textmateThemeToMonacoTheme(
      engine.getTheme(THEMES[shade]),
    ) as unknown as monaco.editor.IStandaloneThemeData;
    const frame = FRAME[shade];
    monaco.editor.defineTheme(THEMES[shade], {
      ...theme,
      colors: {
        ...theme.colors,
        'editor.background': frame.background,
        'editorGutter.background': frame.gutter,
        'minimap.background': frame.background,
        'editorStickyScroll.background': frame.background,
        'editor.lineHighlightBackground': frame.line,
        'editor.lineHighlightBorder': frame.line,
      },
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
  if (!monaco.languages.getLanguages().some((known) => known.id === id)) {
    monaco.languages.register({ id });
  }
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
  return [{ id: 'plaintext', name: 'Plain text' }, ...grammars()].sort((a, b) =>
    a.name.localeCompare(b.name),
  );
}

function languageName(id: string): string {
  if (id === 'plaintext') return 'Plain text';
  return (
    grammars().find((grammar) => grammar.id === id)?.name ??
    monaco.languages.getLanguages().find((known) => known.id === id)?.aliases?.[0] ??
    id
  );
}

const highlighting = new WeakMap<monaco.editor.ITextModel, number>();
let highlightings = 0;

function highlightAs(
  models: readonly (monaco.editor.ITextModel | undefined)[],
  name: string,
  chosen: string | undefined,
  named?: (name: string) => void,
) {
  const asked = ++highlightings;
  for (const model of models) if (model) highlighting.set(model, asked);
  void languageFor(name, chosen).then((id) => {
    const current = models.filter(
      (model) => model && !model.isDisposed() && highlighting.get(model) === asked,
    );
    for (const model of current) monaco.editor.setModelLanguage(model!, id);
    if (current.length) named?.(languageName(id));
  });
}

interface CachedModel {
  model: monaco.editor.ITextModel;
  viewState: monaco.editor.ICodeEditorViewState | null;
}

const modelCache = new Map<string, CachedModel>();

function getOrCreateCachedModel(key: string, value: string): monaco.editor.ITextModel {
  let entry = modelCache.get(key);
  if (!entry || entry.model.isDisposed()) {
    const model = monaco.editor.createModel(value, 'plaintext');
    entry = { model, viewState: null };
    modelCache.set(key, entry);
  } else if (entry.model.getValue() !== value) {
    entry.model.pushEditOperations(
      [],
      [{ range: entry.model.getFullModelRange(), text: value }],
      () => null,
    );
  }
  return entry.model;
}

function editorOptions(fontSize: number, theme: ThemeMode, wrap: boolean) {
  return {
    fontFamily: "'IBM Plex Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
    fontSize,
    wordWrap: wrap ? 'on' : 'off',
    fixedOverflowWidgets: true,
    scrollBeyondLastLine: true,
    renderWhitespace: 'selection',
    minimap: { enabled: false },
    theme: THEMES[theme === 'dark' ? 'dark' : 'light'],
  } satisfies monaco.editor.IStandaloneEditorConstructionOptions;
}

function followSize(
  element: HTMLElement,
  editor: monaco.editor.IStandaloneCodeEditor | monaco.editor.IStandaloneDiffEditor,
) {
  const observer = new ResizeObserver(() => {
    editor.layout({ width: element.clientWidth, height: element.clientHeight });
    const editors =
      'getModifiedEditor' in editor
        ? [editor.getOriginalEditor(), editor.getModifiedEditor()]
        : [editor];
    for (const each of editors) each.render(true);
  });
  observer.observe(element);
  return observer;
}

function useMonacoTheme(theme: ThemeMode) {
  useEffect(() => {
    currentShade = theme === 'dark' ? 'dark' : 'light';
    void themesReady.then(() => monaco.editor.setTheme(THEMES[currentShade]));
  }, [theme]);
}

export interface CompareControls {
  next(): void;
  previous(): void;
}

export interface MonacoSurfaceProps {
  threadId: string;
  filePath: string;
  value: string;
  chosenLanguage: string | undefined;
  theme: ThemeMode;
  readOnly: boolean;
  fontSize: number;
  wordWrap: boolean;
  onChange: (next: string) => void;
  onSave: () => void;
  onWrapToggle: () => void;
  onZoom: (step: -1 | 0 | 1) => void;
  onCursorChange: (pos: { lineNumber: number; column: number; selectedLength: number }) => void;
  onLanguageName: (name: string) => void;
  onIndentation: (label: string) => void;
  onEol: (eol: 'LF' | 'CRLF') => void;
}

/** Full Monaco editor surface with IBM Plex Mono, Shiki highlighting, model caching, and zoom. */
export function MonacoSurface({
  threadId,
  filePath,
  value,
  chosenLanguage,
  theme,
  readOnly,
  fontSize,
  wordWrap,
  onChange,
  onSave,
  onWrapToggle,
  onZoom,
  onCursorChange,
  onLanguageName,
  onIndentation,
  onEol,
}: MonacoSurfaceProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  useTextZoom(hostRef, onZoom);

  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | undefined>(undefined);
  const shownKeyRef = useRef<string | undefined>(undefined);
  const syncingRef = useRef(false);

  const callbacksRef = useRef({
    onChange,
    onSave,
    onWrapToggle,
    onCursorChange,
    onLanguageName,
    onIndentation,
    onEol,
  });
  useEffect(() => {
    callbacksRef.current = {
      onChange,
      onSave,
      onWrapToggle,
      onCursorChange,
      onLanguageName,
      onIndentation,
      onEol,
    };
  });

  const initialRef = useRef({ fontSize, theme, wordWrap, readOnly });
  useMonacoTheme(theme);

  useLayoutEffect(() => {
    const element = hostRef.current;
    if (!element) return;

    const made = monaco.editor.create(element, {
      ...editorOptions(
        initialRef.current.fontSize,
        initialRef.current.theme,
        initialRef.current.wordWrap,
      ),
      readOnly: initialRef.current.readOnly,
    });
    editorRef.current = made;
    const sized = followSize(element, made);

    made.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => {
      callbacksRef.current.onSave();
    });
    made.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.KeyP, () => {
      made.trigger('keyboard', 'editor.action.quickCommand', null);
    });
    made.addAction({
      id: 'chobits.toggleWordWrap',
      label: 'View: Toggle Word Wrap',
      keybindings: [monaco.KeyMod.Alt | monaco.KeyCode.KeyZ],
      run: () => callbacksRef.current.onWrapToggle(),
    });

    const reportCursor = () => {
      const pos = made.getPosition();
      const model = made.getModel();
      const selection = made.getSelection();
      const selectedLength =
        model && selection && !selection.isEmpty() ? model.getValueInRange(selection).length : 0;
      if (pos) {
        callbacksRef.current.onCursorChange({
          lineNumber: pos.lineNumber,
          column: pos.column,
          selectedLength,
        });
      }
    };

    const cursorSub = made.onDidChangeCursorPosition(reportCursor);
    const selectionSub = made.onDidChangeCursorSelection(reportCursor);
    const changeSub = made.onDidChangeModelContent(() => {
      if (syncingRef.current) return;
      const model = made.getModel();
      if (model) {
        callbacksRef.current.onChange(model.getValue());
      }
    });

    void document.fonts?.ready.then(() => monaco.editor.remeasureFonts());

    return () => {
      if (shownKeyRef.current) {
        const entry = modelCache.get(shownKeyRef.current);
        if (entry) entry.viewState = made.saveViewState();
      }
      cursorSub.dispose();
      selectionSub.dispose();
      changeSub.dispose();
      sized.disconnect();
      shownKeyRef.current = undefined;
      made.setModel(null);
      made.dispose();
      editorRef.current = undefined;
    };
  }, []);

  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;

    const key = `${threadId}::${filePath}`;
    if (shownKeyRef.current && shownKeyRef.current !== key) {
      const prev = modelCache.get(shownKeyRef.current);
      if (prev) prev.viewState = made.saveViewState();
    }

    syncingRef.current = true;
    const model = getOrCreateCachedModel(key, value);
    if (made.getModel() !== model) {
      made.setModel(model);
      const cached = modelCache.get(key);
      if (cached?.viewState) {
        try {
          made.restoreViewState(cached.viewState);
        } catch {
          // Ignore stale viewState
        }
      }
    }
    syncingRef.current = false;
    shownKeyRef.current = key;

    const pos = made.getPosition();
    if (pos) {
      callbacksRef.current.onCursorChange({
        lineNumber: pos.lineNumber,
        column: pos.column,
        selectedLength: 0,
      });
    }

    const tellLang = () =>
      callbacksRef.current.onLanguageName(languageName(model.getLanguageId()));
    tellLang();
    const langSub = model.onDidChangeLanguage(tellLang);

    const tellIndent = () => {
      const opts = model.getOptions();
      callbacksRef.current.onIndentation(
        opts.insertSpaces ? `Spaces: ${opts.tabSize}` : `Tab size: ${opts.tabSize}`,
      );
      callbacksRef.current.onEol(model.getEOL() === '\r\n' ? 'CRLF' : 'LF');
    };
    tellIndent();
    const optsSub = model.onDidChangeOptions(tellIndent);

    return () => {
      langSub.dispose();
      optsSub.dispose();
    };
  }, [threadId, filePath, value]);

  useEffect(() => {
    const key = `${threadId}::${filePath}`;
    const entry = modelCache.get(key);
    if (!entry || entry.model.isDisposed()) return;
    highlightAs([entry.model], basename(filePath), chosenLanguage, (name) =>
      callbacksRef.current.onLanguageName(name),
    );
  }, [threadId, filePath, chosenLanguage]);

  useEffect(() => {
    editorRef.current?.updateOptions({
      readOnly,
      fontSize,
      wordWrap: wordWrap ? 'on' : 'off',
    });
  }, [readOnly, fontSize, wordWrap]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco" />;
}

export interface MonacoCompareProps {
  threadId: string;
  filePath: string;
  original: string;
  modifiedValue: string;
  fileExists: boolean;
  chosenLanguage: string | undefined;
  theme: ThemeMode;
  readOnly: boolean;
  fontSize: number;
  wordWrap: boolean;
  sideBySide: boolean;
  controlsRef: RefObject<CompareControls | null>;
  onChange: (next: string) => void;
  onSave: () => void;
  onZoom: (step: -1 | 0 | 1) => void;
  onStats: (added: number, removed: number) => void;
  onLanguageName: (name: string) => void;
}

/** Side-by-side / inline Monaco DiffEditor against Git HEAD snapshot. */
export function MonacoCompareSurface({
  threadId,
  filePath,
  original,
  modifiedValue,
  fileExists,
  chosenLanguage,
  theme,
  readOnly,
  fontSize,
  wordWrap,
  sideBySide,
  controlsRef,
  onChange,
  onSave,
  onZoom,
  onStats,
  onLanguageName,
}: MonacoCompareProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  useTextZoom(hostRef, onZoom);

  const editorRef = useRef<monaco.editor.IStandaloneDiffEditor | undefined>(undefined);
  const syncingRef = useRef(false);
  const callbacksRef = useRef({ onChange, onSave, onStats, onLanguageName });
  useEffect(() => {
    callbacksRef.current = { onChange, onSave, onStats, onLanguageName };
  });

  const initialRef = useRef({ fontSize, theme, wordWrap, sideBySide, readOnly, fileExists });
  useMonacoTheme(theme);

  useLayoutEffect(() => {
    const element = hostRef.current;
    if (!element) return;

    const made = monaco.editor.createDiffEditor(element, {
      ...editorOptions(
        initialRef.current.fontSize,
        initialRef.current.theme,
        initialRef.current.wordWrap,
      ),
      originalEditable: false,
      renderSideBySide: initialRef.current.sideBySide,
      useInlineViewWhenSpaceIsLimited: true,
      renderSideBySideInlineBreakpoint: 560,
      hideUnchangedRegions: { enabled: true },
    });
    editorRef.current = made;

    const modEditor = made.getModifiedEditor();
    modEditor.updateOptions({
      readOnly: initialRef.current.readOnly || !initialRef.current.fileExists,
    });
    modEditor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => {
      callbacksRef.current.onSave();
    });

    const changeSub = modEditor.onDidChangeModelContent(() => {
      if (syncingRef.current) return;
      const model = modEditor.getModel();
      if (model) callbacksRef.current.onChange(model.getValue());
    });

    const counted = made.onDidUpdateDiff(() => {
      let added = 0;
      let removed = 0;
      for (const change of made.getLineChanges() ?? []) {
        if (change.modifiedEndLineNumber) {
          added += change.modifiedEndLineNumber - change.modifiedStartLineNumber + 1;
        }
        if (change.originalEndLineNumber) {
          removed += change.originalEndLineNumber - change.originalStartLineNumber + 1;
        }
      }
      callbacksRef.current.onStats(added, removed);
    });

    const sized = followSize(element, made);

    return () => {
      counted.dispose();
      changeSub.dispose();
      sized.disconnect();
      if (editorRef.current === made) {
        made.setModel(null);
      }
      made.dispose();
      editorRef.current = undefined;
    };
  }, []);

  useEffect(() => {
    controlsRef.current = {
      next: () => editorRef.current?.goToDiff('next'),
      previous: () => editorRef.current?.goToDiff('previous'),
    };
    return () => {
      controlsRef.current = null;
    };
  }, [controlsRef]);

  const modelsRef = useRef<monaco.editor.ITextModel[]>([]);
  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;

    const left = monaco.editor.createModel(original, 'plaintext');
    let disposableRight: monaco.editor.ITextModel | undefined;
    let right: monaco.editor.ITextModel;

    syncingRef.current = true;
    if (fileExists) {
      right = getOrCreateCachedModel(`${threadId}::${filePath}`, modifiedValue);
    } else {
      disposableRight = monaco.editor.createModel(modifiedValue, 'plaintext');
      right = disposableRight;
    }
    modelsRef.current = [left, right];
    made.setModel({ original: left, modified: right });
    syncingRef.current = false;

    return () => {
      if (editorRef.current === made) {
        made.setModel(null);
      }
      modelsRef.current = [];
      left.dispose();
      disposableRight?.dispose();
    };
  }, [threadId, filePath, original, fileExists, modifiedValue]);

  useLayoutEffect(() => {
    highlightAs(modelsRef.current, basename(filePath), chosenLanguage, (name) =>
      callbacksRef.current.onLanguageName(name),
    );
  }, [threadId, filePath, original, modifiedValue, chosenLanguage]);

  useEffect(() => {
    editorRef.current?.updateOptions({
      fontSize,
      wordWrap: wordWrap ? 'on' : 'off',
      renderSideBySide: sideBySide,
    });
    editorRef.current?.getModifiedEditor().updateOptions({
      readOnly: readOnly || !fileExists,
    });
  }, [fontSize, wordWrap, sideBySide, readOnly, fileExists]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco-diff" />;
}
