import { useSyncExternalStore } from 'react';
import { ApiError, previewApi, type PreviewWorkspace } from '../../api/httpClient';

type Item = PreviewWorkspace['active'][number];
export type Session = Item & { threadId: string; label: string };
export const LIMIT = 3;

// One registry per authenticated shell. Serialize mutations across panes so
// two concurrent starts cannot claim the same slot or stop the same service.
export class PreviewSessions {
  private listeners = new Set<() => void>();
  private snapshot = { items: [] as readonly Session[], pending: null as string | null };
  read = () => this.snapshot;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  private publish(items: readonly Session[], pending = this.snapshot.pending) {
    this.snapshot = { items, pending };
    this.listeners.forEach((listener) => listener());
  }
  private async mutate<T>(threadId: string, message: string, work: () => Promise<T>) {
    if (this.snapshot.pending) throw new Error(message);
    this.publish(this.snapshot.items, threadId);
    try { return await work(); }
    finally { this.publish(this.snapshot.items, null); }
  }
  retain(keep: (item: Session) => boolean) {
    const items = this.snapshot.items.filter(keep);
    if (items.length !== this.snapshot.items.length) this.publish(items);
  }
  private async stop(item: Session) {
    try { await previewApi.stop(item.threadId, item.id); }
    catch (error) {
      if (!(error instanceof ApiError && error.status === 404)) throw error;
    }
    this.retain((s) => s !== item);
  }
  close(items: readonly Session[], busy: string) {
    if (!items.length) return Promise.resolve();
    return this.mutate(items[0]!.threadId, busy, async () => {
      for (const item of items) if (this.snapshot.items.includes(item)) await this.stop(item);
    });
  }
  open(threadId: string, label: string, source: Item | (() => Promise<Item>),
    replace: Session | undefined, messages: { busy: string; limit: string }) {
    return this.mutate(threadId, messages.busy, async () => {
      const { items } = this.snapshot;
      if (typeof source !== 'function' && items.some((s) => s.threadId === threadId && s.id === source.id)) return source;
      if (items.length >= LIMIT) {
        if (!replace || !items.includes(replace)) throw new Error(messages.limit);
        await this.stop(replace);
      }
      const item = typeof source === 'function' ? await source() : source;
      this.publish([...this.snapshot.items, { ...item, threadId, label }]);
      return item;
    });
  }
}

// Keep the DOM order stable even when thread activity reorders the sidebar.
// A launch can finish while the user is in another thread or a mobile sheet.
export function previewThreadIds({ items, pending }: ReturnType<PreviewSessions['read']>, visible?: string) {
  const ids = new Set(items.map((item) => item.threadId));
  if (pending) ids.add(pending);
  if (visible) ids.add(visible);
  return [...ids].sort();
}

export function useSessions(sessions: PreviewSessions) {
  return useSyncExternalStore(sessions.subscribe, sessions.read, sessions.read);
}
