import {
  matchesThreadIdentity, type ExecutionGateHold, type Identity, type RunToolEvent, type RunUsageMetrics, type Thread,
  type ThreadEventItem, type ThreadPostItem, type ThreadRunFrame, type ThreadRunItem,
} from '../types/models';
import { formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions } from './identityPrettifier';
import { formatLocalTime } from './localTime';
import { buildRedditCommentTree, type RedditCommentNode } from './redditTree';
import { computeCacheHitPct, computeRunTimings, formatDurationMs, promptTokens, safeTimestampDeltaMs } from './runMetrics';

export type InspectorPresentation = 'session-log' | 'chat-node';
export interface DevtoolsChatTarget { postSeq?: number; runId?: string; holdId?: string; eventId?: string; }
export interface InspectorObjectRef {
  label: string; kind: 'node' | 'turn' | 'step' | 'run' | 'hold' | 'attachment';
  identity: string; targetRowKey?: string; chatTarget?: DevtoolsChatTarget; data: unknown;
}
export interface InspectorRowRecord {
  key: string; indexLabel: string; type: string; location: string; time: string; summary: string;
  collapsedSummary?: string; depth: number; parentKey: string | null; defaultCollapsed: boolean;
  hasChildren: boolean; chatTarget?: DevtoolsChatTarget; references: InspectorObjectRef[]; value: Record<string, unknown>;
}
export interface VisibleInspectorRow { row: InspectorRowRecord; isContextOnly: boolean; }
export interface FilteredInspectorResult {
  visibleRows: VisibleInspectorRow[]; matchCount: number; matchedKeys: Set<string>; contextKeys: Set<string>;
}
export interface ParsedHarnessFrame { type: string; summary: string; parsed: unknown; }

const EVENT_TYPE_MAP: Record<RunToolEvent['kind'], string> = {
  thought: 'block/thought', response: 'block/response', tool: 'tool/call', blob: 'blob/io',
};
const STATUS_TOKEN_MAP: Record<string, string> = {
  completed: 'ok', running: 'running', failed: 'error', cancelled: 'aborted',
};
const METHOD_TYPE_MAP: Record<string, string> = {
  'turn/started': 'harness/init', 'thread/started': 'harness/init', agent_start: 'harness/init', turn_start: 'harness/init',
  'turn/completed': 'harness/result', agent_end: 'harness/result', turn_end: 'harness/result', btw_end: 'harness/result',
  message_start: 'harness/response', message_end: 'harness/response',
};

const asObj = (v: unknown): Record<string, unknown> | null =>
  v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
const asStr = (v: unknown): string => (typeof v === 'string' ? v : '');

function compactPreview(raw: string, maxLen = 96): string {
  const cleaned = prettifyPlainTextMentions(raw, { mode: 'name-only' }).replace(/\s+/g, ' ').trim();
  return !cleaned ? '—' : cleaned.length <= maxLen ? cleaned : `${cleaned.slice(0, maxLen - 1)}…`;
}

export function buildRunMeta(run: ThreadRunItem) {
  return {
    runId: run.runId, turnId: run.turnId ?? null, attemptId: run.attemptId ?? null, status: run.status,
    deliveryStage: run.deliveryStage ?? null, turnStatus: run.turnStatus ?? null, attemptStatus: run.attemptStatus ?? null,
    workerId: run.workerId ?? null, harness: run.harness ?? null, sessionId: run.sessionId ?? null,
    lastCheckpointSeq: run.lastCheckpointSeq ?? null, lastFrameSeq: run.lastFrameSeq ?? null,
    startedAt: run.startedAt, claimedAt: run.claimedAt ?? null, finishedAt: run.finishedAt ?? null,
    leaseExpiresAt: run.leaseExpiresAt ?? null, cancelRequestedAt: run.cancelRequestedAt ?? null,
  };
}

function formatRunSummary(run: ThreadRunItem, includeWorker = false): string {
  const stage = run.deliveryStage ? ` · stage:${run.deliveryStage}` : '';
  const worker = includeWorker && (run.workerId || run.harness) ? ` · ${[run.harness, run.workerId].filter(Boolean).join('@')}` : '';
  const framesTotal = run.lastFrameSeq ?? run.rawFrames?.length ?? 0;
  return compactPreview(
    `${formatVisibleAddress(run.agent)} · ${STATUS_TOKEN_MAP[run.status] ?? run.status}${stage}${worker} · ${run.duration}${framesTotal > 0 ? ` · ${framesTotal} frames` : ''}`,
  );
}

type RowOpts = Partial<
  Pick<InspectorRowRecord, 'collapsedSummary' | 'depth' | 'parentKey' | 'defaultCollapsed' | 'chatTarget' | 'references'>
>;

function createRowCollector() {
  const rows: InspectorRowRecord[] = [];
  let seq = 1;
  return {
    push(key: string, type: string, location: string, time: string, summary: string, value: Record<string, unknown>, opts?: RowOpts) {
      rows.push({
        key, indexLabel: `#${seq++}`, type, location, time: formatLocalTime(time), summary,
        collapsedSummary: opts?.collapsedSummary, depth: opts?.depth ?? 0, parentKey: opts?.parentKey ?? null,
        defaultCollapsed: opts?.defaultCollapsed ?? false, hasChildren: false,
        chatTarget: opts?.chatTarget, references: opts?.references ?? [], value,
      });
    },
    finalize(validateRefs = false): InspectorRowRecord[] {
      const parents = new Set<string>();
      for (const r of rows) if (r.parentKey) parents.add(r.parentKey);
      for (const r of rows) r.hasChildren = parents.has(r.key);
      if (validateRefs) {
        const allKeys = new Set(rows.map((r) => r.key));
        for (const r of rows) r.references = r.references.filter((ref) => !ref.targetRowKey || allKeys.has(ref.targetRowKey));
      }
      return rows;
    },
  };
}

