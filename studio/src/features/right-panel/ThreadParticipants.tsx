import { sameIdentity } from '../../lib/identity';
import { threadActivity } from '../../lib/threadActivity';
import { useMemo, useState } from 'react';
import {
  Button, Checkbox, InlineNotification, Layer, Tile, Toggle,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { DropdownField, SuggestionField } from '../../components/DropdownField';
import { Add, ArrowRight, ChevronDown, ChevronRight, Logout, TrashCan, UserMultiple } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { isViewerSubscribed } from '../../api/studioPermissions';
import { Avatar } from '../../components/Avatar';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { useI18n, useSliceT } from '../../i18n';
import { translateIdentityStatus } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { summarizeRunActivity, type RunIndicatorKind } from '../../lib/runStatus';
import { isRemoteThread } from '../../lib/studioRouter';
import { normalizeTriggerPolicy, type Identity, type ParticipantSubscription, type Thread, type ThreadRole, type ThreadRunItem } from '../../types/models';
import { ThreadActionModal } from '../modals/ThreadActionModal';
import './workbench.scss';
import '../../styles/carbon-form-controls.scss';

const STATUS_KIND: Record<Identity['status'], RunIndicatorKind> = {
  busy: 'in-progress', online: 'succeeded', idle: 'normal', offline: 'not-started', archived: 'not-started', reserved: 'not-started',
};

function RoleSelect({ id, value, disabled, onChange }: {
  id: string; value: ThreadRole; disabled?: boolean; onChange: (role: ThreadRole) => void;
}) {
  const t = useSliceT(THREAD_MESSAGES);
  return (
    <DropdownField id={id} label={t('inviteRoleLabel')} disabled={disabled} value={value}
      onChange={onChange}
      options={[
        ['read', t('inviteRoleRead')],
        ['talk', t('inviteRoleTalk')],
        ['admin', t('inviteRoleAdmin')],
      ]}
    />
  );
}

function InviteModal({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const t = useSliceT(THREAD_MESSAGES);
  const actions = useStudioActions();
  const identities = useStudioSelector((s) => s.identities);
  const [address, setAddress] = useState('');
  const [role, setRole] = useState<ThreadRole>('talk');
  const [accepted, setAccepted] = useState(false);
  const invitee = address.trim().replace(/^@/, '');
  return (
    <ThreadActionModal
      heading={t('inviteModalTitle')} submitLabel={t('inviteSubmitBtn')} onClose={onClose}
      disabled={!invitee || !accepted}
      onSubmit={() => actions.inviteParticipant(thread.id, {
        inviteeAddress: invitee, role, confirmFullHistoryDisclosure: accepted,
      })}
    >
      <SuggestionField
        data-modal-primary-focus id="invite-addr" label={t('inviteAddressLabel')}
        placeholder={t('inviteAddressPlaceholder')} value={address}
        onChange={(value) => { setAddress(value); setAccepted(false); }}
        options={identities.filter((id) => id.kind === 'human' && !id.archived && id.status !== 'archived'
          && !thread.participants.some((p) => sameIdentity(p.address, id.address)))
          .map((id) => [id.address, id.displayName])}
      />
      <RoleSelect id="invite-role" value={role} onChange={setRole} />
      <InlineNotification kind="warning" lowContrast hideCloseButton title={t('inviteDisclosureTitle')} subtitle={t('inviteDisclosureBody')} />
      <Checkbox id="invite-disclosure" labelText={t('inviteDisclosureConfirm')} checked={accepted}
        onChange={(_e, { checked }) => setAccepted(checked)} />
    </ThreadActionModal>
  );
}

type Dialog = { kind: 'invite' | 'leave' } | { kind: 'remove'; address: string };

export function ThreadParticipants({ thread }: { thread: Thread }) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const actions = useStudioActions();
  const { viewer, getIdentity, canRead, canAdmin, canTalk, invitations } = useStudioSelector((s) => {
    const access = s.getThreadAccess(thread);
    return {
      viewer: s.viewer, getIdentity: s.getIdentity, canRead: access.canRead, canAdmin: access.canAdmin, canTalk: access.canTalk,
      invitations: s.getPendingInvitationsForThread(thread.id),
    };
  }, shallowEqual);
  const viewerIsSubscribed = isViewerSubscribed(thread, viewer);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const close = () => setDialog(null);
  const save = async (request: Promise<{ error?: string }>) => {
    setSaving(true);
    const result = await request;
    setSaving(false);
    setError(result.error ?? '');
  };

  const groups = useMemo(() => {
    const humans: ParticipantSubscription[] = [];
    const agents: ParticipantSubscription[] = [];
    for (const member of thread.participants) {
      const kind = member.kind ?? getIdentity(member.address)?.kind;
      (kind === 'agent' ? agents : humans).push(member);
    }
    return { humans, agents };
  }, [thread.participants, getIdentity]);
  const runs = useMemo(() => {
    const byAgent = new Map<string, ThreadRunItem>();
    for (const index of threadActivity(thread.items).runIndexes) {
      const item = thread.items[index]!;
      if (item.type !== 'run') continue;
      const address = getIdentity(item.agent)?.address ?? item.agent;
      const prev = byAgent.get(address);
      if (!prev || (item.status === 'running' && prev.status !== 'running') ||
          ((item.status === 'running') === (prev.status === 'running') && item.startedAt > prev.startedAt)) {
        byAgent.set(address, item);
      }
    }
    return byAgent;
  }, [thread.items, getIdentity]);

  const isCreator = (member: ParticipantSubscription) => member.role === 'creator' || sameIdentity(thread.starter, member.address);
  const canLeave = thread.participants.some((member) => sameIdentity(viewer, member.address) && !isCreator(member));
  const canSpawn = canTalk && thread.status === 'open';

  const hint = isRemoteThread(thread) ? tt('remoteProjectWikiHiddenHint')
    : thread.projectId === null ? t('unassignedThreadHint') : null;

  function renderMember(member: ParticipantSubscription, agent: boolean) {
    const { address } = member;
    const info = getIdentity(address);
    const self = sameIdentity(viewer, address);
    const handle = formatVisibleAddress(address);
    const name = info?.displayName || formatVisibleName(address);
    const run = agent ? runs.get(info?.address ?? address) : undefined;
    const archived = info?.archived || info?.status === 'archived';
    const status = archived ? 'archived' : run?.status === 'running' ? 'busy' : info?.status ?? (agent && info ? 'idle' : undefined);
    const statusLabel = status ? translateIdentityStatus(status, tc) : t('statusUnknown');
    const summary = run?.status === 'running'
      ? prettifyPlainTextMentions(summarizeRunActivity(run).activeSummary || run.summary || t('agentBusyFallback'), { mode: 'name-only' })
      : null;
    const role = isCreator(member) ? tc('roleCreator') : member.role === 'admin' ? tc('permAdmin')
      : member.role === 'read' ? tc('permRead') : tc('permTalk');
    const policy = normalizeTriggerPolicy(member.triggerPolicy);
    const editable = canAdmin && !isCreator(member) && !self;
    const open = expanded === address;
    return (
      <li key={address}>
        <div className="cb-participant-row">
          <div className="cb-participant-avatar">
            <Avatar address={address} />
            <span className="cb-participant-presence" data-status={status} aria-hidden="true" />
          </div>
          <button type="button" className="cb-participant-details" aria-expanded={open}
            aria-label={`${name} · ${statusLabel} · ${t('participantDetails', { address: handle })}`} title={`@${handle} · ${statusLabel}`}
            onClick={() => setExpanded(open ? null : address)}>
            <span className="cb-wb-member-text">
              <span className="cb-participant-name">{name}{self && <span> · {t('you')}</span>}</span>
              <span className="cb-participant-meta">{summary || (agent ? info?.model : role) || `@${handle}`}</span>
            </span>
            {open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
          </button>
        </div>
        {open && (
          <Layer withBackground>
            <div className="cb-wb-agent-panel">
              <div className="cb-wb-row-wrap">
                <span className="cb-wb-body">@{handle}</span>
                <IconIndicator className="cb-participant-status" kind={status ? STATUS_KIND[status] : 'unknown'} label={statusLabel} />
              </div>
              {agent && (info?.harness || info?.model) && <span className="cb-wb-body">{[info?.harness, info?.model].filter(Boolean).join(' · ')}</span>}
              {summary && <div className="cb-wb-busy-desc">{summary}</div>}
              {run && <Button kind="ghost" size="sm" renderIcon={ArrowRight}
                onClick={() => actions.openRunInspector(run.runId, thread.id)}>{t('agentInspectRunLink')}</Button>}
              {agent && (editable && !archived ? (
                <DropdownField id={`agent-wake-policy-${address}`} size="sm" label={t('wakePolicyHeader')} disabled={saving}
                  aria-label={t('wakePolicyAria', { address: handle })} value={policy}
                  onChange={(value) => void save(actions.updateParticipant(thread.id, address, { triggerPolicy: normalizeTriggerPolicy(value) }))}
                  options={[['mention', t('wakeMention')], ['auto', t('wakeFree')]]}
                />
              ) : (
                <div className="cb-wb-row-between"><span className="cb-wb-section-label">{t('wakePolicyHeader')}</span>
                  <Tag type="cool-gray" size="sm">{t(policy === 'auto' ? 'wakeFree' : 'wakeMention')}</Tag>
                </div>
              ))}
              {!agent && editable && <RoleSelect id={`role-${address}`} value={member.role ?? 'talk'} disabled={saving}
                onChange={(role) => void save(actions.updateParticipant(thread.id, address, { role }))} />}
              {self && (
                <Toggle
                  id={`thread-notif-toggle-${thread.id}`}
                  size="sm"
                  labelText={t('replyNotifications')}
                  labelA={t('mentionOnly')}
                  labelB={t('allReplies')}
                  toggled={viewerIsSubscribed}
                  disabled={saving || !canRead}
                  onToggle={(checked) => void save(actions.setViewerThreadSubscribed(thread.id, checked))}
                />
              )}
              {self && canLeave && <Button kind="danger--ghost" size="sm" aria-haspopup="dialog" renderIcon={Logout}
                onClick={() => setDialog({ kind: 'leave' })}>{tt('leaveThreadBtn')}</Button>}
              {editable && <Button kind="danger--ghost" size="sm" aria-haspopup="dialog"
                onClick={() => setDialog({ kind: 'remove', address })}>{t('removeBtn')}</Button>}
              {editable && agent && !archived && info && <Button kind="danger--ghost" size="sm" renderIcon={TrashCan} disabled={saving}
                onClick={() => void save(actions.archiveAgent(address))}>{t('archiveAgentBtn')}</Button>}
            </div>
          </Layer>
        )}
      </li>
    );
  }

  return (
    <Tile className="cb-wb-card cb-participants">
      <div className="cb-wb-card-title">
        <UserMultiple size={16} aria-hidden="true" />
        <span>{t(thread.participants.length === 1 ? 'participantCountOne' : 'participantCountOther', { count: thread.participants.length })}</span>
      </div>
      {error && <InlineNotification kind="error" lowContrast title={error} onCloseButtonClick={() => setError('')} />}
      {(['humans', 'agents'] as const).map((group) => {
        const agent = group === 'agents';
        const members = groups[group];
        const canAdd = agent ? canSpawn : canAdmin;
        if (!members.length && !canAdd) return null;
        return (
          <section key={group}>
            <div className="cb-participant-heading">
              <h3 className="cb-wb-section-label">{t(agent ? 'agentsSectionTitle' : 'humansSectionTitle', { count: members.length })}</h3>
              {canAdd && <IconButton kind="ghost" size="sm" aria-haspopup="dialog"
                label={agent ? t('spawnAgentQuickTitle') : tt('inviteModalTitle')}
                onClick={() => agent ? actions.openSpawnAgentModal(thread.id) : setDialog({ kind: 'invite' })}>
                <Add size={16} />
              </IconButton>}
            </div>
            <ul className="cb-participant-list">{members.map((member) => renderMember(member, agent))}</ul>
          </section>
        );
      })}
      {!thread.participants.length && <p className="cb-wb-helper">{t('noParticipants')}</p>}
      {hint && <p className="cb-wb-helper">{hint}</p>}
      {invitations.length > 0 && (canAdmin || canSpawn || canLeave) && (
        <section>
          <h3 className="cb-participant-heading cb-wb-section-label">{t('pendingInvites', { count: invitations.length })}</h3>
          <ul className="cb-wb-list">
            {invitations.map((inv) => (
              <li key={inv.id} className="cb-wb-member-row">
                <div className="cb-wb-member-text">
                  <div className="cb-wb-member-addr">{formatVisibleAddress(inv.inviteeAddress)}</div>
                  <div className="cb-wb-member-meta">{inv.role}</div>
                </div>
                {canAdmin && <Button kind="ghost" size="sm" disabled={saving}
                  onClick={() => void save(actions.withdrawInvitation(thread.id, inv.id))}>{tc('cancel')}</Button>}
              </li>
            ))}
          </ul>
        </section>
      )}

      {dialog?.kind === 'invite' && canAdmin && <InviteModal thread={thread} onClose={close} />}
      {dialog?.kind === 'leave' && canLeave && (
        <ThreadActionModal danger heading={tt('leaveThreadConfirmTitle')} submitLabel={tt('leaveThreadBtn')}
          onClose={close} onSubmit={() => actions.leaveThread(thread.id)}>
          <p>{tt('leaveThreadConfirmBody')}</p>
        </ThreadActionModal>
      )}
      {dialog?.kind === 'remove' && canAdmin && (
        <ThreadActionModal danger heading={tt('removeParticipantTitle', { address: formatVisibleAddress(dialog.address) })}
          submitLabel={t('removeBtn')} onClose={close} onSubmit={() => actions.removeParticipant(thread.id, dialog.address)}>
          <p>{tt('removeParticipantBody')}</p>
        </ThreadActionModal>
      )}
    </Tile>
  );
}
