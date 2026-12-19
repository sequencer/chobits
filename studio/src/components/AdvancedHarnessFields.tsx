import { useId, useState } from 'react';
import { ChevronDown, Search, RotateCcw, ExternalLink } from 'lucide-react';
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
import type { AgentHarnessConfig, AgentOption } from '../types/models';

const sections = {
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
  const select = isEnum || ['bool', 'enable', 'disable'].includes(field.type);
  const multiline = !select && !['int', 'text'].includes(field.type);
  const list = ['list', 'filenames', 'domains'].includes(field.type);
  const error = fieldError(field, value, zh);
  const props = {
    id,
    name,
    value: String(value ?? ''),
    'aria-describedby': id + '-help',
    'aria-invalid': !!error,
    ref: (el: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement | null) => {
      el?.setCustomValidity(error);
    },
  };
  return (
    <div className={'gl-field-col detail-field' + (multiline ? ' detail-wide' : '')}>
      <div className="detail-label">
        <label className="gl-field-label" htmlFor={id}>
          {title}
        </label>
        {value !== undefined && (
          <button
            type="button"
            className="btn-subtle btn-sm"
            aria-label={t('清除', 'Clear ') + title}
            onClick={() => onChange()}
          >
            <RotateCcw size={12} />
            {t('清除', 'Clear')}
          </button>
        )}
      </div>
      <code>{field.native ?? name}</code>
      {select ? (
        <select
          {...props}
          onChange={(e) => {
            const v = e.currentTarget.value;
            onChange(!v ? undefined : isEnum ? v : v === 'true');
          }}
        >
          <option value="">{t('继承默认值', 'Use default')}</option>
          {isEnum ? (
            field.choices?.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))
          ) : (
            <>
              {field.type !== 'disable' && <option value="true">{t('是', 'Yes')}</option>}
              {field.type !== 'enable' && <option value="false">{t('否', 'No')}</option>}
            </>
          )}
        </select>
      ) : multiline ? (
        <textarea
          {...props}
          rows={field.type === 'schema' ? 6 : field.type === 'prompt' ? 4 : 3}
          maxLength={list ? undefined : field.limit}
          spellCheck={field.type === 'prompt'}
          placeholder={
            field.type === 'schema'
              ? '{"type":"object","properties":{}}'
              : list
                ? t('每行一项', 'One entry per line')
                : t('留空不覆盖', 'Leave blank for no override')
          }
          onChange={(e) => onChange(e.currentTarget.value)}
        />
      ) : field.type === 'int' ? (
        <input
          {...props}
          type="number"
          step={1}
          min={field.min}
          max={field.max}
          placeholder={field.min + ' – ' + field.max}
          onChange={(e) => onChange(e.target.value ? Number(e.target.value) : undefined)}
        />
      ) : (
        <input
          {...props}
          type="text"
          maxLength={field.limit}
          placeholder={t('继承默认值', 'Use default')}
          onChange={(e) => onChange(e.target.value)}
        />
      )}
      <div className="agent-note detail-hint" id={id + '-help'}>
        <span>{error ? <span role="alert">{error}</span> : help}</span>
        {multiline && (
          <span>
            {list
              ? t('最多 ', 'Max ') + field.limit + t(' 行', ' lines')
              : String(value ?? '').length + ' / ' + field.limit}
          </span>
        )}
      </div>
    </div>
  );
}

