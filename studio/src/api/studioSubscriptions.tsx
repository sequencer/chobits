import { useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import {
  StudioContext, StudioStoreContext,
  type StudioApi, type StudioContextValue, type StudioSelectorStore, type StudioStoreChannel,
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
  const channels = { draft: subscriptions(), search: subscriptions() };
  let snapshot: Inputs = { sidebarSearch: '', composerDraftByThread: {} };
  return {
    subscribe: changes.subscribe,
    subscribeChannel: (channel: StudioStoreChannel, listener: () => void) => channels[channel].subscribe(listener),
    getSnapshot: () => snapshot,
    setSearch(sidebarSearch: string) {
      if (sidebarSearch === snapshot.sidebarSearch) return;
      snapshot = { ...snapshot, sidebarSearch };
      channels.search.notify();
      changes.notify();
    },
    updateDrafts(update: (previous: Drafts) => Drafts) {
      const composerDraftByThread = update(snapshot.composerDraftByThread);
      if (composerDraftByThread === snapshot.composerDraftByThread) return;
      snapshot = { ...snapshot, composerDraftByThread };
      channels.draft.notify();
      changes.notify();
    },
  };
}

function createSelectorStore(initialState: StudioState, initialActions: StudioApi, inputs: ReturnType<typeof createStudioInputs>) {
  const all = subscriptions();
  let state = initialState;
  let actions = initialActions;
  let fields = inputs.getSnapshot();
  let snapshot = { ...state, ...fields };
  const store: StudioSelectorStore = {
    get actions() { return actions; },
    // Controlled inputs must see the browser edit on the first render, before layout effects.
    getSnapshot() {
      const latest = inputs.getSnapshot();
      if (fields !== latest) {
        fields = latest;
        snapshot = { ...state, ...fields };
      }
      return snapshot;
    },
    subscribe: all.subscribe,
    subscribeChannel(channel, listener) {
      const unsubscribeInput = inputs.subscribeChannel(channel, listener);
      const unsubscribeWorkspace = all.subscribe(listener);
      return () => { unsubscribeInput(); unsubscribeWorkspace(); };
    },
  };
  function publish(nextState: StudioState, nextActions: StudioApi) {
    actions = nextActions;
    if (state === nextState) return;
    state = nextState;
    fields = inputs.getSnapshot();
    snapshot = { ...state, ...fields };
    all.notify();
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
  const [{ store, publish }] = useState(() => createSelectorStore(state, actions, inputs));
  useLayoutEffect(() => { publish(state, actions); }, [publish, state, actions]);
  return (
    <StudioStoreContext.Provider value={store}>
      <StudioContext.Provider value={value}>{children}</StudioContext.Provider>
    </StudioStoreContext.Provider>
  );
}
