import { useEffect, useMemo, useReducer, useState } from 'react';
import { apiGetProjectActivity } from '../../api/httpClient';
import { useStudioSelector } from '../../api/studioContext';
import type { Thread } from '../../types/models';

type Activity = Map<string, Thread['items']>;

// Keep previews out of the canonical store. Opening a thread still hydrates its
// full detail, and a partial excerpt can never replace the body of a post.
export function withActivity(threads: Thread[], activity: Activity) {
  return threads.map((thread) => {
    const preview = activity.get(thread.id);
    if (thread.status !== 'open' || !preview) return thread;
    const existing = new Set(thread.items.map((item) =>
      item.type === 'post' ? item.seq : item.type === 'run' ? item.runId : undefined));
    const extra = preview.filter((item) => item.type === 'post'
      ? !existing.has(item.seq) : item.type === 'run' && !existing.has(item.runId));
    return extra.length ? { ...thread, items: [...thread.items, ...extra] } : thread;
  });
}

export function useProjectActivity(threads: Thread[], projectId: string | null) {
  const connected = useStudioSelector((s) => s.backendConnected);
  const viewer = useStudioSelector((s) => s.viewer);
  const [attempt, retryActivity] = useReducer((value: number) => value + 1, 0);
  const [snapshot, setSnapshot] = useState<{ key: string; activity?: Activity }>();
  // The demo and local fixtures already carry complete timelines.
  const open = threads.filter((thread) => thread.status === 'open');
  const key = connected && import.meta.env.MODE !== 'demo' && open.length
    ? JSON.stringify([viewer, projectId, open.map((t) => [t.id, t.revision, t.currentSeq, t.updatedAt])])
    : null;
  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    void apiGetProjectActivity(projectId, controller.signal).then((activity) => {
      if (!controller.signal.aborted) setSnapshot({ key, activity });
    }).catch(() => {
      if (!controller.signal.aborted) setSnapshot({ key });
    });
    return () => controller.abort();
  }, [key, projectId, attempt]);
  const current = snapshot?.key === key ? snapshot : undefined;
  return {
    threads: useMemo(() => current?.activity ? withActivity(threads, current.activity) : threads, [current, threads]),
    activityError: Boolean(current && !current.activity),
    retryActivity,
  };
}
