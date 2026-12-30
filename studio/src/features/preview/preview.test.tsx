// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useEffect, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { ApiError, previewApi, type PreviewPlugin } from '../../api/httpClient';
import { getDevtoolsCaptureSnapshot } from '../../api/devtoolsRecorder';
import { I18nProvider, useI18n } from '../../i18n';
import { parseStudioLocation } from '../../lib/studioRouter';
import { historyKey, ordered, readHistory, remember } from './history';
import PreviewPane from './PreviewPane';

const plugin: PreviewPlugin = {
  id: 'example', version: '1', name: 'Example', description: 'Test preview',
  inputs: [
    { id: 'path', type: 'string', label: 'Path', default: 'demo', extensions: [], optional: false },
    { id: 'token', type: 'secret', label: 'Token', default: null, extensions: [], optional: true },
  ],
};
const workspace = { site: 'site', workspace: '123', user: 'user', active: [] };
const key = historyKey(workspace);
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
});

it('scopes browser history, pins entries and drops unknown or secret fields', () => {
  const entry = remember(plugin, 'Example', { path: 'demo', token: 'private', extra: 'unknown' });
  expect(entry.inputs).toEqual({ path: 'demo' });
  const pinned = { ...entry, id: 'other', pinned: true, lastUsed: 0 };
  localStorage.setItem(key, JSON.stringify(ordered([entry, pinned])));
  expect(readHistory(key)).toEqual([pinned, entry]);
  for (const field of ['site', 'workspace', 'user']) {
    expect(readHistory(historyKey({ ...workspace, [field]: 'other' }))).toEqual([]);
  }
  localStorage.setItem(key, 'broken');
  expect(readHistory(key)).toEqual([]);
});

it('keeps launch inputs and access tickets out of diagnostics', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(Response.json({ id: 'aa' }))
    .mockResolvedValueOnce(Response.json({ origin: 'https://example.org', ticket: 'secret-ticket' })));
  await previewApi.launch('thread', 'example', 'Example', { token: 'secret-input' });
  await previewApi.ticket('thread', 'aa');
  expect(JSON.stringify(getDevtoolsCaptureSnapshot())).not.toMatch(/secret-ticket|secret-input/);
});

it('opens only enabled plugins and reviews saved inputs without auto-starting', async () => {
  expect(parseStudioLocation({ pathname: '/threads/thread', search: '?panel=preview', hash: '' }).rightPanelMode).toBe('preview');
  localStorage.setItem(key, JSON.stringify([remember(plugin, 'Saved', { path: 'saved-path' })]));
  vi.spyOn(previewApi, 'catalog').mockResolvedValue({ installed: true, plugins: [
    { enabled: true, manifest: plugin }, { enabled: false, manifest: { ...plugin, id: 'disabled' } },
  ] });
  vi.spyOn(previewApi, 'list').mockResolvedValue(workspace);
  const launch = vi.spyOn(previewApi, 'launch');
  const root = createRoot(document.body.appendChild(document.createElement('div')));
  try {
    await act(async () => root.render(<I18nProvider><PreviewPane threadId="thread" visible /></I18nProvider>));
    expect(document.querySelectorAll('.cb-preview-plugin')).toHaveLength(1);
    await act(async () => document.querySelector<HTMLButtonElement>('.cb-preview-recent')!.click());
    expect(document.querySelector<HTMLInputElement>('#preview-path')?.value).toBe('saved-path');
    expect(document.querySelector<HTMLInputElement>('#preview-token')?.value).toBe('');
    expect(launch).not.toHaveBeenCalled();
  } finally { await act(async () => root.unmount()); }
});

function EnglishI18n({ children }: { children: ReactNode }) {
  const { setLocale } = useI18n();
  useEffect(() => { setLocale('en'); }, [setLocale]);
  return <>{children}</>;
}

it('displays preview startup errors directly while preserving Aigis outage notices', async () => {
  vi.spyOn(previewApi, 'catalog').mockResolvedValue({
    installed: true,
    plugins: [{ enabled: true, manifest: plugin }],
  });
  vi.spyOn(previewApi, 'list').mockResolvedValue(workspace);
  const startupMsg = 'Preview exited during startup. Check the command, installed tools and workspace dependencies.';
  vi.spyOn(previewApi, 'launch')
    .mockRejectedValueOnce(new ApiError(503, startupMsg, null))
    .mockRejectedValueOnce(new ApiError(503, 'Workspace preview start failed: connection refused', { code: 'aigis_unavailable' }));
  const root = createRoot(document.body.appendChild(document.createElement('div')));
  try {
    await act(async () => root.render(
      <I18nProvider><EnglishI18n><PreviewPane threadId="thread" visible /></EnglishI18n></I18nProvider>,
    ));
    await act(async () => document.querySelector<HTMLButtonElement>('.cb-preview-plugin')!.click());
    const clickPrimary = async () => {
      const btn = document.querySelector<HTMLButtonElement>('.cds--modal-footer .cds--btn--primary')!;
      expect(btn).toBeTruthy();
      await act(async () => btn.click());
    };
    await clickPrimary();
    expect(document.body.textContent).toContain(startupMsg);
    expect(document.body.textContent).not.toContain('Aigis workspace service is temporarily unavailable');

    await clickPrimary();
    expect(document.body.textContent).toContain('Aigis workspace service is temporarily unavailable');
  } finally { await act(async () => root.unmount()); }
});
