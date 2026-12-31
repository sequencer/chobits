// @vitest-environment happy-dom
import { act, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { isAgentReadyToMention } from '../api/wakePlan';
import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import {
  SpawnAgentFields,
  getMatchingWorkerAccountSlots,
  isSlotSelectableForSpawn,
} from '../features/modals/SpawnAgentModal';
import type {
  Identity,
  SiteInfo,
  StudioTeam,
  WorkerAccountSlot,
  WorkerLoginSession,
  WorkerResource,
} from '../types/models';
import { TeamsSection } from './TeamsSection';
import {
  WebCliLoginModal,
  formatHarnessDisplayName,
  harnessSupportsApiKey,
  sanitizeExternalAuthUrl,
  validateOAuthCodeOrCallbackInput,
} from './WebCliLoginModal';
import { WorkerAccountsSection } from './WorkerAccountsSection';

const TEST_SITES: SiteInfo[] = [
  {
    id: 'site-a',
    label: 'Site A',
    trustDomain: 'spiffe://site-a.local',
    subnet: '10.0.1.0/24',
    transport: 'mTLS',
    status: 'online',
  },
  {
    id: 'site-b',
    label: 'Site B',
    trustDomain: 'spiffe://site-b.local',
    subnet: '10.0.2.0/24',
    transport: 'mTLS',
    status: 'online',
  },
];

const TEST_IDENTITIES: Identity[] = [
  {
    address: 'alice@site-a~11111111-2222-4333-8444-555555555555',
    name: 'alice',
    site: 'site-a',
    kind: 'human',
    displayName: 'Alice',
    role: 'Engineer',
    status: 'online',
  },
  {
    address: 'carol@site-a~33333333-2222-4333-8444-555555555555',
    name: 'carol',
    site: 'site-a',
    kind: 'human',
    displayName: 'Carol',
    role: 'Engineer',
    status: 'online',
  },
  {
    address: 'bob@site-b~22222222-3333-4444-8555-666666666666',
    name: 'bob',
    site: 'site-b',
    kind: 'human',
    displayName: 'Bob',
    role: 'Partner Lead',
    status: 'online',
  },
];

const TEST_WORKERS: WorkerResource[] = [
  {
    id: 'w-codex',
    address: 'codex@site-a',
    name: 'Codex Local',
    site: 'site-a',
    harness: 'codex',
    defaultModel: 'gpt-5.3-codex',
    status: 'online',
    description: 'Local Codex worker',
    owners: ['alice@site-a~11111111-2222-4333-8444-555555555555'],
    sharable: true,
  },
  {
    id: 'w-agy-b',
    address: 'agy@site-b',
    name: 'AGY Remote',
    site: 'site-b',
    harness: 'agy',
    defaultModel: 'gemini-pro',
    status: 'online',
    description: 'Remote AGY worker',
    owners: ['bob@site-b~22222222-3333-4444-8555-666666666666'],
    sharable: true,
  },
];

const TEST_TEAMS: StudioTeam[] = [
  {
    id: 'team-rtl',
    siteId: 'site-a',
    name: 'rtl-core',
    description: 'Core RTL verification team',
    creatorAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
    members: [
      {
        address: 'alice@site-a~11111111-2222-4333-8444-555555555555',
        role: 'admin',
        addedAt: '2026-12-23T00:00:00Z',
      },
    ],
    canManage: true,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T00:00:00Z',
  },
  {
    id: 'team-ro',
    siteId: 'site-a',
    name: 'readonly-team',
    description: 'Managed by someone else',
    creatorAddress: 'carol@site-a~33333333-2222-4333-8444-555555555555',
    members: [
      {
        address: 'carol@site-a~33333333-2222-4333-8444-555555555555',
        role: 'admin',
        addedAt: '2026-12-23T00:00:00Z',
      },
    ],
    canManage: false,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T00:00:00Z',
  },
];

const TEST_SLOTS: WorkerAccountSlot[] = [
  {
    id: 'slot-owned-team',
    resourceAddress: 'slot-slot-owned-team@site-a',
    originSite: 'site-a',
    workerAddress: 'codex@site-a',
    harness: 'codex',
    ownerAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
    custodianAddress: null,
    label: 'alice-pro',
    health: 'ready',
    remainingPct: 84,
    resetAt: null,
    quotaHint: '5h: 84% · 7d: 92%',
    localPolicy: 'allow_team',
    teamIds: ['team-rtl'],
    externalPolicy: 'share_control',
    delegations: [
      {
        peerSiteId: 'site-b',
        custodianAddress: 'bob@site-b~22222222-3333-4444-8555-666666666666',
      },
    ],
    activeTurnCount: 1,
    boundAgentCount: 3,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: true,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T01:00:00Z',
  },
  {
    id: 'slot-owner-only',
    resourceAddress: 'slot-slot-owner-only@site-a',
    originSite: 'site-a',
    workerAddress: 'codex@site-a',
    harness: 'codex',
    ownerAddress: 'carol@site-a~33333333-2222-4333-8444-555555555555',
    custodianAddress: null,
    label: 'carol-private',
    health: 'ready',
    remainingPct: 95,
    resetAt: null,
    quotaHint: null,
    localPolicy: 'owner_only',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 1,
    viewerAccess: 'denied',
    canManagePolicy: false,
    canLogout: false,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T01:00:00Z',
  },
  {
    id: 'slot-borrowable',
    resourceAddress: 'slot-slot-borrowable@site-a',
    originSite: 'site-a',
    workerAddress: 'codex@site-a',
    harness: 'codex',
    ownerAddress: 'carol@site-a~33333333-2222-4333-8444-555555555555',
    custodianAddress: null,
    label: 'carol-shared',
    health: 'ready',
    remainingPct: 62,
    resetAt: null,
    quotaHint: null,
    localPolicy: 'allow_borrow',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 0,
    viewerAccess: 'borrowable',
    canManagePolicy: false,
    canLogout: false,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T01:00:00Z',
  },
  {
    id: 'slot-exhausted',
    resourceAddress: 'slot-slot-exhausted@site-a',
    originSite: 'site-a',
    workerAddress: 'codex@site-a',
    harness: 'codex',
    ownerAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
    custodianAddress: null,
    label: 'alice-backup',
    health: 'exhausted',
    remainingPct: 0,
    resetAt: '2026-12-23T20:00:00Z',
    quotaHint: '0% left',
    localPolicy: 'allow_global',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 2,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: true,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T01:00:00Z',
  },
  {
    id: 'slot-delegated',
    resourceAddress: 'slot-slot-delegated@site-b',
    originSite: 'site-b',
    workerAddress: 'agy@site-b',
    harness: 'agy',
    ownerAddress: 'bob@site-b~22222222-3333-4444-8555-666666666666',
    custodianAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
    label: 'bob-delegated-agy',
    health: 'ready',
    remainingPct: 77,
    resetAt: null,
    quotaHint: null,
    localPolicy: 'allow_borrow',
    teamIds: [],
    externalPolicy: 'local_only',
    delegations: [],
    activeTurnCount: 0,
    boundAgentCount: 0,
    viewerAccess: 'allow',
    canManagePolicy: true,
    canLogout: false,
    createdAt: '2026-12-23T00:00:00Z',
    updatedAt: '2026-12-23T01:00:00Z',
  },
];

const BASE_BOOTSTRAP = {
  viewer: 'alice@site-a~11111111-2222-4333-8444-555555555555',
  peeringEnabled: true,
  sites: TEST_SITES,
  identities: TEST_IDENTITIES,
  workerResources: TEST_WORKERS,
  workerAccounts: TEST_SLOTS,
  teams: TEST_TEAMS,
  projects: [],
  threads: [],
};

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

async function mount(content: ReactNode) {
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });
  await act(async () => root.render(content));
  return container;
}

