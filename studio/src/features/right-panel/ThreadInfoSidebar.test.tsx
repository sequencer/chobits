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
import { ThreadInfoSidebar } from './ThreadInfoSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Inspector() {
  const thread = useStudioSelector((s) => s.threads[0]);
  return thread && (
    <>
      <ThreadHeader thread={thread} />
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

async function mount(initialThread = thread) {
  const bootstrap = {
    viewer, preferences: { locale: 'en' as const }, sites: [], projects: INITIAL_PROJECTS,
    identities: INITIAL_IDENTITIES, threads: [initialThread],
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
  expect(container.textContent).toContain('Busy');
  const emit = vi.mocked(api.openStudioEventStream).mock.calls[0]![0];
  await act(async () => emit({ type: 'presence_updated', payload: { address: viewer, status: 'offline' } }));
  expect(container.textContent).toContain('Offline');
  await act(async () => emit({ type: 'hello', payload: { onlineHumans: [viewer] } }));
  expect(container.querySelector('.cb-participant-meta')?.textContent).toContain('Online');
  const toggle = container.querySelector<HTMLButtonElement>('[role="switch"]')!;
  await act(async () => toggle.click());
  expect(update).toHaveBeenCalledWith(thread.id, viewer, { subscribed: false });
  expect(toggle.getAttribute('aria-checked')).toBe('false');
  expect(container.querySelectorAll('.cb-participant-details')).toHaveLength(3);
  await click('Manage');
  await act(async () => container.querySelectorAll<HTMLButtonElement>('.cb-participant-details')[2]!.click());
  const policy = container.querySelector<HTMLSelectElement>('[id^="agent-wake-policy-"]')!;
  await act(async () => {
    policy.value = 'auto';
    policy.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(update).toHaveBeenLastCalledWith(thread.id, 'remote@other', { triggerPolicy: 'auto' });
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
  expect(container.querySelector('.cb-wb-stack select')).toBeNull();
  expect(dialog()).toBeNull();
  expect(container.textContent).not.toContain('Invite');
  await click('Manage');
  await click('Invite');
  expect(container.contains(dialog())).toBe(false);
  expect(dialog()?.textContent).toContain('Invite a participant');
  expect(document.querySelector('#invite-addr')).toBeTruthy();
  await click('Cancel', dialog()!);
  expect(dialog()).toBeNull();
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
  expect(container.querySelector('.cb-participants')?.textContent).toContain('Your project role · Creator');
  await chooseDestination('Uncategorized', true);
  expect(dialog()?.textContent).toContain('Direct participants will keep access');
  await click('Confirm move', dialog()!);
  expect(move).toHaveBeenCalledExactlyOnceWith(thread.id, { projectId: null });
});

it('hides the move menu for a participant without admin access', async () => {
  await mount({ ...thread, participants: [{ address: viewer, role: 'talk', subscribed: true }] });
  expect(container.querySelector('.cb-thread-actions button[aria-haspopup="true"]')).toBeNull();
});
