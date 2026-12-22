import { afterEach, describe, expect, it, vi } from 'vitest';
import { listHarnesses, updateHarness } from './harnesses';
import { clearDevtoolsCapture, getDevtoolsCaptureSnapshot } from './devtoolsRecorder';
import { buildStudioUrl, parseStudioLocation } from '../lib/studioRouter';

describe('private harness controls', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('round trips the settings tab', () => {
    const url = buildStudioUrl({
      centerView: 'settings',
      settingsSection: 'harnesses',
      threadId: null,
      projectId: null,
      wikiSlug: null,
      rightPanelOpen: false,
      rightPanelMode: 'info',
      fileBrowserOpen: false,
    });
    expect(url).toBe('/settings/harnesses');
    const route = parseStudioLocation({ pathname: url, search: '', hash: '' });
    expect(route.settingsSection).toBe('harnesses');
  });

  it('sends codes only in same-origin POST bodies and bypasses the trace recorder', async () => {
    clearDevtoolsCapture();
    const fetch = vi
      .fn()
      .mockImplementation(async () =>
        Response.json({ items: [{ job: { url: 'https://claude.ai/oauth/authorize?sample' } }] }),
      );
    vi.stubGlobal('fetch', fetch);
    await listHarnesses();
    const action = { op: 'submit', id: 'only-this-login', code: 'one-time-code' } as const;
    await updateHarness('team/one', action);
    expect(fetch).toHaveBeenCalledWith(
      '/fed/v1/studio/harnesses/team%2Fone',
      expect.objectContaining({
        method: 'POST',
        cache: 'no-store',
        mode: 'same-origin',
        redirect: 'error',
        headers: expect.objectContaining({ 'X-Studio-Action': '1' }),
        body: JSON.stringify(action),
      }),
    );
    expect(getDevtoolsCaptureSnapshot().entries).toHaveLength(0);
  });
});
