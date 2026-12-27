import { useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import {
  StudioContext, StudioStoreContext,
  type StudioApi, type StudioContextValue, type StudioSelectorStore,
} from './studioContext';

type Inputs = Pick<StudioContextValue, 'sidebarSearch' | 'composerDraftByThread'>;
type Drafts = Inputs['composerDraftByThread'];
export type StudioState = Omit<StudioContextValue, keyof Inputs>;

function subscriptions() {
  const listeners = new Set<() => void>();
  return {
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    notify() {
      for (const listener of listeners) listener();
    },
  };
}

// Typing should neither recompute the workspace nor wait for a React commit before submission.
export function createStudioInputs() {
  const changes = subscriptions();
  let snapshot: Inputs = { sidebarSearch: '', composerDraftByThread: {} };
  return {
    subscribe: changes.subscribe,
    getSnapshot: () => snapshot,
    setSearch(sidebarSearch: string) {
      if (sidebarSearch === snapshot.sidebarSearch) return;
      snapshot = { ...snapshot, sidebarSearch };
      changes.notify();
    },
    updateDrafts(update: (previous: Drafts) => Drafts) {
      const composerDraftByThread = update(snapshot.composerDraftByThread);
      if (composerDraftByThread === snapshot.composerDraftByThread) return;
      snapshot = { ...snapshot, composerDraftByThread };
      changes.notify();
    },
  };
}

function createSelectorStore(initial: StudioContextValue, initialActions: StudioApi, initialState: StudioState) {
  const all = subscriptions();
  const channels = { draft: subscriptions(), search: subscriptions() };
  let snapshot = initial;
  let state = initialState;
  let actions = initialActions;
  const store: StudioSelectorStore = {
    get actions() { return actions; },
    getSnapshot: () => snapshot,
    subscribe: all.subscribe,
    subscribeChannel: (channel, listener) => channels[channel].subscribe(listener),
  };
  function publish(next: StudioContextValue, nextActions: StudioApi, nextState: StudioState) {
    const previous = snapshot;
    const workspaceChanged = state !== nextState;
    state = nextState;
    actions = nextActions;
    snapshot = next;
    if (workspaceChanged) all.notify();
    if (workspaceChanged || previous.composerDraftByThread !== next.composerDraftByThread) channels.draft.notify();
    if (workspaceChanged || previous.sidebarSearch !== next.sidebarSearch) channels.search.notify();
  }
  return { store, publish };
}

export function StudioSubscriptions({ state, actions, inputs, children }: {
  state: StudioState;
  actions: StudioApi;
  inputs: ReturnType<typeof createStudioInputs>;
  children: ReactNode;
}) {
  const fields = useSyncExternalStore(inputs.subscribe, inputs.getSnapshot, inputs.getSnapshot);
  const value = { ...state, ...fields };
  const [{ store, publish }] = useState(() => createSelectorStore(value, actions, state));
  useLayoutEffect(() => { publish(value, actions, state); });
  return (
    <StudioStoreContext.Provider value={store}>
      <StudioContext.Provider value={value}>{children}</StudioContext.Provider>
    </StudioStoreContext.Provider>
  );
}