async function openDropdown(content: ReactNode, testId: string) {
  const container = await mount(content);
  const trigger = container.querySelector<HTMLButtonElement>(`[data-testid="${testId}"] [role="combobox"]`)!;
  await act(async () => trigger.click());
  const options = Array.from(container.querySelectorAll<HTMLElement>('[role="option"]'));
  return { container, trigger, options };
}

describe('WorkerAccountsSection & TeamsSection', () => {
  it('requires re-login after authentication fails even with an old balance', () => {
    const slot = { ...TEST_SLOTS[0]!, health: 'auth_expired' as const, remainingPct: 95 };
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ ...BASE_BOOTSTRAP, workerAccounts: [slot] }}>
          <WorkerAccountsSection query="" onOpenLogin={vi.fn()} />
        </StudioProvider>
      </I18nProvider>,
    );
    expect(html).toContain('认证失败，已停止分配任务');
    expect(html).not.toContain('95%');
    expect(html).not.toContain('recheck-slot-btn-');
    expect(isSlotSelectableForSpawn(slot)).toBe(false);
  });

  it('shows each agy model group with its own meter and optional reset', () => {
    const slot = {
      ...TEST_SLOTS[0]!, harness: 'agy', remainingPct: 90,
      quotaHint: 'diagnostic only',
      quotaGroups: [
        { name: 'Gemini', window: 'weekly (rolling)', remainingPct: 0, resetAt: '2027-01-10T12:15:00Z' },
        { name: 'Claude and GPT', window: '5h', remainingPct: 90 },
      ],
    };
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ ...BASE_BOOTSTRAP, workerAccounts: [slot] }}>
          <WorkerAccountsSection query="" onOpenLogin={vi.fn()} />
        </StudioProvider>
      </I18nProvider>,
    );
    expect(html.match(/cb-wa-quota-pct/g)).toHaveLength(2);
    expect(html).toMatch(/Gemini \(weekly \(rolling\)\).*?剩余 0%.*?2027-01-.*?Claude and GPT \(5h\).*?剩余 90%/);
    expect(html).not.toContain('diagnostic only');
  });

  it('renders account slots with remainingPct meters, owner/custodian badges, 4-tier policy selector, and strict borrow button visibility', async () => {
    const { container, options } = await openDropdown(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <WorkerAccountsSection query="" onOpenLogin={vi.fn()} />
        </StudioProvider>
      </I18nProvider>,
      'slot-local-policy-slot-owned-team',
    );
    const html = container.innerHTML;

    // Login account bar for local workers
    expect(html).toContain('data-testid="login-account-btn"');
    expect(html).toContain('Codex Local (codex@site-a)');

    // Owned slot: remainingPct, CarbonQuotaMeter, IconIndicator, 4-tier policy selector, team checkbox, federation policy & delegation
    expect(html).toContain('data-testid="worker-account-card-slot-owned-team"');
    expect(html).toContain('cb-chart-placeholder');
    expect(html).toContain('cds--icon-indicator');
    expect(html).toContain('84%');
    expect(html).toContain('5h: 84% · 7d: 92%');
    expect(html).toContain('data-testid="slot-local-policy-slot-owned-team"');
    expect(options.map((item) => item.textContent)).toEqual(['仅限本人', '允许借用审批', '允许团队共享', '允许全站共享']);
    expect(html).toContain('rtl-core');
    expect(html).toContain('data-testid="slot-external-policy-slot-owned-team"');
    expect(html).toContain('site-b');

    // Non-owner owner_only slot must NOT show Request Borrow button (zero gate spam)
    expect(html).toContain('data-testid="worker-account-card-slot-owner-only"');
    expect(html).not.toContain('data-testid="request-borrow-btn-slot-owner-only"');

    // Non-owner allow_borrow slot MUST show Request Borrow button
    expect(html).toContain('data-testid="request-borrow-btn-slot-borrowable"');

    // Delegated remote slot renders custodian badge and does NOT expose home-site federation external policy
    expect(html).toContain('data-testid="worker-account-card-slot-delegated"');
    expect(html).toContain('bob-delegated-agy');
    expect(html).not.toContain('data-testid="slot-external-policy-slot-delegated"');
  });

  it('renders TeamsSection with creation form and conditional member/delete management', () => {
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <TeamsSection query="" />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('data-testid="teams-section"');
    expect(html).toContain('data-testid="create-team-btn"');
    expect(html).toContain('data-testid="team-card-team-rtl"');
    expect(html).toContain('rtl-core');
    expect(html).toContain('Core RTL verification team');
    // Manageable team includes same-site candidate Carol in dropdown
    expect(html).toContain('Carol (@carol@site-a)');
    // Read-only team renders card without delete controls
    const roIdx = html.indexOf('data-testid="team-card-team-ro"');
    expect(roIdx).toBeGreaterThan(-1);
    const roSlice = html.slice(roIdx);
    expect(roSlice).toContain('readonly-team');
    expect(roSlice).not.toContain('删除团队');
  });
});

