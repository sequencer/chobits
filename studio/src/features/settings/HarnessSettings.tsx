import { useEffect, useRef, useState } from 'react';
import { ExternalLink, LogIn, RefreshCw, Settings2 } from 'lucide-react';
import {
  listHarnesses,
  updateHarness,
  type Harness,
  type HarnessAction,
  type HarnessConfig,
} from '../../api/harnesses';
import { useI18n } from '../../i18n';

const names = { codex: 'Codex', agy: 'Antigravity', claude: 'Claude Code', meka: 'Meka' };
const efforts = {
  codex: ['none', 'minimal', 'low', 'medium', 'high', 'xhigh'],
  agy: ['none', 'low', 'medium', 'high', 'xhigh', 'max'],
  claude: ['low', 'medium', 'high', 'xhigh', 'max'],
  meka: ['none', 'low', 'medium', 'high', 'xhigh', 'max'],
};

function useText() {
  const { locale } = useI18n();
  return (zh: string, en: string) => (locale === 'zh-CN' ? zh : en);
}

export function HarnessSettings() {
  const t = useText();
  const [items, setItems] = useState<Harness[]>();
  const [failed, setFailed] = useState(false);
  const generation = useRef(0);
  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const load = async () => {
      const gen = generation.current;
      let delay = 3000;
      try {
        const data = await listHarnesses();
        if (stopped || gen !== generation.current) return;
        setItems(data.items);
        setFailed(false);
        if (data.items.some((h) => h.online && (h.busy || h.applied !== h.revision))) delay = 800;
      } catch {
        if (!stopped) setFailed(true);
      } finally {
        if (!stopped) timer = setTimeout(load, delay);
      }
    };
    void load();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);
  return (
    <div className="harness-settings">
      <p>
        {t(
          '站点共享配置。登录会影响此运行器上的所有智能体。任务结束后应用变更，凭据由运行器所在机器管理。',
          'Site-wide settings. Signing in affects all agents using this harness. Changes apply after running tasks finish. Credentials stay on the worker.',
        )}
      </p>
      {failed && <p role="alert">{t('连接中断，正在重试…', 'Connection lost. Retrying…')}</p>}
      {!failed && !items && <p>{t('正在获取运行器…', 'Loading harnesses…')}</p>}
      {!failed && items?.length === 0 && (
        <p>
          {t(
            '暂无已连接的运行器。请确认 worker 已升级并开启控制接口。',
            'No harnesses connected. Check the worker version and control channel.',
          )}
        </p>
      )}
      {items?.map((h) => (
        <HarnessCard
          key={h.harness + '/' + h.kind}
          h={h}
          disconnected={failed}
          changed={(next) => {
            generation.current++;
            setItems((prev) => prev?.map((item) => (item.harness === next.harness ? next : item)));
          }}
        />
      ))}
    </div>
  );
}

