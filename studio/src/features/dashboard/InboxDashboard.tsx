import {
  useEffect,
  useId,
  useRef,
  useState,
  type CSSProperties,
  type JSX,
} from 'react';
import {
  durationFast01,
  durationFast02,
  durationModerate01,
  durationModerate02,
} from '@carbon/motion';
import {
  Button,
  Column,
  Grid,
  IconButton,
  Tag,
  Theme,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  ArrowRight,
  ArrowUpRight,
  Book,
  Checkmark,
  CheckmarkOutline,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Close,
  Earth,
  InProgress,
  Maximize,
  Minimize,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIcon } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import {
  translateIdentityStatus,
  translateRoleLabel,
  translateSiteStatus,
  type CommonKey,
} from '../../i18n/common';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { Identity, Project, SiteInfo, Thread } from '../../types/models';
import './dashboard.scss';

type ExpandedPane = 'none' | 'approvals' | 'mentions';
type CarbonTagType = 'blue' | 'purple' | 'teal' | 'warm-gray' | 'cool-gray';

const VERTICAL_POSTER_BARS = Array.from({ length: 24 }, (_, idx) => 10 + idx * 10.5);
const HORIZONTAL_BANNER_BARS = Array.from({ length: 8 }, (_, idx) => 10 + idx * 10.5);

const FAST_01_MS = Number.parseInt(durationFast01, 10);
const FAST_02_MS = Number.parseInt(durationFast02, 10);
const MODERATE_01_MS = Number.parseInt(durationModerate01, 10);
const MODERATE_02_MS = Number.parseInt(durationModerate02, 10);
const ITEM_EXIT_TOTAL_MS = Math.max(
  MODERATE_02_MS,
  FAST_02_MS + MODERATE_01_MS,
);

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

function computeCascadeStepMs(count: number): number {
  if (count <= 1) return 0;
  return Math.max(
    Math.round(FAST_01_MS / 2),
    Math.min(FAST_01_MS, Math.round((MODERATE_02_MS * 2.5) / count)),
  );
}

function formatMentionSnippet(body: string): string {
  const lines = body
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(
      (line) =>
        line.length > 0 && !line.startsWith('>') && !line.startsWith('```'),
    );
  const raw = lines.length > 0 ? lines.join(' ') : body;
  return prettifyPlainTextMentions(
    raw
      .replace(/`([^`]+)`/g, '$1')
      .replace(/\*\*([^*]+)\*\*/g, '$1'),
    { mode: 'name-only' },
  )
    .replace(/\s+/g, ' ')
    .trim();
}

function getProjectViewerBadge(
  project: Project,
  viewer: string,
  tc: (k: CommonKey) => string,
): { label: string; tagType: CarbonTagType } {
  if (project.creator === viewer) {
    return { label: translateRoleLabel('Creator', tc), tagType: 'blue' };
  }
  const membership = project.members.find((m) => m.address === viewer);
  if (membership?.permission === 'admin') {
    return { label: translateRoleLabel('Admin', tc), tagType: 'purple' };
  }
  if (membership?.permission === 'talk') {
    return { label: translateRoleLabel('Member · Talk', tc), tagType: 'teal' };
  }
  return {
    label: translateRoleLabel('Member · Read-only', tc),
    tagType: 'warm-gray',
  };
}

function siteStatusIndicatorKind(
  status: SiteInfo['status'],
): 'succeeded' | 'caution-minor' | 'failed' {
  if (status === 'online') return 'succeeded';
  if (status === 'degraded') return 'caution-minor';
  return 'failed';
}

function agentIndicatorKind(
  status: Identity['status'],
  isRunningTurn: boolean,
): 'in-progress' | 'succeeded' | 'caution-minor' | 'informative' {
  if (isRunningTurn || status === 'busy') return 'in-progress';
  if (status === 'online') return 'succeeded';
  if (status === 'idle') return 'caution-minor';
  return 'informative';
}

/**
 * Vertical Minimalist IBM Rebus Poster Illustration (Desktop tall poster).
 */
function ReversedRebusPosterVertical(): JSX.Element {
  const rawId = useId().replace(/[^a-zA-Z0-9_-]/g, '');
  const maskId = `cb-rebus-v-mask-${rawId}`;

  return (
    <svg
      className="cb-2x-rebus-svg cb-2x-rebus-svg--vertical"
      viewBox="0 0 144 268"
      fill="none"
      aria-hidden="true"
    >
      <defs>
        <mask id={maskId}>
          <rect width="144" height="268" fill="black" />
          <g fill="white">
            {VERTICAL_POSTER_BARS.map((y) => (
              <rect key={y} x="0" y={y} width="144" height="6.5" />
            ))}
          </g>
          <g fill="black">
            <circle cx="59" cy="49" r="7" />
            <circle cx="85" cy="49" r="7" />
            <rect x="59" y="69" width="26" height="8" rx="3" />
            <rect x="59" y="209" width="26" height="8" rx="1.5" />
            <rect x="68" y="200" width="8" height="26" rx="1.5" />
          </g>
        </mask>
      </defs>

      <g mask={`url(#${maskId})`} className="cb-2x-rebus-artwork">
        {/* 1. AGENT: Autonomous AI Bot silhouette */}
        <g className="cb-2x-rebus-primary">
          <rect x="62" y="10" width="20" height="7" rx="3.5" />
          <rect x="68" y="15" width="8" height="8" />
          <rect x="42" y="20.5" width="60" height="63.5" rx="13" />
          <rect x="33" y="41.5" width="7" height="25" rx="2" />
          <rect x="104" y="41.5" width="7" height="25" rx="2" />
        </g>

        {/* 2. CODE: Bold geometric '</>' mark */}
        <g className="cb-2x-rebus-secondary">
          <polygon points="46,105 58,105 36,133 58,161 46,161 24,133" />
          <polygon points="75,98 86,98 69,168 58,168" />
          <polygon points="86,105 98,105 120,133 98,161 86,161 108,133" />
        </g>

        {/* 3. THREAD: Collaborative dialogue bubble silhouette */}
        <g className="cb-2x-rebus-primary">
          <rect x="36" y="183.5" width="72" height="56.5" rx="12" />
          <polygon points="50,237 76,237 46,258" />
        </g>
      </g>
    </svg>
  );
}

