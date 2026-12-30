import '../../lib/carbonSetup';
import { createRef } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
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
  getDraftSecretGrants,
  removeDraftSecretGrant,
  discardDraftSecretLeases,
  beginDraftSecretMint,
  submitDraftSecretLeases,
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
  const lease = (leaseId: string, secretName = 'GITEA_TOKEN') => ({
    leaseId, siteId: 'home', secretId: `id-${secretName}`, secretName, uri: `chobits-secret-ref://${secretName}@home`,
    ttlSpec: '1h', maxUses: 2, expiresAt: '2099-01-01T00:00:00Z',
  });

  const post = (key: string, body: string) => buildCreatePostWirePayloadHelper(
    { body, inReplyTo: 1, attachments: [], skippedTargets: [] }, INITIAL_IDENTITIES, getDraftSecretGrants(key),
  );

  it('uses only attached grants, never names pasted, quoted or left in text after removal', () => {
    clearMintedSecretLeases();
    beginDraftSecretMint('a')([lease('old'), lease('removed', 'OTHER')]);
    beginDraftSecretMint('a')([lease('new')]);
    removeDraftSecretGrant('a', 'removed');
    const body = '> 🔒$OTHER@home\n\nCopy 🔒$OTHER, `🔒$OTHER`';
    expect(post('a', body)).toMatchObject({ body: body + '\n\n🔒$GITEA_TOKEN@home', secretLeaseIds: ['new'] });
    removeDraftSecretGrant('a', 'new');
    expect(post('a', body + ' 🔒$GITEA_TOKEN@home').secretLeaseIds).toBeUndefined();
  });

  it('keeps opening and reply grants independent and allows a post with just a grant', () => {
    clearMintedSecretLeases();
    beginDraftSecretMint('a')([lease('reply')]);
    beginDraftSecretMint(null)([lease('opening')]);
    expect(post('b', '🔒$GITEA_TOKEN@home').secretLeaseIds).toBeUndefined();
    const opening = buildCreateThreadWirePayloadHelper(
      { title: 'Repo setup', prompt: '', projectId: null, summaryAgent: null }, INITIAL_IDENTITIES, getDraftSecretGrants(null),
    );
    expect(opening).toMatchObject({ prompt: '🔒$GITEA_TOKEN@home', secretLeaseIds: ['opening'] });
    submitDraftSecretLeases(null);
    expect(post('a', '')).toMatchObject({ body: '🔒$GITEA_TOKEN@home', secretLeaseIds: ['reply'] });
    submitDraftSecretLeases('a');
    expect(getDraftSecretGrants('a')).toEqual([]);
    expect(getDraftSecretGrants(null)).toEqual([]);
  });

  it('restores the same opening grant for retries and drops stale results after draft changes or logout', () => {
    beginDraftSecretMint(null)([lease('a')]);
    const retry = submitDraftSecretLeases(null);
    retry?.();
    expect(getDraftSecretGrants(null)).toEqual([lease('a')]);
    const old = submitDraftSecretLeases(null);
    beginDraftSecretMint(null)([lease('new')]);
    old?.();
    expect(getDraftSecretGrants(null)).toEqual([lease('new')]);
    const late = submitDraftSecretLeases(null);
    const mint = beginDraftSecretMint('a');
    clearMintedSecretLeases();
    late?.();
    expect(mint([lease('late')])).toBe(false);
    expect(getDraftSecretGrants(null)).toEqual([]);
    expect(getDraftSecretGrants('a')).toEqual([]);
  });

  it('discards only the new thread and ignores late mint results for that draft', () => {
    beginDraftSecretMint('a')([lease('reply')]);
    beginDraftSecretMint(null)([lease('opening')]);
    const mint = beginDraftSecretMint(null);
    discardDraftSecretLeases(null);
    expect(mint([lease('discarded')])).toBe(false);
    expect(getDraftSecretGrants(null)).toEqual([]);
    expect(getDraftSecretGrants('a')).toEqual([lease('reply')]);
    clearMintedSecretLeases();
  });

  it('renders chobits-secret:// capability URIs as Carbon lock pill badges without leaking raw tokens in MarkdownBody and GfmMarkdown', () => {
    const token = 'SecretLeaseToken_0123456789abcdef';
    const md = [
      `Clone with chobits-secret://${token}/GITEA_TOKEN.`,
      'Use 🔒$TOKEN@build.example.',
      '🔒$A@site 🔒$B@build.example',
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
    for (const html of [bodyHtml, wikiHtml]) {
      expect(html).toContain('data-secret-name="TOKEN"');
      expect(html).toContain('$TOKEN@build.example');
      expect(html).toContain('data-secret-name="A"');
      expect(html).toContain('data-secret-name="B"');
      expect(html).not.toContain('mailto:');
    }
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
              executionHolds: INITIAL_EXECUTION_HOLDS,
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
    expect(stage3Html).toMatch(/current and future local agents|现有和新加入的智能体/);
    expect(stage3Html).toContain('value="1mo1w1d1h30m"');
    expect(stage3Html).toContain('value="3"');
    expect(stage3Html).toContain('🔒$GITEA_TOKEN');
    expect(stage3Html).toContain('🔒$NPM_TOKEN');
  });

  it('supports secret CRUD, compound TTL lease minting, and lease revocation in DemoVirtualServer', async () => {
    const server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    const createdRes = await server.handleRequest('POST', '/api/v1/me/secrets', {
      name: 'GITEA_TOKEN',
      description: 'Demo token',
      value: 'gitea_demo_secret',
    });
    expect(createdRes.status).toBe(201);
    const created = createdRes.body as UserSecret;
    expect(created.name).toBe('GITEA_TOKEN');

    const leaseRes = await server.handleRequest('POST', '/api/v1/me/secrets/leases', {
      scope: 'thread', scopeVersion: 1,
      secretIds: [created.id],
      ttl: '1mo1w1d1h30m',
      maxUses: 2,
    });
    expect(leaseRes.status).toBe(201);
    const leases = leaseRes.body as Array<{ leaseId: string; uri: string; siteId: string }>;
    expect(leases).toHaveLength(1);
    expect(leases[0]!.uri).toBe(`chobits-secret-ref://GITEA_TOKEN@${leases[0]!.siteId}`);
    expect(leases[0]!.siteId).toBeTruthy();
    const detail = () => server.handleRequest('GET', `/api/v1/me/secrets/${created.id}/accesses`);
    expect((await detail()).body).toMatchObject({ leases: [{ status: 'pending' }] });
    const thread = await server.handleRequest('POST', '/api/v1/threads', {
      title: 'No mentions', prompt: `Use 🔒$GITEA_TOKEN@${leases[0]!.siteId}`, secretLeaseIds: [leases[0]!.leaseId],
    });
    const list = () => server.handleRequest('GET', `/api/v1/threads/${(thread.body as { thread: { id: string } }).thread.id}/secret-grants`);
    expect((await list()).body).toMatchObject([{ leaseId: leases[0]!.leaseId, postSeq: 1, secretName: 'GITEA_TOKEN', usedCount: 0 }]);
    expect((await detail()).body).toMatchObject({ leases: [{ status: 'active' }] });

    const revokeRes = await server.handleRequest(
      'POST',
      `/api/v1/me/secret-leases/${leases[0]!.leaseId}/revoke`,
      {},
    );
    expect(revokeRes.status).toBe(200);
    expect((revokeRes.body as { status: string }).status).toBe('revoked');
    expect((await list()).body).toEqual([]);
    expect((await detail()).body).toMatchObject({ leases: [{ status: 'revoked' }] });
  });
});
