import { isUncategorizedProjectId } from '../types/models';
import type { ProjectSection, CenterViewMode, RightPanelMode, SettingsSection, Thread } from '../types/models';

export interface StudioLocationLike { pathname: string; search: string; hash: string; }

export interface ParsedStudioRoute {
  centerView: CenterViewMode; threadRef: string | null; projectId: string | null; wikiSlug: string | null;
  projectSection?: ProjectSection; settingsSection?: SettingsSection; rightPanelOpen?: boolean; rightPanelMode?: RightPanelMode;
  fileBrowserOpen?: boolean; editorFile?: string | null; postSeq?: number; focusSeq?: number;
}

export interface StudioUrlState {
  centerView: CenterViewMode; threadId: string | null; projectId: string | null; wikiSlug: string | null;
  projectSection?: ProjectSection; settingsSection?: SettingsSection; rightPanelOpen: boolean; rightPanelMode: RightPanelMode;
  fileBrowserOpen: boolean; activeEditorFile?: string | null; scrollPostSeq?: number; focusPostSeq?: number;
}

const VALID_PANEL_MODES: Record<string, true> = { info: true, secrets: true, runs: true, git: true, editor: true, preview: true, devtools: true };
const TRAILING_SLASH_RE = /\/+$/;
const LEGACY_THREAD_HASH_RE = /^#thread-(\d+)(?:-post-(\d+))?$/;
const DIGITS_ONLY_RE = /^\d+$/;
const POST_HASH_RE = /^#post-(\d+)$/;
const CHOBITS_THREAD_URI_RE = /^chobits-thread:\/\/([a-z0-9._-]{1,128})\/([^/#?\s]+)(?:#post-(\d+))?$/i;

export interface ParsedChobitsThreadUri {
  homeSite: string;
  threadId: string;
  postSeq?: number;
}

export function parseChobitsThreadUri(raw: string): ParsedChobitsThreadUri | null {
  const trimmed = raw.trim();
  const m = CHOBITS_THREAD_URI_RE.exec(trimmed);
  if (!m?.[1] || !m[2]) return null;
  let threadId = m[2];
  try { threadId = decodeURIComponent(m[2]); } catch { /* keep raw segment */ }
  const postSeq = m[3] ? Number.parseInt(m[3], 10) : undefined;
  return {
    homeSite: m[1].toLowerCase(),
    threadId,
    ...(postSeq !== undefined && Number.isSafeInteger(postSeq) && postSeq >= 1 ? { postSeq } : {}),
  };
}

export function formatChobitsThreadUri(homeSite: string, threadId: string, postSeq?: number): string {
  const base = `chobits-thread://${encodeURIComponent(homeSite.toLowerCase())}/${encodeURIComponent(threadId)}`;
  return postSeq !== undefined && Number.isSafeInteger(postSeq) && postSeq >= 1 ? `${base}#post-${postSeq}` : base;
}

export function isRemoteThread(thread: Pick<Thread, 'hostSite' | 'localSiteId' | 'syncStatus'>): boolean {
  if (thread.syncStatus === 'home') return false;
  if (thread.syncStatus === 'synced' || thread.syncStatus === 'stale' || thread.syncStatus === 'syncing' || thread.syncStatus === 'revoked') {
    return true;
  }
  return Boolean(thread.localSiteId && thread.hostSite && thread.localSiteId.toLowerCase() !== thread.hostSite.toLowerCase());
}
const SETTINGS_PATHS: Record<SettingsSection, string> = {
  general: '/settings', secrets: '/settings/secrets',
  resources: '/settings/resources', 'resources-history': '/settings/resources/history',
};

const route = (centerView: CenterViewMode, extra?: Partial<ParsedStudioRoute>): ParsedStudioRoute => ({
  centerView, threadRef: null, projectId: null, wikiSlug: null, ...extra,
});

export function normalizeStudioBasePath(basePath?: string | null): string {
  const trimmed = basePath?.trim();
  if (!trimmed || trimmed === '/' || trimmed === '.') return '';
  return (trimmed.startsWith('/') ? trimmed : `/${trimmed}`).replace(TRAILING_SLASH_RE, '');
}

const resolveBase = (options?: { basePath?: string }): string =>
  normalizeStudioBasePath(
    options?.basePath !== undefined
      ? options.basePath
      : typeof import.meta !== 'undefined' && typeof import.meta.env?.BASE_URL === 'string'
        ? import.meta.env.BASE_URL
        : '/',
  );

const withBasePath = (routePath: string, base: string): string =>
  !base ? routePath : routePath === '/' ? `${base}/` : `${base}${routePath}`;

export function parseStudioLocation(
  loc: StudioLocationLike | null | undefined,
  options?: { basePath?: string },
): ParsedStudioRoute {
  if (!loc) return route('dashboard');
  const base = resolveBase(options);
  const rawPath = loc.pathname || '/';
  const relPath = !base ? rawPath : rawPath === base ? '/' : rawPath.startsWith(`${base}/`) ? rawPath.slice(base.length) || '/' : rawPath;
  const segments = relPath.split('/').filter(Boolean).map((s) => { try { return decodeURIComponent(s); } catch { return s; } });
  const hash = loc.hash || '';

  if (segments.length === 0) {
    const legacy = LEGACY_THREAD_HASH_RE.exec(hash);
    const seq = legacy?.[2] ? Number.parseInt(legacy[2], 10) : undefined;
    return legacy?.[1] ? route('thread', { threadRef: legacy[1], postSeq: Number.isFinite(seq) ? seq : undefined }) : route('dashboard');
  }

  const [head, s1, s2, s3] = segments;
  if (head === 'wiki' && segments.length === 1) return route('wiki');
  if ((head === 'cronjobs' || head === 'automations') && segments.length === 1) return route('cronjobs');
  if (head === 'settings') {
    const settingsSection: SettingsSection =
      (s1 === 'resources' && s2 === 'history') || s1 === 'approvals' ? 'resources-history'
      : s1 === 'resources' ? 'resources'
      : s1 === 'secrets' || s1 === 'credentials' ? 'secrets'
      : 'general';
    return route('settings', { settingsSection });
  }
  if (head === 'projects' && s1) {
    if (s2 === 'wiki') return route('project-wiki', { projectId: s1, wikiSlug: s3 ?? null });
    if (segments.length === 3 && (s2 === 'threads' || s2 === 'board' || s2 === 'settings')) {
      if (isUncategorizedProjectId(s1) && s2 !== 'threads') return route('project', { projectId: s1 });
      return route('project', { projectId: s1, projectSection: s2 });
    }
    if (segments.length === 2) return route('project', { projectId: s1 });
  }
  if ((head === 'threads' || head === 't') && s1) {
    const params = new URLSearchParams(loc.search || '');
    const panel = params.get('panel');
    const rightPanelOpen = panel === 'none' ? false : panel && VALID_PANEL_MODES[panel] ? true : undefined;
    const focusParam = params.get('focus');
    const parsedFocus = focusParam && DIGITS_ONLY_RE.test(focusParam) ? Number.parseInt(focusParam, 10) : undefined;
    const postSeqRaw = POST_HASH_RE.exec(hash)?.[1];
    const postSeq = postSeqRaw ? Number.parseInt(postSeqRaw, 10) : undefined;
    return route('thread', {
      threadRef: s1,
      rightPanelOpen,
      rightPanelMode: rightPanelOpen ? (panel as RightPanelMode) : undefined,
      fileBrowserOpen: params.get('tree') === '1' ? true : undefined,
      editorFile: params.get('file') || undefined,
      postSeq: Number.isFinite(postSeq) ? postSeq : undefined,
      focusSeq: parsedFocus !== undefined && Number.isSafeInteger(parsedFocus) && parsedFocus >= 1 ? parsedFocus : undefined,
    });
  }
  return route('dashboard');
}

export function resolveThreadFromRef(threads: readonly Thread[], threadRef: string | null | undefined): Thread | undefined {
  if (!threadRef) return undefined;
  const parsedUri = parseChobitsThreadUri(threadRef);
  if (parsedUri) {
    // Strictly match canonical (homeSite, threadId); never compare canonical ID with local `rth-…` key (R08).
    return threads.find(
      (t) =>
        t.hostSite.toLowerCase() === parsedUri.homeSite &&
        (t.threadId ?? t.id) === parsedUri.threadId,
    );
  }
  const exact = threads.find((t) => t.id === threadRef);
  if (exact) return exact;
  // Only resolve bare numeric #iid against home-hosted threads.
  if (DIGITS_ONLY_RE.test(threadRef)) {
    return threads.find((t) => !isRemoteThread(t) && String(t.iid) === threadRef);
  }
  return undefined;
}

export function buildStudioUrl(input: StudioUrlState, options?: { basePath?: string }): string {
  const base = resolveBase(options);
  switch (input.centerView) {
    case 'dashboard': return withBasePath('/', base);
    case 'wiki': return withBasePath('/wiki', base);
    case 'cronjobs': return withBasePath('/cronjobs', base);
    case 'settings': return withBasePath(SETTINGS_PATHS[input.settingsSection ?? 'general'] ?? '/settings', base);
    case 'project': return withBasePath(input.projectId ? `/projects/${encodeURIComponent(input.projectId)}${input.projectSection ? '/' + input.projectSection : ''}` : '/', base);
    case 'project-wiki':
      return withBasePath(input.projectId ? `/projects/${encodeURIComponent(input.projectId)}/wiki${input.wikiSlug ? `/${encodeURIComponent(input.wikiSlug)}` : ''}` : '/', base);
    case 'thread': {
      if (!input.threadId) return withBasePath('/', base);
      const basePath = withBasePath(`/threads/${encodeURIComponent(input.threadId)}`, base);
      const params = new URLSearchParams();
      if (!input.rightPanelOpen) params.set('panel', 'none');
      else if (input.rightPanelMode !== 'info') {
        params.set('panel', input.rightPanelMode);
        if (input.rightPanelMode === 'editor') {
          if (input.activeEditorFile) params.set('file', input.activeEditorFile);
          if (input.fileBrowserOpen) params.set('tree', '1');
        }
      }
      if (input.focusPostSeq !== undefined && Number.isSafeInteger(input.focusPostSeq) && input.focusPostSeq >= 1) {
        params.set('focus', String(input.focusPostSeq));
      }
      const query = params.toString();
      const hash = input.scrollPostSeq !== undefined && Number.isFinite(input.scrollPostSeq) ? `#post-${input.scrollPostSeq}` : '';
      return `${basePath}${query ? `?${query}` : ''}${hash}`;
    }
  }
}
