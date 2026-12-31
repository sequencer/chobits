import { describe, expect, it, vi } from 'vitest';
import type { WorkerAccountSlot } from '../types/models';
import { createSnapshotWrites } from './snapshotWrites';

function setup() {
  let slots: WorkerAccountSlot[] = [];
  const writes = createSnapshotWrites(vi.fn(), vi.fn(), (update) => {
    slots = typeof update === 'function' ? update(slots) : update;
  });
  return { ...writes, current: () => slots };
}

const slot = { id: 'agy', updatedAt: '2026-12-31T01:00:00.000000Z', remainingPct: 90 } as WorkerAccountSlot;

describe('account snapshot ordering', () => {
  it('rejects a delayed bootstrap or refresh after a newer snapshot or local mutation', () => {
    const store = setup();
    const bootstrap = store.beginSnapshotRead();
    const refresh = store.beginSnapshotRead();
    refresh.setWorkerAccounts([slot]);
    bootstrap.setWorkerAccounts([]);
    expect(store.current()).toEqual([slot]);

    const delayed = store.beginSnapshotRead();
    store.setWorkerAccounts((prev) => prev.map((s) => ({ ...s, health: 'unavailable' })));
    delayed.setWorkerAccounts([slot]);
    expect(store.current()[0]?.health).toBe('unavailable');
  });

  it('merges a delayed measurement of A independently of a change to B', () => {
    const store = setup();
    const b = { ...slot, id: 'B' };
    store.setWorkerAccounts([slot, b]);
    const read = store.beginSnapshotRead();
    const changed = { ...b, label: 'updated', updatedAt: '2026-12-31T01:00:03.000000Z' };
    store.setWorkerAccounts((prev) => prev.map((s) => s.id === 'B' ? changed : s));
    const exhausted = { ...slot, remainingPct: 0, updatedAt: '2026-12-31T01:00:02.000000Z' };
    read.setWorkerAccounts([exhausted, b]);
    expect(store.current()).toEqual([exhausted, changed]);
  });

  it('preserves a newer slot when an old login or policy response arrives last', () => {
    const store = setup();
    store.setWorkerAccounts([slot]);
    store.setWorkerAccounts(() => [{ ...slot, updatedAt: '2026-12-31T00:00:00.000000Z', remainingPct: 10 }]);
    expect(store.current()).toEqual([slot]);
  });
});
