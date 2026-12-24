import { useCallback, useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import {
  Button, CodeSnippet, Column, Content, GlobalTheme, Grid, Header, HeaderGlobalAction,
  HeaderGlobalBar, HeaderMenuItem, HeaderName, HeaderNavigation, InlineLoading, Layer, Select,
  SelectItem, Tag, Theme, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { ArrowRight, Asleep, Light, Maximize, Play, Renew, Rocket } from '@carbon/icons-react';
import { normalizeStudioBasePath } from '../lib/studioRouter';
import { DEMO_CATALOG, type DemoLocale, type DemoScenarioCopy } from './demoMessages';
import { PROMO_CATALOG, PROMO_CLI_SNIPPET, PROMO_NIXOS_SNIPPET } from './promoMessages';
import '../styles/carbon-code-snippet.scss';
import './promo.scss';

export type DemoEmbedCommand =
  | { type: 'chobits-demo:scenario'; scenarioId: DemoScenarioCopy['id'] }
  | { type: 'chobits-demo:persona'; persona: string }
  | { type: 'chobits-demo:simulate' }
  | { type: 'chobits-demo:reset' }
  | { type: 'chobits-demo:theme'; theme: 'light' | 'dark' }
  | { type: 'chobits-demo:locale'; locale: DemoLocale };

export interface PromoLandingPageProps {
  onLaunchFullscreenStudio: (options?: { scenarioId?: DemoScenarioCopy['id']; persona?: string }) => void;
}

const PERSONA_OPTIONS = [
  { value: 'alice@laptop', labelZh: '陈艾丽 (@alice@laptop) · 架构师', labelEn: 'Alice Chen (@alice@laptop) · Architect' },
  { value: 'bob@laptop', labelZh: '林博 (@bob@laptop) · RTL 验证', labelEn: 'Bob Lin (@bob@laptop) · RTL Verification' },
  { value: 'carol@idc', labelZh: '周卡萝 (@carol@idc) · 联邦安全', labelEn: 'Carol Zhou (@carol@idc) · Security Lead' },
  { value: 'dave@eu-gpu', labelZh: '戴维 (@dave@eu-gpu) · GPU 剖析', labelEn: 'Dave (@dave@eu-gpu) · GPU Perf' },
] as const;

function buildEmbedIframeSrc(): string {
  const rawBase = typeof import.meta !== 'undefined' && typeof import.meta.env?.BASE_URL === 'string' ? import.meta.env.BASE_URL : '/';
  return `${normalizeStudioBasePath(rawBase)}/?studio=1&embed=1&demo_tour=0&demo_ui=0&demo_scenario=mail-gate`;
}

function PromoSection({ id, alt, eyebrow, title, subtitle, children }: {
  id: string; alt?: boolean; eyebrow: string; title: string; subtitle: string; children: ReactNode;
}): JSX.Element {
  return (
    <section id={id} className={`cb-promo-section${alt ? ' cb-promo-section--alt' : ''}`}>
      <Grid>
        <Column sm={4} md={8} lg={16}>
          <div className="cb-promo-section-head">
            <p className="cb-promo-eyebrow">{eyebrow}</p>
            <h2 className="cb-promo-section-title">{title}</h2>
            <p className="cb-promo-section-subtitle">{subtitle}</p>
          </div>
        </Column>
      </Grid>
      {children}
    </section>
  );
}

export function PromoLandingPage({ onLaunchFullscreenStudio }: PromoLandingPageProps): JSX.Element {
  const [themeMode, setThemeMode] = useState<'light' | 'dark'>('light');
  const [locale, setLocale] = useState<DemoLocale>('zh-CN');
  const [activeScenarioId, setActiveScenarioId] = useState<DemoScenarioCopy['id']>('mail-gate');
  const [persona, setPersona] = useState('alice@laptop');
  const [iframeMounted, setIframeMounted] = useState(false);
  const [iframeLoaded, setIframeLoaded] = useState(false);
  const frameWrapRef = useRef<HTMLDivElement | null>(null);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);

  const promo = PROMO_CATALOG[locale];
  const { scenarios } = DEMO_CATALOG[locale];
  const activeScenario = useMemo(() => scenarios.find((s) => s.id === activeScenarioId) ?? scenarios[0]!, [activeScenarioId, scenarios]);
  const embedSrc = useMemo(buildEmbedIframeSrc, []);

  // Defer mounting the embedded Studio iframe until the playground approaches the viewport or user interacts.
  useEffect(() => {
    if (iframeMounted || typeof window === 'undefined' || typeof IntersectionObserver === 'undefined') return undefined;
    const node = frameWrapRef.current;
    if (!node) return undefined;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setIframeMounted(true);
          observer.disconnect();
        }
      },
      { rootMargin: '0px', threshold: 0.05 },

    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [iframeMounted]);

  const postToEmbed = useCallback((cmd: DemoEmbedCommand) => {
    setIframeMounted(true);
    if (typeof window !== 'undefined') iframeRef.current?.contentWindow?.postMessage(cmd, window.location.origin);
  }, []);

  const launchStudio = useCallback(
    () => onLaunchFullscreenStudio({ scenarioId: activeScenarioId, persona }),
    [activeScenarioId, onLaunchFullscreenStudio, persona],
  );

  const toggleTheme = useCallback(() => setThemeMode((p) => {
    const next = p === 'light' ? 'dark' : 'light';
    if (typeof document !== 'undefined') document.documentElement.dataset.theme = next;
    postToEmbed({ type: 'chobits-demo:theme', theme: next });
    return next;
  }), [postToEmbed]);

  const toggleLocale = useCallback(() => setLocale((p) => {
    const next: DemoLocale = p === 'zh-CN' ? 'en' : 'zh-CN';
    if (typeof document !== 'undefined') document.documentElement.lang = next;
    postToEmbed({ type: 'chobits-demo:locale', locale: next });
    return next;
  }), [postToEmbed]);

  const scrollTo = (id: string) => {
    if (id === 'playground') setIframeMounted(true);
    if (typeof document !== 'undefined') document.getElementById(id)?.scrollIntoView({ behavior: 'smooth' });
  };
  const navItems: [string, string][] = [['playground', promo.navPlayground], ['capabilities', promo.navCapabilities], ['quickstart', promo.navQuickstart]];
  const codeCards: [string, string, string][] = [
    [promo.quickstartCliTitle, promo.quickstartCliDesc, PROMO_CLI_SNIPPET],
    [promo.quickstartNixTitle, promo.quickstartNixDesc, PROMO_NIXOS_SNIPPET],
  ];

  return (
    <GlobalTheme theme={themeMode === 'dark' ? 'g100' : 'white'}>
      <div className="cb-promo-root" data-promo-page="true">
        <Theme theme="g100">
          <Header aria-label="Chobits Studio Showcase">
            <HeaderName href="#top" prefix="Chobits">
              Studio
              <Tag size="sm" type="purple" className="cb-promo-header-tag">v2.0</Tag>
            </HeaderName>
            <HeaderNavigation aria-label="Chobits Showcase Sections">
              {navItems.map(([id, label]) => (
                <HeaderMenuItem key={id} href={`#${id}`} onClick={(e) => { e.preventDefault(); scrollTo(id); }}>{label}</HeaderMenuItem>
              ))}
            </HeaderNavigation>
            <HeaderGlobalBar>
              <Button kind="ghost" size="md" onClick={toggleLocale}>{promo.navLangBtn}</Button>
              <HeaderGlobalAction aria-label={promo.navThemeAria} onClick={toggleTheme} tooltipAlignment="end">
                {themeMode === 'dark' ? <Light size={20} /> : <Asleep size={20} />}
              </HeaderGlobalAction>
              <div className="cb-promo-header-cta">
                <Button kind="primary" size="sm" renderIcon={Rocket} onClick={launchStudio}>{promo.navLaunchStudio}</Button>
              </div>
            </HeaderGlobalBar>
          </Header>
        </Theme>

        <Content className="cb-promo-content">
          <Theme theme="g100">
            <section id="top" className="cb-promo-hero">
              <Grid className="cb-promo-hero-grid">
                <Column sm={4} md={8} lg={9}>
                  <div className="cb-promo-hero-stack">
                    <div className="cb-promo-tag-row">
                      <Tag type="purple">{promo.heroTagStatic}</Tag><Tag type="blue">{promo.heroTagMesh}</Tag><Tag type="teal">{promo.heroTagCrypto}</Tag>
                    </div>
                    <h1 className="cb-promo-hero-title">{promo.heroTitle}</h1>
                    <p className="cb-promo-hero-subtitle">{promo.heroSubtitle}</p>
                    <div className="cb-promo-cta-row">
                      <Button kind="primary" size="lg" renderIcon={Rocket} onClick={launchStudio}>{promo.heroPrimaryCta}</Button>
                      <Button kind="tertiary" size="lg" renderIcon={ArrowRight} onClick={() => scrollTo('playground')}>{promo.heroSecondaryCta}</Button>
                    </div>
                  </div>
                </Column>
                <Column sm={4} md={8} lg={7}>
                  <Layer withBackground><Tile className="cb-promo-mesh-card">
                    <div>
                      <p className="cb-promo-mesh-eyebrow">{promo.meshCardLabel}</p>
                      <h2 className="cb-promo-mesh-heading">{promo.meshCardTitle}</h2>
                    </div>
                    <div className="cb-promo-mesh-nodes">
                      {promo.meshNodes.map((node) => (
                        <Layer key={node.id} withBackground><Tile className="cb-promo-node-tile">
                          <div className="cb-promo-node-top">
                            <span className="cb-promo-node-name">{node.name}</span>
                            <IconIndicator kind={node.status === 'online' ? 'succeeded' : 'caution-minor'} label={node.status} />
                          </div>
                          <span className="cb-promo-node-spiffe">{node.spiffe}</span>
                          <span className="cb-promo-node-agents">{node.agents}</span>
                        </Tile></Layer>
                      ))}
                    </div>
                    <div className="cb-promo-mesh-stats">
                      <Tag size="sm" type="blue">{promo.meshStatSites}</Tag>
                      <Tag size="sm" type="teal">{promo.meshStatDepth}</Tag>
                      <Tag size="sm" type="magenta">{promo.meshStatGate}</Tag>
                    </div>
                  </Tile></Layer>
                </Column>
              </Grid>
            </section>
          </Theme>

          <PromoSection id="playground" eyebrow={promo.playgroundEyebrow} title={promo.playgroundTitle} subtitle={promo.playgroundSubtitle}>
            <Grid><Column sm={4} md={8} lg={16}>
              <div className="cb-promo-workbench-card">
                <div className="cb-promo-scenario-tabs" role="tablist" aria-label={promo.playgroundTitle}>
                  {scenarios.map((sc) => (
                    <Button key={sc.id} kind={sc.id === activeScenarioId ? 'primary' : 'ghost'} size="sm" role="tab" aria-selected={sc.id === activeScenarioId}
                      onClick={() => { setActiveScenarioId(sc.id); postToEmbed({ type: 'chobits-demo:scenario', scenarioId: sc.id }); }}>
                      {sc.badge}
                    </Button>
                  ))}
                </div>
                <div className="cb-promo-toolbar">
                  <div className="cb-promo-toolbar-hint">
                    <p className="cb-promo-toolbar-scenario-title">{activeScenario.title}</p>
                    <p className="cb-promo-toolbar-try"><strong>{promo.playgroundTryPrefix}</strong> {activeScenario.tryHint}</p>
                  </div>
                  <div className="cb-promo-toolbar-controls">
                    <div className="cb-promo-persona-select">
                      <Select id="cb-promo-persona" size="sm" labelText={promo.playgroundPersonaLabel} value={persona}
                        onChange={(e) => { setPersona(e.target.value); postToEmbed({ type: 'chobits-demo:persona', persona: e.target.value }); }}>
                        {PERSONA_OPTIONS.map((opt) => (
                          <SelectItem key={opt.value} value={opt.value} text={locale === 'zh-CN' ? opt.labelZh : opt.labelEn} />
                        ))}
                      </Select>
                    </div>
                    <Button kind="tertiary" size="sm" renderIcon={Play} onClick={() => postToEmbed({ type: 'chobits-demo:simulate' })}>{promo.playgroundSimulateBtn}</Button>
                    <Button kind="ghost" size="sm" renderIcon={Renew} onClick={() => postToEmbed({ type: 'chobits-demo:reset' })}>{promo.playgroundResetBtn}</Button>
                    <Button kind="primary" size="sm" renderIcon={Maximize} onClick={launchStudio}>{promo.playgroundFullscreenBtn}</Button>
                  </div>
                </div>
                <div ref={frameWrapRef} className="cb-promo-frame-wrap">
                  {!iframeLoaded && (
                    <div className="cb-promo-frame-skeleton" aria-busy="true">
                      <InlineLoading description={promo.playgroundFrameTitle} status="active" />
                    </div>
                  )}
                  {iframeMounted && (
                    <iframe
                      ref={iframeRef}
                      className={`cb-promo-iframe${iframeLoaded ? ' is-ready' : ''}`}
                      src={embedSrc}
                      loading="lazy"
                      title={promo.playgroundFrameTitle}
                      onLoad={() => {
                        setIframeLoaded(true);
                        postToEmbed({ type: 'chobits-demo:theme', theme: themeMode });
                        postToEmbed({ type: 'chobits-demo:locale', locale });
                        postToEmbed({ type: 'chobits-demo:scenario', scenarioId: activeScenarioId });
                      }}
                    />
                  )}
                </div>

              </div>
            </Column></Grid>
          </PromoSection>

          <PromoSection id="capabilities" alt eyebrow={promo.capabilitiesEyebrow} title={promo.capabilitiesTitle} subtitle={promo.capabilitiesSubtitle}>
            <Grid className="cb-promo-cards-grid">
              {promo.capabilities.map((cap) => (
                <Column key={cap.title} sm={4} md={4} lg={8}>
                  <Layer withBackground><Tile className="cb-promo-cap-tile">
                    <div><Tag size="sm" type={cap.tagType}>{cap.tag}</Tag></div>
                    <h3 className="cb-promo-cap-title">{cap.title}</h3>
                    <p className="cb-promo-cap-body">{cap.body}</p>
                  </Tile></Layer>
                </Column>
              ))}
            </Grid>
          </PromoSection>

          <PromoSection id="quickstart" eyebrow={promo.quickstartEyebrow} title={promo.quickstartTitle} subtitle={promo.quickstartSubtitle}>
            <Grid className="cb-promo-cards-grid">
              {codeCards.map(([title, desc, snippet]) => (
                <Column key={title} sm={4} md={8} lg={8}>
                  <Layer withBackground><Tile className="cb-promo-code-card">
                    <h3 className="cb-promo-code-title">{title}</h3>
                    <p className="cb-promo-code-desc">{desc}</p>
                    <CodeSnippet type="multi" feedback="Copied">{snippet}</CodeSnippet>
                  </Tile></Layer>
                </Column>
              ))}
            </Grid>
          </PromoSection>

          <Theme theme="g100">
            <footer className="cb-promo-footer">
              <Grid><Column sm={4} md={8} lg={16}>
                <div className="cb-promo-footer-row">
                  <div className="cb-promo-footer-meta">
                    <p className="cb-promo-footer-tagline">{promo.footerTagline}</p>
                    <p className="cb-promo-footer-license">{promo.footerLicense}</p>
                  </div>
                  <Button kind="primary" size="md" renderIcon={Rocket} onClick={launchStudio}>{promo.footerOpenStudioBtn}</Button>
                </div>
              </Column></Grid>
            </footer>
          </Theme>
        </Content>
      </div>
    </GlobalTheme>
  );
}
