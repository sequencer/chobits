import { describe, expect, it } from 'vitest';
import type { Identity } from '../types/models';
import {
  canonicalizeMentionsForWire,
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
const FULL_ADDR = `sh1marin@local~${SAMPLE_UUID}`;
const LEGACY_V1_ADDR = `sh1marin~${SAMPLE_UUID}@local`;
const DELETED_ADDR = `deleted@local~${SAMPLE_UUID}`;

describe('identityPrettifier', () => {
  it('formats visible address, mention handle, and name without UUID discriminators', () => {
    expect(formatVisibleAddress(FULL_ADDR)).toBe('sh1marin@local');
    expect(formatVisibleAddress(`@${FULL_ADDR}`)).toBe('sh1marin@local');
    expect(formatVisibleAddress(LEGACY_V1_ADDR)).toBe('sh1marin@local');
    expect(formatVisibleAddress('codex-5.3@laptop')).toBe('codex-5.3@laptop');
    expect(formatVisibleAddress('codex')).toBe('codex');

    expect(formatMentionHandle(FULL_ADDR)).toBe('@sh1marin@local');
    expect(formatVisibleName(FULL_ADDR)).toBe('sh1marin');

    expect(formatVisibleAddress(DELETED_ADDR)).toBe('Deleted Account');
    expect(formatVisibleName(DELETED_ADDR)).toBe('Deleted Account');
    expect(formatMentionHandle(DELETED_ADDR)).toBe('Deleted Account');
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
        address: 'worker@site-a~11111111',
        name: 'worker',
        site: 'site-a',
        kind: 'agent',
        displayName: 'Worker A',
        role: 'Agent',
        status: 'online',
      },
      {
        address: 'worker@site-b~22222222',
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
    expect(prettifyPlainTextMentions(`Ping @${DELETED_ADDR}`, { mode: 'name-only' })).toBe(
      'Ping Deleted Account',
    );
  });

  it('canonicalizes @name@site mentions for wire while skipping code, emails, archived, and already-canonical tokens', () => {
    const agyUuid = '11111111-1111-4111-8111-111111111111';
    const relayUuid = '22222222-2222-4222-8222-222222222222';
    const archivedUuid = '33333333-3333-4333-8333-333333333333';
    const statusArchivedUuid = '44444444-4444-4444-8444-444444444444';
    const dupUuidA = '55555555-5555-4555-8555-555555555555';
    const dupUuidB = '66666666-6666-4666-8666-666666666666';

    const identities: Identity[] = [
      {
        address: `agy-delta-302@local~${agyUuid}`,
        name: 'agy-delta-302',
        site: 'local',
        kind: 'agent',
        displayName: 'Agy Delta',
        role: 'Agent',
        status: 'online',
        archived: false,
      },
      {
        address: `Relay-Bot@eu-gpu~${relayUuid}`,
        name: 'Relay-Bot',
        site: 'eu-gpu',
        kind: 'agent',
        displayName: 'Relay Bot',
        role: 'Agent',
        status: 'idle',
      },
      {
        address: `old-agent@local~${archivedUuid}`,
        name: 'old-agent',
        site: 'local',
        kind: 'agent',
        displayName: 'Old Agent',
        role: 'Agent',
        status: 'online',
        archived: true,
      },
      {
        address: `retired-agent@local~${statusArchivedUuid}`,
        name: 'retired-agent',
        site: 'local',
        kind: 'agent',
        displayName: 'Retired Agent',
        role: 'Agent',
        status: 'archived',
      },
      // One archived + one active with same (name, site): active one is still unique
      {
        address: `reused@local~${archivedUuid}`,
        name: 'reused',
        site: 'local',
        kind: 'agent',
        displayName: 'Reused Old',
        role: 'Agent',
        status: 'archived',
        archived: true,
      },
      {
        address: `reused@local~${agyUuid}`,
        name: 'reused',
        site: 'local',
        kind: 'agent',
        displayName: 'Reused Active',
        role: 'Agent',
        status: 'online',
        archived: false,
      },
      // Ambiguous active (name, site) pair: must stay unexpanded
      {
        address: `twin@local~${dupUuidA}`,
        name: 'twin',
        site: 'local',
        kind: 'agent',
        displayName: 'Twin A',
        role: 'Agent',
        status: 'online',
      },
      {
        address: `Twin@LOCAL~${dupUuidB}`,
        name: 'Twin',
        site: 'LOCAL',
        kind: 'agent',
        displayName: 'Twin B',
        role: 'Agent',
        status: 'online',
      },
    ];

    const input = [
      'Ping @agy-delta-302@local, (@relay-bot@EU-GPU.), and @REUSED@Local.',
      `Already canonical @agy-delta-302@local~${agyUuid} and @agy-delta-302@local~${relayUuid} stay untouched.`,
      'Emails user@example.com, agy-delta-302@local, and foo@agy-delta-302@local stay untouched.',
      'Archived @old-agent@local and @retired-agent@local and ambiguous @twin@local stay untouched.',
      'Inline `@agy-delta-302@local` and ``@relay-bot@eu-gpu`` stay untouched.',
      '```ts',
      'const m1 = "@agy-delta-302@local";',
      '```',
      '~~~markdown',
      'Ping @relay-bot@eu-gpu inside tilde fence',
      '~~~',
      'Trailing @agy-delta-302@local!',
    ].join('\n');

    const expected = [
      `Ping @agy-delta-302@local~${agyUuid}, (@Relay-Bot@eu-gpu~${relayUuid}.), and @reused@local~${agyUuid}.`,
      `Already canonical @agy-delta-302@local~${agyUuid} and @agy-delta-302@local~${relayUuid} stay untouched.`,
      'Emails user@example.com, agy-delta-302@local, and foo@agy-delta-302@local stay untouched.',
      'Archived @old-agent@local and @retired-agent@local and ambiguous @twin@local stay untouched.',
      'Inline `@agy-delta-302@local` and ``@relay-bot@eu-gpu`` stay untouched.',
      '```ts',
      'const m1 = "@agy-delta-302@local";',
      '```',
      '~~~markdown',
      'Ping @relay-bot@eu-gpu inside tilde fence',
      '~~~',
      `Trailing @agy-delta-302@local~${agyUuid}!`,
    ].join('\n');

    expect(canonicalizeMentionsForWire(input, identities)).toBe(expected);
  });
});
