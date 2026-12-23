import { useEffect, useMemo, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { SpawnAgentInput, WorkerAccountSlot, WorkerResource } from '../../types/models';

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
      <div className="gl-spawn-empty-warn" role="status">
        {t('spawnAgentNoWorkers')}
      </div>
    );
  }

  return (
    <div className="gl-spawn-fields">
      <label className="gl-field-col">
        <span className="gl-field-label">{t('spawnAgentWorkerLabel')}</span>
        <select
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
            <option key={w.address} value={w.address}>
              {w.name} ({w.harness}@{w.site})
              {w.defaultModel ? ` · ${w.defaultModel}` : ''}
            </option>
          ))}
        </select>
      </label>

      {onAccountSlotIdChange && matchingSlots.length > 0 ? (
        <label className="gl-field-col">
          <span className="gl-field-label">{t('spawnAgentAccountSlotLabel')}</span>
          <select
            data-testid="agent-account-slot-select"
            value={accountSlotId}
            onChange={(e) => onAccountSlotIdChange(e.target.value)}
          >
            <option value="">
              {t('spawnAgentAccountSlotAuto', { count: readyAllowedCount })}
            </option>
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
                <option key={slot.id} value={slot.id} disabled={!selectable}>
                  {reason ? `${baseLabel} ${reason}` : baseLabel}
                </option>
              );
            })}
          </select>
        </label>
      ) : null}

      <label className="gl-field-col">
        <span className="gl-field-label">
          {t('spawnAgentNameLabel')}{' '}
          <span className="gl-field-opt">{t('optionalTag')}</span>
        </span>
        <input
          type="text"
          value={name}
          onChange={(e) => onNameChange(e.target.value)}
          placeholder={t('spawnAgentNamePlaceholder')}
        />
        <span className="gl-field-hint">{t('spawnAgentNameHint')}</span>
      </label>

      <div className="gl-spawn-two-col">
        <label className="gl-field-col">
          <span className="gl-field-label">
            {t('spawnAgentModelLabel')}{' '}
            <span className="gl-field-opt">{t('optionalTag')}</span>
          </span>
          <input
            type="text"
            value={model}
            onChange={(e) => onModelChange(e.target.value)}
            placeholder={
              selectedWorker?.defaultModel ?? t('spawnAgentModelPlaceholder')
            }
          />
        </label>

        <label className="gl-field-col">
          <span className="gl-field-label">{t('spawnAgentEffortLabel')}</span>
          <select
            value={reasoningEffort}
            onChange={(e) => onReasoningEffortChange(e.target.value)}
          >
            <option value="">{t('spawnAgentEffortDefault')}</option>
            <option value="low">low</option>
            <option value="medium">medium</option>
            <option value="high">high</option>
          </select>
        </label>
      </div>

      <label className="gl-field-col">
        <span className="gl-field-label">{t('spawnAgentPermissionLabel')}</span>
        <select
          data-testid="agent-permission-select"
          value={sandboxMode}
          onChange={(e) => onSandboxModeChange?.(e.target.value)}
        >
          <option value="">{t('spawnAgentPermissionDefault')}</option>
          <option value="read-only">{t('spawnAgentPermissionReadOnly')}</option>
          <option value="workspace-write">{t('spawnAgentPermissionWorkspaceWrite')}</option>
          <option value="full-access">{t('spawnAgentPermissionFullAccess')}</option>
          {sandboxMode &&
          sandboxMode !== 'read-only' &&
          sandboxMode !== 'workspace-write' &&
          sandboxMode !== 'full-access' ? (
            <option value={sandboxMode}>{sandboxMode}</option>
          ) : null}
        </select>
      </label>

      {error && (
        <div className="gl-form-error" role="alert">
          {error}
        </div>
      )}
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

  useEffect(() => {
    if (!spawnAgentModalOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        closeSpawnAgentModal();
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [spawnAgentModalOpen, closeSpawnAgentModal]);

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
    <div
      className="overlay center"
      role="dialog"
      aria-modal="true"
      aria-labelledby="spawnAgentModalTitle"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          closeSpawnAgentModal();
        }
      }}
    >
      <div className="modal" style={{ maxWidth: 480 }}>
        <div className="modal-head">
          <strong id="spawnAgentModalTitle">{t('spawnAgentModalTitle')}</strong>
          <button type="button" className="btn-sm" onClick={closeSpawnAgentModal}>
            {tc('close')}
          </button>
        </div>

        <div className="modal-body">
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

          <div className="gl-modal-footer-end">
            <button type="button" onClick={closeSpawnAgentModal}>
              {t('spawnAgentCancelBtn')}
            </button>
            <button
              type="button"
              className="btn-confirm"
              disabled={submitting || workerResources.length === 0}
              onClick={() => void handleSubmit()}
            >
              {t('spawnAgentSubmitBtn')}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
