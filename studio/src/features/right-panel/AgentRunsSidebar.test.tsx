// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { AgentRunsSidebar } from './AgentRunsSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('keeps a reconciliation note scoped to its run', async () => {
  const base = INITIAL_THREADS[0]!;
  const runs = base.items.filter((item) => item.type === 'run').slice(0, 2)
    .map((run) => ({ ...run, status: 'running' as const, deliveryStage: 'reconciling' as const }));
  const thread = { ...base, items: runs };
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  const note = () => container.querySelector<HTMLInputElement>('[id^="agent-run-reconcile-note-"]')!;
  try {
    await act(async () => {
      root.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{
            viewer: base.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread],
          }}>
            <AgentRunsSidebar thread={thread} />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    const picker = container.querySelector<HTMLSelectElement>('select')!;
    const other = runs.find((run) => run.runId !== picker.value)!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(note(), 'First run');
      note().dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(note().value).toBe('First run');
    await act(async () => {
      picker.value = other.runId;
      picker.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(note().id).toBe('agent-run-reconcile-note-' + other.runId);
    expect(note().value).toBe('');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
