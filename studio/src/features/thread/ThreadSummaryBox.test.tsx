import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import {
  computeSummaryRefreshAnchor,
  resolveEffectiveSummaryAgent,
} from '../../lib/threadSummaryController';
import type { ExecutionGateHold, Thread } from '../../types/models';
import { ThreadSummaryBox } from './ThreadSummaryBox';

const TEST_BOOTSTRAP = {
  viewer: 'alice@laptop',
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
};

describe('ThreadSummaryBox zero-config /btw auto-summary', () => {
  it('automatically enables Auto (/btw) summary mode when summaryAgent is null without manual setup', () => {
    const base = INITIAL_THREADS[0]!;
    const autoThread: Thread = {
      ...base,
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
      summaryPostSeq: 0,
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadSummaryBox thread={autoThread} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).not.toContain('is-unconfigured');
    expect(html).toContain('cb-summary-box');
    expect(html).toContain('cb-summary-agent-trigger is-selected is-auto');
    expect(html).toContain('自动');
  });

  it('shows the pinned agent in the summary header without metadata or a footer', () => {
    const configured: Thread = {
      ...INITIAL_THREADS[0]!,
      summaryAgent: 'claude-opus@idc',
      summaryUpdatedAt: '2026-12-11T09:39:44.000Z',
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadSummaryBox thread={configured} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).not.toContain('cb-summary-footer');
    expect(html).toContain('cb-summary-agent-trigger is-selected');
    expect(html).toContain('claude-opus');
    const bodyStart = html.indexOf('<div class="cb-summary-body">');
    expect(bodyStart).toBeGreaterThan(0);
    const headHtml = html.slice(0, bodyStart);
    expect(headHtml).toContain('claude-opus');
    expect(headHtml).not.toContain('cb-summary-badge');
    expect(headHtml).not.toContain('2026-12-11T09:39:44');
  });

  it('shows the current summary event and time only while the refresh is running', () => {
    const render = (status: 'running' | 'completed') => {
      const thread: Thread = {
        ...INITIAL_THREADS[0]!,
        summary: 'Previous summary',
        items: [{
          type: 'run', kind: 'summary_refresh', id: 'summary', runId: 'summary', status,
          agent: 'codex-5.3@laptop', triggeredBySeq: 0, startedAt: '10:00:00', summary: '', duration: '',
          events: [
            { kind: 'tool', status: 'done', time: '10:00:02', label: 'Previous event', detail: '' },
            { kind: 'thought', status: 'running', time: '10:00:05', label: 'Reviewing', detail: 'open questions' },
          ],
        }],
      };
      return renderToStaticMarkup(
        <I18nProvider>
          <StudioProvider initialBootstrap={TEST_BOOTSTRAP}><ThreadSummaryBox thread={thread} /></StudioProvider>
        </I18nProvider>,
      );
    };
    const active = render('running');
    expect(active).toContain('10:00:05 · Reviewing: open questions');
    expect(active).toContain('Previous summary');
    expect(active).not.toContain('Previous event');
    expect(render('completed')).not.toContain('cb-summary-progress');
  });

  it('resolves the latest speaking local active agent and waits for running turns / holds to settle', () => {
    const base = INITIAL_THREADS[0]!;
    const resolved = resolveEffectiveSummaryAgent(
      { ...base, summaryAgent: null },
      INITIAL_IDENTITIES,
    );
    expect(resolved.mode).toBe('auto');
    expect(resolved.address).toBeTruthy();

    // Settled thread with uncovered agent post -> triggers refresh anchor at maxPostSeq
    const settledUncovered: Thread = {
      ...base,
      summaryAgent: null,
      summary: '',
      summaryPostSeq: 0,
      items: base.items.map((it) =>
        it.type === 'run' ? { ...it, status: 'completed' } : it,
      ),
    };
    const anchor = computeSummaryRefreshAnchor(
      settledUncovered,
      INITIAL_IDENTITIES,
      [],
    );
    expect(anchor).toBeGreaterThan(0);

    // Once summaryPostSeq covers maxPostSeq -> no redundant side turn
    const covered: Thread = {
      ...settledUncovered,
      summary: 'Goal: fixed',
      summaryPostSeq: anchor!,
    };
    expect(computeSummaryRefreshAnchor(covered, INITIAL_IDENTITIES, [])).toBeNull();

    // Pending Execution Gate hold blocks premature auto-summary
    const pendingHold = {
      id: 'hold-1',
      wakeId: 'w-1',
      homeSite: 'laptop',
      threadId: settledUncovered.id,
      triggerPostSeq: 1,
      targetMembershipId: 'mem-1',
      targetAddress: 'codex@laptop',
      requesterAddress: 'alice@laptop',
      authorizedInputHash: 'sha256:abc',
      permissionCeiling: 'workspace-write',
      payloadPreview: '',
      attachmentPaths: [],
      revision: 1,
      reason: 'test',
      status: 'pending',
      createdAt: '2026-12-25T00:00:00Z',
    } as ExecutionGateHold;
    expect(
      computeSummaryRefreshAnchor(settledUncovered, INITIAL_IDENTITIES, [pendingHold]),
    ).toBeNull();
  });

  it('resolves workspace links in summary strictly from committed summaryAuthor and keeps remote/unknown authors inert', () => {
    const base = INITIAL_THREADS[0]!;
    const renderSummary = (summaryAuthor: string | null) =>
      renderToStaticMarkup(
        <I18nProvider>
          <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
            <ThreadSummaryBox
              thread={{
                ...base,
                summaryAgent: 'codex@laptop',
                summaryAuthor,
                summary: 'Inspect file:///src/lib.rs next.',
              }}
            />
          </StudioProvider>
        </I18nProvider>,
      );

    // Same-site committed author -> actionable button (never a navigable file: href).
    const sameSiteHtml = renderSummary('alice@laptop');
    expect(sameSiteHtml).toContain('src/lib.rs');
    expect(sameSiteHtml).toContain('<button');
    expect(sameSiteHtml).not.toContain('href="file:');

    // Remote committed author -> inert text even though summaryAgent is local.
    const remoteHtml = renderSummary('bob@idc');
    expect(remoteHtml).toContain('src/lib.rs');
    expect(remoteHtml).not.toContain('cb-workspace-link-btn');
    expect(remoteHtml).not.toContain('href="file:');

    // Unknown/null committed author -> fail closed as inert text (never guesses summaryAgent).
    const unknownHtml = renderSummary(null);
    expect(unknownHtml).toContain('src/lib.rs');
    expect(unknownHtml).not.toContain('cb-workspace-link-btn');
    expect(unknownHtml).not.toContain('href="file:');
  });
});
