import { describe, expect, it } from 'vitest';
import type { Identity } from '../types/models';
import {
  formatMentionHandle,
  formatVisibleAddress,
  formatVisibleName,
  prettifyComposerChange,
  prettifyComposerText,
  prettifyPlainTextMentions,
  resolveUniqueBareMention,
  stripAddressUuids,
} from './identityPrettifier';

const SAMPLE_UUID = 'af17423b-5499-86f2-b35c-80ee61dd2617';
const FULL_ADDR = `sh1marin~${SAMPLE_UUID}@local`;

describe('identityPrettifier', () => {
  it('formats visible address, mention handle, and name without UUID discriminators', () => {
    expect(formatVisibleAddress(FULL_ADDR)).toBe('sh1marin@local');
    expect(formatVisibleAddress(`@${FULL_ADDR}`)).toBe('sh1marin@local');
    expect(formatVisibleAddress('codex-5.3@laptop')).toBe('codex-5.3@laptop');
    expect(formatVisibleAddress('codex')).toBe('codex');

    expect(formatMentionHandle(FULL_ADDR)).toBe('@sh1marin@local');
    expect(formatVisibleName(FULL_ADDR)).toBe('sh1marin');
  });

  it('prettifies plain-text mentions cleanly while preserving emails, strikethrough, and fenced code', () => {
    const input = [
      `Hi @${FULL_ADDR}, please sync with @codex-5.3@laptop and @alice~12345678.`,
      `Email user@example.com or git@github.com, and check ~~old~~ text.`,
      '```ts',
      `const raw = "@${FULL_ADDR}";`,
      '```',
    ].join('\n');

    const compact = prettifyPlainTextMentions(input, { mode: 'name-only' });
    expect(compact).toContain('Hi @sh1marin, please sync with @codex-5.3 and @alice.');
    expect(compact).toContain('user@example.com');
    expect(compact).toContain('git@github.com');
    expect(compact).toContain('~~old~~');
    expect(compact).toContain(`const raw = "@${FULL_ADDR}";`);
    expect(compact.split('\n')[0]).not.toContain(SAMPLE_UUID);
    expect(prettifyPlainTextMentions('Ask @codex-5.3@laptop.', { mode: 'name-only' })).toBe(
      'Ask @codex-5.3.',
    );

    const shortSite = prettifyPlainTextMentions(input, { mode: 'short-at-site' });
    expect(shortSite).toContain('Hi @sh1marin@local, please sync with @codex-5.3@laptop and @alice.');
    expect(shortSite).toContain('user@example.com');
  });

  it('strips UUIDs from inline strings while preserving composer cursor positions', () => {
    expect(stripAddressUuids(`Owner ${FULL_ADDR} assigned @alice~abcdef12`)).toBe(
      'Owner sh1marin@local assigned @alice',
    );
    expect(prettifyComposerText(`Ping @${FULL_ADDR} now`)).toBe('Ping @sh1marin@local now');

    const raw = `Hello @${FULL_ADDR} please review`;
    const caretAfterRaw = `Hello @${FULL_ADDR}`.length;
    const result = prettifyComposerChange(raw, caretAfterRaw);
    expect(result.value).toBe('Hello @sh1marin@local please review');
    expect(result.cursor).toBe('Hello @sh1marin@local'.length);
  });

  it('resolves unique bare @name mentions and skips ambiguous names', () => {
    const identities: Identity[] = [
      {
        address: FULL_ADDR,
        name: 'sh1marin',
        site: 'local',
        kind: 'human',
        displayName: 'sh1marin',
        role: 'Owner',
        status: 'online',
      },
      {
        address: 'worker~11111111@site-a',
        name: 'worker',
        site: 'site-a',
        kind: 'agent',
        displayName: 'Worker A',
        role: 'Agent',
        status: 'online',
      },
      {
        address: 'worker~22222222@site-b',
        name: 'worker',
        site: 'site-b',
        kind: 'agent',
        displayName: 'Worker B',
        role: 'Agent',
        status: 'online',
      },
    ];

    expect(resolveUniqueBareMention('sh1marin', identities)?.address).toBe(FULL_ADDR);
    expect(resolveUniqueBareMention('SH1MARIN', identities)?.address).toBe(FULL_ADDR);
    expect(resolveUniqueBareMention('worker', identities)).toBeUndefined();
    expect(resolveUniqueBareMention('unknown', identities)).toBeUndefined();
  });
});
