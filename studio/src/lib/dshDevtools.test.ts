import { describe, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_MAIL_HOLDS, INITIAL_THREADS } from '../api/demoData';
import {
  assignProfilerLanes,
  buildChatNodeRows,
  buildDshProfilerSnapshot,
  buildSessionLogRows,
  filterInspectorRows,
  parseDurationMs,
  resolvePickedRowKey,
  suggestInspectorTypes,
} from './dshDevtools';

describe('dshDevtools models', () => {
  const thread = INITIAL_THREADS[0]!;
  const holds = INITIAL_MAIL_HOLDS;

  it('builds Raw Session Log and Chat Group row hierarchies without duplicating location/type in summaries', () => {
    const logRows = buildSessionLogRows(thread, holds);
    expect(logRows.length).toBeGreaterThan(4);
    expect(logRows.some((r) => r.type === 'turn/start')).toBe(true);
    expect(logRows.some((r) => r.type === 'step/start')).toBe(true);
    expect(logRows.some((r) => r.type === 'tool/call' || r.type === 'block/thought')).toBe(true);

    const chatRows = buildChatNodeRows(thread, holds);
    expect(chatRows.some((r) => r.type === 'chat/root')).toBe(true);
    expect(chatRows.some((r) => r.type === 'chat/reply')).toBe(true);
    expect(chatRows.some((r) => r.references.length > 0)).toBe(true);
  });

  it('filters inspector rows case-insensitively with ancestor context preservation and wildcard stripping', () => {
    const logRows = buildSessionLogRows(thread, holds);
    const filtered = filterInspectorRows(logRows, '*step*');
    expect(filtered.matchCount).toBeGreaterThan(0);
    expect(filtered.visibleRows.some((entry) => entry.isContextOnly && entry.row.type === 'turn/start')).toBe(true);

    const suggestions = suggestInspectorTypes(logRows, 'step');
    expect(suggestions.every((s) => s.toLowerCase().includes('step'))).toBe(true);
  });

  it('resolves DOM crosshair pick targets back to exact rows', () => {
    const logRows = buildSessionLogRows(thread, holds);
    const firstRun = thread.items.find((i) => i.type === 'run');
    if (firstRun && firstRun.type === 'run') {
      const key = resolvePickedRowKey(logRows, { runId: firstRun.runId });
      expect(key).toBe(`log:step:${firstRun.runId}`);
    }
    const postKey = resolvePickedRowKey(logRows, { postSeq: 1 });
    expect(postKey).toBe('log:post:1');
  });

  it('parses step durations and packs overlapping spans onto separate lanes cleanly', () => {
    expect(parseDurationMs('840ms')).toBe(840);
    expect(parseDurationMs('4.2s')).toBe(4200);
    expect(parseDurationMs('1m 12s')).toBe(72000);

    const packed = assignProfilerLanes(
      [
        {
          id: 'm1',
          kind: 'model',
          label: 'Model',
          startMs: 0,
          endMs: 1000,
          durationMs: 1000,
          running: false,
          error: false,
        },
        {
          id: 't1',
          kind: 'tool',
          label: 'read_file',
          startMs: 400,
          endMs: 900,
          durationMs: 500,
          running: false,
          error: false,
        },
      ],
      1000,
    );
    expect(packed.laneCount).toBe(2);
    expect(packed.items).toHaveLength(2);
    expect(packed.items[1]!.lane).toBe(1);
  });

  it('builds a full izz-BLUE/dsh-devtools Runtime Profiler snapshot with execution/performance/token metrics', () => {
    const snap = buildDshProfilerSnapshot(thread, INITIAL_IDENTITIES, holds);
    expect(snap.execution.turns).toBeGreaterThan(0);
    expect(snap.execution.steps).toBeGreaterThan(0);
    expect(snap.performance.wallMs).toBeGreaterThan(0);
    expect(snap.tokens.input + snap.tokens.output + snap.tokens.cacheRead).toBeGreaterThan(0);
    expect(snap.turns[snap.turns.length - 1]!.defaultOpen).toBe(true);
  });
});
