import type { WorkerLoginSession } from '../../types/models';
import { upsertById } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ActionServices } from './services';

type Dependencies = Pick<ActionServices,
  | 'connected' | 'subscribeLogin' | 'setWorkerAccounts' | 'setTeams'
>;

export function createAccountActions({
  connected, subscribeLogin, setWorkerAccounts, setTeams,
}: Dependencies) {
  const commitLoginSlot = (loginSession: WorkerLoginSession) => {
    if (loginSession.status === 'completed' && loginSession.committedSlot) {
      setWorkerAccounts((prev) => upsertById(prev, loginSession.committedSlot!, true));
    }
  };

  return {
    subscribeWorkerLoginUpdates: subscribeLogin,
    async updateWorkerAccountSlot(slotId, patch) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const slot = await api.updateWorkerAccountSlot(slotId, patch); setWorkerAccounts((p) => upsertById(p, slot, true)); return { slot }; });
    },
    async logoutWorkerAccountSlot(slotId) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const slot = await api.logoutWorkerAccountSlot(slotId); setWorkerAccounts((p) => p.map((s) => (s.id === slot.id ? slot : s))); return { slot }; });
    },
    async probeWorkerAccountSlot(slotId) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const res = await api.probeWorkerAccountSlot(slotId); return { ok: res.ok }; });
    },
    requestBorrowWorkerAccountSlot: (slotId, reason) => !connected ? Promise.resolve({ error: 'Not connected to server' }) : runCatch(async () => ({ result: await api.requestBorrowWorkerAccountSlot(slotId, reason) })),
    startWorkerLoginSession: (input) => runCatch(async () => { const loginSession = await api.startWorkerLoginSession(input); commitLoginSlot(loginSession); return { session: loginSession }; }),
    getWorkerLoginSession: (loginId) => runCatch(async () => { const loginSession = await api.getWorkerLoginSession(loginId); commitLoginSlot(loginSession); return { session: loginSession }; }),
    submitWorkerLoginSession: (loginId, input) => runCatch(async () => { const loginSession = await api.submitWorkerLoginSession(loginId, input); commitLoginSlot(loginSession); return { session: loginSession }; }),
    cancelWorkerLoginSession: (loginId) => runCatch(async () => ({ session: await api.cancelWorkerLoginSession(loginId) })),
    async createTeam(input) {
      const cleanName = input.name.trim();
      if (!cleanName) return { error: 'Team name is required' };
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const team = await api.createStudioTeam({ name: cleanName, description: input.description?.trim() ?? '', memberAddresses: input.memberAddresses }); setTeams((p) => upsertById(p, team, true)); return { team }; });
    },
    async updateTeam(teamId, patch) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const team = await api.updateStudioTeam(teamId, patch); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
    },
    async deleteTeam(teamId) {
      const dropTeam = () => { setTeams((p) => p.filter((t) => t.id !== teamId)); setWorkerAccounts((p) => p.map((s) => (s.teamIds.includes(teamId) ? { ...s, teamIds: s.teamIds.filter((id) => id !== teamId) } : s))); };
      if (!connected) return { deleted: false, error: 'Not connected to server' };
      return runCatch(async () => { const res = await api.deleteStudioTeam(teamId); dropTeam(); return { deleted: Boolean(res?.deleted ?? true) }; });
    },
    async addTeamMember(teamId, address, role) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const team = await api.addStudioTeamMember(teamId, address, role); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
    },
    async removeTeamMember(teamId, address) {
      if (!connected) return { error: 'Not connected to server' };
      return runCatch(async () => { const team = await api.removeStudioTeamMember(teamId, address); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
    },
  } satisfies Partial<StudioApi>;
}
