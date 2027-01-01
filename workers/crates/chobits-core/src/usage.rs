//! Per-harness real token/context/cost usage extraction for Chobits workers.
//!
//! Each harness emits different JSON shapes:
//! - Claude (`stream-json`): per-message `assistant.message.usage` (keyed by `message.id`)
//!   plus authoritative turn totals on `result.usage` / `result.total_cost_usd` / `result.modelUsage`.
//! - Codex (app-server JSON-RPC): cumulative `thread/tokenUsage/updated` (`total` + `last` +
//!   `modelContextWindow`), legacy `codex/event/token_count`, and optional `turn/completed.turn.usage`.
//! - Antigravity (`agy`): `step_update.usage` / `result.usage` (accumulated or cumulative).
//! - OMP (`oh-my-pi`): per-assistant `message_end.message.usage` plus optional `turn_end`/`agent_end.usage`.
//!
//! Never fabricates or estimates missing metrics; unreported fields remain `None`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde_json::{Map, Value};

use crate::types::{WorkerRunUsage, WorkerToolUsage};

#[derive(Debug, Clone, Default)]
struct StepUsage {
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
    context_used: Option<u64>,
    context_limit: Option<u64>,
    cost_micros: Option<u64>,
}

#[derive(Debug, Clone, Default)]
struct TrackedToolCall {
    name: String,
    sub: Option<String>,
    call_bytes: u64,
    result_bytes: u64,
    completed: bool,
}

/// Accumulates real usage telemetry and per-tool byte/call counts reported by a harness CLI during
/// a single turn.
#[derive(Debug, Clone, Default)]
pub struct UsageAccumulator {
    claude_steps: BTreeMap<String, StepUsage>,
    claude_anon_seq: usize,
    omp_steps: Vec<StepUsage>,
    agy_steps: Vec<StepUsage>,
    agy_transcript_steps: BTreeMap<u64, StepUsage>,
    agy_transcript_anon_seq: u64,
    tool_calls: BTreeMap<String, TrackedToolCall>,
    agy_pipe_tool_calls: BTreeMap<String, TrackedToolCall>,
    tool_deltas: HashMap<String, u64>,
    pending_agy_queue: VecDeque<String>,
    tool_seq: u64,
    agy_acp_completed: Vec<StepUsage>,
    agy_acp_current: Option<StepUsage>,
    latest: WorkerRunUsage,
    saw_authoritative_result: bool,
}

fn is_binary_block_type(t: &str) -> bool {
    matches!(
        t.trim().to_ascii_lowercase().as_str(),
        "image" | "audio" | "binary" | "video"
    )
}

fn is_envelope_key(k: &str) -> bool {
    matches!(
        k,
        "id" | "type"
            | "tool_use_id"
            | "toolUseId"
            | "toolCallId"
            | "callId"
            | "is_error"
            | "isError"
            | "status"
            | "durationMs"
            | "duration_ms"
            | "untruncated_bytes"
            | "untruncated_content_bytes"
            | "args_bytes"
    )
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "shell" | "bash" | "run_command"
    )
}

fn is_shell_wrapper(tok: &str) -> bool {
    matches!(tok, "sh" | "bash" | "zsh" | "dash" | "fish" | "ash")
}

fn is_cmd_prefix(tok: &str) -> bool {
    matches!(
        tok,
        "env" | "sudo" | "time" | "exec" | "nohup" | "nice" | "command"
    )
}

fn is_trivial_chained(tok: &str) -> bool {
    matches!(
        tok,
        "cd" | "export" | "unset" | "set" | "umask" | "true" | "ulimit"
    )
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((lhs, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = lhs.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn basename_token(raw: &str) -> &str {
    let unquoted = raw.trim_matches(|c| matches!(c, '\'' | '"' | '`'));
    match unquoted.rfind('/') {
        Some(pos) => &unquoted[pos + 1..],
        None => unquoted,
    }
}

fn is_valid_subcommand_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 24
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn extract_command_from_string(raw: &str) -> Option<String> {
    let mut rest = raw.trim();
    if rest.is_empty() {
        return None;
    }
    for _ in 0..4 {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        let mut idx = 0usize;
        while idx < tokens.len()
            && (is_env_assignment(tokens[idx]) || is_cmd_prefix(basename_token(tokens[idx])))
        {
            idx += 1;
        }
        let head = tokens.get(idx).map(|t| basename_token(t)).unwrap_or("");
        if is_trivial_chained(head) {
            let sep_pos = rest
                .find("&&")
                .into_iter()
                .chain(rest.find(';'))
                .chain(rest.find('\n'))
                .min();
            let Some(pos) = sep_pos else {
                break;
            };
            rest = rest[pos..]
                .trim_start_matches(|c| matches!(c, '&' | ';' | '\n' | '\r'))
                .trim();
            continue;
        }
        if head.is_empty() {
            return None;
        }
        let clean = head.trim_end_matches(|c| matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>'));
        return is_valid_subcommand_token(clean).then(|| clean.to_owned());
    }
    None
}

fn is_shell_dash_c_flag(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase()) && rest.contains('c')
}

fn extract_shell_subcommand(raw_command: Option<&Value>) -> Option<String> {
    match raw_command? {
        Value::String(s) => extract_command_from_string(s),
        Value::Array(arr) => {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .collect();
            let first = basename_token(parts.first()?);
            if is_shell_wrapper(first)
                && let Some(flag_idx) = parts
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, p)| is_shell_dash_c_flag(p))
                    .map(|(i, _)| i)
                && let Some(script) = parts.get(flag_idx + 1)
            {
                return extract_command_from_string(script);
            }
            let mut idx = 0usize;
            while idx < parts.len()
                && (is_env_assignment(parts[idx]) || is_cmd_prefix(basename_token(parts[idx])))
            {
                idx += 1;
            }
            let head = parts.get(idx).map(|t| basename_token(t))?;
            is_valid_subcommand_token(head).then(|| head.to_owned())
        }
        Value::Object(obj) => {
            let cmd = obj
                .get("CommandLine")
                .or_else(|| obj.get("command"))
                .or_else(|| obj.get("cmd"));
            extract_shell_subcommand(cmd)
        }
        _ => None,
    }
}

fn join_path(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_owned()
    } else {
        format!("{prefix}.{seg}")
    }
}

fn payload_bytes(
    val: Option<&Value>,
    path: &str,
    truncated: Option<&BTreeMap<String, u64>>,
    depth: usize,
) -> u64 {
    if depth > 8 {
        return 0;
    }
    if !path.is_empty()
        && let Some(orig) = truncated.and_then(|m| m.get(path))
    {
        return *orig;
    }
    let Some(v) = val else {
        return 0;
    };
    match v {
        Value::Null => 0,
        Value::String(s) => s.len() as u64,
        Value::Bool(b) => if *b { 4 } else { 5 },
        Value::Number(n) => n.to_string().len() as u64,
        Value::Array(arr) => {
            let mut total = 0u64;
            for (idx, el) in arr.iter().enumerate() {
                let child_path = join_path(path, &idx.to_string());
                if let Some(item) = el.as_object() {
                    let btype = item
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if is_binary_block_type(&btype) {
                        continue;
                    }
                    if btype == "text"
                        || btype == "inputtext"
                        || item.get("text").is_some_and(Value::is_string)
                    {
                        let text_path = join_path(&child_path, "text");
                        total = total.saturating_add(payload_bytes(
                            item.get("text"),
                            &text_path,
                            truncated,
                            depth + 1,
                        ));
                        continue;
                    }
                }
                total = total.saturating_add(payload_bytes(Some(el), &child_path, truncated, depth + 1));
            }
            total
        }
        Value::Object(obj) => {
            let btype = obj.get("type").and_then(Value::as_str).unwrap_or_default();
            if is_binary_block_type(btype) {
                return 0;
            }
            if let Some(content) = obj.get("content") {
                let content_path = join_path(path, "content");
                return payload_bytes(Some(content), &content_path, truncated, depth + 1);
            }
            let mut total = 0u64;
            for (k, child) in obj {
                if is_envelope_key(k) {
                    continue;
                }
                let child_path = join_path(path, k);
                total = total.saturating_add(payload_bytes(Some(child), &child_path, truncated, depth + 1));
            }
            total
        }
    }
}

