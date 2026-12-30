import { useId, useState } from 'react';
import {
  Accordion,
  AccordionItem,
  Button,
  InlineNotification,
  Link,
  Search,
  Select,
  SelectItem,
  Tag,
  TextArea,
  TextInput,
} from '@carbon/react';
import { Launch, Reset } from '@carbon/icons-react';
import { useI18n } from '../i18n';
import {
  basicKeys,
  editAdvanced,
  fieldError,
  fields,
  indexedName,
  settingIndex,
  type Field,
} from '../lib/advancedHarness';
import { harnessDocs } from '../lib/agentHarness';
import '../styles/carbon-accordion.scss';
import '../styles/carbon-form-controls.scss';
import type { AgentHarnessConfig, AgentOption } from '../types/models';

const SECTIONS: Record<string, [string, string]> = {
  instructions: ['提示词与指令', 'Prompts and instructions'],
  model: ['模型与推理', 'Models and reasoning'],
  context: ['上下文、压缩与记忆', 'Context, compaction and memory'],
  tools: ['工具与技能', 'Tools and skills'],
  sandbox: ['Shell 沙箱', 'Shell sandbox'],
  search: ['搜索范围与位置', 'Search scope and location'],
  agents: ['子智能体与协作', 'Subagents and collaboration'],
  execution: ['执行与审批', 'Execution and approval'],
  output: ['结构化输出', 'Structured output'],
  session: ['会话与超时', 'Session and timeouts'],
  git: ['Git 与署名', 'Git and attribution'],
  peripheral: ['CLI 界面与显示', 'CLI appearance'],
};

function FieldEditor({
  name,
  field,
  zh,
  value,
  onChange,
}: {
  name: string;
  field: Field;
  zh: boolean;
  value?: AgentOption;
  onChange: (value?: AgentOption) => void;
}) {
  const id = useId();
  const t = (cn: string, en: string) => (zh ? cn : en);
  const title = zh ? field.zh : field.en;
  const help = zh ? field.hintZh : field.hintEn;
  const isEnum = field.type === 'enum';
  const isSelect = isEnum || ['bool', 'enable', 'disable'].includes(field.type);
  const isMultiline = !isSelect && !['int', 'text'].includes(field.type);
  const isList = ['list', 'filenames', 'domains'].includes(field.type);
  const error = fieldError(field, value, zh);
  const nativeKey = field.native ?? name;

  const counterText = isMultiline
    ? isList
      ? t('最多 ', 'Max ') + String(field.limit ?? '') + t(' 行', ' lines')
      : `${String(value ?? '').length} / ${field.limit ?? ''}`
    : '';
  const helperLine = [help, counterText].filter(Boolean).join(' · ');

  return (
    <div
      className={`cb-harness-field${isMultiline ? ' is-wide' : ''}`}
      data-field-key={name}
    >
      <div className="cb-harness-field-meta">
        <code className="cb-modal-mono cb-harness-native-key">{nativeKey}</code>
        {value !== undefined ? (
          <Button
            kind="ghost"
            size="sm"
            hasIconOnly
            renderIcon={Reset}
            iconDescription={t('清除 ', 'Clear ') + title}
            onClick={() => onChange(undefined)}
          />
        ) : null}
      </div>

      {isSelect ? (
        <Select
          id={id}
          name={name}
          size="sm"
          labelText={title}
          helperText={helperLine || undefined}
          invalid={Boolean(error)}
          invalidText={error || undefined}
          value={value === undefined ? '' : String(value)}
          onChange={(e) => {
            const v = e.target.value;
            onChange(!v ? undefined : isEnum ? v : v === 'true');
          }}
        >
          <SelectItem value="" text={t('继承默认值', 'Use default')} />
          {isEnum ? (
            field.choices?.map((c) => <SelectItem key={c} value={c} text={c} />)
          ) : (
            <>
              {field.type !== 'disable' ? (
                <SelectItem value="true" text={t('是', 'Yes')} />
              ) : null}
              {field.type !== 'enable' ? (
                <SelectItem value="false" text={t('否', 'No')} />
              ) : null}
            </>
          )}
        </Select>
      ) : isMultiline ? (
        <TextArea
          id={id}
          name={name}
          labelText={title}
          helperText={helperLine || undefined}
          invalid={Boolean(error)}
          invalidText={error || undefined}
          rows={field.type === 'schema' ? 5 : field.type === 'prompt' ? 4 : 3}
          maxLength={isList ? undefined : field.limit}
          value={typeof value === 'string' ? value : ''}
          placeholder={
            field.type === 'schema'
              ? '{"type":"object","properties":{}}'
              : isList
                ? t('每行一项', 'One entry per line')
                : t('留空不覆盖', 'Leave blank for no override')
          }
          onChange={(e) => onChange(e.target.value)}
        />
      ) : field.type === 'int' ? (
        <TextInput
          id={id}
          name={name}
          type="number"
          size="sm"
          labelText={title}
          helperText={helperLine || undefined}
          invalid={Boolean(error)}
          invalidText={error || undefined}
          min={field.min}
          max={field.max}
          step={1}
          value={value === undefined ? '' : String(value)}
          placeholder={`${field.min ?? 0} – ${field.max ?? ''}`}
          onChange={(e) => {
            const raw = e.target.value.trim();
            onChange(raw === '' ? undefined : Number(raw));
          }}
        />
      ) : (
        <TextInput
          id={id}
          name={name}
          size="sm"
          labelText={title}
          helperText={helperLine || undefined}
          invalid={Boolean(error)}
          invalidText={error || undefined}
          maxLength={field.limit}
          value={typeof value === 'string' ? value : ''}
          placeholder={t('继承默认值', 'Use default')}
          onChange={(e) => onChange(e.target.value)}
        />
      )}
    </div>
  );
}

