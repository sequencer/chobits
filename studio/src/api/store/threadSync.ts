import { useEffect, useRef } from 'react';
import type { Thread } from '../../types/models';
import { needsRunFrames } from '../runStream';
import type { StudioApi } from '../studioContext';
import { mergeThreadPreservingLiveRuns } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioData, StudioUpdates } from './state';

export function useThreadSync(
  { centerView, activeThreadId, streamReconnecting, threads }: Pick<StudioData, 'centerView' | 'activeThreadId' | 'streamReconnecting' | 'threads'>,
  threadsById: ReadonlyMap<string, Thread>,
  setThreads: StudioUpdates['setThreads'],
  connected: boolean,
  hydrateRunFrames: StudioApi['hydrateRunFrames'],
) {
  const inFlightDetailRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    if (!connected || centerView !== 'thread' || !activeThreadId) return;
    const thread = threadsById.get(activeThreadId);
    if (!thread || thread.detailLoaded !== false) return;
    if (inFlightDetailRef.current.has(activeThreadId)) return;
    inFlightDetailRef.current.add(activeThreadId);
    void api.apiGetThread(activeThreadId)
      .then((detail) => {
        if (detail?.id) {
          setThreads((prev) =>
            prev.map((t) => (t.id === detail.id ? mergeThreadPreservingLiveRuns(t, detail) : t)),
          );
        }
      })
      .catch((err) => {
        console.warn('Failed to load thread detail:', err);
      })
      .finally(() => {
        inFlightDetailRef.current.delete(activeThreadId);
      });
  }, [connected, centerView, activeThreadId, threadsById, setThreads]);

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
