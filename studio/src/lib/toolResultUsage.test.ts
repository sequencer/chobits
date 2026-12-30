import { expect, it } from 'vitest';
import { toolResultShares } from './toolResultUsage';

const frames = (...items: unknown[]) => items.map((item, index) => ({
  frameSeq: index + 1, rawJson: typeof item === 'string' ? item : JSON.stringify(item),
}));

it('measures final shell and MCP text, skipping argument summaries, deltas and non-text blocks', () => {
  const shell = { type: 'commandExecution', id: 'c', command: 'long command', aggregatedOutput: 'abc' };
  const mcp = { type: 'mcpToolCall', id: 'm', server: 'repo', tool: 'read',
    result: { content: [{ type: 'text', text: 'x' }, { type: 'image', data: 'binary' }] } };
  expect(toolResultShares(frames(
    'not json', null, { method: 'item/started', params: { item: shell } },
    { method: 'item/completed', params: { item: shell } },
    { method: 'item/completed', params: { item: shell } },
    { method: 'item/completed', params: { item: mcp } },
    { event: 'step_update', step_update: { step_type: 'tool', state: 'completed', detail: 'large arguments', tool_name: 'ignored' } },
  ))).toEqual([{ name: 'shell', percent: 75 }, { name: 'repo.read', percent: 25 }]);
});

it('pairs Claude results with calls and aggregates multiple calls by name', () => {
  const uses = ['a', 'b', 'c'].map((id) => ({ type: 'tool_use', id, name: id === 'c' ? 'find' : 'read' }));
  const results = ['a', 'b', 'c'].map((id) => ({ type: 'tool_result', tool_use_id: id, content: id === 'c' ? '中' : 'x' }));
  expect(toolResultShares(frames(
    { type: 'assistant', message: { content: uses } },
    { type: 'user', message: { content: results } },
  ))).toEqual([{ name: 'find', percent: 60 }, { name: 'read', percent: 40 }]);
});

it('combines the tail without dropping its weight and ignores empty results', () => {
  const steps = Array.from({ length: 8 }, (_, i) => ({ event: 'step_update',
    step_update: { step_type: 'tool', state: 'DONE', step_index: i, tool_name: String(i), result: i ? 'x' : '' },
  }));
  const rows = toolResultShares(frames(...steps));
  expect(rows).toHaveLength(6);
  expect(rows.at(-1)?.name).toBeNull();
  expect(rows.at(-1)?.percent).toBeCloseTo(200 / 7);
  expect(rows.reduce((sum, row) => sum + row.percent, 0)).toBeCloseTo(100);
});
