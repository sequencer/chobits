interface EditorTabs {
  openTabsByThread: Record<string, string[]>;
  activeFileByThread: Record<string, string | null>;
  previewTabByThread: Record<string, string | null>;
}

export type EditorTabAction = { threadId: string } & (
  | { type: 'open'; path: string; preview?: boolean }
  | { type: 'pin'; path: string }
  | { type: 'reorder'; path: string; toIndex: number }
  | { type: 'close'; paths: readonly string[] }
  | { type: 'rename'; from: string; to: string }
);

export function initialEditorTabs(initial: { threadId: string; file: string } | null): EditorTabs {
  return {
    openTabsByThread: initial ? { [initial.threadId]: [initial.file] } : {},
    activeFileByThread: initial ? { [initial.threadId]: initial.file } : {},
    previewTabByThread: {},
  };
}

export function remapPath(path: string, from: string, to: string): string {
  return path === from || path.startsWith(from + '/') ? to + path.slice(from.length) : path;
}

export function editorTabsReducer(state: EditorTabs, action: EditorTabAction): EditorTabs {
  const { threadId } = action;
  const current = state.openTabsByThread[threadId] ?? [];
  let tabs = current;
  let active = state.activeFileByThread[threadId] ?? null;
  let preview = state.previewTabByThread[threadId] ?? null;

  switch (action.type) {
    case 'open':
      active = action.path;
      if (!tabs.includes(active)) {
        tabs = action.preview && preview && tabs.includes(preview)
          ? tabs.map((path) => path === preview ? action.path : path)
          : [...tabs, active];
        if (action.preview) preview = active;
      }
      if (!action.preview && active === preview) preview = null;
      break;
    case 'pin':
      if (preview !== action.path) return state;
      preview = null;
      break;
    case 'reorder': {
      const from = tabs.indexOf(action.path);
      if (from < 0 || from === action.toIndex) return state;
      tabs = tabs.slice();
      tabs.splice(from, 1);
      tabs.splice(Math.max(0, action.toIndex), 0, action.path);
      break;
    }
    case 'close': {
      const closing = new Set(action.paths);
      tabs = current.filter((path) => !closing.has(path));
      if (tabs.length === current.length) return state;
      if (active && closing.has(active)) {
        const index = current.indexOf(active);
        active = current.slice(0, index).reverse().find((path) => !closing.has(path)) ?? tabs[0] ?? null;
      }
      if (preview && closing.has(preview)) preview = null;
      break;
    }
    case 'rename': {
      const rename = (path: string) => remapPath(path, action.from, action.to);
      if (!current.some((path) => rename(path) !== path)) return state;
      tabs = current.map(rename);
      if (active) active = rename(active);
      if (preview) preview = rename(preview);
      break;
    }
  }

  const { openTabsByThread, activeFileByThread, previewTabByThread } = state;
  return {
    openTabsByThread: tabs === current ? openTabsByThread : { ...openTabsByThread, [threadId]: tabs },
    activeFileByThread: active === (activeFileByThread[threadId] ?? null)
      ? activeFileByThread : { ...activeFileByThread, [threadId]: active },
    previewTabByThread: preview === (previewTabByThread[threadId] ?? null)
      ? previewTabByThread : { ...previewTabByThread, [threadId]: preview },
  };
}
