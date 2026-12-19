import { useEffect, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { AgentHarnessFields } from '../../components/AgentHarnessFields';
import { configFor } from '../../lib/agentHarness';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import type { SpawnAgentInput } from '../../types/models';

export interface SpawnAgentFieldsProps {
  workerAddress: string;
  onWorkerAddressChange: (addr: string) => void;
  workerReadOnly?: boolean;
  name: string;
  onNameChange: (name: string) => void;
  model: string;
  onModelChange: (model: string) => void;
  reasoningEffort: string;
  onReasoningEffortChange: (effort: string) => void;
  sandboxMode?: string;
  onSandboxModeChange?: (mode: string) => void;
  harnessConfig?: SpawnAgentInput['harnessConfig'];
  onHarnessConfigChange?: (value: SpawnAgentInput['harnessConfig']) => void;
  error?: string | null;
}

export function SpawnAgentFields({
  workerAddress,
  onWorkerAddressChange,
  workerReadOnly = false,
  name,
  onNameChange,
  model,
  onModelChange,
  error,
  onHarnessConfigChange,
  ...fields
}: SpawnAgentFieldsProps) {
  const t = useSliceT(SHELL_MESSAGES);
  const { workerResources } = useStudio();
  const [localConfig, setLocalConfig] = useState<SpawnAgentInput['harnessConfig']>();
  const changeOptions = onHarnessConfigChange ?? setLocalConfig;
  const selectedWorker = workerResources.find((w) => w.address === workerAddress) ?? null;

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
            changeOptions(undefined);
            fields.onReasoningEffortChange('');
            fields.onSandboxModeChange?.('');
            if (model) onModelChange('');
            onWorkerAddressChange(nextAddr);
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

      <AgentHarnessFields
        {...fields}
        model={model}
        onModelChange={onModelChange}
        worker={selectedWorker ?? undefined}
        harnessConfig={fields.harnessConfig ?? localConfig}
        onHarnessConfigChange={changeOptions}
      />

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
  const [harnessConfig, setHarnessConfig] = useState<SpawnAgentInput['harnessConfig']>();
  useEffect(() => setHarnessConfig(undefined), [spawnAgentModalOpen, workerAddress]);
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
      name: cleanName || undefined,
      harnessConfig: configFor(worker, harnessConfig),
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
            name={name}
            onNameChange={setName}
            harnessConfig={harnessConfig}
            onHarnessConfigChange={setHarnessConfig}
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
