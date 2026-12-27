import { avatarStorage } from './avatarStorage';

let worker: Worker | undefined;
let unavailable = false;
let idleTimer: ReturnType<typeof setTimeout> | undefined;

// Only the serial queue below calls this function, so one reply belongs to one seed.
function renderInWorker(seed: number): Promise<Blob | null> {
  if (unavailable || typeof Worker === 'undefined' || typeof OffscreenCanvas === 'undefined') {
    return Promise.resolve(null);
  }
  clearTimeout(idleTimer);
  return new Promise((resolve) => {
    const stop = () => {
      clearTimeout(timeout);
      worker?.terminate();
      worker = undefined;
      unavailable = true;
      resolve(null);
    };
    const timeout = setTimeout(stop, 30_000);
    try {
      worker ??= new Worker(new URL('./avatar.worker.ts', import.meta.url), { type: 'module' });
      worker.onerror = worker.onmessageerror = stop;
      worker.onmessage = ({ data }: MessageEvent<Blob | null>) => {
        clearTimeout(timeout);
        // Release the GPU context once a batch has settled. Warm hits need no worker.
        idleTimer = setTimeout(() => {
          worker?.terminate();
          worker = undefined;
        }, 60_000);
        resolve(data);
      };
      worker.postMessage(seed);
    } catch {
      stop();
    }
  });
}

interface Entry {
  listeners: Set<() => void>;
  priority: number;
  url?: string;
  pending?: Promise<void>;
}

/** One entry covers all subscribers, from the initial disk lookup through encoding. */
export class AvatarCache {
  private entries = new Map<number, Entry>();
  private queue = new Set<number>();
  private rendering = false;

  constructor(
    private render = renderInWorker,
    private storage = avatarStorage,
    private limit = 128,
  ) {}

  get(seed: number): string | undefined {
    return this.entries.get(seed)?.url;
  }

  subscribe(seed: number, notify: () => void, priority = false): () => void {
    const entry: Entry = this.entries.get(seed) ?? { listeners: new Set(), priority: 0 };
    this.entries.delete(seed);
    this.entries.set(seed, entry);
    entry.listeners.add(notify);
    if (priority) entry.priority++;
    if (!entry.url && !entry.pending && !this.queue.has(seed)) {
      entry.pending = this.load(seed, entry);
    }
    return () => {
      entry.listeners.delete(notify);
      if (priority) entry.priority--;
      if (!entry.listeners.size) {
        this.queue.delete(seed);
        if (!entry.pending && !entry.url) this.entries.delete(seed);
        this.trim();
      }
    };
  }

  private trim() {
    for (const [seed, entry] of this.entries) {
      if (this.entries.size <= this.limit) break;
      if (entry.listeners.size || !entry.url) continue;
      URL.revokeObjectURL(entry.url);
      this.entries.delete(seed);
    }
  }

  private async load(seed: number, entry: Entry, generate = false) {
    try {
      const blob = generate
        ? await this.storage.renderOnce(seed, async () => entry.listeners.size ? this.render(seed) : null)
        : await this.storage.read(seed);
      if (blob) {
        entry.url = URL.createObjectURL(blob);
        for (const notify of entry.listeners) notify();
      } else if (!generate && entry.listeners.size) {
        this.queue.add(seed);
      }
    } catch {
      // Keep the SVG on failure. A later subscription can retry.
    } finally {
      entry.pending = undefined;
      if (!entry.listeners.size && !entry.url) this.entries.delete(seed);
      this.trim();
      if (!generate) void this.drain();
    }
  }

  private async drain() {
    if (this.rendering) return;
    this.rendering = true;
    try {
      while (this.queue.size) {
        // Popovers take precedence over thumbnails. Only visible images subscribe.
        let next = this.queue.values().next().value!;
        for (const seed of this.queue) {
          if (this.entries.get(seed)!.priority) {
            next = seed;
            break;
          }
        }
        this.queue.delete(next);
        const entry = this.entries.get(next)!;
        entry.pending = this.load(next, entry, true);
        await entry.pending;
      }
    } finally {
      this.rendering = false;
    }
  }
}

export const avatarCache = new AvatarCache();
