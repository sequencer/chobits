import type { ThreadInvitation } from '../../types/models';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { isRemoteThread } from '../../lib/studioRouter';
import { canViewProjectHelper, sameIdentity } from '../studioPermissions';
import { makeEventItem, mergeThreadPreservingLiveRuns, nowTime, shortHex, upsertById } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'navigate' | 'mapThread' | 'syncThread' | 'withCanAdmin' | 'setThreads' | 'setInvitations'
> & ReadState<
  | 'activeThreadId' | 'getProject' | 'getThreadAccess' | 'invitations' | 'isSiteAdmin' | 'threadsById'
  | 'viewer'
>;

export function createParticipantActions({
  read, connected, navigate, mapThread, syncThread, withCanAdmin, setThreads, setInvitations,
}: Dependencies) {
  return {
    async setViewerThreadSubscribed(threadId, subscribed) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread || !cur.getThreadAccess(thread).canRead) return {};
      return runCatch(async () => {
        if (connected) await api.apiUpsertThreadParticipant(threadId, cur.viewer, { subscribed });
        mapThread(threadId, (t) => ({
          ...t, viewerSubscribed: subscribed,
          participants: t.participants.map((p) => sameIdentity(p.address, cur.viewer) ? { ...p, subscribed } : p),
        }));
        return {};
      });
    },
    async updateParticipant(threadId, address, change) {
      if (!withCanAdmin(threadId)) return { error: 'Admin role required' };
      return runCatch(async () => {
        if (connected) await api.apiUpsertThreadParticipant(threadId, address, change);
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.map((p) => sameIdentity(p.address, address) ? { ...p, ...change } : p),
        }));
        return {};
      });
    },
    async leaveThread(threadId) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread) return { error: 'Thread not found' };
      if (sameIdentity(thread.starter, cur.viewer)) return { error: 'Creator cannot leave without transferring ownership' };
      if (connected) {
        const res = await runCatch(async () => {
          await api.apiRemoveThreadParticipant(threadId, cur.viewer);
          return {};
        });
        if ('error' in res && res.error) return res;
      }
      const project = cur.getProject(thread.projectId);
      if (!isRemoteThread(thread) && (cur.isSiteAdmin || (project && canViewProjectHelper(project, cur.viewer, false)))) {
        mapThread(threadId, (t) => ({
          ...t, participants: t.participants.filter((p) => !sameIdentity(p.address, cur.viewer)),
        }));
      } else {
        setThreads((prev) => prev.filter((t) => t.id !== threadId));
      }
      if (read().activeThreadId === threadId) {
        navigate({ type: 'navigate', view: 'dashboard' });
      }
      return {};
    },
    async inviteParticipant(threadId, input) {
      const thread = withCanAdmin(threadId);
      if (!thread) return { error: 'Admin role required to invite participants' };
      if (!input.confirmFullHistoryDisclosure) {
        return { error: 'Explicit full-history and attachments disclosure confirmation is required' };
      }
      const cur = read();
      if (connected) {
        return runCatch(async () => {
          const res = await api.apiCreateThreadInvitation(threadId, input);
          if (res.invitation?.id) setInvitations((prev) => upsertById(prev, res.invitation, true));
          if (res.thread?.id) syncThread(threadId, res.thread);
          return { invitation: res.invitation };
        });
      }
      const createdAt = nowTime();
      const invitation: ThreadInvitation = {
        id: `inv-${shortHex(8)}`,
        homeSite: thread.hostSite,
        threadId: thread.id,
        threadTitle: thread.title,
        inviterAddress: cur.viewer,
        inviteeAddress: input.inviteeAddress,
        role: input.role,
        status: 'pending',
        createdAt,
        updatedAt: createdAt,
      };
      const event = makeEventItem(cur.viewer, `Invited ${formatMentionHandle(input.inviteeAddress)} (${input.role})`);
      setInvitations((prev) => [invitation, ...prev]);
      mapThread(threadId, (t) => ({
        ...t,
        items: [...t.items, event],
      }));
      return { invitation };
    },
    async decideInvitation(threadId, invitationId, decision) {
      const cur = read();
      if (connected) {
        return runCatch(async () => {
          const res = await api.apiDecideThreadInvitation(threadId, invitationId, decision);
          if (res.invitation?.id) setInvitations((prev) => upsertById(prev, res.invitation));
          if (res.thread?.id) {
            setThreads((prev) =>
              prev.some((t) => t.id === res.thread!.id)
                ? prev.map((t) => (t.id === res.thread!.id ? mergeThreadPreservingLiveRuns(t, res.thread!) : t))
                : [res.thread!, ...prev],
            );
          }
          return { invitation: res.invitation };
        });
      }
      const invitation = cur.invitations.find((inv) => inv.id === invitationId);
      if (!invitation) return {};
      const updated: ThreadInvitation = {
        ...invitation, status: decision === 'accept' ? 'accepted' : 'declined', updatedAt: nowTime(),
      };
      setInvitations((prev) => prev.map((inv) => inv.id === invitationId ? updated : inv));
      if (decision === 'accept') {
        const membershipId = `mem-${shortHex(8)}`;
        mapThread(threadId, (t) => ({
          ...t,
          syncStatus: t.syncStatus ?? 'synced',
          participants: t.participants.some((p) => sameIdentity(p.address, cur.viewer))
            ? t.participants
            : [...t.participants, { address: cur.viewer, subscribed: true, role: updated.role, membershipId }],
        }));
      }
      return { invitation: updated };
    },
    async withdrawInvitation(threadId, invitationId) {
      if (!withCanAdmin(threadId)) return { error: 'Admin role required' };
      if (connected) {
        const res = await runCatch(async () => {
          await api.apiWithdrawThreadInvitation(threadId, invitationId);
          return {};
        });
        if ('error' in res && res.error) return res;
      }
      const updatedAt = nowTime();
      setInvitations((prev) =>
        prev.map((inv) => (inv.id === invitationId ? { ...inv, status: 'withdrawn', updatedAt } : inv)),
      );
      return {};
    },
    async removeParticipant(threadId, address) {
      const thread = withCanAdmin(threadId);
      if (!thread || sameIdentity(address, read().viewer) || sameIdentity(address, thread.starter)) {
        return { error: 'Cannot remove this participant' };
      }
      return runCatch(async () => {
        if (connected) await api.apiRemoveThreadParticipant(threadId, address);
        mapThread(threadId, (t) => ({
          ...t, participants: t.participants.filter((p) => !sameIdentity(p.address, address)),
        }));
        return {};
      });
    },
  } satisfies Partial<StudioApi>;
}
