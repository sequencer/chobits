import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { clearDevtoolsCapture, getDevtoolsCaptureSnapshot } from './devtoolsRecorder';
import {
  ApiError,
  apiCreatePost,
  apiCreateWorkspaceFolder,
  apiDeleteWorkspaceEntries,
  apiDeleteWorkspaceFile,
  apiDownloadBlob,
  apiDownloadWorkspaceFile,
  apiGetWorkspaceFile,
  apiGetWorkspaceGitStatus,
  apiListWorkspaceFiles,
  apiRenameWorkspaceEntry,
  apiUploadBlob,
  apiUploadWorkspaceFile,
  fetchSiteReadiness,
  fetchStudioBootstrap,
  getStudioServiceOrigins,
  isAigisUnavailableError,
  isBabylonUnavailableError,
  isStageExpiredError,
  resetStudioServiceClient,
  setStudioServiceOrigins,
  subscribeHttpAuthErrors,
} from './httpClient';
import { sha256Hex, sha256HexSync } from './sha256';

const textFile = {
  path: 'src/a.txt',
  content: 'hello 世界\r\n',
  sizeBytes: 14,
  isBinary: false,
  tooLarge: false,
  updatedAt: '2026-12-28T00:00:00Z',
};

function grantResponse(token: string, origin: string | null = '', ttlMs = 60_000) {
  return new Response(
    JSON.stringify({
      grant: token,
      expiresAt: new Date(Date.now() + ttlMs).toISOString(),
      origin,
    }),
    { status: 200, headers: { 'Content-Type': 'application/json' } },
  );
}

beforeEach(() => {
  resetStudioServiceClient();
  clearDevtoolsCapture();
});

