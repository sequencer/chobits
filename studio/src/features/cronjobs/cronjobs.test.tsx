import '../../lib/carbonSetup';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { StudioProvider } from '../../api/studioStore';
import { StudioFeatureFlags } from '../../components/StudioFeatureFlags';
import { DemoVirtualServer } from '../../demo/virtualServer';
import { I18nProvider } from '../../i18n';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREADS,
  INITIAL_WORKER_RESOURCES,
} from '../../__tests__/fixtures';
import type { Cronjob } from '../../types/models';
import { CronjobsPage } from './CronjobsPage';

describe('CronjobsPage & DemoVirtualServer /fed/v1/cronjobs integration', () => {
  it('renders CronjobsPage empty state and job cards with Carbon indicators and tags', () => {
    const emptyHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              sites: INITIAL_SITES,
              identities: INITIAL_IDENTITIES,
              workerResources: INITIAL_WORKER_RESOURCES,
              projects: INITIAL_PROJECTS,
              threads: INITIAL_THREADS,
              executionHolds: INITIAL_EXECUTION_HOLDS,
              cronjobs: [],
            }}
          >
            <CronjobsPage />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(emptyHtml).toContain('cronjobs-page');

    const sampleJobs: Cronjob[] = [
      {
        id: 'cj-1',
        siteId: 'laptop',
        ownerAddress: 'alice@laptop',
        name: 'Daily Health Audit',
        description: 'Runs every weekday morning',
        enabled: true,
        triggerKind: 'cron',
        cronExpr: '0 9 * * MON-FRI',
        timezone: '+08:00',
        intervalSecs: 60,
        targetMode: 'existing_thread',
        threadId: INITIAL_THREADS[0]?.id ?? 'th-1',
        projectId: null,
        threadTitleTemplate: '',
        agentAddress: INITIAL_IDENTITIES.find((i) => i.kind === 'agent')?.address ?? null,
        promptTemplate: 'Run daily repository health check',
        pollUrl: '',
        pollMethod: 'GET',
        pollHeaders: {},
        pollBody: '',
        pollTimeoutSecs: 15,
        pollCondition: 'on_change',
        pollMatchPattern: '',
        pollJsonPath: '',
        pollFireOnInitial: false,
        nextRunAt: '2026-12-25T01:00:00Z',
        running: false,
        lastRunAt: '2026-12-24T01:00:00Z',
        lastTriggeredAt: '2026-12-24T01:00:00Z',
        lastStatus: 'triggered',
        lastError: null,
        lastThreadId: INITIAL_THREADS[0]?.id ?? 'th-1',
        lastHttpStatus: null,
        lastResponsePreview: null,
        runCount: 4,
        triggerCount: 4,
        consecutiveFailures: 0,
        createdAt: '2026-12-20T00:00:00Z',
        updatedAt: '2026-12-24T01:00:00Z',
      },
      {
        id: 'cj-2',
        siteId: 'laptop',
        ownerAddress: 'alice@laptop',
        name: 'Webhook Feed Poller',
        description: 'Polls release endpoint every 30s',
        enabled: true,
        triggerKind: 'url_poll',
        cronExpr: '',
        timezone: 'UTC',
        intervalSecs: 30,
        targetMode: 'new_thread',
        threadId: null,
        projectId: null,
        threadTitleTemplate: '[Release] {{job_name}}',
        agentAddress: null,
        promptTemplate: 'Summarize {{response}}',
        pollUrl: 'https://api.example.com/releases',
        pollMethod: 'GET',
        pollHeaders: { Authorization: '••••••••' },
        pollBody: '',
        pollTimeoutSecs: 15,
        pollCondition: 'on_change',
        pollMatchPattern: '',
        pollJsonPath: '',
        pollFireOnInitial: false,
        nextRunAt: '2026-12-24T04:00:00Z',
        running: false,
        lastRunAt: null,
        lastTriggeredAt: null,
        lastStatus: 'idle',
        lastError: null,
        lastThreadId: null,
        lastHttpStatus: null,
        lastResponsePreview: null,
        runCount: 0,
        triggerCount: 0,
        consecutiveFailures: 0,
        createdAt: '2026-12-24T03:00:00Z',
        updatedAt: '2026-12-24T03:00:00Z',
      },
    ];

    const populatedHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              sites: INITIAL_SITES,
              identities: INITIAL_IDENTITIES,
              workerResources: INITIAL_WORKER_RESOURCES,
              projects: INITIAL_PROJECTS,
              threads: INITIAL_THREADS,
              executionHolds: INITIAL_EXECUTION_HOLDS,
              cronjobs: sampleJobs,
            }}
          >
            <CronjobsPage />
          </StudioProvider>
        </I18nProvider>
      </StudioFeatureFlags>,
    );
    expect(populatedHtml).toContain('Daily Health Audit');
    expect(populatedHtml).toContain('Webhook Feed Poller');
    expect(populatedHtml).toContain('https://api.example.com/releases');
    expect(populatedHtml).toContain('0 9 * * MON-FRI');
  });

  it('supports full CRUD and manual run simulation in DemoVirtualServer', async () => {
    const server = new DemoVirtualServer({ storageKey: null });

    const createRes = await server.handleRequest('POST', '/fed/v1/cronjobs', {
      name: 'Incident Feed',
      triggerKind: 'url_poll',
      intervalSecs: 45,
      targetMode: 'new_thread',
      pollUrl: 'https://status.example.com/feed.json',
      pollCondition: 'json_match',
      pollJsonPath: 'status',
      pollMatchPattern: 'degraded',
      promptTemplate: 'Triage status event: {{response}}',
    });
    expect(createRes.status).toBe(201);
    const created = createRes.body as Cronjob;
    expect(created.name).toBe('Incident Feed');
    expect(created.triggerKind).toBe('url_poll');

    const runRes = await server.handleRequest('POST', `/fed/v1/cronjobs/${created.id}/run`, {
      forcePrompt: true,
    });
    expect(runRes.status).toBe(200);

    const detailRes = await server.handleRequest('GET', `/fed/v1/cronjobs/${created.id}`);
    expect(detailRes.status).toBe(200);
    const detail = detailRes.body as { job: Cronjob; runs: unknown[] };
    expect(detail.job.triggerCount).toBe(1);
    expect(detail.runs.length).toBe(1);

    const delRes = await server.handleRequest('DELETE', `/fed/v1/cronjobs/${created.id}`);
    expect(delRes.status).toBe(200);
  });
});
