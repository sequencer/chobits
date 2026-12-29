import { runningAgentsFor } from '../../lib/threadActivity';
import { memo, useEffect, useId, useMemo, useRef, useState, type CSSProperties, type JSX } from 'react';
import { durationFast01, durationFast02, durationModerate01, durationModerate02 } from '@carbon/motion';
import { Button, Column, Grid, Theme, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import {
  Add, ArrowRight, ArrowUpRight, Book, Checkmark, CheckmarkOutline, ChevronDown,
  ChevronLeft, ChevronRight, ChevronUp, Close, Earth, InProgress, Maximize, Minimize,
} from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIcon } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { translateIdentityStatus, translateRoleLabel, translateSiteStatus } from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { isRemoteThread } from '../../lib/studioRouter';
import type { Identity, SiteInfo, Thread } from '../../types/models';
import './dashboard.scss';

type ExpandedPane = 'none' | 'approvals' | 'mentions';

const VERTICAL_POSTER_BARS = Array.from({ length: 24 }, (_, idx) => 10 + idx * 10.5);
const HORIZONTAL_BANNER_BARS = Array.from({ length: 8 }, (_, idx) => 10 + idx * 10.5);

const FAST_01_MS = Number.parseInt(durationFast01, 10);
const FAST_02_MS = Number.parseInt(durationFast02, 10);
const MODERATE_01_MS = Number.parseInt(durationModerate01, 10);
const MODERATE_02_MS = Number.parseInt(durationModerate02, 10);
const ITEM_EXIT_TOTAL_MS = Math.max(MODERATE_02_MS, FAST_02_MS + MODERATE_01_MS);

function computeCascadeStepMs(count: number): number {
  if (count <= 1) return 0;
  return Math.max(Math.round(FAST_01_MS / 2), Math.min(FAST_01_MS, Math.round((MODERATE_02_MS * 2.5) / count)));
}

function formatMentionSnippet(body: string): string {
  const lines = body.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.length > 0 && !l.startsWith('>') && !l.startsWith('```'));
  const raw = lines.length > 0 ? lines.join(' ') : body;
  return prettifyPlainTextMentions(raw.replace(/`([^`]+)`/g, '$1').replace(/\*\*([^*]+)\*\*/g, '$1'), { mode: 'name-only' }).replace(/\s+/g, ' ').trim();
}

function ReversedRebusPosterVertical(): JSX.Element {
  const maskId = `cb-rebus-v-mask-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  return (
    <svg className="cb-2x-rebus-svg cb-2x-rebus-svg--vertical" viewBox="0 0 144 268" fill="none" aria-hidden="true">
      <defs>
        <mask id={maskId}>
          <rect width="144" height="268" fill="black" />
          <g fill="white">{VERTICAL_POSTER_BARS.map((y) => <rect key={y} x="0" y={y} width="144" height="6.5" />)}</g>
          <g fill="black">
            <circle cx="59" cy="49" r="7" /><circle cx="85" cy="49" r="7" />
            <rect x="59" y="69" width="26" height="8" rx="3" />
            <rect x="59" y="209" width="26" height="8" rx="1.5" /><rect x="68" y="200" width="8" height="26" rx="1.5" />
          </g>
        </mask>
      </defs>
      <g mask={`url(#${maskId})`} className="cb-2x-rebus-artwork">
        <g className="cb-2x-rebus-primary">
          <rect x="62" y="10" width="20" height="7" rx="3.5" /><rect x="68" y="15" width="8" height="8" />
          <rect x="42" y="20.5" width="60" height="63.5" rx="13" />
          <rect x="33" y="41.5" width="7" height="25" rx="2" /><rect x="104" y="41.5" width="7" height="25" rx="2" />
        </g>
        <g className="cb-2x-rebus-secondary">
          <polygon points="46,105 58,105 36,133 58,161 46,161 24,133" />
          <polygon points="75,98 86,98 69,168 58,168" />
          <polygon points="86,105 98,105 120,133 98,161 86,161 108,133" />
        </g>
        <g className="cb-2x-rebus-primary">
          <rect x="36" y="183.5" width="72" height="56.5" rx="12" /><polygon points="50,237 76,237 46,258" />
        </g>
      </g>
    </svg>
  );
}

function ReversedRebusBannerHorizontal(): JSX.Element {
  const maskId = `cb-rebus-h-mask-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  return (
    <svg className="cb-2x-rebus-svg cb-2x-rebus-svg--horizontal" viewBox="0 0 304 100" fill="none" aria-hidden="true">
      <defs>
        <mask id={maskId}>
          <rect width="304" height="100" fill="black" />
          <g fill="white">{HORIZONTAL_BANNER_BARS.map((y) => <rect key={y} x="0" y={y} width="304" height="6.5" />)}</g>
          <g fill="black">
            <circle cx="36" cy="50" r="7.2" /><circle cx="62" cy="50" r="7.2" />
            <rect x="36" y="72" width="26" height="8.5" rx="3" />
            <rect x="243" y="35.5" width="26" height="8" rx="1.5" /><rect x="252" y="26.5" width="8" height="26" rx="1.5" />
          </g>
        </mask>
      </defs>
      <g mask={`url(#${maskId})`} className="cb-2x-rebus-artwork">
        <g className="cb-2x-rebus-primary">
          <rect x="39" y="10" width="20" height="7" rx="3.5" /><rect x="45" y="15" width="8" height="8" />
          <rect x="19" y="20.5" width="60" height="69.5" rx="13" />
          <rect x="10" y="41.5" width="7" height="27.5" rx="2" /><rect x="81" y="41.5" width="7" height="27.5" rx="2" />
        </g>
        <g className="cb-2x-rebus-secondary">
          <polygon points="119,20.5 131,20.5 107,50 131,79.5 119,79.5 95,50" />
          <polygon points="157,10 169,10 147,90 135,90" />
          <polygon points="173,20.5 185,20.5 209,50 185,79.5 173,79.5 197,50" />
        </g>
        <g className="cb-2x-rebus-primary">
          <rect x="220" y="10" width="72" height="59" rx="12" /><polygon points="234,66 262,66 230,90" />
        </g>
      </g>
    </svg>
  );
}

