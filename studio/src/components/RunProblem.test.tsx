import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { I18nProvider } from '../i18n';
import type { ThreadRunItem } from '../types/models';
import { RunProblem } from './RunProblem';

const run: ThreadRunItem = {
  type: 'run', id: 'run-item', runId: 'r-test', agent: 'agent@local', triggeredBySeq: 647,
  status: 'failed', startedAt: '2026-12-27T04:13:36Z', duration: '7m35s', events: [],
  summary: 'This content was flagged for possible cybersecurity risk.',
  failureInfo: { code: 'cyberPolicy', willRetry: false, providerTurnId: 'provider-turn' },
};

function render(patch: Partial<ThreadRunItem> = {}, detailed = false) {
  return renderToStaticMarkup(<I18nProvider><RunProblem run={{ ...run, ...patch }} detailed={detailed} /></I18nProvider>);
}

describe('RunProblem', () => {
  it('keeps the explicit negative retry decision and shows the exact reason in the inspector', () => {
    expect(render()).toContain('cyberPolicy');
    expect(render()).toContain('不会自动重试');
    expect(render()).not.toContain('provider-turn');
    expect(render({}, true)).toContain(run.summary);
    expect(render({}, true)).toContain('provider-turn');
    expect(render({ failureInfo: { code: 'usageLimitExceeded' } })).toContain('用量已达上限');
  });

  it('displays historical and non-Codex failures without interpreting provider HTML or inventing retries', () => {
    const view = render({ kind: 'summary_refresh', failureInfo: undefined, summary: 'invalid model <script>bad()</script>' });
    expect(view).toContain('自动摘要未完成');
    expect(view).toContain('invalid model &lt;script&gt;');
    expect(view).not.toContain('<script>');
    expect(view).not.toContain('重试');
    expect(render({ status: 'running' })).toBe('');
    expect(render({ status: 'completed' })).toBe('');
  });
});
