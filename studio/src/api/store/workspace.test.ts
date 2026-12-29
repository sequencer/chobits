import { afterEach, describe, expect, it, vi } from 'vitest';
import type { WorkspaceFile } from '../../types/models';
import * as api from '../httpClient';
import { mergeWorkspaceFiles } from './backend';
import { createWorkspaceActions } from './workspace';

const threadId = 'thread-1';
const path = 'src/example.txt';

const metaFile = (etag: string, overrides?: Partial<WorkspaceFile>): WorkspaceFile => ({
  path,
  content: '',
  sizeBytes: 12,
  isBinary: false,
  tooLarge: false,
  contentLoaded: false,
  updatedAt: '2026-12-28T00:00:00Z',
  etag,
  ...overrides,
});

const loadedFile = (content: string, etag: string, overrides?: Partial<WorkspaceFile>): WorkspaceFile => ({
  path,
  content,
  sizeBytes: new TextEncoder().encode(content).byteLength,
  isBinary: false,
  tooLarge: false,
  contentLoaded: true,
  updatedAt: '2026-12-28T00:00:00Z',
  etag,
  ...overrides,
});

function setup(initialFiles: WorkspaceFile[] = []) {
  let files: Record<string, WorkspaceFile[]> = { [threadId]: initialFiles };
  const dispatchTabs = vi.fn();
  const setRightPanelOpen = vi.fn();
  const setRightPanelMode = vi.fn();
  const handleMutationFailure = vi.fn();
  const loadThreadWorkspace = vi.fn().mockResolvedValue(undefined);
  const actions = createWorkspaceActions({
    connected: true,
    read: () => ({
      filesByThread: files,
      gitByThread: {},
      openTabsByThread: {},
      activeFileByThread: {},
      rightPanelOpen: false,
      rightPanelMode: 'info',
    }),
    withCanTalk: () => true,
    dispatchTabs,
    setRightPanelOpen,
    setRightPanelMode,
    setFileBrowserOpenState: vi.fn(),
    setCompareFileByThread: vi.fn(),
    setLanguageOverridesByThread: vi.fn(),
    setMarkdownPreviewByThread: vi.fn(),
    setRevealFileRequest: vi.fn(),
    setEditorWordWrapState: vi.fn(),
    setCompareSideBySideState: vi.fn(),
    showThread: vi.fn(),
    setFilesByThread: (update: (previous: Record<string, WorkspaceFile[]>) => Record<string, WorkspaceFile[]>) => {
      files = update(files);
    },
    setFoldersByThread: vi.fn(),
    setGitByThread: vi.fn(),
    handleMutationFailure,
    loadThreadWorkspace,
  } as unknown as Parameters<typeof createWorkspaceActions>[0]);
  return {
    actions,
    files: () => files[threadId] ?? [],
    file: () => files[threadId]?.[0],
    dispatchTabs,
    setRightPanelOpen,
    setRightPanelMode,
    handleMutationFailure,
    loadThreadWorkspace,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => { resolve = resolvePromise; });
  return { promise, resolve };
}

afterEach(() => vi.restoreAllMocks());

describe('workspace read-only state and mutations', () => {
  it('merges metadata-only listings preserving clean loaded text only when ETag matches', () => {
    const prevLoaded = loadedFile('current disk text', '"v1"');
    expect(mergeWorkspaceFiles([prevLoaded], [metaFile('"v1"')])).toEqual([
      { ...metaFile('"v1"'), content: 'current disk text', contentLoaded: true },
    ]);
    expect(mergeWorkspaceFiles([prevLoaded], [metaFile('"v2"')])).toEqual([metaFile('"v2"')]);
    expect(mergeWorkspaceFiles([prevLoaded], [])).toEqual([]);
  });

  it('fetches file content on openWorkspaceFile and never creates phantom empty files on 404/403/503', async () => {
    vi.spyOn(api, 'apiGetWorkspaceFile').mockResolvedValueOnce(loadedFile('fresh content', '"v2"'));
    const { actions, files, dispatchTabs, handleMutationFailure } = setup([]);

    actions.openWorkspaceFile(threadId, path);
    await vi.waitFor(() => expect(files()).toEqual([loadedFile('fresh content', '"v2"')]));
    expect(dispatchTabs).toHaveBeenCalledWith({ type: 'open', threadId, path, preview: undefined });

    for (const status of [404, 403, 503]) {
      vi.spyOn(api, 'apiGetWorkspaceFile').mockRejectedValueOnce(new api.ApiError(status, `err ${status}`));
      actions.openWorkspaceFile(threadId, `missing-${status}.rs`);
      await vi.waitFor(() => expect(handleMutationFailure).toHaveBeenCalled());
      expect(files().some((f) => f.path === `missing-${status}.rs`)).toBe(false);
    }
  });

  it('opens binary or oversized files in non-text download view on metadata flag or 400/413 response', async () => {
    const getSpy = vi.spyOn(api, 'apiGetWorkspaceFile');
    const binaryEntry = metaFile('"bin1"', { path: 'bin/a.png', isBinary: true });
    const { actions, files, dispatchTabs } = setup([binaryEntry]);

    actions.openWorkspaceFile(threadId, 'bin/a.png');
    expect(getSpy).not.toHaveBeenCalled();
    expect(dispatchTabs).toHaveBeenCalledWith({ type: 'open', threadId, path: 'bin/a.png', preview: undefined });

    getSpy.mockRejectedValueOnce(new api.ApiError(413, 'too large'));
    actions.openWorkspaceFile(threadId, 'logs/huge.log');
    await vi.waitFor(() => expect(files().some((f) => f.path === 'logs/huge.log' && f.tooLarge)).toBe(true));
    expect(dispatchTabs).toHaveBeenCalledWith({ type: 'open', threadId, path: 'logs/huge.log', preview: undefined });
  });

  it('does not strip retired chobits-file:// prefixes when opening paths', async () => {
    const getSpy = vi.spyOn(api, 'apiGetWorkspaceFile').mockRejectedValueOnce(new api.ApiError(404, 'not found'));
    const { actions } = setup([]);
    actions.openWorkspaceFile(threadId, 'chobits-file://src/a.txt');
    await vi.waitFor(() => expect(getSpy).toHaveBeenCalledWith(threadId, 'chobits-file://src/a.txt'));
  });

  it('applies a rename only on acknowledgment and preserves the original path on failure', async () => {
    const rename = deferred<{ ok: boolean }>();
    vi.spyOn(api, 'apiRenameWorkspaceEntry').mockReturnValueOnce(rename.promise);
    const { actions, file, handleMutationFailure } = setup([loadedFile('saved', '"v1"')]);
    actions.renameWorkspaceEntry(threadId, path, 'src/new.txt');
    expect(file()?.path).toBe(path);
    rename.resolve({ ok: true });
    await vi.waitFor(() => expect(file()?.path).toBe('src/new.txt'));

    vi.spyOn(api, 'apiRenameWorkspaceEntry').mockRejectedValueOnce(new Error('destination exists'));
    actions.renameWorkspaceEntry(threadId, 'src/new.txt', 'src/occupied.txt');
    await vi.waitFor(() => expect(handleMutationFailure).toHaveBeenCalled());
    expect(file()?.path).toBe('src/new.txt');
  });
});