const matches = (text: string, query: string) =>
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
  const [overrides, setOverrides] = useState(false);
  const [opened, setOpened] = useState<Record<string, boolean>>({ instructions: true });
  const [indexOpen, setIndexOpen] = useState(false);
  const needle = query.trim();
  const count = Object.keys(advanced).length;
  const bytes = new TextEncoder().encode(JSON.stringify(advanced)).length;
  const list = Object.entries(fields[kind]);
  const available = settingIndex[kind];
  const exact = needle && indexedName(kind, needle);
  const visible = list.filter(
    ([key, f]) =>
      (!overrides || advanced[key] !== undefined) &&
      (exact === key || matches([key, f.native, f.zh, f.en, f.section].join(' '), needle)),
  );
  const basic = basicKeys[kind].split(' ');
  const indexed =
    (needle || indexOpen) && !overrides
      ? available.filter(
          (k) =>
            matches(k, needle) &&
            !indexedName(kind, k) &&
            !list.some(([key]) => key.startsWith(k + '.')),
        )
      : [];
  const scopeLabel = (key: string) => {
    if (basic.includes(key)) return t('常用参数', 'Basic settings');
    if (/^(features\.|experimental_|personality$|taskOutputMaxChars$)/.test(key))
      return t('版本或模式限制', 'Version / mode dependent');
    if (
      /^(tui[.]|desktop[.]|editor|colorScheme|voice|vim|altScreen|statusLine|picker|theme|usageIndicators|showTips|runningLightSpeed)/.test(
        key,
      )
    )
      return t('终端或桌面配置', 'Terminal / desktop');
    if (
      /hook|[Cc]redential|[Tt]oken|[Tt]rust|[Pp]roxy|[Ll]ogin|[Aa]uth|[Ss]ecret|[Mm][Cc][Pp]|[Pp]lugin|[Pp]rovider|^env$|^notify$|[Pp]ermissions|[Ss]andbox|[Aa]pi[Kk]ey/.test(
        key,
      )
    )
      return t('凭据或执行策略', 'Credentials / policy');
    if (key === '/v1/instructions') return t('服务端共享指令', 'Server-wide instructions');
    if (key.startsWith('--') || kind === 'meka' || key === 'disableSlashCommands')
      return t('运行模式固定', 'Fixed by adapter mode');
    return t('运行器配置', 'Worker settings');
  };
  const docs =
    kind === 'claude' ? 'https://code.claude.com/docs/en/settings-reference' : harnessDocs[kind];
  const invalid = list.find(([name, f]) => fieldError(f, advanced[name], zh));
  const searchLabel = t('搜索详细参数或原生键名', 'Search detailed settings or native keys');
  return (
    <div
      className="harness-details"
      onInvalidCapture={(e) => {
        const el = e.target as HTMLInputElement;
        setOverrides(false);
        setQuery('');
        const section = fields[kind][el.name]?.section;
        if (section) setOpened({ ...opened, [section]: true });
        requestAnimationFrame(() => el.focus());
      }}
    >
      <div className="detail-toolbar">
        <strong>
          {t('详细参数', 'Detailed settings')} · {list.length}
        </strong>
        <label className="detail-search">
          <Search size={14} />
          <input
            type="search"
            name="filterOptions"
            value={query}
            aria-label={searchLabel}
            placeholder={searchLabel}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') e.preventDefault();
            }}
          />
        </label>
        <button
          type="button"
          className="btn-sm"
          aria-pressed={overrides}
          onClick={() => setOverrides(!overrides)}
        >
          {t('仅看已设置', 'Overrides only')} · {count}
        </button>
      </div>
      {bytes > 96 * 1024 && (
        <span role="alert">
          {t(
            '详细参数合计超过 96 KiB，需缩短后保存。',
            'Reduce detailed settings to 96 KiB before saving.',
          )}
        </span>
      )}
      {invalid && (
        <span role="alert">
          {zh ? invalid[1].zh : invalid[1].en} · {fieldError(invalid[1], advanced[invalid[0]], zh)}
        </span>
      )}
      {Object.entries(sections).map(([section, labels]) => {
        const members = visible.filter(([, f]) => f.section === section);
        if (!members.length) return null;
        const active = members.filter(([key]) => advanced[key] !== undefined).length;
        const open = !!needle || overrides || !!opened[section];
        return (
          <section className="detail-group" key={section}>
            <button
              type="button"
              className="detail-trigger"
              aria-expanded={open}
              data-section={section}
              onClick={() => {
                if (needle || overrides) {
                  setQuery('');
                  setOverrides(false);
                }
                setOpened({ ...opened, [section]: !open });
              }}
            >
              <ChevronDown size={15} />
              {labels[zh ? 0 : 1]}
              {active > 0 && (
                <span>
                  {active} {t('项已设置', 'set')}
                </span>
              )}
              <small>{members.length}</small>
            </button>
            <div className="detail-body" hidden={!open}>
              {section === 'instructions' && (
                <p className="agent-note detail-wide">
                  {kind === 'agy' || kind === 'meka'
                    ? t(
                        '此接口不支持单独替换系统提示词。下面的文字会随每轮用户消息发送。',
                        'This adapter has no per-agent system override. These instructions travel in every user message.',
                      )
                    : t(
                        '系统指令与每轮用户消息独立。',
                        'System instructions are separate from turn messages.',
                      )}
                  {kind === 'codex' &&
                    t(
                      '旧会话保留历史指令。重新连接时会追加当前开发者指令。清空覆盖后可能恢复会话原始提示词。',
                      'History retains earlier instructions. A cold resume appends the current developer message. Clearing an override may restore the original thread prompt.',
                    )}{' '}
                  {t('请勿填写密钥。', 'Keep credentials out of this form.')}
                </p>
              )}
              {section === 'peripheral' && (
                <p className="agent-note detail-wide">
                  {t(
                    '仅影响 Claude 的终端界面，不改变 Studio 的显示。',
                    'Affects the Claude terminal only. Studio has its own display settings.',
                  )}
                </p>
              )}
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
          </section>
        );
      })}
      {!visible.length && !indexed.length && (
        <p className="agent-note">{t('没有符合条件的参数', 'No matching parameters')}</p>
      )}
      {!overrides && (!needle || indexed.length > 0) && (
        <section className="detail-group">
          <button
            type="button"
            className="detail-trigger"
            data-section="index"
            aria-expanded={indexOpen || !!needle}
            onClick={() => {
              setIndexOpen(!indexOpen && !needle);
              setQuery('');
            }}
          >
            <ChevronDown size={15} />
            {t('常用参数与受限选项索引', 'Basic and managed options')}
            <small>{needle || indexOpen ? indexed.length : ''}</small>
          </button>
          {(indexOpen || !!needle) && (
            <div className="native-index">
              <p className="agent-note">
                {t(
                  '常用参数在上方设置。其余键属于运行器、账号策略或当前适配器不支持的选项，无法在此单独覆盖。',
                  'Edit basic settings above. Other keys belong to the worker, account policy or unsupported adapter modes.',
                )}{' '}
                <a href={docs} target="_blank" rel="noreferrer">
                  {t('查看文档', 'Reference')} <ExternalLink size={12} />
                </a>
              </p>
              <ul>
                {indexed.map((k) => (
                  <li key={k}>
                    <code>{k}</code>
                    <span>{scopeLabel(k)}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
