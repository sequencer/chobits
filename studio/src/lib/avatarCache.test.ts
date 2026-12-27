import { setImmediate } from 'node:timers/promises';
import { describe, expect, it, vi } from 'vitest';
import { AvatarCache } from './avatarCache';

const image = new Blob(['avatar'], { type: 'image/webp' });

function createStorage() {
  const images = new Map<number, Blob>();
  return {
    read: vi.fn(async (seed: number) => images.get(seed) ?? null),
    async renderOnce(seed: number, render: () => Promise<Blob | null>) {
      const blob = await render();
      if (blob) images.set(seed, blob);
      return blob;
    },
  };
}

describe('AvatarCache', () => {
  it('shares a disk lookup and an in-flight render across all subscribers for a seed', async () => {
    const storage = createStorage();
    const render = vi.fn(async () => image);
    const cache = new AvatarCache(render, storage);
    const listeners = Array.from({ length: 100 }, () => vi.fn());
    const release = listeners.map((notify) => cache.subscribe(0, notify));
    release[0]!();
    await setImmediate();
    expect(storage.read).toHaveBeenCalledExactlyOnceWith(0);
    expect(render).toHaveBeenCalledExactlyOnceWith(0);
    expect(listeners[0]).not.toHaveBeenCalled();
    expect(listeners.slice(1).every((notify) => notify.mock.calls.length === 1)).toBe(true);

    const url = cache.get(0);
    expect(url).toMatch(/^blob:/);
    release.slice(1).forEach((unsubscribe) => unsubscribe());
    cache.subscribe(0, vi.fn());
    expect(cache.get(0)).toBe(url);
    expect(storage.read).toHaveBeenCalledTimes(1);

    const reloaded = new AvatarCache(render, storage);
    reloaded.subscribe(0, vi.fn());
    await setImmediate();
    expect(reloaded.get(0)).toMatch(/^blob:/);
    expect(storage.read).toHaveBeenCalledTimes(2);
    expect(render).toHaveBeenCalledTimes(1);
  });

  it('serializes rendering, prioritizes the popover and skips images that leave the viewport', async () => {
    let finish!: (image: Blob) => void;
    const render = vi.fn(async (seed: number) =>
      seed === 1 ? new Promise<Blob>((resolve) => { finish = resolve; }) : image,
    );
    const cache = new AvatarCache(render, createStorage());
    cache.subscribe(1, vi.fn());
    cache.subscribe(2, vi.fn());
    const hide = cache.subscribe(3, vi.fn());
    cache.subscribe(4, vi.fn());
    await setImmediate();
    const another = vi.fn();
    cache.subscribe(1, another);
    cache.subscribe(4, vi.fn(), true);
    hide();
    expect(render.mock.calls).toEqual([[1]]);
    finish(image);
    await setImmediate();
    expect(render.mock.calls).toEqual([[1], [4], [2]]);
    expect(another).toHaveBeenCalledOnce();
    expect(cache.get(3)).toBeUndefined();
  });

  it('releases only unused object URLs in least-recently-used order', async () => {
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const cache = new AvatarCache(async () => image, createStorage(), 3);
    const pinned = cache.subscribe(1, vi.fn());
    const release2 = cache.subscribe(2, vi.fn());
    const release3 = cache.subscribe(3, vi.fn());
    await setImmediate();
    const first = cache.get(1);
    const third = cache.get(3);
    release2();
    release3();
    cache.subscribe(2, vi.fn())();
    cache.subscribe(4, vi.fn());
    await setImmediate();
    expect(revoke).toHaveBeenCalledExactlyOnceWith(third);
    expect(cache.get(3)).toBeUndefined();
    expect(cache.get(1)).toBe(first);
    pinned();
    cache.subscribe(5, vi.fn());
    await setImmediate();
    expect(revoke).toHaveBeenLastCalledWith(first);
  });

  it('leaves the placeholder on a failed render, drains the queue and allows a retry', async () => {
    const render = vi.fn(async () => image).mockRejectedValueOnce(new Error('context lost'));
    const cache = new AvatarCache(render, createStorage());
    cache.subscribe(1, vi.fn());
    cache.subscribe(2, vi.fn());
    await setImmediate();
    expect(cache.get(1)).toBeUndefined();
    expect(cache.get(2)).toBeDefined();
    cache.subscribe(1, vi.fn());
    await setImmediate();
    expect(cache.get(1)).toBeDefined();
    expect(render).toHaveBeenCalledTimes(3);
  });
});
