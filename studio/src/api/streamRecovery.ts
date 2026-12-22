export interface StudioHello {
  bootId?: string;
  currentSeq?: number;
  resume?: 'fresh' | 'replayed' | 'resync';
  replayFromSeq?: number;
}

// Old servers only send bootId/currentSeq. A replay-capable server follows a
// 'resync' hello with resync_required, including when the receiver lags.
export function needsSnapshot(hello: StudioHello, previous: StudioHello): boolean {
  if (hello.resume === 'replayed' || typeof hello.replayFromSeq === 'number' ||
      hello.resume === 'resync') return false;
  return Boolean((previous.bootId && hello.bootId && previous.bootId !== hello.bootId) ||
    (hello.currentSeq ?? 0) > (previous.currentSeq ?? 0));
}

// Coalesce bursts (e.g. run completion + post creation). One refresh can be in
// flight, with a trailing refresh if another change arrived during its request.
export function createStreamRecovery(options: {
  refreshThread: (threadId: string) => Promise<void>;
  refreshAll: () => Promise<void>;
  onRestoring: (pending: boolean) => void;
}) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;
  let running = false;
  let refreshAll = false;
  let disconnected = false;
  let recovering = false;
  const pending = new Set<string>();

  function schedule(delay = 150) {
    if (closed || running || timer !== undefined || disconnected) return;
    timer = setTimeout(async () => {
      timer = undefined;
      if (closed || disconnected) return;
      running = true;
      // A broad burst is cheaper to recover with one snapshot than dozens
      // of simultaneous thread requests.
      const all = refreshAll || pending.size > 4;
      refreshAll = false;
      const targets = [...pending];
      pending.clear();
      let retry = false;
      try {
        if (all) {
          await options.refreshAll();
          if (!closed && recovering && !refreshAll) {
            recovering = false;
            options.onRestoring(disconnected);
          }
        } else {
          const results = await Promise.allSettled(targets.map((id) => options.refreshThread(id)));
          // A thread may no longer be visible, or the connection may still be down.
          if (results.some((result) => result.status === 'rejected')) refreshAll = true;
        }
      } catch {
        refreshAll = true;
        retry = true;
      } finally {
        running = false;
        if (recovering && !all) refreshAll = true;
        if (refreshAll || pending.size) schedule(retry ? 3000 : 150);
      }
    }, delay);
  }

  return {
    connected() {
      disconnected = false;
      options.onRestoring(recovering);
      if (refreshAll || pending.size) schedule();
    },
    disconnected() {
      disconnected = true;
      options.onRestoring(true);
    },
    refresh(threadId?: string | null) {
      if (threadId) pending.add(threadId);
      else refreshAll = true;
      schedule();
    },
    resync(activeThreads: string[]) {
      recovering = true;
      options.onRestoring(true);
      // Prioritize visible runs. A missed directory/permission event also needs
      // a full reconciliation, scheduled once after the targeted reads.
      if (!running && !refreshAll && activeThreads.length) {
        for (const threadId of activeThreads.slice(0, 4)) pending.add(threadId);
        schedule(0);
      } else {
        refreshAll = true;
        schedule();
      }
    },
    close() {
      closed = true;
      clearTimeout(timer);
    },
  };
}

// Limit concurrent reads during recovery or opening DevTools. A pending
// retry keeps its attempt key, but releases its slot until the timer fires.
export function createFrameRequests() {
  const pending = new Map<string, AbortController>();
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const queue: (() => void)[] = [];
  let active = 0;

  function drain() {
    while (active < 4 && queue.length) queue.shift()!();
  }

  return {
    enqueue(key: string, load: (signal: AbortSignal) => Promise<void>) {
      if (pending.has(key)) return;
      const controller = new AbortController();
      pending.set(key, controller);
      let retries = 0;
      const start = async () => {
        active++;
        let retry = false;
        try {
          await load(controller.signal);
        } catch {
          if (!controller.signal.aborted && retries < 3) {
            retry = true;
            const delay = 1000 * 2 ** retries;
            retries++;
            const timer = setTimeout(() => {
              timers.delete(timer);
              queue.push(start);
              drain();
            }, delay);
            timers.add(timer);
          }
        } finally {
          if (!retry && pending.get(key) === controller) pending.delete(key);
          active--;
          drain();
        }
      };
      queue.push(start);
      drain();
    },
    clear() {
      for (const controller of pending.values()) controller.abort();
      for (const timer of timers) clearTimeout(timer);
      queue.length = 0;
      pending.clear();
      timers.clear();
    },
  };
}
