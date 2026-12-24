import type { JSX } from 'react';
import {
  Button, Column, ComposedModal, Grid, InlineNotification, Layer,
  ModalBody, ModalFooter, ModalHeader, Theme, Tile,
} from '@carbon/react';
import { FastTag as Tag } from '../components/FastCarbon';
import { Launch, Play } from '@carbon/icons-react';
import type { DemoCatalog, DemoScenarioCopy } from './demoMessages';
import '../styles/carbon-modal.scss';

export interface DemoTourModalProps {
  hostTheme: 'white' | 'g100';
  copy: DemoCatalog;
  onClose: () => void;
  onToggleLocale: () => void;
  onActivateScenario: (scenarioId: DemoScenarioCopy['id']) => void;
}

export function DemoTourModal({
  hostTheme,
  copy,
  onClose,
  onToggleLocale,
  onActivateScenario,
}: DemoTourModalProps): JSX.Element {
  const { scenarios } = copy;
  const pillars: [number, string, string][] = [
    [5, copy.pillar1Title, copy.pillar1Body],
    [5, copy.pillar2Title, copy.pillar2Body],
    [6, copy.pillar3Title, copy.pillar3Body],
  ];

  return (
    <Theme theme={hostTheme}>
      <ComposedModal open size="lg" onClose={onClose}>
        <ModalHeader label={copy.modalLabel} title={copy.modalTitle} closeModal={onClose} />
        <ModalBody>
          <div className="cb-demo-tour-body">
            <div className="cb-demo-tour-lead">
              <p className="cb-demo-tour-subtitle">{copy.modalSubtitle}</p>
              <div className="cb-demo-tour-tags">
                <Tag type="purple">{copy.modalTagZeroSetup}</Tag>
                <Tag type="blue">{copy.modalTagTopology}</Tag>
                <Tag type="teal">{copy.modalTagHarnesses}</Tag>
                <Button kind="ghost" size="sm" onClick={onToggleLocale}>{copy.pillLangToggle}</Button>
              </div>
            </div>

            <div className="cb-demo-section-block">
              <h3 className="cb-demo-section-heading">{copy.pillarsHeading}</h3>
              <Grid narrow>
                {pillars.map(([lg, title, body]) => (
                  <Column key={title} sm={4} md={8} lg={lg} className="cb-demo-grid-col">
                    <Layer withBackground>
                      <Tile className="cb-demo-pillar-tile">
                        <h4 className="cb-demo-pillar-title">{title}</h4>
                        <p className="cb-demo-pillar-text">{body}</p>
                      </Tile>
                    </Layer>
                  </Column>
                ))}
              </Grid>
            </div>

            <div className="cb-demo-section-block">
              <h3 className="cb-demo-section-heading">{copy.scenariosHeading}</h3>
              <p className="cb-demo-section-sub">{copy.scenariosSubheading}</p>
              <Grid narrow>
                {scenarios.map((scenario) => (
                  <Column key={scenario.id} sm={4} md={4} lg={8} className="cb-demo-grid-col">
                    <Layer withBackground>
                      <Tile className="cb-demo-scenario-tile">
                        <div className="cb-demo-scenario-top">
                          <div className="cb-demo-scenario-head">
                            <h4 className="cb-demo-scenario-title">{scenario.title}</h4>
                            <Tag size="sm" type={scenario.badgeType}>{scenario.badge}</Tag>
                          </div>
                          <p className="cb-demo-scenario-desc">{scenario.summary}</p>
                          <p className="cb-demo-scenario-try"><strong>{copy.scenarioTryLabel}</strong> {scenario.tryHint}</p>
                        </div>
                        <div className="cb-demo-scenario-footer">
                          <Button kind="tertiary" size="sm" renderIcon={Launch} onClick={() => onActivateScenario(scenario.id)}>
                            {copy.scenarioLaunchBtn}
                          </Button>
                        </div>
                      </Tile>
                    </Layer>
                  </Column>
                ))}
              </Grid>
            </div>

            <InlineNotification kind="info" lowContrast hideCloseButton title={copy.designerNoteTitle} subtitle={copy.designerNoteBody} />
          </div>
        </ModalBody>
        <ModalFooter>
          <Button kind="secondary" onClick={onClose}>{copy.modalCloseBtn}</Button>
          <Button kind="primary" data-modal-primary-focus renderIcon={Play} onClick={() => onActivateScenario(scenarios[0]!.id)}>
            {copy.modalStartTourBtn}
          </Button>
        </ModalFooter>
      </ComposedModal>
    </Theme>
  );
}
