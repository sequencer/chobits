// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { resolve } from 'node:path';
import * as sass from 'sass';
import App from '../../App';
import { UnauthorizedScreen } from './AuthScreens';
import {
  clearDevtoolsCapture,
  getDevtoolsCaptureSnapshot,
  recordHttpStart,
} from '../../api/devtoolsRecorder';
import { fetchStudioTeams, type StudioBootstrapResponse } from '../../api/httpClient';
import * as mediaStreaming from '../../api/mediaStreaming';
import { registerSessionCleanup } from '../../api/sessionCleanup';
import { SessionProvider, useSession } from '../../api/sessionStore';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { AppErrorBoundary, ScopedErrorBoundary } from '../../components/AppErrorBoundary';
import { I18nProvider } from '../../i18n';
import { BrowserNotifications, setBrowserNotifications } from '../shell/BrowserNotifications';
import { UserSettingsPage } from '../settings/UserSettingsPage';
import type { ThreadAccessInfo } from '../../types/models';
import {
  clearMintedSecretLeases,
  getDraftSecretGrants,
  beginDraftSecretMint,
} from '../../lib/secretLeaseTokens';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeBootstrap(viewer: string): StudioBootstrapResponse {
  return {
    bootId: 'boot-test',
    currentSeq: 1,
    peeringEnabled: false,
    viewer,
    isSiteAdmin: false,
    sites: INITIAL_SITES,
    identities: INITIAL_IDENTITIES,
    projects: INITIAL_PROJECTS,
    threads: INITIAL_THREADS,
  };
}

