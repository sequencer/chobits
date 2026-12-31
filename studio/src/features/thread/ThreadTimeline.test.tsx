import type { ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { StudioContext, useStudio } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { Composer } from './Composer';
import { ThreadTimeline } from './ThreadTimeline';

function WithFocusedSeq({ seq, children }: { seq: number; children: ReactNode }) {
  const ctx = useStudio();
  return (
    <StudioContext.Provider value={{ ...ctx, threadFocusSeq: seq }}>
      {children}
    </StudioContext.Provider>
  );
}

const TEST_BOOTSTRAP = {
  viewer: 'alice@laptop',
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
  executionHolds: INITIAL_EXECUTION_HOLDS,
};

describe('ThreadTimeline & Composer Carbon UX', () => {
  it('keeps harness errors visible in conversation after a run stops', () => {
    const base = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const thread = { ...base, items: [...base.items, {
      type: 'run' as const, id: 'failed-run', runId: 'failed-run', agent: 'agy@laptop',
      triggeredBySeq: 1, status: 'failed' as const, startedAt: '', duration: '1s',
      summary: 'RESOURCE_EXHAUSTED: quota exceeded', events: [],
    }] };
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadTimeline thread={thread} />
        </StudioProvider>
      </I18nProvider>,
    );
    expect(html).toContain('RESOURCE_EXHAUSTED: quota exceeded');
  });

  it('renders Thread #42 with continuous Carbon stream, reference elbow, adjacent reply spine, and docked composer', () => {
    const thread42 = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadTimeline thread={thread42} />
          <Composer thread={thread42} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('class="dl-stream"');
    expect(html).toContain('data-devtools-chat-root="true"');
    expect(html).toContain('data-devtools-post-seq=');
    // Post #6 in th-42 promotes its leading quote to an under-avatar reference elbow
    expect(html).toContain('dl-ref-row is-first-ref');
    expect(html).toContain('#2');
    // Continuous replies render Connected Avatar Spine
    expect(html).toContain('has-adj-reply-below');
    expect(html).toContain('is-adj-reply');
    expect(html).toContain('dl-adj-pill');
    // Docked Carbon composer structure
    expect(html).toContain('dl-composer-wrap sc-dock-outer');
    expect(html).toContain('class="sc-capsule"');
    expect(html).toContain('class="gl-editor-body"');
    // Post actions expose Reply without a standalone Quote button
    expect(html).toContain('aria-label="回复 (双击空白处回复)"');
    expect(html).not.toContain('引用回复');
    expect(html).not.toContain('Quote reply');
  });

  it('renders Thread #58 high-fan-out and 14-level chain demo with middle fold, collapsed-origin elbows, downstream refs, and coalescing', () => {
    const thread58 = INITIAL_THREADS.find((t) => t.id === 'th-58')!;
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <ThreadTimeline thread={thread58} />
          <Composer thread={thread58} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('dl-collapsed-break');
    expect(html).toContain('is-collapsed-origin');
    expect(html).toContain('is-same-speaker');
    expect(html).toContain('dl-downstream');
    expect(html).toContain('is-mid-ref');
  });

  it('replaces main thread stream in-place with centralized reply chain and morphs composer into right-side exit button', () => {
    const thread58 = INITIAL_THREADS.find((t) => t.id === 'th-58')!;
    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <WithFocusedSeq seq={17}>
            <ThreadTimeline thread={thread58} />
            <Composer thread={thread58} />
          </WithFocusedSeq>
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('is-central-chain');
    expect(html).toContain('cb-chain-gap');
    expect(html).toContain('dl-composer-wrap sc-dock-outer is-chain-mode');
    expect(html).toContain('cb-chain-exit-btn');
    expect(html).toContain('2xl');
    expect(html).not.toContain('cds--side-panel');
    expect(html).not.toContain('cds--modal');
  });
});