export function parseHarnessFrame(frame: ThreadRunFrame): ParsedHarnessFrame {
  const trimmed = frame.rawJson.trim();
  if (!trimmed) return { type: 'harness/frame', summary: '(empty frame)', parsed: null };
  let obj: Record<string, unknown> | null = null;
  if (trimmed.startsWith('{')) {
    try { obj = asObj(JSON.parse(trimmed)); } catch { obj = null; }
  }
  if (!obj) return { type: 'harness/text', summary: compactPreview(trimmed), parsed: frame.rawJson };

  const evName = asStr(obj.event).trim().toLowerCase();
  if (evName === 'init') {
    const initObj = asObj(obj.init);
    const convId = asStr(obj.conversation_id) || asStr(initObj?.conversation_id);
    const cwd = asStr(initObj?.cwd);
    return { type: 'harness/init', summary: compactPreview(`session ${convId ? convId.slice(0, 8) : 'started'}${cwd ? ` · cwd ${cwd}` : ''}`), parsed: obj };
  }

  if (evName === 'step_update') {
    const su = asObj(obj.step_update) ?? {};
    const stepType = asStr(su.step_type) || 'step';
    const state = asStr(su.state);
    const stepIndex = typeof su.step_index === 'number' ? `#${su.step_index}` : '';
    const durSec = typeof su.duration_seconds === 'number' ? ` · ${su.duration_seconds.toFixed(2)}s` : '';

    if (stepType === 'tool') {
      const toolName = asStr(su.tool_name) || asStr(asObj(su.tool_info)?.name) || 'tool';
      return { type: 'harness/tool', summary: compactPreview(`${toolName} [${state || 'active'}] ${stepIndex}${durSec}`), parsed: obj };
    }
    if (stepType === 'thought' || stepType === 'thinking' || stepType === 'reasoning') {
      const text = asStr(su.thought) || asStr(su.response) || asStr(su.text);
      return { type: 'harness/thought', summary: compactPreview(`[${state || 'step'}] ${stepIndex}${durSec}${text ? ` · ${text}` : ''}`), parsed: obj };
    }
    if (stepType === 'agent_response' || stepType === 'assistant_message') {
      const resp = asStr(su.response) || asStr(su.text);
      const usageObj = asObj(su.usage);
      const outTok = typeof usageObj?.output_tokens === 'number' ? ` (${usageObj.output_tokens} out)` : '';
      return { type: 'harness/response', summary: compactPreview(`[${state || 'step'}] ${stepIndex}${outTok}${durSec}${resp ? ` · ${resp}` : ''}`), parsed: obj };
    }
    if (stepType === 'user_input' || stepType === 'system_message') {
      return { type: stepType === 'user_input' ? 'harness/input' : 'harness/system', summary: compactPreview(`${stepType} [${state || 'done'}] ${stepIndex}${durSec}`), parsed: obj };
    }
    return { type: `harness/${stepType}`, summary: compactPreview(`${stepType} [${state || 'step'}] ${stepIndex}${durSec}`), parsed: obj };
  }

  if (evName === 'result') {
    const resObj = asObj(obj.result) ?? {};
    const preview = asStr(resObj.response) || asStr(resObj.error);
    return { type: 'harness/result', summary: compactPreview(`[${asStr(resObj.status) || 'done'}]${preview ? ` · ${preview}` : ''}`), parsed: obj };
  }

  const hookEvent = asStr(obj.hookEventName) || asStr(obj.hook_event_name);
  if (hookEvent) {
    const toolObj = asObj(obj.toolCall) ?? asObj(obj.tool_call);
    const toolName = asStr(toolObj?.name) || asStr(obj.tool_name) || asStr(obj.toolName);
    if (hookEvent === 'SessionStart') {
      return { type: 'harness/init', summary: compactPreview(`hook ${hookEvent}`), parsed: obj };
    }
    if (hookEvent === 'UserPromptSubmit' || hookEvent === 'PreInvocation') {
      return { type: 'harness/input', summary: compactPreview(`hook ${hookEvent}`), parsed: obj };
    }
    if (hookEvent === 'PreToolUse' || hookEvent === 'PostToolUse' || hookEvent === 'PostToolUseFailure') {
      return { type: 'harness/tool', summary: compactPreview(`${hookEvent}${toolName ? ` (${toolName})` : ''}`), parsed: obj };
    }
    if (hookEvent === 'PostInvocation' || hookEvent === 'Stop' || hookEvent === 'SessionEnd') {
      const reason = asStr(obj.terminationReason) || asStr(obj.termination_reason);
      return { type: 'harness/result', summary: compactPreview(`${hookEvent}${reason ? ` · ${reason}` : ''}`), parsed: obj };
    }
  }

  const transcriptType = (asStr(obj.type) || asStr(obj.step_type)).toUpperCase();
  if (transcriptType === 'PLANNER_RESPONSE') {
    const stepIdx = typeof obj.step_index === 'number' ? `#${obj.step_index}` : '';
    const tcs = Array.isArray(obj.tool_calls) ? obj.tool_calls : Array.isArray(obj.toolCalls) ? obj.toolCalls : [];
    const outTok = typeof obj.output_tokens === 'number' ? ` (${obj.output_tokens} out)` : '';
    if (tcs.length > 0) {
      const names = tcs.map((c) => asStr(asObj(c)?.name)).filter(Boolean).join(', ');
      return { type: 'harness/tool', summary: compactPreview(`tool calls ${stepIdx}${outTok}${names ? ` · ${names}` : ''}`), parsed: obj };
    }
    const content = asStr(obj.content);
    if (content) {
      return { type: 'harness/response', summary: compactPreview(`${stepIdx}${outTok} · ${content}`), parsed: obj };
    }
    const thinking = asStr(obj.thinking) || asStr(obj.thought);
    return { type: 'harness/thought', summary: compactPreview(`${stepIdx}${outTok}${thinking ? ` · ${thinking}` : ''}`), parsed: obj };
  }
  if (transcriptType === 'GENERIC') {
    const stepIdx = typeof obj.step_index === 'number' ? `#${obj.step_index}` : '';
    const fullBytes = typeof obj.untruncated_content_bytes === 'number' ? ` · ${obj.untruncated_content_bytes}B` : '';
    const content = asStr(obj.content);
    return { type: 'harness/tool', summary: compactPreview(`tool output ${stepIdx}${fullBytes}${content ? ` · ${content}` : ''}`), parsed: obj };
  }
  if (transcriptType === 'USER_INPUT') {
    return { type: 'harness/input', summary: compactPreview(asStr(obj.content) || 'USER_INPUT'), parsed: obj };
  }

  const methodOrType = asStr(obj.method) || asStr(obj.type) || evName;
  if (methodOrType) {
    const lower = methodOrType.toLowerCase();
    const params = asObj(obj.params) ?? obj;
    if (METHOD_TYPE_MAP[lower]) return { type: METHOD_TYPE_MAP[lower], summary: compactPreview(methodOrType), parsed: obj };
    if (lower === 'tool_execution_start' || lower === 'tool_execution_end') {
      return { type: 'harness/tool', summary: compactPreview(`${methodOrType} (${asStr(obj.toolName) || asStr(obj.name) || 'tool'})`), parsed: obj };
    }
    if (lower === 'message_update' || lower === 'btw_delta' || lower.endsWith('/delta') || lower.includes('delta')) {
      const deltaText = asStr(params.delta) || asStr(obj.delta) || asStr(asObj(obj.assistantMessageEvent)?.delta);
      return { type: 'harness/delta', summary: compactPreview(`${methodOrType}${deltaText ? ` · ${deltaText}` : ''}`), parsed: obj };
    }
    if (lower.startsWith('item/')) {
      const itemType = asStr(asObj(params.item)?.type);
      const mapped = itemType.includes('command') || itemType.includes('tool') || itemType.includes('mcp')
        ? 'harness/tool' : itemType.includes('reason') ? 'harness/thought'
        : itemType.includes('agent') || itemType.includes('message') ? 'harness/response' : `harness/${itemType || 'item'}`;
      return { type: mapped, summary: compactPreview(`${methodOrType}${itemType ? ` (${itemType})` : ''}`), parsed: obj };
    }
    return { type: `harness/${methodOrType}`, summary: compactPreview(methodOrType), parsed: obj };
  }
  return { type: 'harness/frame', summary: compactPreview(trimmed), parsed: obj };
}

