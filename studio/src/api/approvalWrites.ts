import type { Dispatch, SetStateAction } from 'react';
import type { ExecutionGateHold, ThreadInvitation } from '../types/models';

type Setter<T> = Dispatch<SetStateAction<T[]>>;

// Reserve a position before starting any read. Each list advances independently
// when a response, local mutation or SSE delta actually writes that list.
export function createApprovalWrites(holds: Setter<ExecutionGateHold>, invitations: Setter<ThreadInvitation>) {
  let issued = 0;
  let lastHolds = 0;
  let lastInvitations = 0;
  function beginApprovalRead() {
    const version = ++issued;
    return {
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
    beginApprovalRead,
    setExecutionHolds: (value: SetStateAction<ExecutionGateHold[]>) => beginApprovalRead().setExecutionHolds(value),
    setInvitations: (value: SetStateAction<ThreadInvitation[]>) => beginApprovalRead().setInvitations(value),
  };
}
