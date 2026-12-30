// @vitest-environment happy-dom
import { act, useContext, useMemo } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import * as httpClient from '../../api/httpClient';
import { StudioStoreContext } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { clearMediaObjectUrlCache } from '../../lib/mediaPreview';
import type { WorkspaceFile } from '../../types/models';
import { StudioEditorPane } from './StudioEditorPane';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function createEditorStoreProxy(
  parent: NonNullable<React.ContextType<typeof StudioStoreContext>>,
  threadId: string,
  files: WorkspaceFile[],
  activeFile: string,
) {
  let cachedBase: ReturnType<typeof parent.getSnapshot> | null = null;
  let cachedSnap: ReturnType<typeof parent.getSnapshot> | null = null;
  return {
    ...parent,
    getSnapshot: () => {
      const base = parent.getSnapshot();
      if (base === cachedBase && cachedSnap) return cachedSnap;
      cachedBase = base;
      cachedSnap = {
        ...base,
        backendConnected: true,
        filesByThread: { ...base.filesByThread, [threadId]: files },
        openTabsByThread: { ...base.openTabsByThread, [threadId]: [activeFile] },
        activeFileByThread: { ...base.activeFileByThread, [threadId]: activeFile },
      };
      return cachedSnap;
    },
  };
}

function EditorHarness({
  threadId,
  files,
  activeFile,
}: {
  threadId: string;
  files: WorkspaceFile[];
  activeFile: string;
}) {
  const parent = useContext(StudioStoreContext)!;
  const wrapped = useMemo(
    () => createEditorStoreProxy(parent, threadId, files, activeFile),
    [activeFile, files, parent, threadId],
  );
  return (
    <StudioStoreContext.Provider value={wrapped}>
      <StudioEditorPane thread={INITIAL_THREADS[0]!} />
    </StudioStoreContext.Provider>
  );
}

const container = document.createElement('div');
let root: ReturnType<typeof createRoot> | null = null;

afterEach(async () => {
  if (root && container.isConnected) {
    await act(async () => root!.unmount());
  }
  root = null;
  container.remove();
  clearMediaObjectUrlCache();
  vi.restoreAllMocks();
});

async function renderEditor(files: WorkspaceFile[], activeFile: string) {
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nProvider>
        <StudioProvider
          initialBootstrap={{
            viewer: 'alice@laptop',
            identities: INITIAL_IDENTITIES,
            projects: INITIAL_PROJECTS,
            threads: INITIAL_THREADS,
          }}
        >
          <EditorHarness threadId={INITIAL_THREADS[0]!.id} files={files} activeFile={activeFile} />
        </StudioProvider>
      </I18nProvider>,
    );
  });
}

describe('StudioEditorPane media previews', () => {
  it('renders inline image, audio, and video previews for binary workspace media and keeps binary panel for non-media', async () => {
    let seq = 0;
    const stampedTypes: string[] = [];
    vi.spyOn(URL, 'createObjectURL').mockImplementation((blob: Blob | MediaSource) => {
      stampedTypes.push((blob as Blob).type);
      return `blob:ws-media-${++seq}`;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const dlSpy = vi.spyOn(httpClient, 'apiDownloadWorkspaceFile').mockResolvedValue(
      new Blob(['raw'], { type: 'application/octet-stream' }),
    );

    const files: WorkspaceFile[] = [
      { path: 'plots/chart.png', content: '', updatedAt: '10:00', etag: '"e1"', sizeBytes: 1024, isBinary: true },
      { path: 'audio/sample.mp3', content: '', updatedAt: '10:01', etag: '"e2"', sizeBytes: 2048, isBinary: true },
      { path: 'video/capture.mp4', content: '', updatedAt: '10:02', etag: '"e3"', sizeBytes: 4096, isBinary: true },
      { path: 'bin/dump.bin', content: '', updatedAt: '10:03', etag: '"e4"', sizeBytes: 512, isBinary: true },
      { path: 'diagrams/arch.svg', content: '<svg xmlns="http://www.w3.org/2000/svg"></svg>', updatedAt: '10:04', etag: '"e5"', sizeBytes: 48, isBinary: false, contentLoaded: true },
    ];

    // Image
    await renderEditor(files, 'plots/chart.png');
    await vi.waitFor(() => {
      expect(container.querySelector('[data-testid="editor-media-panel"] img.cb-editor-media-image')).toBeTruthy();
    });
    expect(dlSpy).toHaveBeenCalledWith(INITIAL_THREADS[0]!.id, 'plots/chart.png');

    // Audio
    await act(async () => root!.unmount());
    await renderEditor(files, 'audio/sample.mp3');
    await vi.waitFor(() => {
      expect(container.querySelector('[data-testid="editor-media-panel"] audio.cb-editor-media-audio')).toBeTruthy();
    });

    // Video
    await act(async () => root!.unmount());
    await renderEditor(files, 'video/capture.mp4');
    await vi.waitFor(() => {
      expect(container.querySelector('[data-testid="editor-media-panel"] video.cb-editor-media-video')).toBeTruthy();
    });

    // Non-media binary keeps editor-binary-panel
    await act(async () => root!.unmount());
    await renderEditor(files, 'bin/dump.bin');
    expect(container.querySelector('[data-testid="editor-binary-panel"]')).toBeTruthy();
    expect(container.querySelector('[data-testid="editor-media-panel"]')).toBeNull();

    // Text SVG defaults to preview mode inside <img> via safe UTF-8 data URI
    await act(async () => root!.unmount());
    await renderEditor(files, 'diagrams/arch.svg');
    const svgImg = container.querySelector('[data-testid="editor-svg-preview"] img.cb-editor-media-image');
    expect(svgImg).toBeTruthy();
    expect(svgImg?.getAttribute('src')).toMatch(/^data:image\/svg\+xml;charset=utf-8,/);

    expect(stampedTypes).toContain('image/png');
    expect(stampedTypes).toContain('audio/mpeg');
    expect(stampedTypes).toContain('video/mp4');
  });
});
