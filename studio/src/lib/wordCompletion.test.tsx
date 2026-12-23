import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { GhostMirrorOverlay } from '../components/useGhostWordCompletion';
import {
  WordCompletionController,
  extractWordCompletionQuery,
  maskNonProse,
  settleProvisionalSpaceOnInput,
} from './wordCompletion';

describe('As-you-type prose word completion & ghost overlay', () => {
  it('masks Markdown code blocks, inline code, HTML tags, mentions, paths, and commands', () => {
    const sample = 'fix `foo_bar` and\n```ts\nconst x = 1;\n```\nthen check';
    const masked = maskNonProse(sample);
    expect(masked.length).toBe(sample.length);
    expect(masked).toContain('fix ');
    expect(masked).not.toContain('foo_bar');
    expect(masked).not.toContain('const x');
    expect(masked.endsWith('then check')).toBe(true);

    // Valid prose word at end of single-line and inner-line drafts
    expect(extractWordCompletionQuery('Can you re', 10)).toEqual({
      before: 'Can you ',
      prefix: 're',
    });
    expect(extractWordCompletionQuery('First line re\nSecond line', 13)).toEqual({
      before: 'First line ',
      prefix: 're',
    });

    // Mid-word or mid-line caret yields undefined
    expect(extractWordCompletionQuery('Can you refactor', 10)).toBeUndefined();
    expect(extractWordCompletionQuery('Can you re now', 10)).toBeUndefined();

    // Mentions, inline code, fenced code, paths, camelCase, digits, slash commands, quotes yield undefined
    expect(extractWordCompletionQuery('Ping @codex', 11)).toBeUndefined();
    expect(extractWordCompletionQuery('Inspect chobits-file://rtl/top', 30)).toBeUndefined();
    expect(extractWordCompletionQuery('Check `parse', 12)).not.toBeUndefined(); // unmatched single backtick is literal prose
    expect(extractWordCompletionQuery('```rust\nlet ref', 15)).toBeUndefined();
    expect(extractWordCompletionQuery('Call parseArgs', 14)).toBeUndefined();
    expect(extractWordCompletionQuery('Check v2', 8)).toBeUndefined();
    expect(extractWordCompletionQuery('/compact ple', 12)).toBeUndefined();
    expect(extractWordCompletionQuery('> quoted wor', 12)).toBeUndefined();
  });

  it('settles provisional trailing space on punctuation and space without eating normal letters', () => {
    const provisional = {
      baseText: 'Can you refactor ',
      spaceEnd: 'Can you refactor '.length,
    };

    // Typing Space right after Tab-accept absorbs the duplicate space
    expect(
      settleProvisionalSpaceOnInput(
        provisional,
        'Can you refactor  ',
        provisional.spaceEnd + 1,
      ),
    ).toEqual({
      value: 'Can you refactor ',
      cursor: provisional.spaceEnd,
    });

    // Typing punctuation replaces the provisional space
    expect(
      settleProvisionalSpaceOnInput(
        provisional,
        'Can you refactor .',
        provisional.spaceEnd + 1,
      ),
    ).toEqual({
      value: 'Can you refactor.',
      cursor: provisional.spaceEnd,
    });
    expect(
      settleProvisionalSpaceOnInput(
        provisional,
        'Can you refactor ?',
        provisional.spaceEnd + 1,
      ),
    ).toEqual({
      value: 'Can you refactor?',
      cursor: provisional.spaceEnd,
    });

    // Typing a normal letter keeps the provisional space intact
    expect(
      settleProvisionalSpaceOnInput(
        provisional,
        'Can you refactor t',
        provisional.spaceEnd + 1,
      ),
    ).toBeNull();
  });

  it('projects remaining word characters synchronously while typing and coalesces single-flight requests', async () => {
    let resolveFirst!: (val: string | null) => void;
    const calls: Array<{ before: string; prefix: string }> = [];
    const resolvers: Array<(val: string | null) => void> = [];

    const fetcher = vi.fn(
      (before: string, prefix: string) =>
        new Promise<string | null>((resolve) => {
          calls.push({ before, prefix });
          if (calls.length === 1) {
            resolveFirst = resolve;
          } else {
            resolvers.push(resolve);
          }
        }),
    );
    const onUpdate = vi.fn();
    const ctrl = new WordCompletionController(fetcher, onUpdate);
    ctrl.setScope('alice@laptop');

    // Initial query starts 1 request in flight and returns null synchronously
    expect(ctrl.getCompletion('Can you re', 10)).toBeNull();
    expect(calls).toEqual([{ before: 'Can you ', prefix: 're' }]);

    // Resolve `re` -> `factor`
    resolveFirst('factor');
    await new Promise((r) => setTimeout(r, 0));
    expect(onUpdate).toHaveBeenCalledTimes(1);
    expect(ctrl.getCompletion('Can you re', 10)).toBe('factor');

    // Typing `f` and `a` rapidly while backend is still answering `ref`:
    // 1) Immediately projects `actor` and `ctor` synchronously without flicker!
    // 2) Keeps only 1 request (`ref`) in flight and queues the newest (`reffa` / `refa`)!
    expect(ctrl.getCompletion('Can you ref', 11)).toBe('actor');
    expect(ctrl.getCompletion('Can you refa', 12)).toBe('ctor');
    expect(ctrl.getCompletion('Can you refac', 13)).toBe('tor');
    // Only `ref` was dispatched while in-flight; `refa` was overwritten by `refac` in the 1-slot queue
    expect(calls).toEqual([
      { before: 'Can you ', prefix: 're' },
      { before: 'Can you ', prefix: 'ref' },
    ]);

    resolvers.shift()!('actor');
    await new Promise((r) => setTimeout(r, 0));
    expect(calls).toEqual([
      { before: 'Can you ', prefix: 're' },
      { before: 'Can you ', prefix: 'ref' },
      { before: 'Can you ', prefix: 'refac' },
    ]);

    resolvers.shift()!('tor');
    await new Promise((r) => setTimeout(r, 0));
    expect(ctrl.getCompletion('Can you refac', 13)).toBe('tor');

    // Dismissing on Escape suppresses the current query until typing changes
    ctrl.dismissCurrent('Can you refac', 13);
    expect(ctrl.getCompletion('Can you refac', 13)).toBeNull();

    // Switching viewer scope clears cached suggestions so personas never share cache
    ctrl.setScope('bob@laptop');
    expect(ctrl.getCompletion('Can you re', 10)).toBeNull();
  });

  it('renders GhostMirrorOverlay with transparent prefix/rest and placeholder suffix', () => {
    const html = renderToStaticMarkup(
      <GhostMirrorOverlay
        text="Can you re\nnext line"
        cursor={10}
        ghostSuffix="factor"
        className="cb-composer-ghost-mirror"
        testId="reply-composer-ghost"
      />,
    );
    expect(html).toContain('data-testid="reply-composer-ghost"');
    expect(html).toContain('data-testid="reply-composer-ghost-suffix"');
    expect(html).toContain('>factor<');
    expect(html).toContain('aria-hidden="true"');
  });
});
