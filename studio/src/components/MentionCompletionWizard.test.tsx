// @vitest-environment happy-dom
import { createRef } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '../i18n';
import type { WorkerResource } from '../types/models';
import { MentionCompletionMenu } from './MentionCompletionWizard';

describe('MentionCompletionMenu harness stage', () => {
  it('uses the compact loading label inline and keeps the full hint in title tooltip', () => {
    const loadingWorker: WorkerResource = {
      id: 'agy@site-a',
      address: 'agy@site-a',
      name: 'agy',
      harness: 'agy',
      site: 'site-a',
      status: 'online',
      owners: [],
      modelsLoading: true,
      models: [],
      allowedPermissions: ['workspace-write'],
      isLocal: true,
    };
    const readyWorker: WorkerResource = {
      id: 'codex@site-a',
      address: 'codex@site-a',
      name: 'codex',
      harness: 'codex',
      site: 'site-a',
      status: 'online',
      owners: [],
      modelsLoading: false,
      defaultModel: 'gpt-5.4',
      models: [{ id: 'gpt-5.4', isDefault: true, reasoningEfforts: ['medium'] }],
      allowedPermissions: ['workspace-write'],
      isLocal: true,
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <MentionCompletionMenu
          wizardState={{
            anchorStart: 0,
            anchorEnd: 1,
            coords: { left: 0, top: 24 },
            stage: 'harness',
            fuzzyQuery: '',
            activeKey: 'harness:agy@site-a',
            selectedWorker: null,
            selectedModel: null,
            transitionPhase: 'idle',
            error: null,
          }}
          placement="below-caret"
          spawningAgent={false}
          stageBreadcrumb="选择 Harness"
          rootGroups={[]}
          items={[
            { key: 'harness:agy@site-a', kind: 'harness', worker: loadingWorker },
            { key: 'harness:codex@site-a', kind: 'harness', worker: readyWorker },
          ]}
          resolvedActiveKey="harness:agy@site-a"
          hasWorkers
          originThread={null}
          localSite="site-a"
          fuzzyInputRef={createRef<HTMLInputElement>()}
          completionListRef={createRef<HTMLDivElement>()}
          onFuzzyChange={vi.fn()}
          onFuzzyKeyDown={vi.fn()}
          onHoverItem={vi.fn()}
          onConfirmItem={vi.fn()}
        />
      </I18nProvider>,
    );

    expect(html).toContain('Antigravity');
    expect(html).toContain('加载模型中…');
    expect(html).toContain('title="正在从 Worker 获取真实模型列表与推理强度…"');
    expect(html).not.toContain('>正在从 Worker 获取真实模型列表与推理强度…<');
    expect(html).toContain('Codex');
  });
});
