import type { Thread } from '../../types/models';
import type { StudioApi } from '../studioContext';
import type { useStudioDerived } from '../studioDerived';
import type { useStudioHistorySync } from '../studioHistorySync';
import type { createFrameRequests } from '../streamRecovery';
import type { createStudioInputs } from '../studioSubscriptions';
import { errMessage, mergeThreadPreservingLiveRuns } from '../studioHelpers';
import { canManageProjectHelper } from '../studioPermissions';
import type { useStudioBackend } from './backend';
import type { StudioData, StudioUpdates } from './state';

type ActionState = StudioData & ReturnType<typeof useStudioDerived>;

export type ReadState<Fields extends keyof ActionState> = {
  read: () => Readonly<Pick<ActionState, Fields>>;
};

interface ActionInputs {
  read: () => ActionState;
  updates: StudioUpdates;
  backend: ReturnType<typeof useStudioBackend>;
  history: ReturnType<typeof useStudioHistorySync>;
  inputs: ReturnType<typeof createStudioInputs>;
  frameRequests: ReturnType<typeof createFrameRequests>;
  subscribeLogin: StudioApi['subscribeWorkerLoginUpdates'];
}

export const runCatch = async <T>(fn: () => Promise<T>, fallback?: string): Promise<T | { error: string }> => {
  try { return await fn(); } catch (err) { return { error: errMessage(err, fallback) }; }
};

export function createActionServices({
  read, updates, backend, history, inputs, frameRequests, subscribeLogin,
}: ActionInputs) {
  const { setThreads } = updates;
  const syncThread = (threadId: string, srv: Thread | undefined) => {
    if (srv?.id) setThreads((prev) => prev.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, srv) : t)));
  };
  const mapThread = (threadId: string, fn: (t: Thread) => Thread) =>
    setThreads((prev) => prev.map((t) => (t.id === threadId ? fn(t) : t)));
  const withCanTalk = (threadId: string) => {
    const cur = read();
    const t = cur.threadsById.get(threadId);
    return t && cur.getThreadAccess(t).canTalk ? t : null;
  };
  const withCanAdmin = (threadId: string) => {
    const cur = read();
    const t = cur.threadsById.get(threadId);
    return t && cur.getThreadAccess(t).canAdmin ? t : null;
  };
  const withCanManageProject = (projectId: string) => {
    const cur = read();
    const p = cur.projectsById.get(projectId);
    return p && canManageProjectHelper(p, cur.viewer, cur.isSiteAdmin) ? p : null;
  };

  return {
    ...updates,
    ...backend,
    ...history,
    read,
    frameRequests,
    subscribeLogin,
    setSearch: inputs.setSearch,
    updateDrafts: inputs.updateDrafts,
    readDraft: (threadId: string) => inputs.getSnapshot().composerDraftByThread[threadId],
    mapThread,
    syncThread,
    withCanTalk,
    withCanAdmin,
    withCanManageProject,
  };
}

export type ActionServices = ReturnType<typeof createActionServices>;
