import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../__tests__/fixtures';
import { StudioProvider } from '../api/studioStore';
import { GfmMarkdown } from '../components/GfmMarkdown';
import { I18nProvider } from '../i18n';
import type { Attachment } from '../types/models';
import { extractEmbeddedBlobShas } from './blobUri';
import { MarkdownBody } from './markdownRenderer';

function renderBody(
  text: string,
  attachments?: readonly Attachment[],
  mode?: 'static' | 'streaming',
  isStreaming?: boolean,
): string {
  return renderToStaticMarkup(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
        <MarkdownBody
          text={text}
          attachments={attachments}
          mode={mode}
          isStreaming={isStreaming}
          onOpenFile={vi.fn()}
          onJumpSeq={vi.fn()}
          onOpenChain={vi.fn()}
        />
      </StudioProvider>
    </I18nProvider>,
  );
}

function renderGfm(text: string, mode?: 'static' | 'streaming'): string {
  return renderToStaticMarkup(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
        <GfmMarkdown text={text} mode={mode} />
      </StudioProvider>
    </I18nProvider>,
  );
}

describe('MarkdownBody Streamdown GFM rendering', () => {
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
    expect(html).toMatch(/<h1[^>]*>Section Title<\/h1>/);
    expect(html).toContain('href="#post-42"');
    expect(html).not.toMatch(/<h1[^>]*>42/);
    expect(html).toContain('href="https://example.com/spec"');
    expect(html).toContain('data-streamdown="ordered-list"');
    expect(html).toMatch(/<li[^>]*>First ordered item<\/li>/);
    expect(html).toContain('md-task-item');
    expect(html).toContain('data-streamdown="table"');
    expect(html).toMatch(/<th[^>]*>Component<\/th>/);
    expect(html).toMatch(/<strong[^>]*>Ready<\/strong>/);
  });

  it('renders fenced code blocks, italic, strikethrough, and chobits-file chips', () => {
    const md = [
      'Inspect chobits-file://rtl/cache_ctrl.sv for ~~old~~ *new* logic:',
      '',
      '```systemverilog',
      'module top; endmodule',
      '```',
    ].join('\n');

    const html = renderBody(md);
    expect(html).toContain('chobits-file://rtl/cache_ctrl.sv');
    expect(html).toContain('<del>old</del>');
    expect(html).toContain('<em>new</em>');
    expect(html).toContain('data-streamdown="code-block"');
    expect(html).toContain('data-language="systemverilog"');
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
    expect(html).toMatch(/<code[^>]*class="md-inline-code"[^>]*>alice@laptop<\/code>/);
    expect(html).not.toContain('mailto:test@example.com');
  });

  it('renders chobits-blob:// and https:// images while blocking unsafe schemes and unattached blobs', () => {
    const allowedSha = 'a'.repeat(64);
    const spoofedSha = 'b'.repeat(64);
    const attachments: Attachment[] = [
      {
        name: 'chart.png',
        uri: `chobits-blob://sha256/${allowedSha}/chart.png`,
        path: 'chart.png',
        size: '12 KB',
        kind: 'image',
        isText: false,
      },
    ];

    const md = [
      `BlobImg: ![Chart](chobits-blob://sha256/${allowedSha}/chart.png "Quarterly")`,
      `Spoofed: ![Spoof](chobits-blob://sha256/${spoofedSha}/evil.png)`,
      'ExternalHttps: ![Ext](https://cdn.example.com/pic.png)',
      'BlockedHttp: ![Http](http://cdn.example.com/pic.png)',
      'BlockedFile: ![Local](file:///tmp/secret.png)',
      'BlockedAbs: ![Abs](/home/user/secret.png)',
      'BlockedJs: ![Js](javascript:alert(1))',
      `BlobLink: [Download chart](chobits-blob://sha256/${allowedSha}/chart.png)`,
      `BareBlob: chobits-blob://sha256/${allowedSha}/chart.png.`,
      `CodeImg: \`![NotRendered](chobits-blob://sha256/${allowedSha}/chart.png)\``,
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
    expect(html).toContain(`![NotRendered](chobits-blob://sha256/${allowedSha}/chart.png)</code>`);
  });

  it('renders KaTeX math, strips raw HTML, and auto-closes incomplete streaming markdown', () => {
    const mathHtml = renderBody('Inline $x^2 + y^2$ and **bold** plus <script>alert(1)</script>.');
    expect(mathHtml).toContain('katex');
    expect(mathHtml).not.toContain('<script>');

    const partialBoldHtml = renderBody('Streaming **unclosed bold', undefined, 'streaming');
    expect(partialBoldHtml).toMatch(/<strong[^>]*>unclosed bold<\/strong>/);

    const partialFenceHtml = renderBody('```rust\nfn main() {}', undefined, 'streaming');
    expect(partialFenceHtml).toContain('data-streamdown="code-block"');
    expect(partialFenceHtml).toContain('data-language="rust"');
  });

  it('blocks direct /fed/v1/blobs/ bypasses, path traversal, and reference-style unsafe images/links while resolving valid reference blobs', () => {
    const allowedSha = 'a'.repeat(64);
    const spoofedSha = 'b'.repeat(64);
    const attachments: Attachment[] = [
      {
        name: 'ok.png',
        uri: `chobits-blob://sha256/${allowedSha}/ok.png`,
        path: 'ok.png',
        size: '4 KB',
        kind: 'image',
        isText: false,
      },
    ];

    const md = [
      `DirectSpoofLink: [steal](/fed/v1/blobs/${spoofedSha})`,
      'TraversalLink: [api](/fed/v1/blobs/../../api/secret)',
      'RefSpoofImg: ![SpoofImg][spoofImg]',
      'RefTraversalImg: ![TravImg][travImg]',
      'RefProtoRelLink: [Phish][protoRel]',
      'RefTelLink: [Call][telRef]',
      'ValidRefImg: ![GoodImg][validBlob]',
      'ValidRefLink: [GoodLink][validBlob]',
      '',
      `[spoofImg]: /fed/v1/blobs/${spoofedSha}`,
      '[travImg]: /fed/v1/blobs/../../api/secret',
      '[protoRel]: //evil.example/phish',
      '[telRef]: tel:+123456789',
      `[validBlob]: chobits-blob://sha256/${allowedSha}/ok.png "Verified"`,
    ].join('\n');

    const html = renderBody(md, attachments);
    expect(html).not.toContain(`src="/fed/v1/blobs/${spoofedSha}`);
    expect(html).not.toContain(`href="/fed/v1/blobs/${spoofedSha}`);
    expect(html).not.toContain('src="/fed/v1/blobs/../../api/secret');
    expect(html).not.toContain('href="/fed/v1/blobs/../../api/secret');
    expect(html).not.toContain('href="//evil.example/phish');
    expect(html).not.toContain('href="tel:+123456789');
    expect(html).toContain(`src="/fed/v1/blobs/${allowedSha}"`);
    expect(html).toContain('title="Verified"');
    expect(html).toContain(`href="/fed/v1/blobs/${allowedSha}"`);
    expect(html).toContain('GoodLink');
  });

  it('preserves rich Markdown, links, inline code, and math inside structured quotes', () => {
    const md = [
      '> @alice@laptop (#3) 写道：',
      '> Check **bold**, [spec](https://example.com/spec), `$x^2$` / $y + 1$, and `@bob` inline code.',
      '>',
      '> Second quoted paragraph with chobits-file://rtl/cache_ctrl.sv.',
    ].join('\n');

    const html = renderBody(md);
    expect(html).toContain('class="dl-inline-quote"');
    expect(html).toContain('data-quoted-seq="3"');
    expect(html).toMatch(/<strong[^>]*>bold<\/strong>/);
    expect(html).toContain('href="https://example.com/spec"');
    expect(html).toContain('katex');
    expect(html).toMatch(/<code[^>]*>@bob<\/code>/);
    expect(html).toContain('chobits-file://rtl/cache_ctrl.sv');
  });

  it('strips ~<uuid> from links, link titles, streaming links, and math in MarkdownBody and GfmMarkdown', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const md = `[alice@laptop~${uuid}](https://example.com "owner alice@laptop~${uuid}") and $x_{\\text{alice@laptop~${uuid}}}$`;

    const staticHtml = renderBody(md);
    expect(staticHtml).not.toContain(uuid);
    expect(staticHtml).toContain('title="owner alice@laptop"');

    const streamingHtml = renderBody(md, undefined, 'streaming', true);
    expect(streamingHtml).not.toContain(uuid);

    const gfmHtml = renderGfm(md);
    expect(gfmHtml).not.toContain(uuid);
    expect(gfmHtml).toContain('title="owner alice@laptop"');
  });

  it('assigns distinct Wiki TOC heading IDs and task-list classes in GfmMarkdown for both static and streaming modes', () => {
    const wikiMd = [
      '# Overview',
      '',
      'Intro text.',
      '',
      '## Architecture',
      '',
      '- [x] Ready',
      '- [ ] Pending',
      '',
      '### Latency Budget',
    ].join('\n');

    for (const mode of ['static', 'streaming'] as const) {
      const html = renderGfm(wikiMd, mode);
      expect(html).toMatch(/<h1[^>]*id="overview"[^>]*>Overview<\/h1>/);
      expect(html).toMatch(/<h2[^>]*id="architecture"[^>]*>Architecture<\/h2>/);
      expect(html).toMatch(/<h3[^>]*id="latency-budget"[^>]*>Latency Budget<\/h3>/);
      expect(html).toContain('md-task-item');
    }
  });

  it('extractEmbeddedBlobShas skips code blocks and inline code', () => {
    const shaA = 'a'.repeat(64);
    const shaB = 'b'.repeat(64);
    const shaC = 'c'.repeat(64);
    const md = [
      `![ok](chobits-blob://sha256/${shaA}/a.png)`,
      `\`![inline](chobits-blob://sha256/${shaB}/b.png)\``,
      '```md',
      `![fenced](chobits-blob://sha256/${shaC}/c.png)`,
      '```',
    ].join('\n');
    const embedded = extractEmbeddedBlobShas(md);
    expect(embedded.has(shaA)).toBe(true);
    expect(embedded.has(shaB)).toBe(false);
    expect(embedded.has(shaC)).toBe(false);
  });
});