const matches = (text: string, query: string): boolean =>
  text
    .toLowerCase()
    .replace(/[._\s-]/g, '')
    .includes(query.toLowerCase().replace(/[._\s-]/g, ''));

export function AdvancedHarnessFields({
  options,
  change,
}: {
  options: AgentHarnessConfig;
  change: (options: AgentHarnessConfig) => void;
}) {
  const { kind, advanced = {} } = options;
  const zh = useI18n().locale === 'zh-CN';
  const t = (cn: string, en: string) => (zh ? cn : en);
  const [query, setQuery] = useState('');
  const [overridesOnly, setOverridesOnly] = useState(false);

  const needle = query.trim();
  const count = Object.keys(advanced).length;
  const bytes = new TextEncoder().encode(JSON.stringify(advanced)).length;
  const list = Object.entries(fields[kind] ?? {});
  const available = settingIndex[kind] ?? [];
  const exact = needle ? indexedName(kind, needle) : undefined;

  const visible = list.filter(
    ([key, f]) =>
      (!overridesOnly || advanced[key] !== undefined) &&
      (exact === key ||
        matches([key, f.native ?? '', f.zh, f.en, f.section].join(' '), needle)),
  );

  const basic = (basicKeys[kind] ?? '').split(' ').filter(Boolean);
  const indexed = !overridesOnly
    ? available.filter(
        (k) =>
          matches(k, needle) &&
          !indexedName(kind, k) &&
          !list.some(([key]) => key.startsWith(`${k}.`)),
      )
    : [];

  const scopeLabel = (key: string): string => {
    if (basic.includes(key)) return t('常用参数', 'Basic settings');
    if (/^(features\.|experimental_|personality$|taskOutputMaxChars$)/.test(key)) {
      return t('版本或模式限制', 'Version / mode dependent');
    }
    if (
      /^(tui[.]|desktop[.]|editor|colorScheme|voice|vim|altScreen|statusLine|picker|theme|usageIndicators|showTips|runningLightSpeed)/.test(
        key,
      )
    ) {
      return t('终端或桌面配置', 'Terminal / desktop');
    }
    if (
      /hook|[Cc]redential|[Tt]oken|[Tt]rust|[Pp]roxy|[Ll]ogin|[Aa]uth|[Ss]ecret|[Mm][Cc][Pp]|[Pp]lugin|[Pp]rovider|^env$|^notify$|[Pp]ermissions|[Ss]andbox|[Aa]pi[Kk]ey/.test(
        key,
      )
    ) {
      return t('凭据或执行策略', 'Credentials / policy');
    }
    if (key === '/v1/instructions') return t('服务端共享指令', 'Server-wide instructions');
    if (key.startsWith('--') || kind === 'meka' || key === 'disableSlashCommands') {
      return t('运行模式固定', 'Fixed by adapter mode');
    }
    return t('运行器配置', 'Worker settings');
  };

  const docs =
    kind === 'claude' ? 'https://code.claude.com/docs/en/settings-reference' : harnessDocs[kind];
  const invalid = list.find(([name, f]) => fieldError(f, advanced[name], zh));
  const searchLabel = t('搜索详细参数或原生键名', 'Search detailed settings or native keys');

  return (
    <div className="cb-harness-details" data-testid="advanced-harness-fields">
      <div className="cb-harness-toolbar">
        <div className="cb-harness-toolbar-title">
          <strong>{t('详细参数', 'Detailed settings')}</strong>
          <Tag size="sm" type="cool-gray">
            {list.length}
          </Tag>
        </div>

        <div className="cb-harness-toolbar-search">
          <Search
            size="sm"
            labelText={searchLabel}
            placeholder={searchLabel}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onClear={() => setQuery('')}
          />
        </div>

        <Button
          kind={overridesOnly ? 'primary' : 'tertiary'}
          size="sm"
          aria-pressed={overridesOnly}
          onClick={() => setOverridesOnly((prev) => !prev)}
        >
          {t('仅看已设置', 'Overrides only')} ({count})
        </Button>
      </div>

      {bytes > 96 * 1024 ? (
        <InlineNotification
          kind="error"
          lowContrast
          hideCloseButton
          title={t(
            '详细参数合计超过 96 KiB，需缩短后保存。',
            'Reduce detailed settings to 96 KiB before saving.',
          )}
        />
      ) : null}

      {invalid ? (
        <InlineNotification
          kind="error"
          lowContrast
          hideCloseButton
          title={`${zh ? invalid[1].zh : invalid[1].en} · ${fieldError(invalid[1], advanced[invalid[0]], zh)}`}
        />
      ) : null}

      <Accordion align="start" size="sm">
        {Object.entries(SECTIONS).map(([section, labels]) => {
          const members = visible.filter(([, f]) => f.section === section);
          if (!members.length) return null;
          const activeCount = members.filter(([key]) => advanced[key] !== undefined).length;
          const defaultOpen =
            section === 'instructions' || Boolean(needle) || overridesOnly || activeCount > 0;
          return (
            <AccordionItem
              key={`${kind}-${section}-${Boolean(needle)}-${overridesOnly}`}
              open={defaultOpen}
              title={
                <span className="cb-harness-section-title">
                  <span>{labels[zh ? 0 : 1]}</span>
                  {activeCount > 0 ? (
                    <Tag size="sm" type="blue">
                      {activeCount} {t('项已设置', 'set')}
                    </Tag>
                  ) : null}
                  <Tag size="sm" type="cool-gray">
                    {members.length}
                  </Tag>
                </span>
              }
            >
              <div className="cb-harness-section-grid">
                {section === 'instructions' ? (
                  <p className="cb-modal-helper cb-harness-section-note">
                    {kind === 'agy' || kind === 'meka'
                      ? t(
                          '此接口不支持单独替换系统提示词。下面的文字会随每轮用户消息发送。',
                          'This adapter has no per-agent system override. These instructions travel in every user message.',
                        )
                      : t(
                          '系统指令与每轮用户消息独立。',
                          'System instructions are separate from turn messages.',
                        )}
                    {kind === 'codex'
                      ? ' ' +
                        t(
                          '旧会话保留历史指令；冷恢复时会追加当前开发者指令。',
                          'History retains earlier instructions; cold resume appends the current developer message.',
                        )
                      : ''}{' '}
                    {t('请勿在此填写凭据密钥。', 'Keep credentials out of this form.')}
                  </p>
                ) : null}
                {section === 'peripheral' ? (
                  <p className="cb-modal-helper cb-harness-section-note">
                    {t(
                      '仅影响 Claude 的终端界面，不改变 Studio 的显示。',
                      'Affects the Claude terminal only. Studio has its own display settings.',
                    )}
                  </p>
                ) : null}
                {members.map(([key, f]) => (
                  <FieldEditor
                    key={key}
                    name={key}
                    field={f}
                    zh={zh}
                    value={advanced[key]}
                    onChange={(value) => change(editAdvanced(options, key, value))}
                  />
                ))}
              </div>
            </AccordionItem>
          );
        })}

        {!overridesOnly && (!needle || indexed.length > 0) ? (
          <AccordionItem
            key={`${kind}-index-${Boolean(needle)}`}
            open={Boolean(needle) && indexed.length > 0 && visible.length === 0}
            title={
              <span className="cb-harness-section-title">
                <span>{t('常用参数与受限选项索引', 'Basic and managed options')}</span>
                <Tag size="sm" type="cool-gray">
                  {indexed.length}
                </Tag>
              </span>
            }
          >
            <div className="cb-harness-index">
              <p className="cb-modal-helper">
                {t(
                  '常用参数在上方设置。其余键属于运行器、账号策略或当前适配器不支持的选项，无法在此单独覆盖。',
                  'Edit basic settings above. Other keys belong to the worker, account policy or unsupported adapter modes.',
                )}{' '}
                <Link href={docs} target="_blank" rel="noreferrer" renderIcon={Launch}>
                  {t('查看官方文档', 'Reference')}
                </Link>
              </p>
              <ul className="cb-harness-index-list">
                {indexed.map((k) => (
                  <li key={k} className="cb-harness-index-item">
                    <code className="cb-modal-mono">{k}</code>
                    <Tag size="sm" type="cool-gray">
                      {scopeLabel(k)}
                    </Tag>
                  </li>
                ))}
              </ul>
            </div>
          </AccordionItem>
        ) : null}
      </Accordion>

      {!visible.length && !indexed.length ? (
        <p className="cb-modal-helper">{t('没有符合条件的参数', 'No matching parameters')}</p>
      ) : null}
    </div>
  );
}
