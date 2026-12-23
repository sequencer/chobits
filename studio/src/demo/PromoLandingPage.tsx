import { useCallback, useMemo, useRef, useState, type JSX } from 'react';
import {
  Button,
  CodeSnippet,
  Column,
  Content,
  GlobalTheme,
  Grid,
  Header,
  HeaderGlobalAction,
  HeaderGlobalBar,
  HeaderMenuItem,
  HeaderName,
  HeaderNavigation,
  Layer,
  Select,
  SelectItem,
  Tag,
  Theme,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  ArrowRight,
  Asleep,
  Light,
  Maximize,
  Play,
  Renew,
  Rocket,
} from '@carbon/icons-react';
import { normalizeStudioBasePath } from '../lib/studioRouter';
import {
  DEMO_CATALOG,
  type DemoLocale,
  type DemoScenarioCopy,
} from './demoMessages';
import {
  PROMO_CATALOG,
  PROMO_CLI_SNIPPET,
  PROMO_NIXOS_SNIPPET,
} from './promoMessages';
import './promo.scss';

export type DemoEmbedCommand =
  | { type: 'chobits-demo:scenario'; scenarioId: DemoScenarioCopy['id'] }
  | { type: 'chobits-demo:persona'; persona: string }
  | { type: 'chobits-demo:simulate' }
  | { type: 'chobits-demo:reset' }
  | { type: 'chobits-demo:theme'; theme: 'light' | 'dark' }
  | { type: 'chobits-demo:locale'; locale: DemoLocale };

export interface PromoLandingPageProps {
  onLaunchFullscreenStudio: (options?: {
    scenarioId?: DemoScenarioCopy['id'];
    persona?: string;
  }) => void;
}

const PERSONA_OPTIONS = [
  { value: 'alice@laptop', labelZh: '陈艾丽 (@alice@laptop) · 架构师', labelEn: 'Alice Chen (@alice@laptop) · Architect' },
  { value: 'bob@laptop', labelZh: '林博 (@bob@laptop) · RTL 验证', labelEn: 'Bob Lin (@bob@laptop) · RTL Verification' },
  { value: 'carol@idc', labelZh: '周卡萝 (@carol@idc) · 联邦安全', labelEn: 'Carol Zhou (@carol@idc) · Security Lead' },
  { value: 'dave@eu-gpu', labelZh: '戴维 (@dave@eu-gpu) · GPU 剖析', labelEn: 'Dave (@dave@eu-gpu) · GPU Perf' },
] as const;

function buildEmbedIframeSrc(): string {
  const rawBase =
    typeof import.meta !== 'undefined' &&
    import.meta.env &&
    typeof import.meta.env.BASE_URL === 'string'
      ? import.meta.env.BASE_URL
      : '/';
  const prefix = normalizeStudioBasePath(rawBase);
  return `${prefix}/?studio=1&embed=1&demo_tour=0&demo_ui=0&demo_scenario=mail-gate`;
}

