import { describe, expect, it } from 'vitest';
import { extractMarkdownImageEmbeds } from './markdownImages';

describe('extractMarkdownImageEmbeds', () => {
  it('extracts inline and reference https:// Markdown images while preserving order and deduplicating', () => {
    const draft = [
      'Check ![Architecture Diagram](https://cdn.example.com/docs/arch.png "System v3")',
      'and ![Wiki (v2)](https://en.wikipedia.org/wiki/File_(1).webp)',
      'and angle ![Angle](<https://cdn.example.com/path/with%20space.jpg> \'Hero\')',
      'and duplicate ![Dup](https://cdn.example.com/docs/arch.png)',
      'plus ref ![Logo][brand-logo] and collapsed ![Badge][] and shortcut ![FallbackRef].',
      '',
      '[brand-logo]: https://cdn.example.com/brand/logo.svg "Brand"',
      '[badge]: <https://cdn.example.com/ci/status>',
      '[FallbackRef]: https://cdn.example.com/',
    ].join('\n');

    expect(extractMarkdownImageEmbeds(draft)).toEqual([
      {
        src: 'https://cdn.example.com/docs/arch.png',
        alt: 'Architecture Diagram',
        title: 'System v3',
        label: 'Architecture Diagram',
      },
      {
        src: 'https://en.wikipedia.org/wiki/File_(1).webp',
        alt: 'Wiki (v2)',
        label: 'Wiki (v2)',
      },
      {
        src: 'https://cdn.example.com/path/with%20space.jpg',
        alt: 'Angle',
        title: 'Hero',
        label: 'Angle',
      },
      {
        src: 'https://cdn.example.com/brand/logo.svg',
        alt: 'Logo',
        title: 'Brand',
        label: 'Logo',
      },
      {
        src: 'https://cdn.example.com/ci/status',
        alt: 'Badge',
        label: 'Badge',
      },
      {
        src: 'https://cdn.example.com/',
        alt: 'FallbackRef',
        label: 'FallbackRef',
      },
    ]);
  });

  it('derives readable labels from title, URL basename, or hostname when alt text is empty', () => {
    const draft = [
      '![](https://cdn.example.com/shots/preview-01.png)',
      '![](https://cdn.example.com/shots/preview-02.png "Titled Shot")',
      '![](https://images.example.com/)',
    ].join('\n');

    expect(extractMarkdownImageEmbeds(draft)).toEqual([
      {
        src: 'https://cdn.example.com/shots/preview-01.png',
        alt: '',
        label: 'preview-01.png',
      },
      {
        src: 'https://cdn.example.com/shots/preview-02.png',
        alt: '',
        title: 'Titled Shot',
        label: 'Titled Shot',
      },
      {
        src: 'https://images.example.com/',
        alt: '',
        label: 'images.example.com',
      },
    ]);
  });

  it('ignores code blocks, inline code spans, escaped syntax, unsafe schemes, and audio/video embeds', () => {
    const draft = [
      'Inline code `![ignored](https://cdn.example.com/code.png)` and ``![ignored2](https://cdn.example.com/code2.png)``',
      'Escaped \\![escaped](https://cdn.example.com/escaped.png)',
      '```markdown',
      '![fenced](https://cdn.example.com/fenced.png)',
      '```',
      '~~~',
      '![tilde](https://cdn.example.com/tilde.png)',
      '~~~',
      '![http](http://cdn.example.com/insecure.png)',
      '![blob](/fed/v1/blobs/1111111111111111111111111111111111111111111111111111111111111111)',
      '![file](file:///src/logo.png)',
      '![video](https://cdn.example.com/demo.mp4)',
      '![audio](https://cdn.example.com/clip.mp3)',
      '![valid](https://cdn.example.com/real-preview.png)',
    ].join('\n');

    expect(extractMarkdownImageEmbeds(draft)).toEqual([
      {
        src: 'https://cdn.example.com/real-preview.png',
        alt: 'valid',
        label: 'valid',
      },
    ]);
  });
});
