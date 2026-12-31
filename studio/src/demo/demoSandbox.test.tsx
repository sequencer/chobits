import '../lib/carbonSetup';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ApiError,
  apiCreatePost,
  apiCreateThread,
  apiCreateThreadDraft,
  apiUpdateThreadDraft,
  apiDecideExecutionHold,
  apiDeleteProject,
  apiDeleteThreadDraft,
  apiDeleteWorkspaceFile,
  apiDownloadBlob,
  apiDownloadWorkspaceFile,
  apiGetTurnFrames,
  apiGetWorkspaceFile,
  apiGetWorkspaceGitStatus,
  apiListWorkspaceFiles,
  apiRemoveProjectMember,
  apiRenameWorkspaceEntry,
  apiUpdateProject,
  apiUpdateThread,
  apiUpdateThreadPlan,
  apiUploadBlob,
  apiUploadWorkspaceFile,
  completeWordPrediction,
  fetchSiteReadiness,
  fetchStudioBootstrap,
  isBabylonUnavailableError,
  isAigisUnavailableError,
  mapHumanUser,
  openStudioEventStream,
  previewApi,
  resetStudioServiceClient,
  startWorkerLoginSession,
  submitWorkerLoginSession,
  type StudioStreamEvent,
} from '../api/httpClient';
import { StudioFeatureFlags } from '../components/StudioFeatureFlags';
import { DemoOverlay } from './DemoOverlay';
import { installDemoTransport, type InstalledDemoTransport } from './installDemoTransport';
import { PromoLandingPage } from './PromoLandingPage';
import { DemoVirtualServer } from './virtualServer';

