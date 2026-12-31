// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { registerSessionCleanup } from '../../api/sessionCleanup';
import { useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { I18nProvider } from '../../i18n';
import {
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { navigateToSignOut, oauthSignOutUrl } from '../auth/oauth';
import { Topbar } from './Topbar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeBootstrap(viewer: string) {
  return {
    bootId: 'boot-topbar-test',
    currentSeq: 1,
    peeringEnabled: false,
    viewer,
    isSiteAdmin: false,
    sites: INITIAL_SITES,
    identities: INITIAL_IDENTITIES,
    projects: INITIAL_PROJECTS,
    threads: INITIAL_THREADS,
  };
}

function IdentityPopoverProbe() {
  const open = useStudioSelector((s) => s.identityPopover !== null);
  return <span data-testid="identity-popover-open">{String(open)}</span>;
}

describe('Topbar account menu and sign-out', () => {
  let container: HTMLDivElement;
  let root: Root | null = null;

  beforeEach(() => {
    container = document.createElement('div');
    document.body.appendChild(container);
  });

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    container.remove();
    vi.restoreAllMocks();
  });

  it('replaces global navigation with the current thread title only', async () => {
    root = createRoot(container);
    const threadTitle = 'Thread title';
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={makeBootstrap('alice@laptop')}>
              <Topbar threadTitle={threadTitle} />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });
    expect(container.querySelector('header nav')).toBeNull();
    expect(container.querySelector('.cb-header-thread')?.textContent).toBe(threadTitle);
    expect(container.querySelector('h1')?.title).toBe(threadTitle);
    expect(container.querySelector('.cds--icon-indicator')).toBeNull();
    expect(container.querySelector('a.cb-header-brand')).not.toBeNull();
  });

  it.each([
    [undefined, 'Chobits Studio'],
    ['   ', 'Chobits Studio'],
    ['  Lab <East>  ', 'Lab <East>'],
  ])('renders the site banner %j as the accessible dashboard link', async (studioBanner, expected) => {
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={{ ...makeBootstrap('alice@laptop'), studioBanner }}>
              <Topbar />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });
    const brand = container.querySelector('a.cb-header-brand');
    expect(brand?.textContent?.replace(/\s+/g, ' ')).toBe(expected);
    expect(brand?.closest('header')?.getAttribute('aria-label')).toBe(expected);
  });

  it('opens a menu with a sign-out item from the top-right account trigger without opening IdentityPopover', async () => {
    const onSignOut = vi.fn();
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={makeBootstrap('alice@laptop')}>
              <Topbar onSignOut={onSignOut} />
              <IdentityPopoverProbe />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    const trigger = container.querySelector('button.cb-header-viewer') as HTMLButtonElement | null;
    expect(trigger).not.toBeNull();
    expect(trigger!.getAttribute('aria-haspopup')).toBe('menu');
    expect(trigger!.getAttribute('aria-expanded')).toBe('false');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();

    // Clicking the badge inside the button opens the account menu instead of IdentityPopover.
    const badge = trigger!.querySelector('.gl-id') as HTMLElement | null;
    expect(badge).not.toBeNull();
    expect(badge!.getAttribute('role')).toBeNull();
    await act(async () => {
      badge!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
      badge!.click();
    });

    expect(trigger!.getAttribute('aria-expanded')).toBe('true');
    expect(container.querySelector('[data-testid="identity-popover-open"]')?.textContent).toBe('false');

    const menu = document.body.querySelector('[role="menu"]');
    expect(menu).not.toBeNull();
    const items = menu!.querySelectorAll('[role="menuitem"]');
    expect(items).toHaveLength(1);
    expect(items[0]!.textContent).toMatch(/登出|Sign out/);

    // Clicking the trigger again toggles the menu closed.
    await act(async () => {
      trigger!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
      trigger!.click();
    });
    expect(trigger!.getAttribute('aria-expanded')).toBe('false');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();

    // ArrowDown opens the menu and clicking the sign-out item closes it and calls onSignOut.
    await act(async () => {
      trigger!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
    });
    const signOutItem = document.body.querySelector('[role="menuitem"]') as HTMLElement | null;
    expect(signOutItem).not.toBeNull();

    await act(async () => {
      signOutItem!.click();
    });
    expect(onSignOut).toHaveBeenCalledTimes(1);
    expect(trigger!.getAttribute('aria-expanded')).toBe('false');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
  });

  it('cleans up session state and navigates to /oauth2/sign_out?rd=%2F on sign-out', () => {
    const cleanup = vi.fn();
    const navigate = vi.fn();
    const unregister = registerSessionCleanup(cleanup);
    try {
      expect(oauthSignOutUrl()).toBe('/oauth2/sign_out?rd=%2F');
      navigateToSignOut(navigate);
      expect(cleanup).toHaveBeenCalledTimes(1);
      expect(navigate).toHaveBeenCalledWith('/oauth2/sign_out?rd=%2F');
      expect(cleanup.mock.invocationCallOrder[0]).toBeLessThan(navigate.mock.invocationCallOrder[0]!);
    } finally {
      unregister();
    }
  });

  it('keeps account menu closed when blur precedes click on trigger and closes on outside pointerdown', async () => {
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={makeBootstrap('alice@laptop')}>
              <Topbar onSignOut={vi.fn()} />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    const trigger = container.querySelector('button.cb-header-viewer') as HTMLButtonElement | null;
    expect(trigger).not.toBeNull();

    // Open the menu and verify immediate shown class and z-index hook class.
    await act(async () => {
      trigger!.click();
    });
    const menu = document.body.querySelector('[role="menu"]') as HTMLElement | null;
    expect(menu).not.toBeNull();
    expect(menu!.classList.contains('cb-topbar-account-menu')).toBe(true);
    expect(menu!.classList.contains('cds--menu--shown')).toBe(true);

    // Simulate a touch/pointer blur closing the menu between pointerdown and click on the trigger.
    await act(async () => {
      trigger!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
      menu!.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: null }));
    });
    expect(document.body.querySelector('[role="menu"]')).toBeNull();

    await act(async () => {
      trigger!.click();
    });
    expect(trigger!.getAttribute('aria-expanded')).toBe('false');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();

    // Re-open and verify outside pointerdown closes the menu even without a blur event.
    await act(async () => {
      trigger!.click();
    });
    expect(document.body.querySelector('[role="menu"]')).not.toBeNull();

    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
    });
    expect(trigger!.getAttribute('aria-expanded')).toBe('false');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
  });

  it('invokes onScrollToTop when double-clicking or double-tapping empty topbar space, and ignores interactive controls', async () => {
    const onScrollToTop = vi.fn();

    root = createRoot(container);
    await act(async () => {
      root!.render(
        <StudioFeatureFlags>
          <I18nProvider>
            <StudioProvider initialBootstrap={makeBootstrap('alice@laptop')}>
              <Topbar onScrollToTop={onScrollToTop} />
            </StudioProvider>
          </I18nProvider>
        </StudioFeatureFlags>,
      );
    });

    const header = container.querySelector('header') as HTMLElement | null;
    expect(header).not.toBeNull();

    // Double-clicking interactive links/buttons must not invoke onScrollToTop.
    const brandLink = container.querySelector('a.cb-header-brand') as HTMLElement;
    const bellBtn = container.querySelector('[data-testid="topbar-notifications-btn"]') as HTMLElement;
    await act(async () => {
      brandLink.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
      bellBtn.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    });
    expect(onScrollToTop).not.toHaveBeenCalled();

    // Double-clicking the empty header bar invokes onScrollToTop.
    await act(async () => {
      header!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    });
    expect(onScrollToTop).toHaveBeenCalledTimes(1);

    // Touch double-tap on empty header space invokes onScrollToTop once and deduplicates a follow-up dblclick.
    onScrollToTop.mockClear();
    const makeTouchUp = () =>
      new PointerEvent('pointerup', {
        bubbles: true,
        cancelable: true,
        pointerType: 'touch',
        isPrimary: true,
        clientX: 120,
        clientY: 20,
      });
    await act(async () => {
      header!.dispatchEvent(makeTouchUp());
      header!.dispatchEvent(makeTouchUp());
      header!.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    });
    expect(onScrollToTop).toHaveBeenCalledTimes(1);
  });
});
