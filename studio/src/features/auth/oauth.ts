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
