// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import type { CarbonTreemapProps } from '../../components/CarbonCharts';

vi.mock('../../components/CarbonChartsImpl', () => ({
  CarbonTreemapImpl: ({ data }: CarbonTreemapProps) => (
    <div data-testid="carbon-treemap" data-count={data.length} />
  ),
}));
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
const buttons = () => Array.from(container.querySelectorAll<HTMLButtonElement>('.cb-wb-actions-stretch button'));
const click = (el: HTMLElement) => act(async () => el.click());
const input = (el: HTMLInputElement, value: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
});

it('keeps reconciliation drafts and cancel confirmation scoped to their run', async () => {
  const reconciling = runs.slice(0, 2).map((run) => ({
    ...run, status: 'running' as const, deliveryStage: 'reconciling' as const,
  }));
  await mount(reconciling);
  const note = () => container.querySelector<HTMLInputElement>('[id^="agent-run-reconcile-note-"]')!;
  const other = reconciling[0]!;
  await input(note(), 'First run');
  await click(buttons()[0]!);
  expect(note().value).toBe('First run');
  expect(buttons().map((b) => b.textContent)).toEqual(['Confirm cancellation']);
  await click(picker());
  const options = Array.from(container.querySelectorAll<HTMLElement>('[role="option"]'));
  expect(options.map((option) => option.querySelector('.cb-run-status')?.textContent)).toEqual(['running', 'running']);
  await click(options.find((option) => option.textContent?.includes('#' + other.triggeredBySeq))!);
  expect(note().id).toBe('agent-run-reconcile-note-' + other.runId);
  expect(note().value).toBe('');
  expect(buttons().map((b) => b.textContent)).toEqual(['Cancel']);
});

