import { useEffect, useId, useMemo, useState } from 'react';
import {
  InlineNotification,
  Select,
  SelectItem,
  TextInput,
} from '@carbon/react';
import { TearsheetNarrow } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { SpawnAgentInput, WorkerAccountSlot, WorkerResource } from '../../types/models';
import {
  getSupportedModelsForHarness,
  getThinkingEffortsForModel,
} from './newThreadIsland';
import './modals.scss';

export function getMatchingWorkerAccountSlots(
  workerAccounts: readonly WorkerAccountSlot[],
  workerAddress: string,
  workerResources: readonly WorkerResource[],
): WorkerAccountSlot[] {
  if (!workerAddress) return [];
  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;
  return workerAccounts.filter(
    (slot) =>
      slot.workerAddress === workerAddress ||
      (selectedWorker !== null &&
        slot.originSite === selectedWorker.site &&
        slot.harness === selectedWorker.harness),
  );
}

export function isSlotSelectableForSpawn(slot: WorkerAccountSlot): boolean {
  return slot.health === 'ready' && slot.remainingPct > 0 && slot.viewerAccess === 'allow';
}

export interface SpawnAgentFieldsProps {
  workerAddress: string;
  onWorkerAddressChange: (addr: string) => void;
  workerReadOnly?: boolean;
  accountSlotId?: string;
  onAccountSlotIdChange?: (slotId: string) => void;
  name: string;
  onNameChange: (name: string) => void;
  model: string;
  onModelChange: (model: string) => void;
  reasoningEffort: string;
  onReasoningEffortChange: (effort: string) => void;
  sandboxMode?: string;
  onSandboxModeChange?: (mode: string) => void;
  error?: string | null;
}

