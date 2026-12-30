import { memo, useEffect, useState } from 'react';
import '../../lib/carbonSetup';
import { TearsheetNarrow } from '@carbon/ibm-products';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { useI18n, useSliceT } from '../../i18n';
import { IDENTITY_MESSAGES } from '../../i18n/identityMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { hasAdvancedValidationError } from '../../lib/advancedHarness';
import { configFor } from '../../lib/agentHarness';
import { getSupportedModelsForHarness } from './newThreadIsland';
import type { AgentHarnessConfig, SpawnAgentInput } from '../../types/models';
import {
  SpawnAgentFields,
  getMatchingWorkerAccountSlots,
  isSlotSelectableForSpawn,
  type SpawnAgentFieldsProps,
} from './SpawnAgentFields';
import '../../styles/carbon-tearsheet.scss';
import './modals.scss';

export {
  SpawnAgentFields,
  getMatchingWorkerAccountSlots,
  isSlotSelectableForSpawn,
  type SpawnAgentFieldsProps,
};

const SpawnAgentModalBody = memo(function SpawnAgentModalBody() {
  const { locale, tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const ti = useSliceT(IDENTITY_MESSAGES);
  const actions = useStudioActions();
  const { identities, workerResources, originThreadId } = useStudioSelector(
    (s) => ({ identities: s.identities, workerResources: s.workerResources, originThreadId: s.spawnAgentOriginThreadId }),
    shallowEqual,
  );

  const firstWorker = workerResources.find((w) => w.isLocal !== false && w.status !== 'offline' && w.status !== 'unknown');
  const [form, setForm] = useState<{
    workerAddress: string;
    accountSlotId: string;
    name: string;
    model: string;
    reasoningEffort: string;
    sandboxMode: string;
    harnessConfig: AgentHarnessConfig | undefined;
  }>(() => ({
    workerAddress: firstWorker?.address ?? '', accountSlotId: '', name: '',
    model: firstWorker?.defaultModel ?? '', reasoningEffort: '', sandboxMode: '',
    harnessConfig: configFor(firstWorker),
  }));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!form.workerAddress && firstWorker) {
      setForm((f) => ({
        ...f,
        workerAddress: firstWorker.address,
        model: f.model || firstWorker.defaultModel || '',
        harnessConfig: f.harnessConfig ?? configFor(firstWorker),
      }));
    }
  }, [form.workerAddress, firstWorker]);

  const selectedWorker = workerResources.find((w) => w.address === form.workerAddress) ?? null;
  const workerHasModels = selectedWorker?.isLocal !== false && selectedWorker?.status !== 'offline' && selectedWorker?.status !== 'unknown' && !selectedWorker?.modelsLoading && getSupportedModelsForHarness(selectedWorker?.harness ?? '', selectedWorker?.defaultModel, [], selectedWorker?.models).length > 0;

  const handleSubmit = async () => {
    if (submitting || workerResources.length === 0) return;
    const worker = workerResources.find((w) => w.address === form.workerAddress);
    if (!worker) return setError(t('spawnAgentNoWorkers'));
    if (!workerHasModels) return setError(worker.modelsLoading ? ti('workerModelsLoadingHint') : ti('workerNoModelsError'));
    const cleanName = form.name.trim();
    if (cleanName && identities.some((id) => id.site === worker.site && parseIdentityAddress(id.address).name.toLowerCase() === cleanName.toLowerCase())) {
      return setError(t('spawnAgentNameHint'));
    }
    const validationError = hasAdvancedValidationError(form.harnessConfig, locale === 'zh-CN');
    if (validationError) return setError(validationError);
    const payload: SpawnAgentInput = {
      workerAddress: form.workerAddress, accountSlotId: form.accountSlotId || undefined, name: cleanName || undefined,
      model: form.model.trim() || undefined, reasoningEffort: form.reasoningEffort || undefined,
      sandboxMode: form.sandboxMode || undefined, originThreadId: originThreadId ?? undefined,
      harnessConfig: form.harnessConfig,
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
        { kind: 'primary', label: t('spawnAgentSubmitBtn'), disabled: submitting || workerResources.length === 0 || !workerHasModels, loading: submitting, onClick: () => void handleSubmit() },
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
          harnessConfig={form.harnessConfig} onHarnessConfigChange={(harnessConfig) => setForm((f) => ({ ...f, harnessConfig }))}
          error={error}
        />
      </div>
    </TearsheetNarrow>
  );
});

export const SpawnAgentModal = memo(function SpawnAgentModal() {
  return useStudioSelector((s) => s.spawnAgentModalOpen) ? <SpawnAgentModalBody /> : null;
});
