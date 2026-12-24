import { memo, useId, useMemo } from 'react';
import { InlineLoading, InlineNotification, Select, SelectItem, TextInput } from '@carbon/react';
import { shallowEqual, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { AgentHarnessFields } from '../../components/AgentHarnessFields';
import { useSliceT } from '../../i18n';
import { IDENTITY_MESSAGES } from '../../i18n/identityMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { configFor } from '../../lib/agentHarness';
import type { AgentHarnessConfig, WorkerAccountSlot, WorkerResource } from '../../types/models';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from './newThreadIsland';
import '../../styles/carbon-form-controls.scss';

const SANDBOX_MODES: readonly [string, keyof (typeof SHELL_MESSAGES)['en']][] = [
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
  /** Pass `onHarnessConfigChange` to render the full per-agent harness form. */
  harnessConfig?: AgentHarnessConfig;
  onHarnessConfigChange?: (value: AgentHarnessConfig | undefined) => void;
  error?: string | null;
}

export const SpawnAgentFields = memo(function SpawnAgentFields({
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
  harnessConfig,
  onHarnessConfigChange,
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
  const readyAllowedCount = useMemo(
    () => matchingSlots.filter(isSlotSelectableForSpawn).length,
    [matchingSlots],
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

  if (workerResources.length === 0) {
    return <InlineNotification kind="warning" lowContrast hideCloseButton title={t('spawnAgentNoWorkers')} />;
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
          onWorkerAddressChange(e.target.value);
          onAccountSlotIdChange?.('');
          const nextW = workerResources.find((w) => w.address === e.target.value);
          if (nextW?.defaultModel) onModelChange(nextW.defaultModel);
          onHarnessConfigChange?.(configFor(nextW));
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

      {onAccountSlotIdChange && matchingSlots.length > 0 && (
        <Select
          id={`${uid}-account-slot`}
          labelText={t('spawnAgentAccountSlotLabel')}
          size="sm"
          data-testid="agent-account-slot-select"
          value={accountSlotId}
          onChange={(e) => onAccountSlotIdChange(e.target.value)}
        >
          <SelectItem value="" text={t('spawnAgentAccountSlotAuto', { count: readyAllowedCount })} />
          {matchingSlots.map((slot) => {
            const selectable = isSlotSelectableForSpawn(slot);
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
                      : slot.health === 'exhausted' || slot.remainingPct <= 0
                        ? t('spawnAgentSlotReasonExhausted')
                        : slot.viewerAccess === 'borrowable'
                          ? t('spawnAgentSlotReasonBorrow')
                          : slot.viewerAccess === 'denied'
                            ? t('spawnAgentSlotReasonOwnerOnly')
                            : null;
            const base = t('spawnAgentAccountSlotOption', {
              label: slot.label,
              pct: Math.max(0, Math.min(100, Math.round(slot.remainingPct))),
              owner: parseIdentityAddress(slot.ownerAddress).name || slot.ownerAddress,
            });
            return <SelectItem key={slot.id} value={slot.id} disabled={!selectable} text={reason ? `${base} ${reason}` : base} />;
          })}
        </Select>
      )}

      <TextInput
        id={`${uid}-name`}
        size="sm"
        labelText={`${t('spawnAgentNameLabel')} ${t('optionalTag')}`}
        value={name}
        onChange={(e) => onNameChange(e.target.value)}
        placeholder={t('spawnAgentNamePlaceholder')}
        helperText={t('spawnAgentNameHint')}
      />

      {onHarnessConfigChange ? (
        <AgentHarnessFields
          worker={selectedWorker} model={model} onModelChange={onModelChange}
          reasoningEffort={reasoningEffort} onReasoningEffortChange={onReasoningEffortChange}
          sandboxMode={sandboxMode} onSandboxModeChange={onSandboxModeChange}
          harnessConfig={harnessConfig} onHarnessConfigChange={onHarnessConfigChange}
        />
      ) : (
        <>
          <div className="cb-spawn-two-col">
            <div>
              <TextInput
                id={`${uid}-model`}
                list={`${uid}-model-list`}
                size="sm"
                labelText={t('spawnAgentModelLabel')}
                value={model}
                disabled={supportedModels.length === 0}
                onChange={(e) => onModelChange(e.target.value)}
                placeholder={supportedModels[0]?.id ?? t('spawnAgentModelPlaceholder')}
              />
              <datalist id={`${uid}-model-list`}>
                {supportedModels.map((opt) => (
                  <option key={opt.id} value={opt.id} label={opt.displayName ?? opt.id} />
                ))}
              </datalist>
            </div>
            {effortOptions.length > 0 && (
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
                {reasoningEffort && !effortOptions.some((o) => o.value === reasoningEffort) && (
                  <SelectItem value={reasoningEffort} text={reasoningEffort} />
                )}
              </Select>
            )}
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
            {SANDBOX_MODES.map(([val, key]) => (
              <SelectItem key={val} value={val} text={t(key)} />
            ))}
            {sandboxMode && !SANDBOX_MODES.some(([val]) => val === sandboxMode) && (
              <SelectItem value={sandboxMode} text={sandboxMode} />
            )}
          </Select>
        </>
      )}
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

      {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
    </div>
  );
});
