// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../__tests__/fixtures';
import { I18nProvider } from '../i18n';
import * as api from './httpClient';
import { useStudioSelector } from './studioContext';
import { StudioProvider } from './studioStore';
import { normalizeExecutionHold } from './wireAdapters';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Count() {
  return <output>{useStudioSelector((s) => s.getViewerAttention().actionableApprovalsCount)}</output>;
}

it('coalesces hold events and updates global approvals and invitations without reloading', async () => {
  const viewer = 'alice@laptop';
  const thread = INITIAL_THREADS[0]!;
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: [],
    identities: INITIAL_IDENTITIES, threads: [thread], invitations: [],
  };
  vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json([]));
  const stream = vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  const full = vi.spyOn(api, 'fetchStudioBootstrap').mockResolvedValue(bootstrap);
  const detail = vi.spyOn(api, 'apiGetThread').mockResolvedValue(thread);
  const holds = vi.spyOn(api, 'apiListGateHolds').mockResolvedValueOnce([
    normalizeExecutionHold({ id: 'h', threadId: 'private', approvers: [viewer] }),
  ]).mockResolvedValue([]);
  const container = document.createElement('div');
  const root = createRoot(container);
  vi.useFakeTimers();
  try {
    await act(async () => root.render(
      <I18nProvider>
        <StudioProvider session={{ viewer, sessionKey: 'live', isSiteAdmin: false, bootstrap }}>
          <Count />
        </StudioProvider>
      </I18nProvider>,
    ));
    const emit = stream.mock.calls[0]![0];
    await act(async () => {
      for (const type of ['hold_created', 'hold_updated']) {
        emit({ type, payload: { threadId: thread.id, payload: { localThreadId: thread.id } } });
      }
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(holds.mock.calls).toEqual([['pending']]);
    expect(detail).toHaveBeenCalledWith(thread.id);
    expect(container.textContent).toBe('1');
    const invitation = { invitationId: 'inv', invitee: viewer, status: 'pending' };
    await act(async () => emit({ type: 'invitation_created', payload: { payload: invitation } }));
    expect(container.textContent).toBe('2');
    await act(async () => {
      emit({ type: 'invitation_updated', payload: { payload: { ...invitation, status: 'withdrawn' } } });
      emit({ type: 'hold_decided', payload: { payload: { holdId: 'h' } } });
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(container.textContent).toBe('0');
    expect(full).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});