describe('WebCliLoginModal (IBM Security Connect 3-step guided connection)', () => {
  it('validates OAuth codes and localhost callbacks strictly while rejecting command or URL injection', () => {
    expect(validateOAuthCodeOrCallbackInput('4/0AQSTgQG-valid_oauth_code')).toEqual({
      ok: true,
      value: '4/0AQSTgQG-valid_oauth_code',
    });
    expect(
      validateOAuthCodeOrCallbackInput('http://localhost:1455/auth/callback?code=abc123&state=xyz'),
    ).toEqual({
      ok: true,
      value: 'http://localhost:1455/auth/callback?code=abc123&state=xyz',
    });
    expect(validateOAuthCodeOrCallbackInput('claudeCodePart123#claudeStatePart456')).toEqual({
      ok: true,
      value: 'claudeCodePart123#claudeStatePart456',
    });
    expect(validateOAuthCodeOrCallbackInput('   ')).toEqual({ ok: false, reason: 'empty' });
    expect(validateOAuthCodeOrCallbackInput('code\nrm -rf /')).toEqual({
      ok: false,
      reason: 'whitespace_or_control',
    });
    expect(validateOAuthCodeOrCallbackInput('code with spaces')).toEqual({
      ok: false,
      reason: 'whitespace_or_control',
    });
    expect(
      validateOAuthCodeOrCallbackInput('https://evil.example/auth/callback?code=abc'),
    ).toEqual({
      ok: false,
      reason: 'invalid_callback_url',
    });
  });

  it('sanitizes external authorization URLs and harness capability helpers', () => {
    expect(sanitizeExternalAuthUrl('https://auth.openai.com/codex/device')).toBe(
      'https://auth.openai.com/codex/device',
    );
    expect(sanitizeExternalAuthUrl('javascript:alert(1)')).toBeNull();
    expect(sanitizeExternalAuthUrl('http://evil.example/device')).toBeNull();
    expect(formatHarnessDisplayName('codex')).toBe('Codex');
    expect(formatHarnessDisplayName('agy')).toBe('Antigravity');
    expect(formatHarnessDisplayName('omp')).toBe('Oh My Pi');
    expect(formatHarnessDisplayName('claude')).toBe('Claude Code');
    expect(harnessSupportsApiKey('codex')).toBe(true);
    expect(harnessSupportsApiKey('omp')).toBe(true);
    expect(harnessSupportsApiKey('claude')).toBe(true);
    expect(harnessSupportsApiKey('agy')).toBe(false);
  });

  it('renders Step 1 IBM Security Connect split sidebar, vertical ProgressIndicator, and configuration fields', async () => {
    await mount(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <WebCliLoginModal
            workerAddress="codex@site-a"
            harness="codex"
            initialLabel="Codex Engineering"
            onClose={vi.fn()}
          />
        </StudioProvider>
      </I18nProvider>,
    );
    const html = document.body.innerHTML;

    expect(html).toContain('data-testid="web-cli-login-modal"');
    expect(html).toContain('data-testid="web-login-sidebar"');
    expect(html).toContain('cds--progress--vertical');
    expect(html).toContain('连接到 Codex');
    expect(html).toContain('Codex Engineering');
    expect(html).toContain('data-testid="web-login-next-btn"');
    expect(html).not.toContain('data-testid="web-login-terminal"');
    expect(html).not.toContain('role="application"');
  });

  it('renders Step 2 sanitized OAuth device-code challenge without exposing any terminal screen', async () => {
    const session: WorkerLoginSession = {
      id: 'login-1',
      workerAddress: 'codex@site-a',
      harness: 'codex',
      authMethod: 'oauth',
      creatorAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
      targetSlotId: 'slot-new',
      isRelogin: false,
      label: 'work-pro',
      status: 'running',
      challenge: {
        phase: 'device_code',
        authUrl: 'https://auth.openai.com/device',
        deviceCode: 'ABCD-5678',
        awaitingCode: false,
        codeSubmitted: false,
        exited: null,
      },
      createdAt: '2026-12-23T00:00:00Z',
      expiresAt: '2026-12-23T00:10:00Z',
    };

    await mount(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <WebCliLoginModal
            workerAddress="codex@site-a"
            harness="codex"
            initialSession={session}
            onClose={vi.fn()}
          />
        </StudioProvider>
      </I18nProvider>,
    );
    const html = document.body.innerHTML;

    expect(html).toContain('data-testid="web-cli-login-modal"');
    expect(html).toContain('cds--icon-indicator');
    expect(html).toContain('data-testid="web-login-challenge-card"');
    expect(html).toContain('href="https://auth.openai.com/device"');
    expect(html).toContain('data-testid="web-login-device-code"');
    expect(html).toContain('ABCD-5678');
    expect(html).toContain('data-testid="web-login-verify-btn"');
    expect(html).not.toContain('data-testid="web-login-terminal"');
    expect(html).not.toContain('role="application"');
  });

  it('renders Step 3 access control view when session has committed a verified slot', async () => {
    const session: WorkerLoginSession = {
      id: 'login-2',
      workerAddress: 'codex@site-a',
      harness: 'codex',
      authMethod: 'api_key',
      creatorAddress: 'alice@site-a~11111111-2222-4333-8444-555555555555',
      targetSlotId: 'slot-owned-team',
      isRelogin: true,
      label: 'alice-pro',
      status: 'completed',
      challenge: {
        phase: 'verifying',
        awaitingCode: false,
        codeSubmitted: true,
        exited: 0,
      },
      committedSlot: TEST_SLOTS[0],
      createdAt: '2026-12-23T00:00:00Z',
      expiresAt: '2026-12-23T00:10:00Z',
    };

    await mount(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <WebCliLoginModal
            workerAddress="codex@site-a"
            harness="codex"
            initialSession={session}
            onClose={vi.fn()}
          />
        </StudioProvider>
      </I18nProvider>,
    );
    const html = document.body.innerHTML;

    expect(html).toContain('data-testid="web-login-verified-slot"');
    expect(html).toContain('slot-slot-owned-team@site-a');
    expect(html).toContain('data-testid="web-login-connect-btn"');
  });
});

