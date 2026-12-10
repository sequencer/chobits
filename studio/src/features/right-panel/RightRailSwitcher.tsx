import { Activity, Code2, SlidersHorizontal } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread, ThreadRunItem } from '../../types/models';

export interface RightRailSwitcherProps {
  thread: Thread;
}

/**
 * meka-studio-style far-right vertical page switcher rail (44px) for toggling
 * between the Thread Inspector, Agent Run Status, and the Studio Monaco Editor.
 */
export function RightRailSwitcher({ thread }: RightRailSwitcherProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const {
    rightPanelOpen,
    rightPanelMode,
    openTabsByThread,
    filesByThread,
    toggleRightPanelMode,
  } = useStudio();

  const files = filesByThread[thread.id] ?? [];
  const openTabs = openTabsByThread[thread.id] ?? [];
  const openCount = openTabs.length;
  const hasDirty = files.some((f) => f.content !== f.savedContent);

  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  const runningCount = runs.filter((run) => run.status === 'running').length;

  const infoActive = rightPanelOpen && rightPanelMode === 'info';
  const runsActive = rightPanelOpen && rightPanelMode === 'runs';
  const editorActive = rightPanelOpen && rightPanelMode === 'editor';

  return (
    <aside className="session-rail" aria-label={t('rightPanelModeAria')}>
      <button
        type="button"
        className="session-rail-btn"
        aria-pressed={infoActive}
        aria-label={t('tabThreadInfo')}
        title={t('railInspectorTitle')}
        onClick={() => toggleRightPanelMode('info', thread.id)}
      >
        <SlidersHorizontal size={18} aria-hidden="true" />
      </button>

      <button
        type="button"
        className="session-rail-btn"
        aria-pressed={runsActive}
        aria-label={
          runs.length > 0 ? `${t('tabAgentRuns')} (${runs.length})` : t('tabAgentRuns')
        }
        title={t('railRunsTitle')}
        onClick={() => toggleRightPanelMode('runs', thread.id)}
      >
        <Activity size={18} aria-hidden="true" />
        {runningCount > 0 ? (
          <span className="session-rail-count is-running" aria-hidden="true">
            {runningCount > 99 ? '99+' : runningCount}
          </span>
        ) : (
          runs.length > 0 && (
            <span className="session-rail-count" aria-hidden="true">
              {runs.length > 99 ? '99+' : runs.length}
            </span>
          )
        )}
      </button>

      <span className="session-rail-divider" aria-hidden="true" />

      <button
        type="button"
        className="session-rail-btn"
        aria-pressed={editorActive}
        aria-label={
          openCount > 0 ? `${t('tabStudioEditor')} (${openCount})` : t('tabStudioEditor')
        }
        title={t('railEditorTitle')}
        onClick={() => toggleRightPanelMode('editor', thread.id)}
      >
        <Code2 size={18} aria-hidden="true" />
        {openCount > 0 && (
          <span className="session-rail-count" aria-hidden="true">
            {openCount > 99 ? '99+' : openCount}
          </span>
        )}
        {hasDirty && !editorActive && (
          <span className="session-rail-dot" aria-hidden="true" />
        )}
      </button>
    </aside>
  );
}
