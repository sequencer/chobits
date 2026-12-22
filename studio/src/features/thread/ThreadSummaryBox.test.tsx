import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../api/demoData';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import type { Thread } from '../../types/models';
import { ThreadSummaryBox } from './ThreadSummaryBox';

describe('ThreadSummaryBox inline summary agent configurator', () => {
  it('renders a subtle inline agent picker trigger when no summary agent is configured', () => {
    const base = INITIAL_THREADS[0]!;
    const unconfigured: Thread = {
      ...base,
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider
          initialBootstrap={{
            viewer: 'alice@laptop',
            identities: INITIAL_IDENTITIES,
            projects: INITIAL_PROJECTS,
            threads: INITIAL_THREADS,
          }}
        >
          <ThreadSummaryBox thread={unconfigured} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('gl-description-box is-unconfigured');
    expect(html).toContain('gl-summary-agent-btn is-unconfigured');
    expect(html).toContain('选择摘要智能体');
  });

  it('displays selected summary agent only in bottom-right footer button without duplicating in header', () => {
    const configured: Thread = {
      ...INITIAL_THREADS[0]!,
      summaryAgent: 'claude-opus@idc',
      summaryUpdatedAt: '2026-12-11T09:39:44.000Z',
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider
          initialBootstrap={{
            viewer: 'alice@laptop',
            identities: INITIAL_IDENTITIES,
            projects: INITIAL_PROJECTS,
            threads: INITIAL_THREADS,
          }}
        >
          <ThreadSummaryBox thread={configured} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('gl-summary-footer');
    expect(html).toContain('gl-summary-agent-btn is-selected');
    expect(html).toContain('claude-opus');
    // Top header must not render a duplicate agent pill or raw ISO Z string
    const headEnd = html.indexOf('<div class="gl-note-body">');
    const headHtml = html.slice(0, headEnd);
    expect(headHtml).not.toContain('claude-opus');
    expect(headHtml).not.toContain('2026-12-11T09:39:44');
  });
});
