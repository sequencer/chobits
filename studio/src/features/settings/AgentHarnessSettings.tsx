import { useState } from 'react';
import { Settings2, Users, Server } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { AgentHarnessFields } from '../../components/AgentHarnessFields';
import { Avatar } from '../../components/Avatar';
import { useI18n } from '../../i18n';
import type { Identity, UpdateAgentInput, WorkerResource } from '../../types/models';
import { HarnessSettings } from './HarnessSettings';

function useText() {
  const { locale } = useI18n();
  return (zh: string, en: string) => (locale === 'zh-CN' ? zh : en);
}

function draftOf(agent: Identity) {
  return {
    model: agent.model ?? '',
    reasoningEffort: agent.reasoningEffort ?? '',
    sandboxMode: agent.sandboxMode ?? '',
    harnessConfig: agent.harnessConfig,
  };
}

function Editor({
  agent,
  worker,
  close,
}: {
  agent: Identity;
  worker: WorkerResource;
  close: () => void;
}) {
  const t = useText();
  const { updateAgent } = useStudio();
  const [original, setOriginal] = useState(() => draftOf(agent));
  const [draft, setDraft] = useState(original);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const stale = JSON.stringify(original) !== JSON.stringify(draftOf(agent));
  const dirty = JSON.stringify(original) !== JSON.stringify(draft);
  function change(patch: UpdateAgentInput) {
    setSaved(false);
    setError('');
    setDraft({ ...draft, ...patch });
  }
  return (
    <form
      className="agent-editor"
      onSubmit={async (e) => {
        e.preventDefault();
        if (saving || stale || !dirty) return;
        setSaving(true);
        const result = await updateAgent(agent.address, {
          model: draft.model.trim(),
          reasoningEffort: draft.reasoningEffort,
          harnessConfig: draft.harnessConfig,
          ...(draft.sandboxMode === original.sandboxMode ? {} : { sandboxMode: draft.sandboxMode }),
        });
        setSaving(false);
        if (result.identity) {
          const updated = draftOf(result.identity);
          setOriginal(updated);
          setDraft(updated);
          setSaved(true);
        } else setError(result.error ?? t('保存失败', 'Could not save'));
      }}
    >
      <fieldset disabled={saving || stale}>
        <AgentHarnessFields
          worker={worker}
          {...draft}
          onModelChange={(model) => change({ model })}
          onReasoningEffortChange={(reasoningEffort) => change({ reasoningEffort })}
          onSandboxModeChange={(sandboxMode) => change({ sandboxMode })}
          onHarnessConfigChange={(harnessConfig) => change({ harnessConfig })}
        />
      </fieldset>
      {stale && (
        <p role="alert">
          {t('配置已被更新，请关闭后重新编辑。', 'Settings changed. Close and reopen this editor.')}
        </p>
      )}
      {error && <p role="alert">{error}</p>}
      <div className="harness-row">
        <button type="submit" className="btn-confirm" disabled={!dirty || saving || stale}>
          {saving ? t('保存中…', 'Saving…') : t('仅保存到此智能体', 'Save for this agent')}
        </button>
        <button type="button" disabled={saving} onClick={close}>
          {dirty ? t('取消', 'Cancel') : t('关闭', 'Close')}
        </button>
        {saved && !stale && <span role="status">{t('已保存', 'Saved')}</span>}
      </div>
    </form>
  );
}

export function AgentHarnessSettings({ agents }: { agents: Identity[] }) {
  const { workerResources, isSiteAdmin } = useStudio();
  const t = useText();
  const [shared, setShared] = useState(isSiteAdmin && agents.length === 0);
  const [query, setQuery] = useState('');
  const [opened, setOpened] = useState('');
  const visible = agents.filter((a) =>
    [a.address, a.displayName, a.harness, a.model].some((v) =>
      v?.toLowerCase().includes(query.trim().toLowerCase()),
    ),
  );
  return (
    <div className="agent-settings">
      {isSiteAdmin && (
        <div className="agent-scope">
          <button type="button" aria-pressed={!shared} onClick={() => setShared(false)}>
            <Users size={15} />
            {t('智能体配置', 'Agent settings')} · {agents.length}
          </button>
          <button type="button" aria-pressed={shared} onClick={() => setShared(true)}>
            <Server size={15} />
            {t('共享登录与运行器', 'Shared sign-in and workers')}
          </button>
        </div>
      )}
      {shared && isSiteAdmin ? (
        <HarnessSettings />
      ) : (
        <>
          <div className="agent-directory-head">
            <p>
              {t(
                '每个智能体独立保存选项。留空的字段沿用运行器或 CLI 默认值。',
                'Each agent has its own settings. Empty fields use worker or CLI defaults.',
              )}
            </p>
            {agents.length > 1 && (
              <input
                type="search"
                aria-label={t('搜索智能体', 'Search agents')}
                placeholder={t('按名称、运行器或模型搜索', 'Search by agent, worker or model')}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            )}
          </div>
          {!visible.length && (
            <p>
              {query
                ? t('没有匹配的智能体。', 'No matching agents.')
                : t(
                    '暂无可编辑的智能体。创建智能体后可在此调整。',
                    'Create an agent to customize it here.',
                  )}
            </p>
          )}
          {visible.map((a) => {
            const worker = workerResources.find((w) => w.address === a.workerAddress);
            const expanded = opened === a.address;
            return (
              <section className="gl-dash-section" key={a.address}>
                <div className="gl-dash-section-head">
                  <div className="agent-label">
                    <Avatar address={a.address} size="sm" />
                    <div>
                      <strong>{a.displayName || a.name}</strong>
                      <div className="agent-note">{a.address}</div>
                    </div>
                  </div>
                  <div className="agent-values">
                    <code>{a.harness}</code>
                    {a.model && <span>{a.model}</span>}
                    {a.reasoningEffort && <span>{a.reasoningEffort}</span>}
                    {a.sandboxMode && <span>{a.sandboxMode}</span>}
                  </div>
                  <button
                    type="button"
                    data-agent={a.name}
                    aria-expanded={expanded}
                    disabled={!worker}
                    onClick={() => setOpened(expanded ? '' : a.address)}
                  >
                    <Settings2 size={14} />
                    {worker
                      ? expanded
                        ? t('收起', 'Collapse')
                        : t('配置', 'Configure')
                      : t('运行器不可用', 'Unavailable')}
                  </button>
                </div>
                {expanded && worker && (
                  <Editor agent={a} worker={worker} close={() => setOpened('')} />
                )}
              </section>
            );
          })}
        </>
      )}
    </div>
  );
}