/** Builds the Raw Session Log row hierarchy for thread & harness diagnostics. */
export function buildSessionLogRows(thread: Thread, executionHolds: ExecutionGateHold[]): InspectorRowRecord[] {
  const col = createRowCollector();
  const postsBySeq = new Map<number, ThreadPostItem>();
  const runsByTriggerSeq = new Map<number, ThreadRunItem[]>();
  const holdsByRunId = new Map<string, ExecutionGateHold[]>();
  const holdsByTriggerSeq = new Map<number, ExecutionGateHold[]>();
  const accountedRunIds = new Set<string>(), accountedHoldIds = new Set<string>(), accountedPostSeqs = new Set<number>();

  for (const item of thread.items) {
    if (item.type === 'post') postsBySeq.set(item.seq, item);
    else if (item.type === 'run') {
      const bucket = runsByTriggerSeq.get(item.triggeredBySeq) ?? [];
      bucket.push(item);
      runsByTriggerSeq.set(item.triggeredBySeq, bucket);
    }
  }
  for (const hold of executionHolds) {
    if (hold.threadId !== thread.id) continue;
    if (hold.runId) (holdsByRunId.get(hold.runId) ?? (holdsByRunId.set(hold.runId, []), holdsByRunId.get(hold.runId)!)).push(hold);
    (holdsByTriggerSeq.get(hold.triggerPostSeq) ?? (holdsByTriggerSeq.set(hold.triggerPostSeq, []), holdsByTriggerSeq.get(hold.triggerPostSeq)!)).push(hold);
  }

  const maxTriggerSeq = Math.max(...Array.from(runsByTriggerSeq.keys()), 0);
  const pushHold = (hold: ExecutionGateHold, location: string, depth: number, parentKey: string) => {
    accountedHoldIds.add(hold.id);
    col.push(`log:hold:${hold.id}`, 'gate/hold', location, hold.createdAt,
      compactPreview(`${formatVisibleAddress(hold.requesterAddress)} → ${formatVisibleAddress(hold.targetAddress)} [${hold.status}] · ${hold.payloadPreview || hold.reason}`),
      { ...hold }, { depth, parentKey, chatTarget: { holdId: hold.id, postSeq: hold.triggerPostSeq } });
  };
  const postVal = (p: ThreadPostItem, withCreated = false) => ({
    seq: p.seq, author: p.author, inReplyTo: p.inReplyTo, mentions: p.mentions, attachments: p.attachments, body: p.body,
    ...(withCreated ? { createdAt: p.createdAt } : {}),
  });

  let turnCounter = 0;
  for (const item of thread.items) {
    if (item.type === 'event') {
      col.push(`log:event:${item.id}`, 'thread/event', '-', item.createdAt,
        compactPreview(`${formatVisibleAddress(item.actor)} · ${item.action}${item.detail ? ` — ${item.detail}` : ''}`),
        { id: item.id, actor: item.actor, action: item.action, detail: item.detail ?? null, createdAt: item.createdAt },
        { chatTarget: { eventId: item.id } });
      continue;
    }
    if (item.type === 'run') {
      if (!postsBySeq.has(item.triggeredBySeq) && !accountedRunIds.has(item.runId)) {
        accountedRunIds.add(item.runId);
        turnCounter += 1;
        col.push(`log:orphan-run:${item.runId}`, 'step/orphan', `T${turnCounter}/S1`, item.startedAt, formatRunSummary(item),
          { ...item }, { defaultCollapsed: item.status !== 'running', chatTarget: { runId: item.runId, postSeq: item.producedPostSeq } });
      }
      continue;
    }

    const post = item;
    if (accountedPostSeqs.has(post.seq)) continue;
    accountedPostSeqs.add(post.seq);
    const postRuns = (runsByTriggerSeq.get(post.seq) ?? []).filter((r) => !accountedRunIds.has(r.runId));
    const postHolds = (holdsByTriggerSeq.get(post.seq) ?? []).filter(
      (h) => !accountedHoldIds.has(h.id) && !(h.runId && postRuns.some((r) => r.runId === h.runId)),
    );

    if (postRuns.length === 0 && postHolds.length === 0) {
      col.push(`log:post:${post.seq}`, post.inReplyTo !== null ? 'chat/reply' : 'chat/post', `P${post.seq}`, post.createdAt,
        compactPreview(`${formatVisibleAddress(post.author)} · ${post.body}`), postVal(post, true), {
          chatTarget: { postSeq: post.seq },
          references: post.inReplyTo !== null ? [{
            label: `#${post.inReplyTo}`, kind: 'node', identity: `#${post.inReplyTo}`,
            targetRowKey: `log:post:${post.inReplyTo}`, chatTarget: { postSeq: post.inReplyTo },
            data: postsBySeq.get(post.inReplyTo) ?? { seq: post.inReplyTo },
          }] : [],
        });
      continue;
    }

    turnCounter += 1;
    const turnLoc = `T${turnCounter}`, turnKey = `log:turn:${turnCounter}`;
    const hasRunningStep = postRuns.some((r) => r.status === 'running');
    const isLatestTurn = post.seq >= maxTriggerSeq;

    col.push(turnKey, 'turn/start', turnLoc, post.createdAt,
      compactPreview(`${formatVisibleAddress(post.author)} · ${postRuns.length} step${postRuns.length === 1 ? '' : 's'} · ${post.body}`),
      { turn: turnCounter, triggerSeq: post.seq, author: post.author, stepCount: postRuns.length, holdCount: postHolds.length, createdAt: post.createdAt },
      { collapsedSummary: compactPreview(`#${post.seq} ${formatVisibleAddress(post.author)} (${postRuns.length} steps)`), defaultCollapsed: !hasRunningStep && !isLatestTurn, chatTarget: { postSeq: post.seq } });

    col.push(`log:post:${post.seq}`, 'user/post', turnLoc, post.createdAt,
      compactPreview(`${formatVisibleAddress(post.author)} · ${post.body}`), postVal(post),
      { depth: 1, parentKey: turnKey, chatTarget: { postSeq: post.seq } });

    postRuns.forEach((run, sIdx) => {
      accountedRunIds.add(run.runId);
      const stepLoc = `${turnLoc}/S${sIdx + 1}`, stepKey = `log:step:${run.runId}`;
      const framesTotal = run.lastFrameSeq ?? run.rawFrames?.length ?? 0;
      const meta = buildRunMeta(run);

      col.push(stepKey, 'step/start', stepLoc, run.startedAt, formatRunSummary(run, true),
        { ...meta, agent: run.agent, triggeredBySeq: run.triggeredBySeq }, {
          collapsedSummary: compactPreview(`${formatVisibleAddress(run.agent)} · ${run.duration} (${framesTotal || run.events.length} events)`),
          depth: 1, parentKey: turnKey, defaultCollapsed: run.status !== 'running' && !isLatestTurn,
          chatTarget: { runId: run.runId, postSeq: run.triggeredBySeq },
        });

      const claimLatencyMs = safeTimestampDeltaMs(run.claimedAt, run.startedAt);
      const firstFrameLatencyMs = safeTimestampDeltaMs(run.rawFrames?.[0]?.createdAt, run.startedAt);
      const totalDurationMs = safeTimestampDeltaMs(run.finishedAt, run.startedAt);
      const traceParts = [
        `[${run.deliveryStage ?? run.turnStatus ?? run.status}]`, `worker=${run.workerId ?? 'unclaimed'}`,
        claimLatencyMs !== null ? `claim=+${claimLatencyMs}ms` : null,
        firstFrameLatencyMs !== null ? `firstFrame=+${firstFrameLatencyMs}ms` : null,
        typeof run.lastCheckpointSeq === 'number' ? `chk=${run.lastCheckpointSeq}` : null,
        `frames=${run.rawFrames?.length ?? 0}/${framesTotal}`,
      ].filter(Boolean);

      col.push(`log:trace:${run.runId}`, 'trace/lifecycle', stepLoc, run.claimedAt ?? run.startedAt,
        compactPreview(traceParts.join(' · ')),
        { ...meta, loadedFramesCount: run.rawFrames?.length ?? 0, claimLatencyMs, firstFrameLatencyMs, totalDurationMs },
        { depth: 2, parentKey: stepKey, chatTarget: { runId: run.runId, postSeq: run.triggeredBySeq } });

      for (const frame of run.rawFrames ?? []) {
        const parsedFrame = parseHarnessFrame(frame);
        col.push(`log:frame:${run.runId}:${frame.frameSeq}`, parsedFrame.type, `${stepLoc}#F${frame.frameSeq}`,
          frame.createdAt ?? run.startedAt, compactPreview(`#${frame.frameSeq} ${parsedFrame.summary}`),
          { runId: run.runId, turnId: run.turnId ?? null, attemptId: run.attemptId ?? null, frameSeq: frame.frameSeq, createdAt: frame.createdAt ?? null, parsed: parsedFrame.parsed, rawJson: frame.rawJson },
          { depth: 2, parentKey: stepKey, defaultCollapsed: true, chatTarget: { runId: run.runId, postSeq: run.triggeredBySeq } });
      }

      run.events.forEach((ev, eIdx) => {
        const isThought = ev.kind === 'thought';
        col.push(`log:ev:${run.runId}:${eIdx}`, EVENT_TYPE_MAP[ev.kind], stepLoc, ev.time,
          compactPreview(`${ev.label} · ${ev.detail}`),
          { runId: run.runId, agent: run.agent, eventIndex: eIdx, kind: ev.kind, label: ev.label, detail: ev.detail, time: ev.time, durationMs: ev.durationMs ?? null },
          { collapsedSummary: isThought ? compactPreview(`blockType: reasoning · ${ev.detail}`) : undefined, depth: 2, parentKey: stepKey, defaultCollapsed: isThought && run.status !== 'running', chatTarget: { runId: run.runId } });
      });

      for (const hold of holdsByRunId.get(run.runId) ?? []) pushHold(hold, stepLoc, 2, stepKey);

      if (run.producedPostSeq !== undefined) {
        const produced = postsBySeq.get(run.producedPostSeq);
        if (produced) {
          accountedPostSeqs.add(produced.seq);
          col.push(`log:post:${produced.seq}`, 'assistant/post', stepLoc, produced.createdAt,
            compactPreview(`${formatVisibleAddress(produced.author)} · #${produced.seq} · ${produced.body}`),
            { seq: produced.seq, author: produced.author, inReplyTo: produced.inReplyTo, attachments: produced.attachments, body: produced.body },
            { depth: 2, parentKey: stepKey, chatTarget: { postSeq: produced.seq, runId: run.runId } });
        }
      }

      col.push(`log:step-end:${run.runId}`, 'step/end', stepLoc, run.finishedAt ?? run.startedAt,
        compactPreview(`${STATUS_TOKEN_MAP[run.status] ?? run.status} · ${run.duration} · ${run.summary}`),
        {
          runId: run.runId, turnId: run.turnId ?? null, attemptId: run.attemptId ?? null,
          workerId: run.workerId ?? null, harness: run.harness ?? null,
          lastCheckpointSeq: run.lastCheckpointSeq ?? null, lastFrameSeq: run.lastFrameSeq ?? null,
          status: run.status, duration: run.duration, finishedAt: run.finishedAt ?? null,
          summary: run.summary, usage: run.usage ?? null, producedPostSeq: run.producedPostSeq ?? null,
        },
        { depth: 2, parentKey: stepKey, chatTarget: { runId: run.runId } });
    });

    for (const hold of postHolds) pushHold(hold, turnLoc, 1, turnKey);
    col.push(`log:turn-end:${turnCounter}`, 'turn/end', turnLoc, post.createdAt,
      compactPreview(`${hasRunningStep ? 'running' : 'completed'} · ${postRuns.length} step(s)`),
      { turn: turnCounter, status: hasRunningStep ? 'running' : 'completed', stepIds: postRuns.map((r) => r.runId) },
      { depth: 1, parentKey: turnKey, chatTarget: { postSeq: post.seq } });
  }
  return col.finalize(true);
}