export function SpawnAgentFields({
  workerAddress,
  onWorkerAddressChange,
  workerReadOnly = false,
  accountSlotId = '',
  onAccountSlotIdChange,
  name,
  onNameChange,
  model,
  onModelChange,
  reasoningEffort,
  onReasoningEffortChange,
  sandboxMode = '',
  onSandboxModeChange,
  error,
}: SpawnAgentFieldsProps) {
  const uid = useId();
  const t = useSliceT(SHELL_MESSAGES);
  const { workerResources, workerAccounts } = useStudio();
  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;

  const matchingSlots = useMemo(
    () => getMatchingWorkerAccountSlots(workerAccounts, workerAddress, workerResources),
    [workerAccounts, workerAddress, workerResources],
  );
  const readyAllowedCount = useMemo(
    () => matchingSlots.filter(isSlotSelectableForSpawn).length,
    [matchingSlots],
  );
  const supportedModels = useMemo(
    () =>
      getSupportedModelsForHarness(
        selectedWorker?.harness ?? 'codex',
        selectedWorker?.defaultModel,
        [],
        selectedWorker?.models,
      ),
    [selectedWorker],
  );
  const effectiveModelForEffort =
    model.trim() || selectedWorker?.defaultModel || supportedModels[0]?.id || '';
  const effortOptions = useMemo(
    () =>
      getThinkingEffortsForModel(
        selectedWorker?.harness ?? 'codex',
        effectiveModelForEffort,
        selectedWorker?.models,
      ),
    [effectiveModelForEffort, selectedWorker],
  );

  const getSlotDisabledReason = (slot: WorkerAccountSlot): string | null => {
    if (slot.health === 'logged_out') return t('spawnAgentSlotReasonLoggedOut');
    if (slot.health === 'auth_expired') return t('spawnAgentSlotReasonAuthExpired');
    if (slot.health === 'exhausted' || slot.remainingPct <= 0) {
      return t('spawnAgentSlotReasonExhausted');
    }
    if (slot.viewerAccess === 'borrowable') return t('spawnAgentSlotReasonBorrow');
    if (slot.viewerAccess === 'denied') return t('spawnAgentSlotReasonOwnerOnly');
    return null;
  };

  if (workerResources.length === 0) {
    return (
      <InlineNotification
        kind="warning"
        lowContrast
        hideCloseButton
        title={t('spawnAgentNoWorkers')}
      />
    );
  }

  return (
    <div className="cb-spawn-fields">
      <Select
        id={`${uid}-worker`}
        labelText={t('spawnAgentWorkerLabel')}
        size="sm"
        value={workerAddress}
        disabled={workerReadOnly}
        onChange={(e) => {
          const nextAddr = e.target.value;
          onWorkerAddressChange(nextAddr);
          onAccountSlotIdChange?.('');
          const nextWorker = workerResources.find((w) => w.address === nextAddr);
          if (nextWorker?.defaultModel) {
            onModelChange(nextWorker.defaultModel);
          }
        }}
      >
        {workerResources.map((w) => (
          <SelectItem
            key={w.address}
            value={w.address}
            text={`${w.name} (${w.harness}@${w.site})${w.defaultModel ? ` · ${w.defaultModel}` : ''}`}
          />
        ))}
      </Select>

      {onAccountSlotIdChange && matchingSlots.length > 0 ? (
        <Select
          id={`${uid}-account-slot`}
          labelText={t('spawnAgentAccountSlotLabel')}
          size="sm"
          data-testid="agent-account-slot-select"
          value={accountSlotId}
          onChange={(e) => onAccountSlotIdChange(e.target.value)}
        >
          <SelectItem
            value=""
            text={t('spawnAgentAccountSlotAuto', { count: readyAllowedCount })}
          />
          {matchingSlots.map((slot) => {
            const selectable = isSlotSelectableForSpawn(slot);
            const reason = selectable ? null : getSlotDisabledReason(slot);
            const ownerShort = parseIdentityAddress(slot.ownerAddress).name || slot.ownerAddress;
            const baseLabel = t('spawnAgentAccountSlotOption', {
              label: slot.label,
              pct: Math.max(0, Math.min(100, Math.round(slot.remainingPct))),
              owner: ownerShort,
            });
            return (
              <SelectItem
                key={slot.id}
                value={slot.id}
                disabled={!selectable}
                text={reason ? `${baseLabel} ${reason}` : baseLabel}
              />
            );
          })}
        </Select>
      ) : null}

      <TextInput
        id={`${uid}-name`}
        size="sm"
        labelText={`${t('spawnAgentNameLabel')} ${t('optionalTag')}`}
        value={name}
        onChange={(e) => onNameChange(e.target.value)}
        placeholder={t('spawnAgentNamePlaceholder')}
        helperText={t('spawnAgentNameHint')}
      />

      <div className="cb-spawn-two-col">
        <div>
          <TextInput
            id={`${uid}-model`}
            list={`${uid}-model-list`}
            size="sm"
            labelText={`${t('spawnAgentModelLabel')} ${t('optionalTag')}`}
            value={model}
            onChange={(e) => onModelChange(e.target.value)}
            placeholder={
              selectedWorker?.defaultModel ??
              supportedModels[0]?.id ??
              t('spawnAgentModelPlaceholder')
            }
          />
          <datalist id={`${uid}-model-list`}>
            {supportedModels.map((opt) => (
              <option key={opt.id} value={opt.id} label={opt.displayName ?? opt.id} />
            ))}
          </datalist>
        </div>

        <Select
          id={`${uid}-effort`}
          size="sm"
          labelText={t('spawnAgentEffortLabel')}
          value={reasoningEffort}
          onChange={(e) => onReasoningEffortChange(e.target.value)}
        >
          <SelectItem value="" text={t('spawnAgentEffortDefault')} />
          {effortOptions.map((opt) => (
            <SelectItem key={opt.value} value={opt.value} text={opt.value} />
          ))}
          {reasoningEffort &&
          !effortOptions.some((opt) => opt.value === reasoningEffort) ? (
            <SelectItem value={reasoningEffort} text={reasoningEffort} />
          ) : null}
        </Select>
      </div>

      <Select
        id={`${uid}-permission`}
        size="sm"
        labelText={t('spawnAgentPermissionLabel')}
        data-testid="agent-permission-select"
        value={sandboxMode}
        onChange={(e) => onSandboxModeChange?.(e.target.value)}
      >
        <SelectItem value="" text={t('spawnAgentPermissionDefault')} />
        <SelectItem value="read-only" text={t('spawnAgentPermissionReadOnly')} />
        <SelectItem value="workspace-write" text={t('spawnAgentPermissionWorkspaceWrite')} />
        <SelectItem value="full-access" text={t('spawnAgentPermissionFullAccess')} />
        {sandboxMode &&
        sandboxMode !== 'read-only' &&
        sandboxMode !== 'workspace-write' &&
        sandboxMode !== 'full-access' ? (
          <SelectItem value={sandboxMode} text={sandboxMode} />
        ) : null}
      </Select>

      {error ? (
        <InlineNotification kind="error" lowContrast hideCloseButton title={error} />
      ) : null}
    </div>
  );
}

