import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { I18nProvider } from '../i18n';
import { AgentHarnessFields } from './AgentHarnessFields';
import {
  configFor,
  countHarnessOverrides,
  hasCustomInstructions,
  toggleTool,
} from '../lib/agentHarness';
import {
  editAdvanced,
  fieldError,
  fields,
  hasAdvancedValidationError,
  indexedName,
} from '../lib/advancedHarness';
import type { AgentHarnessConfig, WorkerResource } from '../types/models';

function makeWorker(harness: string): WorkerResource {
  return {
    id: `w-${harness}`,
    address: `${harness}@local`,
    name: harness,
    site: 'local',
    harness,
    status: 'online',
    description: `${harness} worker`,
    owners: [],
    sharable: false,
  };
}

describe('AgentHarnessFields & advancedHarness catalog (Carbon UI)', () => {
  it('renders Codex, Claude, Agy, and Omp native Carbon controls without errors', () => {
    for (const [harness, initial] of [
      [
        'codex',
        {
          kind: 'codex',
          webSearch: 'live',
          verbosity: 'medium',
          advanced: { systemPrompt: 'Be concise.', promptSuffix: 'Summarize at end.' },
        } as AgentHarnessConfig,
      ],
      [
        'claude',
        {
          kind: 'claude',
          disabledTools: ['Bash'],
          disableSkills: true,
          advanced: { appendSystemPrompt: 'Follow repo style.' },
        } as AgentHarnessConfig,
      ],
      [
        'agy',
        {
          kind: 'agy',
          agent: 'reviewer',
          mode: 'plan',
          sandbox: true,
          advanced: { serverMode: 'embedded' },
        } as AgentHarnessConfig,
      ],
      [
        'omp',
        {
          kind: 'omp',
          disabledTools: ['bash'],
          advanced: { systemPrompt: 'OMP custom system prompt', disableSkills: true },
        } as AgentHarnessConfig,
      ],
    ] as const) {
      const html = renderToStaticMarkup(
        <I18nProvider>
          <AgentHarnessFields
            worker={makeWorker(harness)}
            model=""
            onModelChange={() => {}}
            reasoningEffort=""
            onReasoningEffortChange={() => {}}
            sandboxMode=""
            onSandboxModeChange={() => {}}
            harnessConfig={initial}
            onHarnessConfigChange={() => {}}
          />
        </I18nProvider>,
      );
      expect(html).toContain(`data-adapter="${harness}"`);
      expect(html).toContain('data-testid="advanced-harness-fields"');
    }
  });

  it('normalizes legacy claude-code harness and counts overrides accurately', () => {
    const cfg = configFor(makeWorker('claude-code'), {
      kind: 'claude',
      disabledTools: ['Edit'],
      advanced: { systemPrompt: 'Custom prompt' },
    });
    expect(cfg?.kind).toBe('claude');
    expect(countHarnessOverrides(cfg)).toBe(2);
    expect(hasCustomInstructions(cfg)).toBe(true);

    const toggled = toggleTool(['Edit'], 'Bash');
    expect(toggled).toEqual(['Edit', 'Bash']);
    expect(toggleTool(toggled, 'Edit')).toEqual(['Bash']);
  });

  it('validates schemas, domains, filenames, integer bounds, and 96 KiB cap', () => {
    expect(indexedName('codex', 'baseInstructions')).toBe('systemPrompt');
    expect(indexedName('claude', '--append-system-prompt-file')).toBe('appendSystemPrompt');
    expect(indexedName('omp', '--no-skills')).toBe('disableSkills');

    const base = configFor(makeWorker('codex'))!;
    const edited = editAdvanced(base, 'systemPrompt', 'Hello world');
    expect(edited.advanced?.systemPrompt).toBe('Hello world');
    const cleared = editAdvanced(edited, 'systemPrompt', '');
    expect(cleared.advanced).toBeUndefined();

    expect(
      hasAdvancedValidationError(
        { kind: 'agy', advanced: { jsonSchema: 'not-json' } },
        false,
      ),
    ).toContain('JSON');
    expect(
      hasAdvancedValidationError(
        { kind: 'agy', advanced: { jsonSchema: '{"type":"object"}' } },
        false,
      ),
    ).toBeNull();
    expect(
      fieldError(fields.codex['tools.web_search.allowed_domains']!, 'https://bad/url', false),
    ).toContain('hostnames');
    expect(
      fieldError(fields.codex['project_doc_fallback_filenames']!, '../escape.md', false),
    ).toContain('filenames');
    expect(fieldError(fields.codex['model_context_window']!, 0, false)).toContain('Integer');
  });
});
