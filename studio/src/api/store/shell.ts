import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import type { ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'refreshServiceReadiness' | 'reportError'
  | 'setSearch' | 'setActionError' | 'setThemeState'
  | 'setTimelineFilterState' | 'setIdentityPopoverState' | 'setDirectoryOpenState' | 'setNewThreadModalOpen'
  | 'setNewThreadDefaultProjectId' | 'setNewProjectModalOpenState'
>;

export function createShellActions({
  connected, handleMutationFailure, refreshServiceReadiness, reportError, setSearch, setActionError, setThemeState, setTimelineFilterState,
  setIdentityPopoverState, setDirectoryOpenState, setNewThreadModalOpen, setNewThreadDefaultProjectId,
  setNewProjectModalOpenState,
}: Dependencies) {
  return {
    setTheme(nextTheme) {
      setThemeState(nextTheme);
      if (connected) {
        void api.apiUpdatePreferences({ theme: nextTheme }).catch((err) => handleMutationFailure(err));
      }
    },
    setSidebarSearch: setSearch,
    setTimelineFilter: setTimelineFilterState,
    setIdentityPopover: setIdentityPopoverState,
    setDirectoryOpen: setDirectoryOpenState,
    openNewThreadModal(defaultProjectId) { setNewThreadDefaultProjectId(defaultProjectId ?? null); setNewThreadModalOpen(true); },
    closeNewThreadModal() { setNewThreadModalOpen(false); },
    setNewProjectModalOpen: setNewProjectModalOpenState,
    refreshServiceReadiness,
    reportActionError: reportError,
    dismissActionError() {
      setActionError(null);
    },
  } satisfies Partial<StudioApi>;
}
