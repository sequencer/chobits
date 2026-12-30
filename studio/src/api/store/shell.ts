import * as api from '../httpClient';
import { discardDraftSecretLeases } from '../../lib/secretLeaseTokens';
import type { StudioApi } from '../studioContext';
import type { ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'refreshServiceReadiness' | 'reportError'
  | 'setSearch' | 'setActionErrors' | 'setThemeState'
  | 'setTimelineFilterState' | 'setIdentityPopoverState' | 'setSiteConsoleOpenState' | 'setNewThreadModalOpen'
  | 'setNewThreadDefaultProjectId' | 'setNewProjectModalOpenState'
>;

export function createShellActions({
  connected, handleMutationFailure, refreshServiceReadiness, reportError, setSearch, setActionErrors, setThemeState, setTimelineFilterState,
  setIdentityPopoverState, setSiteConsoleOpenState, setNewThreadModalOpen, setNewThreadDefaultProjectId,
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
    setSiteConsoleOpen: setSiteConsoleOpenState,
    openNewThreadModal(defaultProjectId) { discardDraftSecretLeases(null); setNewThreadDefaultProjectId(defaultProjectId ?? null); setNewThreadModalOpen(true); },
    closeNewThreadModal() { discardDraftSecretLeases(null); setNewThreadModalOpen(false); },
    setNewProjectModalOpen: setNewProjectModalOpenState,
    refreshServiceReadiness,
    reportActionError: reportError,
    dismissActionError(id) {
      if (id !== undefined) {
        setActionErrors((prev) => prev.filter((e) => e.id !== id));
      } else {
        setActionErrors([]);
      }
    },
  } satisfies Partial<StudioApi>;
}
