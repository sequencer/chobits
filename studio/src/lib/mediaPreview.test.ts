// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { runSessionCleanups } from '../api/sessionCleanup';
import {
  acquireMediaObjectUrl,
  classifyExternalHttpsMediaKind,
  clearMediaObjectUrlCache,
  resolveSafeMediaInfo,
} from './mediaPreview';

afterEach(() => {
  clearMediaObjectUrlCache();
  vi.restoreAllMocks();
});

describe('mediaPreview classification and object-URL cache', () => {
  it('classifies allowlisted image, audio, and video files and rejects active/non-media types', () => {
    expect(resolveSafeMediaInfo('chart.png', 'application/octet-stream')).toEqual({ kind: 'image', mimeType: 'image/png' });
    expect(resolveSafeMediaInfo('photo.AVIF')).toEqual({ kind: 'image', mimeType: 'image/avif' });
    expect(resolveSafeMediaInfo('vector.svg', 'application/octet-stream')).toEqual({ kind: 'image', mimeType: 'image/svg+xml' });
    expect(resolveSafeMediaInfo('voice.mp3')).toEqual({ kind: 'audio', mimeType: 'audio/mpeg' });
    expect(resolveSafeMediaInfo('note.ogg', 'audio/ogg; codecs=opus')).toEqual({ kind: 'audio', mimeType: 'audio/ogg' });
    expect(resolveSafeMediaInfo('memo.m4a', 'audio/x-m4a')).toEqual({ kind: 'audio', mimeType: 'audio/mp4' });
    expect(resolveSafeMediaInfo('clip.mp4')).toEqual({ kind: 'video', mimeType: 'video/mp4' });
    expect(resolveSafeMediaInfo('movie.ogg', 'video/ogg')).toEqual({ kind: 'video', mimeType: 'video/ogg' });
    expect(resolveSafeMediaInfo('screen.webm')).toEqual({ kind: 'video', mimeType: 'video/webm' });

    expect(resolveSafeMediaInfo('page.html', 'text/html')).toBeNull();
    expect(resolveSafeMediaInfo('evil.js', 'application/javascript')).toBeNull();
    expect(resolveSafeMediaInfo('fix.patch', 'text/x-diff')).toBeNull();
    expect(resolveSafeMediaInfo('snapshot.tar.zst', 'application/zstd')).toBeNull();
  });

  it('classifies external https:// Markdown media URLs by pathname extension', () => {
    expect(classifyExternalHttpsMediaKind('https://cdn.example.com/demo.mp4?token=1')).toBe('video');
    expect(classifyExternalHttpsMediaKind('https://cdn.example.com/voice.mp3')).toBe('audio');
    expect(classifyExternalHttpsMediaKind('https://cdn.example.com/pic.png')).toBe('image');
    expect(classifyExternalHttpsMediaKind('https://cdn.example.com/avatar')).toBe('image');
  });

  it('deduplicates concurrent loads, stamps safe MIME on octet-stream blobs, and revokes on session cleanup', async () => {
    const createdBlobs: Blob[] = [];
    const revokedUrls: string[] = [];
    let counter = 0;

    vi.spyOn(URL, 'createObjectURL').mockImplementation((obj: Blob | MediaSource) => {
      createdBlobs.push(obj as Blob);
      return `blob:mock-${++counter}`;
    });
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation((url: string) => {
      revokedUrls.push(url);
    });

    const loader = vi.fn(async () => new Blob(['<svg/>'], { type: 'application/octet-stream' }));
    const a = acquireMediaObjectUrl('blob:th-1:abc:image/svg+xml', 'image/svg+xml', loader);
    const b = acquireMediaObjectUrl('blob:th-1:abc:image/svg+xml', 'image/svg+xml', loader);

    const [urlA, urlB] = await Promise.all([a.promise, b.promise]);
    expect(urlA).toBe('blob:mock-1');
    expect(urlB).toBe('blob:mock-1');
    expect(loader).toHaveBeenCalledTimes(1);
    expect(createdBlobs[0]?.type).toBe('image/svg+xml');

    // Cached reuse after release
    a.release();
    b.release();
    const c = acquireMediaObjectUrl('blob:th-1:abc:image/svg+xml', 'image/svg+xml', loader);
    expect(await c.promise).toBe('blob:mock-1');
    expect(loader).toHaveBeenCalledTimes(1);
    c.release();

    // Session cleanup revokes cached object URLs
    runSessionCleanups();
    expect(revokedUrls).toContain('blob:mock-1');
  });
});
