// @vitest-environment happy-dom
import { act, useContext, useMemo } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import * as httpClient from '../../api/httpClient';
import { StudioStoreContext } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { AUTO_INLINE_MEDIA_MAX_BYTES, clearMediaObjectUrlCache } from '../../lib/mediaPreview';
import type { Attachment } from '../../types/models';
import { PostAttachments } from './PostAttachments';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function createConnectedStoreProxy(parent: NonNullable<React.ContextType<typeof StudioStoreContext>>) {
  let cachedBase: ReturnType<typeof parent.getSnapshot> | null = null;
  let cachedSnap: ReturnType<typeof parent.getSnapshot> | null = null;
  return {
    ...parent,
    getSnapshot: () => {
      const base = parent.getSnapshot();
      if (base === cachedBase && cachedSnap) return cachedSnap;
      cachedBase = base;
      cachedSnap = { ...base, backendConnected: true };
      return cachedSnap;
    },
  };
}

function ConnectedWrapper({ children }: { children: React.ReactNode }) {
  const parent = useContext(StudioStoreContext)!;
  const wrapped = useMemo(() => createConnectedStoreProxy(parent), [parent]);
  return (
    <StudioStoreContext.Provider value={wrapped}>
      {children}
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

async function renderConnected(attachments: Attachment[]) {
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
          <ConnectedWrapper>
            <PostAttachments attachments={attachments} threadId="th-42" />
          </ConnectedWrapper>
        </StudioProvider>
      </I18nProvider>,
    );
  });
}

describe('PostAttachments HTML preview', () => {
  const sha256 = 'a'.repeat(64);
  const file: Attachment = {
    name: 'demo.HTML', path: 'demo.HTML', kind: 'text', size: '1 KB', isText: true, sha256, uri: '',
  };

  it('loads only on click and removes the sandboxed document on close', async () => {
    const html = '<h1>Hello</h1><script>document.title = "Ready"</script>';
    const download = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob([html]));
    await renderConnected([file]);
    expect(download).not.toHaveBeenCalled();
    await act(async () => container.querySelector<HTMLElement>('.gl-att-chip')!.click());
    expect(download).toHaveBeenCalledWith(sha256, 'th-42');
    const frame = document.querySelector('iframe')!;
    expect(frame.title).toBe(file.name);
    expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
    expect(frame.srcdoc).toContain("default-src 'none'");
    expect(frame.srcdoc.endsWith(html)).toBe(true);
    await act(async () => document.querySelector<HTMLElement>('.cds--modal-close')!.click());
    expect(frame.isConnected).toBe(false);
  });

  it('downloads the original .htm blob without fetching it twice', async () => {
    const blob = new Blob(['<p>Original</p>']);
    const download = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(blob);
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:original');
    await renderConnected([{ ...file, name: 'report.htm' }]);
    await act(async () => container.querySelector<HTMLElement>('.gl-att-chip')!.click());
    const save = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
    await act(async () => document.querySelector<HTMLElement>('.cds--modal-footer .cds--btn--primary')!.click());
    expect(download).toHaveBeenCalledTimes(1);
    expect(createUrl.mock.calls[0]?.[0]).toBe(blob);
    expect(save).toHaveBeenCalledTimes(1);
    expect(document.querySelector('iframe')).toBeNull();
  });

  it('keeps snapshots in the download confirmation flow even with an HTML name', async () => {
    const download = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob());
    await renderConnected([{ ...file, fileCount: 0 }]);
    await act(async () => container.querySelector<HTMLElement>('.gl-att-chip')!.click());
    expect(download).not.toHaveBeenCalled();
    expect(document.querySelector('iframe')).toBeNull();
    expect(document.querySelector('.cds--modal-footer .cds--btn--primary')).toBeTruthy();
  });

  it('recognizes HTML by MIME type and keeps download available after a load error', async () => {
    vi.spyOn(httpClient, 'apiDownloadBlob').mockRejectedValue(new Error('offline'));
    await renderConnected([{ ...file, name: 'demo', mediaType: 'text/html; charset=utf-8' }]);
    await act(async () => container.querySelector<HTMLElement>('.gl-att-chip')!.click());
    expect(document.querySelector('.cb-image-lightbox-modal [role="alert"]')).toBeTruthy();
    expect(document.querySelector('iframe')).toBeNull();
    expect(document.querySelector('.cds--modal-footer .cds--btn--primary')).toBeTruthy();
  });
});

