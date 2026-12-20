import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../api/demoData';
import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import type { Attachment } from '../types/models';
import { extractEmbeddedBlobShas } from './blobUri';
import { MarkdownBody } from './markdownLite';

function renderBody(text: string, attachments?: readonly Attachment[]): string {
  return renderToStaticMarkup(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES }}>
        <MarkdownBody
          text={text}
          attachments={attachments}
          onOpenFile={vi.fn()}
          onJumpSeq={vi.fn()}
        />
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

  it('renders misaka-blob:// and https:// images while blocking unsafe schemes and unattached blobs', () => {
    const allowedSha = 'a'.repeat(64);
    const spoofedSha = 'b'.repeat(64);
    const attachments: Attachment[] = [
      {
        name: 'chart.png',
        uri: `misaka-blob://sha256/${allowedSha}/chart.png`,
        path: 'chart.png',
        size: '12 KB',
        kind: 'image',
        isText: false,
      },
    ];

    const md = [
      `BlobImg: ![Chart](misaka-blob://sha256/${allowedSha}/chart.png "Quarterly")`,
      `Spoofed: ![Spoof](misaka-blob://sha256/${spoofedSha}/evil.png)`,
      'ExternalHttps: ![Ext](https://cdn.example.com/pic.png)',
      'BlockedHttp: ![Http](http://cdn.example.com/pic.png)',
      'BlockedFile: ![Local](file:///tmp/secret.png)',
      'BlockedAbs: ![Abs](/home/user/secret.png)',
      'BlockedJs: ![Js](javascript:alert(1))',
      `BlobLink: [Download chart](misaka-blob://sha256/${allowedSha}/chart.png)`,
      `BareBlob: misaka-blob://sha256/${allowedSha}/chart.png.`,
      `CodeImg: \`![NotRendered](misaka-blob://sha256/${allowedSha}/chart.png)\``,
    ].join('\n');

    const html = renderBody(md, attachments);
    expect(html).toContain(`src="/fed/v1/blobs/${allowedSha}"`);
    expect(html).toContain('alt="Chart"');
    expect(html).toContain('title="Quarterly"');
    expect(html).toContain('src="https://cdn.example.com/pic.png"');
    expect(html).toContain('referrerPolicy="no-referrer"');
    expect(html).not.toContain(`/fed/v1/blobs/${spoofedSha}`);
    expect(html).not.toContain('http://cdn.example.com/pic.png"');
    expect(html).not.toContain('src="file://');
    expect(html).not.toContain('src="/home/user');
    expect(html).not.toContain('src="javascript:');
    expect(html).toContain(`href="/fed/v1/blobs/${allowedSha}"`);
    expect(html).toContain('Download chart');
    expect(html).toContain(`<code class="md-inline-code">![NotRendered](misaka-blob://sha256/${allowedSha}/chart.png)</code>`);
  });

  it('extractEmbeddedBlobShas skips code blocks and inline code', () => {
    const shaA = 'a'.repeat(64);
    const shaB = 'b'.repeat(64);
    const shaC = 'c'.repeat(64);
    const md = [
      `![ok](misaka-blob://sha256/${shaA}/a.png)`,
      `\`![inline](misaka-blob://sha256/${shaB}/b.png)\``,
      '```md',
      `![fenced](misaka-blob://sha256/${shaC}/c.png)`,
      '```',
    ].join('\n');
    const embedded = extractEmbeddedBlobShas(md);
    expect(embedded.has(shaA)).toBe(true);
    expect(embedded.has(shaB)).toBe(false);
    expect(embedded.has(shaC)).toBe(false);
  });
});
