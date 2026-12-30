import '../lib/carbonSetup';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { normalizeExecutionHold } from '../api/wireAdapters';
import { StudioProvider } from '../api/studioStore';
import { StudioFeatureFlags } from '../components/StudioFeatureFlags';
import { I18nProvider } from '../i18n';
import { ActivityDashboard } from '../features/dashboard/ActivityDashboard';
import { ThreadHeader } from '../features/thread/ThreadHeader';
import { ThreadInfoSidebar } from '../features/right-panel/ThreadInfoSidebar';
import { ThreadTimeline } from '../features/thread/ThreadTimeline';
import { ExecutionGateHoldCard } from '../features/thread/ExecutionGateHoldCard';
import { parseChobitsThreadUri, resolveThreadFromRef } from '../lib/studioRouter';
import {
  buildThreadStreamData,
  isValidFuseReplyChain,
  resolveLatestAgreementSeq,
} from '../lib/threadStream';
import type { ExecutionGateHold, Thread, ThreadPostItem, WorkerResource } from '../types/models';
import {
  INITIAL_EXECUTION_HOLDS,
  INITIAL_IDENTITIES,
  INITIAL_INVITATIONS,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_SPAWN_HOLDS,
  INITIAL_THREADS,
  INITIAL_WORKER_RESOURCES,
  REMOTE_JOINED_THREAD_SEED,
} from './fixtures';

const V3_BOOTSTRAP = {
  viewer: 'alice@laptop',
  peeringEnabled: true,
  isSiteAdmin: false,
  sites: INITIAL_SITES,
  identities: INITIAL_IDENTITIES,
  workerResources: INITIAL_WORKER_RESOURCES,
  projects: INITIAL_PROJECTS,
  threads: [...INITIAL_THREADS, REMOTE_JOINED_THREAD_SEED],
  executionHolds: [...INITIAL_EXECUTION_HOLDS, ...INITIAL_SPAWN_HOLDS],
  invitations: INITIAL_INVITATIONS,
};

const wrap = (node: React.ReactNode, bootstrap: typeof V3_BOOTSTRAP = V3_BOOTSTRAP) =>
  renderToStaticMarkup(
    <StudioFeatureFlags>
      <I18nProvider>
        <StudioProvider initialBootstrap={bootstrap}>{node}</StudioProvider>
      </I18nProvider>
    </StudioFeatureFlags>,
  );

