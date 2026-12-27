// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it } from 'vitest';
import {
  INITIAL_EXECUTION_HOLDS, INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_SPAWN_REQUESTS, INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { ProjectBoard } from './ProjectBoard';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const project = INITIAL_PROJECTS[0]!;
const thread = INITIAL_THREADS[0]!;
const board = document.createElement('div');
let root: ReturnType<typeof createRoot>;

function Board() {
  const threads = useStudioSelector((s) => s.threads);
  return <ProjectBoard threads={threads} project={project} />;
}

async function render(viewer: string) {
  document.body.appendChild(board);
  root = createRoot(board);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{
        viewer, projects: [project], identities: INITIAL_IDENTITIES, threads: INITIAL_THREADS,
        spawnRequests: INITIAL_SPAWN_REQUESTS, executionHolds: INITIAL_EXECUTION_HOLDS,
      }}>
        <Board />
      </StudioProvider>
    </I18nProvider>,
  ));
}

afterEach(async () => {
  await act(async () => root.unmount());
  board.remove();
});

it('shows open project threads, separates execution from stage, and preserves priority and owner across moves', async () => {
  await render(project.creator);
  expect(board.querySelectorAll('.cb-board-card')).toHaveLength(1);
  const backlog = board.querySelector('[data-stage="backlog"]')!;
  expect(backlog.textContent).toContain(thread.title);
  expect(backlog.textContent).toContain('运行中');
  expect(backlog.textContent).toContain('2 项待审批');
  await act(async () => board.querySelector<HTMLButtonElement>('.cb-board-edit')!.click());
  const dialog = document.querySelector('[role="dialog"]')!;
  const [stage, priority, owner] = dialog.querySelectorAll<HTMLButtonElement>('[role="combobox"]');
  expect(document.activeElement).toBe(stage);
  for (const [input, label] of [[stage!, '已计划'], [priority!, '高优先级'], [owner!, 'bob@laptop']] as const) {
    await act(async () => input.click());
    const options = Array.from(dialog.querySelectorAll<HTMLElement>('[role="option"]'));
    if (input === owner) {
      expect(options.map((item) => item.textContent)).toEqual(['未指定负责人', 'alice@laptop', 'bob@laptop', 'carol@idc']);
    }
    await act(async () => options.find((option) => option.textContent === label)!.click());
    expect(input.title).toBe(label);
  }
  await act(async () => Array.from(dialog.querySelectorAll('button')).find((b) => b.textContent === '保存')!.click());
  expect(backlog.textContent).not.toContain(thread.title);
  const card = board.querySelector('[data-stage="planned"] .cb-board-card')!;
  const review = board.querySelector('[data-stage="in_review"]')!;
  const dataTransfer = new DataTransfer();
  await act(async () => { card.dispatchEvent(Object.assign(new Event('dragstart', { bubbles: true }), { dataTransfer })); });
  await act(async () => { review.dispatchEvent(Object.assign(new Event('drop', { bubbles: true }), { dataTransfer })); });
  expect(review.textContent).toContain(thread.title);
  expect(review.textContent).toContain('高优先级');
  expect(review.textContent).toContain('bob@laptop');
  expect(review.textContent).toContain('运行中');
  expect(review.textContent).toContain('2 项待审批');
});

it('keeps the board read-only for project contributors and allows navigation', async () => {
  await render('bob@laptop');
  expect(board.querySelector('.cb-board-edit')).toBeNull();
  expect(board.querySelector('.cb-board-card')?.getAttribute('draggable')).toBe('false');
  const link = board.querySelector<HTMLAnchorElement>('.cb-board-title')!;
  expect(link.getAttribute('href')).toBe('/threads/th-42');
  await act(async () => link.click());
  expect(window.location.pathname).toBe('/threads/th-42');
});
