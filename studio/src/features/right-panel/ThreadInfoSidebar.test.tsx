// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import * as api from '../../api/httpClient';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { normalizeThread } from '../../api/wireAdapters';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { MoveThreadModal } from '../modals/ThreadActionModal';
import { I18nProvider } from '../../i18n';
import type { ThreadInvitation } from '../../types/models';
import { RightRailSwitcher } from './RightRailSwitcher';
import { ThreadInfoSidebar } from './ThreadInfoSidebar';
import { ThreadSecretsSidebar } from './ThreadSecretsSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Inspector() {
  const actions = useStudioActions();
  const thread = useStudioSelector((s) => s.threads[0]);
  const rightPanelOpen = useStudioSelector((s) => s.rightPanelOpen);
  const rightPanelMode = useStudioSelector((s) => s.rightPanelMode);
  const spawnTarget = useStudioSelector((s) => s.spawnAgentModalOpen && s.spawnAgentOriginThreadId);
  return thread && (
    <>
      {spawnTarget && <output>{spawnTarget}</output>}
      <RightRailSwitcher thread={thread} onToggle={(mode) => actions.toggleRightPanelMode(mode, thread.id)} />
      {rightPanelOpen && (
        rightPanelMode === 'secrets'
          ? <ThreadSecretsSidebar key={thread.id} thread={thread} />
          : <ThreadInfoSidebar key={thread.id} thread={thread} />
      )}
    </>
  );
}

const viewer = 'alice@laptop';
const thread = normalizeThread({
  ...INITIAL_THREADS[0], id: 'review', threadId: 'review', projectId: null, starter: 'bob@laptop',
  participants: [
    { address: viewer, role: 'admin', subscribed: true },
    { address: 'bob@laptop', role: 'creator', subscribed: false },
    { address: 'remote@other', kind: 'agent', role: 'talk', subscribed: false },
  ],
  items: [{ id: 'run', type: 'run', runId: 'r1', agent: 'remote@other', status: 'running', events: [] }],
});
const container = document.createElement('div');
let root: ReturnType<typeof createRoot>;
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"][aria-modal="true"]');
const click = async (name: string, scope: HTMLElement = container) => {
  const button = Array.from(scope.querySelectorAll('button')).find((el) => el.textContent?.trim() === name);
  expect(button, name).toBeDefined();
  await act(async () => button!.click());
};

async function chooseParticipantOption(label: string) {
  const trigger = container.querySelector<HTMLButtonElement>('.cb-participants [role="combobox"]')!;
  await act(async () => trigger.click());
  const options = Array.from(container.querySelectorAll<HTMLElement>('.cb-participants [role="option"]'));
  await act(async () => options.find((option) => option.textContent === label)!.click());
}

async function mount(initialThread = thread, invitations: ThreadInvitation[] = [], content = <Inspector />) {
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: INITIAL_PROJECTS,
    identities: INITIAL_IDENTITIES, threads: [initialThread], invitations,
  };
  document.body.appendChild(container);
  root = createRoot(container);
  vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  if (!vi.isMockFunction(api.fetchThreadSecretGrants)) vi.spyOn(api, 'fetchThreadSecretGrants').mockResolvedValue([]);
  await act(async () => {
    root.render(
      <I18nProvider>
        <StudioProvider session={{ viewer, sessionKey: 'test', isSiteAdmin: false, bootstrap }}>
          <StudioFeatureFlags>
            {content}
          </StudioFeatureFlags>
        </StudioProvider>
      </I18nProvider>,
    );
  });
}

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