export function SpawnAgentModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    identities,
    workerResources,
    spawnAgentModalOpen,
    spawnAgentOriginThreadId,
    closeSpawnAgentModal,
    spawnAgent,
  } = useStudio();

  const [workerAddress, setWorkerAddress] = useState('');
  const [accountSlotId, setAccountSlotId] = useState('');
  const [name, setName] = useState('');
  const [model, setModel] = useState('');
  const [reasoningEffort, setReasoningEffort] = useState('');
  const [sandboxMode, setSandboxMode] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!spawnAgentModalOpen) return;
    const firstWorker = workerResources[0];
    setWorkerAddress(firstWorker?.address ?? '');
    setAccountSlotId('');
    setName('');
    setModel(firstWorker?.defaultModel ?? '');
    setReasoningEffort('');
    setSandboxMode('');
    setSubmitting(false);
    setError(null);
  }, [spawnAgentModalOpen, workerResources]);

  if (!spawnAgentModalOpen) return null;

  const handleSubmit = async () => {
    if (submitting || workerResources.length === 0) return;
    const worker = workerResources.find((w) => w.address === workerAddress);
    if (!worker) {
      setError(t('spawnAgentNoWorkers'));
      return;
    }

    const cleanName = name.trim();
    if (cleanName) {
      const dup = identities.some(
        (id) =>
          id.site === worker.site &&
          parseIdentityAddress(id.address).name.toLowerCase() === cleanName.toLowerCase(),
      );
      if (dup) {
        setError(t('spawnAgentNameHint'));
        return;
      }
    }

    const payload: SpawnAgentInput = {
      workerAddress,
      accountSlotId: accountSlotId || undefined,
      name: cleanName || undefined,
      model: model.trim() || undefined,
      reasoningEffort: reasoningEffort || undefined,
      sandboxMode: sandboxMode || undefined,
      originThreadId: spawnAgentOriginThreadId ?? undefined,
    };

    setSubmitting(true);
    setError(null);
    const res = await spawnAgent(payload);
    setSubmitting(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    closeSpawnAgentModal();
  };

  return (
    <TearsheetNarrow
      open={spawnAgentModalOpen}
      onClose={closeSpawnAgentModal}
      hasCloseIcon
      closeIconDescription={tc('close')}
      title={t('spawnAgentModalTitle')}
      label={t('spawnAgentWorkerLabel')}
      actions={[
        {
          kind: 'secondary',
          label: t('spawnAgentCancelBtn'),
          onClick: closeSpawnAgentModal,
        },
        {
          kind: 'primary',
          label: t('spawnAgentSubmitBtn'),
          disabled: submitting || workerResources.length === 0,
          loading: submitting,
          onClick: () => void handleSubmit(),
        },
      ]}
    >
      <div className="cb-spawn-tearsheet-body">
        <SpawnAgentFields
          workerAddress={workerAddress}
          onWorkerAddressChange={setWorkerAddress}
          accountSlotId={accountSlotId}
          onAccountSlotIdChange={setAccountSlotId}
          name={name}
          onNameChange={setName}
          model={model}
          onModelChange={setModel}
          reasoningEffort={reasoningEffort}
          onReasoningEffortChange={setReasoningEffort}
          sandboxMode={sandboxMode}
          onSandboxModeChange={setSandboxMode}
          error={error}
        />
      </div>
    </TearsheetNarrow>
  );
}
