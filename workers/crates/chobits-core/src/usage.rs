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

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::types::WorkerRunUsage;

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

/// Accumulates real usage telemetry reported by a harness CLI during a single turn.
#[derive(Debug, Clone, Default)]
pub struct UsageAccumulator {
    claude_steps: BTreeMap<String, StepUsage>,
    claude_anon_seq: usize,
    omp_steps: Vec<StepUsage>,
    agy_steps: Vec<StepUsage>,
    agy_transcript_steps: BTreeMap<u64, StepUsage>,
    agy_transcript_anon_seq: u64,
    agy_acp_completed: Vec<StepUsage>,
    agy_acp_current: Option<StepUsage>,
    latest: WorkerRunUsage,
    saw_authoritative_result: bool,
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
    }
}

impl UsageAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current(&self) -> Option<WorkerRunUsage> {
        (!self.latest.is_empty()).then(|| self.latest.clone())
    }

    /// Observe a Claude CLI `stream-json` event object.
    pub fn observe_claude_event(&mut self, obj: &Map<String, Value>) -> Option<WorkerRunUsage> {
        let ev_type = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        match ev_type {
            "assistant" => {
                if self.saw_authoritative_result {
                    return None;
                }
                let msg = obj.get("message").and_then(Value::as_object)?;
                let usage_obj = msg.get("usage").and_then(Value::as_object)?;
                let mut step = parse_usage_object(usage_obj)?;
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
                if out.is_empty() {
                    return None;
                }
                self.latest.merge_from(&out);
                Some(self.latest.clone())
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
                if next.is_empty() {
                    return None;
                }
                self.saw_authoritative_result = true;
                self.latest.merge_from(&next);
                Some(self.latest.clone())
            }
            _ => None,
        }
    }

    /// Observe a Codex app-server JSON-RPC notification (`method`, `params`).
    pub fn observe_codex_notification(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Option<WorkerRunUsage> {
        let p = params.as_object()?;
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
        match ev_name {
            "step_update" => {
                let su = obj
                    .get("step_update")
                    .and_then(Value::as_object)
                    .unwrap_or(obj);
                let usage_obj = su
                    .get("usage")
                    .or_else(|| obj.get("usage"))
                    .and_then(Value::as_object)?;
                let mut step = parse_usage_object(usage_obj)?;
                if step.cost_micros.is_none() {
                    step.cost_micros = first_cost_micros(
                        su,
                        &["total_cost_usd", "cost_usd", "costUsd", "cost"],
                    );
                }
                self.agy_steps.push(step);
                if self.saw_authoritative_result {
                    return None;
                }
                let out = sum_steps(self.agy_steps.iter().cloned(), &self.latest);
                if out.is_empty() {
                    return None;
                }
                self.latest.merge_from(&out);
                Some(self.latest.clone())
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
                if next.is_empty() {
                    return None;
                }
                self.saw_authoritative_result = true;
                self.latest.merge_from(&next);
                Some(self.latest.clone())
            }
            _ => None,
        }
    }

    /// Observe an Antigravity (`agy`) PTY `transcript.jsonl` record (`PLANNER_RESPONSE`).
    pub fn observe_agy_transcript_record(
        &mut self,
        obj: &Map<String, Value>,
    ) -> Option<WorkerRunUsage> {
        let is_planner = obj
            .get("type")
            .or_else(|| obj.get("step_type"))
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("PLANNER_RESPONSE"));
        if !is_planner {
            return None;
        }
        let mut step = parse_usage_object(obj)?;
        if step.context_used.is_none() {
            let prompt_ctx = step.input.saturating_add(step.cached);
            if prompt_ctx > 0 {
                step.context_used = Some(prompt_ctx);
            }
        }
        let key = obj.get("step_index").and_then(Value::as_u64).unwrap_or_else(|| {
            let k = (1u64 << 62).saturating_add(self.agy_transcript_anon_seq);
            self.agy_transcript_anon_seq = self.agy_transcript_anon_seq.saturating_add(1);
            k
        });
        self.agy_transcript_steps.insert(key, step);
        let out = sum_steps(self.agy_transcript_steps.values().cloned(), &self.latest);
        if out.is_empty() {
            return None;
        }
        self.latest.merge_from(&out);
        Some(self.latest.clone())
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
        match ev_type {
            "message_end" => {
                if self.saw_authoritative_result {
                    return None;
                }
                let msg = obj.get("message").and_then(Value::as_object)?;
                if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                    return None;
                }
                let usage_obj = msg.get("usage").and_then(Value::as_object)?;
                let mut step = parse_usage_object(usage_obj)?;
                if step.context_used.is_none() {
                    let prompt_ctx = step.input.saturating_add(step.cached);
                    if prompt_ctx > 0 {
                        step.context_used = Some(prompt_ctx);
                    }
                }
                self.omp_steps.push(step);
                let out = sum_steps(self.omp_steps.iter().cloned(), &self.latest);
                if out.is_empty() {
                    return None;
                }
                self.latest.merge_from(&out);
                Some(self.latest.clone())
            }
            "turn_end" | "agent_end" => {
                let usage_obj = obj.get("usage").and_then(Value::as_object)?;
                let parsed = parse_usage_object(usage_obj)?;
                let next = WorkerRunUsage {
                    input_tokens: Some(parsed.input),
                    cached_input_tokens: (parsed.cached > 0).then_some(parsed.cached),
                    output_tokens: Some(parsed.output),
                    reasoning_tokens: (parsed.reasoning > 0).then_some(parsed.reasoning),
                    context_used_tokens: parsed.context_used,
                    context_limit_tokens: parsed.context_limit,
                    cost_micros_usd: parsed.cost_micros,
                };
                if next.is_empty() {
                    return None;
                }
                self.saw_authoritative_result = true;
                self.latest.merge_from(&next);
                Some(self.latest.clone())
            }
            _ => None,
        }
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