function HarnessCard({
  h,
  changed,
  disconnected,
}: {
  h: Harness;
  changed: (next: Harness) => void;
  disconnected: boolean;
}) {
  const t = useText();
  const [sending, setSending] = useState(false);
  const [error, setError] = useState('');
  const [draft, setDraft] = useState<{ revision: number; settings: HarnessConfig }>();
  const send = async (action: HarnessAction) => {
    setSending(true);
    setError('');
    try {
      const result = await updateHarness(h.harness, action);
      changed(result);
      if (action.op === 'save') setDraft(undefined);
    } catch (e) {
      const status = e instanceof Error ? e.message : '';
      setError(
        status === '409'
          ? t(
              '配置或登录状态已变更，请核对后重试。',
              'Configuration or sign-in changed. Review and retry.',
            )
          : status === '400'
            ? t('请检查输入的值和可用选项。', 'Check input values and available options.')
            : t(
                '操作失败，请检查连接和管理员权限。',
                'Action failed. Check connection and admin access.',
              ),
      );
    } finally {
      setSending(false);
    }
  };
  const auth = {
    signedOut: t('未登录', 'Signed out'),
    ready: t('已登录', 'Signed in'),
    environment: t('已配置外部凭据', 'External credentials'),
    anonymous: t('未配置令牌', 'No token set'),
    error: t('无法检查', 'Check failed'),
    missingCredential: t('凭据别名不可用', 'Missing credential alias'),
  };
  const phases = {
    queued: h.active
      ? t('等待现有任务结束', 'Waiting for active tasks')
      : t('等待运行器响应', 'Queued'),
    starting: t('正在启动…', 'Starting…'),
    waiting: t('等待授权', 'Waiting for authorization'),
    submitted: t('正在验证…', 'Verifying…'),
    done: t('操作完成', 'Completed'),
    failed: t(
      '操作失败，请重新检查登录状态和 CLI 配置。',
      'Action failed. Check the CLI and login status.',
    ),
    expired: t('已过期，请重新开始。', 'Expired. Start again.'),
  };
  const job = h.job;
  const locked = h.busy || sending || !h.online || disconnected;
  const pending = h.applied !== h.revision;
  return (
    <section className="gl-dash-section">
      <div className="gl-dash-section-head">
        <div className="gl-dash-section-title">
          {names[h.kind]} <code>{h.harness}</code>
        </div>
        <span
          className="harness-state"
          data-ready={h.online && ['ready', 'environment'].includes(h.auth)}
        >
          {h.online ? auth[h.auth] : t('离线', 'Offline')}
        </span>
      </div>
      <div className="harness-body">
        <div className="harness-row">
          <span className="mono">{h.worker}</span>
          <span>
            {h.active} {t('个任务运行中', 'active')}
          </span>
          <span>
            v{h.revision} ·{' '}
            {pending
              ? t('等待应用', 'Pending')
              : h.settings.paused
                ? t('已暂停', 'Paused')
                : t('已应用', 'Applied')}
          </span>
          {h.settings.model && <code>{h.settings.model}</code>}
        </div>
        <div className="harness-row">
          {h.kind !== 'meka' && (
            <>
              <button
                className="btn-confirm"
                disabled={locked}
                onClick={() => send({ op: 'login' })}
              >
                <LogIn size={14} />
                {h.kind === 'codex' ? t('设备码登录', 'Device sign-in') : t('登录', 'Sign in')}
              </button>
              {h.kind === 'claude' && (
                <button disabled={locked} onClick={() => send({ op: 'console' })}>
                  Claude Console
                </button>
              )}
              <button
                disabled={locked || h.auth === 'signedOut'}
                onClick={() => {
                  if (
                    window.confirm(
                      t(
                        '退出此运行器的 CLI 登录？所有共享此登录的智能体都会受到影响。',
                        'Sign out of the CLI for every agent sharing this login?',
                      ),
                    )
                  )
                    void send({ op: 'logout' });
                }}
              >
                {t('退出登录', 'Sign out')}
              </button>
            </>
          )}
          <button disabled={locked} onClick={() => send({ op: 'refresh' })}>
            <RefreshCw size={13} />
            {t('检查状态', 'Check status')}
          </button>
          <button
            aria-expanded={!!draft}
            disabled={!!draft || locked}
            onClick={() => setDraft({ revision: h.revision, settings: { ...h.settings } })}
          >
            <Settings2 size={14} />
            {t('配置', 'Configure')}
          </button>
        </div>
        {h.kind === 'meka' ? (
          <p>
            {t(
              'Meka 通过 HTTP 令牌连接。可在配置中选择 worker 上的令牌别名。',
              'Meka uses HTTP tokens. Choose a worker token alias under Configure.',
            )}
          </p>
        ) : (
          h.auth === 'environment' && (
            <p>
              {t(
                '检测到外部凭据。CLI 登录和退出不会清除环境变量。',
                'External credentials detected. Signing in or out does not remove environment variables.',
              )}
            </p>
          )
        )}
        {error && <p role="alert">{error}</p>}
        {h.busy && !job && (
          <p>{t('其他管理员正在操作。', 'Another administrator is working on this harness.')}</p>
        )}
        {job && !disconnected && (
          <div key={job.id} className="harness-action">
            <div className="harness-row">
              <strong role="status">{phases[job.phase]}</strong>
              {h.busy && (
                <button disabled={sending} onClick={() => send({ op: 'cancel', id: job.id })}>
                  {t('取消', 'Cancel')}
                </button>
              )}
            </div>
            {job.phase === 'waiting' && job.url && (
              <>
                <a
                  href={job.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  referrerPolicy="no-referrer"
                >
                  {t('打开官方授权页', 'Open sign-in page')} <ExternalLink size={13} />
                </a>
                {job.deviceCode ? (
                  <p>
                    {t(
                      '只在你发起的官方登录页输入设备码',
                      'Enter on the official sign-in page you opened',
                    )}{' '}
                    <code>{job.deviceCode}</code>
                  </p>
                ) : (
                  <form
                    className="harness-row"
                    onSubmit={(e) => {
                      e.preventDefault();
                      const field = e.currentTarget.elements.namedItem('code') as HTMLInputElement;
                      const code = field.value.trim();
                      field.value = '';
                      if (code) void send({ op: 'submit', id: job.id, code });
                    }}
                  >
                    <input
                      type="password"
                      autoComplete="off"
                      required
                      maxLength={2048}
                      name="code"
                      aria-label={t('一次性授权码', 'One-time code')}
                      placeholder={t('仅粘贴一次性授权码', 'One-time code only')}
                    />
                    <button disabled={sending} type="submit">
                      {t('提交给 CLI', 'Send to CLI')}
                    </button>
                  </form>
                )}
                <p>
                  {t(
                    '登录请求 5 分钟后失效。请勿提交密码、API 密钥或令牌。',
                    'Expires in 5 minutes. Never paste a password, API key or token.',
                  )}
                </p>
              </>
            )}
          </div>
        )}
        {draft && (
          <ConfigEditor
            h={h}
            value={draft.settings}
            stale={draft.revision !== h.revision}
            disabled={locked}
            change={(settings) => setDraft({ ...draft, settings })}
            close={() => setDraft(undefined)}
            save={() => send({ op: 'save', ...draft })}
          />
        )}
      </div>
    </section>
  );
}

function ConfigEditor({
  h,
  value,
  change,
  stale,
  disabled,
  close,
  save,
}: {
  h: Harness;
  value: HarnessConfig;
  stale: boolean;
  disabled: boolean;
  change: (cfg: HarnessConfig) => void;
  close: () => void;
  save: () => void;
}) {
  const t = useText();
  const inherit = t('沿用运行器默认值', 'Worker default');
  const text = (key: 'model' | 'agyAgent' | 'profile', label: string) => (
    <label>
      {label}
      <input
        maxLength={128}
        pattern="[A-Za-z0-9_.:@+\/][A-Za-z0-9_.:@+\/\-]*"
        value={value[key] ?? ''}
        placeholder={inherit}
        onChange={(e) => change({ ...value, [key]: e.target.value || null })}
      />
    </label>
  );
  const number = (
    key: 'concurrency' | 'warmSessions' | 'idleSeconds',
    label: string,
    min: number,
    max: number,
  ) => (
    <label>
      {label}
      <input
        type="number"
        min={min}
        max={max}
        placeholder={h.defaults ? inherit + ' · ' + h.defaults[key] : inherit}
        value={value[key] ?? ''}
        onChange={(e) =>
          change({ ...value, [key]: e.target.value ? Number(e.target.value) : null })
        }
      />
    </label>
  );
  const select = (
    key: 'effort' | 'permissionCap' | 'credential',
    label: string,
    options: string[],
  ) => (
    <label>
      {label}
      <select
        value={value[key] ?? ''}
        onChange={(e) => change({ ...value, [key]: e.target.value || null })}
      >
        <option value="">{inherit}</option>
        {value[key] && !options.includes(value[key]) && (
          <option value={value[key]} disabled>
            {value[key]} · {t('不可用', 'Unavailable')}
          </option>
        )}
        {options.map((v) => (
          <option key={v}>{v}</option>
        ))}
      </select>
    </label>
  );
  return (
    <form
      className="harness-editor"
      onSubmit={(e) => {
        e.preventDefault();
        save();
      }}
    >
      <p>
        {t(
          '模型和推理强度仅补充未指定的值。权限上限只能收紧已有授权。留空可恢复默认值。',
          'Model and effort fill in missing values. The permission cap only restricts access. Clear a field to inherit.',
        )}
      </p>
      <fieldset disabled={disabled || stale}>
        {text('model', t('默认模型', 'Default model'))}
        {select('effort', t('默认推理强度', 'Default reasoning effort'), efforts[h.kind])}
        {select('permissionCap', t('权限上限', 'Permission cap'), [
          'read-only',
          'workspace-write',
          'full-access',
        ])}
        {number('concurrency', t('并发任务数', 'Concurrent tasks'), 1, 64)}
        {(h.kind === 'codex' || h.kind === 'claude') && (
          <>
            {number(
              'warmSessions',
              t('保留会话数（0 关闭）', 'Warm sessions (0 disables)'),
              0,
              128,
            )}
            {number('idleSeconds', t('空闲超时（秒）', 'Idle timeout (s)'), 1, 86400)}
          </>
        )}
        {h.kind === 'agy' && text('agyAgent', t('Antigravity 智能体', 'Antigravity agent'))}
        {h.kind === 'meka' && (
          <>
            {text('profile', t('新会话配置名', 'New session profile'))}
            {select('credential', t('令牌别名', 'Token alias'), h.aliases)}
          </>
        )}
      </fieldset>
      <label className="harness-row">
        <input
          type="checkbox"
          checked={value.paused}
          disabled={disabled || stale}
          onChange={(e) => change({ ...value, paused: e.target.checked })}
        />
        {t('暂停领取新任务', 'Pause new tasks')}
      </label>
      {stale && (
        <p role="alert">
          {t('配置已更新，请关闭后重新编辑。', 'Settings changed. Close and reopen the editor.')}
        </p>
      )}
      <div className="harness-row">
        <button type="submit" className="btn-confirm" disabled={disabled || stale}>
          {t('保存并应用', 'Save and apply')}
        </button>
        <button type="button" onClick={close}>
          {t('取消', 'Cancel')}
        </button>
        <button
          type="button"
          className="btn-subtle"
          disabled={disabled || stale}
          onClick={() =>
            change({
              paused: false,
              model: null,
              effort: null,
              permissionCap: null,
              concurrency: null,
              warmSessions: null,
              idleSeconds: null,
              agyAgent: null,
              profile: null,
              credential: null,
            })
          }
        >
          {t('恢复默认值', 'Restore defaults')}
        </button>
      </div>
    </form>
  );
}
