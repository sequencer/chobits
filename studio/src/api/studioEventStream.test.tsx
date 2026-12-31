// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_THREADS } from '../__tests__/fixtures';
import { I18nProvider } from '../i18n';
import * as api from './httpClient';
import { useStudioActions, useStudioSelector } from './studioContext';
import { StudioProvider } from './studioStore';
import { normalizeExecutionHold, normalizeRunFromWire } from './wireAdapters';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Count() {
  return <output>{useStudioSelector((s) => s.getViewerAttention().actionableApprovalsCount)}</output>;
}

it('coalesces hold events and updates global approvals and invitations without reloading', async () => {
  const viewer = 'alice@laptop';
  const thread = { ...INITIAL_THREADS[0]!, projectId: null };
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

function Probe() {
  const decide = useStudioActions().decideExecutionHold;
  const run = useStudioSelector((s) => s.threads[0]?.items.find((item) => item.type === 'run'));
  return <>
    <button onClick={() => void decide('A', 'release')} />
    <span>{run?.status}/{run?.deliveryStage}</span>
    <Count />
  </>;
}

it.each(['hold', 'invitation', 'run'])('preserves live %s state across delayed responses', async (scenario) => {
  const viewer = 'alice@laptop';
  const run = normalizeRunFromWire({ runId: 'r', status: 'queued' });
  const thread = { ...INITIAL_THREADS[0]!, items: [run] };
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: [],
    identities: INITIAL_IDENTITIES, threads: [thread], invitations: [],
    executionHolds: [normalizeExecutionHold({ id: 'A', approvers: [viewer] })],
  };
  const container = document.createElement('div');
  const root = createRoot(container);
  vi.useFakeTimers();
  vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json([]));
  const stream = vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  let finish!: () => void;
  vi.spyOn(api, 'fetchStudioBootstrap').mockImplementation(() => new Promise((resolve) => {
    finish = () => resolve({ ...bootstrap, executionHolds: [] });
  }));
  vi.spyOn(api, 'apiDecideExecutionHold').mockResolvedValue({
    hold: normalizeExecutionHold({ id: 'A', status: 'released' }),
  });
  vi.spyOn(api, 'apiGetThread').mockResolvedValue(thread);
  vi.spyOn(api, 'apiListGateHolds').mockResolvedValue([
    normalizeExecutionHold({ id: 'B', approvers: [viewer] }),
  ]);
  try {
    await act(async () => root.render(
      <I18nProvider>
        <StudioProvider session={{ viewer, sessionKey: 'race', isSiteAdmin: false, bootstrap }}>
          <Probe />
        </StudioProvider>
      </I18nProvider>,
    ));
    const emit = stream.mock.calls[0]![0];
    if (scenario === 'run') {
      for (const status of ['held', 'waiting', 'running']) {
        await act(async () => emit({ type: 'run_updated', payload: { threadId: thread.id, runId: 'r', status } }));
        expect(container.querySelector('span')?.textContent).toBe(status === 'running' ? 'running/running' : 'running/queued');
      }
      return;
    }
    await act(async () => container.querySelector('button')!.click());
    expect(finish).toBeDefined();
    await act(async () => {
      if (scenario === 'hold') emit({ type: 'hold_created', payload: { holdId: 'B' } });
      else emit({ type: 'invitation_created', payload: { invitationId: 'i', invitee: viewer } });
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(container.querySelector('output')?.textContent).toBe('1');
    await act(async () => finish());
    expect(container.querySelector('output')?.textContent).toBe('1');
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.restoreAllMocks();
  }
});

it.each(['bootstrap', 'invitation_updated', 'thread_updated'])(
  'keeps the reading page through a %s summary with runs and drops it on access loss',
  async (type) => {
    const viewer = 'alice@laptop';
    const seed = INITIAL_THREADS[0]!;
    const post = seed.items.find((item) => item.type === 'post')!;
    const thread = {
      ...seed, projectId: null, starter: viewer, detailLoaded: true, items: [post],
      postHistory: { endSeq: post.seq, hasEarlier: true, includeFolded: false },
    };
    const bootstrap = { viewer, sites: [], projects: [], identities: INITIAL_IDENTITIES, threads: [thread] };
    const stream = vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
    vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json([]));
    const originalUrl = window.location.href;
    window.history.replaceState(null, '', `/threads/${thread.id}?panel=none`);
    let finish!: () => void;
    const detail = vi.spyOn(api, 'apiGetThread').mockReturnValue(new Promise((resolve) => {
      finish = () => resolve(thread);
    }));
    const container = document.createElement('div');
    const root = createRoot(container);
    function TimelineProbe() {
      const current = useStudioSelector((s) => s.threads[0]!);
      return <output>{current.items.map((item) => item.type).join(',')}/{current.postHistory?.endSeq}</output>;
    }
    vi.useFakeTimers();
    try {
      await act(async () => root.render(
        <I18nProvider>
          <StudioProvider session={{ viewer, sessionKey: 'summary', isSiteAdmin: false, bootstrap }}>
            <TimelineProbe />
          </StudioProvider>
        </I18nProvider>,
      ));
      const emit = stream.mock.calls[0]![0];
      const send = (snapshot: unknown) => act(async () => emit({
        type, payload: type === 'bootstrap' ? { ...bootstrap, threads: [snapshot] } : { thread: snapshot },
      }));
      const summary = {
        id: thread.id, threadId: thread.threadId, homeSite: thread.hostSite,
        creator: viewer, runs: [{ runId: 'active', status: 'running' }],
      };
      await send(summary);
      expect(container.textContent).toBe(`post,run/${post.seq}`);
      expect(detail).toHaveBeenCalledWith(thread.id);
      await send({ ...summary, creator: 'bob@desktop', runs: [] });
      expect(container.textContent).toBe('/');
      await act(async () => finish());
      expect(container.textContent).toBe('/');
      expect(detail).toHaveBeenCalledTimes(1);

      detail.mockResolvedValue({ ...thread, postHistory: undefined });
      await send(summary);
      expect(detail).toHaveBeenCalledTimes(2);
      expect(container.textContent).toBe('post/');
    } finally {
      await act(async () => root.unmount());
      window.history.replaceState(null, '', originalUrl);
      vi.useRealTimers();
      vi.restoreAllMocks();
    }
  },
);
