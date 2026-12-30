// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest';
import {
  clearMermaidCache,
  getCachedMermaidDiagram,
  renderMermaidDiagram,
  sanitizeMermaidSvg,
  mermaidImageSrc,
} from './streamdownMermaid';

describe('streamdownMermaid', () => {
  beforeEach(() => {
    clearMermaidCache();
  });

  it('renders valid Mermaid diagrams to SVG, strips address UUIDs, and caches by theme', async () => {
    const uuid = 'af17423b-5499-86f2-b35c-80ee61dd2617';
    const source = `flowchart LR\n  A["alice@laptop~${uuid}"] --> B["Build OK"]`;

    expect(getCachedMermaidDiagram(source, 'light')).toBeNull();

    const light = await renderMermaidDiagram(source, 'light');
    expect(light.svg).toContain('<svg');
    expect(light.svg).toContain('alice@laptop');
    expect(light.svg).not.toContain(uuid);
    expect(light.diagramType).toContain('flowchart');

    const cached = getCachedMermaidDiagram(source, 'light');
    expect(cached).toBe(light);
    expect(getCachedMermaidDiagram(source, 'dark')).toBeNull();

    const dark = await renderMermaidDiagram(source, 'dark');
    expect(dark.svg).toContain('<svg');
    expect(dark).not.toBe(light);
  });

  it('shares concurrent renders without rewriting matching text in diagram labels', async () => {
    const source = 'flowchart LR\n  A[cb-mermaid] --> B';
    const [first, second] = await Promise.all([
      renderMermaidDiagram(source, 'light'),
      renderMermaidDiagram(source, 'light'),
    ]);
    expect(first).toBe(second);
    expect(getCachedMermaidDiagram(source + '\n', 'light')).toBe(first);
    expect(decodeURIComponent(mermaidImageSrc(first.svg))).toContain('>cb-mermaid<');
  });

  it('rejects malformed SVG instead of interpreting it as HTML', () => {
    expect(() => sanitizeMermaidSvg('<div><svg></svg></div>')).toThrow();
  });

  it('rejects invalid Mermaid syntax cleanly', async () => {
    await expect(renderMermaidDiagram('flowchart LR\n  A --> --> -->', 'light')).rejects.toThrow();
  });

  it('sanitizes unsafe tags, event handlers, CSS url()/@import, disallowed links, and non-https images', () => {
    const dirty = [
      '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">',
      '<style>@import url("https://evil.example/a.css"); .ok { fill: red; }</style>',
      '<script>alert(1)</script>',
      '<foreignObject><div>evil</div></foreignObject>',
      '<a href="javascript:alert(1)"><text>JS</text></a>',
      '<a href="/api/v1/blobs/deadbeef"><text>Blob</text></a>',
      '<a href="file:///etc/passwd"><text>File</text></a>',
      '<a href="https://example.com/docs"><text>SafeLink</text></a>',
      '<image href="http://evil.example/p.png" width="10" height="10"/>',
      '<image href="/api/v1/blobs/deadbeef" width="10" height="10"/>',
      '<image href="https://cdn.example.com/ok.png" width="10" height="10"/>',
      '<path style="fill:url(https://evil.example/track.png)" marker-end="url(#local-arrow)" onclick="alert(2)"/>',
      '</svg>',
    ].join('');

    const clean = sanitizeMermaidSvg(dirty);
    expect(clean).not.toContain('<script');
    expect(clean).not.toContain('<foreignObject');
    expect(clean).not.toContain('onload=');
    expect(clean).not.toContain('onclick=');
    expect(clean).not.toContain('javascript:');
    expect(clean).not.toContain('/api/v1/blobs/deadbeef');
    expect(clean).not.toContain('file:///etc/passwd');
    expect(clean).not.toContain('http://evil.example/p.png');
    expect(clean).not.toContain('https://evil.example/track.png');
    expect(clean).not.toContain('@import');
    expect(clean).toContain('SafeLink');
    expect(clean).toContain('href="https://example.com/docs"');
    expect(clean).toContain('target="_blank"');
    expect(clean).toContain('rel="noopener noreferrer"');
    expect(clean).toContain('href="https://cdn.example.com/ok.png"');
    expect(clean).toContain('marker-end="url(#local-arrow)"');
    // Unwrapped unsafe links preserve their text labels.
    expect(clean).toContain('<text>Blob</text>');
    expect(clean).toContain('<text>JS</text>');
  });
});
