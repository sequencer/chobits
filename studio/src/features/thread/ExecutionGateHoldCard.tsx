import { memo, useEffect, useId, useMemo, useState, type KeyboardEvent, type MouseEvent } from 'react';
import {
  Button, InlineNotification, Layer, TextInput, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { DropdownField } from '../../components/DropdownField';
import { FastTag as Tag } from '../../components/FastCarbon';
import { ChevronDown, ChevronRight, Document, SettingsAdjust } from '@carbon/icons-react';
import type { RelatedHoldWarningDetails } from '../../api/httpClient';
import { shallowEqual, useStudioActions, useStudioSelector, type ExecutionGateDecisionOptions } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from '../modals/newThreadIsland';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle, formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { AgentPermission, ExecutionGateHold, ResourceSharePolicy, Thread } from '../../types/models';
import './thread.scss';
import '../../styles/carbon-form-controls.scss';

export interface ExecutionGateHoldCardProps {
  hold: ExecutionGateHold;
  canDecide: boolean;
  variant?: 'dashboard' | 'thread';
  thread?: Thread;
}

const STATUS_META = {
  pending: { kind: 'pending', key: 'mailGateStatusPending' },
  released: { kind: 'succeeded', key: 'mailGateStatusReleased' },
  rejected: { kind: 'failed', key: 'mailGateStatusRejected' },
  expired: { kind: 'caution-minor', key: 'mailGateStatusExpired' },
  invalidated: { kind: 'unknown', key: 'mailGateStatusInvalidated' },
} as const;

const POLICY_OPTIONS = [
  ['', 'inboxGateApproveOnce'], ['1d', 'settingsResPolicy1d'], ['1w', 'settingsResPolicy1w'],
  ['1m', 'settingsResPolicy1m'], ['3m', 'settingsResPolicy3m'], ['1y', 'settingsResPolicy1y'],
  ['permanent', 'settingsResPolicyPermanent'],
] as const;

const SANDBOX_MODES: readonly [AgentPermission, keyof (typeof SHELL_MESSAGES)['en']][] = [
  ['read-only', 'spawnAgentPermissionReadOnly'],
  ['workspace-write', 'spawnAgentPermissionWorkspaceWrite'],
  ['full-access', 'spawnAgentPermissionFullAccess'],
];

const stop = (fn?: () => void) => (e: MouseEvent) => { e.stopPropagation(); fn?.(); };

interface SpawnOverrides {
  name?: string;
  model?: string;
  effort?: string;
  perm?: AgentPermission | string;
}

export const ExecutionGateHoldCard = memo(function ExecutionGateHoldCard(props: ExecutionGateHoldCardProps) {
  return <ExecutionGateHoldCardInner key={`${props.hold.id}:${props.hold.status}`} {...props} />;
});

function ExecutionGateHoldCardInner({
  hold, canDecide, variant = 'thread', thread,
}: ExecutionGateHoldCardProps) {
  const uid = useId();
  const actions = useStudioActions();
  const { allowedToDecide, workerResources, approval } = useStudioSelector(
    (s) => ({
      allowedToDecide: canDecide && s.canDecideExecutionHold(hold),
      workerResources: s.workerResources,
      approval: hold.status === 'released' ? s.approvalHistory.find((rec) => rec.holdId === hold.id) : undefined,
    }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const ts = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const isSpawn = hold.resourceKind === 'spawn' || Boolean(hold.spawnConfig);
  const spawnCfg = hold.spawnConfig;
  const resourceAddress = hold.resourceAddress ?? spawnCfg?.workerAddress ?? hold.targetAddress;
  const policyLabel = POLICY_OPTIONS.find(([value]) => value === approval?.policyApplied)?.[1];
  const selectedWorker = spawnCfg ? workerResources.find((w) => w.address === spawnCfg.workerAddress) ?? null : null;
  const isCrossSiteSpawn = Boolean(spawnCfg && hold.homeSite && spawnCfg.targetSite && spawnCfg.targetSite.toLowerCase() !== hold.homeSite.toLowerCase());
  const isWorkerOffline = isSpawn && selectedWorker?.status === 'offline';
  const isModelsLoading = isSpawn && selectedWorker?.status !== 'unknown' && Boolean(selectedWorker?.modelsLoading);
  const approvalBlockedReason = isWorkerOffline
    ? tt('spawnWorkerOfflineHint')
    : isModelsLoading
      ? tt('spawnModelsLoadingHint')
      : null;

  const [expanded, setExpanded] = useState(false);
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const [confirmAction, setConfirmAction] = useState<'release' | 'reject' | null>(null);
  const [grantPolicy, setGrantPolicy] = useState<'' | ResourceSharePolicy>('');
  const [overrides, setOverrides] = useState<SpawnOverrides>({});
  const [submitting, setSubmitting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [pendingConflict, setPendingConflict] = useState<RelatedHoldWarningDetails | null>(null);
  const [pendingDecision, setPendingDecision] = useState<{ action: 'release' | 'reject'; grantPolicy?: ResourceSharePolicy } | null>(null);

  const overrideName = overrides.name ?? spawnCfg?.requestedName ?? '';
  const overrideModel = overrides.model ?? spawnCfg?.model ?? '';
  const overrideEffort = overrides.effort ?? spawnCfg?.reasoningEffort ?? '';
  const overridePerm = overrides.perm ?? spawnCfg?.sandboxMode ?? hold.permissionCeiling;

  const resetDecisionUi = () => {
    setConfirmAction(null);
    setCustomizeOpen(false);
    setGrantPolicy('');
    setPendingConflict(null);
    setPendingDecision(null);
    setOverrides({});
  };

  useEffect(() => {
    if (confirmAction === null) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => { if (e.key === 'Escape') setConfirmAction(null); };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [confirmAction]);

  const supportedModels = useMemo(
    () => (spawnCfg ? getSupportedModelsForHarness(selectedWorker?.harness ?? spawnCfg.harness, selectedWorker?.defaultModel ?? spawnCfg.model ?? undefined, [], selectedWorker?.models) : []),
    [selectedWorker, spawnCfg],
  );
  const resolvedModel = overrideModel || selectedWorker?.defaultModel || supportedModels[0]?.id || '';
  const effortOptions = useMemo(
    () => (spawnCfg ? getThinkingEffortsForModel(selectedWorker?.harness ?? spawnCfg.harness, resolvedModel, selectedWorker?.models) : []),
    [resolvedModel, selectedWorker, spawnCfg],
  );
  const allowedSandboxModes = useMemo(() => {
    const allowed = selectedWorker?.allowedPermissions;
    return allowed?.length ? SANDBOX_MODES.filter(([perm]) => allowed.includes(perm)) : SANDBOX_MODES;
  }, [selectedWorker?.allowedPermissions]);

  const submitDecision = async (action: 'release' | 'reject', chosenPolicy?: ResourceSharePolicy, options?: ExecutionGateDecisionOptions) => {
    setSubmitting(true);
    setErrorMessage(null);
    try {
      const mergedOptions: ExecutionGateDecisionOptions = {
        ...options,
        ...(isSpawn && action === 'release'
          ? {
              ...(overrideName.trim() ? { name: overrideName.trim() } : {}),
              ...(overrideModel.trim() ? { model: overrideModel.trim() } : {}),
              reasoningEffort: overrideEffort,
              permissionCeiling: overridePerm || hold.permissionCeiling,
            }
          : {}),
      };
      const res = await actions.decideExecutionHold(hold.id, action, chosenPolicy, mergedOptions);
      if (res.ok) resetDecisionUi();
      else if ('conflict' in res) { setPendingDecision({ action, grantPolicy: chosenPolicy }); setPendingConflict(res.conflict); setConfirmAction(null); }
      else setErrorMessage(res.error);
    } finally { setSubmitting(false); }
  };

  const requestSummary = prettifyPlainTextMentions(hold.payloadPreview.trim() || hold.reason, { mode: 'name-only' });
  const isDashboard = variant === 'dashboard' && Boolean(thread);
  const isDecided = hold.status !== 'pending';
  const isCollapsed = isDecided && !expanded;
  const activeConfirm = hold.status === 'pending' ? confirmAction : null;
  const statusMeta = STATUS_META[hold.status];
  const statusLabel = tt(statusMeta.key);
  const decidedByShort = hold.decidedBy ? formatVisibleName(hold.decidedBy) : null;
  const decidedAtLabel = hold.decidedAt ? formatLocalDateTime(hold.decidedAt) : null;
  const createdAtLabel = formatLocalDateTime(hold.createdAt);
  const expiresAtLabel = hold.expiresAt ? formatLocalDateTime(hold.expiresAt) : null;
  const auditTitle = hold.decidedBy && decidedAtLabel ? `${statusLabel} · ${formatVisibleAddress(hold.decidedBy)} · ${decidedAtLabel}` : statusLabel;

  const handleMainClick = () => {
    if (isDashboard) actions.openThread(hold.threadId, hold.triggerPostSeq);
    else if (isDecided) setExpanded((prev) => !prev);
  };
  const handleMainKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if ((isDashboard || isDecided) && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); handleMainClick(); }
  };

  const mainContent = (
    <>
      <div className="cb-hold-title-line">
        <IconIndicator compact={isDecided} kind={statusMeta.kind} label={statusLabel} />
        <IdentityBadge address={hold.requesterAddress} />
        <span className="cb-hold-verb">{ts('inboxGateWantsToAccess')}</span>
        <IdentityBadge address={hold.targetAddress} />
        {isSpawn && <Tag type="purple" size="sm">spawn</Tag>}
        {resourceAddress !== hold.targetAddress && <Tag type="cool-gray" size="sm">{resourceAddress}</Tag>}
        {approval && <Tag type="gray" size="sm">{ts(policyLabel ?? 'inboxGateApproveOnce')}</Tag>}
        {approval?.expiresAt && <span className="cb-hold-time mono">{ts('settingsResExpiresAt', { time: formatLocalDateTime(approval.expiresAt) })}</span>}
        {isSpawn && spawnCfg?.model && <Tag type="gray" size="sm">{spawnCfg.model}{spawnCfg.reasoningEffort ? ` · ${spawnCfg.reasoningEffort}` : ''}</Tag>}
        <Tag type="cool-gray" size="sm">{hold.permissionCeiling}</Tag>
      </div>
      {!isCollapsed && (
        <>
          {isSpawn && spawnCfg?.reason && (
            <div className="cb-hold-summary" title={spawnCfg.reason}>{spawnCfg.reason}</div>
          )}
          <div className="cb-hold-summary" title={requestSummary}>{requestSummary}</div>
          {isSpawn && isCrossSiteSpawn && hold.status === 'pending' && (
            <InlineNotification
              kind="warning" lowContrast hideCloseButton
              title={tt('crossSiteDisclosureWarning', { homeSite: hold.homeSite, targetSite: spawnCfg!.targetSite })}
            />
          )}
          {hold.status === 'pending' && hold.grantUnavailableReason && (
            <InlineNotification kind="info" lowContrast hideCloseButton title={ts('inboxGateOnceOnly', { reason: hold.grantUnavailableReason })} />
          )}
          {isSpawn && approvalBlockedReason && hold.status === 'pending' && (
            <InlineNotification kind="warning" lowContrast hideCloseButton title={approvalBlockedReason} />
          )}
          <div className="cb-hold-meta">
            <time className="cb-hold-time mono" title={ts('inboxGateSentAt', { time: createdAtLabel })}>{createdAtLabel}</time>
            <Tag type="gray" size="sm">{hold.homeSite}</Tag>
            {expiresAtLabel && <span className="cb-hold-time mono">exp {expiresAtLabel}</span>}
            {isDashboard && thread && <Tag type="cool-gray" size="sm">#{thread.iid} {thread.title}</Tag>}
            {variant === 'thread' && hold.attachmentPaths.map((path) => (
              <button key={path} type="button" className="gl-att-chip" onClick={stop(() => actions.openAttachmentInEditor(hold.threadId, path))}>
                <Document size={12} aria-hidden="true" /><span className="cb-att-name">{path}</span>
              </button>
            ))}
          </div>
        </>
      )}
    </>
  );

  const cardClassName = `cb-hold-card status-${hold.status}${isDecided ? ' is-decided' : ''}${variant === 'thread' ? ' in-thread' : ''}${isCollapsed ? ' is-collapsed' : ''}`;
  const cardInner = (
    <>
      <div className="cb-hold-top">
        {isDashboard || isDecided ? (
          <div
            className="cb-hold-main is-clickable" role="button" tabIndex={0}
            aria-expanded={!isDashboard && isDecided ? expanded : undefined}
            title={isDashboard && thread ? ts('inboxGateOpenThreadTitle', { iid: thread.iid, seq: hold.triggerPostSeq }) : auditTitle}
            onClick={handleMainClick} onKeyDown={handleMainKeyDown}
          >{mainContent}</div>
        ) : <div className="cb-hold-main">{mainContent}</div>}

        <div className="cb-hold-actions-col">
          {hold.status === 'pending' ? (
            allowedToDecide ? (
              !pendingConflict && activeConfirm === null && (
                <div className="cb-hold-btn-row">
                  {isSpawn && (
                    <Button kind="ghost" size="sm" renderIcon={SettingsAdjust} hasIconOnly iconDescription={tt('spawnReqCustomizeBtn')} disabled={submitting} onClick={stop(() => setCustomizeOpen((prev) => !prev))} />
                  )}
                  <Button kind="danger--tertiary" size="sm" disabled={submitting} onClick={stop(() => setConfirmAction('reject'))}>{ts('inboxGateRejectBtn')}</Button>
                  <Button kind="primary" size="sm" disabled={submitting || Boolean(approvalBlockedReason)} onClick={stop(() => setConfirmAction('release'))}>{ts('inboxGateApproveBtn')}</Button>
                </div>
              )
            ) : (
              <span className="cb-hold-readonly" title={hold.approvers?.length ? `${ts('inboxGateApproversLabel')} ${hold.approvers.map((a) => formatMentionHandle(a)).join(', ')}` : undefined}>
                {hold.approvers?.length ? ts('inboxGateWaitingOwner') : tc('permRead')}
              </span>
            )
          ) : (
            <button type="button" className="cb-hold-audit-toggle" aria-expanded={expanded} title={auditTitle} onClick={() => setExpanded((prev) => !prev)}>
              {decidedByShort && decidedAtLabel && <span>{`${decidedByShort} · ${decidedAtLabel}`}</span>}
              {isCollapsed ? <ChevronRight size={12} aria-hidden="true" /> : <ChevronDown size={12} aria-hidden="true" />}
            </button>
          )}
        </div>
      </div>

      {isSpawn && hold.status === 'pending' && allowedToDecide && customizeOpen && (
        <div className="cb-spawn-customize-panel" onClick={stop()}>
          <TextInput id={`${uid}-name`} size="sm" labelText={ts('spawnAgentNameLabel')} value={overrideName} onChange={(e) => setOverrides((prev) => ({ ...prev, name: e.target.value }))} />
          {supportedModels.length > 0 && (
            <DropdownField
              id={`${uid}-model`} label={ts('spawnAgentModelLabel')} size="sm"
              value={resolvedModel} onChange={(v) => setOverrides((prev) => ({ ...prev, model: v, effort: '' }))}
              options={supportedModels.map((m) => [m.id, m.displayName || m.id])}
            />
          )}
          {effortOptions.length > 0 && (
            <DropdownField
              id={`${uid}-effort`} label={ts('spawnAgentEffortLabel')} size="sm"
              value={overrideEffort} onChange={(v) => setOverrides((prev) => ({ ...prev, effort: v }))}
              options={[['', 'Default'], ...effortOptions.map((e) => [e.value, e.value] as [string, string])]}
            />
          )}
          <DropdownField
            id={`${uid}-perm`} label={ts('spawnAgentPermissionLabel')} size="sm"
            value={overridePerm} onChange={(v) => setOverrides((prev) => ({ ...prev, perm: v }))}
            options={allowedSandboxModes.map(([p, k]) => [p, ts(k)])}
          />
        </div>
      )}

      {errorMessage && <InlineNotification kind="error" lowContrast hideCloseButton title={tt('mailGateDecisionFailed', { error: errorMessage })} />}

      {hold.status === 'pending' && allowedToDecide && activeConfirm !== null && !pendingConflict && (
        <div className="cb-hold-confirm-bar" role="group" aria-label={activeConfirm === 'release' ? ts('inboxGateConfirmApprovePrompt') : ts('inboxGateConfirmRejectPrompt')} onClick={stop()}>
          <span className="cb-hold-confirm-text">{activeConfirm === 'release' ? ts('inboxGateConfirmApprovePrompt') : ts('inboxGateConfirmRejectPrompt')}</span>
          {activeConfirm === 'release' && !hold.grantUnavailableReason && (
            <Layer>
              <div className="cb-hold-policy-select">
                <DropdownField id={`hold-policy-${hold.id}`} label={ts('inboxGateApprovePolicyAria')} hideLabel size="sm" type="inline" value={grantPolicy} onChange={setGrantPolicy}
                  options={POLICY_OPTIONS.map(([val, key]) => [val, ts(key)])}
                />
              </div>
            </Layer>
          )}
          <div className="cb-hold-btn-row">
            <Button kind="ghost" size="sm" disabled={submitting} onClick={stop(() => setConfirmAction(null))}>{ts('inboxGateCancelBtn')}</Button>
            <Button kind={activeConfirm === 'release' ? 'primary' : 'danger'} size="sm" disabled={submitting || (activeConfirm === 'release' && Boolean(approvalBlockedReason))} onClick={stop(() => { void submitDecision(activeConfirm, activeConfirm === 'release' && !hold.grantUnavailableReason && grantPolicy ? grantPolicy : undefined); })}>
              {activeConfirm === 'release' ? ts('inboxGateConfirmApproveBtn') : ts('inboxGateConfirmRejectBtn')}
            </Button>
          </div>
        </div>
      )}

      {hold.status === 'pending' && allowedToDecide && pendingConflict && (
        <div className="cb-hold-conflict" role="group" onClick={stop()}>
          <InlineNotification
            kind="warning" lowContrast hideCloseButton
            title={tt('mailGateAncestorUnapprovedTitle')}
            subtitle={tt('mailGateAncestorDesc', { count: pendingConflict.related_holds.length })}
          />
          {pendingDecision?.grantPolicy && <p>{ts('inboxGateRelatedOnce')}</p>}
          <ul className="cb-hold-conflict-list">
            {pendingConflict.related_holds.map((rel) => (
              <li key={rel.hold_id}>
                <strong>{formatVisibleAddress(rel.requester)}</strong> ({rel.reason}): {prettifyPlainTextMentions(rel.payload_preview, { mode: 'name-only' })}
              </li>
            ))}
          </ul>
          <div className="cb-hold-conflict-actions">
            <Button kind="secondary" size="sm" disabled={submitting} onClick={stop(() => { setPendingConflict(null); setPendingDecision(null); })}>
              {tt('mailGateAncestorCancelBtn')}
            </Button>
            <Button
              kind="primary" size="sm" disabled={submitting}
              onClick={stop(() => {
                if (!pendingDecision) return;
                const confirmedRelatedHolds = pendingConflict.related_holds.map(
                  ({ hold_id, wake_id, authorized_input_hash, permission_ceiling }) =>
                    ({ hold_id, wake_id, authorized_input_hash, permission_ceiling }),
                );
                void submitDecision(pendingDecision.action, pendingDecision.grantPolicy, {
                  confirmedRelatedHolds,
                });
              })}
            >{tt('mailGateAncestorConfirmBtn')}</Button>
          </div>
        </div>
      )}
    </>
  );

  if (isDecided) return <div className={cardClassName} data-execution-hold-id={hold.id} data-devtools-hold-id={hold.id}>{cardInner}</div>;
  return <Layer><Tile className={cardClassName} data-execution-hold-id={hold.id} data-devtools-hold-id={hold.id}>{cardInner}</Tile></Layer>;
}
