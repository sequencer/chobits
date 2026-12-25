import { memo, useEffect, useMemo, useState } from 'react';
import {
  Accordion, AccordionItem, Button, Layer, Select, SelectItem,
  Tile, Toggle, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { Add, ArrowRight, Edit, EventSchedule, Folder, TrashCan, UserMultiple } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { sameIdentity } from '../../api/studioPermissions';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIcon } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel } from '../../i18n/common';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatVisibleAddress, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { summarizeRunActivity, type RunIndicatorKind } from '../../lib/runStatus';
import {
  UNCATEGORIZED_PROJECT_ID, normalizeTriggerPolicy,
  type AgentTriggerPolicy, type Thread, type ThreadRunItem,
} from '../../types/models';
import '../../styles/carbon-accordion.scss';
import './workbench.scss';
import '../cronjobs/cronjobs.scss';
import '../../styles/carbon-form-controls.scss';


export interface ThreadInfoSidebarProps { thread: Thread }

const AGENT_STATUS_INDICATOR: Record<'online' | 'idle' | 'busy' | 'offline' | 'archived', RunIndicatorKind> = {
  busy: 'in-progress', online: 'succeeded', idle: 'normal', offline: 'not-started', archived: 'not-started',
};
const AGENT_STATUS_LABEL = {
  archived: 'archivedBadge', busy: 'agentStatusBusy', idle: 'agentStatusIdle', offline: 'offlineBadge', online: 'agentStatusOnline',
} as const;

