import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_MAIL_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { Composer } from './Composer';
import { ThreadTimeline } from './ThreadTimeline';

const TEST_BOOTSTRAP = {
  viewer: 'alice@laptop',
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
  mailHolds: INITIAL_MAIL_HOLDS,
};

describe('ThreadTimeline & Composer chromeless UX', () => {
  it('renders Thread #42 with Discord-clear continuous flow and promotes post #6 leading quote to an under-avatar reference elbow', () => {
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
    // Post #6 in th-42 begins with `> @codex-5.3@laptop (#2) 写道：` and replies non-adjacently to #2 -> promoted to reference elbow!
    expect(html).toContain('dl-ref-row is-first-ref');
    expect(html).toContain('#2');
    // Continuous replies (#2 -> #3 -> #4 -> #5 and #6 -> #7) render Connected Avatar Spine (`has-adj-reply-below` + `dl-adj-pill`) without Reddit pagination buttons
    expect(html).not.toContain('rd-continue-btn');
    expect(html).toContain('has-adj-reply-below');
    expect(html).toContain('is-adj-reply');
    expect(html).toContain('dl-adj-pill');
    // Silent Docked Composer renders spine-aligned capsule with 0 idle wake chrome
    expect(html).toContain('dl-composer-wrap sc-dock-outer');
    expect(html).toContain('class="sc-capsule"');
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
});
