import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import * as api from './httpClient';
import {
  parseAuthErrorFromApiError,
  subscribeHttpAuthErrors,
  type HttpAuthError,
  type StudioBootstrapResponse,
} from './httpClient';
import { runSessionCleanups } from './sessionCleanup';

export interface AuthenticatedSession {
  viewer: string;
  isSiteAdmin: boolean;
  sessionKey: string;
  bootstrap: StudioBootstrapResponse;
}

export type SessionState =
  | { kind: 'booting'; reconnecting: boolean; errorMessage: string | null }
  | { kind: 'unmapped'; issuer?: string; subject?: string }
  | { kind: 'unauthorized'; message: string }
  | { kind: 'authenticated'; session: AuthenticatedSession };

export interface SessionContextValue {
  state: SessionState;
  retryBootstrap(): void;
  completeOnboarding(localName: string, displayName: string): Promise<string | null>;
  switchSession(nextBootstrap: StudioBootstrapResponse): void;
}

const SessionContext = createContext<SessionContextValue | null>(null);

function normalizeBootstrap(partial: Partial<StudioBootstrapResponse>): StudioBootstrapResponse {
  return {
    ...partial,
    viewer: partial.viewer ?? '',
    sites: partial.sites ?? [],
    identities: partial.identities ?? [],
    projects: partial.projects ?? [],
    threads: partial.threads ?? [],
  };
}

function toAuthState(authErr: HttpAuthError): SessionState {
  if (authErr.kind === 'unmapped') {
    return { kind: 'unmapped', issuer: authErr.issuer, subject: authErr.subject };
  }
  return { kind: 'unauthorized', message: authErr.message };
}

export interface SessionProviderProps {
  children: ReactNode;
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

export function SessionProvider({ children, initialBootstrap }: SessionProviderProps) {
  const usingInitialBootstrap = Boolean(initialBootstrap);
  const sessionEpochRef = useRef(0);
  const lastViewerRef = useRef<string | null>(initialBootstrap?.viewer ?? null);
  const retryAttemptRef = useRef(0);
  const retryTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [bootNonce, setBootNonce] = useState(0);

  const [state, setState] = useState<SessionState>(() => {
    if (initialBootstrap) {
      const normalized = normalizeBootstrap(initialBootstrap);
      return {
        kind: 'authenticated',
        session: {
          viewer: normalized.viewer,
          isSiteAdmin: Boolean(normalized.isSiteAdmin),
          sessionKey: `static:${normalized.viewer}`,
          bootstrap: normalized,
        },
      };
    }
    return { kind: 'booting', reconnecting: false, errorMessage: null };
  });

  const clearRetryTimer = useCallback(() => {
    if (retryTimerRef.current) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
  }, []);

  useEffect(() => {
    if (usingInitialBootstrap) return undefined;
    return subscribeHttpAuthErrors((authErr) => {
      clearRetryTimer();
      lastViewerRef.current = null;
      runSessionCleanups();
      setState(toAuthState(authErr));
    });
  }, [clearRetryTimer, usingInitialBootstrap]);

  useEffect(() => {
    if (usingInitialBootstrap) return undefined;
    let cancelled = false;

    void (async () => {
      try {
        const bootstrap = await api.fetchStudioBootstrap();
        if (cancelled) return;
        if (!bootstrap.viewer) {
          clearRetryTimer();
          lastViewerRef.current = null;
          runSessionCleanups();
          setState({ kind: 'unauthorized', message: 'Missing authenticated viewer identity' });
          return;
        }
        if (lastViewerRef.current !== null && lastViewerRef.current !== bootstrap.viewer) {
          runSessionCleanups();
        }
        lastViewerRef.current = bootstrap.viewer;
        retryAttemptRef.current = 0;
        clearRetryTimer();
        sessionEpochRef.current += 1;
        setState({
          kind: 'authenticated',
          session: {
            viewer: bootstrap.viewer,
            isSiteAdmin: Boolean(bootstrap.isSiteAdmin),
            sessionKey: `${bootstrap.viewer}:${sessionEpochRef.current}`,
            bootstrap,
          },
        });
      } catch (err) {
        if (cancelled) return;
        const authErr = parseAuthErrorFromApiError(err);
        if (authErr) {
          clearRetryTimer();
          lastViewerRef.current = null;
          runSessionCleanups();
          setState(toAuthState(authErr));
          return;
        }
        const message = err instanceof Error ? err.message : String(err);
        setState({ kind: 'booting', reconnecting: true, errorMessage: message });
        const delay = Math.min(10_000, 2_000 * Math.pow(2, retryAttemptRef.current));
        retryAttemptRef.current += 1;
        clearRetryTimer();
        retryTimerRef.current = setTimeout(() => {
          retryTimerRef.current = null;
          if (!cancelled) setBootNonce((n) => n + 1);
        }, delay);
      }
    })();

    return () => {
      cancelled = true;
      clearRetryTimer();
    };
  }, [bootNonce, clearRetryTimer, usingInitialBootstrap]);

  const retryBootstrap = useCallback(() => {
    clearRetryTimer();
    retryAttemptRef.current = 0;
    setState({ kind: 'booting', reconnecting: false, errorMessage: null });
    setBootNonce((n) => n + 1);
  }, [clearRetryTimer]);

  const completeOnboarding = useCallback(
    async (localName: string, displayName: string): Promise<string | null> => {
      const trimmedId = localName.trim();
      const trimmedDisplay = displayName.trim();
      try {
        await api.mapHumanUser({
          local_name: trimmedId,
          display_name: trimmedDisplay || trimmedId,
        });
        retryBootstrap();
        return null;
      } catch (err) {
        return err instanceof Error ? err.message : String(err);
      }
    },
    [retryBootstrap],
  );

  const switchSession = useCallback(
    (nextBootstrap: StudioBootstrapResponse) => {
      clearRetryTimer();
      lastViewerRef.current = nextBootstrap.viewer;
      runSessionCleanups();
      sessionEpochRef.current += 1;
      setState({
        kind: 'authenticated',
        session: {
          viewer: nextBootstrap.viewer,
          isSiteAdmin: Boolean(nextBootstrap.isSiteAdmin),
          sessionKey: `${nextBootstrap.viewer}:${sessionEpochRef.current}`,
          bootstrap: nextBootstrap,
        },
      });
    },
    [clearRetryTimer],
  );

  const value = useMemo<SessionContextValue>(
    () => ({ state, retryBootstrap, completeOnboarding, switchSession }),
    [completeOnboarding, retryBootstrap, state, switchSession],
  );

  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}

export function useSession(): SessionContextValue {
  const ctx = useContext(SessionContext);
  if (!ctx) throw new Error('useSession must be used inside <SessionProvider>');
  return ctx;
}

export function useAuthenticatedSession(): AuthenticatedSession {
  const { state } = useSession();
  if (state.kind !== 'authenticated') {
    throw new Error(`Expected authenticated session, got "${state.kind}"`);
  }
  return state.session;
}
