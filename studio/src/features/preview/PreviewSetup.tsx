import { useContext, useEffect, useState } from 'react';
import { Checkbox, InlineNotification, Layer, Modal, PasswordInput, Stack, TextArea, TextInput } from '@carbon/react';
import { previewApi, type PreviewInputs, type PreviewPlugin } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useI18n, useSliceT } from '../../i18n';
import { PREVIEW_MESSAGES } from '../../i18n/previewMessages';
import { remember, type HistoryEntry } from './history';
import { LIMIT, useSessions, type PreviewSessions, type Session } from './PreviewSessions';
import { Replacement } from './Replacement';
import { StaticPreviewContext } from './StaticPreviewContext';
import '../../styles/carbon-modal.scss';

export function PreviewSetup({ sessions, label, threadId, plugin, entry, close, opened }: {
  sessions: PreviewSessions; label: string; threadId: string; plugin: PreviewPlugin; entry?: HistoryEntry;
  close: () => void; opened: (id: string, saved?: HistoryEntry) => void;
}) {
  const { locale, tc } = useI18n();
  const isStatic = Boolean(useContext(StaticPreviewContext));
  const t = useSliceT(PREVIEW_MESSAGES);
  const [name, setName] = useState(entry?.name ?? plugin.name);
  const [values, setValues] = useState<PreviewInputs>(() => Object.fromEntries(plugin.inputs.map((field) => {
    const saved = field.type === 'secret' ? undefined : entry?.inputs[field.id];
    return [field.id, saved ?? field.default ?? (field.type === 'files' ? [] : field.type === 'boolean' ? false : '')];
  })));
  const [save, setSave] = useState(Boolean(entry));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [paths, setPaths] = useState<string[]>([]);
  useEffect(() => {
    if (!plugin.inputs.some((f) => f.type === 'files' || f.type === 'file')) return;
    let active = true;
    void previewApi.files(threadId).then((next) => {
      if (active) setPaths(next);
    }).catch((e) => {
      if (active) setError(formatServiceErrorMessage(e, locale));
    });
    return () => { active = false; };
  }, [threadId, plugin, locale]);
  const { items } = useSessions(sessions);
  const [replace, choose] = useState<Session>();
  const full = items.length >= LIMIT;
  const valid = (!full || (replace && items.includes(replace))) && name.trim() && plugin.inputs.every(({ id, optional, type }) =>
    optional || type === 'boolean' || String(values[id]).trim());
  async function submit() {
    if (!valid || busy) return;
    setError('');
    setBusy(true);
    const inputs = Object.fromEntries(Object.entries(values).map(([key, value]) =>
      [key, Array.isArray(value) ? value.map((s) => s.trim()).filter(Boolean) : value]));
    try {
      const result = await sessions.open(threadId, label, async () => ({
        ...await previewApi.launch(threadId, plugin.id, name.trim(), inputs),
        plugin: plugin.id, name: name.trim(),
      }), replace, { busy: t('busy'), limit: t('limit') });
      opened(result.id, save ? remember(plugin, name.trim(), inputs, entry) : undefined);
    } catch (e) { setError(formatServiceErrorMessage(e, locale)); setBusy(false); }
  }
  return <Modal open size="sm" modalHeading={plugin.name} onRequestClose={() => { if (!busy) close(); }}
    onRequestSubmit={() => void submit()} primaryButtonDisabled={!valid || busy}
    primaryButtonText={busy ? t('starting') : full ? t('replace') : t('start')} secondaryButtonText={tc('cancel')}>
    <Layer><Stack gap={5}>
      <TextInput id="preview-name" data-modal-primary-focus labelText={t('name')} value={name}
        maxLength={48} disabled={busy} onChange={(e) => setName(e.target.value)} />
      {plugin.inputs.map((field) => {
        const { id, type } = field;
        const value = values[id];
        const update = (next: PreviewInputs[string]) => setValues({ ...values, [id]: next });
        const props = { id: 'preview-' + id, disabled: busy, labelText: field.label + (field.optional ? ` (${t('optional')})` : '') };
        if (type === 'boolean') return <Checkbox key={id} {...props} checked={value === true} onChange={(_, { checked }) => update(checked)} />;
        if (type === 'secret') return <PasswordInput key={id} {...props} autoComplete="new-password" value={String(value)} onChange={(e) => update(e.target.value)} />;
        const choices = paths.filter((p) => !field.extensions.length || field.extensions.some((ext) => p.toLowerCase().endsWith(ext)));
        if (type === 'files' && Array.isArray(value)) return <div key={id}>
          <TextArea {...props} rows={3} helperText={t('files')} value={value.join('\n')} onChange={(e) => update(e.target.value.split('\n'))} />
          {choices.length > 0 && <div className="cb-preview-files" role="group" aria-label={t('choose')}>
            {choices.map((path, i) => <Checkbox id={`${props.id}-${i}`} key={path} labelText={path} disabled={busy}
              checked={value.includes(path)} onChange={(_, { checked }) => update(checked ? [...value.filter(Boolean), path] : value.filter((v) => v !== path))} />)}
          </div>}
        </div>;
        return <div key={id}>
          <TextInput {...props} value={String(value)} autoComplete="off" onChange={(e) => update(e.target.value)}
            list={type === 'file' ? props.id + '-paths' : undefined} />
          {type === 'file' && <datalist id={props.id + '-paths'}>{choices.map((p) => <option key={p} value={p} />)}</datalist>}
        </div>;
      })}
      <Checkbox id="preview-remember" checked={save} disabled={busy} labelText={t('save')} onChange={(_, { checked }) => setSave(checked)} />
      <p className="cb-preview-hint">{t(isStatic ? 'demoWarning' : 'warning')}</p>
      {full && <Replacement items={items} selected={replace} choose={choose} />}
      {error && <InlineNotification lowContrast kind="error" title={t('error')} subtitle={error} hideCloseButton />}
    </Stack></Layer>
  </Modal>;
}
