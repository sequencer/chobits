export interface StudioHello {
  onlineHumans?: string[];
  bootId?: string; currentSeq?: number; resume?: 'fresh' | 'replayed' | 'resync'; replayFromSeq?: number;
}

export function needsSnapshot(hello: StudioHello, previous: StudioHello): boolean {
  if (hello.resume === 'replayed' || typeof hello.replayFromSeq === 'number' || hello.resume === 'resync') return false;
  return Boolean((previous.bootId && hello.bootId && previous.bootId !== hello.bootId) || (hello.currentSeq ?? 0) > (previous.currentSeq ?? 0));
}

export function createStreamRecovery(options: {
  refreshThread: (threadId: string) => Promise<void>;
  refreshHolds: () => Promise<void>;
  refreshAll: () => Promise<void>;
  onRestoring: (pending: boolean) => void;
}) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let holdsPending = false, closed = false, running = false, refreshAll = false, disconnected = false, recovering = false;
  const pending = new Set<string>();

  function schedule(delay = 150) {
    if (closed || running || timer !== undefined || disconnected) return;
    timer = setTimeout(() => {
      void (async () => {
        timer = undefined;
        if (closed || disconnected) return;
        running = true;
        const all = refreshAll || pending.size > 4;
        const holds = holdsPending;
        holdsPending = false;
        refreshAll = false;
        const targets = [...pending];
        pending.clear();
        let retry = false;
        try {
          if (all) {
            await options.refreshAll();
            if (!closed && recovering && !refreshAll) { recovering = false; options.onRestoring(disconnected); }
          } else {
            const requests = targets.map((id) => options.refreshThread(id));
            if (holds) requests.push(options.refreshHolds());
            const results = await Promise.allSettled(requests);
            if (results.some((r) => r.status === 'rejected')) refreshAll = true;
          }
        } catch {
          refreshAll = true; retry = true;
        } finally {
          running = false;
          if (recovering && !all) refreshAll = true;
          if (refreshAll || holdsPending || pending.size) schedule(retry ? 3000 : 150);
        }
      })();
    }, delay);
  }

  return {
    connected() { disconnected = false; options.onRestoring(recovering); if (refreshAll || holdsPending || pending.size) schedule(); },
    disconnected() { disconnected = true; options.onRestoring(true); },
    refreshHolds() { holdsPending = true; schedule(); },
    refresh(threadId?: string | null) { if (threadId) pending.add(threadId); else refreshAll = true; schedule(); },
    resync(activeThreads: string[]) {
      recovering = true;
      options.onRestoring(true);
      if (!running && !refreshAll && activeThreads.length) {
        for (const id of activeThreads.slice(0, 4)) pending.add(id);
        schedule(0);
      } else { refreshAll = true; schedule(); }
    },
    close() { closed = true; clearTimeout(timer); },
  };
}

export function createFrameRequests() {
  const pending = new Map<string, AbortController>();
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const queue: (() => void)[] = [];
  let active = 0;
  const drain = () => { while (active < 4 && queue.length) queue.shift()!(); };

  return {
    enqueue(key: string, load: (signal: AbortSignal) => Promise<void>) {
      if (pending.has(key)) return;
      const controller = new AbortController();
      pending.set(key, controller);
      let retries = 0;
      const start = async () => {
        active++;
        let retry = false;
        try { await load(controller.signal); } catch {
          if (!controller.signal.aborted && retries < 3) {
            retry = true;
            const timer = setTimeout(() => { timers.delete(timer); queue.push(() => { void start(); }); drain(); }, 1000 * 2 ** retries++);
            timers.add(timer);
          }
        } finally {
          if (!retry && pending.get(key) === controller) pending.delete(key);
          active--;
          drain();
        }
      };
      queue.push(() => { void start(); });
      drain();
    },
    clear() {
      for (const c of pending.values()) c.abort();
      for (const t of timers) clearTimeout(t);
      queue.length = 0; pending.clear(); timers.clear();
    },
  };
}
