import { useEffect, useState } from 'react';
import { Column, Grid, InlineNotification, Tile, Toggle } from '@carbon/react';
import { previewApi, type PreviewCatalog } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { PREVIEW_MESSAGES } from '../../i18n/previewMessages';

export function PreviewSettings() {
  const { locale } = useI18n();
  const live = useStudioSelector((s) => s.isLiveSession && s.previewsConfigured);
  const t = useSliceT(PREVIEW_MESSAGES);
  const [catalog, setCatalog] = useState<PreviewCatalog>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    if (!live) return;
    const controller = new AbortController();
    void previewApi.catalog(controller.signal).then(setCatalog).catch((err) => {
      if (!controller.signal.aborted) setError(formatServiceErrorMessage(err, locale));
    });
    return () => controller.abort();
  }, [live, locale]);
  async function toggle(id: string, enabled: boolean) {
    setBusy(true);
    setError('');
    try {
      await previewApi.enable(id, enabled);
      setCatalog(await previewApi.catalog());
    } catch (err) { setError(formatServiceErrorMessage(err, locale)); }
    finally { setBusy(false); }
  }
  if (!catalog?.installed && !error) return null;
  return <Grid fullWidth className="cb-grid-default">
    <Column sm={4} md={8} lg={16}>
      <Tile className="cb-settings-card">
        <div>
          <h2 className="cb-section-title">{t('admin')}</h2>
          <p className="cb-section-subtitle">{t('adminHelp')}</p>
        </div>
        {catalog?.plugins.map(({ manifest, enabled }) =>
          <Toggle key={manifest.id} id={`preview-plugin-${manifest.id}`} disabled={busy}
            toggled={enabled} labelText={`${manifest.name} · ${manifest.version}`}
            labelA={t('off')} labelB={t('on')} onToggle={(value) => void toggle(manifest.id, value)} />)}
        {error && <InlineNotification lowContrast kind="error" title={t('error')} subtitle={error} hideCloseButton />}
      </Tile>
    </Column>
  </Grid>;
}
