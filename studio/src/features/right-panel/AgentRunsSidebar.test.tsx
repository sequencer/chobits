// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { I18nProvider } from '../../i18n';
import type { ThreadRunItem } from '../../types/models';
import { AgentRunsSidebar } from './AgentRunsSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const base = INITIAL_THREADS[0]!;
const runs = base.items.filter((item) => item.type === 'run');
const running = runs.find((run) => run.status === 'running')!;
const container = document.createElement('div');
let root: ReturnType<typeof createRoot>;

function Inspector() {
  const thread = useStudioSelector((s) => s.threads[0]!);
  const target = useStudioSelector((s) => s.scrollTargetSeq);
  return <><AgentRunsSidebar thread={thread} /><output>{target?.seq}</output></>;
}

async function mount(items: ThreadRunItem[]) {
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <I18nProvider>
        <StudioProvider initialBootstrap={{
          viewer: base.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
          threads: [{ ...base, items }], preferences: { locale: 'en' },
        }}>
          <StudioFeatureFlags><Inspector /></StudioFeatureFlags>
        </StudioProvider>
      </I18nProvider>,
    );
  });
}

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const picker = () => container.querySelector<HTMLButtonElement>('[role="combobox"]')!;
const steer = () => container.querySelector<HTMLInputElement>('[id^="agent-run-steer-"]');
const buttons = () => Array.from(container.querySelectorAll<HTMLButtonElement>('.cb-wb-actions-stretch button'));
const click = (el: HTMLElement) => act(async () => el.click());
const input = (el: HTMLInputElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
});

it('keeps reconciliation and steering drafts scoped to their run', async () => {
  const reconciling = runs.slice(0, 2).map((run) => ({
    ...run, status: 'running' as const, deliveryStage: 'reconciling' as const,
  }));
  await mount(reconciling);
  const note = () => container.querySelector<HTMLInputElement>('[id^="agent-run-reconcile-note-"]')!;
  const other = reconciling[0]!;
  await input(note(), 'First run');
  await input(steer()!, 'Draft');
  expect(note().value).toBe('First run');
  await click(picker());
  const options = Array.from(container.querySelectorAll<HTMLElement>('[role="option"]'));
  expect(options.map((option) => option.querySelector('.cb-run-status')?.textContent)).toEqual(['running', 'running']);
  await click(options.find((option) => option.textContent?.includes('#' + other.triggeredBySeq))!);
  expect(note().id).toBe('agent-run-reconcile-note-' + other.runId);
  expect(note().value).toBe('');
  expect(steer()?.value).toBe('');
});

it('shows the selected identity once, with usage between the live turn and summary', async () => {
  await mount([{
    ...running, deliveryStage: 'running', streamPreview: 'Checking @alice@laptop~abcdef',
    usage: { inputTokens: 10, outputTokens: 3, cachedInputTokens: 5, reasoningTokens: 1 },
  }]);
  const cards = Array.from(container.querySelectorAll<HTMLElement>('[data-runs-card]'));
  expect(cards.map((card) => card.dataset.runsCard)).toEqual(['selector', 'turn', 'usage', 'summary']);
  expect(picker().querySelector('img')).toBeTruthy();
  for (const text of ['qwen-coder', 'opencode', 'qwen3-coder-480b', 'running']) {
    expect(picker().textContent).toContain(text);
    expect(cards[0]!.textContent?.split(text)).toHaveLength(2);
  }
  expect(cards[1]!.textContent).toContain('Checking @alice');
  expect(cards[1]!.textContent).not.toContain('~abcdef');
  expect(cards[1]!.textContent).toContain('read file');
  expect(cards[1]!.contains(steer())).toBe(true);
  const steps = cards[1]!.querySelector('ol')!;
  expect(steps.getAttribute('aria-label')).toBe('Steps');
  expect(steps.tabIndex).toBe(0);
  expect(steps.contains(cards[1]!.querySelector('.cb-turn-note'))).toBe(false);
  expect(steps.contains(steer())).toBe(false);
  const usage = cards[2]!.querySelector('table')!;
  expect(Array.from(usage.rows, (row) => Array.from(row.cells, (cell) => cell.textContent)))
    .toContainEqual(['Cache Hit', '33.3%']);
  expect(cards[2]!.querySelector('.cb-wb-card-head')?.textContent).toBe('Reported Usage');
  expect(cards[3]!.querySelectorAll('figure')).toHaveLength(1);
  expect(container.textContent).not.toContain('DevTools');
});

