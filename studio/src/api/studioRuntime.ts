import type { MailGatePolicy } from '../types/models';

export const STUDIO_RELOADED_VERSION_KEY = 'misakas.studio.reloadedAssetVersion';

export type BackendConnectionStatus = 'connecting' | 'connected' | 'reconnecting' | 'demo';

export type AssetUpdateAction = 'none' | 'auto-reload' | 'prompt-reload';

export const EMPTY_MAIL_GATE_POLICY: MailGatePolicy = {
  pausedSenders: {},
  inboundHoldTargets: {},
};

/**
 * Demo mode is strictly opt-in via `?demo=1` / `?demo=true` query parameter or
 * `VITE_STUDIO_DEMO_MODE=true` build-time env var. Production builds must never
 * silently flash or fall back to fake demo data when the backend is loading or restarting.
 */
export function isDemoModeEnabled(
  search?: string,
  envFlag?: string,
): boolean {
  const effectiveEnv =
    envFlag !== undefined
      ? envFlag
      : typeof import.meta !== 'undefined' &&
          typeof import.meta.env !== 'undefined' &&
          typeof import.meta.env.VITE_STUDIO_DEMO_MODE === 'string'
        ? import.meta.env.VITE_STUDIO_DEMO_MODE
        : undefined;
  if (effectiveEnv === 'true' || effectiveEnv === '1') {
    return true;
  }

  const effectiveSearch =
    search !== undefined
      ? search
      : typeof window !== 'undefined'
        ? window.location.search
        : '';
  if (!effectiveSearch) return false;
  try {
    const params = new URLSearchParams(effectiveSearch);
    const demo = params.get('demo')?.trim().toLowerCase();
    return demo === '1' || demo === 'true';
  } catch {
    return false;
  }
}

export interface AssetUpdateDecisionInput {
  initialVersion: string | null;
  incomingVersion: string | null | undefined;
  hasUnsavedDrafts: boolean;
  lastReloadedVersion: string | null;
}

/**
 * Decide how to react when the backend reports a Studio asset fingerprint (`studioAssetVersion`).
 * - `'none'`: version unchanged or unknown
 * - `'auto-reload'`: version changed, no unsaved user drafts, and not already reloaded for this version
 * - `'prompt-reload'`: version changed, but either the user has unsaved input or we already tried
 *   reloading for this version (prevents infinite reload loops behind a misconfigured proxy)
 */
export function decideAssetUpdateAction(input: AssetUpdateDecisionInput): AssetUpdateAction {
  const incoming = input.incomingVersion?.trim() || null;
  const initial = input.initialVersion?.trim() || null;
  if (!initial || !incoming || initial === incoming) {
    return 'none';
  }
  if (input.hasUnsavedDrafts) {
    return 'prompt-reload';
  }
  if (input.lastReloadedVersion === incoming) {
    return 'prompt-reload';
  }
  return 'auto-reload';
}

/**
 * Compute bounded exponential backoff (1s -> 1.6s -> 2.56s -> 4.1s -> 5s cap) for
 * reconnecting to the Misakas backend during restarts or hot-swaps.
 */
export function computeReconnectDelayMs(attempt: number): number {
  const safeAttempt = Math.max(1, Math.floor(attempt));
  return Math.min(5000, Math.round(1000 * Math.pow(1.6, safeAttempt - 1)));
}