/** Builds the Chat Group / Node hierarchy matching the main thread's Reddit comment tree. */
export function buildChatNodeRows(thread: Thread, executionHolds: ExecutionGateHold[]): InspectorRowRecord[] {
  const tree = buildRedditCommentTree(thread, executionHolds.filter((h) => matchesThreadIdentity(thread, h)));
  const col = createRowCollector();
  const postKey = (seq: number) => `chat:post:${seq}`;

  const pushEvent = (ev: ThreadEventItem, loc: string, depth: number, parentKey: string | null, postSeq?: number) =>
    col.push(`chat:ev:${ev.id}`, 'chat/event', loc, ev.createdAt, compactPreview(`${formatVisibleAddress(ev.actor)} · ${ev.action}`),
      { ...ev }, { depth, parentKey, chatTarget: postSeq !== undefined ? { eventId: ev.id, postSeq } : { eventId: ev.id } });
  const pushHold = (hold: ExecutionGateHold, loc: string, depth: number, parentKey: string | null) =>
    col.push(`chat:hold:${hold.id}`, 'chat/hold', loc, hold.createdAt,
      compactPreview(`${formatVisibleAddress(hold.requesterAddress)} → ${formatVisibleAddress(hold.targetAddress)} [${hold.status}]`),
      { ...hold }, { depth, parentKey, chatTarget: { holdId: hold.id, postSeq: hold.triggerPostSeq } });

  const pushNode = (node: RedditCommentNode, parentKey: string | null, depth: number) => {
    const { post } = node;
    const key = postKey(post.seq), loc = `#${post.seq}`;
    const refs: InspectorObjectRef[] = [];
    if (post.inReplyTo !== null) {
      const parentPost = tree.postsBySeq.get(post.inReplyTo);
      refs.push({
        label: `ReplyTo #${post.inReplyTo}`, kind: 'node', identity: `#${post.inReplyTo}`,
        targetRowKey: parentPost ? postKey(parentPost.seq) : undefined,
        chatTarget: { postSeq: post.inReplyTo }, data: parentPost ?? { seq: post.inReplyTo },
      });
    }
    for (const r of node.runs) refs.push({ label: `Run ${r.runId}`, kind: 'run', identity: r.runId, targetRowKey: `chat:run:${r.runId}`, chatTarget: { runId: r.runId, postSeq: post.seq }, data: r });
    for (const h of node.holds) refs.push({ label: `Gate ${h.id}`, kind: 'hold', identity: h.id, targetRowKey: `chat:hold:${h.id}`, chatTarget: { holdId: h.id, postSeq: h.triggerPostSeq }, data: h });
    for (const att of post.attachments) refs.push({ label: att.name, kind: 'attachment', identity: att.path, data: att });

    col.push(key, post.inReplyTo === null ? 'chat/root' : 'chat/reply', loc, post.createdAt,
      compactPreview(`${formatVisibleAddress(post.author)} · ${post.body}`),
      { seq: post.seq, author: post.author, inReplyTo: post.inReplyTo, mentions: post.mentions, attachmentsCount: post.attachments.length, triggeredRuns: post.triggeredRuns, body: post.body },
      { collapsedSummary: compactPreview(`#${post.seq} · ${node.descendantCount} replies`), depth, parentKey, chatTarget: { postSeq: post.seq }, references: refs });

    for (const run of node.runs) {
      col.push(`chat:run:${run.runId}`, 'chat/run', loc, run.startedAt, formatRunSummary(run), { ...run }, {
        depth: depth + 1, parentKey: key, chatTarget: { runId: run.runId, postSeq: post.seq },
        references: run.producedPostSeq !== undefined ? [{
          label: `Output #${run.producedPostSeq}`, kind: 'node', identity: `#${run.producedPostSeq}`,
          targetRowKey: postKey(run.producedPostSeq), chatTarget: { postSeq: run.producedPostSeq },
          data: tree.postsBySeq.get(run.producedPostSeq) ?? { seq: run.producedPostSeq },
        }] : [],
      });
    }
    for (const hold of node.holds) pushHold(hold, loc, depth + 1, key);
    for (const ev of node.events) pushEvent(ev, loc, depth + 1, key, post.seq);
    for (const child of node.children) pushNode(child, key, depth + 1);
  };

  for (const ev of tree.leadingEvents) pushEvent(ev, '-', 0, null);
  for (const root of tree.roots) pushNode(root, null, 0);
  for (const hold of tree.orphanHolds) pushHold(hold, `#${hold.triggerPostSeq}`, 0, null);
  return col.finalize();
}

