import type { RunToolUsageEntry, ThreadRunFrame } from '../types/models';

export const BYTES_PER_TOKEN_ESTIMATE = 4;

export interface ToolUsageShare {
  name: string | null;
  percent: number;
  bytes: number;
  callBytes: number;
  resultBytes: number;
  estimatedTokens: number;
  callTokens: number;
  resultTokens: number;
  calls: number;
}

export function estimateTokensFromBytes(bytes: number): number {
  if (!Number.isFinite(bytes) || bytes <= 0) return 0;
  return Math.max(1, Math.round(bytes / BYTES_PER_TOKEN_ESTIMATE));
}

type FrameOp =
  | {
    kind: 'call';
    id: string;
    name?: string;
    sub?: string;
    callBytes?: number;
    resultBytes?: number;
    completed?: boolean;
  }
  | { kind: 'delta'; id: string; bytes: number }
  | { kind: 'agy_planner'; calls: { id: string; name: string; sub?: string; callBytes: number }[] }
  | { kind: 'agy_generic'; resultBytes: number }
  | { kind: 'agy_reset' };

// Cache only small parsed operations, never a second copy of the transcript.
// Streaming batches reuse existing frame objects and append new ones.
const frameOpsCache = new WeakMap<ThreadRunFrame, FrameOp[]>();
const encoder = new TextEncoder();

const BINARY_BLOCK_TYPES = new Set(['image', 'audio', 'binary', 'video']);
const ENVELOPE_KEYS = new Set([
  'id', 'type', 'tool_use_id', 'toolUseId', 'toolCallId', 'callId',
  'is_error', 'isError', 'status', 'durationMs', 'duration_ms',
  'untruncated_bytes', 'untruncated_content_bytes', 'args_bytes',
]);
const SHELL_TOOLS = new Set(['shell', 'bash', 'run_command']);
const SHELL_WRAPPERS = new Set(['sh', 'bash', 'zsh', 'dash', 'fish', 'ash']);
const CMD_PREFIXES = new Set(['env', 'sudo', 'time', 'exec', 'nohup', 'nice', 'command']);
const TRIVIAL_CHAINED = new Set(['cd', 'export', 'unset', 'set', 'umask', 'true', 'ulimit']);

const record = (value: unknown) => (
  value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : undefined
);
const text = (value: unknown) => (typeof value === 'string' ? value : '');
const num = (value: unknown) => (typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined);
const isShellTool = (name: string) => SHELL_TOOLS.has(name.trim().toLowerCase());

function payloadBytes(value: unknown, depth = 0): number {
  if (value == null || depth > 8) return 0;
  if (typeof value === 'string') return encoder.encode(value).length;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value).length;
  if (Array.isArray(value)) {
    let total = 0;
    for (const el of value) {
      const item = record(el);
      if (item) {
        const blockType = text(item.type).toLowerCase();
        if (BINARY_BLOCK_TYPES.has(blockType)) continue;
        const untrunc = num(item.untruncated_bytes) ?? num(item.untruncated_content_bytes);
        if (untrunc !== undefined) {
          total += untrunc;
          continue;
        }
        if (blockType === 'text' || blockType === 'inputtext' || typeof item.text === 'string') {
          total += encoder.encode(text(item.text)).length;
          continue;
        }
      }
      total += payloadBytes(el, depth + 1);
    }
    return total;
  }
  const obj = record(value);
  if (!obj) return 0;
  const untrunc = num(obj.untruncated_content_bytes) ?? num(obj.untruncated_bytes);
  if (untrunc !== undefined) return untrunc;
  if (BINARY_BLOCK_TYPES.has(text(obj.type).toLowerCase())) return 0;
  if ('content' in obj && obj.content !== undefined) return payloadBytes(obj.content, depth + 1);
  let total = 0;
  for (const [k, v] of Object.entries(obj)) {
    if (ENVELOPE_KEYS.has(k)) continue;
    total += payloadBytes(v, depth + 1);
  }
  return total;
}

