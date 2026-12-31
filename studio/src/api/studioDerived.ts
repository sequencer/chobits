import { parseIdentityAddress, sameIdentity } from '../lib/identity';
import { useCallback, useMemo } from 'react';
import { threadAttention } from '../lib/threadActivity';
import { isRemoteThread } from '../lib/studioRouter';
import {
  matchesThreadIdentity, threadCanonicalId,
  type ExecutionGateHold, type Identity, type Project, type Thread, type ThreadAccessInfo, type ThreadInvitation, type ThreadPostItem, type WakePlan,
} from '../types/models';
import {
  EMPTY_HOLDS, EMPTY_INVITATIONS, getThreadWorkspaceSlugHelper, isThreadUserPinnedHelper,
} from './studioHelpers';
import {
  canDeleteProjectHelper, canManageProjectHelper, canMoveThreadToProjectHelper,
  canPinProjectThreadHelper, canTalkInProjectHelper, canViewProjectHelper,
  getProjectRoleHelper, getThreadAccessHelper,
} from './studioPermissions';
import { computeWakePlan } from './wakePlan';

// Mirror Address::matches_acl_pattern for the viewer's actionable count.
function matchesApprover(viewer: string, pattern: string) {
  const acl = pattern.trim().toLowerCase();
  if (acl === '*') return true;
  const match = /^([^@]+)@([^@~]+)(?:~([^@~]+))?$/.exec(acl);
  if (!match) return false;
  const { name, site, uuid } = parseIdentityAddress(viewer.toLowerCase());
  const [, user, host, id] = match;
  if (host!.endsWith('*') ? !site.startsWith(host!.slice(0, -1)) : host !== site) return false;
  if (id && id !== '*') return id === uuid;
  return Boolean(id) === Boolean(uuid) && (user === '*' || user === name);
}

export interface ViewerAttentionSummary {
  visiblePendingHolds: { hold: ExecutionGateHold; thread?: Thread }[];
  actionablePendingHolds: { hold: ExecutionGateHold; thread?: Thread }[];
  pendingInvitations: ThreadInvitation[];
  unhandledMentions: { thread: Thread; post: ThreadPostItem }[];
  subscribedUpdates: { thread: Thread; unreadCount: number }[];
  actionableApprovalsCount: number;
  unhandledMentionsCount: number;
  totalAttentionCount: number;
}

export interface UseStudioDerivedInput {
  identities: Identity[];
  projects: readonly Project[];
  threads: readonly Thread[];
  executionHolds: readonly ExecutionGateHold[];
  invitations: readonly ThreadInvitation[];
  viewer: string;
  isSiteAdmin: boolean;
  userPinnedByViewer: Record<string, string[]>;
  skippedWakeByThread: Record<string, Record<string, boolean>>;
}

