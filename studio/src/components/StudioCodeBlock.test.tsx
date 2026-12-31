// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../__tests__/fixtures';
import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import { MarkdownBody } from '../lib/markdownRenderer';
import { GfmMarkdown } from './GfmMarkdown';
import {
  CodeFontSizeContext,
  CODE_FONT_SIZE_STORAGE_KEY,
  getCodeBlockFontSizePreference,
  resetCodeBlockFontSize,
} from '../lib/codeBlockFontSize';
import { StudioCodeBlock } from './StudioCodeBlock';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeTouchList(target: HTMLElement, points: Array<{ x: number; y: number }>): TouchList {
  const list = points.map((p, idx) => ({
    identifier: idx, target,
    clientX: p.x,
    clientY: p.y,
  })) as unknown as Touch[];
  return Object.assign(list, {
    item: (index: number) => list[index] ?? null,
  }) as unknown as TouchList;
}

function dispatchTouch(
  el: HTMLElement,
  type: 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel',
  points: Array<{ x: number; y: number }>,
): Event {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'touches', { value: makeTouchList(el, points) });
  el.dispatchEvent(event);
  return event;
}

describe('StudioCodeBlock', () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    resetCodeBlockFontSize();
    document.documentElement.dataset.theme = 'light';
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    resetCodeBlockFontSize();
    vi.useRealTimers();
  });

  it('renders fenced code blocks in MarkdownBody and GfmMarkdown while preserving Mermaid dispatch', async () => {
    const md = [
      '```ts',
      'const answer = 42;',
      '```',
      '',
      '```mermaid',
      'flowchart LR',
      '  A --> B',
      '```',
    ].join('\n');

    for (const element of [
      <MarkdownBody key="mb" text={md} />,
      <GfmMarkdown key="gfm" text={md} />,
    ]) {
      await act(async () => {
        root.render(
          <I18nProvider>
            <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
              {element}
            </StudioProvider>
          </I18nProvider>,
        );
      });

      const codeWrap = host.querySelector('.cb-code-block-wrap') as HTMLElement | null;
      expect(codeWrap).not.toBeNull();
      // Default 14px omits --cb-code-font-size so --editor-font-size fallback remains intact.
      expect(codeWrap?.style.getPropertyValue('--cb-code-font-size')).toBe('');

      const codeBlock = codeWrap?.querySelector('[data-streamdown="code-block"]');
      expect(codeBlock).not.toBeNull();
      expect(codeBlock?.getAttribute('data-language')).toBe('ts');
      expect(host.querySelector('[data-streamdown="mermaid-block"]')).not.toBeNull();
    }
  });

  it('toggles word-wrap state on the inline code block wrapper', async () => {
    await act(async () => {
      root.render(
        <StudioCodeBlock code="const veryLongLine = 'hello world';" language="typescript" />,
      );
    });

    const wrap = host.querySelector('.cb-code-block-wrap') as HTMLElement;
    expect(wrap.getAttribute('data-wrap')).toBeNull();

    const wrapBtn = wrap.querySelector('button[aria-label="Wrap lines"]') as HTMLButtonElement | null;
    expect(wrapBtn).not.toBeNull();
    expect(wrapBtn?.getAttribute('aria-pressed')).toBe('false');

    await act(async () => {
      wrapBtn!.click();
    });
    expect(wrap.getAttribute('data-wrap')).toBe('true');

    const unwrapBtn = wrap.querySelector('button[aria-label="Unwrap lines"]') as HTMLButtonElement | null;
    expect(unwrapBtn).not.toBeNull();
    expect(unwrapBtn?.getAttribute('aria-pressed')).toBe('true');

    await act(async () => {
      unwrapBtn!.click();
    });
    expect(wrap.getAttribute('data-wrap')).toBeNull();
  });

  it('pinch-zooms inline code body, shows transient readout pill, resets on pill click, and auto-hides', async () => {
    vi.useFakeTimers();

    await act(async () => {
      root.render(
        <StudioCodeBlock code={'line 1\nline 2\nline 3'} language="rust" />,
      );
    });

    const wrap = host.querySelector('.cb-code-block-wrap') as HTMLElement;
    const body = wrap.querySelector('[data-streamdown="code-block-body"]') as HTMLElement;
    expect(body).not.toBeNull();
    expect(wrap.querySelector('.cb-code-zoom-pill')).toBeNull();

    // Two-finger pinch zoom-in: distance 100 -> 150 => 14 * 1.5 = 21px
    await act(async () => {
      dispatchTouch(body, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
      dispatchTouch(body, 'touchmove', [{ x: 0, y: 0 }, { x: 150, y: 0 }]);
    });

    expect(getCodeBlockFontSizePreference()).toBe(21);
    expect(window.localStorage.getItem(CODE_FONT_SIZE_STORAGE_KEY)).toBe('21');
    expect(wrap.style.getPropertyValue('--cb-code-font-size')).toBe('21px');

    const pill = wrap.querySelector('.cb-code-zoom-pill') as HTMLButtonElement | null;
    expect(pill).not.toBeNull();
    expect(pill?.textContent).toBe('21px');

    // End pinch: pill stays visible briefly, then clicking resets back to 14px.
    await act(async () => {
      dispatchTouch(body, 'touchend', [{ x: 0, y: 0 }]);
    });
    expect(wrap.querySelector('.cb-code-zoom-pill')).not.toBeNull();

    await act(async () => {
      pill!.click();
    });
    expect(getCodeBlockFontSizePreference()).toBeNull();
    expect(window.localStorage.getItem(CODE_FONT_SIZE_STORAGE_KEY)).toBeNull();
    expect(wrap.style.getPropertyValue('--cb-code-font-size')).toBe('');
    expect(wrap.querySelector('.cb-code-zoom-pill')?.textContent).toBe('14px');

    // After 1200ms the transient pill hides cleanly.
    await act(async () => {
      vi.advanceTimersByTime(1250);
    });
    expect(wrap.querySelector('.cb-code-zoom-pill')).toBeNull();
  });

  it('starts from the preview size and distinguishes explicit 14px from inheritance', async () => {
    await act(async () => {
      root.render(
        <CodeFontSizeContext.Provider value={20}>
          <StudioCodeBlock code="hello" language="text" />
        </CodeFontSizeContext.Provider>,
      );
    });
    const body = host.querySelector<HTMLElement>('[data-streamdown="code-block-body"]')!;
    const points = (x: number) => [{ x: 0, y: 0 }, { x, y: 0 }];
    act(() => {
      dispatchTouch(body, 'touchstart', points(100));
      dispatchTouch(body, 'touchmove', points(105));
    });
    expect(getCodeBlockFontSizePreference()).toBe(21);
    act(() => {
      dispatchTouch(body, 'touchmove', points(70));
      dispatchTouch(body, 'touchend', []);
    });
    expect(localStorage.getItem(CODE_FONT_SIZE_STORAGE_KEY)).toBe('14');
    act(() => host.querySelector<HTMLButtonElement>('button[aria-label="View fullscreen"]')!.click());
    const reset = document.querySelector<HTMLButtonElement>('.cb-code-zoom-readout')!;
    expect(reset.textContent).toBe('14px');
    act(() => reset.click());
    expect(reset.textContent).toBe('20px');
    expect(getCodeBlockFontSizePreference()).toBeNull();
  });

  it('keeps the inherited editor size when spreading at the upper limit', async () => {
    await act(async () => {
      root.render(
        <CodeFontSizeContext.Provider value={28}>
          <StudioCodeBlock code="hello" language="text" />
        </CodeFontSizeContext.Provider>,
      );
    });
    const body = host.querySelector<HTMLElement>('[data-streamdown="code-block-body"]')!;
    act(() => {
      dispatchTouch(body, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
      dispatchTouch(body, 'touchmove', [{ x: 0, y: 0 }, { x: 110, y: 0 }]);
      dispatchTouch(body, 'touchend', []);
    });
    expect(host.querySelector('.cb-code-zoom-pill')?.textContent).toBe('28px');
  });

  it('opens fullscreen dialog, supports zoom/reset/wrap/pinch controls, and closes on cancel and close button', async () => {
    await act(async () => {
      root.render(
        <StudioCodeBlock code={'fn main() {\n    println!("hi");\n}'} language="rust" />,
      );
    });

    const openBtn = host.querySelector('button[aria-label="View fullscreen"]') as HTMLButtonElement | null;
    expect(openBtn).not.toBeNull();

    await act(async () => {
      openBtn!.click();
    });

    const dialog = document.body.querySelector('dialog[data-streamdown="code-fullscreen"]') as HTMLDialogElement | null;
    expect(dialog).not.toBeNull();
    expect(dialog?.querySelector('.cb-code-fullscreen-title')?.textContent).toBe('rust');
    expect(dialog?.querySelector('.cb-code-zoom-readout')?.textContent).toBe('14px');

    const zoomInBtn = dialog?.querySelector('button[aria-label="Increase font size"]') as HTMLButtonElement;
    const zoomOutBtn = dialog?.querySelector('button[aria-label="Decrease font size"]') as HTMLButtonElement;
    const resetBtn = dialog?.querySelector('.cb-code-zoom-readout') as HTMLButtonElement;
    const wrapBtn = dialog?.querySelector('button[aria-label="Wrap lines"]') as HTMLButtonElement;
    const stage = dialog?.querySelector('.cb-code-fullscreen-stage') as HTMLElement;

    // ZoomIn (+2) -> 16px, ZoomOut (-2) -> 14px, ZoomOut (-2) -> 12px
    await act(async () => {
      zoomInBtn.click();
    });
    expect(resetBtn.textContent).toBe('16px');
    expect(stage.style.getPropertyValue('--cb-code-font-size')).toBe('16px');

    await act(async () => {
      zoomOutBtn.click();
      zoomOutBtn.click();
    });
    expect(resetBtn.textContent).toBe('12px');

    // Reset button -> 14px
    await act(async () => {
      resetBtn.click();
    });
    expect(resetBtn.textContent).toBe('14px');

    // Wrap toggle inside fullscreen syncs stage data-wrap
    await act(async () => {
      wrapBtn.click();
    });
    expect(stage.getAttribute('data-wrap')).toBe('true');

    // Pinch-zoom inside fullscreen stage: 14 * (150 / 100) = 21px
    await act(async () => {
      dispatchTouch(stage, 'touchstart', [{ x: 0, y: 0 }, { x: 100, y: 0 }]);
      dispatchTouch(stage, 'touchmove', [{ x: 0, y: 0 }, { x: 150, y: 0 }]);
      dispatchTouch(stage, 'touchend', [{ x: 0, y: 0 }]);
    });
    expect(resetBtn.textContent).toBe('21px');
    expect(stage.style.getPropertyValue('--cb-code-font-size')).toBe('21px');

    // Desktop keyboard zoom reset (Ctrl+0) inside fullscreen dialog
    await act(async () => {
      dialog!.dispatchEvent(
        new KeyboardEvent('keydown', { key: '0', code: 'Digit0', ctrlKey: true, bubbles: true, cancelable: true }),
      );
    });
    expect(resetBtn.textContent).toBe('14px');

    // Close via native dialog cancel event
    await act(async () => {
      dialog!.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
    expect(document.body.querySelector('dialog[data-streamdown="code-fullscreen"]')).toBeNull();
    expect(document.activeElement).toBe(openBtn);

    // Reopen and close via Close button
    await act(async () => {
      openBtn!.click();
    });
    const reopened = document.body.querySelector('dialog[data-streamdown="code-fullscreen"]');
    expect(reopened).not.toBeNull();

    const closeBtn = reopened?.querySelector('button[aria-label="Exit fullscreen"]') as HTMLButtonElement | null;
    expect(closeBtn).not.toBeNull();
    await act(async () => {
      closeBtn!.click();
    });
    expect(document.body.querySelector('dialog[data-streamdown="code-fullscreen"]')).toBeNull();
    expect(document.activeElement).toBe(openBtn);
  });
});