export const ThreadInfoSidebar = memo(function ThreadInfoSidebar({ thread }: ThreadInfoSidebarProps) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const tcron = useSliceT(CRONJOB_MESSAGES);
  const actions = useStudioActions();
  const { viewer, projects, getIdentity, getThreadAccess, canTalkInProject } = useStudioSelector(
    (s) => ({ viewer: s.viewer, projects: s.projects, getIdentity: s.getIdentity, getThreadAccess: s.getThreadAccess, canTalkInProject: s.canTalkInProject }),
    shallowEqual,
  );
  const threadCronjobs = useStudioSelector(
    (s) => s.cronjobs.filter((j) => j.targetMode === 'existing_thread' && j.threadId === thread.id),
    shallowEqual,
  );

  const [participantsExpanded, setParticipantsExpanded] = useState(false);
  const [expandedAgentAddress, setExpandedAgentAddress] = useState<string | null>(null);
  useEffect(() => setExpandedAgentAddress(null), [thread.id]);

  const access = getThreadAccess(thread);
  const talkableProjects = useMemo(
    () => projects.filter((p) => p.id === thread.projectId || canTalkInProject(p)),
    [canTalkInProject, projects, thread.projectId],
  );
  const projMemberCount = access.project ? 1 + access.project.members.filter((m) => !sameIdentity(m.address, access.project?.creator)).length : 0;

  const { viewerIsSubscribed, subscribedParticipants, agentSubs, humanSubs } = useMemo(() => {
    let viewerSub = false;
    const subs: Thread['participants'] = [];
    const agents: Thread['participants'] = [];
    const humans: Thread['participants'] = [];
    for (const p of thread.participants) {
      if (sameIdentity(p.address, viewer) && p.subscribed) viewerSub = true;
      if (!p.subscribed) continue;
      subs.push(p);
      (getIdentity(p.address)?.kind === 'agent' ? agents : humans).push(p);
    }
    return { viewerIsSubscribed: viewerSub, subscribedParticipants: subs, agentSubs: agents, humanSubs: humans };
  }, [getIdentity, thread.participants, viewer]);

  const { activeRunCount, activeRunByAgent, latestRunByAgent } = useMemo(() => {
    let running = 0;
    const activeMap = new Map<string, ThreadRunItem>();
    const latestMap = new Map<string, ThreadRunItem>();
    for (const item of thread.items) {
      if (item.type !== 'run') continue;
      latestMap.set(item.agent, item);
      if (item.status === 'running') { running += 1; activeMap.set(item.agent, item); }
    }
    return { activeRunCount: running, activeRunByAgent: activeMap, latestRunByAgent: latestMap };
  }, [thread.items]);

  return (
    <div className="cb-wb-stack">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{t('projectAndAccessTitle')}</span>
          <Tag type="cool-gray" size="sm">{translateRoleLabel(access.roleLabel, tc)}</Tag>
        </div>
        <div className="cb-wb-row-between">
          {access.project ? (
            <Button kind="ghost" size="sm" title={t('openProjectDashboardTitle', { name: access.project.name })} onClick={() => access.project && actions.openProjectDashboard(access.project.id)}>
              <span className="cb-row-inline"><ProjectIcon icon={access.project.icon} color={access.project.color} size={16} fallbackDetails /><span>{access.project.name} ({projMemberCount})</span></span>
            </Button>
          ) : <Button kind="ghost" size="sm" renderIcon={Folder} title={t('openProjectDashboardTitle', { name: t('noProjectOpen') })} onClick={() => actions.openProjectDashboard(UNCATEGORIZED_PROJECT_ID)}>{t('noProjectOpen')}</Button>}
        </div>
        {!access.project && <p className="cb-wb-helper">{t('unassignedThreadHint')}</p>}
        <Layer withBackground>
          <div className="cb-wb-form-row">
            <div className="cb-wb-form-grow">
              <Select id={`thread-move-project-${thread.id}`} size="sm" labelText={t('moveToProject')} value={thread.projectId ?? ''} disabled={!access.canTalk} onChange={(e) => actions.moveThreadToProject(thread.id, e.target.value || null)}>
                <SelectItem value="" text={t('noProjectOpen')} />
                {talkableProjects.map((project) => <SelectItem key={project.id} value={project.id} text={project.name} />)}
              </Select>
            </div>
            {access.canTalk && <IconButton kind="ghost" size="sm" label={t('createNewProjectTitle')} onClick={() => actions.setNewProjectModalOpen(true)}><Add size={16} /></IconButton>}
          </div>
        </Layer>
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head"><span className="cb-wb-card-title">{t('notificationsTitle')}</span></div>
        <Toggle
          id={`thread-notif-toggle-${thread.id}`} size="sm" labelText={t(viewerIsSubscribed ? 'notifSubscribed' : 'notifNotSubscribed')}
          labelA={t('subscribeBtn')} labelB={t('unsubscribeBtn')} toggled={viewerIsSubscribed}
          onToggle={(checked) => actions.setViewerThreadSubscribed(thread.id, checked)}
        />
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <UserMultiple size={16} aria-hidden="true" />
            <span>{t(subscribedParticipants.length === 1 ? 'participantCountOne' : 'participantCountOther', { count: subscribedParticipants.length })}</span>
          </div>
          <Button kind="ghost" size="sm" aria-expanded={participantsExpanded} onClick={() => setParticipantsExpanded((p) => !p)}>
            {participantsExpanded ? t('collapse') : access.canTalk ? t('manage') : t('view')}
          </Button>
        </div>

        {subscribedParticipants.length > 0 ? (
          <div className="cb-wb-row-wrap"><span className="avatar-stack">{subscribedParticipants.map((p) => <Avatar key={p.address} address={p.address} size="sm" />)}</span></div>
        ) : <p className="cb-wb-helper">{t('noActiveSubscribers')}</p>}

        <div className="cb-wb-row-between">
          <span className="cb-wb-helper">
            {t(agentSubs.length === 1 ? 'agentUnitOne' : 'agentUnitOther', { count: agentSubs.length })} · {t(humanSubs.length === 1 ? 'humanUnitOne' : 'humanUnitOther', { count: humanSubs.length })}
          </span>
          {activeRunCount > 0 && <IconIndicator kind="in-progress" label={t('harnessRunningBadge', { count: activeRunCount })} />}
        </div>

        {participantsExpanded && (
          <div className="cb-wb-stack">
            <div className="cb-wb-section-head">
              <span className="cb-wb-section-label">{t('agentsSectionTitle', { count: agentSubs.length })}</span>
              {access.canTalk && <Button kind="tertiary" size="sm" renderIcon={Add} title={t('spawnAgentQuickTitle')} onClick={() => actions.openSpawnAgentModal(thread.id)}>{t('spawnAgentQuickBtn')}</Button>}
            </div>

            {agentSubs.length > 0 ? (
              <Accordion size="sm" align="end">
                {agentSubs.map((sub) => {
                  const info = getIdentity(sub.address);
                  const isArchived = Boolean(info?.archived || info?.status === 'archived');
                  const policy: AgentTriggerPolicy = sub.triggerPolicy ?? 'mention';
                  const activeRun = activeRunByAgent.get(sub.address);
                  const latestRun = latestRunByAgent.get(sub.address);
                  const liveStatus = isArchived ? 'archived' : activeRun ? 'busy' : (info?.status ?? 'online');
                  const statusLabel = liveStatus === 'offline' ? tc('statusOffline') : t(AGENT_STATUS_LABEL[liveStatus] as never);
                  const busySummary = liveStatus === 'busy'
                    ? prettifyPlainTextMentions((activeRun ? summarizeRunActivity(activeRun).activeSummary : null) ?? activeRun?.streamPreview ?? activeRun?.summary ?? t('agentBusyFallback'), { mode: 'name-only' })
                    : null;
                  const visibleSubAddr = formatVisibleAddress(sub.address);
                  const policyLabel = isArchived ? t('archivedBadge') : t(normalizeTriggerPolicy(policy) === 'auto' ? 'wakeFree' : 'wakeMention');

                  return (
                    <AccordionItem
                      key={sub.address} open={expandedAgentAddress === sub.address}
                      aria-label={t('agentSubmenuToggleAria', { address: visibleSubAddr })}
                      onHeadingClick={({ isOpen }) => setExpandedAgentAddress(isOpen ? sub.address : null)}
                      title={
                        <div className="cb-wb-agent-title">
                          <div className="cb-wb-member-id">
                            <Avatar address={sub.address} size="sm" disablePopover />
                            <div className="cb-wb-member-text">
                              <div className="cb-wb-member-addr" title={`@${visibleSubAddr}`}><IdentityBadge address={sub.address} disablePopover /></div>
                              <div className="cb-wb-member-meta">{info?.harness && info.model ? `${info.harness} · ${info.model}` : (info?.role ?? tc('kindAgent'))}</div>
                            </div>
                          </div>
                          <div className="cb-wb-inline-group">
                            <IconIndicator compact kind={AGENT_STATUS_INDICATOR[liveStatus]} label={statusLabel} />
                            <Tag type="cool-gray" size="sm">{policyLabel}</Tag>
                          </div>
                        </div>
                      }
                    >
                      <Layer withBackground>
                        <div className="cb-wb-agent-panel">
                          <div className="cb-wb-row-between">
                            <IconIndicator kind={AGENT_STATUS_INDICATOR[liveStatus]} label={`${t('agentStatusLabel')}: ${statusLabel}`} />
                            {latestRun && <Button kind="ghost" size="sm" renderIcon={ArrowRight} onClick={() => actions.openRunInspector(latestRun.runId, thread.id)}>{t('agentInspectRunLink')}</Button>}
                          </div>
                          {busySummary && <div className="cb-wb-busy-desc" title={busySummary}>{busySummary}</div>}

                          {access.canTalk && !isArchived ? (
                            <Select
                              id={`agent-wake-policy-${thread.id}-${sub.address}`} size="sm" labelText={t('wakePolicyHeader')}
                              aria-label={t('wakePolicyAria', { address: visibleSubAddr })} value={normalizeTriggerPolicy(policy)}
                              onChange={(e) => { const v = e.target.value as AgentTriggerPolicy | 'unsub'; if (v === 'unsub') setExpandedAgentAddress(null); actions.setAgentTriggerPolicy(thread.id, sub.address, v); }}
                            >
                              <SelectItem value="mention" text={t('wakeMention')} />
                              <SelectItem value="auto" text={t('wakeFree')} />
                              <SelectItem value="unsub" text={t('wakeUnsub')} />
                            </Select>
                          ) : <div className="cb-wb-row-between"><span className="cb-wb-section-label">{t('wakePolicyHeader')}</span><Tag type="cool-gray" size="sm">{policyLabel}</Tag></div>}

                          {!isArchived && <div className="cb-wb-actions-end"><Button kind="danger--ghost" size="sm" renderIcon={TrashCan} onClick={() => actions.archiveAgent(sub.address)}>{t('archiveAgentBtn')}</Button></div>}
                        </div>
                      </Layer>
                    </AccordionItem>
                  );
                })}
              </Accordion>
            ) : <p className="cb-wb-helper">{t('noAgentSubscribers')}</p>}

            <div className="cb-wb-section-head"><span className="cb-wb-section-label">{t('humansSectionTitle', { count: humanSubs.length })}</span></div>
            {humanSubs.length > 0 ? (
              <Layer withBackground>
                <ul className="cb-wb-list">
                  {humanSubs.map((sub) => {
                    const info = getIdentity(sub.address);
                    const visibleSubAddr = formatVisibleAddress(sub.address);
                    return (
                      <li key={sub.address} className="cb-wb-member-row">
                        <div className="cb-wb-member-id">
                          <Avatar address={sub.address} size="sm" />
                          <div className="cb-wb-member-text">
                            <div className="cb-wb-member-addr" title={`@${visibleSubAddr}`}><IdentityBadge address={sub.address} /></div>
                            <div className="cb-wb-member-meta">{info ? `${info.displayName} · ${info.role}` : tc('kindHuman')}</div>
                          </div>
                        </div>
                        {access.canTalk && <Button kind="ghost" size="sm" title={t('unsubscribeTitle', { address: visibleSubAddr })} onClick={() => actions.unsubscribeParticipant(thread.id, sub.address)}>{t('removeBtn')}</Button>}
                      </li>
                    );
                  })}
                </ul>
              </Layer>
            ) : <p className="cb-wb-helper">{t('noHumanSubscribers')}</p>}
          </div>
        )}
      </Tile>

      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <span className="cb-wb-card-title">{tcron('threadSidebarSectionTitle', { count: threadCronjobs.length })}</span>
          <Button kind="ghost" size="sm" onClick={actions.openCronjobsPage}>{tcron('threadSidebarManageBtn')}</Button>
        </div>

        {threadCronjobs.length > 0 ? (
          <Layer withBackground>
            <ul className="cb-cron-sidebar-list">
              {threadCronjobs.map((job) => (
                <li key={job.id} className="cb-cron-sidebar-item">
                  <div className="cb-cron-sidebar-item-info">
                    <span className="cb-cron-sidebar-item-name">{job.name}</span>
                    <span className="cb-cron-sidebar-item-sub">{job.triggerKind === 'url_poll' ? `${job.intervalSecs}s · ${job.pollUrl}` : `${job.cronExpr} (${job.timezone})`}</span>
                  </div>
                  <div className="cb-inline-flex">
                    <IconIndicator kind={job.running ? 'in-progress' : !job.enabled ? 'not-started' : job.lastStatus === 'error' ? 'failed' : 'succeeded'} label={job.enabled ? tc('enabled') : tcron('statusPaused')} />
                    <IconButton kind="ghost" size="sm" label={tcron('editBtn')} onClick={() => actions.openCronjobModal({ editJob: job })}><Edit size={16} /></IconButton>
                  </div>
                </li>
              ))}
            </ul>
          </Layer>
        ) : <p className="cb-wb-helper">{tcron('threadSidebarEmpty')}</p>}

        {access.canTalk && thread.status === 'open' && <Button kind="tertiary" size="sm" renderIcon={EventSchedule} onClick={() => actions.openCronjobModal({ defaultThreadId: thread.id })}>{tcron('threadSidebarAddBtn')}</Button>}
      </Tile>
    </div>
  );
});

export default ThreadInfoSidebar;