fn first_present_with_path<'a>(
    obj: &'a Map<String, Value>,
    base_path: &str,
    keys: &[&str],
) -> Option<(&'a Value, String)> {
    for k in keys {
        if let Some(v) = obj.get(*k)
            && !v.is_null()
        {
            return Some((v, join_path(base_path, k)));
        }
    }
    None
}

fn as_u64(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f.round() as u64)
    })
}

fn first_u64(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = as_u64(obj.get(*k)) {
            return Some(v);
        }
    }
    None
}

fn usd_to_micros(val: Option<&Value>) -> Option<u64> {
    let f = val?.as_f64()?;
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    Some((f * 1_000_000.0).round() as u64)
}

fn first_cost_micros(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(m) = usd_to_micros(Some(v)) {
                return Some(m);
            }
            if let Some(cost_obj) = v.as_object()
                && let Some(m) = usd_to_micros(cost_obj.get("total"))
            {
                return Some(m);
            }
        }
    }
    None
}

fn sum_cached(obj: &Map<String, Value>) -> Option<u64> {
    let direct = first_u64(
        obj,
        &[
            "cached_input_tokens",
            "cachedInputTokens",
            "cache_read_tokens",
            "cacheReadTokens",
        ],
    );
    let read = first_u64(
        obj,
        &[
            "cache_read_input_tokens",
            "cacheRead",
            "cachedReadTokens",
            "cached_read_tokens",
        ],
    );
    let write = first_u64(
        obj,
        &[
            "cache_creation_input_tokens",
            "cacheWrite",
            "cachedWriteTokens",
            "cached_write_tokens",
        ],
    );
    match (direct, read, write) {
        (Some(d), _, _) => Some(d),
        (None, Some(r), Some(w)) => Some(r.saturating_add(w)),
        (None, Some(r), None) => Some(r),
        (None, None, Some(w)) => Some(w),
        (None, None, None) => None,
    }
}

fn parse_usage_object(obj: &Map<String, Value>) -> Option<StepUsage> {
    let input = first_u64(obj, &["input_tokens", "inputTokens", "input"]);
    let cached = sum_cached(obj);
    let output = first_u64(obj, &["output_tokens", "outputTokens", "output"]);
    let reasoning = first_u64(
        obj,
        &[
            "reasoning_output_tokens",
            "reasoningOutputTokens",
            "reasoning_tokens",
            "reasoningTokens",
            "thinking_tokens",
            "thinkingTokens",
            "thoughtTokens",
            "thought_tokens",
            "reasoning",
        ],
    );
    let context_used = first_u64(
        obj,
        &[
            "context_used_tokens",
            "contextUsedTokens",
            "context_tokens",
            "contextTokens",
            "total_tokens",
            "totalTokens",
        ],
    );
    let context_limit = first_u64(
        obj,
        &[
            "context_limit_tokens",
            "contextLimitTokens",
            "context_window",
            "contextWindow",
            "model_context_window",
            "modelContextWindow",
        ],
    );
    let cost_micros = first_cost_micros(obj, &["total_cost_usd", "cost_usd", "costUsd", "cost"]);

    if input.is_none()
        && cached.is_none()
        && output.is_none()
        && reasoning.is_none()
        && context_used.is_none()
        && context_limit.is_none()
        && cost_micros.is_none()
    {
        return None;
    }

    Some(StepUsage {
        input: input.unwrap_or(0),
        cached: cached.unwrap_or(0),
        output: output.unwrap_or(0),
        reasoning: reasoning.unwrap_or(0),
        context_used,
        context_limit,
        cost_micros,
    })
}

fn sum_steps(steps: impl Iterator<Item = StepUsage>, previous: &WorkerRunUsage) -> WorkerRunUsage {
    let mut input = 0u64;
    let mut cached = 0u64;
    let mut output = 0u64;
    let mut reasoning = 0u64;
    let mut has_reasoning = false;
    let mut context_used = previous.context_used_tokens;
    let mut context_limit = previous.context_limit_tokens;
    let mut cost_sum = 0u64;
    let mut has_cost = false;

    for s in steps {
        input = input.saturating_add(s.input);
        cached = cached.saturating_add(s.cached);
        output = output.saturating_add(s.output);
        if s.reasoning > 0 {
            has_reasoning = true;
            reasoning = reasoning.saturating_add(s.reasoning);
        }
        if let Some(cu) = s.context_used {
            context_used = Some(cu);
        }
        if let Some(cl) = s.context_limit {
            context_limit = Some(context_limit.map_or(cl, |prev| prev.max(cl)));
        }
        if let Some(cm) = s.cost_micros {
            has_cost = true;
            cost_sum = cost_sum.saturating_add(cm);
        }
    }

    WorkerRunUsage {
        input_tokens: Some(input),
        cached_input_tokens: (cached > 0).then_some(cached),
        output_tokens: Some(output),
        reasoning_tokens: has_reasoning.then_some(reasoning),
        context_used_tokens: context_used,
        context_limit_tokens: context_limit,
        cost_micros_usd: if has_cost {
            Some(cost_sum)
        } else {
            previous.cost_micros_usd
        },
        tool_usage: previous.tool_usage.clone(),
    }
}

