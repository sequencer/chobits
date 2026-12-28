import { threadActivity } from '../../lib/threadActivity';
import { memo, useEffect } from 'react';
import { Activity, ApplicationWeb, Code, Debug, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type { RightPanelMode, Thread } from '../../types/models';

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

  const { runningCount, runIndexes } = threadActivity(thread.items);
  const runsCount = runIndexes.length;
  const editorActive = rightPanelOpen && rightPanelMode === 'editor';
  const badgeNum = runningCount > 0 ? runningCount : runsCount;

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

      <button type="button" className="session-rail-btn" aria-pressed={rightPanelOpen && rightPanelMode === 'runs'} aria-label={runsCount > 0 ? `${t('tabAgentRuns')} (${runsCount})` : t('tabAgentRuns')} title={t('railRunsTitle')} onClick={() => selectMode('runs')}>
        <Activity size={18} aria-hidden="true" />
        {badgeNum > 0 && (
          <span className={`session-rail-count${runningCount > 0 ? ' is-running' : ''}`} aria-hidden="true">
            {badgeNum > 99 ? '99+' : badgeNum}
          </span>
        )}
      </button>

      {variant === 'rail' && <span className="session-rail-divider" aria-hidden="true" />}

      <button type="button" className="session-rail-btn" aria-pressed={editorActive} aria-label={openCount > 0 ? `${t('tabStudioEditor')} (${openCount})` : t('tabStudioEditor')} title={t('railEditorTitle')} onClick={() => selectMode('editor')}>
        <Code size={18} aria-hidden="true" />
        {openCount > 0 && <span className="session-rail-count" aria-hidden="true">{openCount > 99 ? '99+' : openCount}</span>}
        {hasDirty && !editorActive && <span className="session-rail-dot" aria-hidden="true" />}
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
