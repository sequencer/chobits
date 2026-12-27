// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import * as api from '../../api/httpClient';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { normalizeThread } from '../../api/wireAdapters';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { ThreadHeader } from '../thread/ThreadHeader';
import { I18nProvider } from '../../i18n';
import type { ThreadInvitation } from '../../types/models';
import { ThreadInfoSidebar } from './ThreadInfoSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Inspector() {
  const thread = useStudioSelector((s) => s.threads[0]);
  const spawnTarget = useStudioSelector((s) => s.spawnAgentModalOpen && s.spawnAgentOriginThreadId);
  return thread && (
    <>
      <ThreadHeader thread={thread} />
      {spawnTarget && <output>{spawnTarget}</output>}
      <ThreadInfoSidebar key={thread.id} thread={thread} />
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

async function mount(initialThread = thread, invitations: ThreadInvitation[] = []) {
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: INITIAL_PROJECTS,
    identities: INITIAL_IDENTITIES, threads: [initialThread], invitations,
  };
  document.body.appendChild(container);
  root = createRoot(container);
  vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
  await act(async () => {
    root.render(
      <I18nProvider>
        <StudioProvider session={{ viewer, sessionKey: 'test', isSiteAdmin: false, bootstrap }}>
          <StudioFeatureFlags>
            <Inspector />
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

it('shows every member and live status, and keeps unsubscribing separate from leaving', async () => {
  const update = vi.spyOn(api, 'apiUpsertThreadParticipant').mockResolvedValue(undefined);
  const remove = vi.spyOn(api, 'apiRemoveThreadParticipant').mockResolvedValue(undefined);
  await mount();
  expect(container.querySelectorAll('.cb-participant-details')).toHaveLength(3);
  expect(container.textContent).toContain('Agents (1)');
  const members = container.querySelectorAll<HTMLButtonElement>('.cb-participant-details');
  const dots = container.querySelectorAll<HTMLElement>('.cb-participant-presence');
  expect(dots[2]?.dataset.status).toBe('busy');
  expect(members[2]?.getAttribute('aria-label')).toContain('Busy');
  const emit = vi.mocked(api.openStudioEventStream).mock.calls[0]![0];
  await act(async () => emit({ type: 'presence_updated', payload: { address: viewer, status: 'offline' } }));
  expect(dots[0]?.dataset.status).toBe('offline');
  await act(async () => emit({ type: 'hello', payload: { onlineHumans: [viewer] } }));
  expect(dots[0]?.dataset.status).toBe('online');
  const toggle = container.querySelector<HTMLButtonElement>('[role="switch"]')!;
  await act(async () => toggle.click());
  expect(update).toHaveBeenCalledWith(thread.id, viewer, { subscribed: false });
  expect(toggle.getAttribute('aria-checked')).toBe('false');
  expect(container.querySelectorAll('.cb-participant-details')).toHaveLength(3);
  await act(async () => members[2]!.click());
  expect(container.textContent).not.toContain('Leave thread');
  await chooseParticipantOption('Auto trigger');
  expect(update).toHaveBeenLastCalledWith(thread.id, 'remote@other', { triggerPolicy: 'auto' });
  await act(async () => members[0]!.click());
  expect(container.querySelector('.cb-participants [role="combobox"]')).toBeNull();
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

async function chooseDestination(name: string, keyboard = false) {
  const trigger = container.querySelector<HTMLButtonElement>('.cb-thread-actions button[aria-haspopup="true"]')!;
  await act(async () => trigger.click());
  const items = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]'));
  expect(items.map((item) => item.textContent)).not.toContain(`Move to ${INITIAL_PROJECTS[2]!.name}…`);
  const destination = items.find((item) => item.textContent === `Move to ${name}…`)!;
  await act(async () => {
    if (!keyboard) return destination.click();
    destination.focus();
    destination.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    destination.dispatchEvent(new KeyboardEvent('keyup', { key: 'Enter', bubbles: true }));
  });
}

it('confirms moves from the thread header and discards canceled moves', async () => {
  const destination = INITIAL_PROJECTS[0]!;
  const move = vi.spyOn(api, 'apiUpdateThread').mockResolvedValue({ ...thread, projectId: destination.id });
  await mount();
  expect(dialog()).toBeNull();
  await chooseDestination(destination.name);
  expect(dialog()?.textContent).toContain(destination.name);
  expect(dialog()?.textContent).toContain('full thread history');
  await click('Cancel', dialog()!);
  expect(move).not.toHaveBeenCalled();
  await chooseDestination(destination.name);
  await click('Confirm move', dialog()!);
  expect(move).toHaveBeenCalledExactlyOnceWith(thread.id, { projectId: destination.id });
  expect(dialog()).toBeNull();
});

it('allows moving a closed thread out of its project with an access warning', async () => {
  const move = vi.spyOn(api, 'apiUpdateThread').mockResolvedValue(thread);
  await mount({ ...thread, projectId: INITIAL_PROJECTS[0]!.id, status: 'closed' });
  expect(container.querySelector('.cb-participants')?.textContent).not.toContain('Your project role');
  expect(container.querySelector('.cb-participant-heading button[aria-label^="Spawn"]')).toBeNull();
  await chooseDestination('Uncategorized', true);
  expect(dialog()?.textContent).toContain('Direct participants will keep access');
  await click('Confirm move', dialog()!);
  expect(move).toHaveBeenCalledExactlyOnceWith(thread.id, { projectId: null });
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