const normalizeTypePattern = (query: string) => query.trim().replace(/^\*+|\*+$/g, '').toLowerCase();

/** Case-insensitive containment filter (`*delta*` / `delta`) preserving ancestor context rows. */
export function filterInspectorRows(rows: readonly InspectorRowRecord[], typeQuery: string): FilteredInspectorResult {
  const needle = normalizeTypePattern(typeQuery);
  if (!needle) {
    return { visibleRows: rows.map((row) => ({ row, isContextOnly: false })), matchCount: rows.length, matchedKeys: new Set(rows.map((r) => r.key)), contextKeys: new Set() };
  }
  const byKey = new Map(rows.map((r) => [r.key, r]));
  const matchedKeys = new Set<string>(), contextKeys = new Set<string>();
  for (const row of rows) {
    if (!row.type.toLowerCase().includes(needle)) continue;
    matchedKeys.add(row.key);
    let pKey = row.parentKey;
    while (pKey) {
      if (!matchedKeys.has(pKey)) contextKeys.add(pKey);
      pKey = byKey.get(pKey)?.parentKey ?? null;
    }
  }
  const visibleRows: VisibleInspectorRow[] = [];
  for (const row of rows) {
    if (matchedKeys.has(row.key)) visibleRows.push({ row, isContextOnly: false });
    else if (contextKeys.has(row.key)) visibleRows.push({ row, isContextOnly: true });
  }
  return { visibleRows, matchCount: matchedKeys.size, matchedKeys, contextKeys };
}

