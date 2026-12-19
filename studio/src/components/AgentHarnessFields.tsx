import { useId } from 'react';
import { AdvancedHarnessFields } from './AdvancedHarnessFields';
import { ExternalLink, RotateCcw } from 'lucide-react';
import { useI18n, useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import {
  configFor,
  effortLevels,
  harnessDocs,
  harnessNames,
  toggleTool,
  toolNames,
} from '../lib/agentHarness';
import type { AgentHarnessConfig, WorkerResource } from '../types/models';

export interface AgentHarnessProps {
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
  model,
  onModelChange,
  reasoningEffort,
  onReasoningEffortChange,
  sandboxMode = '',
  onSandboxModeChange,
  harnessConfig,
  onHarnessConfigChange: change,
}: AgentHarnessProps & { worker?: WorkerResource }) {
  const { locale } = useI18n();
  const t = (zh: string, en: string) => (locale === 'zh-CN' ? zh : en);
  const label = useSliceT(SHELL_MESSAGES);
  const modelList = useId();
  const d = worker?.agentDefaults;
  const opts = configFor(worker, harnessConfig);
  const kind = opts?.kind;
  const inherit = t('继承默认值', 'Use default');
  const def = (v?: string | null) => (v ? t('默认 · ', 'Default · ') + v : inherit);
  const select = (
    name: string,
    title: string,
    value: string | null | undefined,
    update: (v: string) => void,
    options: string[],
    labels: Record<string, string> = {},
    fallback = inherit,
    disabled = false,
  ) => (
    <label className="gl-field-col">
      <span className="gl-field-label">{title}</span>
      <select
        name={name}
        data-testid={name === 'sandboxMode' ? 'agent-permission-select' : undefined}
        value={value ?? ''}
        disabled={disabled}
        onChange={(e) => update(e.target.value)}
      >
        <option value="">{fallback}</option>
        {value && !options.includes(value) && (
          <option value={value} disabled>
            {value} · {t('不可用', 'Unavailable')}
          </option>
        )}
        {options.map((v) => (
          <option value={v} key={v}>
            {labels[v] ?? v}
          </option>
        ))}
      </select>
    </label>
  );
  const check = (
    name: string,
    title: string,
    checked: boolean | undefined,
    update: (v: boolean) => void,
  ) => (
    <label className="agent-check">
      <input
        name={name}
        type="checkbox"
        checked={!!checked}
        onChange={(e) => update(e.target.checked)}
      />
      {title}
    </label>
  );
  const permissions = {
    'read-only': label('spawnAgentPermissionReadOnly'),
    'workspace-write': label('spawnAgentPermissionWorkspaceWrite'),
    'full-access': label('spawnAgentPermissionFullAccess'),
  };
  const tierName = (p?: string | null) => permissions[p as keyof typeof permissions] || p;
  const reset = () => {
    onModelChange('');
    onReasoningEffortChange('');
    onSandboxModeChange?.('');
    change(configFor(worker));
  };
  return (
    <section className="agent-options" data-adapter={kind ?? 'generic'}>
      <div className="agent-options-head">
        <strong>
          {kind ? harnessNames[kind] : worker?.harness} · {t('智能体配置', 'Agent settings')}
        </strong>
        {kind && (
          <a href={harnessDocs[kind]} target="_blank" rel="noreferrer">
            {t('参数文档', 'Reference')} <ExternalLink size={12} />
          </a>
        )}
      </div>
      <div className="agent-option-grid">
        {kind !== 'meka' && (
          <>
            <label className="gl-field-col">
              <span className="gl-field-label">{label('spawnAgentModelLabel')}</span>
              <input
                name="model"
                maxLength={256}
                value={model}
                onChange={(e) => onModelChange(e.target.value)}
                list={kind === 'claude' ? modelList : undefined}
                placeholder={def(worker?.defaultModel || d?.model)}
              />
              {kind === 'claude' && (
                <datalist id={modelList}>
                  {['sonnet', 'opus', 'haiku'].map((m) => (
                    <option value={m} key={m} />
                  ))}
                </datalist>
              )}
            </label>
            {select(
              'reasoningEffort',
              label('spawnAgentEffortLabel'),
              reasoningEffort,
              onReasoningEffortChange,
              kind ? effortLevels[kind] : ['low', 'medium', 'high'],
              {},
              def(d?.effort),
            )}
          </>
        )}
        {select(
          'sandboxMode',
          label('spawnAgentPermissionLabel'),
          sandboxMode,
          (v) => onSandboxModeChange?.(v),
          Object.keys(permissions),
          permissions,
          def(tierName(worker?.permission)),
        )}
      </div>
      <p className="agent-note">
        {kind !== 'meka' && t('可用推理档位取决于模型。', 'Effort support varies by model. ')}
        {d?.permissionCap
          ? t('运行器权限上限为 ', 'Worker permission cap is ') + tierName(d.permissionCap)
          : t('权限仍受站点策略限制。', 'Site permission limits apply.')}
      </p>

      {opts?.kind === 'codex' && (
        <>
          <div className="agent-option-grid">
            {select(
              'webSearch',
              t('网页搜索', 'Web search'),
              opts.webSearch,
              (v) => change({ ...opts, webSearch: v || null }),
              ['disabled', 'cached', 'live'],
              {
                disabled: t('关闭', 'Off'),
                cached: t('仅缓存索引', 'Cached index'),
                live: t('实时联网', 'Live web'),
              },
            )}
            {select(
              'verbosity',
              t('回答详略', 'Response length'),
              opts.verbosity,
              (v) => change({ ...opts, verbosity: v || null }),
              ['low', 'medium', 'high'],
              {
                low: t('精简', 'Brief'),
                medium: t('适中', 'Balanced'),
                high: t('详细', 'Detailed'),
              },
            )}
            {select(
              'summary',
              t('推理摘要', 'Reasoning summary'),
              opts.summary,
              (v) => change({ ...opts, summary: v || null }),
              ['auto', 'concise', 'detailed', 'none'],
              {
                auto: t('自动', 'Automatic'),
                concise: t('简要', 'Concise'),
                detailed: t('详细', 'Detailed'),
                none: t('关闭', 'Off'),
              },
            )}
          </div>
          <p className="agent-note">
            {t(
              '网页搜索只控制 Codex 搜索工具。摘要和回答详略需要模型支持。',
              'Web search controls the Codex search tool. Summary and verbosity require model support.',
            )}
          </p>
        </>
      )}

      {opts?.kind === 'claude' && (
        <>
          <fieldset className="agent-tools">
            <legend>{t('允许使用的内置工具', 'Built-in tools')}</legend>
            <div>
              {toolNames.map((tool) => (
                <label className="agent-check" key={tool}>
                  <input
                    name={tool}
                    type="checkbox"
                    checked={!opts.disabledTools?.includes(tool)}
                    onChange={() =>
                      change({ ...opts, disabledTools: toggleTool(opts.disabledTools ?? [], tool) })
                    }
                  />
                  {tool}
                </label>
              ))}
            </div>
            <p className="agent-note">
              {t(
                '取消勾选可禁用工具。勾选后仍需符合权限和沙箱策略。',
                'Uncheck a tool to disable it. Checked tools still require permission and sandbox support.',
              )}
            </p>
          </fieldset>
          {check(
            'disableSkills',
            t('禁用技能和斜杠命令', 'Disable skills and slash commands'),
            opts.disableSkills,
            (v) => change({ ...opts, disableSkills: v }),
          )}
        </>
      )}
      {opts?.kind === 'agy' && (
        <>
          <div className="agent-option-grid">
            <label className="gl-field-col">
              <span className="gl-field-label">{t('原生智能体名称', 'Native agent name')}</span>
              <input
                name="agent"
                maxLength={128}
                value={opts.agent ?? ''}
                placeholder={def(d?.agyAgent)}
                onChange={(e) => change({ ...opts, agent: e.target.value || null })}
              />
            </label>
            {select(
              'mode',
              t('执行模式', 'Execution mode'),
              opts.mode,
              (v) => change({ ...opts, mode: v || null }),
              ['plan', 'accept-edits'],
              { plan: t('仅规划', 'Plan only'), 'accept-edits': t('接受编辑', 'Accept edits') },
              t('随权限自动选择', 'Follow permission'),
            )}
          </div>
          <p className="agent-note">
            {t(
              '名称来自 worker 上的 agy agents。执行模式只能收紧权限。',
              'Use a name from agy agents on the worker. Mode can only narrow access.',
            )}
          </p>
          {check(
            'sandbox',
            t(
              '请求启用 Antigravity 终端沙箱（需系统支持）',
              'Request the Antigravity terminal sandbox where supported',
            ),
            opts.sandbox,
            (v) => change({ ...opts, sandbox: v }),
          )}
        </>
      )}
      {opts?.kind === 'meka' && (
        <>
          <div className="agent-option-grid">
            {select(
              'profile',
              t('计费与模型配置 · Profile', 'Billing and model profile'),
              opts.profile,
              (v) => change({ ...opts, profile: v || null }),
              d?.profiles ?? [],
              {},
              t('保留当前 / 新建用默认', 'Keep current or use default'),
              !d?.profiles.length && !opts.profile,
            )}
            {select(
              'project',
              t('记忆项目 · Project', 'Memory project'),
              opts.project,
              (v) => change({ ...opts, project: v || null }),
              d?.projects ?? [],
              {},
              t('保留当前 / 新建无项目', 'Keep current or start without one'),
              !!opts.advanced?.clearProject || (!d?.projects.length && !opts.project),
            )}
          </div>
          <p className="agent-note">
            {t(
              'Profile 决定模型和计费账号。更换后已有对话会发往新账号。项目决定记忆的读写范围。',
              'The profile sets the model and billing account. Switching sends existing conversation history to that account. The project sets memory scope.',
            )}
          </p>
          {(!d?.profiles.length || !d?.projects.length) && (
            <p className="agent-note">
              {t(
                '可选名称需由 worker 管理员预先开放。',
                'Choose from names enabled by the worker administrator.',
              )}
            </p>
          )}
        </>
      )}
      {(opts?.kind === 'agy' || opts?.kind === 'meka') && (
        <label className="gl-field-col">
          <span className="gl-field-label">
            {opts.kind === 'agy'
              ? t('单次任务超时（秒）', 'Turn timeout (seconds)')
              : t('HTTP 响应超时（秒）', 'HTTP response timeout (seconds)')}
          </span>
          <input
            type="number"
            min={1}
            max={86400}
            step={1}
            name="timeoutSeconds"
            value={opts.timeoutSeconds ?? ''}
            placeholder={opts.kind === 'agy' ? t('默认不限时', 'No limit by default') : '300'}
            onChange={(e) =>
              change({ ...opts, timeoutSeconds: e.target.value ? Number(e.target.value) : null })
            }
          />
          <span className="gl-field-hint">
            {t('1 至 86400，留空继承默认值', '1 to 86400, leave empty for default')}
          </span>
        </label>
      )}
      {(opts?.kind === 'codex' || opts?.kind === 'claude') &&
        check(
          'coldStart',
          t(
            '每轮结束后关闭进程，保留会话记录',
            'Close the process after each turn and retain session history',
          ),
          opts.coldStart,
          (v) => change({ ...opts, coldStart: v }),
        )}
      {opts && <AdvancedHarnessFields key={kind} options={opts} change={change} />}
      <div className="agent-options-foot">
        <span className="agent-note">
          {t('仅影响此智能体的新任务', 'Applies to new tasks for this agent')}
        </span>
        <button type="button" className="btn-subtle btn-sm" onClick={reset}>
          <RotateCcw size={12} />
          {t('恢复默认值', 'Restore defaults')}
        </button>
      </div>
    </section>
  );
}
