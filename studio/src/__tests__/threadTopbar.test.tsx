// @vitest-environment happy-dom
import '../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import App from '../App';
import * as api from '../api/httpClient';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_SITES, INITIAL_THREADS } from './fixtures';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('swaps global navigation for the selected thread title and restores it on return home', async () => {
  const first = INITIAL_THREADS[0]!;
  const second = { ...first, id: 'second', iid: 802, title: 'Another discussion' };
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  vi.spyOn(api, 'fetchSiteReadiness').mockResolvedValue(null);
  const click = async (selector: string) => {
    const target = container.querySelector<HTMLElement>(selector);
    expect(target, selector).not.toBeNull();
    await act(async () => target!.click());
    await act(async () => vi.dynamicImportSettled());
  };
  const navigation = () => container.querySelector('header.cds--header nav');
  const title = () => container.querySelector('header.cds--header h1')?.textContent;
  try {
    await act(async () => {
      root.render(<App initialBootstrap={{
        viewer: first.starter, identities: INITIAL_IDENTITIES, sites: INITIAL_SITES,
        projects: INITIAL_PROJECTS, threads: [first, second],
      }} />);
    });
    expect(navigation()).not.toBeNull();
    expect(title()).toBeUndefined();
    await click('button[aria-label="展开工作区侧边栏"]');
    for (const thread of [first, second]) {
      await click(`[data-thread-id="${thread.id}"] .is-thread-card`);
      expect(title()).toBe(thread.title);
      expect(navigation()).toBeNull();
    }
    await click('a.cb-header-brand');
    expect(title()).toBeUndefined();
    expect(navigation()).not.toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    window.history.replaceState(null, '', '/');
    vi.restoreAllMocks();
  }
});
