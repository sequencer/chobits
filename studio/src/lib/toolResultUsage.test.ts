import { describe, expect, it } from 'vitest';
import { estimateTokensFromBytes, toolResultShares, toolSharesFromUsage } from './toolResultUsage';

const frames = (...items: unknown[]) => items.map((item, index) => ({
  frameSeq: index + 1, rawJson: typeof item === 'string' ? item : JSON.stringify(item),
}));

describe('toolResultShares', () => {
  it('measures Codex shell, fileChange, webSearch, MCP, and outputDelta while skipping binary blocks and detail previews', () => {
    const shell = { type: 'commandExecution', id: 'c', command: 'echo hi', aggregatedOutput: 'abcde' };
    const mcp = {
      type: 'mcpToolCall', id: 'm', server: 'repo', tool: 'read',
      arguments: { path: 'a' },
      result: { content: [{ type: 'text', text: 'xyz' }, { type: 'image', data: 'binary-payload' }] },
    };
    const patch = {
      type: 'fileChange', id: 'fc',
      changes: [{ path: 'src/a.rs', diff: '+let x = 1;' }],
    };
    const streamed = { type: 'commandExecution', id: 's', command: 'ls', aggregatedOutput: '' };

    const rows = toolResultShares(frames(
      'not json',
      null,
      { method: 'item/started', params: { item: shell } },
      { method: 'item/completed', params: { item: shell } },
      { method: 'item/completed', params: { item: shell } },
      { method: 'item/completed', params: { item: mcp } },
      { method: 'item/completed', params: { item: patch } },
      { method: 'item/commandExecution/outputDelta', params: { itemId: 's', delta: 'file1\nfile2\n' } },
      { method: 'item/completed', params: { item: streamed } },
      // Uncompleted item/started should not contribute.
      { method: 'item/started', params: { item: { type: 'commandExecution', id: 'pending', command: 'sleep 10' } } },
      // step_update.detail is a UI preview string, not tool arguments/result.
      { event: 'step_update', step_update: { step_type: 'tool', state: 'completed', detail: 'large preview', tool_name: 'ignored' } },
    ));

    // shell: c (7 call + 5 result) + s (2 call + 12 delta result) = 26 bytes
    // file_change: fc (8 path + 11 diff = 19 call + 0 result) = 19 bytes
    // repo.read: m (1 arg + 3 text = 4) = 4 bytes
    expect(rows.map((r) => ({ name: r.name, bytes: r.bytes, callBytes: r.callBytes, resultBytes: r.resultBytes, calls: r.calls }))).toEqual([
      { name: 'shell', bytes: 26, callBytes: 9, resultBytes: 17, calls: 2 },
      { name: 'file_change', bytes: 19, callBytes: 19, resultBytes: 0, calls: 1 },
      { name: 'repo.read', bytes: 4, callBytes: 1, resultBytes: 3, calls: 1 },
    ]);
    expect(rows.reduce((sum, r) => sum + r.percent, 0)).toBeCloseTo(100);
    expect(rows[0]!.estimatedTokens).toBe(estimateTokensFromBytes(26));
  });

  it('splits shell-only runs by subcommand when 2+ distinct commands ran', () => {
    const rows = toolResultShares(frames(
      {
        method: 'item/completed',
        params: {
          item: {
            type: 'commandExecution', id: '1',
            command: ['/bin/bash', '-lc', 'cd /repo && rg -n treemap src/'],
            aggregatedOutput: 'x'.repeat(120),
          },
        },
      },
      {
        method: 'item/completed',
        params: {
          item: {
            type: 'commandExecution', id: '2',
            command: ['cargo', 'test'],
            aggregatedOutput: 'y'.repeat(40),
          },
        },
      },
    ));
    expect(rows.map((r) => r.name)).toEqual(['shell (rg)', 'shell (cargo)']);
    expect(rows[0]!.percent).toBeGreaterThan(rows[1]!.percent);
  });

  it('pairs Antigravity PTY PLANNER_RESPONSE tool_calls (without ids) FIFO with GENERIC outputs and untruncated sizes', () => {
    const rows = toolResultShares(frames(
      { step_index: 0, type: 'USER_INPUT', content: 'check repo' },
      {
        step_index: 1,
        type: 'PLANNER_RESPONSE',
        tool_calls: [
          { name: 'read_file', args: { Path: '/a.ts' } },
          { name: 'run_command', args: { CommandLine: 'git status' }, args_bytes: 100 },
        ],
      },
      { step_index: 2, type: 'GENERIC', content: 'short', untruncated_content_bytes: 800 },
      { step_index: 3, type: 'GENERIC', content: 'clean' },
    ));
    expect(rows.map((r) => ({ name: r.name, callBytes: r.callBytes, resultBytes: r.resultBytes }))).toEqual([
      { name: 'read_file', callBytes: 5, resultBytes: 800 },
      { name: 'run_command', callBytes: 100, resultBytes: 5 },
    ]);
    expect(rows[0]!.estimatedTokens).toBe(estimateTokensFromBytes(805));
  });

  it('deduplicates Claude PTY hooks with transcript tool_use/tool_result and reads structured object responses', () => {
    const rows = toolResultShares(frames(
      { hook_event_name: 'PreToolUse', tool_use_id: 'tu1', tool_name: 'Bash', tool_input: { command: 'ls' } },
      {
        hook_event_name: 'PostToolUse', tool_use_id: 'tu1', tool_name: 'Bash',
        tool_input: { command: 'ls' }, tool_response: { stdout: 'a.txt\nb.txt', stderr: '' },
      },
      {
        type: 'assistant',
        message: {
          content: [
            { type: 'tool_use', id: 'tu1', name: 'Bash', input: { command: 'ls' } },
            { type: 'tool_use', id: 'tu2', name: 'Read', input: { path: 'x' } },
          ],
        },
      },
      {
        type: 'user',
        message: {
          content: [
            { type: 'tool_result', tool_use_id: 'tu1', content: 'a.txt\nb.txt' },
            { type: 'tool_result', tool_use_id: 'tu2', content: '中' },
          ],
        },
      },
    ));
    // Bash: call=2, result=11 -> 13 bytes (counted once despite both hook + transcript)
    // Read: call=1, result=3 (UTF-8 for '中') -> 4 bytes
    expect(rows.map((r) => ({ name: r.name, bytes: r.bytes, calls: r.calls }))).toEqual([
      { name: 'Bash', bytes: 13, calls: 1 },
      { name: 'Read', bytes: 4, calls: 1 },
    ]);
  });

  it('measures OMP tool_execution_start/end and message_end toolResult and folds tail into Other tools', () => {
    const steps = Array.from({ length: 8 }, (_, i) => ({
      event: 'step_update',
      step_update: { step_type: 'tool', state: 'DONE', step_index: i, tool_name: String(i), result: i ? 'xxxx' : '' },
    }));
    const rows = toolResultShares(frames(...steps));
    expect(rows).toHaveLength(6);
    expect(rows.at(-1)?.name).toBeNull();
    expect(rows.at(-1)?.percent).toBeCloseTo(200 / 7);
    expect(rows.reduce((sum, row) => sum + row.percent, 0)).toBeCloseTo(100);

    const ompRows = toolResultShares(frames(
      { type: 'tool_execution_start', toolCallId: 'tc1', toolName: 'read', args: { path: 'README.md' } },
      { type: 'tool_execution_end', toolCallId: 'tc1', toolName: 'read', isError: false },
      { type: 'message_end', message: { role: 'toolResult', toolCallId: 'tc1', toolName: 'read', content: [{ type: 'text', text: 'hello world' }] } },
    ));
    expect(ompRows).toHaveLength(1);
    expect(ompRows[0]).toMatchObject({ name: 'read', callBytes: 9, resultBytes: 11, bytes: 20, calls: 1, percent: 100 });
  });

  it('formats structured worker toolUsage entries and groups tail beyond top 5', () => {
    const rows = toolSharesFromUsage([
      { name: 't1', calls: 2, callBytes: 40, resultBytes: 4000 },
      { name: 't2', calls: 1, callBytes: 20, resultBytes: 2000 },
      { name: 't3', calls: 1, callBytes: 10, resultBytes: 1000 },
      { name: 't4', calls: 1, callBytes: 10, resultBytes: 500 },
      { name: 't5', calls: 1, callBytes: 10, resultBytes: 250 },
      { name: 't6', calls: 1, callBytes: 10, resultBytes: 100 },
      { name: 't7', calls: 3, callBytes: 20, resultBytes: 80 },
    ]);
    expect(rows).toHaveLength(6);
    expect(rows[0]).toMatchObject({
      name: 't1',
      calls: 2,
      callBytes: 40,
      resultBytes: 4000,
      callTokens: 10,
      resultTokens: 1000,
      estimatedTokens: 1010,
    });
    expect(rows.at(-1)).toMatchObject({
      name: null,
      calls: 4,
      callBytes: 30,
      resultBytes: 180,
      bytes: 210,
    });
    expect(rows.reduce((sum, r) => sum + r.percent, 0)).toBeCloseTo(100);
  });

  it('measures Antigravity ACP session/update tool_call and tool_call_update frames', () => {
    const rows = toolResultShares(frames(
      {
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: 'acp-1',
          update: {
            sessionUpdate: 'tool_call',
            toolCallId: 'tc-1',
            title: 'run_command',
            status: 'in_progress',
            rawInput: { name: 'run_command', command: 'rg -n foo src' },
          },
        },
      },
      {
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: 'acp-1',
          update: {
            sessionUpdate: 'tool_call_update',
            toolCallId: 'tc-1',
            status: 'completed',
            rawOutput: 'src/lib.rs:10:foo',
          },
        },
      },
    ));
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ name: 'run_command', resultBytes: 17, calls: 1, percent: 100 });
  });
});