class MockEventSource {
  onmessage: ((e: MessageEvent<string>) => void) | null = null;
  onerror: ((e: Event) => void) | null = null;
  addEventListener() {}
  close() {}
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

async function flushAsync() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

describe('AuthGate, SessionProvider, Onboarding & ErrorBoundary', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;
  let container: HTMLDivElement;
  let root: Root | null = null;

  beforeEach(() => {
    container = document.createElement('div');
    document.body.appendChild(container);
    globalThis.EventSource = MockEventSource as unknown as typeof EventSource;
  });

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    clearMintedSecretLeases();
    clearDevtoolsCapture();
    container.remove();
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('transitions booting -> unmapped -> authenticated without React hook errors and validates ID rules', async () => {
    const startMedia = vi.spyOn(mediaStreaming, 'initStudioMediaStreaming');
    const consoleErr = vi.spyOn(console, 'error').mockImplementation(() => {});
    const calls: { url: string; method: string; body?: unknown }[] = [];
    let mapped = false;

    globalThis.fetch = vi.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';
      const body = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : undefined;
      calls.push({ url, method, body });

      if (url === '/api/v1/studio/bootstrap') {
        if (!mapped) {
          return new Response(
            JSON.stringify({
              error: 'External identity is not mapped to a local user',
              details: {
                code: 'unmapped_user',
                issuer: 'https://idm.example.org/oauth2/openid/chobits',
                subject: '05585411-ae71-491e-9f38-e18b831387c6',
              },
            }),
            { status: 401, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response(JSON.stringify(makeBootstrap('eve@laptop')), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (url === '/api/v1/users/map' && method === 'POST') {
        mapped = true;
        return new Response(
          JSON.stringify({ user_id: 'uid-eve', address: 'eve@laptop', is_human: true }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }

      return new Response(JSON.stringify({}), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }) as unknown as typeof fetch;

    root = createRoot(container);
    await act(async () => {
      root!.render(<App />);
    });
    await flushAsync();

    // Verify OnboardingScreen rendered cleanly with ID label & character-rule hint
    expect(startMedia).not.toHaveBeenCalled();
    const idInput = container.querySelector('#chobits-onboard-id') as HTMLInputElement | null;
    const displayInput = container.querySelector('#chobits-onboard-display') as HTMLInputElement | null;
    const form = container.querySelector('form');
    expect(idInput).not.toBeNull();
    expect(displayInput).not.toBeNull();
    expect(form).not.toBeNull();
    expect(container.textContent).toContain('05585411-ae71-491e-9f38-e18b831387c6');
    expect(container.querySelector('label[for="chobits-onboard-id"]')?.textContent).toBe('ID');
    expect(container.textContent).toMatch(/letters, numbers|英文字母、数字/);
    expect(container.querySelector('.cds--header')).toBeNull();
    expect(consoleErr).not.toHaveBeenCalled();

    // Invalid ID characters should be blocked client-side without calling POST /api/v1/users/map
    await act(async () => {
      setInputValue(idInput!, 'bad user@site');
    });
    await act(async () => {
      form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await flushAsync();
    expect(calls.some((c) => c.url === '/api/v1/users/map')).toBe(false);
    expect(idInput!.getAttribute('aria-invalid')).toBe('true');

    // Valid ID + Display Name submits /api/v1/users/map and boots authenticated workspace
    await act(async () => {
      setInputValue(idInput!, 'eve');
      setInputValue(displayInput!, 'Eve Chen');
    });
    await act(async () => {
      form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await flushAsync();

    expect(calls.filter((c) => c.url === '/api/v1/users/map')).toEqual([
      {
        url: '/api/v1/users/map',
        method: 'POST',
        body: {
          issuer: '',
          subject: '',
          local_name: 'eve',
          display_name: 'Eve Chen',
        },
      },
    ]);
    expect(container.querySelector('#chobits-onboard-id')).toBeNull();
    expect(startMedia).toHaveBeenCalledTimes(1);
    expect(container.querySelector('.cds--header')).not.toBeNull();
    expect(consoleErr).not.toHaveBeenCalled();
  });

  it.each([
    ['  Lab <East>  ', 'Lab <East>'],
    ['   ', 'Chobits Studio'],
    [null, 'Chobits Studio'],
  ])('uses the public Studio banner %j on the login page', async (studioBanner, expected) => {
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) =>
      String(input) === '/studio-banner.json'
        ? Response.json({ studioBanner })
        : new Response(null, { status: 401 }),
    );
    root = createRoot(container);
    await act(async () => root!.render(<App />));
    await flushAsync();
    expect(container.querySelector('.cb-sign-in h1')?.textContent).toBe(expected);
  });

  it('offers only OAuth sign-in on a plain 401 and preserves the Studio deep link', async () => {
    const startMedia = vi.spyOn(mediaStreaming, 'initStudioMediaStreaming');
    const previous = window.location.href;
    const returnTo = '/threads/thread-1?view=files&path=a%2Bb#post-3';
    window.history.replaceState(null, '', returnTo);
    globalThis.fetch = vi.fn(async () => new Response(null, { status: 401 }));

    try {
      root = createRoot(container);
      await act(async () => root!.render(<App />));
      await flushAsync();

      const screen = container.querySelector('.cb-sign-in')!;
      expect(startMedia).not.toHaveBeenCalled();
      expect(screen.querySelector('h1')?.textContent).toBe('Chobits Studio');
      expect(screen.querySelector('input, form')).toBeNull();
      expect(screen.textContent).not.toContain('HTTP 401');
      const links = screen.querySelectorAll('a');
      expect(links).toHaveLength(1);
      const url = new URL(links[0]!.href);
      expect(url.origin).toBe(window.location.origin);
      expect(url.pathname).toBe('/oauth2/start');
      expect(url.searchParams.get('rd')).toBe(returnTo);
    } finally {
      window.history.replaceState(null, '', previous);
    }
  });

  it('intercepts mid-session 401 errors globally and transitions out of the workspace', async () => {
    const stopMedia = vi.fn();
    const startMedia = vi.spyOn(mediaStreaming, 'initStudioMediaStreaming').mockReturnValue(stopMedia);
    globalThis.fetch = vi.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === '/api/v1/studio/bootstrap') {
        return new Response(JSON.stringify(makeBootstrap('alice@laptop')), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'Session expired' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      });
    }) as unknown as typeof fetch;

    root = createRoot(container);
    await act(async () => {
      root!.render(<App />);
    });
    await flushAsync();
    expect(container.querySelector('.cds--header')).not.toBeNull();

    // Any downstream API call returning 401 moves AuthGate to UnauthorizedScreen
    expect(startMedia).toHaveBeenCalledTimes(1);
    expect(stopMedia).not.toHaveBeenCalled();
    await act(async () => {
      await expect(fetchStudioTeams()).rejects.toThrow('Session expired');
    });
    await flushAsync();

    expect(container.querySelector('.cds--header')).toBeNull();
    expect(container.querySelector('.cb-auth-screen')?.textContent).toContain('Session expired');
    expect(stopMedia).toHaveBeenCalledTimes(1);
  });

  it('remounts StudioProvider subtree on account switch via key={sessionKey} to prevent state leaks', async () => {
    function StatefulProbe() {
      const [count, setCount] = useState(0);
      return (
        <button data-testid="probe-btn" onClick={() => setCount((c) => c + 1)}>
          count:{count}
        </button>
      );
    }

    function Harness() {
      const { state, switchSession } = useSession();
      if (state.kind !== 'authenticated') return null;
      return (
        <div>
          <button
            data-testid="switch-bob"
            onClick={() => switchSession(makeBootstrap('bob@laptop'))}
          >
            switch:{state.session.viewer}
          </button>
          <StudioProvider key={state.session.sessionKey} session={state.session}>
            <StatefulProbe />
          </StudioProvider>
        </div>
      );
    }

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <SessionProvider initialBootstrap={makeBootstrap('alice@laptop')}>
            <Harness />
          </SessionProvider>
        </I18nProvider>,
      );
    });

    const probeBtn = () => container.querySelector('[data-testid="probe-btn"]') as HTMLButtonElement;
    const switchBtn = () => container.querySelector('[data-testid="switch-bob"]') as HTMLButtonElement;

    expect(switchBtn().textContent).toBe('switch:alice@laptop');
    await act(async () => {
      probeBtn().click();
    });
    expect(probeBtn().textContent).toBe('count:1');

    await act(async () => {
      switchBtn().click();
    });
    expect(switchBtn().textContent).toBe('switch:bob@laptop');
    expect(probeBtn().textContent).toBe('count:0');
  });

  it('requests notification permission only on opt-in and explains a blocked request', async () => {
    class BlockedNotification {
      static permission = 'default';
      static requestPermission = vi.fn(async () => (BlockedNotification.permission = 'denied'));
    }
    vi.stubGlobal('Notification', BlockedNotification);
    const previous = window.location.href;
    try {
      window.history.replaceState(null, '', '/settings');
      root = createRoot(container);
      await act(async () => root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={makeBootstrap('alice@laptop')}>
            <UserSettingsPage />
          </StudioProvider>
        </I18nProvider>,
      ));
      const toggle = container.querySelector<HTMLButtonElement>('#browser-notifications')!;
      expect(toggle.getAttribute('aria-checked')).toBe('false');
      expect(BlockedNotification.requestPermission).not.toHaveBeenCalled();
      await act(async () => toggle.click());
      expect(BlockedNotification.requestPermission).toHaveBeenCalledOnce();
      expect(toggle.disabled).toBe(true);
      expect(container.textContent).toContain('浏览器已阻止通知');
    } finally {
      window.history.replaceState(null, '', previous);
      vi.unstubAllGlobals();
    }
  });

  it('notifies the opted-in viewer of new background mentions and subscribed posts once, with a link to the post', async () => {
    const viewer = 'alice@laptop';
    const bootstrap = makeBootstrap(viewer);
    const thread = { ...bootstrap.threads[0]!, currentSeq: 10, viewerSubscribed: false };
    bootstrap.threads = [thread];
    const stream = new EventTarget();
    class Stream {
      addEventListener = stream.addEventListener.bind(stream);
      close() {}
    }
    globalThis.EventSource = Stream as unknown as typeof EventSource;
    const alerts: FakeNotification[] = [];
    class FakeNotification {
      static permission = 'granted';
      static requestPermission = vi.fn();
      onclick: (() => void) | null = null;
      close = vi.fn();
      constructor(public title: string) { alerts.push(this); }
    }
    vi.stubGlobal('Notification', FakeNotification);
    const focus = vi.spyOn(window, 'focus').mockImplementation(() => {});
    const focused = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
    globalThis.fetch = vi.fn(async () => Response.json({}));
    function Target() {
      const destination = useStudioSelector((s) => `${s.activeThreadId}#${s.scrollTargetSeq?.seq}`);
      return <output>{destination}</output>;
    }
    const update = async (seq: number, mention = false, subscribed = false, author = 'bob@laptop') => {
      const post = { type: 'post', seq, author, unreadFor: [viewer], unhandledMentionFor: mention ? [viewer] : [] };
      const next = { ...thread, currentSeq: seq, items: [post], viewerSubscribed: subscribed };
      await act(async () => {
        const data = JSON.stringify({ threadId: thread.id, payload: { thread: next } });
        stream.dispatchEvent(new MessageEvent('post_created', { data }));
      });
    };
    const updateSummary = async (id: string, createdAt: string, status = 'open') => {
      const summary = { ...thread, id, status, createdAt, detailLoaded: false, currentSeq: 1, items: [], unhandledMentionSeqs: [1] };
      const post = { seq: 1, author: 'carol@idc', unreadFor: [viewer], unhandledMentionFor: [viewer] };
      globalThis.fetch = vi.fn(async () => Response.json({ ...summary, detailLoaded: true, items: undefined, posts: [post] }));
      await act(async () => {
        const data = JSON.stringify({ threadId: id, payload: { thread: summary } });
        stream.dispatchEvent(new MessageEvent('thread_updated', { data }));
      });
    };
    try {
      root = createRoot(container);
      await act(async () => root!.render(
        <I18nProvider>
          <StudioProvider session={{ viewer, bootstrap, sessionKey: viewer, isSiteAdmin: false }}>
            <BrowserNotifications /><Target />
          </StudioProvider>
        </I18nProvider>,
      ));
      await update(11, true);
      await act(async () => { await setBrowserNotifications(viewer, true); });
      await update(11, true);
      await update(12);
      await update(13, true, true, viewer);
      focused.mockReturnValue(true);
      await update(14, true);
      focused.mockReturnValue(false);
      expect(alerts).toHaveLength(0);
      await update(15, true);
      await update(14, true);
      await update(15, true);
      expect(alerts).toHaveLength(1);
      expect(alerts[0]!.title).toContain('bob@laptop');
      await act(async () => alerts[0]!.onclick!());
      expect(focus).toHaveBeenCalledOnce();
      expect(container.textContent).toBe(`${thread.id}#15`);
      await update(16, false, true);
      expect(alerts).toHaveLength(2);
      await updateSummary('old', '2020-01-01T00:00:00Z');
      expect(alerts).toHaveLength(2);
      const createdAt = new Date().toISOString();
      await updateSummary('new', createdAt);
      expect(alerts).toHaveLength(3);
      expect(alerts[2]!.title).toContain('carol@idc');
      await updateSummary('new', createdAt, 'closed');
      expect(alerts[2]!.close).toHaveBeenCalledOnce();
      await updateSummary('new', createdAt);
      expect(alerts).toHaveLength(3);
      await act(async () => { await setBrowserNotifications(viewer, false); });
      expect(alerts[1]!.close).toHaveBeenCalledOnce();
      await update(17, true);
      expect(alerts).toHaveLength(3);
    } finally {
      await act(async () => { await setBrowserNotifications(viewer, false); });
      vi.unstubAllGlobals();
    }
  });

  it('throws when StudioProvider is rendered without session or initialBootstrap', () => {
    expect(() =>
      renderToStaticMarkup(
        <StudioProvider>
          <div />
        </StudioProvider>,
      ),
    ).toThrow('StudioProvider requires an authenticated session or an initialBootstrap fixture');
  });

  it('renders AppErrorBoundary fallback UI instead of white screen on render error', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    function Boom(): never {
      throw new Error('Synthetic render explosion');
    }

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <AppErrorBoundary>
            <Boom />
          </AppErrorBoundary>
        </I18nProvider>,
      );
    });

