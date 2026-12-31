import {
  memo, useCallback, useEffect, useId, useLayoutEffect, useRef, useState,
  type KeyboardEvent, type MouseEvent, type PointerEvent,
} from 'react';
import {
  Header, HeaderGlobalBar, HeaderMenuButton,
  HeaderMenuItem, HeaderName, HeaderNavigation, Menu, MenuItem, Theme,
} from '@carbon/react';
import { FastHeaderGlobalAction as HeaderGlobalAction, FastTag as Tag } from '../../components/FastCarbon';
import {
  Book, Home, ChevronDown, EventSchedule, Logout, Notification, Settings, SidePanelClose, SidePanelOpen, WifiOff,
} from '@carbon/icons-react';
import { useOptionalSession } from '../../api/sessionStore';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { navigateToSignOut } from '../auth/oauth';
import { GlobalNotifications } from './GlobalNotifications';

export interface TopbarProps {
  threadTitle?: string;
  mobileNavAvailable?: boolean;
  mobileNavOpen?: boolean;
  onToggleMobileNav?: () => void;
  mobileRightAvailable?: boolean;
  mobileRightOpen?: boolean;
  onToggleMobileRight?: () => void;
  onScrollToTop?: () => void;
  onSignOut?: () => void;
}

const navClick = (fn: () => void) => (e: MouseEvent) => { e.preventDefault(); fn(); };
const INTERACTIVE_TOPBAR_SELECTOR = 'a, button, input, select, textarea, [role="button"], [role="menuitem"], [role="menu"]';
const TOUCH_DOUBLE_TAP_MS = 350;
const TOUCH_DOUBLE_TAP_MAX_DIST_PX = 28;
const TOUCH_DBLCLICK_DEDUPE_MS = 450;

function isInteractiveTopbarTarget(target: EventTarget | null): boolean {
  return target instanceof Element && Boolean(target.closest(INTERACTIVE_TOPBAR_SELECTOR));
}

