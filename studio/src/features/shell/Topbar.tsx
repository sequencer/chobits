import { memo, useCallback, useId, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react';
import {
  Header, HeaderGlobalBar, HeaderMenuButton,
  HeaderMenuItem, HeaderName, HeaderNavigation, Menu, MenuItem, Theme,
} from '@carbon/react';
import { FastHeaderGlobalAction as HeaderGlobalAction, FastTag as Tag } from '../../components/FastCarbon';
import {
  Book, ChevronDown, Earth, EventSchedule, Logout, Settings, SidePanelClose, SidePanelOpen, WifiOff,
} from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { navigateToSignOut } from '../auth/oauth';

export interface TopbarProps {
  mobileNavAvailable?: boolean;
  mobileNavOpen?: boolean;
  onToggleMobileNav?: () => void;
  mobileRightAvailable?: boolean;
  mobileRightOpen?: boolean;
  onToggleMobileRight?: () => void;
  onSignOut?: () => void;
}

const navClick = (fn: () => void) => (e: MouseEvent) => { e.preventDefault(); fn(); };

export const Topbar = memo(function Topbar({
  mobileNavAvailable = false,
  mobileNavOpen = false,
  onToggleMobileNav,
  mobileRightAvailable = false,
  mobileRightOpen = false,
  onToggleMobileRight,
  onSignOut,
}: TopbarProps) {
  const t = useSliceT(SHELL_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const actions = useStudioActions();
  const accountMenuId = useId();
  const viewerBtnRef = useRef<HTMLButtonElement | null>(null);
  const [menuOpenForViewer, setMenuOpenForViewer] = useState<string | null>(null);
  const [accountMenuPos, setAccountMenuPos] = useState<[[number, number], [number, number]]>([[-1, -1], [-1, -1]]);
  const {
    viewer, streamReconnecting, serviceReadiness, centerView, siteConsoleOpen,
    enabledCronjobsCount, totalWikiPages,
  } = useStudioSelector(
    (s) => ({
      viewer: s.viewer,
      streamReconnecting: s.streamReconnecting,
      serviceReadiness: s.serviceReadiness,
      centerView: s.centerView,
      siteConsoleOpen: s.siteConsoleOpen,
      enabledCronjobsCount: s.cronjobs.reduce((n, j) => n + (j.enabled ? 1 : 0), 0),
      totalWikiPages: s.getVisibleProjects().reduce((sum, proj) => sum + (s.wikiByProject[proj.id]?.length ?? 0), 0),
    }),
    shallowEqual,
  );
  const accountMenuOpen = Boolean(viewer) && menuOpenForViewer === viewer;

  const closeAccountMenu = useCallback(() => {
    setMenuOpenForViewer(null);
  }, []);

  const openAccountMenu = useCallback(() => {
    if (!viewer) return;
    const el = viewerBtnRef.current;
    if (el) {
      const { left, top, right, bottom } = el.getBoundingClientRect();
      setAccountMenuPos([[left, right], [top, bottom]]);
    }
    setMenuOpenForViewer(viewer);
  }, [viewer]);

  const handleViewerMouseDown = useCallback((e: MouseEvent<HTMLButtonElement>) => {
    e.preventDefault();
    if (!accountMenuOpen && e.button === 0) e.currentTarget.focus();
  }, [accountMenuOpen]);

  const handleViewerClick = useCallback(() => {
    if (accountMenuOpen) closeAccountMenu();
    else openAccountMenu();
  }, [accountMenuOpen, closeAccountMenu, openAccountMenu]);

  const handleViewerKeyDown = useCallback((e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key === 'ArrowDown' && !accountMenuOpen) {
      e.preventDefault();
      openAccountMenu();
    }
  }, [accountMenuOpen, openAccountMenu]);

  const handleSignOut = useCallback(() => {
    closeAccountMenu();
    (onSignOut ?? navigateToSignOut)();
  }, [closeAccountMenu, onSignOut]);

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
    <Theme theme="g100">
      <Header aria-label="Chobits Studio">
        {mobileNavAvailable && onToggleMobileNav && (
          <HeaderMenuButton aria-label={mobileNavOpen ? t('topbarMobileMenuCloseAria') : t('topbarMobileMenuAria')} isActive={mobileNavOpen} onClick={onToggleMobileNav} isCollapsible />
        )}

        <HeaderName className="cb-header-brand" href="#" prefix="Chobits" title={t('topbarBrandTooltip')} onClick={navClick(() => actions.openDashboard())}>
          Studio
        </HeaderName>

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
                onMouseDown={handleViewerMouseDown}
                onClick={handleViewerClick}
                onKeyDown={handleViewerKeyDown}
              >
                <Avatar address={viewer} size="sm" disablePopover />
                <span className="cb-hide-mobile"><IdentityBadge address={viewer} disablePopover /></span>
                <ChevronDown size={16} aria-hidden="true" className="cb-header-viewer-chevron cb-hide-mobile" />
              </button>
              <Menu
                id={accountMenuId}
                label={t('topbarAccountMenuLabel')}
                open={accountMenuOpen}
                onClose={closeAccountMenu}
                x={accountMenuPos[0]}
                y={accountMenuPos[1]}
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

          <HeaderGlobalAction className="cb-hide-phone" aria-label={t('topbarSiteConsole')} isActive={siteConsoleOpen} onClick={() => actions.setSiteConsoleOpen(!siteConsoleOpen)} tooltipAlignment="end">
            <Earth size={20} />
          </HeaderGlobalAction>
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
  );
});
