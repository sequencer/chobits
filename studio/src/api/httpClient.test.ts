import { isRelatedHoldWarningDetails } from './studioHelpers';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ApiError,
  addStudioTeamMember,
  addThreadRepository,
  apiCancelStudioRun,
  apiCreatePost,
  apiCreateThread,
  apiDecideExecutionHold,
  apiGetTurnFrames,
  apiHandleAllMentions,
  apiListGateHolds,
  apiMintSecretLeases,
  apiSetSecretGrantSites,
  cloneThreadRepository,
  deleteGitCloneHistory,
  fetchGitCloneHistory,
  fetchThreadRepositories,
  fetchThreadRepositoryRemote,
  fetchThreadSecretGrants,
  fetchCronjobs,
  fetchUserSecrets,
  apiMarkAllRead,
  apiMarkThreadRead,
  apiReconcileStudioRun,
  apiRenameWorkspaceEntry,
  apiSteerStudioRun,
  apiUpdateStudioAgent,
  apiSpawnStudioAgent,
  cancelWorkerLoginSession,
  createStudioTeam,
  deleteStudioTeam,
  fetchStudioBootstrap,
  fetchStudioTeams,
  fetchWorkerAccounts,
  getWorkerLoginSession,
  logoutWorkerAccountSlot,
  mapHumanUser,
  openStudioEventStream,
  parseAuthErrorFromApiError,
  removeStudioTeamMember,
  removeThreadRepository,
  requestBorrowWorkerAccountSlot,
  requestStudioGrant,
  startWorkerLoginSession,
  submitWorkerLoginSession,
  subscribeHttpAuthErrors,
  testGitRepository,
  updateStudioTeam,
  updateThreadRepository,
  updateWorkerAccountSlot,
  type HttpAuthError,
} from './httpClient';

