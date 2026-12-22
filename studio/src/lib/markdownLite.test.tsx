import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../api/demoData';
import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import { MarkdownBody } from './markdownLite';

function renderBody(text: string): string {
  return renderToStaticMarkup(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES }}>
        <MarkdownBody text={text} onOpenFile={vi.fn()} onJumpSeq={vi.fn()} />
      </StudioProvider>
    </I18nProvider>,
  );
}

describe('MarkdownBody GFM rendering', () => {
  it('renders headings, ordered lists, task lists, tables, and external links without turning #42 into a heading', () => {
    const md = [
      '# Section Title',
      '',
      'See thread post #42 for context and [docs](https://example.com/spec).',
      '',
      '1. First ordered item',
      '2. Second ordered item',
      '',
      '- [x] Completed task',
      '- [ ] Pending task',
      '',
      '| Component | Status |',
      '| --- | --- |',
      '| `cache_ctrl.sv` | **Ready** |',
    ].join('\n');

    const html = renderBody(md);
    expect(html).toContain('<h1>Section Title</h1>');
    expect(html).toContain('href="#post-42"');
    expect(html).not.toContain('<h1>42');
    expect(html).toContain('<a href="https://example.com/spec"');
    expect(html).toContain('<ol>');
    expect(html).toContain('<li>First ordered item</li>');
    expect(html).toContain('class="md-task-item"');
    expect(html).toContain('<table>');
    expect(html).toContain('<th>Component</th>');
    expect(html).toContain('<strong>Ready</strong>');
  });

  it('renders fenced code blocks, italic, strikethrough, and misaka-file chips', () => {
    const md = [
      'Inspect misaka-file://rtl/cache_ctrl.sv for ~~old~~ *new* logic:',
      '',
      '```systemverilog',
      'module top; endmodule',
      '```',
    ].join('\n');

    const html = renderBody(md);
    expect(html).toContain('misaka-file://rtl/cache_ctrl.sv');
    expect(html).toContain('<del>old</del>');
    expect(html).toContain('<em>new</em>');
    expect(html).toContain('class="shiki-code-block"');
    expect(html).toContain('data-lang="systemverilog"');
  });

  it('prettifies v2 @name@site~uuid, deleted sentinels, @name@site, and unique bare @name mentions without exposing UUIDs', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const md = [
      `Hi @alice@laptop~${uuid}, check @codex-5.3@laptop and unique @bob.`,
      `Keep email test@example.com plain, keep ~~@alice@laptop~${uuid}~~ strikethrough handled,`,
      `render @deleted@laptop~${uuid} as deleted account,`,
      `and strip UUID in \`alice@laptop~${uuid}\`.`,
    ].join('\n');

    const html = renderBody(md);
    const visibleText = html.replace(/<[^>]+>/g, '');
    expect(visibleText).not.toContain(uuid);
    expect(html).toContain('gl-mention-chip');
    expect(html).toContain('<span class="id-name">alice</span>');
    expect(html).toContain('<span class="id-site">@laptop</span>');
    expect(html).toContain('<span class="id-name">codex-5.3</span>');
    expect(html).toContain('<span class="id-name">bob</span>');
    expect(html).toContain('Deleted Account');
    expect(html).toContain('<del>');
    expect(html).toContain('test@example.com');
    expect(html).toContain('<code class="md-inline-code">alice@laptop</code>');
  });
});
