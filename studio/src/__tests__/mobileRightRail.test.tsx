// @vitest-environment happy-dom
import '../lib/carbonSetup';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as api from '../api/httpClient';
import App from '../App';
import { PHONE_RAIL_WIDTH_PX } from '../lib/panelSizing';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_SITES, INITIAL_THREADS } from './fixtures';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

async function flushLazy() {
  for (let i = 0; i < 6; i++) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

function dragAcross(target: HTMLElement, start: number, end: number, pinch = false) {
  const finger = (identifier: number, clientX: number) => ({ identifier, clientX, clientY: 50, target });
  const list = (points: ReturnType<typeof finger>[]) =>
    Object.assign(points, { item: (index: number) => points[index] ?? null });
  const send = (type: string, x: number, others: ReturnType<typeof finger>[]) => {
    const moving = finger(0, x);
    const event = Object.assign(new Event(type, { bubbles: true, cancelable: true }), {
      touches: list(type === 'touchend' ? others : [moving, ...others]),
      changedTouches: list(type === 'touchstart' && others.length ? others : [moving]),
    });
    target.dispatchEvent(event);
    return event;
  };
  send('touchstart', start, []);
  const others = pinch ? [finger(1, 10)] : [];
  if (pinch) send('touchstart', start, others);
  const move = send('touchmove', end, others);
  send('touchend', end, others);
  return move;
}

const BASE_BOOTSTRAP = {
  bootId: 'boot-phone-rail',
  currentSeq: 1,
  peeringEnabled: false,
  viewer: 'alice@laptop',
  isSiteAdmin: false,
  preferences: { locale: 'en' as const },
  sites: INITIAL_SITES,
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
};

describe('Phone persistent right icon rail and wiki TOC toggle', () => {
  let container: HTMLDivElement;
  let root: Root | null = null;
  let originalInnerWidth: PropertyDescriptor | undefined;

  beforeEach(() => {
    container = document.createElement('div');
    document.body.appendChild(container);
    originalInnerWidth = Object.getOwnPropertyDescriptor(window, 'innerWidth');
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 375 });
    vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
    vi.spyOn(api, 'fetchThreadSecretGrants').mockResolvedValue([]);
  });

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    container.remove();
    if (originalInnerWidth) Object.defineProperty(window, 'innerWidth', originalInnerWidth);
    window.history.replaceState(null, '', '/');
    vi.restoreAllMocks();
  });

  it('keeps the narrow icon rail mounted on phone thread views, propagates --rail-width, and omits the topbar right toggle', async () => {
    window.history.replaceState(null, '', `/threads/${INITIAL_THREADS[0]!.iid}`);

    root = createRoot(container);
    await act(async () => {
      root!.render(<App initialBootstrap={BASE_BOOTSTRAP} />);
    });
    await flushLazy();

    const shell = container.querySelector<HTMLElement>('.gl-shell');
    expect(shell?.classList.contains('is-phone')).toBe(true);
    expect(shell?.classList.contains('has-session-rail')).toBe(true);
    expect(shell?.style.getPropertyValue('--rail-width')).toBe(`${PHONE_RAIL_WIDTH_PX}px`);

    const rail = container.querySelector<HTMLElement>('aside.session-rail');
    expect(rail).not.toBeNull();
    expect(container.querySelector('header button[aria-label="Open details panel"]')).toBeNull();

    const secretsBtn = rail!.querySelector<HTMLButtonElement>('[data-testid="rail-secrets-btn"]');
    expect(secretsBtn).not.toBeNull();
    await act(async () => {
      secretsBtn!.click();
    });
    await flushLazy();

    expect(container.querySelector('aside.gl-right')).not.toBeNull();
    expect(container.querySelector('.gl-mobile-sheet-bar')).not.toBeNull();
    expect(container.querySelector('.cb-mobile-sheet-tabs')).toBeNull();
    expect(secretsBtn!.getAttribute('aria-pressed')).toBe('true');

    await act(async () => {
      secretsBtn!.click();
    });
    await flushLazy();

    expect(container.querySelector('aside.gl-right')).toBeNull();
    expect(secretsBtn!.getAttribute('aria-pressed')).toBe('false');
  });

  it('leaves horizontal drags and pinches to drawer content while preserving explicit dismissal', async () => {
    window.history.replaceState(null, '', `/threads/${INITIAL_THREADS[0]!.iid}`);
    root = createRoot(container);
    await act(async () => {
      root!.render(<App initialBootstrap={BASE_BOOTSTRAP} />);
    });
    await flushLazy();

    const click = async (selector: string) => {
      await act(async () => container.querySelector<HTMLElement>(selector)!.click());
    };
    const openNav = 'header button[aria-label="Open navigation sidebar"]';
    await click(openNav);
    act(() => {
      expect(dragAcross(container.querySelector<HTMLElement>('.gl-left')!, 260, 40).defaultPrevented).toBe(false);
    });
    expect(container.querySelector('.mobile-nav-open')).not.toBeNull();
    await click('header button[aria-label="Close navigation sidebar"]');
    expect(container.querySelector('.mobile-nav-open')).toBeNull();
    await click(openNav);
    await click('.gl-mobile-backdrop');
    expect(container.querySelector('.mobile-nav-open')).toBeNull();

    await click('[data-testid="rail-secrets-btn"]');
    await flushLazy();
    const content = container.querySelector<HTMLElement>('.gl-right-scroll')!;
    act(() => {
      expect(dragAcross(content, 110, 260, true).defaultPrevented).toBe(false);
    });
    expect(container.querySelector('aside.gl-right')).not.toBeNull();
    await click('.gl-mobile-sheet-bar button');
    expect(container.querySelector('aside.gl-right')).toBeNull();
  });

  it('keeps the topbar toggle for mobile project wiki TOC where no right rail exists', async () => {
    window.history.replaceState(null, '', `/projects/${INITIAL_PROJECTS[0]!.id}/wiki`);

    root = createRoot(container);
    await act(async () => {
      root!.render(<App initialBootstrap={BASE_BOOTSTRAP} />);
    });
    await flushLazy();

    expect(container.querySelector('aside.session-rail')).toBeNull();
    const tocBtn = container.querySelector<HTMLButtonElement>('header button[aria-label="Open details panel"]');
    expect(tocBtn).not.toBeNull();
    expect(container.querySelector('aside.gl-right')).toBeNull();

    await act(async () => {
      tocBtn!.click();
    });
    await flushLazy();
    expect(container.querySelector('aside.gl-right')).not.toBeNull();

    await act(async () => {
      tocBtn!.click();
    });
    await flushLazy();
    expect(container.querySelector('aside.gl-right')).toBeNull();
  });
});