export function suggestInspectorTypes(rows: readonly InspectorRowRecord[], draftQuery: string): string[] {
  const counts = new Map<string, number>();
  for (const row of rows) counts.set(row.type, (counts.get(row.type) ?? 0) + 1);
  const needle = normalizeTypePattern(draftQuery);
  return Array.from(counts.keys())
    .filter((type) => (!needle ? true : type.toLowerCase().includes(needle)))
    .sort((a, b) => (counts.get(b) ?? 0) - (counts.get(a) ?? 0) || a.localeCompare(b))
    .slice(0, 14);
}

/** Resolves a DOM pick target (`runId`, `holdId`, `eventId`, `postSeq`) to the most specific row key. */
export function resolvePickedRowKey(rows: readonly InspectorRowRecord[], target: DevtoolsChatTarget): string | null {
  if (target.runId) {
    return (rows.find((r) => r.chatTarget?.runId === target.runId && r.type === 'step/start') ??
      rows.find((r) => r.chatTarget?.runId === target.runId))?.key ?? null;
  }
  if (target.holdId) return rows.find((r) => r.chatTarget?.holdId === target.holdId)?.key ?? null;
  if (target.eventId) return rows.find((r) => r.chatTarget?.eventId === target.eventId)?.key ?? null;
  if (target.postSeq !== undefined) {
    return (rows.find((r) => r.chatTarget?.postSeq === target.postSeq && (r.type.includes('post') || r.type.startsWith('chat/'))) ??
      rows.find((r) => r.chatTarget?.postSeq === target.postSeq))?.key ?? null;
  }
  return null;
}

// ============================================================================
// Runtime Profiler Engine (100% real timestamps, measured durations & usage)
// ============================================================================

export type ProfilerSpanKind = 'run' | 'queue' | 'tool';
export interface ProfilerSpan {
  id: string; kind: ProfilerSpanKind; label: string; startMs: number; endMs: number; durationMs: number; running: boolean; error: boolean;
}
export interface ProfilerLaneItem { span: ProfilerSpan; lane: number; leftPct: number; widthPct: number; }
export interface ProfilerTimelineTick { atMs: number; pct: number; label: string; }
export interface ProfilerToolChip { id: string; name: string; durationMs: number | null; running: boolean; error: boolean; }

export interface ProfilerStep {
  runId: string; stepNum: number; agent: string; agentName: string; model: string | null;
  status: 'ok' | 'running' | 'error' | 'aborted'; startedAt: string;
  wallMs: number | null; claimLatencyMs: number | null; firstFrameLatencyMs: number | null; measuredToolMs: number | null;
  usage: RunUsageMetrics | null;
  contextTokens: number | null; contextDeltaTokens: number | null;
  inputTokens: number | null; cachedTokens: number | null;
  outputTokens: number | null; reasoningTokens: number | null;
  cacheReusePct: number | null; costUsd: number | null;
  laneCount: number; laneItems: ProfilerLaneItem[]; ticks: ProfilerTimelineTick[]; tools: ProfilerToolChip[];
}

export interface ProfilerTurn {
  turnSeq: number; triggerPostSeq: number | null; triggerAuthor: string; triggerPreview: string;
  status: 'ok' | 'running' | 'error' | 'aborted'; wallMs: number | null; stepCount: number; toolCount: number;
  errorCount: number; defaultOpen: boolean; steps: ProfilerStep[];
}

export interface ProfilerNonStepEvent {
  id: string; turnSeq: number | null; kind: 'gate' | 'system'; label: string; detail: string; time: string;
}

export interface ProfilerSnapshot {
  traceComplete: boolean;
  execution: {
    turns: number; steps: number; stepsCompleted: number; stepsRunning: number;
    toolCalls: number; toolErrors: number; stepErrors: number; aborted: number;
  };
  performance: {
    wallMs: number | null;
    measuredToolMs: number | null;
    avgClaimMs: number | null;
    avgFirstFrameMs: number | null;
  };
  tokens: {
    hasUsage: boolean;
    input: number;
    output: number;
    cacheRead: number;
    reasoning: number;
    cacheReusePct: number | null;
    costUsd: number | null;
  };
  turns: ProfilerTurn[];
  nonStepEvents: ProfilerNonStepEvent[];
}

export function formatProfilerMs(ms: number): string {
  return formatDurationMs(ms);
}