export function useStudioDerived({
  identities,
  projects,
  threads,
  executionHolds,
  invitations,
  viewer,
  isSiteAdmin,
  userPinnedByViewer,
  skippedWakeByThread,
}: UseStudioDerivedInput) {
  const identityIndex = useMemo(() => {
    const exact = new Map<string, Identity>();
    const siteUuid = new Map<string, Identity>();
    const shortAtSite = new Map<string, Identity>();
    for (const id of identities) {
      exact.set(id.address, id);
      const p = parseIdentityAddress(id.address);
      if (p.uuid && p.site) {
        const k = `${p.site.toLowerCase()}::${p.uuid.toLowerCase()}`;
        if (!siteUuid.has(k)) siteUuid.set(k, id);
      }
      if (p.site) {
        const k = p.shortAtSite.toLowerCase();
        if (!shortAtSite.has(k)) shortAtSite.set(k, id);
      }
    }
    return { exact, siteUuid, shortAtSite };
  }, [identities]);

  const projectsById = useMemo(() => new Map(projects.map((p) => [p.id, p])), [projects]);
  const threadsById = useMemo(() => new Map(threads.map((t) => [t.id, t])), [threads]);

  const canonicalThreadKey = (homeSite: string | undefined, tid: string) =>
    homeSite ? `${homeSite.toLowerCase()}::${tid}` : tid;

  const pendingHoldsIndex = useMemo(() => {
    const byThread = new Map<string, ExecutionGateHold[]>();
    const pending: ExecutionGateHold[] = [];
    for (const h of executionHolds) {
      if (h.status !== 'pending') continue;
      pending.push(h);
      if (h.threadId) {
        const k = canonicalThreadKey(h.homeSite, h.threadId);
        const list = byThread.get(k);
        if (list) list.push(h);
        else byThread.set(k, [h]);
      }
    }
    return { byThread, pending };
  }, [executionHolds]);

  const pendingInvitationsIndex = useMemo(() => {
    const byThread = new Map<string, ThreadInvitation[]>();
    const incomingForViewer: ThreadInvitation[] = [];
    for (const inv of invitations) {
      if (inv.status !== 'pending') continue;
      const k = canonicalThreadKey(inv.homeSite, inv.threadId);
      const list = byThread.get(k);
      if (list) list.push(inv);
      else byThread.set(k, [inv]);
      if (sameIdentity(inv.inviteeAddress, viewer)) incomingForViewer.push(inv);
    }
    return { byThread, incomingForViewer };
  }, [invitations, viewer]);

  const getIdentity = useCallback(
    (address: string): Identity | undefined => {
      const exactRaw = identityIndex.exact.get(address);
      if (exactRaw) return exactRaw;
      const clean = address.charCodeAt(0) === 64 ? address.replace(/^@+/, '') : address;
      const exact = identityIndex.exact.get(clean);
      if (exact) return exact;
      const parsed = parseIdentityAddress(clean);
      if (parsed.uuid && parsed.site) {
        const byUid = identityIndex.siteUuid.get(`${parsed.site.toLowerCase()}::${parsed.uuid.toLowerCase()}`);
        if (byUid) return byUid;
      }
      return parsed.site ? identityIndex.shortAtSite.get(parsed.shortAtSite.toLowerCase()) : undefined;
    },
    [identityIndex],
  );

  const getProject = useCallback(
    (projectId: string | null): Project | null => (projectId ? (projectsById.get(projectId) ?? null) : null),
    [projectsById],
  );

  const isTargetSiteAdmin = useCallback(
    (targetAddr?: string) => isSiteAdmin && (targetAddr === undefined || sameIdentity(targetAddr, viewer)),
    [isSiteAdmin, viewer],
  );

  const getThreadAccess = useCallback(
    (thread: Thread, viewerAddr?: string): ThreadAccessInfo =>
      getThreadAccessHelper(
        thread,
        thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
        viewerAddr ?? viewer,
        isTargetSiteAdmin(viewerAddr),
      ),
    [isTargetSiteAdmin, projectsById, viewer],
  );

  const canViewProject = useCallback(
    (project: Project, viewerAddr?: string) => canViewProjectHelper(project, viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [isTargetSiteAdmin, viewer],
  );

  const canTalkInProject = useCallback(
    (project: Project, viewerAddr?: string) => canTalkInProjectHelper(project, viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [isTargetSiteAdmin, viewer],
  );

  const canManageProject = useCallback(
    (project: Project, viewerAddr?: string) => canManageProjectHelper(project, viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [isTargetSiteAdmin, viewer],
  );

  const getProjectRole = useCallback(
    (project: Project, viewerAddr?: string) => getProjectRoleHelper(project, viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [isTargetSiteAdmin, viewer],
  );

  const canDeleteProject = useCallback(
    (project: Project, viewerAddr?: string) => canDeleteProjectHelper(project, viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [isTargetSiteAdmin, viewer],
  );

  const canMoveThreadToProject = useCallback(
    (thread: Thread, targetProjectId: string | null, viewerAddr?: string) =>
      !isRemoteThread(thread) && canMoveThreadToProjectHelper(
        thread,
        getProject(thread.projectId),
        getProject(targetProjectId),
        targetProjectId,
        viewerAddr ?? viewer,
        isTargetSiteAdmin(viewerAddr),
      ),
    [getProject, isTargetSiteAdmin, viewer],
  );

  const canPinThread = useCallback(
    (thread: Thread, viewerAddr?: string) =>
      canPinProjectThreadHelper(thread, getProject(thread.projectId), viewerAddr ?? viewer, isTargetSiteAdmin(viewerAddr)),
    [getProject, isTargetSiteAdmin, viewer],
  );

  const isThreadUserPinned = useCallback(
    (threadId: string, viewerAddr?: string) =>
      isThreadUserPinnedHelper(userPinnedByViewer, viewerAddr ?? viewer, threadId),
    [userPinnedByViewer, viewer],
  );

  const getPendingExecutionHoldsForThread = useCallback(
    (threadId: string) => {
      const th = threadsById.get(threadId);
      const k = th ? canonicalThreadKey(th.hostSite, threadCanonicalId(th)) : threadId;
      return pendingHoldsIndex.byThread.get(k) ?? pendingHoldsIndex.byThread.get(threadId) ?? EMPTY_HOLDS;
    },
    [pendingHoldsIndex, threadsById],
  );

  const getPendingInvitationsForThread = useCallback(
    (threadId: string) => {
      const th = threadsById.get(threadId);
      const k = th ? canonicalThreadKey(th.hostSite, threadCanonicalId(th)) : threadId;
      return pendingInvitationsIndex.byThread.get(k) ?? pendingInvitationsIndex.byThread.get(threadId) ?? EMPTY_INVITATIONS;
    },
    [pendingInvitationsIndex, threadsById],
  );

  const getPendingInvitationsForViewer = useCallback(
    (viewerAddr?: string) =>
      viewerAddr === undefined || sameIdentity(viewerAddr, viewer)
        ? pendingInvitationsIndex.incomingForViewer
        : invitations.filter((inv) => inv.status === 'pending' && sameIdentity(inv.inviteeAddress, viewerAddr)),
    [invitations, pendingInvitationsIndex, viewer],
  );

  const computePendingHoldsFor = useCallback(
    (target: string) => {
      const targetIsAdmin = isTargetSiteAdmin(target);
      const out: { hold: ExecutionGateHold; thread?: Thread }[] = [];
      for (const hold of pendingHoldsIndex.pending) {
        if (hold.accountBorrow) {
          if (targetIsAdmin || hold.approvers?.some((a) => matchesApprover(target, a))) out.push({ hold });
          continue;
        }
        const thread = threads.find((t) => matchesThreadIdentity(t, hold));
        if (
          thread &&
          getThreadAccessHelper(
            thread,
            thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
            target,
            targetIsAdmin,
          ).canRead
        ) {
          out.push({ hold, thread });
        } else if (targetIsAdmin || hold.approvers?.some((a) => matchesApprover(target, a))) {
          // An agent approver may have no access to the originating thread.
          out.push({ hold });
        }
      }
      return out;
    },
    [isTargetSiteAdmin, pendingHoldsIndex, projectsById, threads],
  );

  const canDecideExecutionHold = useCallback(
    (hold: ExecutionGateHold, viewerAddr?: string) => {
      const target = viewerAddr ?? viewer;
      if (hold.status !== 'pending') return false;
      if (isTargetSiteAdmin(viewerAddr)) return true;
      if (hold.resourceKind === 'spawn') {
        const thread = threads.find((t) => matchesThreadIdentity(t, hold));
        if (
          thread &&
          getThreadAccessHelper(
            thread,
            thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
            target,
            false,
          ).canAdmin
        ) {
          return true;
        }
      }
      if (hold.approvers?.length) return hold.approvers.some((a) => matchesApprover(target, a));
      const thread = threads.find((t) => matchesThreadIdentity(t, hold));
      return Boolean(
        thread &&
        getThreadAccessHelper(
          thread,
          thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
          target,
          false,
        ).canAdmin,
      );
    },
    [isTargetSiteAdmin, projectsById, threads, viewer],
  );

  const viewerPendingHolds = useMemo(() => computePendingHoldsFor(viewer), [computePendingHoldsFor, viewer]);
  const getVisiblePendingExecutionHolds = useCallback(
    (viewerAddr?: string) => (viewerAddr === undefined || viewerAddr === viewer ? viewerPendingHolds : computePendingHoldsFor(viewerAddr)),
    [computePendingHoldsFor, viewer, viewerPendingHolds],
  );

  const visibleProjectsForViewer = useMemo(
    () => projects.filter((p) => canViewProjectHelper(p, viewer, isSiteAdmin)),
    [isSiteAdmin, projects, viewer],
  );
  const getVisibleProjects = useCallback(() => visibleProjectsForViewer, [visibleProjectsForViewer]);

  const visibleThreadsForViewer = useMemo(
    () =>
      threads.filter((t) =>
        getThreadAccessHelper(
          t,
          t.projectId ? (projectsById.get(t.projectId) ?? null) : null,
          viewer,
          isSiteAdmin,
        ).canRead,
      ),
    [isSiteAdmin, projectsById, threads, viewer],
  );
  const openThreads = useMemo(() => visibleThreadsForViewer.filter((thread) => thread.status === 'open'), [visibleThreadsForViewer]);
  const getVisibleThreads = useCallback(() => visibleThreadsForViewer, [visibleThreadsForViewer]);

  const getUnreadCountForThread = useCallback(
    (thread: Thread, viewerAddr?: string) => {
      const target = viewerAddr ?? viewer;
      if (
        !getThreadAccessHelper(
          thread,
          thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
          target,
          isTargetSiteAdmin(viewerAddr),
        ).canRead
      ) {
        return 0;
      }
      if (typeof thread.unreadCount === 'number' && sameIdentity(target, viewer)) {
        return thread.unreadCount;
      }
      return threadAttention(thread.items, target).unreadCount;
    },
    [isTargetSiteAdmin, projectsById, viewer],
  );

  const computeUnhandledMentionsFor = useCallback(
    (target: string) => {
      const targetIsAdmin = isTargetSiteAdmin(target);
      const results: { thread: Thread; post: ThreadPostItem }[] = [];
      for (const thread of threads) {
        if (
          !getThreadAccessHelper(
            thread,
            thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
            target,
            targetIsAdmin,
          ).canRead
        ) {
          continue;
        }
        if (sameIdentity(target, viewer) && thread.unhandledMentions?.length) {
          const loaded = new Set(thread.items.flatMap((item) => item.type === 'post' ? [item.seq] : []));
          for (const post of thread.unhandledMentions) {
            if (!loaded.has(post.seq)) results.push({ thread, post });
          }
        }
        for (const post of threadAttention(thread.items, target).mentions) {
          results.push({ thread, post });
        }
      }
      results.sort((a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'));
      return results;
    },
    [isTargetSiteAdmin, projectsById, threads, viewer],
  );

  const viewerUnhandledMentions = useMemo(
    () => computeUnhandledMentionsFor(viewer),
    [computeUnhandledMentionsFor, viewer],
  );
  const getUnhandledMentionsForViewer = useCallback(
    (viewerAddr?: string) =>
      viewerAddr === undefined || viewerAddr === viewer ? viewerUnhandledMentions : computeUnhandledMentionsFor(viewerAddr),
    [computeUnhandledMentionsFor, viewer, viewerUnhandledMentions],
  );

  const computeSubscribedUpdatesFor = useCallback(
    (target: string) => {
      const targetIsAdmin = isTargetSiteAdmin(target);
      const results: { thread: Thread; unreadCount: number }[] = [];
      for (const thread of threads) {
        if (
          !getThreadAccessHelper(
            thread,
            thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null,
            target,
            targetIsAdmin,
          ).canRead
        ) {
          continue;
        }
        const subscribed = sameIdentity(target, viewer) ? thread.viewerSubscribed : undefined;
        if (!(subscribed ?? thread.participants.some((p) => sameIdentity(p.address, target) && p.subscribed))) continue;
        const unreadCount = getUnreadCountForThread(thread, target);
        if (unreadCount > 0) results.push({ thread, unreadCount });
      }
      results.sort((a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'));
      return results;
    },
    [getUnreadCountForThread, isTargetSiteAdmin, projectsById, threads, viewer],
  );

  const viewerSubscribedUpdates = useMemo(
    () => computeSubscribedUpdatesFor(viewer),
    [computeSubscribedUpdatesFor, viewer],
  );
  const getSubscribedUpdatesForViewer = useCallback(
    (viewerAddr?: string) =>
      viewerAddr === undefined || viewerAddr === viewer ? viewerSubscribedUpdates : computeSubscribedUpdatesFor(viewerAddr),
    [computeSubscribedUpdatesFor, viewer, viewerSubscribedUpdates],
  );

  const buildViewerAttention = useCallback(
    (target: string): ViewerAttentionSummary => {
      const visiblePendingHolds = target === viewer ? viewerPendingHolds : computePendingHoldsFor(target);
      const actionablePendingHolds = visiblePendingHolds.filter(({ hold }) => canDecideExecutionHold(hold, target));
      const pendingInvitations = sameIdentity(target, viewer)
        ? pendingInvitationsIndex.incomingForViewer
        : invitations.filter((inv) => inv.status === 'pending' && sameIdentity(inv.inviteeAddress, target));
      const unhandledMentions = target === viewer ? viewerUnhandledMentions : computeUnhandledMentionsFor(target);
      const subscribedUpdates = target === viewer ? viewerSubscribedUpdates : computeSubscribedUpdatesFor(target);
      const actionableApprovalsCount = actionablePendingHolds.length + pendingInvitations.length;
      const unhandledMentionsCount = unhandledMentions.length;
      return {
        visiblePendingHolds,
        actionablePendingHolds,
        pendingInvitations,
        unhandledMentions,
        subscribedUpdates,
        actionableApprovalsCount,
        unhandledMentionsCount,
        totalAttentionCount: actionableApprovalsCount + unhandledMentionsCount,
      };
    },
    [
      canDecideExecutionHold,
      computePendingHoldsFor,
      computeSubscribedUpdatesFor,
      computeUnhandledMentionsFor,
      invitations,
      pendingInvitationsIndex.incomingForViewer,
      viewer,
      viewerPendingHolds,
      viewerSubscribedUpdates,
      viewerUnhandledMentions,
    ],
  );

  const viewerAttention = useMemo(() => buildViewerAttention(viewer), [buildViewerAttention, viewer]);
  const getViewerAttention = useCallback(
    (viewerAddr?: string) =>
      viewerAddr === undefined || viewerAddr === viewer ? viewerAttention : buildViewerAttention(viewerAddr),
    [buildViewerAttention, viewer, viewerAttention],
  );

  const getDashboardActionableCount = useCallback(
    (viewerAddr?: string) => getViewerAttention(viewerAddr).totalAttentionCount,
    [getViewerAttention],
  );

  const computeThreadWakePlan = useCallback(
    (thread: Thread, draftText: string): WakePlan =>
      computeWakePlan(thread, draftText, viewer, identities, skippedWakeByThread[thread.id]),
    [identities, skippedWakeByThread, viewer],
  );

  const getThreadWorkspaceSlug = useCallback((thread: Thread) => getThreadWorkspaceSlugHelper(thread), []);

  return {
    projectsById,
    threadsById,
    getIdentity,
    getProject,
    getThreadAccess,
    canViewProject,
    canTalkInProject,
    canManageProject,
    getProjectRole,
    canDeleteProject,
    canMoveThreadToProject,
    canPinThread,
    isThreadUserPinned,
    getPendingExecutionHoldsForThread,
    getVisiblePendingExecutionHolds,
    canDecideExecutionHold,
    getPendingInvitationsForThread,
    getPendingInvitationsForViewer,
    getVisibleProjects,
    getVisibleThreads,
    openThreads,
    getUnreadCountForThread,
    getUnhandledMentionsForViewer,
    getSubscribedUpdatesForViewer,
    getViewerAttention,
    getDashboardActionableCount,
    computeThreadWakePlan,
    getThreadWorkspaceSlug,
  };
}