it('shows thread grants in the standalone secrets rail panel and requires confirmation before trusting a remote execution site', async () => {
  const grant = {
    ownerAddress: viewer, siteId: 'laptop', homeSite: 'laptop', leaseId: 'g1', secretVersion: 1, secretName: 'REPO_TOKEN',
    postSeq: 17, maxUses: 5, usedCount: 2, expiresAt: '2099-01-01T00:00:00Z', allowedSites: [] as string[], eligibleSites: ['other'],
  };
  const peerGrant = { ...grant, leaseId: undefined, eligibleSites: undefined, ownerAddress: 'bob@laptop', secretName: 'OTHER_TOKEN' };
  let revoked = false;
  const fetchGrants = vi.spyOn(api, 'fetchThreadSecretGrants').mockImplementation(async () => revoked ? [peerGrant] : [grant, peerGrant]);
  const sites = vi.spyOn(api, 'apiSetSecretGrantSites').mockImplementation(async (_, allowed) => { grant.allowedSites = allowed; });
  const revoke = vi.spyOn(api, 'apiRevokeSecretLease').mockImplementation(async (id) => {
    revoked = true;
    return { ...grant, id, secretId: 'secret', ttlSpec: '1h', revoked: true, status: 'revoked', createdAt: '2026-01-01T00:00:00Z' };
  });
  vi.spyOn(api, 'fetchUserSecrets').mockResolvedValue([]);
  await mount();
  expect(container.textContent).not.toContain('Thread secrets');
  expect(container.textContent).not.toContain('Cronjobs');
  expect(container.textContent).not.toContain('Add cron');
  expect(container.querySelector('[role="switch"]')).toBeNull();
  expect(fetchGrants).not.toHaveBeenCalled();

  const secretsBtn = container.querySelector<HTMLButtonElement>('[data-testid="rail-secrets-btn"]')!;
  expect(secretsBtn.getAttribute('aria-label')).toBe('Thread Secrets');
  expect(secretsBtn.getAttribute('aria-pressed')).toBe('false');
  await act(async () => secretsBtn.click());
  expect(secretsBtn.getAttribute('aria-pressed')).toBe('true');
  expect(container.querySelector('[data-testid="thread-secrets-sidebar"]')).not.toBeNull();

  expect(container.textContent).toContain('Granted by alice@laptop · #17');
  expect(container.textContent).toContain('2/5 reads');
  expect(container.querySelectorAll('[aria-label^="Revoke thread access"]')).toHaveLength(1);
  await click('Trust other');
  expect(container.textContent).toContain('Revoking access cannot recall copies');
  expect(sites).not.toHaveBeenCalled();
  await click('Allow access');
  expect(sites).toHaveBeenCalledWith('g1', ['other'], [], 1);
  expect(container.textContent).toContain('erza secret REPO_TOKEN@laptop');
  await click('Remove other');
  expect(sites).toHaveBeenLastCalledWith('g1', [], ['other'], 1);
  await click('Revoke');
  expect(revoke).toHaveBeenCalledWith('g1');
  expect(container.textContent).not.toContain('REPO_TOKEN');
  expect(container.textContent).toContain('OTHER_TOKEN');
});

