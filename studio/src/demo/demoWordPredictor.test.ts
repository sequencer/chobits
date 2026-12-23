import { describe, expect, it } from 'vitest';
import {
  DemoPersonaPredictor,
  loadDemoWebPrior,
} from './demoWordPredictor';
import { DemoVirtualServer } from './virtualServer';

describe('demo-only browser Norvig WebPrior & per-persona N-gram predictor', () => {
  it('decodes the 50k-word DMW2 Norvig prior with calibrated probability distributions', async () => {
    const prior = await loadDemoWebPrior();
    expect(prior.numWords).toBe(50_000);
    expect(prior.words.length).toBe(50_000);

    // Strictly sorted by UTF-16 code units for binary search
    for (let i = 1; i < prior.numWords; i += 1) {
      expect(prior.words[i - 1]! < prior.words[i]!).toBe(true);
    }

    // Normalized unigram mass & sentence-start <bos> context
    expect(prior.p0Cum[prior.numWords]).toBeCloseTo(1.0, 2);
    expect(prior.slotOfWord[prior.bosId]).toBeGreaterThanOrEqual(0);

    // General English + modern engineering words are both present
    expect(prior.findWord('according')).toBeGreaterThanOrEqual(0);
    expect(prior.findWord('refactor')).toBeGreaterThanOrEqual(0);
    expect(prior.findWord('kubernetes')).toBeGreaterThanOrEqual(0);
    expect(prior.findWord('observability')).toBeGreaterThanOrEqual(0);
  });

  it('completes general English bigrams, engineering vocabulary, and prompt-local casing', async () => {
    const prior = await loadDemoWebPrior();
    const predictor = new DemoPersonaPredictor(prior);

    // General English Norvig bigrams (not hardcoded in any static table)
    const accordingTo = predictor.complete('According ', 't');
    expect(accordingTo.suffix).toBe('o');
    expect(accordingTo.confidence).toBeGreaterThanOrEqual(0.15);

    const thankYou = predictor.complete('Thank ', 'y');
    expect(thankYou.suffix).toBe('ou');
    expect(thankYou.confidence).toBeGreaterThanOrEqual(0.15);

    const dependsOn = predictor.complete('It really depends ', 'o');
    expect(dependsOn.suffix).toBe('n');
    expect(dependsOn.confidence).toBeGreaterThanOrEqual(0.15);

    // Engineering vocabulary + ALLCAPS projection
    const k8s = predictor.complete('Deploy to ', 'kubern');
    expect(k8s.suffix).toBe('etes');
    const obsCaps = predictor.complete('Improve ', 'OBSERVABI');
    expect(obsCaps.suffix).toBe('LITY');

    // Prompt-local recency cache with custom casing preservation
    const localCustom = predictor.complete(
      'We configured ZygomorphicMesh for our gateway. Please check ',
      'Zygom',
    );
    expect(localCustom.suffix).toBe('orphicMesh');
    expect(localCustom.confidence).toBeGreaterThanOrEqual(0.15);
  });

  it('learns live posts per demo persona without leaking across personas and clears on reset', async () => {
    const server = new DemoVirtualServer({ storageKey: null });
    server.setPersona('alice@hq');

    // Prime hydration for alice@hq
    const initial = await server.handleRequest('POST', '/fed/v1/studio/predict/complete', {
      before: 'Inspect the ',
      prefix: 'quasiflux',
    });
    expect((initial.body as { suffix?: string }).suffix).toBeUndefined();

    // Alice posts twice using a novel domain noun (meets min_count = 2 eligibility)
    await server.handleRequest('POST', '/fed/v1/threads', {
      title: 'Quasifluxordinator calibration',
      prompt:
        'Please audit the quasifluxordinator handshake and quasifluxordinator telemetry.',
      projectId: null,
      summaryAgent: null,
    });

    const aliceLearned = await server.handleRequest(
      'POST',
      '/fed/v1/studio/predict/complete',
      {
        before: 'Please audit the ',
        prefix: 'quasiflux',
      },
    );
    expect((aliceLearned.body as { suffix?: string }).suffix).toBe('ordinator');

    // Switch persona to bob@laptop -> strict per-persona isolation
    server.setPersona('bob@laptop');
    const bobIsolated = await server.handleRequest(
      'POST',
      '/fed/v1/studio/predict/complete',
      {
        before: 'Please audit the ',
        prefix: 'quasiflux',
      },
    );
    expect((bobIsolated.body as { suffix?: string }).suffix).toBeUndefined();

    // Resetting the demo world clears Alice's learned vocabulary
    server.resetWorld();
    server.setPersona('alice@hq');
    const afterReset = await server.handleRequest(
      'POST',
      '/fed/v1/studio/predict/complete',
      {
        before: 'Please audit the ',
        prefix: 'quasiflux',
      },
    );
    expect((afterReset.body as { suffix?: string }).suffix).toBeUndefined();
  });
});