afterEach(() => {
  resetStudioServiceClient();
  clearDevtoolsCapture();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('SHA-256 digest helper', () => {
  it('computes exact FIPS 180-4 SHA-256 via WebCrypto and pure-JS fallback', async () => {
    const abc = new TextEncoder().encode('abc');
    const empty = new Uint8Array(0);
    const longMsg = new TextEncoder().encode('abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq');

    expect(sha256HexSync(empty)).toBe('e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855');
    expect(sha256HexSync(abc)).toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
    expect(sha256HexSync(longMsg)).toBe('248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1');

    expect(await sha256Hex(abc)).toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');

    vi.stubGlobal('crypto', { randomUUID: () => 'uuid-1' });
    expect(await sha256Hex(abc)).toBe('ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
  });
});

describe('aigis & babylon direct grant HTTP contracts', () => {
  it('caches a thread-scoped read grant across workspace reads and refreshes once on 401 without logging out Studio', async () => {
    setStudioServiceOrigins({ aigisOrigin: 'https://aigis.example.org' });
    const authErrors: unknown[] = [];
    const unsubscribe = subscribeHttpAuthErrors((err) => authErrors.push(err));

    const fetchMock = vi.fn()
      // 1. Mint read grant #1
      .mockResolvedValueOnce(grantResponse('ws-read-1', 'https://aigis.example.org'))
      // 2. GET /files
      .mockResolvedValueOnce(
        new Response(JSON.stringify({
          files: [
            { path: 'src/a.txt', sizeBytes: 14, isBinary: false, tooLarge: false, updatedAt: '2026-12-28T00:00:00Z', etag: '"v1"' },
            { path: 'bin/data.bin', size_bytes: 9001, is_binary: true, too_large: false, updated_at: '2026-12-28T00:00:00Z', etag: '"v2"' },
          ],
          folders: ['uploads'],
        })),
      )
      // 3. GET /files/src/a.txt (reuses ws-read-1)
      .mockResolvedValueOnce(
        new Response(JSON.stringify(textFile), { headers: { ETag: '"version-1"' } }),
      )
      // 4. GET /git/status -> 401 expired grant
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: 'Grant expired' }), { status: 401 }))
      // 5. Mint refreshed read grant #2
      .mockResolvedValueOnce(grantResponse('ws-read-2', 'https://aigis.example.org'))
      // 6. Retry GET /git/status -> 200
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ isGitRepo: true, branch: 'main', commit: 'abc1234', headFiles: {} })),
      );
    vi.stubGlobal('fetch', fetchMock);

    try {
      const listed = await apiListWorkspaceFiles('th');
      expect(listed.folders).toEqual(['uploads']);
      expect(listed.files[0]).toMatchObject({ path: 'src/a.txt', content: '', contentLoaded: false, sizeBytes: 14, isBinary: false, etag: '"v1"' });
      expect(listed.files[1]).toMatchObject({ path: 'bin/data.bin', content: '', contentLoaded: false, sizeBytes: 9001, isBinary: true, etag: '"v2"' });

      const read = await apiGetWorkspaceFile('th', textFile.path);
      expect(read.etag).toBe('"version-1"');
      expect(read.content).toBe(textFile.content);
      expect(read.contentLoaded).toBe(true);

      const git = await apiGetWorkspaceGitStatus('th');
      expect(git.branch).toBe('main');

      // Grant request #1 omitted intent and used files* wildcard
      expect(fetchMock.mock.calls[0]?.[0]).toBe('/api/v1/studio/grants');
      expect(JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body))).toEqual({
        service: 'aigis',
        method: 'GET',
        path: '/api/v1/threads/th/files*',
        query: {},
        threadId: 'th',
      });
      // Direct reads targeted aigisOrigin with Bearer grant and credentials: 'omit'
      expect(fetchMock.mock.calls[1]?.[0]).toBe('https://aigis.example.org/api/v1/threads/th/files');
      expect((fetchMock.mock.calls[1]?.[1] as RequestInit).credentials).toBe('omit');
      expect(new Headers(fetchMock.mock.calls[1]?.[1]?.headers).get('Authorization')).toBe('Bearer ws-read-1');

      expect(fetchMock.mock.calls[2]?.[0]).toBe('https://aigis.example.org/api/v1/threads/th/files/src/a.txt');
      expect(new Headers(fetchMock.mock.calls[2]?.[1]?.headers).get('Authorization')).toBe('Bearer ws-read-1');

      // Refresh happened after 401 and retried with ws-read-2
      expect(fetchMock.mock.calls[4]?.[0]).toBe('/api/v1/studio/grants');
      expect(fetchMock.mock.calls[5]?.[0]).toBe('https://aigis.example.org/api/v1/threads/th/git/status');
      expect(new Headers(fetchMock.mock.calls[5]?.[1]?.headers).get('Authorization')).toBe('Bearer ws-read-2');
      // Direct workspace 401 did NOT trigger Studio OIDC logout
      expect(authErrors).toEqual([]);

      // Grant secrets never leak into devtools diagnostics
      const diagJson = JSON.stringify(getDevtoolsCaptureSnapshot().entries);
      expect(diagJson).not.toContain('ws-read-1');
      expect(diagJson).not.toContain('ws-read-2');
    } finally {
      unsubscribe();
    }
  });

  it('requests single-use write grants with SHA-256 + size_bytes + ifNoneMatch="*" on PUT and never reuses write grants', async () => {
    setStudioServiceOrigins({ aigisOrigin: 'https://ws.example.org' });
    const payload = new TextEncoder().encode('abc');
    const expectedSha = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad';
    const file = new File([payload], 'sample.txt', { type: 'text/plain' });

    const fetchMock = vi.fn()
      // PUT attempt 1: grant + PUT -> 201
      .mockResolvedValueOnce(grantResponse('ws-put-1', 'https://ws.example.org'))
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ path: 'uploads/sample.txt', size_bytes: 3, etag: `"${expectedSha}"` }), {
          status: 201,
          headers: { ETag: `"${expectedSha}"` },
        }),
      )
      // PUT attempt 2: fresh grant + PUT -> 409
      .mockResolvedValueOnce(grantResponse('ws-put-2', 'https://ws.example.org'))
      .mockResolvedValueOnce(new Response(JSON.stringify({ error: 'already exists' }), { status: 409 }))
      // Download raw bytes: read grant + GET
      .mockResolvedValueOnce(grantResponse('ws-read-dl', 'https://ws.example.org'))
      .mockResolvedValueOnce(new Response(payload, { status: 200, headers: { 'Content-Type': 'application/octet-stream' } }));
    vi.stubGlobal('fetch', fetchMock);

    const uploaded = await apiUploadWorkspaceFile('th', 'uploads/sample.txt', file);
    expect(uploaded).toEqual({ path: 'uploads/sample.txt', sizeBytes: 3, etag: `"${expectedSha}"` });

    expect(fetchMock.mock.calls[0]?.[0]).toBe('/api/v1/studio/grants');
    expect(JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body))).toEqual({
      service: 'aigis',
      method: 'PUT',
      path: '/api/v1/threads/th/files/uploads/sample.txt',
      query: {},
      threadId: 'th',
      intent: {
        size_bytes: 3,
        sha256: expectedSha,
        ifNoneMatch: '*',
      },
    });

    expect(fetchMock.mock.calls[1]?.[0]).toBe('https://ws.example.org/api/v1/threads/th/files/uploads/sample.txt');
    const putInit = fetchMock.mock.calls[1]?.[1] as RequestInit;
    expect(putInit.method).toBe('PUT');
    expect(putInit.credentials).toBe('omit');
    const putHeaders = new Headers(putInit.headers);
    expect(putHeaders.get('Content-Type')).toBe('application/octet-stream');
    expect(putHeaders.get('If-None-Match')).toBe('*');
    expect(putHeaders.get('If-Match')).toBeNull();
    expect(putHeaders.get('Idempotency-Key')).toBeNull();
    expect(putHeaders.get('Authorization')).toBe('Bearer ws-put-1');

    // Second upload MUST mint a fresh single-use grant (ws-put-2)
    await expect(apiUploadWorkspaceFile('th', 'uploads/sample.txt', file)).rejects.toMatchObject({ status: 409 });
    expect(fetchMock.mock.calls[2]?.[0]).toBe('/api/v1/studio/grants');
    expect(new Headers(fetchMock.mock.calls[3]?.[1]?.headers).get('Authorization')).toBe('Bearer ws-put-2');

    const blob = await apiDownloadWorkspaceFile('th', 'uploads/sample.txt');
    expect(blob.size).toBe(3);
    expect(fetchMock.mock.calls[5]?.[0]).toBe('https://ws.example.org/api/v1/threads/th/files/uploads/sample.txt');
    const dlHeaders = new Headers(fetchMock.mock.calls[5]?.[1]?.headers);
    expect(dlHeaders.get('Accept')).toBe('application/octet-stream');
    expect(dlHeaders.get('Authorization')).toBe('Bearer ws-read-dl');
  });

  it('mints single-use grants for folders, rename, batch delete, and single-path delete (omitting intent)', async () => {
    setStudioServiceOrigins({ aigisOrigin: 'https://ws.example.org' });
    let seq = 0;
    const fetchMock = vi.fn().mockImplementation(async (input) => {
      const url = String(input);
      if (url === '/api/v1/studio/grants') {
        seq += 1;
        return grantResponse(`ws-write-${seq}`, 'https://ws.example.org');
      }
      return new Response(JSON.stringify({ ok: true, path: 'docs' }), { status: 200 });
    });
    vi.stubGlobal('fetch', fetchMock);

    await apiCreateWorkspaceFolder('th', 'docs');
    await apiRenameWorkspaceEntry('th', 'docs/a.md', 'docs/b.md');
    await apiDeleteWorkspaceFile('th', 'docs/b.md');
    await apiDeleteWorkspaceEntries('th', ['docs/c.md']);

    const grantCalls = fetchMock.mock.calls
      .filter(([url]) => url === '/api/v1/studio/grants')
      .map(([, init]) => JSON.parse(String(init?.body)));

    expect(grantCalls).toEqual([
      {
        service: 'aigis',
        method: 'POST',
        path: '/api/v1/threads/th/folders',
        query: {},
        threadId: 'th',
        intent: { path: 'docs' },
      },
      {
        service: 'aigis',
        method: 'POST',
        path: '/api/v1/threads/th/files-rename',
        query: {},
        threadId: 'th',
        intent: { from: 'docs/a.md', to: 'docs/b.md' },
      },
      {
        service: 'aigis',
        method: 'DELETE',
        path: '/api/v1/threads/th/files/docs/b.md',
        query: {},
        threadId: 'th',
      },
      {
        service: 'aigis',
        method: 'DELETE',
        path: '/api/v1/threads/th/files',
        query: {},
        threadId: 'th',
        intent: { paths: ['docs/c.md'] },
      },
    ]);
    expect('intent' in grantCalls[2]).toBe(false);
  });

  it('stages immutable blobs directly to babylonOrigin (in-thread and pre-thread) and downloads blobs with Babylon read grant', async () => {
    setStudioServiceOrigins({ babylonOrigin: 'https://babylon.example.org' });
    const bytes = new TextEncoder().encode('hello');
    const sha256 = await sha256Hex(bytes);
    const size = bytes.byteLength;

    const fetchMock = vi.fn()
      // In-thread blob upload: grant + POST
      .mockResolvedValueOnce(grantResponse('babylon-up-1', 'https://babylon.example.org'))
      .mockResolvedValueOnce(new Response(JSON.stringify({ name: 'report.txt', media_type: 'text/plain', size_bytes: size, sha256 })))
      // Pre-thread blob upload: grant + POST
      .mockResolvedValueOnce(grantResponse('babylon-up-2', 'https://babylon.example.org'))
      .mockResolvedValueOnce(new Response(JSON.stringify({ name: 'intro.txt', media_type: 'text/plain', size_bytes: size, sha256 })))
      // Post creation on core
      .mockResolvedValueOnce(new Response('{}'))
      // Blob download: grant + GET
      .mockResolvedValueOnce(grantResponse('babylon-dl-1', 'https://babylon.example.org'))
      .mockResolvedValueOnce(new Response(bytes, { status: 200, headers: { 'Content-Type': 'text/plain' } }));
    vi.stubGlobal('fetch', fetchMock);

    const threadBlob = await apiUploadBlob(new File(['hello'], 'report.txt', { type: 'text/plain' }), 'th');
    expect(JSON.parse(String(fetchMock.mock.calls[0]?.[1]?.body))).toEqual({
      service: 'babylon',
      method: 'POST',
      path: '/api/v1/blobs',
      query: { name: 'report.txt', thread_id: 'th' },
      threadId: 'th',
      intent: { media_type: 'text/plain', size_bytes: size, sha256 },
    });
    expect(fetchMock.mock.calls[1]?.[0]).toBe('https://babylon.example.org/api/v1/blobs?name=report.txt&thread_id=th');
    expect((fetchMock.mock.calls[1]?.[1] as RequestInit).credentials).toBe('omit');
    expect(new Headers(fetchMock.mock.calls[1]?.[1]?.headers).get('Authorization')).toBe('Bearer babylon-up-1');
    expect(threadBlob).toMatchObject({
      name: 'report.txt',
      uri: `/api/v1/blobs/${sha256}`,
      sha256,
      sizeBytes: size,
    });

    const preThreadBlob = await apiUploadBlob(new File(['hello'], 'intro.txt', { type: 'text/plain' }));
    expect(JSON.parse(String(fetchMock.mock.calls[2]?.[1]?.body))).toEqual({
      service: 'babylon',
      method: 'POST',
      path: '/api/v1/blobs',
      query: { name: 'intro.txt' },
      threadId: null,
      intent: { media_type: 'text/plain', size_bytes: size, sha256 },
    });
    expect(fetchMock.mock.calls[3]?.[0]).toBe('https://babylon.example.org/api/v1/blobs?name=intro.txt');
    expect(preThreadBlob.uri).toBe(`/api/v1/blobs/${sha256}`);

    await apiCreatePost('th', { body: 'Here is the file', inReplyTo: null, attachments: [threadBlob] });
    const postPayload = JSON.parse(fetchMock.mock.calls[4]?.[1]?.body as string) as Record<string, unknown>;
    expect(postPayload).toMatchObject({
      attachments: [{ name: 'report.txt', sha256, media_type: 'text/plain', size_bytes: size }],
    });
    expect('attachRefs' in postPayload).toBe(false);

    const downloaded = await apiDownloadBlob(sha256, 'th');
    expect(downloaded.size).toBe(size);
    const dlGrantBody = JSON.parse(String(fetchMock.mock.calls[5]?.[1]?.body));
    expect(dlGrantBody).toEqual({
      service: 'babylon',
      method: 'GET',
      path: `/api/v1/blobs/${sha256}`,
      query: {},
      threadId: 'th',
    });
    expect('intent' in dlGrantBody).toBe(false);
    expect(fetchMock.mock.calls[6]?.[0]).toBe(`https://babylon.example.org/api/v1/blobs/${sha256}`);
    expect((fetchMock.mock.calls[6]?.[1] as RequestInit).credentials).toBe('omit');
    expect(new Headers(fetchMock.mock.calls[6]?.[1]?.headers).get('Authorization')).toBe('Bearer babylon-dl-1');
  });

  it('parses bootstrap origins, blocks workspace calls when aigisOrigin is null, and parses readiness payloads', async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(
        new Response(JSON.stringify({
          viewer: 'alice@laptop',
          aigisOrigin: null,
          babylonOrigin: 'https://babylon.example.org/',
          sites: [],
          identities: [],
          projects: [],
          threads: [],
        })),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({
          ready: true,
          status: 'degraded',
          database: 'ok',
          babylon: 'unavailable',
          aigis: 'disabled',
        }), { status: 200 }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({
          ready: false,
          status: 'degraded',
          database: 'unavailable',
          babylon: 'ok',
          aigis: 'ok',
        }), { status: 503 }),
      );
    vi.stubGlobal('fetch', fetchMock);

    const bootstrap = await fetchStudioBootstrap();
    expect(bootstrap.aigisOrigin).toBeNull();
    expect(bootstrap.babylonOrigin).toBe('https://babylon.example.org');
    expect(getStudioServiceOrigins()).toEqual({
      aigisOrigin: null,
      babylonOrigin: 'https://babylon.example.org',
    });

    // Aigis is explicitly disabled -> rejects with 503 aigis_unavailable without hitting fetch
    await expect(apiListWorkspaceFiles('th')).rejects.toSatisfy(
      (e: unknown) => isAigisUnavailableError(e) && (e as ApiError).status === 503,
    );
    expect(fetchMock).toHaveBeenCalledTimes(1);

    const degraded = await fetchSiteReadiness();
    expect(degraded).toEqual({
      ready: true,
      status: 'degraded',
      database: 'ok',
      babylon: 'unavailable',
      aigis: 'disabled',
    });

    const dbDown = await fetchSiteReadiness();
    expect(dbDown).toEqual({
      ready: false,
      status: 'degraded',
      database: 'unavailable',
      babylon: 'ok',
      aigis: 'ok',
    });

    expect(isBabylonUnavailableError(new ApiError(503, 'Babylon down', { code: 'babylon_unavailable' }))).toBe(true);
    expect(isStageExpiredError(new ApiError(409, 'Stage expired', { code: 'stage_expired' }))).toBe(true);
  });

  it('reports real-time upload progress via XMLHttpRequest for workspace and blob uploads', async () => {
    setStudioServiceOrigins({
      aigisOrigin: 'https://ws.example.org',
      babylonOrigin: 'https://babylon.example.org',
    });
    const payload = new TextEncoder().encode('abcdefghij');
    const sha256 = await sha256Hex(payload);

    interface RecordedXhr {
      method: string;
      url: string;
      headers: Record<string, string>;
      withCredentials: boolean;
    }
    const recorded: RecordedXhr[] = [];
    const responses: Array<{ status: number; body: string; etag?: string }> = [
      { status: 201, body: JSON.stringify({ path: 'uploads/big.bin', size_bytes: 10, etag: `"${sha256}"` }), etag: `"${sha256}"` },
      { status: 200, body: JSON.stringify({ name: 'report.bin', media_type: 'application/octet-stream', size_bytes: 10, sha256 }) },
      { status: 409, body: JSON.stringify({ error: 'already exists' }) },
    ];

    class MockXhr extends EventTarget {
      upload = new EventTarget();
      withCredentials = true;
      status = 0;
      responseText = '';
      private reqMethod = '';
      private reqUrl = '';
      private reqHeaders: Record<string, string> = {};
      private resEtag: string | null = null;

      open(method: string, url: string) {
        this.reqMethod = method;
        this.reqUrl = url;
      }

      setRequestHeader(name: string, value: string) {
        this.reqHeaders[name] = value;
      }

      getResponseHeader(name: string) {
        return name.toLowerCase() === 'etag' ? this.resEtag : null;
      }

      send() {
        recorded.push({
          method: this.reqMethod,
          url: this.reqUrl,
          headers: { ...this.reqHeaders },
          withCredentials: this.withCredentials,
        });
        const next = responses.shift()!;
        const progressEvt = new Event('progress') as ProgressEvent;
        Object.defineProperties(progressEvt, {
          lengthComputable: { value: true },
          loaded: { value: 5 },
          total: { value: 10 },
        });
        this.upload.dispatchEvent(progressEvt);
        this.status = next.status;
        this.responseText = next.body;
        this.resEtag = next.etag ?? null;
        this.dispatchEvent(new Event('load'));
      }

      abort() {
        this.dispatchEvent(new Event('abort'));
      }
    }

    const fetchMock = vi.fn()
      .mockResolvedValueOnce(grantResponse('ws-xhr-1', 'https://ws.example.org'))
      .mockResolvedValueOnce(grantResponse('babylon-xhr-1', 'https://babylon.example.org'))
      .mockResolvedValueOnce(grantResponse('ws-xhr-2', 'https://ws.example.org'));
    vi.stubGlobal('fetch', fetchMock);
    vi.stubGlobal('XMLHttpRequest', MockXhr);

    const wsEvents: Array<{ phase: string; percent: number; loaded: number; total: number }> = [];
    const wsResult = await apiUploadWorkspaceFile(
      'th',
      'uploads/big.bin',
      new File([payload], 'big.bin', { type: 'application/octet-stream' }),
      { onProgress: (p) => wsEvents.push(p) },
    );
    expect(wsResult).toEqual({ path: 'uploads/big.bin', sizeBytes: 10, etag: `"${sha256}"` });
    expect(wsEvents).toEqual([
      { phase: 'hashing', loaded: 0, total: 10, percent: 0 },
      { phase: 'uploading', loaded: 0, total: 10, percent: 0 },
      { phase: 'uploading', loaded: 5, total: 10, percent: 50 },
      { phase: 'uploading', loaded: 10, total: 10, percent: 100 },
    ]);
    expect(recorded[0]).toMatchObject({
      method: 'PUT',
      url: 'https://ws.example.org/api/v1/threads/th/files/uploads/big.bin',
      withCredentials: false,
      headers: {
        'Content-Type': 'application/octet-stream',
        'If-None-Match': '*',
        Authorization: 'Bearer ws-xhr-1',
      },
    });

    const blobEvents: Array<{ phase: string; percent: number; loaded: number; total: number }> = [];
    const blobResult = await apiUploadBlob(
      new File([payload], 'report.bin', { type: 'application/octet-stream' }),
      'th',
      { onProgress: (p) => blobEvents.push(p) },
    );
    expect(blobResult.sha256).toBe(sha256);
    expect(blobEvents.map((e) => `${e.phase}:${e.percent}`)).toEqual([
      'hashing:0',
      'uploading:0',
      'uploading:50',
      'uploading:100',
    ]);
    expect(recorded[1]).toMatchObject({
      method: 'POST',
      url: 'https://babylon.example.org/api/v1/blobs?name=report.bin&thread_id=th',
      withCredentials: false,
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: 'Bearer babylon-xhr-1',
      },
    });

    await expect(
      apiUploadWorkspaceFile(
        'th',
        'uploads/big.bin',
        new File([payload], 'big.bin', { type: 'application/octet-stream' }),
        { onProgress: () => {} },
      ),
    ).rejects.toMatchObject({ status: 409, message: 'already exists' });
  });
});