export function PromoLandingPage({
  onLaunchFullscreenStudio,
}: PromoLandingPageProps): JSX.Element {
  const [themeMode, setThemeMode] = useState<'light' | 'dark'>('light');
  const [locale, setLocale] = useState<DemoLocale>('zh-CN');
  const [activeScenarioId, setActiveScenarioId] =
    useState<DemoScenarioCopy['id']>('mail-gate');
  const [persona, setPersona] = useState<string>('alice@laptop');
  const iframeRef = useRef<HTMLIFrameElement | null>(null);

  const carbonTheme = themeMode === 'dark' ? 'g100' : 'white';
  const promo = PROMO_CATALOG[locale];
  const demoCopy = DEMO_CATALOG[locale];
  const scenarios = demoCopy.scenarios;
  const activeScenario = useMemo(
    () => scenarios.find((s) => s.id === activeScenarioId) ?? scenarios[0]!,
    [activeScenarioId, scenarios],
  );
  const embedSrc = useMemo(buildEmbedIframeSrc, []);

  const postToEmbed = useCallback((cmd: DemoEmbedCommand) => {
    const win = iframeRef.current?.contentWindow;
    if (!win || typeof window === 'undefined') return;
    win.postMessage(cmd, window.location.origin);
  }, []);

  const handleToggleTheme = useCallback(() => {
    setThemeMode((prev) => {
      const next = prev === 'light' ? 'dark' : 'light';
      if (typeof document !== 'undefined') {
        document.documentElement.dataset.theme = next;
      }
      postToEmbed({ type: 'chobits-demo:theme', theme: next });
      return next;
    });
  }, [postToEmbed]);

  const handleToggleLocale = useCallback(() => {
    setLocale((prev) => {
      const next: DemoLocale = prev === 'zh-CN' ? 'en' : 'zh-CN';
      if (typeof document !== 'undefined') {
        document.documentElement.lang = next;
      }
      postToEmbed({ type: 'chobits-demo:locale', locale: next });
      return next;
    });
  }, [postToEmbed]);

  const handleSelectScenario = useCallback(
    (scenarioId: DemoScenarioCopy['id']) => {
      setActiveScenarioId(scenarioId);
      postToEmbed({ type: 'chobits-demo:scenario', scenarioId });
    },
    [postToEmbed],
  );

  const handleSelectPersona = useCallback(
    (nextPersona: string) => {
      setPersona(nextPersona);
      postToEmbed({ type: 'chobits-demo:persona', persona: nextPersona });
    },
    [postToEmbed],
  );

  const scrollToSection = useCallback((id: string) => {
    if (typeof document === 'undefined') return;
    document.getElementById(id)?.scrollIntoView({ behavior: 'smooth' });
  }, []);

  return (
    <GlobalTheme theme={carbonTheme}>
      <div className="cb-promo-root" data-promo-page="true">
        <Theme theme="g100">
          <Header aria-label="Chobits Studio Showcase">
            <HeaderName href="#top" prefix="Chobits">
              Studio
              <Tag size="sm" type="purple" className="cb-promo-header-tag">
                v2.0
              </Tag>
            </HeaderName>

            <HeaderNavigation aria-label="Chobits Showcase Sections">
              <HeaderMenuItem
                href="#playground"
                onClick={(e) => {
                  e.preventDefault();
                  scrollToSection('playground');
                }}
              >
                {promo.navPlayground}
              </HeaderMenuItem>
              <HeaderMenuItem
                href="#capabilities"
                onClick={(e) => {
                  e.preventDefault();
                  scrollToSection('capabilities');
                }}
              >
                {promo.navCapabilities}
              </HeaderMenuItem>
              <HeaderMenuItem
                href="#quickstart"
                onClick={(e) => {
                  e.preventDefault();
                  scrollToSection('quickstart');
                }}
              >
                {promo.navQuickstart}
              </HeaderMenuItem>
            </HeaderNavigation>

            <HeaderGlobalBar>
              <Button
                kind="ghost"
                size="md"
                onClick={handleToggleLocale}
              >
                {promo.navLangBtn}
              </Button>
              <HeaderGlobalAction
                aria-label={promo.navThemeAria}
                onClick={handleToggleTheme}
                tooltipAlignment="end"
              >
                {themeMode === 'dark' ? <Light size={20} /> : <Asleep size={20} />}
              </HeaderGlobalAction>
              <div className="cb-promo-header-cta">
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={Rocket}
                  onClick={() =>
                    onLaunchFullscreenStudio({
                      scenarioId: activeScenarioId,
                      persona,
                    })
                  }
                >
                  {promo.navLaunchStudio}
                </Button>
              </div>
            </HeaderGlobalBar>
          </Header>
        </Theme>

        <Content className="cb-promo-content">
          {/* 1. Enterprise Dark Hero Banner */}
          <Theme theme="g100">
            <section id="top" className="cb-promo-hero">
              <Grid className="cb-promo-hero-grid">
                <Column sm={4} md={8} lg={9}>
                  <div className="cb-promo-hero-stack">
                    <div className="cb-promo-tag-row">
                      <Tag type="purple">{promo.heroTagStatic}</Tag>
                      <Tag type="blue">{promo.heroTagMesh}</Tag>
                      <Tag type="teal">{promo.heroTagCrypto}</Tag>
                    </div>
                    <h1 className="cb-promo-hero-title">{promo.heroTitle}</h1>
                    <p className="cb-promo-hero-subtitle">{promo.heroSubtitle}</p>
                    <div className="cb-promo-cta-row">
                      <Button
                        kind="primary"
                        size="lg"
                        renderIcon={Rocket}
                        onClick={() =>
                          onLaunchFullscreenStudio({
                            scenarioId: activeScenarioId,
                            persona,
                          })
                        }
                      >
                        {promo.heroPrimaryCta}
                      </Button>
                      <Button
                        kind="tertiary"
                        size="lg"
                        renderIcon={ArrowRight}
                        onClick={() => scrollToSection('playground')}
                      >
                        {promo.heroSecondaryCta}
                      </Button>
                    </div>
                  </div>
                </Column>

                <Column sm={4} md={8} lg={7}>
                  <Layer withBackground>
                    <Tile className="cb-promo-mesh-card">
                      <div>
                        <p className="cb-promo-mesh-eyebrow">{promo.meshCardLabel}</p>
                        <h2 className="cb-promo-mesh-heading">{promo.meshCardTitle}</h2>
                      </div>
                      <div className="cb-promo-mesh-nodes">
                        {promo.meshNodes.map((node) => (
                          <Layer key={node.id} withBackground>
                            <Tile className="cb-promo-node-tile">
                              <div className="cb-promo-node-top">
                                <span className="cb-promo-node-name">{node.name}</span>
                                <IconIndicator
                                  kind={
                                    node.status === 'online'
                                      ? 'succeeded'
                                      : 'caution-minor'
                                  }
                                  label={node.status}
                                />
                              </div>
                              <span className="cb-promo-node-spiffe">{node.spiffe}</span>
                              <span className="cb-promo-node-agents">{node.agents}</span>
                            </Tile>
                          </Layer>
                        ))}
                      </div>
                      <div className="cb-promo-mesh-stats">
                        <Tag size="sm" type="blue">
                          {promo.meshStatSites}
                        </Tag>
                        <Tag size="sm" type="teal">
                          {promo.meshStatDepth}
                        </Tag>
                        <Tag size="sm" type="magenta">
                          {promo.meshStatGate}
                        </Tag>
                      </div>
                    </Tile>
                  </Layer>
                </Column>
              </Grid>
            </section>
          </Theme>

          {/* 2. Interactive Live Studio Sandbox */}
          <section id="playground" className="cb-promo-section">
            <Grid>
              <Column sm={4} md={8} lg={16}>
                <div className="cb-promo-section-head">
                  <p className="cb-promo-eyebrow">{promo.playgroundEyebrow}</p>
                  <h2 className="cb-promo-section-title">{promo.playgroundTitle}</h2>
                  <p className="cb-promo-section-subtitle">{promo.playgroundSubtitle}</p>
                </div>

                <div className="cb-promo-workbench-card">
                  <div
                    className="cb-promo-scenario-tabs"
                    role="tablist"
                    aria-label={promo.playgroundTitle}
                  >
                    {scenarios.map((sc) => (
                      <Button
                        key={sc.id}
                        kind={sc.id === activeScenarioId ? 'primary' : 'ghost'}
                        size="sm"
                        role="tab"
                        aria-selected={sc.id === activeScenarioId}
                        onClick={() => handleSelectScenario(sc.id)}
                      >
                        {sc.badge}
                      </Button>
                    ))}
                  </div>

                  <div className="cb-promo-toolbar">
                    <div className="cb-promo-toolbar-hint">
                      <p className="cb-promo-toolbar-scenario-title">
                        {activeScenario.title}
                      </p>
                      <p className="cb-promo-toolbar-try">
                        <strong>{promo.playgroundTryPrefix}</strong>{' '}
                        {activeScenario.tryHint}
                      </p>
                    </div>

                    <div className="cb-promo-toolbar-controls">
                      <div className="cb-promo-persona-select">
                        <Select
                          id="cb-promo-persona"
                          size="sm"
                          labelText={promo.playgroundPersonaLabel}
                          value={persona}
                          onChange={(e) => handleSelectPersona(e.target.value)}
                        >
                          {PERSONA_OPTIONS.map((opt) => (
                            <SelectItem
                              key={opt.value}
                              value={opt.value}
                              text={locale === 'zh-CN' ? opt.labelZh : opt.labelEn}
                            />
                          ))}
                        </Select>
                      </div>

                      <Button
                        kind="tertiary"
                        size="sm"
                        renderIcon={Play}
                        onClick={() => postToEmbed({ type: 'chobits-demo:simulate' })}
                      >
                        {promo.playgroundSimulateBtn}
                      </Button>

                      <Button
                        kind="ghost"
                        size="sm"
                        renderIcon={Renew}
                        onClick={() => postToEmbed({ type: 'chobits-demo:reset' })}
                      >
                        {promo.playgroundResetBtn}
                      </Button>

                      <Button
                        kind="primary"
                        size="sm"
                        renderIcon={Maximize}
                        onClick={() =>
                          onLaunchFullscreenStudio({
                            scenarioId: activeScenarioId,
                            persona,
                          })
                        }
                      >
                        {promo.playgroundFullscreenBtn}
                      </Button>
                    </div>
                  </div>

                  <div className="cb-promo-frame-wrap">
                    <iframe
                      ref={iframeRef}
                      className="cb-promo-iframe"
                      src={embedSrc}
                      title={promo.playgroundFrameTitle}
                      onLoad={() => {
                        postToEmbed({ type: 'chobits-demo:theme', theme: themeMode });
                        postToEmbed({ type: 'chobits-demo:locale', locale });
                        postToEmbed({ type: 'chobits-demo:scenario', scenarioId: activeScenarioId });
                      }}
                    />
                  </div>
                </div>
              </Column>
            </Grid>
          </section>

          {/* 3. Six Architectural Pillars */}
          <section id="capabilities" className="cb-promo-section cb-promo-section--alt">
            <Grid>
              <Column sm={4} md={8} lg={16}>
                <div className="cb-promo-section-head">
                  <p className="cb-promo-eyebrow">{promo.capabilitiesEyebrow}</p>
                  <h2 className="cb-promo-section-title">{promo.capabilitiesTitle}</h2>
                  <p className="cb-promo-section-subtitle">{promo.capabilitiesSubtitle}</p>
                </div>
              </Column>
            </Grid>

            <Grid className="cb-promo-cards-grid">
              {promo.capabilities.map((cap) => (
                <Column key={cap.title} sm={4} md={4} lg={8}>
                  <Layer withBackground>
                    <Tile className="cb-promo-cap-tile">
                      <div>
                        <Tag size="sm" type={cap.tagType}>
                          {cap.tag}
                        </Tag>
                      </div>
                      <h3 className="cb-promo-cap-title">{cap.title}</h3>
                      <p className="cb-promo-cap-body">{cap.body}</p>
                    </Tile>
                  </Layer>
                </Column>
              ))}
            </Grid>
          </section>

          {/* 4. CLI & NixOS Quickstart */}
          <section id="quickstart" className="cb-promo-section">
            <Grid>
              <Column sm={4} md={8} lg={16}>
                <div className="cb-promo-section-head">
                  <p className="cb-promo-eyebrow">{promo.quickstartEyebrow}</p>
                  <h2 className="cb-promo-section-title">{promo.quickstartTitle}</h2>
                  <p className="cb-promo-section-subtitle">{promo.quickstartSubtitle}</p>
                </div>
              </Column>
            </Grid>

            <Grid className="cb-promo-cards-grid">
              <Column sm={4} md={8} lg={8}>
                <Layer withBackground>
                  <Tile className="cb-promo-code-card">
                    <h3 className="cb-promo-code-title">{promo.quickstartCliTitle}</h3>
                    <p className="cb-promo-code-desc">{promo.quickstartCliDesc}</p>
                    <CodeSnippet type="multi" feedback="Copied">
                      {PROMO_CLI_SNIPPET}
                    </CodeSnippet>
                  </Tile>
                </Layer>
              </Column>

              <Column sm={4} md={8} lg={8}>
                <Layer withBackground>
                  <Tile className="cb-promo-code-card">
                    <h3 className="cb-promo-code-title">{promo.quickstartNixTitle}</h3>
                    <p className="cb-promo-code-desc">{promo.quickstartNixDesc}</p>
                    <CodeSnippet type="multi" feedback="Copied">
                      {PROMO_NIXOS_SNIPPET}
                    </CodeSnippet>
                  </Tile>
                </Layer>
              </Column>
            </Grid>
          </section>

          {/* 5. Footer */}
          <Theme theme="g100">
            <footer className="cb-promo-footer">
              <Grid>
                <Column sm={4} md={8} lg={16}>
                  <div className="cb-promo-footer-row">
                    <div className="cb-promo-footer-meta">
                      <p className="cb-promo-footer-tagline">{promo.footerTagline}</p>
                      <p className="cb-promo-footer-license">{promo.footerLicense}</p>
                    </div>
                    <Button
                      kind="primary"
                      size="md"
                      renderIcon={Rocket}
                      onClick={() =>
                        onLaunchFullscreenStudio({
                          scenarioId: activeScenarioId,
                          persona,
                        })
                      }
                    >
                      {promo.footerOpenStudioBtn}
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
