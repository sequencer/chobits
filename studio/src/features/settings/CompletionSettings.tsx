import { useEffect, useState } from 'react';
import { Button, Checkbox, Column, Grid, InlineNotification, PasswordInput, Select, SelectItem, TextInput, Tile, Toggle } from '@carbon/react';
import { fetchCompletionProvider, type CompletionProvider } from '../../api/httpClient';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { setPhrasePreference, usePhrasePreference } from '../../lib/phraseCompletion';

const deepSeek: CompletionProvider = { baseUrl: 'https://api.deepseek.com/beta', mode: 'completion', model: 'deepseek-flash' };

function ProviderForm({ current, onNotice }: {
  current: string | null;
  onNotice: (notice?: 'failed' | 'saved') => void;
}) {
  const t = useSliceT(SHELL_MESSAGES);
  const { configureCompletion } = useStudioActions();
  const [config, setConfig] = useState<CompletionProvider | null>(current ? null : deepSeek);
  const [apiKey, setApiKey] = useState('');
  const [noKey, setNoKey] = useState(false);
  const [pending, setPending] = useState(false);
  const [custom, setCustom] = useState(false);

  useEffect(() => {
    if (!current) return;
    const request = new AbortController();
    void fetchCompletionProvider(request.signal).then((provider) => {
      if (request.signal.aborted || !provider) return;
      setConfig(provider);
      setCustom(provider.baseUrl !== deepSeek.baseUrl || provider.mode !== deepSeek.mode);
    }).catch(() => { if (!request.signal.aborted) onNotice('failed'); });
    return () => request.abort();
  }, [current, onNotice]);

  const save = async (enable: boolean) => {
    if (enable && !config) return;
    setPending(true);
    onNotice();
    try {
      await configureCompletion(enable && config
        ? { action: 'enable', mode: config.mode, baseUrl: config.baseUrl.trim(), model: config.model.trim(), apiKey: noKey ? '' : apiKey.trim() }
        : { action: 'disable' });
      setApiKey('');
      onNotice('saved');
    } catch { onNotice('failed'); }
    finally { setPending(false); }
  };

  const canSave = config && config.baseUrl.trim() && config.model.trim() && (noKey || apiKey.trim());
  return <>
    {config && <>
      <Select id="completion-preset" labelText={t('completionPreset')} disabled={pending}
        value={custom ? 'custom' : 'deepseek'} onChange={(event) => {
          const next = event.target.value === 'custom';
          setCustom(next);
          setApiKey('');
          setNoKey(false);
          setConfig(next ? { mode: 'completion', baseUrl: '', model: '' } : deepSeek);
        }}>
        <SelectItem value="deepseek" text="DeepSeek" />
        <SelectItem value="custom" text={t('completionCustom')} />
      </Select>
      {custom && <>
        <Select id="completion-mode" labelText={t('completionMode')} disabled={pending} value={config.mode}
          onChange={(event) => setConfig({ ...config, mode: event.target.value === 'chat' ? 'chat' : 'completion' })}>
          <SelectItem value="completion" text={t('completionText')} />
          <SelectItem value="chat" text={t('completionChat')} />
        </Select>
        <TextInput id="completion-url" labelText={t('completionUrl')} value={config.baseUrl}
          placeholder="https://example.com/v1" helperText={t('completionUrlHint')} disabled={pending}
          onChange={(event) => { setConfig({ ...config, baseUrl: event.target.value }); setApiKey(''); }} />
      </>}
      <TextInput id="completion-model" labelText={t('completionModel')} value={config.model} disabled={pending}
        onChange={(event) => setConfig({ ...config, model: event.target.value })} />
      {custom && <Checkbox id="completion-no-key" labelText={t('completionNoKey')} disabled={pending}
        checked={noKey} onChange={(_, { checked }) => { setNoKey(checked); setApiKey(''); }} />}
      {!noKey && <PasswordInput id="completion-api-key" labelText={t('completionKey')} autoComplete="new-password"
        disabled={pending} value={apiKey} onChange={(event) => setApiKey(event.target.value)} />}
    </>}
    <div className="cb-section-actions cb-completion-actions">
      <Button size="sm" disabled={pending || !canSave} onClick={() => void save(true)}>
        {current ? t('completionUpdate') : t('completionEnable')}
      </Button>
      {current && <Button kind="danger--tertiary" size="sm" disabled={pending} onClick={() => void save(false)}>
        {t('completionRemove')}
      </Button>}
    </div>
  </>;
}

export function CompletionSettings({ viewer, admin }: { viewer: string; admin: boolean }) {
  const t = useSliceT(SHELL_MESSAGES);
  const current = useStudioSelector((s) => s.completionModel);
  const enabled = usePhrasePreference(viewer);
  const [notice, setNotice] = useState<'saved' | 'failed'>();
  if (current === undefined || (!admin && !current)) return null;
  return (
    <Grid fullWidth className="cb-grid-default">
      <Column sm={4} md={8} lg={16}>
        <Tile className="cb-settings-card">
          <div>
            <h2 className="cb-section-title">{t('completionTitle')}</h2>
            <p className="cb-section-subtitle">{current ? t('completionActive', { model: current }) : t('completionInactive')}</p>
            <p className="cb-section-subtitle">{t('completionPrivacy')}</p>
          </div>
          {current && (
            <Toggle id="completion-browser" labelText={t('completionBrowser')} toggled={enabled}
              labelA={t('completionOff')} labelB={t('completionOn')}
              onToggle={(next) => { try { setPhrasePreference(viewer, next); } catch { setNotice('failed'); } }} />
          )}
          {admin && <ProviderForm key={current ?? ''} current={current} onNotice={setNotice} />}
          {notice && <InlineNotification lowContrast kind={notice === 'saved' ? 'success' : 'error'}
            title={notice === 'saved' ? t('completionSaved') : t('completionFailed')} onCloseButtonClick={() => setNotice(undefined)} />}
        </Tile>
      </Column>
    </Grid>
  );
}
