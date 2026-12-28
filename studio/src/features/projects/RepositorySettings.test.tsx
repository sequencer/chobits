// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS } from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { RepositorySettings } from './RepositorySettings';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

afterEach(() => vi.unstubAllGlobals());

it('loads a saved connection and drops its credential when the URL changes', async () => {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  const repo = { repoUrl: 'https://git.example.org/team/repo', auth: 'token', username: 'alice',
    secretId: 'saved', shallow: true, branches: ['main', 'topic'], baseRef: 'main' };
  const fetchMock = vi.fn().mockResolvedValueOnce(Response.json(repo))
    .mockResolvedValueOnce(Response.json({ branches: ['main', 'topic'], baseRef: 'main' }));
  vi.stubGlobal('fetch', fetchMock);
  try {
    await act(async () => root.render(
      <I18nProvider>
        <StudioProvider initialBootstrap={{
          viewer: INITIAL_PROJECTS[0]!.creator, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
          secrets: [{ id: 'saved', name: 'DEPLOY', description: '', ownerAddress: 'alice', needsUpdate: false,
            activeLeaseCount: 0, totalLeaseCount: 0, totalAccessCount: 0, createdAt: '', updatedAt: '' }],
        }}>
          <RepositorySettings project="pr-1" />
        </StudioProvider>
      </I18nProvider>,
    ));
    const url = container.querySelector<HTMLInputElement>('#repo-url')!;
    expect(url.value).toBe(repo.repoUrl);
    const test = Array.from(container.querySelectorAll('button')).find((b) => b.textContent === '测试连接')!;
    expect(test.disabled).toBe(false);
    await act(async () => test.click());
    expect(fetchMock.mock.calls[1]![0]).toBe('/fed/v1/projects/pr-1/repository/test');
    expect(JSON.parse(fetchMock.mock.calls[1]![1].body)).toEqual({
      repoUrl: repo.repoUrl, baseRef: 'main', auth: 'token', username: 'alice', secretId: 'saved', shallow: true,
    });
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(url, 'https://other.example.org/repo');
      url.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(test.disabled).toBe(true);
    expect(container.textContent).not.toContain('DEPLOY');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