/**
 * Horizontal Minimalist IBM Rebus Banner Illustration (Phone & Tablet banner).
 */
function ReversedRebusBannerHorizontal(): JSX.Element {
  const rawId = useId().replace(/[^a-zA-Z0-9_-]/g, '');
  const maskId = `cb-rebus-h-mask-${rawId}`;

  return (
    <svg
      className="cb-2x-rebus-svg cb-2x-rebus-svg--horizontal"
      viewBox="0 0 304 100"
      fill="none"
      aria-hidden="true"
    >
      <defs>
        <mask id={maskId}>
          <rect width="304" height="100" fill="black" />
          <g fill="white">
            {HORIZONTAL_BANNER_BARS.map((y) => (
              <rect key={y} x="0" y={y} width="304" height="6.5" />
            ))}
          </g>
          <g fill="black">
            <circle cx="36" cy="50" r="7.2" />
            <circle cx="62" cy="50" r="7.2" />
            <rect x="36" y="72" width="26" height="8.5" rx="3" />
            <rect x="243" y="35.5" width="26" height="8" rx="1.5" />
            <rect x="252" y="26.5" width="8" height="26" rx="1.5" />
          </g>
        </mask>
      </defs>

      <g mask={`url(#${maskId})`} className="cb-2x-rebus-artwork">
        <g className="cb-2x-rebus-primary">
          <rect x="39" y="10" width="20" height="7" rx="3.5" />
          <rect x="45" y="15" width="8" height="8" />
          <rect x="19" y="20.5" width="60" height="69.5" rx="13" />
          <rect x="10" y="41.5" width="7" height="27.5" rx="2" />
          <rect x="81" y="41.5" width="7" height="27.5" rx="2" />
        </g>

        <g className="cb-2x-rebus-secondary">
          <polygon points="119,20.5 131,20.5 107,50 131,79.5 119,79.5 95,50" />
          <polygon points="157,10 169,10 147,90 135,90" />
          <polygon points="173,20.5 185,20.5 209,50 185,79.5 173,79.5 197,50" />
        </g>

        <g className="cb-2x-rebus-primary">
          <rect x="220" y="10" width="72" height="59" rx="12" />
          <polygon points="234,66 262,66 230,90" />
        </g>
      </g>
    </svg>
  );
}

