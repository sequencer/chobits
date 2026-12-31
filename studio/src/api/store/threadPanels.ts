import { useMemo, useState, type SetStateAction } from 'react';
import type { RightPanelMode } from '../../types/models';
import { defaultRightPanelOpen } from '../studioHelpers';

export interface ThreadPanel {
  rightPanelOpen: boolean;
  rightPanelMode: RightPanelMode;
  fileBrowserOpen: boolean;
}

function initialPanel(route: Partial<ThreadPanel> = {}): ThreadPanel {
  const rightPanelOpen = route.rightPanelOpen ?? defaultRightPanelOpen();
  const rightPanelMode = route.rightPanelMode ?? 'info';
  return {
    rightPanelOpen, rightPanelMode, fileBrowserOpen: route.fileBrowserOpen ?? false,
  };
}

// Queue navigation and panel changes together so a history restore writes to
// the destination even when React batches all updates into one render.
export function useThreadPanels(threadId: string, route: Partial<ThreadPanel>) {
  const [{ activeThreadId, panelsByThread }, setState] = useState(() => ({
    activeThreadId: threadId, panelsByThread: new Map([[threadId, initialPanel(route)]]),
  }));
  const updates = useMemo(() => {
    function patch(change: (panel: ThreadPanel) => Partial<ThreadPanel>, target?: string) {
      setState((state) => {
        const id = target ?? state.activeThreadId;
        const prev = state.panelsByThread.get(id) ?? initialPanel();
        const next = { ...prev, ...change(prev) };
        return { ...state, panelsByThread: new Map(state.panelsByThread).set(id, next) };
      });
    }
    return {
      setActiveThreadId(value: SetStateAction<string>) {
        setState((state) => {
          const id = typeof value === 'function' ? value(state.activeThreadId) : value;
          return id === state.activeThreadId ? state : { ...state, activeThreadId: id };
        });
      },
      setRightPanel(rightPanelOpen: boolean, rightPanelMode: RightPanelMode, id?: string) {
        patch(() => ({ rightPanelOpen, rightPanelMode }), id);
      },
      setFileBrowserOpenState(value: SetStateAction<boolean>, id?: string) {
        patch((panel) => ({ fileBrowserOpen: typeof value === 'function' ? value(panel.fileBrowserOpen) : value }), id);
      },
    };
  }, []);
  const panel = panelsByThread.get(activeThreadId) ?? initialPanel();
  return { activeThreadId, panelsByThread, panel, updates };
}
