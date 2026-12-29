import { matchesThreadIdentity } from '../../types/models';
import type { ExecutionGateDecisionResult, StudioApi } from '../studioContext';
import { sameIdentity } from '../studioPermissions';
import { errMessage, isRelatedHoldWarningDetails } from '../studioHelpers';
import * as api from '../httpClient';
import type { ReadState, ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'formatActionError' | 'refreshBootstrapFromBackend' | 'syncThread'
  | 'setExecutionHolds' | 'setExecutionGatePolicy'
> & ReadState<
  | 'executionHolds' | 'getThreadAccess' | 'isSiteAdmin' | 'threads' | 'viewer'
>;

type Actions = Pick<StudioApi,
  | 'canDecideExecutionHold' | 'decideExecutionHold' | 'updateExecutionGatePolicy'
>;

export function createApprovalActions({
  read, connected, formatActionError, refreshBootstrapFromBackend, syncThread,
  setExecutionHolds, setExecutionGatePolicy,
}: Dependencies): Actions {
  const actions: Actions = {
    canDecideExecutionHold(hold, viewerAddr) {
      const cur = read();
      const target = viewerAddr ?? cur.viewer;
      if (hold.status !== 'pending') return false;
      if (cur.isSiteAdmin && sameIdentity(target, cur.viewer)) return true;
      if (hold.resourceKind === 'spawn') {
        const thread = cur.threads.find((t) => matchesThreadIdentity(t, hold));
        if (thread && cur.getThreadAccess(thread, target).canAdmin) return true;
      }
      if (hold.approvers?.length) return hold.approvers.some((a) => sameIdentity(a, target));
      const thread = cur.threads.find((t) => matchesThreadIdentity(t, hold));
      return Boolean(thread && cur.getThreadAccess(thread, target).canAdmin);
    },
    async decideExecutionHold(holdId, action, grantPolicy, options): Promise<ExecutionGateDecisionResult> {
      const cur = read();
      const hold = cur.executionHolds.find((h) => h.id === holdId);
      if (!hold || !actions.canDecideExecutionHold(hold, cur.viewer)) return { ok: false, error: 'Unauthorized or hold not found' };
      if (!hold.accountBorrow && !cur.threads.some((t) => matchesThreadIdentity(t, hold))) return { ok: false, error: 'Thread not found' };
      try {
        const res = await api.apiDecideExecutionHold(holdId, {
          action,
          wake_id: hold.wakeId,
          permission_ceiling: options?.permissionCeiling ?? hold.permissionCeiling,
          authorized_input_hash: hold.authorizedInputHash,
          ...(options?.model ? { model: options.model } : {}),
          ...(options?.reasoningEffort !== undefined ? { reasoning_effort: options.reasoningEffort } : {}),
          ...(options?.name ? { name: options.name } : {}),
          ...(options?.reason ? { reason: options.reason } : {}),
          grant_policy: grantPolicy ?? null,
          confirm_related_holds: Boolean(options?.confirmedRelatedHolds?.length),
          confirmed_related_holds: options?.confirmedRelatedHolds ?? [],
        });
        if (res?.hold?.id) setExecutionHolds((p) => p.map((h) => (h.id === holdId ? res.hold! : h)));
        if (res?.thread?.id) syncThread(res.thread.id, res.thread);
        void refreshBootstrapFromBackend();
        return { ok: true };
      } catch (err) {
        if (err instanceof api.ApiError && err.status === 409 && isRelatedHoldWarningDetails(err.details) && err.details.target_hold_id === holdId) return { ok: false, conflict: err.details };
        return { ok: false, error: errMessage(err, 'Hold decision failed') };
      }
    },
    async updateExecutionGatePolicy(patch) {
      if (!connected) {
        setExecutionGatePolicy((prev) => ({ ...prev, ...patch }));
        return {};
      }
      try {
        const srv = await api.apiUpdateGatePolicy(patch);
        setExecutionGatePolicy(srv);
        return {};
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
  };
  return actions;
}
