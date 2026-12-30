import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { StudioBootstrapResponse } from './httpClient';
import type { AuthenticatedSession } from './sessionStore';
import { createFrameRequests } from './streamRecovery';
import { useStudioDerived } from './studioDerived';
import { StudioDomProvider } from './studioDomContext';
import { useStudioEventStream } from './studioEventStream';
import { useStudioHistorySync } from './studioHistorySync';
import { createStudioInputs, StudioSubscriptions, type StudioState } from './studioSubscriptions';
import { createStudioActions } from './store/actions';
import { useStudioBackend } from './store/backend';
import { createActionServices } from './store/services';
import { useStudioState } from './store/state';
import { useThreadSync } from './store/threadSync';

export {
  buildCreatePostWirePayloadHelper,
  buildCreateThreadWirePayloadHelper,
  deleteProjectFromStateHelper,
  deleteThreadDraftHelper,
  deriveThreadTitle,
  getThreadWorkspaceSlugHelper,
  isThreadUserPinnedHelper,
  mergeThreadPreservingLiveRuns,
  resolveSelectedRunHelper,
  toggleProjectFolderCollapsedHelper,
  toggleUserPinnedListHelper,
  updateProjectStyleHelper,
  upsertThreadDraftHelper,
  validateAgentName,
} from './studioHelpers';
export {
  canDeleteProjectHelper,
  canManageProjectHelper,
  canMoveThreadToProjectHelper,
  canPinProjectThreadHelper,
  canTalkInProjectHelper,
  canViewProjectHelper,
  getProjectRoleHelper,
  getSameSiteShareTargetsHelper,
  getThreadAccessHelper,
  type ProjectRoleInfo,
} from './studioPermissions';

const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;

function useCommittedSnapshot<T>(snapshot: T) {
  const latestRef = useRef(snapshot);
  useIsomorphicLayoutEffect(() => {
    latestRef.current = snapshot;
  }, [snapshot]);
  return useCallback(() => latestRef.current, []);
}

export interface StudioProviderProps {
  children: ReactNode;
  session?: AuthenticatedSession;
  onSessionSwitch?: (nextBootstrap: StudioBootstrapResponse) => void;
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

function requireSeedBootstrap(
  session: AuthenticatedSession | undefined,
  initialBootstrap: Partial<StudioBootstrapResponse> | undefined,
): Partial<StudioBootstrapResponse> {
  const seed = session?.bootstrap ?? initialBootstrap;
  if (!seed) {
    throw new Error('StudioProvider requires an authenticated session or an initialBootstrap fixture');
  }
  return seed;
}

export function StudioProvider({ children, session, onSessionSwitch, initialBootstrap }: StudioProviderProps) {
  const seedBootstrap = requireSeedBootstrap(session, initialBootstrap);
  const isLiveSession = Boolean(session);
  const { state, updates, reconciledInit } = useStudioState(seedBootstrap, isLiveSession);
  const { projectsById, threadsById, ...derived } = useStudioDerived(state);
  const backend = useStudioBackend(isLiveSession, seedBootstrap, updates);
  const [inputs] = useState(createStudioInputs);
  const [frameRequests] = useState(createFrameRequests);
  useEffect(() => () => frameRequests.clear(), [frameRequests]);

  // Event handlers and async actions share the latest committed state.
  const bootstrapSettled = true;
  const snapshot = { ...state, ...derived, threadsById, projectsById, bootstrapSettled };
  const read = useCommittedSnapshot(snapshot);

  const subscribeLogin = useStudioEventStream({
    ...updates,
    isLiveSession,
    session,
    shouldLoadInitialWorkspace: reconciledInit.shouldLoadInitialWorkspace,
    initialThreadId: reconciledInit.threadId,
    applyBootstrap: backend.applyBootstrap,
    onSessionSwitch,
    loadThreadWorkspace: backend.loadThreadWorkspace,
    loadThreadRepositories: backend.loadThreadRepositories,
    read,
  });
  const history = useStudioHistorySync({
    ...state,
    ...updates,
    bootstrapSettled,
    read,
    connected: isLiveSession,
    loadThreadWorkspace: backend.loadThreadWorkspace,
    loadThreadRepositories: backend.loadThreadRepositories,
  });
  const actions = useMemo(() => createStudioActions(createActionServices({
    read, updates, backend, history, inputs, frameRequests, subscribeLogin,
  })), [read, updates, backend, history, inputs, frameRequests, subscribeLogin]);

  useThreadSync(state, threadsById, updates.setThreads, isLiveSession, actions.hydrateRunFrames);
  useEffect(() => {
    if (typeof document !== 'undefined') document.documentElement.dataset.theme = state.theme;
  }, [state.theme]);

  const value: StudioState = {
    ...state,
    ...derived,
    ...actions,
    bootstrapSettled,
    backendConnected: isLiveSession,
    isOfflineBlocked: typeof window !== 'undefined' && isLiveSession && state.streamReconnecting,
  };

  return (
    <StudioDomProvider>
      <StudioSubscriptions state={value} actions={actions} inputs={inputs}>
        {children}
      </StudioSubscriptions>
    </StudioDomProvider>
  );
}
