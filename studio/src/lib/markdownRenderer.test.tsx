import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../__tests__/fixtures';
import { StudioProvider } from '../api/studioStore';
import { GfmMarkdown } from '../components/GfmMarkdown';
import { I18nProvider } from '../i18n';
import type { Attachment } from '../types/models';
import { MarkdownBody } from './markdownRenderer';

function renderBody(
  text: string,
  options?: {
    attachments?: readonly Attachment[];
    authorSite?: string | null;
    localSite?: string | null;
    mode?: 'static' | 'streaming';
    isStreaming?: boolean;
  },
): string {
  return renderToStaticMarkup(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
        <MarkdownBody
          text={text}
          attachments={options?.attachments}
          authorSite={options?.authorSite}
          localSite={options?.localSite}
          mode={options?.mode}
          isStreaming={options?.isStreaming}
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
  it.each(['static', 'streaming'] as const)('preserves single newlines only in messages (%s)', (mode) => {
    const text = '第一行\n第二行\n\n下一段';
    const html = renderBody(text, { mode });
    expect(html).toMatch(/第一行<br\s*\/?>(?:\n)?第二行/);
    expect(html.match(/<p\b/g)).toHaveLength(2);
    expect(renderGfm(text, mode)).not.toContain('<br');
  });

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

  it('renders file:/// workspace links using committed authorship and never emits navigable file: hrefs', () => {
    const md = [
      'Inspect file:///src/a%20b.rs. Also see [labeled](file:///rtl/cache_ctrl.sv) and [`mod.rs`](file:///pkg/mod.rs) for ~~old~~ *new* logic:',
      '',
      'Inline code `file:///src/ignored.rs` and image ![local](file:///img.png) stay inert.',
      'Invalid: file://host/a, file:////server/a, file:///../escape.rs, file:///C:/win.txt.',
      '',
      '```systemverilog',
      '// file:///rtl/fenced.sv',
      'module top; endmodule',
      '```',
    ].join('\n');

    const localHtml = renderBody(md, { authorSite: 'laptop', localSite: 'laptop' });
    expect(localHtml).toContain('<span role="button" tabindex="0" class="gl-att-chip is-clickable" title="Open in editor" data-workspace-path="src/a b.rs">src/a b.rs</span>');
    expect(localHtml).toContain('<span role="button" tabindex="0" class="gl-att-chip is-clickable" title="Open in editor" data-workspace-path="rtl/cache_ctrl.sv">rtl/cache_ctrl.sv</span>');
    expect(localHtml).toContain('<span role="button" tabindex="0" class="gl-att-chip is-clickable" title="Open in editor" data-workspace-path="pkg/mod.rs">pkg/mod.rs</span>');
    expect(localHtml).not.toMatch(/<button[^>]*data-workspace-path=/);
    expect(localHtml).not.toContain('href="file:');
    expect(localHtml).not.toContain('src="file:');
    expect(localHtml).not.toContain('data-workspace-path="src/ignored.rs"');
    expect(localHtml).not.toContain('data-workspace-path="rtl/fenced.sv"');
    expect(localHtml).not.toContain('data-workspace-path="host/a"');
    expect(localHtml).not.toContain('data-workspace-path="../escape.rs"');
    expect(localHtml).toContain('<del>old</del>');
    expect(localHtml).toContain('<em>new</em>');

    const remoteHtml = renderBody(md, { authorSite: 'idc', localSite: 'laptop' });
    expect(remoteHtml).toContain('class="gl-att-chip is-remote" data-workspace-path="src/a b.rs" data-author-site="idc"');
    expect(remoteHtml).toContain('@idc');
    expect(remoteHtml).not.toContain('is-clickable');
  });

  it('styles agent mentions and shortens only local accounts in post prose', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const html = renderBody(
      `@codex-5.3@laptop~${uuid}, @claude-opus and @alice@remote.example~${uuid}. Owner alice@laptop~${uuid}, carol@idc.`,
      { localSite: 'LAPTOP' },
    );
    expect(html.replace(/<[^>]+>/g, '')).toContain('@codex-5.3, @claude-opus@idc and @alice@remote.example. Owner alice, carol@idc.');
    expect(html.match(/gl-mention-chip agent/g)).toHaveLength(2);
    expect(html).not.toContain(uuid);
    expect(html).not.toContain('mailto:');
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

  it('allows explicit https:// images while keeping retired chobits-blob://, chobits-file://, and unsafe schemes inert', () => {
    const sha = 'a'.repeat(64);
    const md = [
      `RetiredBlobImg: ![Chart](chobits-blob://sha256/${sha}/chart.png "Quarterly")`,
      'ExternalHttps: ![Ext](https://cdn.example.com/pic.png)',
      'BlockedHttp: ![Http](http://cdn.example.com/pic.png)',
      'BlockedFile: ![Local](file:///tmp/secret.png)',
      'BlockedAbs: ![Abs](/home/user/secret.png)',
      'BlockedJs: ![Js](javascript:alert(1))',
      `RetiredBlobLink: [Download chart](chobits-blob://sha256/${sha}/chart.png)`,
      'RetiredFileLink: [Old file](chobits-file://rtl/cache_ctrl.sv)',
      `CodeImg: \`![NotRendered](chobits-blob://sha256/${sha}/chart.png)\``,
    ].join('\n');

    const html = renderBody(md);
    expect(html).toContain('src="https://cdn.example.com/pic.png"');
    expect(html).toContain('referrerPolicy="no-referrer"');
    expect(html).not.toContain(`/api/v1/blobs/${sha}`);
    expect(html).not.toContain('http://cdn.example.com/pic.png"');
    expect(html).not.toContain('src="file://');
    expect(html).not.toContain('src="/home/user');
    expect(html).not.toContain('src="javascript:');
    expect(html).not.toContain('href="chobits-blob://');
    expect(html).not.toContain('href="chobits-file://');
    expect(html).toContain(`![NotRendered](chobits-blob://sha256/${sha}/chart.png)</code>`);
  });

  it('renders KaTeX math, strips raw HTML, and auto-closes incomplete streaming markdown', () => {
    const mathHtml = renderBody('Inline $x^2 + y^2$ and **bold** plus <script>alert(1)</script>.');
    expect(mathHtml).toContain('katex');
    expect(mathHtml).not.toContain('<script>');

    const partialBoldHtml = renderBody('Streaming **unclosed bold', { mode: 'streaming' });
    expect(partialBoldHtml).toMatch(/<strong[^>]*>unclosed bold<\/strong>/);

    const partialFenceHtml = renderBody('```rust\nfn main() {}', { mode: 'streaming' });
    expect(partialFenceHtml).toContain('data-streamdown="code-block"');
    expect(partialFenceHtml).toContain('data-language="rust"');
  });

  it('blocks direct /api/v1/blobs/ bypasses, path traversal, and unsafe reference-style images/links', () => {
    const sha = 'b'.repeat(64);
    const md = [
      `DirectSpoofLink: [steal](/api/v1/blobs/${sha})`,
      'TraversalLink: [api](/api/v1/blobs/../../api/secret)',
      'RefSpoofImg: ![SpoofImg][spoofImg]',
      'RefTraversalImg: ![TravImg][travImg]',
      'RefProtoRelLink: [Phish][protoRel]',
      'RefTelLink: [Call][telRef]',
      'RefRetiredBlob: [Old][oldBlob]',
      '',
      `[spoofImg]: /api/v1/blobs/${sha}`,
      '[travImg]: /api/v1/blobs/../../api/secret',
      '[protoRel]: //evil.example/phish',
      '[telRef]: tel:+123456789',
      `[oldBlob]: chobits-blob://sha256/${sha}/ok.png`,
    ].join('\n');

    const html = renderBody(md);
    expect(html).not.toContain(`src="/api/v1/blobs/${sha}`);
    expect(html).not.toContain(`href="/api/v1/blobs/${sha}`);
    expect(html).not.toContain('src="/api/v1/blobs/../../api/secret');
    expect(html).not.toContain('href="/api/v1/blobs/../../api/secret');
    expect(html).not.toContain('href="//evil.example/phish');
    expect(html).not.toContain('href="tel:+123456789');
    expect(html).not.toContain('href="chobits-blob://');
  });

  it('preserves rich Markdown, links, inline code, and math inside structured quotes', () => {
    const md = [
      '> @alice@laptop (#3) 写道：',
      '> Check **bold**, [spec](https://example.com/spec), `$x^2$` / $y + 1$, and `@bob` inline code.',
      '>',
      '> Second quoted paragraph with file:///rtl/cache_ctrl.sv.',
    ].join('\n');

    const html = renderBody(md, { authorSite: 'laptop', localSite: 'laptop' });
    expect(html).toContain('class="dl-inline-quote"');
    expect(html).toContain('data-quoted-seq="3"');
    expect(html).toMatch(/<strong[^>]*>bold<\/strong>/);
    expect(html).toContain('href="https://example.com/spec"');
    expect(html).toContain('katex');
    expect(html).toMatch(/<code[^>]*>@bob<\/code>/);
    expect(html).toContain('data-workspace-path="rtl/cache_ctrl.sv"');
  });

  it('strips ~<uuid> from links, link titles, streaming links, and math in MarkdownBody and GfmMarkdown', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const md = `[alice@laptop~${uuid}](https://example.com "owner alice@laptop~${uuid}") and $x_{\\text{alice@laptop~${uuid}}}$`;

    const staticHtml = renderBody(md);
    expect(staticHtml).not.toContain(uuid);
    expect(staticHtml).toContain('title="owner alice@laptop"');

    const streamingHtml = renderBody(md, { mode: 'streaming', isStreaming: true });
    expect(streamingHtml).not.toContain(uuid);

    const gfmHtml = renderGfm(md);
    expect(gfmHtml).not.toContain(uuid);
    expect(gfmHtml).toContain('title="owner alice@laptop"');
  });

  it('renders https:// Markdown video and audio embeds as native players while keeping links and unsafe schemes unchanged', () => {
    const md = [
      '![Demo clip](https://cdn.example.com/clip.mp4)',
      '![Voice note](https://cdn.example.com/voice.mp3)',
      'Ordinary link: [clip](https://cdn.example.com/clip.mp4)',
      'Blocked http: ![Insecure](http://cdn.example.com/clip.mp4)',
      'Blocked file: ![Local](file:///clip.mp4)',
    ].join('\n\n');

    const html = renderBody(md);
    expect(html).toContain('<video src="https://cdn.example.com/clip.mp4"');
    expect(html).toContain('class="md-video"');
    expect(html).toContain('<audio src="https://cdn.example.com/voice.mp3"');
    expect(html).toContain('class="md-audio"');
    expect(html).toContain('<a href="https://cdn.example.com/clip.mp4"');
    expect(html).not.toContain('src="http://cdn.example.com/clip.mp4"');
    expect(html).not.toContain('src="file:///clip.mp4"');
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

  it('dispatches mermaid fenced code blocks to MermaidCodeBlock in both MarkdownBody and GfmMarkdown while stripping UUIDs', () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const md = [
      '```mermaid',
      `flowchart TD`,
      `  A[alice@laptop~${uuid}] --> B[Done]`,
      '```',
      '',
      '```rust',
      'fn main() {}',
      '```',
    ].join('\n');

    for (const html of [renderBody(md), renderGfm(md)]) {
      expect(html).toContain('data-streamdown="mermaid-block"');
      expect(html).toContain('data-language="mermaid"');
      expect(html).toContain('alice@laptop');
      expect(html).not.toContain(uuid);
      expect(html).toContain('data-streamdown="code-block"');
      expect(html).toContain('data-language="rust"');
    }
  });
});