impl UsageAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> Option<WorkerRunUsage> {
        (!self.latest.is_empty()).then(|| self.latest.clone())
    }

    fn next_synthetic_tool_id(&mut self, prefix: &str) -> String {
        self.tool_seq = self.tool_seq.saturating_add(1);
        format!("{prefix}-{}", self.tool_seq)
    }

    fn upsert_tool_call(
        target: &mut BTreeMap<String, TrackedToolCall>,
        id: String,
        name: Option<&str>,
        sub: Option<String>,
        call_bytes: Option<u64>,
        result_bytes: Option<u64>,
        completed: bool,
        delta_fallback: u64,
    ) {
        let entry = target.entry(id).or_default();
        if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            entry.name = n.to_owned();
        }
        if entry.sub.is_none() && sub.is_some() {
            entry.sub = sub;
        }
        if let Some(cb) = call_bytes {
            entry.call_bytes = entry.call_bytes.max(cb);
        }
        let mut next_res = result_bytes.unwrap_or(0);
        if completed && next_res == 0 && delta_fallback > 0 {
            next_res = delta_fallback;
        }
        if next_res > 0 {
            entry.result_bytes = entry.result_bytes.max(next_res);
        }
        if completed {
            entry.completed = true;
        }
    }

    fn compute_tool_usage(&self) -> Option<Vec<WorkerToolUsage>> {
        let source = if self
            .tool_calls
            .values()
            .any(|c| c.completed && !c.name.is_empty() && (c.call_bytes + c.result_bytes) > 0)
        {
            &self.tool_calls
        } else {
            &self.agy_pipe_tool_calls
        };

        let completed: Vec<&TrackedToolCall> = source
            .values()
            .filter(|c| c.completed && !c.name.is_empty() && (c.call_bytes + c.result_bytes) > 0)
            .collect();
        if completed.is_empty() {
            return None;
        }

        let distinct_names: BTreeSet<&str> = completed.iter().map(|c| c.name.as_str()).collect();
        let split_shell = if distinct_names.len() == 1 && is_shell_tool(completed[0].name.as_str())
        {
            let subs: BTreeSet<&str> = completed
                .iter()
                .filter_map(|c| c.sub.as_deref())
                .collect();
            subs.len() >= 2
        } else {
            false
        };

        let mut totals: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
        for call in completed {
            let bucket = if split_shell {
                format!("{} ({})", call.name, call.sub.as_deref().unwrap_or("other"))
            } else {
                call.name.clone()
            };
            let agg = totals.entry(bucket).or_insert((0, 0, 0));
            agg.0 = agg.0.saturating_add(1);
            agg.1 = agg.1.saturating_add(call.call_bytes);
            agg.2 = agg.2.saturating_add(call.result_bytes);
        }

        let mut out: Vec<WorkerToolUsage> = totals
            .into_iter()
            .map(|(name, (calls, call_bytes, result_bytes))| WorkerToolUsage {
                name,
                calls,
                call_bytes,
                result_bytes,
            })
            .collect();
        out.sort_by(|a, b| {
            let total_b = b.call_bytes.saturating_add(b.result_bytes);
            let total_a = a.call_bytes.saturating_add(a.result_bytes);
            total_b.cmp(&total_a).then_with(|| a.name.cmp(&b.name))
        });
        (!out.is_empty()).then_some(out)
    }

    fn refresh_tool_usage(&mut self) -> bool {
        let next = self.compute_tool_usage();
        if self.latest.tool_usage != next {
            self.latest.tool_usage = next;
            true
        } else {
            false
        }
    }

    /// Observe a Claude CLI `stream-json` or PTY transcript event object.
    pub fn observe_claude_event(&mut self, obj: &Map<String, Value>) -> Option<WorkerRunUsage> {
        self.observe_claude_event_with_meta(obj, None)
    }

    /// Observe a Claude CLI `stream-json` event with optional streaming truncation metadata.
    pub fn observe_claude_event_with_meta(
        &mut self,
        obj: &Map<String, Value>,
        truncated: Option<&BTreeMap<String, u64>>,
    ) -> Option<WorkerRunUsage> {
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let mut changed = false;
        match ev_type {
            "assistant" => {
                if let Some(msg) = obj.get("message").and_then(Value::as_object) {
                    if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                        for (idx, block) in blocks.iter().enumerate() {
                            let Some(item) = block.as_object() else {
                                continue;
                            };
                            if item.get("type").and_then(Value::as_str) == Some("tool_use")
                                && let Some(id) = item
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            {
                                let name = item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                let input = item.get("input");
                                let sub = is_shell_tool(name)
                                    .then(|| extract_shell_subcommand(input))
                                    .flatten();
                                let input_path = format!("message.content.{idx}.input");
                                let call_bytes = payload_bytes(input, &input_path, truncated, 0);
                                Self::upsert_tool_call(
                                    &mut self.tool_calls,
                                    id.to_owned(),
                                    Some(name),
                                    sub,
                                    Some(call_bytes),
                                    None,
                                    false,
                                    0,
                                );
                            }
                        }
                    }

                    if !self.saw_authoritative_result
                        && let Some(usage_obj) = msg.get("usage").and_then(Value::as_object)
                        && let Some(mut step) = parse_usage_object(usage_obj)
                    {
                        let prompt_ctx = step.input.saturating_add(step.cached);
                        if prompt_ctx > 0 {
                            step.context_used = Some(prompt_ctx);
                        }
                        let key = msg
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| {
                                self.claude_anon_seq += 1;
                                format!("anon-{}", self.claude_anon_seq)
                            });
                        self.claude_steps.insert(key, step);
                        let out = sum_steps(self.claude_steps.values().cloned(), &self.latest);
                        if !out.is_empty() {
                            self.latest.merge_from(&out);
                            changed = true;
                        }
                    }
                }
            }
            "user" => {
                if let Some(blocks) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    let tool_result_count = blocks
                        .iter()
                        .filter(|b| {
                            b.as_object()
                                .and_then(|o| o.get("type"))
                                .and_then(Value::as_str)
                                == Some("tool_result")
                        })
                        .count();
                    for (idx, block) in blocks.iter().enumerate() {
                        let Some(item) = block.as_object() else {
                            continue;
                        };
                        if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                            continue;
                        }
                        let Some(id) = item
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let content_path = format!("message.content.{idx}.content");
                        let direct =
                            payload_bytes(item.get("content"), &content_path, truncated, 0);
                        let result_bytes = if direct == 0 && tool_result_count == 1 {
                            payload_bytes(obj.get("toolUseResult"), "toolUseResult", truncated, 0)
                        } else {
                            direct
                        };
                        Self::upsert_tool_call(
                            &mut self.tool_calls,
                            id.to_owned(),
                            None,
                            None,
                            None,
                            Some(result_bytes),
                            true,
                            0,
                        );
                    }
                }
            }
            "result" => {
                let mut next = WorkerRunUsage::default();
                if let Some(usage_obj) = obj.get("usage").and_then(Value::as_object) {
                    next.input_tokens = first_u64(usage_obj, &["input_tokens", "inputTokens"]);
                    next.cached_input_tokens = sum_cached(usage_obj);
                    next.output_tokens = first_u64(usage_obj, &["output_tokens", "outputTokens"]);
                    next.reasoning_tokens = first_u64(
                        usage_obj,
                        &["reasoning_tokens", "reasoningTokens", "thinking_tokens"],
                    );
                }
                if let Some(cost) = usd_to_micros(obj.get("total_cost_usd")) {
                    next.cost_micros_usd = Some(cost);
                }
                if let Some(models) = obj.get("modelUsage").and_then(Value::as_object) {
                    let mut max_ctx: Option<u64> = None;
                    let mut mu_input = 0u64;
                    let mut mu_cached = 0u64;
                    let mut mu_output = 0u64;
                    let mut mu_cost = 0u64;
                    let mut saw_mu_tokens = false;
                    let mut saw_mu_cost = false;
                    for val in models.values() {
                        let Some(mo) = val.as_object() else {
                            continue;
                        };
                        if let Some(cw) = first_u64(mo, &["contextWindow", "context_window"]) {
                            max_ctx = Some(max_ctx.map_or(cw, |p| p.max(cw)));
                        }
                        if let Some(i) = first_u64(mo, &["inputTokens", "input_tokens"]) {
                            saw_mu_tokens = true;
                            mu_input = mu_input.saturating_add(i);
                        }
                        if let Some(c) = sum_cached(mo) {
                            saw_mu_tokens = true;
                            mu_cached = mu_cached.saturating_add(c);
                        }
                        if let Some(o) = first_u64(mo, &["outputTokens", "output_tokens"]) {
                            saw_mu_tokens = true;
                            mu_output = mu_output.saturating_add(o);
                        }
                        if let Some(cm) = first_cost_micros(mo, &["costUSD", "cost_usd", "costUsd"])
                        {
                            saw_mu_cost = true;
                            mu_cost = mu_cost.saturating_add(cm);
                        }
                    }
                    if max_ctx.is_some() {
                        next.context_limit_tokens = max_ctx;
                    }
                    if next.input_tokens.is_none() && saw_mu_tokens {
                        next.input_tokens = Some(mu_input);
                        next.cached_input_tokens = (mu_cached > 0).then_some(mu_cached);
                        next.output_tokens = Some(mu_output);
                    }
                    if next.cost_micros_usd.is_none() && saw_mu_cost {
                        next.cost_micros_usd = Some(mu_cost);
                    }
                }
                if !next.is_empty() {
                    self.saw_authoritative_result = true;
                    self.latest.merge_from(&next);
                    changed = true;
                }
            }
            _ => {}
        }
        if self.refresh_tool_usage() {
            changed = true;
        }
        changed.then(|| self.latest.clone())
    }

    /// Observe a Claude PTY hook payload (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`).
    pub fn observe_claude_hook(
        &mut self,
        event_name: &str,
        payload: &Value,
    ) -> Option<WorkerRunUsage> {
        if !matches!(
            event_name,
            "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
        ) {
            return None;
        }
        let obj = payload.as_object()?;
        let name = obj
            .get("tool_name")
            .or_else(|| obj.get("toolName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let id = obj
            .get("tool_use_id")
            .or_else(|| obj.get("toolUseId"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.next_synthetic_tool_id("claude-hook"));
        let input = obj
            .get("tool_input")
            .or_else(|| obj.get("toolInput"))
            .or_else(|| obj.get("input"));
        let sub = is_shell_tool(name)
            .then(|| extract_shell_subcommand(input))
            .flatten();
        let call_bytes = payload_bytes(input, "", None, 0);
        let completed = event_name != "PreToolUse";
        let result_bytes = completed.then(|| {
            let resp = obj
                .get("tool_response")
                .or_else(|| obj.get("toolResponse"))
                .or_else(|| obj.get("error"));
            payload_bytes(resp, "", None, 0)
        });
        Self::upsert_tool_call(
            &mut self.tool_calls,
            id,
            Some(name),
            sub,
            Some(call_bytes),
            result_bytes,
            completed,
            0,
        );
        self.refresh_tool_usage().then(|| self.latest.clone())
    }

    /// Observe a Codex app-server JSON-RPC notification (`method`, `params`).
    pub fn observe_codex_notification(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Option<WorkerRunUsage> {
        self.observe_codex_notification_with_meta(method, params, None)
    }

    /// Observe a Codex app-server JSON-RPC notification with optional streaming truncation metadata.
    pub fn observe_codex_notification_with_meta(
        &mut self,
        method: &str,
        params: &Value,
        truncated: Option<&BTreeMap<String, u64>>,
    ) -> Option<WorkerRunUsage> {
        let p = params.as_object()?;
        if method == "item/commandExecution/outputDelta" || method == "item/fileChange/outputDelta"
        {
            if let Some(id) = p
                .get("itemId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let bytes = payload_bytes(p.get("delta"), "params.delta", truncated, 0);
                if bytes > 0 {
                    let entry = self.tool_deltas.entry(id.to_owned()).or_insert(0);
                    *entry = entry.saturating_add(bytes);
                }
            }
            return None;
        }

        if method == "item/completed" {
            let item = p.get("item").and_then(Value::as_object)?;
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| self.next_synthetic_tool_id("codex"));
            let delta_fallback = self.tool_deltas.get(&id).copied().unwrap_or(0);
            match item_type {
                "commandExecution" => {
                    let cmd = item.get("command");
                    let call_bytes = payload_bytes(cmd, "params.item.command", truncated, 0);
                    let result_bytes = payload_bytes(
                        item.get("aggregatedOutput"),
                        "params.item.aggregatedOutput",
                        truncated,
                        0,
                    );
                    Self::upsert_tool_call(
                        &mut self.tool_calls,
                        id,
                        Some("shell"),
                        extract_shell_subcommand(cmd),
                        Some(call_bytes),
                        Some(result_bytes),
                        true,
                        delta_fallback,
                    );
                }
                "fileChange" => {
                    let (val, path) =
                        first_present_with_path(item, "params.item", &["changes", "path"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "params.item.changes".to_owned()));
                    let call_bytes = payload_bytes(val, &path, truncated, 0);
                    Self::upsert_tool_call(
                        &mut self.tool_calls,
                        id,
                        Some("file_change"),
                        None,
                        Some(call_bytes),
                        Some(0),
                        true,
                        delta_fallback,
                    );
                }
                "webSearch" => {
                    let call_bytes =
                        payload_bytes(item.get("query"), "params.item.query", truncated, 0);
                    let (res_v, res_p) = first_present_with_path(
                        item,
                        "params.item",
                        &["result", "results", "output"],
                    )
                    .map(|(v, p)| (Some(v), p))
                    .unwrap_or((None, "params.item.result".to_owned()));
                    let result_bytes = payload_bytes(res_v, &res_p, truncated, 0);
                    Self::upsert_tool_call(
                        &mut self.tool_calls,
                        id,
                        Some("web_search"),
                        None,
                        Some(call_bytes),
                        Some(result_bytes),
                        true,
                        delta_fallback,
                    );
                }
                "mcpToolCall" => {
                    let server = item.get("server").and_then(Value::as_str).unwrap_or("");
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("");
                    let name = match (server.trim(), tool.trim()) {
                        ("", "") => "mcp_tool".to_owned(),
                        (s, "") => s.to_owned(),
                        ("", t) => t.to_owned(),
                        (s, t) => format!("{s}.{t}"),
                    };
                    let (arg_v, arg_p) =
                        first_present_with_path(item, "params.item", &["arguments", "args"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "params.item.arguments".to_owned()));
                    let (res_v, res_p) =
                        first_present_with_path(item, "params.item", &["result", "error"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "params.item.result".to_owned()));
                    let call_bytes = payload_bytes(arg_v, &arg_p, truncated, 0);
                    let result_bytes = payload_bytes(res_v, &res_p, truncated, 0);
                    Self::upsert_tool_call(
                        &mut self.tool_calls,
                        id,
                        Some(&name),
                        None,
                        Some(call_bytes),
                        Some(result_bytes),
                        true,
                        delta_fallback,
                    );
                }
                "dynamicToolCall" => {
                    let name = item
                        .get("tool")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let (arg_v, arg_p) =
                        first_present_with_path(item, "params.item", &["arguments", "input"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "params.item.arguments".to_owned()));
                    let (res_v, res_p) =
                        first_present_with_path(item, "params.item", &["contentItems", "result"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "params.item.contentItems".to_owned()));
                    let call_bytes = payload_bytes(arg_v, &arg_p, truncated, 0);
                    let result_bytes = payload_bytes(res_v, &res_p, truncated, 0);
                    Self::upsert_tool_call(
                        &mut self.tool_calls,
                        id,
                        Some(name),
                        None,
                        Some(call_bytes),
                        Some(result_bytes),
                        true,
                        delta_fallback,
                    );
                }
                _ => return None,
            }
            return self.refresh_tool_usage().then(|| self.latest.clone());
        }

        let mut next = WorkerRunUsage::default();

        if method == "thread/tokenUsage/updated" {
            let tu = p.get("tokenUsage").and_then(Value::as_object)?;
            if let Some(total) = tu.get("total").and_then(Value::as_object) {
                next.input_tokens = first_u64(total, &["inputTokens", "input_tokens"]);
                next.cached_input_tokens = sum_cached(total);
                next.output_tokens = first_u64(total, &["outputTokens", "output_tokens"]);
                next.reasoning_tokens = first_u64(
                    total,
                    &[
                        "reasoningOutputTokens",
                        "reasoning_output_tokens",
                        "reasoningTokens",
                    ],
                );
            }
            if let Some(last) = tu.get("last").and_then(Value::as_object) {
                let ctx = first_u64(last, &["totalTokens", "total_tokens"]).or_else(|| {
                    let i = first_u64(last, &["inputTokens", "input_tokens"]).unwrap_or(0);
                    let c = sum_cached(last).unwrap_or(0);
                    let o = first_u64(last, &["outputTokens", "output_tokens"]).unwrap_or(0);
                    let sum = i.saturating_add(c).saturating_add(o);
                    (sum > 0).then_some(sum)
                });
                next.context_used_tokens = ctx;
            }
            next.context_limit_tokens =
                first_u64(tu, &["modelContextWindow", "model_context_window"]);
        } else if method == "codex/event/token_count"
            || p.get("type").and_then(Value::as_str) == Some("token_count")
        {
            let info = p
                .get("msg")
                .and_then(|m| m.get("info"))
                .or_else(|| p.get("info"))
                .and_then(Value::as_object)?;
            if let Some(total) = info.get("total_token_usage").and_then(Value::as_object) {
                next.input_tokens = first_u64(total, &["input_tokens", "inputTokens"]);
                next.cached_input_tokens = sum_cached(total);
                next.output_tokens = first_u64(total, &["output_tokens", "outputTokens"]);
                next.reasoning_tokens = first_u64(
                    total,
                    &["reasoning_output_tokens", "reasoningOutputTokens"],
                );
            }
            if let Some(last) = info.get("last_token_usage").and_then(Value::as_object) {
                let ctx = first_u64(last, &["total_tokens", "totalTokens"]).or_else(|| {
                    let i = first_u64(last, &["input_tokens", "inputTokens"]).unwrap_or(0);
                    let c = sum_cached(last).unwrap_or(0);
                    let o = first_u64(last, &["output_tokens", "outputTokens"]).unwrap_or(0);
                    let sum = i.saturating_add(c).saturating_add(o);
                    (sum > 0).then_some(sum)
                });
                next.context_used_tokens = ctx;
            }
            next.context_limit_tokens =
                first_u64(info, &["model_context_window", "modelContextWindow"]);
        } else if method == "turn/completed" {
            let turn_obj = p.get("turn").and_then(Value::as_object)?;
            let usage_obj = turn_obj.get("usage").and_then(Value::as_object)?;
            next.input_tokens = first_u64(usage_obj, &["input_tokens", "inputTokens"]);
            next.cached_input_tokens = sum_cached(usage_obj);
            next.output_tokens = first_u64(usage_obj, &["output_tokens", "outputTokens"]);
            next.reasoning_tokens = first_u64(
                usage_obj,
                &[
                    "reasoning_output_tokens",
                    "reasoningOutputTokens",
                    "reasoning_tokens",
                ],
            );
            next.context_limit_tokens = first_u64(
                usage_obj,
                &["model_context_window", "modelContextWindow", "context_window"],
            );
            next.cost_micros_usd =
                first_cost_micros(usage_obj, &["total_cost_usd", "cost_usd", "costUsd"]);
        } else {
            return None;
        }

        if next.is_empty() {
            return None;
        }
        self.latest.merge_from(&next);
        Some(self.latest.clone())
    }

    /// Observe an Antigravity (`agy`) JSON event object.
    pub fn observe_agy_event(
        &mut self,
        ev_name: &str,
        obj: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        self.observe_agy_event_with_meta(ev_name, obj, None)
    }

    /// Observe an Antigravity (`agy`) pipe JSON event with optional streaming truncation metadata.
    pub fn observe_agy_event_with_meta(
        &mut self,
        ev_name: &str,
        obj: &Map<String, Value>,
        truncated: Option<&BTreeMap<String, u64>>,
    ) -> Option<WorkerRunUsage> {
        let mut changed = false;
        match ev_name {
            "step_update" => {
                let (su, su_path) = match obj.get("step_update").and_then(Value::as_object) {
                    Some(inner) => (inner, "step_update"),
                    None => (obj, ""),
                };
                if su
                    .get("step_type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("tool"))
                {
                    let state = su
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    if matches!(
                        state.as_str(),
                        "completed" | "done" | "succeeded" | "failed" | "error"
                    ) {
                        let info = su.get("tool_info").and_then(Value::as_object);
                        let name = su
                            .get("tool_name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| {
                                info.and_then(|i| i.get("name"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                            });
                        if let Some(tool_name) = name {
                            let id = su
                                .get("step_index")
                                .and_then(Value::as_u64)
                                .map(|idx| format!("agy-step-{idx}"))
                                .unwrap_or_else(|| self.next_synthetic_tool_id("agy-pipe"));
                            let info_path = join_path(su_path, "tool_info");
                            let (param_v, param_p) = info
                                .and_then(|i| {
                                    first_present_with_path(i, &info_path, &["parameters", "args"])
                                })
                                .map(|(v, p)| (Some(v), p))
                                .unwrap_or((None, join_path(&info_path, "parameters")));
                            let (res_v, res_p) =
                                first_present_with_path(su, su_path, &["result", "output"])
                                    .or_else(|| {
                                        info.and_then(|i| {
                                            first_present_with_path(i, &info_path, &["result"])
                                        })
                                    })
                                    .map(|(v, p)| (Some(v), p))
                                    .unwrap_or((None, join_path(su_path, "result")));
                            let sub = is_shell_tool(tool_name)
                                .then(|| extract_shell_subcommand(param_v))
                                .flatten();
                            let call_bytes = payload_bytes(param_v, &param_p, truncated, 0);
                            let result_bytes = payload_bytes(res_v, &res_p, truncated, 0);
                            Self::upsert_tool_call(
                                &mut self.agy_pipe_tool_calls,
                                id,
                                Some(tool_name),
                                sub,
                                Some(call_bytes),
                                Some(result_bytes),
                                true,
                                0,
                            );
                        }
                    }
                }

                if let Some(usage_obj) = su
                    .get("usage")
                    .or_else(|| obj.get("usage"))
                    .and_then(Value::as_object)
                    && let Some(mut step) = parse_usage_object(usage_obj)
                {
                    if step.cost_micros.is_none() {
                        step.cost_micros = first_cost_micros(
                            su,
                            &["total_cost_usd", "cost_usd", "costUsd", "cost"],
                        );
                    }
                    self.agy_steps.push(step);
                    if !self.saw_authoritative_result {
                        let out = sum_steps(self.agy_steps.iter().cloned(), &self.latest);
                        if !out.is_empty() {
                            self.latest.merge_from(&out);
                            changed = true;
                        }
                    }
                }
            }
            "result" => {
                let res_obj = obj
                    .get("result")
                    .and_then(Value::as_object)
                    .unwrap_or(obj);
                let mut next = WorkerRunUsage::default();
                if let Some(usage_obj) = res_obj
                    .get("usage")
                    .or_else(|| obj.get("usage"))
                    .and_then(Value::as_object)
                    && let Some(parsed) = parse_usage_object(usage_obj)
                {
                    next.input_tokens = Some(parsed.input);
                    next.cached_input_tokens = (parsed.cached > 0).then_some(parsed.cached);
                    next.output_tokens = Some(parsed.output);
                    next.reasoning_tokens = (parsed.reasoning > 0).then_some(parsed.reasoning);
                    next.context_used_tokens = parsed.context_used;
                    next.context_limit_tokens = parsed.context_limit;
                    next.cost_micros_usd = parsed.cost_micros;
                }
                if next.cost_micros_usd.is_none() {
                    next.cost_micros_usd = first_cost_micros(
                        res_obj,
                        &["total_cost_usd", "cost_usd", "costUsd"],
                    )
                    .or_else(|| {
                        first_cost_micros(obj, &["total_cost_usd", "cost_usd", "costUsd"])
                    });
                }
                if !next.is_empty() {
                    self.saw_authoritative_result = true;
                    self.latest.merge_from(&next);
                    changed = true;
                }
            }
            _ => {}
        }
        if self.refresh_tool_usage() {
            changed = true;
        }
        changed.then(|| self.latest.clone())
    }

    /// Observe an Antigravity (`agy`) transcript record (`USER_INPUT`, `PLANNER_RESPONSE`, `GENERIC`).
    pub fn observe_agy_transcript_record(
        &mut self,
        obj: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        self.observe_agy_transcript_record_with_full(obj, None)
    }

    /// Observe an Antigravity (`agy`) transcript record alongside its optional full untruncated
    /// counterpart from `transcript_full.jsonl`.
    pub fn observe_agy_transcript_record_with_full(
        &mut self,
        compact_obj: &Map<String, Value>,
        full_obj: Option<&Map<String, Value>>,
    ) -> Option<WorkerRunUsage> {
        let rec_type = compact_obj
            .get("type")
            .or_else(|| compact_obj.get("step_type"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let src = full_obj.unwrap_or(compact_obj);
        let mut changed = false;

        if rec_type.eq_ignore_ascii_case("USER_INPUT") {
            self.pending_agy_queue.clear();
            return None;
        }

        if rec_type.eq_ignore_ascii_case("GENERIC") {
            if let Some(id) = self.pending_agy_queue.pop_front() {
                let result_bytes = payload_bytes(src.get("content"), "", None, 0);
                Self::upsert_tool_call(
                    &mut self.tool_calls,
                    id,
                    None,
                    None,
                    None,
                    Some(result_bytes),
                    true,
                    0,
                );
                if self.refresh_tool_usage() {
                    changed = true;
                }
            }
            return changed.then(|| self.latest.clone());
        }

        if !rec_type.eq_ignore_ascii_case("PLANNER_RESPONSE") {
            return None;
        }

        self.pending_agy_queue.clear();
        let raw_calls = src
            .get("tool_calls")
            .or_else(|| src.get("toolCalls"))
            .or_else(|| compact_obj.get("tool_calls"))
            .or_else(|| compact_obj.get("toolCalls"))
            .and_then(Value::as_array);
        if let Some(calls) = raw_calls {
            let step_tag = compact_obj
                .get("step_index")
                .and_then(Value::as_u64)
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.next_synthetic_tool_id("step"));
            for (idx, entry) in calls.iter().enumerate() {
                let Some(tc) = entry.as_object() else {
                    continue;
                };
                let Some(name) = tc
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let id = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("agy-{step_tag}-{idx}"));
                let args = tc.get("args").or_else(|| tc.get("parameters"));
                let sub = is_shell_tool(name)
                    .then(|| extract_shell_subcommand(args))
                    .flatten();
                let call_bytes = payload_bytes(args, "", None, 0);
                Self::upsert_tool_call(
                    &mut self.tool_calls,
                    id.clone(),
                    Some(name),
                    sub,
                    Some(call_bytes),
                    None,
                    false,
                    0,
                );
                self.pending_agy_queue.push_back(id);
            }
        }

        if let Some(mut step) = parse_usage_object(compact_obj) {
            if step.context_used.is_none() {
                let prompt_ctx = step.input.saturating_add(step.cached);
                if prompt_ctx > 0 {
                    step.context_used = Some(prompt_ctx);
                }
            }
            let key = compact_obj
                .get("step_index")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    let k = (1u64 << 62).saturating_add(self.agy_transcript_anon_seq);
                    self.agy_transcript_anon_seq = self.agy_transcript_anon_seq.saturating_add(1);
                    k
                });
            self.agy_transcript_steps.insert(key, step);
            if !self.saw_authoritative_result {
                let out = sum_steps(self.agy_transcript_steps.values().cloned(), &self.latest);
                if !out.is_empty() {
                    self.latest.merge_from(&out);
                    changed = true;
                }
            } else if self.latest.context_used_tokens.is_none()
                && let Some(cu) = self
                    .agy_transcript_steps
                    .values()
                    .rev()
                    .find_map(|s| s.context_used)
            {
                self.latest.context_used_tokens = Some(cu);
                changed = true;
            }
        }

        if self.refresh_tool_usage() {
            changed = true;
        }
        changed.then(|| self.latest.clone())
    }

    /// Observe an Antigravity ACP `session/update` (`usage_update`) payload.
    pub fn observe_agy_acp_update(
        &mut self,
        update: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        let used = first_u64(update, &["used"]).filter(|&v| v > 0);
        let size = first_u64(update, &["size"]).filter(|&v| v > 0);
        let turn_usage = update
            .get("_meta")
            .and_then(|m| m.get("antigravity"))
            .and_then(|a| a.get("turnUsage"))
            .and_then(Value::as_object)
            .and_then(parse_usage_object)
            .map(|mut s| {
                // `turnUsage.totalTokens` is cumulative across invocations; context window usage
                // comes from top-level `used`/`size`.
                s.context_used = None;
                s
            });

        if used.is_none() && size.is_none() && turn_usage.is_none() {
            return None;
        }
        if let Some(u) = used {
            self.latest.context_used_tokens = Some(u);
        }
        if let Some(s) = size {
            self.latest.context_limit_tokens =
                Some(self.latest.context_limit_tokens.map_or(s, |p| p.max(s)));
        }
        if let Some(step) = turn_usage {
            self.agy_acp_current = Some(step);
            let out = sum_steps(
                self.agy_acp_completed
                    .iter()
                    .chain(self.agy_acp_current.iter())
                    .cloned(),
                &self.latest,
            );
            self.latest.merge_from(&out);
        }
        (!self.latest.is_empty()).then(|| self.latest.clone())
    }

    /// Observe an Antigravity ACP `session/prompt` result payload.
    pub fn observe_agy_acp_result(
        &mut self,
        result: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        let usage_obj = result.get("usage").and_then(Value::as_object)?;
        let mut step = parse_usage_object(usage_obj)?;
        step.context_used = None;
        self.agy_acp_completed.push(step);
        self.agy_acp_current = None;
        let out = sum_steps(self.agy_acp_completed.iter().cloned(), &self.latest);
        if out.is_empty() {
            return None;
        }
        self.latest.merge_from(&out);
        Some(self.latest.clone())
    }

    /// Observe an OMP (`oh-my-pi`) JSON event object.
    pub fn observe_omp_event(
        &mut self,
        ev_type: &str,
        obj: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        self.observe_omp_event_with_meta(ev_type, obj, None)
    }

    /// Observe an OMP (`oh-my-pi`) JSON event object with optional streaming truncation metadata.
    pub fn observe_omp_event_with_meta(
        &mut self,
        ev_type: &str,
        obj: &Map<String, Value>,
        truncated: Option<&BTreeMap<String, u64>>,
    ) -> Option<WorkerRunUsage> {
        let mut changed = false;
        match ev_type {
            "tool_execution_start" | "tool_execution_end" => {
                let id = obj
                    .get("toolCallId")
                    .or_else(|| obj.get("callId"))
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| self.next_synthetic_tool_id("omp"));
                let name = obj
                    .get("toolName")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let arg_pair = first_present_with_path(obj, "", &["args", "arguments", "input"]);
                let sub = name
                    .filter(|n| is_shell_tool(n))
                    .and_then(|_| extract_shell_subcommand(arg_pair.as_ref().map(|(v, _)| *v)));
                let call_bytes = arg_pair
                    .as_ref()
                    .map(|(v, p)| payload_bytes(Some(*v), p, truncated, 0));
                let completed = ev_type == "tool_execution_end";
                let result_bytes = completed.then(|| {
                    let (res_v, res_p) =
                        first_present_with_path(obj, "", &["result", "output", "error"])
                            .map(|(v, p)| (Some(v), p))
                            .unwrap_or((None, "result".to_owned()));
                    payload_bytes(res_v, &res_p, truncated, 0)
                });
                Self::upsert_tool_call(
                    &mut self.tool_calls,
                    id,
                    name,
                    sub,
                    call_bytes,
                    result_bytes,
                    completed,
                    0,
                );
            }
            "message_end" => {
                if let Some(msg) = obj.get("message").and_then(Value::as_object) {
                    let role = msg
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if role == "assistant" {
                        if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                            for (idx, block) in blocks.iter().enumerate() {
                                let Some(item) = block.as_object() else {
                                    continue;
                                };
                                let btype = item
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                if (btype == "toolCall" || btype == "tool_use")
                                    && let Some(id) = item
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                {
                                    let name = item
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    let block_path = format!("message.content.{idx}");
                                    let (arg_v, arg_p) = first_present_with_path(
                                        item,
                                        &block_path,
                                        &["arguments", "input"],
                                    )
                                    .map(|(v, p)| (Some(v), p))
                                    .unwrap_or((None, join_path(&block_path, "arguments")));
                                    let sub = is_shell_tool(name)
                                        .then(|| extract_shell_subcommand(arg_v))
                                        .flatten();
                                    let call_bytes = payload_bytes(arg_v, &arg_p, truncated, 0);
                                    Self::upsert_tool_call(
                                        &mut self.tool_calls,
                                        id.to_owned(),
                                        Some(name),
                                        sub,
                                        Some(call_bytes),
                                        None,
                                        false,
                                        0,
                                    );
                                }
                            }
                        }

                        if !self.saw_authoritative_result
                            && let Some(usage_obj) = msg.get("usage").and_then(Value::as_object)
                            && let Some(mut step) = parse_usage_object(usage_obj)
                        {
                            if step.context_used.is_none() {
                                let prompt_ctx = step.input.saturating_add(step.cached);
                                if prompt_ctx > 0 {
                                    step.context_used = Some(prompt_ctx);
                                }
                            }
                            self.omp_steps.push(step);
                            let out = sum_steps(self.omp_steps.iter().cloned(), &self.latest);
                            if !out.is_empty() {
                                self.latest.merge_from(&out);
                                changed = true;
                            }
                        }
                    } else if role == "toolresult" || role == "tool" {
                        let id = msg
                            .get("toolCallId")
                            .or_else(|| msg.get("tool_use_id"))
                            .or_else(|| msg.get("id"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| self.next_synthetic_tool_id("omp-msg"));
                        let name = msg
                            .get("toolName")
                            .or_else(|| msg.get("name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let result_bytes =
                            payload_bytes(msg.get("content"), "message.content", truncated, 0);
                        Self::upsert_tool_call(
                            &mut self.tool_calls,
                            id,
                            name,
                            None,
                            None,
                            Some(result_bytes),
                            true,
                            0,
                        );
                    }
                }
            }
            "turn_end" | "agent_end" => {
                if let Some(usage_obj) = obj.get("usage").and_then(Value::as_object)
                    && let Some(parsed) = parse_usage_object(usage_obj)
                {
                    let next = WorkerRunUsage {
                        input_tokens: Some(parsed.input),
                        cached_input_tokens: (parsed.cached > 0).then_some(parsed.cached),
                        output_tokens: Some(parsed.output),
                        reasoning_tokens: (parsed.reasoning > 0).then_some(parsed.reasoning),
                        context_used_tokens: parsed.context_used,
                        context_limit_tokens: parsed.context_limit,
                        cost_micros_usd: parsed.cost_micros,
                        tool_usage: None,
                    };
                    if !next.is_empty() {
                        self.saw_authoritative_result = true;
                        self.latest.merge_from(&next);
                        changed = true;
                    }
                }
            }
            _ => {}
        }
        if self.refresh_tool_usage() {
            changed = true;
        }
        changed.then(|| self.latest.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_deduplicates_message_id_and_prefers_result_totals() {
        let mut acc = UsageAccumulator::new();
        let a1 = json!({
            "type": "assistant",
            "message": {
                "id": "msg_1",
                "usage": {
                    "input_tokens": 100,
                    "cache_read_input_tokens": 500,
                    "cache_creation_input_tokens": 50,
                    "output_tokens": 20
                }
            }
        });
        let u1 = acc.observe_claude_event(a1.as_object().unwrap()).unwrap();
        assert_eq!(u1.input_tokens, Some(100));
        assert_eq!(u1.cached_input_tokens, Some(550));
        assert_eq!(u1.output_tokens, Some(20));
        assert_eq!(u1.context_used_tokens, Some(650));

        // Streaming update for the same message id replaces rather than double-counting.
        let a1_final = json!({
            "type": "assistant",
            "message": {
                "id": "msg_1",
                "usage": {
                    "input_tokens": 100,
                    "cache_read_input_tokens": 500,
                    "cache_creation_input_tokens": 50,
                    "output_tokens": 80
                }
            }
        });
        let u1b = acc
            .observe_claude_event(a1_final.as_object().unwrap())
            .unwrap();
        assert_eq!(u1b.output_tokens, Some(80));

        let res = json!({
            "type": "result",
            "total_cost_usd": 0.0425,
            "usage": {
                "input_tokens": 250,
                "cache_read_input_tokens": 1200,
                "output_tokens": 140
            },
            "modelUsage": {
                "claude-sonnet-4-5": { "contextWindow": 200000 }
            }
        });
        let uf = acc.observe_claude_event(res.as_object().unwrap()).unwrap();
        assert_eq!(uf.input_tokens, Some(250));
        assert_eq!(uf.cached_input_tokens, Some(1200));
        assert_eq!(uf.output_tokens, Some(140));
        assert_eq!(uf.context_limit_tokens, Some(200_000));
        assert_eq!(uf.cost_micros_usd, Some(42_500));
        assert_eq!(uf.context_used_tokens, Some(650));
    }

    #[test]
    fn codex_parses_token_usage_updated_and_legacy_token_count() {
        let mut acc = UsageAccumulator::new();
        let notif = json!({
            "tokenUsage": {
                "total": {
                    "inputTokens": 4000,
                    "cachedInputTokens": 3000,
                    "outputTokens": 500,
                    "reasoningOutputTokens": 120
                },
                "last": {
                    "inputTokens": 1200,
                    "cachedInputTokens": 800,
                    "outputTokens": 100,
                    "totalTokens": 2100
                },
                "modelContextWindow": 400000
            }
        });
        let u = acc
            .observe_codex_notification("thread/tokenUsage/updated", &notif)
            .unwrap();
        assert_eq!(u.input_tokens, Some(4000));
        assert_eq!(u.cached_input_tokens, Some(3000));
        assert_eq!(u.output_tokens, Some(500));
        assert_eq!(u.reasoning_tokens, Some(120));
        assert_eq!(u.context_used_tokens, Some(2100));
        assert_eq!(u.context_limit_tokens, Some(400_000));

        let mut acc2 = UsageAccumulator::new();
        let legacy = json!({
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "input_tokens": 900,
                    "cached_input_tokens": 400,
                    "output_tokens": 110,
                    "reasoning_output_tokens": 25
                },
                "last_token_usage": {
                    "input_tokens": 300,
                    "cached_input_tokens": 200,
                    "output_tokens": 40
                },
                "model_context_window": 128000
            }
        });
        let u2 = acc2
            .observe_codex_notification("codex/event/token_count", &legacy)
            .unwrap();
        assert_eq!(u2.input_tokens, Some(900));
        assert_eq!(u2.context_used_tokens, Some(540));
        assert_eq!(u2.context_limit_tokens, Some(128_000));
    }

    #[test]
    fn agy_and_omp_accumulate_steps_and_ignore_missing_usage() {
        let mut agy = UsageAccumulator::new();
        assert!(
            agy.observe_agy_event(
                "step_update",
                json!({ "step_update": { "step_type": "tool" } })
                    .as_object()
                    .unwrap()
            )
            .is_none()
        );
        let s1 = json!({
            "step_update": {
                "step_type": "agent_response",
                "usage": { "input_tokens": 500, "cached_input_tokens": 200, "output_tokens": 60, "thinking_tokens": 15 }
            }
        });
        let u1 = agy
            .observe_agy_event("step_update", s1.as_object().unwrap())
            .unwrap();
        assert_eq!(u1.input_tokens, Some(500));
        assert_eq!(u1.reasoning_tokens, Some(15));

        let mut omp = UsageAccumulator::new();
        let m1 = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "usage": {
                    "input": 300,
                    "output": 90,
                    "cacheRead": 100,
                    "cacheWrite": 50,
                    "totalTokens": 540,
                    "cost": { "total": 0.0025 }
                }
            }
        });
        let m2 = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "usage": {
                    "input": 400,
                    "output": 110,
                    "cacheRead": 200,
                    "cost": { "total": 0.0035 }
                }
            }
        });
        omp.observe_omp_event("message_end", m1.as_object().unwrap())
            .unwrap();
        let u_omp = omp
            .observe_omp_event("message_end", m2.as_object().unwrap())
            .unwrap();
        assert_eq!(u_omp.input_tokens, Some(700));
        assert_eq!(u_omp.cached_input_tokens, Some(350));
        assert_eq!(u_omp.output_tokens, Some(200));
        assert_eq!(u_omp.context_used_tokens, Some(600));
        assert_eq!(u_omp.cost_micros_usd, Some(6_000));
    }

    #[test]
    fn agy_transcript_accumulates_planner_response_usage_and_deduplicates_step_index() {
        let mut acc = UsageAccumulator::new();
        let user = json!({ "step_index": 0, "type": "USER_INPUT", "content": "hi" });
        assert!(acc.observe_agy_transcript_record(user.as_object().unwrap()).is_none());

        let s1 = json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "input_tokens": 13143,
            "cache_read_tokens": 0,
            "output_tokens": 659
        });
        let u1 = acc.observe_agy_transcript_record(s1.as_object().unwrap()).unwrap();
        assert_eq!(u1.input_tokens, Some(13143));
        assert_eq!(u1.cached_input_tokens, None);
        assert_eq!(u1.output_tokens, Some(659));
        assert_eq!(u1.context_used_tokens, Some(13143));

        // Duplicate step_index replaces rather than double-counting.
        let u1_dup = acc.observe_agy_transcript_record(s1.as_object().unwrap()).unwrap();
        assert_eq!(u1_dup.input_tokens, Some(13143));

        let s4 = json!({
            "step_index": 4,
            "type": "PLANNER_RESPONSE",
            "input_tokens": 6078,
            "cache_read_tokens": 13144,
            "output_tokens": 396
        });
        let u2 = acc.observe_agy_transcript_record(s4.as_object().unwrap()).unwrap();
        assert_eq!(u2.input_tokens, Some(19221));
        assert_eq!(u2.cached_input_tokens, Some(13144));
        assert_eq!(u2.output_tokens, Some(1055));
        assert_eq!(u2.context_used_tokens, Some(19222));
    }

    #[test]
    fn tracks_tool_usage_with_truncated_metadata_and_shell_subcommand_splitting() {
        let mut codex = UsageAccumulator::new();
        let mut trunc = BTreeMap::new();
        trunc.insert("params.item.aggregatedOutput".to_owned(), 6_000_000);
        let cmd1 = json!({
            "item": {
                "id": "c1",
                "type": "commandExecution",
                "command": ["sh", "-c", "cd /repo && rg needle src/"],
                "aggregatedOutput": "preview"
            }
        });
        let u1 = codex
            .observe_codex_notification_with_meta("item/completed", &cmd1, Some(&trunc))
            .unwrap();
        assert_eq!(
            u1.tool_usage,
            Some(vec![WorkerToolUsage {
                name: "shell".to_owned(),
                calls: 1,
                call_bytes: 30,
                result_bytes: 6_000_000,
            }])
        );

        let cmd2 = json!({
            "item": {
                "id": "c2",
                "type": "commandExecution",
                "command": ["cargo", "test"],
                "aggregatedOutput": "ok"
            }
        });
        let u2 = codex
            .observe_codex_notification_with_meta("item/completed", &cmd2, None)
            .unwrap();
        let tools = u2.tool_usage.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "shell (rg)");
        assert_eq!(tools[0].result_bytes, 6_000_000);
        assert_eq!(tools[1].name, "shell (cargo)");
        assert_eq!(tools[1].result_bytes, 2);

        // Claude deduplicates hook and transcript tool_use/tool_result by ID.
        let mut claude = UsageAccumulator::new();
        claude.observe_claude_hook(
            "PreToolUse",
            &json!({"tool_use_id": "t1", "tool_name": "Read", "tool_input": {"path": "a.rs"}}),
        );
        let uc = claude
            .observe_claude_event(
                json!({
                    "type": "user",
                    "message": {
                        "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "0123456789"}]
                    }
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            uc.tool_usage,
            Some(vec![WorkerToolUsage {
                name: "Read".to_owned(),
                calls: 1,
                call_bytes: 4,
                result_bytes: 10,
            }])
        );

        // Agy PTY pairs FIFO PLANNER_RESPONSE tool_calls with GENERIC full records.
        let mut agy = UsageAccumulator::new();
        let planner = json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "input_tokens": 100,
            "output_tokens": 20,
            "tool_calls": [{"name": "read_file", "args": {"Path": "lib.rs"}}]
        });
        agy.observe_agy_transcript_record_with_full(planner.as_object().unwrap(), None);
        let generic_compact = json!({"step_index": 2, "type": "GENERIC", "content": "ab"});
        let generic_full = json!({"step_index": 2, "type": "GENERIC", "content": "Z".repeat(5000)});
        let ua = agy
            .observe_agy_transcript_record_with_full(
                generic_compact.as_object().unwrap(),
                generic_full.as_object(),
            )
            .unwrap();
        assert_eq!(
            ua.tool_usage,
            Some(vec![WorkerToolUsage {
                name: "read_file".to_owned(),
                calls: 1,
                call_bytes: 6,
                result_bytes: 5000,
            }])
        );

        // OMP tracks tool_execution_start/end with truncated result metadata.
        let mut omp = UsageAccumulator::new();
        omp.observe_omp_event(
            "tool_execution_start",
            json!({"toolCallId": "o1", "toolName": "grep", "args": {"pattern": "foo"}})
                .as_object()
                .unwrap(),
        );
        let mut omp_trunc = BTreeMap::new();
        omp_trunc.insert("result".to_owned(), 123_456);
        let uo = omp
            .observe_omp_event_with_meta(
                "tool_execution_end",
                json!({"toolCallId": "o1", "toolName": "grep", "result": "x"})
                    .as_object()
                    .unwrap(),
                Some(&omp_trunc),
            )
            .unwrap();
        assert_eq!(
            uo.tool_usage,
            Some(vec![WorkerToolUsage {
                name: "grep".to_owned(),
                calls: 1,
                call_bytes: 3,
                result_bytes: 123_456,
            }])
        );
    }

    #[test]
    fn agy_acp_tracks_usage_updates_and_multi_prompt_results() {
        let mut acc = UsageAccumulator::new();
        let init_upd = json!({ "used": 0, "size": 1048576 });
        let u0 = acc
            .observe_agy_acp_update(init_upd.as_object().unwrap())
            .unwrap();
        assert_eq!(u0.context_used_tokens, None);
        assert_eq!(u0.context_limit_tokens, Some(1_048_576));

        let upd1 = json!({
            "used": 12289,
            "size": 1048576,
            "_meta": {
                "antigravity": {
                    "turnUsage": {
                        "inputTokens": 14506,
                        "outputTokens": 195,
                        "cachedReadTokens": 9719,
                        "cachedWriteTokens": 0,
                        "thoughtTokens": 143,
                        "totalTokens": 24420
                    }
                }
            }
        });
        let u1 = acc
            .observe_agy_acp_update(upd1.as_object().unwrap())
            .unwrap();
        assert_eq!(u1.input_tokens, Some(14_506));
        assert_eq!(u1.cached_input_tokens, Some(9_719));
        assert_eq!(u1.output_tokens, Some(195));
        assert_eq!(u1.reasoning_tokens, Some(143));
        assert_eq!(u1.context_used_tokens, Some(12_289));
        assert_eq!(u1.context_limit_tokens, Some(1_048_576));

        let res1 = json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 14548,
                "outputTokens": 222,
                "cachedReadTokens": 9725,
                "cachedWriteTokens": 0,
                "thoughtTokens": 164,
                "totalTokens": 24495
            }
        });
        let r1 = acc
            .observe_agy_acp_result(res1.as_object().unwrap())
            .unwrap();
        assert_eq!(r1.input_tokens, Some(14_548));
        assert_eq!(r1.context_used_tokens, Some(12_289));

        let res2 = json!({
            "stopReason": "end_turn",
            "usage": {
                "inputTokens": 4508,
                "outputTokens": 61,
                "cachedReadTokens": 20621,
                "cachedWriteTokens": 0,
                "thoughtTokens": 53,
                "totalTokens": 25190
            }
        });
        let r2 = acc
            .observe_agy_acp_result(res2.as_object().unwrap())
            .unwrap();
        assert_eq!(r2.input_tokens, Some(19_056));
        assert_eq!(r2.cached_input_tokens, Some(30_346));
        assert_eq!(r2.output_tokens, Some(283));
        assert_eq!(r2.reasoning_tokens, Some(217));
        assert_eq!(r2.context_used_tokens, Some(12_289));
        assert_eq!(r2.context_limit_tokens, Some(1_048_576));
    }
}
