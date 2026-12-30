// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { getDevtoolsCaptureSnapshot } from '../../api/devtoolsRecorder';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { CompletionSettings } from './CompletionSettings';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const container = document.body.appendChild(document.createElement('div'));
let root: ReturnType<typeof createRoot>;

async function mount(admin: boolean, completionModel: string | null) {
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'admin@local', isSiteAdmin: admin, completionModel }}>
        <CompletionSettings admin={admin} viewer="admin@local" />
      </StudioProvider>
    </I18nProvider>,
  ));
}

afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

async function choose(id: string, text: string) {
  const trigger = container.querySelector<HTMLButtonElement>(`#${id} [role="combobox"]`)!;
  await act(async () => trigger.click());
  const options = Array.from(container.querySelectorAll<HTMLElement>('[role="option"]'));
  const option = options.find((item) => item.textContent?.includes(text));
  expect(option).toBeDefined();
  await act(async () => option!.click());
}

it('switches provider presets through the Carbon dropdown', async () => {
  await mount(true, null);
  await choose('completion-preset', 'OpenAI');
  expect(container.querySelector('#completion-mode [role="combobox"]')?.textContent).toContain('(/completions)');
  await choose('completion-preset', 'DeepSeek');
  expect(container.querySelector('#completion-mode')).toBeNull();
  expect(container.querySelector<HTMLInputElement>('#completion-model')?.value).toBe('deepseek-flash');
});

it('enables site completion, clears the key and removes it without capturing any credentials', async () => {
  const fetchMock = vi.fn()
    .mockResolvedValueOnce(Response.json({ completionModel: 'deepseek-flash' }))
    .mockResolvedValueOnce(Response.json({ model: 'deepseek-flash', mode: 'completion', baseUrl: 'https://api.deepseek.com/beta' }))
    .mockResolvedValueOnce(Response.json({ completionModel: null }));
  vi.stubGlobal('fetch', fetchMock);
  await mount(true, null);
  const password = container.querySelector<HTMLInputElement>('#completion-api-key')!;
  expect(container.querySelector('#completion-browser')).toBeNull();
  const save = container.querySelector<HTMLButtonElement>('.cb-completion-actions button')!;
  expect(save.disabled).toBe(true);
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(password, 'test-private-credential');
  await act(async () => { password.dispatchEvent(new Event('input', { bubbles: true })); });
  await act(async () => save.click());
  expect(fetchMock).toHaveBeenCalledWith('/api/v1/studio/predict/provider', expect.objectContaining({
    method: 'PATCH', body: JSON.stringify({ action: 'enable', mode: 'completion', baseUrl: 'https://api.deepseek.com/beta', model: 'deepseek-flash', apiKey: 'test-private-credential' }),
  }));
  expect(container.querySelector<HTMLInputElement>('#completion-api-key')?.value).toBe('');
  expect(JSON.stringify(getDevtoolsCaptureSnapshot())).not.toContain('test-private-credential');
  expect(container.querySelector('#completion-browser')).not.toBeNull();
  await act(async () => container.querySelectorAll<HTMLButtonElement>('.cb-completion-actions button')[1]!.click());
  expect(container.querySelector('#completion-browser')).toBeNull();
});

it('offers only a browser preference to non-admins on enabled sites', async () => {
  await mount(false, 'deepseek-flash');
  expect(container.querySelector('#completion-api-key')).toBeNull();
  expect(container.querySelector('#completion-browser')).not.toBeNull();
});

it('loads a custom chat endpoint for admins and can switch to keyless text completion', async () => {
  const config = { mode: 'chat', baseUrl: 'http://127.0.0.1:8000/v1', model: 'my/model:small' };
  const fetchMock = vi.fn()
    .mockResolvedValueOnce(Response.json(config))
    .mockResolvedValueOnce(Response.json({ completionModel: config.model }));
  vi.stubGlobal('fetch', fetchMock);
  await mount(true, config.model);
  expect(container.querySelector<HTMLInputElement>('#completion-url')?.value).toBe(config.baseUrl);
  expect(container.querySelector('#completion-mode [role="combobox"]')?.textContent).toContain('/chat/completions');
  await choose('completion-mode', '(/completions)');
  await act(async () => container.querySelector<HTMLInputElement>('#completion-no-key')!.click());
  await act(async () => container.querySelector<HTMLButtonElement>('.cb-completion-actions button')!.click());
  expect(JSON.parse(fetchMock.mock.calls[1]![1].body as string)).toEqual({
    action: 'enable', ...config, mode: 'completion', apiKey: '',
  });
});
