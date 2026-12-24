import { memo, useEffect } from 'react';
import { Activity, Code, Debug, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { Thread } from '../../types/models';

export interface RightRailSwitcherProps {
  thread: Thread;
}

export const RightRailSwitcher = memo(function RightRailSwitcher({ thread }: RightRailSwitcherProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const actions = useStudioActions();
  const { rightPanelOpen, rightPanelMode, openCount, hasDirty } = useStudioSelector((s) => {
    const files = s.filesByThread[thread.id];
    const tabs = s.openTabsByThread[thread.id];
    return {
      rightPanelOpen: s.rightPanelOpen,
      rightPanelMode: s.rightPanelMode,
      openCount: tabs ? tabs.length : 0,
      hasDirty: files ? files.some((f) => f.content !== f.savedContent) : false,
    };
  }, shallowEqual);

  let runsCount = 0;
  let runningCount = 0;
  for (const item of thread.items) {
    if (item.type === 'run') { runsCount++; if (item.status === 'running') runningCount++; }
  }
  const editorActive = rightPanelOpen && rightPanelMode === 'editor';
  const badgeNum = runningCount > 0 ? runningCount : runsCount;

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!e.repeat && (e.ctrlKey || e.metaKey) && e.shiftKey && e.code === 'Period') {
        e.preventDefault();
        actions.toggleRightPanelMode('devtools', thread.id);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [actions, thread.id]);

  return (
    <aside className="session-rail" aria-label={t('rightPanelModeAria')}>
      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'info'} aria-label={t('tabThreadInfo')} title={t('railInspectorTitle')} onClick={() => actions.toggleRightPanelMode('info', thread.id)}>
        <SettingsAdjust size={18} aria-hidden="true" />
      </button>

      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'runs'} aria-label={runsCount > 0 ? `${t('tabAgentRuns')} (${runsCount})` : t('tabAgentRuns')} title={t('railRunsTitle')} onClick={() => actions.toggleRightPanelMode('runs', thread.id)}>
        <Activity size={18} aria-hidden="true" />
        {badgeNum > 0 && (
          <span className={`session-rail-count${runningCount > 0 ? ' is-running' : ''}`} aria-hidden="true">
            {badgeNum > 99 ? '99+' : badgeNum}
          </span>
        )}
      </button>

      <span className="session-rail-divider" aria-hidden="true" />

      <button type="button" className="session-rail-btn" aria-pressed={editorActive} aria-label={openCount > 0 ? `${t('tabStudioEditor')} (${openCount})` : t('tabStudioEditor')} title={t('railEditorTitle')} onClick={() => actions.toggleRightPanelMode('editor', thread.id)}>
        <Code size={18} aria-hidden="true" />
        {openCount > 0 && <span className="session-rail-count" aria-hidden="true">{openCount > 99 ? '99+' : openCount}</span>}
        {hasDirty && !editorActive && <span className="session-rail-dot" aria-hidden="true" />}
      </button>

      <div className="session-rail-bottom">
        <span className="session-rail-divider" aria-hidden="true" />
        <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'devtools'} aria-label={t('tabDshDevtools')} title={t('railDevtoolsTitle')} data-testid="rail-devtools-btn" onClick={() => actions.toggleRightPanelMode('devtools', thread.id)}>
          <Debug size={18} aria-hidden="true" />
        </button>
      </div>
    </aside>
  );
});