    const alertEl = container.querySelector('[role="alert"]');
    expect(alertEl).not.toBeNull();
    expect(alertEl?.textContent).toContain('Synthetic render explosion');
  });

  it('clears secretLeaseTokens and devtoolsRecorder caches on account switch and mid-session 401', async () => {
    function SwitchHarness() {
      const { state, switchSession } = useSession();
      if (state.kind !== 'authenticated') return null;
      return (
        <button
          data-testid="switch-account"
          onClick={() => switchSession(makeBootstrap('bob@laptop'))}
        >
          {state.session.viewer}
        </button>
      );
    }

    beginDraftSecretMint('thread-a')([{
      siteId: 'laptop',
      leaseId: 'lease-1',
      secretId: 'sec-1',
      secretName: 'API_KEY',
      uri: 'chobits-secret-ref://API_KEY@laptop',
      ttlSpec: '10m',
      maxUses: 1,
      expiresAt: '2099-01-01T00:00:00Z',
    }]);
    recordHttpStart({ method: 'GET', url: '/api/v1/studio/bootstrap' });
    expect(getDevtoolsCaptureSnapshot().entries.length).toBeGreaterThan(0);

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <SessionProvider initialBootstrap={makeBootstrap('alice@laptop')}>
            <SwitchHarness />
          </SessionProvider>
        </I18nProvider>,
      );
    });

    await act(async () => {
      (container.querySelector('[data-testid="switch-account"]') as HTMLButtonElement).click();
    });
    expect(getDraftSecretGrants('thread-a')).toEqual([]);
    expect(getDevtoolsCaptureSnapshot().entries).toHaveLength(0);

    await act(async () => {
      root?.unmount();
    });
    root = null;

    globalThis.fetch = vi.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === '/api/v1/studio/bootstrap') {
        return new Response(JSON.stringify(makeBootstrap('alice@laptop')), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'Token revoked' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      });
    }) as unknown as typeof fetch;

    root = createRoot(container);
    await act(async () => {
      root!.render(<App />);
    });
    await flushAsync();

    beginDraftSecretMint('thread-a')([{
      siteId: 'laptop',
      leaseId: 'lease-2',
      secretId: 'sec-2',
      secretName: 'GIT_PAT',
      uri: 'chobits-secret-ref://GIT_PAT@laptop',
      ttlSpec: '10m',
      maxUses: 1,
      expiresAt: '2099-01-01T00:00:00Z',
    }]);
    expect(getDevtoolsCaptureSnapshot().entries.length).toBeGreaterThan(0);

    await act(async () => {
      await expect(fetchStudioTeams()).rejects.toThrow('Token revoked');
    });
    await flushAsync();

    expect(getDraftSecretGrants('thread-a')).toEqual([]);
    expect(getDevtoolsCaptureSnapshot().entries).toHaveLength(0);
  });

  it('returns local error for createProject without ghost state and surfaces global actionError for chrome fallback failures', async () => {
    const serverBootstrap = makeBootstrap('alice@laptop');
    let bootstrapCount = 0;

    globalThis.fetch = vi.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';
      if (url === '/api/v1/studio/bootstrap') {
        bootstrapCount += 1;
        return new Response(JSON.stringify(serverBootstrap), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url === '/api/v1/projects' && method === 'POST') {
        return new Response(JSON.stringify({ error: 'Project quota exceeded' }), {
          status: 400,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.includes('/preferences') && (method === 'PUT' || method === 'PATCH' || method === 'POST')) {
        return new Response(JSON.stringify({ error: 'Preferences unavailable' }), {
          status: 503,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({}), { status: 200 });
    }) as unknown as typeof fetch;

    function MutationProbe() {
      const { createProject, setTheme, dismissActionError } = useStudioActions();
      const [localErr, setLocalErr] = useState<string | null>(null);
      const { projectsCount, actionError } = useStudioSelector(
        (s) => ({
          projectsCount: s.projects.length,
          actionError: s.actionError,
        }),
        shallowEqual,
      );
      return (
        <div>
          <span data-testid="proj-count">{projectsCount}</span>
          {localErr && <span data-testid="local-err">{localErr}</span>}
          {actionError && <span data-testid="action-err">{actionError.message}</span>}
          <button
            data-testid="create-proj"
            onClick={async () => {
              const res = await createProject({ name: 'Ghost Project', description: '' });
              setLocalErr(res.error ?? null);
            }}
          >
            create
          </button>
          <button
            data-testid="toggle-theme"
            onClick={() => setTheme('dark')}
          >
            theme
          </button>
          <button data-testid="dismiss-err" onClick={() => dismissActionError()}>
            dismiss
          </button>
        </div>
      );
    }

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <SessionProvider
            initialBootstrap={serverBootstrap}
          >
            <StudioProvider
              session={{
                viewer: 'alice@laptop',
                isSiteAdmin: false,
                sessionKey: 'alice@laptop:1',
                bootstrap: serverBootstrap,
              }}
            >
              <MutationProbe />
            </StudioProvider>
          </SessionProvider>
        </I18nProvider>,
      );
    });

    expect(container.querySelector('[data-testid="proj-count"]')?.textContent).toBe(
      String(INITIAL_PROJECTS.length),
    );

    // Local-first mutation failure returns error directly with zero ghost state or global toast.
    await act(async () => {
      (container.querySelector('[data-testid="create-proj"]') as HTMLButtonElement).click();
    });
    await flushAsync();

    expect(bootstrapCount).toBe(0);
    expect(container.querySelector('[data-testid="proj-count"]')?.textContent).toBe(
      String(INITIAL_PROJECTS.length),
    );
    expect(container.querySelector('[data-testid="local-err"]')?.textContent).toContain(
      'Project quota exceeded',
    );
    expect(container.querySelector('[data-testid="action-err"]')).toBeNull();

    // Global-fallback mutation failure (chrome preference toggle) surfaces actionError and reconciles.
    await act(async () => {
      (container.querySelector('[data-testid="toggle-theme"]') as HTMLButtonElement).click();
    });
    await flushAsync();

    expect(bootstrapCount).toBe(1);
    expect(container.querySelector('[data-testid="action-err"]')?.textContent).toContain(
      'Preferences unavailable',
    );

    await act(async () => {
      (container.querySelector('[data-testid="dismiss-err"]') as HTMLButtonElement).click();
    });
    expect(container.querySelector('[data-testid="action-err"]')).toBeNull();
  });

  it('ScopedErrorBoundary isolates render errors and resets on retry or resetKey change', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      let shouldThrow = true;
      function MaybeCrash() {
        if (shouldThrow) throw new Error('Boom panel');
        return <div data-testid="panel-ok">recovered</div>;
      }

      function Harness() {
        const [resetKey, setResetKey] = useState('v1');
        return (
          <I18nProvider>
            <button data-testid="bump-key" onClick={() => setResetKey('v2')}>
              bump
            </button>
            <ScopedErrorBoundary resetKey={resetKey}>
              <MaybeCrash />
            </ScopedErrorBoundary>
          </I18nProvider>
        );
      }

      root = createRoot(container);
      await act(async () => {
        root!.render(<Harness />);
      });

      expect(container.querySelector('[role="alert"]')?.textContent).toContain('Boom panel');

      // Retry button recovers when error clears.
      shouldThrow = false;
      const retryBtn = container.querySelector('button.cds--btn--tertiary') as HTMLButtonElement;
      expect(retryBtn).not.toBeNull();
      await act(async () => {
        retryBtn.click();
      });
      expect(container.querySelector('[data-testid="panel-ok"]')?.textContent).toBe('recovered');

      // Changing resetKey resets an errored boundary automatically.
      shouldThrow = true;
      await act(async () => {
        root!.render(
          <I18nProvider>
            <ScopedErrorBoundary resetKey="k1">
              <MaybeCrash />
            </ScopedErrorBoundary>
          </I18nProvider>,
        );
      });
      expect(container.querySelector('[role="alert"]')?.textContent).toContain('Boom panel');

      shouldThrow = false;
      await act(async () => {
        root!.render(
          <I18nProvider>
            <ScopedErrorBoundary resetKey="k2">
              <MaybeCrash />
            </ScopedErrorBoundary>
          </I18nProvider>,
        );
      });
      expect(container.querySelector('[data-testid="panel-ok"]')?.textContent).toBe('recovered');
    } finally {
      consoleError.mockRestore();
    }
  });

  it('invokes registered session cleanups only once when bootstrap returns 401', async () => {
    globalThis.fetch = vi.fn(async () =>
      new Response(JSON.stringify({ code: 'unauthorized', error: 'Invalid session' }), {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      }),
    ) as unknown as typeof fetch;

    const cleanupSpy = vi.fn();
    const unregister = registerSessionCleanup(cleanupSpy);

    try {
      root = createRoot(container);
      await act(async () => {
        root!.render(<App />);
      });
      await flushAsync();

      expect(cleanupSpy).toHaveBeenCalledTimes(1);
      expect(container.querySelector('.cb-auth-screen')?.textContent).toContain('Invalid session');
    } finally {
      unregister();
    }
  });

  it('scopes isSiteAdmin to the signed-in viewer when inspecting another user permissions', async () => {
    const adminBootstrap: StudioBootstrapResponse = {
      ...makeBootstrap('dave@eu-gpu'),
      isSiteAdmin: true,
    };
    const projSec = INITIAL_PROJECTS.find((p) => p.id === 'proj-sec')!;
    const th39 = INITIAL_THREADS.find((t) => t.id === 'th-39')!;
    const pendingHoldOnTh39 = {
      ...INITIAL_EXECUTION_HOLDS[0]!,
      id: 'hold-sec-scope-test',
      threadId: th39.id,
      status: 'pending' as const,
      approvers: undefined,
    };

    let adminSelfAccess: ThreadAccessInfo | undefined;
    let otherAccess: ThreadAccessInfo | undefined;
    let otherCanView = true;
    let otherProjRole = '';
    let selfCanDecide = false;
    let otherCanDecide = true;

    function PermissionProbe() {
      const {
        getThreadAccess,
        canViewProject,
        getProjectRole,
        canDecideExecutionHold,
      } = useStudioSelector(
        (s) => ({
          getThreadAccess: s.getThreadAccess,
          canViewProject: s.canViewProject,
          getProjectRole: s.getProjectRole,
          canDecideExecutionHold: s.canDecideExecutionHold,
        }),
        shallowEqual,
      );

      adminSelfAccess = getThreadAccess(th39);
      otherAccess = getThreadAccess(th39, 'alice@laptop');
      otherCanView = canViewProject(projSec, 'alice@laptop');
      otherProjRole = getProjectRole(projSec, 'alice@laptop').roleLabel;
      selfCanDecide = canDecideExecutionHold(pendingHoldOnTh39);
      otherCanDecide = canDecideExecutionHold(pendingHoldOnTh39, 'alice@laptop');
      return null;
    }

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            session={{
              viewer: 'dave@eu-gpu',
              isSiteAdmin: true,
              sessionKey: 'dave@eu-gpu:1',
              bootstrap: adminBootstrap,
            }}
          >
            <PermissionProbe />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    expect(adminSelfAccess).toMatchObject({ canRead: true, canTalk: true, roleLabel: 'Admin' });
    expect(otherAccess).toMatchObject({ canRead: false, canTalk: false, roleLabel: 'No access' });
    expect(otherCanView).toBe(false);
    expect(otherProjRole).toBe('No access');
    expect(selfCanDecide).toBe(true);
    expect(otherCanDecide).toBe(false);
  });

  it('hides empty JSON {} 401 challenge text above the sign-in button when a session expires', async () => {
    let expired = false;
    globalThis.fetch = vi.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === '/api/v1/studio/bootstrap') {
        return new Response(JSON.stringify(makeBootstrap('alice@laptop')), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (expired) {
        return new Response('{}', {
          status: 401,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({}), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }) as unknown as typeof fetch;

    root = createRoot(container);
    await act(async () => {
      root!.render(<App />);
    });
    await flushAsync();
    expect(container.querySelector('.cds--header')).not.toBeNull();

    expired = true;
    await act(async () => {
      await expect(fetchStudioTeams()).rejects.toThrow('HTTP 401');
    });
    await flushAsync();

    const screen = container.querySelector('.cb-sign-in');
    expect(screen).not.toBeNull();
    expect(screen!.querySelector('[role="status"]')).toBeNull();
    expect(screen!.textContent).not.toContain('{}');
    expect(screen!.textContent).not.toContain('HTTP 401');
  });

  it('signs out in-app via /oauth2/sign_out and lands on the Studio sign-in screen without {} text', async () => {
    const previous = window.location.href;
    window.history.replaceState(null, '', '/threads/th-1');
    const signOutCalls: Array<{ url: string; init?: RequestInit }> = [];
    const cleanupSpy = vi.fn();
    const unregister = registerSessionCleanup(cleanupSpy);

    globalThis.fetch = vi.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === '/api/v1/studio/bootstrap') {
        return new Response(JSON.stringify(makeBootstrap('alice@laptop')), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/oauth2/sign_out')) {
        signOutCalls.push({ url, init });
        return { type: 'opaqueredirect', status: 0 } as unknown as Response;
      }
      return new Response(JSON.stringify({}), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }) as unknown as typeof fetch;

    try {
      root = createRoot(container);
      await act(async () => {
        root!.render(<App />);
      });
      await flushAsync();

      const trigger = container.querySelector('button.cb-header-viewer') as HTMLButtonElement | null;
      expect(trigger).not.toBeNull();
      await act(async () => {
        trigger!.click();
      });

      const signOutItem = document.body.querySelector('[role="menuitem"]') as HTMLElement | null;
      expect(signOutItem).not.toBeNull();
      await act(async () => {
        signOutItem!.click();
      });
      await flushAsync();

      expect(cleanupSpy).toHaveBeenCalledTimes(1);
      expect(signOutCalls).toHaveLength(1);
      expect(signOutCalls[0]!.url).toBe('/oauth2/sign_out?rd=%2F');
      expect(signOutCalls[0]!.init).toMatchObject({
        method: 'GET',
        credentials: 'same-origin',
        redirect: 'manual',
      });
      expect(window.location.pathname).toBe('/');

      const screen = container.querySelector('.cb-sign-in');
      expect(screen).not.toBeNull();
      expect(screen!.querySelector('[role="status"]')).toBeNull();
      expect(screen!.textContent).not.toContain('{}');
      const link = screen!.querySelector('a') as HTMLAnchorElement | null;
      expect(link).not.toBeNull();
      const url = new URL(link!.href);
      expect(url.pathname).toBe('/oauth2/start');
      expect(url.searchParams.get('rd')).toBe('/');
    } finally {
      unregister();
      window.history.replaceState(null, '', previous);
    }
  });

  it('loops the sign-in background relief rows infinitely and pauses only the hovered row', () => {
    const html = renderToStaticMarkup(
      <I18nProvider>
        <UnauthorizedScreen />
      </I18nProvider>,
    );
    const wrapper = document.createElement('div');
    wrapper.innerHTML = html;
    const rows = wrapper.querySelectorAll('.cb-sign-in__relief .cb-sign-in__row');
    expect(rows).toHaveLength(6);
    rows.forEach((row) => {
      expect(row.querySelectorAll('.cb-sign-in__pill').length).toBeGreaterThan(0);
    });

    const { css } = sass.compile(resolve(process.cwd(), 'src/features/auth/sign-in.scss'), {
      loadPaths: [resolve(process.cwd(), 'node_modules')],
    });

    expect(css).toMatch(/\.cb-sign-in__row\s*\{[^}]*animation:\s*cb-relief-slide[^;]*infinite alternate/);
    expect(css).toMatch(
      /\.cb-sign-in__row\s+\.cb-sign-in__pill\s*\{[^}]*animation:\s*cb-relief-expand[^;]*infinite alternate/,
    );
    expect(css).toMatch(
      /\.cb-sign-in__row:hover,\s*\.cb-sign-in__row:hover\s*>\s*span\s*\{[^}]*animation-play-state:\s*paused/,
    );
    expect(css).not.toMatch(/\.cb-sign-in__relief:hover[^}]*animation-play-state:\s*paused/);
  });
});