export function InboxDashboard(): JSX.Element | null {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
    viewer,
    sites,
    identities,
    workerResources,
    threads,
    wikiByProject,
    centerView,
    openThread,
    openProjectDashboard,
    openProjectWiki,
    openNewThreadModal,
    setNewProjectModalOpen,
    openSpawnAgentModal,
    setDirectoryOpen,
    decideMailGateHold,
    canDecideMailHold,
    markMentionHandled,
    markAllMentionsHandled,
    markThreadRead,
    getIdentity,
    getProject,
    isThreadUserArchived,
    getVisibleProjects,
    getVisiblePendingMailHolds,
    getUnreadCountForThread,
    getUnhandledMentionsForViewer,
  } = useStudio();

  const [batchBusy, setBatchBusy] = useState(false);
  const [mentionBatchBusy, setMentionBatchBusy] = useState(false);
  const [exitingHoldDelays, setExitingHoldDelays] = useState<
    Record<string, number>
  >({});
  const [exitingMentionDelays, setExitingMentionDelays] = useState<
    Record<string, number>
  >({});
  const [expandedPane, setExpandedPane] = useState<ExpandedPane>('none');
  const timersRef = useRef<number[]>([]);

  useEffect(() => {
    return () => {
      for (const id of timersRef.current) {
        window.clearTimeout(id);
      }
      timersRef.current = [];
    };
  }, []);

  const waitForAnimation = (ms: number): Promise<void> => {
    if (ms <= 0 || prefersReducedMotion()) {
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      const timerId = window.setTimeout(() => {
        timersRef.current = timersRef.current.filter((id) => id !== timerId);
        resolve();
      }, ms);
      timersRef.current.push(timerId);
    });
  };

  useEffect(() => {
    if (expandedPane === 'none') return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setExpandedPane('none');
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [expandedPane]);

  if (centerView !== 'dashboard') return null;

  // Carbon g10 in Light mode => Gray 10 (#f4f4f4) canvas + pure White (#ffffff) blocks.
  // Carbon g100 in Dark mode => Gray 100 (#161616) canvas + Gray 90 (#262626) blocks.
  const dashboardTheme = theme === 'dark' ? 'g100' : 'g10';

  const viewerIdentity = getIdentity(viewer);
  const viewerParsed = parseIdentityAddress(viewerIdentity?.address ?? viewer);
  const viewerDisplayName =
    viewerIdentity?.displayName?.trim() || formatVisibleName(viewer);
  const viewerSite = sites.find(
    (s) => s.id === (viewerIdentity?.site ?? viewerParsed.site),
  );

  const pendingMailHolds = getVisiblePendingMailHolds();
  const decidableHolds = pendingMailHolds.filter(({ hold }) =>
    canDecideMailHold(hold),
  );
  const unhandledMentions = getUnhandledMentionsForViewer();
  const visibleProjects = getVisibleProjects();
  const visibleProjectIds = new Set(visibleProjects.map((p) => p.id));

  const accessibleThreads = threads.filter(
    (th) =>
      (th.projectId === null || visibleProjectIds.has(th.projectId)) &&
      !isThreadUserArchived(th.id),
  );
  const openThreadsCount = accessibleThreads.filter(
    (th) => th.status === 'open',
  ).length;

  const runningThreadByAgent = new Map<string, Thread>();
  for (const th of accessibleThreads) {
    for (const item of th.items) {
      if (item.type === 'run' && item.status === 'running') {
        if (!runningThreadByAgent.has(item.agent)) {
          runningThreadByAgent.set(item.agent, th);
        }
      }
    }
  }

  const recentThreads = [...accessibleThreads]
    .sort((a, b) => {
      const openDiff =
        Number(a.status === 'closed') - Number(b.status === 'closed');
      if (openDiff !== 0) return openDiff;
      const aRunning = a.items.some(
        (i) => i.type === 'run' && i.status === 'running',
      );
      const bRunning = b.items.some(
        (i) => i.type === 'run' && i.status === 'running',
      );
      if (aRunning !== bRunning) return Number(bRunning) - Number(aRunning);
      return b.updatedAt.localeCompare(a.updatedAt);
    })
    .slice(0, 8);

  const activeAgents = identities.filter(
    (id) => id.kind === 'agent' && !id.archived && id.status !== 'archived',
  );
  const onlineAgentsCount = activeAgents.filter(
    (a) =>
      a.status === 'online' ||
      a.status === 'busy' ||
      runningThreadByAgent.has(a.address),
  ).length;

  const attentionCount = pendingMailHolds.length + unhandledMentions.length;

  const toggleExpanded = (target: 'approvals' | 'mentions'): void => {
    setExpandedPane((prev) => (prev === target ? 'none' : target));
  };

  const handleQuickHoldDecision = async (
    holdId: string,
    threadId: string,
    triggeredBySeq: number,
    action: 'release' | 'reject',
  ): Promise<void> => {
    if (batchBusy || Object.prototype.hasOwnProperty.call(exitingHoldDelays, holdId)) {
      return;
    }
    setExitingHoldDelays((prev) => ({ ...prev, [holdId]: 0 }));
    try {
      await waitForAnimation(ITEM_EXIT_TOTAL_MS);
      const res = await decideMailGateHold(holdId, action);
      if (!res.ok) {
        openThread(threadId, triggeredBySeq);
      }
    } finally {
      setExitingHoldDelays((prev) => {
        const next = { ...prev };
        delete next[holdId];
        return next;
      });
    }
  };

  const handleBatchHoldDecision = async (
    action: 'release' | 'reject',
  ): Promise<void> => {
    if (batchBusy || decidableHolds.length === 0) return;
    const targets = decidableHolds.filter(
      ({ hold }) =>
        !Object.prototype.hasOwnProperty.call(exitingHoldDelays, hold.id),
    );
    if (targets.length === 0) return;

    setBatchBusy(true);
    const stepMs = computeCascadeStepMs(targets.length);
    const delays: Record<string, number> = {};
    targets.forEach(({ hold }, idx) => {
      delays[hold.id] = idx * stepMs;
    });
    setExitingHoldDelays((prev) => ({ ...prev, ...delays }));

    let conflictTarget: { threadId: string; seq: number } | null = null;
    try {
      await waitForAnimation((targets.length - 1) * stepMs + ITEM_EXIT_TOTAL_MS);
      for (const { hold } of targets) {
        const res = await decideMailGateHold(hold.id, action);
        if (!res.ok && !conflictTarget) {
          conflictTarget = {
            threadId: hold.threadId,
            seq: hold.triggeredBySeq,
          };
        }
      }
      if (conflictTarget) {
        openThread(conflictTarget.threadId, conflictTarget.seq);
      }
    } finally {
      setExitingHoldDelays((prev) => {
        const next = { ...prev };
        for (const { hold } of targets) {
          delete next[hold.id];
        }
        return next;
      });
      setBatchBusy(false);
    }
  };

  const handleSingleMentionHandled = async (
    mentionKey: string,
    threadId: string,
    postSeq: number,
  ): Promise<void> => {
    if (
      mentionBatchBusy ||
      Object.prototype.hasOwnProperty.call(exitingMentionDelays, mentionKey)
    ) {
      return;
    }
    setExitingMentionDelays((prev) => ({ ...prev, [mentionKey]: 0 }));
    try {
      await waitForAnimation(ITEM_EXIT_TOTAL_MS);
      markMentionHandled(threadId, postSeq);
    } finally {
      setExitingMentionDelays((prev) => {
        const next = { ...prev };
        delete next[mentionKey];
        return next;
      });
    }
  };

  const handleMarkAllMentionsRead = async (): Promise<void> => {
    if (mentionBatchBusy || unhandledMentions.length === 0) return;
    const targets = unhandledMentions.filter(({ thread, post }) => {
      const key = `${thread.id}:${post.id}`;
      return !Object.prototype.hasOwnProperty.call(exitingMentionDelays, key);
    });
    if (targets.length === 0) return;

    setMentionBatchBusy(true);
    const stepMs = computeCascadeStepMs(targets.length);
    const delays: Record<string, number> = {};
    targets.forEach(({ thread, post }, idx) => {
      delays[`${thread.id}:${post.id}`] = idx * stepMs;
    });
    setExitingMentionDelays((prev) => ({ ...prev, ...delays }));

    const uniqueThreadIds = new Set(
      unhandledMentions.map(({ thread }) => thread.id),
    );
    try {
      await waitForAnimation((targets.length - 1) * stepMs + ITEM_EXIT_TOTAL_MS);
      markAllMentionsHandled();
      for (const threadId of uniqueThreadIds) {
        markThreadRead(threadId);
      }
    } finally {
      setExitingMentionDelays((prev) => {
        const next = { ...prev };
        for (const { thread, post } of targets) {
          delete next[`${thread.id}:${post.id}`];
        }
        return next;
      });
      setMentionBatchBusy(false);
    }
  };

  const isApprovalsExpanded = expandedPane === 'approvals';
  const isMentionsExpanded = expandedPane === 'mentions';

  return (
    <Theme theme={dashboardTheme} className="gl-dashboard cb-home-dashboard">
      <div className="cb-home-stage">
        {/* Logical Group 1: Standalone Welcome Hero */}
        <Grid fullWidth className="cb-home-hero-grid">
          <Column sm={4} md={8} lg={16}>
            <header className="cb-home-welcome">
              <div className="cb-home-eyebrow">
                <IdentityBadge address={viewer} alwaysFull />
                {viewerSite && (
                  <>
                    <span className="cb-home-dot" aria-hidden="true">
                      ·
                    </span>
                    <span className="cb-home-site-name">
                      {viewerSite.label}
                    </span>
                    <IconIndicator
                      kind={siteStatusIndicatorKind(viewerSite.status)}
                      label={translateSiteStatus(viewerSite.status, tc)}
                    />
                  </>
                )}
              </div>

              <h1 className="cb-home-greeting">
                {t('homeWelcomeTitle', { name: viewerDisplayName })}
              </h1>

              <p className="cb-home-pulse">
                {attentionCount > 0
                  ? t('homeWelcomePulseAttention', {
                      attention: attentionCount,
                      agents: onlineAgentsCount,
                    })
                  : t('homeWelcomePulseClear', {
                      agents: onlineAgentsCount,
                      threads: openThreadsCount,
                    })}
              </p>
            </header>
          </Column>
        </Grid>

        {/* Logical Group 2: Unified 7-Cell IBM 2x Architectural Matrix */}
        <Grid fullWidth className="cb-home-matrix-grid">
          <Column sm={4} md={8} lg={16}>
            <div className="cb-central-2x-matrix" data-expanded={expandedPane}>
              {/* Cell 1 (Left-Top Poster / Mobile Top Banner): Minimalist Flat Blue New Thread Poster */}
              <div className="cb-central-cell cb-central-cell--new-thread">
                <button
                  type="button"
                  className="cb-poster-new-thread-btn"
                  title={t('homeNewThreadCtaSub')}
                  onClick={() => openNewThreadModal()}
                >
                  <div className="cb-poster-copy-top">
                    <span className="cb-2x-cta-eyebrow">
                      {t('homeNewThreadEyebrow')}
                    </span>
                  </div>

                  <div className="cb-poster-art-wrap cb-poster-art-wrap--vertical">
                    <ReversedRebusPosterVertical />
                  </div>

                  <div className="cb-poster-banner-row">
                    <div className="cb-poster-cta-stack">
                      <span className="cb-2x-cta-eyebrow cb-2x-cta-eyebrow--banner">
                        {t('homeNewThreadEyebrow')}
                      </span>
                      <div className="cb-2x-cta-footer">
                        <span className="cb-2x-cta-heading">
                          {t('homeNewThreadSquareLabel')}
                        </span>
                        <ArrowRight
                          size={20}
                          className="cb-2x-cta-arrow"
                          aria-hidden="true"
                        />
                      </div>
                      <span className="cb-poster-cta-sub">
                        {t('homeNewThreadCtaSub')}
                      </span>
                    </div>

                    <div className="cb-poster-art-wrap cb-poster-art-wrap--horizontal">
                      <ReversedRebusBannerHorizontal />
                    </div>
                  </div>
                </button>
              </div>

              {/* Cell 2 (Left-Bottom, hidden on Phone view): Black Directory Button */}
              <div className="cb-central-cell cb-central-cell--directory">
                <Theme theme="g100" className="cb-directory-theme-wrap">
                  <button
                    type="button"
                    className="cb-directory-black-btn"
                    title={t('homeDirectorySub')}
                    onClick={() => setDirectoryOpen(true)}
                  >
                    <div className="cb-directory-black-top">
                      <span className="cb-directory-black-eyebrow">
                        {t('homeDirectoryEyebrow', {
                          sites: Math.max(sites.length, 1),
                        })}
                      </span>
                      <Earth
                        size={18}
                        className="cb-directory-black-icon"
                        aria-hidden="true"
                      />
                    </div>

                    <div className="cb-directory-black-footer">
                      <span className="cb-directory-black-heading">
                        {t('homeDirectoryTitle')}
                      </span>
                      <ArrowUpRight
                        size={18}
                        className="cb-directory-black-arrow"
                        aria-hidden="true"
                      />
                    </div>
                  </button>
                </Theme>
              </div>

              {/* Cell 3 (Center-Top): Pending Approval */}
              <section
                className={`cb-central-cell cb-central-cell--approvals${
                  isApprovalsExpanded ? ' is-expanded' : ''
                }`}
                aria-labelledby="home-approvals-heading"
              >
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-approvals-heading" className="cb-2x-title">
                        {t('homePendingApprovalTitle')}
                      </h2>
                      <Tag
                        size="sm"
                        type={pendingMailHolds.length > 0 ? 'red' : 'cool-gray'}
                      >
                        {pendingMailHolds.length}
                      </Tag>
                    </div>

                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={
                        isApprovalsExpanded
                          ? t('homeCollapseApprovalsAria')
                          : t('homeExpandApprovalsAria')
                      }
                      onClick={() => toggleExpanded('approvals')}
                    >
                      {isApprovalsExpanded ? (
                        <Minimize size={16} />
                      ) : (
                        <Maximize size={16} />
                      )}
                    </IconButton>
                  </div>

                  {/* Expanded Batch Toolbar: Deny All / Approve All */}
                  <div
                    className={`cb-fluid-batch-bar${
                      isApprovalsExpanded ? ' is-open' : ''
                    }`}
                    aria-hidden={!isApprovalsExpanded}
                  >
                    <div className="cb-fluid-batch-inner">
                      <span className="cb-fluid-batch-label">
                        {t('homeExpandedBatchSummary', {
                          count: decidableHolds.length,
                        })}
                      </span>
                      <div className="cb-fluid-batch-actions">
                        <Button
                          kind="danger--tertiary"
                          size="sm"
                          renderIcon={Close}
                          tabIndex={isApprovalsExpanded ? 0 : -1}
                          disabled={batchBusy || decidableHolds.length === 0}
                          onClick={() => void handleBatchHoldDecision('reject')}
                        >
                          {t('homeDenyAllBtn')}
                        </Button>
                        <Button
                          kind="primary"
                          size="sm"
                          renderIcon={Checkmark}
                          tabIndex={isApprovalsExpanded ? 0 : -1}
                          disabled={batchBusy || decidableHolds.length === 0}
                          onClick={() =>
                            void handleBatchHoldDecision('release')
                          }
                        >
                          {t('homeApproveAllBtn')}
                        </Button>
                      </div>
                    </div>
                  </div>

                  <div className="cb-fluid-pane-body">
                    {pendingMailHolds.length > 0 ? (
                      <ul className="cb-fluid-feed">
                        {pendingMailHolds.map(
                          ({ hold, thread: holdThread }) => {
                            const canDecide = canDecideMailHold(hold);
                            const summary = prettifyPlainTextMentions(
                              hold.payloadPreview.trim() || hold.reason,
                              { mode: 'name-only' },
                            );
                            const exitDelay = exitingHoldDelays[hold.id];
                            const isExiting = exitDelay !== undefined;
                            const isBusy = batchBusy || isExiting;
                            const itemStyle =
                              isExiting && exitDelay > 0
                                ? ({
                                    '--cb-exit-delay': `${exitDelay}ms`,
                                  } as CSSProperties)
                                : undefined;

                            return (
                              <li
                                key={hold.id}
                                className={`cb-anim-feed-item${
                                  isExiting ? ' is-exiting' : ''
                                }`}
                                style={itemStyle}
                              >
                                <div className="cb-anim-feed-clip">
                                  <div className="cb-fluid-feed-card">
                                    <button
                                      type="button"
                                      className="cb-fluid-card-trigger"
                                      onClick={() =>
                                        openThread(
                                          hold.threadId,
                                          hold.triggeredBySeq,
                                        )
                                      }
                                    >
                                      <div className="cb-fluid-card-top">
                                        <span className="cb-2x-hold-actors">
                                          <Avatar
                                            address={hold.sender}
                                            size="xs"
                                            disablePopover
                                          />
                                          <span className="cb-2x-actor-name">
                                            {formatVisibleName(hold.sender)}
                                          </span>
                                          <ArrowRight
                                            size={12}
                                            aria-hidden="true"
                                          />
                                          <span className="cb-2x-actor-target">
                                            {formatVisibleName(hold.recipient)}
                                          </span>
                                        </span>
                                        <span className="cb-2x-mono">
                                          #{holdThread.iid}
                                        </span>
                                      </div>

                                      <p
                                        className="cb-fluid-card-excerpt"
                                        title={summary}
                                      >
                                        {summary}
                                      </p>
                                    </button>

                                    <div className="cb-fluid-card-footer">
                                      <span className="cb-2x-mono">
                                        {formatLocalDateTime(hold.createdAt)}
                                      </span>
                                      {canDecide ? (
                                        <div className="cb-2x-hold-actions">
                                          <Button
                                            kind="ghost"
                                            size="sm"
                                            disabled={isBusy}
                                            onClick={() =>
                                              void handleQuickHoldDecision(
                                                hold.id,
                                                hold.threadId,
                                                hold.triggeredBySeq,
                                                'reject',
                                              )
                                            }
                                          >
                                            {t('inboxGateRejectBtn')}
                                          </Button>
                                          <Button
                                            kind="tertiary"
                                            size="sm"
                                            disabled={isBusy}
                                            onClick={() =>
                                              void handleQuickHoldDecision(
                                                hold.id,
                                                hold.threadId,
                                                hold.triggeredBySeq,
                                                'release',
                                              )
                                            }
                                          >
                                            {t('inboxGateApproveBtn')}
                                          </Button>
                                        </div>
                                      ) : (
                                        <span className="cb-2x-waiting-note">
                                          {t('inboxGateWaitingOwner')}
                                        </span>
                                      )}
                                    </div>
                                  </div>
                                </div>
                              </li>
                            );
                          },
                        )}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty">
                        <IconIndicator
                          kind="succeeded"
                          label={t('homePendingApprovalEmpty')}
                        />
                      </div>
                    )}
                  </div>
                </div>

                {/* Right & Bottom Interactive Edges to Expand Pending Approval */}
                <button
                  type="button"
                  className={`cb-pane-edge-handle is-right${
                    isApprovalsExpanded ? ' is-active' : ''
                  }`}
                  aria-expanded={isApprovalsExpanded}
                  aria-label={
                    isApprovalsExpanded
                      ? t('homeCollapseApprovalsAria')
                      : t('homeExpandApprovalsAria')
                  }
                  title={
                    isApprovalsExpanded
                      ? t('homeCollapseApprovalsAria')
                      : t('homeExpandApprovalsAria')
                  }
                  onClick={() => toggleExpanded('approvals')}
                >
                  <span className="cb-pane-edge-pill" aria-hidden="true">
                    {isApprovalsExpanded ? (
                      <ChevronLeft size={12} />
                    ) : (
                      <ChevronRight size={12} />
                    )}
                  </span>
                </button>

                {!isMentionsExpanded && (
                  <button
                    type="button"
                    className={`cb-pane-edge-handle is-bottom${
                      isApprovalsExpanded ? ' is-active' : ''
                    }`}
                    aria-expanded={isApprovalsExpanded}
                    aria-label={
                      isApprovalsExpanded
                        ? t('homeCollapseApprovalsAria')
                        : t('homeExpandApprovalsAria')
                    }
                    title={
                      isApprovalsExpanded
                        ? t('homeCollapseApprovalsAria')
                        : t('homeExpandApprovalsAria')
                    }
                    onClick={() => toggleExpanded('approvals')}
                  >
                    <span
                      className="cb-pane-edge-pill is-horizontal"
                      aria-hidden="true"
                    >
                      {isApprovalsExpanded ? (
                        <ChevronUp size={12} />
                      ) : (
                        <ChevronDown size={12} />
                      )}
                    </span>
                  </button>
                )}
              </section>

              {/* Cell 4 (Center-Bottom, dashed seam above): New Mentions */}
              <section
                className={`cb-central-cell cb-central-cell--mentions${
                  isMentionsExpanded ? ' is-expanded' : ''
                }`}
                aria-labelledby="home-mentions-heading"
              >
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-mentions-heading" className="cb-2x-title">
                        {t('homeNewMentionTitle')}
                      </h2>
                      <Tag
                        size="sm"
                        type={
                          unhandledMentions.length > 0 ? 'blue' : 'cool-gray'
                        }
                      >
                        {unhandledMentions.length}
                      </Tag>
                    </div>

                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={
                        isMentionsExpanded
                          ? t('homeCollapseMentionsAria')
                          : t('homeExpandMentionsAria')
                      }
                      onClick={() => toggleExpanded('mentions')}
                    >
                      {isMentionsExpanded ? (
                        <Minimize size={16} />
                      ) : (
                        <Maximize size={16} />
                      )}
                    </IconButton>
                  </div>

                  {/* Expanded Batch Toolbar: Mark All Read */}
                  <div
                    className={`cb-fluid-batch-bar${
                      isMentionsExpanded ? ' is-open' : ''
                    }`}
                    aria-hidden={!isMentionsExpanded}
                  >
                    <div className="cb-fluid-batch-inner">
                      <span className="cb-fluid-batch-label">
                        {t('homeExpandedBatchSummary', {
                          count: unhandledMentions.length,
                        })}
                      </span>
                      <div className="cb-fluid-batch-actions">
                        <Button
                          kind="primary"
                          size="sm"
                          renderIcon={CheckmarkOutline}
                          tabIndex={isMentionsExpanded ? 0 : -1}
                          disabled={
                            mentionBatchBusy || unhandledMentions.length === 0
                          }
                          onClick={() => void handleMarkAllMentionsRead()}
                        >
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
                          const itemStyle =
                            isExiting && exitDelay > 0
                              ? ({
                                  '--cb-exit-delay': `${exitDelay}ms`,
                                } as CSSProperties)
                              : undefined;

                          return (
                            <li
                              key={mentionKey}
                              className={`cb-anim-feed-item${
                                isExiting ? ' is-exiting' : ''
                              }`}
                              style={itemStyle}
                            >
                              <div className="cb-anim-feed-clip">
                                <div className="cb-fluid-mention-card">
                                  <button
                                    type="button"
                                    className="cb-fluid-card-trigger"
                                    onClick={() =>
                                      openThread(thread.id, post.seq)
                                    }
                                  >
                                    <div className="cb-fluid-card-top">
                                      <span className="cb-2x-mention-meta">
                                        <Avatar
                                          address={post.author}
                                          size="xs"
                                          disablePopover
                                        />
                                        <span className="cb-2x-actor-name">
                                          {formatVisibleName(post.author)}
                                        </span>
                                        <span className="cb-2x-mono">
                                          #{thread.iid}
                                        </span>
                                      </span>
                                      {unread > 0 && (
                                        <Tag size="sm" type="blue">
                                          {unread}
                                        </Tag>
                                      )}
                                    </div>

                                    <p
                                      className="cb-fluid-card-excerpt"
                                      title={snippet}
                                    >
                                      {snippet}
                                    </p>
                                  </button>

                                  <div className="cb-fluid-mention-check">
                                    <IconButton
                                      kind="ghost"
                                      size="sm"
                                      disabled={mentionBatchBusy || isExiting}
                                      label={t('inboxMarkHandled')}
                                      onClick={() =>
                                        void handleSingleMentionHandled(
                                          mentionKey,
                                          thread.id,
                                          post.seq,
                                        )
                                      }
                                    >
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
                      <div className="cb-fluid-empty">
                        <IconIndicator
                          kind="succeeded"
                          label={t('homeNewMentionEmpty')}
                        />
                      </div>
                    )}
                  </div>
                </div>

                {/* Top & Right Edge Seams to Expand New Mentions */}
                {!isApprovalsExpanded && (
                  <button
                    type="button"
                    className={`cb-pane-edge-handle is-top${
                      isMentionsExpanded ? ' is-active' : ''
                    }`}
                    aria-expanded={isMentionsExpanded}
                    aria-label={
                      isMentionsExpanded
                        ? t('homeCollapseMentionsAria')
                        : t('homeExpandMentionsAria')
                    }
                    title={
                      isMentionsExpanded
                        ? t('homeCollapseMentionsAria')
                        : t('homeExpandMentionsAria')
                    }
                    onClick={() => toggleExpanded('mentions')}
                  >
                    <span
                      className="cb-pane-edge-pill is-horizontal"
                      aria-hidden="true"
                    >
                      {isMentionsExpanded ? (
                        <ChevronDown size={12} />
                      ) : (
                        <ChevronUp size={12} />
                      )}
                    </span>
                  </button>
                )}

                <button
                  type="button"
                  className={`cb-pane-edge-handle is-right${
                    isMentionsExpanded ? ' is-active' : ''
                  }`}
                  aria-expanded={isMentionsExpanded}
                  aria-label={
                    isMentionsExpanded
                      ? t('homeCollapseMentionsAria')
                      : t('homeExpandMentionsAria')
                  }
                  title={
                    isMentionsExpanded
                      ? t('homeCollapseMentionsAria')
                      : t('homeExpandMentionsAria')
                  }
                  onClick={() => toggleExpanded('mentions')}
                >
                  <span className="cb-pane-edge-pill" aria-hidden="true">
                    {isMentionsExpanded ? (
                      <ChevronLeft size={12} />
                    ) : (
                      <ChevronRight size={12} />
                    )}
                  </span>
                </button>
              </section>

              {/* Cell 5 (Right-Top, full right width): Recent Thread Activities */}
              <section
                className="cb-central-cell cb-central-cell--recent"
                aria-labelledby="home-recent-heading"
              >
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-recent-heading" className="cb-2x-title">
                        {t('homeRecentThreadTitle')}
                      </h2>
                      <Tag size="sm" type="cool-gray">
                        {openThreadsCount}
                      </Tag>
                    </div>
                  </div>

                  <div className="cb-fluid-pane-body">
                    {recentThreads.length > 0 ? (
                      <ul className="cb-2x-list">
                        {recentThreads.map((th) => {
                          const proj = getProject(th.projectId);
                          const unread = getUnreadCountForThread(th);
                          const isRunning = th.items.some(
                            (i) => i.type === 'run' && i.status === 'running',
                          );

                          return (
                            <li key={th.id}>
                              <button
                                type="button"
                                className="cb-2x-thread-btn"
                                title={th.title}
                                onClick={() => openThread(th.id)}
                              >
                                <span className="cb-2x-thread-main">
                                  <span className="cb-2x-mono">#{th.iid}</span>
                                  <span className="cb-2x-thread-title">
                                    {th.title}
                                  </span>
                                </span>

                                <span className="cb-2x-thread-badges">
                                  {isRunning && (
                                    <InProgress
                                      size={14}
                                      className="cb-running-icon"
                                      aria-label={tc('runRunning')}
                                    />
                                  )}
                                  {proj && (
                                    <span className="cb-2x-proj-label">
                                      {proj.name}
                                    </span>
                                  )}
                                  {unread > 0 && (
                                    <Tag size="sm" type="blue">
                                      {unread}
                                    </Tag>
                                  )}
                                </span>
                              </button>
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty">
                        <span>{t('homeRecentThreadEmpty')}</span>
                      </div>
                    )}
                  </div>
                </div>
              </section>

              {/* Cell 6 (Right-Bottom-Left): Projects */}
              <section
                className="cb-central-cell cb-central-cell--projects"
                aria-labelledby="home-projects-heading"
              >
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-projects-heading" className="cb-2x-title">
                        {t('homeProjectsTitle')}
                      </h2>
                      <Tag size="sm" type="cool-gray">
                        {visibleProjects.length}
                      </Tag>
                    </div>

                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={t('sidebarCreateProjectTitle')}
                      onClick={() => setNewProjectModalOpen(true)}
                    >
                      <Add size={16} />
                    </IconButton>
                  </div>

                  <div className="cb-fluid-pane-body">
                    {visibleProjects.length > 0 ? (
                      <ul className="cb-2x-list">
                        {visibleProjects.map((proj) => {
                          const badge = getProjectViewerBadge(proj, viewer, tc);
                          const threadCount = accessibleThreads.filter(
                            (th) => th.projectId === proj.id,
                          ).length;
                          const wikiCount =
                            wikiByProject[proj.id]?.length ?? 0;

                          return (
                            <li key={proj.id} className="cb-proj-list-row">
                              <button
                                type="button"
                                className="cb-proj-row-btn"
                                title={
                                  proj.description
                                    ? prettifyPlainTextMentions(
                                        proj.description,
                                        { mode: 'name-only' },
                                      )
                                    : proj.name
                                }
                                onClick={() => openProjectDashboard(proj.id)}
                              >
                                <span className="cb-proj-row-top">
                                  <span className="cb-proj-row-ident">
                                    <ProjectIcon
                                      icon={proj.icon}
                                      color={proj.color}
                                      size={16}
                                      fallbackDetails
                                      className="cb-icon-fixed"
                                    />
                                    <span className="cb-proj-row-name">
                                      {proj.name}
                                    </span>
                                  </span>
                                  <span className="cb-2x-mono">
                                    {threadCount}
                                  </span>
                                </span>

                                <span className="cb-proj-row-meta">
                                  <span className="cb-proj-role-tag">
                                    <Tag size="sm" type={badge.tagType}>
                                      {badge.label}
                                    </Tag>
                                  </span>
                                </span>
                              </button>

                              {wikiCount > 0 && (
                                <IconButton
                                  kind="ghost"
                                  size="sm"
                                  label={`${t('topbarWiki')} (${wikiCount})`}
                                  onClick={() => openProjectWiki(proj.id)}
                                >
                                  <Book size={16} />
                                </IconButton>
                              )}
                            </li>
                          );
                        })}
                      </ul>
                    ) : (
                      <div className="cb-fluid-empty">
                        <span>{t('homeProjectsEmpty')}</span>
                      </div>
                    )}
                  </div>
                </div>
              </section>

              {/* Cell 7 (Right-Bottom-Right): Agents */}
              <section
                className="cb-central-cell cb-central-cell--agents"
                aria-labelledby="home-agents-heading"
              >
                <div className="cb-fluid-pane">
                  <div className="cb-fluid-pane-head">
                    <div className="cb-2x-head-left">
                      <h2 id="home-agents-heading" className="cb-2x-title">
                        {t('homeAgentStatusTitle')}
                      </h2>
                      <Tag size="sm" type="purple">
                        {activeAgents.length}
                      </Tag>
                    </div>

                    {workerResources.length > 0 && (
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('spawnAgentModalTitle')}
                        onClick={() => openSpawnAgentModal()}
                      >
                        <Add size={16} />
                      </IconButton>
                    )}
                  </div>

                  <div className="cb-fluid-pane-body">
                    {activeAgents.length > 0 ? (
                      <div className="cb-agent-subgrid">
                        {activeAgents.map((agent) => {
                          const runningThread = runningThreadByAgent.get(
                            agent.address,
                          );
                          const isRunning = Boolean(runningThread);
                          const statusKind = agentIndicatorKind(
                            agent.status,
                            isRunning,
                          );
                          const statusText = isRunning
                            ? tc('runRunning')
                            : translateIdentityStatus(agent.status, tc);
                          const focusThread = runningThread
                            ? {
                                id: runningThread.id,
                                iid: runningThread.iid,
                                title: runningThread.title,
                              }
                            : agent.workingThreads?.[0];
                          const runtimeMeta = [agent.harness, agent.model]
                            .filter(Boolean)
                            .join(' · ');

                          return (
                            <div
                              key={agent.address}
                              className="cb-agent-subcell"
                            >
                              <div className="cb-agent-row-top">
                                <div className="cb-agent-ident">
                                  <Avatar address={agent.address} size="xs" />
                                  <span className="cb-2x-agent-name">
                                    {agent.displayName}
                                  </span>
                                  <span className="cb-2x-mono cb-agent-site">
                                    @{agent.site}
                                  </span>
                                </div>

                                {focusThread && (
                                  <button
                                    type="button"
                                    className="cb-2x-agent-thread-pill"
                                    title={focusThread.title}
                                    onClick={() => openThread(focusThread.id)}
                                  >
                                    #{focusThread.iid}
                                  </button>
                                )}
                              </div>

                              <div className="cb-agent-row-sub">
                                <span className="cb-agent-status-wrap">
                                  <IconIndicator
                                    kind={statusKind}
                                    label={statusText}
                                  />
                                </span>
                                {runtimeMeta && (
                                  <span
                                    className="cb-agent-runtime"
                                    title={runtimeMeta}
                                  >
                                    {runtimeMeta}
                                  </span>
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    ) : (
                      <div className="cb-fluid-empty">
                        <span>{t('homeAgentStatusEmpty')}</span>
                      </div>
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
}
