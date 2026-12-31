import type { WorkerAccountSlot } from '../types/models';

// Stored balances survive failed probes. Only display a current measurement.
export function accountQuota(slot: WorkerAccountSlot) {
  if (slot.remainingPct == null || (slot.health !== 'ready' && slot.health !== 'exhausted')) return null;
  const groups = slot.quotaGroups ?? [];
  return {
    groups,
    summary: groups.map(({ name, remainingPct }) => `${name} ${remainingPct}%`).join(' · '),
    pct: Math.max(0, Math.min(100, Math.round(slot.remainingPct))),
  };
}