function basenameToken(raw: string): string {
  const unquoted = raw.replace(/^['"`]+|['"`]+$/g, '');
  const slash = unquoted.lastIndexOf('/');
  return slash >= 0 ? unquoted.slice(slash + 1) : unquoted;
}

function extractCommandFromString(raw: string): string | undefined {
  let rest = raw.trim();
  if (!rest) return undefined;
  // Unwrap chained trivial setup commands like `cd /repo && cargo test` or `export FOO=1; rg foo`.
  for (let i = 0; i < 4; i++) {
    const tokens = rest.split(/\s+/);
    let idx = 0;
    while (idx < tokens.length && (/^[A-Za-z_][A-Za-z0-9_]*=/.test(tokens[idx]!) || CMD_PREFIXES.has(basenameToken(tokens[idx]!)))) {
      idx++;
    }
    const head = tokens[idx] ? basenameToken(tokens[idx]!) : '';
    if (TRIVIAL_CHAINED.has(head)) {
      const sep = rest.search(/&&|;|\n/);
      if (sep < 0) break;
      rest = rest.slice(sep).replace(/^(?:&&|;|\n)+\s*/, '').trim();
      continue;
    }
    if (!head) return undefined;
    const clean = head.replace(/[;|&()<>]+$/, '');
    return /^[A-Za-z0-9._+-]{1,24}$/.test(clean) ? clean : undefined;
  }
  return undefined;
}

function extractShellSubcommand(rawCommand: unknown): string | undefined {
  if (typeof rawCommand === 'string') return extractCommandFromString(rawCommand);
  if (Array.isArray(rawCommand)) {
    const parts = rawCommand.filter((p): p is string => typeof p === 'string' && p.trim().length > 0);
    if (!parts.length) return undefined;
    const first = basenameToken(parts[0]!);
    if (SHELL_WRAPPERS.has(first)) {
      const flagIdx = parts.findIndex((p, i) => i > 0 && /^-[a-z]*c[a-z]*$/.test(p));
      if (flagIdx >= 0 && parts[flagIdx + 1]) return extractCommandFromString(parts[flagIdx + 1]!);
    }
    let idx = 0;
    while (idx < parts.length && (/^[A-Za-z_][A-Za-z0-9_]*=/.test(parts[idx]!) || CMD_PREFIXES.has(basenameToken(parts[idx]!)))) {
      idx++;
    }
    const head = parts[idx] ? basenameToken(parts[idx]!) : '';
    return /^[A-Za-z0-9._+-]{1,24}$/.test(head) ? head : undefined;
  }
  const obj = record(rawCommand);
  if (!obj) return undefined;
  const cmd = obj.CommandLine ?? obj.command ?? obj.cmd;
  return cmd !== undefined ? extractShellSubcommand(cmd) : undefined;
}

function parseFrameOps(frame: ThreadRunFrame): FrameOp[] {
  const cached = frameOpsCache.get(frame);
  if (cached) return cached;
  const ops: FrameOp[] = [];
  frameOpsCache.set(frame, ops);

  let obj: Record<string, unknown> | undefined;
  try { obj = record(JSON.parse(frame.rawJson)); } catch { return ops; }
  if (!obj) return ops;

  const method = text(obj.method);
  const type = text(obj.type);
  const upperType = (type || text(obj.step_type)).toUpperCase();
  const hookEvent = text(obj.hook_event_name);

  // 1. Codex app-server JSON-RPC notifications
  if (method === 'item/commandExecution/outputDelta' || method === 'item/fileChange/outputDelta') {
    const params = record(obj.params);
    const id = text(params?.itemId);
    const delta = text(params?.delta);
    if (id && delta) ops.push({ kind: 'delta', id, bytes: encoder.encode(delta).length });
    return ops;
  }
  if (method === 'item/completed') {
    const item = record(record(obj.params)?.item);
    if (!item) return ops;
    const id = text(item.id) || `codex-${frame.frameSeq}`;
    const itemUntrunc = num(item.untruncated_bytes);
    if (item.type === 'commandExecution') {
      ops.push({
        kind: 'call',
        id,
        name: 'shell',
        sub: extractShellSubcommand(item.command),
        callBytes: payloadBytes(item.command),
        resultBytes: itemUntrunc ?? payloadBytes(item.aggregatedOutput),
        completed: true,
      });
    } else if (item.type === 'fileChange') {
      ops.push({
        kind: 'call',
        id,
        name: 'file_change',
        callBytes: itemUntrunc ?? payloadBytes(item.changes ?? item.path),
        resultBytes: 0,
        completed: true,
      });
    } else if (item.type === 'webSearch') {
      ops.push({
        kind: 'call',
        id,
        name: 'web_search',
        callBytes: payloadBytes(item.query),
        resultBytes: itemUntrunc ?? payloadBytes(item.result ?? item.results ?? item.output),
        completed: true,
      });
    } else if (item.type === 'mcpToolCall') {
      const name = [text(item.server), text(item.tool)].filter(Boolean).join('.') || 'mcp_tool';
      ops.push({
        kind: 'call',
        id,
        name,
        callBytes: payloadBytes(item.arguments ?? item.args),
        resultBytes: itemUntrunc ?? payloadBytes(item.result ?? item.error),
        completed: true,
      });
    } else if (item.type === 'dynamicToolCall') {
      ops.push({
        kind: 'call',
        id,
        name: text(item.tool) || 'tool',
        callBytes: payloadBytes(item.arguments ?? item.input),
        resultBytes: itemUntrunc ?? payloadBytes(item.contentItems ?? item.result),
        completed: true,
      });
    }
    return ops;
  }

  // 2. Antigravity PTY transcript records (PLANNER_RESPONSE / GENERIC / USER_INPUT)
  if (upperType === 'PLANNER_RESPONSE') {
    const rawCalls = Array.isArray(obj.tool_calls)
      ? obj.tool_calls
      : Array.isArray(obj.toolCalls)
        ? obj.toolCalls
        : [];
    const stepTag = obj.step_index ?? frame.frameSeq;
    const calls: { id: string; name: string; sub?: string; callBytes: number }[] = [];
    rawCalls.forEach((entry, idx) => {
      const tc = record(entry);
      const name = text(tc?.name);
      if (!name) return;
      const args = tc?.args ?? tc?.parameters;
      calls.push({
        id: text(tc?.id) || `agy-${stepTag}-${idx}`,
        name,
        sub: isShellTool(name) ? extractShellSubcommand(args) : undefined,
        callBytes: num(tc?.args_bytes) ?? payloadBytes(args),
      });
    });
    ops.push({ kind: 'agy_planner', calls });
    return ops;
  }
  if (upperType === 'GENERIC') {
    const resultBytes = num(obj.untruncated_content_bytes)
      ?? num(obj.untruncated_bytes)
      ?? payloadBytes(obj.content);
    ops.push({ kind: 'agy_generic', resultBytes });
    return ops;
  }
  if (upperType === 'USER_INPUT') {
    ops.push({ kind: 'agy_reset' });
    return ops;
  }

  // 2b. Antigravity ACP JSON-RPC session/update (tool_call / tool_call_update)
  if (method === 'session/update') {
    const update = record(record(obj.params)?.update);
    const kind = text(update?.sessionUpdate);
    if (kind === 'tool_call' || kind === 'tool_call_update') {
      const id = text(update?.toolCallId) || text(update?.id) || `acp-${frame.frameSeq}`;
      const rawName = text(record(update?.rawInput)?.name) || text(update?.title) || text(update?.kind);
      const rawInput = update?.rawInput;
      const rawOutput = update?.rawOutput ?? update?.content;
      const status = text(update?.status).toLowerCase();
      const completed = status === 'completed' || status === 'failed' || status === 'error';
      ops.push({
        kind: 'call',
        id,
        name: rawName || undefined,
        sub: rawName && isShellTool(rawName) ? extractShellSubcommand(rawInput) : undefined,
        callBytes: rawInput !== undefined ? payloadBytes(rawInput) : undefined,
        resultBytes: completed || rawOutput !== undefined
          ? (num(update?.untruncated_bytes) ?? payloadBytes(rawOutput))
          : undefined,
        completed,
      });
    }
    return ops;
  }

  // 3. Claude stream-json & PTY JSONL transcript messages
  if (type === 'assistant' || type === 'user') {
    const blocks = record(obj.message)?.content;
    if (Array.isArray(blocks)) {
      const toolResultBlocks = blocks.filter((b) => record(b)?.type === 'tool_result');
      for (const block of blocks) {
        const item = record(block);
        if (!item) continue;
        if (item.type === 'tool_use' && text(item.id)) {
          const name = text(item.name);
          ops.push({
            kind: 'call',
            id: text(item.id),
            name,
            sub: isShellTool(name) ? extractShellSubcommand(item.input) : undefined,
            callBytes: num(item.untruncated_bytes) ?? payloadBytes(item.input),
          });
        } else if (item.type === 'tool_result' && text(item.tool_use_id)) {
          const direct = num(item.untruncated_bytes) ?? payloadBytes(item.content);
          const fallback = direct === 0 && toolResultBlocks.length === 1
            ? (num(obj.untruncated_bytes) ?? payloadBytes(obj.toolUseResult))
            : 0;
          ops.push({
            kind: 'call',
            id: text(item.tool_use_id),
            resultBytes: direct || fallback,
            completed: true,
          });
        }
      }
    }
    return ops;
  }

  // 4. Claude PTY hook frames (snake_case hook_event_name with top-level tool_name)
  if (hookEvent === 'PreToolUse' || hookEvent === 'PostToolUse' || hookEvent === 'PostToolUseFailure') {
    const name = text(obj.tool_name) || text(obj.toolName);
    if (!name) return ops;
    const id = text(obj.tool_use_id) || text(obj.toolUseId) || text(obj.id) || `claude-hook-${frame.frameSeq}`;
    const input = obj.tool_input ?? obj.toolInput;
    const completed = hookEvent !== 'PreToolUse';
    const response = obj.tool_response ?? obj.toolResponse ?? obj.error;
    ops.push({
      kind: 'call',
      id,
      name,
      sub: isShellTool(name) ? extractShellSubcommand(input) : undefined,
      callBytes: payloadBytes(input),
      resultBytes: completed ? (num(obj.untruncated_bytes) ?? payloadBytes(response)) : undefined,
      completed,
    });
    return ops;
  }

  // 5. OMP RPC events (tool_execution_start/end and message_end)
  if (type === 'tool_execution_start' || type === 'tool_execution_end') {
    const id = text(obj.toolCallId) || text(obj.callId) || text(obj.id) || `omp-${frame.frameSeq}`;
    const name = text(obj.toolName) || text(obj.name);
    const args = obj.args ?? obj.arguments ?? obj.input;
    const completed = type === 'tool_execution_end';
    ops.push({
      kind: 'call',
      id,
      name: name || undefined,
      sub: name && isShellTool(name) ? extractShellSubcommand(args) : undefined,
      callBytes: args !== undefined ? payloadBytes(args) : undefined,
      resultBytes: completed
        ? (num(obj.untruncated_bytes) ?? payloadBytes(obj.result ?? obj.output ?? obj.error))
        : undefined,
      completed,
    });
    return ops;
  }
  if (type === 'message_end') {
    const message = record(obj.message);
    if (!message) return ops;
    const role = text(message.role).toLowerCase();
    if (role === 'assistant' && Array.isArray(message.content)) {
      for (const block of message.content) {
        const item = record(block);
        if (!item) continue;
        const btype = text(item.type);
        if ((btype === 'toolCall' || btype === 'tool_use') && text(item.id)) {
          const name = text(item.name);
          const args = item.arguments ?? item.input;
          ops.push({
            kind: 'call',
            id: text(item.id),
            name,
            sub: isShellTool(name) ? extractShellSubcommand(args) : undefined,
            callBytes: payloadBytes(args),
          });
        }
      }
    } else if (role === 'toolresult' || role === 'tool') {
      const id = text(message.toolCallId) || text(message.tool_use_id) || text(message.id) || `omp-msg-${frame.frameSeq}`;
      const name = text(message.toolName) || text(message.name);
      ops.push({
        kind: 'call',
        id,
        name: name || undefined,
        resultBytes: num(message.untruncated_bytes) ?? num(obj.untruncated_bytes) ?? payloadBytes(message.content),
        completed: true,
      });
    }
    return ops;
  }

  // 6. Antigravity pipe-mode step_update events
  if (obj.event === 'step_update') {
    const step = record(obj.step_update);
    if (step?.step_type === 'tool' && ['completed', 'done', 'failed', 'error'].includes(text(step.state).toLowerCase())) {
      const info = record(step.tool_info);
      const name = text(step.tool_name) || text(info?.name);
      if (!name) return ops;
      const params = info?.parameters ?? info?.args;
      const result = step.result ?? info?.result ?? step.output;
      ops.push({
        kind: 'call',
        id: step.step_index !== undefined ? `agy-step-${String(step.step_index)}` : `agy-step-frame-${frame.frameSeq}`,
        name,
        sub: isShellTool(name) ? extractShellSubcommand(params) : undefined,
        callBytes: payloadBytes(params),
        resultBytes: num(step.untruncated_bytes) ?? payloadBytes(result),
        completed: true,
      });
    }
  }

  return ops;
}

interface CallRecord {
  name: string;
  sub?: string;
  callBytes: number;
  resultBytes: number;
  completed: boolean;
}

function groupToolShares(
  totals: Map<string, { callBytes: number; resultBytes: number; calls: number }>,
): ToolUsageShare[] {
  const sorted = [...totals.entries()].sort(([a, x], [b, y]) => (
    (y.callBytes + y.resultBytes) - (x.callBytes + x.resultBytes) || a.localeCompare(b)
  ));
  const totalBytes = sorted.reduce((sum, [, agg]) => sum + agg.callBytes + agg.resultBytes, 0);
  if (totalBytes <= 0) return [];

  const grouped: [string | null, { callBytes: number; resultBytes: number; calls: number }][] = sorted.slice(0, 5);
  if (sorted.length > 5) {
    const tail = sorted.slice(5).reduce(
      (acc, [, agg]) => ({
        callBytes: acc.callBytes + agg.callBytes,
        resultBytes: acc.resultBytes + agg.resultBytes,
        calls: acc.calls + agg.calls,
      }),
      { callBytes: 0, resultBytes: 0, calls: 0 },
    );
    grouped.push([null, tail]);
  }

  return grouped.map(([name, agg]) => {
    const bytes = agg.callBytes + agg.resultBytes;
    return {
      name,
      percent: (bytes / totalBytes) * 100,
      bytes,
      callBytes: agg.callBytes,
      resultBytes: agg.resultBytes,
      estimatedTokens: estimateTokensFromBytes(bytes),
      callTokens: estimateTokensFromBytes(agg.callBytes),
      resultTokens: estimateTokensFromBytes(agg.resultBytes),
      calls: agg.calls,
    };
  });
}

/**
 * Formats structured per-tool call/result usage reported directly by the worker on `run.usage.toolUsage`.
 */
export function toolSharesFromUsage(entries: readonly RunToolUsageEntry[] | undefined): ToolUsageShare[] {
  if (!entries?.length) return [];
  const totals = new Map<string, { callBytes: number; resultBytes: number; calls: number }>();
  for (const entry of entries) {
    const name = entry.name.trim();
    const callBytes = Number.isFinite(entry.callBytes) && entry.callBytes > 0 ? entry.callBytes : 0;
    const resultBytes = Number.isFinite(entry.resultBytes) && entry.resultBytes > 0 ? entry.resultBytes : 0;
    const calls = Number.isFinite(entry.calls) && entry.calls > 0 ? Math.round(entry.calls) : 0;
    if (!name || calls <= 0 || (callBytes + resultBytes) <= 0) continue;
    const prev = totals.get(name) ?? { callBytes: 0, resultBytes: 0, calls: 0 };
    totals.set(name, {
      callBytes: prev.callBytes + callBytes,
      resultBytes: prev.resultBytes + resultBytes,
      calls: prev.calls + calls,
    });
  }
  return groupToolShares(totals);
}

/**
 * Estimates per-tool token usage from captured tool call arguments and results across
 * Codex, Claude, Antigravity (PTY & pipe), and OMP frames. Used as fallback for historical runs
 * without structured `run.usage.toolUsage`. Never infers from call frequency.
 */
export function toolResultShares(frames: readonly ThreadRunFrame[]): ToolUsageShare[] {
  const calls = new Map<string, CallRecord>();
  const deltaBytes = new Map<string, number>();
  let pendingAgyQueue: string[] = [];

  for (const frame of frames) {
    for (const op of parseFrameOps(frame)) {
      if (op.kind === 'delta') {
        deltaBytes.set(op.id, (deltaBytes.get(op.id) ?? 0) + op.bytes);
      } else if (op.kind === 'agy_reset') {
        pendingAgyQueue = [];
      } else if (op.kind === 'agy_planner') {
        pendingAgyQueue = [];
        for (const tc of op.calls) {
          const prev = calls.get(tc.id);
          calls.set(tc.id, {
            name: tc.name || prev?.name || '',
            sub: tc.sub ?? prev?.sub,
            callBytes: Math.max(prev?.callBytes ?? 0, tc.callBytes),
            resultBytes: prev?.resultBytes ?? 0,
            completed: prev?.completed ?? false,
          });
          pendingAgyQueue.push(tc.id);
        }
      } else if (op.kind === 'agy_generic') {
        const id = pendingAgyQueue.shift();
        if (!id) continue;
        const prev = calls.get(id);
        if (!prev) continue;
        calls.set(id, {
          ...prev,
          resultBytes: Math.max(prev.resultBytes, op.resultBytes),
          completed: true,
        });
      } else {
        const prev = calls.get(op.id);
        const fallbackDelta = op.completed && (op.resultBytes ?? 0) === 0 ? (deltaBytes.get(op.id) ?? 0) : 0;
        const nextResult = Math.max(prev?.resultBytes ?? 0, op.resultBytes ?? 0, fallbackDelta);
        calls.set(op.id, {
          name: op.name || prev?.name || '',
          sub: op.sub ?? prev?.sub,
          callBytes: Math.max(prev?.callBytes ?? 0, op.callBytes ?? 0),
          resultBytes: nextResult,
          completed: Boolean(prev?.completed || op.completed),
        });
      }
    }
  }

  const completedCalls = [...calls.values()].filter(
    (c) => c.completed && c.name && (c.callBytes + c.resultBytes) > 0,
  );
  if (!completedCalls.length) return [];

  const distinctTools = new Set(completedCalls.map((c) => c.name));
  let splitShellBySubcommand = false;
  if (distinctTools.size === 1) {
    const onlyTool = completedCalls[0]!.name;
    if (isShellTool(onlyTool)) {
      const subs = new Set(completedCalls.map((c) => c.sub).filter((s): s is string => Boolean(s)));
      splitShellBySubcommand = subs.size >= 2;
    }
  }

  const totals = new Map<string, { callBytes: number; resultBytes: number; calls: number }>();
  for (const call of completedCalls) {
    const bucketKey = splitShellBySubcommand ? `${call.name} (${call.sub ?? 'other'})` : call.name;
    const prev = totals.get(bucketKey) ?? { callBytes: 0, resultBytes: 0, calls: 0 };
    totals.set(bucketKey, {
      callBytes: prev.callBytes + call.callBytes,
      resultBytes: prev.resultBytes + call.resultBytes,
      calls: prev.calls + 1,
    });
  }

  return groupToolShares(totals);
}
