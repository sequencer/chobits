import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, type CenterViewMode } from '../types/models';

interface NavigationState {
  centerView: CenterViewMode;
  activeProjectId: string | null;
}

export type NavigationAction =
  | { type: 'navigate'; view: CenterViewMode; projectId?: string }
  | { type: 'replaceProject'; from: string; to: string }
  | { type: 'refreshProjects'; projects: readonly { id: string }[] };

export function navigationReducer(state: NavigationState, action: NavigationAction): NavigationState {
  switch (action.type) {
    case 'navigate': {
      const activeProjectId = action.projectId ?? null;
      return state.centerView === action.view && state.activeProjectId === activeProjectId
        ? state
        : { centerView: action.view, activeProjectId };
    }
    case 'replaceProject':
      return state.activeProjectId === action.from ? { ...state, activeProjectId: action.to } : state;
    case 'refreshProjects': {
      const id = state.activeProjectId;
      if (!id || isUncategorizedProjectId(id) || action.projects.some((p) => p.id === id)) return state;
      return {
        centerView: state.centerView === 'project-wiki' ? 'project' : state.centerView,
        activeProjectId: UNCATEGORIZED_PROJECT_ID,
      };
    }
  }
}
