import { useEffect, useState } from 'react';
import { Button, InlineNotification, Layer, TextInput, Tile } from '@carbon/react';
import {
  disconnectProjectRepository, fetchProjectRepository, saveProjectRepository, testProjectRepository,
  type RepositoryConfig,
} from '../../api/httpClient';
import { useStudioSelector } from '../../api/studioContext';
import { DropdownField } from '../../components/DropdownField';
import { useSliceT } from '../../i18n';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';

const initial: RepositoryConfig = { repoUrl: '', baseRef: '', auth: 'none', secretId: null, username: '', shallow: true };

export function RepositorySettings({ project }: { project: string }) {
  const t = useSliceT(REPOSITORY_MESSAGES);
  const secrets = useStudioSelector((s) => s.secrets);
  const [config, setConfig] = useState(initial);
  const [branches, setBranches] = useState<string[]>([]);
  const [connected, setConnected] = useState(false);
  const [editing, setEditing] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(true);
  const [notice, setNotice] = useState<'tested' | 'saved'>();
  const [error, setError] = useState('');
  const [reload, setReload] = useState(0);
  useEffect(() => {
    const request = new AbortController();
    void fetchProjectRepository(project, request.signal).then((result) => {
      if (request.signal.aborted || !result) return;
      const { branches, ...settings } = result;
      setConfig({ ...initial, ...settings });
      setBranches(branches);
      setConnected(true);
      setEditing(true);
    }).catch(() => { if (!request.signal.aborted) setError(t('loadError')); })
      .finally(() => { if (!request.signal.aborted) setBusy(false); });
    return () => request.abort();
  }, [project, reload, t]);

  const change = (patch: Partial<RepositoryConfig>) => {
    setConfig({ ...config, ...patch });
    setConfirm(false);
    setError('');
    setNotice(undefined);
  };
  const run = async (operation: 'test' | 'save' | 'disconnect') => {
    setBusy(true);
    setError('');
    setNotice(undefined);
    try {
      if (operation === 'disconnect') {
        await disconnectProjectRepository(project);
        setConfig(initial);
        setBranches([]);
        setConnected(false);
        setEditing(false);
        setConfirm(false);
      } else {
        const request = operation === 'test' ? testProjectRepository : saveProjectRepository;
        const result = await request(project, config);
        setBranches(result.branches);
        setConfig({ ...config, baseRef: result.branches.includes(result.baseRef) ? result.baseRef : '' });
        setNotice(operation === 'test' ? 'tested' : 'saved');
        if (operation === 'save') setConnected(true);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally { setBusy(false); }
  };
  const httpsAuth = config.auth === 'password' || config.auth === 'token';
  const canSubmit = !busy && config.repoUrl.trim() && (!httpsAuth || config.username.trim())
    && (config.auth === 'none' || secrets.some((s) => s.id === config.secretId && !s.needsUpdate));
  return (
    <Tile className="cb-wb-card">
      <h2 className="cb-wb-card-title">{t('title')}</h2>
      <p className="cb-wb-helper">{t('sharing')}</p>
      {!editing && !error && <Button size="sm" kind="tertiary" disabled={busy} onClick={() => setEditing(true)}>{t('connect')}</Button>}
      {!editing && error && <Button size="sm" disabled={busy} onClick={() => { setBusy(true); setError(''); setReload(reload + 1); }}>{t('retry')}</Button>}
      {editing && <Layer withBackground>
        <div className="cb-wb-stack">
          <TextInput id="repo-url" labelText={t('url')} helperText={t('urlHint')} disabled={busy}
            value={config.repoUrl} placeholder="https://git.example.org/team/project.git"
            onChange={(e) => { setBranches([]); change({ repoUrl: e.target.value, secretId: null, baseRef: '' }); }} />
          <DropdownField<RepositoryConfig['auth']> id="repo-auth" label={t('auth')} value={config.auth} disabled={busy}
            options={[['none', t('none')], ['token', t('token')], ['password', t('password')], ['sshKey', t('sshKey')]]}
            onChange={(auth) => change({ auth, username: auth === 'token' ? 'oauth2' : '', secretId: null })} />
          {httpsAuth && <TextInput id="repo-username" labelText={t('username')} disabled={busy} value={config.username}
            onChange={(e) => change({ username: e.target.value })} />}
          {config.auth !== 'none' && <>
            <DropdownField id="repo-secret" label={t('secret')} value={config.secretId ?? ''} disabled={busy}
              options={[['', t('selectSecret')], ...secrets.map((s): [string, string, boolean] => [s.id, s.name, s.needsUpdate])]}
              helperText={t('secretHint')} onChange={(id) => change({ secretId: id || null })} />
            {config.auth === 'sshKey' && <p className="cb-wb-helper">{t('sshHint')}</p>}
          </>}
          <DropdownField id="repo-branch" label={t('branch')} value={config.baseRef} disabled={busy || !branches.length}
            options={[['', t('remote')], ...branches.map((b): [string, string] => [b, b])]} onChange={(baseRef) => change({ baseRef })} />
          <DropdownField id="repo-depth" label={t('depth')} value={config.shallow ? 'shallow' : 'full'} disabled={busy}
            options={[['shallow', t('shallow')], ['full', t('full')]]} onChange={(value) => change({ shallow: value === 'shallow' })} />
          {confirm && <p className="cb-wb-body">{t('disconnectHint')}</p>}
          <div className="cb-wb-row-wrap">
            {confirm ? <>
              <Button size="sm" kind="danger" disabled={busy} onClick={() => void run('disconnect')}>{t('confirm')}</Button>
              <Button size="sm" kind="secondary" disabled={busy} onClick={() => setConfirm(false)}>{t('cancel')}</Button>
            </> : <>
              <Button size="sm" kind="tertiary" disabled={!canSubmit} onClick={() => void run('test')}>{t('test')}</Button>
              <Button size="sm" disabled={!canSubmit} onClick={() => void run('save')}>{t(busy ? 'checking' : 'save')}</Button>
              {connected && <Button size="sm" kind="danger--ghost" disabled={busy} onClick={() => setConfirm(true)}>{t('disconnect')}</Button>}
            </>}
          </div>
        </div>
      </Layer>}
      {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
      {notice && <InlineNotification kind="success" lowContrast hideCloseButton title={t(notice)} />}
    </Tile>
  );
}
