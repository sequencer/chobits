import { threadActivity } from '../../lib/threadActivity';
import { memo, useEffect, useMemo } from 'react';
import { Activity, ApplicationWeb, Branch, Code, Debug, Locked, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { deriveWorkspaceGitRepos } from '../../files/workspaceGit';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { RightPanelMode, Thread, ThreadManagedRepository, WorkspaceFile } from '../../types/models';

const EMPTY_FILES: WorkspaceFile[] = [];
const EMPTY_REPOS: ThreadManagedRepository[] = [];

export interface RightRailSwitcherProps {
  thread: Thread;
  previewAvailable?: boolean;
  variant?: 'rail' | 'bar';
}

export const RightRailSwitcher = memo(function RightRailSwitcher({
  thread,
  variant = 'rail', previewAvailable,
}: RightRailSwitcherProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const actions = useStudioActions();
  const { rightPanelOpen, rightPanelMode, openCount, files, gitRepo, managedRepos, slug } = useStudioSelector((s) => {
    const tabs = s.openTabsByThread[thread.id];
    return {
      rightPanelOpen: s.rightPanelOpen,
      rightPanelMode: s.rightPanelMode,
      openCount: tabs ? tabs.length : 0,
      files: s.filesByThread[thread.id] ?? EMPTY_FILES,
      gitRepo: s.gitByThread[thread.id],
      managedRepos: s.threadRepositoriesByThread[thread.id] ?? EMPTY_REPOS,
      slug: s.getThreadWorkspaceSlug(thread),
    };
  }, shallowEqual);

  const { runningCount, runIndexes } = threadActivity(thread.items);
  const runsCount = runIndexes.length;
  const gitActive = rightPanelOpen && rightPanelMode === 'git';
  const editorActive = rightPanelOpen && rightPanelMode === 'editor';
  const badgeNum = runningCount > 0 ? runningCount : runsCount;
  const cloningRepoCount = useMemo(
    () => managedRepos.filter((r) => r.cloneStatus === 'cloning').length,
    [managedRepos],
  );
  const gitChangeCount = useMemo(() => {
    const model = deriveWorkspaceGitRepos(`/workspaces/${slug}`, files, gitRepo);
    return model.repos.reduce((sum, r) => sum + r.status.changes.filter((c) => c.kind !== 'ignored').length, 0);
  }, [files, gitRepo, slug]);
  const gitBadgeNum = cloningRepoCount > 0 ? cloningRepoCount : gitChangeCount;

  useEffect(() => {
    if (variant !== 'rail') return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      if (!e.repeat && (e.ctrlKey || e.metaKey) && e.shiftKey && e.code === 'Period') {
        e.preventDefault();
        actions.toggleRightPanelMode('devtools', thread.id);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [actions, thread.id, variant]);

  const selectMode = (mode: RightPanelMode) => {
    if (variant === 'bar' && rightPanelOpen && rightPanelMode === mode) return;
    actions.toggleRightPanelMode(mode, thread.id);
  };

  const buttons = (
    <>
      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'info'} aria-label={t('tabThreadInfo')} title={t('railInspectorTitle')} onClick={() => selectMode('info')}>
        <SettingsAdjust size={18} aria-hidden="true" />
      </button>

      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'secrets'} aria-label={t('tabThreadSecrets')} title={t('railSecretsTitle')} data-testid="rail-secrets-btn" onClick={() => selectMode('secrets')}>
        <Locked size={18} aria-hidden="true" />
      </button>

      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'runs'} aria-label={runsCount > 0 ? `${t('tabAgentRuns')} (${runsCount})` : t('tabAgentRuns')} title={t('railRunsTitle')} onClick={() => selectMode('runs')}>
        <Activity size={18} aria-hidden="true" />
        {badgeNum > 0 && (
          <span className={`session-rail-count${runningCount > 0 ? ' is-running' : ''}`} aria-hidden="true">
            {badgeNum > 99 ? '99+' : badgeNum}
          </span>
        )}
      </button>

      {variant === 'rail' && <span className="session-rail-divider" aria-hidden="true" />}

      <button type="button" className="session-rail-btn" aria-pressed={gitActive} aria-label={gitBadgeNum > 0 ? `${t('tabGit')} (${gitBadgeNum})` : t('tabGit')} title={t('railGitTitle')} data-testid="rail-git-btn" onClick={() => selectMode('git')}>
        <Branch size={18} aria-hidden="true" />
        {gitBadgeNum > 0 && (
          <span className={`session-rail-count${cloningRepoCount > 0 ? ' is-running' : ''}`} aria-hidden="true">
            {gitBadgeNum > 99 ? '99+' : gitBadgeNum}
          </span>
        )}
      </button>

      <button type="button" className="session-rail-btn" aria-pressed={editorActive} aria-label={openCount > 0 ? `${t('tabStudioEditor')} (${openCount})` : t('tabStudioEditor')} title={t('railEditorTitle')} onClick={() => selectMode('editor')}>
        <Code size={18} aria-hidden="true" />
        {openCount > 0 && <span className="session-rail-count" aria-hidden="true">{openCount > 99 ? '99+' : openCount}</span>}
      </button>

      {previewAvailable && (
        <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'preview'}
          aria-label={t('tabPreview')} title={t('tabPreview')} onClick={() => selectMode('preview')}>
          <ApplicationWeb size={18} aria-hidden="true" />
        </button>
      )}

      {variant === 'rail' ? (
        <div className="session-rail-bottom">
          <span className="session-rail-divider" aria-hidden="true" />
          <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'devtools'} aria-label={t('tabDevtools')} title={t('railDevtoolsTitle')} data-testid="rail-devtools-btn" onClick={() => selectMode('devtools')}>
            <Debug size={18} aria-hidden="true" />
          </button>
        </div>
      ) : (
        <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'devtools'} aria-label={t('tabDevtools')} title={t('railDevtoolsTitle')} data-testid="rail-devtools-btn" onClick={() => selectMode('devtools')}>
          <Debug size={18} aria-hidden="true" />
        </button>
      )}
    </>
  );

  if (variant === 'bar') {
    return (
      <div className="cb-mobile-sheet-tabs" role="toolbar" aria-label={t('rightPanelModeAria')}>
        {buttons}
      </div>
    );
  }

  return (
    <aside className="session-rail" aria-label={t('rightPanelModeAria')}>
      {buttons}
    </aside>
  );
});
