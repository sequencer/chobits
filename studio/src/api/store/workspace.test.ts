import { afterEach, describe, expect, it, vi } from 'vitest';
import type { WorkspaceFile } from '../../types/models';
import * as api from '../httpClient';
import { mergeWorkspaceFiles } from './backend';
import { createWorkspaceActions } from './workspace';

const threadId = 'thread-1';
const path = 'src/example.txt';
const workspaceFile = (content: string, etag: string): WorkspaceFile => ({
  path, content, savedContent: content, updatedAt: '2026-12-28T00:00:00Z', etag,
});

function setup(file: WorkspaceFile) {
  let files: Record<string, WorkspaceFile[]> = { [threadId]: [file] };
  const reportError = vi.fn();
  const handleMutationFailure = vi.fn();
  const loadThreadWorkspace = vi.fn().mockResolvedValue(undefined);
  const actions = createWorkspaceActions({
    connected: true,
    loc: () => 'en',
    read: () => ({ filesByThread: files }),
    withCanTalk: () => true,
    dispatchTabs: vi.fn(),
    setFilesByThread: (update: (previous: Record<string, WorkspaceFile[]>) => Record<string, WorkspaceFile[]>) => { files = update(files); },
    setFoldersByThread: vi.fn(),
    setGitByThread: vi.fn(),
    reportError,
    handleMutationFailure,
    loadThreadWorkspace,
  } as unknown as Parameters<typeof createWorkspaceActions>[0]);
  return { actions, file: () => files[threadId]?.[0], reportError, handleMutationFailure, loadThreadWorkspace };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => { resolve = resolvePromise; });
  return { promise, resolve };
}

afterEach(() => vi.restoreAllMocks());

describe('workspace drafts and mutations', () => {
  it('keeps the edited version across workspace refreshes, including deleted files', () => {
    const draft = { ...workspaceFile('saved', '"v1"'), content: 'draft' };
    const remote = workspaceFile('remote', '"v2"');
    expect(mergeWorkspaceFiles([draft], [remote])).toEqual([draft]);
    expect(mergeWorkspaceFiles([draft], [])).toEqual([draft]);
    expect(mergeWorkspaceFiles([workspaceFile('saved', '"v1"')], [remote])).toEqual([remote]);
  });

  it('acknowledges only the sent content and preserves changes made during a save', async () => {
    const put = deferred<WorkspaceFile>();
    const save = vi.spyOn(api, 'apiPutWorkspaceFile').mockReturnValue(put.promise);
    const { actions, file } = setup({ ...workspaceFile('saved', '"v1"'), content: 'draft' });

    actions.saveWorkspaceFile(threadId, path);
    expect(save).toHaveBeenCalledWith(threadId, path, 'draft', { ifMatch: '"v1"' });
    expect(file()?.savedContent).toBe('saved');
    actions.updateWorkspaceFileContent(threadId, path, 'more changes');
    actions.saveWorkspaceFile(threadId, path);
    expect(save).toHaveBeenCalledTimes(1);
    put.resolve(workspaceFile('draft', '"v2"'));
    await vi.waitFor(() => expect(file()).toEqual({ ...workspaceFile('draft', '"v2"'), content: 'more changes' }));

    save.mockResolvedValueOnce(workspaceFile('more changes', '"v3"'));
    actions.saveWorkspaceFile(threadId, path);
    expect(save).toHaveBeenLastCalledWith(threadId, path, 'more changes', { ifMatch: '"v2"' });
    await vi.waitFor(() => expect(file()).toEqual(workspaceFile('more changes', '"v3"')));
  });

  it('preserves the draft and reconciles the saved version on conflict', async () => {
    vi.spyOn(api, 'apiPutWorkspaceFile').mockRejectedValue(new api.ApiError(409, 'stale'));
    vi.spyOn(api, 'apiGetWorkspaceFile').mockResolvedValue(workspaceFile('remote edit', '"v2"'));
    const { actions, file, reportError } = setup({ ...workspaceFile('saved', '"v1"'), content: 'draft' });
    actions.saveWorkspaceFile(threadId, path);
    await vi.waitFor(() => expect(reportError).toHaveBeenCalled());
    expect(file()).toEqual({ ...workspaceFile('remote edit', '"v2"'), content: 'draft' });
  });

  it('retains an unsaved draft when both save and reconciliation fail', async () => {
    vi.spyOn(api, 'apiPutWorkspaceFile').mockRejectedValue(new Error('network unavailable'));
    vi.spyOn(api, 'apiGetWorkspaceFile').mockRejectedValue(new Error('network unavailable'));
    const draft = { ...workspaceFile('saved', '"v1"'), content: 'draft' };
    const { actions, file, handleMutationFailure } = setup(draft);
    actions.saveWorkspaceFile(threadId, path);
    await vi.waitFor(() => expect(handleMutationFailure).toHaveBeenCalled());
    expect(file()).toEqual(draft);
  });

  it('applies a rename only on acknowledgment and retains the dirty draft', async () => {
    const rename = deferred<{ ok: boolean }>();
    vi.spyOn(api, 'apiRenameWorkspaceEntry').mockReturnValueOnce(rename.promise);
    const draft = { ...workspaceFile('saved', '"v1"'), content: 'draft' };
    const { actions, file, handleMutationFailure } = setup(draft);
    actions.renameWorkspaceEntry(threadId, path, 'src/new.txt');
    expect(file()?.path).toBe(path);
    rename.resolve({ ok: true });
    await vi.waitFor(() => expect(file()?.path).toBe('src/new.txt'));
    expect(file()?.content).toBe('draft');
    vi.spyOn(api, 'apiRenameWorkspaceEntry').mockRejectedValueOnce(new Error('destination exists'));
    actions.renameWorkspaceEntry(threadId, 'src/new.txt', 'src/occupied.txt');
    await vi.waitFor(() => expect(handleMutationFailure).toHaveBeenCalled());
    expect(file()?.path).toBe('src/new.txt');
  });
});
