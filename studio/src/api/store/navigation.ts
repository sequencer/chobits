import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId } from '../../types/models';
import { canViewProjectHelper } from '../studioPermissions';
import type { StudioApi } from '../studioContext';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loadThreadWorkspace' | 'loadThreadRepositories' | 'navigate' | 'showThread' | 'focusThread' | 'nextScrollNonce'
  | 'setDashboardExpandedPane' | 'setSettingsSection' | 'setScrollTargetSeq' | 'setThreadFocusSeqState' | 'setRightPanelOpen'
  | 'setRightPanelMode' | 'setSelectedRunIdByThread' | 'setActiveWikiSlugByProject' | 'setWikiDraftMode'
> & ReadState<
  | 'activeThreadId' | 'centerView' | 'dashboardExpandedPane'
  | 'getThreadAccess' | 'getViewerAttention'
  | 'isSiteAdmin' | 'projectsById' | 'rightPanelMode'
  | 'rightPanelOpen' | 'threads' | 'threadsById' | 'viewer'
>;

export function createNavigationActions({
  read, connected, loadThreadWorkspace, loadThreadRepositories, navigate, showThread, focusThread, nextScrollNonce,
  setDashboardExpandedPane, setSettingsSection, setScrollTargetSeq, setThreadFocusSeqState, setRightPanelOpen, setRightPanelMode,
  setSelectedRunIdByThread, setActiveWikiSlugByProject, setWikiDraftMode,
}: Dependencies) {
  return {
    openDashboard(expandPane) {
      navigate({ type: 'navigate', view: 'dashboard' });
      setDashboardExpandedPane(expandPane ?? 'none');
    },
    setDashboardExpandedPane(pane) {
      setDashboardExpandedPane(pane);
    },
    openDashboardAttention() {
      const cur = read();
      const { actionableApprovalsCount, unhandledMentionsCount } = cur.getViewerAttention();
      let nextPane: 'none' | 'approvals' | 'mentions' = 'none';
      if (cur.centerView === 'dashboard') {
        if (cur.dashboardExpandedPane === 'approvals' && unhandledMentionsCount > 0) nextPane = 'mentions';
        else if (cur.dashboardExpandedPane === 'mentions' && actionableApprovalsCount > 0) nextPane = 'approvals';
        else if (actionableApprovalsCount > 0) nextPane = 'approvals';
        else if (unhandledMentionsCount > 0) nextPane = 'mentions';
      } else if (actionableApprovalsCount > 0) {
        nextPane = 'approvals';
      } else if (unhandledMentionsCount > 0) {
        nextPane = 'mentions';
      }
      navigate({ type: 'navigate', view: 'dashboard' });
      setDashboardExpandedPane(nextPane);
    },
    openGlobalWiki() { navigate({ type: 'navigate', view: 'wiki' }); setWikiDraftMode('view'); },
    openCronjobsPage() { navigate({ type: 'navigate', view: 'cronjobs' }); },
    openUserSettings(section = 'general') { setSettingsSection(section); navigate({ type: 'navigate', view: 'settings' }); },
    openProjectDashboard(projectId, projectSection) {
      const cur = read();
      if (isUncategorizedProjectId(projectId)) { setWikiDraftMode('view'); navigate({ type: 'navigate', view: 'project', projectId: UNCATEGORIZED_PROJECT_ID, projectSection: projectSection === 'threads' ? projectSection : undefined }); return; }
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
      setWikiDraftMode('view'); navigate({ type: 'navigate', view: 'project', projectId, projectSection });
    },
    openProjectWiki(projectId, slug) {
      const cur = read();
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
      if (slug) setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: slug }));
      setWikiDraftMode('view'); navigate({ type: 'navigate', view: 'project-wiki', projectId });
    },
    openThread(threadId, scrollToSeq) {
      const cur = read();
      const target = cur.threadsById.get(threadId);
      if (!target || !cur.getThreadAccess(target).canRead) return;
      showThread(threadId);
      if (threadId !== cur.activeThreadId || scrollToSeq === undefined) setThreadFocusSeqState(null);
      setScrollTargetSeq(scrollToSeq !== undefined ? { seq: scrollToSeq, nonce: nextScrollNonce() } : null);
      if (connected) {
        if (cur.rightPanelOpen && (cur.rightPanelMode === 'editor' || cur.rightPanelMode === 'git')) {
          void loadThreadWorkspace(threadId);
          if (cur.rightPanelMode === 'git') void loadThreadRepositories(threadId);
        }
      }
    },
    setThreadFocusSeq: focusThread,
    selectThreadRun(threadId, runId) { setSelectedRunIdByThread((p) => ({ ...p, [threadId]: runId })); },
    openRunInspector(runId, threadId) {
      const cur = read();
      const tid = threadId ?? cur.threads.find((t) => t.items.some((item) => item.type === 'run' && (item.runId === runId || item.id === runId)))?.id ?? cur.activeThreadId;
      if (tid) setSelectedRunIdByThread((p) => ({ ...p, [tid]: runId }));
      setRightPanelOpen(true); setRightPanelMode('runs');
    },
  } satisfies Partial<StudioApi>;
}
