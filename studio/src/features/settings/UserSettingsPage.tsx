import { Check, Languages, Moon, Sun } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleName } from '../../lib/identityPrettifier';

export function UserSettingsPage() {
  const { locale, setLocale } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const { centerView, theme, setTheme, viewer, getIdentity, sites, openDashboard } = useStudio();

  if (centerView !== 'settings') return null;

  const info = getIdentity(viewer);
  const viewerParsed = parseIdentityAddress(info?.address ?? viewer);
  const siteId = info?.site ?? viewerParsed.site;
  const siteInfo = sites.find((s) => s.id === siteId);

  return (
    <main className="gl-dashboard">
      <div className="gl-dash-container">
        <div className="gl-dash-head">
          <div>
            <button
              type="button"
              className="btn-subtle"
              onClick={openDashboard}
              style={{ marginLeft: -8, marginBottom: 4 }}
            >
              {t('settingsBackToDashboard')}
            </button>
            <h1>{t('settingsTitle')}</h1>
            <div style={{ fontSize: 13, color: 'var(--text-muted)', marginTop: 2 }}>
              {t('settingsSubtitlePrefix')} <IdentityBadge address={viewer} alwaysFull />
            </div>
          </div>
        </div>

        {/* Signed-in identity overview */}
        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('settingsProfileSection')}</span>
            </div>
          </div>
          <div style={{ padding: 16, display: 'flex', alignItems: 'center', gap: 14, flexWrap: 'wrap' }}>
            <Avatar address={viewer} size="xl" />
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0, flex: 1 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                <strong style={{ fontSize: 16 }}>{info?.displayName ?? formatVisibleName(viewer)}</strong>
                <IdentityBadge address={viewer} alwaysFull />
              </div>
              {viewerParsed.uuid ? (
                <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                  ~{viewerParsed.uuid}
                </div>
              ) : null}
              <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                {t('settingsRoleLabel')}: {info?.role ?? 'Collaborator'}
                {siteInfo ? (
                  <>
                    {' · '}
                    {t('settingsHomeSite')}: {siteInfo.label}{' '}
                    <span className="mono" style={{ color: 'var(--text-muted)' }}>
                      ({siteInfo.id})
                    </span>
                  </>
                ) : null}
              </div>
            </div>
          </div>
        </section>

        {/* Appearance & Theme settings */}
        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('settingsAppearanceSection')}</span>
            </div>
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {t('settingsThemeDesc')}
            </span>
          </div>
          <div style={{ padding: 16 }}>
            <div className="gl-settings-grid" role="radiogroup" aria-label={t('settingsAppearanceSection')}>
              <button
                type="button"
                role="radio"
                aria-checked={theme === 'light'}
                className={`gl-settings-option ${theme === 'light' ? 'active' : ''}`}
                onClick={() => setTheme('light')}
              >
                <div className="gl-settings-option-head">
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}>
                    <Sun size={15} />
                    <span>{t('settingsThemeLightTitle')}</span>
                  </span>
                  {theme === 'light' && (
                    <span className="gl-badge blue">
                      <Check size={12} />
                      <span>{t('settingsActiveBadge')}</span>
                    </span>
                  )}
                </div>
                <span className="gl-settings-option-desc">{t('settingsThemeLightDesc')}</span>
              </button>

              <button
                type="button"
                role="radio"
                aria-checked={theme === 'dark'}
                className={`gl-settings-option ${theme === 'dark' ? 'active' : ''}`}
                onClick={() => setTheme('dark')}
              >
                <div className="gl-settings-option-head">
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}>
                    <Moon size={15} />
                    <span>{t('settingsThemeDarkTitle')}</span>
                  </span>
                  {theme === 'dark' && (
                    <span className="gl-badge blue">
                      <Check size={12} />
                      <span>{t('settingsActiveBadge')}</span>
                    </span>
                  )}
                </div>
                <span className="gl-settings-option-desc">{t('settingsThemeDarkDesc')}</span>
              </button>
            </div>
          </div>
        </section>

        {/* i18n Language settings */}
        <section className="gl-dash-section">
          <div className="gl-dash-section-head">
            <div className="gl-dash-section-title">
              <span>{t('settingsLanguageSection')}</span>
            </div>
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {t('settingsLanguageDesc')}
            </span>
          </div>
          <div style={{ padding: 16 }}>
            <div className="gl-settings-grid" role="radiogroup" aria-label={t('settingsLanguageSection')}>
              <button
                type="button"
                role="radio"
                aria-checked={locale === 'zh-CN'}
                className={`gl-settings-option ${locale === 'zh-CN' ? 'active' : ''}`}
                onClick={() => setLocale('zh-CN')}
              >
                <div className="gl-settings-option-head">
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}>
                    <Languages size={15} />
                    <span>{t('settingsLangZhTitle')}</span>
                  </span>
                  {locale === 'zh-CN' && (
                    <span className="gl-badge blue">
                      <Check size={12} />
                      <span>{t('settingsActiveBadge')}</span>
                    </span>
                  )}
                </div>
                <span className="gl-settings-option-desc">{t('settingsLangZhDesc')}</span>
              </button>

              <button
                type="button"
                role="radio"
                aria-checked={locale === 'en'}
                className={`gl-settings-option ${locale === 'en' ? 'active' : ''}`}
                onClick={() => setLocale('en')}
              >
                <div className="gl-settings-option-head">
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}>
                    <Languages size={15} />
                    <span>{t('settingsLangEnTitle')}</span>
                  </span>
                  {locale === 'en' && (
                    <span className="gl-badge blue">
                      <Check size={12} />
                      <span>{t('settingsActiveBadge')}</span>
                    </span>
                  )}
                </div>
                <span className="gl-settings-option-desc">{t('settingsLangEnDesc')}</span>
              </button>
            </div>
          </div>
        </section>
      </div>
    </main>
  );
}
