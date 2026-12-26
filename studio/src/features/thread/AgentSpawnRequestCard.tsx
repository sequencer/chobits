import { memo, useEffect, useId, useMemo, useState, type KeyboardEvent, type MouseEvent } from 'react';
import {
  Button, InlineNotification, Layer, Select, SelectItem, TextInput, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { ChevronDown, ChevronRight, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { getMatchingWorkerAccountSlots, isSlotSelectableForSpawn } from '../modals/SpawnAgentFields';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from '../modals/newThreadIsland';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { extractMentions } from '../../api/wakePlan';
import { formatVisibleAddress, formatVisibleName } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { AgentPermission, AgentSpawnRequest, DecideSpawnRequestInput, Thread } from '../../types/models';
import './thread.scss';
import '../../styles/carbon-form-controls.scss';

export interface AgentSpawnRequestCardProps {
  request: AgentSpawnRequest;
  canDecide: boolean;
  variant?: 'dashboard' | 'thread';
  thread?: Thread;
}

const STATUS_META = {
  pending: { kind: 'pending', key: 'spawnReqStatusPending' },
  provisioning: { kind: 'in-progress', key: 'spawnStatusProvisioning' },
  approved: { kind: 'succeeded', key: 'spawnReqStatusApproved' },
  rejected: { kind: 'failed', key: 'spawnReqStatusRejected' },
  cancelled: { kind: 'unknown', key: 'spawnReqStatusCancelled' },
  failed: { kind: 'failed', key: 'spawnStatusFailed' },
} as const;

const SANDBOX_MODES: readonly [AgentPermission, keyof (typeof SHELL_MESSAGES)['en']][] = [
  ['read-only', 'spawnAgentPermissionReadOnly'],
  ['workspace-write', 'spawnAgentPermissionWorkspaceWrite'],
  ['full-access', 'spawnAgentPermissionFullAccess'],
];

const stop = (fn?: () => void) => (e: MouseEvent) => { e.stopPropagation(); fn?.(); };

export const AgentSpawnRequestCard = memo(function AgentSpawnRequestCard({
  request, canDecide, variant = 'thread', thread,
}: AgentSpawnRequestCardProps) {
  const uid = useId();
  const actions = useStudioActions();
  const { tc } = useI18n();
  const ts = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
  const { allowedToDecide, workerResources, workerAccounts, identities } = useStudioSelector(
    (s) => ({
      allowedToDecide: canDecide && s.canDecideSpawnRequest(request),
      workerResources: s.workerResources,
      workerAccounts: s.workerAccounts,
      identities: s.identities,
    }),
    shallowEqual,
  );

  const matchingWorkers = useMemo(() => {
    const reqH = request.harness.toLowerCase();
    const byHarness = workerResources.filter((w) => w.harness.toLowerCase() === reqH);
    return byHarness.length > 0 ? byHarness : workerResources;
  }, [request.harness, workerResources]);

  const defaultWorkerAddr = useMemo(() => {
    if (request.workerAddress && matchingWorkers.some((w) => w.address === request.workerAddress)) {
      return request.workerAddress;
    }
    return matchingWorkers[0]?.address ?? request.workerAddress ?? '';
  }, [matchingWorkers, request.workerAddress]);

  const [expanded, setExpanded] = useState(false);
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const [confirmReject, setConfirmReject] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const [workerAddress, setWorkerAddress] = useState(defaultWorkerAddr);
  const [accountSlotId, setAccountSlotId] = useState('');
  const [name, setName] = useState(request.requestedName ?? '');
  const [model, setModel] = useState(request.model ?? '');
  const [reasoningEffort, setReasoningEffort] = useState(request.reasoningEffort ?? '');
  const [sandboxMode, setSandboxMode] = useState(request.sandboxMode ?? '');
  const [note, setNote] = useState('');

  useEffect(() => {
    setWorkerAddress(defaultWorkerAddr);
    setAccountSlotId('');
    setName(request.requestedName ?? '');
    setModel(request.model ?? '');
    setReasoningEffort(request.reasoningEffort ?? '');
    setSandboxMode(request.sandboxMode ?? '');
    setNote('');
    setCustomizeOpen(false);
    setConfirmReject(false);
    setSubmitting(false);
    setErrorMessage(null);
  }, [request.id, request.status, defaultWorkerAddr, request.requestedName, request.model, request.reasoningEffort, request.sandboxMode]);

  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;
  const isWorkerOffline = selectedWorker?.status === 'offline';
  const isModelsLoading = Boolean(selectedWorker?.modelsLoading);
  const approvalBlockedReason = isWorkerOffline
    ? tt('spawnWorkerOfflineHint')
    : isModelsLoading
      ? tt('spawnModelsLoadingHint')
      : null;

  const allowedSandboxModes = useMemo(() => {
    const allowed = selectedWorker?.allowedPermissions;
    if (!allowed || allowed.length === 0) return SANDBOX_MODES;
    const filtered = SANDBOX_MODES.filter(([perm]) => allowed.includes(perm));
    return filtered.length > 0 ? filtered : SANDBOX_MODES;
  }, [selectedWorker?.allowedPermissions]);

  const promptMentions = useMemo(() => {
    if (!request.initialPrompt?.trim()) return [];
    const matched = extractMentions(request.initialPrompt, identities);
    if (matched.length > 0) return matched;
    const rawMatches = request.initialPrompt.match(/(?<![A-Za-z0-9._~-])@[A-Za-z0-9._-]+(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?)?/g) ?? [];
    return Array.from(new Set(rawMatches.map((m) => m.slice(1))));
  }, [identities, request.initialPrompt]);

  const targetSiteDisplay = request.targetSite || selectedWorker?.site || (request.workerAddress?.includes('@') ? request.workerAddress.split('@')[1] : request.siteId);
  const matchingSlots = useMemo(
    () => getMatchingWorkerAccountSlots(workerAccounts, workerAddress, workerResources),
    [workerAccounts, workerAddress, workerResources],
  );
  const readySlotCount = useMemo(
    () => matchingSlots.filter(isSlotSelectableForSpawn).length,
    [matchingSlots],
  );
  const supportedModels = useMemo(
    () => getSupportedModelsForHarness(selectedWorker?.harness ?? request.harness, selectedWorker?.defaultModel ?? request.model ?? undefined, [], selectedWorker?.models),
    [request.harness, request.model, selectedWorker],
  );
  const resolvedModel = model || selectedWorker?.defaultModel || supportedModels[0]?.id || '';
  const effortOptions = useMemo(
    () => getThinkingEffortsForModel(selectedWorker?.harness ?? request.harness, resolvedModel, selectedWorker?.models),
    [request.harness, resolvedModel, selectedWorker],
  );

  const submitDecision = async (action: 'approve' | 'reject') => {
    setSubmitting(true);
    setErrorMessage(null);
    const payload: DecideSpawnRequestInput = action === 'reject'
      ? { action: 'reject', note: note.trim() || undefined }
      : {
          action: 'approve',
          workerAddress: workerAddress || undefined,
          accountSlotId: accountSlotId || undefined,
          name: name.trim() || undefined,
          model: model.trim() || undefined,
          reasoningEffort: reasoningEffort || undefined,
          sandboxMode: (sandboxMode as AgentPermission) || undefined,
          note: note.trim() || undefined,
        };
    try {
      const res = await actions.decideSpawnRequest(request.id, payload);
      if (!res.ok) setErrorMessage(res.error ?? 'Failed to decide spawn request');
      else {
        setCustomizeOpen(false);
        setConfirmReject(false);
      }
    } finally {
      setSubmitting(false);
    }
  };

  const isDashboard = variant === 'dashboard' && Boolean(thread);
  const isDecided = request.status !== 'pending';
  const isCollapsed = isDecided && !expanded;
  const statusMeta = STATUS_META[request.status] ?? STATUS_META.pending;
  const statusLabel = tt(statusMeta.key);
  const decidedByShort = request.decidedBy ? formatVisibleName(request.decidedBy) : null;
  const decidedAtLabel = request.decidedAt ? formatLocalDateTime(request.decidedAt) : null;
  const createdAtLabel = formatLocalDateTime(request.createdAt);
  const auditTitle = request.decidedBy && decidedAtLabel
    ? `${statusLabel} · ${formatVisibleAddress(request.decidedBy)} · ${decidedAtLabel}`
    : statusLabel;

  const configSummary = [
    request.requestedName ? `@${request.requestedName}` : null,
    request.harness,
    request.model || null,
    request.reasoningEffort || null,
    request.sandboxMode || null,
  ].filter(Boolean).join(' · ');

  const handleMainClick = () => {
    if (isDashboard && request.triggeredBySeq != null) actions.openThread(request.threadId, request.triggeredBySeq);
    else if (isDashboard) actions.openThread(request.threadId);
    else if (isDecided) setExpanded((prev) => !prev);
  };
  const handleMainKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if ((isDashboard || isDecided) && (e.key === 'Enter' || e.key === ' ')) {
      e.preventDefault();
      handleMainClick();
    }
  };

  const mainContent = (
    <>
      <div className="cb-hold-title-line">
        <IconIndicator compact={isDecided} kind={statusMeta.kind} label={statusLabel} />
        <IdentityBadge address={request.requesterAddress} />
        <span className="cb-hold-verb">{tt('spawnReqBannerTitle')}</span>
        <Tag type="purple" size="sm">{configSummary || request.harness}</Tag>
        <Tag type="cool-gray" size="sm">{`${tt('spawnTargetSiteLabel')}: ${targetSiteDisplay}`}</Tag>
        {request.workerAddress && <Tag type="gray" size="sm">{request.workerAddress}</Tag>}
        {request.spawnedAgentAddress && <IdentityBadge address={request.spawnedAgentAddress} />}
      </div>
      {!isCollapsed && (
        <>
          {request.reason && <div className="cb-hold-summary">{request.reason}</div>}
          {request.initialPrompt && (
            <div className="cb-spawn-req-prompt">
              <span className="cb-spawn-req-label">{tt('spawnReqInitialPromptLabel')}:</span>{' '}
              <span>{request.initialPrompt}</span>
            </div>
          )}
          {request.status === 'pending' && promptMentions.length > 0 && (
            <InlineNotification
              kind="warning"
              lowContrast
              hideCloseButton
              title={tt('spawnMentionsWarningTitle')}
              subtitle={promptMentions.map((m) => `@${formatVisibleAddress(m)}`).join(', ')}
            />
          )}
          {request.status === 'pending' && approvalBlockedReason && (
            <InlineNotification
              kind="warning"
              lowContrast
              hideCloseButton
              title={approvalBlockedReason}
            />
          )}
          {request.decisionNote && (
            <div className="cb-spawn-req-note">
              <span className="cb-spawn-req-label">{tt('spawnReqNoteLabel')}:</span>{' '}
              <span>{request.decisionNote}</span>
            </div>
          )}
          <div className="cb-hold-meta">
            <time className="cb-hold-time mono">{createdAtLabel}</time>
            {request.triggeredBySeq != null && <span className="mono">{tt('spawnReqTriggerLabel', { seq: request.triggeredBySeq })}</span>}
            {request.initialPostSeq != null && (
              <Button
                kind="ghost"
                size="sm"
                onClick={stop(() => actions.openThread(request.threadId, request.initialPostSeq!))}
              >
                {tt('spawnInitialPostLink', { seq: request.initialPostSeq })}
              </Button>
            )}
            {isDashboard && thread && <Tag type="cool-gray" size="sm">#{thread.iid} {thread.title}</Tag>}
          </div>
        </>
      )}
    </>
  );

  const cardClassName = `cb-hold-card cb-spawn-req-card status-${request.status}${isDecided ? ' is-decided' : ''}${variant === 'thread' ? ' in-thread' : ''}${isCollapsed ? ' is-collapsed' : ''}`;
  const cardInner = (
    <>
      <div className="cb-hold-top">
        {isDashboard || isDecided ? (
          <div
            className="cb-hold-main is-clickable"
            role="button"
            tabIndex={0}
            aria-expanded={!isDashboard && isDecided ? expanded : undefined}
            title={auditTitle}
            onClick={handleMainClick}
            onKeyDown={handleMainKeyDown}
          >
            {mainContent}
          </div>
        ) : (
          <div className="cb-hold-main">{mainContent}</div>
        )}

        <div className="cb-hold-actions-col">
          {request.status === 'pending' ? (
            allowedToDecide ? (
              !confirmReject && (
                <div className="cb-hold-btn-row">
                  <Button
                    kind="ghost"
                    size="sm"
                    renderIcon={SettingsAdjust}
                    aria-expanded={customizeOpen}
                    disabled={submitting}
                    onClick={stop(() => setCustomizeOpen((v) => !v))}
                  >
                    {tt('spawnReqCustomizeBtn')}
                  </Button>
                  <Button kind="danger--tertiary" size="sm" disabled={submitting} onClick={stop(() => setConfirmReject(true))}>
                    {tt('spawnReqRejectBtn')}
                  </Button>
                  <Button kind="primary" size="sm" disabled={submitting || Boolean(approvalBlockedReason)} onClick={stop(() => void submitDecision('approve'))}>
                    {tt('spawnReqApproveBtn')}
                  </Button>
                </div>
              )
            ) : (
              <span className="cb-hold-readonly">{tc('permRead')}</span>
            )
          ) : (
            <button type="button" className="cb-hold-audit-toggle" aria-expanded={expanded} title={auditTitle} onClick={() => setExpanded((prev) => !prev)}>
              {decidedByShort && decidedAtLabel && <span>{`${decidedByShort} · ${decidedAtLabel}`}</span>}
              {isCollapsed ? <ChevronRight size={12} aria-hidden="true" /> : <ChevronDown size={12} aria-hidden="true" />}
            </button>
          )}
        </div>
      </div>

      {errorMessage && <InlineNotification kind="error" lowContrast hideCloseButton title={errorMessage} />}

      {request.status === 'pending' && allowedToDecide && confirmReject && (
        <div className="cb-hold-confirm-bar" role="group" aria-label={tt('spawnReqConfirmRejectPrompt')} onClick={stop()}>
          <span className="cb-hold-confirm-text">{tt('spawnReqConfirmRejectPrompt')}</span>
          <div className="cb-spawn-req-note-inline">
            <TextInput
              id={`${uid}-reject-note`}
              size="sm"
              labelText={tt('spawnReqNoteLabel')}
              hideLabel
              placeholder={tt('spawnReqNotePlaceholder')}
              value={note}
              onChange={(e) => setNote(e.target.value)}
            />
          </div>
          <div className="cb-hold-btn-row">
            <Button kind="ghost" size="sm" disabled={submitting} onClick={stop(() => setConfirmReject(false))}>{ts('inboxGateCancelBtn')}</Button>
            <Button kind="danger" size="sm" disabled={submitting} onClick={stop(() => void submitDecision('reject'))}>{ts('inboxGateConfirmRejectBtn')}</Button>
          </div>
        </div>
      )}

      {request.status === 'pending' && allowedToDecide && customizeOpen && !confirmReject && (
        <Layer>
          <div className="cb-spawn-req-customize" onClick={stop()}>
            <div className="cb-spawn-req-grid">
              {matchingWorkers.length > 0 && (
                <Select
                  id={`${uid}-worker`}
                  size="sm"
                  labelText={tt('spawnReqWorkerLabel')}
                  value={workerAddress}
                  onChange={(e) => {
                    const nextAddr = e.target.value;
                    const nextW = workerResources.find((w) => w.address === nextAddr);
                    setWorkerAddress(nextAddr);
                    setAccountSlotId('');
                    if (nextW?.defaultModel && !model) setModel(nextW.defaultModel);
                  }}
                >
                  {matchingWorkers.map((w) => (
                    <SelectItem key={w.address} value={w.address} text={`${w.name} (${w.harness}@${w.site})`} />
                  ))}
                </Select>
              )}

              {matchingSlots.length > 0 && (
                <Select
                  id={`${uid}-slot`}
                  size="sm"
                  labelText={tt('spawnReqAccountSlotLabel')}
                  value={accountSlotId}
                  onChange={(e) => setAccountSlotId(e.target.value)}
                >
                  <SelectItem value="" text={ts('spawnAgentAccountSlotAuto', { count: readySlotCount })} />
                  {matchingSlots.map((slot) => (
                    <SelectItem
                      key={slot.id}
                      value={slot.id}
                      disabled={!isSlotSelectableForSpawn(slot)}
                      text={`${slot.label} (${Math.round(slot.remainingPct)}%)`}
                    />
                  ))}
                </Select>
              )}

              <TextInput
                id={`${uid}-name`}
                size="sm"
                labelText={tt('spawnReqNameLabel')}
                placeholder={tt('spawnReqAutoNamePlaceholder')}
                value={name}
                onChange={(e) => setName(e.target.value)}
              />

              <Select
                id={`${uid}-model`}
                size="sm"
                labelText={tt('spawnReqModelLabel')}
                value={model}
                onChange={(e) => {
                  setModel(e.target.value);
                  setReasoningEffort('');
                }}
              >
                <SelectItem value="" text={tt('spawnReqDefaultModelOption')} />
                {supportedModels.map((m) => (
                  <SelectItem key={m.id} value={m.id} text={m.displayName || m.id} />
                ))}
              </Select>

              <Select
                id={`${uid}-effort`}
                size="sm"
                labelText={tt('spawnReqEffortLabel')}
                value={reasoningEffort}
                onChange={(e) => setReasoningEffort(e.target.value)}
              >
                <SelectItem value="" text={tt('spawnReqDefaultEffortOption')} />
                {effortOptions.map((opt) => (
                  <SelectItem key={opt.value} value={opt.value} text={opt.value} />
                ))}
              </Select>

              <Select
                id={`${uid}-perm`}
                size="sm"
                labelText={tt('spawnReqPermissionLabel')}
                value={sandboxMode}
                onChange={(e) => setSandboxMode(e.target.value)}
              >
                <SelectItem value="" text={tt('spawnReqDefaultPermOption')} />
                {allowedSandboxModes.map(([val, key]) => (
                  <SelectItem key={val} value={val} text={ts(key)} />
                ))}
              </Select>
            </div>

            <TextInput
              id={`${uid}-note`}
              size="sm"
              labelText={tt('spawnReqNoteLabel')}
              placeholder={tt('spawnReqNotePlaceholder')}
              value={note}
              onChange={(e) => setNote(e.target.value)}
            />
          </div>
        </Layer>
      )}
    </>
  );

  if (isDecided) return <div className={cardClassName} data-spawn-request-id={request.id}>{cardInner}</div>;
  return <Layer><Tile className={cardClassName} data-spawn-request-id={request.id}>{cardInner}</Tile></Layer>;
});