it('charts calls and measured tool time independently and leaves unknown usage unset', async () => {
  const step = { time: '10:01', kind: 'tool' as const, status: 'done' as const, detail: '' };
  await mount([{
    ...running,
    events: [
      { ...step, label: 'read_file', durationMs: 60 },
      { ...step, label: 'read_file', durationMs: 40 },
      { ...step, label: 'build', durationMs: 2500 },
      { ...step, label: 'test' },
      { ...step, kind: 'thought', label: 'plan', durationMs: 500 },
    ],
    usage: { inputTokens: 0, cachedInputTokens: 0, outputTokens: 2, reasoningTokens: 0 },
  }]);
  const charts = container.querySelectorAll('[data-runs-card="summary"] figure');
  expect(charts).toHaveLength(2);
  expect(charts[0]!.textContent).toContain('read_file 2, build 1, test 1');
  expect(charts[1]!.textContent).toContain('build 2.5s, read_file 100ms');
  expect(charts[1]!.textContent).not.toContain('test');
  expect(container.querySelector('[data-runs-card="usage"] table')?.textContent).toContain('Cache Hit—');
});

it('jumps to the selected turn’s trigger and output from the turn header', async () => {
  await mount([{ ...runs[0]!, turnId: 'turn', attemptId: 'attempt', triggeredBySeq: 7, producedPostSeq: 9 }]);
  const turn = container.querySelector('[data-runs-card="turn"]')!;
  expect(container.querySelector('[data-runs-card="selector"]')?.textContent).not.toContain('Trigger');
  expect(turn.querySelector('[role="tablist"]')).toBeNull();
  expect(turn.querySelector('.cb-turn-events')).toBeTruthy();
  const links = Array.from(turn.querySelectorAll<HTMLButtonElement>('.cb-wb-card-head button'));
  expect(links.map((button) => button.textContent)).toEqual(['Trigger #7', 'Output #9']);
  await click(links[0]!);
  expect(container.querySelector('output')?.textContent).toBe('7');
  await click(links[1]!);
  expect(container.querySelector('output')?.textContent).toBe('9');
});

it('requires a second click to cancel and preserves the draft on dismissal', async () => {
  await mount([running]);
  await input(steer()!, 'Keep this draft');
  await click(buttons()[1]!);
  expect(buttons().map((b) => b.textContent)).toEqual(['Confirm cancellation']);
  await click(document.body);
  expect(buttons().map((b) => b.textContent)).toEqual(['Steer', 'Cancel']);
  expect(steer()?.value).toBe('Keep this draft');
  await click(buttons()[1]!);
  await act(async () => { buttons()[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  expect(buttons()).toHaveLength(2);
  await click(buttons()[1]!);
  await click(buttons()[0]!);
  expect(picker().textContent).toContain('cancelled');
  expect(steer()).toBeNull();
});

it('shows the reported error without raw frames or steering for a failed turn', async () => {
  await mount([{
    ...running, status: 'failed', events: [], lastFrameSeq: 2,
    summary: JSON.stringify({ error: { message: 'Worker disconnected' } }),
  }]);
  expect(container.querySelector('.cb-turn-activity')?.textContent).toBe('Worker disconnected');
  expect(steer()).toBeNull();
  expect(container.textContent).not.toContain('DevTools');
  expect(container.querySelector('[data-runs-card="usage"]')).toBeNull();
});

it('surfaces the last step error once when there is no turn summary', async () => {
  await mount([{
    ...running, status: 'failed', summary: '',
    events: [
      { time: '10:01', kind: 'tool', label: 'read_file', status: 'error', detail: 'Retrying' },
      { time: '10:02', kind: 'tool', label: 'read_file', status: 'error', detail: 'File unavailable' },
    ],
  }]);
  const activity = container.querySelector('.cb-turn-activity')!;
  expect(activity.firstElementChild?.textContent).toBe('File unavailable');
  expect(activity.textContent?.split('File unavailable')).toHaveLength(2);
  expect(activity.textContent).toContain('Retrying');
});