it('shows the selected identity once, with one percentage-based summary below the live turn', async () => {
  await mount([{
    ...running, deliveryStage: 'running', streamPreview: 'Checking @alice@laptop~abcdef',
    usage: { inputTokens: 10, outputTokens: 5, cachedInputTokens: 5, reasoningTokens: 1,
      contextUsedTokens: 12000, contextLimitTokens: 20000, costUsd: 0.42 },
  }]);
  const cards = Array.from(container.querySelectorAll<HTMLElement>('[data-runs-card]'));
  expect(cards.map((card) => card.dataset.runsCard)).toEqual(['selector', 'turn', 'summary']);
  expect(picker().querySelector('img')).toBeTruthy();
  for (const text of ['qwen-coder', 'opencode', 'qwen3-coder-480b', 'running']) {
    expect(picker().textContent).toContain(text);
    expect(cards[0]!.textContent?.split(text)).toHaveLength(2);
  }
  expect(cards[1]!.textContent).toContain('Checking @alice');
  expect(cards[1]!.textContent).not.toContain('~abcdef');
  expect(cards[1]!.textContent).toContain('read file');
  expect(container.querySelector('[id^="agent-run-steer-"]')).toBeNull();
  expect(buttons().map((b) => b.textContent)).toEqual(['Cancel']);
  expect(cards[1]!.contains(buttons()[0]!)).toBe(true);
  const steps = cards[1]!.querySelector('ol')!;
  expect(steps.getAttribute('aria-label')).toBe('Steps');
  expect(steps.tabIndex).toBe(0);
  expect(steps.contains(cards[1]!.querySelector('.cb-turn-note'))).toBe(false);
  expect(steps.contains(buttons()[0]!)).toBe(false);
  const summary = cards[2]!;
  expect(summary.querySelector('.cb-wb-card-head')?.textContent).toBe('Execution Summary');
  expect(summary.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe('60');
  expect(Array.from(summary.querySelectorAll('.cb-run-percent'), (el) => el.textContent))
    .toEqual(['60%', '33.3%', '75%', '5%', '20%']);
  const context = summary.querySelector('button')!;
  expect(document.getElementById(context.getAttribute('aria-describedby')!)?.textContent).toContain('12,000 / 20,000 tokens');
  expect(summary.textContent).not.toMatch(/Cost|\$0.42|Claim latency|Total tool time|Steps|Time by tool|Top Tool Calls/);
  expect(container.textContent).not.toContain('DevTools');
});

it('ranks captured tool call and result tokens by share with tooltips and treemap', async () => {
  const step = { time: '10:01', kind: 'tool' as const, status: 'done' as const, detail: '' };
  await mount([{
    ...running,
    events: [
      { ...step, label: 'read_file', durationMs: 60 },
      { ...step, label: 'read_file', durationMs: 40 },
      { ...step, label: 'build', durationMs: 5 },
    ],
    rawFrames: ['aaaa', 'bbbb', 'a'.repeat(24)].map((result, i) => ({
      frameSeq: i + 1,
      rawJson: JSON.stringify({
        type: 'tool_execution_end',
        toolCallId: String(i),
        toolName: i === 2 ? 'build' : 'read_file',
        result,
      }),
    })),
    usage: { inputTokens: 0, cachedInputTokens: 0, contextUsedTokens: 100 },
  }]);
  const summary = container.querySelector('[data-runs-card="summary"]')!;
  expect(summary.textContent).toContain('Tool call tokens (estimated)');
  expect(summary.textContent).toContain('~8 tokens');
  expect(Array.from(summary.querySelectorAll('li > span:first-child'), (el) => el.textContent))
    .toEqual(['1.build', '2.read_file']);
  const shareButtons = Array.from(summary.querySelectorAll<HTMLButtonElement>('.cb-run-tool-share'));
  expect(shareButtons.map((btn) => btn.textContent)).toEqual(['75%', '25%']);
  const buildTip = document.getElementById(shareButtons[0]!.getAttribute('aria-describedby')!)?.textContent;
  expect(buildTip).toContain('~6 tokens (call 0 / result 6) · 1x');
  const readTip = document.getElementById(shareButtons[1]!.getAttribute('aria-describedby')!)?.textContent;
  expect(readTip).toContain('~2 tokens (call 0 / result 2) · 2x');
  expect(summary.textContent).not.toMatch(/Cache reuse|Context used|Token distribution|bbbb/);
});

it('renders the treemap for single-tool agy PTY runs using untruncated byte annotations', async () => {
  await mount([{
    ...running,
    harness: 'agy',
    usage: undefined,
    rawFrames: [
      {
        frameSeq: 1,
        rawJson: JSON.stringify({
          step_index: 1,
          type: 'PLANNER_RESPONSE',
          tool_calls: [{ name: 'read_file', args: { Path: 'src/app.ts' } }],
        }),
      },
      {
        frameSeq: 2,
        rawJson: JSON.stringify({
          step_index: 2,
          type: 'GENERIC',
          content: 'preview',
          untruncated_content_bytes: 4000,
        }),
      },
    ],
  }]);
  const summary = container.querySelector('[data-runs-card="summary"]')!;
  expect(summary.textContent).toContain('Tool call tokens (estimated)');
  expect(summary.querySelector('figure [aria-hidden="true"]')?.childElementCount).toBeGreaterThan(0);
  const shareBtn = summary.querySelector<HTMLButtonElement>('.cb-run-tool-share')!;
  expect(shareBtn.textContent).toBe('100%');
  const tip = document.getElementById(shareBtn.getAttribute('aria-describedby')!)?.textContent;
  expect(tip).toContain('~1,003 tokens');
});

it('renders the treemap directly from worker usage.toolUsage without requiring rawFrames', async () => {
  await mount([{
    ...running,
    turnId: 't-structured',
    lastFrameSeq: 10,
    rawFrames: undefined,
    usage: {
      inputTokens: 1000,
      outputTokens: 200,
      toolUsage: [
        { name: 'shell (cargo)', calls: 2, callBytes: 80, resultBytes: 7920 },
        { name: 'read_file', calls: 1, callBytes: 40, resultBytes: 1960 },
      ],
    },
  }]);
  const summary = container.querySelector('[data-runs-card="summary"]')!;
  expect(summary.textContent).toContain('Tool call tokens (estimated)');
  expect(summary.textContent).toContain('~2,500 tokens');
  expect(Array.from(summary.querySelectorAll('li > span:first-child'), (el) => el.textContent))
    .toEqual(['1.shell (cargo)', '2.read_file']);
  const shareButtons = Array.from(summary.querySelectorAll<HTMLButtonElement>('.cb-run-tool-share'));
  expect(shareButtons.map((btn) => btn.textContent)).toEqual(['80%', '20%']);
  const cargoTip = document.getElementById(shareButtons[0]!.getAttribute('aria-describedby')!)?.textContent;
  expect(cargoTip).toContain('~2,000 tokens (call 20 / result 1,980) · 2x');
});

it('does not interpret tool arguments or incomplete frame pages as output', async () => {
  await mount([{
    ...running, turnId: 't', lastFrameSeq: 2, usage: undefined,
    rawFrames: [{ frameSeq: 1, rawJson: JSON.stringify({ type: 'tool_execution_end', toolName: 'read', result: 'content' }) }],
  }]);
  const summary = container.querySelector('[data-runs-card="summary"]')!;
  expect(summary.textContent).toContain('Duration');
  expect(summary.querySelector('figure')).toBeNull();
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

it('requires a second click to cancel and dismisses on outside click or Escape', async () => {
  await mount([running]);
  expect(container.querySelector('[id^="agent-run-steer-"]')).toBeNull();
  expect(buttons().map((b) => b.textContent)).toEqual(['Cancel']);
  await click(buttons()[0]!);
  expect(buttons().map((b) => b.textContent)).toEqual(['Confirm cancellation']);
  await click(document.body);
  expect(buttons().map((b) => b.textContent)).toEqual(['Cancel']);
  await click(buttons()[0]!);
  expect(buttons().map((b) => b.textContent)).toEqual(['Confirm cancellation']);
  await act(async () => { buttons()[0]!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  expect(buttons().map((b) => b.textContent)).toEqual(['Cancel']);
  await click(buttons()[0]!);
  await click(buttons()[0]!);
  expect(picker().textContent).toContain('cancelled');
  expect(buttons()).toHaveLength(0);
});

it('shows the reported error without raw frames or cancel controls for a failed turn', async () => {
  await mount([{
    ...running, status: 'failed', events: [], lastFrameSeq: 2,
    summary: JSON.stringify({ error: { message: 'Worker disconnected' } }),
  }]);
  expect(container.querySelector('.cb-turn-activity')?.textContent).toBe('Worker disconnected');
  expect(buttons()).toHaveLength(0);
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
  const items = Array.from(activity.querySelectorAll('.cb-turn-events > li'));
  expect(items.map((el) => el.textContent)).toEqual([
    expect.stringContaining('Retrying'),
    expect.not.stringContaining('Retrying'),
  ]);
  expect(items[0]?.textContent).toContain('10:01');
  expect(items[1]?.textContent).toContain('10:02');
});

it('renders current turn events oldest-first and keeps scrolled to the newest message at the bottom', async () => {
  const initialRun: ThreadRunItem = {
    ...running,
    status: 'running',
    summary: '',
    events: [
      { id: 'ev-1', time: '10:01', kind: 'thought', label: 'First thought', status: 'done', detail: 'Step one' },
      { id: 'ev-2', time: '10:02', kind: 'tool', label: 'run_tests', status: 'done', detail: 'Step two' },
    ],
  };
  document.body.appendChild(container);
  root = createRoot(container);
  const renderWithRun = (run: ThreadRunItem) => act(async () => {
    root.render(
      <I18nProvider>
        <StudioProvider initialBootstrap={{
          viewer: base.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS,
          threads: [{ ...base, items: [initialRun] }], preferences: { locale: 'en' },
        }}>
          <StudioFeatureFlags><AgentRunsSidebar thread={{ ...base, items: [run] }} /></StudioFeatureFlags>
        </StudioProvider>
      </I18nProvider>,
    );
  });

  await renderWithRun(initialRun);
  const list = container.querySelector<HTMLOListElement>('.cb-turn-events')!;
  expect(Array.from(list.querySelectorAll('li'), (li) => li.textContent)).toEqual([
    expect.stringContaining('First thought'),
    expect.stringContaining('run tests'),
  ]);

  let scrollHeight = 400;
  Object.defineProperty(list, 'scrollHeight', { configurable: true, get: () => scrollHeight });
  Object.defineProperty(list, 'clientHeight', { configurable: true, get: () => 160 });
  list.scrollTop = 240;

  scrollHeight = 560;
  await renderWithRun({
    ...initialRun,
    events: [
      ...initialRun.events,
      { id: 'ev-3', time: '10:03', kind: 'response', label: 'Final reply', status: 'running', detail: 'Step three' },
    ],
  });
  expect(container.querySelector('.cb-turn-events')).toBe(list);
  expect(Array.from(list.querySelectorAll('li'), (li) => li.textContent)).toEqual([
    expect.stringContaining('First thought'),
    expect.stringContaining('run tests'),
    expect.stringContaining('Final reply'),
  ]);
  expect(list.scrollTop).toBe(560);
});

it('renders output links for every reply published by a run', async () => {
  await mount([{
    ...runs[0]!,
    turnId: 'turn',
    attemptId: 'attempt',
    triggeredBySeq: 5,
    status: 'completed',
    producedPostSeq: 8,
    producedPostSeqs: [6, 8, 9],
  }]);
  const turn = container.querySelector('[data-runs-card="turn"]')!;
  const links = Array.from(turn.querySelectorAll<HTMLButtonElement>('.cb-wb-card-head button'));
  expect(links.map((b) => b.textContent)).toEqual(['Trigger #5', 'Output #6', 'Output #8', 'Output #9']);
  await click(links[3]!);
  expect(container.querySelector('output')?.textContent).toBe('9');
});