export const Topbar = memo(function Topbar({
  threadTitle,
  mobileNavAvailable = false,
  mobileNavOpen = false,
  onToggleMobileNav,
  mobileRightAvailable = false,
  mobileRightOpen = false,
  onToggleMobileRight,
  onScrollToTop,
  onSignOut,
}: TopbarProps) {
  const isThreadView = threadTitle !== undefined;
  const t = useSliceT(SHELL_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const actions = useStudioActions();
  const session = useOptionalSession();
  const banner = useStudioSelector((s) => s.studioBanner?.trim());
  const accountMenuId = useId();
  const bellBtnRef = useRef<HTMLButtonElement | null>(null);
  const viewerBtnRef = useRef<HTMLButtonElement | null>(null);
  const menuRef = useRef<HTMLUListElement | null>(null);
  const wasOpenOnTriggerDownRef = useRef(false);
  const lastTouchTapRef = useRef<{ time: number; x: number; y: number } | null>(null);
  const lastTouchDoubleTapAtRef = useRef(-Infinity);
  const [menuOpenForViewer, setMenuOpenForViewer] = useState<string | null>(null);
  const {
    viewer, streamReconnecting, serviceReadiness, centerView, dashboardExpandedPane,
    viewerAttention,
    enabledCronjobsCount, totalWikiPages,
  } = useStudioSelector(
    (s) => ({
      viewer: s.viewer,
      streamReconnecting: s.streamReconnecting,
      serviceReadiness: s.serviceReadiness,
      centerView: s.centerView,
      dashboardExpandedPane: s.dashboardExpandedPane,
      viewerAttention: s.getViewerAttention(),
      enabledCronjobsCount: s.cronjobs.reduce((n, j) => n + (j.enabled ? 1 : 0), 0),
      totalWikiPages: s.getVisibleProjects().reduce((sum, proj) => sum + (s.wikiByProject[proj.id]?.length ?? 0), 0),
    }),
    shallowEqual,
  );
  const pendingApprovalsCount = viewerAttention.actionableApprovalsCount;
  const unhandledCount = viewerAttention.totalAttentionCount;
  const bellLabel = unhandledCount > 0
    ? t('topbarNotificationsCount', { count: unhandledCount })
    : t('topbarNotificationsEmpty');
  const isBellActive = centerView === 'dashboard' && dashboardExpandedPane !== 'none';
  const accountMenuOpen = Boolean(viewer) && menuOpenForViewer === viewer;

  const closeAccountMenu = useCallback(() => {
    setMenuOpenForViewer(null);
  }, []);

  const openAccountMenu = useCallback(() => {
    if (!viewer) return;
    setMenuOpenForViewer(viewer);
  }, [viewer]);

  useLayoutEffect(() => {
    if (!accountMenuOpen) return undefined;
    const updateMenuPosition = () => {
      const btnEl = viewerBtnRef.current;
      const menuEl = menuRef.current;
      if (!btnEl || !menuEl) return;
      const btnRect = btnEl.getBoundingClientRect();
      const menuRect = menuEl.getBoundingClientRect();
      const margin = 8;
      const left = Math.max(
        margin,
        Math.min(btnRect.right - menuRect.width, window.innerWidth - menuRect.width - margin),
      );
      const top = Math.max(
        margin,
        Math.min(btnRect.bottom, window.innerHeight - menuRect.height - margin),
      );
      menuEl.style.insetInlineStart = `${left}px`;
      menuEl.style.insetInlineEnd = 'initial';
      menuEl.style.insetBlockStart = `${top}px`;
    };
    updateMenuPosition();
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(updateMenuPosition);
      if (menuRef.current) observer.observe(menuRef.current);
      if (viewerBtnRef.current) observer.observe(viewerBtnRef.current);
    }
    window.addEventListener('resize', updateMenuPosition);
    window.addEventListener('scroll', updateMenuPosition, true);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', updateMenuPosition);
      window.removeEventListener('scroll', updateMenuPosition, true);
    };
  }, [accountMenuOpen]);

  useEffect(() => {
    if (!accountMenuOpen) return undefined;
    const handleOutsidePointer = (e: Event) => {
      const target = e.target;
      if (!(target instanceof Node)) return;
      if (menuRef.current?.contains(target) || viewerBtnRef.current?.contains(target)) return;
      closeAccountMenu();
    };
    window.addEventListener('pointerdown', handleOutsidePointer, true);
    window.addEventListener('mousedown', handleOutsidePointer, true);
    return () => {
      window.removeEventListener('pointerdown', handleOutsidePointer, true);
      window.removeEventListener('mousedown', handleOutsidePointer, true);
    };
  }, [accountMenuOpen, closeAccountMenu]);

  const handleViewerPointerDown = useCallback((e: PointerEvent<HTMLButtonElement>) => {
    if (accountMenuOpen) {
      wasOpenOnTriggerDownRef.current = true;
      if (e.button === 0 && e.pointerType === 'mouse') e.preventDefault();
    } else {
      wasOpenOnTriggerDownRef.current = false;
    }
  }, [accountMenuOpen]);

  const handleViewerMouseDown = useCallback((e: MouseEvent<HTMLButtonElement>) => {
    if (accountMenuOpen) {
      wasOpenOnTriggerDownRef.current = true;
      if (e.button === 0) e.preventDefault();
    } else if (!wasOpenOnTriggerDownRef.current) {
      wasOpenOnTriggerDownRef.current = false;
    }
  }, [accountMenuOpen]);

  const handleViewerClick = useCallback(() => {
    const wasOpen = wasOpenOnTriggerDownRef.current;
    wasOpenOnTriggerDownRef.current = false;
    if (accountMenuOpen || wasOpen) closeAccountMenu();
    else openAccountMenu();
  }, [accountMenuOpen, closeAccountMenu, openAccountMenu]);

  const handleViewerKeyDown = useCallback((e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key === 'ArrowDown' && !accountMenuOpen) {
      e.preventDefault();
      wasOpenOnTriggerDownRef.current = false;
      openAccountMenu();
    }
  }, [accountMenuOpen, openAccountMenu]);

  const handleHeaderDoubleClick = useCallback((e: MouseEvent<HTMLElement>) => {
    if (isInteractiveTopbarTarget(e.target)) return;
    if (Date.now() - lastTouchDoubleTapAtRef.current < TOUCH_DBLCLICK_DEDUPE_MS) return;
    onScrollToTop?.();
  }, [onScrollToTop]);

  const handleHeaderPointerUp = useCallback((e: PointerEvent<HTMLElement>) => {
    if (e.pointerType !== 'touch' || !e.isPrimary) return;
    if (isInteractiveTopbarTarget(e.target)) {
      lastTouchTapRef.current = null;
      return;
    }
    const now = Date.now();
    const prev = lastTouchTapRef.current;
    if (
      prev &&
      now - prev.time <= TOUCH_DOUBLE_TAP_MS &&
      Math.hypot(e.clientX - prev.x, e.clientY - prev.y) <= TOUCH_DOUBLE_TAP_MAX_DIST_PX
    ) {
      lastTouchTapRef.current = null;
      lastTouchDoubleTapAtRef.current = now;
      onScrollToTop?.();
    } else {
      lastTouchTapRef.current = { time: now, x: e.clientX, y: e.clientY };
    }
  }, [onScrollToTop]);

  const handleSignOut = useCallback(() => {
    closeAccountMenu();
    if (onSignOut) {
      onSignOut();
      return;
    }
    if (session) {
      void session.signOut();
      return;
    }
    navigateToSignOut();
  }, [closeAccountMenu, onSignOut, session]);

  const wsUnavailable = serviceReadiness?.aigis === 'unavailable';
  const shareUnavailable = serviceReadiness?.babylon === 'unavailable';
  const degradedLabel =
    wsUnavailable && shareUnavailable
      ? tStore('serviceDegradedBoth')
      : wsUnavailable
        ? tStore('serviceDegradedWorkspace')
        : shareUnavailable
          ? tStore('serviceDegradedShare')
          : null;

  return (
    <>
      <Theme
        theme="g100"
        onDoubleClick={handleHeaderDoubleClick}
        onPointerUp={handleHeaderPointerUp}
      >
        <Header className={isThreadView ? 'cb-thread-shell' : undefined} aria-label={banner || 'Chobits Studio'}>
          {mobileNavAvailable && onToggleMobileNav && (
            <HeaderMenuButton aria-label={mobileNavOpen ? t('topbarMobileMenuCloseAria') : t('topbarMobileMenuAria')} isActive={mobileNavOpen} onClick={onToggleMobileNav} isCollapsible />
          )}

          {isThreadView && (
            <a className="cb-thread-home" href="#" aria-label={t('topbarBrandTooltip')} onClick={navClick(() => actions.openDashboard())}>
              <Home size={16} />
            </a>
          )}
          <HeaderName
            className={banner ? 'cb-header-brand cb-header-brand--custom' : 'cb-header-brand'}
            href="#"
            prefix={banner ? '' : 'Chobits'}
            title={banner ? `${banner} — ${t('topbarBrandTooltip')}` : t('topbarBrandTooltip')}
            onClick={navClick(() => actions.openDashboard())}
          >
            {banner || 'Studio'}
          </HeaderName>

          {isThreadView ? (
            <h1 className="cb-header-thread" title={threadTitle}>{threadTitle}</h1>
          ) : (
            <HeaderNavigation aria-label={t('topbarNavAria')}>
              <HeaderMenuItem href="#" isActive={centerView === 'dashboard'} onClick={navClick(() => actions.openDashboard())}>
                <span>{t('topbarDashboard')}</span>
              </HeaderMenuItem>

              <HeaderMenuItem href="#" isActive={centerView === 'wiki'} title={t('topbarWikiTitle')} onClick={navClick(() => actions.openGlobalWiki())}>
                <span className="cb-header-inline-icon"><Book size={16} aria-hidden="true" /><span>{t('topbarWiki')}</span></span>
                {totalWikiPages > 0 && <Tag size="sm" type="gray" className="cb-header-badge">{totalWikiPages}</Tag>}
              </HeaderMenuItem>

              <HeaderMenuItem href="#" isActive={centerView === 'cronjobs'} title={t('topbarCronjobsTitle')} onClick={navClick(() => actions.openCronjobsPage())}>
                <span className="cb-header-inline-icon"><EventSchedule size={16} aria-hidden="true" /><span>{t('topbarCronjobs')}</span></span>
                {enabledCronjobsCount > 0 && <Tag size="sm" type="gray" className="cb-header-badge">{enabledCronjobsCount}</Tag>}
              </HeaderMenuItem>
            </HeaderNavigation>
          )}

          <HeaderGlobalBar>
            {degradedLabel && (
              <div className="cb-header-degraded" role="status" data-testid="topbar-service-degraded">
                <Tag size="sm" type="warm-gray" title={degradedLabel}>{degradedLabel}</Tag>
              </div>
            )}

            {streamReconnecting && (
              <div className="cb-header-reconnecting" role="status" aria-label={t('topbarReconnecting')} title={t('topbarReconnecting')}>
                <WifiOff size={16} aria-hidden="true" />
                <span className="cb-hide-mobile">{t('topbarReconnecting')}</span>
              </div>
            )}

            <HeaderGlobalAction
              ref={bellBtnRef}
              className="cb-header-bell"
              aria-label={bellLabel}
              isActive={isBellActive}
              onClick={() => actions.openDashboardAttention()}
              tooltipAlignment="center"
              data-testid="topbar-notifications-btn"
            >
              <span className="cb-header-bell-icon-wrap">
                <Notification size={20} aria-hidden="true" />
                {unhandledCount > 0 && (
                  <span
                    className={`cb-header-bell-badge${pendingApprovalsCount > 0 ? ' is-urgent' : ''}`}
                    aria-hidden="true"
                    data-testid="topbar-notifications-badge"
                  >
                    {unhandledCount > 99 ? '99+' : unhandledCount}
                  </span>
                )}
              </span>
            </HeaderGlobalAction>

            {viewer && (
              <>
                <button
                  ref={viewerBtnRef}
                  type="button"
                  className="cb-header-viewer"
                  aria-label={t('topbarAccountMenuAria', { viewer })}
                  aria-haspopup="menu"
                  aria-expanded={accountMenuOpen}
                  aria-controls={accountMenuOpen ? accountMenuId : undefined}
                  onPointerDown={handleViewerPointerDown}
                  onMouseDown={handleViewerMouseDown}
                  onClick={handleViewerClick}
                  onKeyDown={handleViewerKeyDown}
                >
                  <Avatar address={viewer} size="sm" disablePopover />
                  <span className="cb-hide-mobile"><IdentityBadge address={viewer} disablePopover /></span>
                  <ChevronDown size={16} aria-hidden="true" className="cb-header-viewer-chevron cb-hide-mobile" />
                </button>
                <Menu
                  ref={menuRef}
                  id={accountMenuId}
                  className="cb-topbar-account-menu"
                  label={t('topbarAccountMenuLabel')}
                  open={accountMenuOpen}
                  onClose={closeAccountMenu}
                  legacyAutoalign={false}
                  size="md"
                  border
                >
                  <MenuItem
                    label={t('topbarSignOut')}
                    renderIcon={Logout}
                    onClick={handleSignOut}
                  />
                </Menu>
              </>
            )}

            <HeaderGlobalAction aria-label={t('topbarSettings')} isActive={centerView === 'settings'} onClick={() => actions.openUserSettings()} tooltipAlignment="end">
              <Settings size={20} />
            </HeaderGlobalAction>
            {mobileRightAvailable && onToggleMobileRight && (
              <HeaderGlobalAction aria-label={t('topbarMobileRightAria')} isActive={mobileRightOpen} onClick={onToggleMobileRight} tooltipAlignment="end">
                {mobileRightOpen ? <SidePanelClose size={20} /> : <SidePanelOpen size={20} />}
              </HeaderGlobalAction>
            )}
          </HeaderGlobalBar>
        </Header>
      </Theme>
      <GlobalNotifications anchorRef={bellBtnRef} />
    </>
  );
});
