import type { DecideSpawnRequestInput } from '../../types/models';
import type { ExecutionGateDecisionResult, StudioApi } from '../studioContext';
import { sameIdentity } from '../studioPermissions';
import { errMessage, isRelatedHoldWarningDetails, upsertById } from '../studioHelpers';
import * as api from '../httpClient';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'handleMutationFailure' | 'refreshBootstrapFromBackend' | 'syncThread'
  | 'setApprovalHistory' | 'setIdentities' | 'setExecutionHolds' | 'setSpawnRequests'
  | 'setExecutionGatePolicy'
> & ReadState<
  | 'executionHolds' | 'getThreadAccess' | 'isSiteAdmin' | 'spawnRequests' | 'threadsById' | 'viewer'
>;

type Actions = Pick<StudioApi,
  | 'canDecideExecutionHold' | 'decideExecutionHold' | 'canDecideSpawnRequest' | 'decideSpawnRequest'
  | 'updateExecutionGatePolicy'
>;

export function createApprovalActions({
  read, connected, handleMutationFailure, refreshBootstrapFromBackend, syncThread, setApprovalHistory,
  setIdentities, setExecutionHolds, setSpawnRequests, setExecutionGatePolicy,
}: Dependencies): Actions {
  const actions: Actions = {
    canDecideExecutionHold(hold, viewerAddr) {
      const cur = read();
      const target = viewerAddr ?? cur.viewer;
      if (hold.status !== 'pending') return false;
      if (cur.isSiteAdmin && sameIdentity(target, cur.viewer)) return true;
      if (hold.approvers?.length) return hold.approvers.some((a) => sameIdentity(a, target));
      const thread = hold.threadId ? cur.threadsById.get(hold.threadId) : undefined;
      return Boolean(thread && cur.getThreadAccess(thread, target).canAdmin);
    },
    async decideExecutionHold(holdId, action, grantPolicy, options): Promise<ExecutionGateDecisionResult> {
      const cur = read();
      const hold = cur.executionHolds.find((h) => h.id === holdId);
      if (!hold || !actions.canDecideExecutionHold(hold, cur.viewer)) return { ok: false, error: 'Unauthorized or hold not found' };
      if (!hold.threadId || !cur.threadsById.has(hold.threadId)) return { ok: false, error: 'Thread not found' };
      try {
        const res = await api.apiDecideExecutionHold(holdId, {
          action,
          revision: hold.revision,
          authorized_input_hash: hold.authorizedInputHash,
          grant_policy: grantPolicy ?? null,
          confirm_related_approval: options?.confirmRelatedApproval ?? false,
          confirmed_related_holds: options?.confirmedRelatedHolds ?? [],
          confirm_rejected_related: options?.confirmRejectedRelated ?? false,
        });
        if (res?.hold?.id) setExecutionHolds((p) => p.map((h) => (h.id === holdId ? res.hold! : h)));
        if (res?.thread?.id) syncThread(res.thread.id, res.thread);
        void refreshBootstrapFromBackend();
        return { ok: true };
      } catch (err) {
        if (err instanceof api.ApiError && err.status === 409 && isRelatedHoldWarningDetails(err.details)) return { ok: false, conflict: err.details };
        return { ok: false, error: errMessage(err, 'Hold decision failed') };
      }
    },
    canDecideSpawnRequest(req, viewerAddr) {
      const cur = read(), target = viewerAddr ?? cur.viewer, thread = req.threadId ? cur.threadsById.get(req.threadId) : undefined;
      return Boolean(thread && cur.getThreadAccess(thread, target).canAdmin);
    },
    async decideSpawnRequest(requestId, input: DecideSpawnRequestInput) {
      const cur = read();
      const req = cur.spawnRequests.find((r) => r.id === requestId);
      if (!req || !actions.canDecideSpawnRequest(req, cur.viewer)) {
        return { ok: false, error: 'Admin role required to approve or reject spawn requests' };
      }
      try {
        const res = await api.apiDecideSpawnRequest(requestId, input);
        if (res?.spawnRequest?.id) setSpawnRequests((prev) => upsertById(prev, res.spawnRequest));
        if (res?.approvalRecord?.id) setApprovalHistory((prev) => upsertById(prev, res.approvalRecord!, true));
        if (res?.agent?.address) {
          const spawned = res.agent;
          setIdentities((prev) =>
            prev.some((id) => sameIdentity(id.address, spawned.address))
              ? prev.map((id) => (sameIdentity(id.address, spawned.address) ? spawned : id))
              : [...prev, spawned],
          );
        }
        if (res?.thread?.id) syncThread(res.thread.id, res.thread);
        if (connected) void refreshBootstrapFromBackend();
        return { ok: true, spawnRequest: res?.spawnRequest, agent: res?.agent, thread: res?.thread };
      } catch (err) {
        return { ok: false, error: errMessage(err, 'Spawn request decision failed') };
      }
    },
    updateExecutionGatePolicy(patch) {
      setExecutionGatePolicy((prev) => ({ ...prev, ...patch }));
      if (connected) {
        void api.apiUpdateGatePolicy(patch)
          .then((srv) => setExecutionGatePolicy(srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
  };
  return actions;
}
