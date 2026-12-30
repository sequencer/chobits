import type { UpdateAgentInput } from '../../types/models';
import { replaceAgentMentionHandles } from '../../lib/identityPrettifier';
import { tStore } from '../../i18n/storeMessages';
import { sameIdentity } from '../studioPermissions';
import { validateAgentName } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'formatActionError' | 'refreshBootstrapFromBackend' | 'updateDrafts'
  | 'setIdentities' | 'setThreads' | 'setIdentityPopoverState' | 'setSpawnAgentModalOpen'
  | 'setSpawnAgentOriginThreadId' | 'setAgentConfigModalAddr' | 'setLastAgentRename'
> & ReadState<'identities' | 'workerResources'>;

type Actions = Pick<StudioApi,
  | 'closeSpawnAgentModal' | 'openAgentConfigModal' | 'closeAgentConfigModal'
  | 'spawnAgent' | 'spawnAndOpenAgentProfile' | 'openSpawnAgentModal'
  | 'updateAgent' | 'archiveAgent' | 'unarchiveAgent' | 'deleteAgent'
>;

export function createAgentActions({
  read, connected, loc, formatActionError, refreshBootstrapFromBackend, updateDrafts, setIdentities,
  setThreads, setIdentityPopoverState, setSpawnAgentModalOpen, setSpawnAgentOriginThreadId,
  setAgentConfigModalAddr, setLastAgentRename,
}: Dependencies): Actions {
  const actions: Actions = {
    closeSpawnAgentModal() { setSpawnAgentModalOpen(false); setSpawnAgentOriginThreadId(null); },
    openAgentConfigModal(address) { setAgentConfigModalAddr(address); },
    closeAgentConfigModal() { setAgentConfigModalAddr(null); },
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
      const firstWorker = read().workerResources.find((w) => w.isLocal !== false && w.status !== 'offline' && w.status !== 'unknown' && !w.modelsLoading && Boolean(w.models?.length));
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
          })));
          updateDrafts((p) => Object.fromEntries(Object.entries(p).map(([tid, txt]) => [tid, replaceAgentMentionHandles(txt, address, u.address)])));
          setIdentityPopoverState((p) => (p?.address === address ? { ...p, address: u.address } : p));
          setLastAgentRename((p) => ({ fromAddress: address, toAddress: u.address, seq: (p?.seq ?? 0) + 1 }));
        }
        void refreshBootstrapFromBackend();
        return { identity: u };
      }, tStore(loc(), 'updateAgentFailed'));
    },
    async archiveAgent(address) {
      if (!connected) return {};
      try {
        const u = await api.apiArchiveStudioAgent(address);
        setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id)));
        void refreshBootstrapFromBackend();
        return { identity: u };
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async unarchiveAgent(address) {
      if (!connected) return {};
      try {
        const u = await api.apiUnarchiveStudioAgent(address);
        setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id)));
        void refreshBootstrapFromBackend();
        return { identity: u };
      } catch (err) {
        return { error: formatActionError(err) };
      }
    },
    async deleteAgent(address) {
      try {
        await api.apiDeleteStudioAgent(address);
        setIdentities((prev) => prev.filter((id) => !sameIdentity(id.address, address)));
        if (connected) void refreshBootstrapFromBackend();
        return { ok: true };
      } catch (err) {
        return { ok: false, error: formatActionError(err, 'Failed to delete agent') };
      }
    },
  };
  return actions;
}
