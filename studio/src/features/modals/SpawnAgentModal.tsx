import { memo, useEffect, useId, useMemo, useState } from 'react';
import { InlineNotification, Select, SelectItem, TextInput } from '@carbon/react';
import { TearsheetNarrow } from '@carbon/ibm-products';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { SpawnAgentInput, WorkerAccountSlot, WorkerResource } from '../../types/models';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from './newThreadIsland';
import '../../styles/carbon-tearsheet.scss';
import './modals.scss';


const SANDBOX_MODES: readonly [string, keyof (typeof SHELL_MESSAGES)['en']][] = [
  ['read-only', 'spawnAgentPermissionReadOnly'],
  ['workspace-write', 'spawnAgentPermissionWorkspaceWrite'],
  ['full-access', 'spawnAgentPermissionFullAccess'],
];

export function getMatchingWorkerAccountSlots(
  workerAccounts: readonly WorkerAccountSlot[], workerAddress: string, workerResources: readonly WorkerResource[],
): WorkerAccountSlot[] {
  if (!workerAddress) return [];
  const selected = workerResources.find((w) => w.address === workerAddress) ?? null;
  return workerAccounts.filter((s) => s.workerAddress === workerAddress || (selected !== null && s.originSite === selected.site && s.harness === selected.harness));
}

export function isSlotSelectableForSpawn(slot: WorkerAccountSlot): boolean {
  return slot.health === 'ready' && slot.remainingPct > 0 && slot.viewerAccess === 'allow';
}

export interface SpawnAgentFieldsProps {
  workerAddress: string; onWorkerAddressChange: (addr: string) => void; workerReadOnly?: boolean;
  accountSlotId?: string; onAccountSlotIdChange?: (slotId: string) => void;
  name: string; onNameChange: (name: string) => void;
  model: string; onModelChange: (model: string) => void;
  reasoningEffort: string; onReasoningEffortChange: (effort: string) => void;
  sandboxMode?: string; onSandboxModeChange?: (mode: string) => void;
  error?: string | null;
}