describe('Chobits v3 Studio features', () => {
  it('shows the actual resource and explains why a standing grant is unavailable', () => {
    const hold = normalizeExecutionHold({
      ...INITIAL_EXECUTION_HOLDS[0],
      status: 'pending',
      resourceKind: 'worker',
      resourceAddress: 'worker@laptop',
      grantUnavailableReason: 'Sharing disabled',
    });
    const html = wrap(<ExecutionGateHoldCard hold={hold} canDecide variant="thread" />);
    expect(html).toContain('worker@laptop');
    expect(html).toContain('只能批准本次（Sharing disabled）');
  });

  it('displays the recorded policy and expiration on a released card', () => {
    const hold: ExecutionGateHold = { ...INITIAL_EXECUTION_HOLDS[0]!, status: 'released' };
    const bootstrap = {
      ...V3_BOOTSTRAP,
      approvalHistory: [{ holdId: hold.id, decision: 'approved', policyApplied: '1w', expiresAt: '2027-02-01T01:00:00Z' }],
    };
    const html = wrap(<ExecutionGateHoldCard hold={hold} canDecide variant="thread" />, bootstrap);
    expect(html).toContain('1 周内免审批');
    expect(html).toContain('有效期至');
  });

  it('renders ExecutionGateHoldCard with data-execution-hold-id and expired status', () => {
    const expiredHold: ExecutionGateHold = {
      ...INITIAL_EXECUTION_HOLDS[0]!,
      id: 'hold-expired-1',
      status: 'expired',
      expiresAt: '2026-12-25T08:00:00Z',
    };
    const html = wrap(<ExecutionGateHoldCard hold={expiredHold} canDecide variant="thread" />);
    expect(html).toContain('data-execution-hold-id="hold-expired-1"');
    expect(html).toContain('status-expired');
    expect(html).toContain('已过期');
  });

  it('renders joined remote thread home site badge, stale banner, pending submissions, and hides home-only project controls', () => {
    const headerHtml = wrap(<ThreadHeader thread={REMOTE_JOINED_THREAD_SEED} />);
    expect(headerHtml).toContain('主站：idc');
    expect(headerHtml).toContain('r12');
    expect(headerHtml).toContain('当前视图来自缓存且可能已过期');

    const infoHtml = wrap(<ThreadInfoSidebar thread={REMOTE_JOINED_THREAD_SEED} />);
    expect(infoHtml).toContain('远端加入的话题不包含主站项目或 Wiki 控制权');
    expect(headerHtml).not.toContain('移至项目');

    const timelineHtml = wrap(<ThreadTimeline thread={REMOTE_JOINED_THREAD_SEED} />);
    expect(timelineHtml).toContain('data-testid="pending-remote-submissions"');
    expect(timelineHtml).toContain('data-testid="fused-section-3"');
    expect(timelineHtml).toContain('展开 2 条已折叠原文（#1–#2）');

    const activeSnapshotThread: Thread = {
      ...REMOTE_JOINED_THREAD_SEED,
      items: [REMOTE_JOINED_THREAD_SEED.items[0]!]
        .map((it) => (it.type === 'post' ? { ...it, fusedIntoSeq: undefined } : it)),
    };
    const snapHtml = wrap(<ThreadTimeline thread={activeSnapshotThread} />);
    expect(snapHtml).toContain('bench-snapshot.tar.zst');
    expect(snapHtml).toContain('tar.zst');
    expect(snapHtml).toContain('42 个文件');
    expect(snapHtml).toContain('82de141');
    expect(snapHtml).toContain('/api/v1/blobs/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef');
  });

  it('renders pending remote invitations on ActivityDashboard with disclosure note', () => {
    const dashHtml = wrap(<ActivityDashboard />);
    expect(dashHtml).toContain('data-invitation-id="inv-remote-91"');
    expect(dashHtml).toContain('跨站点 SPIFFE 信任根轮换联合演练');
    expect(dashHtml).toContain('接受后你的站点将同步该话题的完整历史');
  });

  it('validates Fuse single reply chain excluding siblings and resolves nested folds transitively', () => {
    const posts: ThreadPostItem[] = [
      { type: 'post', id: 'p1', seq: 1, author: 'alice@laptop', createdAt: 't1', inReplyTo: null, body: 'root', mentions: [], attachments: [], triggeredRuns: [], fusedIntoSeq: 4 },
      { type: 'post', id: 'p2', seq: 2, author: 'bob@laptop', createdAt: 't2', inReplyTo: 1, body: 'child', mentions: [], attachments: [], triggeredRuns: [], fusedIntoSeq: 4 },
      { type: 'post', id: 'p3', seq: 3, author: 'carol@idc', createdAt: 't3', inReplyTo: 1, body: 'sibling', mentions: [], attachments: [], triggeredRuns: [] },
      { type: 'post', id: 'p4', seq: 4, author: 'alice@laptop', createdAt: 't4', inReplyTo: null, body: 'agg1', mentions: [], attachments: [], triggeredRuns: [], fusedSourceSeqs: [1, 2], fusedIntoSeq: 5 },
      { type: 'post', id: 'p5', seq: 5, author: 'alice@laptop', createdAt: 't5', inReplyTo: null, body: 'agg2', mentions: [], attachments: [], triggeredRuns: [], fusedSourceSeqs: [4] },
      { type: 'post', id: 'p6', seq: 6, author: 'bob@laptop', createdAt: 't6', inReplyTo: 3, body: 'reply to sibling', mentions: [], attachments: [], triggeredRuns: [] },
      { type: 'post', id: 'p7', seq: 7, author: 'bob@laptop', createdAt: 't7', inReplyTo: 2, body: 'reply to folded p2', mentions: [], attachments: [], triggeredRuns: [] },
    ];
    const th: Thread = {
      id: 'th-fuse', iid: 77, projectId: null, hostSite: 'laptop', title: 'Fuse test', status: 'open',
      starter: 'alice@laptop', createdAt: 't1', updatedAt: 't7', summaryAgent: null, summary: '', summaryUpdatedAt: null,
      participants: [], items: posts,
    };
    const stream = buildThreadStreamData(th);
    // Nested fold resolves transitively: 1 -> 4 -> 5
    expect(resolveLatestAgreementSeq(1, stream.postsBySeq)).toBe(5);
    expect(resolveLatestAgreementSeq(2, stream.postsBySeq)).toBe(5);
    // Reply to folded post #2 preserves parent link and attaches under agreement #5
    const p7Entry = stream.entryBySeq.get(7)!;
    expect(p7Entry.foldedParentLinkSeq).toBe(2);
    expect(p7Entry.causalParentSeqs).toContain(5);
    // Valid chain: [3, 6]
    expect(isValidFuseReplyChain([3, 6], stream.postsBySeq).valid).toBe(true);
    // Invalid chain: sibling/disconnected [3, 5]
    expect(isValidFuseReplyChain([3, 5], stream.postsBySeq).valid).toBe(false);
    // Invalid: already folded [1, 2]
    expect(isValidFuseReplyChain([1, 2], stream.postsBySeq).valid).toBe(false);
    // Invalid: fewer than 2 posts
    expect(isValidFuseReplyChain([3], stream.postsBySeq).valid).toBe(false);
  });

  it('renders unified spawn ExecutionGateHoldCard with cross-site disclosure warning and offline/loading approval guard', () => {
    const offlineWorker: WorkerResource = {
      ...INITIAL_WORKER_RESOURCES[0]!,
      address: 'codex-offline@site-b',
      site: 'site-b',
      status: 'offline',
      modelsLoading: true,
    };
    const spawnHold: ExecutionGateHold = {
      ...INITIAL_SPAWN_HOLDS[0]!,
      id: 'hold-spawn-cross-1',
      homeSite: 'laptop',
      spawnConfig: {
        ...INITIAL_SPAWN_HOLDS[0]!.spawnConfig!,
        workerAddress: offlineWorker.address,
        targetSite: 'site-b',
      },
      status: 'pending',
    };
    const pendingHtml = wrap(
      <ExecutionGateHoldCard hold={spawnHold} canDecide variant="thread" />,
      { ...V3_BOOTSTRAP, workerResources: [offlineWorker] },
    );
    expect(pendingHtml).toContain('data-execution-hold-id="hold-spawn-cross-1"');
    expect(pendingHtml).toContain('spawn');
    expect(pendingHtml).toContain('跨站点披露：批准后将把此话题发送至 site-b');
    expect(pendingHtml).toContain('目标 Worker 当前离线');
    expect(pendingHtml).toContain('disabled=""');
  });

  it('parses chobits-thread:// URIs and never resolves remote threads by bare #iid', () => {
    const parsed = parseChobitsThreadUri('chobits-thread://idc/th-remote-90#post-3');
    expect(parsed).toEqual({ homeSite: 'idc', threadId: 'th-remote-90', postSeq: 3 });

    const allThreads = [...INITIAL_THREADS, REMOTE_JOINED_THREAD_SEED];
    // Strict (homeSite, threadId) match succeeds
    expect(resolveThreadFromRef(allThreads, 'chobits-thread://idc/th-remote-90')?.id).toBe('th-remote-90');
    // Wrong homeSite never resolves
    expect(resolveThreadFromRef(allThreads, 'chobits-thread://eu-gpu/th-remote-90')).toBeUndefined();
    // Bare numeric #iid (90) never resolves to a remote thread
    expect(resolveThreadFromRef(allThreads, '90')).toBeUndefined();
    // Bare numeric #iid (42) still resolves to home-hosted thread th-42
    expect(resolveThreadFromRef(allThreads, '42')?.id).toBe('th-42');
  });
});
