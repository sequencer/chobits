import { useEffect } from 'react';
import type { Thread } from '../../types/models';
import { needsRunFrames } from '../runStream';
import type { StudioApi } from '../studioContext';
import { mergeThreadDetail, sameThreadCache, type ThreadSnapshotAccess } from '../studioHelpers';
import { sameIdentity } from '../studioPermissions';
import * as api from '../httpClient';
import type { StudioData, StudioUpdates } from './state';

type DetailState = ThreadSnapshotAccess & { threadsById: ReadonlyMap<string, Thread> };

// A newer GET supersedes the previous request. Independently, a new server
// snapshot invalidates outstanding reads, even across a revoke/regrant cycle.
export function createThreadDetailLoader(
  read: () => DetailState, setThreads: StudioUpdates['setThreads'], sessionViewer: string | undefined,
) {
  const pending = new Map<string, { origin: Thread }>();
  return async function refreshThreadDetail(id: string, options?: { ifStale: boolean }) {
    const start = read();
    const origin = start.threadsById.get(id);
    if (!origin || origin.syncStatus === 'revoked' || !sameIdentity(sessionViewer, start.viewer) ||
        !start.getThreadAccess(origin).canRead) return;
    const matches = (t: Thread) => sameThreadCache(origin, t) && t.snapshotVersion === origin.snapshotVersion;
    const active = pending.get(id);
    if (options?.ifStale && (origin.detailLoaded !== false || (active && matches(active.origin)))) return;

    const request = { origin };
    pending.set(id, request);
    try {
      const detail = await api.apiGetThread(id);
      const latest = read();
      const current = latest.threadsById.get(id);
      if (pending.get(id) !== request || !sameIdentity(sessionViewer, latest.viewer) ||
          !current || !matches(current) || !latest.getThreadAccess(current).canRead ||
          !sameThreadCache(origin, detail)) return;
      // A snapshot may also be queued ahead of this update in the same batch.
      setThreads((prev) => prev.map((t) =>
        matches(t) && latest.getThreadAccess(t).canRead ? mergeThreadDetail(t, detail) : t,
      ));
      return detail;
    } finally {
      if (pending.get(id) === request) pending.delete(id);
    }
  };
}

export type RefreshThreadDetail = ReturnType<typeof createThreadDetailLoader>;

export function useThreadSync(
  { centerView, activeThreadId, streamReconnecting, threads }: Pick<StudioData, 'centerView' | 'activeThreadId' | 'streamReconnecting' | 'threads'>,
  threadsById: ReadonlyMap<string, Thread>,
  refreshThreadDetail: RefreshThreadDetail,
  connected: boolean,
  hydrateRunFrames: StudioApi['hydrateRunFrames'],
) {
  const active = threadsById.get(activeThreadId);
  useEffect(() => {
    if (!connected || centerView !== 'thread' || active?.detailLoaded !== false) return;
    void refreshThreadDetail(active.id, { ifStale: true }).catch((err) => {
      console.warn('Failed to load thread detail:', err);
    });
  }, [connected, centerView, active, refreshThreadDetail]);

  // Recover traces already streaming locally on reconnect
  useEffect(() => {
    if (!connected || streamReconnecting) return;
    for (const thread of threads) {
      for (const run of thread.items) {
        if (run.type === 'run' && run.rawFrames?.length && needsRunFrames(run)) hydrateRunFrames(thread.id, run.runId);
      }
    }
  }, [hydrateRunFrames, connected, streamReconnecting, threads]);
}
