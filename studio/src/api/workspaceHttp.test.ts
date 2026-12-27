import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiCreatePost, apiGetWorkspaceFile, apiPutWorkspaceFile, apiUploadWorkspaceFile } from './httpClient';

const file = { path: 'src/a.txt', content: 'hello 世界\r\n', savedContent: 'hello 世界\r\n', updatedAt: '2026-12-28T00:00:00Z' };

afterEach(() => vi.unstubAllGlobals());

describe('workspace HTTP contracts', () => {
  it('captures ETag headers and sends conditional save and creation requests', async () => {
    const fetch = vi.fn().mockImplementation(() => Promise.resolve(new Response(JSON.stringify(file), { headers: { ETag: '"version"' } })));
    vi.stubGlobal('fetch', fetch);
    const read = await apiGetWorkspaceFile('th', file.path);
    expect(read.etag).toBe('"version"');
    const saved = await apiPutWorkspaceFile('th', file.path, 'updated', { ifMatch: read.etag });
    expect(saved.etag).toBe('"version"');
    expect(new Headers(fetch.mock.calls[1]?.[1]?.headers).get('If-Match')).toBe('"version"');
    await apiPutWorkspaceFile('th', 'new.txt', '', { createOnly: true });
    expect(new Headers(fetch.mock.calls[2]?.[1]?.headers).get('If-None-Match')).toBe('*');
  });

  it('stages the persisted UTF-8 bytes and sends the returned blob reference on the post', async () => {
    const sha256 = 'a'.repeat(64);
    const ref = `chobits-blob://sha256/${sha256}/a.txt`;
    const size = new TextEncoder().encode(file.content).length;
    const fetch = vi.fn()
      .mockResolvedValueOnce(new Response(JSON.stringify(file)))
      .mockResolvedValueOnce(new Response(JSON.stringify({ ref, name: 'a.txt', media_type: 'text/plain', size_bytes: size, sha256 })))
      .mockResolvedValueOnce(new Response('{}'));
    vi.stubGlobal('fetch', fetch);

    const attachment = await apiUploadWorkspaceFile('th', file.path);
    expect(fetch.mock.calls[0]?.[0]).toBe('/fed/v1/threads/th/files/src%2Fa.txt');
    expect(fetch.mock.calls[1]?.[0]).toBe('/fed/v1/blobs?name=a.txt&thread_id=th');
    const uploaded = fetch.mock.calls[1]?.[1]?.body as File;
    expect(await uploaded.text()).toBe(file.content);
    expect(uploaded.size).toBe(size);
    expect(attachment).toMatchObject({ uri: ref, path: file.path, sha256, sizeBytes: size });

    await apiCreatePost('th', { body: 'Here is the file', inReplyTo: null, attachments: [attachment] });
    expect(JSON.parse(fetch.mock.calls[2]?.[1]?.body)).toMatchObject({
      attachRefs: [ref],
      attachments: [{ name: 'a.txt', sha256, media_type: 'text/plain', size_bytes: size }],
    });
  });
});
