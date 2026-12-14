import { useEffect, useRef, useState } from 'react';
import { BookOpen, Check, ChevronDown, Settings } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';

export function Topbar() {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    setViewer,
    identities,
    centerView,
    openDashboard,
    openGlobalWiki,
    openUserSettings,
    getVisibleProjects,
    wikiByProject,
    getDashboardActionableCount,
  } = useStudio();

  const [menuOpen, setMenuOpen] = useState(false);
  const dropdownRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!menuOpen) return;

    const handlePointerDown = (event: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(event.target as Node)) {
        setMenuOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setMenuOpen(false);
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [menuOpen]);

  const actionableCount = getDashboardActionableCount();
  const totalWikiPages = getVisibleProjects().reduce(
    (sum, proj) => sum + (wikiByProject[proj.id]?.length ?? 0),
    0,
  );
  const humanIdentities = identities.filter((id) => id.kind === 'human');

  return (
    <header className="gl-topbar">
      <div className="gl-top-left">
        <button
          type="button"
          className="gl-breadcrumb gl-brand-btn"
          onClick={openDashboard}
          title={t('topbarBrandTooltip')}
        >
          <span className="gl-tanuki">M</span>
          <strong style={{ fontSize: 14 }}>Misakas Studio</strong>
        </button>

        <span
          aria-hidden="true"
          style={{
            width: 1,
            height: 20,
            background: 'var(--border)',
            flexShrink: 0,
          }}
        />

        <nav className="gl-top-nav" aria-label={t('topbarNavAria')}>
          <button
            type="button"
            className={`gl-nav-tab ${centerView === 'dashboard' ? 'active' : ''}`}
            onClick={openDashboard}
          >
            <span>{t('topbarDashboard')}</span>
            {actionableCount > 0 && <span className="gl-badge blue">{actionableCount}</span>}
          </button>
          <button
            type="button"
            className={`gl-nav-tab ${centerView === 'wiki' ? 'active' : ''}`}
            onClick={openGlobalWiki}
            title={t('topbarWikiTitle')}
            aria-current={centerView === 'wiki' ? 'page' : undefined}
          >
            <BookOpen size={14} aria-hidden="true" />
            <span>{t('topbarWiki')}</span>
            {totalWikiPages > 0 && <span className="gl-badge">{totalWikiPages}</span>}
          </button>
        </nav>
      </div>

      <div className="gl-top-actions">
        <div className="viewer-dropdown" ref={dropdownRef}>
          <button
            type="button"
            className="viewer-btn"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            title={t('topbarSwitchViewerTitle')}
            onClick={() => setMenuOpen((prev) => !prev)}
          >
            <Avatar address={viewer} size="sm" disablePopover />
            <IdentityBadge address={viewer} disablePopover />
            <ChevronDown size={13} style={{ color: 'var(--text-muted)', marginLeft: 2 }} />
          </button>

          {menuOpen && (
            <div className="viewer-menu" role="menu" aria-label={t('topbarSwitchViewerAria')}>
              {humanIdentities.map((human) => {
                const isActive = human.address === viewer;
                return (
                  <button
                    key={human.address}
                    type="button"
                    role="menuitemradio"
                    aria-checked={isActive}
                    className={`viewer-menu-item ${isActive ? 'active' : ''}`}
                    onClick={() => {
                      setViewer(human.address);
                      setMenuOpen(false);
                    }}
                  >
                    <Avatar address={human.address} size="sm" disablePopover />
                    <span
                      style={{
                        display: 'flex',
                        flexDirection: 'column',
                        alignItems: 'flex-start',
                        lineHeight: 1.25,
                        flex: 1,
                        minWidth: 0,
                      }}
                    >
                      <IdentityBadge address={human.address} alwaysFull disablePopover />
                      <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                        {human.displayName} · {human.role}
                      </span>
                    </span>
                    {isActive && (
                      <Check size={14} style={{ color: 'var(--blue)', flexShrink: 0 }} />
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <button
          type="button"
          className={`btn-sm ${centerView === 'settings' ? 'btn-confirm' : ''}`}
          onClick={() => openUserSettings()}
          title={t('topbarSettingsTitle')}
          aria-current={centerView === 'settings' ? 'page' : undefined}
        >
          <Settings size={14} />
          <span>{t('topbarSettings')}</span>
        </button>
      </div>
    </header>
  );
}
