import '../../lib/carbonSetup';
import { createRef } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_MAIL_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
  INITIAL_WORKER_RESOURCES,
} from '../../__tests__/fixtures';
import { StudioContext, useStudio } from '../../api/studioContext';
import {
  StudioProvider,
  buildCreatePostWirePayloadHelper,
  buildCreateThreadWirePayloadHelper,
} from '../../api/studioStore';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { SlashCommandMenu } from '../../components/SlashCommandWizard';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { DemoVirtualServer } from '../../demo/virtualServer';
import { I18nProvider } from '../../i18n';
import { MarkdownBody } from '../../lib/markdownRenderer';
import {
  clearMintedSecretLeases,
  createSecretLeaseRegistry,
  expandSecretMagicTokensForWire,
  recordMintedSecretLeases,
} from '../../lib/secretLeaseTokens';
import { buildStudioUrl, parseStudioLocation } from '../../lib/studioRouter';
import type { SettingsSection, UserSecret } from '../../types/models';
import { UserSettingsPage } from './UserSettingsPage';

function SettingsSectionHarness({ section }: { section: SettingsSection }) {
  const ctx = useStudio();
  return (
    <StudioContext.Provider
      value={{
        ...ctx,
        centerView: 'settings',
        settingsSection: section,
      }}
    >
      <UserSettingsPage />
    </StudioContext.Provider>
  );
}

