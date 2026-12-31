// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES } from '../__tests__/fixtures';
import { StudioProvider } from '../api/studioStore';
import { I18nProvider } from '../i18n';
import { MarkdownBody } from '../lib/markdownRenderer';
import { clearMermaidCache } from '../lib/streamdownMermaid';
import { GfmMarkdown } from './GfmMarkdown';
import { MermaidCodeBlock } from './MermaidCodeBlock';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeTouchList(target: EventTarget, points: Array<{ x: number; y: number }>): TouchList {
  const list = points.map((p, idx) => ({
    identifier: idx,
    clientX: p.x,
    clientY: p.y,
    target,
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

async function waitForSelector(
  rootEl: ParentNode,
  selector: string,
  timeoutMs = 3000,
): Promise<Element> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    const found = rootEl.querySelector(selector);
    if (found) return found;
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
  }
  throw new Error(`Timed out waiting for selector: ${selector}`);
}

class ImmediateIntersectionObserver {
  private readonly callback: IntersectionObserverCallback;
  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback;
  }
  observe(target: Element): void {
    this.callback(
      [{ isIntersecting: true, target } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
  unobserve(): void {}
  disconnect(): void {}
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
}

describe('MermaidCodeBlock', () => {
  let host: HTMLDivElement;
  let root: Root;
  let origIntersectionObserver: typeof globalThis.IntersectionObserver;

  beforeEach(() => {
    clearMermaidCache();
    origIntersectionObserver = globalThis.IntersectionObserver;
    globalThis.IntersectionObserver = ImmediateIntersectionObserver as unknown as typeof IntersectionObserver;
    document.documentElement.dataset.theme = 'light';
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    globalThis.IntersectionObserver = origIntersectionObserver;
  });

  it('renders mermaid code blocks inside MarkdownBody and GfmMarkdown and supports Diagram/Source toggle', async () => {
    const md = [
      'Before diagram.',
      '',
      '```mermaid',
      'flowchart LR',
      '  A[Planner] --> B[Worker]',
      '```',
      '',
      'After diagram.',
    ].join('\n');

    await act(async () => {
      root.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
            <MarkdownBody text={md} />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    const svg = await waitForSelector(host, 'img.cb-mermaid-svg');
    expect(decodeURIComponent(svg.getAttribute('src')!)).toContain('Planner');
    expect(decodeURIComponent(svg.getAttribute('src')!)).toContain('Worker');

    const toggleBtn = host.querySelector('button[aria-pressed="false"]') as HTMLButtonElement | null;
    expect(toggleBtn).not.toBeNull();

    await act(async () => {
      toggleBtn!.click();
    });

    expect(host.querySelector('.cb-mermaid-source')?.textContent).toContain('A[Planner] --> B[Worker]');
    expect(host.querySelector('[data-streamdown="mermaid"]')).toBeNull();

    // Switch back to Diagram view; cached SVG renders immediately.
    const backBtn = host.querySelector('button[aria-pressed="true"]') as HTMLButtonElement | null;
    await act(async () => {
      backBtn!.click();
    });
    expect(host.querySelector('img.cb-mermaid-svg')).not.toBeNull();

    // Also works in GfmMarkdown (Wiki / Editor markdown preview).
    await act(async () => {
      root.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{ identities: INITIAL_IDENTITIES }}>
            <GfmMarkdown text={md} />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    const gfmSvg = await waitForSelector(host, 'img.cb-mermaid-svg');
    expect(decodeURIComponent(gfmSvg.getAttribute('src')!)).toContain('Planner');
  });

  it('stops showing a loading indicator when an empty fence closes', async () => {
    await act(async () => {
      root.render(<MermaidCodeBlock code=" " language="mermaid" isIncomplete={false} />);
    });
    expect(host.textContent).toContain('Empty Mermaid diagram');
    expect(host.querySelector('.cb-mermaid-spinner')).toBeNull();
  });

  it('shows an error alert with raw source on invalid Mermaid syntax and suppresses errors while streaming', async () => {
    const broken = 'flowchart LR\n  A --> --> -->';

    // Streaming incomplete block should not flash an error banner.
    await act(async () => {
      root.render(<MermaidCodeBlock code={broken} language="mermaid" isIncomplete={true} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 320));
    });
    expect(host.querySelector('[role="alert"]')).toBeNull();
    expect(host.querySelector('.cb-mermaid-placeholder')).not.toBeNull();

    // Once complete, error alert and raw source are rendered.
    await act(async () => {
      root.render(<MermaidCodeBlock code={broken} language="mermaid" isIncomplete={false} />);
    });
    const alert = await waitForSelector(host, '[role="alert"]');
    expect(alert.textContent).toContain('Failed to render Mermaid diagram');
    expect(host.querySelector('.cb-mermaid-source')?.textContent).toContain('A --> --> -->');
  });

  it('copies mermaid source, switches themes, and opens/zooms/closes the fullscreen modal on dialog cancel', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    });

    const chart = 'sequenceDiagram\n  Alice->>Bob: Ping\n  Bob-->>Alice: Pong';

    await act(async () => {
      root.render(<MermaidCodeBlock code={chart} language="mermaid" isIncomplete={false} />);
    });

    const lightSvg = await waitForSelector(host, 'img.cb-mermaid-svg');
    const lightStyle = lightSvg.getAttribute('src') ?? '';

    // Switching document theme re-renders with dark Mermaid styling.
    await act(async () => {
      document.documentElement.dataset.theme = 'dark';
      await new Promise((resolve) => setTimeout(resolve, 80));
    });
    const darkSvg = await waitForSelector(host, 'img.cb-mermaid-svg');
    expect(darkSvg.getAttribute('src')).not.toBe(lightStyle);

    const copyBtn = host.querySelector('button[aria-label="Copy source"]') as HTMLButtonElement | null;
    expect(copyBtn).not.toBeNull();
    await act(async () => {
      copyBtn!.click();
    });
    expect(writeText).toHaveBeenCalledWith(chart);

    const fsBtn = host.querySelector('button[aria-label="View fullscreen"]') as HTMLButtonElement | null;
    expect(fsBtn).not.toBeNull();
    expect(fsBtn!.disabled).toBe(false);

    await act(async () => {
      fsBtn!.click();
    });

    const dialog = document.body.querySelector('[data-streamdown="mermaid-fullscreen"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.querySelector('img')).not.toBeNull();
    expect(dialog?.querySelector('.cb-mermaid-zoom-readout')?.textContent).toBe('100%');

    const zoomInBtn = dialog?.querySelector('button[aria-label="Zoom in"]') as HTMLButtonElement | null;
    await act(async () => {
      zoomInBtn!.click();
    });
    expect(dialog?.querySelector('.cb-mermaid-zoom-readout')?.textContent).toBe('120%');

    const resetBtn = dialog?.querySelector('button[aria-label="Reset view"]') as HTMLButtonElement | null;
    await act(async () => {
      resetBtn!.click();
    });
    expect(dialog?.querySelector('.cb-mermaid-zoom-readout')?.textContent).toBe('100%');

    await act(async () => {
      dialog!.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
    expect(document.body.querySelector('[data-streamdown="mermaid-fullscreen"]')).toBeNull();
  });

  it('supports two-finger pinch-to-zoom and midpoint pan in the fullscreen modal with clamping', async () => {
    const chart = 'flowchart LR\n  A[Start] --> B[Finish]';

    await act(async () => {
      root.render(<MermaidCodeBlock code={chart} language="mermaid" isIncomplete={false} />);
    });

    await waitForSelector(host, 'img.cb-mermaid-svg');
    const fsBtn = host.querySelector('button[aria-label="View fullscreen"]') as HTMLButtonElement | null;
    expect(fsBtn).not.toBeNull();

    await act(async () => {
      fsBtn!.click();
    });

    const dialog = document.body.querySelector('[data-streamdown="mermaid-fullscreen"]');
    const stage = dialog?.querySelector('.cb-mermaid-fullscreen-stage') as HTMLElement | null;
    const canvas = dialog?.querySelector('.cb-mermaid-fullscreen-canvas') as HTMLImageElement | null;
    const readout = dialog?.querySelector('.cb-mermaid-zoom-readout');
    expect(stage).not.toBeNull();
    expect(canvas).not.toBeNull();
    expect(readout?.textContent).toBe('100%');

    // Pinch-in zoom 100px -> 150px (150%) while shifting midpoint by (+25, +15)
    await act(async () => {
      dispatchTouch(stage!, 'touchstart', [{ x: 100, y: 100 }, { x: 200, y: 100 }]);
      dispatchTouch(stage!, 'touchmove', [{ x: 100, y: 115 }, { x: 250, y: 115 }]);
    });
    expect(stage!.classList.contains('is-dragging')).toBe(true);
    expect(readout?.textContent).toBe('150%');
    expect(canvas!.style.transform).toBe('translate(25px, 15px) scale(1.5)');

    // Expanding far beyond 4x clamps cleanly to 400%
    await act(async () => {
      dispatchTouch(stage!, 'touchmove', [{ x: 0, y: 115 }, { x: 600, y: 115 }]);
      dispatchTouch(stage!, 'touchend', [{ x: 0, y: 115 }]);
    });
    expect(stage!.classList.contains('is-dragging')).toBe(false);
    expect(readout?.textContent).toBe('400%');
    expect(canvas!.style.transform).toBe('translate(150px, 15px) scale(4)');

    // Shrinking far below 0.25x clamps cleanly to 25%
    await act(async () => {
      dispatchTouch(stage!, 'touchstart', [{ x: 0, y: 100 }, { x: 400, y: 100 }]);
      dispatchTouch(stage!, 'touchmove', [{ x: 195, y: 100 }, { x: 205, y: 100 }]);
      dispatchTouch(stage!, 'touchend', []);
    });
    expect(readout?.textContent).toBe('25%');
    expect(canvas!.style.transform).toBe('translate(150px, 15px) scale(0.25)');
  });
});