export const SpawnAgentFields = memo(function SpawnAgentFields({
  workerAddress, onWorkerAddressChange, workerReadOnly = false, accountSlotId = '', onAccountSlotIdChange,
  name, onNameChange, model, onModelChange, reasoningEffort, onReasoningEffortChange, sandboxMode = '', onSandboxModeChange, error,
}: SpawnAgentFieldsProps) {
  const uid = useId();
  const t = useSliceT(SHELL_MESSAGES);
  const { workerResources, workerAccounts } = useStudioSelector((s) => ({ workerResources: s.workerResources, workerAccounts: s.workerAccounts }), shallowEqual);
  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;
  const matchingSlots = useMemo(() => getMatchingWorkerAccountSlots(workerAccounts, workerAddress, workerResources), [workerAccounts, workerAddress, workerResources]);
  const readyAllowedCount = useMemo(() => matchingSlots.filter(isSlotSelectableForSpawn).length, [matchingSlots]);
  const supportedModels = useMemo(() => getSupportedModelsForHarness(selectedWorker?.harness ?? 'codex', selectedWorker?.defaultModel, [], selectedWorker?.models), [selectedWorker]);
  const effortOptions = useMemo(
    () => getThinkingEffortsForModel(selectedWorker?.harness ?? 'codex', model.trim() || selectedWorker?.defaultModel || supportedModels[0]?.id || '', selectedWorker?.models),
    [model, selectedWorker, supportedModels],
  );

  if (workerResources.length === 0) return <InlineNotification kind="warning" lowContrast hideCloseButton title={t('spawnAgentNoWorkers')} />;

  return (
    <div className="cb-spawn-fields">
      <Select
        id={`${uid}-worker`} labelText={t('spawnAgentWorkerLabel')} size="sm" value={workerAddress} disabled={workerReadOnly}
        onChange={(e) => {
          onWorkerAddressChange(e.target.value);
          onAccountSlotIdChange?.('');
          const nextW = workerResources.find((w) => w.address === e.target.value);
          if (nextW?.defaultModel) onModelChange(nextW.defaultModel);
        }}
      >
        {workerResources.map((w) => <SelectItem key={w.address} value={w.address} text={`${w.name} (${w.harness}@${w.site})${w.defaultModel ? ` · ${w.defaultModel}` : ''}`} />)}
      </Select>

      {onAccountSlotIdChange && matchingSlots.length > 0 && (
        <Select id={`${uid}-account-slot`} labelText={t('spawnAgentAccountSlotLabel')} size="sm" data-testid="agent-account-slot-select" value={accountSlotId} onChange={(e) => onAccountSlotIdChange(e.target.value)}>
          <SelectItem value="" text={t('spawnAgentAccountSlotAuto', { count: readyAllowedCount })} />
          {matchingSlots.map((slot) => {
            const selectable = isSlotSelectableForSpawn(slot);
            const reason = selectable ? null
              : slot.health === 'logged_out' ? t('spawnAgentSlotReasonLoggedOut')
                : slot.health === 'auth_expired' ? t('spawnAgentSlotReasonAuthExpired')
                  : slot.health === 'exhausted' || slot.remainingPct <= 0 ? t('spawnAgentSlotReasonExhausted')
                    : slot.viewerAccess === 'borrowable' ? t('spawnAgentSlotReasonBorrow')
                      : slot.viewerAccess === 'denied' ? t('spawnAgentSlotReasonOwnerOnly') : null;
            const base = t('spawnAgentAccountSlotOption', {
              label: slot.label, pct: Math.max(0, Math.min(100, Math.round(slot.remainingPct))),
              owner: parseIdentityAddress(slot.ownerAddress).name || slot.ownerAddress,
            });
            return <SelectItem key={slot.id} value={slot.id} disabled={!selectable} text={reason ? `${base} ${reason}` : base} />;
          })}
        </Select>
      )}

      <TextInput id={`${uid}-name`} size="sm" labelText={`${t('spawnAgentNameLabel')} ${t('optionalTag')}`} value={name} onChange={(e) => onNameChange(e.target.value)} placeholder={t('spawnAgentNamePlaceholder')} helperText={t('spawnAgentNameHint')} />

      <div className="cb-spawn-two-col">
        <div>
          <TextInput id={`${uid}-model`} list={`${uid}-model-list`} size="sm" labelText={`${t('spawnAgentModelLabel')} ${t('optionalTag')}`} value={model} onChange={(e) => onModelChange(e.target.value)} placeholder={selectedWorker?.defaultModel ?? supportedModels[0]?.id ?? t('spawnAgentModelPlaceholder')} />
          <datalist id={`${uid}-model-list`}>{supportedModels.map((opt) => <option key={opt.id} value={opt.id} label={opt.displayName ?? opt.id} />)}</datalist>
        </div>
        <Select id={`${uid}-effort`} size="sm" labelText={t('spawnAgentEffortLabel')} value={reasoningEffort} onChange={(e) => onReasoningEffortChange(e.target.value)}>
          <SelectItem value="" text={t('spawnAgentEffortDefault')} />
          {effortOptions.map((opt) => <SelectItem key={opt.value} value={opt.value} text={opt.value} />)}
          {reasoningEffort && !effortOptions.some((o) => o.value === reasoningEffort) && <SelectItem value={reasoningEffort} text={reasoningEffort} />}
        </Select>
      </div>

      <Select id={`${uid}-permission`} size="sm" labelText={t('spawnAgentPermissionLabel')} data-testid="agent-permission-select" value={sandboxMode} onChange={(e) => onSandboxModeChange?.(e.target.value)}>
        <SelectItem value="" text={t('spawnAgentPermissionDefault')} />
        {SANDBOX_MODES.map(([val, key]) => <SelectItem key={val} value={val} text={t(key)} />)}
        {sandboxMode && !SANDBOX_MODES.some(([val]) => val === sandboxMode) && <SelectItem value={sandboxMode} text={sandboxMode} />}
      </Select>

      {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
    </div>
  );
});

const SpawnAgentModalBody = memo(function SpawnAgentModalBody() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { identities, workerResources, originThreadId } = useStudioSelector(
    (s) => ({ identities: s.identities, workerResources: s.workerResources, originThreadId: s.spawnAgentOriginThreadId }),
    shallowEqual,
  );

  const [form, setForm] = useState(() => ({
    workerAddress: workerResources[0]?.address ?? '', accountSlotId: '', name: '',
    model: workerResources[0]?.defaultModel ?? '', reasoningEffort: '', sandboxMode: '',
  }));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!form.workerAddress && workerResources[0]) {
      setForm((f) => ({ ...f, workerAddress: workerResources[0]!.address, model: f.model || workerResources[0]!.defaultModel || '' }));
    }
  }, [form.workerAddress, workerResources]);

  const handleSubmit = async () => {
    if (submitting || workerResources.length === 0) return;
    const worker = workerResources.find((w) => w.address === form.workerAddress);
    if (!worker) return setError(t('spawnAgentNoWorkers'));
    const cleanName = form.name.trim();
    if (cleanName && identities.some((id) => id.site === worker.site && parseIdentityAddress(id.address).name.toLowerCase() === cleanName.toLowerCase())) {
      return setError(t('spawnAgentNameHint'));
    }
    const payload: SpawnAgentInput = {
      workerAddress: form.workerAddress, accountSlotId: form.accountSlotId || undefined, name: cleanName || undefined,
      model: form.model.trim() || undefined, reasoningEffort: form.reasoningEffort || undefined,
      sandboxMode: form.sandboxMode || undefined, originThreadId: originThreadId ?? undefined,
    };
    setSubmitting(true); setError(null);
    const res = await actions.spawnAgent(payload);
    setSubmitting(false);
    if (res.error) setError(res.error);
    else actions.closeSpawnAgentModal();
  };

  return (
    <TearsheetNarrow
      open onClose={actions.closeSpawnAgentModal} hasCloseIcon closeIconDescription={tc('close')}
      title={t('spawnAgentModalTitle')} label={t('spawnAgentWorkerLabel')}
      actions={[
        { kind: 'secondary', label: t('spawnAgentCancelBtn'), onClick: actions.closeSpawnAgentModal },
        { kind: 'primary', label: t('spawnAgentSubmitBtn'), disabled: submitting || workerResources.length === 0, loading: submitting, onClick: () => void handleSubmit() },
      ]}
    >
      <div className="cb-spawn-tearsheet-body">
        <SpawnAgentFields
          workerAddress={form.workerAddress} onWorkerAddressChange={(workerAddress) => setForm((f) => ({ ...f, workerAddress }))}
          accountSlotId={form.accountSlotId} onAccountSlotIdChange={(accountSlotId) => setForm((f) => ({ ...f, accountSlotId }))}
          name={form.name} onNameChange={(name) => setForm((f) => ({ ...f, name }))}
          model={form.model} onModelChange={(model) => setForm((f) => ({ ...f, model }))}
          reasoningEffort={form.reasoningEffort} onReasoningEffortChange={(reasoningEffort) => setForm((f) => ({ ...f, reasoningEffort }))}
          sandboxMode={form.sandboxMode} onSandboxModeChange={(sandboxMode) => setForm((f) => ({ ...f, sandboxMode }))}
          error={error}
        />
      </div>
    </TearsheetNarrow>
  );
});

export const SpawnAgentModal = memo(function SpawnAgentModal() {
  return useStudioSelector((s) => s.spawnAgentModalOpen) ? <SpawnAgentModalBody /> : null;
});
