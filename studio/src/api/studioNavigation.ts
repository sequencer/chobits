import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, type CenterViewMode, type ProjectSection } from '../types/models';

interface NavigationState {
  centerView: CenterViewMode;
  activeProjectId: string | null;
  projectSection?: ProjectSection;
}

export type NavigationAction =
  | { type: 'navigate'; view: CenterViewMode; projectId?: string; projectSection?: ProjectSection }
  | { type: 'replaceProject'; from: string; to: string }
  | { type: 'refreshProjects'; projects: readonly { id: string }[] };

export function navigationReducer(state: NavigationState, action: NavigationAction): NavigationState {
  switch (action.type) {
    case 'navigate': {
      const activeProjectId = action.projectId ?? null;
      return state.centerView === action.view && state.activeProjectId === activeProjectId && state.projectSection === action.projectSection
        ? state
        : { centerView: action.view, activeProjectId, projectSection: action.projectSection };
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
