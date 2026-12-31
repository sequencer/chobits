// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it } from 'vitest';
import { INITIAL_EXECUTION_HOLDS, INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_SPAWN_HOLDS, INITIAL_THREADS } from '../../__tests__/fixtures';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { UNCATEGORIZED_PROJECT_ID } from '../../types/models';
import { LeftSidebar } from '../sidebar/LeftSidebar';
import { Composer } from '../thread/Composer';
import { ThreadInfoCard } from '../right-panel/ThreadInfoCard';
import { ProjectDashboard } from './ProjectDashboard';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Workspace() {
  const target = useStudioSelector((s) => s.scrollTargetSeq);
  const thread = useStudioSelector((s) => s.centerView === 'thread'
    ? s.threads.find((th) => th.id === s.activeThreadId) : null);
  return (
    <>
      <output>{target?.seq}</output>
      <LeftSidebar />
      <LeftSidebar collapsed />
      {thread ? <><ThreadInfoCard key={thread.id} thread={thread} /><Composer thread={thread} /></> : <ProjectDashboard />}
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
  const closedTab = async () => {
    await click('.cb-project-nav [role="tab"]:nth-of-type(2)');
    await click('.cb-project-browser [role="tab"]:last-of-type');
  };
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
    expect(container.querySelector('header > h2')?.textContent).toBe(second.title);
    await click(`[data-project-folder-id="${first.projectId}"] .cb-folder-title-btn`);
    expect(titles()).toEqual([]);
    expect(container.querySelector('[aria-label="最近进展"]')?.textContent).toContain(second.title);
    expect(container.textContent).not.toContain(first.title);
    await closedTab();
    expect(titles()).toEqual([first.title]);
    await click(`[data-project-folder-id="${UNCATEGORIZED_PROJECT_ID}"] .cb-folder-title-btn`);
    expect(titles()).toEqual([]);
    expect(container.querySelector('.cb-project-nav')?.textContent).not.toContain('看板');
    expect(container.querySelector('.cb-page-header-actions')?.textContent).not.toContain('Wiki');
    await closedTab();
    expect(titles()).toEqual([third.title]);
    await click(`[data-project-folder-id="${first.projectId}"] .cb-folder-title-btn`);
    await closedTab();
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

it('scopes attention to decisions and mentions for the viewer, links to posts and filters the latest activity', async () => {
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  const base = INITIAL_THREADS[0]!;
  const post = base.items.find((item) => item.type === 'post')!;
  const run = base.items.find((item) => item.type === 'run')!;
  const latest = { ...post, id: 'latest', seq: 8, author: 'bob@laptop', body: 'Ready for review', unreadFor: [base.starter] };
  const first = { ...base, title: 'Deployment', items: [post, latest, { ...post, seq: 9, id: 'empty', body: '   ' }] };
  const running = { ...base, id: 'running', iid: 2, title: 'Live test', pinned: false, items: [{ ...run, status: 'running' as const }] };
  const mention = { ...base, id: 'mention', iid: 3, title: 'Review', items: [], detailLoaded: false, unreadCount: 1, unhandledMentionSeqs: [11, 12] };
  const other = { ...mention, id: 'outside', iid: 4, title: 'Outside project', projectId: INITIAL_PROJECTS[1]!.id };
  const hold = INITIAL_EXECUTION_HOLDS[0]!;
  const click = async (selector: string) => {
    const button = container.querySelector<HTMLElement>(selector);
    expect(button, selector).toBeTruthy();
    await act(async () => button!.click());
  };
  const openProject = (id: string) => click(`[data-project-folder-id="${id}"] .cb-folder-title-btn`);
  const titles = () => Array.from(container.querySelectorAll('.cb-thread-title-btn'), (el) => el.textContent);
  const filter = (index: number) => click(`.cb-project-browser [role="tab"]:nth-of-type(${index})`);
  try {
    await act(async () => {
      root.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: base.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
            threads: [first, running, mention, other],
            executionHolds: [hold, ...INITIAL_SPAWN_HOLDS, { ...hold, id: 'other-hold', threadId: running.id, approvers: ['bob@laptop'], payloadPreview: 'Only Bob' }],
          }}>
            <Workspace />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await openProject(first.projectId!);
    const page = container.querySelector('.cb-project-workspace')!;
    expect(page.textContent).not.toContain(other.title);
    expect(page.textContent).not.toContain('Only Bob');
    expect(page.querySelectorAll('[aria-label="待我处理"] .cb-project-event')).toHaveLength(4);
    expect(page.querySelectorAll('.cb-project-section ul[tabindex="0"]')).toHaveLength(2);
    expect(page.querySelector('[aria-label="最近进展"]')?.textContent).toContain(latest.body);
    expect(page.querySelector('[href="/threads/th-42#post-7"]')?.textContent).toContain('执行审批');
    expect(page.querySelector('[href="/threads/th-42#post-3"]')?.textContent).toContain('创建智能体审批');
    await click('[aria-label="最近进展"] [href="/threads/th-42#post-8"]');
    expect(container.querySelector('output')?.textContent).toBe(String(latest.seq));

    await openProject(first.projectId!);
    await click('[href="/threads/mention#post-11"]');
    expect(container.querySelector('output')?.textContent).toBe('11');

    await openProject(first.projectId!);
    await click('.cb-project-nav [role="tab"]:nth-of-type(2)');
    expect(titles()).toHaveLength(3);
    await filter(2);
    expect(titles()).toEqual([first.title, mention.title]);
    await filter(3);
    expect(titles()).toEqual([running.title]);
    expect(container.querySelector('.cb-project-running')?.textContent).toContain('codex-5.3');
    await filter(4);
    // This harness navigates without mounting a timeline. Neither link exposed the latest posts.
    expect(titles()).toEqual([first.title, mention.title]);
    await filter(1);
    const input = container.querySelector<HTMLInputElement>('.cb-project-browser input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'READY');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(titles()).toEqual([first.title]);
    await openProject(other.projectId);
    expect(container.querySelector('.cb-project-nav [aria-selected="true"]')?.textContent).toBe('概览');
    expect(titles()).toEqual([]);
    expect(container.querySelector('[aria-label="最近进展"]')?.textContent).not.toContain(first.title);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it.each([true, false])('opens project settings from Overview and respects management rights (manager %s)', async (manager) => {
  const project = INITIAL_PROJECTS[0]!;
  const viewer = manager ? project.creator : project.members.find((member) => member.permission === 'read')!.address;
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  window.history.replaceState(null, '', '/projects/' + project.id);
  const click = async (selector: string) => {
    const element = container.querySelector<HTMLElement>(selector);
    expect(element, selector).toBeTruthy();
    await act(async () => element!.click());
  };
  try {
    await act(async () => {
      root.render(<I18nProvider>
        <StudioProvider initialBootstrap={{ viewer, identities: INITIAL_IDENTITIES, projects: [project], threads: [] }}>
          <ProjectDashboard />
        </StudioProvider>
      </I18nProvider>);
    });
    expect(container.querySelector('.cb-page-header a')).toBeNull();
    expect(container.querySelector('.cb-page-header-actions')?.textContent).not.toContain('Wiki');
    expect(container.querySelector('.cb-project-wiki-tile')?.getAttribute('href')).toBe('/projects/' + project.id + '/wiki');
    expect(container.querySelectorAll('.cb-project-nav [role="tab"]')).toHaveLength(4);
    expect(container.querySelector('.cb-project-nav')?.textContent).not.toContain('产物');
    expect(container.querySelectorAll('.cb-project-overview .cb-project-empty')).toHaveLength(2);
    expect(container.querySelectorAll('[data-project-edit]')).toHaveLength(manager ? 3 : 0);
    if (manager) {
      await click('[data-project-edit="icon"]');
      const selected = document.querySelector('[data-project-icon-opt][aria-pressed="true"]');
      expect(selected).toBeTruthy();
      await act(async () => {
        selected!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      });
      expect(document.querySelector('[data-project-icon-opt]')).toBeNull();
    }
    expect(container.querySelector('.cb-project-settings')).toBeNull();
    for (const [section, label] of [['threads', '话题'], ['board', '看板']]) {
      const path = `/projects/${project.id}/${section}`;
      const selector = `.cb-project-shortcuts [href="${path}"]`;
      expect(container.querySelector(selector)?.textContent).toBe(label);
      await click(selector);
      expect(window.location.pathname).toBe(path);
      expect(container.querySelector('.cb-project-nav [aria-selected="true"]')?.textContent).toBe(label);
      await click('.cb-project-nav [role="tab"]');
    }
    await click('.cb-project-settings-tile');
    expect(window.location.pathname).toBe('/projects/' + project.id + '/settings');
    expect(container.querySelector('.cb-project-nav [aria-selected="true"]')?.textContent).toBe('设置');
    expect(container.querySelector('.cb-project-settings')?.textContent).toContain('项目访问权限');
    expect(container.querySelectorAll('.cb-wb-member-row').length).toBeGreaterThan(1);
    expect(Boolean(container.querySelector('[data-project-danger-zone]'))).toBe(manager);
    expect(Boolean(container.querySelector('.cb-wb-member-controls'))).toBe(manager);
    if (manager) {
      await click('.cb-project-delete');
      expect(container.querySelector('.cb-wb-actions-end')).toBeTruthy();
      await click('.cb-wb-actions-end button');
      expect(container.querySelector('.cb-project-delete')).toBeTruthy();
    }
    await click('.cb-project-nav [role="tab"]');
    expect(window.location.pathname).toBe('/projects/' + project.id);
    await click('.cb-project-wiki-tile');
    expect(window.location.pathname).toBe('/projects/' + project.id + '/wiki');
  } finally {
    await act(async () => root.unmount());
    container.remove();
    window.history.replaceState(null, '', '/');
  }
});
