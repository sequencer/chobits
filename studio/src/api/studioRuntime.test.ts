import { describe, expect, it } from 'vitest';
import {
  computeReconnectDelayMs,
  decideAssetUpdateAction,
  isDemoModeEnabled,
} from './studioRuntime';

describe('studioRuntime', () => {
  it('keeps demo mode disabled by default and enables it only via explicit opt-in', () => {
    expect(isDemoModeEnabled('', '')).toBe(false);
    expect(isDemoModeEnabled('?panel=info', '')).toBe(false);
    expect(isDemoModeEnabled('?demo=0', '')).toBe(false);
    expect(isDemoModeEnabled('?demo=false', '')).toBe(false);

    expect(isDemoModeEnabled('?demo=1', '')).toBe(true);
    expect(isDemoModeEnabled('?panel=info&demo=true', '')).toBe(true);
    expect(isDemoModeEnabled('', 'true')).toBe(true);
    expect(isDemoModeEnabled('', '1')).toBe(true);
  });

  it('decides auto-reload vs prompt-reload safely based on drafts and loop guard', () => {
    // Same or missing version -> no action
    expect(
      decideAssetUpdateAction({
        initialVersion: null,
        incomingVersion: 'v1',
        hasUnsavedDrafts: false,
        lastReloadedVersion: null,
      }),
    ).toBe('none');
    expect(
      decideAssetUpdateAction({
        initialVersion: 'v1',
        incomingVersion: 'v1',
        hasUnsavedDrafts: false,
        lastReloadedVersion: null,
      }),
    ).toBe('none');

    // New version with no unsaved drafts -> auto-reload
    expect(
      decideAssetUpdateAction({
        initialVersion: 'v1',
        incomingVersion: 'v2',
        hasUnsavedDrafts: false,
        lastReloadedVersion: null,
      }),
    ).toBe('auto-reload');

    // New version while user is typing -> prompt instead of discarding draft
    expect(
      decideAssetUpdateAction({
        initialVersion: 'v1',
        incomingVersion: 'v2',
        hasUnsavedDrafts: true,
        lastReloadedVersion: null,
      }),
    ).toBe('prompt-reload');

    // Already tried reloading for v2 -> prompt instead of infinite reload loop
    expect(
      decideAssetUpdateAction({
        initialVersion: 'v1',
        incomingVersion: 'v2',
        hasUnsavedDrafts: false,
        lastReloadedVersion: 'v2',
      }),
    ).toBe('prompt-reload');
  });

  it('bounds backend reconnect backoff between 1s and 5s', () => {
    expect(computeReconnectDelayMs(1)).toBe(1000);
    expect(computeReconnectDelayMs(2)).toBe(1600);
    expect(computeReconnectDelayMs(3)).toBe(2560);
    expect(computeReconnectDelayMs(4)).toBe(4096);
    expect(computeReconnectDelayMs(5)).toBe(5000);
    expect(computeReconnectDelayMs(20)).toBe(5000);
  });
});
