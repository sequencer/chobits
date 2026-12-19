import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '../i18n';
import { configFor, toggleTool } from '../lib/agentHarness';
import type { AgentHarnessConfig, WorkerResource } from '../types/models';
import { AgentHarnessFields } from './AgentHarnessFields';

function worker(harness: string): WorkerResource {
  return {
    harness,
    address: harness + '@demo',
    name: harness,
    id: harness,
    site: 'demo',
    status: 'online',
    description: '',
    owners: [],
    sharable: false,
  };
}

function render(w: WorkerResource, config?: AgentHarnessConfig) {
  return renderToStaticMarkup(
    <I18nProvider>
      <AgentHarnessFields
        worker={w}
        model=""
        reasoningEffort=""
        onModelChange={vi.fn()}
        onReasoningEffortChange={vi.fn()}
        harnessConfig={config}
        onHarnessConfigChange={vi.fn()}
      />
    </I18nProvider>,
  );
}

describe('per-agent harness fields', () => {
  it('shows the selected adapter only and clears options on a switch', () => {
    const config: AgentHarnessConfig = { kind: 'codex', webSearch: 'cached', verbosity: 'high' };
    const markup = render(worker('codex'), config);
    expect(markup).toContain('name="webSearch"');
    expect(markup).toContain('value="cached" selected=""');
    expect(markup).toContain('name="summary"');
    expect(markup).toContain('value="minimal"');
    expect(markup).not.toContain('name="Bash"');
    expect(configFor(worker('claude-code'), config)).toEqual({ kind: 'claude' });
    expect(configFor(worker('custom'), config)).toBeUndefined();
  });

  it('uses the worker-reported kind and shows effective defaults for custom queues', () => {
    const markup = render({
      ...worker('review-team'),
      agentDefaults: {
        kind: 'agy',
        model: 'gemini-test',
        effort: 'high',
        agyAgent: 'reviewer',
        permissionCap: 'read-only',
        profile: null,
        profiles: [],
        projects: [],
      },
    });
    for (const part of [
      'gemini-test',
      'reviewer',
      'name="mode"',
      'name="timeoutSeconds"',
      'value="max"',
    ]) {
      expect(markup).toContain(part);
    }
    expect(markup).not.toContain('name="webSearch"');
  });

  it('allows only delegated profile and project choices for Meka', () => {
    const markup = render({
      ...worker('meka'),
      agentDefaults: {
        kind: 'meka',
        model: null,
        effort: null,
        agyAgent: null,
        permissionCap: null,
        profile: null,
        profiles: ['economy'],
        projects: ['docs'],
      },
    });
    expect(markup).toContain('value="economy"');
    expect(markup).toContain('value="docs"');
    expect(markup).not.toContain('name="model"');
    expect(markup).not.toContain('name="reasoningEffort"');
  });

  it('does not mutate an existing Claude tool selection', () => {
    const original = ['Bash'];
    expect(toggleTool(original, 'Bash')).toEqual([]);
    expect(toggleTool(original, 'Edit')).toEqual(['Bash', 'Edit']);
    expect(original).toEqual(['Bash']);
    const markup = render(worker('claude-code'), { kind: 'claude', disabledTools: original });
    expect(markup).toContain('name="disableSkills"');
    expect(markup).not.toContain('value="minimal"');
    expect(markup).toContain('name="coldStart"');
  });
});
