import type { Dispatch, SetStateAction } from 'react';
import type { ExecutionGateHold, ThreadInvitation, WorkerAccountSlot } from '../types/models';

type Setter<T> = Dispatch<SetStateAction<T[]>>;

// Reserve a position before starting any read. Each list advances independently
// when a response, local mutation or SSE delta actually writes that list.
export function createSnapshotWrites(holds: Setter<ExecutionGateHold>, invitations: Setter<ThreadInvitation>, accounts: Setter<WorkerAccountSlot>) {
  let issued = 0;
  let lastAccountList = 0;
  let lastAccountChange = 0;
  let lastHolds = 0;
  let lastInvitations = 0;
  function beginSnapshotRead() {
    const version = ++issued;
    return {
      setWorkerAccounts(value: SetStateAction<WorkerAccountSlot[]>) {
        // List order controls membership only. A delayed refresh can still
        // carry a fresher balance for another account.
        const staleList = version < lastAccountList;
        const afterChange = version < lastAccountChange;
        if (typeof value === 'function') lastAccountChange = version;
        else if (!staleList) lastAccountList = version;
        accounts((prev) => {
          const next = typeof value === 'function' ? value(prev) : value;
          const old = new Map(prev.map((slot) => [slot.id, slot]));
          const incoming = new Map(next.map((slot) => [slot.id, slot]));
          const members = staleList ? prev : afterChange
            ? [...next, ...prev.filter((s) => !incoming.has(s.id))]
            : next;
          return members.map((slot) => {
            const current = old.get(slot.id);
            const update = incoming.get(slot.id);
            if (!current || !update) return slot;
            if (current.updatedAt === update.updatedAt) return staleList || afterChange ? current : update;
            return current.updatedAt > update.updatedAt ? current : update;
          });
        });
      },
      setExecutionHolds(value: SetStateAction<ExecutionGateHold[]>) {
        if (version < lastHolds) return;
        lastHolds = version;
        holds(value);
      },
      setInvitations(value: SetStateAction<ThreadInvitation[]>) {
        if (version < lastInvitations) return;
        lastInvitations = version;
        invitations(value);
      },
    };
  }
  return {
    beginSnapshotRead,
    setWorkerAccounts: (value: SetStateAction<WorkerAccountSlot[]>) => beginSnapshotRead().setWorkerAccounts(value),
    setExecutionHolds: (value: SetStateAction<ExecutionGateHold[]>) => beginSnapshotRead().setExecutionHolds(value),
    setInvitations: (value: SetStateAction<ThreadInvitation[]>) => beginSnapshotRead().setInvitations(value),
  };
}
