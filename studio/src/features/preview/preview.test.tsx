// @vitest-environment happy-dom
import type { Window as HappyWindow } from 'happy-dom';
import '../../lib/carbonSetup';
import { act, useEffect, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { ApiError, previewApi, type PreviewPlugin } from '../../api/httpClient';
import { getDevtoolsCaptureSnapshot } from '../../api/devtoolsRecorder';
import { I18nProvider, useI18n } from '../../i18n';
import { parseStudioLocation } from '../../lib/studioRouter';
import { historyKey, ordered, readHistory, remember } from './history';
import { previewThreadIds, PreviewSessions, useSessions } from './PreviewSessions';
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
    await act(async () => root.render(<I18nProvider><PreviewPane sessions={new PreviewSessions()} label="Thread" threadId="thread" visible /></I18nProvider>));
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
      <I18nProvider><EnglishI18n><PreviewPane sessions={new PreviewSessions()} label="Thread" threadId="thread" visible /></EnglishI18n></I18nProvider>,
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

const messages = { busy: 'busy', limit: 'limit' };
const item = (id: string) => ({ id, name: id, plugin: plugin.id });

it('reserves slots across threads and only launches after the selected service stops', async () => {
  const sessions = new PreviewSessions();
  for (const id of ['a', 'b', 'c']) {
    await sessions.open(id === 'c' ? 'other' : 'thread', 'Project', item(id), undefined, messages);
  }
  const launch = vi.fn(async () => item('d'));
  const stop = vi.spyOn(previewApi, 'stop').mockRejectedValueOnce(new Error('offline'));
  const replace = sessions.read().items[1]!;
  const start = () => sessions.open('other', 'Project', launch, replace, messages);
  await sessions.open('thread', 'Project', item('a'), undefined, messages);
  await expect(sessions.open('other', 'Project', launch, undefined, messages)).rejects.toThrow('limit');
  expect(stop).not.toHaveBeenCalled();
  await expect(start()).rejects.toThrow('offline');
  expect(sessions.read().items[1]).toBe(replace);
  expect(launch).not.toHaveBeenCalled();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  stop.mockImplementationOnce(() => gate);
  const opening = start();
  await expect(start()).rejects.toThrow('busy');
  expect(launch).not.toHaveBeenCalled();
  release();
  await opening;
  expect(stop).toHaveBeenCalledWith('thread', 'b');
  expect(launch).toHaveBeenCalledTimes(1);
  expect(sessions.read().items.map((s) => s.id)).toEqual(['a', 'c', 'd']);
});

it('keeps the same iframe when hidden and stops only explicitly closed previews', async () => {
  const sessions = new PreviewSessions();
  vi.spyOn(previewApi, 'catalog').mockResolvedValue({ installed: true, plugins: [] });
  const stop = vi.spyOn(previewApi, 'stop').mockResolvedValue(undefined);
  vi.spyOn(previewApi, 'list').mockImplementation(async (id) => ({
    ...workspace, active: [item(id)],
  }));
  vi.spyOn(previewApi, 'ticket').mockImplementation(() => new Promise(() => {}));
  const settings = (window as unknown as HappyWindow).happyDOM.settings;
  const previous = settings.enableIframePageLoading;
  settings.enableIframePageLoading = true;
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  function Panes({ active }: { active: string }) {
    const ids = previewThreadIds(useSessions(sessions), active);
    return <I18nProvider>{ids.map((id) => <PreviewPane key={id} sessions={sessions} label={'Project ' + id}
      threadId={id} visible={active === id} />)}</I18nProvider>;
  }
  const render = (active: string) => act(async () => root.render(<Panes active={active} />));
  const click = (selector: string) => act(async () => document.querySelector<HTMLButtonElement>(selector)!.click());
  try {
    await render('a');
    await click('button[title="a"]');
    const frame = container.querySelector('iframe');
    expect(frame).toBeTruthy();
    await render(''); // Mobile layout folds the right sheet.
    expect(container.querySelector('iframe')).toBe(frame);
    await render('b');
    await click('button[title="b"]');
    await render('a');
    expect(container.querySelector('iframe')).toBe(frame);
    expect(container.querySelectorAll('iframe')).toHaveLength(2);
    expect(stop).not.toHaveBeenCalled();
    await click('.cb-previews:not([hidden]) .cb-preview-tools button:last-child');
    expect(stop).not.toHaveBeenCalled();
    await click('.cds--modal-footer .cds--btn--danger');
    expect(stop).toHaveBeenCalledWith('a', 'a');
    expect(frame!.isConnected).toBe(false);
    expect(container.querySelectorAll('iframe')).toHaveLength(1);
  } finally {
    await act(async () => root.unmount());
    container.remove();
    settings.enableIframePageLoading = previous;
  }
});

it('keeps failed services for retry and treats an already reaped service as stopped', async () => {
  const sessions = new PreviewSessions();
  for (const id of ['a', 'b']) await sessions.open('thread', 'Project', item(id), undefined, messages);
  const targets = sessions.read().items;
  const stop = vi.spyOn(previewApi, 'stop')
    .mockRejectedValueOnce(new ApiError(404, 'gone'))
    .mockRejectedValueOnce(new ApiError(503, 'offline'))
    .mockResolvedValueOnce(undefined);
  await expect(sessions.close(targets, messages.busy)).rejects.toThrow('offline');
  expect(sessions.read().items).toEqual([targets[1]]);
  await sessions.close(targets, messages.busy);
  expect(stop.mock.calls.map(([, id]) => id)).toEqual(['a', 'b', 'b']);
  expect(sessions.read().items).toHaveLength(0);
});