describe('SpawnAgentFields Account Slot Picker', () => {
  it('filters matching slots and identifies ready allowed slots accurately', () => {
    const matched = getMatchingWorkerAccountSlots(TEST_SLOTS, 'codex@site-a', TEST_WORKERS);
    expect(matched.map((s) => s.id)).toEqual([
      'slot-owned-team',
      'slot-owner-only',
      'slot-borrowable',
      'slot-exhausted',
    ]);
    expect(matched.filter(isSlotSelectableForSpawn).map((s) => s.id)).toEqual(['slot-owned-team']);
  });

  it('renders Auto-balance default with ready count and disables unavailable/unapproved slots', async () => {
    const onAccountSlotIdChange = vi.fn();
    const { trigger, options } = await openDropdown(
      <I18nProvider>
        <StudioProvider initialBootstrap={BASE_BOOTSTRAP}>
          <SpawnAgentFields
            workerAddress="codex@site-a"
            onWorkerAddressChange={vi.fn()}
            accountSlotId="slot-owned-team"
            onAccountSlotIdChange={onAccountSlotIdChange}
            name=""
            onNameChange={vi.fn()}
            model="gpt-5.3-codex"
            onModelChange={vi.fn()}
            reasoningEffort=""
            onReasoningEffortChange={vi.fn()}
          />
        </StudioProvider>
      </I18nProvider>,
      'agent-account-slot-select',
    );

    expect(trigger.title).toContain('alice-pro · 剩余 84% · @alice');
    expect(options[0]?.textContent).toContain('1 个可用');
    expect(options[1]?.getAttribute('aria-selected')).toBe('true');
    expect(options[1]?.getAttribute('aria-disabled')).not.toBe('true');
    const disabled = options.filter((item) => item.getAttribute('aria-disabled') === 'true');
    expect(disabled.map((item) => item.textContent)).toEqual([
      expect.stringContaining('[仅限所有者]'),
      expect.stringContaining('[需在站点管理中申请借用审批]'),
      expect.stringContaining('[限额耗尽]'),
    ]);
    await act(async () => disabled[0]!.click());
    expect(onAccountSlotIdChange).not.toHaveBeenCalled();
    await act(async () => options[0]!.click());
    expect(onAccountSlotIdChange).toHaveBeenCalledWith('');
  });
});

