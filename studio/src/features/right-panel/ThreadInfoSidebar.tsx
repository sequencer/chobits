import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import type {
  AgentTriggerPolicy,
  Thread,
  ThreadAccessInfo,
  ThreadRunItem,
} from '../../types/models';

export interface ThreadInfoSidebarProps {
  thread: Thread;
}

function getAccessBadgeClass(roleLabel: ThreadAccessInfo['roleLabel']): string {
  switch (roleLabel) {
    case 'Creator':
      return 'blue';
    case 'Admin':
      return 'purple';
    case 'Member · Talk':
    case 'Public · Talk':
      return 'open';
    case 'Member · Read-only':
      return 'warn';
    case 'No access':
      return 'err';
  }
}

/**
 * Thread metadata, access controls, simplified participant/agent subscriber management,
 * hop-guard, and mail-gate policy sidebar.
 */
export function ThreadInfoSidebar({ thread }: ThreadInfoSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const {
    viewer,
    identities,
    projects,
    mailGatePolicy,
    getIdentity,
    getThreadAccess,
    canManageProject,
    getPendingMailHoldsForThread,
    openProjectDashboard,
    setNewProjectModalOpen,
    moveThreadToProject,
    setViewerThreadSubscribed,
    setThreadSummaryAgent,
    refreshThreadSummary,
    setAgentTriggerPolicy,
    unsubscribeParticipant,
    authorizeAdditionalHops,
    openRunInspector,
    setMailGateCrossPolicy,
    setSenderPaused,
    setTargetInboundHold,
  } = useStudio();

  const [participantsExpanded, setParticipantsExpanded] = useState(false);
  const [expandedAgentAddress, setExpandedAgentAddress] = useState<string | null>(null);

  useEffect(() => {
    setExpandedAgentAddress(null);
  }, [thread.id]);

  const access = getThreadAccess(thread);
  const accessBadgeCls = getAccessBadgeClass(access.roleLabel);
  const pendingHolds = getPendingMailHoldsForThread(thread.id);

  const talkableProjects = projects.filter(
    (project) =>
      project.id === thread.projectId ||
      project.creator === viewer ||
      project.members.some(
        (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
      ),
  );
  const projMemberCount = access.project
    ? 1 + access.project.members.filter((m) => m.address !== access.project?.creator).length
    : 0;
  const canManageActiveProject = access.project ? canManageProject(access.project) : false;

  const viewerSub = thread.participants.find((p) => p.address === viewer);
  const viewerIsSubscribed = Boolean(viewerSub && viewerSub.subscribed);

  const allAgents = identities.filter((id) => id.kind === 'agent');
  const hasSummaryText = thread.summary.trim().length > 0;

  const subscribedParticipants = thread.participants.filter((p) => p.subscribed);
  const agentSubs = subscribedParticipants.filter(
    (p) => getIdentity(p.address)?.kind === 'agent',
  );
  const humanSubs = subscribedParticipants.filter(
    (p) => getIdentity(p.address)?.kind !== 'agent',
  );

  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  const activeRuns = runs.filter((run) => run.status === 'running');
  const activeRunByAgent = new Map<string, ThreadRunItem>();
  const latestRunByAgent = new Map<string, ThreadRunItem>();
  for (const run of runs) {
    latestRunByAgent.set(run.agent, run);
    if (run.status === 'running') {
      activeRunByAgent.set(run.agent, run);
    }
  }

  const { currentHops, maxAutoHops, paused, pendingAgent, pendingTriggerSeq } = thread.hopGuard;
  const hopPct =
    maxAutoHops > 0 ? Math.min(100, Math.round((currentHops / maxAutoHops) * 100)) : 100;

  return (
    <>
      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('projectAndAccessTitle')}</span>
          <span className={`gl-badge ${accessBadgeCls}`}>
            {translateRoleLabel(access.roleLabel, tc)}
          </span>
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: '6px' }}>
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: '6px',
              flexWrap: 'wrap',
            }}
          >
            {access.project ? (
              <button
                type="button"
                className="gl-project-pill is-clickable"
                title={t('openProjectDashboardTitle', { name: access.project.name })}
                onClick={() => {
                  if (access.project) {
                    openProjectDashboard(access.project.id);
                  }
                }}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <path d="M2 4.5C2 3.67 2.67 3 3.5 3H6.5L8 4.5H12.5C13.33 4.5 14 5.17 14 6V11.5C14 12.33 13.33 13 12.5 13H3.5C2.67 13 2 12.33 2 11.5V4.5Z" />
                </svg>
                <span>{access.project.name}</span>
              </button>
            ) : (
              <span className="gl-project-pill">{t('noProjectOpen')}</span>
            )}

            {access.project && (
              <button
                type="button"
                className="btn-subtle"
                onClick={() => {
                  if (access.project) {
                    openProjectDashboard(access.project.id);
                  }
                }}
              >
                {canManageActiveProject ? t('manage') : t('membersLabel')} ({projMemberCount})
              </button>
            )}
          </div>

          {access.project ? (
            <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
              {t('projectCreatorPrefix')} <IdentityBadge address={access.project.creator} /> ·{' '}
              {t('projectSharedHint')}
            </div>
          ) : (
            <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
              {t('unassignedThreadHint')}
            </div>
          )}

          <label style={{ display: 'flex', flexDirection: 'column', gap: '4px' }}>
            <span style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
              {t('moveToProject')}
            </span>
            <div style={{ display: 'flex', gap: '6px' }}>
              <select
                aria-label={t('moveToProject')}
                value={thread.projectId ?? ''}
                disabled={!access.canTalk}
                onChange={(e) => moveThreadToProject(thread.id, e.target.value || null)}
                style={{ flex: 1, minWidth: 0, padding: '4px 6px', fontSize: '12px' }}
              >
                <option value="">{t('noProjectOpen')}</option>
                {talkableProjects.map((project) => (
                  <option key={project.id} value={project.id}>
                    {project.name}
                  </option>
                ))}
              </select>
              {access.canTalk && (
                <button
                  type="button"
                  className="btn-sm"
                  title={t('createNewProjectTitle')}
                  onClick={() => setNewProjectModalOpen(true)}
                >
                  {t('newProjectBtn')}
                </button>
              )}
            </div>
          </label>
        </div>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('notificationsTitle')}</span>
          <IdentityBadge address={viewer} />
        </div>
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: '8px',
          }}
        >
          <span style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
            {viewerIsSubscribed ? t('notifSubscribed') : t('notifNotSubscribed')}
          </span>
          <button
            type="button"
            className={`btn-sm ${viewerIsSubscribed ? '' : 'btn-confirm'}`}
            onClick={() => setViewerThreadSubscribed(thread.id, !viewerIsSubscribed)}
          >
            {viewerIsSubscribed ? t('unsubscribeBtn') : t('subscribeBtn')}
          </button>
        </div>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('threadSummaryTitle')}</span>
          <span className={`gl-badge ${hasSummaryText ? 'ok' : ''}`}>
            {hasSummaryText ? t('summaryActive') : t('summaryHidden')}
          </span>
        </div>

        <label style={{ display: 'flex', flexDirection: 'column', gap: '4px' }}>
          <span style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
            {t('summarizerAgentLabel')}
          </span>
          <select
            aria-label={t('summarizerAgentLabel')}
            value={thread.summaryAgent ?? ''}
            disabled={!access.canTalk}
            onChange={(e) => setThreadSummaryAgent(thread.id, e.target.value || null)}
            style={{
              width: '100%',
              padding: '4px 6px',
              fontSize: '12px',
              fontFamily: 'var(--mono)',
            }}
          >
            <option value="">{t('noSummaryDisabled')}</option>
            {allAgents.map((agent) => (
              <option key={agent.address} value={agent.address}>
                @{agent.address}
              </option>
            ))}
          </select>
        </label>

        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: '8px',
          }}
        >
          <span style={{ fontSize: '11px', color: 'var(--text-muted)' }}>
            {thread.summaryUpdatedAt
              ? t('summaryUpdatedAt', { time: thread.summaryUpdatedAt })
              : t('summaryNotGenerated')}
          </span>
          <button
            type="button"
            className={`btn-sm ${thread.summaryAgent && !hasSummaryText ? 'btn-confirm' : ''}`}
            disabled={!access.canTalk}
            onClick={() => refreshThreadSummary(thread.id)}
          >
            {t('refreshBtn')}
          </button>
        </div>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>
            {t(
              subscribedParticipants.length === 1
                ? 'participantCountOne'
                : 'participantCountOther',
              { count: subscribedParticipants.length },
            )}
          </span>
          <button
            type="button"
            className="btn-subtle"
            aria-expanded={participantsExpanded}
            onClick={() => setParticipantsExpanded((prev) => !prev)}
          >
            {participantsExpanded ? t('collapse') : access.canTalk ? t('manage') : t('view')}
          </button>
        </div>

        {subscribedParticipants.length > 0 ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: '6px', flexWrap: 'wrap' }}>
            <span className="avatar-stack">
              {subscribedParticipants.map((p) => (
                <Avatar key={p.address} address={p.address} size="sm" />
              ))}
            </span>
          </div>
        ) : (
          <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>
            {t('noActiveSubscribers')}
          </div>
        )}

        <div className="gl-participants-summary-row">
          <div className="gl-participants-summary">
            {t(agentSubs.length === 1 ? 'agentUnitOne' : 'agentUnitOther', {
              count: agentSubs.length,
            })}{' '}
            ·{' '}
            {t(humanSubs.length === 1 ? 'humanUnitOne' : 'humanUnitOther', {
              count: humanSubs.length,
            })}
          </div>
          {activeRuns.length > 0 && (
            <span className="gl-badge warn">
              <span className="gl-spinner" />
              {t('harnessRunningBadge', { count: activeRuns.length })}
            </span>
          )}
        </div>

        {participantsExpanded && (
          <div className="gl-participants-drawer">
            <div className="gl-sub-section">
              <div className="gl-sub-section-head">
                <span>{t('agentsSectionTitle', { count: agentSubs.length })}</span>
                <span
                  style={{
                    fontWeight: 400,
                    textTransform: 'none',
                    letterSpacing: 0,
                    color: 'var(--text-muted)',
                  }}
                >
                  {t('agentSubmenuClickHint')}
                </span>
              </div>

              {agentSubs.length > 0 ? (
                agentSubs.map((sub) => {
                  const info = getIdentity(sub.address);
                  const policy: AgentTriggerPolicy = sub.triggerPolicy ?? 'auto';
                  const activeRun = activeRunByAgent.get(sub.address);
                  const latestRun = latestRunByAgent.get(sub.address);
                  const isOpen = expandedAgentAddress === sub.address;

                  const liveStatus: 'online' | 'idle' | 'busy' = activeRun
                    ? 'busy'
                    : (info?.status ?? 'online');
                  const statusLabel =
                    liveStatus === 'busy'
                      ? t('agentStatusBusy')
                      : liveStatus === 'idle'
                        ? t('agentStatusIdle')
                        : t('agentStatusOnline');
                  const busySummary =
                    liveStatus === 'busy'
                      ? (activeRun?.streamPreview ?? activeRun?.summary ?? t('agentBusyFallback'))
                      : null;

                  const isPaused = Boolean(mailGatePolicy.pausedSenders[sub.address]?.paused);
                  const isInboundHeld = Boolean(mailGatePolicy.inboundHoldTargets[sub.address]);

                  return (
                    <div
                      key={sub.address}
                      className={`gl-agent-sub-item${isOpen ? ' is-open' : ''}`}
                    >
                      <button
                        type="button"
                        className="gl-agent-sub-trigger"
                        aria-expanded={isOpen}
                        aria-label={t('agentSubmenuToggleAria', { address: sub.address })}
                        onClick={() =>
                          setExpandedAgentAddress((prev) =>
                            prev === sub.address ? null : sub.address,
                          )
                        }
                      >
                        <div className="gl-sub-id">
                          <Avatar address={sub.address} size="sm" disablePopover />
                          <div className="gl-sub-text">
                            <div className="gl-sub-addr" title={`@${sub.address}`}>
                              <IdentityBadge address={sub.address} disablePopover />
                            </div>
                            <div className="gl-sub-meta">
                              {info?.harness && info.model
                                ? `${info.harness} · ${info.model}`
                                : (info?.role ?? tc('kindAgent'))}
                            </div>
                          </div>
                        </div>

                        <div className="gl-agent-sub-right">
                          {liveStatus === 'busy' ? (
                            <span className="gl-spinner" title={statusLabel} />
                          ) : (
                            <span
                              className={`gl-agent-status-dot ${liveStatus}`}
                              title={statusLabel}
                            />
                          )}
                          <span className="gl-badge">
                            {policy === 'auto' ? t('wakeAuto') : t('wakeMention')}
                          </span>
                          {isOpen ? (
                            <ChevronDown size={14} aria-hidden="true" />
                          ) : (
                            <ChevronRight size={14} aria-hidden="true" />
                          )}
                        </div>
                      </button>

                      {isOpen && (
                        <div className="gl-agent-submenu">
                          <div className="gl-agent-status-block">
                            <div className="gl-agent-status-head">
                              <span
                                style={{
                                  fontSize: '11.5px',
                                  fontWeight: 500,
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {t('agentStatusLabel')}
                              </span>
                              <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                                <span
                                  className={`gl-badge ${
                                    liveStatus === 'busy'
                                      ? 'warn'
                                      : liveStatus === 'online'
                                        ? 'ok'
                                        : ''
                                  }`}
                                >
                                  {liveStatus === 'busy' ? (
                                    <span className="gl-spinner" />
                                  ) : (
                                    <span className={`gl-agent-status-dot ${liveStatus}`} />
                                  )}
                                  {statusLabel}
                                </span>
                                {latestRun && (
                                  <button
                                    type="button"
                                    className="btn-subtle"
                                    onClick={() => openRunInspector(latestRun.runId, thread.id)}
                                  >
                                    {t('agentInspectRunLink')}
                                  </button>
                                )}
                              </div>
                            </div>
                            {busySummary && (
                              <div className="gl-agent-busy-desc" title={busySummary}>
                                {busySummary}
                              </div>
                            )}
                          </div>

                          <div className="gl-agent-submenu-row">
                            <span
                              style={{
                                fontSize: '11.5px',
                                fontWeight: 500,
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {t('wakePolicyHeader')}
                            </span>
                            {access.canTalk ? (
                              <select
                                className="gl-policy-select"
                                aria-label={t('wakePolicyAria', { address: sub.address })}
                                value={policy}
                                onChange={(e) => {
                                  const nextVal = e.target.value as AgentTriggerPolicy | 'unsub';
                                  if (nextVal === 'unsub') {
                                    setExpandedAgentAddress(null);
                                  }
                                  setAgentTriggerPolicy(thread.id, sub.address, nextVal);
                                }}
                              >
                                <option value="auto">{t('wakeAuto')}</option>
                                <option value="mention">{t('wakeMention')}</option>
                                <option value="unsub">{t('wakeUnsub')}</option>
                              </select>
                            ) : (
                              <span className="gl-badge">
                                {policy === 'auto' ? t('wakeAuto') : t('wakeMention')}
                              </span>
                            )}
                          </div>

                          <div className="gl-agent-submenu-row">
                            <span
                              style={{
                                fontSize: '11.5px',
                                fontWeight: 500,
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {t('agentGateLabel')}
                            </span>
                            <div className="gl-gate-agent-btns">
                              <button
                                type="button"
                                className={`gl-gate-mini-btn${isPaused ? ' active-warn' : ''}`}
                                aria-pressed={isPaused}
                                onClick={() => setSenderPaused(sub.address, !isPaused)}
                              >
                                {t('mailGatePauseOutbound')}
                              </button>
                              <button
                                type="button"
                                className={`gl-gate-mini-btn${isInboundHeld ? ' active-warn' : ''}`}
                                aria-pressed={isInboundHeld}
                                onClick={() => setTargetInboundHold(sub.address, !isInboundHeld)}
                              >
                                {t('mailGateHoldInbound')}
                              </button>
                            </div>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })
              ) : (
                <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>
                  {t('noAgentSubscribers')}
                </div>
              )}
            </div>

            <div className="gl-sub-section">
              <div className="gl-sub-section-head">
                <span>{t('humansSectionTitle', { count: humanSubs.length })}</span>
              </div>

              {humanSubs.length > 0 ? (
                humanSubs.map((sub) => {
                  const info = getIdentity(sub.address);
                  return (
                    <div key={sub.address} className="gl-sub-row">
                      <div className="gl-sub-id">
                        <Avatar address={sub.address} size="sm" />
                        <div className="gl-sub-text">
                          <div className="gl-sub-addr" title={`@${sub.address}`}>
                            <IdentityBadge address={sub.address} />
                          </div>
                          <div className="gl-sub-meta">
                            {info ? `${info.displayName} · ${info.role}` : tc('kindHuman')}
                          </div>
                        </div>
                      </div>

                      {access.canTalk && (
                        <button
                          type="button"
                          className="btn-subtle"
                          title={t('unsubscribeTitle', { address: sub.address })}
                          onClick={() => unsubscribeParticipant(thread.id, sub.address)}
                        >
                          {t('removeBtn')}
                        </button>
                      )}
                    </div>
                  );
                })
              ) : (
                <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>
                  {t('noHumanSubscribers')}
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('hopGuardTitle')}</span>
          <span className="mono">
            {t('hopCounter', { current: currentHops, max: maxAutoHops })}
          </span>
        </div>

        <div className="gl-progress">
          <div
            className={`gl-progress-fill${paused || hopPct >= 100 ? ' warn' : ''}`}
            style={{ width: `${hopPct}%` }}
          />
        </div>

        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: '8px',
          }}
        >
          <span
            className={`gl-badge ${paused ? 'warn' : 'ok'}`}
            title={
              paused && pendingAgent
                ? pendingTriggerSeq
                  ? t('hopPendingAt', { agent: pendingAgent, seq: pendingTriggerSeq })
                  : t('hopPending', { agent: pendingAgent })
                : undefined
            }
          >
            {paused ? t('hopPaused') : t('hopActive')}
          </span>

          <button
            type="button"
            className={`btn-sm ${paused ? 'btn-confirm' : ''}`}
            disabled={!access.canTalk}
            onClick={() => authorizeAdditionalHops(thread.id, 4)}
          >
            {t('addFourHops')}
          </button>
        </div>

        <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
          {t('hopGuardHint')}
        </div>
      </div>

      <div className="gl-side-block">
        <div className="gl-side-head">
          <span>{t('mailGateSidebarTitle')}</span>
          <span className={`gl-badge ${pendingHolds.length > 0 ? 'warn' : 'ok'}`}>
            {pendingHolds.length > 0
              ? t('mailGatePendingBadge', { count: pendingHolds.length })
              : t('mailGateClearBadge')}
          </span>
        </div>

        <label className="gl-gate-toggle-row">
          <input
            type="checkbox"
            checked={mailGatePolicy.gateCrossHarness}
            onChange={(e) => setMailGateCrossPolicy({ gateCrossHarness: e.target.checked })}
          />
          <span>{t('mailGateCrossHarnessLabel')}</span>
        </label>

        <label className="gl-gate-toggle-row">
          <input
            type="checkbox"
            checked={mailGatePolicy.gateCrossSite}
            onChange={(e) => setMailGateCrossPolicy({ gateCrossSite: e.target.checked })}
          />
          <span>{t('mailGateCrossSiteLabel')}</span>
        </label>
      </div>
    </>
  );
}

export default ThreadInfoSidebar;