function PaneEdgeHandle({
  side, expanded, label, onClick,
}: {
  side: 'right' | 'bottom' | 'top';
  expanded: boolean;
  label: string;
  onClick: () => void;
}): JSX.Element {
  const isHoriz = side !== 'right';
  const Icon = side === 'right' ? (expanded ? ChevronLeft : ChevronRight)
    : side === 'bottom' ? (expanded ? ChevronUp : ChevronDown)
    : (expanded ? ChevronDown : ChevronUp);
  return (
    <button
      type="button"
      className={`cb-pane-edge-handle is-${side}${expanded ? ' is-active' : ''}`}
      aria-expanded={expanded}
      aria-label={label}
      title={label}
      onClick={onClick}
    >
      <span className={`cb-pane-edge-pill${isHoriz ? ' is-horizontal' : ''}`} aria-hidden="true">
        <Icon size={12} />
      </span>
    </button>
  );
}

export const ActivityDashboard = memo(function ActivityDashboard(): JSX.Element | null {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const {
    theme, viewer, sites, identities, openThreads, workerAccounts,
    wikiByProject, centerView,
    getIdentity, getProject, getProjectRole,
    getVisibleProjects, getVisiblePendingExecutionHolds, getPendingInvitationsForViewer,
    getVisiblePendingSpawnRequests, getUnreadCountForThread, getUnhandledMentionsForViewer,
  } = useStudioSelector(
    (s) => ({
      theme: s.theme, viewer: s.viewer, sites: s.sites, identities: s.identities,
      openThreads: s.openThreads, workerAccounts: s.workerAccounts,
      wikiByProject: s.wikiByProject, centerView: s.centerView,
      getIdentity: s.getIdentity, getProject: s.getProject, getProjectRole: s.getProjectRole,
      getVisibleProjects: s.getVisibleProjects,
      getVisiblePendingExecutionHolds: s.getVisiblePendingExecutionHolds,
      getPendingInvitationsForViewer: s.getPendingInvitationsForViewer,
      getVisiblePendingSpawnRequests: s.getVisiblePendingSpawnRequests,
      getUnreadCountForThread: s.getUnreadCountForThread,
      getUnhandledMentionsForViewer: s.getUnhandledMentionsForViewer,
    }),
    shallowEqual,
  );
  const {
    openThread, openProjectDashboard, openProjectWiki, openNewThreadModal, setNewProjectModalOpen,
    setSiteConsoleOpen, decideExecutionHold, canDecideExecutionHold, decideSpawnRequest, canDecideSpawnRequest,
    decideInvitation, markMentionHandled, markAllMentionsHandled,
  } = useStudioActions();

  const [holdError, setHoldError] = useState<string | null>(null);
  const [batchBusy, setBatchBusy] = useState(false);
  const [mentionBatchBusy, setMentionBatchBusy] = useState(false);
  const [exitingHoldDelays, setExitingHoldDelays] = useState<Record<string, number>>({});
  const [exitingMentionDelays, setExitingMentionDelays] = useState<Record<string, number>>({});
  const [expandedPane, setExpandedPane] = useState<ExpandedPane>('none');
  const timersRef = useRef<number[]>([]);

  useEffect(() => () => {
    for (const id of timersRef.current) window.clearTimeout(id);
    timersRef.current = [];
  }, []);

  useEffect(() => {
    if (expandedPane === 'none') return undefined;
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === 'Escape') setExpandedPane('none'); };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [expandedPane]);

  const waitForAnimation = (ms: number): Promise<void> => {
    const reduced = typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (ms <= 0 || reduced) return Promise.resolve();
    return new Promise((resolve) => {
      const timerId = window.setTimeout(() => {
        timersRef.current = timersRef.current.filter((id) => id !== timerId);
        resolve();
      }, ms);
      timersRef.current.push(timerId);
    });
  };

  const isDash = centerView === 'dashboard';
  const derived = useMemo(() => {
    if (!isDash) return null;
    const pendingExecutionHolds = getVisiblePendingExecutionHolds();
    const decidableHolds = pendingExecutionHolds.filter(({ hold }) => !hold.accountBorrow && canDecideExecutionHold(hold));
    const pendingSpawnRequests = getVisiblePendingSpawnRequests();
    const decidableSpawnRequests = pendingSpawnRequests.filter(({ request }) => canDecideSpawnRequest(request));
    const pendingInvitations = getPendingInvitationsForViewer();
    const unhandledMentions = getUnhandledMentionsForViewer();
    const visibleProjects = getVisibleProjects();
    const threadCountByProject = new Map<string, number>();
    const runningThreadByAgent = new Map<string, Thread>();
    const runningThreadIds = new Set<string>();
    for (const th of openThreads) {
      if (th.projectId !== null && !isRemoteThread(th)) threadCountByProject.set(th.projectId, (threadCountByProject.get(th.projectId) ?? 0) + 1);
      for (const agent of runningAgentsFor(th)) {
        runningThreadIds.add(th.id);
        if (!runningThreadByAgent.has(agent)) runningThreadByAgent.set(agent, th);
      }
    }
    const recentThreads = [...openThreads]
      .sort((a, b) => {
        const aRun = runningThreadIds.has(a.id), bRun = runningThreadIds.has(b.id);
        return aRun !== bRun ? Number(bRun) - Number(aRun) : b.updatedAt.localeCompare(a.updatedAt);
      })
      .slice(0, 8);
    const activeAgents = identities.filter(
      (id) => id.kind === 'agent' && !id.archived && id.status !== 'archived' && runningThreadByAgent.has(id.address),
    );
    const onlineAgentsCount = activeAgents.length;
    const totalPendingCount = pendingExecutionHolds.length + pendingSpawnRequests.length + pendingInvitations.length;
    const totalDecidableCount = decidableHolds.length;
    return {
      pendingExecutionHolds, decidableHolds, pendingSpawnRequests, decidableSpawnRequests, pendingInvitations,
      totalPendingCount, totalDecidableCount, unhandledMentions, visibleProjects,
      openThreadsCount: openThreads.length, threadCountByProject, runningThreadByAgent, recentThreads, activeAgents, onlineAgentsCount,
      attentionCount: totalPendingCount + unhandledMentions.length,
    };
  }, [
    isDash, openThreads, identities,
    getVisiblePendingExecutionHolds, canDecideExecutionHold, getVisiblePendingSpawnRequests, canDecideSpawnRequest,
    getPendingInvitationsForViewer, getUnhandledMentionsForViewer, getVisibleProjects,
  ]);

  if (!derived) return null;

  const {
    pendingExecutionHolds, decidableHolds, pendingSpawnRequests, pendingInvitations,
    totalPendingCount, totalDecidableCount, unhandledMentions, visibleProjects,
    openThreadsCount, threadCountByProject, runningThreadByAgent, recentThreads, activeAgents, onlineAgentsCount, attentionCount,
  } = derived;
  const dashboardTheme = theme === 'dark' ? 'g100' : 'g10';
  const viewerIdentity = getIdentity(viewer);
  const viewerParsed = parseIdentityAddress(viewerIdentity?.address ?? viewer);
  const viewerDisplayName = viewerIdentity?.displayName?.trim() || formatVisibleName(viewer);
  const viewerSite = sites.find((s) => s.id === (viewerIdentity?.site ?? viewerParsed.site));

  const toggleExpanded = (target: 'approvals' | 'mentions') => setExpandedPane((prev) => (prev === target ? 'none' : target));

  const handleQuickHoldDecision = async (holdId: string, threadId: string, triggerPostSeq: number, action: 'release' | 'reject') => {
    if (batchBusy || Object.prototype.hasOwnProperty.call(exitingHoldDelays, holdId)) return;
    const borrow = pendingExecutionHolds.some(({ hold }) => hold.id === holdId && hold.accountBorrow);
    setHoldError(null);
    setExitingHoldDelays((prev) => ({ ...prev, [holdId]: 0 }));
    try {
      await waitForAnimation(ITEM_EXIT_TOTAL_MS);
      const res = await decideExecutionHold(holdId, action, borrow && action === 'release' ? '1d' : undefined);
      if (!res.ok && 'error' in res) setHoldError(res.error);
      if (!res.ok && !borrow) openThread(threadId, triggerPostSeq);
    } finally {
      setExitingHoldDelays((prev) => { const next = { ...prev }; delete next[holdId]; return next; });
    }
  };

  const handleRejectSpawn = async (requestId: string, threadId: string, triggeredBySeq: number | null | undefined) => {
    if (batchBusy || Object.prototype.hasOwnProperty.call(exitingHoldDelays, requestId)) return;
    setExitingHoldDelays((prev) => ({ ...prev, [requestId]: 0 }));
    try {
      await waitForAnimation(ITEM_EXIT_TOTAL_MS);
      const res = await decideSpawnRequest(requestId, { action: 'reject' });
      if (!res.ok) openThread(threadId, triggeredBySeq ?? undefined);
    } finally {
      setExitingHoldDelays((prev) => { const next = { ...prev }; delete next[requestId]; return next; });
    }
  };

  // Batch actions apply strictly to Execution Gate holds; spawn requests require per-card inspection of target site, prompt, and mentions.
  const handleBatchHoldDecision = async (action: 'release' | 'reject') => {
    if (batchBusy || totalDecidableCount === 0) return;
    const holdTargets = decidableHolds.filter(({ hold }) => !Object.prototype.hasOwnProperty.call(exitingHoldDelays, hold.id));
    if (holdTargets.length === 0) return;
    setBatchBusy(true);
    const stepMs = computeCascadeStepMs(holdTargets.length);
    const delays: Record<string, number> = {};
    let idx = 0;
    for (const { hold } of holdTargets) delays[hold.id] = idx++ * stepMs;
    setExitingHoldDelays((prev) => ({ ...prev, ...delays }));
    let conflictTarget: { threadId: string; seq?: number } | null = null;
    try {
      await waitForAnimation((holdTargets.length - 1) * stepMs + ITEM_EXIT_TOTAL_MS);
      for (const { hold, thread } of holdTargets) {
        const res = await decideExecutionHold(hold.id, action);
        if (!res.ok && thread && !conflictTarget) conflictTarget = { threadId: thread.id, seq: hold.triggerPostSeq };
      }
      if (conflictTarget) openThread(conflictTarget.threadId, conflictTarget.seq);
    } finally {
      setExitingHoldDelays((prev) => {
        const next = { ...prev };
        for (const { hold } of holdTargets) delete next[hold.id];
        return next;
      });
      setBatchBusy(false);
    }
  };

  const handleSingleMentionHandled = async (mentionKey: string, threadId: string, postSeq: number) => {
    if (mentionBatchBusy || Object.prototype.hasOwnProperty.call(exitingMentionDelays, mentionKey)) return;
    setExitingMentionDelays((prev) => ({ ...prev, [mentionKey]: 0 }));
    try {
      await waitForAnimation(ITEM_EXIT_TOTAL_MS);
      markMentionHandled(threadId, postSeq);
    } finally {
      setExitingMentionDelays((prev) => { const next = { ...prev }; delete next[mentionKey]; return next; });
    }
  };

  const handleMarkAllMentionsRead = async () => {
    if (mentionBatchBusy || unhandledMentions.length === 0) return;
    const targets = unhandledMentions.filter(({ thread, post }) => !Object.prototype.hasOwnProperty.call(exitingMentionDelays, `${thread.id}:${post.id}`));
    if (targets.length === 0) return;
    setMentionBatchBusy(true);
    const stepMs = computeCascadeStepMs(targets.length);
    const delays: Record<string, number> = {};
    targets.forEach(({ thread, post }, idx) => { delays[`${thread.id}:${post.id}`] = idx * stepMs; });
    setExitingMentionDelays((prev) => ({ ...prev, ...delays }));
    const watermarks: Record<string, number> = {};
    for (const { thread, post } of targets) {
      watermarks[thread.id] = Math.max(watermarks[thread.id] ?? 0, post.seq);
    }
    try {
      await waitForAnimation((targets.length - 1) * stepMs + ITEM_EXIT_TOTAL_MS);
      markAllMentionsHandled(watermarks);
    } finally {
      setExitingMentionDelays((prev) => { const next = { ...prev }; for (const { thread, post } of targets) delete next[`${thread.id}:${post.id}`]; return next; });
      setMentionBatchBusy(false);
    }
  };

  const isApprovalsExpanded = expandedPane === 'approvals';
  const isMentionsExpanded = expandedPane === 'mentions';
  const approvalsToggleLabel = isApprovalsExpanded ? t('homeCollapseApprovalsAria') : t('homeExpandApprovalsAria');
  const mentionsToggleLabel = isMentionsExpanded ? t('homeCollapseMentionsAria') : t('homeExpandMentionsAria');
  const siteKind = (s: SiteInfo['status']) => (s === 'online' ? 'succeeded' : s === 'degraded' ? 'caution-minor' : s === 'unknown' ? 'unknown' : 'failed');
  const agentKind = (status: Identity['status'], running: boolean) => (running || status === 'busy' ? 'in-progress' : status === 'online' ? 'succeeded' : status === 'idle' ? 'caution-minor' : 'informative');

  return (
    <Theme theme={dashboardTheme} className="gl-dashboard cb-home-dashboard">
      <div className="cb-home-stage">
        <Grid fullWidth className="cb-home-hero-grid">
          <Column sm={4} md={8} lg={16}>
            <header className="cb-home-welcome">
              <div className="cb-home-eyebrow">
                <IdentityBadge address={viewer} alwaysFull />
                {viewerSite && (
                  <>
                    <span className="cb-home-dot" aria-hidden="true">·</span>
                    <span className="cb-home-site-name">{viewerSite.label}</span>
                    <IconIndicator kind={siteKind(viewerSite.status)} label={translateSiteStatus(viewerSite.status, tc)} />
                  </>
                )}
              </div>
              <h1 className="cb-home-greeting">{t('homeWelcomeTitle', { name: viewerDisplayName })}</h1>
              <p className="cb-home-pulse">
                {attentionCount > 0
                  ? t('homeWelcomePulseAttention', { attention: attentionCount, agents: onlineAgentsCount })
                  : t('homeWelcomePulseClear', { agents: onlineAgentsCount, threads: openThreadsCount })}
              </p>
            </header>
          </Column>
        </Grid>

        <Grid fullWidth className="cb-home-matrix-grid">
          <Column sm={4} md={8} lg={16}>
            <div className="cb-central-2x-matrix" data-expanded={expandedPane}>
              <div className="cb-central-cell cb-central-cell--new-thread">
                <button type="button" className="cb-poster-new-thread-btn" title={t('homeNewThreadCtaSub')} onClick={() => openNewThreadModal()}>
                  <div className="cb-poster-copy-top">
                    <span className="cb-2x-cta-eyebrow">{t('homeNewThreadEyebrow')}</span>
                  </div>
                  <div className="cb-poster-art-wrap cb-poster-art-wrap--vertical"><ReversedRebusPosterVertical /></div>
                  <div className="cb-poster-banner-row">
                    <div className="cb-poster-cta-stack">
                      <span className="cb-2x-cta-eyebrow cb-2x-cta-eyebrow--banner">{t('homeNewThreadEyebrow')}</span>
                      <div className="cb-2x-cta-footer">
                        <span className="cb-2x-cta-heading">{t('homeNewThreadSquareLabel')}</span>
                        <ArrowRight size={20} className="cb-2x-cta-arrow" aria-hidden="true" />
                      </div>
                      <span className="cb-poster-cta-sub">{t('homeNewThreadCtaSub')}</span>
                    </div>
                    <div className="cb-poster-art-wrap cb-poster-art-wrap--horizontal"><ReversedRebusBannerHorizontal /></div>
                  </div>
                </button>
              </div>

              <div className="cb-central-cell cb-central-cell--site-console">
                <Theme theme="g100" className="cb-site-console-theme-wrap">
                  <button type="button" className="cb-site-console-black-btn" title={t('homeSiteConsoleSub')} onClick={() => setSiteConsoleOpen(true)}>
                    <div className="cb-site-console-black-top">
                      <span className="cb-site-console-black-eyebrow">{t('homeSiteConsoleEyebrow', { sites: Math.max(sites.length, 1) })}</span>
                      <Earth size={18} className="cb-site-console-black-icon" aria-hidden="true" />
                    </div>
                    <div className="cb-site-console-black-footer">
                      <span className="cb-site-console-black-heading">{t('homeSiteConsoleTitle')}</span>
                      <ArrowUpRight size={18} className="cb-site-console-black-arrow" aria-hidden="true" />
                    </div>
                  </button>
                </Theme>
              </div>

              <section className={`cb-central-cell cb-central-cell--approvals${isApprovalsExpanded ? ' is-expanded' : ''}`} aria-labelledby="home-approvals-heading">
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-approvals-heading" className="cb-2x-title">{t('homePendingApprovalTitle')}</h2>
                      <Tag size="sm" type={totalPendingCount > 0 ? 'red' : 'cool-gray'}>{totalPendingCount}</Tag>
                    </div>
                    <IconButton kind="ghost" size="sm" label={approvalsToggleLabel} onClick={() => toggleExpanded('approvals')}>
                      {isApprovalsExpanded ? <Minimize size={16} /> : <Maximize size={16} />}
                    </IconButton>
                  </div>

                  {holdError && <p role="alert">{holdError}</p>}
                  <div className={`cb-fluid-batch-bar${isApprovalsExpanded ? ' is-open' : ''}`} aria-hidden={!isApprovalsExpanded}>
                    <div className="cb-fluid-batch-inner">
                      <span className="cb-fluid-batch-label">{t('homeExpandedBatchSummary', { count: totalDecidableCount })}</span>
                      <div className="cb-fluid-batch-actions">
                        <Button kind="danger--tertiary" size="sm" renderIcon={Close} tabIndex={isApprovalsExpanded ? 0 : -1} disabled={batchBusy || totalDecidableCount === 0} onClick={() => void handleBatchHoldDecision('reject')}>
                          {t('homeDenyAllBtn')}
                        </Button>
                        <Button kind="primary" size="sm" renderIcon={Checkmark} tabIndex={isApprovalsExpanded ? 0 : -1} disabled={batchBusy || totalDecidableCount === 0} onClick={() => void handleBatchHoldDecision('release')}>
                          {t('homeApproveAllBtn')}
                        </Button>
                      </div>
                    </div>
                  </div>

                  <div className="cb-fluid-pane-body">
                    {totalPendingCount > 0 ? (
                      <ul className="cb-fluid-feed">
                        {pendingInvitations.map((inv) => (
                          <li key={`inv:${inv.id}`} className="cb-anim-feed-item">
                            <div className="cb-anim-feed-clip">
                              <div className="cb-fluid-feed-card" data-invitation-id={inv.id}>
                                <div className="cb-fluid-card-trigger">
                                  <div className="cb-fluid-card-top">
                                    <span className="cb-2x-hold-actors">
                                      <Avatar address={inv.inviterAddress} size="xs" disablePopover />
                                      <span className="cb-2x-actor-name">{formatVisibleName(inv.inviterAddress)}</span>
                                      <Tag size="sm" type="teal">{t('activityInvitationsHeading')}</Tag>
                                      <Tag size="sm" type="blue">{tt('remoteHomeSiteBadge', { site: inv.homeSite })}</Tag>
                                    </span>
                                    <Tag size="sm" type="cool-gray">{inv.role}</Tag>
                                  </div>
                                  <p className="cb-fluid-card-excerpt">{inv.threadTitle}</p>
                                  <p className="cb-fluid-card-excerpt">{t('activityInviteDisclosureNote')}</p>
                                </div>
                                <div className="cb-fluid-card-footer">
                                  <span className="cb-2x-mono">{formatLocalDateTime(inv.createdAt)}</span>
                                  <div className="cb-2x-hold-actions">
                                    <Button kind="ghost" size="sm" onClick={() => void decideInvitation(inv.threadId, inv.id, 'decline')}>
                                      {t('activityDeclineInviteBtn')}
                                    </Button>
                                    <Button kind="primary" size="sm" onClick={() => void decideInvitation(inv.threadId, inv.id, 'accept')}>
                                      {t('activityAcceptInviteBtn')}
                                    </Button>
                                  </div>
                                </div>
                              </div>
                            </div>
                          </li>
                        ))}
                        {pendingSpawnRequests.map(({ request, thread: reqThread }) => {
                          const canDecide = canDecideSpawnRequest(request);
                          const exitDelay = exitingHoldDelays[request.id];
                          const isExiting = exitDelay !== undefined;
                          const isBusy = batchBusy || isExiting;
                          const targetSite = request.targetSite || (request.workerAddress?.includes('@') ? request.workerAddress.split('@')[1] : request.siteId);
                          const summary = request.reason?.trim() || t('homeSpawnRequestLine', { iid: reqThread.iid, harness: request.harness, model: request.model ? ` (${request.model})` : '' });
                          return (
                            <li
                              key={`spawn:${request.id}`}
                              className={`cb-anim-feed-item${isExiting ? ' is-exiting' : ''}`}
                              style={isExiting && exitDelay > 0 ? ({ '--cb-exit-delay': `${exitDelay}ms` } as CSSProperties) : undefined}
                            >
                              <div className="cb-anim-feed-clip">
                                <div className="cb-fluid-feed-card">
                                  <button type="button" className="cb-fluid-card-trigger" onClick={() => openThread(reqThread.id, request.triggeredBySeq ?? undefined)}>
                                    <div className="cb-fluid-card-top">
                                      <span className="cb-2x-hold-actors">
                                        <Avatar address={request.requesterAddress} size="xs" disablePopover />
                                        <span className="cb-2x-actor-name">{formatVisibleName(request.requesterAddress)}</span>
                                        <Tag size="sm" type="purple">{t('homeSpawnRequestKindTag')}</Tag>
                                        <span className="cb-2x-actor-target">{request.workerAddress ?? request.harness}{request.model ? ` · ${request.model}` : ''}</span>
                                        {targetSite && <Tag size="sm" type="cool-gray">{targetSite}</Tag>}
                                      </span>
                                      <span className="cb-2x-mono">#{reqThread.iid}</span>
                                    </div>
                                    <p className="cb-fluid-card-excerpt" title={summary}>{summary}</p>
                                  </button>
                                  <div className="cb-fluid-card-footer">
                                    <span className="cb-2x-mono">{formatLocalDateTime(request.createdAt)}</span>
                                    {canDecide ? (
                                      <div className="cb-2x-hold-actions">
                                        <Button kind="ghost" size="sm" disabled={isBusy} onClick={() => void handleRejectSpawn(request.id, reqThread.id, request.triggeredBySeq)}>
                                          {t('homeSpawnRejectBtn')}
                                        </Button>
                                        <Button kind="tertiary" size="sm" disabled={isBusy} onClick={() => openThread(reqThread.id, request.triggeredBySeq ?? undefined)}>
                                          {t('activityReviewSpawnBtn')}
                                        </Button>
                                      </div>
                                    ) : (
                                      <span className="cb-2x-waiting-note">{t('inboxGateWaitingOwner')}</span>
                                    )}
                                  </div>
                                </div>
                              </div>
                            </li>
                          );
                        })}
                        {pendingExecutionHolds.map(({ hold, thread: holdThread }) => {
                          const canDecide = canDecideExecutionHold(hold);
                          const slot = hold.accountBorrow ? workerAccounts.find((s) => s.resourceAddress === hold.targetAddress) : undefined;
                          const summary = prettifyPlainTextMentions(hold.payloadPreview.trim() || hold.reason, { mode: 'name-only' });
                          const exitDelay = exitingHoldDelays[hold.id];
                          const isExiting = exitDelay !== undefined;
                          const isBusy = batchBusy || isExiting;
                          return (
                            <li
                              key={hold.id}
                              className={`cb-anim-feed-item${isExiting ? ' is-exiting' : ''}`}
                              style={isExiting && exitDelay > 0 ? ({ '--cb-exit-delay': `${exitDelay}ms` } as CSSProperties) : undefined}
                            >
                              <div className="cb-anim-feed-clip">
                                <div className="cb-fluid-feed-card">
                                  <button type="button" className="cb-fluid-card-trigger" onClick={() => holdThread ? openThread(holdThread.id, hold.triggerPostSeq) : setSiteConsoleOpen(true)}>
                                    <div className="cb-fluid-card-top">
                                      <span className="cb-2x-hold-actors">
                                        <Avatar address={hold.requesterAddress} size="xs" disablePopover />
                                        <span className="cb-2x-actor-name">{formatVisibleName(hold.requesterAddress)}</span>
                                        <ArrowRight size={12} aria-hidden="true" />
                                        <span className="cb-2x-actor-target">{slot?.label || formatVisibleName(hold.targetAddress)}</span>
                                      </span>
                                      <span className="cb-2x-mono">{holdThread ? `#${holdThread.iid}` : t('inboxBorrowRequest')}</span>
                                    </div>
                                    <p className="cb-fluid-card-excerpt" title={summary}>{summary}</p>
                                  </button>
                                  <div className="cb-fluid-card-footer">
                                    <span className="cb-2x-mono">{formatLocalDateTime(hold.createdAt)}</span>
                                    {canDecide ? (
                                      <div className="cb-2x-hold-actions">
                                        <Button kind="ghost" size="sm" disabled={isBusy} onClick={() => void handleQuickHoldDecision(hold.id, holdThread?.id ?? hold.threadId, hold.triggerPostSeq, 'reject')}>
                                          {t('inboxGateRejectBtn')}
                                        </Button>
                                        <Button kind="tertiary" size="sm" disabled={isBusy} onClick={() => void handleQuickHoldDecision(hold.id, holdThread?.id ?? hold.threadId, hold.triggerPostSeq, 'release')}>
                                          {t(hold.accountBorrow ? 'inboxApproveBorrowDay' : 'inboxGateApproveBtn')}
                                        </Button>
                                      </div>
                                    ) : (
                                      <span className="cb-2x-waiting-note">{t('inboxGateWaitingOwner')}</span>
                                    )}
                                  </div>
                                </div>
                              </div>
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty"><IconIndicator kind="succeeded" label={t('homePendingApprovalEmpty')} /></div>
                    )}
                  </div>
                </div>

                <PaneEdgeHandle side="right" expanded={isApprovalsExpanded} label={approvalsToggleLabel} onClick={() => toggleExpanded('approvals')} />
                {!isMentionsExpanded && <PaneEdgeHandle side="bottom" expanded={isApprovalsExpanded} label={approvalsToggleLabel} onClick={() => toggleExpanded('approvals')} />}
              </section>

              <section className={`cb-central-cell cb-central-cell--mentions${isMentionsExpanded ? ' is-expanded' : ''}`} aria-labelledby="home-mentions-heading">
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-mentions-heading" className="cb-2x-title">{t('homeNewMentionTitle')}</h2>
                      <Tag size="sm" type={unhandledMentions.length > 0 ? 'blue' : 'cool-gray'}>{unhandledMentions.length}</Tag>
                    </div>
                    <IconButton kind="ghost" size="sm" label={mentionsToggleLabel} onClick={() => toggleExpanded('mentions')}>
                      {isMentionsExpanded ? <Minimize size={16} /> : <Maximize size={16} />}
                    </IconButton>
                  </div>

                  <div className={`cb-fluid-batch-bar${isMentionsExpanded ? ' is-open' : ''}`} aria-hidden={!isMentionsExpanded}>
                    <div className="cb-fluid-batch-inner">
                      <span className="cb-fluid-batch-label">{t('homeExpandedBatchSummary', { count: unhandledMentions.length })}</span>
                      <div className="cb-fluid-batch-actions">
                        <Button kind="primary" size="sm" renderIcon={CheckmarkOutline} tabIndex={isMentionsExpanded ? 0 : -1} disabled={mentionBatchBusy || unhandledMentions.length === 0} onClick={() => void handleMarkAllMentionsRead()}>
                          {t('homeMarkAllReadBtn')}
                        </Button>
                      </div>
                    </div>
                  </div>

                  <div className="cb-fluid-pane-body">
                    {unhandledMentions.length > 0 ? (
                      <ul className="cb-fluid-feed">
                        {unhandledMentions.map(({ thread, post }) => {
                          const mentionKey = `${thread.id}:${post.id}`;
                          const snippet = formatMentionSnippet(post.body);
                          const unread = getUnreadCountForThread(thread);
                          const exitDelay = exitingMentionDelays[mentionKey];
                          const isExiting = exitDelay !== undefined;
                          return (
                            <li
                              key={mentionKey}
                              className={`cb-anim-feed-item${isExiting ? ' is-exiting' : ''}`}
                              style={isExiting && exitDelay > 0 ? ({ '--cb-exit-delay': `${exitDelay}ms` } as CSSProperties) : undefined}
                            >
                              <div className="cb-anim-feed-clip">
                                <div className="cb-fluid-mention-card">
                                  <button type="button" className="cb-fluid-card-trigger" onClick={() => openThread(thread.id, post.seq)}>
                                    <div className="cb-fluid-card-top">
                                      <span className="cb-2x-mention-meta">
                                        <Avatar address={post.author} size="xs" disablePopover />
                                        <span className="cb-2x-actor-name">{formatVisibleName(post.author)}</span>
                                        <span className="cb-2x-mono">#{thread.iid}</span>
                                        {isRemoteThread(thread) && <Tag size="sm" type="blue">{thread.hostSite}</Tag>}
                                      </span>
                                      {unread > 0 && <Tag size="sm" type="blue">{unread}</Tag>}
                                    </div>
                                    <p className="cb-fluid-card-excerpt" title={snippet}>{snippet}</p>
                                  </button>
                                  <div className="cb-fluid-mention-check">
                                    <IconButton kind="ghost" size="sm" disabled={mentionBatchBusy || isExiting} label={t('inboxMarkHandled')} onClick={() => void handleSingleMentionHandled(mentionKey, thread.id, post.seq)}>
                                      <Checkmark size={16} />
                                    </IconButton>
                                  </div>
                                </div>
                              </div>
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty"><IconIndicator kind="succeeded" label={t('homeNewMentionEmpty')} /></div>
                    )}
                  </div>
                </div>

                {!isApprovalsExpanded && <PaneEdgeHandle side="top" expanded={isMentionsExpanded} label={mentionsToggleLabel} onClick={() => toggleExpanded('mentions')} />}
                <PaneEdgeHandle side="right" expanded={isMentionsExpanded} label={mentionsToggleLabel} onClick={() => toggleExpanded('mentions')} />
              </section>

              <section className="cb-central-cell cb-central-cell--recent" aria-labelledby="home-recent-heading">
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-recent-heading" className="cb-2x-title">{t('homeRecentThreadTitle')}</h2>
                      <Tag size="sm" type="cool-gray">{openThreadsCount}</Tag>
                    </div>
                  </div>
                  <div className="cb-fluid-pane-body">
                    {recentThreads.length > 0 ? (
                      <ul className="cb-2x-list">
                        {recentThreads.map((th) => {
                          const proj = isRemoteThread(th) ? null : getProject(th.projectId);
                          const unread = getUnreadCountForThread(th);
                          const isRunning = runningAgentsFor(th).length > 0;
                          return (
                            <li key={th.id}>
                              <button type="button" className="cb-2x-thread-btn" title={th.title} onClick={() => openThread(th.id)}>
                                <span className="cb-2x-thread-main">
                                  <span className="cb-2x-mono">#{th.iid}</span>
                                  <span className="cb-2x-thread-title">{th.title}</span>
                                  {isRemoteThread(th) && <Tag size="sm" type="blue">{th.hostSite}</Tag>}
                                </span>
                                <span className="cb-2x-thread-badges">
                                  {isRunning && <InProgress size={14} className="cb-running-icon" aria-label={tc('runRunning')} />}
                                  {proj && <span className="cb-2x-proj-label">{proj.name}</span>}
                                  {unread > 0 && <Tag size="sm" type="blue">{unread}</Tag>}
                                </span>
                              </button>
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty"><span>{t('homeRecentThreadEmpty')}</span></div>
                    )}
                  </div>
                </div>
              </section>

              <section className="cb-central-cell cb-central-cell--projects" aria-labelledby="home-projects-heading">
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-projects-heading" className="cb-2x-title">{t('homeProjectsTitle')}</h2>
                      <Tag size="sm" type="cool-gray">{visibleProjects.length}</Tag>
                    </div>
                    <IconButton kind="ghost" size="sm" label={t('sidebarCreateProjectTitle')} onClick={() => setNewProjectModalOpen(true)}>
                      <Add size={16} />
                    </IconButton>
                  </div>
                  <div className="cb-fluid-pane-body">
                    {visibleProjects.length > 0 ? (
                      <ul className="cb-2x-list">
                        {visibleProjects.map((proj) => {
                          const pr = getProjectRole(proj);
                          const threadCount = threadCountByProject.get(proj.id) ?? 0;
                          const wikiCount = wikiByProject[proj.id]?.length ?? 0;
                          return (
                            <li key={proj.id} className="cb-proj-list-row">
                              <button
                                type="button"
                                className="cb-proj-row-btn"
                                title={proj.description ? prettifyPlainTextMentions(proj.description, { mode: 'name-only' }) : proj.name}
                                onClick={() => openProjectDashboard(proj.id)}
                              >
                                <span className="cb-proj-row-top">
                                  <span className="cb-proj-row-ident">
                                    <ProjectIcon icon={proj.icon} color={proj.color} size={16} fallbackDetails className="cb-icon-fixed" />
                                    <span className="cb-proj-row-name">{proj.name}</span>
                                  </span>
                                  <span className="cb-2x-mono">{threadCount}</span>
                                </span>
                                <span className="cb-proj-row-meta">
                                  <span className="cb-proj-role-tag"><Tag size="sm" type={pr.tagType}>{translateRoleLabel(pr.roleLabel, tc)}</Tag></span>
                                </span>
                              </button>
                              {wikiCount > 0 && (
                                <IconButton kind="ghost" size="sm" label={`${t('topbarWiki')} (${wikiCount})`} onClick={() => openProjectWiki(proj.id)}>
                                  <Book size={16} />
                                </IconButton>
                              )}
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty"><span>{t('homeProjectsEmpty')}</span></div>
                    )}
                  </div>
                </div>
              </section>

              <section className="cb-central-cell cb-central-cell--agents" aria-labelledby="home-agents-heading">
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-agents-heading" className="cb-2x-title">{t('homeAgentStatusTitle')}</h2>
                      <Tag size="sm" type="purple">{activeAgents.length}</Tag>
                    </div>
                  </div>
                  <div className="cb-fluid-pane-body">
                    {activeAgents.length > 0 ? (
                      <div className="cb-agent-subgrid">
                        {activeAgents.map((agent) => {
                          const runningThread = runningThreadByAgent.get(agent.address);
                          const isRunning = Boolean(runningThread);
                          const focusThread = runningThread
                            ? { id: runningThread.id, iid: runningThread.iid, title: runningThread.title }
                            : null;
                          const runtimeMeta = agent.readinessState === 'loading'
                            ? agent.readinessReason || tc('runRunning')
                            : [
                                agent.harness,
                                agent.model,
                                agent.reasoningEffort,
                                agent.slotRemainingPct !== undefined ? `${Math.round(agent.slotRemainingPct)}%` : null,
                              ].filter(Boolean).join(' · ');
                          return (
                            <div key={agent.address} className="cb-agent-subcell">
                              <div className="cb-agent-row-top">
                                <div className="cb-agent-ident">
                                  <Avatar address={agent.address} size="xs" />
                                  <span className="cb-2x-agent-name">{agent.displayName}</span>
                                  <span className="cb-2x-mono cb-agent-site">@{agent.site}</span>
                                </div>
                                {focusThread && (
                                  <button type="button" className="cb-2x-agent-thread-pill" title={focusThread.title} onClick={() => openThread(focusThread.id)}>
                                    #{focusThread.iid}
                                  </button>
                                )}
                              </div>
                              <div className="cb-agent-row-sub">
                                <span className="cb-agent-status-wrap">
                                  <IconIndicator
                                    kind={agent.readinessState === 'loading' ? 'in-progress' : agent.readinessState === 'unavailable' ? 'failed' : agentKind(agent.status, isRunning)}
                                    label={isRunning ? tc('runRunning') : translateIdentityStatus(agent.status, tc)}
                                  />
                                </span>
                                {runtimeMeta && <span className="cb-agent-runtime" title={agent.readinessReason || runtimeMeta}>{runtimeMeta}</span>}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    ) : (
                      <div className="cb-fluid-empty"><span>{t('homeAgentStatusEmpty')}</span></div>
                    )}
                  </div>
                </div>
              </section>
            </div>
          </Column>
        </Grid>
      </div>
    </Theme>
  );
});