describe('Loading/Unavailable slots and unready agent mention gating', () => {
  it('renders loading spinner for loading slots and error banner + Recheck button for unavailable slots', async () => {
    const loadingSlot: WorkerAccountSlot = {
      ...TEST_SLOTS[0]!,
      id: 'slot-loading',
      resourceAddress: 'slot-slot-loading@site-a',
      label: 'alice-loading',
      health: 'loading',
      remainingPct: 0,
      quotaHint: 'Fetching models, efforts, and quota...',
    };
    const unavailableSlot: WorkerAccountSlot = {
      ...TEST_SLOTS[0]!,
      id: 'slot-unavailable',
      resourceAddress: 'slot-slot-unavailable@site-a',
      label: 'alice-timeout',
      health: 'unavailable',
      remainingPct: 75,
      quotaGroups: [{ name: "Other", window: "5h", remainingPct: 75 }],
      quotaHint: 'Timed out waiting for agy interactive prompt',
    };
    const bootstrap = {
      ...BASE_BOOTSTRAP,
      workerAccounts: [loadingSlot, unavailableSlot],
    };

    const acctHtml = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={bootstrap}>
          <WorkerAccountsSection query="" onOpenLogin={vi.fn()} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(acctHtml).toContain('data-testid="worker-account-loading-slot-loading"');
    expect(acctHtml).toContain('Fetching models, efforts, and quota...');
    expect(acctHtml).not.toContain('75%');
    expect(acctHtml).toContain('Timed out waiting for agy interactive prompt');
    expect(acctHtml).toContain('data-testid="recheck-slot-btn-slot-unavailable"');

    const { options } = await openDropdown(
      <I18nProvider>
        <StudioProvider initialBootstrap={bootstrap}>
          <SpawnAgentFields
            workerAddress="codex@site-a"
            onWorkerAddressChange={vi.fn()}
            accountSlotId=""
            onAccountSlotIdChange={vi.fn()}
            name=""
            onNameChange={vi.fn()}
            model="gpt-5.3-codex"
            onModelChange={vi.fn()}
            reasoningEffort=""
            onReasoningEffortChange={vi.fn()}
          />
        </StudioProvider>
      </I18nProvider>,
      'agent-account-slot-select',
    );
    const disabled = options.filter((item) => item.getAttribute('aria-disabled') === 'true');
    expect(disabled.map((item) => item.textContent).join('')).not.toContain('%');
    expect(disabled.map((item) => item.textContent)).toEqual([
      expect.stringContaining('[正在加载模型与额度]'),
      expect.stringContaining('[不可用]'),
    ]);
  });

  it('blocks unready agents from being mentioned via isAgentReadyToMention', () => {
    const readyAgent: Identity = {
      address: 'coder@site-a~33333333-4444-4555-8666-777777777777',
      name: 'coder',
      site: 'site-a',
      kind: 'agent',
      displayName: 'Coder',
      role: 'codex agent',
      harness: 'codex',
      model: 'gpt-5.3-codex',
      status: 'online',
      readyToMention: true,
      readinessState: 'ready',
    };
    const loadingAgent: Identity = {
      ...readyAgent,
      readyToMention: false,
      readinessState: 'loading',
      readinessReason: 'Loading models, effort levels, and quota...',
    };
    const unavailableAgent: Identity = {
      ...readyAgent,
      readyToMention: false,
      readinessState: 'unavailable',
      readinessReason: 'Timed out waiting for agy interactive prompt',
    };
    expect(isAgentReadyToMention(readyAgent)).toBe(true);
    expect(isAgentReadyToMention(loadingAgent)).toBe(false);
    expect(isAgentReadyToMention(unavailableAgent)).toBe(false);
    expect(isAgentReadyToMention(TEST_IDENTITIES[0]!)).toBe(true);
  });
});
