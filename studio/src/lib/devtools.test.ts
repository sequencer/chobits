import { describe, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_EXECUTION_HOLDS, INITIAL_THREADS } from '../__tests__/fixtures';
import type { Thread } from '../types/models';
import {
  assignProfilerLanes,
  buildChatNodeRows,
  buildProfilerSnapshot,
  buildSessionLogRows,
  filterInspectorRows,
  parseHarnessFrame,
  resolvePickedRowKey,
  suggestInspectorTypes,
} from './devtools';

describe('devtools models', () => {
  const thread = INITIAL_THREADS[0]!;
  const holds = INITIAL_EXECUTION_HOLDS;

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

  it('packs overlapping spans onto separate lanes cleanly', () => {
    const packed = assignProfilerLanes(
      [
        {
          id: 'r1',
          kind: 'run',
          label: 'Wall',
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

  it('never fabricates usage, cost, or tool durations in buildProfilerSnapshot', () => {
    const bareThread: Thread = {
      id: 't-bare',
      iid: 99,
      projectId: null,
      hostSite: 'local',
      title: 'Bare thread',
      status: 'open',
      starter: 'alice@local',
      createdAt: '2026-12-25T10:00:00.000Z',
      updatedAt: '2026-12-25T10:00:00.000Z',
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
      participants: [],
      items: [
        {
          type: 'post',
          id: 'p-1',
          seq: 1,
          author: 'alice@local',
          createdAt: '2026-12-25T10:00:00.000Z',
          inReplyTo: null,
          body: 'ping',
          mentions: ['codex@local'],
          attachments: [],
          triggeredRuns: ['r-bare'],
        },
        {
          type: 'run',
          id: 'run-bare',
          runId: 'r-bare',
          agent: 'codex@local',
          triggeredBySeq: 1,
          status: 'completed',
          startedAt: '2026-12-25T10:00:00.000Z',
          duration: '',
          summary: 'ok',
          events: [{ time: '10:00:01', kind: 'tool', status: 'done', label: 'bash', detail: 'echo hi' }],
        },
      ],
    };

    const snap = buildProfilerSnapshot(bareThread, INITIAL_IDENTITIES, []);
    expect(snap.tokens.hasUsage).toBe(false);
    expect(snap.tokens.costUsd).toBeNull();
    expect(snap.tokens.cacheReusePct).toBeNull();
    expect(snap.performance.wallMs).toBeNull();
    expect(snap.performance.measuredToolMs).toBeNull();
    expect(snap.performance.avgClaimMs).toBeNull();
    expect(snap.performance.avgFirstFrameMs).toBeNull();
    const step = snap.turns[0]!.steps[0]!;
    expect(step.usage).toBeNull();
    expect(step.laneItems).toHaveLength(0);
    expect(step.tools).toEqual([{ id: 'r-bare:chip:0', name: 'bash', durationMs: null, running: false, error: false }]);
  });

  it('aggregates strictly real timestamps, measured tool spans, and reported usage', () => {
    const realThread: Thread = {
      id: 't-real',
      iid: 100,
      projectId: null,
      hostSite: 'local',
      title: 'Measured thread',
      status: 'open',
      starter: 'alice@local',
      createdAt: '2026-12-25T10:00:00.000Z',
      updatedAt: '2026-12-25T10:00:05.000Z',
      summaryAgent: null,
      summary: '',
      summaryUpdatedAt: null,
      participants: [],
      items: [
        {
          type: 'post',
          id: 'p-1',
          seq: 1,
          author: 'alice@local',
          createdAt: '2026-12-25T10:00:00.000Z',
          inReplyTo: null,
          body: 'run checks',
          mentions: ['codex@local'],
          attachments: [],
          triggeredRuns: ['r-real'],
        },
        {
          type: 'run',
          id: 'run-real',
          runId: 'r-real',
          agent: 'codex@local',
          triggeredBySeq: 1,
          status: 'completed',
          startedAt: '2026-12-25T10:00:00.000Z',
          claimedAt: '2026-12-25T10:00:00.200Z',
          finishedAt: '2026-12-25T10:00:04.000Z',
          duration: '4s',
          summary: 'done',
          rawFrames: [{ frameSeq: 1, rawJson: '{"event":"init"}', createdAt: '2026-12-25T10:00:00.500Z' }],
          events: [
            { time: '2026-12-25T10:00:01.000Z', kind: 'tool', status: 'done', label: 'cargo_test', detail: 'ok', durationMs: 1200 },
          ],
          usage: {
            inputTokens: 1000,
            cachedInputTokens: 3000,
            outputTokens: 400,
            reasoningTokens: 100,
            contextUsedTokens: 4000,
            contextLimitTokens: 200_000,
            costUsd: 0.015,
          },
        },
      ],
    };

    const snap = buildProfilerSnapshot(realThread, INITIAL_IDENTITIES, []);
    expect(snap.tokens.hasUsage).toBe(true);
    expect(snap.tokens.input).toBe(1000);
    expect(snap.tokens.cacheRead).toBe(3000);
    expect(snap.tokens.cacheReusePct).toBe(75);
    expect(snap.tokens.costUsd).toBe(0.015);
    expect(snap.performance).toEqual({
      wallMs: 4000,
      measuredToolMs: 1200,
      avgClaimMs: 200,
      avgFirstFrameMs: 500,
    });
    const step = snap.turns[0]!.steps[0]!;
    expect(step.laneItems.map((l) => l.span.kind)).toEqual(['run', 'queue', 'tool']);

    const codex = realThread.items[1]!;
    if (codex.type !== 'run') throw new Error('Missing run fixture');
    codex.harness = 'codex';
    codex.usage = { inputTokens: 4000, cachedInputTokens: 3000 };
    const codexSnapshot = buildProfilerSnapshot(realThread, INITIAL_IDENTITIES, []);
    expect(codexSnapshot.tokens.cacheReusePct).toBe(75);
    expect(codexSnapshot.turns[0]!.steps[0]!.cacheReusePct).toBe(75);
  });

  it('parses agy, codex, and generic harness frames and emits lifecycle + step-end finishedAt rows', () => {
    const initParsed = parseHarnessFrame({
      frameSeq: 1,
      rawJson: JSON.stringify({ event: 'init', conversation_id: '92f8fb49-8819-41aa-8efc-d93b8da69ac1', init: { cwd: '/tmp/ws' } }),
    });
    expect(initParsed.type).toBe('harness/init');
    expect(initParsed.summary).toContain('/tmp/ws');

    const toolParsed = parseHarnessFrame({
      frameSeq: 2,
      rawJson: JSON.stringify({ event: 'step_update', step_update: { step_index: 5, state: 'ACTIVE', step_type: 'tool', tool_name: 'run_command' } }),
    });
    expect(toolParsed.type).toBe('harness/tool');
    expect(toolParsed.summary).toContain('run_command');

    const codexDelta = parseHarnessFrame({
      frameSeq: 3,
      rawJson: JSON.stringify({ method: 'item/agentMessage/delta', params: { delta: 'checking build' } }),
    });
    expect(codexDelta.type).toBe('harness/delta');
    expect(codexDelta.summary).toContain('checking build');

    const agyPlanner = parseHarnessFrame({
      frameSeq: 4,
      rawJson: JSON.stringify({
        step_index: 1,
        type: 'PLANNER_RESPONSE',
        output_tokens: 120,
        tool_calls: [{ name: 'read_file', args: { Path: 'a.ts' } }],
      }),
    });
    expect(agyPlanner.type).toBe('harness/tool');
    expect(agyPlanner.summary).toContain('read_file');

    const agyGeneric = parseHarnessFrame({
      frameSeq: 5,
      rawJson: JSON.stringify({ step_index: 2, type: 'GENERIC', untruncated_content_bytes: 9000, content: 'ok' }),
    });
    expect(agyGeneric.type).toBe('harness/tool');
    expect(agyGeneric.summary).toContain('9000B');

    const claudeHook = parseHarnessFrame({
      frameSeq: 6,
      rawJson: JSON.stringify({ hook_event_name: 'PostToolUse', tool_name: 'Bash', tool_response: 'ok' }),
    });
    expect(claudeHook.type).toBe('harness/tool');
    expect(claudeHook.summary).toContain('Bash');

    const traceThread: Thread = {
      ...thread,
      items: [
        ...thread.items.slice(0, 1),
        {
          type: 'run',
          id: 'run-live-1',
          runId: 'r-live1',
          turnId: 't-live1',
          attemptId: 'att-live1',
          agent: 'agy-relay@local~1111',
          triggeredBySeq: 1,
          status: 'completed',
          deliveryStage: 'running',
          turnStatus: 'completed',
          attemptStatus: 'completed',
          workerId: 'local-agy',
          harness: 'agy',
          sessionId: 'sid-1',
          lastCheckpointSeq: 3,
          lastFrameSeq: 2,
          startedAt: '2026-12-17T10:00:00.000Z',
          claimedAt: '2026-12-17T10:00:00.015Z',
          finishedAt: '2026-12-17T10:00:10.000Z',
          duration: '10s',
          summary: 'Done',
          events: [],
          rawFrames: [
            { frameSeq: 1, createdAt: '2026-12-17T10:00:05.000Z', rawJson: JSON.stringify({ event: 'init', conversation_id: 'sid-1', init: { cwd: '/tmp/ws' } }) },
            { frameSeq: 2, createdAt: '2026-12-17T10:00:05.500Z', rawJson: JSON.stringify({ event: 'step_update', step_update: { step_index: 1, state: 'ACTIVE', step_type: 'tool', tool_name: 'read_file' } }) },
          ],
        },
      ],
    };

    const rows = buildSessionLogRows(traceThread, []);
    const traceRow = rows.find((r) => r.key === 'log:trace:r-live1');
    expect(traceRow?.type).toBe('trace/lifecycle');
    expect(traceRow?.value.claimLatencyMs).toBe(15);
    expect(traceRow?.value.firstFrameLatencyMs).toBe(5000);
    expect(traceRow?.value.totalDurationMs).toBe(10_000);

    const frameRows = rows.filter((r) => r.key.startsWith('log:frame:r-live1:'));
    expect(frameRows.map((r) => r.type)).toEqual(['harness/init', 'harness/tool']);
  });
});
