// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import {
  AUTO_SUMMARY_COOLDOWN_MS,
  AUTO_SUMMARY_IDLE_MS,
  AUTO_SUMMARY_SETTLE_MS,
  computeAutoSummaryDelayMs,
  computeSummaryRefreshAnchor,
  getAutoSummaryPreference,
  resolveEffectiveSummaryAgent,
  setAutoSummaryPreference,
} from '../../lib/threadSummaryController';
import type { ExecutionGateHold, Thread } from '../../types/models';
import { ThreadSummaryBox } from './ThreadSummaryBox';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const TEST_BOOTSTRAP = {
  viewer: 'alice@laptop',
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
};

let container: HTMLDivElement | null = null;
let root: Root | null = null;

async function mountSummary(thread: Thread) {
  if (root) {
    await act(async () => root!.unmount());
    root = null;
  }
  container?.remove();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadSummaryBox thread={thread} />
        </StudioProvider>
      </I18nProvider>,
    );
  });
  return container;
}

const click = (el: HTMLElement) => act(async () => el.click());

afterEach(async () => {
  if (root) {
    await act(async () => root!.unmount());
    root = null;
  }
  container?.remove();
  container = null;
  localStorage.clear();
});

describe('ThreadSummaryBox zero-config /btw auto-summary', () => {
  it('defaults to collapsed and expands or collapses on toggle click', async () => {
    const thread: Thread = {
      ...INITIAL_THREADS[0]!,
      summary: 'Key agreement: default collapsed summary.',
    };
    const el = await mountSummary(thread);
    const box = el.querySelector('.cb-summary-box')!;
    const toggle = el.querySelector<HTMLButtonElement>('.cb-summary-toggle')!;

    expect(box.classList.contains('is-collapsed')).toBe(true);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(el.querySelector('.cb-summary-body')).toBeNull();
    expect(el.textContent).not.toContain('Key agreement: default collapsed summary.');

    await click(toggle);
    expect(box.classList.contains('is-collapsed')).toBe(false);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(el.querySelector('.cb-summary-body')?.textContent).toContain('Key agreement: default collapsed summary.');

    await click(toggle);
    expect(box.classList.contains('is-collapsed')).toBe(true);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(el.querySelector('.cb-summary-body')).toBeNull();
  });

  it('expands into edit mode when clicking Edit while collapsed and exits edit on collapse', async () => {
    const thread: Thread = {
      ...INITIAL_THREADS[0]!,
      summary: 'Existing context',
    };
    const el = await mountSummary(thread);
    const toggle = el.querySelector<HTMLButtonElement>('.cb-summary-toggle')!;
    const editBtn = el.querySelector<HTMLButtonElement>('button[aria-pressed]')!;

    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    await click(editBtn);

    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(editBtn.getAttribute('aria-pressed')).toBe('true');
    expect(el.querySelector('.cb-summary-editor')).not.toBeNull();

    await click(toggle);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(editBtn.getAttribute('aria-pressed')).toBe('false');
    expect(el.querySelector('.cb-summary-editor')).toBeNull();
  });

  it('automatically enables Auto (/btw) summary mode when summaryAgent is null without manual setup', async () => {
    const base = INITIAL_THREADS[0]!;
    const autoThread: Thread = {
      ...base,
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
      summaryPostSeq: 0,
    };

    const el = await mountSummary(autoThread);
    const html = el.innerHTML;

    expect(html).not.toContain('is-unconfigured');
    expect(html).toContain('cb-summary-box');
    expect(html).toContain('cb-summary-agent-trigger is-selected is-auto');
    expect(html).toContain('自动');
    expect(el.querySelector('.cb-summary-empty')).toBeNull();

    await click(el.querySelector<HTMLButtonElement>('.cb-summary-toggle')!);
    expect(el.querySelector('.cb-summary-empty')).not.toBeNull();
  });

  it('shows the pinned agent in the summary header without metadata or a footer', async () => {
    const configured: Thread = {
      ...INITIAL_THREADS[0]!,
      summaryAgent: 'claude-opus@idc',
      summaryUpdatedAt: '2026-12-11T09:39:44.000Z',
    };

    const el = await mountSummary(configured);
    expect(el.querySelector('.cb-summary-body')).toBeNull();

    await click(el.querySelector<HTMLButtonElement>('.cb-summary-toggle')!);
    const html = el.innerHTML;

    expect(html).not.toContain('cb-summary-footer');
    expect(html).toContain('cb-summary-agent-trigger is-selected');
    expect(html).toContain('claude-opus');
    const bodyStart = html.indexOf('class="cb-summary-body"');
    expect(bodyStart).toBeGreaterThan(0);
    const headHtml = html.slice(0, bodyStart);
    expect(headHtml).toContain('claude-opus');
    expect(headHtml).not.toContain('cb-summary-badge');
    expect(headHtml).not.toContain('2026-12-11T09:39:44');
  });

  it('shows the current summary event and time only while the refresh is running', async () => {
    const mountStatus = async (status: 'running' | 'completed') => {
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
      return mountSummary(thread);
    };

    const active = await mountStatus('running');
    expect(active.textContent).toContain('10:00:05 · Reviewing: open questions');
    expect(active.textContent).not.toContain('Previous summary');
    expect(active.textContent).not.toContain('Previous event');

    await click(active.querySelector<HTMLButtonElement>('.cb-summary-toggle')!);
    expect(active.textContent).toContain('Previous summary');

    const completed = await mountStatus('completed');
    expect(completed.querySelector('.cb-summary-progress')).toBeNull();
  });

  it('resolves the first mentioned active agent and waits for running turns / holds to settle', () => {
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

  it('resolves workspace links in summary strictly from committed summaryAuthor and keeps remote/unknown authors inert', async () => {
    const base = INITIAL_THREADS[0]!;
    const renderExpandedSummary = async (summaryAuthor: string | null) => {
      const el = await mountSummary({
        ...base,
        summaryAgent: 'codex@laptop',
        summaryAuthor,
        summary: 'Inspect file:///src/lib.rs next.',
      });
      await click(el.querySelector<HTMLButtonElement>('.cb-summary-toggle')!);
      return el;
    };

    // Same-site committed author -> actionable button (never a navigable file: href).
    const sameSiteEl = await renderExpandedSummary('alice@laptop');
    expect(sameSiteEl.innerHTML).toContain('src/lib.rs');
    expect(sameSiteEl.querySelector('[role="button"][data-workspace-path="src/lib.rs"]')).not.toBeNull();
    expect(sameSiteEl.innerHTML).not.toContain('href="file:');

    // Remote committed author -> inert text even though summaryAgent is local.
    const remoteEl = await renderExpandedSummary('bob@idc');
    expect(remoteEl.innerHTML).toContain('src/lib.rs');
    expect(remoteEl.querySelector('[role="button"][data-workspace-path="src/lib.rs"]')).toBeNull();
    expect(remoteEl.innerHTML).not.toContain('href="file:');

    // Unknown/null committed author -> fail closed as inert text (never guesses summaryAgent).
    const unknownEl = await renderExpandedSummary(null);
    expect(unknownEl.innerHTML).toContain('src/lib.rs');
    expect(unknownEl.querySelector('[role="button"][data-workspace-path="src/lib.rs"]')).toBeNull();
    expect(unknownEl.innerHTML).not.toContain('href="file:');
  });

  it('toggles the auto-summary opt-out switch and persists preference per viewer', async () => {
    const thread: Thread = {
      ...INITIAL_THREADS[0]!,
      summary: 'Existing concise summary.',
    };
    const el = await mountSummary(thread);
    const toggleSwitch = el.querySelector<HTMLButtonElement>('button[role="switch"]')!;
    expect(toggleSwitch).not.toBeNull();
    expect(toggleSwitch.getAttribute('aria-checked')).toBe('true');
    expect(getAutoSummaryPreference('alice@laptop')).toBe(true);

    await click(toggleSwitch);
    expect(toggleSwitch.getAttribute('aria-checked')).toBe('false');
    expect(getAutoSummaryPreference('alice@laptop')).toBe(false);

    await click(toggleSwitch);
    expect(toggleSwitch.getAttribute('aria-checked')).toBe('true');
    expect(getAutoSummaryPreference('alice@laptop')).toBe(true);

    await act(async () => setAutoSummaryPreference('alice@laptop', false));
    expect(getAutoSummaryPreference('alice@laptop')).toBe(false);
  });

  it('applies delta, idle, cooldown, and lazy expand/away gates to subsequent auto-summaries', () => {
    const now = Date.parse('2026-12-30T12:00:00.000Z');
    const makePost = (seq: number, body: string, createdAt: string, author = 'alice@laptop') => ({
      type: 'post' as const,
      id: `p-${seq}`,
      seq,
      author,
      createdAt,
      inReplyTo: null,
      body,
      mentions: [],
      attachments: [],
      triggeredRuns: [],
    });
    const agentAddr = INITIAL_IDENTITIES.find((id) => id.kind === 'agent')!.address;
    const base: Thread = {
      ...INITIAL_THREADS[0]!,
      summary: 'Existing 2-sentence summary.',
      summaryPostSeq: 1,
      summaryUpdatedAt: '2026-12-30T11:50:00.000Z',
      items: [
        makePost(1, 'Initial question', '2026-12-30T11:45:00.000Z', agentAddr),
        makePost(2, 'ok', '2026-12-30T11:59:30.000Z'),
      ],
    };

    // Only 1 short uncovered post -> delta gate blocks refresh
    expect(computeSummaryRefreshAnchor(base, INITIAL_IDENTITIES)).toBeNull();

    // 1 long uncovered post (>= 400 chars) -> passes delta gate
    const longDelta: Thread = {
      ...base,
      items: [
        makePost(1, 'Initial question', '2026-12-30T11:45:00.000Z', agentAddr),
        makePost(2, 'x'.repeat(420), '2026-12-30T11:59:30.000Z'),
      ],
    };
    expect(computeSummaryRefreshAnchor(longDelta, INITIAL_IDENTITIES)).toBe(2);

    // 3 short uncovered posts -> passes delta gate (Codex 3-turn threshold)
    const threePosts: Thread = {
      ...base,
      items: [
        makePost(1, 'Initial question', '2026-12-30T11:45:00.000Z', agentAddr),
        makePost(2, 'step 1', '2026-12-30T11:58:00.000Z'),
        makePost(3, 'step 2', '2026-12-30T11:59:00.000Z'),
        makePost(4, 'step 3', '2026-12-30T11:59:30.000Z'),
      ],
    };
    expect(computeSummaryRefreshAnchor(threePosts, INITIAL_IDENTITIES)).toBe(4);

    // Active thread (last post 30s ago) -> waits remaining 2m30s of 3m idle window
    expect(computeAutoSummaryDelayMs(threePosts, { nowMs: now })).toBe(AUTO_SUMMARY_IDLE_MS - 30_000);

    // Expanded summary box or away >= 3m -> refreshes after settle (past 5m cooldown)
    expect(computeAutoSummaryDelayMs(threePosts, { nowMs: now, isExpanded: true })).toBe(AUTO_SUMMARY_SETTLE_MS);
    expect(computeAutoSummaryDelayMs(threePosts, { nowMs: now, awayMs: AUTO_SUMMARY_IDLE_MS })).toBe(AUTO_SUMMARY_SETTLE_MS);

    // Within 5m cooldown -> defers at least until cooldown ends even if expanded
    const recentlyUpdated: Thread = {
      ...threePosts,
      summaryUpdatedAt: '2026-12-30T11:58:00.000Z',
    };
    expect(computeAutoSummaryDelayMs(recentlyUpdated, { nowMs: now, isExpanded: true })).toBe(
      AUTO_SUMMARY_COOLDOWN_MS - 120_000,
    );

    // Long-idle stale thread (last post 10m ago, past cooldown) -> refreshes promptly on open
    const staleIdle: Thread = {
      ...threePosts,
      items: [
        makePost(1, 'Initial question', '2026-12-30T11:40:00.000Z', agentAddr),
        makePost(2, 'step 1', '2026-12-30T11:45:00.000Z'),
        makePost(3, 'step 2', '2026-12-30T11:48:00.000Z'),
        makePost(4, 'step 3', '2026-12-30T11:50:00.000Z'),
      ],
    };
    expect(computeAutoSummaryDelayMs(staleIdle, { nowMs: now })).toBe(AUTO_SUMMARY_SETTLE_MS);
  });
});
