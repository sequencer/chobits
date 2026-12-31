import { accountQuota } from '../../lib/accountQuota';
import { parseIdentityAddress } from '../../lib/identity';
import { memo, useId, useMemo } from 'react';
import { InlineLoading, InlineNotification, TextInput } from '@carbon/react';
import { DropdownField, SuggestionField } from '../../components/DropdownField';
import { shallowEqual, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { IDENTITY_MESSAGES } from '../../i18n/identityMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { AgentPermission, WorkerAccountSlot, WorkerResource } from '../../types/models';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from './newThreadIsland';
import '../../styles/carbon-form-controls.scss';

const SANDBOX_MODES: readonly [AgentPermission, keyof (typeof SHELL_MESSAGES)['en']][] = [
  ['read-only', 'spawnAgentPermissionReadOnly'],
  ['workspace-write', 'spawnAgentPermissionWorkspaceWrite'],
  ['full-access', 'spawnAgentPermissionFullAccess'],
];

export function getMatchingWorkerAccountSlots(
  workerAccounts: readonly WorkerAccountSlot[],
  workerAddress: string,
  workerResources: readonly WorkerResource[],
): WorkerAccountSlot[] {
  if (!workerAddress) return [];
  const selected = workerResources.find((w) => w.address === workerAddress) ?? null;
  return workerAccounts.filter(
    (s) =>
      s.workerAddress === workerAddress ||
      (selected !== null && s.originSite === selected.site && s.harness === selected.harness),
  );
}

export function isSlotSelectableForSpawn(slot: WorkerAccountSlot): boolean {
  return slot.health === 'ready' && slot.remainingPct != null && slot.remainingPct > 0 && slot.viewerAccess === 'allow';
}

function hasModelQuota(slot: WorkerAccountSlot, model?: string | null) {
  return !model || !slot.availableModels || slot.availableModels.includes(model);
}

export interface SpawnAgentFieldsProps {
  workerAddress: string;
  onWorkerAddressChange: (addr: string) => void;
  workerReadOnly?: boolean;
  accountSlotId?: string;
  onAccountSlotIdChange?: (slotId: string) => void;
  name: string;
  nameReadOnly?: boolean;
  onNameChange: (name: string) => void;
  model: string;
  onModelChange: (model: string) => void;
  reasoningEffort: string;
  onReasoningEffortChange: (effort: string) => void;
  sandboxMode?: string;
  onSandboxModeChange?: (mode: string) => void;
  error?: string | null;
}

export const SpawnAgentFields = memo(function SpawnAgentFields({
  workerAddress,
  onWorkerAddressChange,
  workerReadOnly = false,
  accountSlotId = '',
  onAccountSlotIdChange,
  name,
  nameReadOnly,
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
  const ti = useSliceT(IDENTITY_MESSAGES);
  const { workerResources, workerAccounts } = useStudioSelector(
    (s) => ({ workerResources: s.workerResources, workerAccounts: s.workerAccounts }),
    shallowEqual,
  );
  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;
  const matchingSlots = useMemo(
    () => getMatchingWorkerAccountSlots(workerAccounts, workerAddress, workerResources),
    [workerAccounts, workerAddress, workerResources],
  );
  const requestedModel = model.trim() || selectedWorker?.defaultModel;
  const readyAllowedCount = useMemo(
    () => matchingSlots.filter((slot) => isSlotSelectableForSpawn(slot) && hasModelQuota(slot, requestedModel)).length,
    [matchingSlots, requestedModel],
  );
  const supportedModels = useMemo(
    () => getSupportedModelsForHarness(selectedWorker?.harness ?? 'codex', selectedWorker?.defaultModel, [], selectedWorker?.models),
    [selectedWorker],
  );
  const effortOptions = useMemo(
    () =>
      getThinkingEffortsForModel(
        selectedWorker?.harness ?? 'codex',
        model.trim() || selectedWorker?.defaultModel || supportedModels[0]?.id || '',
        selectedWorker?.models,
      ),
    [model, selectedWorker, supportedModels],
  );

  if (!workerReadOnly && workerResources.length === 0) {
    return <InlineNotification kind="warning" lowContrast hideCloseButton title={t('spawnAgentNoWorkers')} />;
  }

  return (
    <div className="cb-spawn-fields">
      <DropdownField
        id={`${uid}-worker`}
        label={t('spawnAgentWorkerLabel')}
        size="sm"
        value={workerAddress}
        disabled={workerReadOnly}
        onChange={(address) => {
          onWorkerAddressChange(address);
          onAccountSlotIdChange?.('');
          const nextW = workerResources.find((w) => w.address === address);
          onModelChange(nextW?.defaultModel ?? '');
          onReasoningEffortChange('');
          onSandboxModeChange?.('');
        }}
        options={workerReadOnly && !selectedWorker
          ? [[workerAddress, workerAddress]]
          : workerResources.filter((w) => workerReadOnly || w.isLocal !== false).map((w) => [
            w.address, `${w.name || w.harness} (${w.address})${w.defaultModel ? ` · ${w.defaultModel}` : ''}`,
            !workerReadOnly && (w.status !== 'online' && w.status !== 'idle' || Boolean(w.modelsLoading)),
          ])}
      />

      {onAccountSlotIdChange && matchingSlots.length > 0 && (
        <DropdownField
          id={`${uid}-account-slot`}
          label={t('spawnAgentAccountSlotLabel')}
          size="sm"
          data-testid="agent-account-slot-select"
          value={accountSlotId}
          onChange={onAccountSlotIdChange}
          options={[
            ['', t('spawnAgentAccountSlotAuto', { count: readyAllowedCount })],
            ...matchingSlots.map((slot): [string, string, boolean] => {
              const selectable = isSlotSelectableForSpawn(slot) && hasModelQuota(slot, requestedModel);
              const reason = selectable
                ? null
                : slot.health === 'logged_out'
                  ? t('spawnAgentSlotReasonLoggedOut')
                  : slot.health === 'loading'
                    ? t('spawnAgentSlotReasonLoading')
                    : slot.health === 'unavailable'
                      ? t('spawnAgentSlotReasonUnavailable')
                      : slot.health === 'auth_expired'
                        ? t('spawnAgentSlotReasonAuthExpired')
                        : slot.health === 'exhausted' || !slot.remainingPct || !hasModelQuota(slot, requestedModel)
                          ? t('spawnAgentSlotReasonExhausted')
                          : slot.viewerAccess === 'borrowable'
                            ? t('spawnAgentSlotReasonBorrow')
                            : slot.viewerAccess === 'denied'
                              ? t('spawnAgentSlotReasonOwnerOnly')
                              : null;
              const owner = parseIdentityAddress(slot.ownerAddress).name || slot.ownerAddress;
              const quota = accountQuota(slot);
              const base = !quota
                ? t('spawnAgentUnknownQuotaOption', { label: slot.label, owner })
                : quota.summary
                  ? t('spawnAgentGroupedQuotaOption', { label: slot.label, groups: quota.summary, owner })
                  : t('spawnAgentAccountSlotOption', { label: slot.label, owner, pct: quota.pct });
              return [slot.id, reason ? `${base} ${reason}` : base, !selectable];
            }),
          ]}
        />
      )}

      <TextInput
        id={`${uid}-name`}
        size="sm"
        labelText={`${t('spawnAgentNameLabel')} ${t('optionalTag')}`}
        value={name}
        readOnly={nameReadOnly}
        onChange={(e) => onNameChange(e.target.value)}
        placeholder={t('spawnAgentNamePlaceholder')}
        helperText={t('spawnAgentNameHint')}
      />

      <div className="cb-spawn-two-col">
        <SuggestionField
          id={`${uid}-model`}
          size="sm"
          label={t('spawnAgentModelLabel')}
          value={model}
          disabled={supportedModels.length === 0}
          onChange={(value) => {
            onModelChange(value);
            onReasoningEffortChange('');
            const slot = matchingSlots.find((s) => s.id === accountSlotId);
            if (slot && !hasModelQuota(slot, value)) onAccountSlotIdChange?.('');
          }}
          placeholder={supportedModels[0]?.id ?? t('spawnAgentModelPlaceholder')}
          options={supportedModels.map((opt) => [opt.id, opt.displayName ?? opt.id])}
        />
        {effortOptions.length > 0 && (
          <DropdownField
            id={`${uid}-effort`}
            size="sm"
            label={t('spawnAgentEffortLabel')}
            value={reasoningEffort}
            onChange={onReasoningEffortChange}
            options={[
              ['', t('spawnAgentEffortDefault')],
              ...effortOptions.map((opt): [string, string] => [opt.value, opt.value]),
              ...(reasoningEffort && !effortOptions.some((o) => o.value === reasoningEffort)
                ? [[reasoningEffort, reasoningEffort] as [string, string]] : []),
            ]}
          />
        )}
      </div>
      {supportedModels.length === 0 && (
        selectedWorker?.modelsLoading || matchingSlots.some((s) => s.health === 'loading') ? (
          <InlineLoading description={ti('workerModelsLoadingHint')} />
        ) : (
          <InlineNotification
            kind="error"
            lowContrast
            hideCloseButton
            title={ti('workerNoModelsError')}
          />
        )
      )}

      <DropdownField
        id={`${uid}-permission`}
        size="sm"
        label={t('spawnAgentPermissionLabel')}
        data-testid="agent-permission-select"
        value={sandboxMode}
        disabled={!selectedWorker}
        onChange={(value) => onSandboxModeChange?.(value)}
        options={[
          ['', t('spawnAgentPermissionDefault')],
          ...SANDBOX_MODES.filter(([val]) => selectedWorker?.allowedPermissions?.includes(val) ?? false).map(([val, key]): [string, string] => [val, t(key)]),
          ...(sandboxMode && !SANDBOX_MODES.some(([val]) => val === sandboxMode)
            ? [[sandboxMode, sandboxMode] as [string, string]] : []),
        ]}
      />

      {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
    </div>
  );
});
