import { memo, useEffect, useLayoutEffect, useRef, type RefObject } from 'react';
import 'monaco-editor/editor/browser/widget/diffEditor/diffEditor.contribution';
import { basename } from '../../files/paths';
import {
  editorOptions,
  followSize,
  getOrCreateCachedModel,
  highlightAs,
  monaco,
  useMonacoHost,
  type BaseMonacoProps,
} from './monacoShared';

export interface CompareControls { next(): void; previous(): void; }

export interface MonacoCompareProps extends BaseMonacoProps {
  original: string; modifiedValue: string; fileExists: boolean; sideBySide: boolean;
  controlsRef: RefObject<CompareControls | null>; onStats: (added: number, removed: number) => void;
}

/** Read-only side-by-side / inline Monaco DiffEditor against Git HEAD snapshot (lazy chunk). */
export const MonacoCompareSurface = memo(function MonacoCompareSurface(props: MonacoCompareProps) {
  const { threadId, filePath, original, modifiedValue, fileExists, chosenLanguage, theme, fontSize, wordWrap, sideBySide, controlsRef } = props;
  const { hostRef, cbRef } = useMonacoHost(props);
  const editorRef = useRef<monaco.editor.IStandaloneDiffEditor | undefined>(undefined);
  const modelsRef = useRef<monaco.editor.ITextModel[]>([]);
  const initRef = useRef({ fontSize, theme, wordWrap, sideBySide });
  const modifiedValueRef = useRef(modifiedValue);
  useLayoutEffect(() => {
    modifiedValueRef.current = modifiedValue;
  }, [modifiedValue]);

  useLayoutEffect(() => {
    const el = hostRef.current;
    if (!el) return;
    const made = monaco.editor.createDiffEditor(el, {
      ...editorOptions(initRef.current.fontSize, initRef.current.theme, initRef.current.wordWrap),
      readOnly: true,
      originalEditable: false,
      renderSideBySide: initRef.current.sideBySide,
      useInlineViewWhenSpaceIsLimited: true,
      renderSideBySideInlineBreakpoint: 560,
      hideUnchangedRegions: { enabled: true },
    });
    editorRef.current = made;
    made.getModifiedEditor().updateOptions({ readOnly: true });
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
      counted.dispose(); sized.disconnect();
      if (editorRef.current === made) made.setModel(null);
      made.dispose(); editorRef.current = undefined;
    };
  }, [cbRef, hostRef]);

  useEffect(() => {
    controlsRef.current = { next: () => editorRef.current?.goToDiff('next'), previous: () => editorRef.current?.goToDiff('previous') };
    return () => { controlsRef.current = null; };
  }, [controlsRef]);

  useLayoutEffect(() => {
    const made = editorRef.current;
    if (!made) return;
    const left = monaco.editor.createModel(original, 'plaintext');
    const disposableRight = fileExists ? undefined : monaco.editor.createModel(modifiedValueRef.current, 'plaintext');
    const right = disposableRight ?? getOrCreateCachedModel(`${threadId}::${filePath}`, modifiedValueRef.current);
    modelsRef.current = [left, right];
    made.setModel({ original: left, modified: right });

    return () => {
      if (editorRef.current === made) made.setModel(null);
      modelsRef.current = [];
      left.dispose(); disposableRight?.dispose();
    };
  }, [threadId, filePath, original, fileExists]);

  useLayoutEffect(() => {
    const right = modelsRef.current[1];
    if (!right || right.isDisposed() || right.getValue() === modifiedValue) return;
    right.pushEditOperations([], [{ range: right.getFullModelRange(), text: modifiedValue }], () => null);
  }, [modifiedValue]);

  useLayoutEffect(() => {
    highlightAs(modelsRef.current, basename(filePath), chosenLanguage, (n) => cbRef.current.onLanguageName(n));
  }, [cbRef, threadId, filePath, original, fileExists, chosenLanguage]);

  useEffect(() => {
    editorRef.current?.updateOptions({ readOnly: true, fontSize, wordWrap: wordWrap ? 'on' : 'off', renderSideBySide: sideBySide });
    editorRef.current?.getModifiedEditor().updateOptions({ readOnly: true });
  }, [fontSize, wordWrap, sideBySide]);

  return <div ref={hostRef} className="cb-editor-surface" data-surface="monaco-diff" />;
});