/** Packs overlapping real spans onto non-overlapping horizontal lanes with a 4% minimum bar width. */
export function assignProfilerLanes(
  spans: readonly ProfilerSpan[],
  totalWindowMs: number,
): { laneCount: number; items: ProfilerLaneItem[] } {
  if (spans.length === 0) return { laneCount: 0, items: [] };
  const winMs = Math.max(totalWindowMs, 1);
  const sorted = [...spans].sort((a, b) => a.startMs - b.startMs || b.durationMs - a.durationMs);
  const laneEnds: number[] = [], items: ProfilerLaneItem[] = [];
  for (const span of sorted) {
    let lane = laneEnds.findIndex((endMs) => endMs <= span.startMs);
    if (lane === -1) { lane = laneEnds.length; laneEnds.push(span.endMs); }
    else laneEnds[lane] = Math.max(laneEnds[lane]!, span.endMs);
    const leftPct = Math.max(0, Math.min(96, (span.startMs / winMs) * 100));
    items.push({ span, lane, leftPct, widthPct: Math.max(4, Math.min(100 - leftPct, (span.durationMs / winMs) * 100)) });
  }
  return { laneCount: laneEnds.length, items };
}

export function computeTimelineTicks(wallMs: number): ProfilerTimelineTick[] {
  const total = Math.max(wallMs, 100);
  return [1, 2, 3].map((i) => {
    const atMs = Math.round((i / 4) * total);
    return { atMs, pct: i * 25, label: formatDurationMs(atMs) };
  });
}

