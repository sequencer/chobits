import { runSessionCleanups } from '../../api/sessionCleanup';

export function oauthStartUrl(): string {
  if (typeof window === 'undefined') return '/oauth2/start';
  const { pathname, search, hash } = window.location;
  const returnTo = pathname.startsWith('//') ? '/' : pathname + search + hash;
  return `/oauth2/start?rd=${encodeURIComponent(returnTo)}`;
}

export function oauthSignOutUrl(): string {
  return `/oauth2/sign_out?rd=${encodeURIComponent('/')}`;
}

export function navigateToSignOut(
  navigate: (url: string) => void = (url) => {
    if (typeof window !== 'undefined') window.location.assign(url);
  },
): void {
  runSessionCleanups();
  navigate(oauthSignOutUrl());
}

export async function performOAuthSignOut(options?: {
  fetchImpl?: typeof fetch;
  navigate?: (url: string) => void;
}): Promise<boolean> {
  const fetchImpl = options?.fetchImpl ?? (typeof fetch === 'function' ? fetch : undefined);
  const navigate =
    options?.navigate ??
    ((url: string) => {
      if (typeof window !== 'undefined') window.location.assign(url);
    });
  const url = oauthSignOutUrl();
  if (!fetchImpl) {
    navigate(url);
    return false;
  }
  try {
    const res = await fetchImpl(url, {
      method: 'GET',
      credentials: 'same-origin',
      redirect: 'manual',
      cache: 'no-store',
    });
    if (res.type === 'opaqueredirect' || (res.status >= 200 && res.status < 400) || res.status === 404) {
      return true;
    }
    navigate(url);
    return false;
  } catch {
    navigate(url);
    return false;
  }
}
