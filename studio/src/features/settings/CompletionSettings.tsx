import { useCallback, useEffect, useState } from 'react';
import { Button, Checkbox, Column, Grid, InlineNotification, PasswordInput, TextInput, Tile, Toggle } from '@carbon/react';
import { fetchCompletionProvider, type CompletionProvider } from '../../api/httpClient';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { errMessage } from '../../api/studioHelpers';
import { DropdownField } from '../../components/DropdownField';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { setPhrasePreference, usePhrasePreference } from '../../lib/phraseCompletion';

const deepSeek: CompletionProvider = { baseUrl: 'https://api.deepseek.com/beta', mode: 'completion', model: 'deepseek-flash' };

function ProviderForm({ current, loadAttempt, onNotice, onLoadError }: {
  current: string | null;
  loadAttempt: number;
  onNotice: (notice?: 'failed' | 'saved', detail?: string) => void;
  onLoadError: (detail: string | null) => void;
}) {
  const t = useSliceT(SHELL_MESSAGES);
  const { configureCompletion } = useStudioActions();
  const [config, setConfig] = useState<CompletionProvider | null>(current ? null : deepSeek);
  const [apiKey, setApiKey] = useState('');
  const [noKey, setNoKey] = useState(false);
  const [pending, setPending] = useState(false);
  const [custom, setCustom] = useState(false);

  useEffect(() => {
    if (!current) {
      onLoadError(null);
      return;
    }
    const request = new AbortController();
    onLoadError(null);
    void fetchCompletionProvider(request.signal).then((provider) => {
      if (request.signal.aborted || !provider) return;
      setConfig(provider);
      setCustom(provider.baseUrl !== deepSeek.baseUrl || provider.mode !== deepSeek.mode);
    }).catch((err: unknown) => {
      if (!request.signal.aborted) onLoadError(errMessage(err, t('completionFailed')));
    });
    return () => request.abort();
  }, [current, loadAttempt, onLoadError, t]);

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
    } catch (err) { onNotice('failed', errMessage(err, t('completionFailed'))); }
    finally { setPending(false); }
  };

  const canSave = config && config.baseUrl.trim() && config.model.trim() && (noKey || apiKey.trim());
  return <>
    {config && <>
      <DropdownField id="completion-preset" label={t('completionPreset')} disabled={pending}
        value={custom ? 'custom' : 'deepseek'}
        options={[['deepseek', 'DeepSeek'], ['custom', t('completionCustom')]]}
        onChange={(preset) => {
          const next = preset === 'custom';
          if (next === custom) return;
          setCustom(next);
          setApiKey('');
          setNoKey(false);
          setConfig(next ? { mode: 'completion', baseUrl: '', model: '' } : deepSeek);
        }} />
      {custom && <>
        <DropdownField<CompletionProvider['mode']> id="completion-mode" label={t('completionMode')}
          disabled={pending} value={config.mode}
          options={[['completion', t('completionText')], ['chat', t('completionChat')]]}
          onChange={(mode) => setConfig({ ...config, mode })} />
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
  const [errorDetail, setErrorDetail] = useState<string>();
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const handleNotice = useCallback((next?: 'saved' | 'failed', detail?: string) => {
    setNotice(next);
    setErrorDetail(next === 'failed' ? detail : undefined);
    if (next === 'saved') setLoadError(null);
  }, []);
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
              onToggle={(next) => {
                try { setPhrasePreference(viewer, next); }
                catch (err) { handleNotice('failed', errMessage(err, t('completionFailed'))); }
              }} />
          )}
          {admin && (
            <ProviderForm
              key={current ?? ''}
              current={current}
              loadAttempt={loadAttempt}
              onNotice={handleNotice}
              onLoadError={setLoadError}
            />
          )}
          {admin && loadError && (
            <div className="cb-inline-flex">
              <InlineNotification
                lowContrast
                kind="error"
                title={t('completionFailed')}
                subtitle={loadError}
                onCloseButtonClick={() => setLoadError(null)}
              />
              <Button kind="ghost" size="sm" onClick={() => setLoadAttempt((n) => n + 1)}>
                {t('panelErrorBoundaryRetryBtn')}
              </Button>
            </div>
          )}
          {notice && (
            <InlineNotification
              lowContrast
              kind={notice === 'saved' ? 'success' : 'error'}
              title={notice === 'saved' ? t('completionSaved') : t('completionFailed')}
              subtitle={notice === 'failed' ? errorDetail : undefined}
              onCloseButtonClick={() => handleNotice(undefined)}
            />
          )}
        </Tile>
      </Column>
    </Grid>
  );
}