describe('httpClient v2 wire contracts', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it('keeps array responses and normalizes threadless account approvals', async () => {
    const replies = [[{ id: 'job' }], [{ id: 'secret' }], [{ leaseId: 'lease', siteId: 'home' }],
      [{ id: 'hold', thread: { home_site: 'site', thread_id: '_slot_borrow' } }]];
    globalThis.fetch = vi.fn(async () => Response.json(replies.shift()));
    expect(await fetchCronjobs()).toEqual([{ id: 'job' }]);
    expect(await fetchUserSecrets()).toEqual([{ id: 'secret' }]);
    const mint: Parameters<typeof apiMintSecretLeases>[0] = { scope: 'thread', scopeVersion: 1, secretIds: ['secret'], ttl: '1h', maxUses: 1 };
    expect(await apiMintSecretLeases(mint)).toEqual([{ leaseId: 'lease', siteId: 'home' }]);
    expect(JSON.parse(String(vi.mocked(globalThis.fetch).mock.calls[2]![1]!.body))).toEqual(mint);
    expect(await apiListGateHolds()).toMatchObject([{ id: 'hold', accountBorrow: true, homeSite: 'site' }]);
  });

  it('lists thread grants and checks the previous site set when changing trust', async () => {
    const requests = vi.fn().mockResolvedValueOnce(Response.json([{ secretName: 'TOKEN' }]))
      .mockResolvedValueOnce(new Response(null, { status: 204 }));
    globalThis.fetch = requests;
    expect(await fetchThreadSecretGrants('home/123')).toEqual([{ secretName: 'TOKEN' }]);
    expect(requests.mock.calls[0]![0]).toBe('/api/v1/threads/home%2F123/secret-grants');
    await apiSetSecretGrantSites('lease', ['new'], ['old'], 1);
    expect(requests.mock.calls[1]![0]).toBe('/api/v1/me/secret-leases/lease/sites');
    expect(requests.mock.calls[1]![1].method).toBe('PUT');
    expect(JSON.parse(requests.mock.calls[1]![1].body)).toEqual({ allowedSites: ['new'], expectedAllowedSites: ['old'], expectedSecretVersion: 1 });
  });

  it('sends selected skip targets and Silent Note intent on post submissions', async () => {
    const fetchMock = vi.fn().mockImplementation(async () =>
      new Response(JSON.stringify({ status: 'committed', seq: 1 }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    globalThis.fetch = fetchMock as typeof fetch;
    const address = 'codex@laptop~11111111-2222-4333-8444-555555555555';
    await apiCreatePost('thread', {
      body: `@${address} shared context`,
      inReplyTo: null,
      skippedTargets: [address],
      silent: true,
    });
    expect(JSON.parse(fetchMock.mock.calls[0]![1].body)).toEqual({
      body: `@${address} shared context`,
      inReplyTo: null,
      skippedTargets: [address],
      silent: true,
    });
    await apiCreatePost('thread', { body: 'ordinary post', inReplyTo: null });
    expect(JSON.parse(fetchMock.mock.calls[1]![1].body)).toEqual({
      body: 'ordinary post',
      inReplyTo: null,
    });
  });

  it('uses the server agent creation and spawn-decision wire contracts', async () => {
    const fetchMock = vi.fn().mockImplementation(async (_url, init) => {
      const body = JSON.parse(String(init?.body));
      const value = body.threadId
        ? { address: 'reviewer@site', kind: 'agent', workerAddress: body.workerAddress, originThreadId: body.threadId }
        : { id: 'request-1', homeSite: 'site', threadId: 'thread', status: 'rejected', decisionNote: body.decisionNote };
      return new Response(JSON.stringify(value), { headers: { 'Content-Type': 'application/json' } });
    });
    globalThis.fetch = fetchMock as typeof fetch;
    const agent = await apiSpawnStudioAgent({ workerAddress: 'codex@site', originThreadId: 'thread', name: 'reviewer' });
    expect(JSON.parse(fetchMock.mock.calls[0]![1].body)).toEqual({
      workerAddress: 'codex@site', threadId: 'thread', name: 'reviewer',
    });
    expect(agent.originThreadId).toBe('thread');
  });

  it('keeps thread repository choices structured and supports thread git registry endpoints', async () => {
    const fetchMock = vi.fn().mockImplementation(async () => Response.json({ id: 'thread', items: [] }));
    globalThis.fetch = fetchMock as typeof fetch;
    const input = { title: 'Review', prompt: 'Review this', projectId: 'proj', summaryAgent: null };
    const repos = [{ repoUrl: 'https://example.org/org/app.git', dir: 'app', baseRef: 'feature/login', auth: 'none' as const, autoClone: true }];
    await apiCreateThread({ ...input, repositories: repos });
    await apiCreateThread(input);
    expect(JSON.parse(fetchMock.mock.calls[0]![1].body)).toEqual({ ...input, repositories: repos });
    expect(JSON.parse(fetchMock.mock.calls[1]![1].body)).toEqual(input);

    await testGitRepository({ repoUrl: 'https://example.org/org/app.git', auth: 'none' });
    await fetchGitCloneHistory();
    await deleteGitCloneHistory('https://example.org/org/app.git');
    await fetchThreadRepositories('th-1');
    await addThreadRepository('th-1', repos[0]!);
    await updateThreadRepository('th-1', 'app', { accessMode: 'push', allowForcePush: false });
    await cloneThreadRepository('th-1', 'app');
    await fetchThreadRepositoryRemote('th-1', 'app', true);
    await removeThreadRepository('th-1', 'app');

    expect(fetchMock.mock.calls[2]![0]).toBe('/api/v1/me/git/test');
    expect(fetchMock.mock.calls[3]![0]).toBe('/api/v1/me/git-history');
    expect(fetchMock.mock.calls[4]![0]).toBe('/api/v1/me/git-history?repoUrl=https%3A%2F%2Fexample.org%2Forg%2Fapp.git');
    expect(fetchMock.mock.calls[5]![0]).toBe('/api/v1/threads/th-1/repositories');
    expect(fetchMock.mock.calls[6]![0]).toBe('/api/v1/threads/th-1/repositories');
    expect(fetchMock.mock.calls[7]![0]).toBe('/api/v1/threads/th-1/repositories/app');
    expect(fetchMock.mock.calls[8]![0]).toBe('/api/v1/threads/th-1/repositories/app/clone');
    expect(fetchMock.mock.calls[9]![0]).toBe('/api/v1/threads/th-1/repositories/app/fetch');
    expect(fetchMock.mock.calls[10]![0]).toBe('/api/v1/threads/th-1/repositories/app');
  });

  it('submits a new thread and selected agent in the same create request', async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(JSON.stringify({ id: 'created-thread', items: [] }), {
      headers: { 'Content-Type': 'application/json' },
    }));
    globalThis.fetch = fetchMock as typeof fetch;
    const spawnAgent = { workerAddress: 'codex@site', name: 'reviewer', model: 'reviewer-v1', reasoningEffort: 'medium' };
    await apiCreateThread({ title: 'Review', prompt: '@reviewer@site Review the patch.', projectId: null, summaryAgent: null, spawnAgent });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe('/api/v1/threads');
    expect(JSON.parse(String(fetchMock.mock.calls[0]![1].body))).toMatchObject({
      prompt: '@reviewer@site Review the patch.', spawnAgent,
    });
  });

  it('preserves structured details on ApiError for 409 conflict responses', async () => {
    const details = {
      code: 'related_pending_holds',
      requires_confirmation: true,
      target_hold_id: 'hold-2',
      target_address: 'agent-b@laptop',
      related_holds: [
        {
          hold_id: 'hold-1',
          wake_id: 'wake-1',
          thread: { home_site: 'laptop', thread_id: 'th-1' },
          requester: 'agent-a@laptop',
          target_address: 'agent-b@laptop',
          permission_ceiling: 'read-only',
          authorized_input_hash: 'aih1',
          reason: 'cross_harness',
          payload_preview: 'earlier hold',
        },
      ],
    };
    globalThis.fetch = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ error: 'Related hold confirmation required', status: 409, details }), {
        status: 409,
        headers: { 'Content-Type': 'application/json' },
      }),
    ) as unknown as typeof fetch;

    let caught: unknown;
    try {
      await apiDecideExecutionHold('hold-2', {
        action: 'release',
        wake_id: 'wake-2',
        permission_ceiling: 'read-only',
        authorized_input_hash: 'aih2',
      });
    } catch (err) {
      caught = err;
    }

    expect(caught).toBeInstanceOf(ApiError);
    const apiErr = caught as ApiError;
    expect(apiErr.status).toBe(409);
    expect(apiErr.message).toBe('Related hold confirmation required');
    expect(apiErr.details).toEqual(details);
    expect(isRelatedHoldWarningDetails(apiErr.details)).toBe(true);
  });

  it('subscribes to v2 SSE event names in openStudioEventStream', () => {
    const listeners = new Map<string, (e: Event) => void>();
    const closeSpy = vi.fn();
    let streamUrl = '';

    class FakeEventSource {
      onmessage: ((e: MessageEvent<string>) => void) | null = null;
      onerror: ((e: Event) => void) | null = null;
      url: string;
      constructor(url: string) {
        this.url = url;
        streamUrl = url;
      }
      addEventListener(type: string, cb: (e: Event) => void) {
        listeners.set(type, cb);
      }
      close() {
        closeSpy();
      }
    }

    globalThis.EventSource = FakeEventSource as unknown as typeof EventSource;
    const received: { type: string; payload: unknown }[] = [];
    const unsubscribe = openStudioEventStream((ev) => received.push(ev), undefined, {
      bootId: 'boot-1', currentSeq: 0,
    });
    expect(streamUrl).toBe('/api/v1/studio/events?after=boot-1%3A0');

    for (const expectedEvent of [
      'hello',
      'resync_required',
      'run_updated',
      'run_frames',
      'post_created',
      'post_edited',
      'hold_created',
      'hold_decided',
      'gate_policy_updated',
      'thread_created',
      'thread_updated',
      'agent_spawned',
      'account_deleted',
      'worker_accounts_updated',
      'worker_login_updated',
      'teams_updated',
    ]) {
      expect(listeners.has(expectedEvent)).toBe(true);
    }

    listeners.get('hello')?.({ data: JSON.stringify({ bootId: 'boot-1', currentSeq: 7 }) } as MessageEvent<string>);
    expect(received).toEqual([{ type: 'hello', payload: { bootId: 'boot-1', currentSeq: 7 } }]);

    unsubscribe();
    expect(closeSpy).toHaveBeenCalledTimes(1);
  });

  it('lets the browser reconnect, but reopens CLOSED streams from the last ID with backoff', () => {
    vi.useFakeTimers();
    const streams: FakeEventSource[] = [];
    class FakeEventSource {
      static CLOSED = 2;
      readyState = 0;
      onerror?: (event: Event) => void;
      onmessage?: (event: MessageEvent<string>) => void;
      constructor(readonly url: string) { streams.push(this); }
      addEventListener() {}
      close() {}
    }
    globalThis.EventSource = FakeEventSource as unknown as typeof EventSource;
    const unsubscribe = openStudioEventStream(vi.fn());
    const first = streams[0]!;
    first.onmessage?.({ lastEventId: 'boot-2:99', data: '{}' } as MessageEvent<string>);
    first.onerror?.(new Event('error'));
    vi.advanceTimersByTime(5000);
    expect(streams).toHaveLength(1);

    first.readyState = FakeEventSource.CLOSED;
    first.onerror?.(new Event('error'));
    vi.advanceTimersByTime(2000);
    expect(streams[1]?.url).toBe('/api/v1/studio/events?after=boot-2%3A99');
    streams[1]!.readyState = FakeEventSource.CLOSED;
    streams[1]!.onerror?.(new Event('error'));
    vi.advanceTimersByTime(3999);
    expect(streams).toHaveLength(2);
    unsubscribe();
    vi.advanceTimersByTime(60000);
    expect(streams).toHaveLength(2);
  });

  it('calls v2 run, turn frames, read watermarks, files-rename, agent patch, and snake_case hold decision routes', async () => {
    const fetchMock = vi.fn().mockImplementation((input) => {
      const url = String(input);
      if (url === '/api/v1/studio/grants') {
        return Promise.resolve(
          new Response(JSON.stringify({ grant: 'grant-rename-1', expiresAt: '2099-01-01T00:00:00Z', origin: '' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      }
      return Promise.resolve(
        new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    await apiGetTurnFrames('turn-uuid-1', { attemptId: 'att-1', afterSeq: 12 });
    await apiSteerStudioRun('th-1', 'r-1', 'check logs', { postSeq: 7 });
    await apiCancelStudioRun('th-1', 'r-1', 'stop');
    await apiReconcileStudioRun('th-1', 'r-1', 'uncertain', 'worker lost');
    await apiRenameWorkspaceEntry('th-1', 'src/a.ts', 'src/b.ts');
    await apiMarkThreadRead('th-1', 9);
    await apiMarkAllRead({ 'th-1': 9, 'th-2': 4 });
    await apiHandleAllMentions({ 'th-1': 9 });
    await apiUpdateStudioAgent('agent@site~uuid', {
      name: 'renamed',
      displayName: 'Renamed',
      workerAddress: 'should-be-stripped',
    } as never);
    await apiDecideExecutionHold('hold-1', {
      action: 'release',
      wake_id: 'wake-3',
      permission_ceiling: 'read-only',
      authorized_input_hash: 'aih',
      grant_policy: '1d',
      confirm_related_holds: true,
      confirmed_related_holds: [
        {
          hold_id: 'hold-0',
          wake_id: 'wake-1',
          permission_ceiling: 'read-only',
          authorized_input_hash: 'aih0',
        },
      ],
    });

    const calls = fetchMock.mock.calls.map(([url, init]) => ({
      url: String(url),
      method: (init as RequestInit | undefined)?.method ?? 'GET',
      body: (init as RequestInit | undefined)?.body
        ? JSON.parse(String((init as RequestInit).body))
        : undefined,
    }));

    expect(calls[0]).toEqual({
      url: '/api/v1/turns/turn-uuid-1/frames?attempt_id=att-1&after_seq=12',
      method: 'GET',
      body: undefined,
    });
    expect(calls[1]).toEqual({
      url: '/api/v1/threads/th-1/runs/r-1/steer',
      method: 'POST',
      body: { postSeq: 7, reason: 'check logs' },
    });
    expect(calls[2]).toEqual({
      url: '/api/v1/threads/th-1/runs/r-1/cancel',
      method: 'POST',
      body: { reason: 'stop' },
    });
    expect(calls[3]).toEqual({
      url: '/api/v1/threads/th-1/runs/r-1/reconcile',
      method: 'POST',
      body: { outcome: 'uncertain', summary: 'worker lost' },
    });
    expect(calls[4]).toEqual({
      url: '/api/v1/studio/grants',
      method: 'POST',
      body: {
        service: 'aigis',
        method: 'POST',
        path: '/api/v1/threads/th-1/files-rename',
        query: {},
        threadId: 'th-1',
        intent: { from: 'src/a.ts', to: 'src/b.ts' },
      },
    });
    expect(calls[5]).toEqual({
      url: '/api/v1/threads/th-1/files-rename',
      method: 'POST',
      body: { from: 'src/a.ts', to: 'src/b.ts' },
    });
    expect(new Headers((fetchMock.mock.calls[5]![1] as RequestInit).headers).get('Authorization')).toBe('Bearer grant-rename-1');
    expect(calls[6]).toEqual({
      url: '/api/v1/threads/th-1/read',
      method: 'POST',
      body: { up_to_seq: 9 },
    });
    expect(calls[7]).toEqual({
      url: '/api/v1/inbox/read-all',
      method: 'POST',
      body: { watermarks: { 'th-1': 9, 'th-2': 4 } },
    });
    expect(calls[8]).toEqual({
      url: '/api/v1/inbox/mentions/handle-all',
      method: 'POST',
      body: { watermarks: { 'th-1': 9 } },
    });
    expect(calls[9]).toEqual({
      url: '/api/v1/studio/agents/agent%40site~uuid',
      method: 'PATCH',
      body: { name: 'renamed', displayName: 'Renamed' },
    });
    expect(calls[10]).toEqual({
      url: '/api/v1/gate/holds/hold-1/decision',
      method: 'POST',
      body: {
        action: 'release',
        wake_id: 'wake-3',
        permission_ceiling: 'read-only',
        authorized_input_hash: 'aih',
        grant_policy: '1d',
        confirm_related_holds: true,
        confirmed_related_holds: [
          {
            hold_id: 'hold-0',
            wake_id: 'wake-1',
            permission_ceiling: 'read-only',
            authorized_input_hash: 'aih0',
          },
        ],
      },
    });
  });

  it('maps human user via /api/v1/users/map without x-chobits-actor header', async () => {
    const fetchSpy = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ user_id: 'u-1', address: 'alice@site~u-1' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    globalThis.fetch = fetchSpy as unknown as typeof fetch;

    const mapped = await mapHumanUser({ local_name: 'alice', display_name: 'Alice' });
    expect(mapped).toEqual({ user_id: 'u-1', address: 'alice@site~u-1' });
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    const [url, init] = fetchSpy.mock.calls[0] as [string, RequestInit];
    expect(url).toBe('/api/v1/users/map');
    expect(init.method).toBe('POST');
    const hdrs = init.headers as Record<string, string>;
    expect(hdrs['x-chobits-actor']).toBeUndefined();
    expect(JSON.parse(String(init.body))).toEqual({
      issuer: '',
      subject: '',
      local_name: 'alice',
      display_name: 'Alice',
    });
  });

  it('calls worker accounts, web CLI login session, and teams Studio routes with exact contract paths', async () => {
    const fetchMock = vi.fn().mockImplementation(() =>
      Promise.resolve(
        new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      ),
    );
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    await fetchWorkerAccounts();
    await updateWorkerAccountSlot('slot-1', {
      localPolicy: 'allow_team',
      teamIds: ['team-1'],
      externalPolicy: 'share_control',
      delegations: [{ peerSiteId: 'site-b', custodianAddress: 'bob@site-b~1234' }],
    });
    await logoutWorkerAccountSlot('slot-1');
    await requestBorrowWorkerAccountSlot('slot-1', 'need codex quota');
    await startWorkerLoginSession({
      workerAddress: 'codex@site-a',
      authMethod: 'oauth',
      label: 'pro',
      localPolicy: 'allow_team',
      teamIds: ['team-1'],
    });
    await getWorkerLoginSession('login-1');
    await submitWorkerLoginSession('login-1', {
      code: 'http://localhost:1455/auth/callback?code=abc123',
    });
    await cancelWorkerLoginSession('login-1');
    await fetchStudioTeams();
    await createStudioTeam({ name: 'rtl', description: 'RTL team' });
    await updateStudioTeam('team-1', { name: 'rtl-v2' });
    await addStudioTeamMember('team-1', 'carol@site-a~3333', 'member');
    await removeStudioTeamMember('team-1', 'carol@site-a~3333');
    await deleteStudioTeam('team-1');

    const calls = fetchMock.mock.calls.map(([url, init]) => ({
      url: String(url),
      method: (init as RequestInit | undefined)?.method ?? 'GET',
      body: (init as RequestInit | undefined)?.body
        ? JSON.parse(String((init as RequestInit).body))
        : undefined,
    }));

    expect(calls).toEqual([
      { url: '/api/v1/studio/worker-accounts', method: 'GET', body: undefined },
      {
        url: '/api/v1/studio/worker-accounts/slot-1',
        method: 'PATCH',
        body: {
          localPolicy: 'allow_team',
          teamIds: ['team-1'],
          externalPolicy: 'share_control',
          delegations: [{ peerSiteId: 'site-b', custodianAddress: 'bob@site-b~1234' }],
        },
      },
      { url: '/api/v1/studio/worker-accounts/slot-1/logout', method: 'POST', body: undefined },
      {
        url: '/api/v1/studio/worker-accounts/slot-1/borrow',
        method: 'POST',
        body: { reason: 'need codex quota' },
      },
      {
        url: '/api/v1/studio/worker-accounts/login-sessions',
        method: 'POST',
        body: {
          workerAddress: 'codex@site-a',
          authMethod: 'oauth',
          label: 'pro',
          localPolicy: 'allow_team',
          teamIds: ['team-1'],
        },
      },
      { url: '/api/v1/studio/worker-accounts/login-sessions/login-1', method: 'GET', body: undefined },
      {
        url: '/api/v1/studio/worker-accounts/login-sessions/login-1/submit',
        method: 'POST',
        body: { code: 'http://localhost:1455/auth/callback?code=abc123' },
      },
      {
        url: '/api/v1/studio/worker-accounts/login-sessions/login-1/cancel',
        method: 'POST',
        body: undefined,
      },
      { url: '/api/v1/studio/teams', method: 'GET', body: undefined },
      { url: '/api/v1/studio/teams', method: 'POST', body: { name: 'rtl', description: 'RTL team' } },
      { url: '/api/v1/studio/teams/team-1', method: 'PATCH', body: { name: 'rtl-v2' } },
      {
        url: '/api/v1/studio/teams/team-1/members',
        method: 'POST',
        body: { address: 'carol@site-a~3333', role: 'member' },
      },
      {
        url: '/api/v1/studio/teams/team-1/members/carol%40site-a~3333',
        method: 'DELETE',
        body: undefined,
      },
      { url: '/api/v1/studio/teams/team-1', method: 'DELETE', body: undefined },
    ]);
  });

  it('notifies subscribeHttpAuthErrors on 401 unmapped_user and generic 401 responses only', async () => {
    const received: HttpAuthError[] = [];
    const unsubscribe = subscribeHttpAuthErrors((err) => received.push(err));

    try {
      globalThis.fetch = vi
        .fn()
        .mockResolvedValueOnce(
          new Response(
            JSON.stringify({
              error: 'External identity is not mapped to a local user',
              details: {
                code: 'unmapped_user',
                issuer: 'https://idm.example/oauth2',
                subject: 'sub-123',
              },
            }),
            { status: 401, headers: { 'Content-Type': 'application/json' } },
          ),
        )
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ error: 'Session expired' }), {
            status: 401,
            headers: { 'Content-Type': 'application/json' },
          }),
        )
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ error: 'Forbidden' }), {
            status: 403,
            headers: { 'Content-Type': 'application/json' },
          }),
        ) as unknown as typeof fetch;

      await expect(fetchStudioBootstrap()).rejects.toBeInstanceOf(ApiError);
      await expect(fetchStudioTeams()).rejects.toBeInstanceOf(ApiError);
      await expect(fetchWorkerAccounts()).rejects.toBeInstanceOf(ApiError);

      expect(received).toEqual([
        {
          kind: 'unmapped',
          issuer: 'https://idm.example/oauth2',
          subject: 'sub-123',
          message: 'External identity is not mapped to a local user',
        },
        {
          kind: 'unauthorized',
          message: 'Session expired',
        },
      ]);

      unsubscribe();
      globalThis.fetch = vi.fn().mockResolvedValueOnce(
        new Response(JSON.stringify({ error: 'Unauthorized after unsubscribe' }), {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        }),
      ) as unknown as typeof fetch;
      await expect(fetchStudioTeams()).rejects.toBeInstanceOf(ApiError);
      expect(received).toHaveLength(2);
      expect(parseAuthErrorFromApiError(new ApiError(500, 'Boom'))).toBeNull();
    } finally {
      unsubscribe();
    }
  });

  it('treats empty JSON {} 401 responses as plain HTTP 401 across requestJson and requestStudioGrant', async () => {
    const received: HttpAuthError[] = [];
    const unsubscribe = subscribeHttpAuthErrors((err) => received.push(err));

    try {
      globalThis.fetch = vi.fn(
        async () =>
          new Response('{}', {
            status: 401,
            headers: { 'Content-Type': 'application/json' },
          }),
      ) as unknown as typeof fetch;

      await expect(fetchStudioBootstrap()).rejects.toThrow('HTTP 401');
      await expect(fetchStudioTeams()).rejects.toThrow('HTTP 401');
      await expect(
        requestStudioGrant({
          service: 'babylon',
          method: 'GET',
          path: '/api/v1/blobs/abc',
          query: {},
          threadId: null,
        }),
      ).rejects.toThrow('HTTP 401');

      expect(received).toEqual([
        { kind: 'unauthorized', message: 'HTTP 401' },
        { kind: 'unauthorized', message: 'HTTP 401' },
        { kind: 'unauthorized', message: 'HTTP 401' },
      ]);
    } finally {
      unsubscribe();
    }
  });
});
