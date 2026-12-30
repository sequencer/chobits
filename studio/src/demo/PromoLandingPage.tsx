import { useBrowserLocale, useBrowserTheme } from '../lib/browserPreferences';
import type { UserPreferences } from '../types/models';
import { useCallback, useState, type JSX } from 'react';
import {
  Button,
  Column,
  Content,
  GlobalTheme,
  Grid,
  Header,
  HeaderGlobalBar,
  HeaderMenuItem,
  HeaderName,
  HeaderNavigation,
  Theme,
} from '@carbon/react';
import { FastCodeSnippet as CodeSnippet, FastHeaderGlobalAction as HeaderGlobalAction } from '../components/FastCarbon';
import { ArrowDown, ArrowRight, Asleep, Launch, Light } from '@carbon/icons-react';
import type { DemoLocale, DemoScenarioCopy } from './demoMessages';
import {
  HeroPosterDiagram,
  PromoFeatureDiagram,
} from './PromoDiagrams';
import {
  AccountPoolStudioPreview,
  ExecutionGateStudioPreview,
  StudioWorkbenchPreview,
  WorkspacePreviewShowcase,
  TeamThreadStudioPreview,
  WorkbenchFlowStudioPreview,
} from './PromoStudioPreviews';
import {
  PROMO_CATALOG,
  PROMO_CLI_SNIPPET,
  PROMO_NIXOS_SNIPPET,
  type PromoComparisonSection,
} from './promoMessages';
import '../styles/carbon-code-snippet.scss';
import './promo.scss';

export interface PromoLandingPageProps {
  onLaunchFullscreenStudio: (options?: {
    scenarioId?: DemoScenarioCopy['id'];
    persona?: string;
  }) => void;
}

function ComparisonSection({
  id,
  alt,
  locale,
  section,
  onTryPreviews,
}: {
  id: string;
  alt?: boolean;
  locale: DemoLocale;
  section: PromoComparisonSection;
  onTryPreviews?: () => void;
}): JSX.Element {
  return (
    <section
      id={id}
      className={`cb-promo-section${alt ? ' cb-promo-section--alt' : ''}`}
    >
      <Grid className="cb-promo-section-head-grid">
        <Column sm={4} md={8} lg={16}>
          <div className="cb-promo-section-head">
            <span className="cb-promo-eyebrow">
              {section.index} / {section.eyebrow}
            </span>
            <h2 className="cb-promo-section-title">{section.title}</h2>
            <p className="cb-promo-section-subtitle">{section.subtitle}</p>
          </div>
        </Column>
      </Grid>

      <div className="cb-promo-feature-list">
        {section.items.map((item) => (
          <div key={item.id} className="cb-promo-feature-row">
            <Grid className="cb-promo-feature-grid">
              <Column sm={4} md={2} lg={2}>
                <span className="cb-promo-feature-index">{item.index}</span>
              </Column>
              <Column sm={4} md={6} lg={5}>
                <div className="cb-promo-feature-copy">
                  <p className="cb-promo-feature-contrast">{item.contrast}</p>
                  <h3 className="cb-promo-feature-title">{item.title}</h3>
                  <p className="cb-promo-feature-body">{item.body}</p>
                  {item.id === 'previews' && onTryPreviews && (
                    <div className="cb-promo-cta-row">
                      <Button size="sm" kind="tertiary" renderIcon={ArrowRight} onClick={onTryPreviews}>
                        {PROMO_CATALOG[locale].showcase.try}
                      </Button>
                    </div>
                  )}
                </div>
              </Column>
              <Column sm={4} md={8} lg={9}>
                {item.id === 'workspace' ? (
                  <WorkbenchFlowStudioPreview locale={locale} />
                ) : item.id === 'collab' ? (
                  <TeamThreadStudioPreview locale={locale} />
                ) : item.id === 'previews' ? (
                  <WorkspacePreviewShowcase copy={PROMO_CATALOG[locale].showcase} />
                ) : item.id === 'pool' ? (
                  <AccountPoolStudioPreview locale={locale} />
                ) : item.id === 'gate' ? (
                  <ExecutionGateStudioPreview locale={locale} />
                ) : (
                  <div className="cb-promo-diagram-frame">
                    <PromoFeatureDiagram id={item.id} />
                  </div>
                )}
              </Column>
            </Grid>
          </div>
        ))}
      </div>
    </section>
  );
}

