import type { ThreadRunFrame } from '../types/models';

// Cache only small measurements, never a second copy of the transcript. Streaming
// batches reuse the existing frame objects and append new ones.
type Measurement = { id: string; name: string; bytes: number };
const measurements = new WeakMap<ThreadRunFrame, Measurement[]>();
const encoder = new TextEncoder();
const record = (value: unknown) => value && typeof value === 'object' && !Array.isArray(value)
  ? value as Record<string, unknown> : undefined;
const text = (value: unknown) => typeof value === 'string' ? value : '';

function resultBytes(value: unknown): number {
  const content = record(value)?.content ?? value;
  if (Array.isArray(content)) {
    return content.reduce<number>((sum, block) => {
      const item = record(block);
      const body = item?.type === 'text' || item?.type === 'inputText' ? text(item.text) : text(block);
      return sum + encoder.encode(body).length;
    }, 0);
  }
  return encoder.encode(text(content)).length;
}

function readMeasurements(frame: ThreadRunFrame): Measurement[] {
  const cached = measurements.get(frame);
  if (cached) return cached;
  const result: Measurement[] = [];
  measurements.set(frame, result);
  let obj;
  try { obj = record(JSON.parse(frame.rawJson)); } catch { return result; }
  if (!obj) return result;
  function add(id: string, name: string, content?: unknown) {
    const bytes = resultBytes(content);
    if (name || bytes) result.push({ id: id || `frame-${frame.frameSeq}`, name, bytes });
  }

  // Only completed results can contribute text. Activity details and streaming
  // deltas may contain arguments, paths, or duplicate fragments.
  if (obj.method === 'item/completed') {
    const item = record(record(obj.params)?.item);
    if (item?.type === 'commandExecution') {
      add(text(item.id), 'shell', item.aggregatedOutput);
    } else if (item?.type === 'mcpToolCall') {
      add(text(item.id), [text(item.server), text(item.tool)].filter(Boolean).join('.'), item.result);
    } else if (item?.type === 'dynamicToolCall') {
      add(text(item.id), text(item.tool), item.contentItems);
    }
  } else if (obj.type === 'assistant' || obj.type === 'user') {
    const blocks = record(obj.message)?.content;
    if (Array.isArray(blocks)) {
      for (const block of blocks) {
        const item = record(block);
        if (item?.type === 'tool_use' && text(item.id)) add(text(item.id), text(item.name));
        if (item?.type === 'tool_result' && text(item.tool_use_id)) add(text(item.tool_use_id), '', item.content);
      }
    }
  } else if (obj.type === 'tool_execution_start' || obj.type === 'tool_execution_end') {
    add(text(obj.toolCallId) || text(obj.callId) || text(obj.id), text(obj.toolName) || text(obj.name),
      obj.type === 'tool_execution_end' ? obj.result : undefined);
  } else if (obj.event === 'step_update') {
    const step = record(obj.step_update);
    if (step?.step_type === 'tool' && ['completed', 'done', 'failed'].includes(text(step.state).toLowerCase())) {
      const info = record(step.tool_info);
      add(String(step.step_index ?? ''), text(step.tool_name) || text(info?.name), step.result ?? info?.result ?? step.output);
    }
  }
  return result;
}

/** Relative token estimates for captured result text only. No inference from call frequency. */
export function toolResultShares(frames: readonly ThreadRunFrame[]) {
  const calls = new Map<string, Pick<Measurement, 'name' | 'bytes'>>();
  for (const frame of frames) {
    for (const item of readMeasurements(frame)) {
      const previous = calls.get(item.id);
      calls.set(item.id, {
        name: item.name || previous?.name || '', bytes: item.bytes || previous?.bytes || 0,
      });
    }
  }
  const totals = new Map<string, number>();
  for (const { name, bytes } of calls.values()) {
    if (name && bytes) totals.set(name, (totals.get(name) ?? 0) + bytes);
  }
  const sorted = [...totals].sort(([a, x], [b, y]) => y - x || a.localeCompare(b));
  const total = sorted.reduce((sum, [, bytes]) => sum + bytes, 0);
  const rows: [string | null, number][] = sorted.slice(0, 5);
  if (sorted.length > 5) rows.push([null, sorted.slice(5).reduce((sum, [, bytes]) => sum + bytes, 0)]);
  // A constant bytes-per-token estimate cancels in the ratio.
  return rows.map(([name, bytes]) => ({ name, percent: bytes / total * 100 }));
}
