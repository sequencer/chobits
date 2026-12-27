import type { UpdateAgentInput } from '../../types/models';
import { replaceAgentMentionHandles } from '../../lib/identityPrettifier';
import { tStore } from '../../i18n/storeMessages';
import { sameIdentity } from '../studioPermissions';
import { errMessage, nowTime, validateAgentName } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'handleMutationFailure' | 'refreshBootstrapFromBackend' | 'updateDrafts'
  | 'setIdentities' | 'setThreads' | 'setSpawnRequests' | 'setIdentityPopoverState' | 'setSpawnAgentModalOpen'
  | 'setSpawnAgentOriginThreadId' | 'setLastAgentRename'
> & ReadState<'identities' | 'workerResources'>;

type Actions = Pick<StudioApi,
  | 'closeSpawnAgentModal' | 'spawnAgent' | 'spawnAndOpenAgentProfile' | 'openSpawnAgentModal'
  | 'updateAgent' | 'archiveAgent' | 'unarchiveAgent' | 'deleteAgent'
>;

export function createAgentActions({
  read, connected, loc, handleMutationFailure, refreshBootstrapFromBackend, updateDrafts, setIdentities,
  setThreads, setSpawnRequests, setIdentityPopoverState, setSpawnAgentModalOpen, setSpawnAgentOriginThreadId,
  setLastAgentRename,
}: Dependencies): Actions {
  const actions: Actions = {
    closeSpawnAgentModal() { setSpawnAgentModalOpen(false); setSpawnAgentOriginThreadId(null); },
    async spawnAgent(input) {
      const cur = read();
      const worker = cur.workerResources.find((w) => w.address === input.workerAddress);
      if (!worker) return { error: tStore(loc(), 'selectWorkerRequired') };
      const nameErr = validateAgentName(input.name?.trim() ?? '', worker.site, cur.identities, loc());
      if (nameErr) return { error: nameErr };
      return runCatch(async () => {
        const created = await api.apiSpawnStudioAgent(input);
        setIdentities((p) => (p.some((i) => i.address === created.address) ? p.map((i) => (i.address === created.address ? created : i)) : [...p, created]));
        void refreshBootstrapFromBackend();
        return { identity: created };
      }, tStore(loc(), 'spawnAgentFailed'));
    },
    async spawnAndOpenAgentProfile(anchorEl, options) {
      const r = anchorEl?.getBoundingClientRect();
      const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
      const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
      const anchorRect = r && (r.width > 0 || r.height > 0)
        ? { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height }
        : { left: Math.round(vw / 2 - 120), right: Math.round(vw / 2 + 120), top: Math.round(vh / 2 - 160), bottom: Math.round(vh / 2 - 120), width: 240, height: 40 };
      const firstWorker = read().workerResources[0];
      if (!firstWorker) return { error: tStore(loc(), 'selectWorkerRequired') };
      const res = await actions.spawnAgent({ workerAddress: firstWorker.address, originThreadId: options?.originThreadId ?? undefined });
      if (res.identity) { options?.onSpawned?.(res.identity); setIdentityPopoverState({ address: res.identity.address, anchorRect }); }
      return res;
    },
    openSpawnAgentModal(originThreadId) {
      setSpawnAgentOriginThreadId(originThreadId ?? null);
      setSpawnAgentModalOpen(true);
    },
    async updateAgent(address, input) {
      const cur = read();
      const target = cur.identities.find((id) => id.address === address);
      if (!target) return { error: tStore(loc(), 'agentNotFound', { address }) };
      const nameErr = validateAgentName(input.name?.trim() ?? '', target.site, cur.identities, loc(), target.address);
      if (nameErr) return { error: nameErr };
      const { workerAddress: _w, ...safeInput } = input as UpdateAgentInput & { workerAddress?: string };
      return runCatch(async () => {
        const u = await api.apiUpdateStudioAgent(address, safeInput);
        setIdentities((p) => p.map((id) => (id.address === address || id.address === u.address ? u : id)));
        if (u.address !== address) {
          setThreads((p) => p.map((t) => ({
            ...t, summaryAgent: t.summaryAgent === address ? u.address : t.summaryAgent,
            participants: t.participants.map((pt) => (pt.address === address ? { ...pt, address: u.address } : pt)),
            items: t.items.map((it) => (it.type === 'run' && it.agent === address ? { ...it, agent: u.address } : it.type === 'post' && it.author === address ? { ...it, author: u.address } : it)),
          })));
          updateDrafts((p) => Object.fromEntries(Object.entries(p).map(([tid, txt]) => [tid, replaceAgentMentionHandles(txt, address, u.address)])));
          setIdentityPopoverState((p) => (p?.address === address ? { ...p, address: u.address } : p));
          setLastAgentRename((p) => ({ fromAddress: address, toAddress: u.address, seq: (p?.seq ?? 0) + 1 }));
        }
        void refreshBootstrapFromBackend();
        return { identity: u };
      }, tStore(loc(), 'updateAgentFailed'));
    },
    archiveAgent(address) {
      const archivedAt = nowTime();
      setIdentities((prev) => prev.map((id) => (id.address === address ? { ...id, status: 'archived', archived: true, archivedAt } : id)));
      setSpawnRequests((prev) =>
        prev.map((req) => (req.status === 'pending' && sameIdentity(req.requesterAddress, address) ? { ...req, status: 'cancelled' } : req)),
      );
      if (connected) {
        void api.apiArchiveStudioAgent(address)
          .then((u) => { if (u?.address) setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id))); })
          .catch((err) => handleMutationFailure(err));
      }
    },
    unarchiveAgent(address) {
      setIdentities((prev) =>
        prev.map((id) =>
          id.address === address ? { ...id, status: 'idle', archived: false, archivedAt: undefined } : id,
        ),
      );
      if (connected) {
        void api.apiUnarchiveStudioAgent(address)
          .then((u) => { if (u?.address) setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id))); })
          .catch((err) => handleMutationFailure(err));
      }
    },
    async deleteAgent(address) {
      try {
        await api.apiDeleteStudioAgent(address);
        setIdentities((prev) => prev.filter((id) => !sameIdentity(id.address, address)));
        setSpawnRequests((prev) =>
          prev.map((req) => (req.status === 'pending' && sameIdentity(req.requesterAddress, address) ? { ...req, status: 'cancelled' } : req)),
        );
        if (connected) void refreshBootstrapFromBackend();
        return { ok: true };
      } catch (err) {
        handleMutationFailure(err);
        return { ok: false, error: errMessage(err, 'Failed to delete agent') };
      }
    },
  };
  return actions;
}
