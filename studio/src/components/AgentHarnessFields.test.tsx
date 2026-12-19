import { fields, editAdvanced, fieldError, indexedName } from '../lib/advancedHarness';
import {
  clearDevtoolsCapture,
  getDevtoolsCaptureSnapshot,
  recordHttpStart,
  recordHttpSuccess,
  recordSseFrame,
} from '../api/devtoolsRecorder';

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

describe('native configuration catalog', () => {
  it('renders each catalog entry on its adapter and identifies the prompt channel', () => {
    for (const [kind, catalog] of Object.entries(fields)) {
      const markup = render(worker(kind));
      for (const key of Object.keys(catalog)) expect(markup).toContain('name="' + key + '"');
      expect(markup.includes('name="systemPrompt"')).toBe(['codex', 'claude'].includes(kind));
      expect(markup).toContain('name="promptPrefix"');
      expect(markup).toContain('name="promptSuffix"');
      expect(markup).not.toContain('name="hooks"');
    }
    expect(indexedName('claude', '--append-system-prompt')).toBe('appendSystemPrompt');
    expect(indexedName('codex', 'baseInstructions')).toBe('systemPrompt');
  });

  it('preserves multiline content, false and zero, and removes just the cleared setting', () => {
    const prompt = '  Review this.\n\n中文 <test>\n';
    const config = editAdvanced({ kind: 'codex' }, 'systemPrompt', prompt);
    const limited = editAdvanced(
      editAdvanced(config, 'allow_login_shell', false),
      'project_doc_max_bytes',
      0,
    );
    expect(limited.advanced).toEqual({
      systemPrompt: prompt,
      allow_login_shell: false,
      project_doc_max_bytes: 0,
    });
    expect(editAdvanced(limited, 'systemPrompt', '').advanced).toEqual({
      allow_login_shell: false,
      project_doc_max_bytes: 0,
    });
    expect(config.advanced?.systemPrompt).toEqual(prompt);
    expect(render(worker('codex'), limited)).toContain('中文 &lt;test&gt;');
    expect(configFor(worker('agy'), limited)).toEqual({ kind: 'agy' });
    expect(editAdvanced({ kind: 'meka', project: 'docs' }, 'clearProject', true)).toMatchObject({
      project: null,
    });
  });

  it('validates structured outputs, domain lists, names and integer ranges', () => {
    const check = (name: string, v: string | number) => fieldError(fields.codex[name]!, v, false);
    expect(check('outputSchema', '[]')).toBeTruthy();
    expect(check('outputSchema', '{"type":"object"}')).toBe('');
    expect(check('tools.web_search.allowed_domains', 'https://example.org')).toBeTruthy();
    expect(check('tools.web_search.allowed_domains', 'example.org\ndocs.test')).toBe('');
    expect(check('project_doc_fallback_filenames', '../file')).toBeTruthy();
    expect(check('agents.max_depth', 0)).toBe('');
    expect(check('agents.max_depth', 2.5)).toBeTruthy();
  });

  it('removes private prompts from diagnostic requests, bootstrap and SSE', () => {
    clearDevtoolsCapture();
    const agent = { harnessConfig: { kind: 'codex', advanced: { systemPrompt: 'test-private' } } };
    const id = recordHttpStart({ method: 'PATCH', url: '/agents', requestBody: agent });
    recordHttpSuccess(id, 200, { identities: [agent] });
    recordSseFrame('agent_updated', JSON.stringify(agent), agent);
    expect(JSON.stringify(getDevtoolsCaptureSnapshot())).not.toContain('test-private');
    expect(agent.harnessConfig.advanced.systemPrompt).toBe('test-private');
    clearDevtoolsCapture();
  });
});
