import { memo, useEffect, useLayoutEffect, useRef } from 'react';
import { basename } from '../../files/paths';
import { grammars } from './highlighter';
import type { LanguageOptionInfo } from './LanguagePicker';
import {
  bindSaveAndChange,
  editorOptions,
  followSize,
  getOrCreateCachedModel,
  highlightAs,
  languageName,
  modelCache,
  monaco,
  useMonacoHost,
  type BaseMonacoProps,
} from './monacoShared';

export function listEditorLanguages(): LanguageOptionInfo[] {
  return [{ id: 'plaintext', name: 'Plain text' }, ...grammars()].sort((a, b) => a.name.localeCompare(b.name));
}

export interface MonacoSurfaceProps extends BaseMonacoProps {
  value: string; onWrapToggle: () => void;
  onCursorChange: (pos: { lineNumber: number; column: number; selectedLength: number }) => void;
  onIndentation: (label: string) => void; onEol: (eol: 'LF' | 'CRLF') => void;
}

/** Full Monaco editor surface with IBM Plex Mono, Shiki highlighting, model caching, and zoom. */
export const MonacoSurface = memo(function MonacoSurface(props: MonacoSurfaceProps) {
  const { threadId, filePath, value, chosenLanguage, theme, readOnly, fontSize, wordWrap } = props;
  const { hostRef, syncingRef, cbRef } = useMonacoHost(props);
  const editorRef = useRef<monaco.editor.IStandaloneCodeEditor | undefined>(undefined);
  const shownKeyRef = useRef<string | undefined>(undefined);
  const initRef = useRef({ fontSize, theme, wordWrap, readOnly });
  const valueRef = useRef(value);
  useLayoutEffect(() => {
    valueRef.current = value;
  }, [value]);

  useLayoutEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const made = monaco.editor.create(el, { ...editorOptions(initRef.current.fontSize, initRef.current.theme, initRef.current.wordWrap), readOnly: initRef.current.readOnly });
    editorRef.current = made;
    const sized = followSize(el, made);

    const reportCursor = () => {
      const pos = made.getPosition();
      const model = made.getModel();
      const sel = made.getSelection();
      if (pos) cbRef.current.onCursorChange({ lineNumber: pos.lineNumber, column: pos.column, selectedLength: model && sel && !sel.isEmpty() ? model.getValueInRange(sel).length : 0 });
    };
    const subs: monaco.IDisposable[] = [
      made.onDidChangeCursorPosition(reportCursor),
      made.onDidChangeCursorSelection(reportCursor),
      made.onKeyDown((e) => {
        if ((e.ctrlKey || e.metaKey) && e.shiftKey && !e.altKey && e.keyCode === monaco.KeyCode.KeyP) {
          e.preventDefault();
          e.stopPropagation();
          made.trigger('keyboard', 'editor.action.quickCommand', null);
        }
      }),
      made.addAction({
        id: 'chobits.toggleWordWrap',
        label: 'View: Toggle Word Wrap',
        keybindings: [monaco.KeyMod.Alt | monaco.KeyCode.KeyZ],
        run: () => cbRef.current.onWrapToggle(),
      }),
      bindSaveAndChange(made, syncingRef, cbRef),
    ];
    void document.fonts?.ready.then(() => {
      if (editorRef.current === made) monaco.editor.remeasureFonts();
    });

    return () => {
      const entry = shownKeyRef.current ? modelCache.get(shownKeyRef.current) : undefined;
      if (entry) entry.viewState = made.saveViewState();
      subs.forEach((s) => s.dispose());
      sized.disconnect(); shownKeyRef.current = undefined;
      made.setModel(null); made.dispose(); editorRef.current = undefined;
    };
  }, [cbRef, hostRef, syncingRef]);

  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;
    const key = `${threadId}::${filePath}`;
    if (shownKeyRef.current && shownKeyRef.current !== key) { const prev = modelCache.get(shownKeyRef.current); if (prev) prev.viewState = made.saveViewState(); }
    syncingRef.current = true;
    const model = getOrCreateCachedModel(key, valueRef.current);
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
  }, [cbRef, threadId, filePath, syncingRef]);

  useLayoutEffect(() => {
    const entry = modelCache.get(`${threadId}::${filePath}`);
    if (!entry || entry.model.isDisposed() || entry.model.getValue() === value) return;
    syncingRef.current = true;
    entry.model.pushEditOperations([], [{ range: entry.model.getFullModelRange(), text: value }], () => null);
    syncingRef.current = false;
  }, [threadId, filePath, value, syncingRef]);

  useEffect(() => {
    const entry = modelCache.get(`${threadId}::${filePath}`);
    if (entry && !entry.model.isDisposed()) highlightAs([entry.model], basename(filePath), chosenLanguage, (n) => cbRef.current.onLanguageName(n));
  }, [cbRef, threadId, filePath, chosenLanguage]);

  useEffect(() => { editorRef.current?.updateOptions({ readOnly, fontSize, wordWrap: wordWrap ? 'on' : 'off' }); }, [readOnly, fontSize, wordWrap]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco" />;
});
