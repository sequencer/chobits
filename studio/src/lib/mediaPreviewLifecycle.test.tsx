// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import {
  acquireMediaObjectUrl,
  clearMediaObjectUrlCache,
  invalidateMediaObjectUrl,
  useMediaObjectUrl,
} from './mediaPreview';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

afterEach(() => {
  clearMediaObjectUrlCache();
  vi.restoreAllMocks();
});

it('never presents an evicted URL when a large preview remounts', async () => {
  const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:big');
  const blob = new Blob(['x'], { type: 'image/png' });
  // Exceed the idle budget without allocating a large buffer.
  Object.defineProperty(blob, 'size', { value: 100 * 1024 ** 2 });
  const loader = vi.fn(async () => blob);
  function Viewer() {
    const media = useMediaObjectUrl({
      cacheKey: 'big', mimeType: blob.type, sizeBytes: blob.size,
      enabled: true, lazy: false, fallbackUrl: null, loader,
    });
    return <button onClick={media.loadNow}>{media.url ?? media.status}</button>;
  }

  const container = document.createElement('div');
  const root = createRoot(container);
  try {
    await act(async () => root.render(<Viewer key="first" />));
    await act(async () => { container.querySelector('button')!.click(); });
    expect(container.textContent).toBe('blob:big');
    await act(async () => root.render(<Viewer key="second" />));
    expect(revoke).toHaveBeenCalledWith('blob:big');
    expect(container.textContent).toBe('deferred');
    expect(loader).toHaveBeenCalledTimes(1);
  } finally {
    await act(async () => root.unmount());
  }
});

it('releases an invalidated URL once after its last viewer leaves, independently of its replacement', async () => {
  const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
  vi.spyOn(URL, 'createObjectURL').mockReturnValueOnce('blob:old').mockReturnValue('blob:new');
  const load = () => acquireMediaObjectUrl('shared', 'image/png', async () => new Blob(['x']));
  const first = load();
  const second = load();
  await first.promise;
  invalidateMediaObjectUrl('shared');
  const replacement = load();
  expect(await replacement.promise).toBe('blob:new');
  // A late error from an old viewer must not invalidate the replacement.
  invalidateMediaObjectUrl('shared', 'blob:old');
  const next = load();
  expect(await next.promise).toBe('blob:new');
  next.release();
  first.release();
  first.release();
  expect(revoke).not.toHaveBeenCalled();
  second.release();
  expect(revoke.mock.calls).toEqual([['blob:old']]);
  replacement.release();
  clearMediaObjectUrlCache();
  expect(revoke.mock.calls).toEqual([['blob:old'], ['blob:new']]);
});

it('session cleanup revokes retired URLs even while viewers are mounted', async () => {
  const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:retired');
  const view = acquireMediaObjectUrl('shared', 'image/png', async () => new Blob(['x']));
  await view.promise;
  invalidateMediaObjectUrl('shared');
  expect(revoke).not.toHaveBeenCalled();
  clearMediaObjectUrlCache();
  view.release();
  expect(revoke.mock.calls).toEqual([['blob:retired']]);
});
