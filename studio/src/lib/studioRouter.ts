import type {
  CenterViewMode,
  RightPanelMode,
  SettingsSection,
  Thread,
} from '../types/models';

export interface StudioLocationLike {
  pathname: string;
  search: string;
  hash: string;
}

export interface ParsedStudioRoute {
  centerView: CenterViewMode;
  threadRef: string | null;
  projectId: string | null;
  wikiSlug: string | null;
  settingsSection?: SettingsSection;
  rightPanelOpen?: boolean;
  rightPanelMode?: RightPanelMode;
  fileBrowserOpen?: boolean;
  editorFile?: string | null;
  postSeq?: number;
  focusSeq?: number;
}

export interface StudioUrlState {
  centerView: CenterViewMode;
  threadId: string | null;
  projectId: string | null;
  wikiSlug: string | null;
  settingsSection?: SettingsSection;
  rightPanelOpen: boolean;
  rightPanelMode: RightPanelMode;
  fileBrowserOpen: boolean;
  activeEditorFile?: string | null;
  scrollPostSeq?: number;
  focusPostSeq?: number;
}

function decodeSegment(seg: string): string {
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

const VALID_PANEL_MODES: ReadonlySet<string> = new Set([
  'info',
  'runs',
  'editor',
  'devtools',
]);

/**
 * Parses `window.location` (pathname + search + hash) into initial Studio view state.
 * Safe in headless Node environments when passed `null` or `undefined`.
 */
export function parseStudioLocation(
  loc: StudioLocationLike | null | undefined,
): ParsedStudioRoute {
  if (!loc) {
    return {
      centerView: 'dashboard',
      threadRef: null,
      projectId: null,
      wikiSlug: null,
    };
  }

  const segments = (loc.pathname || '/')
    .split('/')
    .filter((s) => s.length > 0)
    .map(decodeSegment);

  const hash = loc.hash || '';
  const search = loc.search || '';

  if (segments.length === 0) {
    const legacyMatch = hash.match(/^#thread-(\d+)(?:-post-(\d+))?$/);
    if (legacyMatch?.[1]) {
      const postSeq = legacyMatch[2] ? Number.parseInt(legacyMatch[2], 10) : undefined;
      return {
        centerView: 'thread',
        threadRef: legacyMatch[1],
        projectId: null,
        wikiSlug: null,
        postSeq: postSeq !== undefined && Number.isFinite(postSeq) ? postSeq : undefined,
      };
    }
    return {
      centerView: 'dashboard',
      threadRef: null,
      projectId: null,
      wikiSlug: null,
    };
  }

  const head = segments[0];

  if (head === 'wiki' && segments.length === 1) {
    return {
      centerView: 'wiki',
      threadRef: null,
      projectId: null,
      wikiSlug: null,
    };
  }

  if (head === 'settings') {
    const sub = segments[1];
    const sub2 = segments[2];
    const settingsSection: SettingsSection =
      (sub === 'resources' && sub2 === 'history') || sub === 'approvals'
        ? 'resources-history'
        : sub === 'resources'
          ? 'resources'
          : sub === 'harnesses' ? 'harnesses' : 'general';
    return {
      centerView: 'settings',
      threadRef: null,
      projectId: null,
      wikiSlug: null,
      settingsSection,
    };
  }

  if (head === 'projects' && segments[1]) {
    const projectId = segments[1];
    if (segments[2] === 'wiki') {
      const wikiSlug = segments[3] ?? null;
      return {
        centerView: 'project-wiki',
        threadRef: null,
        projectId,
        wikiSlug,
      };
    }
    if (segments.length === 2) {
      return {
        centerView: 'project',
        threadRef: null,
        projectId,
        wikiSlug: null,
      };
    }
  }

  if ((head === 'threads' || head === 't') && segments[1]) {
    const threadRef = segments[1];
    const params = new URLSearchParams(search);
    const panelParam = params.get('panel');

    let rightPanelOpen: boolean | undefined;
    let rightPanelMode: RightPanelMode | undefined;
    if (panelParam === 'none') {
      rightPanelOpen = false;
    } else if (panelParam && VALID_PANEL_MODES.has(panelParam)) {
      rightPanelOpen = true;
      rightPanelMode = panelParam as RightPanelMode;
    }

    const fileParam = params.get('file');
    const treeParam = params.get('tree');
    const fileBrowserOpen = treeParam === '1' ? true : undefined;

    const focusParam = params.get('focus');
    let focusSeq: number | undefined;
    if (focusParam && /^\d+$/.test(focusParam)) {
      const parsedFocus = Number.parseInt(focusParam, 10);
      if (Number.isSafeInteger(parsedFocus) && parsedFocus >= 1) {
        focusSeq = parsedFocus;
      }
    }

    const postMatch = hash.match(/^#post-(\d+)$/);
    const parsedSeq = postMatch?.[1] ? Number.parseInt(postMatch[1], 10) : undefined;

    return {
      centerView: 'thread',
      threadRef,
      projectId: null,
      wikiSlug: null,
      rightPanelOpen,
      rightPanelMode,
      fileBrowserOpen,
      editorFile: fileParam || undefined,
      postSeq: parsedSeq !== undefined && Number.isFinite(parsedSeq) ? parsedSeq : undefined,
      focusSeq,
    };
  }

  return {
    centerView: 'dashboard',
    threadRef: null,
    projectId: null,
    wikiSlug: null,
  };
}

/**
 * Resolves a thread from either its canonical `id` or numeric `iid`.
 */
export function resolveThreadFromRef(
  threads: readonly Thread[],
  threadRef: string | null | undefined,
): Thread | undefined {
  if (!threadRef) return undefined;
  const exact = threads.find((t) => t.id === threadRef);
  if (exact) return exact;
  return threads.find((t) => String(t.iid) === threadRef);
}

/**
 * Serializes Studio navigation & sub-panel state into a canonical URL (`pathname + search + hash`).
 */
export function buildStudioUrl(input: StudioUrlState): string {
  switch (input.centerView) {
    case 'dashboard':
      return '/';
    case 'wiki':
      return '/wiki';
    case 'settings':
      if (input.settingsSection === 'harnesses') return '/settings/harnesses';
      if (input.settingsSection === 'resources-history') {
        return '/settings/resources/history';
      }
      if (input.settingsSection === 'resources') {
        return '/settings/resources';
      }
      return '/settings';
    case 'project':
      return input.projectId ? `/projects/${encodeURIComponent(input.projectId)}` : '/';
    case 'project-wiki':
      if (!input.projectId) return '/';
      return input.wikiSlug
        ? `/projects/${encodeURIComponent(input.projectId)}/wiki/${encodeURIComponent(input.wikiSlug)}`
        : `/projects/${encodeURIComponent(input.projectId)}/wiki`;
    case 'thread': {
      if (!input.threadId) return '/';
      const basePath = `/threads/${encodeURIComponent(input.threadId)}`;
      const params = new URLSearchParams();

      if (!input.rightPanelOpen) {
        params.set('panel', 'none');
      } else if (input.rightPanelMode !== 'info') {
        params.set('panel', input.rightPanelMode);
        if (input.rightPanelMode === 'editor') {
          if (input.activeEditorFile) {
            params.set('file', input.activeEditorFile);
          }
          if (input.fileBrowserOpen) {
            params.set('tree', '1');
          }
        }
      }

      if (
        input.focusPostSeq !== undefined &&
        Number.isSafeInteger(input.focusPostSeq) &&
        input.focusPostSeq >= 1
      ) {
        params.set('focus', String(input.focusPostSeq));
      }

      const query = params.toString();
      const hash =
        input.scrollPostSeq !== undefined && Number.isFinite(input.scrollPostSeq)
          ? `#post-${input.scrollPostSeq}`
          : '';
      return `${basePath}${query ? `?${query}` : ''}${hash}`;
    }
  }
}