describe('Native User Secrets, 2x Grid Settings, Slash Lease Expansion & Lock Pill Badge', () => {
  it('expands 🔒$SECRET_NAME outside Markdown code blocks and preserves FIFO order for repeated leases', () => {
    const reg = createSecretLeaseRegistry();
    reg.record([
      {
        leaseId: 'l-1',
        secretId: 's-1',
        secretName: 'GITEA_TOKEN',
        uri: 'chobits-secret://aaaaaaaaaaaaaaaa1111/GITEA_TOKEN',
        ttlSpec: '1h',
        maxUses: 1,
        expiresAt: '2026-12-25T00:00:00Z',
      },
      {
        leaseId: 'l-2',
        secretId: 's-2',
        secretName: 'NPM_TOKEN',
        uri: 'chobits-secret://bbbbbbbbbbbbbbbb2222/NPM_TOKEN',
        ttlSpec: '1h',
        maxUses: 3,
        expiresAt: '2026-12-25T00:00:00Z',
      },
      {
        leaseId: 'l-3',
        secretId: 's-1',
        secretName: 'GITEA_TOKEN',
        uri: 'chobits-secret://cccccccccccccccc3333/GITEA_TOKEN',
        ttlSpec: '15m',
        maxUses: 1,
        expiresAt: '2026-12-25T00:15:00Z',
      },
    ]);

    const input = [
      'First clone with 🔒$GITEA_TOKEN and publish with 🔒$NPM_TOKEN.',
      'Do not touch `🔒$GITEA_TOKEN` in inline code or:',
      '```bash',
      'echo 🔒$GITEA_TOKEN',
      '```',
      'Second lease of same secret: 🔒$GITEA_TOKEN!',
    ].join('\n');

    const expanded = expandSecretMagicTokensForWire(input, reg);
    expect(expanded).toBe(
      [
        'First clone with chobits-secret://aaaaaaaaaaaaaaaa1111/GITEA_TOKEN and publish with chobits-secret://bbbbbbbbbbbbbbbb2222/NPM_TOKEN.',
        'Do not touch `🔒$GITEA_TOKEN` in inline code or:',
        '```bash',
        'echo 🔒$GITEA_TOKEN',
        '```',
        'Second lease of same secret: chobits-secret://cccccccccccccccc3333/GITEA_TOKEN!',
      ].join('\n'),
    );
  });

  it('wires secret placeholder expansion into buildCreateThreadWirePayloadHelper and buildCreatePostWirePayloadHelper', () => {
    clearMintedSecretLeases();
    recordMintedSecretLeases([
      {
        leaseId: 'l-wire-1',
        secretId: 's-wire-1',
        secretName: 'GH_PAT',
        uri: 'chobits-secret://wireToken1234567890abcd/GH_PAT',
        ttlSpec: '1d',
        maxUses: 2,
        expiresAt: '2026-12-25T00:00:00Z',
      },
    ]);

    const threadPayload = buildCreateThreadWirePayloadHelper(
      {
        title: 'Repo setup',
        prompt: 'Use 🔒$GH_PAT to clone.',
        projectId: null,
        summaryAgent: null,
      },
      INITIAL_IDENTITIES,
    );
    expect(threadPayload.prompt).toBe(
      'Use chobits-secret://wireToken1234567890abcd/GH_PAT to clone.',
    );

    const postPayload = buildCreatePostWirePayloadHelper(
      {
        body: 'Retry with 🔒$GH_PAT',
        inReplyTo: 1,
        attachments: [],
        skippedTargets: [],
      },
      INITIAL_IDENTITIES,
    );
    expect(postPayload.body).toBe(
      'Retry with chobits-secret://wireToken1234567890abcd/GH_PAT',
    );
    clearMintedSecretLeases();
  });

  it('renders chobits-secret:// capability URIs as Carbon lock pill badges without leaking raw tokens in MarkdownBody and GfmMarkdown', () => {
    const token = 'SecretLeaseToken_0123456789abcdef';
    const md = [
      `Clone with chobits-secret://${token}/GITEA_TOKEN.`,
      `Keep inline \`chobits-secret://${token}/RAW_CODE\` untouched.`,
    ].join('\n\n');

    const bodyHtml = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
          <MarkdownBody text={md} />
        </StudioProvider>
      </I18nProvider>,
    );
    expect(bodyHtml).toContain('cb-secret-lease-pill');
    expect(bodyHtml).toContain('data-secret-name="GITEA_TOKEN"');
    expect(bodyHtml).toContain('$GITEA_TOKEN');
    expect(bodyHtml).not.toContain(`href="chobits-secret://${token}/GITEA_TOKEN"`);
    expect(bodyHtml).toContain(`chobits-secret://${token}/RAW_CODE`);

    const wikiHtml = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
          <GfmMarkdown text={md} />
        </StudioProvider>
      </I18nProvider>,
    );
    expect(wikiHtml).toContain('cb-secret-lease-pill');
    expect(wikiHtml).toContain('$GITEA_TOKEN');
    expect(wikiHtml).not.toContain(`href="chobits-secret://${token}/GITEA_TOKEN"`);
  });

  it('round-trips /settings/secrets route and renders UserSettingsPage Secrets tab on IBM 2x Grid', () => {
    const parsed = parseStudioLocation({
      pathname: '/settings/secrets',
      search: '',
      hash: '',
    });
    expect(parsed.centerView).toBe('settings');
    expect(parsed.settingsSection).toBe('secrets');

    const url = buildStudioUrl({
      centerView: 'settings',
      settingsSection: 'secrets',
      threadId: null,
      projectId: null,
      wikiSlug: null,
      rightPanelOpen: true,
      rightPanelMode: 'info',
      fileBrowserOpen: false,
    });
    expect(url).toBe('/settings/secrets');

    const sampleSecrets: UserSecret[] = [
      {
        id: 'sec-1',
        ownerAddress: 'alice@laptop',
        name: 'GITEA_TOKEN',
        description: 'Internal Gitea token',
        needsUpdate: false,
        activeLeaseCount: 1,
        totalLeaseCount: 2,
        totalAccessCount: 3,
        lastAccessedAt: '2026-12-24T12:00:00Z',
        createdAt: '2026-12-20T00:00:00Z',
        updatedAt: '2026-12-24T12:00:00Z',
      },
    ];

    const html = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              sites: INITIAL_SITES,
              identities: INITIAL_IDENTITIES,
              workerResources: INITIAL_WORKER_RESOURCES,
              projects: INITIAL_PROJECTS,
              threads: INITIAL_THREADS,
              mailHolds: INITIAL_MAIL_HOLDS,
              secrets: sampleSecrets,
            }}
          >
            <SettingsSectionHarness section="secrets" />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(html).toContain('user-settings-page');
    expect(html).toContain('cb-settings-tab-panel');
    expect(html).toContain('cb-grid-default');
    expect(html).not.toContain('cb-grid-narrow');
    expect(html).toContain('$GITEA_TOKEN');
    expect(html).toContain('Internal Gitea token');
  });

  it('renders all 3 stages of SlashCommandMenu (command -> multi-select secrets -> TTL & count lease form)', () => {
    const secA: UserSecret = {
      id: 'sec-a',
      ownerAddress: 'alice@laptop',
      name: 'GITEA_TOKEN',
      description: 'Gitea clone PAT',
      needsUpdate: false,
      activeLeaseCount: 0,
      totalLeaseCount: 0,
      totalAccessCount: 0,
      createdAt: '2026-12-24T00:00:00Z',
      updatedAt: '2026-12-24T00:00:00Z',
    };
    const secB: UserSecret = {
      id: 'sec-b',
      ownerAddress: 'alice@laptop',
      name: 'NPM_TOKEN',
      description: 'NPM publish token',
      needsUpdate: false,
      activeLeaseCount: 0,
      totalLeaseCount: 0,
      totalAccessCount: 0,
      createdAt: '2026-12-24T00:00:00Z',
      updatedAt: '2026-12-24T00:00:00Z',
    };

    const noop = () => {};
    const inputRef = createRef<HTMLInputElement>();

    const stage1Html = renderToStaticMarkup(
      <I18nProvider>
        <SlashCommandMenu
          wizardState={{
            anchorStart: 0,
            anchorEnd: 1,
            coords: { top: 48, left: 24 },
            stage: 'command',
            fuzzyQuery: '',
            activeKey: 'cmd:insert-secret',
            selectedSecretIds: [],
            ttl: '1h',
            maxUses: '1',
            transitionPhase: 'idle',
            error: null,
          }}
          placement="below-caret"
          mintingLease={false}
          items={[{ key: 'cmd:insert-secret', kind: 'insert-secret' }]}
          resolvedActiveKey="cmd:insert-secret"
          selectedSecrets={[]}
          fuzzyInputRef={inputRef}
          ttlInputRef={inputRef}
          onFuzzyChange={noop}
          onFuzzyKeyDown={noop}
          onHoverItem={noop}
          onClickItem={noop}
          onAdvanceToLease={noop}
          onStepBack={noop}
          onChangeTtl={noop}
          onChangeMaxUses={noop}
          onLeaseKeyDown={noop}
          onConfirmLease={noop}
          testIdPrefix="test-slash"
        />
      </I18nProvider>,
    );
    expect(stage1Html).toContain('test-slash-opt-insert-secret');

    const stage2Html = renderToStaticMarkup(
      <I18nProvider>
        <SlashCommandMenu
          wizardState={{
            anchorStart: 0,
            anchorEnd: 1,
            coords: { top: 48, left: 24 },
            stage: 'secrets',
            fuzzyQuery: '',
            activeKey: 'secret:sec-a',
            selectedSecretIds: ['sec-a', 'sec-b'],
            ttl: '1h',
            maxUses: '1',
            transitionPhase: 'idle',
            error: null,
          }}
          placement="below-caret"
          mintingLease={false}
          items={[
            { key: 'secret:sec-a', kind: 'secret', secret: secA },
            { key: 'secret:sec-b', kind: 'secret', secret: secB },
          ]}
          resolvedActiveKey="secret:sec-a"
          selectedSecrets={[secA, secB]}
          fuzzyInputRef={inputRef}
          ttlInputRef={inputRef}
          onFuzzyChange={noop}
          onFuzzyKeyDown={noop}
          onHoverItem={noop}
          onClickItem={noop}
          onAdvanceToLease={noop}
          onStepBack={noop}
          onChangeTtl={noop}
          onChangeMaxUses={noop}
          onLeaseKeyDown={noop}
          onConfirmLease={noop}
          testIdPrefix="test-slash"
        />
      </I18nProvider>,
    );
    expect(stage2Html).toContain('test-slash-secret-GITEA_TOKEN');
    expect(stage2Html).toContain('test-slash-secret-NPM_TOKEN');
    expect(stage2Html).toContain('cb-slash-check-box is-checked');

    const stage3Html = renderToStaticMarkup(
      <I18nProvider>
        <SlashCommandMenu
          wizardState={{
            anchorStart: 0,
            anchorEnd: 1,
            coords: { top: 48, left: 24 },
            stage: 'lease',
            fuzzyQuery: '',
            activeKey: '',
            selectedSecretIds: ['sec-a', 'sec-b'],
            ttl: '1mo1w1d1h30m',
            maxUses: '3',
            transitionPhase: 'idle',
            error: null,
          }}
          placement="above-container"
          mintingLease={false}
          items={[]}
          resolvedActiveKey=""
          selectedSecrets={[secA, secB]}
          fuzzyInputRef={inputRef}
          ttlInputRef={inputRef}
          onFuzzyChange={noop}
          onFuzzyKeyDown={noop}
          onHoverItem={noop}
          onClickItem={noop}
          onAdvanceToLease={noop}
          onStepBack={noop}
          onChangeTtl={noop}
          onChangeMaxUses={noop}
          onLeaseKeyDown={noop}
          onConfirmLease={noop}
          testIdPrefix="test-slash"
        />
      </I18nProvider>,
    );
    expect(stage3Html).toContain('test-slash-lease-form');
    expect(stage3Html).toContain('value="1mo1w1d1h30m"');
    expect(stage3Html).toContain('value="3"');
    expect(stage3Html).toContain('🔒$GITEA_TOKEN');
    expect(stage3Html).toContain('🔒$NPM_TOKEN');
  });

  it('supports secret CRUD, compound TTL lease minting, and lease revocation in DemoVirtualServer', async () => {
    const server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    const createdRes = await server.handleRequest('POST', '/fed/v1/me/secrets', {
      name: 'GITEA_TOKEN',
      description: 'Demo token',
      value: 'gitea_demo_secret',
    });
    expect(createdRes.status).toBe(201);
    const created = createdRes.body as UserSecret;
    expect(created.name).toBe('GITEA_TOKEN');

    const leaseRes = await server.handleRequest('POST', '/fed/v1/me/secrets/leases', {
      secretIds: [created.id],
      ttl: '1mo1w1d1h30m',
      maxUses: 2,
    });
    expect(leaseRes.status).toBe(201);
    const leases = (leaseRes.body as { leases: Array<{ leaseId: string; uri: string }> }).leases;
    expect(leases).toHaveLength(1);
    expect(leases[0]!.uri).toMatch(/^chobits-secret:\/\/[0-9a-f]+\/GITEA_TOKEN$/);

    const revokeRes = await server.handleRequest(
      'POST',
      `/fed/v1/me/secret-leases/${leases[0]!.leaseId}/revoke`,
      {},
    );
    expect(revokeRes.status).toBe(200);
    expect((revokeRes.body as { status: string }).status).toBe('revoked');
  });
});