it('shows every member and live status, and reveals reply notifications only on self click separate from leaving', async () => {
  const update = vi.spyOn(api, 'apiUpsertThreadParticipant').mockResolvedValue(undefined);
  const remove = vi.spyOn(api, 'apiRemoveThreadParticipant').mockResolvedValue(undefined);
  await mount();
  expect(container.querySelectorAll('.cb-participant-details')).toHaveLength(3);
  expect(container.textContent).toContain('Agents (1)');
  expect(container.querySelector('[role="switch"]')).toBeNull();
  const members = container.querySelectorAll<HTMLButtonElement>('.cb-participant-details');
  const dots = container.querySelectorAll<HTMLElement>('.cb-participant-presence');
  expect(dots[2]?.dataset.status).toBe('busy');
  expect(members[2]?.getAttribute('aria-label')).toContain('Busy');
  const emit = vi.mocked(api.openStudioEventStream).mock.calls[0]![0];
  await act(async () => emit({ type: 'presence_updated', payload: { address: viewer, status: 'offline' } }));
  expect(dots[0]?.dataset.status).toBe('offline');
  await act(async () => emit({ type: 'hello', payload: { onlineHumans: [viewer] } }));
  expect(dots[0]?.dataset.status).toBe('online');
  await act(async () => members[2]!.click());
  expect(container.textContent).not.toContain('Leave thread');
  expect(container.querySelector('[role="switch"]')).toBeNull();
  await chooseParticipantOption('Auto trigger');
  expect(update).toHaveBeenLastCalledWith(thread.id, 'remote@other', { triggerPolicy: 'auto' });
  await act(async () => members[0]!.click());
  expect(container.querySelector('.cb-participants [role="combobox"]')).toBeNull();
  const toggle = container.querySelector<HTMLButtonElement>('.cb-participants [role="switch"]')!;
  expect(toggle).not.toBeNull();
  await act(async () => toggle.click());
  expect(update).toHaveBeenLastCalledWith(thread.id, viewer, { subscribed: false });
  expect(toggle.getAttribute('aria-checked')).toBe('false');
  expect(container.querySelectorAll('.cb-participant-details')).toHaveLength(3);
  await click('Leave thread');
  await click('Cancel', dialog()!);
  expect(remove).not.toHaveBeenCalled();
  await click('Leave thread');
  await click('Leave thread', dialog()!);
  expect(remove).toHaveBeenCalledWith(thread.id, viewer);
  expect(container.textContent).toBe('');
});

it('keeps project controls out of the inspector and mounts the invite dialog on request', async () => {
  await mount();
  expect(container.textContent).not.toContain('Project & Access');
  expect(container.querySelector('.cb-wb-stack [role="combobox"]')).toBeNull();
  expect(dialog()).toBeNull();
  expect(container.querySelector('.cb-participants')?.textContent).not.toContain('Manage');
  const invite = container.querySelector<HTMLButtonElement>('.cb-participant-heading button[aria-label="Invite a participant"]')!;
  await act(async () => invite.click());
  expect(container.contains(dialog())).toBe(false);
  expect(dialog()?.textContent).toContain('Invite a participant');
  const address = document.querySelector<HTMLInputElement>('#invite-addr[role="combobox"]')!;
  expect(document.activeElement).toBe(address);
  await act(async () => address.click());
  const options = Array.from(dialog()!.querySelectorAll<HTMLElement>('[role="option"]'));
  expect(options.some((option) => option.textContent?.includes(viewer))).toBe(false);
  await act(async () => options.find((option) => option.textContent?.includes('carol@idc'))!.click());
  expect(address.value).toBe('carol@idc');
  // Tabbing past a partial match should preserve free text until explicitly selected.
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(address, 'carol');
    address.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(dialog()!.querySelector('[role="option"]')?.textContent).toContain('carol@idc');
  await act(async () => document.querySelector<HTMLInputElement>('#invite-disclosure')!.focus());
  expect(address.value).toBe('carol');
  await click('Cancel', dialog()!);
  expect(dialog()).toBeNull();
});

it('lets admins withdraw pending invitations directly from the roster', async () => {
  const withdraw = vi.spyOn(api, 'apiWithdrawThreadInvitation').mockResolvedValue(undefined);
  await mount(thread, [{
    id: 'inv1', homeSite: thread.hostSite, threadId: thread.id, threadTitle: thread.title,
    inviterAddress: viewer, inviteeAddress: 'carol@idc', role: 'talk', status: 'pending', createdAt: thread.createdAt,
  }]);
  const roster = container.querySelector<HTMLElement>('.cb-participants')!;
  expect(roster.textContent).toContain('Pending invitations (1)');
  await click('Cancel', roster);
  expect(withdraw).toHaveBeenCalledWith(thread.id, 'inv1');
  expect(roster.textContent).not.toContain('Pending invitations');
});

