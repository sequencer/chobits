import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  formatVisibleAddress,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { summarizeRunActivity } from '../../lib/runStatus';
import {
  normalizeTriggerPolicy,
  type AgentTriggerPolicy,
  type Thread,
  type ThreadAccessInfo,
  type ThreadRunItem,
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
 * Thread metadata, access controls, and participant/agent subscriber management sidebar.
 */
export function ThreadInfoSidebar({ thread }: ThreadInfoSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const {
    viewer,
    projects,
    getIdentity,
    getThreadAccess,
    canManageProject,
    openProjectDashboard,
    setNewProjectModalOpen,
    moveThreadToProject,
    setViewerThreadSubscribed,
    setAgentTriggerPolicy,
    unsubscribeParticipant,
    spawnAndOpenAgentProfile,
    archiveAgent,
    openRunInspector,
  } = useStudio();

  const [participantsExpanded, setParticipantsExpanded] = useState(false);
  const [expandedAgentAddress, setExpandedAgentAddress] = useState<string | null>(null);

  useEffect(() => {
    setExpandedAgentAddress(null);
  }, [thread.id]);

  const access = getThreadAccess(thread);
  const accessBadgeCls = getAccessBadgeClass(access.roleLabel);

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
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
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
                  {access.canTalk && (
                    <button
                      type="button"
                      className="btn-sm"
                      title={t('spawnAgentQuickTitle')}
                      onClick={(e) => {
                        void spawnAndOpenAgentProfile(e.currentTarget, {
                          originThreadId: thread.id,
                        });
                      }}
                    >
                      {t('spawnAgentQuickBtn')}
                    </button>
                  )}
                </div>
              </div>

              {agentSubs.length > 0 ? (
                agentSubs.map((sub) => {
                  const info = getIdentity(sub.address);
                  const isArchived = Boolean(info?.archived || info?.status === 'archived');
                  const policy: AgentTriggerPolicy = normalizeTriggerPolicy(sub.triggerPolicy);
                  const policyLabel = {
                    auto: t('wakeFree'),
                    human: t('wakeHuman'),
                    mention: t('wakeMention'),
                  }[policy];
                  const activeRun = activeRunByAgent.get(sub.address);
                  const latestRun = latestRunByAgent.get(sub.address);
                  const isOpen = expandedAgentAddress === sub.address;

                  const liveStatus: 'online' | 'idle' | 'busy' | 'archived' = isArchived
                    ? 'archived'
                    : activeRun
                      ? 'busy'
                      : (info?.status ?? 'online');
                  const statusLabel =
                    liveStatus === 'archived'
                      ? t('archivedBadge')
                      : liveStatus === 'busy'
                        ? t('agentStatusBusy')
                        : liveStatus === 'idle'
                          ? t('agentStatusIdle')
                          : t('agentStatusOnline');
                  const busySummary =
                    liveStatus === 'busy'
                      ? prettifyPlainTextMentions(
                          (activeRun ? summarizeRunActivity(activeRun).activeSummary : null) ??
                            activeRun?.streamPreview ??
                            activeRun?.summary ??
                            t('agentBusyFallback'),
                          { mode: 'name-only' },
                        )
                      : null;

                  const visibleSubAddr = formatVisibleAddress(sub.address);

                  return (
                    <div
                      key={sub.address}
                      className={`gl-agent-sub-item${isOpen ? ' is-open' : ''}`}
                    >
                      <button
                        type="button"
                        className="gl-agent-sub-trigger"
                        aria-expanded={isOpen}
                        aria-label={t('agentSubmenuToggleAria', { address: visibleSubAddr })}
                        onClick={() =>
                          setExpandedAgentAddress((prev) =>
                            prev === sub.address ? null : sub.address,
                          )
                        }
                      >
                        <div className="gl-sub-id">
                          <Avatar address={sub.address} size="sm" disablePopover />
                          <div className="gl-sub-text">
                            <div className="gl-sub-addr" title={`@${visibleSubAddr}`}>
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
                              className={`gl-agent-status-dot ${liveStatus === 'archived' ? 'idle' : liveStatus}`}
                              title={statusLabel}
                            />
                          )}
                          <span className="gl-badge">
                            {isArchived
                              ? t('archivedBadge')
                              : policyLabel}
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
                            {access.canTalk && !isArchived ? (
                              <select
                                className="gl-policy-select"
                                aria-label={t('wakePolicyAria', { address: visibleSubAddr })}
                                value={policy}
                                onChange={(e) => {
                                  const nextVal = e.target.value as AgentTriggerPolicy | 'unsub';
                                  if (nextVal === 'unsub') {
                                    setExpandedAgentAddress(null);
                                  }
                                  setAgentTriggerPolicy(thread.id, sub.address, nextVal);
                                }}
                              >
                                <option value="mention">{t('wakeMention')}</option>
                                <option value="human">{t('wakeHuman')}</option>
                                <option value="auto">{t('wakeFree')}</option>
                                <option value="unsub">{t('wakeUnsub')}</option>
                              </select>
                            ) : (
                              <span className="gl-badge">
                                {isArchived
                                  ? t('archivedBadge')
                                  : policyLabel}
                              </span>
                            )}
                          </div>

                          {!isArchived && (
                            <div className="gl-agent-submenu-row">
                              <span />
                              <button
                                type="button"
                                className="btn-sm btn-danger-subtle"
                                onClick={() => archiveAgent(sub.address)}
                              >
                                {t('archiveAgentBtn')}
                              </button>
                            </div>
                          )}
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
                  const visibleSubAddr = formatVisibleAddress(sub.address);
                  return (
                    <div key={sub.address} className="gl-sub-row">
                      <div className="gl-sub-id">
                        <Avatar address={sub.address} size="sm" />
                        <div className="gl-sub-text">
                          <div className="gl-sub-addr" title={`@${visibleSubAddr}`}>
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
                          title={t('unsubscribeTitle', { address: visibleSubAddr })}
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
    </>
  );
}

export default ThreadInfoSidebar;