describe('PostAttachments inline image, audio, and video rendering', () => {
  it('fetches authorized blobs via apiDownloadBlob and renders image, audio, and video elements inline', async () => {
    const shaImg = '1'.repeat(64);
    const shaSvg = '2'.repeat(64);
    const shaAudio = '3'.repeat(64);
    const shaVideo = '4'.repeat(64);
    const shaBin = '5'.repeat(64);

    let seq = 0;
    const createdMimeTypes: string[] = [];
    vi.spyOn(URL, 'createObjectURL').mockImplementation((blob: Blob | MediaSource) => {
      createdMimeTypes.push((blob as Blob).type);
      return `blob:test-media-${++seq}`;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

    const dlSpy = vi.spyOn(httpClient, 'apiDownloadBlob').mockImplementation(async (sha: string) => {
      return new Blob([`bytes-${sha.slice(0, 4)}`], { type: 'application/octet-stream' });
    });

    const attachments: Attachment[] = [
      { name: 'chart.png', uri: `/api/v1/blobs/${shaImg}`, path: 'chart.png', size: '12 KB', kind: 'image', isText: false, sha256: shaImg, mediaType: 'image/png', sizeBytes: 12000 },
      { name: 'diagram.svg', uri: `/api/v1/blobs/${shaSvg}`, path: 'diagram.svg', size: '4 KB', kind: 'image', isText: false, sha256: shaSvg, mediaType: 'image/svg+xml', sizeBytes: 4000 },
      { name: 'voice.mp3', uri: `/api/v1/blobs/${shaAudio}`, path: 'voice.mp3', size: '80 KB', kind: 'audio', isText: false, sha256: shaAudio, mediaType: 'audio/mpeg', sizeBytes: 80000 },
      { name: 'clip.mp4', uri: `/api/v1/blobs/${shaVideo}`, path: 'clip.mp4', size: '1.2 MB', kind: 'video', isText: false, sha256: shaVideo, mediaType: 'video/mp4', sizeBytes: 1200000 },
      { name: 'archive.tar.zst', uri: `/api/v1/blobs/${shaBin}`, path: 'archive.tar.zst', size: '2 MB', kind: 'binary', isText: false, sha256: shaBin, mediaType: 'application/zstd', sizeBytes: 2000000 },
    ];

    await renderConnected(attachments);

    await vi.waitFor(() => {
      expect(container.querySelectorAll('img.cb-image-thumb')).toHaveLength(2);
      expect(container.querySelector('audio.cb-audio-player')).toBeTruthy();
      expect(container.querySelector('video.cb-video-player')).toBeTruthy();
    });

    expect(dlSpy).toHaveBeenCalledWith(shaImg, 'th-42');
    expect(dlSpy).toHaveBeenCalledWith(shaSvg, 'th-42');
    expect(dlSpy).toHaveBeenCalledWith(shaAudio, 'th-42');
    expect(dlSpy).toHaveBeenCalledWith(shaVideo, 'th-42');
    expect(dlSpy).not.toHaveBeenCalledWith(shaBin, 'th-42');

    // Verify stamped MIME types include image/svg+xml, audio/mpeg, video/mp4
    expect(createdMimeTypes).toContain('image/png');
    expect(createdMimeTypes).toContain('image/svg+xml');
    expect(createdMimeTypes).toContain('audio/mpeg');
    expect(createdMimeTypes).toContain('video/mp4');

    // Never emit unauthenticated /api/v1/blobs src on media elements
    const imgs = Array.from(container.querySelectorAll('img.cb-image-thumb'));
    for (const img of imgs) {
      expect(img.getAttribute('src')).toMatch(/^blob:test-media-/);
    }
    expect(container.querySelector('audio.cb-audio-player')?.getAttribute('src')).toMatch(/^blob:test-media-/);
    expect(container.querySelector('video.cb-video-player')?.getAttribute('src')).toMatch(/^blob:test-media-/);

    // Clicking an image card opens the in-page Carbon Modal lightbox rather than triggering a download
    const imageBtn = container.querySelector('button.cb-image-card')!;
    const callsBeforeClick = dlSpy.mock.calls.length;
    await act(async () => {
      imageBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(dlSpy.mock.calls.length).toBe(callsBeforeClick);
    expect(document.body.querySelector('.cb-image-lightbox-img')?.getAttribute('src')).toMatch(/^blob:test-media-/);
  });

  it('previews file chips in post order, skips archives and downloads only on confirmation', async () => {
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:preview');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const download = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob(['data']));
    const save = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
    const file = (name: string, kind: Attachment['kind'], digit: string): Attachment => ({
      name, path: name, kind, size: '1 KB', isText: false, sha256: digit.repeat(64), uri: '',
    });
    await renderConnected([
      file('one.png', 'image', '1'),
      file('archive.zip', 'binary', '2'),
      file('voice.mp3', 'audio', '3'),
      file('two.png', 'image', '4'),
      file('clip.mp4', 'video', '5'),
    ]);

    const click = async (selector: string) => {
      await act(async () => {
        document.querySelector(selector)!.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
      });
    };
    const modal = '.cb-image-lightbox-modal';
    await click('.cb-att-list > :first-child');
    expect(document.querySelector(modal + ' img')?.getAttribute('alt')).toBe('one.png');
    const toolbar = document.querySelector('.cb-gallery-toolbar')!;
    expect(toolbar.querySelectorAll('.cb-media-navigation button')).toHaveLength(2);
    expect(toolbar.querySelectorAll('.cb-gallery-zoom button')).toHaveLength(3);
    expect(toolbar.querySelector('.cb-gallery-download')).toBeTruthy();
    expect(document.querySelector('.cb-gallery-stage button')).toBeNull();
    expect(document.querySelectorAll('.cb-gallery-strip button')).toHaveLength(4);
    expect(document.querySelector('.cb-gallery-strip [aria-current]')?.getAttribute('aria-label')).toBe('one.png');
    const zoomControls = toolbar.querySelector('.cb-gallery-zoom');
    await click('.cb-gallery-zoom button:last-child');
    expect(document.querySelector<HTMLImageElement>('.cb-image-lightbox-img')?.style.transform).toContain('scale(2)');
    // Cached images should never replace the viewer with a loading placeholder.
    const added: Node[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) added.push(...record.addedNodes);
    });
    observer.observe(document.querySelector('.cb-gallery-stage')!, { childList: true, subtree: true });
    await click('.cb-gallery-strip button:nth-child(3)');
    observer.disconnect();
    expect(added.some((node) => node instanceof Element &&
      (node.matches('.cb-media-placeholder') || node.querySelector('.cb-media-placeholder')))).toBe(false);
    expect(toolbar.querySelector('.cb-gallery-zoom')).toBe(zoomControls);
    expect(document.querySelector('.cb-gallery-strip [aria-current]')?.getAttribute('aria-label')).toBe('two.png');
    expect(document.querySelector<HTMLImageElement>('.cb-image-lightbox-img')?.style.transform).toContain('scale(1)');
    await click('.cb-gallery-strip button:first-child');
    await click('.cb-media-navigation button:first-child');
    expect(document.querySelector(modal + ' video')).toBeTruthy();
    expect(toolbar.querySelector('.cb-gallery-zoom')).toBeNull();
    expect(toolbar.querySelector('.cb-gallery-download')).toBeTruthy();
    await click('.cb-media-navigation button:last-child');
    await click('.cb-media-navigation button:last-child');
    expect(document.querySelector(modal + ' audio')).toBeTruthy();
    await act(async () => {
      document.querySelector(modal)!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    });
    expect(document.querySelector(modal + ' img')?.getAttribute('alt')).toBe('two.png');
    expect(save).not.toHaveBeenCalled();
    await click(modal + ' .cb-gallery-download');
    expect(download).toHaveBeenLastCalledWith('4'.repeat(64), 'th-42');
    expect(save).toHaveBeenCalledTimes(1);
    await click(modal + ' .cds--modal-close');

    await click('.cb-att-list > :nth-child(2)');
    expect(document.querySelector('.cb-media-navigation')).toBeNull();
    await click(modal + ' .cds--btn--secondary');
    expect(download).not.toHaveBeenCalledWith('2'.repeat(64), 'th-42');
    await click('.cb-att-list > :nth-child(2)');
    await click(modal + ' .cds--modal-footer .cds--btn--primary');
    expect(download).toHaveBeenLastCalledWith('2'.repeat(64), 'th-42');
    expect(save).toHaveBeenCalledTimes(2);
    expect(document.querySelector(modal)).toBeNull();
  });

  it('swipes between images and keeps the current slide while dragging a zoomed image', async () => {
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:swipe');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob(['image']));
    await renderConnected(['1', '2'].map((digit) => ({
      name: digit + '.png', path: digit + '.png', uri: '', kind: 'image', size: '1 KB',
      isText: false, sha256: digit.repeat(64),
    })));
    await act(async () => { container.querySelector<HTMLButtonElement>('.cb-image-card')!.click(); });
    const swipe = async (dx: number, dy = 0) => {
      const viewport = document.querySelector<HTMLElement>('.cb-gallery-viewport')!;
      const slide = document.querySelector<HTMLElement>('.cb-gallery-content')!;
      viewport.setPointerCapture = slide.setPointerCapture = vi.fn();
      const touch = { bubbles: true, pointerId: 1, isPrimary: true, pointerType: 'touch' };
      await act(async () => {
        viewport.dispatchEvent(new PointerEvent('pointerdown', touch));
        viewport.dispatchEvent(new PointerEvent('pointerup', { ...touch, clientX: dx, clientY: dy }));
      });
    };
    const current = () => document.querySelector('.cb-image-lightbox-img')?.getAttribute('alt');
    await swipe(-60, 100);
    expect(current()).toBe('1.png');
    await swipe(-100);
    expect(current()).toBe('2.png');
    await act(async () => { document.querySelector<HTMLButtonElement>('.cb-gallery-zoom button:last-child')!.click(); });
    await swipe(100);
    expect(current()).toBe('2.png');
    await act(async () => { document.querySelector<HTMLButtonElement>('.cb-gallery-zoom button:nth-child(2)')!.click(); });
    await swipe(100);
    expect(current()).toBe('1.png');
  });

  it('reuses a manually loaded large image in the gallery without fetching other large images', async () => {
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:large-image');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const download = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob(['png']));

    await renderConnected(['1', '2'].map((digit) => ({
      name: digit + '.png', path: digit + '.png', uri: '', kind: 'image', size: '40 MB',
      isText: false, sha256: digit.repeat(64), sizeBytes: AUTO_INLINE_MEDIA_MAX_BYTES + 1,
    })));
    expect(download).not.toHaveBeenCalled();
    await act(async () => { container.querySelector<HTMLButtonElement>('.cb-media-placeholder button')!.click(); });
    await act(async () => { container.querySelector<HTMLButtonElement>('.cb-image-card')!.click(); });
    const gallery = document.querySelector('.cb-gallery')!;
    expect(gallery.querySelector('.cb-image-lightbox-img')?.getAttribute('src')).toBe('blob:large-image');

    await act(async () => { gallery.querySelector<HTMLButtonElement>('.cb-media-navigation button:last-child')!.click(); });
    expect(gallery.querySelector('.cb-media-placeholder button')).toBeTruthy();
    expect(gallery.querySelectorAll('.cb-gallery-zoom button:disabled')).toHaveLength(3);
    expect(download).toHaveBeenCalledTimes(1);
    expect(download).toHaveBeenCalledWith('1'.repeat(64), 'th-42');
  });

  it('defers auto-loading media larger than 32 MiB until the user clicks Load preview', async () => {
    const shaBig = '9'.repeat(64);
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:big-video');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const dlSpy = vi.spyOn(httpClient, 'apiDownloadBlob').mockResolvedValue(new Blob(['vid'], { type: 'video/mp4' }));

    await renderConnected([
      {
        name: 'recording.mp4',
        uri: `/api/v1/blobs/${shaBig}`,
        path: 'recording.mp4',
        size: '48.0 MB',
        kind: 'video',
        isText: false,
        sha256: shaBig,
        mediaType: 'video/mp4',
        sizeBytes: AUTO_INLINE_MEDIA_MAX_BYTES + 1024,
      },
    ]);

    expect(dlSpy).not.toHaveBeenCalled();
    expect(container.querySelector('video.cb-video-player')).toBeNull();
    const loadBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('48.0 MB'),
    );
    expect(loadBtn).toBeTruthy();

    await act(async () => {
      loadBtn!.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });

    await vi.waitFor(() => {
      expect(container.querySelector('video.cb-video-player')?.getAttribute('src')).toBe('blob:big-video');
    });
    expect(dlSpy).toHaveBeenCalledWith(shaBig, 'th-42');
  });
});
