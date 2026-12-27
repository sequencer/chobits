import { describe, expect, it } from 'vitest';
import { UNCATEGORIZED_PROJECT_ID } from '../types/models';
import { editorTabsReducer, initialEditorTabs } from './editorTabs';
import { navigationReducer } from './studioNavigation';

describe('editor tabs', () => {
  const threadId = 'A';
  const initial = initialEditorTabs({ threadId, file: 'first' });

  it('replaces previews, pins edited tabs and leaves other threads untouched', () => {
    const preview = editorTabsReducer(initial, { type: 'open', threadId, path: 'second', preview: true });
    const next = editorTabsReducer(preview, { type: 'open', threadId, path: 'src/file', preview: true });
    expect(preview.openTabsByThread.A).toEqual(['first', 'second']);
    expect(next.openTabsByThread.A).toEqual(['first', 'src/file']);
    const renamed = editorTabsReducer(next, { type: 'rename', threadId, from: 'src', to: 'lib' });
    expect(renamed.previewTabByThread.A).toBe('lib/file');
    expect(renamed.activeFileByThread.A).toBe('lib/file');
    const pinned = editorTabsReducer(renamed, { type: 'pin', threadId, path: 'lib/file' });
    const other = editorTabsReducer(pinned, { type: 'open', threadId: 'B', path: 'third' });
    expect(other.openTabsByThread.A).toEqual(['first', 'lib/file']);
    expect(other.previewTabByThread.A).toBeNull();
    expect(other.activeFileByThread.B).toBe('third');
  });

  it('closes multiple tabs and resolves the active file and preview atomically', () => {
    const second = editorTabsReducer(initial, { type: 'open', threadId, path: 'second' });
    const third = editorTabsReducer(second, { type: 'open', threadId, path: 'third', preview: true });
    const close = { type: 'close', threadId, paths: ['second', 'third'] } as const;
    const result = editorTabsReducer(third, close);
    expect(result.activeFileByThread.A).toBe('first');
    expect(result.previewTabByThread.A).toBeNull();
    expect(result.openTabsByThread.A).toEqual(['first']);
    expect(editorTabsReducer(third, close)).toEqual(result);
    expect(editorTabsReducer(result, { type: 'close', threadId, paths: ['first'] }).activeFileByThread.A).toBeNull();
  });
});

describe('navigation', () => {
  const wiki = { centerView: 'project-wiki', activeProjectId: 'p' } as const;
  it('leaves the wiki if its project disappears', () => {
    expect(navigationReducer(wiki, { type: 'refreshProjects', projects: [{ id: 'p' }] })).toBe(wiki);
    expect(navigationReducer(wiki, { type: 'refreshProjects', projects: [] })).toEqual({
      centerView: 'project', activeProjectId: UNCATEGORIZED_PROJECT_ID,
    });
  });
  it('does not reselect a project after navigating away before a response', () => {
    const thread = navigationReducer(wiki, { type: 'navigate', view: 'thread' });
    expect(thread.activeProjectId).toBeNull();
    expect(navigationReducer(thread, { type: 'replaceProject', from: 'p', to: 'saved' })).toBe(thread);
  });
});