export function PromoLandingPage({
  onLaunchFullscreenStudio,
}: PromoLandingPageProps): JSX.Element {
  const [themePreference, setThemeMode] = useState<UserPreferences['theme']>('auto');
  const themeMode = useBrowserTheme(themePreference);
  const [localePreference, setLocale] = useState<UserPreferences['locale']>('auto');
  const locale = useBrowserLocale(localePreference);

  const promo = PROMO_CATALOG[locale];

  const launchStudio = useCallback(
    () => onLaunchFullscreenStudio(),
    [onLaunchFullscreenStudio],
  );

  const toggleTheme = useCallback(() => {
    const next = themeMode === 'light' ? 'dark' : 'light';
    setThemeMode(next);
  }, [themeMode]);

  const toggleLocale = useCallback(() => {
    const next = locale === 'zh-CN' ? 'en' : 'zh-CN';
    setLocale(next);
  }, [locale]);

  const scrollTo = (id: string) => {
    if (typeof document !== 'undefined') {
      document.getElementById(id)?.scrollIntoView({ behavior: 'smooth' });
    }
  };

  const navItems: [string, string][] = [
    ['beyond-cli', promo.navBeyondCli],
    ['beyond-web', promo.navBeyondWeb],
    ['demo', promo.navDemo],
    ['deploy', promo.navDeploy],
  ];

  const codeCards: [string, string, string][] = [
    [promo.deploy.cliTitle, promo.deploy.cliDesc, PROMO_CLI_SNIPPET],
    [promo.deploy.nixTitle, promo.deploy.nixDesc, PROMO_NIXOS_SNIPPET],
  ];

  return (
    <GlobalTheme theme={themeMode === 'dark' ? 'g100' : 'g10'}>
      <div className="cb-promo-root" data-promo-page="true">
        <Theme theme="g100">
          <Header aria-label="Chobits Studio">
            <HeaderName href="#top" prefix="Chobits">
              Studio
            </HeaderName>
            <HeaderNavigation aria-label="Sections">
              {navItems.map(([id, label]) => (
                <HeaderMenuItem
                  key={id}
                  href={`#${id}`}
                  onClick={(e) => {
                    e.preventDefault();
                    scrollTo(id);
                  }}
                >
                  {label}
                </HeaderMenuItem>
              ))}
            </HeaderNavigation>
            <HeaderGlobalBar>
              <Button
                kind="ghost"
                size="lg"
                className="cb-promo-header-lang"
                onClick={toggleLocale}
              >
                {promo.navLangBtn}
              </Button>
              <HeaderGlobalAction
                aria-label={promo.navThemeAria}
                onClick={toggleTheme}
                tooltipAlignment="end"
              >
                {themeMode === 'dark' ? <Light size={20} /> : <Asleep size={20} />}
              </HeaderGlobalAction>
              <Button
                kind="primary"
                size="lg"
                className="cb-promo-header-launch"
                renderIcon={Launch}
                onClick={launchStudio}
              >
                {promo.navLaunchStudio}
              </Button>
            </HeaderGlobalBar>
          </Header>
        </Theme>

        <Content className="cb-promo-content">
          {/* 00 · Poster Hero */}
          <section id="top" className="cb-promo-hero">
            <Grid className="cb-promo-hero-grid">
              <Column sm={4} md={8} lg={8}>
                <div className="cb-promo-hero-copy">
                  <span className="cb-promo-eyebrow">{promo.heroIndex}</span>
                  <h1 className="cb-promo-hero-title">{promo.heroTitle}</h1>
                  <p className="cb-promo-hero-subtitle">{promo.heroSubtitle}</p>
                  <div className="cb-promo-cta-row">
                    <Button
                      kind="primary"
                      size="lg"
                      renderIcon={ArrowRight}
                      onClick={launchStudio}
                    >
                      {promo.heroPrimaryCta}
                    </Button>
                    <Button
                      kind="tertiary"
                      size="lg"
                      renderIcon={ArrowDown}
                      onClick={() => scrollTo('beyond-cli')}
                    >
                      {promo.heroSecondaryCta}
                    </Button>
                  </div>
                </div>
              </Column>
              <Column sm={4} md={8} lg={8}>
                <div className="cb-promo-hero-visual">
                  <HeroPosterDiagram />
                </div>
              </Column>
            </Grid>

            <div className="cb-promo-colophon">
              <Grid className="cb-promo-colophon-grid">
                {promo.heroSpecs.map((spec) => (
                  <Column key={spec.label} sm={4} md={4} lg={4}>
                    <div className="cb-promo-spec">
                      <span className="cb-promo-spec-label">{spec.label}</span>
                      <span className="cb-promo-spec-value">{spec.value}</span>
                    </div>
                  </Column>
                ))}
              </Grid>
            </div>
          </section>

          {/* 01 · Beyond Raw CLI */}
          <ComparisonSection
            id="beyond-cli"
            alt
            locale={locale}
            section={promo.beyondCli}
            onTryPreviews={() => onLaunchFullscreenStudio({ scenarioId: 'preview' })}
          />

          {/* 02 · Beyond Other Web Harnesses */}
          <ComparisonSection
            id="beyond-web"
            locale={locale}
            section={promo.beyondWeb}
          />

          {/* 03 · Developer Demo Entry */}
          <Theme theme="g100">
            <section id="demo" className="cb-promo-demo-band">
              <Grid className="cb-promo-demo-grid">
                <Column sm={4} md={8} lg={7}>
                  <div className="cb-promo-demo-copy">
                    <span className="cb-promo-eyebrow">
                      {promo.demoEntry.index} / {promo.demoEntry.eyebrow}
                    </span>
                    <h2 className="cb-promo-section-title">
                      {promo.demoEntry.title}
                    </h2>
                    <p className="cb-promo-section-subtitle">
                      {promo.demoEntry.subtitle}
                    </p>
                    <div className="cb-promo-cta-row">
                      <Button
                        kind="primary"
                        size="lg"
                        renderIcon={Launch}
                        onClick={launchStudio}
                      >
                        {promo.demoEntry.cta}
                      </Button>
                    </div>
                    <p className="cb-promo-demo-meta">{promo.demoEntry.meta}</p>
                  </div>
                </Column>
                <Column sm={4} md={8} lg={9}>
                  <StudioWorkbenchPreview
                    locale={locale}
                    themeMode={themeMode}
                  />
                </Column>
              </Grid>
            </section>
          </Theme>

          {/* 04 · Deploy */}
          <section id="deploy" className="cb-promo-section">
            <Grid className="cb-promo-section-head-grid">
              <Column sm={4} md={8} lg={16}>
                <div className="cb-promo-section-head">
                  <span className="cb-promo-eyebrow">
                    {promo.deploy.index} / {promo.deploy.eyebrow}
                  </span>
                  <h2 className="cb-promo-section-title">{promo.deploy.title}</h2>
                  <p className="cb-promo-section-subtitle">
                    {promo.deploy.subtitle}
                  </p>
                </div>
              </Column>
            </Grid>

            <Grid className="cb-promo-deploy-grid">
              {codeCards.map(([title, desc, snippet]) => (
                <Column key={title} sm={4} md={8} lg={8}>
                  <div className="cb-promo-code-block">
                    <h3 className="cb-promo-code-title">{title}</h3>
                    <p className="cb-promo-code-desc">{desc}</p>
                    <CodeSnippet type="multi" feedback="Copied">
                      {snippet}
                    </CodeSnippet>
                  </div>
                </Column>
              ))}
            </Grid>
          </section>

          {/* Footer */}
          <Theme theme="g100">
            <footer className="cb-promo-footer">
              <Grid>
                <Column sm={4} md={8} lg={16}>
                  <div className="cb-promo-footer-row">
                    <div className="cb-promo-footer-meta">
                      <p className="cb-promo-footer-brand">{promo.footerBrand}</p>
                      <p className="cb-promo-footer-license">
                        {promo.footerLicense}
                      </p>
                    </div>
                    <Button
                      kind="ghost"
                      size="md"
                      renderIcon={ArrowRight}
                      onClick={launchStudio}
                    >
                      {promo.footerCta}
                    </Button>
                  </div>
                </Column>
              </Grid>
            </footer>
          </Theme>
        </Content>
      </div>
    </GlobalTheme>
  );
}
