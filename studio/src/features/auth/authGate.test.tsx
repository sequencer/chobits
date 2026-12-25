// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import App from '../../App';
import { fetchStudioTeams, type StudioBootstrapResponse } from '../../api/httpClient';
import { SessionProvider, useSession } from '../../api/sessionStore';
import { StudioProvider } from '../../api/studioStore';
import { AppErrorBoundary } from '../../components/AppErrorBoundary';
import { I18nProvider } from '../../i18n';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_SITES, INITIAL_THREADS } from '../../__tests__/fixtures';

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
    container.remove();
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('transitions booting -> unmapped -> authenticated without React hook errors and validates ID rules', async () => {
    const consoleErr = vi.spyOn(console, 'error').mockImplementation(() => {});
    const calls: { url: string; method: string; body?: unknown }[] = [];
    let mapped = false;

    globalThis.fetch = vi.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';
      const body = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : undefined;
      calls.push({ url, method, body });

      if (url === '/fed/v1/studio/bootstrap') {
        if (!mapped) {
          return new Response(
            JSON.stringify({
              error: 'External identity is not mapped to a local user',
              details: {
                code: 'unmapped_user',
                issuer: 'https://idm.wuh.xinpian.tech/oauth2/openid/chobits',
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

      if (url === '/fed/v1/users/map' && method === 'POST') {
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

    // Invalid ID characters should be blocked client-side without calling POST /fed/v1/users/map
    await act(async () => {
      setInputValue(idInput!, 'bad user@site');
    });
    await act(async () => {
      form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await flushAsync();
    expect(calls.some((c) => c.url === '/fed/v1/users/map')).toBe(false);
    expect(idInput!.getAttribute('aria-invalid')).toBe('true');

    // Valid ID + Display Name submits /fed/v1/users/map and boots authenticated workspace
    await act(async () => {
      setInputValue(idInput!, 'eve');
      setInputValue(displayInput!, 'Eve Chen');
    });
    await act(async () => {
      form!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    await flushAsync();

    expect(calls.filter((c) => c.url === '/fed/v1/users/map')).toEqual([
      {
        url: '/fed/v1/users/map',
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
    expect(container.querySelector('.cds--header')).not.toBeNull();
    expect(consoleErr).not.toHaveBeenCalled();
  });

  it('intercepts mid-session 401 errors globally and transitions out of the workspace', async () => {
    globalThis.fetch = vi.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url === '/fed/v1/studio/bootstrap') {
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
    await act(async () => {
      await expect(fetchStudioTeams()).rejects.toThrow('Session expired');
    });
    await flushAsync();

    expect(container.querySelector('.cds--header')).toBeNull();
    expect(container.querySelector('.cb-auth-screen')?.textContent).toContain('Session expired');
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
});
