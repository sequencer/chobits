import {
  Header,
  HeaderGlobalAction,
  HeaderGlobalBar,
  HeaderMenuButton,
  HeaderMenuItem,
  HeaderName,
  HeaderNavigation,
  Tag,
  Theme,
} from '@carbon/react';
import {
  Archive,
  Book,
  Earth,
  EventSchedule,
  Settings,
  SidePanelClose,
  SidePanelOpen,
  WifiOff,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';

export interface TopbarProps {
  mobileNavAvailable?: boolean;
  mobileNavOpen?: boolean;
  onToggleMobileNav?: () => void;
  mobileRightAvailable?: boolean;
  mobileRightOpen?: boolean;
  onToggleMobileRight?: () => void;
}

export function Topbar({
  mobileNavAvailable = false,
  mobileNavOpen = false,
  onToggleMobileNav,
  mobileRightAvailable = false,
  mobileRightOpen = false,
  onToggleMobileRight,
}: TopbarProps) {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    streamReconnecting,
    centerView,
    directoryOpen,
    setDirectoryOpen,
    archivedThreadsOpen,
    setArchivedThreadsOpen,
    openDashboard,
    openGlobalWiki,
    openCronjobsPage,
    openUserSettings,
    getVisibleProjects,
    wikiByProject,
    cronjobs,
    getDashboardActionableCount,
  } = useStudio();

  const actionableCount = getDashboardActionableCount();
  const enabledCronjobsCount = cronjobs.filter((j) => j.enabled).length;
  const totalWikiPages = getVisibleProjects().reduce(
    (sum, proj) => sum + (wikiByProject[proj.id]?.length ?? 0),
    0,
  );

  return (
    <Theme theme="g100">
      <Header aria-label="Chobits Studio">
        {mobileNavAvailable && onToggleMobileNav && (
          <HeaderMenuButton
            aria-label={mobileNavOpen ? t('topbarMobileMenuCloseAria') : t('topbarMobileMenuAria')}
            isActive={mobileNavOpen}
            onClick={onToggleMobileNav}
            isCollapsible
          />
        )}

        <HeaderName
          href="#"
          prefix="Chobits"
          title={t('topbarBrandTooltip')}
          onClick={(e) => {
            e.preventDefault();
            openDashboard();
          }}
        >
          Studio
        </HeaderName>

        <HeaderNavigation aria-label={t('topbarNavAria')}>
          <HeaderMenuItem
            href="#"
            isActive={centerView === 'dashboard'}
            onClick={(e) => {
              e.preventDefault();
              openDashboard();
            }}
          >
            <span>{t('topbarDashboard')}</span>
            {actionableCount > 0 && (
              <Tag size="sm" type="blue" className="cb-header-badge">
                {actionableCount}
              </Tag>
            )}
          </HeaderMenuItem>

          <HeaderMenuItem
            href="#"
            isActive={centerView === 'wiki'}
            title={t('topbarWikiTitle')}
            onClick={(e) => {
              e.preventDefault();
              openGlobalWiki();
            }}
          >
            <span className="cb-header-inline-icon">
              <Book size={16} aria-hidden="true" />
              <span>{t('topbarWiki')}</span>
            </span>
            {totalWikiPages > 0 && (
              <Tag size="sm" type="gray" className="cb-header-badge">
                {totalWikiPages}
              </Tag>
            )}
          </HeaderMenuItem>

          <HeaderMenuItem
            href="#"
            isActive={centerView === 'cronjobs'}
            title={t('topbarCronjobsTitle')}
            onClick={(e) => {
              e.preventDefault();
              openCronjobsPage();
            }}
          >
            <span className="cb-header-inline-icon">
              <EventSchedule size={16} aria-hidden="true" />
              <span>{t('topbarCronjobs')}</span>
            </span>
            {enabledCronjobsCount > 0 && (
              <Tag size="sm" type="gray" className="cb-header-badge">
                {enabledCronjobsCount}
              </Tag>
            )}
          </HeaderMenuItem>
        </HeaderNavigation>

        <HeaderGlobalBar>
          {streamReconnecting && (
            <div
              className="cb-header-reconnecting"
              role="status"
              aria-label={t('topbarReconnecting')}
              title={t('topbarReconnecting')}
            >
              <WifiOff size={16} aria-hidden="true" />
              <span className="cb-hide-mobile">{t('topbarReconnecting')}</span>
            </div>
          )}

          {viewer && (
            <div className="cb-header-viewer" aria-label={viewer}>
              <Avatar address={viewer} size="sm" />
              <span className="cb-hide-mobile">
                <IdentityBadge address={viewer} />
              </span>
            </div>
          )}

          <HeaderGlobalAction
            aria-label={t('topbarDirectory')}
            isActive={directoryOpen}
            onClick={() => setDirectoryOpen(!directoryOpen)}
            tooltipAlignment="end"
          >
            <Earth size={20} />
          </HeaderGlobalAction>

          <HeaderGlobalAction
            aria-label={t('archivedThreadsModalTitle')}
            isActive={archivedThreadsOpen}
            onClick={() => setArchivedThreadsOpen(!archivedThreadsOpen)}
            tooltipAlignment="end"
          >
            <Archive size={20} />
          </HeaderGlobalAction>

          <HeaderGlobalAction
            aria-label={t('topbarSettings')}
            isActive={centerView === 'settings'}
            onClick={() => openUserSettings()}
            tooltipAlignment="end"
          >
            <Settings size={20} />
          </HeaderGlobalAction>

          {mobileRightAvailable && onToggleMobileRight && (
            <HeaderGlobalAction
              aria-label={t('topbarMobileRightAria')}
              isActive={mobileRightOpen}
              onClick={onToggleMobileRight}
              tooltipAlignment="end"
            >
              {mobileRightOpen ? <SidePanelClose size={20} /> : <SidePanelOpen size={20} />}
            </HeaderGlobalAction>
          )}
        </HeaderGlobalBar>
      </Header>
    </Theme>
  );
}
