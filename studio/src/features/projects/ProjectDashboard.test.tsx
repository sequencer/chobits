// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { UNCATEGORIZED_PROJECT_ID } from '../../types/models';
import { LeftSidebar } from '../sidebar/LeftSidebar';
import { Composer } from '../thread/Composer';
import { ThreadHeader } from '../thread/ThreadHeader';
import { ProjectDashboard } from './ProjectDashboard';

vi.mock('../../components/CarbonCharts', () => ({
  CarbonDonutBreakdown: () => null,
  CarbonSimpleBarChart: ({ data }: { data: { key: string }[] }) => <div>{data.map((d) => d.key)}</div>,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Workspace() {
  const projectId = useStudioSelector((s) => s.activeProjectId);
  const thread = useStudioSelector((s) => s.centerView === 'thread'
    ? s.threads.find((th) => th.id === s.activeThreadId) : null);
  return (
    <>
      <LeftSidebar />
      <LeftSidebar collapsed />
      {thread ? <><ThreadHeader thread={thread} /><Composer thread={thread} /></> : <ProjectDashboard key={projectId} />}
    </>
  );
}

it('shows even pinned closed threads only under Closed and restores them on reopen', async () => {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  const first = { ...INITIAL_THREADS[0]!, title: 'Pinned review' };
  const second = { ...first, id: 'second', iid: 2, title: 'Open issue', pinned: false };
  const third = { ...first, id: 'third', iid: 3, title: 'Unassigned issue', status: 'closed' as const, projectId: null };
  const click = async (selector: string) => {
    const button = container.querySelector<HTMLButtonElement>(selector);
    expect(button, selector).toBeTruthy();
    await act(async () => button!.click());
  };
  const titles = () => Array.from(container.querySelectorAll('.cb-thread-title-btn'), (el) => el.textContent);
  const sidebar = () => container.querySelector('.cb-sidebar-scroll')!.textContent;
  const tab = (n: number) => click(`[role="tab"]:nth-child(${n})`);
  try {
    await act(async () => {
      root.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: first.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
            threads: [first, second, third], userPinnedThreads: [first.id],
          }}>
            <Workspace />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await click(`[data-thread-id="${first.id}"] .is-thread-card`);
    const closeButton = '.cb-thread-actions button[aria-label="关闭话题"]';
    const dialog = '.cds--modal.is-visible [role="alertdialog"]';
    await click(closeButton);
    expect(container.querySelector(dialog)?.textContent).toContain(first.title);
    expect(document.activeElement).toBe(container.querySelector(`${dialog} .cds--btn--secondary`));
    expect(sidebar()).toContain(first.title);
    await click(`${dialog} .cds--btn--secondary`);
    expect(container.querySelector(dialog)).toBeNull();
    expect(sidebar()).toContain(first.title);
    expect(container.querySelector('.cb-composer-readonly')).toBeNull();

    await click(closeButton);
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(container.querySelector(dialog)).toBeNull();
    expect(sidebar()).toContain(first.title);

    await click(closeButton);
    await click(`${dialog} .cds--btn--danger`);
    expect(container.querySelector(dialog)).toBeNull();
    expect(container.querySelector('.cb-composer-readonly')).toBeTruthy();
    expect(sidebar()).not.toContain(first.title);
    expect(sidebar()).not.toContain(third.title);
    expect(sidebar()).toContain(second.title);
    await click('.cb-left-rail-scroll button:last-child');
    expect(container.querySelector('h1')?.textContent).toBe(second.title);
    await click(`[data-project-folder-id="${first.projectId}"] .cb-folder-title-btn`);
    for (const n of [1, 2, 3]) {
      await tab(n);
      expect(titles()).toEqual([second.title]);
      expect(container.textContent).not.toContain(first.title);
    }
    await tab(4);
    expect(titles()).toEqual([first.title]);
    await click(`[data-project-folder-id="${UNCATEGORIZED_PROJECT_ID}"] .cb-folder-title-btn`);
    expect(titles()).toEqual([]);
    await tab(4);
    expect(titles()).toEqual([third.title]);
    await click(`[data-project-folder-id="${first.projectId}"] .cb-folder-title-btn`);
    await tab(4);
    await click('.cb-thread-title-btn');
    await click('.cb-thread-actions button[aria-label="重新打开话题"]');
    expect(container.querySelector('.cb-composer-readonly')).toBeNull();
    expect(sidebar()).toContain(first.title);
    expect(container.querySelector(`[data-thread-id="${first.id}"] .cb-pin-inline`)).toBeTruthy();
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
