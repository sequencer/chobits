// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { getDevtoolsCaptureSnapshot } from '../../api/devtoolsRecorder';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { CompletionSettings } from './UserSettingsPage';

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

it('enables site completion, clears the key and removes it without capturing any credentials', async () => {
  const fetchMock = vi.fn()
    .mockResolvedValueOnce(Response.json({ completionModel: 'deepseek-flash' }))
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
  expect(fetchMock).toHaveBeenCalledWith('/fed/v1/studio/predict/provider', expect.objectContaining({
    method: 'PATCH', body: JSON.stringify({ action: 'enable', model: 'deepseek-flash', apiKey: 'test-private-credential' }),
  }));
  expect(password.value).toBe('');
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
