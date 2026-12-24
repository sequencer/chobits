import { useId } from 'react';
import {
  Button,
  Checkbox,
  Link,
  Select,
  SelectItem,
  Tag,
  TextInput,
} from '@carbon/react';
import { Launch, Reset } from '@carbon/icons-react';
import { useI18n, useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import {
  getSupportedModelsForHarness,
  getThinkingEffortsForModel,
} from '../features/modals/newThreadIsland';
import {
  claudeToolNames,
  configFor,
  countHarnessOverrides,
  harnessDocs,
  harnessNames,
  ompToolNames,
  toggleTool,
} from '../lib/agentHarness';
import '../styles/carbon-form-controls.scss';
import type { AgentHarnessConfig, WorkerResource } from '../types/models';
import { AdvancedHarnessFields } from './AdvancedHarnessFields';

export interface AgentHarnessFieldsProps {
  worker?: WorkerResource | null;
  fallbackHarness?: string | null;
  model: string;
  onModelChange: (model: string) => void;
  reasoningEffort: string;
  onReasoningEffortChange: (effort: string) => void;
  sandboxMode?: string;
  onSandboxModeChange?: (mode: string) => void;
  harnessConfig?: AgentHarnessConfig;
  onHarnessConfigChange: (value: AgentHarnessConfig | undefined) => void;
}

export function AgentHarnessFields({
  worker,
  fallbackHarness,
  model,
  onModelChange,
  reasoningEffort,
  onReasoningEffortChange,
  sandboxMode = '',
  onSandboxModeChange,
  harnessConfig,
  onHarnessConfigChange: change,
}: AgentHarnessFieldsProps) {
  const uid = useId();
  const { locale } = useI18n();
  const zh = locale === 'zh-CN';
  const t = (cn: string, en: string) => (zh ? cn : en);
  const ts = useSliceT(SHELL_MESSAGES);

  const opts = configFor(worker, harnessConfig, fallbackHarness);
  const kind = opts?.kind;
  const overrideCount = countHarnessOverrides(opts);
  const inherit = t('继承默认值', 'Use default');
  const def = (v?: string | null) => (v ? t('默认 · ', 'Default · ') + v : inherit);

  const harness = worker?.harness ?? fallbackHarness ?? '';
  const models = getSupportedModelsForHarness(harness, worker?.defaultModel, [], worker?.models);
  const effortOptions = getThinkingEffortsForModel(
    harness,
    model.trim() || worker?.defaultModel || models[0]?.id || '',
    worker?.models,
  ).map((o) => o.value);

  const handleReset = () => {
    onModelChange('');
    onReasoningEffortChange('');
    onSandboxModeChange?.('');
    change(configFor(worker, undefined, fallbackHarness));
  };

  return (
    <section
      className="cb-harness-panel"
      data-adapter={kind ?? 'generic'}
      data-testid="agent-harness-fields"
    >
      <div className="cb-harness-head">
        <div className="cb-harness-head-left">
          <strong className="cb-harness-title">
            {kind ? harnessNames[kind] : (worker?.harness ?? fallbackHarness ?? 'Agent')} ·{' '}
            {t('智能体参数配置', 'Agent harness settings')}
          </strong>
          {overrideCount > 0 ? (
            <Tag size="sm" type="blue">
              {overrideCount} {t('项覆盖', 'overrides')}
            </Tag>
          ) : null}
        </div>
        {kind ? (
          <Link href={harnessDocs[kind]} target="_blank" rel="noreferrer" renderIcon={Launch}>
            {t('官方文档', 'Reference')}
          </Link>
        ) : null}
      </div>

      {/* Common model / effort / permission controls */}
      <div className="cb-harness-basic-grid">
        {kind !== 'meka' ? (
          <>
            <div>
            <TextInput
              id={`${uid}-model`}
              list={`${uid}-model-list`}
              size="sm"
              labelText={`${ts('spawnAgentModelLabel')} ${ts('optionalTag')}`}
              maxLength={256}
              value={model}
              onChange={(e) => onModelChange(e.target.value)}
              placeholder={worker?.defaultModel ?? ts('spawnAgentModelPlaceholder')}
            />
            <datalist id={`${uid}-model-list`}>
              {models.map((m) => (
                <option key={m.id} value={m.id} label={m.displayName ?? m.id} />
              ))}
            </datalist>
            </div>

            <Select
              id={`${uid}-effort`}
              size="sm"
              labelText={ts('spawnAgentEffortLabel')}
              value={reasoningEffort}
              onChange={(e) => onReasoningEffortChange(e.target.value)}
            >
              <SelectItem value="" text={ts('spawnAgentEffortDefault')} />
              {reasoningEffort && !effortOptions.includes(reasoningEffort) ? (
                <SelectItem value={reasoningEffort} text={reasoningEffort} />
              ) : null}
              {effortOptions.map((lvl) => (
                <SelectItem key={lvl} value={lvl} text={lvl} />
              ))}
            </Select>
          </>
        ) : null}

        <Select
          id={`${uid}-permission`}
          size="sm"
          labelText={ts('spawnAgentPermissionLabel')}
          data-testid="agent-permission-select"
          value={sandboxMode}
          onChange={(e) => onSandboxModeChange?.(e.target.value)}
        >
          <SelectItem value="" text={def(worker?.permission ?? null)} />
          <SelectItem value="read-only" text={ts('spawnAgentPermissionReadOnly')} />
          <SelectItem value="workspace-write" text={ts('spawnAgentPermissionWorkspaceWrite')} />
          <SelectItem value="full-access" text={ts('spawnAgentPermissionFullAccess')} />
          {sandboxMode &&
          sandboxMode !== 'read-only' &&
          sandboxMode !== 'workspace-write' &&
          sandboxMode !== 'full-access' ? (
            <SelectItem value={sandboxMode} text={sandboxMode} />
          ) : null}
        </Select>
      </div>

      {/* Adapter-specific primary controls */}
      {opts?.kind === 'codex' ? (
        <div className="cb-harness-adapter-block">
          <div className="cb-harness-basic-grid">
            <Select
              id={`${uid}-web-search`}
              size="sm"
              labelText={t('网页搜索', 'Web search')}
              value={opts.webSearch ?? ''}
              onChange={(e) => change({ ...opts, webSearch: e.target.value || null })}
            >
              <SelectItem value="" text={inherit} />
              <SelectItem value="disabled" text={t('关闭', 'Off')} />
              <SelectItem value="cached" text={t('仅缓存索引', 'Cached index')} />
              <SelectItem value="live" text={t('实时联网', 'Live web')} />
            </Select>

            <Select
              id={`${uid}-verbosity`}
              size="sm"
              labelText={t('回答详略', 'Response length')}
              value={opts.verbosity ?? ''}
              onChange={(e) => change({ ...opts, verbosity: e.target.value || null })}
            >
              <SelectItem value="" text={inherit} />
              <SelectItem value="low" text={t('精简', 'Brief')} />
              <SelectItem value="medium" text={t('适中', 'Balanced')} />
              <SelectItem value="high" text={t('详细', 'Detailed')} />
            </Select>

            <Select
              id={`${uid}-summary`}
              size="sm"
              labelText={t('推理摘要', 'Reasoning summary')}
              value={opts.summary ?? ''}
              onChange={(e) => change({ ...opts, summary: e.target.value || null })}
            >
              <SelectItem value="" text={inherit} />
              <SelectItem value="auto" text={t('自动', 'Automatic')} />
              <SelectItem value="concise" text={t('简要', 'Concise')} />
              <SelectItem value="detailed" text={t('详细', 'Detailed')} />
              <SelectItem value="none" text={t('关闭', 'Off')} />
            </Select>
          </div>
          <Checkbox
            id={`${uid}-codex-cold`}
            labelText={t(
              '每轮结束后关闭进程，保留会话记录（Cold start）',
              'Close the process after each turn and retain session history',
            )}
            checked={Boolean(opts.coldStart)}
            onChange={(_e, { checked }) => change({ ...opts, coldStart: checked })}
          />
        </div>
      ) : null}

      {opts?.kind === 'claude' ? (
        <div className="cb-harness-adapter-block">
          <fieldset className="cb-harness-tools-fieldset">
            <legend className="cb-harness-tools-legend">
              {t('允许使用的内置工具', 'Allowed built-in tools')}
            </legend>
            <div className="cb-harness-tools-grid">
              {claudeToolNames.map((tool) => (
                <Checkbox
                  key={tool}
                  id={`${uid}-tool-${tool}`}
                  labelText={tool}
                  checked={!opts.disabledTools?.includes(tool)}
                  onChange={() =>
                    change({
                      ...opts,
                      disabledTools: toggleTool(opts.disabledTools ?? [], tool),
                    })
                  }
                />
              ))}
            </div>
            <p className="cb-modal-helper">
              {t(
                '取消勾选可禁用该工具；已勾选工具仍受当前权限档位和 bwrap 沙箱限制。',
                'Uncheck a tool to disable it. Checked tools still require permission and sandbox support.',
              )}
            </p>
          </fieldset>
          <div className="cb-harness-checks-col">
            <Checkbox
              id={`${uid}-claude-skills`}
              labelText={t('禁用技能和斜杠命令（--disable-slash-commands）', 'Disable skills and slash commands')}
              checked={Boolean(opts.disableSkills)}
              onChange={(_e, { checked }) => change({ ...opts, disableSkills: checked })}
            />
            <Checkbox
              id={`${uid}-claude-cold`}
              labelText={t(
                '每轮结束后关闭进程，保留会话记录（Cold start）',
                'Close the process after each turn and retain session history',
              )}
              checked={Boolean(opts.coldStart)}
              onChange={(_e, { checked }) => change({ ...opts, coldStart: checked })}
            />
          </div>
        </div>
      ) : null}

      {opts?.kind === 'agy' ? (
        <div className="cb-harness-adapter-block">
          <div className="cb-harness-basic-grid">
            <TextInput
              id={`${uid}-agy-agent`}
              size="sm"
              labelText={t('原生智能体名称（--agent）', 'Native agent name')}
              maxLength={128}
              value={opts.agent ?? ''}
              placeholder={inherit}
              onChange={(e) => change({ ...opts, agent: e.target.value || null })}
            />

            <Select
              id={`${uid}-agy-mode`}
              size="sm"
              labelText={t('执行模式（--mode）', 'Execution mode')}
              value={opts.mode ?? ''}
              onChange={(e) => change({ ...opts, mode: e.target.value || null })}
            >
              <SelectItem value="" text={t('随权限自动选择', 'Follow permission')} />
              <SelectItem value="plan" text={t('仅规划（plan）', 'Plan only')} />
              <SelectItem value="accept-edits" text={t('接受编辑（accept-edits）', 'Accept edits')} />
            </Select>

            <TextInput
              id={`${uid}-agy-timeout`}
              size="sm"
              type="number"
              min={1}
              max={86400}
              step={1}
              labelText={t('单次任务超时（秒）', 'Turn timeout (seconds)')}
              value={opts.timeoutSeconds ?? ''}
              placeholder={t('默认不限时', 'No limit by default')}
              onChange={(e) => {
                const raw = e.target.value.trim();
                change({ ...opts, timeoutSeconds: raw ? Number(raw) : null });
              }}
            />
          </div>
          <Checkbox
            id={`${uid}-agy-sandbox`}
            labelText={t(
              '请求启用 Antigravity 终端沙箱（--sandbox）',
              'Request Antigravity terminal sandbox (--sandbox)',
            )}
            checked={Boolean(opts.sandbox)}
            onChange={(_e, { checked }) => change({ ...opts, sandbox: checked })}
          />
        </div>
      ) : null}

      {opts?.kind === 'omp' ? (
        <div className="cb-harness-adapter-block">
          <fieldset className="cb-harness-tools-fieldset">
            <legend className="cb-harness-tools-legend">
              {t('允许使用的内置工具', 'Allowed built-in tools')}
            </legend>
            <div className="cb-harness-tools-grid">
              {ompToolNames.map((tool) => (
                <Checkbox
                  key={tool}
                  id={`${uid}-omp-tool-${tool}`}
                  labelText={tool}
                  checked={!opts.disabledTools?.includes(tool)}
                  onChange={() =>
                    change({
                      ...opts,
                      disabledTools: toggleTool(opts.disabledTools ?? [], tool),
                    })
                  }
                />
              ))}
            </div>
            <p className="cb-modal-helper">
              {t(
                '取消勾选可禁用该工具；read-only 权限下仅暴露只读工具。',
                'Uncheck a tool to disable it. Read-only permission restricts tools further.',
              )}
            </p>
          </fieldset>
          <Checkbox
            id={`${uid}-omp-cold`}
            labelText={t(
              '每轮结束后关闭进程，保留会话记录（Cold start）',
              'Close the process after each turn and retain session history',
            )}
            checked={Boolean(opts.coldStart)}
            onChange={(_e, { checked }) => change({ ...opts, coldStart: checked })}
          />
        </div>
      ) : null}

      {opts ? <AdvancedHarnessFields key={kind} options={opts} change={change} /> : null}

      <div className="cb-harness-foot">
        <span className="cb-modal-helper">
          {t('保存后仅影响此智能体的新任务', 'Applies to new tasks for this agent')}
        </span>
        <Button kind="ghost" size="sm" renderIcon={Reset} onClick={handleReset}>
          {t('恢复默认值', 'Restore defaults')}
        </Button>
      </div>
    </section>
  );
}
