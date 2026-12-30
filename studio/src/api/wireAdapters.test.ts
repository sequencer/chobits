import { describe, expect, it } from 'vitest';
import {
  normalizeAttachmentFromWire,
  normalizeCreatePostResponse,
  normalizeCreateProjectResponse,
  normalizeCreateThreadResponse,
  normalizeListPostsResponse,
  normalizeStudioBootstrap,
  normalizeThread,
  normalizeUsage,
  normalizeWorkspaceFileFromWire,
  toWireAttachments,
} from './wireAdapters';
import { normalizeThreadParticipants } from './studioHelpers';

describe('Studio v3 wire adapters (Findings 12 & 13)', () => {
  it('normalizes empty and populated live Rust bootstrap responses', () => {
    const empty = normalizeStudioBootstrap({
      bootId: 'boot-1',
      eventSeq: 7,
      me: { address: 'alice@site-a~11111111-1111-4111-8111-111111111111', isAdmin: true },
      workers: [],
      projects: [],
      threads: [],
    });
    expect(empty.viewer).toBe('alice@site-a~11111111-1111-4111-8111-111111111111');
    expect(empty.isSiteAdmin).toBe(true);
    expect(empty.currentSeq).toBe(7);
    expect(empty.workerResources).toEqual([]);
    expect(empty.sites).toEqual([]);
    expect(empty.identities).toEqual([]);

    const populated = normalizeStudioBootstrap({
      bootId: 'boot-2',
      studioBanner: 'Lab East',
      eventSeq: 42,
      me: { address: 'bob@site-b~22222222-2222-4222-8222-222222222222', isAdmin: false },
      workers: [{ id: 'w-1', address: 'codex@site-b', name: 'codex', site: 'site-b', harness: 'codex', status: 'online', description: '', owners: [], sharable: true }],
      threads: [
        {
          id: 'th-local-1',
          localSiteId: 'site-b',
          homeSite: 'site-a',
          threadId: 'uuid-remote',
          iid: 1,
          projectId: null,
          title: 'Joined thread',
          status: 'open',
          creator: 'alice@site-a~11111111-1111-4111-8111-111111111111',
          syncState: 'synced',
          revision: 5,
          summaryAgent: null,
          summary: '',
          summaryUpdatedAt: null,
          createdAt: '2026-12-26T00:00:00Z',
          updatedAt: '2026-12-26T00:01:00Z',
        },
      ],
    });
    expect(populated.studioBanner).toBe('Lab East');
    expect(populated.workerResources).toHaveLength(1);
    const th = populated.threads[0]!;
    expect(th.hostSite).toBe('site-a');
    expect(th.syncStatus).toBe('synced');
    expect(th.participants).toEqual([]);
    expect(th.detailLoaded).toBe(false);
    expect(normalizeThreadParticipants(populated.threads)[0]!.participants).toEqual([]);
  });

  it('reads the post sequence and accepts only valid optional thread plans', () => {
    const plan = { stage: 'planned', priority: 'none', owner: null };
    expect(normalizeThread({ currentSeq: 8, plan })).toMatchObject({ currentSeq: 8, plan });
    expect(normalizeThread({ plan: { ...plan, stage: 'running' } }).plan).toBeUndefined();
    expect(normalizeThread({ plan: null }).plan).toBeUndefined();
  });

  it('normalizes bare project, thread detail, posts array, and snake_case attachments', () => {
    const proj = normalizeCreateProjectResponse({
      id: 'proj-1',
      name: 'Core',
      description: 'Core project',
      status: 'active',
      creator: 'alice@site-a~1',
      createdAt: '2026-12-26T00:00:00Z',
      members: [],
    });
    expect(proj.project.id).toBe('proj-1');

    const sha = 'a'.repeat(64);
    const th = normalizeCreateThreadResponse({
      id: 'th-1',
      homeSite: 'site-a',
      threadId: 'th-1',
      iid: 1,
      projectId: 'proj-1',
      title: 'Bug',
      status: 'open',
      creator: 'alice@site-a~1',
      syncState: 'home',
      participants: [{ address: 'alice@site-a~1', subscribed: true, role: 'admin', triggerPolicy: 'auto' }],
      posts: [
        {
          seq: 1,
          author: 'alice@site-a~1',
          in_reply_to: null,
          body: 'See patch',
          attachments: [{ name: 'fix.patch', media_type: 'text/x-diff', size_bytes: 120, sha256: sha }],
          created_at: '2026-12-26T00:00:00Z',
        },
      ],
      runs: [
        {
          runId: 'run-1',
          agent: 'coder@site-a~2',
          triggeredBySeq: 1,
          status: 'waiting',
          startedAt: '2026-12-26T00:00:01Z',
          duration: '',
          summary: '',
        },
      ],
      pendingSubmissions: [
        {
          operationId: 'op-1',
          author: 'alice@site-a~1',
          kind: 'post',
          body: JSON.stringify({ body: 'Queued reply', inReplyTo: 1 }),
          status: 'rejected',
          error: 'Role revoked',
          createdAt: '2026-12-26T00:00:02Z',
        },
      ],
    });
    expect(th.thread.detailLoaded).toBe(true);
    expect(th.thread.items).toHaveLength(2);
    const post = th.thread.items[0]!;
    expect(post.type).toBe('post');
    if (post.type === 'post') {
      expect(post.attachments[0]?.sha256).toBe(sha);
      expect(post.attachments[0]?.sizeBytes).toBe(120);
      expect(post.attachments[0]?.uri).toBe(`/api/v1/blobs/${sha}`);
      const wire = toWireAttachments(post.attachments);
      expect(wire).toEqual({
        attachments: [{
          name: 'fix.patch',
          media_type: 'text/x-diff',
          size_bytes: 120,
          sha256: sha,
        }],
      });
      expect('attachRefs' in wire).toBe(false);
    }
    const pending = th.thread.pendingSubmissions?.[0];
    expect(pending).toMatchObject({
      operationId: 'op-1',
      status: 'rejected',
      error: 'Role revoked',
      body: 'Queued reply',
      inReplyTo: 1,
    });

    const posts = normalizeListPostsResponse([{ seq: 1, author: 'a', body: 'hi', created_at: '2026-12-26T00:00:00Z' }]);
    expect(posts.posts).toHaveLength(1);
    expect(posts.posts[0]?.seq).toBe(1);

    const postRes = normalizeCreatePostResponse({ status: 'pending', operationId: 'op-99' });
    expect(postRes.status).toBe('pending');
    expect(postRes.pending).toBe(true);
    expect(postRes.operationId).toBe('op-99');

    const thNormalized = normalizeThread(th.thread);
    expect(thNormalized.id).toBe('th-1');

    const metaOnly = normalizeWorkspaceFileFromWire({
      path: 'assets/logo.png',
      size_bytes: 4096,
      is_binary: true,
      too_large: false,
      updated_at: '2026-12-28T00:00:00Z',
      etag: '"abc"',
    });
    expect(metaOnly).toEqual({
      path: 'assets/logo.png',
      content: '',
      updatedAt: '2026-12-28T00:00:00Z',
      etag: '"abc"',
      sizeBytes: 4096,
      isBinary: true,
      tooLarge: false,
      contentLoaded: false,
    });
  });

  it('classifies audio, video, and avif image attachments and upgrades legacy binary media kinds', () => {
    const sha = 'c'.repeat(64);
    expect(normalizeAttachmentFromWire({ name: 'voice.mp3', media_type: 'audio/mpeg', size_bytes: 100, sha256: sha }).kind).toBe('audio');
    expect(normalizeAttachmentFromWire({ name: 'sound.wav', media_type: 'application/octet-stream', size_bytes: 100, sha256: sha }).kind).toBe('audio');
    expect(normalizeAttachmentFromWire({ name: 'memo.m4a', media_type: 'audio/mp4', size_bytes: 100, sha256: sha }).kind).toBe('audio');
    expect(normalizeAttachmentFromWire({ name: 'clip.mp4', media_type: 'video/mp4', size_bytes: 100, sha256: sha }).kind).toBe('video');
    expect(normalizeAttachmentFromWire({ name: 'movie.ogg', media_type: 'video/ogg', size_bytes: 100, sha256: sha }).kind).toBe('video');
    expect(normalizeAttachmentFromWire({ name: 'photo.avif', media_type: 'application/octet-stream', size_bytes: 100, sha256: sha }).kind).toBe('image');
    expect(normalizeAttachmentFromWire({ name: 'legacy.mp4', kind: 'binary', media_type: 'video/mp4', size_bytes: 100, sha256: sha }).kind).toBe('video');
    expect(normalizeAttachmentFromWire({ name: 'legacy.mp3', kind: 'binary', media_type: 'audio/mpeg', size_bytes: 100, sha256: sha }).kind).toBe('audio');
  });

  it('normalizes structured worker toolUsage metrics on usage snapshots', () => {
    const usage = normalizeUsage({
      inputTokens: 1200,
      costMicrosUsd: 5_500,
      toolUsage: [
        { name: 'shell (rg)', calls: 2, callBytes: 40, resultBytes: 8000 },
        { name: 'ignored_empty', calls: 1, callBytes: 0, resultBytes: 0 },
        { name: 'read_file', calls: 1, callBytes: 12, resultBytes: 400 },
      ],
    });
    expect(usage).toEqual({
      inputTokens: 1200,
      costUsd: 0.0055,
      toolUsage: [
        { name: 'shell (rg)', calls: 2, callBytes: 40, resultBytes: 8000 },
        { name: 'read_file', calls: 1, callBytes: 12, resultBytes: 400 },
      ],
    });
  });
});
