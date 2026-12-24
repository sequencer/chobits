import { useId, useState } from 'react';
import {
  InlineNotification,
  Tag,
  TextInput,
} from '@carbon/react';
import '../../lib/carbonSetup';
import { Tearsheet } from '@carbon/ibm-products';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { AgentHarnessFields } from '../../components/AgentHarnessFields';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { hasAdvancedValidationError } from '../../lib/advancedHarness';
import { configFor } from '../../lib/agentHarness';
import type { Identity, WorkerResource } from '../../types/models';
import '../../styles/carbon-tearsheet.scss';
import './modals.scss';

/** Seeds the form once per mount, so live directory updates never overwrite edits. */
function AgentConfigModalBody({ agent, worker }: { agent: Identity; worker: WorkerResource | null }) {
  const uid = useId();
  const { locale, tc } = useI18n();
  const zh = locale === 'zh-CN';
  const t = (cn: string, en: string) => (zh ? cn : en);
  const ts = useSliceT(SHELL_MESSAGES);
  const { closeAgentConfigModal, updateAgent } = useStudioActions();
  const [name, setName] = useState(() => agent.name || parseIdentityAddress(agent.address).name);
  const [model, setModel] = useState(agent.model ?? '');
  const [reasoningEffort, setReasoningEffort] = useState(agent.reasoningEffort ?? '');
  const [sandboxMode, setSandboxMode] = useState(agent.sandboxMode ?? '');
  const [harnessConfig, setHarnessConfig] = useState(() => configFor(worker, agent.harnessConfig, agent.harness));
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSave = async () => {
    if (submitting) return;
    const cleanName = name.trim();
    if (!cleanName) {
      setError(t('智能体名称不能为空', 'Agent name cannot be empty'));
      return;
    }
    const validationError = hasAdvancedValidationError(harnessConfig, zh);
    if (validationError) {
      setError(validationError);
      return;
    }
    setSubmitting(true);
    setError(null);
    const res = await updateAgent(agent.address, {
      name: cleanName,
      model: model.trim(),
      reasoningEffort,
      sandboxMode,
      harnessConfig: harnessConfig ?? null,
    });
    setSubmitting(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    closeAgentConfigModal();
  };

  return (
    <Tearsheet
      open
      onClose={closeAgentConfigModal}
      hasCloseIcon
      closeIconDescription={tc('close')}
      title={`${agent.displayName || agent.name} · ${t('智能体详细配置', 'Agent configuration')}`}
      label={agent.workerAddress ?? agent.harness ?? 'Agent'}
      description={
        <span className="cb-inline-flex">
          <code className="cb-modal-mono">{agent.address}</code>
          {agent.harness ? (
            <Tag size="sm" type="purple">
              {agent.harness}
            </Tag>
          ) : null}
        </span>
      }
      actions={[
        {
          kind: 'secondary',
          label: ts('spawnAgentCancelBtn'),
          onClick: closeAgentConfigModal,
        },
        {
          kind: 'primary',
          label: submitting
            ? t('保存中…', 'Saving…')
            : t('保存此智能体配置', 'Save for this agent'),
          disabled: submitting,
          loading: submitting,
          onClick: () => void handleSave(),
        },
      ]}
    >
      <div className="cb-dir-body" data-testid="agent-config-modal-body">
        {error ? (
          <InlineNotification kind="error" lowContrast hideCloseButton title={error} />
        ) : null}

        <TextInput
          id={`${uid}-name`}
          size="sm"
          labelText={ts('spawnAgentNameLabel')}
          value={name}
          onChange={(e) => setName(e.target.value)}
          helperText={ts('spawnAgentNameHint')}
        />

        <AgentHarnessFields
          worker={worker}
          fallbackHarness={agent.harness}
          model={model}
          onModelChange={setModel}
          reasoningEffort={reasoningEffort}
          onReasoningEffortChange={setReasoningEffort}
          sandboxMode={sandboxMode}
          onSandboxModeChange={setSandboxMode}
          harnessConfig={harnessConfig}
          onHarnessConfigChange={setHarnessConfig}
        />
      </div>
    </Tearsheet>
  );
}

export function AgentConfigModal() {
  const { agentConfigModalAddr, getIdentity, workerResources } = useStudioSelector(
    (s) => ({
      agentConfigModalAddr: s.agentConfigModalAddr,
      getIdentity: s.getIdentity,
      workerResources: s.workerResources,
    }),
    shallowEqual,
  );

  const agent = agentConfigModalAddr ? getIdentity(agentConfigModalAddr) : undefined;
  const worker =
    workerResources.find(
      (w) =>
        (agent?.workerAddress && w.address === agent.workerAddress) ||
        (agent?.harness && w.harness === agent.harness),
    ) ?? null;

  if (!agentConfigModalAddr || !agent) return null;
  return <AgentConfigModalBody key={agentConfigModalAddr} agent={agent} worker={worker} />;
}