/** Builds a strictly real Runtime Profiler snapshot using only observed timestamps, durations, and reported usage. */
export function buildProfilerSnapshot(
  thread: Thread,
  identities: Identity[],
  executionHolds: ExecutionGateHold[],
): ProfilerSnapshot {
  const idMap = new Map(identities.map((i) => [i.address, i]));
  const postsBySeq = new Map<number, ThreadPostItem>();
  const threadEvents: ThreadEventItem[] = [], turnOrder: number[] = [];
  const runsByTrigger = new Map<number, ThreadRunItem[]>();

  for (const item of thread.items) {
    if (item.type === 'post') postsBySeq.set(item.seq, item);
    else if (item.type === 'event') threadEvents.push(item);
    else if (item.type === 'run') {
      if (!runsByTrigger.has(item.triggeredBySeq)) {
        runsByTrigger.set(item.triggeredBySeq, []);
        turnOrder.push(item.triggeredBySeq);
      }
      runsByTrigger.get(item.triggeredBySeq)!.push(item);
    }
  }

  const prevStepCtxByAgent = new Map<string, number>();
  const nonStepEvents: ProfilerNonStepEvent[] = [];
  const exec = { turns: 0, steps: 0, stepsCompleted: 0, stepsRunning: 0, toolCalls: 0, toolErrors: 0, stepErrors: 0, aborted: 0 };

  let wallSum = 0, wallCount = 0;
  let toolSum = 0, hasToolMs = false;
  let claimSum = 0, claimCount = 0;
  let firstFrameSum = 0, firstFrameCount = 0;

  let hasUsage = false;
  let cachePrompt = 0, cacheReused = 0;
  let tokInput = 0, tokOutput = 0, tokCacheRead = 0, tokReasoning = 0;
  let costSum = 0, hasCost = false;

  const turns: ProfilerTurn[] = turnOrder.map((triggerSeq, idx) => {
    const turnSeq = idx + 1, triggerPost = postsBySeq.get(triggerSeq), runs = runsByTrigger.get(triggerSeq) ?? [];
    let turnWallMs = 0, turnHasWall = false, turnTools = 0, turnErrors = 0, hasRunning = false, hasAborted = false;

    const steps: ProfilerStep[] = runs.map((run, sIdx) => {
      exec.steps += 1;
      const ident = idMap.get(run.agent);
      const timings = computeRunTimings(run);
      const stepStatus: ProfilerStep['status'] =
        run.status === 'completed' ? 'ok' : run.status === 'running' ? 'running' : run.status === 'cancelled' ? 'aborted' : 'error';
      if (stepStatus === 'ok') exec.stepsCompleted += 1;
      else if (stepStatus === 'running') { exec.stepsRunning += 1; hasRunning = true; }
      else if (stepStatus === 'error') { exec.stepErrors += 1; turnErrors += 1; }
      else { exec.aborted += 1; hasAborted = true; }

      if (timings.wallMs !== null) {
        wallSum += timings.wallMs;
        wallCount += 1;
        turnWallMs += timings.wallMs;
        turnHasWall = true;
      }
      if (timings.claimLatencyMs !== null) {
        claimSum += timings.claimLatencyMs;
        claimCount += 1;
      }
      if (timings.firstFrameLatencyMs !== null) {
        firstFrameSum += timings.firstFrameLatencyMs;
        firstFrameCount += 1;
      }
      if (timings.measuredToolMs !== null) {
        toolSum += timings.measuredToolMs;
        hasToolMs = true;
      }

      const toolEvents = run.events.filter((ev) => ev.kind === 'tool' || ev.kind === 'blob');
      exec.toolCalls += toolEvents.length;
      turnTools += toolEvents.length;

      const spans: ProfilerSpan[] = [];
      if (timings.wallMs !== null && timings.wallMs > 0) {
        spans.push({
          id: `${run.runId}:run`,
          kind: 'run',
          label: `Wall (${formatDurationMs(timings.wallMs)})`,
          startMs: 0,
          endMs: timings.wallMs,
          durationMs: timings.wallMs,
          running: stepStatus === 'running',
          error: stepStatus === 'error',
        });
      }
      if (timings.claimLatencyMs !== null && timings.claimLatencyMs > 0) {
        spans.push({
          id: `${run.runId}:queue`,
          kind: 'queue',
          label: `Queue (${formatDurationMs(timings.claimLatencyMs)})`,
          startMs: 0,
          endMs: timings.claimLatencyMs,
          durationMs: timings.claimLatencyMs,
          running: false,
          error: false,
        });
      }

      let cursorMs = timings.claimLatencyMs ?? 0;
      let maxMeasuredEndMs = timings.wallMs ?? 0;
      const runStartMs = Date.parse(run.startedAt);
      const tools: ProfilerToolChip[] = toolEvents.map((ev, tIdx) => {
        const error = ev.status === 'error';
        if (error) { exec.toolErrors += 1; turnErrors += 1; }
        const running = stepStatus === 'running' && ev.status === 'running';
        const durMs = typeof ev.durationMs === 'number' && Number.isFinite(ev.durationMs) && ev.durationMs > 0
          ? Math.round(ev.durationMs)
          : null;

        if (durMs !== null) {
          const evStartMs = Date.parse(ev.time);
          let startMs: number;
          if (Number.isFinite(runStartMs) && Number.isFinite(evStartMs) && evStartMs >= runStartMs) {
            const rel = Math.round(evStartMs - runStartMs);
            startMs = timings.wallMs !== null ? Math.min(rel, Math.max(0, timings.wallMs - durMs)) : rel;
          } else {
            startMs = cursorMs;
            cursorMs += durMs;
          }
          const endMs = startMs + durMs;
          if (endMs > maxMeasuredEndMs) maxMeasuredEndMs = endMs;
          spans.push({
            id: `${run.runId}:tool:${tIdx}`,
            kind: 'tool',
            label: ev.label,
            startMs,
            endMs,
            durationMs: durMs,
            running,
            error,
          });
        }
        return { id: `${run.runId}:chip:${tIdx}`, name: ev.label, durationMs: durMs, running, error };
      });

      const packed = maxMeasuredEndMs > 0 ? assignProfilerLanes(spans, maxMeasuredEndMs) : { laneCount: 0, items: [] };

      const usage = run.usage ?? null;
      const harness = run.harness ?? ident?.harness;
      const cacheReusePct = usage ? computeCacheHitPct(usage, harness) : null;
      let contextTokens: number | null = null;
      let contextDeltaTokens: number | null = null;
      if (usage) {
        hasUsage = true;
        if (cacheReusePct !== null) {
          cachePrompt += promptTokens(usage, harness)!;
          cacheReused += usage.cachedInputTokens!;
        }
        tokInput += usage.inputTokens ?? 0;
        tokOutput += usage.outputTokens ?? 0;
        tokCacheRead += usage.cachedInputTokens ?? 0;
        tokReasoning += usage.reasoningTokens ?? 0;
        if (typeof usage.costUsd === 'number' && Number.isFinite(usage.costUsd)) {
          costSum += usage.costUsd;
          hasCost = true;
        }
        if (typeof usage.contextUsedTokens === 'number' && Number.isFinite(usage.contextUsedTokens)) {
          contextTokens = usage.contextUsedTokens;
          const prevCtx = prevStepCtxByAgent.get(run.agent);
          contextDeltaTokens = prevCtx !== undefined ? contextTokens - prevCtx : null;
          prevStepCtxByAgent.set(run.agent, contextTokens);
        }
      }

      return {
        runId: run.runId,
        stepNum: sIdx + 1,
        agent: run.agent,
        agentName: ident?.name ?? formatVisibleName(run.agent),
        model: ident?.model ?? null,
        status: stepStatus,
        startedAt: run.startedAt,
        wallMs: timings.wallMs,
        claimLatencyMs: timings.claimLatencyMs,
        firstFrameLatencyMs: timings.firstFrameLatencyMs,
        measuredToolMs: timings.measuredToolMs,
        usage,
        contextTokens,
        contextDeltaTokens,
        inputTokens: usage?.inputTokens ?? null,
        cachedTokens: usage?.cachedInputTokens ?? null,
        outputTokens: usage?.outputTokens ?? null,
        reasoningTokens: usage?.reasoningTokens ?? null,
        cacheReusePct,
        costUsd: usage && typeof usage.costUsd === 'number' ? usage.costUsd : null,
        laneCount: packed.laneCount,
        laneItems: packed.items,
        ticks: maxMeasuredEndMs > 0 ? computeTimelineTicks(maxMeasuredEndMs) : [],
        tools,
      };
    });

    const status: ProfilerTurn['status'] = hasRunning ? 'running' : turnErrors > 0 ? 'error' : hasAborted ? 'aborted' : 'ok';
    return {
      turnSeq,
      triggerPostSeq: triggerPost?.seq ?? null,
      triggerAuthor: formatVisibleAddress(triggerPost?.author ?? runs[0]?.agent ?? thread.starter),
      triggerPreview: triggerPost ? compactPreview(triggerPost.body, 72) : `#${triggerSeq}`,
      status,
      wallMs: turnHasWall ? turnWallMs : null,
      stepCount: steps.length,
      toolCount: turnTools,
      errorCount: turnErrors,
      defaultOpen: status === 'running' || idx === turnOrder.length - 1,
      steps,
    };
  });

  for (const hold of executionHolds) {
    if (hold.threadId !== thread.id) continue;
    nonStepEvents.push({
      id: `gate:${hold.id}`, turnSeq: null, kind: 'gate', label: `gate/${hold.status}`,
      detail: `${formatVisibleAddress(hold.requesterAddress)} → ${formatVisibleAddress(hold.targetAddress)} · ${hold.scope ?? 'local'}`,
      time: formatLocalTime(hold.createdAt),
    });
  }
  for (const ev of threadEvents) {
    nonStepEvents.push({
      id: `ev:${ev.id}`, turnSeq: null, kind: 'system',
      label: prettifyPlainTextMentions(ev.action, { mode: 'name-only' }),
      detail: prettifyPlainTextMentions(ev.detail ?? formatVisibleAddress(ev.actor), { mode: 'name-only' }),
      time: formatLocalTime(ev.createdAt),
    });
  }

  exec.turns = turns.length;

  return {
    traceComplete: exec.stepsRunning === 0,
    execution: exec,
    performance: {
      wallMs: wallCount > 0 ? wallSum : null,
      measuredToolMs: hasToolMs ? toolSum : null,
      avgClaimMs: claimCount > 0 ? Math.round(claimSum / claimCount) : null,
      avgFirstFrameMs: firstFrameCount > 0 ? Math.round(firstFrameSum / firstFrameCount) : null,
    },
    tokens: {
      hasUsage,
      input: tokInput,
      output: tokOutput,
      cacheRead: tokCacheRead,
      reasoning: tokReasoning,
      cacheReusePct: cachePrompt > 0 ? Math.round((cacheReused / cachePrompt) * 100) : null,
      costUsd: hasCost ? costSum : null,
    },
    turns,
    nonStepEvents,
  };
}