it('shows role and removal controls only on editable humans', async () => {
  const update = vi.spyOn(api, 'apiUpsertThreadParticipant').mockResolvedValue(undefined);
  await mount({ ...thread, participants: [...thread.participants, { address: 'carol@idc', role: 'talk', subscribed: false }] });
  const humans = container.querySelectorAll<HTMLButtonElement>('.cb-participants section:first-of-type .cb-participant-details');
  await act(async () => humans[1]!.click());
  expect(container.querySelector('.cb-participants [role="combobox"]')).toBeNull();
  expect(container.querySelector('.cb-participants')?.textContent).not.toContain('Remove');
  await act(async () => humans[2]!.click());
  await chooseParticipantOption('Read only');
  expect(update).toHaveBeenCalledWith(thread.id, 'carol@idc', { role: 'read' });
  await click('Remove');
  expect(dialog()?.textContent).toContain('carol');
  await click('Cancel', dialog()!);
});

it('keeps close and omits pin and move controls above an open project thread', async () => {
  await mount({ ...thread, projectId: INITIAL_PROJECTS[0]!.id });
  const actions = container.querySelector('.cb-thread-actions')!;
  expect(actions.querySelector('button[aria-label="Close thread"]')).not.toBeNull();
  expect(actions.querySelector('button[aria-pressed], button[aria-haspopup="true"]')).toBeNull();
});

it('discards canceled project moves', async () => {
  const move = vi.spyOn(api, 'apiUpdateThread');
  const onClose = vi.fn();
  await mount(thread, [], <MoveThreadModal thread={thread} projectId={INITIAL_PROJECTS[0]!.id} onClose={onClose} />);
  await click('Cancel', dialog()!);
  expect(onClose).toHaveBeenCalledOnce();
  expect(move).not.toHaveBeenCalled();
});

it('confirms project moves after disclosing history access', async () => {
  const destination = INITIAL_PROJECTS[0]!;
  const move = vi.spyOn(api, 'apiUpdateThread').mockResolvedValue({ ...thread, projectId: destination.id });
  const onClose = vi.fn();
  await mount(thread, [], <MoveThreadModal thread={thread} projectId={destination.id} onClose={onClose} />);
  expect(dialog()?.textContent).toContain(destination.name);
  expect(dialog()?.textContent).toContain('full thread history');
  await click('Confirm move', dialog()!);
  expect(move).toHaveBeenCalledExactlyOnceWith(thread.id, { projectId: destination.id });
  expect(onClose).toHaveBeenCalledOnce();
});

it('warns about retained access when moving out of a project', async () => {
  const move = vi.spyOn(api, 'apiUpdateThread').mockResolvedValue(thread);
  const assigned = { ...thread, projectId: INITIAL_PROJECTS[0]!.id };
  await mount(assigned, [], <MoveThreadModal thread={assigned} projectId={null} onClose={vi.fn()} />);
  expect(dialog()?.textContent).toContain('Direct participants will keep access');
  await click('Confirm move', dialog()!);
  expect(move).toHaveBeenCalledExactlyOnceWith(thread.id, { projectId: null });
});

it('offers reopen for a closed project thread and hides spawning', async () => {
  await mount({ ...thread, projectId: INITIAL_PROJECTS[0]!.id, status: 'closed' });
  expect(container.querySelector('.cb-participants')?.textContent).not.toContain('Your project role');
  expect(container.querySelector('.cb-participant-heading button[aria-label^="Spawn"]')).toBeNull();
  expect(container.querySelector('.cb-thread-actions button[aria-label="Reopen thread"]')).not.toBeNull();
});

it('lets a non-admin speaker spawn the first agent but hides invite and move controls', async () => {
  await mount({ ...thread, participants: [{ address: viewer, role: 'talk', subscribed: true }] });
  expect(container.querySelector('.cb-thread-actions button[aria-haspopup="true"]')).toBeNull();
  expect(container.textContent).toContain('Agents (0)');
  const buttons = container.querySelectorAll<HTMLButtonElement>('.cb-participant-heading button');
  expect(buttons).toHaveLength(1);
  expect(buttons[0]?.getAttribute('aria-label')).toContain('Spawn');
  await act(async () => buttons[0]!.click());
  expect(container.querySelector('output')?.textContent).toBe(thread.id);
});
