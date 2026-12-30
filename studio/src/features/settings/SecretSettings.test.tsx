// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import * as api from '../../api/httpClient';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { UserSettingsPage } from './UserSettingsPage';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('refreshes grant counts, distinguishes pending and active grants, and explains audit retention', async () => {
  const viewer = 'alice@home';
  const createdAt = '2026-01-01T00:00:00Z';
  const secret = {
    id: 'sec', name: 'TOKEN', description: '', ownerAddress: viewer, needsUpdate: false,
    totalAccessCount: 0, totalLeaseCount: 2, activeLeaseCount: 1, createdAt, updatedAt: createdAt,
  };
  const grant = {
    secretId: secret.id, secretName: secret.name, createdAt, ttlSpec: '1h', maxUses: 5, usedCount: 0,
    expiresAt: '2099-01-01T00:00:00Z', revoked: false, homeSite: 'home', threadId: 'test',
  };
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: [], threads: [], identities: [],
    secrets: [{ ...secret, activeLeaseCount: 0 }],
  };
  vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  vi.spyOn(api, 'fetchUserSecrets').mockResolvedValue([secret]);
  const update = vi.spyOn(api, 'apiUpdateUserSecret').mockResolvedValue(secret);
  vi.spyOn(api, 'fetchUserSecretAccesses').mockResolvedValue({
    events: [{
      id: 'audit-1', at: createdAt, kind: 'read', outcome: 'denied',
      secretId: secret.id, secretName: secret.name, secretVersion: 1,
      actorAddress: 'bot@home', ownerAddress: viewer, siteId: 'home',
      turnInitiator: 'bob@home', steeringParticipants: ['eve@home'], allowedSites: [], previousAllowedSites: [],
    }],
    secretId: secret.id, accesses: [], leases: [
      { ...grant, id: 'draft', status: 'pending' },
      { ...grant, id: 'active', status: 'active', postSeq: 3, grantedAt: createdAt },
    ],
  });
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  const previous = window.location.href;
  try {
    window.history.replaceState(null, '', '/settings/secrets');
    await act(async () => root.render(
      <I18nProvider>
        <StudioProvider session={{ viewer, sessionKey: 'secret-test', isSiteAdmin: false, bootstrap }}>
          <UserSettingsPage />
        </StudioProvider>
      </I18nProvider>,
    ));
    expect(container.textContent).toContain('1 / 2');
    await act(async () => container.querySelector<HTMLButtonElement>('tbody button')!.click());
    const detail = container.querySelector('[data-testid="secret-detail-TOKEN"]')!;
    expect(detail.textContent).toContain('Pending publication');
    expect(detail.textContent).toContain('Active');
    expect(detail.textContent).toContain('home/test #3');
    expect(detail.querySelectorAll('button')).toHaveLength(2);
    expect(detail.textContent).toContain('Read denied');
    expect(detail.textContent).toContain('Turn initiator');
    expect(detail.textContent).toContain('bob@home');
    expect(detail.textContent).toContain('Steering requested by');
    expect(detail.textContent).toContain('eve@home');
    const rotate = async (preserve: boolean) => {
      await act(async () => container.querySelector<HTMLButtonElement>('.cb-secret-row-actions button')!.click());
      const password = document.getElementById('secret-form-value')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(password, 'replacement');
      await act(async () => { password.dispatchEvent(new Event('input', { bubbles: true })); });
      expect(document.body.textContent).toContain('Rotate and revoke all grants');
      expect(document.getElementById('preserve-draft')).toBeNull();
      const keep = document.querySelector<HTMLInputElement>('#preserve-active')!;
      expect(keep.checked).toBe(false);
      if (preserve) await act(async () => keep.click());
      const submit = Array.from(document.querySelectorAll('button')).find((b) => b.textContent?.startsWith('Rotate and'))!;
      await act(async () => submit.click());
      expect(update).toHaveBeenLastCalledWith('sec', expect.objectContaining({
        value: 'replacement', preserveGrantIds: preserve ? ['active'] : [],
      }));
    };
    await rotate(true);
    await rotate(false);
    await act(async () => container.querySelector<HTMLButtonElement>('.cb-secret-row-actions button:last-child')!.click());
    expect(document.body.textContent).toContain('This site keeps the access audit log');
  } finally {
    await act(async () => root.unmount());
    container.remove();
    window.history.replaceState(null, '', previous);
    vi.restoreAllMocks();
  }
});
