// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import { I18nProvider } from '../i18n';
import { apiThreadWorkers } from '../api/httpClient';
import { WorkerUsage, WorkerUsageRow } from './WorkerUsage';

vi.mock('../api/httpClient', () => ({ apiThreadWorkers: vi.fn() }));

it('shows available capacity and hides expired worker samples', () => {
  const entry = {
    address: 'codex@peer',
    resources: {
      cpuUsagePct: 42, memoryUsagePct: 60, diskUsagePct: 82,
      diskAvailableBytes: 2 ** 31, memoryAvailableBytes: 2 ** 30, sampledAt: new Date(0).toISOString(),
    },
  };
  const render = (now: number) => renderToStaticMarkup(
    <I18nProvider><WorkerUsageRow entry={entry} now={now} /></I18nProvider>,
  );
  const fresh = render(29000);
  for (const text of ['codex@peer', '42%', '60%', '82%', '1.0 GiB', '2.0 GiB']) expect(fresh).toContain(text);
  expect(render(30000)).not.toContain('42%');
});

it('clears rows after lost access and cancels polling on unmount', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const host = document.createElement('div');
  const root = createRoot(host);
  const request = vi.mocked(apiThreadWorkers);
  request.mockResolvedValueOnce([{ address: 'codex@peer' }]).mockRejectedValueOnce(new Error('403'));
  try {
    await act(async () => root.render(<I18nProvider><WorkerUsage thread="topic" query="" /></I18nProvider>));
    expect(host.textContent).toContain('codex@peer');
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(host.textContent).not.toContain('codex@peer');
    expect(host.querySelector('[role="status"]')).toBeTruthy();
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
  expect(request.mock.calls[0]?.[1]?.aborted).toBe(true);
});