describe('Standalone Studio Demo Sandbox (zero context pollution)', () => {
  let server: DemoVirtualServer | null = null;
  let transport: InstalledDemoTransport | null = null;

  afterEach(() => {
    transport?.restore();
    transport = null;
    resetStudioServiceClient();
    vi.unstubAllGlobals();
    server?.dispose();
    server = null;
  });

  it('opens only bundled preview applications and applies site and viewer permissions', async () => {
    const assets = vi.fn(async () => Response.json([
      { id: 'web', name: 'Web', inputs: [{ id: 'command', type: 'command', default: 'npm run dev' }] },
      { id: 'offshape', name: 'Offshape', minimumWidth: 1080, inputs: [{ id: 'model', type: 'file' }] },
      { id: 'lefdef', name: 'LEF/DEF', inputs: [{ id: 'files', type: 'files' }] },
    ]));
    vi.stubGlobal('fetch', assets);
    server = new DemoVirtualServer({ storageKey: null });
    transport = installDemoTransport(server, { latencyMs: 0 });
    const thread = 'th-42';
    expect((await fetchStudioBootstrap()).previewsConfigured).toBe(true);
    const { plugins } = await previewApi.catalog();
    expect(plugins).toHaveLength(3);
    expect(plugins[1]?.manifest).toMatchObject({ minimumWidth: 1080, inputs: [{ default: 'models/plate.py' }] });
    expect(await previewApi.files(thread)).toEqual(['models/plate.py', 'layout/inverter.lef', 'layout/chain.def']);
    const web = await previewApi.launch(thread, 'web', 'App', { command: 'never-run', directory: '../elsewhere' });
    const cad = await previewApi.launch(thread, 'offshape', 'Model', {});
    const layout = await previewApi.launch(thread, 'lefdef', 'Layout', { files: ['layout/chain.def'] });
    expect(server.previewUrl(web.id)).toBe('/previews/web/index.html');
    expect(server.previewUrl(cad.id)).toBe('/previews/offshape/index.html');
    expect(server.previewUrl(layout.id)).toBe('/previews/lefdef/index.html?inverter.lef=0');
    await expect(previewApi.launch(thread, '../other', 'Unknown', {})).rejects.toMatchObject({ status: 403 });
    await previewApi.stop(thread, cad.id);
    await previewApi.enable('lefdef', false);
    expect(server.previewUrl(cad.id)).toBe('about:blank');
    expect(server.previewUrl(layout.id)).toBe('about:blank');
    expect((await previewApi.list(thread)).active).toEqual([{ id: web.id, name: 'App', plugin: 'web' }]);
    await expect(previewApi.launch(thread, 'lefdef', 'Disabled', {})).rejects.toMatchObject({ status: 403 });

    server.setPersona('bob@laptop');
    expect((await previewApi.catalog()).plugins).toHaveLength(2);
    expect(server.previewUrl(web.id)).toBe('about:blank');
    await expect(previewApi.enable('lefdef', true)).rejects.toMatchObject({ status: 403 });
    server.setPersona('carol@idc');
    expect((await previewApi.list(thread)).active).toEqual([]);
    await expect(previewApi.stop(thread, web.id)).rejects.toMatchObject({ status: 404 });
    server.resetWorld();
    expect((await previewApi.list(thread)).active).toEqual([]);
    expect((await previewApi.catalog()).plugins.every((p) => p.enabled)).toBe(true);
    expect(assets).toHaveBeenCalledTimes(1);
    expect(assets).toHaveBeenCalledWith('/previews/catalog.json', undefined);
  });

  it('serves full federated bootstrap with accounts, teams, peers, and turn frames through unmodified httpClient', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    const bootstrap = await fetchStudioBootstrap();
    expect(bootstrap.viewer).toBe('alice@laptop');
    expect(bootstrap.sites).toHaveLength(4);
    expect(bootstrap.workerAccounts?.length).toBeGreaterThanOrEqual(5);
    expect(bootstrap.teams?.length).toBeGreaterThanOrEqual(3);

    const firstRun = bootstrap.threads[0]?.items.find((i) => i.type === 'run');
    expect(firstRun && firstRun.type === 'run' && firstRun.turnId).toBeTruthy();
    if (firstRun && firstRun.type === 'run' && firstRun.turnId) {
      const frames = await apiGetTurnFrames(firstRun.turnId);
      expect(frames.frames.length).toBeGreaterThan(0);
    }
  });

  it('cancels active work on close and keeps the closed thread readable until reopened', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 1000 });
    transport = installDemoTransport(server, { latencyMs: 0 });
    server.triggerLiveActivity('th-42');
    const closed = await apiUpdateThread('th-42', { status: 'closed' });
    expect(closed.items.at(-1)).toMatchObject({ type: 'run', status: 'cancelled' });
    await expect(apiCreatePost('th-42', { body: 'Late reply', inReplyTo: null })).rejects.toMatchObject({ status: 409 });
    expect((await fetchStudioBootstrap()).threads.find((t) => t.id === closed.id)?.status).toBe('closed');
    const reopened = await apiUpdateThread('th-42', { status: 'open' });
    expect(reopened.items.at(-1)).toMatchObject({ type: 'run', status: 'cancelled' });
  });

  it('shares project plans without changing thread activity, membership or execution', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });
    const getThread = async () => (await fetchStudioBootstrap()).threads.find((t) => t.id === 'th-42')!;
    const before = await getThread();
    const plan = { stage: 'in_review', priority: 'medium', owner: 'bob@laptop' } as const;
    const save = () => apiUpdateThreadPlan('proj-axi', before.id, plan);
    await expect(save()).resolves.toEqual(plan);
    expect(await getThread()).toEqual({ ...before, plan });
    server.setPersona('bob@laptop');
    expect((await getThread()).plan).toEqual(plan);
    await expect(save()).rejects.toMatchObject({ status: 403 });
    server.setPersona('alice@laptop');
    await expect(apiUpdateThreadPlan('proj-fed', before.id, plan)).rejects.toMatchObject({ status: 404 });
    await apiUpdateThread(before.id, { status: 'closed' });
    await expect(save()).rejects.toMatchObject({ status: 409 });
    expect((await apiUpdateThread(before.id, { status: 'open' })).plan).toEqual(plan);
    await apiRemoveProjectMember('proj-axi', plan.owner);
    expect((await getThread()).plan).toEqual({ ...plan, owner: null });
    await expect(save()).rejects.toMatchObject({ status: 400 });
    expect((await apiUpdateThread(before.id, { projectId: 'proj-fed' })).plan).toBeUndefined();
  });

  it('streams SSE hello, agent run_frames, run_updated, and reply post_created when mentioning an agent', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 10 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    const received: StudioStreamEvent[] = [];
    const closeStream = openStudioEventStream((evt) => {
      received.push(evt);
    });

    await new Promise((r) => setTimeout(r, 15));
    expect(received.some((e) => e.type === 'hello')).toBe(true);

    const postRes = await apiCreatePost('th-42', {
      body: '@codex-5.3@laptop 请验证 AXI4-Lite 64-beat 突发读写握手边界',
      inReplyTo: 7,
    });
    // Wakes both explicitly mentioned codex-5.3@laptop and auto-subscribed claude-opus@idc
    expect(postRes.runs?.map((r) => r.agent)).toEqual(
      expect.arrayContaining(['codex-5.3@laptop', 'claude-opus@idc']),
    );

    await new Promise((r) => setTimeout(r, 80));
    closeStream();

    expect(received.some((e) => e.type === 'run_frames')).toBe(true);
    expect(received.some((e) => e.type === 'run_updated')).toBe(true);
    expect(received.some((e) => e.type === 'post_created')).toBe(true);
  });

  it('enforces Execution Gate holds on unshared cross-site calls and wakes the agent upon release', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    // gemini-pro@eu-gpu is owned by dave@eu-gpu without an active share for alice@laptop
    const heldRes = await apiCreatePost('th-41', {
      body: '@gemini-pro@eu-gpu 请在 8xH100 节点复测 FP8 分块吞吐',
      inReplyTo: 1,
    });
    expect(heldRes.holds?.length).toBe(1);
    const hold = heldRes.holds![0]!;
    expect(hold.status).toBe('pending');

    const decisionRes = await apiDecideExecutionHold(hold.id, {
      action: 'release',
      wake_id: hold.wakeId,
      permission_ceiling: hold.permissionCeiling,
      authorized_input_hash: hold.authorizedInputHash,
      grant_policy: '1w',
    });
    expect(decisionRes.hold?.status).toBe('released');
    const postsAfter =
      decisionRes.thread?.items.filter((i) => i.type === 'post') ?? [];
    expect(postsAfter[postsAfter.length - 1]?.author).toBe('gemini-pro@eu-gpu');
  });

  it('simulates guided OAuth device-code and direct API-token connection flows without exposing raw terminal state', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    const started = await startWorkerLoginSession({
      workerAddress: 'codex-runner@laptop',
      authMethod: 'oauth',
      reloginSlotId: 'slot-codex-alice-expired',
      label: 'Codex 备用槽（已重登）',
    });
    expect(started.status).toBe('running');
    expect(started.authMethod).toBe('oauth');
    expect('screen' in started).toBe(false);
    expect(started.challenge?.phase).toBe('device_code');
    expect(started.challenge?.authUrl).toContain('https://auth.chobits.example/codex/device');
    expect(started.challenge?.deviceCode).toMatch(/^CHOB-[A-F0-9]{4}$/);

    const completed = await submitWorkerLoginSession(started.id, { confirm: true });
    expect(completed.status).toBe('completed');
    expect(completed.committedSlot?.health).toBe('ready');
    expect(completed.committedSlot?.remainingPct).toBe(100);

    const apiKeySession = await startWorkerLoginSession({
      workerAddress: 'codex-runner@laptop',
      authMethod: 'api_key',
      apiKey: 'sk-demo-token-12345678',
      label: 'Codex API 直连槽',
      localPolicy: 'owner_only',
    });
    expect(apiKeySession.status).toBe('completed');
    expect(JSON.stringify(apiKeySession)).not.toContain('sk-demo-token-12345678');
    expect(apiKeySession.committedSlot?.localPolicy).toBe('owner_only');
  });

  it('supports persona switching and end-to-end OIDC unmapped user onboarding', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    server.setPersona('bob@laptop');
    const asBob = await fetchStudioBootstrap();
    expect(asBob.viewer).toBe('bob@laptop');

    server.enterOnboardingMode('newcomer@chobits.mesh');
    let caughtError: unknown;
    try {
      await fetchStudioBootstrap();
    } catch (err) {
      caughtError = err;
    }
    expect(caughtError).toBeInstanceOf(ApiError);
    expect((caughtError as ApiError).status).toBe(401);

    const mapped = await mapHumanUser({
      local_name: 'eve',
      display_name: '陈伊芙',
    });
    expect(mapped.address).toBe('eve@laptop');

    const asEve = await fetchStudioBootstrap();
    expect(asEve.viewer).toBe('eve@laptop');
  });

  it('renders Carbon DemoOverlay pill, product tour, and PromoLandingPage cleanly in SSR', () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    const overlayHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <DemoOverlay server={server} onBackToPromo={() => {}} />
      </StudioFeatureFlags>,
    );
    expect(overlayHtml).toContain('cb-demo-dock');
    expect(overlayHtml).toContain('cb-demo-scene-nav');
    expect(overlayHtml).toContain('cds--btn--2xl');
    expect(overlayHtml).not.toContain('@alice@laptop');
    expect(overlayHtml).not.toContain('cb-demo-scenario-select');

    const promoHtml = renderToStaticMarkup(
      <StudioFeatureFlags>
        <PromoLandingPage onLaunchFullscreenStudio={() => {}} />
      </StudioFeatureFlags>,
    );
    expect(promoHtml).toContain('cb-promo-root');
    expect(promoHtml).toContain('cds--header');
    expect(promoHtml).toContain('id="beyond-cli"');
    expect(promoHtml).toContain('id="beyond-web"');
    expect(promoHtml).toContain('id="demo"');
    expect(promoHtml).toContain('cb-diagram-svg');
    expect(promoHtml).toContain('cb-preview-workflow');
    expect(promoHtml).toContain('cb-preview-collab');
    const sectionOne = promoHtml.slice(promoHtml.indexOf('id="beyond-cli"'), promoHtml.indexOf('id="beyond-web"'));
    expect(sectionOne).toContain('01.3');
    expect(sectionOne).toMatch(/data-preview="workspace-previews".*?cb-preview-wf-thread.*?24 毫米.*?>Web<.*?>LEF\/DEF Viewer<.*?>Offshape</s);
    expect(sectionOne).not.toContain('暂停轮播');
    expect(promoHtml).toContain('cb-preview-pool');
    expect(promoHtml).toContain('cb-preview-gate');
    expect(promoHtml).toContain('cb-preview-studio');
    expect(promoHtml).toContain('retry.rs');
    expect(promoHtml).toContain('gemini');
    expect(promoHtml).toContain('chatgpt');
    expect(promoHtml).toContain('nix build .#chobits-studio-demo');
    expect(promoHtml).not.toContain('bubblewrap');
    expect(promoHtml).not.toContain('STEER');
    expect(promoHtml).not.toContain('<iframe');
  });

  it('renames, customizes icon/color, and deletes a project in virtualServer while moving its threads to Uncategorized', async () => {
    server = new DemoVirtualServer({ storageKey: null, stepDelayMs: 0 });
    transport = installDemoTransport(server, { latencyMs: 0 });

    const renamed = await apiUpdateProject('proj-axi', {
      name: 'AXI 2.0 Verification',
      icon: 'flame',
      color: 'amber',
    });
    expect(renamed.name).toBe('AXI 2.0 Verification');
    expect(renamed.icon).toBe('flame');
    expect(renamed.color).toBe('amber');

    const clearedColor = await apiUpdateProject('proj-axi', { color: null });
    expect(clearedColor.icon).toBe('flame');
    expect(clearedColor.color).toBeUndefined();

    await apiDeleteProject('proj-axi');
    const after = await fetchStudioBootstrap();
    expect(after.projects.some((p) => p.id === 'proj-axi')).toBe(false);
    const th42 = after.threads.find((t) => t.id === 'th-42');
    expect(th42?.projectId).toBeNull();
    expect(th42?.pinned).toBe(false);

    // One-time draft buffer: saving replaces previous draft, abandoning permanently deletes it
    const d1 = await apiCreateThreadDraft({
      title: 'First Draft',
      prompt: 'First prompt',
      projectId: 'proj-fed',
      summaryAgent: null,
    });
    const d2 = await apiUpdateThreadDraft(d1.id, {
      version: d1.version,
      title: 'Second Draft',
      prompt: 'Second prompt',
      projectId: null,
      summaryAgent: null,
    });
    expect(d1.id).toBe(d2.id);
    expect(d2.version).toBe(d1.version + 1);
    await apiDeleteThreadDraft(d1.id, d1.version);
    const withDraft = await fetchStudioBootstrap();
    expect(withDraft.userThreadDrafts).toHaveLength(1);
    expect(withDraft.userThreadDrafts?.[0]?.prompt).toBe('Second prompt');

    await apiDeleteThreadDraft(d2.id, d2.version);
    const afterDiscard = await fetchStudioBootstrap();
    expect(afterDiscard.userThreadDrafts).toEqual([]);

    const image = await apiUploadBlob(new File(['png'], 'draft.png', { type: 'image/png' }));
    const imageDraft = await apiCreateThreadDraft({
      title: 'Image', prompt: '', projectId: null, summaryAgent: null, attachments: [image],
    });
    const restored = (await fetchStudioBootstrap()).userThreadDrafts?.[0];
    expect(restored?.attachments?.[0]).toMatchObject({ sha256: image.sha256, kind: 'image', sizeBytes: 3 });
    const published = await apiCreateThread({
      title: 'Image', prompt: '', projectId: null, summaryAgent: null,
      draftId: imageDraft.id, draftVersion: imageDraft.version, attachments: restored?.attachments,
    });
    expect(published.thread.items[0]).toMatchObject({ attachments: [{ sha256: image.sha256 }] });
    expect((await fetchStudioBootstrap()).userThreadDrafts).toEqual([]);

    const wordPred = await completeWordPrediction({
      before: 'Can you help me figure ',
      prefix: 'o',
    });
    expect(wordPred.suffix).toBe('ut');
    expect(wordPred.confidence).toBeGreaterThanOrEqual(0.15);
  });

  it('enforces direct Bearer grants, single-use writes, dedicated origins, and simulated service outages in DemoVirtualServer', async () => {
    server = new DemoVirtualServer({
      storageKey: null,
      stepDelayMs: 0,
      aigisOrigin: 'https://aigis.demo.local',
      babylonOrigin: 'https://babylon.demo.local',
    });
    transport = installDemoTransport(server, { latencyMs: 0 });

    const bootstrap = await fetchStudioBootstrap();
    expect(bootstrap.aigisOrigin).toBe('https://aigis.demo.local');
    expect(bootstrap.babylonOrigin).toBe('https://babylon.demo.local');

    // Direct call without Bearer grant is rejected with 401
    const unauthWs = await server.handleRequest('GET', 'https://aigis.demo.local/api/v1/threads/th-42/files');
    expect(unauthWs.status).toBe(401);
    const unauthBlob = await server.handleRequest('POST', 'https://babylon.demo.local/api/v1/blobs?name=test.txt', 'abc');
    expect(unauthBlob.status).toBe(401);

    // Authenticated workspace reads via httpClient succeed and survive grant expiry via transparent refresh
    const listed = await apiListWorkspaceFiles('th-42');
    expect(listed.files.length).toBeGreaterThan(0);
    const git = await apiGetWorkspaceGitStatus('th-42');
    expect(git.isGitRepo).toBe(false);
    expect(git.repos?.map((r) => r.root)).toEqual(['rtl', 'tb']);
    server.expireAllGrants();
    const firstFile = await apiGetWorkspaceFile('th-42', listed.files[0]!.path);
    expect(firstFile.contentLoaded).toBe(true);

    // Single-use workspace writes (upload, rename, delete) + Babylon upload & download
    const up = await apiUploadWorkspaceFile('th-42', 'notes/new.txt', new File(['abc'], 'new.txt', { type: 'text/plain' }));
    expect(up.sizeBytes).toBe(3);
    const dlWs = await apiDownloadWorkspaceFile('th-42', 'notes/new.txt');
    expect(dlWs.size).toBe(3);
    await apiRenameWorkspaceEntry('th-42', 'notes/new.txt', 'notes/renamed.txt');
    await apiDeleteWorkspaceFile('th-42', 'notes/renamed.txt');

    // Replaying a consumed single-use write grant directly fails with 401
    const minted = await server.handleRequest('POST', '/api/v1/studio/grants', {
      service: 'aigis',
      method: 'POST',
      path: '/api/v1/threads/th-42/folders',
      query: {},
      threadId: 'th-42',
      intent: { path: 'once-folder' },
    });
    expect(minted.status).toBe(200);
    const token = (minted.body as { grant: string }).grant;
    const hdrs = new Headers({ Authorization: `Bearer ${token}` });
    const firstUse = await server.handleRequest('POST', 'https://aigis.demo.local/api/v1/threads/th-42/folders', { path: 'once-folder' }, hdrs);
    expect(firstUse.status).toBe(200);
    const replayUse = await server.handleRequest('POST', 'https://aigis.demo.local/api/v1/threads/th-42/folders', { path: 'once-folder' }, hdrs);
    expect(replayUse.status).toBe(401);

    // Babylon upload + download
    const staged = await apiUploadBlob(new File(['artifact-bytes'], 'report.txt', { type: 'text/plain' }), 'th-42');
    expect(staged.sha256).toMatch(/^[0-9a-f]{64}$/);
    const downloadedBlob = await apiDownloadBlob(staged.sha256!, 'th-42');
    expect(downloadedBlob.size).toBe(14);

    // Simulated Babylon outage: readiness is degraded (HTTP 200, ready: true), blob fails 503 babylon_unavailable, text posts & workspace continue
    server.setServiceAvailability({ babylon: 'unavailable' });
    expect(await fetchSiteReadiness()).toEqual({
      ready: true,
      status: 'degraded',
      database: 'ok',
      babylon: 'unavailable',
      aigis: 'ok',
    });
    await expect(apiUploadBlob(new File(['x'], 'x.txt'), 'th-42')).rejects.toSatisfy(isBabylonUnavailableError);
    expect((await apiCreatePost('th-42', { body: 'Ordinary text post during Babylon outage', inReplyTo: null })).post?.body).toContain('Ordinary text post');
    expect((await apiListWorkspaceFiles('th-42')).files.length).toBeGreaterThan(0);

    // Simulated Aigis outage: workspace fails 503 aigis_unavailable while Babylon & text posts continue
    server.setServiceAvailability({ babylon: 'ok', aigis: 'unavailable' });
    expect(await fetchSiteReadiness()).toEqual({
      ready: true,
      status: 'degraded',
      database: 'ok',
      babylon: 'ok',
      aigis: 'unavailable',
    });
    await expect(apiListWorkspaceFiles('th-42')).rejects.toSatisfy(isAigisUnavailableError);
    expect((await apiUploadBlob(new File(['still-works'], 'ok.txt'), 'th-42')).sizeBytes).toBe(11);
  });
});
