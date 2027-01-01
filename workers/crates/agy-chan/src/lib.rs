//! Rust Chobits worker adapter for Antigravity CLI (`agy`).
//!
//! Implements the Rust `agy-chan` Antigravity CLI worker using the Agent Client Protocol (`agy acp`),
//! with explicit PTY support and one-shot `--input-format text --output-format stream-json` pipe mode.

mod acp;
pub use acp::{
    acp_mode_for_permission, choose_acp_permission_option, is_acp_quota_banner,
    remove_stale_agy_bridge_plugin,
};

/// Prompt-independent runtime options forwarded to `agy acp` / pipe mode.
#[derive(Debug, Default, Clone)]
pub(crate) struct AgyHarnessOptions {
    pub(crate) require_approval: bool,
    pub(crate) acp_args: Vec<String>,
}

use chobits_core::checkpoint::AbortCallback;
use chobits_core::sandbox::{
    get_default_spawner, read_stream_lines, scrub_child_environment, terminate_child_process_group,
};
use chobits_core::{
    ActiveAgentTurn, ActiveTurnGuard, AgentBridgeServer, AgentSessionHandle, BtwRequest,
    FullTranscriptLineCursor, HOOK_BRIDGE_URL_ENV, HarnessAdapter, HarnessModelSpec,
    HookBridgeServer, HookEvent, HookResponder, HookSessionHandle, InspectedSlotAuth,
    JsonStreamConfig, JsonStreamLine, MAX_FRAME_LINE_BYTES, PtyConfig, PtySession,
    SlotBalanceReport, TerminalKey, TranscriptTailer, TurnContext, TurnResult, TurnState,
    WarmChild, WarmSessionPool, WorkerConfig, WorkerError, WorkerRunUsage, WorkerStatusEvent,
    build_auth_expired_balance_report,
    build_logged_out_balance_report, build_unavailable_balance_report, ensure_slot_home_dir,
    is_auth_expired_error, is_rate_limit_error,
    is_timeout_or_unavailable_error, make_status_event, mask_email_or_label,
    read_json_stream_lines, realpath_best_effort,
    resolve_hook_relay_command, resolve_slot_home, sanitize_pty_prompt, sha256_hex,
    slot_home_has_credentials, truncate_valid_utf8, validate_slot_id, which,
    wipe_dir_contents_safe,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Canonical ordering for effort suffixes parsed from `agy models` IDs.
/// Not a runtime whitelist — arbitrary effort hints are validated only for CLI flag safety.
const AGY_EFFORT_SUFFIX_ORDER: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgyModelFamily {
    canonical_base: String,
    efforts: Vec<String>,
}

fn split_agy_model_effort_suffix(model_id: &str) -> Option<(String, String)> {
    let lower = model_id.trim().to_ascii_lowercase();
    for suffix in ["xhigh", "medium", "high", "low", "max", "none"] {
        let needle = format!("-{suffix}");
        if let Some(base) = lower.strip_suffix(&needle)
            && !base.is_empty()
        {
            return Some((base.to_owned(), suffix.to_owned()));
        }
    }
    None
}

fn strip_agy_label_effort_suffix(label: &str, suffix: &str) -> String {
    let trimmed = label.trim();
    if trimmed.ends_with(')')
        && let Some(open_idx) = trimmed.rfind('(')
    {
        let inner = trimmed[open_idx + 1..trimmed.len() - 1].trim();
        if inner.eq_ignore_ascii_case(suffix) {
            let prefix = trimmed[..open_idx].trim();
            if !prefix.is_empty() {
                return prefix.to_owned();
            }
        }
    }
    trimmed.to_owned()
}

fn choose_agy_minimized_effort(efforts: &[String]) -> Option<String> {
    for preferred in ["low", "none", "medium", "high", "xhigh", "max"] {
        if let Some(found) = efforts.iter().find(|e| e.eq_ignore_ascii_case(preferred)) {
            return Some(found.clone());
        }
    }
    efforts.first().cloned()
}

fn resolve_agy_cli_model_and_effort(
    model_hint: Option<&str>,
    effort_hint: Option<&str>,
    discovered: &HashMap<String, AgyModelFamily>,
) -> (Option<String>, Option<String>) {
    let Some(raw_model) = model_hint.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, effort_hint.map(ToOwned::to_owned));
    };

    if let Some((base_lower, existing_suffix)) = split_agy_model_effort_suffix(raw_model) {
        let base_orig = &raw_model[..raw_model.len() - existing_suffix.len() - 1];
        let resolved = if let Some(req_eff) = effort_hint {
            if req_eff.eq_ignore_ascii_case(&existing_suffix) {
                raw_model.to_owned()
            } else if let Some(fam) = discovered.get(&base_lower) {
                if fam.efforts.iter().any(|e| e.eq_ignore_ascii_case(req_eff)) {
                    format!("{base_orig}-{}", req_eff.to_ascii_lowercase())
                } else {
                    raw_model.to_owned()
                }
            } else {
                raw_model.to_owned()
            }
        } else {
            raw_model.to_owned()
        };
        return (Some(resolved), None);
    }

    let model_lower = raw_model.to_ascii_lowercase();
    if let Some(fam) = discovered.get(&model_lower)
        && !fam.efforts.is_empty()
    {
        let Some(eff) = effort_hint.and_then(|req| {
            fam.efforts
                .iter()
                .find(|e| e.eq_ignore_ascii_case(req))
                .cloned()
        }) else {
            return (Some(raw_model.to_owned()), None);
        };
        return (Some(format!("{}-{eff}", fam.canonical_base)), None);
    }

    (
        Some(raw_model.to_owned()),
        effort_hint.map(ToOwned::to_owned),
    )
}

fn resolve_agy_cli_model_and_effort_minimized(
    model_hint: Option<&str>,
    discovered: &HashMap<String, AgyModelFamily>,
) -> (Option<String>, Option<String>) {
    let Some(raw) = model_hint else {
        return (None, None);
    };
    let key = split_agy_model_effort_suffix(raw)
        .map(|v| v.0)
        .unwrap_or_else(|| raw.to_ascii_lowercase());
    if let Some(fam) = discovered.get(&key)
        && let Some(eff) = choose_agy_minimized_effort(&fam.efforts)
    {
        return (Some(format!("{}-{eff}", fam.canonical_base)), None);
    }
    (Some(raw.to_owned()), None)
}

fn parse_agy_models_with_families(
    raw: &str,
) -> (Vec<HarnessModelSpec>, HashMap<String, AgyModelFamily>) {
    let mut raw_models: Vec<(String, Option<String>)> = Vec::new();
    let mut seen = HashSet::new();

    if let Some(val) = raw
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str::<Value>(l).ok())
        && let Some(arr) = val
            .get("command")
            .and_then(|c| c.get("data"))
            .and_then(|d| d.get("models"))
            .or_else(|| val.get("models"))
            .and_then(Value::as_array)
    {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(id) = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !seen.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let display_name = obj
                .get("label")
                .or_else(|| obj.get("displayName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            raw_models.push((id.to_owned(), display_name));
        }
    }

    if raw_models.is_empty() {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("Fetching ") {
                continue;
            }
            let Some((id_raw, label_raw)) = trimmed.split_once('\t') else {
                continue;
            };
            let id = id_raw.trim();
            if id.is_empty() || !seen.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let label = label_raw.trim();
            raw_models.push((id.to_owned(), (!label.is_empty()).then(|| label.to_owned())));
        }
    }

    struct FamilyAccum {
        canonical_base: String,
        display_name: Option<String>,
        seen_suffixes: HashSet<String>,
    }

    let mut order: Vec<String> = Vec::new();
    let mut accum: HashMap<String, FamilyAccum> = HashMap::new();

    for (id, display_name) in raw_models {
        if let Some((base_lower, suffix)) = split_agy_model_effort_suffix(&id) {
            let base_orig = id[..id.len() - suffix.len() - 1].to_owned();
            let clean_label = display_name
                .as_deref()
                .map(|l| strip_agy_label_effort_suffix(l, &suffix))
                .filter(|s| !s.is_empty());
            let entry = accum.entry(base_lower.clone()).or_insert_with(|| {
                order.push(base_lower);
                FamilyAccum {
                    canonical_base: base_orig,
                    display_name: None,
                    seen_suffixes: HashSet::new(),
                }
            });
            if entry.display_name.is_none() {
                entry.display_name = clean_label;
            }
            entry.seen_suffixes.insert(suffix);
        } else {
            let key = id.to_ascii_lowercase();
            let entry = accum.entry(key.clone()).or_insert_with(|| {
                order.push(key);
                FamilyAccum {
                    canonical_base: id.clone(),
                    display_name: None,
                    seen_suffixes: HashSet::new(),
                }
            });
            entry.canonical_base = id;
            if let Some(lbl) = display_name {
                entry.display_name = Some(lbl);
            }
        }
    }

    let mut out = Vec::with_capacity(order.len());
    let mut families: HashMap<String, AgyModelFamily> = HashMap::new();

    for key in order {
        let Some(entry) = accum.remove(&key) else {
            continue;
        };
        if entry.seen_suffixes.is_empty() {
            out.push(HarnessModelSpec {
                id: entry.canonical_base,
                display_name: entry.display_name,
                is_default: false,
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: None,
            });
        } else {
            let efforts: Vec<String> = AGY_EFFORT_SUFFIX_ORDER
                .iter()
                .filter(|e| entry.seen_suffixes.contains(**e))
                .map(|e| (*e).to_owned())
                .collect();
            families.insert(
                key,
                AgyModelFamily {
                    canonical_base: entry.canonical_base.clone(),
                    efforts: efforts.clone(),
                },
            );
            out.push(HarnessModelSpec {
                id: entry.canonical_base,
                display_name: entry.display_name,
                is_default: false,
                reasoning_efforts: efforts,
                default_reasoning_effort: None,
            });
        }
    }

    (out, families)
}

/// Parse `agy --output-format json models` (or TSV `agy models`) stdout into [`HarnessModelSpec`] items.
pub fn parse_agy_models_output(raw: &str) -> Vec<HarnessModelSpec> {
    parse_agy_models_with_families(raw).0
}

const SESSION_LOST_MARKERS: &[&str] = &[
    "unknown conversation",
    "session not found",
    "no such conversation",
    "trajectory not found",
];

const SSH_SESSION_ENV_KEYS: &[&str] = &["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"];

const AUTH_REQUIRED_MARKERS: &[&str] = &[
    "authentication required. please visit the url to log in",
    "paste the authorization code here and press enter",
    "please sign in to view",
    "select login method",
];

const MAX_STDERR_TAIL_LINES: usize = 32;
const CONTROL_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(15);
const BTW_CLEAN_TIMEOUT: Duration = Duration::from_secs(5);
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const READER_CLEANUP_JOIN_TIMEOUT: Duration = Duration::from_secs(1);
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
const AGY_BRIDGE_PLUGIN_NAME: &str = "chobits-bridge";
const AGY_WORKER_SETTINGS_FILENAME: &str = "worker-settings.json";
const AGY_PTY_COLS: u16 = 120;
const AGY_PTY_ROWS: u16 = 32;
const AGY_PTY_SCROLLBACK: usize = 500;
static AGY_SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());
const COLD_BOOT_READY_TIMEOUT: Duration = Duration::from_secs(20);
const AGY_MODAL_KEY_DELAY: Duration = Duration::from_millis(150);
const MAX_FEEDBACK_DISMISS_ATTEMPTS: u8 = 3;
const DEFAULT_PROMPT_START_TIMEOUT: Duration = Duration::from_secs(20);
const AGY_USAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const AGY_MODELS_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const PROMPT_ENTER_SETTLE: Duration = Duration::from_millis(250);
const PROMPT_ENTER_RETRY_AFTER: Duration = Duration::from_millis(2500);
const CANCEL_ESCAPE_TIMEOUT: Duration = Duration::from_secs(2);

fn agy_prompt_start_timeout() -> Duration {
    if let Ok(raw) = std::env::var("CHOBITS_AGY_PROMPT_START_TIMEOUT_MS")
        && let Ok(ms) = raw.trim().parse::<u64>()
    {
        return Duration::from_millis(ms.max(100));
    }
    DEFAULT_PROMPT_START_TIMEOUT
}

static PLUGIN_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

fn exit_status_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|sig| -sig))
        .unwrap_or(-1)
}

fn pty_flags() -> Vec<String> {
    ["--mode", "auto", "--dangerously-skip-permissions"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn pipe_flags() -> Vec<String> {
    [
        "--input-format", "text", "--output-format", "stream-json",
        "--disable-slash-commands",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(pty_flags())
    .collect()
}

/// Return `true` when `text` indicates that the target `agy` conversation no longer exists.
pub fn is_session_lost_message(text: &str) -> bool {
    let low = text.to_lowercase();
    if low.is_empty() {
        return false;
    }
    if SESSION_LOST_MARKERS.iter().any(|m| low.contains(m)) {
        return true;
    }
    if low.contains("conversation") && low.contains("not found") {
        return true;
    }
    if low.contains("trajectory") && low.contains("not found") {
        return true;
    }
    if low.contains("--conversation")
        && (low.contains("rejected") || low.contains("unknown") || low.contains("not found"))
    {
        return true;
    }
    false
}

/// Return `true` when `text` indicates `agy` fell back to interactive OAuth login.
pub fn is_auth_required_message(text: &str) -> bool {
    let low = text.trim().to_lowercase();
    if low.is_empty() {
        return false;
    }
    AUTH_REQUIRED_MARKERS.iter().any(|m| low.contains(m))
}

/// Format an actionable auth error message, adding an SSH file-auth hint when relevant.
pub fn format_agy_auth_error(detail: &str, env: &HashMap<String, String>) -> String {
    let trimmed = detail.trim();
    let base = if trimmed.is_empty() {
        "agy authentication required (interactive OAuth cannot run in background worker)"
    } else {
        trimmed
    };
    let has_ssh = SSH_SESSION_ENV_KEYS
        .iter()
        .any(|k| env.get(*k).is_some_and(|v| !v.is_empty()));
    if has_ssh {
        format!(
            "{base} (SSH session detected; agy uses file-based auth under SSH — \
             run 'agy login' or unset SSH_CONNECTION)"
        )
    } else {
        format!("{base} (run 'agy login' or check keyring access)")
    }
}

/// Extract a conversation/session ID from nested event containers or top-level keys.
pub fn extract_session_id(obj: &Map<String, Value>) -> String {
    for container_key in ["init", "result", "step_update", "session"] {
        if let Some(sub) = obj.get(container_key).and_then(Value::as_object) {
            for key in ["conversation_id", "session_id"] {
                if let Some(val) = sub.get(key).and_then(Value::as_str) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
        }
    }
    for key in ["conversation_id", "session_id"] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

/// Extract assistant response text from an `assistant`/`message`/`text`/`text_delta` object.
pub fn extract_assistant_text_from_message(obj: &Map<String, Value>) -> String {
    let msg = obj
        .get("message")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    if let Some(content) = msg.get("content") {
        if let Some(s) = content.as_str() {
            return s.to_owned();
        }
        if let Some(arr) = content.as_array() {
            let mut parts: Vec<String> = Vec::new();
            for block in arr {
                if let Some(bmap) = block.as_object() {
                    let txt = bmap
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            bmap.get("content")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(t) = txt {
                        parts.push(t.to_owned());
                    }
                } else if let Some(s) = block.as_str()
                    && !s.is_empty()
                {
                    parts.push(s.to_owned());
                }
            }
            if !parts.is_empty() {
                return parts.concat();
            }
        }
    }
    for key in ["text", "response", "final_text"] {
        if let Some(s) = msg.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return s.to_owned();
        }
    }
    String::new()
}

fn first_trimmed_str_in(params: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = params.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Extract a concise 1-line preview from `agy` tool parameters.
pub fn summarize_agy_tool_params(tool_name: &str, params: Option<&Value>) -> String {
    let Some(map) = params.and_then(Value::as_object) else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let lower_tool = tool_name.trim().to_lowercase();
    if ["command", "shell", "exec", "bash"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) = first_trimmed_str_in(map, &["toolSummary", "CommandLine", "command", "cmd"])
    {
        return val;
    }
    if ["file", "read", "write", "edit", "replace", "view", "sed"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) =
            first_trimmed_str_in(map, &["Path", "TargetFile", "AbsolutePath", "path", "file_path"])
    {
        let p = val.trim_end_matches('/');
        let parts: Vec<&str> = p.split('/').filter(|seg| !seg.is_empty()).collect();
        return if parts.len() >= 2 {
            format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
        } else if let Some(last) = parts.last() {
            (*last).to_owned()
        } else {
            p.to_owned()
        };
    }
    if ["search", "grep", "find", "web"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) =
            first_trimmed_str_in(map, &["Query", "query", "Pattern", "pattern", "SearchPath", "url"])
    {
        return val;
    }
    if ["subagent", "agent", "message"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) =
            first_trimmed_str_in(map, &["Role", "TypeName", "Recipient", "Description"])
    {
        return val;
    }
    if let Some(val) = first_trimmed_str_in(
        map,
        &["toolSummary", "Description", "Path", "Query", "CommandLine", "url"],
    ) {
        return val;
    }
    for val in map.values() {
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

fn python_str_or_empty(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::Array(a)) if a.is_empty() => String::new(),
        Some(Value::Object(m)) if m.is_empty() => String::new(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn first_truthy_str(map: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        let s = python_str_or_empty(map.get(*key));
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn first_truthy_str_pair(primary: &Map<String, Value>, fallback: &Map<String, Value>, key: &str) -> String {
    let a = python_str_or_empty(primary.get(key));
    if !a.is_empty() {
        return a;
    }
    python_str_or_empty(fallback.get(key))
}

/// Translate an `agy` `step_update` payload into the common v1 working-status ABI.
pub fn translate_agy_step_update(su: &Map<String, Value>) -> Option<WorkerStatusEvent> {
    let step_type = python_str_or_empty(su.get("step_type"))
        .trim()
        .to_lowercase();
    if matches!(step_type.as_str(), "user_input" | "system_message" | "") {
        return None;
    }

    let ev_id = su
        .get("step_index")
        .and_then(Value::as_i64)
        .map(|idx| format!("agy-step-{idx}"));

    let state_raw = python_str_or_empty(su.get("state"))
        .trim()
        .to_uppercase();
    let status = match state_raw.as_str() {
        "DONE" | "COMPLETED" | "SUCCEEDED" => "done",
        "ERROR" | "FAILED" | "CANCELED" | "CANCELLED" => "error",
        _ => "running",
    };

    let duration_ms = su.get("duration_seconds").and_then(|v| {
        let secs = v.as_f64()?;
        if !secs.is_finite() {
            return None;
        }
        let ms = (secs * 1000.0).round_ties_even();
        if ms <= 0.0 {
            Some(0u64)
        } else {
            Some(ms as u64)
        }
    });

    if step_type == "tool" {
        let tool_info = su.get("tool_info").and_then(Value::as_object);
        let raw_name = su
            .get("tool_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tool_info
                    .and_then(|ti| ti.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("tool");
        let tool_name = raw_name.trim();
        let detail = summarize_agy_tool_params(tool_name, tool_info.and_then(|ti| ti.get("parameters")));
        return Some(make_status_event(
            ev_id.as_deref(),
            "tool",
            status,
            tool_name,
            &detail,
            None,
            duration_ms,
        ));
    }

    if matches!(step_type.as_str(), "thought" | "thinking" | "reasoning") {
        let text = first_trimmed_str_in(su, &["thought", "response", "text", "text_delta", "delta"])
            .unwrap_or_default();
        return Some(make_status_event(
            ev_id.as_deref(),
            "thought",
            status,
            "thinking",
            &text,
            None,
            duration_ms,
        ));
    }

    if matches!(
        step_type.as_str(),
        "agent_response" | "assistant_message" | "response"
    ) {
        if state_raw.is_empty()
            && su.get("text_delta").is_some_and(Value::is_string)
            && ev_id.is_none()
        {
            return None;
        }
        let text = first_trimmed_str_in(su, &["response", "text", "text_delta", "delta"])
            .unwrap_or_default();
        return Some(make_status_event(
            ev_id.as_deref(),
            "response",
            status,
            "responding",
            &text,
            None,
            duration_ms,
        ));
    }

    None
}

/// Write UTF-8 `prompt` to `stdin` and drop it for EOF, tolerating `BrokenPipe` / early exit.
pub fn deliver_stdin_best_effort(stdin: Option<ChildStdin>, prompt: &str) -> Result<(), String> {
    let mut pipe = stdin.ok_or_else(|| "Process stdin pipe is not available".to_owned())?;
    let _ = pipe.write_all(prompt.as_bytes());
    let _ = pipe.flush();
    drop(pipe);
    Ok(())
}

/// Resolve the `agy` binary path: `CHOBITS_AGY_BIN` -> `worker.agy.binary` -> `worker.agy_bin` -> `which("agy")` -> `"agy"`.
pub fn resolve_agy_binary(cfg: &WorkerConfig) -> String {
    if let Ok(env_bin) = std::env::var("CHOBITS_AGY_BIN")
        && !env_bin.is_empty()
    {
        return env_bin;
    }
    if let Some(worker) = cfg.worker_section() {
        if let Some(agy_cfg) = worker.get("agy").and_then(Value::as_object)
            && let Some(bin) = agy_cfg.get("binary")
        {
            let s = python_str_or_empty(Some(bin));
            if !s.is_empty() {
                return s;
            }
        }
        if let Some(bin) = worker.get("agy_bin") {
            let s = python_str_or_empty(Some(bin));
            if !s.is_empty() {
                return s;
            }
        }
    }
    which("agy")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "agy".to_owned())
}

fn spawn_line_reader<R, F>(
    stream: R,
    on_line: F,
    max_bytes: usize,
) -> (JoinHandle<()>, mpsc::Receiver<()>)
where
    R: Read + Send + 'static,
    F: FnMut(String) + Send + 'static,
{
    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        read_stream_lines(stream, on_line, max_bytes);
        let _ = done_tx.send(());
    });
    (handle, done_rx)
}

fn spawn_json_line_reader<R, F>(
    stream: R,
    on_line: F,
    cfg: JsonStreamConfig,
) -> (JoinHandle<()>, mpsc::Receiver<()>)
where
    R: Read + Send + 'static,
    F: FnMut(JsonStreamLine) + Send + 'static,
{
    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        read_json_stream_lines(stream, on_line, cfg);
        let _ = done_tx.send(());
    });
    (handle, done_rx)
}

fn join_reader_timeout(handle: Option<JoinHandle<()>>, done_rx: Option<mpsc::Receiver<()>>, timeout: Duration) {
    if let Some(rx) = done_rx {
        if rx.recv_timeout(timeout).is_ok()
            && let Some(h) = handle
        {
            let _ = h.join();
        }
    } else if let Some(h) = handle {
        let _ = h.join();
    }
}

fn terminate_proc_slot(proc_slot: &Mutex<Option<Child>>) {
    let mut guard = lock_unpoisoned(proc_slot);
    if let Some(child) = guard.as_mut() {
        terminate_child_process_group(child, TERMINATE_GRACE);
    }
}

fn try_wait_proc_slot(proc_slot: &Mutex<Option<Child>>) -> Option<ExitStatus> {
    let mut guard = lock_unpoisoned(proc_slot);
    let child = guard.as_mut()?;
    child.try_wait().ok().flatten()
}

fn wait_proc_slot_timeout(proc_slot: &Mutex<Option<Child>>, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = try_wait_proc_slot(proc_slot) {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return try_wait_proc_slot(proc_slot);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn trigger_abort(
    reason: &str,
    abort_reason: &Mutex<Option<String>>,
    aborted: &AtomicBool,
    proc_slot: &Mutex<Option<Child>>,
) {
    if !reason.is_empty() {
        let mut r = lock_unpoisoned(abort_reason);
        if r.is_none() {
            *r = Some(reason.to_owned());
        }
    }
    aborted.store(true, Ordering::Release);
    terminate_proc_slot(proc_slot);
}

fn run_with_timeout(
    cmd: &[String],
    env: &HashMap<String, String>,
    timeout: Duration,
    capture_pipes: bool,
) -> Result<Option<(ExitStatus, Vec<u8>, Vec<u8>)>, String> {
    let (stdout_cfg, stderr_cfg) = if capture_pipes {
        (Stdio::piped(), Stdio::piped())
    } else {
        (Stdio::null(), Stdio::null())
    };
    let mut child = get_default_spawner()
        .spawn(cmd, None, Some(env), Stdio::null(), stdout_cfg, stderr_cfg)
        .map_err(|e| e.to_string())?;

    let t_out = child.stdout.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        })
    });
    let t_err = child.stderr.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child_process_group(&mut child, TERMINATE_GRACE);
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                terminate_child_process_group(&mut child, TERMINATE_GRACE);
                return Err(e.to_string());
            }
        }
    };

    let Some(status) = status else {
        return Ok(None);
    };
    let out = t_out.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = t_err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Some((status, out, err)))
}

fn push_stderr_tail(tail: &mut VecDeque<String>, line: String) {
    tail.push_back(line);
    while tail.len() > MAX_STDERR_TAIL_LINES {
        tail.pop_front();
    }
}

fn parse_json_object_line(line: &str) -> Option<Map<String, Value>> {
    let stripped = line.trim();
    if !stripped.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(stripped) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn validate_effort_hint(ctx: &TurnContext) -> Result<Option<String>, String> {
    ctx.effort_flag_value()
}

fn parse_agy_usage_json(value: &Value) -> Option<Vec<chobits_core::QuotaGroup>> {
    let groups = value.pointer("/command/data/groups").or_else(|| value.get("groups"))?.as_array()?;
    if groups.is_empty() {
        return None;
    }
    groups.iter().map(|group| {
        let name = group.get("name")?.as_str()?.trim();
        let model_prefixes = match name.to_ascii_lowercase().as_str() {
            "gemini" | "gemini models" => vec!["gemini-".into()],
            "other" | "claude and gpt models" => vec!["claude-".into(), "gpt-".into()],
            _ => return None,
        };
        let mut limiting: Option<chobits_core::QuotaGroup> = None;
        for bucket in group.get("buckets")?.as_array()? {
            let fraction = bucket.get("remaining_fraction")?.as_f64()?;
            if !(0.0..=1.0).contains(&fraction) {
                return None;
            }
            let remaining_pct = (fraction * 10000.0).round() / 100.0;
            let reset_at = chobits_core::parse_reset_timestamp(bucket.get("reset_time"));
            if limiting.as_ref().is_none_or(|g| remaining_pct < g.remaining_pct ||
                (remaining_pct == g.remaining_pct && reset_at > g.reset_at)) {
                limiting = Some(chobits_core::QuotaGroup {
                    name: name.to_owned(),
                    model_prefixes: model_prefixes.clone(),
                    window: bucket.get("window").and_then(Value::as_str).unwrap_or("quota").to_owned(),
                    remaining_pct,
                    reset_at,
                });
            }
        }
        limiting
    }).collect()
}

fn agy_usage_balance(slot_id: &str, out: &[u8]) -> SlotBalanceReport {
    let parse = |bytes: &[u8]| {
        serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|val| parse_agy_usage_json(&val))
    };
    // Accept a pretty-printed document or a JSON event amid CLI diagnostics.
    let parsed = parse(out).or_else(|| out.rsplit(|b| *b == b'\n').find_map(parse));
    match parsed {
        Some(quota_groups) => SlotBalanceReport {
            probe_started_at: chobits_core::probe_start(),
            slot_id: slot_id.to_owned(),
            remaining_pct: None,
            reset_at: None,
            health: chobits_core::SlotHealth::Ready,
            quota_groups,
            quota_hint: None,
            measured: true,
        },
        None => build_unavailable_balance_report(slot_id, "No valid quota data from agy usage"),
    }
}

fn agy_failure_reason(reason: &str) -> bool {
    matches!(reason, "ERROR" | "FAILED" | "NOT_FOUND") || is_rate_limit_error(reason)
}

fn agy_failure_summary(
    status: &str,
    reason: &str,
    error: &str,
    stderr: &str,
    rc: i32,
) -> Option<String> {
    let reason = reason.to_ascii_uppercase();
    if rc == 0 && error.is_empty() && !agy_failure_reason(status) && !agy_failure_reason(&reason) {
        return None;
    }
    let detail = if error.is_empty() { stderr } else { error };
    // Preserve the structured limit code even when the CLI only prints a generic detail.
    if is_rate_limit_error(status) || is_rate_limit_error(&reason) {
        let code = if is_rate_limit_error(status) {
            status
        } else {
            &reason
        };
        return Some(if detail.is_empty() {
            format!("agy stopped with {code}")
        } else {
            format!("{code}: {detail}")
        });
    }
    Some(if detail.is_empty() {
        format!("agy failed (status {status}, reason {reason}, exit {rc})")
    } else {
        detail.to_owned()
    })
}

fn format_auth_failure_summary(auth_detail: &str, env: &HashMap<String, String>) -> String {
    let mut msg = "agy authentication required (interactive OAuth cannot run in background worker)".to_owned();
    if !auth_detail.is_empty() && !auth_detail.to_lowercase().contains("authentication required") {
        msg = format!("{msg}: {auth_detail}");
    }
    format_agy_auth_error(&msg, env)
}

#[derive(Default)]
struct TurnParseState {
    resume_confirmed: bool,
    held_frames: Vec<String>,
    held_status_events: Vec<WorkerStatusEvent>,
    held_usage: Option<WorkerRunUsage>,
    observed_sid: String,
    streamed_deltas: Vec<String>,
    last_step_response: String,
    last_assistant_text: String,
    result_response: Option<String>,
    result_status: String,
    result_error: String,
    finished_reason: String,
    saw_session_lost: bool,
    session_lost_summary: String,
    saw_structured_event: bool,
    saw_auth_required: bool,
    auth_required_msg: String,
    stderr_lines: VecDeque<String>,
    usage_acc: chobits_core::UsageAccumulator,
}

impl TurnParseState {
    fn new(bound_sid: &str, is_resume: bool) -> Self {
        Self {
            resume_confirmed: !is_resume,
            observed_sid: bound_sid.to_owned(),
            ..Default::default()
        }
    }

    fn confirm_resume(&mut self) -> (Vec<String>, Vec<WorkerStatusEvent>) {
        if self.resume_confirmed {
            return (Vec::new(), Vec::new());
        }
        self.resume_confirmed = true;
        let frames = std::mem::take(&mut self.held_frames);
        let statuses = std::mem::take(&mut self.held_status_events);
        (frames, statuses)
    }

    fn take_held_usage(&mut self) -> Option<WorkerRunUsage> {
        if self.resume_confirmed {
            self.held_usage.take()
        } else {
            None
        }
    }

    fn emit_or_hold(&mut self, line: String, out: &mut Vec<String>) {
        if self.resume_confirmed {
            out.push(line);
        } else {
            self.held_frames.push(line);
        }
    }

    fn emit_status_or_hold(&mut self, ev: Option<WorkerStatusEvent>, out: &mut Vec<WorkerStatusEvent>) {
        let Some(event) = ev else {
            return;
        };
        if self.resume_confirmed {
            out.push(event);
        } else {
            self.held_status_events.push(event);
        }
    }

    fn emit_usage_or_hold(
        &mut self,
        usage: Option<WorkerRunUsage>,
        out: &mut Option<WorkerRunUsage>,
    ) {
        let Some(u) = usage else {
            return;
        };
        if self.resume_confirmed {
            *out = Some(u);
        } else {
            self.held_usage = Some(u);
        }
    }
}

struct TurnCleanup<'a> {
    adapter: &'a AgyWorkerAdapter,
    ctx: &'a TurnContext,
    abort_tok: u64,
    proc_slot: Arc<Mutex<Option<Child>>>,
    out_join: Option<JoinHandle<()>>,
    out_done: Option<mpsc::Receiver<()>>,
    err_join: Option<JoinHandle<()>>,
    err_done: Option<mpsc::Receiver<()>>,
    btw_cleanup: Option<(String, String, Arc<Mutex<String>>, HashMap<String, String>)>,
    _agent_turn_guard: Option<ActiveTurnGuard>,
}

impl Drop for TurnCleanup<'_> {
    fn drop(&mut self) {
        self.ctx.set_abort_handler(None);
        self.adapter.unregister_abort(self.abort_tok);
        if try_wait_proc_slot(&self.proc_slot).is_none() {
            terminate_proc_slot(&self.proc_slot);
        }
        join_reader_timeout(
            self.out_join.take(),
            self.out_done.take(),
            READER_CLEANUP_JOIN_TIMEOUT,
        );
        join_reader_timeout(
            self.err_join.take(),
            self.err_done.take(),
            READER_CLEANUP_JOIN_TIMEOUT,
        );
        if let Some((resolved_bin, bound_sid, ephem_sid_mu, env)) = self.btw_cleanup.take() {
            let ephem_sid = lock_unpoisoned(&ephem_sid_mu).clone();
            if !ephem_sid.is_empty() && ephem_sid != bound_sid {
                let clean_cmd = vec![
                    resolved_bin,
                    "conversations".to_owned(),
                    "clean".to_owned(),
                    "--yes".to_owned(),
                    ephem_sid,
                ];
                if let Ok(slot) = self.adapter.resolve_active_slot_home(self.ctx)
                    && let Ok(cmd) = self.adapter.cfg.harness_utility_command(&clean_cmd, slot.as_deref())
                {
                    let _ = run_with_timeout(&cmd, &env, BTW_CLEAN_TIMEOUT, false);
                }
            }
        }
    }
}

/// Resolve the `agy` execution transport: `CHOBITS_AGY_TRANSPORT` -> `worker.agy.transport` -> `"acp"`.
///
/// Defaults to `"acp"`; supports explicit PTY and pipe modes.
pub fn resolve_agy_transport(cfg: &WorkerConfig) -> String {
    if let Ok(raw) = std::env::var("CHOBITS_AGY_TRANSPORT") {
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            return norm;
        }
    }
    if let Some(worker) = cfg.worker_section()
        && let Some(agy_cfg) = worker.get("agy").and_then(Value::as_object)
        && let Some(raw) = agy_cfg.get("transport").and_then(Value::as_str)
    {
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            return norm;
        }
    }
    "acp".to_owned()
}

fn write_file_if_changed_atomic(path: &Path, content: &str) -> Result<(), WorkerError> {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    let parent = path.parent().ok_or_else(|| {
        WorkerError::Config(format!("plugin path has no parent: {}", path.display()))
    })?;
    let seq = PLUGIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp.{}.{nanos}.{seq}",
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(WorkerError::Config(format!(
            "failed to write {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

/// Stage the `chobits-bridge` plugin (`plugin.json` + camelCase `hooks.json`) atomically and
/// idempotently under `<home_dir>/.gemini/config/plugins/chobits-bridge/`.
pub fn ensure_agy_bridge_plugin(home_dir: &Path) -> Result<PathBuf, WorkerError> {
    let plugin_dir = home_dir
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join(AGY_BRIDGE_PLUGIN_NAME);
    std::fs::create_dir_all(&plugin_dir).map_err(|err| {
        WorkerError::Config(format!(
            "failed to create agy bridge plugin dir {}: {err}",
            plugin_dir.display()
        ))
    })?;

    let relay_cmd = resolve_hook_relay_command("agy-chan");
    let plugin_json = serde_json::to_string_pretty(&json!({
        "name": AGY_BRIDGE_PLUGIN_NAME
    }))
    .map_err(|err| WorkerError::Config(err.to_string()))?
        + "\n";

    let flat_handler = json!([
        {
            "type": "command",
            "command": relay_cmd,
            "timeout": 10
        }
    ]);
    let grouped_handler = json!([
        {
            "matcher": "*",
            "hooks": [
                {
                    "type": "command",
                    "command": relay_cmd,
                    "timeout": 10
                }
            ]
        }
    ]);
    let hooks_json = serde_json::to_string_pretty(&json!({
        AGY_BRIDGE_PLUGIN_NAME: {
            "SessionStart": flat_handler,
            "PreInvocation": flat_handler,
            "PostInvocation": flat_handler,
            "Stop": flat_handler,
            "PreToolUse": grouped_handler,
            "PostToolUse": grouped_handler
        }
    }))
    .map_err(|err| WorkerError::Config(err.to_string()))?
        + "\n";

    write_file_if_changed_atomic(&plugin_dir.join("plugin.json"), &plugin_json)?;
    write_file_if_changed_atomic(&plugin_dir.join("hooks.json"), &hooks_json)?;
    Ok(plugin_dir)
}

/// Stage a worker-managed `worker-settings.json` inside `plugin_dir` to harden `agy` PTY TUI
/// behavior without mutating the account's user-facing `settings.json`, merging `trusted_workspace`
/// into `trustedWorkspaces` atomically.
pub fn ensure_agy_worker_settings(
    plugin_dir: &Path,
    trusted_workspace: Option<&Path>,
) -> Result<PathBuf, WorkerError> {
    let _guard = lock_unpoisoned(&AGY_SETTINGS_WRITE_LOCK);
    std::fs::create_dir_all(plugin_dir).map_err(|err| {
        WorkerError::Config(format!(
            "failed to create agy worker settings dir {}: {err}",
            plugin_dir.display()
        ))
    })?;
    let settings_path = plugin_dir.join(AGY_WORKER_SETTINGS_FILENAME);

    let mut trusted_workspaces: BTreeSet<String> = BTreeSet::new();
    if let Ok(existing_raw) = std::fs::read_to_string(&settings_path)
        && let Ok(Value::Object(existing_map)) = serde_json::from_str::<Value>(&existing_raw)
        && let Some(arr) = existing_map
            .get("trustedWorkspaces")
            .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    trusted_workspaces.insert(trimmed.to_owned());
                }
            }
        }
    }
    if let Some(ws) = trusted_workspace {
        let canon = realpath_best_effort(ws).to_string_lossy().into_owned();
        let trimmed = canon.trim();
        if !trimmed.is_empty() {
            trusted_workspaces.insert(trimmed.to_owned());
        }
    }

    let mut settings = Map::new();
    settings.insert("agentViewOnStart".to_owned(), json!(false));
    settings.insert("colorScheme".to_owned(), json!("terminal"));
    settings.insert("editorMode".to_owned(), json!("default"));
    settings.insert("hideActiveItems".to_owned(), json!(true));
    settings.insert("notifications".to_owned(), json!(false));
    settings.insert("sharedServer".to_owned(), json!("off"));
    settings.insert("showFeedbackSurvey".to_owned(), json!(false));
    settings.insert("showThinking".to_owned(), json!(false));
    settings.insert("showTips".to_owned(), json!(false));
    settings.insert("usageIndicators".to_owned(), json!([]));
    if !trusted_workspaces.is_empty() {
        let list: Vec<String> = trusted_workspaces.into_iter().collect();
        settings.insert("trustedWorkspaces".to_owned(), json!(list));
    }

    let content = serde_json::to_string_pretty(&Value::Object(settings))
        .map_err(|err| WorkerError::Config(err.to_string()))?
        + "\n";
    write_file_if_changed_atomic(&settings_path, &content)?;
    Ok(settings_path)
}

fn apply_agy_pty_tui_env(env: &mut HashMap<String, String>) {
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    env.insert("AGY_CLI_HIDE_LOGO".to_owned(), "1".to_owned());
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned());
    env.insert(
        "AGY_CLI_DISABLE_ESCAPE_SEQUENCE_OPTIMIZATIONS".to_owned(),
        "1".to_owned(),
    );
    env.insert("AGY_CLI_OSC94".to_owned(), "off".to_owned());
    env.insert("AGY_CLI_OSC7501".to_owned(), "off".to_owned());
    env.insert("AGY_CLI_GRAPHICS".to_owned(), "off".to_owned());
    env.insert("AGY_CLI_DISABLE_INLINE_MERMAID".to_owned(), "1".to_owned());
    env.insert("AGY_CLI_DISABLE_LATEX".to_owned(), "1".to_owned());
}

fn is_agy_color_scheme_modal(visible_lower: &str) -> bool {
    visible_lower.contains("choose your color scheme")
}

fn is_agy_tos_modal(visible_lower: &str) -> bool {
    visible_lower.contains("terms of service & data use")
        || (visible_lower.contains("terms of service") && visible_lower.contains("[done]"))
        || visible_lower.contains("agree to help improve antigravity")
}

fn is_agy_trust_modal(visible_lower: &str) -> bool {
    visible_lower.contains("do you trust the contents of this project")
        || visible_lower.contains("yes, i trust this folder")
        || visible_lower.contains("trust this project")
}

fn is_agy_feedback_survey_modal(visible_lower: &str) -> bool {
    (visible_lower.contains("1-3 select") && visible_lower.contains("esc dismiss"))
        || visible_lower.contains("what went wrong? select a category")
        || ((visible_lower.contains("feedback survey")
            || visible_lower.contains("how is antigravity")
            || visible_lower.contains("rate this session")
            || visible_lower.contains("rate antigravity")
            || visible_lower.contains("quick feedback"))
            && (visible_lower.contains("esc dismiss")
                || visible_lower.contains("esc to dismiss")
                || visible_lower.contains("not now")))
}

fn is_agy_blocking_modal(visible_lower: &str) -> bool {
    is_agy_color_scheme_modal(visible_lower)
        || is_agy_tos_modal(visible_lower)
        || is_agy_trust_modal(visible_lower)
        || is_agy_feedback_survey_modal(visible_lower)
        || visible_lower.contains("select login method")
        || visible_lower.contains("↑/↓ navigate")
}

fn dismiss_agy_feedback_survey_if_visible(
    visible_text: &str,
    pty: &PtySession,
    dismiss_remaining: &mut u8,
) -> bool {
    let vis_low = visible_text.to_lowercase();
    if *dismiss_remaining == 0 || !is_agy_feedback_survey_modal(&vis_low) {
        return false;
    }
    *dismiss_remaining -= 1;
    let _ = pty.send_key(TerminalKey::Escape);
    thread::sleep(AGY_MODAL_KEY_DELAY);
    true
}

fn has_agy_focused_button(visible_lower: &str, label: &str) -> bool {
    let bytes = visible_lower.as_bytes();
    let label_bytes = label.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j > i + 1 && visible_lower[j..].starts_with(label) {
                let end = j + label_bytes.len();
                let boundary = end == bytes.len()
                    || !matches!(bytes[end], b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
                if boundary {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Dismiss Antigravity CLI onboarding and workspace-trust modals safely.
///
/// On the "Terms of Service & Data Use" screen, focus starts on the agreement checkbox where
/// `Enter` toggles it. We NEVER press `Enter` on that checkbox — instead we navigate
/// `Down` -> `Right` -> `Enter` on `[Done]`.
fn handle_agy_startup_modals(
    visible_text: &str,
    pty: &PtySession,
    handled_modals: &Mutex<HashSet<String>>,
) -> bool {
    let vis_low = visible_text.to_lowercase();
    if vis_low.trim().is_empty() {
        return false;
    }

    if is_agy_color_scheme_modal(&vis_low) {
        if lock_unpoisoned(handled_modals).insert("color_scheme".to_owned()) {
            let _ = pty.send_key(TerminalKey::Enter);
            thread::sleep(AGY_MODAL_KEY_DELAY);
            return true;
        }
        return false;
    }

    if is_agy_tos_modal(&vis_low) {
        if has_agy_focused_button(&vis_low, "done") {
            if lock_unpoisoned(handled_modals).insert("tos_confirm".to_owned()) {
                let _ = pty.send_key(TerminalKey::Enter);
                thread::sleep(AGY_MODAL_KEY_DELAY);
                return true;
            }
        } else if has_agy_focused_button(&vis_low, "previous") {
            if lock_unpoisoned(handled_modals).insert("tos_right".to_owned()) {
                let _ = pty.send_key(TerminalKey::Right);
                thread::sleep(AGY_MODAL_KEY_DELAY);
                return true;
            }
        } else if lock_unpoisoned(handled_modals).insert("tos_down".to_owned()) {
            // Focus is on the agreement checkbox: ONLY press Down, never Enter.
            let _ = pty.send_key(TerminalKey::Down);
            thread::sleep(AGY_MODAL_KEY_DELAY);
            return true;
        }
        return false;
    }

    if is_agy_trust_modal(&vis_low) {
        if lock_unpoisoned(handled_modals).insert("trust".to_owned()) {
            let mut no_selected_idx: Option<usize> = None;
            let mut yes_idx: Option<usize> = None;
            for (idx, line) in visible_text.lines().enumerate() {
                let trimmed = line.trim().to_lowercase();
                if trimmed.contains("yes, i trust") || (trimmed.contains("yes") && trimmed.contains("trust")) {
                    yes_idx = Some(idx);
                }
                if trimmed.starts_with('>')
                    && (trimmed.contains("no, exit") || (trimmed.contains("no,") && !trimmed.contains("yes")))
                {
                    no_selected_idx = Some(idx);
                }
            }
            if let Some(no_idx) = no_selected_idx {
                let move_key = match yes_idx {
                    Some(y) if y < no_idx => TerminalKey::Up,
                    _ => TerminalKey::Down,
                };
                let _ = pty.send_key(move_key);
                thread::sleep(AGY_MODAL_KEY_DELAY);
            }
            let _ = pty.send_key(TerminalKey::Enter);
            thread::sleep(AGY_MODAL_KEY_DELAY);
            return true;
        }
        return false;
    }

    false
}

fn is_agy_prompt_ready(visible_text: &str, trust_handled: bool) -> bool {
    let low = visible_text.to_lowercase();
    if is_agy_color_scheme_modal(&low)
        || is_agy_tos_modal(&low)
        || is_agy_feedback_survey_modal(&low)
        || low.contains("select login method")
    {
        return false;
    }
    if low.contains("? for shortcuts") || low.contains("shift+tab to cycle") {
        return trust_handled || !is_agy_trust_modal(&low);
    }
    if is_agy_blocking_modal(&low) {
        return false;
    }
    visible_text.lines().any(|line| line.trim() == ">")
}

fn extract_hook_session_id(payload: &Value) -> String {
    for key in ["conversationId", "conversation_id", "sessionId", "session_id"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

fn extract_hook_transcript_path(payload: &Value) -> Option<String> {
    for key in ["transcriptPath", "transcript_path"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn last_non_empty_screen_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .unwrap_or("")
        .to_owned()
}

fn is_planner_response_record(val: &Value) -> bool {
    val.get("type")
        .or_else(|| val.get("step_type"))
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("PLANNER_RESPONSE"))
}

fn is_user_input_record(val: &Value) -> bool {
    val.get("type")
        .or_else(|| val.get("step_type"))
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("USER_INPUT"))
}

fn record_has_tool_calls(val: &Value) -> bool {
    match val.get("tool_calls").or_else(|| val.get("toolCalls")) {
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        _ => false,
    }
}

struct PendingTools {
    order: Vec<String>,
    by_id: HashMap<String, (String, String, Instant)>,
    next_synthetic_id: u64,
}

impl PendingTools {
    fn new() -> Self {
        Self {
            order: Vec::new(),
            by_id: HashMap::new(),
            next_synthetic_id: 0,
        }
    }

    fn start(&mut self, raw_id: Option<&str>, name: &str, detail: &str) -> String {
        let id = match raw_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => explicit.to_owned(),
            None => {
                self.next_synthetic_id += 1;
                format!("agy-tool-{}", self.next_synthetic_id)
            }
        };
        if !self.by_id.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.by_id
            .insert(id.clone(), (name.to_owned(), detail.to_owned(), Instant::now()));
        id
    }

    fn finish_one(
        &mut self,
        raw_id: Option<&str>,
        name_fallback: &str,
        detail_fallback: &str,
        status: &str,
    ) -> WorkerStatusEvent {
        let key = raw_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|id| self.by_id.contains_key(*id))
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.order
                    .iter()
                    .rev()
                    .find(|id| {
                        self.by_id
                            .get(*id)
                            .is_some_and(|(n, _, _)| n == name_fallback)
                    })
                    .cloned()
            });
        if let Some(matched_id) = key
            && let Some((name, detail, started_at)) = self.by_id.remove(&matched_id)
        {
            self.order.retain(|item| item != &matched_id);
            let duration_ms = started_at.elapsed().as_millis() as u64;
            return make_status_event(
                Some(&matched_id),
                "tool",
                status,
                &name,
                &detail,
                None,
                Some(duration_ms),
            );
        }
        let fallback_id = raw_id.map(str::trim).filter(|s| !s.is_empty());
        make_status_event(
            fallback_id,
            "tool",
            status,
            name_fallback,
            detail_fallback,
            None,
            None,
        )
    }

    fn close_all_done(&mut self) -> Vec<WorkerStatusEvent> {
        let ids = std::mem::take(&mut self.order);
        let mut events = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some((name, detail, started_at)) = self.by_id.remove(&id) {
                let duration_ms = started_at.elapsed().as_millis() as u64;
                events.push(make_status_event(
                    Some(&id),
                    "tool",
                    "done",
                    &name,
                    &detail,
                    None,
                    Some(duration_ms),
                ));
            }
        }
        self.by_id.clear();
        events
    }
}

const AGY_LARGE_TRANSCRIPT_LINE_BYTES: usize = 64 * 1024;
const AGY_COMPACT_PREVIEW_BYTES: usize = 4 * 1024;

fn agy_transcript_path(home: &Path, sid: &str) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("brain")
        .join(sid)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

fn has_truncated_fields(val: &Value) -> bool {
    val.get("truncated_fields")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty())
}

fn step_indices_compatible(compact: &Value, full: &Value) -> bool {
    match (
        compact.get("step_index").and_then(Value::as_u64),
        full.get("step_index").and_then(Value::as_u64),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn compact_large_tool_call_args(frame_val: &mut Value) -> bool {
    let mut changed = false;
    let key = if frame_val.get("tool_calls").and_then(Value::as_array).is_some() {
        "tool_calls"
    } else if frame_val.get("toolCalls").and_then(Value::as_array).is_some() {
        "toolCalls"
    } else {
        return false;
    };
    let Some(arr) = frame_val.get_mut(key).and_then(Value::as_array_mut) else {
        return false;
    };
    for item in arr.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        for arg_key in ["args", "parameters"] {
            if let Some(arg_val) = obj.get_mut(arg_key) {
                match arg_val {
                    Value::String(s) if s.len() > AGY_COMPACT_PREVIEW_BYTES => {
                        *s = truncate_valid_utf8(s, AGY_COMPACT_PREVIEW_BYTES);
                        changed = true;
                    }
                    Value::Object(map) => {
                        for v in map.values_mut() {
                            if let Value::String(s) = v
                                && s.len() > AGY_COMPACT_PREVIEW_BYTES
                            {
                                *s = truncate_valid_utf8(s, AGY_COMPACT_PREVIEW_BYTES);
                                changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    changed
}

#[derive(Debug, Default)]
struct AgyTranscriptState {
    primary: TranscriptTailer,
    full: FullTranscriptLineCursor,
}

impl AgyTranscriptState {
    fn new() -> Self {
        Self::default()
    }

    fn path(&self) -> Option<&Path> {
        self.primary.path()
    }

    fn set_path(&mut self, path: impl Into<PathBuf>) {
        let next = path.into();
        let full_path = if next.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
            Some(next.with_file_name("transcript_full.jsonl"))
        } else {
            None
        };
        self.primary.set_path(next);
        self.full.set_path(full_path);
    }

    fn snap_to_eof(&mut self) {
        self.primary.snap_to_eof();
        self.full.snap_to_eof();
    }

    fn close_files(&mut self) {
        self.primary.close_file();
        self.full.close_file();
    }

    #[cfg(test)]
    fn has_open_files(&self) -> bool {
        self.primary.has_open_file() || self.full.has_open_file()
    }

    fn read_enriched_records(&mut self) -> Vec<(String, Value, Option<Value>, Option<String>)> {
        let indexed = self.primary.read_new_indexed_records();
        let mut out = Vec::with_capacity(indexed.len());
        for (line_idx, raw_line, val) in indexed {
            let mut full_final_content: Option<String> = None;
            let mut full_rec_opt: Option<Value> = None;

            if has_truncated_fields(&val)
                && let Some(full_rec) = self.full.read_record_at(line_idx)
                && step_indices_compatible(&val, &full_rec)
            {
                if let Some(fc) = full_rec.get("content").and_then(Value::as_str)
                    && is_planner_response_record(&val)
                    && !record_has_tool_calls(&val)
                    && !fc.is_empty()
                {
                    full_final_content = Some(fc.to_owned());
                }
                full_rec_opt = Some(full_rec);
            }

            let frame_line = if raw_line.len() > AGY_LARGE_TRANSCRIPT_LINE_BYTES {
                let mut preview_val = val.clone();
                let mut changed = false;
                if let Some(content) = preview_val.get("content").and_then(Value::as_str)
                    && content.len() > AGY_COMPACT_PREVIEW_BYTES
                {
                    if full_final_content.is_none()
                        && is_planner_response_record(&val)
                        && !record_has_tool_calls(&val)
                    {
                        full_final_content = Some(content.to_owned());
                    }
                    let preview = truncate_valid_utf8(content, AGY_COMPACT_PREVIEW_BYTES);
                    if let Some(map) = preview_val.as_object_mut() {
                        map.insert("content".to_owned(), Value::String(preview));
                        changed = true;
                    }
                }
                if compact_large_tool_call_args(&mut preview_val) {
                    changed = true;
                }
                if changed {
                    serde_json::to_string(&preview_val).unwrap_or(raw_line)
                } else {
                    raw_line
                }
            } else {
                raw_line
            };
            out.push((frame_line, val, full_rec_opt, full_final_content));
        }
        out
    }
}

struct WarmAgyPty {
    pty: PtySession,
    hook_session: HookSessionHandle,
    agent_session: AgentSessionHandle,
    transcript: Mutex<AgyTranscriptState>,
    observed_sid: Mutex<String>,
    handled_modals: Mutex<HashSet<String>>,
    hook_cursor: Mutex<usize>,
    closed: AtomicBool,
}

impl WarmAgyPty {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.hook_session.set_responder(None);
            lock_unpoisoned(&self.transcript).close_files();
            self.pty.terminate(TERMINATE_GRACE);
        }
    }
}

#[derive(Clone)]
struct WarmAgyPtyHandle(Arc<WarmAgyPty>);

impl std::ops::Deref for WarmAgyPtyHandle {
    type Target = WarmAgyPty;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl WarmChild for WarmAgyPtyHandle {
    fn is_alive(&self) -> bool {
        !self.0.closed.load(Ordering::Acquire) && self.0.pty.is_alive()
    }

    fn close(&self) {
        self.0.close();
    }
}

struct PtyTurnCleanup<'a> {
    adapter: &'a AgyWorkerAdapter,
    ctx: &'a TurnContext,
    abort_tok: u64,
    warm: Option<WarmAgyPtyHandle>,
    _agent_turn_guard: Option<ActiveTurnGuard>,
}

impl PtyTurnCleanup<'_> {
    fn finish(mut self, key: chobits_core::WarmPoolKey, outcome: TurnState, cancelled_or_aborted: bool) {
        if let Some(w) = self.warm.take() {
            w.hook_session.set_responder(None);
            lock_unpoisoned(&w.transcript).close_files();
            self.adapter
                .warm_pool
                .release(key, w, outcome, cancelled_or_aborted);
        }
    }
}

impl Drop for PtyTurnCleanup<'_> {
    fn drop(&mut self) {
        self.ctx.set_abort_handler(None);
        self.adapter.unregister_abort(self.abort_tok);
        if let Some(w) = self.warm.take() {
            w.close();
        }
    }
}

/// Antigravity CLI adapter with pooled ACP sessions and explicit PTY and pipe transports.
pub struct AgyWorkerAdapter {
    pub cfg: WorkerConfig,
    pub harness_name: String,
    pub agy_bin: String,
    hook_bridge: Arc<HookBridgeServer>,
    agent_bridge: Arc<AgentBridgeServer>,
    warm_pool: WarmSessionPool<WarmAgyPtyHandle>,
    acp_pool: WarmSessionPool<acp::AgyAcpProcess>,
    #[cfg(test)]
    acp_handshake_timeout_override: Mutex<Option<Duration>>,
    #[cfg(test)]
    acp_cancel_grace_override: Mutex<Option<Duration>>,
    active_aborts: Mutex<(u64, HashMap<u64, (Option<String>, AbortCallback)>)>,
    staged_host_plugin_dirs: Mutex<HashSet<PathBuf>>,
    discovered_model_families: Mutex<HashMap<String, AgyModelFamily>>,
    #[cfg(test)]
    env_override: Mutex<Option<HashMap<String, String>>>,
    #[cfg(test)]
    prompt_start_timeout_override: Mutex<Option<Duration>>,
}

impl AgyWorkerAdapter {
    pub fn new(cfg: WorkerConfig, agy_bin: impl Into<String>) -> Self {
        let harness_name = cfg.harness_name.clone();
        let hook_bridge =
            HookBridgeServer::bind().expect("failed to bind loopback hook bridge server");
        let agent_bridge = AgentBridgeServer::bind(&cfg.server_url)
            .expect("failed to bind loopback agent bridge server");
        let warm_pool = WarmSessionPool::new(
            cfg.max_warm_sessions,
            Duration::from_secs(cfg.session_idle_ttl_secs),
        );
        Self {
            acp_pool: WarmSessionPool::new(
                cfg.max_warm_sessions,
                Duration::from_secs(cfg.session_idle_ttl_secs),
            ),
            cfg,
            #[cfg(test)]
            acp_handshake_timeout_override: Mutex::new(None),
            #[cfg(test)]
            acp_cancel_grace_override: Mutex::new(None),
            harness_name,
            agy_bin: agy_bin.into(),
            hook_bridge,
            agent_bridge,
            warm_pool,
            active_aborts: Mutex::new((0, HashMap::new())),
            staged_host_plugin_dirs: Mutex::new(HashSet::new()),
            discovered_model_families: Mutex::new(HashMap::new()),
            #[cfg(test)]
            env_override: Mutex::new(None),
            #[cfg(test)]
            prompt_start_timeout_override: Mutex::new(None),
        }
    }
    #[cfg(test)]
    #[allow(dead_code)]
    fn set_acp_handshake_timeout_for_test(&self, timeout: Option<Duration>) {
        *lock_unpoisoned(&self.acp_handshake_timeout_override) = timeout;
    }

    #[cfg(test)]
    fn set_acp_cancel_grace_for_test(&self, grace: Option<Duration>) {
        *lock_unpoisoned(&self.acp_cancel_grace_override) = grace;
    }

    pub(crate) fn effective_acp_handshake_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(ov) = *lock_unpoisoned(&self.acp_handshake_timeout_override) {
            return ov;
        }
        acp::ACP_HANDSHAKE_TIMEOUT
    }

    pub(crate) fn effective_acp_cancel_grace(&self) -> Duration {
        #[cfg(test)]
        if let Some(ov) = *lock_unpoisoned(&self.acp_cancel_grace_override) {
            return ov;
        }
        acp::ACP_CANCEL_GRACE
    }

    fn resolve_cli_model_and_effort(
        &self,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let discovered = lock_unpoisoned(&self.discovered_model_families);
        resolve_agy_cli_model_and_effort(model_hint, effort_hint, &discovered)
    }

    fn resolve_cli_model_and_effort_minimized(
        &self,
        model_hint: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let discovered = lock_unpoisoned(&self.discovered_model_families);
        resolve_agy_cli_model_and_effort_minimized(model_hint, &discovered)
    }

    fn cleanup_staged_host_plugins(&self) {
        let dirs: Vec<PathBuf> = lock_unpoisoned(&self.staged_host_plugin_dirs)
            .drain()
            .collect();
        for dir in dirs {
            if dir.file_name().and_then(|s| s.to_str()) == Some(AGY_BRIDGE_PLUGIN_NAME) {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    fn register_abort(&self, slot_id: Option<&str>, cb: AbortCallback) -> u64 {
        let mut st = lock_unpoisoned(&self.active_aborts);
        st.0 += 1;
        let tok = st.0;
        st.1.insert(tok, (slot_id.map(ToOwned::to_owned), cb));
        tok
    }

    fn unregister_abort(&self, tok: u64) {
        let mut st = lock_unpoisoned(&self.active_aborts);
        st.1.remove(&tok);
    }

    fn check_slot_identity(
        &self,
        slot_home: &Path,
        expected_slot: Option<&str>,
    ) -> Result<(String, String), WorkerError> {
        let resolved_bin = which(&self.agy_bin).ok_or_else(|| {
            WorkerError::Preflight(format!("agy binary not found: {}", self.agy_bin))
        })?;
        let mut env = self.scrubbed_env_for_child(None);
        chobits_core::sandbox::apply_slot_environment(&mut env, slot_home, "agy");
        let cmd = vec![
            resolved_bin.to_string_lossy().into_owned(),
            "login".to_owned(),
            "--status".to_owned(),
        ];
        let cmd = self.cfg.harness_utility_command(&cmd, Some(slot_home))?;
        let outcome = run_with_timeout(&cmd, &env, PREFLIGHT_TIMEOUT, true).map_err(|err| {
            WorkerError::Preflight(format!("failed to invoke agy login --status: {err}"))
        })?;
        let Some((status, stdout, stderr)) = outcome else {
            return Err(WorkerError::Preflight(
                "agy login --status timed out after 15s".to_owned(),
            ));
        };
        if !status.success()
            && (String::from_utf8_lossy(&stderr).contains("not signed in")
                || String::from_utf8_lossy(&stdout).contains("not signed in"))
        {
            return Err(WorkerError::Preflight(
                "AGY login required: sign in again for this isolated account slot".into(),
            ));
        }
        if !status.success() {
            let err_txt = String::from_utf8_lossy(&stderr).trim().to_owned();
            let out_txt = String::from_utf8_lossy(&stdout).trim().to_owned();
            let detail = if !err_txt.is_empty() {
                err_txt
            } else {
                out_txt
            };
            return Err(WorkerError::Preflight(format_agy_auth_error(&detail, &env)));
        }

        let out = String::from_utf8_lossy(&stdout);
        let mut emails = out
            .split_whitespace()
            .map(|s| s.trim_matches(|c: char| !c.is_alphanumeric() && !"_+-".contains(c)))
            .filter(|s| {
                s.split_once('@').is_some_and(|(user, host)| {
                    !user.is_empty() && host.contains('.') && !host.contains('@')
                })
            });
        let Some(email) = emails.next().filter(|_| emails.next().is_none()) else {
            return Err(WorkerError::Preflight(
                "AGY authentication required: cannot confirm a unique signed-in account".into(),
            ));
        };
        let fp = sha256_hex(&format!("agy:{}", email.to_ascii_lowercase()));
        if let Some(slot_id) = expected_slot
            && !chobits_core::account_pool::slot_identity_matches(slot_home, slot_id, &fp)
        {
            return Err(WorkerError::Preflight(
                "AGY account identity mismatch or unverified legacy slot: please sign in again"
                    .into(),
            ));
        }
        Ok((fp, mask_email_or_label(email)))
    }

    pub(crate) fn resolve_active_slot_home(
        &self,
        ctx: &TurnContext,
    ) -> Result<Option<PathBuf>, String> {
        let Some(raw_slot) = ctx.account_slot_id.as_deref() else {
            return Ok(None);
        };
        let slot_id = validate_slot_id(raw_slot).map_err(|e| e.to_string())?;
        let home = resolve_slot_home(&ctx.config, &self.harness_name, slot_id)
            .map_err(|e| e.to_string())?;
        if !slot_home_has_credentials(&home) {
            ctx.report_slot_balance(build_logged_out_balance_report(
                slot_id,
                "Account slot credentials missing or logged out",
            ));
            return Err(format!("Account slot '{slot_id}' is not logged in"));
        }
        ensure_slot_home_dir(&home).map_err(|e| e.to_string())?;
        if let Err(err) = self.check_slot_identity(&home, Some(slot_id)) {
            let msg = err.to_string();
            self.report_slot_error_if_needed(ctx, &msg);
            return Err(msg);
        }
        Ok(Some(home))
    }

    fn probe_usage(&self, slot_home: &Path, slot_id: &str) -> SlotBalanceReport {
        let Some(bin) = which(&self.agy_bin) else {
            return build_unavailable_balance_report(slot_id, "agy binary not found");
        };
        let mut env = self.scrubbed_env_for_child(None);
        chobits_core::sandbox::apply_slot_environment(&mut env, slot_home, "agy");
        let args = vec![
            bin.to_string_lossy().into_owned(),
            "usage".into(),
            "--json".into(),
        ];
        let Ok(cmd) = self.cfg.harness_utility_command(&args, Some(slot_home)) else {
            return build_unavailable_balance_report(slot_id, "Could not prepare agy usage");
        };
        match run_with_timeout(&cmd, &env, AGY_USAGE_PROBE_TIMEOUT, true) {
            Ok(Some((status, out, _))) if status.success() => agy_usage_balance(slot_id, &out),
            Ok(Some((_, _, err))) if is_auth_expired_error(&String::from_utf8_lossy(&err)) => {
                build_auth_expired_balance_report(slot_id, "agy usage authentication failed")
            }
            Ok(Some((status, _, _))) => {
                build_unavailable_balance_report(slot_id, &format!("agy usage failed ({status})"))
            }
            Ok(None) => build_unavailable_balance_report(slot_id, "agy usage timed out"),
            Err(_) => build_unavailable_balance_report(slot_id, "Could not run agy usage"),
        }
    }

    fn report_slot_error_if_needed(&self, ctx: &TurnContext, err_msg: &str) {
        let Some(slot_id) = ctx.account_slot_id.as_deref() else {
            return;
        };
        if is_auth_expired_error(err_msg) || is_auth_required_message(err_msg) {
            ctx.report_slot_balance(build_auth_expired_balance_report(slot_id, err_msg));
        } else if is_rate_limit_error(err_msg) {
            // A turn error does not identify the affected model groups.
            // Only the provider's usage snapshot can establish slot exhaustion.
            if let Ok(home) = resolve_slot_home(&ctx.config, &self.harness_name, slot_id) {
                let started = chobits_core::probe_start();
                let mut report = self.probe_usage(&home, slot_id);
                report.probe_started_at = started;
                ctx.report_slot_balance(report);
            }
        } else if is_timeout_or_unavailable_error(err_msg) {
            ctx.report_slot_balance(build_unavailable_balance_report(slot_id, err_msg));
        }
    }

    fn scrubbed_env_for_child(&self, ctx: Option<&TurnContext>) -> HashMap<String, String> {
        let mut env = {
            #[cfg(test)]
            if let Some(ov) = lock_unpoisoned(&self.env_override).as_ref() {
                scrub_child_environment(Some(ov))
            } else {
                match ctx {
                    Some(c) => c.scrubbed_env(),
                    None => scrub_child_environment(None),
                }
            }
            #[cfg(not(test))]
            match ctx {
                Some(c) => c.scrubbed_env(),
                None => scrub_child_environment(None),
            }
        };
        env.entry("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned())
            .or_insert_with(|| "1".to_owned());
        env
    }

    #[cfg(test)]
    fn set_env_override_for_test(&self, env: Option<HashMap<String, String>>) {
        *lock_unpoisoned(&self.env_override) = env;
    }

    #[cfg(test)]
    fn set_prompt_start_timeout_for_test(&self, timeout: Option<Duration>) {
        *lock_unpoisoned(&self.prompt_start_timeout_override) = timeout;
    }

    fn effective_prompt_start_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(ov) = *lock_unpoisoned(&self.prompt_start_timeout_override) {
            return ov;
        }
        agy_prompt_start_timeout()
    }

    fn check_launch_preflight_with_env(&self, env: &HashMap<String, String>) -> Result<(), WorkerError> {
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return Err(WorkerError::Preflight(format!(
                "agy binary not found: {}",
                self.agy_bin
            )));
        };
        let cmd = vec![
            resolved_bin.to_string_lossy().into_owned(),
            "login".to_owned(),
            "--status".to_owned(),
        ];
        let cmd = self.cfg.harness_utility_command(&cmd, None)?;
        let outcome = run_with_timeout(&cmd, env, PREFLIGHT_TIMEOUT, true).map_err(|err| {
            WorkerError::Preflight(format!("failed to invoke agy login --status: {err}"))
        })?;
        let Some((status, stdout, stderr)) = outcome else {
            return Err(WorkerError::Preflight(
                "agy login --status timed out after 15s".to_owned(),
            ));
        };
        if !status.success() {
            let rc = exit_status_code(status);
            let err_txt = String::from_utf8_lossy(&stderr).trim().to_owned();
            let out_txt = String::from_utf8_lossy(&stdout).trim().to_owned();
            let src = if !err_txt.is_empty() {
                err_txt.as_str()
            } else {
                out_txt.as_str()
            };
            let detail = src
                .lines()
                .map(str::trim)
                .filter(|ln| !ln.is_empty())
                .next_back()
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("agy login --status exited with code {rc}"));
            return Err(WorkerError::ProviderLogin(format_agy_auth_error(
                &detail, env,
            )));
        }
        Ok(())
    }
}

impl HarnessAdapter for AgyWorkerAdapter {
    fn harness_name(&self) -> &str {
        &self.harness_name
    }

    fn supports_steer(&self) -> bool {
        resolve_agy_transport(&self.cfg) != "pipe"
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
    }

    fn check_launch_preflight(&self) -> Result<(), WorkerError> {
        let env = self.scrubbed_env_for_child(None);
        self.check_launch_preflight_with_env(&env)
    }

    fn abort_execution(&self) {
        let callbacks: Vec<AbortCallback> = {
            let st = lock_unpoisoned(&self.active_aborts);
            st.1.values().map(|(_, cb)| Arc::clone(cb)).collect()
        };
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn shutdown(&self) {
        self.warm_pool.close();
        self.acp_pool.close();
        self.abort_execution();
        self.cleanup_staged_host_plugins();
    }

    fn build_login_command(
        &self,
        slot_home: &Path,
    ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        let resolved_bin = which(&self.agy_bin).ok_or_else(|| {
            WorkerError::Preflight(format!("agy binary not found: {}", self.agy_bin))
        })?;
        let mut cmd = vec![resolved_bin.to_string_lossy().into_owned()];
        if let Ok(raw_args) = std::env::var("CHOBITS_AGY_LOGIN_ARGS")
            && !raw_args.trim().is_empty()
        {
            cmd.extend(raw_args.split_whitespace().map(str::to_owned));
        } else {
            cmd.push("login".to_owned());
            cmd.push("--no-browser".to_owned());
        }
        let mut env = HashMap::new();
        chobits_core::sandbox::apply_slot_environment(&mut env, slot_home, "agy");
        Ok((cmd, env))
    }

    fn verify_and_inspect_slot(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> Result<InspectedSlotAuth, WorkerError> {
        let staged = slot_home
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(".staging-"));
        let (fp, label) = self.check_slot_identity(slot_home, (!staged).then_some(slot_id))?;
        let balance = self.probe_usage(slot_home, slot_id);

        Ok(InspectedSlotAuth {
            account_fingerprint: fp,
            suggested_label: Some(label),
            balance,
        })
    }

    fn discover_models(&self, slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return Vec::new();
        };
        let mut env = self.scrubbed_env_for_child(None);
        if let Some(home) = slot_home {
            let Some(slot_id) = home
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
            else {
                return Vec::new();
            };
            if self.check_slot_identity(home, Some(slot_id)).is_err() {
                return Vec::new();
            }
            chobits_core::sandbox::apply_slot_environment(&mut env, home, "agy");
        }
        let cmd = vec![
            resolved_bin.to_string_lossy().into_owned(),
            "--output-format".to_owned(),
            "json".to_owned(),
            "models".to_owned(),
        ];
        let Ok(cmd) = self.cfg.harness_utility_command(&cmd, slot_home) else {
            return Vec::new();
        };
        let Ok(Some((status, stdout, _))) =
            run_with_timeout(&cmd, &env, AGY_MODELS_PROBE_TIMEOUT, true)
        else {
            return Vec::new();
        };
        if !status.success() {
            return Vec::new();
        }
        let (specs, families) = parse_agy_models_with_families(&String::from_utf8_lossy(&stdout));
        if !families.is_empty() {
            *lock_unpoisoned(&self.discovered_model_families) = families;
        }
        specs
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
        self.warm_pool.evict_slot(slot_id);
        self.acp_pool.evict_slot(slot_id);
        let callbacks: Vec<AbortCallback> = {
            let st = lock_unpoisoned(&self.active_aborts);
            st.1.values()
                .filter(|(s, _)| s.as_deref() == Some(slot_id))
                .map(|(_, cb)| Arc::clone(cb))
                .collect()
        };
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
        match resolve_agy_transport(&self.cfg).as_str() {
            "pipe" => self.execute_turn_pipe(ctx),
            "pty" => self.execute_turn_pty(ctx),
            _ => self.execute_turn_acp(ctx, &AgyHarnessOptions::default()),
        }
    }

    fn execute_btw(&self, ctx: &TurnContext, btw: &BtwRequest) -> TurnResult {
        // Execute an ephemeral read-only `/btw` query without `--conversation` or rebinding.
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return TurnResult::failed(
                format!("agy binary not found: {}", self.agy_bin),
                ctx.make_binding(""),
            );
        };
        let resolved_bin_str = resolved_bin.to_string_lossy().into_owned();
        let (cli_model, cli_effort) = if btw.minimize_effort {
            self.resolve_cli_model_and_effort_minimized(ctx.model_hint().as_deref())
        } else {
            let effort_val = match validate_effort_hint(ctx) {
                Ok(v) => v,
                Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
            };
            self.resolve_cli_model_and_effort(ctx.model_hint().as_deref(), effort_val.as_deref())
        };
        let perm_flags = pipe_flags();

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let mut raw_cmd = Vec::with_capacity(perm_flags.len() + 5);
        raw_cmd.push(resolved_bin_str.clone());
        raw_cmd.extend(perm_flags);
        if let Some(model) = cli_model {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model);
        }
        if let Some(effort) = cli_effort {
            raw_cmd.push("--effort".to_owned());
            raw_cmd.push(effort);
        }

        let agent_session = self.agent_bridge.register_session();
        let sandboxed_cmd = match ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home.as_deref(),
            Some(agent_session.url_file_dir()),
        ) {
            Ok(cmd) => cmd,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };
        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        agent_session.apply_env(&mut child_env);
        if let Some(ref home) = active_slot_home {
            chobits_core::sandbox::apply_slot_environment(&mut child_env, home, "agy");
        }
        let prompt = ctx.build_btw_prompt();

        let proc_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let proc_slot = Arc::clone(&proc_slot);
            Arc::new(move || trigger_abort("Aborted", &abort_reason, &aborted, &proc_slot))
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let agent_turn_guard =
            agent_session.activate_turn(ActiveAgentTurn::from_turn_context(ctx, true));
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
            btw_cleanup: None,
            _agent_turn_guard: Some(agent_turn_guard),
        };
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before BTW execution",
                ctx.make_binding(""),
            );
        }

        let ephemeral_sid = Arc::new(Mutex::new(String::new()));
        cleanup.btw_cleanup = Some((
            resolved_bin_str,
            bound_sid,
            Arc::clone(&ephemeral_sid),
            child_env.clone(),
        ));

        let parse_state = Arc::new(Mutex::new(TurnParseState::new("", false)));

        let mut child = match ctx.spawner().spawn(
            &sandboxed_cmd,
            Some(&ctx.working_dir),
            Some(&child_env),
            Stdio::piped(),
            Stdio::piped(),
            Stdio::piped(),
        ) {
            Ok(c) => c,
            Err(err) => {
                return TurnResult::failed(
                    format!("Failed to spawn agy: {err}"),
                    ctx.make_binding(""),
                );
            }
        };

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        *lock_unpoisoned(&proc_slot) = Some(child);

        if aborted.load(Ordering::Acquire) {
            terminate_proc_slot(&proc_slot);
        }

        if let Some(stdout) = stdout_pipe {
            let ps = Arc::clone(&parse_state);
            let eph = Arc::clone(&ephemeral_sid);
            let ctx_out = ctx.clone();
            let slot_out = Arc::clone(&proc_slot);
            let (h, rx) = spawn_json_line_reader(
                stdout,
                move |stream_line: JsonStreamLine| {
                    let line = stream_line.line;
                    let truncated_opt = (!stream_line.truncated_string_bytes.is_empty())
                        .then_some(&stream_line.truncated_string_bytes);
                    let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
                    let mut should_kill_auth = false;
                    let mut emit_line = true;
                    let mut usage_report: Option<chobits_core::WorkerRunUsage> = None;

                    let stripped = line.trim().to_owned();
                    let obj = parse_json_object_line(&line);

                    {
                        let mut st = lock_unpoisoned(&ps);
                        match obj {
                            None => {
                                if !st.saw_structured_event && is_auth_required_message(&line) {
                                    st.saw_auth_required = true;
                                    if st.auth_required_msg.is_empty() {
                                        st.auth_required_msg = stripped;
                                    }
                                    should_kill_auth = true;
                                    emit_line = false;
                                }
                            }
                            Some(map) => {
                                let ev_name = first_truthy_str(&map, &["event", "type"])
                                    .trim()
                                    .to_lowercase();
                                let ev_sid = extract_session_id(&map);
                                if !ev_sid.is_empty() {
                                    let mut eph_guard = lock_unpoisoned(&eph);
                                    if eph_guard.is_empty() {
                                        *eph_guard = ev_sid;
                                    }
                                }

                                if ev_name == "init" {
                                    st.saw_structured_event = true;
                                } else if ev_name == "step_update" {
                                    st.saw_structured_event = true;
                                    if let Some(u) = st.usage_acc.observe_agy_event_with_meta(
                                        &ev_name,
                                        &map,
                                        truncated_opt,
                                    ) {
                                        usage_report = Some(u);
                                    }
                                    let su = map
                                        .get("step_update")
                                        .and_then(Value::as_object)
                                        .unwrap_or(&map);
                                    let step_type = python_str_or_empty(su.get("step_type"))
                                        .trim()
                                        .to_lowercase();
                                    let delta = su
                                        .get("text_delta")
                                        .and_then(Value::as_str)
                                        .or_else(|| su.get("delta").and_then(Value::as_str));
                                    if let Some(d) = delta
                                        && !d.is_empty()
                                        && !matches!(
                                            step_type.as_str(),
                                            "thinking" | "thought" | "reasoning"
                                        )
                                    {
                                        st.streamed_deltas.push(d.to_owned());
                                    }
                                    if let Some(resp_part) =
                                        su.get("response").and_then(Value::as_str)
                                        && !resp_part.is_empty()
                                    {
                                        st.last_step_response = resp_part.to_owned();
                                    }
                                    if let Some(ev) = translate_agy_step_update(su) {
                                        status_to_emit.push(ev);
                                    }
                                } else if ev_name == "result" {
                                    st.saw_structured_event = true;
                                    if let Some(u) = st.usage_acc.observe_agy_event_with_meta(
                                        &ev_name,
                                        &map,
                                        truncated_opt,
                                    ) {
                                        usage_report = Some(u);
                                    }
                                    let res_obj = map
                                        .get("result")
                                        .and_then(Value::as_object)
                                        .unwrap_or(&map);
                                    let status_raw = first_truthy_str_pair(res_obj, &map, "status")
                                        .trim()
                                        .to_uppercase();
                                    let err_raw = first_truthy_str_pair(res_obj, &map, "error")
                                        .trim()
                                        .to_owned();
                                    let fin_raw =
                                        first_truthy_str_pair(res_obj, &map, "finished_reason")
                                            .trim()
                                            .to_lowercase();
                                    if !status_raw.is_empty() {
                                        st.result_status = status_raw;
                                    }
                                    if !err_raw.is_empty() {
                                        st.result_error = err_raw;
                                    }
                                    if !fin_raw.is_empty() {
                                        st.finished_reason = fin_raw;
                                    }
                                    let resp_val = res_obj
                                        .get("response")
                                        .and_then(Value::as_str)
                                        .or_else(|| map.get("final_text").and_then(Value::as_str));
                                    if let Some(rv) = resp_val {
                                        st.result_response = Some(rv.to_owned());
                                    }
                                } else if matches!(
                                    ev_name.as_str(),
                                    "assistant" | "message" | "text" | "text_delta"
                                ) {
                                    let txt = extract_assistant_text_from_message(&map);
                                    if !txt.is_empty() {
                                        st.last_assistant_text = txt;
                                    }
                                }
                            }
                        }
                    }

                    if emit_line {
                        ctx_out.emit_frames(&[line]);
                    }
                    for status_ev in status_to_emit {
                        ctx_out.emit_status_event(status_ev);
                    }
                    if should_kill_auth {
                        terminate_proc_slot(&slot_out);
                    }
                    if let Some(u) = usage_report {
                        ctx_out.report_usage(u);
                    }
                },
                JsonStreamConfig::pipe_rpc(),
            );
            cleanup.out_join = Some(h);
            cleanup.out_done = Some(rx);
        }

        if let Some(stderr) = stderr_pipe {
            let ps = Arc::clone(&parse_state);
            let ctx_err = ctx.clone();
            let slot_err = Arc::clone(&proc_slot);
            let (h, rx) = spawn_line_reader(
                stderr,
                move |line: String| {
                    let mut should_kill_auth = false;
                    let mut emit_line = true;
                    {
                        let mut st = lock_unpoisoned(&ps);
                        push_stderr_tail(&mut st.stderr_lines, line.clone());
                        if !st.saw_structured_event && is_auth_required_message(&line) {
                            st.saw_auth_required = true;
                            if st.auth_required_msg.is_empty() {
                                st.auth_required_msg = line.trim().to_owned();
                            }
                            should_kill_auth = true;
                            emit_line = false;
                        }
                    }
                    if emit_line {
                        ctx_err.emit_frames(&[line]);
                    }
                    if should_kill_auth {
                        terminate_proc_slot(&slot_err);
                    }
                },
                MAX_FRAME_LINE_BYTES,
            );
            cleanup.err_join = Some(h);
            cleanup.err_done = Some(rx);
        }

        if let Err(msg) = deliver_stdin_best_effort(stdin_pipe, &prompt) {
            return TurnResult::failed(msg, ctx.make_binding(""));
        }

        while try_wait_proc_slot(&proc_slot).is_none() {
            if let Some(ev) = ctx.poll_control(Some(CONTROL_POLL_TIMEOUT))
                && ev.kind == chobits_core::ControlKind::Cancel
            {
                let reason = if ev.instruction.is_empty() {
                    "Cancelled by server"
                } else {
                    ev.instruction.as_str()
                };
                trigger_abort(reason, &abort_reason, &aborted, &proc_slot);
                break;
            }
            if aborted.load(Ordering::Acquire) {
                terminate_proc_slot(&proc_slot);
                break;
            }
        }

        join_reader_timeout(
            cleanup.out_join.take(),
            cleanup.out_done.take(),
            READER_JOIN_TIMEOUT,
        );
        join_reader_timeout(
            cleanup.err_join.take(),
            cleanup.err_done.take(),
            READER_JOIN_TIMEOUT,
        );

        let rc = wait_proc_slot_timeout(&proc_slot, CHILD_WAIT_TIMEOUT)
            .map(exit_status_code)
            .unwrap_or(-1);

        if !aborted.load(Ordering::Acquire)
            && let Some(ev) = ctx.poll_control(Some(Duration::ZERO))
            && ev.kind == chobits_core::ControlKind::Cancel
        {
            let reason = if ev.instruction.is_empty() {
                "Cancelled by server"
            } else {
                ev.instruction.as_str()
            };
            trigger_abort(reason, &abort_reason, &aborted, &proc_slot);
        }

        if aborted.load(Ordering::Acquire) {
            let reason = lock_unpoisoned(&abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            return TurnResult::cancelled(reason, ctx.make_binding(""));
        }

        let (
            auth_hit,
            auth_detail,
            res_status,
            res_err,
            fin_reason,
            res_resp,
            deltas_joined,
            step_resp,
            asst_resp,
            err_tail,
        ) = {
            let st = lock_unpoisoned(&parse_state);
            (
                st.saw_auth_required && !st.saw_structured_event,
                st.auth_required_msg.clone(),
                st.result_status.clone(),
                st.result_error.clone(),
                st.finished_reason.clone(),
                st.result_response.clone(),
                st.streamed_deltas.concat(),
                st.last_step_response.clone(),
                st.last_assistant_text.clone(),
                st.stderr_lines.back().cloned().unwrap_or_default(),
            )
        };

        if auth_hit {
            let summary = format_auth_failure_summary(&auth_detail, &child_env);
            if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                ctx.report_slot_balance(build_auth_expired_balance_report(slot_id, &summary));
            }
            return TurnResult::failed(summary, ctx.make_binding(""));
        }

        if matches!(res_status.as_str(), "CANCELED" | "CANCELLED")
            || matches!(fin_reason.as_str(), "cancelled" | "canceled" | "interrupted")
        {
            let summary = if res_err.is_empty() {
                "Cancelled by agy".to_owned()
            } else {
                res_err
            };
            return TurnResult::cancelled(summary, ctx.make_binding(""));
        }

        if let Some(summary) = agy_failure_summary(&res_status, &fin_reason, &res_err, &err_tail, rc) {
            self.report_slot_error_if_needed(ctx, &summary);
            return TurnResult::failed(summary, ctx.make_binding(""));
        }

        let final_text = match res_resp {
            Some(r) if !r.is_empty() => r,
            _ => {
                if !deltas_joined.is_empty() {
                    deltas_joined
                } else if !step_resp.is_empty() {
                    step_resp
                } else {
                    asst_resp
                }
            }
        };
        TurnResult::completed(final_text, "", ctx.make_binding(""))
    }
}

impl Drop for AgyWorkerAdapter {
    fn drop(&mut self) {
        self.cleanup_staged_host_plugins();
    }
}

impl AgyWorkerAdapter {
    fn execute_turn_pty(&self, ctx: &TurnContext) -> TurnResult {
        // 1. Pre-flight checks strictly BEFORE ctx.enter_running()
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return TurnResult::failed(
                format!("agy binary not found: {}", self.agy_bin),
                ctx.make_binding(""),
            );
        };
        let effort_hint = match validate_effort_hint(ctx) {
            Ok(v) => v,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let perm_flags = pty_flags();

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let is_resume = !bound_sid.is_empty();
        let model_hint = ctx.model_hint();
        let (cli_model, cli_effort) =
            self.resolve_cli_model_and_effort(model_hint.as_deref(), effort_hint.as_deref());

        let existing_warm = if is_resume {
            let hit = self.warm_pool.take_existing_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &ctx.effective_permission,
                &ctx.working_dir,
                cli_model.as_deref(),
                cli_effort.as_deref(),
                ctx.account_slot_id.as_deref(),
            );
            if hit.is_none() {
                // agy 1.6.1 omits plugin/bridge hooks on cold `--conversation` resume, so
                // route cold resumes through one-shot stream-json pipe mode.
                return self.execute_turn_pipe(ctx);
            }
            hit
        } else {
            None
        };

        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        if let Some(ref home) = active_slot_home {
            child_env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
        }
        let effective_home = active_slot_home
            .clone()
            .or_else(|| {
                child_env
                    .get("HOME")
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
        let Some(plugin_home) = effective_home else {
            return TurnResult::failed(
                "HOME directory could not be resolved for agy bridge plugin",
                ctx.make_binding(&bound_sid),
            );
        };
        child_env.insert(
            "HOME".to_owned(),
            plugin_home.to_string_lossy().into_owned(),
        );
        let plugin_dir = match ensure_agy_bridge_plugin(&plugin_home) {
            Ok(dir) => dir,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid)),
        };
        let settings_path = match ensure_agy_worker_settings(&plugin_dir, Some(&ctx.working_dir)) {
            Ok(path) => path,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid)),
        };
        if active_slot_home.is_none() {
            lock_unpoisoned(&self.staged_host_plugin_dirs).insert(plugin_dir);
        }
        apply_agy_pty_tui_env(&mut child_env);

        let mut raw_cmd = Vec::with_capacity(perm_flags.len() + 9);
        raw_cmd.push(resolved_bin.to_string_lossy().into_owned());
        raw_cmd.extend(perm_flags);
        raw_cmd.push("--settings".to_owned());
        raw_cmd.push(settings_path.to_string_lossy().into_owned());
        if is_resume {
            raw_cmd.push("--conversation".to_owned());
            raw_cmd.push(bound_sid.clone());
        }
        if let Some(ref model) = cli_model {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model.clone());
        }
        if let Some(ref effort) = cli_effort {
            raw_cmd.push("--effort".to_owned());
            raw_cmd.push(effort.clone());
        }

        let prompt = ctx.build_prompt();

        // 2. Register per-attempt abort handler before seq=0 barrier
        let active_warm: Arc<Mutex<Option<WarmAgyPtyHandle>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let active_warm = Arc::clone(&active_warm);
            Arc::new(move || {
                let mut r = lock_unpoisoned(&abort_reason);
                if r.is_none() {
                    *r = Some("Aborted".to_owned());
                }
                drop(r);
                aborted.store(true, Ordering::Release);
                if let Some(w) = lock_unpoisoned(&active_warm).clone() {
                    w.close();
                }
            })
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let mut cleanup = PtyTurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            warm: existing_warm.clone(),
            _agent_turn_guard: None,
        };
        if let Some(ref existing) = existing_warm {
            *lock_unpoisoned(&active_warm) = Some(existing.clone());
        }
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before execution",
                ctx.make_binding(""),
            );
        }

        // 3. Acquire warm PTY or spawn a fresh one strictly after enter_running() returns Ok(true)
        let was_fresh = Arc::new(AtomicBool::new(false));
        let warm = if let Some(existing) = existing_warm {
            existing
        } else {
            let was_fresh_spawn = Arc::clone(&was_fresh);
            match self.warm_pool.acquire_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &ctx.effective_permission,
                &ctx.working_dir,
                cli_model.as_deref(),
                cli_effort.as_deref(),
                ctx.account_slot_id.as_deref(),
                |sid, _perm, canon_dir, _model, _effort| {
                    was_fresh_spawn.store(true, Ordering::Release);
                    let hook_session = self.hook_bridge.register_session();
                    let agent_session = self.agent_bridge.register_session();
                    let sandboxed_cmd = ctx.build_sandboxed_command_for_slot_with_bridge(
                        &raw_cmd,
                        active_slot_home.as_deref(),
                        Some(agent_session.url_file_dir()),
                    )?;
                    let mut spawn_env = child_env.clone();
                    spawn_env.insert(HOOK_BRIDGE_URL_ENV.to_owned(), hook_session.url());
                    agent_session.apply_env(&mut spawn_env);
                    let pty_cfg = PtyConfig {
                        cols: AGY_PTY_COLS,
                        rows: AGY_PTY_ROWS,
                        scrollback: AGY_PTY_SCROLLBACK,
                        working_dir: Some(canon_dir.to_path_buf()),
                        env: spawn_env,
                        scrub_env: false,
                        replace_env: true,
                        term: "xterm-256color".to_owned(),
                    };
                    let pty = PtySession::spawn(&sandboxed_cmd[0], &sandboxed_cmd[1..], pty_cfg)
                        .map_err(|err| {
                            WorkerError::Config(format!("Failed to spawn agy PTY: {err}"))
                        })?;
                    Ok(WarmAgyPtyHandle(Arc::new(WarmAgyPty {
                        pty,
                        hook_session,
                        agent_session,
                        transcript: Mutex::new(AgyTranscriptState::new()),
                        observed_sid: Mutex::new(sid.to_owned()),
                        handled_modals: Mutex::new(HashSet::new()),
                        hook_cursor: Mutex::new(0),
                        closed: AtomicBool::new(false),
                    })))
                },
            ) {
                Ok(w) => w,
                Err(err) => {
                    return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid));
                }
            }
        };

        *lock_unpoisoned(&active_warm) = Some(warm.clone());
        cleanup.warm = Some(warm.clone());
        let agent_turn_guard = warm
            .agent_session
            .activate_turn(ActiveAgentTurn::from_turn_context(ctx, false));
        cleanup._agent_turn_guard = Some(agent_turn_guard);

        if aborted.load(Ordering::Acquire) {
            let reason = lock_unpoisoned(&abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            let key = WarmSessionPool::<WarmAgyPtyHandle>::make_key_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &ctx.effective_permission,
                &ctx.working_dir,
                cli_model.as_deref(),
                cli_effort.as_deref(),
                ctx.account_slot_id.as_deref(),
            );
            cleanup.finish(key, TurnState::Cancelled, true);
            return TurnResult::cancelled(reason, ctx.make_binding(&bound_sid));
        }

        let is_fresh = was_fresh.load(Ordering::Acquire);
        let mut hook_cursor = if is_fresh {
            0
        } else {
            warm.hook_session.event_count()
        };
        *lock_unpoisoned(&warm.hook_cursor) = hook_cursor;

        let hold_for_resume = is_resume;
        let mut parse_state = TurnParseState::new(&bound_sid, hold_for_resume);
        if !is_fresh && bound_sid.is_empty() {
            let prev_sid = lock_unpoisoned(&warm.observed_sid).clone();
            if !prev_sid.is_empty() {
                parse_state.observed_sid = prev_sid;
            }
        }

        let steer_queue: Arc<Mutex<VecDeque<(u64, String)>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let stop_continued: Arc<Mutex<VecDeque<bool>>> = Arc::new(Mutex::new(VecDeque::new()));

        let make_release_key = |sid: &str| {
            WarmSessionPool::<WarmAgyPtyHandle>::make_key_for_slot(
                &ctx.parsed_address,
                sid,
                &ctx.effective_permission,
                &ctx.working_dir,
                cli_model.as_deref(),
                cli_effort.as_deref(),
                ctx.account_slot_id.as_deref(),
            )
        };

        let abort_cancelled = |cleanup: PtyTurnCleanup<'_>,
                               sid: &str,
                               abort_reason: &Mutex<Option<String>>,
                               make_key: &dyn Fn(&str) -> chobits_core::WarmPoolKey| {
            let reason = lock_unpoisoned(abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            cleanup.finish(make_key(sid), TurnState::Cancelled, true);
            TurnResult::cancelled(reason, ctx.make_binding(sid))
        };

        let mut feedback_dismiss_remaining = MAX_FEEDBACK_DISMISS_ATTEMPTS;

        // 4. Cold boot readiness loop (auto-dismiss trust modal once; catch session_lost / auth error)
        if is_fresh {
            let boot_deadline = Instant::now() + COLD_BOOT_READY_TIMEOUT;
            loop {
                if aborted.load(Ordering::Acquire) {
                    return abort_cancelled(cleanup, &bound_sid, &abort_reason, &make_release_key);
                }
                while let Some(ev) = ctx.poll_control(Some(Duration::ZERO)) {
                    match ev.kind {
                        chobits_core::ControlKind::Cancel => {
                            let reason = if ev.instruction.is_empty() {
                                "Cancelled by server".to_owned()
                            } else {
                                ev.instruction
                            };
                            cleanup.finish(make_release_key(&bound_sid), TurnState::Cancelled, true);
                            return TurnResult::cancelled(reason, ctx.make_binding(&bound_sid));
                        }
                        chobits_core::ControlKind::Steer => {
                            if ev.instruction.trim().is_empty() {
                                ctx.ack_steer(ev.steer_seq);
                            } else {
                                lock_unpoisoned(&steer_queue)
                                    .push_back((ev.steer_seq, ev.instruction));
                            }
                        }
                    }
                }

                let early_ready = warm
                    .hook_session
                    .events_since(hook_cursor)
                    .iter()
                    .any(|ev| matches!(ev.event_name.as_str(), "SessionStart" | "PreInvocation"));
                if early_ready {
                    break;
                }

                let vis = warm.pty.visible_text();

                if is_resume && is_session_lost_message(&vis) {
                    let summary = last_non_empty_screen_line(&vis);
                    let msg = if summary.is_empty() {
                        format!("Conversation {bound_sid} not found")
                    } else {
                        summary
                    };
                    cleanup.finish(make_release_key(&bound_sid), TurnState::SessionLost, true);
                    return TurnResult::session_lost(msg, ctx.make_binding(&bound_sid));
                }

                if is_auth_required_message(&vis) {
                    let detail = last_non_empty_screen_line(&vis);
                    let summary = format_auth_failure_summary(&detail, &child_env);
                    if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                        ctx.report_slot_balance(build_auth_expired_balance_report(
                            slot_id, &summary,
                        ));
                    }
                    cleanup.finish(make_release_key(&bound_sid), TurnState::Failed, true);
                    return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                }

                if handle_agy_startup_modals(&vis, &warm.pty, &warm.handled_modals)
                    || dismiss_agy_feedback_survey_if_visible(
                        &vis,
                        &warm.pty,
                        &mut feedback_dismiss_remaining,
                    )
                {
                    continue;
                }

                let trust_handled = lock_unpoisoned(&warm.handled_modals).contains("trust");
                if is_agy_prompt_ready(&vis, trust_handled) {
                    break;
                }

                if !warm.pty.is_alive() {
                    let drain_deadline = Instant::now() + Duration::from_millis(200);
                    let mut last_gen = warm.pty.screen_generation();
                    while Instant::now() < drain_deadline {
                        let remaining = drain_deadline.saturating_duration_since(Instant::now());
                        let (next_gen, _exit, reader_done) =
                            warm.pty.wait_screen_change(last_gen, remaining);
                        last_gen = next_gen;
                        if reader_done {
                            break;
                        }
                    }
                    let full = warm.pty.full_text();
                    let screen = if !full.trim().is_empty() { full } else { vis };
                    if is_resume && is_session_lost_message(&screen) {
                        let summary = last_non_empty_screen_line(&screen);
                        let msg = if summary.is_empty() {
                            format!("Conversation {bound_sid} not found")
                        } else {
                            summary
                        };
                        cleanup.finish(make_release_key(&bound_sid), TurnState::SessionLost, true);
                        return TurnResult::session_lost(msg, ctx.make_binding(&bound_sid));
                    }
                    if is_auth_required_message(&screen) {
                        let detail = last_non_empty_screen_line(&screen);
                        let summary = format_auth_failure_summary(&detail, &child_env);
                        if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                            ctx.report_slot_balance(build_auth_expired_balance_report(
                                slot_id, &summary,
                            ));
                        }
                        cleanup.finish(make_release_key(&bound_sid), TurnState::Failed, true);
                        return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                    }
                    let tail = last_non_empty_screen_line(&screen);
                    let summary = if tail.is_empty() {
                        format!(
                            "agy exited before prompt became ready (exit {:?})",
                            warm.pty.try_wait().ok().flatten()
                        )
                    } else {
                        tail
                    };
                    self.report_slot_error_if_needed(ctx, &summary);
                    cleanup.finish(make_release_key(&bound_sid), TurnState::Failed, true);
                    return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                }

                if Instant::now() >= boot_deadline {
                    let tail = last_non_empty_screen_line(&vis);
                    let summary = if tail.is_empty() {
                        "Timed out waiting for agy interactive prompt".to_owned()
                    } else {
                        format!("Timed out waiting for agy interactive prompt (screen: {tail})")
                    };
                    self.report_slot_error_if_needed(ctx, &summary);
                    cleanup.finish(make_release_key(&bound_sid), TurnState::Failed, true);
                    return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                }

                thread::sleep(CONTROL_POLL_TIMEOUT);
            }
        }

        // 5. Snap transcript to EOF on warm reuse or cold resume & install HookResponder for steering
        {
            let mut tailer = lock_unpoisoned(&warm.transcript);
            if tailer.path().is_none()
                && is_resume
                && !bound_sid.trim().is_empty()
                && let Some(home_dir) = child_env.get("HOME").filter(|h| !h.trim().is_empty())
            {
                let candidate = agy_transcript_path(Path::new(home_dir), &bound_sid);
                if candidate.is_file() {
                    tailer.set_path(candidate);
                }
            }
            if tailer.path().is_some() {
                tailer.snap_to_eof();
            }
        }

        let responder: HookResponder = {
            let steer_q = Arc::clone(&steer_queue);
            let stop_cont = Arc::clone(&stop_continued);
            let ctx_resp = ctx.clone();
            Arc::new(move |ev: &HookEvent| match ev.event_name.as_str() {
                "PreToolUse" => json!({"decision": "allow"}),
                "PreInvocation" | "PostInvocation" => {
                    let next_steer = lock_unpoisoned(&steer_q).pop_front();
                    if let Some((seq, instruction)) = next_steer {
                        ctx_resp.ack_steer(seq);
                        json!({"injectSteps": [{"userMessage": instruction}]})
                    } else {
                        json!({})
                    }
                }
                "Stop" => {
                    let next_steer = lock_unpoisoned(&steer_q).pop_front();
                    if let Some((seq, instruction)) = next_steer {
                        ctx_resp.ack_steer(seq);
                        lock_unpoisoned(&stop_cont).push_back(true);
                        json!({"decision": "continue", "reason": instruction})
                    } else {
                        lock_unpoisoned(&stop_cont).push_back(false);
                        json!({})
                    }
                }
                _ => json!({}),
            })
        };
        warm.hook_session.set_responder(Some(responder));

        if !is_fresh {
            while feedback_dismiss_remaining > 0 && warm.pty.is_alive() {
                let vis = warm.pty.visible_text();
                if dismiss_agy_feedback_survey_if_visible(
                    &vis,
                    &warm.pty,
                    &mut feedback_dismiss_remaining,
                ) || handle_agy_startup_modals(&vis, &warm.pty, &warm.handled_modals)
                {
                    continue;
                }
                break;
            }
        }

        // 6. Send sanitized prompt via bracketed paste + Enter
        let sanitized_prompt = sanitize_pty_prompt(&prompt);
        if let Err(err) = warm
            .pty
            .send_prompt_enter(&sanitized_prompt, PROMPT_ENTER_SETTLE)
        {
            if aborted.load(Ordering::Acquire) {
                return abort_cancelled(
                    cleanup,
                    &parse_state.observed_sid,
                    &abort_reason,
                    &make_release_key,
                );
            }
            let screen = {
                let f = warm.pty.full_text();
                if !f.trim().is_empty() {
                    f
                } else {
                    warm.pty.visible_text()
                }
            };
            if is_resume && is_session_lost_message(&screen) {
                let summary = last_non_empty_screen_line(&screen);
                let msg = if summary.is_empty() {
                    format!("Conversation {bound_sid} not found")
                } else {
                    summary
                };
                cleanup.finish(make_release_key(&bound_sid), TurnState::SessionLost, true);
                return TurnResult::session_lost(msg, ctx.make_binding(&bound_sid));
            }
            let summary = format!("Failed to send prompt to agy PTY: {err}");
            cleanup.finish(
                make_release_key(&parse_state.observed_sid),
                TurnState::Failed,
                true,
            );
            return TurnResult::failed(summary, ctx.make_binding(&parse_state.observed_sid));
        }

        let prompt_sent_at = Instant::now();
        let prompt_start_timeout = self.effective_prompt_start_timeout();
        let mut retried_enter = false;
        let mut resent_prompt_after_feedback = false;
        let mut saw_turn_hook = false;
        let mut pending_tools = PendingTools::new();
        let mut last_planner_final_text: Option<String> = None;
        let mut thought_seq: u64 = 0;

        let drain_transcript = |parse_state: &mut TurnParseState,
                                last_final: &mut Option<String>,
                                thought_seq: &mut u64,
                                out_frames: &mut Vec<String>,
                                out_statuses: &mut Vec<WorkerStatusEvent>,
                                out_usage: &mut Option<WorkerRunUsage>| {
            let records = lock_unpoisoned(&warm.transcript).read_enriched_records();
            for (raw_line, val, full_rec, full_final_content) in records {
                parse_state.emit_or_hold(raw_line, out_frames);
                if let Some(obj) = val.as_object() {
                    let u = parse_state
                        .usage_acc
                        .observe_agy_transcript_record_with_full(
                            obj,
                            full_rec.as_ref().and_then(Value::as_object),
                        );
                    parse_state.emit_usage_or_hold(u, out_usage);
                }
                if is_user_input_record(&val) {
                    *last_final = None;
                    continue;
                }
                if is_planner_response_record(&val) {
                    if let Some(thinking) = val
                        .get("thinking")
                        .or_else(|| val.get("thought"))
                        .and_then(Value::as_str)
                    {
                        let trimmed = thinking.trim();
                        if !trimmed.is_empty() {
                            *thought_seq += 1;
                            let id = format!("agy-thought-{thought_seq}");
                            parse_state.emit_status_or_hold(
                                Some(make_status_event(
                                    Some(&id),
                                    "thought",
                                    "done",
                                    "thinking",
                                    trimmed,
                                    None,
                                    None,
                                )),
                                out_statuses,
                            );
                        }
                    }
                    if !record_has_tool_calls(&val) {
                        if let Some(fc) = full_final_content {
                            *last_final = Some(fc);
                        } else if let Some(content) = val.get("content").and_then(Value::as_str)
                            && !content.is_empty()
                        {
                            *last_final = Some(content.to_owned());
                        }
                    }
                }
            }
        };

        // 7. Main event loop (50ms poll)
        let mut poll_ticks: u32 = 0;
        loop {
            let new_events = warm.hook_session.pop_new_events(&mut hook_cursor);
            if !new_events.is_empty() {
                *lock_unpoisoned(&warm.hook_cursor) = hook_cursor;
            }

            let mut stop_outcome: Option<StopOutcome> = None;

            for ev in new_events {
                let mut to_emit: Vec<String> = Vec::new();
                let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
                let mut usage_to_emit: Option<WorkerRunUsage> = None;
                let mut sid_to_bind: Option<String> = None;

                let raw_frame =
                    serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".to_owned());
                let ev_sid = extract_hook_session_id(&ev.payload);
                let ev_transcript = extract_hook_transcript_path(&ev.payload);
                if let Some(tp) = ev_transcript {
                    lock_unpoisoned(&warm.transcript).set_path(tp);
                }

                match ev.event_name.as_str() {
                    "SessionStart" | "PreInvocation" => {
                        saw_turn_hook = true;
                        let (ff, fs) = parse_state.confirm_resume();
                        to_emit.extend(ff);
                        status_to_emit.extend(fs);
                        if let Some(u) = parse_state.take_held_usage() {
                            usage_to_emit = Some(u);
                        }
                        if !ev_sid.is_empty() {
                            parse_state.observed_sid = ev_sid.clone();
                            *lock_unpoisoned(&warm.observed_sid) = ev_sid.clone();
                            sid_to_bind = Some(ev_sid);
                        }
                        if ev.event_name == "PreInvocation" {
                            drain_transcript(
                                &mut parse_state,
                                &mut last_planner_final_text,
                                &mut thought_seq,
                                &mut to_emit,
                                &mut status_to_emit,
                                &mut usage_to_emit,
                            );
                        }
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);
                    }
                    "PreToolUse" => {
                        saw_turn_hook = true;
                        let tc = ev
                            .payload
                            .get("toolCall")
                            .or_else(|| ev.payload.get("tool_call"))
                            .and_then(Value::as_object);
                        let raw_id = tc.and_then(|t| t.get("id")).and_then(Value::as_str);
                        let name = tc
                            .and_then(|t| t.get("name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("tool");
                        let args = tc.and_then(|t| t.get("args").or_else(|| t.get("parameters")));
                        let detail = summarize_agy_tool_params(name, args);
                        let id = pending_tools.start(raw_id, name, &detail);
                        parse_state.emit_status_or_hold(
                            Some(make_status_event(
                                Some(&id),
                                "tool",
                                "running",
                                name,
                                &detail,
                                None,
                                None,
                            )),
                            &mut status_to_emit,
                        );
                        drain_transcript(
                            &mut parse_state,
                            &mut last_planner_final_text,
                            &mut thought_seq,
                            &mut to_emit,
                            &mut status_to_emit,
                            &mut usage_to_emit,
                        );
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);
                    }
                    "PostToolUse" => {
                        saw_turn_hook = true;
                        let tc = ev
                            .payload
                            .get("toolCall")
                            .or_else(|| ev.payload.get("tool_call"))
                            .and_then(Value::as_object);
                        let raw_id = tc.and_then(|t| t.get("id")).and_then(Value::as_str);
                        let name = tc
                            .and_then(|t| t.get("name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("tool");
                        let args = tc.and_then(|t| t.get("args").or_else(|| t.get("parameters")));
                        let detail = summarize_agy_tool_params(name, args);
                        let has_err = !python_str_or_empty(ev.payload.get("error"))
                            .trim()
                            .is_empty();
                        let status = if has_err { "error" } else { "done" };
                        let status_ev = pending_tools.finish_one(raw_id, name, &detail, status);
                        parse_state.emit_status_or_hold(Some(status_ev), &mut status_to_emit);
                        drain_transcript(
                            &mut parse_state,
                            &mut last_planner_final_text,
                            &mut thought_seq,
                            &mut to_emit,
                            &mut status_to_emit,
                            &mut usage_to_emit,
                        );
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);
                    }
                    "PostInvocation" => {
                        saw_turn_hook = true;
                        for status_ev in pending_tools.close_all_done() {
                            parse_state.emit_status_or_hold(Some(status_ev), &mut status_to_emit);
                        }
                        drain_transcript(
                            &mut parse_state,
                            &mut last_planner_final_text,
                            &mut thought_seq,
                            &mut to_emit,
                            &mut status_to_emit,
                            &mut usage_to_emit,
                        );
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);
                    }
                    "Stop" => {
                        saw_turn_hook = true;
                        let (ff, fs) = parse_state.confirm_resume();
                        to_emit.extend(ff);
                        status_to_emit.extend(fs);
                        if let Some(u) = parse_state.take_held_usage() {
                            usage_to_emit = Some(u);
                        }
                        if !ev_sid.is_empty() {
                            parse_state.observed_sid = ev_sid.clone();
                            *lock_unpoisoned(&warm.observed_sid) = ev_sid.clone();
                            sid_to_bind = Some(ev_sid);
                        }
                        for status_ev in pending_tools.close_all_done() {
                            parse_state.emit_status_or_hold(Some(status_ev), &mut status_to_emit);
                        }
                        drain_transcript(
                            &mut parse_state,
                            &mut last_planner_final_text,
                            &mut thought_seq,
                            &mut to_emit,
                            &mut status_to_emit,
                            &mut usage_to_emit,
                        );
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);

                        let was_continued = lock_unpoisoned(&stop_continued)
                            .pop_front()
                            .unwrap_or(false);
                        if !was_continued {
                            let reason = ev
                                .payload
                                .get("terminationReason")
                                .or_else(|| ev.payload.get("termination_reason"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_ascii_uppercase();
                            let err = python_str_or_empty(ev.payload.get("error"))
                                .trim()
                                .to_owned();
                            stop_outcome = Some(if matches!(
                                reason.as_str(),
                                "USER_CANCELED" | "USER_CANCELLED" | "CANCELED" | "CANCELLED"
                            ) {
                                StopOutcome::Cancelled(if err.is_empty() {
                                    "Cancelled by agy".to_owned()
                                } else {
                                    err
                                })
                            } else if let Some(summary) = agy_failure_summary(&reason, "", &err, "", 0) {
                                StopOutcome::Failed(summary)
                            } else {
                                StopOutcome::Completed
                            });
                        }
                    }
                    _ => {
                        if !ev_sid.is_empty() && parse_state.resume_confirmed {
                            parse_state.observed_sid = ev_sid.clone();
                            *lock_unpoisoned(&warm.observed_sid) = ev_sid.clone();
                            sid_to_bind = Some(ev_sid);
                        }
                        parse_state.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }

                if let Some(sid) = sid_to_bind {
                    ctx.bind_session(&sid);
                }
                if !to_emit.is_empty() {
                    ctx.emit_frames(&to_emit);
                }
                for status_ev in status_to_emit {
                    ctx.emit_status_event(status_ev);
                }
                if let Some(u) = usage_to_emit {
                    ctx.report_usage(u);
                }

                if stop_outcome.is_some() {
                    break;
                }
            }

            if let Some(outcome) = stop_outcome {
                let final_sid = parse_state.observed_sid.clone();
                match outcome {
                    StopOutcome::Completed => {
                        let final_text = last_planner_final_text.unwrap_or_default();
                        cleanup.finish(make_release_key(&final_sid), TurnState::Completed, false);
                        return TurnResult::completed(final_text, "", ctx.make_binding(&final_sid));
                    }
                    StopOutcome::Cancelled(msg) => {
                        cleanup.finish(make_release_key(&final_sid), TurnState::Cancelled, true);
                        return TurnResult::cancelled(msg, ctx.make_binding(&final_sid));
                    }
                    StopOutcome::Failed(msg) => {
                        self.report_slot_error_if_needed(ctx, &msg);
                        cleanup.finish(make_release_key(&final_sid), TurnState::Failed, true);
                        return TurnResult::failed(msg, ctx.make_binding(&final_sid));
                    }
                }
            }

            if aborted.load(Ordering::Acquire) {
                return abort_cancelled(
                    cleanup,
                    &parse_state.observed_sid,
                    &abort_reason,
                    &make_release_key,
                );
            }

            // Handle late onboarding/trust/feedback modals, retry Enter once safely, and fail on prompt-start timeout.
            if !saw_turn_hook && warm.pty.is_alive() {
                let vis = warm.pty.visible_text();
                let _ = handle_agy_startup_modals(&vis, &warm.pty, &warm.handled_modals);
                if dismiss_agy_feedback_survey_if_visible(
                    &vis,
                    &warm.pty,
                    &mut feedback_dismiss_remaining,
                ) && !resent_prompt_after_feedback
                {
                    let _ = warm
                        .pty
                        .send_prompt_enter(&sanitized_prompt, PROMPT_ENTER_SETTLE);
                    resent_prompt_after_feedback = true;
                    retried_enter = false;
                }
                let vis_low = vis.to_lowercase();
                if is_resume && !parse_state.resume_confirmed && is_session_lost_message(&vis) {
                    let summary = last_non_empty_screen_line(&vis);
                    let msg = if summary.is_empty() {
                        format!("Conversation {bound_sid} not found")
                    } else {
                        summary
                    };
                    cleanup.finish(make_release_key(&bound_sid), TurnState::SessionLost, true);
                    return TurnResult::session_lost(msg, ctx.make_binding(&bound_sid));
                }
                if is_auth_required_message(&vis) {
                    let detail = last_non_empty_screen_line(&vis);
                    let summary = format_auth_failure_summary(&detail, &child_env);
                    if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                        ctx.report_slot_balance(build_auth_expired_balance_report(
                            slot_id, &summary,
                        ));
                    }
                    cleanup.finish(
                        make_release_key(&parse_state.observed_sid),
                        TurnState::Failed,
                        true,
                    );
                    return TurnResult::failed(summary, ctx.make_binding(&parse_state.observed_sid));
                }
                if !retried_enter
                    && !is_agy_blocking_modal(&vis_low)
                    && prompt_sent_at.elapsed() >= PROMPT_ENTER_RETRY_AFTER
                {
                    let _ = warm.pty.send_key(TerminalKey::Enter);
                    retried_enter = true;
                }
                if prompt_sent_at.elapsed() >= prompt_start_timeout {
                    let tail = last_non_empty_screen_line(&vis);
                    let summary = if tail.is_empty() {
                        "Timed out waiting for agy to start turn after submitting prompt"
                            .to_owned()
                    } else {
                        format!(
                            "Timed out waiting for agy to start turn after submitting prompt (screen: {tail})"
                        )
                    };
                    self.report_slot_error_if_needed(ctx, &summary);
                    cleanup.finish(
                        make_release_key(&parse_state.observed_sid),
                        TurnState::Failed,
                        true,
                    );
                    return TurnResult::failed(summary, ctx.make_binding(&parse_state.observed_sid));
                }
            }

            if !warm.pty.is_alive() {
                // One more check for hook events that may have raced right before child exit
                if warm.hook_session.event_count() > hook_cursor {
                    continue;
                }
                let drain_deadline = Instant::now() + Duration::from_millis(200);
                let mut last_gen = warm.pty.screen_generation();
                while Instant::now() < drain_deadline {
                    let remaining = drain_deadline.saturating_duration_since(Instant::now());
                    let (next_gen, _exit, reader_done) =
                        warm.pty.wait_screen_change(last_gen, remaining);
                    last_gen = next_gen;
                    if reader_done {
                        break;
                    }
                }
                let full = warm.pty.full_text();
                let vis = warm.pty.visible_text();
                let screen = if !full.trim().is_empty() { full } else { vis };
                if is_resume && !parse_state.resume_confirmed && is_session_lost_message(&screen) {
                    let summary = last_non_empty_screen_line(&screen);
                    let msg = if summary.is_empty() {
                        format!("Conversation {bound_sid} not found")
                    } else {
                        summary
                    };
                    cleanup.finish(make_release_key(&bound_sid), TurnState::SessionLost, true);
                    return TurnResult::session_lost(msg, ctx.make_binding(&bound_sid));
                }
                if is_auth_required_message(&screen) {
                    let detail = last_non_empty_screen_line(&screen);
                    let summary = format_auth_failure_summary(&detail, &child_env);
                    if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                        ctx.report_slot_balance(build_auth_expired_balance_report(
                            slot_id, &summary,
                        ));
                    }
                    cleanup.finish(
                        make_release_key(&parse_state.observed_sid),
                        TurnState::Failed,
                        true,
                    );
                    return TurnResult::failed(summary, ctx.make_binding(&parse_state.observed_sid));
                }
                let tail = last_non_empty_screen_line(&screen);
                let rc_opt = warm.pty.try_wait().ok().flatten();
                let summary = if !tail.is_empty() {
                    tail
                } else {
                    format!("agy exited unexpectedly (code {rc_opt:?})")
                };
                self.report_slot_error_if_needed(ctx, &summary);
                let final_sid = parse_state.observed_sid.clone();
                cleanup.finish(make_release_key(&final_sid), TurnState::Failed, true);
                return TurnResult::failed(summary, ctx.make_binding(&final_sid));
            }

            if let Some(ev) = ctx.poll_control(Some(CONTROL_POLL_TIMEOUT)) {
                match ev.kind {
                    chobits_core::ControlKind::Cancel => {
                        let reason = if ev.instruction.is_empty() {
                            "Cancelled by server".to_owned()
                        } else {
                            ev.instruction
                        };
                        let _ = warm.pty.send_key(TerminalKey::Escape);
                        let wait_deadline = Instant::now() + CANCEL_ESCAPE_TIMEOUT;
                        while Instant::now() < wait_deadline {
                            let saw_stop = warm
                                .hook_session
                                .events_since(hook_cursor)
                                .iter()
                                .any(|h| h.event_name == "Stop");
                            if saw_stop {
                                break;
                            }
                            if warm.pty.visible_text().to_lowercase().contains("interrupted") {
                                break;
                            }
                            if !warm.pty.is_alive() {
                                break;
                            }
                            thread::sleep(CONTROL_POLL_TIMEOUT);
                        }
                        let final_sid = parse_state.observed_sid.clone();
                        cleanup.finish(make_release_key(&final_sid), TurnState::Cancelled, true);
                        return TurnResult::cancelled(reason, ctx.make_binding(&final_sid));
                    }
                    chobits_core::ControlKind::Steer => {
                        lock_unpoisoned(&steer_queue).push_back((ev.steer_seq, ev.instruction));
                    }
                }
            }

            poll_ticks = poll_ticks.wrapping_add(1);
            if saw_turn_hook && parse_state.resume_confirmed && poll_ticks % 5 == 0 {
                let mut tick_frames = Vec::new();
                let mut tick_statuses = Vec::new();
                let mut tick_usage = None;
                drain_transcript(
                    &mut parse_state,
                    &mut last_planner_final_text,
                    &mut thought_seq,
                    &mut tick_frames,
                    &mut tick_statuses,
                    &mut tick_usage,
                );
                if !tick_frames.is_empty() {
                    ctx.emit_frames(&tick_frames);
                }
                for status_ev in tick_statuses {
                    ctx.emit_status_event(status_ev);
                }
                if let Some(u) = tick_usage {
                    ctx.report_usage(u);
                }
            }
        }
    }

    fn execute_turn_pipe(&self, ctx: &TurnContext) -> TurnResult {
        // 1. Non-prompt pre-flight checks strictly BEFORE ctx.enter_running()
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return TurnResult::failed(
                format!("agy binary not found: {}", self.agy_bin),
                ctx.make_binding(""),
            );
        };
        let effort_val = match validate_effort_hint(ctx) {
            Ok(v) => v,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let perm_flags = pipe_flags();

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let is_resume = !bound_sid.is_empty();

        let (cli_model, cli_effort) =
            self.resolve_cli_model_and_effort(ctx.model_hint().as_deref(), effort_val.as_deref());
        let mut raw_cmd = Vec::with_capacity(perm_flags.len() + 7);
        raw_cmd.push(resolved_bin.to_string_lossy().into_owned());
        raw_cmd.extend(perm_flags);
        if is_resume {
            raw_cmd.push("--conversation".to_owned());
            raw_cmd.push(bound_sid.clone());
        }
        if let Some(model) = cli_model {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model);
        }
        if let Some(effort) = cli_effort {
            raw_cmd.push("--effort".to_owned());
            raw_cmd.push(effort);
        }

        let agent_session = self.agent_bridge.register_session();
        let sandboxed_cmd = match ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home.as_deref(),
            Some(agent_session.url_file_dir()),
        ) {
            Ok(cmd) => cmd,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };
        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        agent_session.apply_env(&mut child_env);
        if let Some(ref home) = active_slot_home {
            chobits_core::sandbox::apply_slot_environment(&mut child_env, home, "agy");
        }
        let prompt = ctx.build_prompt();

        // 2. Register per-attempt abort handler before seq=0 barrier
        let proc_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let proc_slot = Arc::clone(&proc_slot);
            Arc::new(move || trigger_abort("Aborted", &abort_reason, &aborted, &proc_slot))
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let agent_turn_guard =
            agent_session.activate_turn(ActiveAgentTurn::from_turn_context(ctx, false));
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
            btw_cleanup: None,
            _agent_turn_guard: Some(agent_turn_guard),
        };
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before execution",
                ctx.make_binding(""),
            );
        }

        // 3. Launch child strictly after enter_running() returns Ok(true)
        let effective_home = active_slot_home
            .clone()
            .or_else(|| {
                child_env
                    .get("HOME")
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            });
        let mut pipe_transcript = AgyTranscriptState::new();
        if is_resume
            && let Some(ref home) = effective_home
        {
            let candidate = agy_transcript_path(home, &bound_sid);
            if candidate.is_file() {
                pipe_transcript.set_path(candidate);
                pipe_transcript.snap_to_eof();
                pipe_transcript.close_files();
            }
        }
        let parse_state = Arc::new(Mutex::new(TurnParseState::new(&bound_sid, is_resume)));

        let mut child = match ctx.spawner().spawn(
            &sandboxed_cmd,
            Some(&ctx.working_dir),
            Some(&child_env),
            Stdio::piped(),
            Stdio::piped(),
            Stdio::piped(),
        ) {
            Ok(c) => c,
            Err(err) => {
                return TurnResult::failed(
                    format!("Failed to spawn agy: {err}"),
                    ctx.make_binding(&bound_sid),
                );
            }
        };

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        *lock_unpoisoned(&proc_slot) = Some(child);

        if aborted.load(Ordering::Acquire) {
            terminate_proc_slot(&proc_slot);
        }

        if let Some(stdout) = stdout_pipe {
            let ps = Arc::clone(&parse_state);
            let ctx_out = ctx.clone();
            let slot_out = Arc::clone(&proc_slot);
            let (h, rx) = spawn_json_line_reader(
                stdout,
                move |stream_line: JsonStreamLine| {
                    let line = stream_line.line;
                    let truncated_opt = (!stream_line.truncated_string_bytes.is_empty())
                        .then_some(&stream_line.truncated_string_bytes);
                    let mut to_emit: Vec<String> = Vec::new();
                    let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
                    let mut sid_to_bind: Option<String> = None;
                    let mut should_kill_auth = false;
                    let mut usage_report: Option<chobits_core::WorkerRunUsage> = None;

                    let stripped = line.trim().to_owned();
                    let obj = parse_json_object_line(&line);

                    {
                        let mut st = lock_unpoisoned(&ps);
                        match obj {
                            None => {
                                if !st.saw_structured_event && is_auth_required_message(&line) {
                                    st.saw_auth_required = true;
                                    if st.auth_required_msg.is_empty() {
                                        st.auth_required_msg = stripped;
                                    }
                                    should_kill_auth = true;
                                } else if is_session_lost_message(&line) && !st.resume_confirmed {
                                    st.saw_session_lost = true;
                                    if st.session_lost_summary.is_empty() {
                                        st.session_lost_summary = stripped;
                                    }
                                }
                                if !(st.saw_auth_required && !st.saw_structured_event) {
                                    st.emit_or_hold(line, &mut to_emit);
                                }
                            }
                            Some(map) => {
                                let ev_name = first_truthy_str(&map, &["event", "type"])
                                    .trim()
                                    .to_lowercase();
                                let ev_sid = extract_session_id(&map);

                                if ev_name == "init" {
                                    st.saw_structured_event = true;
                                    let (ff, fs) = st.confirm_resume();
                                    to_emit.extend(ff);
                                    status_to_emit.extend(fs);
                                    if let Some(u) = st.take_held_usage() {
                                        usage_report = Some(u);
                                    }
                                    if !ev_sid.is_empty() {
                                        st.observed_sid = ev_sid.clone();
                                        sid_to_bind = Some(ev_sid);
                                    }
                                    st.emit_or_hold(line, &mut to_emit);
                                } else if ev_name == "step_update" {
                                    st.saw_structured_event = true;
                                    let (ff, fs) = st.confirm_resume();
                                    to_emit.extend(ff);
                                    status_to_emit.extend(fs);
                                    if let Some(u) = st.take_held_usage() {
                                        usage_report = Some(u);
                                    }
                                    let u = st.usage_acc.observe_agy_event_with_meta(
                                        &ev_name,
                                        &map,
                                        truncated_opt,
                                    );
                                    st.emit_usage_or_hold(u, &mut usage_report);
                                    if !ev_sid.is_empty() {
                                        st.observed_sid = ev_sid.clone();
                                        sid_to_bind = Some(ev_sid);
                                    }
                                    let su = map
                                        .get("step_update")
                                        .and_then(Value::as_object)
                                        .unwrap_or(&map);
                                    let step_type = python_str_or_empty(su.get("step_type"))
                                        .trim()
                                        .to_lowercase();
                                    let delta = su
                                        .get("text_delta")
                                        .and_then(Value::as_str)
                                        .or_else(|| su.get("delta").and_then(Value::as_str));
                                    if let Some(d) = delta
                                        && !d.is_empty()
                                        && !matches!(
                                            step_type.as_str(),
                                            "thinking" | "thought" | "reasoning"
                                        )
                                    {
                                        st.streamed_deltas.push(d.to_owned());
                                    }
                                    if let Some(resp_part) =
                                        su.get("response").and_then(Value::as_str)
                                        && !resp_part.is_empty()
                                    {
                                        st.last_step_response = resp_part.to_owned();
                                    }
                                    let translated = translate_agy_step_update(su);
                                    st.emit_or_hold(line, &mut to_emit);
                                    st.emit_status_or_hold(translated, &mut status_to_emit);
                                } else if ev_name == "result" {
                                    st.saw_structured_event = true;
                                    let res_obj = map
                                        .get("result")
                                        .and_then(Value::as_object)
                                        .unwrap_or(&map);
                                    let status_raw = first_truthy_str_pair(res_obj, &map, "status")
                                        .trim()
                                        .to_uppercase();
                                    let err_raw = first_truthy_str_pair(res_obj, &map, "error")
                                        .trim()
                                        .to_owned();
                                    let fin_raw =
                                        first_truthy_str_pair(res_obj, &map, "finished_reason")
                                            .trim()
                                            .to_lowercase();

                                    if !status_raw.is_empty() {
                                        st.result_status = status_raw.clone();
                                    }
                                    if !err_raw.is_empty() {
                                        st.result_error = err_raw.clone();
                                    }
                                    if !fin_raw.is_empty() {
                                        st.finished_reason = fin_raw;
                                    }

                                    let is_err = agy_failure_reason(&status_raw)
                                        || agy_failure_reason(&st.finished_reason.to_ascii_uppercase())
                                        || !err_raw.is_empty();
                                    let u = st.usage_acc.observe_agy_event_with_meta(
                                        &ev_name,
                                        &map,
                                        truncated_opt,
                                    );
                                    st.emit_usage_or_hold(u, &mut usage_report);
                                    if is_err
                                        && !st.resume_confirmed
                                        && (is_session_lost_message(&err_raw)
                                            || status_raw == "NOT_FOUND")
                                    {
                                        st.saw_session_lost = true;
                                        if st.session_lost_summary.is_empty() {
                                            st.session_lost_summary = if err_raw.is_empty() {
                                                "Conversation not found".to_owned()
                                            } else {
                                                err_raw
                                            };
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    } else {
                                        if !is_err {
                                            let (ff, fs) = st.confirm_resume();
                                            to_emit.extend(ff);
                                            status_to_emit.extend(fs);
                                            if let Some(u) = st.take_held_usage() {
                                                usage_report = Some(u);
                                            }
                                        }
                                        if !ev_sid.is_empty() && st.resume_confirmed {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        let resp_val = res_obj
                                            .get("response")
                                            .and_then(Value::as_str)
                                            .or_else(|| {
                                                map.get("final_text").and_then(Value::as_str)
                                            });
                                        if let Some(rv) = resp_val {
                                            st.result_response = Some(rv.to_owned());
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                } else {
                                    let err_raw =
                                        python_str_or_empty(map.get("error")).trim().to_owned();
                                    if !err_raw.is_empty()
                                        && !st.resume_confirmed
                                        && is_session_lost_message(&err_raw)
                                    {
                                        st.saw_session_lost = true;
                                        if st.session_lost_summary.is_empty() {
                                            st.session_lost_summary = err_raw;
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    } else {
                                        if matches!(
                                            ev_name.as_str(),
                                            "assistant" | "message" | "text" | "text_delta"
                                        ) {
                                            let (ff, fs) = st.confirm_resume();
                                            to_emit.extend(ff);
                                            status_to_emit.extend(fs);
                                            if let Some(u) = st.take_held_usage() {
                                                usage_report = Some(u);
                                            }
                                            let txt = extract_assistant_text_from_message(&map);
                                            if !txt.is_empty() {
                                                st.last_assistant_text = txt;
                                            }
                                        } else if !ev_sid.is_empty() && err_raw.is_empty() {
                                            let (ff, fs) = st.confirm_resume();
                                            to_emit.extend(ff);
                                            status_to_emit.extend(fs);
                                            if let Some(u) = st.take_held_usage() {
                                                usage_report = Some(u);
                                            }
                                        }
                                        if !ev_sid.is_empty() && st.resume_confirmed {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                }
                            }
                        }
                    }

                    if let Some(sid) = sid_to_bind {
                        ctx_out.bind_session(&sid);
                    }
                    if !to_emit.is_empty() {
                        ctx_out.emit_frames(&to_emit);
                    }
                    for status_ev in status_to_emit {
                        ctx_out.emit_status_event(status_ev);
                    }
                    if should_kill_auth {
                        terminate_proc_slot(&slot_out);
                    }
                    if let Some(u) = usage_report {
                        ctx_out.report_usage(u);
                    }
                },
                JsonStreamConfig::pipe_rpc(),
            );
            cleanup.out_join = Some(h);
            cleanup.out_done = Some(rx);
        }

        if let Some(stderr) = stderr_pipe {
            let ps = Arc::clone(&parse_state);
            let ctx_err = ctx.clone();
            let slot_err = Arc::clone(&proc_slot);
            let (h, rx) = spawn_line_reader(
                stderr,
                move |line: String| {
                    let mut to_emit: Vec<String> = Vec::new();
                    let mut should_kill_auth = false;
                    {
                        let mut st = lock_unpoisoned(&ps);
                        push_stderr_tail(&mut st.stderr_lines, line.clone());
                        if !st.saw_structured_event && is_auth_required_message(&line) {
                            st.saw_auth_required = true;
                            if st.auth_required_msg.is_empty() {
                                st.auth_required_msg = line.trim().to_owned();
                            }
                            should_kill_auth = true;
                        } else if !st.resume_confirmed && is_session_lost_message(&line) {
                            st.saw_session_lost = true;
                            if st.session_lost_summary.is_empty() {
                                st.session_lost_summary = line.trim().to_owned();
                            }
                        }
                        if !(st.saw_auth_required && !st.saw_structured_event) {
                            st.emit_or_hold(line, &mut to_emit);
                        }
                    }
                    if !to_emit.is_empty() {
                        ctx_err.emit_frames(&to_emit);
                    }
                    if should_kill_auth {
                        terminate_proc_slot(&slot_err);
                    }
                },
                MAX_FRAME_LINE_BYTES,
            );
            cleanup.err_join = Some(h);
            cleanup.err_done = Some(rx);
        }

        if let Err(msg) = deliver_stdin_best_effort(stdin_pipe, &prompt) {
            return TurnResult::failed(msg, ctx.make_binding(&bound_sid));
        }

        while try_wait_proc_slot(&proc_slot).is_none() {
            if let Some(ev) = ctx.poll_control(Some(CONTROL_POLL_TIMEOUT))
                && ev.kind == chobits_core::ControlKind::Cancel
            {
                let reason = if ev.instruction.is_empty() {
                    "Cancelled by server"
                } else {
                    ev.instruction.as_str()
                };
                trigger_abort(reason, &abort_reason, &aborted, &proc_slot);
                break;
            }
            if aborted.load(Ordering::Acquire) {
                terminate_proc_slot(&proc_slot);
                break;
            }
        }

        join_reader_timeout(
            cleanup.out_join.take(),
            cleanup.out_done.take(),
            READER_JOIN_TIMEOUT,
        );
        join_reader_timeout(
            cleanup.err_join.take(),
            cleanup.err_done.take(),
            READER_JOIN_TIMEOUT,
        );

        let rc = wait_proc_slot_timeout(&proc_slot, CHILD_WAIT_TIMEOUT)
            .map(exit_status_code)
            .unwrap_or(-1);

        // Drain one final control check in case cancel arrived just as proc exited
        if !aborted.load(Ordering::Acquire)
            && let Some(ev) = ctx.poll_control(Some(Duration::ZERO))
            && ev.kind == chobits_core::ControlKind::Cancel
        {
            let reason = if ev.instruction.is_empty() {
                "Cancelled by server"
            } else {
                ev.instruction.as_str()
            };
            trigger_abort(reason, &abort_reason, &aborted, &proc_slot);
        }

        if aborted.load(Ordering::Acquire) {
            let sid = lock_unpoisoned(&parse_state).observed_sid.clone();
            let reason = lock_unpoisoned(&abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            return TurnResult::cancelled(reason, ctx.make_binding(&sid));
        }

        let (
            auth_hit,
            auth_detail,
            confirmed,
            held_copy,
            held_status_copy,
            lost,
            lost_msg,
            res_status,
            res_err,
            fin_reason,
            res_resp,
            deltas_joined,
            step_resp,
            asst_resp,
            err_tail,
            sid_final,
        ) = {
            let mut st = lock_unpoisoned(&parse_state);
            (
                st.saw_auth_required && !st.saw_structured_event,
                st.auth_required_msg.clone(),
                st.resume_confirmed,
                std::mem::take(&mut st.held_frames),
                std::mem::take(&mut st.held_status_events),
                st.saw_session_lost,
                st.session_lost_summary.clone(),
                st.result_status.clone(),
                st.result_error.clone(),
                st.finished_reason.clone(),
                st.result_response.clone(),
                st.streamed_deltas.concat(),
                st.last_step_response.clone(),
                st.last_assistant_text.clone(),
                st.stderr_lines.back().cloned().unwrap_or_default(),
                st.observed_sid.clone(),
            )
        };

        if auth_hit {
            let summary = format_auth_failure_summary(&auth_detail, &child_env);
            if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                ctx.report_slot_balance(build_auth_expired_balance_report(slot_id, &summary));
            }
            return TurnResult::failed(summary, ctx.make_binding(&sid_final));
        }

        // Check session_lost strictly before flushing held frames (keeps acked_seq == 0)
        if is_resume && !confirmed && lost && !is_rate_limit_error(&lost_msg) {
            let summary = if lost_msg.is_empty() {
                format!("Conversation {bound_sid} not found")
            } else {
                lost_msg
            };
            return TurnResult::session_lost(summary, ctx.make_binding(&bound_sid));
        }

        // Not session_lost: flush any remaining pre-resume diagnostic frames
        if !held_copy.is_empty() {
            ctx.emit_frames(&held_copy);
        }
        for status_ev in held_status_copy {
            ctx.emit_status_event(status_ev);
        }

        // Drain new conversation transcript records (and lazy transcript_full.jsonl lookups) so
        // pipe-mode turns and cold resumes report identical token and toolUsage metrics to PTY.
        let mut transcript_final_text: Option<String> = None;
        {
            let target_sid = if !sid_final.trim().is_empty() {
                sid_final.as_str()
            } else {
                bound_sid.as_str()
            };
            if pipe_transcript.path().is_none()
                && !target_sid.is_empty()
                && let Some(ref home) = effective_home
            {
                let candidate = agy_transcript_path(home, target_sid);
                if candidate.is_file() {
                    pipe_transcript.set_path(candidate);
                }
            }
            let records = pipe_transcript.read_enriched_records();
            pipe_transcript.close_files();
            if !records.is_empty() {
                let mut transcript_usage: Option<WorkerRunUsage> = None;
                {
                    let mut st = lock_unpoisoned(&parse_state);
                    for (_, val, full_rec, full_final) in records {
                        if let Some(obj) = val.as_object()
                            && let Some(u) = st.usage_acc.observe_agy_transcript_record_with_full(
                                obj,
                                full_rec.as_ref().and_then(Value::as_object),
                            )
                        {
                            transcript_usage = Some(u);
                        }
                        if is_user_input_record(&val) {
                            transcript_final_text = None;
                        } else if is_planner_response_record(&val) && !record_has_tool_calls(&val) {
                            if let Some(fc) = full_final {
                                transcript_final_text = Some(fc);
                            } else if let Some(content) = val.get("content").and_then(Value::as_str)
                                && !content.is_empty()
                            {
                                transcript_final_text = Some(content.to_owned());
                            }
                        }
                    }
                }
                if let Some(u) = transcript_usage {
                    ctx.report_usage(u);
                }
            }
        }

        if matches!(res_status.as_str(), "CANCELED" | "CANCELLED")
            || matches!(fin_reason.as_str(), "cancelled" | "canceled" | "interrupted")
        {
            let summary = if res_err.is_empty() {
                "Cancelled by agy".to_owned()
            } else {
                res_err
            };
            return TurnResult::cancelled(summary, ctx.make_binding(&sid_final));
        }

        if let Some(summary) = agy_failure_summary(&res_status, &fin_reason, &res_err, &err_tail, rc) {
            self.report_slot_error_if_needed(ctx, &summary);
            return TurnResult::failed(summary, ctx.make_binding(&sid_final));
        }

        let final_text = match res_resp {
            Some(r) if !r.is_empty() => r,
            _ => {
                if !deltas_joined.is_empty() {
                    deltas_joined
                } else if !step_resp.is_empty() {
                    step_resp
                } else if !asst_resp.is_empty() {
                    asst_resp
                } else {
                    transcript_final_text.unwrap_or_default()
                }
            }
        };
        TurnResult::completed(final_text, "", ctx.make_binding(&sid_final))
    }
}

enum StopOutcome {
    Completed,
    Cancelled(String),
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::checkpoint::CheckpointerOptions;
    use chobits_core::{
        AttemptCheckpointer, BtwWorkerWrapper, CheckpointResponse, ClaimTurnRequest, ClaimedTurn,
        HarnessBinding, InputSnapshot, Payload, TurnSteerDirective, WorkerApi,
        execute_claimed_attempt, expand_user, load_worker_config_from_env, parse_btw_request,
        realpath_best_effort, resolve_turn_workspace,
    };
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn sample_claimed_turn(
        turn_id: &str,
        attempt_id: &str,
        conv_addr: &str,
        session_id: &str,
        permission: &str,
        model: Option<&str>,
        metadata: Value,
        text: &str,
    ) -> ClaimedTurn {
        let mut meta_obj = metadata.as_object().cloned().unwrap_or_default();
        let perm = meta_obj
            .get("permission")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default" && *s != "inherit")
            .unwrap_or(if permission.trim().is_empty() {
                "full-access"
            } else {
                permission
            })
            .to_owned();
        meta_obj.insert("permission".to_owned(), json!(perm));
        ClaimedTurn {
            turn_id: turn_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            conversation_address: conv_addr.to_owned(),
            workspace_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            thread: chobits_core::ThreadRef::new("laptop", "th-agy"),
            wake_id: "42140c51-9d1a-4bb7-b834-71240f670259".to_owned(),
            input_snapshot: InputSnapshot {
                from: "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                revision: 1,
                payload: Payload {
                    text: text.to_owned(),
                    model: model.map(ToOwned::to_owned),
                    harness: Some("agy".to_owned()),
                    metadata: Value::Object(meta_obj),
                },
                permission_auth: Some(chobits_core::PermissionAuthorization {
                    authorized_perm: perm,
                    ..Default::default()
                }),
                ..Default::default()
            },
            harness_binding: HarnessBinding {
                session_id: session_id.to_owned(),
                harness: "agy".to_owned(),
                worker_id: String::new(),
                permission: permission.to_owned(),
            },
            agent_token: String::new(),
            lease_expires_at: "2026-12-17T12:00:00Z".to_owned(),
            account_slot_id: None,
            secret_leases: Default::default(),
        }
    }

    fn default_turn(attempt_id: &str, session_id: &str, metadata: Value) -> ClaimedTurn {
        sample_claimed_turn(
            "t-agy-1",
            attempt_id,
            "coder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            session_id,
            "",
            Some("gemini-2.5-pro"),
            metadata,
            "Implement the cache fix",
        )
    }

    #[derive(Default)]
    struct MockServerState {
        balances: Vec<SlotBalanceReport>,
        checkpoints: Vec<Value>,
        events: Vec<(String, f64)>,
        cancel_on_seq: Option<u64>,
        cancel_reason: String,
        enter_running_err: bool,
        steer_on_seq: Option<(u64, TurnSteerDirective)>,
        steer_sent: bool,
        acked_steer_seqs: Vec<u64>,
    }

    struct MockWorkerApi {
        state: Mutex<MockServerState>,
    }

    impl MockWorkerApi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(MockServerState {
                    cancel_reason: "Cancelled by test".to_owned(),
                    ..Default::default()
                }),
            })
        }

        fn clear(&self) {
            let mut st = lock_unpoisoned(&self.state);
            st.checkpoints.clear();
            st.events.clear();
        }
    }

    impl WorkerApi for MockWorkerApi {
        fn report_slot_balances(
            &self,
            req: &chobits_core::BatchBalanceReportRequest,
        ) -> Result<chobits_core::BatchBalanceReportResponse, WorkerError> {
            lock_unpoisoned(&self.state)
                .balances
                .extend_from_slice(&req.reports);
            Ok(Default::default())
        }

        fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
            Ok(None)
        }

        fn checkpoint(
            &self,
            attempt_id: &str,
            raw_body: &[u8],
        ) -> Result<CheckpointResponse, WorkerError> {
            let body: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = body["checkpoint_seq"].as_u64().unwrap_or(0);
            let state_str = body["state"].as_str().unwrap_or("").to_owned();
            let mut st = lock_unpoisoned(&self.state);
            if state_str == "running" && seq == 0 && st.enter_running_err {
                return Err(WorkerError::LeaseTerminated("lease terminated".to_owned()));
            }
            let now_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            st.events
                .push((format!("ckpt:{state_str}:seq={seq}"), now_ts));
            if let Some(n) = body.get("acked_steer_seq").and_then(Value::as_u64)
                && n > 0
                && !st.acked_steer_seqs.contains(&n)
            {
                st.acked_steer_seqs.push(n);
            }
            st.checkpoints.push(body);
            let cancel_req = st.cancel_on_seq.is_some_and(|n| seq >= n);
            let steers = if !st.steer_sent
                && let Some((trigger_seq, instr)) = st.steer_on_seq.clone()
                && seq >= trigger_seq
            {
                st.steer_sent = true;
                vec![instr]
            } else {
                Vec::new()
            };
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                turn_id: "t-agy-1".to_owned(),
                state: if cancel_req && state_str != "running" {
                    "cancelled".to_owned()
                } else {
                    state_str
                },
                last_checkpoint_seq: seq,
                lease_expires_at: "2026-12-17T12:05:00Z".to_owned(),
                cancel_requested: cancel_req,
                cancel_reason: cancel_req.then(|| st.cancel_reason.clone()),
                steers,
            })
        }
    }

    fn make_passthrough_bwrap(root: &Path) -> String {
        let path = root.join("fake-bwrap-passthrough");
        if !path.exists() {
            fs::write(
                &path,
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_string_lossy().into_owned()
    }

    fn make_cfg(root: &Path, bwrap_bin: Option<&str>) -> WorkerConfig {
        let ws_root = root.join("workspaces");
        let state_dir = root.join("site-state");
        let agy_state_dir = root.join("agy-state");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&agy_state_dir).unwrap();
        let mut cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        cfg.worker_id = "chobits-agy-test".to_owned();
        cfg.state_dir = Some(state_dir.to_string_lossy().into_owned());
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        cfg.default_permission = "full-access".to_owned();
        cfg.heartbeat_interval_ms = 200;
        cfg.poll_interval_ms = 50;
        cfg.bwrap_bin = Some(
            bwrap_bin
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| make_passthrough_bwrap(root)),
        );
        cfg.harness_state_dirs = vec![agy_state_dir.to_string_lossy().into_owned()];
        cfg
    }

    fn make_pipe_cfg(root: &Path, bwrap_bin: Option<&str>) -> WorkerConfig {
        let mut cfg = make_cfg(root, bwrap_bin);
        cfg.file_cfg = json!({
            "worker": {
                "agy": {"transport": "pipe"}
            }
        })
        .as_object()
        .unwrap()
        .clone();
        cfg
    }

    fn pty_test_env(home_dir: &Path) -> HashMap<String, String> {
        let mut env = HashMap::new();
        env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        env.insert("HOME".to_owned(), home_dir.to_string_lossy().into_owned());
        env
    }

    fn write_fake_agy(path: &Path, body: &str) -> PathBuf {
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        let content = format!("{py_shebang}\n{body}");
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_path_buf()
    }

    fn pid_is_alive_non_zombie(pid: i64) -> bool {
        let stat_path = format!("/proc/{pid}/stat");
        match fs::read_to_string(&stat_path) {
            Ok(contents) => {
                // Format: "pid (comm) state ..."
                if let Some(after_paren) = contents.rsplit_once(')') {
                    let state = after_paren.1.trim_start().chars().next();
                    !matches!(state, Some('Z') | Some('X') | None)
                } else {
                    true
                }
            }
            Err(_) => false,
        }
    }

    fn wait_pids_dead(pids: &[i64], timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pids.iter().all(|&p| !pid_is_alive_non_zombie(p)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        for &p in pids {
            assert!(!pid_is_alive_non_zombie(p), "pid {p} is still alive");
        }
    }

    #[test]
    fn config_defaults_and_supports_steer_false() {
        let env = HashMap::new();
        let expected_state = vec![expand_user("~/.gemini/antigravity-cli").to_string_lossy().into_owned()];
        let cfg = load_worker_config_from_env(
            "agy",
            Some(&expected_state),
            &env,
            std::env::current_dir().unwrap(),
        )
        .unwrap();
        assert_eq!(cfg.harness_name, "agy");
        assert_eq!(cfg.worker_id, "chobits-agy");
        assert_eq!(cfg.harness_state_dirs, expected_state);

        let adapter = AgyWorkerAdapter::new(cfg, "agy");
        assert!(adapter.supports_steer());
        assert!(adapter.supports_per_attempt_abort());

        let mut pipe_cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        pipe_cfg.file_cfg = json!({ "worker": { "agy": { "transport": "pipe" } } })
            .as_object()
            .unwrap()
            .clone();
        let pipe_adapter = AgyWorkerAdapter::new(pipe_cfg, "agy");
        assert!(!pipe_adapter.supports_steer());
    }

    #[test]
    fn helper_functions_edge_cases() {
        assert!(is_session_lost_message("Unknown conversation abc"));
        assert!(is_session_lost_message("Error: session not found"));
        assert!(is_session_lost_message("no such conversation"));
        assert!(is_session_lost_message("trajectory not found for id"));
        assert!(is_session_lost_message("conversation \"x\" not found"));
        assert!(is_session_lost_message("--conversation rejected by server"));
        assert!(!is_session_lost_message(""));
        assert!(!is_session_lost_message("authentication failed"));

        assert!(is_auth_required_message(
            "Authentication required. Please visit the URL to log in:"
        ));
        assert!(is_auth_required_message(
            "  Paste the authorization code here and press Enter  "
        ));
        assert!(is_auth_required_message("Please sign in to view"));
        assert!(!is_auth_required_message(""));
        assert!(!is_auth_required_message("token expired"));

        let mut ssh_env = HashMap::new();
        ssh_env.insert("SSH_CONNECTION".to_owned(), "127.0.0.1 1 127.0.0.1 22".to_owned());
        assert!(format_agy_auth_error("", &ssh_env).contains("SSH_CONNECTION"));
        assert!(format_agy_auth_error("not signed in", &HashMap::new()).contains("keyring access"));

        let nested: Map<String, Value> = serde_json::from_value(json!({
            "init": {"conversation_id": "nested-1"},
            "conversation_id": "top-1"
        }))
        .unwrap();
        assert_eq!(extract_session_id(&nested), "nested-1");
        let top_only: Map<String, Value> =
            serde_json::from_value(json!({"session_id": " top-2 "})).unwrap();
        assert_eq!(extract_session_id(&top_only), "top-2");

        let msg_blocks: Map<String, Value> = serde_json::from_value(json!({
            "message": {
                "content": [
                    {"text": "Hello "},
                    "world",
                    {"content": "!"}
                ]
            }
        }))
        .unwrap();
        assert_eq!(extract_assistant_text_from_message(&msg_blocks), "Hello world!");

        let search_params = json!({"Query": "foo bar"});
        assert_eq!(summarize_agy_tool_params("search_web", Some(&search_params)), "foo bar");
        let file_params = json!({"Path": "/a/b/c/lib.rs/"});
        assert_eq!(summarize_agy_tool_params("edit_file", Some(&file_params)), "c/lib.rs");
        let sub_params = json!({"Role": "reviewer"});
        assert_eq!(summarize_agy_tool_params("subagent", Some(&sub_params)), "reviewer");

        let mut cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        cfg.file_cfg = json!({
            "worker": {
                "agy": {"binary": "/opt/agy/nested"},
                "agy_bin": "/opt/agy/flat"
            }
        })
        .as_object()
        .unwrap()
        .clone();
        if std::env::var("CHOBITS_AGY_BIN")
            .unwrap_or_default()
            .is_empty()
        {
            assert_eq!(resolve_agy_binary(&cfg), "/opt/agy/nested");
        }
    }

    #[test]
    fn isolated_slots_report_their_own_usage_and_reject_mismatched_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let binary = write_fake_agy(
            &root.join("fake-slots"),
            r#"
import json, os, pathlib, sys
home = pathlib.Path(os.environ["HOME"])
rt = pathlib.Path(os.environ["XDG_RUNTIME_DIR"])
assert rt == home / ".run" and rt.is_dir()
assert not os.environ.get("GOOGLE_API_KEY")
account = (rt / "identity").read_text()
if sys.argv[1:] == ["login", "--status"]:
    print(f"Signed in as {account}@example.test (Google OAuth).")
elif sys.argv[1:] == ["usage", "--json"]:
    (home / "queried").touch()
    print(json.dumps({"groups":[{"name":"Gemini","buckets":[{
        "window":"5h","remaining_fraction":0.21 if account == "one" else 0.83
    }]}]}))
else:
    (home / "other-command").touch()
    sys.exit(1)
"#,
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), binary.to_string_lossy()));
        for (id, expected) in [("one", 21.0), ("two", 83.0)] {
            let home = resolve_slot_home(&cfg, "agy", id).unwrap();
            ensure_slot_home_dir(&home).unwrap();
            let (_, login) = adapter.build_login_command(&home).unwrap();
            let runtime = Path::new(&login["XDG_RUNTIME_DIR"]);
            assert_eq!(runtime, home.join(".run"));
            fs::create_dir(runtime).unwrap();
            fs::set_permissions(runtime, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(runtime.join("identity"), id).unwrap();
            let fp = sha256_hex(&format!("agy:{id}@example.test"));
            fs::write(
                home.parent().unwrap().join("identity"),
                sha256_hex(&format!("{id}:{fp}")),
            )
            .unwrap();
            let info = adapter.verify_and_inspect_slot(&home, id).unwrap();
            assert_eq!(info.account_fingerprint, fp);
            assert_eq!(info.balance.quota_groups[0].remaining_pct, expected);
        }
        let home = resolve_slot_home(&cfg, "agy", "one").unwrap();
        fs::remove_file(home.join("queried")).unwrap();
        fs::write(home.join(".run/identity"), "two").unwrap();
        let err = adapter.verify_and_inspect_slot(&home, "one").unwrap_err();
        assert!(is_auth_expired_error(&err.to_string()));
        assert!(!home.join("queried").exists());
        assert!(adapter.discover_models(Some(&home)).is_empty());
        let mut claimed = default_turn("identity", "", json!({"permission":"full-access"}));
        claimed.account_slot_id = Some("one".into());
        let result = execute_claimed_attempt(
            &cfg,
            MockWorkerApi::new(),
            claimed,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.state, "failed");
        assert!(!home.join("other-command").exists());
    }

    #[test]
    fn permission_tiers_flags_and_stdin_delivery() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let expected_flags = [
            "--input-format",
            "text",
            "--output-format",
            "stream-json",
            "--disable-slash-commands",
            "--mode",
            "auto",
            "--dangerously-skip-permissions",
        ];
        assert_eq!(pty_flags(), &expected_flags[5..]);
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        for tier in ["full-access", "workspace-write", "read-only"] {
            let record_file = root.join(format!("invoked-{tier}.json"));
            let fake_agy = write_fake_agy(
                &root.join(format!("fake-agy-{tier}")),
                &format!(
                    r#"
import json, os, sys
stdin_data = sys.stdin.read()
open({record_file:?}, "w").write(json.dumps({{
    "argv": sys.argv[1:],
    "stdin": stdin_data,
    "cwd": os.getcwd(),
}}))
print(json.dumps({{"event": "init", "init": {{"conversation_id": "conv-{tier}"}}}}), flush=True)
print(json.dumps({{"event": "step_update", "step_update": {{"step_type": "response", "text_delta": "Hello "}}}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"conversation_id": "conv-{tier}", "status": "OK", "response": "Done {tier}", "finished_reason": "stop"}}}}), flush=True)
"#,
                    record_file = record_file.to_string_lossy(),
                ),
            );
            let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake_agy.to_string_lossy()));
            let claimed = sample_claimed_turn(
                &format!("t-{tier}"),
                &format!("a-{tier}"),
                "coder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                "",
                "",
                Some("gemini-2.5-pro"),
                json!({"permission": tier}),
                &format!("Secret prompt body for {tier}"),
            );
            let res = execute_claimed_attempt(
                &cfg,
                Arc::clone(&api),
                claimed,
                adapter,
                None,
                None,
                Duration::from_millis(20),
                CheckpointerOptions::default(),
            )
            .unwrap()
            .unwrap();
            let rec: Value =
                serde_json::from_str(&fs::read_to_string(&record_file).unwrap()).unwrap();
            let mut want_argv: Vec<String> =
                expected_flags.iter().map(|s| (*s).to_owned()).collect();
            want_argv.extend(["--model".to_owned(), "gemini-2.5-pro".to_owned()]);
            let got_argv: Vec<String> = serde_json::from_value(rec["argv"].clone()).unwrap();
            assert_eq!(got_argv, want_argv);
            assert!(!got_argv.join(" ").contains(&format!("Secret prompt body for {tier}")));
            let stdin_str = rec["stdin"].as_str().unwrap();
            assert!(stdin_str.contains(&format!("Secret prompt body for {tier}")));
            assert!(stdin_str.contains("<context>"));
            assert_eq!(res.state, "completed");
        }

        let st = lock_unpoisoned(&api.state);
        let finals: Vec<&Value> = st
            .checkpoints
            .iter()
            .filter(|c| c["state"] == "completed")
            .collect();
        assert_eq!(finals.len(), 3);
        assert_eq!(finals[0]["final_text"], "Done full-access");
        assert_eq!(finals[1]["harness_binding"]["permission"], "workspace-write");
        assert_eq!(finals[2]["harness_binding"]["session_id"], "conv-read-only");
    }

    #[test]
    fn preflight_failures_and_enter_running_barrier() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        // 1. Missing binary fails strictly BEFORE enter_running()
        let adapter_missing = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            "/nonexistent/agy-does-not-exist",
        ));
        let res_missing = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-miss", "", json!({"permission": "read-only"})),
            adapter_missing,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_missing.state, "failed");
        {
            let st = lock_unpoisoned(&api.state);
            let states: Vec<&str> = st
                .checkpoints
                .iter()
                .map(|c| c["state"].as_str().unwrap())
                .collect();
            assert_eq!(states, vec!["failed"]);
            assert!(
                st.checkpoints
                    .last()
                    .unwrap()["summary"]
                    .as_str()
                    .unwrap()
                    .contains("not found")
            );
        }

        // 2. Invalid --effort fails pre-flight BEFORE enter_running()
        api.clear();
        let fake_never = write_fake_agy(
            &root.join("fake-agy-never-called"),
            "raise SystemExit('must not be executed')\n",
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_never.to_string_lossy(),
        ));
        let res_bad = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn(
                "a-bad-eff",
                "",
                json!({"permission": "read-only", "reasoning_effort": "--turbo"}),
            ),
            adapter,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_bad.state, "failed");
        {
            let st = lock_unpoisoned(&api.state);
            let states: Vec<&str> = st
                .checkpoints
                .iter()
                .map(|c| c["state"].as_str().unwrap())
                .collect();
            assert_eq!(states, vec!["failed"]);
            assert!(
                st.checkpoints.last().unwrap()["summary"]
                    .as_str()
                    .unwrap()
                    .contains("Malformed reasoning effort")
            );
        }

        // 3. Cancelled on seq=0 -> agy is NEVER spawned
        api.clear();
        let marker = root.join("spawned.marker");
        let fake_marker = write_fake_agy(
            &root.join("fake-agy-marker"),
            &format!("open({:?}, 'w').write('ran')\n", marker.to_string_lossy()),
        );
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = Some(0);
            st.cancel_reason = "Pre-start cancel".to_owned();
        }
        let res_cancel0 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-c0", "", json!({"permission": "read-only"})),
            Arc::new(AgyWorkerAdapter::new(
                cfg.clone(),
                fake_marker.to_string_lossy(),
            )),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        assert!(res_cancel0.is_none());
        assert!(!marker.exists());
        {
            let st = lock_unpoisoned(&api.state);
            let pairs: Vec<(u64, &str)> = st
                .checkpoints
                .iter()
                .map(|c| {
                    (
                        c["checkpoint_seq"].as_u64().unwrap(),
                        c["state"].as_str().unwrap(),
                    )
                })
                .collect();
            assert_eq!(pairs, vec![(0, "running"), (1, "cancelled")]);
            assert_eq!(st.checkpoints.last().unwrap()["summary"], "Pre-start cancel");
        }

        // 4. 409 LeaseTerminated on seq=0 -> agy is NEVER spawned
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = None;
            st.enter_running_err = true;
        }
        let res_409 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-409", "", json!({"permission": "read-only"})),
            Arc::new(AgyWorkerAdapter::new(
                cfg.clone(),
                fake_marker.to_string_lossy(),
            )),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        assert!(res_409.is_none());
        assert!(!marker.exists());

        // 5. Ordering check: seq=0 checkpoint lands BEFORE agy child runs
        {
            let mut st = lock_unpoisoned(&api.state);
            st.enter_running_err = false;
            st.checkpoints.clear();
            st.events.clear();
        }
        let spawn_flag = root.join("spawn-order.txt");
        let fake_ts = write_fake_agy(
            &root.join("fake-agy-ts"),
            &format!(
                r#"
import json, sys, time
_ = sys.stdin.read()
open({:?}, "w").write(repr(time.time()))
print(json.dumps({{"event": "init", "init": {{"conversation_id": "conv-ts"}}}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"conversation_id": "conv-ts", "status": "OK", "response": "ok"}}}}), flush=True)
"#,
                spawn_flag.to_string_lossy(),
            ),
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-ts", "", json!({"permission": "read-only"})),
            Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake_ts.to_string_lossy())),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        assert!(spawn_flag.exists());
        let spawn_ts: f64 = fs::read_to_string(&spawn_flag)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let st = lock_unpoisoned(&api.state);
        let seq0_time = st
            .events
            .iter()
            .find(|(label, _)| label == "ckpt:running:seq=0")
            .map(|(_, t)| *t)
            .expect("seq=0 must be recorded");
        assert!(
            seq0_time < spawn_ts,
            "expected seq=0 ({seq0_time}) before child spawn ({spawn_ts})"
        );
        assert!(st.checkpoints.last().unwrap()["state"] == "completed");
    }

    #[test]
    fn conversation_resume_and_session_lost_holds_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        // 1. Missing conversation -> holds frames so acked_seq == 0, commits session_lost
        // Also tests early exit before reading full stdin.
        let fake_lost = write_fake_agy(
            &root.join("fake-agy-lost"),
            r#"
import json, sys
print('error: conversation "conv-missing-1" not found', file=sys.stderr, flush=True)
print(json.dumps({
    "event": "result",
    "result": {
        "conversation_id": "conv-missing-1",
        "status": "ERROR",
        "response": "",
        "error": 'conversation "conv-missing-1" not found',
        "finished_reason": "error"
    }
}), flush=True)
raise SystemExit(1)
"#,
        );
        let res_lost = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn(
                "a-lost",
                "conv-missing-1",
                json!({"permission": "workspace-write"}),
            ),
            Arc::new(AgyWorkerAdapter::new(
                cfg.clone(),
                fake_lost.to_string_lossy(),
            )),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_lost.state, "session_lost");
        {
            let st = lock_unpoisoned(&api.state);
            let mut pairs: Vec<(u64, &str)> = st
                .checkpoints
                .iter()
                .map(|c| {
                    (
                        c["checkpoint_seq"].as_u64().unwrap(),
                        c["state"].as_str().unwrap(),
                    )
                })
                .collect();
            pairs.dedup();
            assert_eq!(pairs, vec![(0, "running"), (1, "session_lost")]);
            assert_eq!(
                st.checkpoints.last().unwrap()["lost_session_id"],
                "conv-missing-1"
            );
        }

        // 2. Non-session-lost failure -> NOT session_lost, flushes diagnostic frames
        api.clear();
        let fake_auth_err = write_fake_agy(
            &root.join("fake-agy-auth-err"),
            r#"
import json, sys
print("Error: authentication failed: expired token", file=sys.stderr, flush=True)
print(json.dumps({
    "event": "result",
    "result": {
        "conversation_id": "conv-existing-2",
        "status": "ERROR",
        "response": "",
        "error": "authentication failed",
        "finished_reason": "error"
    }
}), flush=True)
raise SystemExit(3)
"#,
        );
        let res_fail = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-auth-err", "conv-existing-2", json!({"permission": "read-only"})),
            Arc::new(AgyWorkerAdapter::new(
                cfg.clone(),
                fake_auth_err.to_string_lossy(),
            )),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_fail.state, "failed");
        {
            let st = lock_unpoisoned(&api.state);
            assert!(!st.checkpoints.iter().any(|c| c["state"] == "session_lost"));
            let has_diag = st.checkpoints.iter().any(|c| {
                c["raw_frames"].as_array().is_some_and(|arr| {
                    arr.iter()
                        .any(|f| f.as_str().is_some_and(|s| s.contains("authentication failed")))
                })
            });
            assert!(has_diag);
        }

        // 3. Successful resume passes --conversation/--model/--effort, flushes held stderr, excludes thinking delta
        api.clear();
        let argv_log = root.join("resume-argv.json");
        let fake_ok = write_fake_agy(
            &root.join("fake-agy-resume-ok"),
            &format!(
                r#"
import json, sys
_ = sys.stdin.read()
open({:?}, "w").write(json.dumps(sys.argv[1:]))
print("pre-init warning", file=sys.stderr, flush=True)
print(json.dumps({{"event": "init", "init": {{"conversation_id": "conv-existing-3"}}}}), flush=True)
print(json.dumps({{"event": "step_update", "step_update": {{"step_type": "thinking", "text_delta": "internal thought"}}}}), flush=True)
print(json.dumps({{"event": "step_update", "step_update": {{"step_type": "response", "text_delta": "Final "}}}}), flush=True)
print(json.dumps({{"event": "step_update", "step_update": {{"step_type": "response", "text_delta": "Answer"}}}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"conversation_id": "conv-existing-3", "status": "OK", "response": ""}}}}), flush=True)
"#,
                argv_log.to_string_lossy(),
            ),
        );
        let claimed_ok = sample_claimed_turn(
            "t-agy-1",
            "a-resume-ok",
            "coder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "conv-existing-3",
            "",
            Some("gemini-3-pro"),
            json!({"permission": "workspace-write", "reasoning_effort": "xhigh"}),
            "Continue",
        );
        let res_ok = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_ok,
            Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake_ok.to_string_lossy())),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_ok.state, "completed");
        let argv: Vec<String> =
            serde_json::from_str(&fs::read_to_string(&argv_log).unwrap()).unwrap();
        let conv_idx = argv.iter().position(|a| a == "--conversation").unwrap();
        assert_eq!(argv[conv_idx + 1], "conv-existing-3");
        let model_idx = argv.iter().position(|a| a == "--model").unwrap();
        assert_eq!(argv[model_idx + 1], "gemini-3-pro");
        let eff_idx = argv.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(argv[eff_idx + 1], "xhigh");

        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "Final Answer");
        let has_warn = st.checkpoints.iter().any(|c| {
            c["raw_frames"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|f| f.as_str().is_some_and(|s| s.contains("pre-init warning")))
            })
        });
        assert!(has_warn);
    }

    #[test]
    fn effort_values_and_bwrap_state_dir_and_env_scrubbing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, Some("/usr/bin/bwrap"));
        let claimed = default_turn(
            "a-bwrap",
            "",
            json!({"permission": "workspace-write", "effort": "max"}),
        );
        let turn_dir = resolve_turn_workspace(&cfg, &claimed).unwrap();
        let api = MockWorkerApi::new();
        let cp = Arc::new(AttemptCheckpointer::new(
            cfg.clone(),
            api,
            claimed.clone(),
            "workspace-write".to_owned(),
            false,
            true,
            None,
            None,
            CheckpointerOptions::default(),
        ));
        let ctx = TurnContext::new(
            cfg.clone(),
            claimed,
            cp,
            turn_dir.clone(),
            "workspace-write".to_owned(),
            None,
        )
        .unwrap();

        assert_eq!(ctx.reasoning_effort_hint().as_deref(), Some("max"));

        let cmd = ctx
            .build_sandboxed_command(&["agy".to_owned(), "--mode".to_owned(), "auto".to_owned()])
            .unwrap();
        assert_eq!(
            &cmd[..6],
            &["/usr/bin/bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp"]
        );
        assert!(!cmd.iter().any(|arg| arg == "--unshare-pid" || arg == "--proc"));

        let canon_agy_state = realpath_best_effort(&root.join("agy-state"))
            .to_string_lossy()
            .into_owned();
        let idx = cmd.iter().position(|a| a == &canon_agy_state).unwrap();
        assert_eq!(
            &cmd[idx - 1..idx + 2],
            &["--bind", canon_agy_state.as_str(), canon_agy_state.as_str()]
        );

        let canon_ws = realpath_best_effort(&root.join("workspaces"))
            .to_string_lossy()
            .into_owned();
        let ws_idx = cmd.iter().position(|a| a == &canon_ws).unwrap();
        assert_eq!(cmd[ws_idx - 1], "--tmpfs");

        let canon_turn = realpath_best_effort(&turn_dir).to_string_lossy().into_owned();
        let chdir_idx = cmd.iter().position(|a| a == "--chdir").unwrap();
        assert_eq!(
            &cmd[chdir_idx - 3..chdir_idx],
            &["--bind", canon_turn.as_str(), canon_turn.as_str()]
        );

        let mut env = HashMap::new();
        env.insert("PATH".to_owned(), "/usr/bin".to_owned());
        env.insert("GEMINI_API_KEY".to_owned(), "gem-keep".to_owned());
        env.insert("CHOBITS_WORKER_TOKEN".to_owned(), "secret-wk".to_owned());
        env.insert("CHOBITS_AUTH_PROXY_TOKEN".to_owned(), "secret-proxy".to_owned());
        env.insert("BAO_TOKEN".to_owned(), "secret-bao".to_owned());
        env.insert("CHOBITS_SPIFFE_SOCKET".to_owned(), "/run/spire/sock".to_owned());
        let scrubbed = scrub_child_environment(Some(&env));
        assert_eq!(scrubbed.len(), 2);
        assert_eq!(scrubbed.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(scrubbed.get("GEMINI_API_KEY").map(String::as_str), Some("gem-keep"));
    }

    #[test]
    fn cancel_via_checkpoint_and_abort_execution_kills_pgid() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        let pid_file = root.join("child-pids.json");
        let fake_slow = write_fake_agy(
            &root.join("fake-agy-slow"),
            &format!(
                r#"
import json, os, subprocess, sys, time
_ = sys.stdin.read()
sub = subprocess.Popen(["python3", "-c", "import time; time.sleep(30)"])
open({:?}, "w").write(json.dumps({{"pid": os.getpid(), "pgid": os.getpgid(0), "sub_pid": sub.pid}}))
print(json.dumps({{"event": "init", "init": {{"conversation_id": "conv-cancel"}}}}), flush=True)
while True:
    time.sleep(0.1)
"#,
                pid_file.to_string_lossy(),
            ),
        );

        // 1. Server sets cancel_requested=True once seq >= 1
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = Some(1);
            st.cancel_reason = "User pressed stop".to_owned();
        }
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-cancel", "", json!({"permission": "full-access"})),
            Arc::new(AgyWorkerAdapter::new(
                cfg.clone(),
                fake_slow.to_string_lossy(),
            )),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "cancelled");
        let pids: Value = serde_json::from_str(&fs::read_to_string(&pid_file).unwrap()).unwrap();
        wait_pids_dead(
            &[pids["pid"].as_i64().unwrap(), pids["sub_pid"].as_i64().unwrap()],
            Duration::from_secs(2),
        );

        // 2. Direct abort_execution() kills active process group mid-turn
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = None;
            st.checkpoints.clear();
        }
        let pid_file2 = root.join("child-pids-2.json");
        let fake_slow2 = write_fake_agy(
            &root.join("fake-agy-slow2"),
            &format!(
                r#"
import json, os, subprocess, sys, time
_ = sys.stdin.read()
sub = subprocess.Popen(["python3", "-c", "import time; time.sleep(30)"])
pid_path = {pid_path:?}
tmp_path = pid_path + ".tmp"
with open(tmp_path, "w", encoding="utf-8") as fh:
    json.dump({{"pid": os.getpid(), "pgid": os.getpgid(0), "sub_pid": sub.pid}}, fh)
os.replace(tmp_path, pid_path)
print(json.dumps({{"event": "init", "init": {{"conversation_id": "conv-abort"}}}}), flush=True)
while True:
    time.sleep(0.1)
"#,
                pid_path = pid_file2.to_string_lossy(),
            ),
        );
        let adapter2 = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_slow2.to_string_lossy(),
        ));
        let adapter2_bg = Arc::clone(&adapter2);
        let pf2 = pid_file2.clone();
        let t_abort = thread::spawn(move || {
            for _ in 0..100 {
                if fs::read_to_string(&pf2)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .is_some()
                {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            adapter2_bg.abort_execution();
        });
        let res2 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-agy-2", "", json!({"permission": "read-only"})),
            adapter2,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        t_abort.join().unwrap();
        assert_eq!(res2.state, "cancelled");
        let pids2: Value = serde_json::from_str(&fs::read_to_string(&pid_file2).unwrap()).unwrap();
        wait_pids_dead(
            &[pids2["pid"].as_i64().unwrap(), pids2["sub_pid"].as_i64().unwrap()],
            Duration::from_secs(2),
        );
    }

    #[test]
    fn seq0_failure_does_not_abort_sibling_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        let fake_sib = write_fake_agy(
            &root.join("fake-agy-sibling"),
            r#"
import json, sys, time
_ = sys.stdin.read()
print(json.dumps({"event": "init", "init": {"conversation_id": "conv-sib"}}), flush=True)
time.sleep(0.25)
print(json.dumps({"event": "result", "result": {"status": "SUCCESS", "response": "sibling-ok"}}), flush=True)
"#,
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_sib.to_string_lossy(),
        ));

        let cfg_s = cfg.clone();
        let api_s = Arc::clone(&api);
        let ad_s = Arc::clone(&adapter);
        let t_sib = thread::spawn(move || {
            execute_claimed_attempt(
                &cfg_s,
                api_s,
                sample_claimed_turn(
                    "t-sib",
                    "a-sib",
                    "agent-sib@site-a~22222222-2222-4222-8222-222222222222",
                    "",
                    "",
                    Some("gemini-2.5-pro"),
                    json!({}),
                    "sib",
                ),
                ad_s,
                None,
                None,
                Duration::from_millis(20),
                CheckpointerOptions::default(),
            )
            .unwrap()
        });
        thread::sleep(Duration::from_millis(50));

        struct RejectSeq0Api;
        impl WorkerApi for RejectSeq0Api {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                Ok(None)
            }
            fn checkpoint(
                &self,
                _attempt_id: &str,
                _raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                Err(WorkerError::LeaseTerminated("409 conflict on seq=0".to_owned()))
            }
        }

        let res_bad = execute_claimed_attempt(
            &cfg,
            Arc::new(RejectSeq0Api),
            sample_claimed_turn(
                "t-bad",
                "a-bad",
                "agent-bad@site-a~33333333-3333-4333-8333-333333333333",
                "",
                "",
                Some("gemini-2.5-pro"),
                json!({}),
                "bad",
            ),
            adapter,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let res_sib = t_sib.join().unwrap().unwrap();
        assert!(res_bad.is_none());
        assert_eq!(res_sib.state, "completed");
        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "sibling-ok");
    }

    #[test]
    fn auth_required_strict_fast_fail_with_ssh_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();
        let inv_file = root.join("oauth-invocations.txt");
        let fake_oauth = write_fake_agy(
            &root.join("fake-agy-oauth"),
            &format!(
                r#"
import sys, time
_ = sys.stdin.read()
with open({:?}, "a", encoding="utf-8") as fh:
    fh.write("call\n")
print("Authentication required. Please visit the URL to log in:", flush=True)
print("https://accounts.google.com/o/oauth2/auth?example=1", flush=True)
time.sleep(30)
"#,
                inv_file.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_oauth.to_string_lossy(),
        ));
        let mut fake_env = HashMap::new();
        fake_env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        fake_env.insert(
            "DBUS_SESSION_BUS_ADDRESS".to_owned(),
            "unix:path=/run/user/1000/bus".to_owned(),
        );
        fake_env.insert(
            "SSH_CONNECTION".to_owned(),
            "127.0.0.1 12345 127.0.0.1 22".to_owned(),
        );
        fake_env.insert("SSH_CLIENT".to_owned(), "127.0.0.1 12345 22".to_owned());
        fake_env.insert("SSH_TTY".to_owned(), "/dev/pts/3".to_owned());
        adapter.set_env_override_for_test(Some(fake_env));

        let t0 = Instant::now();
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-auth-strict", "", json!({})),
            adapter,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        let elapsed = t0.elapsed();

        assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
        assert_eq!(res.state, "failed");
        let st = lock_unpoisoned(&api.state);
        let summary = st.checkpoints.last().unwrap()["summary"].as_str().unwrap();
        assert!(summary.to_lowercase().contains("authentication required"));
        assert!(summary.contains("SSH_CONNECTION"));
        let lines: Vec<String> = fs::read_to_string(&inv_file)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(lines, vec!["call"]);
    }

    #[test]
    fn auth_required_fails_fast_when_unrecoverable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();
        let fake_unauth = write_fake_agy(
            &root.join("fake-agy-unauth"),
            r#"
import sys, time
_ = sys.stdin.read()
print("Authentication required. Please visit the URL to log in:", flush=True)
time.sleep(30)
"#,
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_unauth.to_string_lossy(),
        ));
        let mut clean_env = HashMap::new();
        clean_env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        adapter.set_env_override_for_test(Some(clean_env));

        let t0 = Instant::now();
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-auth-fail", "", json!({})),
            adapter,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        let elapsed = t0.elapsed();

        assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
        assert_eq!(res.state, "failed");
        let st = lock_unpoisoned(&api.state);
        let summary = st.checkpoints.last().unwrap()["summary"].as_str().unwrap();
        assert!(summary.to_lowercase().contains("authentication required"));
        assert!(summary.contains("keyring access"));
    }

    #[test]
    fn launch_preflight_checks_agy_login_status() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let fake_preflight = write_fake_agy(
            &root.join("fake-agy-preflight"),
            r#"
import os, sys
if sys.argv[1:3] == ["login", "--status"]:
    if any(os.environ.get(k) for k in ("SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY")):
        print("Error: not signed in; run 'agy login' to sign in", file=sys.stderr, flush=True)
        sys.exit(1)
    print("Signed in as tester@example.com (Google OAuth).", flush=True)
    sys.exit(0)
sys.exit(2)
"#,
        );
        let adapter = AgyWorkerAdapter::new(cfg, fake_preflight.to_string_lossy());
        let mut clean_env = HashMap::new();
        clean_env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        adapter.set_env_override_for_test(Some(clean_env.clone()));
        assert!(adapter.check_launch_preflight().is_ok());

        let mut ssh_env = clean_env;
        ssh_env.insert(
            "SSH_CONNECTION".to_owned(),
            "127.0.0.1 12345 127.0.0.1 22".to_owned(),
        );
        adapter.set_env_override_for_test(Some(ssh_env));
        let err = adapter.check_launch_preflight().unwrap_err();
        assert!(matches!(err, WorkerError::ProviderLogin(_)));
        let msg = err.to_string();
        assert!(msg.contains("not signed in"));
        assert!(msg.contains("SSH_CONNECTION"));
    }

    #[test]
    fn step_update_translates_to_working_status_abi() {
        let active_map: Map<String, Value> = serde_json::from_value(json!({
            "step_index": 2,
            "state": "ACTIVE",
            "step_type": "tool",
            "tool_name": "run_command",
            "tool_info": {
                "name": "run_command",
                "parameters": {"CommandLine": "cargo test --lib"}
            }
        }))
        .unwrap();
        let ev_active = translate_agy_step_update(&active_map).unwrap();
        assert_eq!(ev_active.id.as_deref(), Some("agy-step-2"));
        assert_eq!(ev_active.kind, "tool");
        assert_eq!(ev_active.status, "running");
        assert_eq!(ev_active.label, "run_command");
        assert_eq!(ev_active.detail, "cargo test --lib");

        let done_map: Map<String, Value> = serde_json::from_value(json!({
            "step_index": 2,
            "state": "DONE",
            "step_type": "tool",
            "tool_name": "read_file",
            "duration_seconds": 0.687,
            "tool_info": {
                "name": "read_file",
                "parameters": {"Path": "/home/user/repo/studio/src/App.tsx"}
            }
        }))
        .unwrap();
        let ev_done = translate_agy_step_update(&done_map).unwrap();
        assert_eq!(ev_done.status, "done");
        assert_eq!(ev_done.duration_ms, Some(687));
        assert_eq!(ev_done.detail, "src/App.tsx");

        let skip_map: Map<String, Value> =
            serde_json::from_value(json!({"step_type": "user_input"})).unwrap();
        assert!(translate_agy_step_update(&skip_map).is_none());

        let bare_delta_map: Map<String, Value> =
            serde_json::from_value(json!({"step_type": "response", "text_delta": "hi"})).unwrap();
        assert!(translate_agy_step_update(&bare_delta_map).is_none());

        let thought_map: Map<String, Value> = serde_json::from_value(json!({
            "step_index": 3,
            "state": "ACTIVE",
            "step_type": "thought",
            "thought": "considering options"
        }))
        .unwrap();
        let ev_thought = translate_agy_step_update(&thought_map).unwrap();
        assert_eq!(ev_thought.kind, "thought");
        assert_eq!(ev_thought.label, "thinking");
        assert_eq!(ev_thought.detail, "considering options");

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();
        let fake_tools = write_fake_agy(
            &root.join("fake-agy-tools"),
            r#"
import json, sys, time
_ = sys.stdin.read()
print(json.dumps({"event": "init", "conversation_id": "sid-tools-1"}), flush=True)
print(json.dumps({"event": "step_update", "step_update": {"step_index": 1, "state": "ACTIVE", "step_type": "tool", "tool_name": "run_command", "tool_info": {"parameters": {"CommandLine": "ls -la"}}}}), flush=True)
time.sleep(0.05)
print(json.dumps({"event": "step_update", "step_update": {"step_index": 1, "state": "DONE", "step_type": "tool", "tool_name": "run_command", "duration_seconds": 0.12, "tool_info": {"parameters": {"CommandLine": "ls -la"}}}}), flush=True)
print(json.dumps({"event": "result", "result": {"status": "COMPLETED", "response": "ok"}}), flush=True)
"#,
        );
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-tools-1", "", json!({})),
            Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake_tools.to_string_lossy())),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");
        let st = lock_unpoisoned(&api.state);
        let found_done = st.checkpoints.iter().any(|cp| {
            cp.get("status_events")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|ev| ev["label"] == "run_command" && ev["status"] == "done")
                })
        });
        assert!(found_done);
    }

    #[test]
    fn btw_runs_unattended_without_conversation_and_preserves_session() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();
        let log_path = root.join("agy-btw-invocations.jsonl");
        let fake_btw = write_fake_agy(
            &root.join("fake-agy-btw"),
            &format!(
                r#"
import json, sys
args = sys.argv[1:]
if args[:2] == ["conversations", "clean"]:
    with open({:?}, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({{"clean_args": args}}) + "\n")
    sys.exit(0)
prompt = sys.stdin.read()
with open({:?}, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"args": args, "prompt": prompt}}) + "\n")
print(json.dumps({{"event": "init", "conversation_id": "ephem-agy-999"}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"status": "COMPLETED", "conversation_id": "ephem-agy-999", "response": "AGY BTW ANSWER"}}}}), flush=True)
"#,
                log_path.to_string_lossy(),
                log_path.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(BtwWorkerWrapper(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_btw.to_string_lossy(),
        )));

        for (label, model, meta, text, expected_model, expected_effort) in [
            (
                "summary",
                Some("gemini-2.5-pro"),
                json!({"wake_mode": "summary_refresh", "reasoning_effort": "high"}),
                "",
                "gemini-2.5-pro",
                None,
            ),
            (
                "summary_suffixed_family",
                Some("gemini-4-neon"),
                json!({"wake_mode": "summary_refresh", "reasoning_effort": "xhigh"}),
                "",
                "gemini-4-neon",
                None,
            ),
            (
                "next_prompt",
                Some("gemini-2.5-pro"),
                json!({"wake_mode": "next_prompt", "reasoning_effort": "high"}),
                "",
                "gemini-2.5-pro",
                None,
            ),
            (
                "quote_ask",
                Some("gemini-2.5-pro"),
                json!({"wake_mode": "quote_ask", "quote": "deadlock here", "reasoning_effort": "high"}),
                "Why?",
                "gemini-2.5-pro",
                Some("high"),
            ),
        ] {
            api.clear();
            let _ = fs::remove_file(&log_path);
            let claimed = sample_claimed_turn(
                "t-agy-1",
                &format!("a-btw-{label}"),
                "coder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                "main-agy-sid-1",
                "full-access",
                model,
                meta,
                text,
            );
            assert!(parse_btw_request(&claimed).is_some());
            let res = execute_claimed_attempt(
                &cfg,
                Arc::clone(&api),
                claimed,
                Arc::clone(&adapter),
                None,
                None,
                Duration::from_millis(20),
                CheckpointerOptions::default(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(res.state, "completed", "case={label}");
            let st = lock_unpoisoned(&api.state);
            let terminal = st.checkpoints.last().unwrap();
            assert_eq!(terminal["final_text"], "AGY BTW ANSWER");
            assert_eq!(terminal["harness_binding"]["session_id"], "main-agy-sid-1");
            assert_eq!(terminal["harness_binding"]["permission"], "full-access");

            let inv: Vec<Value> = fs::read_to_string(&log_path)
                .unwrap()
                .lines()
                .filter(|ln| !ln.trim().is_empty())
                .map(|ln| serde_json::from_str(ln).unwrap())
                .collect();
            let run_ev = inv.iter().find(|x| x.get("args").is_some()).unwrap();
            let run_args: Vec<String> = serde_json::from_value(run_ev["args"].clone()).unwrap();
            assert!(run_args.iter().any(|a| a == "auto"));
            assert!(run_args.iter().any(|a| a == "--dangerously-skip-permissions"));
            assert!(!run_args.iter().any(|a| a == "--conversation"));
            let model_pos = run_args.iter().position(|a| a == "--model").unwrap();
            assert_eq!(run_args[model_pos + 1], expected_model, "case={label}");
            let effort_arg = run_args
                .iter()
                .position(|a| a == "--effort")
                .map(|idx| run_args[idx + 1].as_str());
            assert_eq!(effort_arg, expected_effort, "case={label}");
            assert!(run_ev["prompt"].as_str().unwrap().contains("<btw_request "));

            let clean_ev = inv.iter().find(|x| x.get("clean_args").is_some()).unwrap();
            let clean_args: Vec<String> =
                serde_json::from_value(clean_ev["clean_args"].clone()).unwrap();
            assert_eq!(
                clean_args,
                vec!["conversations", "clean", "--yes", "ephem-agy-999"]
            );
        }
    }

    #[test]
    fn python_str_or_empty_truthiness_and_falsy_result_error_confirms_resume() {
        assert_eq!(python_str_or_empty(None), "");
        assert_eq!(python_str_or_empty(Some(&Value::Null)), "");
        assert_eq!(python_str_or_empty(Some(&json!(false))), "");
        assert_eq!(python_str_or_empty(Some(&json!(true))), "True");
        assert_eq!(python_str_or_empty(Some(&json!(0))), "");
        assert_eq!(python_str_or_empty(Some(&json!(0.0))), "");
        assert_eq!(python_str_or_empty(Some(&json!(-0.0))), "");
        assert_eq!(python_str_or_empty(Some(&json!(1))), "1");
        assert_eq!(python_str_or_empty(Some(&json!(1.5))), "1.5");
        assert_eq!(python_str_or_empty(Some(&json!(""))), "");
        assert_eq!(python_str_or_empty(Some(&json!("err"))), "err");
        assert_eq!(python_str_or_empty(Some(&json!([]))), "");
        assert_eq!(python_str_or_empty(Some(&json!([1]))), "[1]");
        assert_eq!(python_str_or_empty(Some(&json!({}))), "");
        assert_eq!(
            python_str_or_empty(Some(&json!({"msg": "boom"}))),
            "{\"msg\":\"boom\"}"
        );

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_pipe_cfg(root, None);
        let api = MockWorkerApi::new();

        for (label, err_json, expected_sid) in [
            ("empty_obj", "{}", "conv-falsy-obj"),
            ("empty_arr", "[]", "conv-falsy-arr"),
            ("zero", "0", "conv-falsy-zero"),
        ] {
            api.clear();
            let fake_agy = write_fake_agy(
                &root.join(format!("fake-agy-falsy-{label}")),
                &format!(
                    r#"
import json, sys
_ = sys.stdin.read()
print('warning: transient conversation "conv-old" not found', file=sys.stderr, flush=True)
print(json.dumps({{
    "event": "result",
    "result": {{
        "conversation_id": {expected_sid:?},
        "status": "OK",
        "error": {err_json},
        "response": "ok-{label}"
    }}
}}), flush=True)
"#
                ),
            );
            let res = execute_claimed_attempt(
                &cfg,
                Arc::clone(&api),
                default_turn(
                    &format!("a-falsy-{label}"),
                    "conv-old",
                    json!({"permission": "read-only"}),
                ),
                Arc::new(AgyWorkerAdapter::new(
                    cfg.clone(),
                    fake_agy.to_string_lossy(),
                )),
                None,
                None,
                Duration::from_millis(10),
                CheckpointerOptions::default(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(res.state, "completed", "case={label}");
            let st = lock_unpoisoned(&api.state);
            let terminal = st.checkpoints.last().unwrap();
            assert_eq!(terminal["final_text"], format!("ok-{label}"));
            assert_eq!(terminal["harness_binding"]["session_id"], expected_sid);
            assert!(!st.checkpoints.iter().any(|c| c["state"] == "session_lost"));
        }
    }

    #[test]
    fn test_parse_agy_models_and_usage_json() {
        let raw_models = "Fetching available models...\n{\"status\":\"SUCCESS\",\"command\":{\"name\":\"models\",\"data\":{\"models\":[{\"id\":\"gemini-4-neon-xhigh\",\"label\":\"Gemini Neon (XHigh)\"},{\"id\":\"gemini-4-carbon-high\",\"label\":\"Gemini Carbon (High)\"}]}}}\n";
        let models = parse_agy_models_output(raw_models);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].display_name.as_deref(), Some("Gemini Neon"));
        assert_eq!(models[0].reasoning_efforts, vec!["xhigh"]);
        assert_eq!(models[0].default_reasoning_effort, None);
        assert_eq!(models[1].id, "gemini-4-carbon");
        assert_eq!(models[1].display_name.as_deref(), Some("Gemini Carbon"));
        assert_eq!(models[1].reasoning_efforts, vec!["high"]);
        assert_eq!(models[1].default_reasoning_effort, None);
        assert!(models.iter().all(|m| !m.is_default));

        let raw_usage: Value = serde_json::from_str(r#"{"command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.05,"reset_time":"2026-12-27T20:21:26Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0.80,"reset_time":"2026-12-24T14:28:13Z"}
            ]},
            {"name":"Claude and GPT models","buckets":[
                {"id":"3p-weekly","window":"weekly","remaining_fraction":0.42,"reset_time":"2026-12-27T15:18:07Z"}
            ]}
        ]}}}"#).unwrap();
        let parsed = parse_agy_usage_json(&raw_usage).unwrap();
        assert!((parsed[0].remaining_pct - 5.0).abs() < 0.1);
        assert_eq!(parsed[0].reset_at.as_deref(), Some("2026-12-27T20:21:26Z"));
        assert_eq!(parsed[0].model_prefixes, ["gemini-"]);
    }

    #[test]
    fn limited_turn_reprobes_slot_before_reporting_exhaustion() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = make_pipe_cfg(tmp.path(), None);
        let home = resolve_slot_home(&cfg, "agy", "slot-test").unwrap();
        ensure_slot_home_dir(&home).unwrap();
        fs::write(home.join("account"), "fixture").unwrap();
        let fp = sha256_hex("agy:fixture@example.test");
        fs::write(home.parent().unwrap().join("identity"), sha256_hex(&format!("slot-test:{fp}"))).unwrap();
        let fake = write_fake_agy(
            &tmp.path().join("agy"),
            r#"
import json, sys
if "login" in sys.argv:
    print("Signed in as fixture@example.test")
elif "usage" in sys.argv:
    print(json.dumps({"groups": [
        {"name":"Gemini", "buckets":[{"remaining_fraction":0}]},
        {"name":"Other", "buckets":[{"remaining_fraction":0.9}]}
    ]}))
else:
    sys.stdin.read()
    print(json.dumps({"event":"result","result":{"status":"RESOURCE_EXHAUSTED"}}))
"#,
        );
        let api = MockWorkerApi::new();
        let mut turn = default_turn("limited", "", json!({"permission":"full-access"}));
        turn.account_slot_id = Some("slot-test".into());
        let result = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn,
            Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy())),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.state, "failed");
        let state = lock_unpoisoned(&api.state);
        let balance = state.balances.last().expect("usage probe");
        assert_eq!(balance.health, chobits_core::SlotHealth::Ready);
        assert_eq!(balance.quota_groups[0].remaining_pct, 0.0);
        assert_eq!(balance.quota_groups[1].remaining_pct, 90.0);
    }

    #[test]
    fn usage_keeps_independent_groups_and_rejects_invalid_probes() {
        use chobits_core::SlotHealth;
        let usage = json!({"groups": [
            {"name":"Gemini", "buckets":[{"window":"weekly (rolling)", "remaining_fraction":0.0}]},
            {"name":"Other", "buckets":[{"remaining_fraction":0.9, "reset_time":"2026-12-27T20:21:26Z"}]}
        ]});
        for out in [
            serde_json::to_string_pretty(&usage).unwrap(),
            format!("loading\n{usage}\n{{}}"),
        ] {
            let balance = agy_usage_balance("slot", out.as_bytes());
            assert_eq!(balance.health, SlotHealth::Ready);
            assert_eq!(balance.remaining_pct, None);
            assert_eq!(balance.quota_groups[1].reset_at.as_deref(), Some("2026-12-27T20:21:26Z"));
            assert_eq!(balance.quota_groups.len(), 2);
            assert_eq!(balance.quota_groups[0].window, "weekly (rolling)");
            assert_eq!(balance.quota_groups[0].remaining_pct, 0.0);
            assert_eq!(balance.quota_groups[1].remaining_pct, 90.0);
        }
        let mut exhausted = usage;
        exhausted["groups"][1]["buckets"][0]["remaining_fraction"] = json!(0);
        let balance = agy_usage_balance("slot", exhausted.to_string().as_bytes());
        assert!(balance.quota_groups.iter().all(|g| g.remaining_pct == 0.0));
        for invalid in [
            json!({"groups":[{"name":"Gemini","buckets":[{"remaining_fraction":1.1}]}]}),
            json!({"groups":[{"name":"Gemini","buckets":[{"remaining_fraction":0.9},{}]}]}),
            json!({"groups":[{"name":"Unknown","buckets":[{"remaining_fraction":0.9}]}]}),
        ] {
            assert_eq!(agy_usage_balance("slot", invalid.to_string().as_bytes()).health, SlotHealth::Unavailable);
        }
        let invalid = agy_usage_balance("slot", b"{}");
        assert_eq!(invalid.health, SlotHealth::Unavailable);
        assert!(!invalid.measured);
    }

    #[test]
    fn structured_failures_survive_a_successful_exit_and_generic_diagnostics() {
        for (status, reason) in [("RESOURCE_EXHAUSTED", ""), ("ERROR", "rate_limit")] {
            let summary = agy_failure_summary(status, reason, "", "retry later", 0).unwrap();
            assert!(is_rate_limit_error(&summary));
            assert!(summary.contains("retry later"));
        }
        assert_eq!(
            agy_failure_summary("SUCCESS", "", "error", "", 0).as_deref(),
            Some("error")
        );
        assert!(agy_failure_summary("NO_TOOL_CALL", "", "", "warning", 0).is_none());
    }

    const PY_HOOK_HELPER: &str = r#"
import json, os, sys, termios, urllib.request

def set_noncanon():
    fd = sys.stdin.fileno()
    if os.isatty(fd):
        attrs = termios.tcgetattr(fd)
        attrs[3] &= ~(termios.ICANON | termios.ECHO)
        attrs[6][termios.VMIN] = 1
        attrs[6][termios.VTIME] = 0
        termios.tcsetattr(fd, termios.TCSADRAIN, attrs)

def read_prompt(buf):
    fd = sys.stdin.fileno()
    ps, pe = b"\x1b[200~", b"\x1b[201~"
    while True:
        if ps in buf:
            si = buf.index(ps)
            ei = buf.find(pe, si + len(ps))
            if ei != -1:
                after = ei + len(pe)
                for i in range(after, len(buf)):
                    if buf[i] in (10, 13):
                        raw = bytes(buf[si + len(ps):ei])
                        del buf[:i + 1]
                        return raw.decode("utf-8", "replace")
        chunk = os.read(fd, 4096)
        if not chunk:
            return None
        buf.extend(chunk)

def post_hook(event_name, payload):
    url = os.environ["CHOBITS_HOOK_BRIDGE_URL"]
    body = dict(payload)
    body["hookEventName"] = event_name
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read().decode("utf-8"))
"#;

    #[test]
    fn ensure_agy_bridge_plugin_writes_valid_atomic_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let plugin_dir = ensure_agy_bridge_plugin(&home).unwrap();
        assert_eq!(
            plugin_dir,
            home.join(".gemini/config/plugins/chobits-bridge")
        );

        let plugin_path = plugin_dir.join("plugin.json");
        let hooks_path = plugin_dir.join("hooks.json");
        let plugin: Value = serde_json::from_str(&fs::read_to_string(&plugin_path).unwrap()).unwrap();
        assert_eq!(plugin, json!({"name": "chobits-bridge"}));

        let hooks: Value = serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
        let spec = hooks["chobits-bridge"].as_object().unwrap();

        for flat_event in ["SessionStart", "PreInvocation", "PostInvocation", "Stop"] {
            let arr = spec[flat_event].as_array().unwrap();
            assert_eq!(arr.len(), 1, "{flat_event}");
            assert_eq!(arr[0]["type"], "command");
            assert_eq!(arr[0]["timeout"], 10);
            assert!(arr[0]["command"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(arr[0].get("matcher").is_none());
        }
        for grouped_event in ["PreToolUse", "PostToolUse"] {
            let arr = spec[grouped_event].as_array().unwrap();
            assert_eq!(arr.len(), 1, "{grouped_event}");
            assert_eq!(arr[0]["matcher"], "*");
            let inner = arr[0]["hooks"].as_array().unwrap();
            assert_eq!(inner.len(), 1);
            assert_eq!(inner[0]["type"], "command");
            assert_eq!(inner[0]["timeout"], 10);
        }

        // Calling again is idempotent (preserves exact bytes & leaves no temp files).
        let before_hooks = fs::read_to_string(&hooks_path).unwrap();
        let mtime_before = fs::metadata(&hooks_path).unwrap().modified().unwrap();
        thread::sleep(Duration::from_millis(20));
        ensure_agy_bridge_plugin(&home).unwrap();
        let after_hooks = fs::read_to_string(&hooks_path).unwrap();
        let mtime_after = fs::metadata(&hooks_path).unwrap().modified().unwrap();
        assert_eq!(before_hooks, after_hooks);
        assert_eq!(mtime_before, mtime_after);
        let names: Vec<String> = fs::read_dir(&plugin_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2);

        // Transport selector defaults to "acp" and honors config "pipe".
        let cfg_default = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        if std::env::var("CHOBITS_AGY_TRANSPORT")
            .unwrap_or_default()
            .is_empty()
        {
            assert_eq!(resolve_agy_transport(&cfg_default), "acp");
            let cfg_pipe = make_pipe_cfg(tmp.path(), None);
            assert_eq!(resolve_agy_transport(&cfg_pipe), "pipe");
        }
    }

    fn make_pty_cfg(root: &Path, bwrap: Option<&str>) -> WorkerConfig {
        let mut cfg = make_cfg(root, bwrap);
        cfg.file_cfg = json!({"worker":{"agy":{"transport":"pty"}}})
            .as_object()
            .unwrap()
            .clone();
        cfg
    }

    #[test]
    fn pty_trust_modal_auto_dismissed_with_enter() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-trust"),
            &format!(
                r#"{PY_HOOK_HELPER}
set_noncanon()
print("Do you trust the contents of this project?", flush=True)
print("> Yes, I trust this folder", flush=True)
ch = os.read(sys.stdin.fileno(), 16)
assert b"\r" in ch or b"\n" in ch, f"expected Enter, got {{ch!r}}"
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
assert prompt is not None
tp = {tp:?}
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "trusted-ok"}}) + "\n")
common = {{"conversationId": "sid-trust-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-trust", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");
        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "trusted-ok");
        adapter.shutdown();
    }

    #[test]
    fn pty_lazy_session_start_and_warm_pool_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let spawn_log = root.join("spawns.log");
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-warm"),
            &format!(
                r#"{PY_HOOK_HELPER}
with open({spawn_log:?}, "a", encoding="utf-8") as sf:
    sf.write(str(os.getpid()) + "\n")
set_noncanon()
print("> \n? for shortcuts", flush=True)
buf = bytearray()
tp = {tp:?}
turn = 0
while True:
    prompt = read_prompt(buf)
    if prompt is None:
        break
    turn += 1
    common = {{"conversationId": "sid-warm-1", "transcriptPath": tp}}
    with open(tp, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
        fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": f"warm-reply-{{turn}}"}}) + "\n")
    if turn == 1:
        post_hook("SessionStart", common)
    post_hook("PreInvocation", {{**common, "invocationNum": 0}})
    post_hook("PostInvocation", {{**common, "invocationNum": 0}})
    post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
    print("\n> \n? for shortcuts", flush=True)
"#,
                spawn_log = spawn_log.to_string_lossy(),
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        // Turn 1: cold boot (no session_id yet) -> binds sid-warm-1 and returns warm PTY to pool.
        let r1 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-warm-1", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r1.state, "completed");
        assert_eq!(adapter.warm_pool.len(), 1);
        {
            let st = lock_unpoisoned(&api.state);
            assert_eq!(st.checkpoints.last().unwrap()["final_text"], "warm-reply-1");
            assert_eq!(
                st.checkpoints.last().unwrap()["harness_binding"]["session_id"],
                "sid-warm-1"
            );
        }

        // Turn 2: same session_id -> reuses warm PTY (still 1 spawn!).
        api.clear();
        let r2 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-warm-2", "sid-warm-1", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r2.state, "completed");
        {
            let st = lock_unpoisoned(&api.state);
            assert_eq!(st.checkpoints.last().unwrap()["final_text"], "warm-reply-2");
        }

        let spawns: Vec<String> = fs::read_to_string(&spawn_log)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(spawns.len(), 1, "expected 1 spawn for 2 turns, got {spawns:?}");
        adapter.shutdown();
    }

    #[test]
    fn pty_post_invocation_closes_pending_tool_without_post_tool_use() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-tool-close"),
            &format!(
                r#"{PY_HOOK_HELPER}
import time
set_noncanon()
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
tp = {tp:?}
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "tool-closed-ok"}}) + "\n")
common = {{"conversationId": "sid-tool-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PreToolUse", {{**common, "stepIdx": 1, "toolCall": {{"id": "tc-42", "name": "run_command", "args": {{"CommandLine": "cargo check"}}}}}})
time.sleep(0.05)
# Intentionally omit PostToolUse.
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-tool-close", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");

        let st = lock_unpoisoned(&api.state);
        let all_status: Vec<&Value> = st
            .checkpoints
            .iter()
            .filter_map(|cp| cp.get("status_events").and_then(Value::as_array))
            .flatten()
            .collect();
        let saw_running = all_status
            .iter()
            .any(|ev| ev["id"] == "tc-42" && ev["status"] == "running" && ev["label"] == "run_command");
        let done_ev = all_status
            .iter()
            .find(|ev| ev["id"] == "tc-42" && ev["status"] == "done" && ev["label"] == "run_command");
        assert!(saw_running, "expected running tool event: {all_status:?}");
        let done_ev = done_ev.expect("expected PostInvocation to close tool as done");
        let dur = done_ev
            .get("durationMs")
            .or_else(|| done_ev.get("duration_ms"))
            .and_then(Value::as_u64);
        assert!(dur.is_some(), "expected durationMs on done tool event: {done_ev}");
        adapter.shutdown();
    }

    #[test]
    fn pty_transcript_extracts_final_text_and_thinking_status() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-transcript"),
            &format!(
                r#"{PY_HOOK_HELPER}
set_noncanon()
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
tp = {tp:?}
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "thinking": "Inspecting cache lock", "content": "intermediate text", "tool_calls": [{{"id": "t1", "name": "read_file", "args": {{"Path": "lib.rs"}}}}]}}) + "\n")
    fh.write(json.dumps({{"type": "GENERIC", "content": "file contents"}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "thinking": "Formulating final answer", "content": "REAL FINAL RESPONSE"}}) + "\n")
common = {{"conversationId": "sid-tr-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-tr", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");

        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "REAL FINAL RESPONSE");
        let thoughts: Vec<&str> = st
            .checkpoints
            .iter()
            .filter_map(|cp| cp.get("status_events").and_then(Value::as_array))
            .flatten()
            .filter(|ev| ev["kind"] == "thought")
            .filter_map(|ev| ev["detail"].as_str())
            .collect();
        assert!(thoughts.contains(&"Inspecting cache lock"), "{thoughts:?}");
        assert!(thoughts.contains(&"Formulating final answer"), "{thoughts:?}");
        adapter.shutdown();
    }

    #[test]
    fn pty_session_lost_on_resume_emits_zero_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let fake = write_fake_agy(
            &root.join("fake-agy-pty-lost"),
            r#"import sys
print("Error: conversation agy-sid-001 not found", flush=True)
sys.exit(1)
"#,
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-pty-lost", "agy-sid-001", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "session_lost");
        assert_eq!(adapter.warm_pool.len(), 0);
        let st = lock_unpoisoned(&api.state);
        let total_frames: usize = st
            .checkpoints
            .iter()
            .filter_map(|cp| cp.get("raw_frames").and_then(Value::as_array))
            .map(Vec::len)
            .sum();
        assert_eq!(total_frames, 0);
        assert_eq!(st.checkpoints.last().unwrap()["lost_session_id"], "agy-sid-001");
        adapter.shutdown();
    }

    #[test]
    fn pty_steer_injected_via_pre_invocation_and_acked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        {
            let mut st = lock_unpoisoned(&api.state);
            st.steer_on_seq = Some((
                0,
                TurnSteerDirective {
                    steer_seq: 7,
                    id: "steer-7".to_owned(),
                    post_seq: 7,
                    instruction: "Please also run unit tests".to_owned(),
                    requested_by: "tester".to_owned(),
                    created_at: "2026-12-24T00:00:00Z".to_owned(),
                    input_snapshot: None,
                },
            ));
        }
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-steer"),
            &format!(
                r#"{PY_HOOK_HELPER}
import time
set_noncanon()
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
tp = {tp:?}
common = {{"conversationId": "sid-steer-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
# Allow the worker loop to poll the steer queued on seq=0 before PreInvocation.
time.sleep(0.25)
resp = post_hook("PreInvocation", {{**common, "invocationNum": 0}})
steps = resp.get("injectSteps", [])
injected = steps[0]["userMessage"] if steps else "NONE"
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": f"steered:{{injected}}"}}) + "\n")
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-steer", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");

        let st = lock_unpoisoned(&api.state);
        assert_eq!(
            st.checkpoints.last().unwrap()["final_text"],
            "steered:Please also run unit tests"
        );
        assert!(
            st.acked_steer_seqs.contains(&7),
            "expected steer_seq 7 to be acked, got {:?}",
            st.acked_steer_seqs
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_escape_cancel_closes_pty_without_pooling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = Some(1);
            st.cancel_reason = "User hit Escape".to_owned();
        }
        let pid_file = root.join("pty-cancel.pid");
        let esc_file = root.join("pty-saw-esc.txt");
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-esc"),
            &format!(
                r#"{PY_HOOK_HELPER}
import select
set_noncanon()
open({pid_file:?}, "w").write(str(os.getpid()))
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
tp = {tp:?}
common = {{"conversationId": "sid-esc-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
fd = sys.stdin.fileno()
while True:
    r, _, _ = select.select([fd], [], [], 0.05)
    if r:
        data = os.read(fd, 64)
        if b"\x1b" in data:
            open({esc_file:?}, "w").write("esc")
            print("Interrupted \u00b7 What should Antigravity CLI do instead?", flush=True)
            select.select([], [], [], 5.0)
"#,
                pid_file = pid_file.to_string_lossy(),
                esc_file = esc_file.to_string_lossy(),
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-esc", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "cancelled");
        assert!(esc_file.exists(), "expected Escape byte to reach PTY child");
        assert_eq!(adapter.warm_pool.len(), 0, "cancelled PTY must not be pooled");
        let pid: i64 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        wait_pids_dead(&[pid], Duration::from_secs(2));
        adapter.shutdown();
    }

    #[test]
    fn adapter_shutdown_and_drop_cleanup_staged_host_plugin_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = make_pty_cfg(tmp.path(), None);

        // Verify shutdown() cleans up tracked host plugin dir.
        let home1 = tmp.path().join("host-home-1");
        let plugin_dir1 = ensure_agy_bridge_plugin(&home1).unwrap();
        assert!(plugin_dir1.exists());
        let adapter1 = AgyWorkerAdapter::new(cfg.clone(), "agy");
        lock_unpoisoned(&adapter1.staged_host_plugin_dirs).insert(plugin_dir1.clone());
        adapter1.shutdown();
        assert!(!plugin_dir1.exists(), "shutdown() must remove staged host plugin dir");

        // Verify Drop cleans up tracked host plugin dir.
        let home2 = tmp.path().join("host-home-2");
        let plugin_dir2 = ensure_agy_bridge_plugin(&home2).unwrap();
        assert!(plugin_dir2.exists());
        {
            let adapter2 = AgyWorkerAdapter::new(cfg, "agy");
            lock_unpoisoned(&adapter2.staged_host_plugin_dirs).insert(plugin_dir2.clone());
        }
        assert!(!plugin_dir2.exists(), "Drop must remove staged host plugin dir");
    }

    #[test]
    fn parse_agy_models_groups_family_efforts_and_omits_effort_for_orchestrators() {
        let raw = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[{"id":"gemini-4-neon-high","label":"Gemini Neon (High)"},{"id":"gemini-4-neon-xhigh","label":"Gemini Neon (XHigh)"},{"id":"gemini-4-neon-medium","label":"Gemini Neon (Medium)"},{"id":"gemini-4-neon-low","label":"Gemini Neon (Low)"},{"id":"claude-opus-5-5-low","label":"Claude Opus 5.5 (Low)"},{"id":"claude-opus-5-5-medium","label":"Claude Opus 5.5 (Medium)"},{"id":"claude-opus-5-5-high","label":"Claude Opus 5.5 (High)"},{"id":"gemini-pro-orchestrator-neon","label":"Orchestrator (Neon)"},{"id":"gemini-pro-orchestrator","label":"Orchestrator (Carbon)"}]}}}"#;
        let models = parse_agy_models_output(raw);
        assert_eq!(models.len(), 4);
        let find = |id: &str| models.iter().find(|m| m.id == id).unwrap();

        assert_eq!(
            find("gemini-4-neon").display_name.as_deref(),
            Some("Gemini Neon")
        );
        assert_eq!(
            find("gemini-4-neon").reasoning_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(find("gemini-4-neon").default_reasoning_effort, None);
        assert_eq!(
            find("claude-opus-5-5").display_name.as_deref(),
            Some("Claude Opus 5.5")
        );
        assert_eq!(
            find("claude-opus-5-5").reasoning_efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(find("claude-opus-5-5").default_reasoning_effort, None);
        assert!(
            find("gemini-pro-orchestrator-neon")
                .reasoning_efforts
                .is_empty()
        );
        assert_eq!(
            find("gemini-pro-orchestrator-neon").default_reasoning_effort,
            None
        );
        assert!(find("gemini-pro-orchestrator").reasoning_efforts.is_empty());
        assert_eq!(
            find("gemini-pro-orchestrator").default_reasoning_effort,
            None
        );
        assert!(
            models
                .iter()
                .all(|m| !m.is_default && m.default_reasoning_effort.is_none())
        );

        // Single-variant suffixed model collapses to its base and preserves its single effort.
        let single = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[{"id":"claude-opus-4-6-high","label":"Claude Opus 4.6 (High)"}]}}}"#;
        let single_models = parse_agy_models_output(single);
        assert_eq!(single_models.len(), 1);
        assert_eq!(single_models[0].id, "claude-opus-4-6");
        assert_eq!(
            single_models[0].display_name.as_deref(),
            Some("Claude Opus 4.6")
        );
        assert_eq!(single_models[0].reasoning_efforts, vec!["high"]);
        assert_eq!(single_models[0].default_reasoning_effort, None);

        // Mixed unsuffixed + suffixed entries merge onto a single entry without duplicates.
        let mixed = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[{"id":"custom-foo","label":"Custom Foo"},{"id":"custom-foo-high","label":"Custom Foo (High)"}]}}}"#;
        let mixed_models = parse_agy_models_output(mixed);
        assert_eq!(mixed_models.len(), 1);
        assert_eq!(mixed_models[0].id, "custom-foo");
        assert_eq!(mixed_models[0].reasoning_efforts, vec!["high"]);
        assert_eq!(mixed_models[0].default_reasoning_effort, None);
    }

    #[test]
    fn resolve_agy_cli_model_and_effort_collapses_and_preserves_legacy_ids() {
        let raw = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[{"id":"gemini-4-neon-high","label":"Gemini Neon (High)"},{"id":"gemini-4-neon-xhigh","label":"Gemini Neon (XHigh)"},{"id":"gemini-4-carbon-high","label":"Gemini Carbon (High)"},{"id":"gemini-pro-orchestrator","label":"Orchestrator (Carbon)"}]}}}"#;
        let (_, discovered) = parse_agy_models_with_families(raw);

        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-4-neon"), Some("xhigh"), &discovered),
            (Some("gemini-4-neon-xhigh".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-4-carbon"), None, &discovered),
            (Some("gemini-4-carbon".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-4-neon-high"), Some("high"), &discovered),
            (Some("gemini-4-neon-high".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(
                Some("gemini-4-neon-high"),
                Some("xhigh"),
                &discovered
            ),
            (Some("gemini-4-neon-xhigh".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-3-pro"), Some("xhigh"), &discovered),
            (Some("gemini-3-pro".to_owned()), Some("xhigh".to_owned()))
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-pro-orchestrator"), None, &discovered),
            (Some("gemini-pro-orchestrator".to_owned()), None)
        );
        // Empty discovered map never guesses suffixes for unknown model families.
        let empty = HashMap::new();
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-4-neon"), None, &empty),
            (Some("gemini-4-neon".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort(Some("gemini-4-neon"), Some("low"), &empty),
            (Some("gemini-4-neon".to_owned()), Some("low".to_owned()))
        );

        // Minimized effort resolution selects the lowest supported effort across suffixed and unsuffixed models.
        let raw_with_low = r#"{"status":"SUCCESS","command":{"name":"models","data":{"models":[{"id":"gemini-4-neon-low","label":"Gemini Neon (Low)"},{"id":"gemini-4-neon-high","label":"Gemini Neon (High)"},{"id":"gemini-4-neon-xhigh","label":"Gemini Neon (XHigh)"},{"id":"gemini-4-carbon-medium","label":"Gemini Carbon (Medium)"},{"id":"gemini-4-carbon-high","label":"Gemini Carbon (High)"}]}}}"#;
        let (_, discovered_with_low) = parse_agy_models_with_families(raw_with_low);
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(Some("gemini-4-neon"), &discovered_with_low),
            (Some("gemini-4-neon-low".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(
                Some("gemini-4-neon-xhigh"),
                &discovered_with_low
            ),
            (Some("gemini-4-neon-low".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(
                Some("gemini-4-carbon"),
                &discovered_with_low
            ),
            (Some("gemini-4-carbon-medium".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(Some("gemini-4-neon"), &discovered),
            (Some("gemini-4-neon-high".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(Some("gemini-4-neon"), &empty),
            (Some("gemini-4-neon".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(Some("gemini-3-pro"), &discovered_with_low),
            (Some("gemini-3-pro".to_owned()), None)
        );
        assert_eq!(
            resolve_agy_cli_model_and_effort_minimized(None, &discovered_with_low),
            (None, None)
        );
    }

    #[test]
    fn has_agy_focused_button_tolerates_multiple_spaces_and_checks_boundaries() {
        assert!(has_agy_focused_button("> done", "done"));
        assert!(has_agy_focused_button("[previous]    >  done ", "done"));
        assert!(has_agy_focused_button(">\tprevious", "previous"));
        assert!(has_agy_focused_button("  >  previous ", "previous"));
        assert!(!has_agy_focused_button(">done", "done"));
        assert!(!has_agy_focused_button("> done-more", "done"));
        assert!(!has_agy_focused_button("[previous] [done]", "done"));
    }

    #[test]
    fn agy_prompt_ready_rejects_onboarding_and_status_bar_false_positives() {
        assert!(!is_agy_prompt_ready(
            "Welcome to Antigravity CLI!\nChoose your color scheme:\n> terminal\n[Next]\n↑/↓ Navigate · enter Confirm\nauto · Gemini Neon · high",
            false
        ));
        assert!(!is_agy_prompt_ready(
            "Terms of Service & Data Use\n> [x] Yes, I agree to help improve Antigravity CLI\n[Previous] [Done]\n↑/↓ Navigate · enter Toggle\nauto · Gemini Neon · high",
            false
        ));
        assert!(!is_agy_prompt_ready(
            "Select login method:\n> 1. Continue with Google\n2. Use enterprise SSO\n↑/↓ Navigate · enter Select",
            false
        ));
        assert!(!is_agy_prompt_ready(
            "Do you trust the contents of this project?\n> Yes, I trust this folder\nNo, exit\n↑/↓ Navigate · enter Confirm",
            true
        ));
        assert!(is_agy_prompt_ready(
            "────────────────────────────────\n> \n────────────────────────────────\n? for shortcuts\nauto · Gemini Neon · high",
            false
        ));
        assert!(is_agy_prompt_ready("> \n? for shortcuts", true));
    }

    #[test]
    fn pty_onboarding_color_scheme_tos_and_trust_modals_never_toggle_agree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let transcript = root.join("transcript_full.jsonl");
        let events_log = root.join("modal_keys.log");
        let fake = write_fake_agy(
            &root.join("fake-agy-onboarding"),
            &format!(
                r#"{PY_HOOK_HELPER}
def clear():
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.flush()

def log_key(label, data):
    with open({events_log:?}, "a", encoding="utf-8") as lf:
        lf.write(f"{{label}}:{{data!r}}\n")

set_noncanon()
clear()
print("Welcome to Antigravity CLI!\r\nChoose your color scheme:\r\n> terminal\r\n[Next]\r\n↑/↓ Navigate · enter Confirm\r\nauto · Gemini Neon · high", flush=True)
k1 = os.read(sys.stdin.fileno(), 64)
log_key("color", k1)
assert b"\x1b[200~" not in k1, f"prompt pasted on color scheme modal: {{k1!r}}"
assert b"\r" in k1 or b"\n" in k1, f"expected Enter on color scheme modal, got {{k1!r}}"

clear()
print("Terms of Service & Data Use\r\n> [x] Yes, I agree to help improve Antigravity CLI\r\n[Previous] [Done]\r\n↑/↓ Navigate · enter Toggle\r\nauto · Gemini Neon · high", flush=True)
k2 = os.read(sys.stdin.fileno(), 64)
log_key("tos_checkbox", k2)
assert b"\r" not in k2 and b"\n" not in k2, f"MUST NEVER press Enter on TOS checkbox! got {{k2!r}}"
assert b"\x1b[B" in k2, f"expected Down arrow on TOS checkbox, got {{k2!r}}"

clear()
print("Terms of Service & Data Use\r\n[x] Yes, I agree to help improve Antigravity CLI\r\n>  Previous \r\n↑/↓ Navigate · enter Confirm\r\nauto · Gemini Neon · high", flush=True)
k3 = os.read(sys.stdin.fileno(), 64)
log_key("tos_prev", k3)
assert b"\x1b[C" in k3, f"expected Right arrow on Previous button, got {{k3!r}}"

clear()
print("Terms of Service & Data Use\r\n[x] Yes, I agree to help improve Antigravity CLI\r\n  [Previous]    >  Done \r\n↑/↓ Navigate · enter Confirm\r\nauto · Gemini Neon · high", flush=True)
k4 = os.read(sys.stdin.fileno(), 64)
log_key("tos_done", k4)
assert b"\r" in k4 or b"\n" in k4, f"expected Enter on Done button, got {{k4!r}}"

clear()
print("Do you trust the contents of this project?\r\n> Yes, I trust this folder\r\n  No, exit\r\n↑/↓ Navigate · enter Confirm\r\nauto · Gemini Neon · high", flush=True)
k5 = os.read(sys.stdin.fileno(), 64)
log_key("trust", k5)
assert b"\r" in k5 or b"\n" in k5, f"expected Enter on trust modal, got {{k5!r}}"

clear()
print("> \r\n? for shortcuts\r\nauto · Gemini Neon · high", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
assert prompt is not None
tp = {tp:?}
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "onboarded-ok"}}) + "\n")
common = {{"conversationId": "sid-onboard-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                events_log = events_log.to_string_lossy(),
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-onboard", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed", "key_log={:?}", fs::read_to_string(&events_log));
        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "onboarded-ok");
        adapter.shutdown();
    }

    #[test]
    fn pty_trust_modal_with_no_exit_selected_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-trust-no-first"),
            &format!(
                r#"{PY_HOOK_HELPER}
def clear():
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.flush()

set_noncanon()
clear()
print("Do you trust the contents of this project?\r\n> No, exit\r\n  Yes, I trust this folder\r\n↑/↓ Navigate · enter Confirm", flush=True)
keys = b""
while b"\r" not in keys and b"\n" not in keys:
    keys += os.read(sys.stdin.fileno(), 64)
assert b"\x1b[B" in keys, f"expected Down before Enter when No is selected first, got {{keys!r}}"
clear()
print("> \r\n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
assert prompt is not None
tp = {tp:?}
with open(tp, "w", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": prompt}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "trust-moved-ok"}}) + "\n")
common = {{"conversationId": "sid-trust-no-1", "transcriptPath": tp}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-trust-no", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");
        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "trust-moved-ok");
        adapter.shutdown();
    }

    #[test]
    fn pty_prompt_start_timeout_fails_with_screen_context() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let fake = write_fake_agy(
            &root.join("fake-agy-hang"),
            &format!(
                r#"{PY_HOOK_HELPER}
import time
set_noncanon()
print("> \r\n? for shortcuts\r\nSTUCK_BANNER_LINE", flush=True)
buf = bytearray()
_ = read_prompt(buf)
time.sleep(10)
"#
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));
        adapter.set_prompt_start_timeout_for_test(Some(Duration::from_millis(300)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-hang", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "failed");
        let st = lock_unpoisoned(&api.state);
        let summary = st.checkpoints.last().unwrap()["summary"]
            .as_str()
            .unwrap_or("");
        assert!(
            summary.contains("Timed out waiting for agy to start turn"),
            "unexpected summary: {summary}"
        );
        assert!(
            summary.contains("STUCK_BANNER_LINE"),
            "expected screen context in summary: {summary}"
        );
        assert_eq!(adapter.warm_pool.len(), 0);
        adapter.shutdown();
    }

    #[test]
    fn agy_prompt_ready_rejects_feedback_survey_banner() {
        assert!(!is_agy_prompt_ready(
            "────────────────────────────────\n> \n────────────────────────────────\n? for shortcuts\n↑/↓ navigate · 1-3 select · enter confirm · esc dismiss\nauto · Gemini Neon · high",
            false
        ));
        assert!(!is_agy_prompt_ready(
            "What went wrong? Select a category to assist your report:\n> 1. Ignored instructions\n? for shortcuts",
            false
        ));
    }

    #[test]
    fn pty_cold_resume_falls_back_to_pipe_transport() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let argv_log = root.join("cold-resume-argv.json");
        let fake = write_fake_agy(
            &root.join("fake-agy-cold-resume"),
            &format!(
                r#"import json, sys
argv = sys.argv[1:]
with open({argv_log:?}, "w", encoding="utf-8") as fh:
    fh.write(json.dumps(argv))
assert "--input-format" in argv and "text" in argv, argv
assert "--output-format" in argv and "stream-json" in argv, argv
assert "--conversation" in argv, argv
conv = argv[argv.index("--conversation") + 1]
assert conv == "agy-cold-sid-1", conv
_ = sys.stdin.read()
print(json.dumps({{"event": "init", "init": {{"conversation_id": conv}}}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"conversation_id": conv, "status": "OK", "response": "cold-resume-pipe-ok"}}}}), flush=True)
"#,
                argv_log = argv_log.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-cold-resume", "agy-cold-sid-1", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");
        let st = lock_unpoisoned(&api.state);
        let terminal = st.checkpoints.last().unwrap();
        assert_eq!(terminal["final_text"], "cold-resume-pipe-ok");
        assert_eq!(terminal["harness_binding"]["session_id"], "agy-cold-sid-1");
        let argv: Vec<String> =
            serde_json::from_str(&fs::read_to_string(&argv_log).unwrap()).unwrap();
        assert!(argv.windows(2).any(|w| w == ["--input-format", "text"]));
        assert!(argv.windows(2).any(|w| w == ["--conversation", "agy-cold-sid-1"]));
        adapter.shutdown();
    }

    #[test]
    fn ensure_agy_worker_settings_merges_trusted_workspaces_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_dir = tmp.path().join("chobits-bridge");
        let ws1 = tmp.path().join("ws1");
        let ws2 = tmp.path().join("ws2");
        fs::create_dir_all(&ws1).unwrap();
        fs::create_dir_all(&ws2).unwrap();

        let p1 = ensure_agy_worker_settings(&plugin_dir, Some(&ws1)).unwrap();
        assert_eq!(p1, plugin_dir.join(AGY_WORKER_SETTINGS_FILENAME));
        let v1: Value = serde_json::from_str(&fs::read_to_string(&p1).unwrap()).unwrap();
        assert_eq!(v1["agentViewOnStart"], false);
        assert_eq!(v1["colorScheme"], "terminal");
        assert_eq!(v1["editorMode"], "default");
        assert_eq!(v1["hideActiveItems"], true);
        assert_eq!(v1["notifications"], false);
        assert_eq!(v1["sharedServer"], "off");
        assert_eq!(v1["showFeedbackSurvey"], false);
        assert_eq!(v1["showThinking"], false);
        assert_eq!(v1["showTips"], false);
        assert_eq!(v1["usageIndicators"], json!([]));

        let c1 = realpath_best_effort(&ws1).to_string_lossy().into_owned();
        let c2 = realpath_best_effort(&ws2).to_string_lossy().into_owned();
        assert_eq!(v1["trustedWorkspaces"], json!([c1]));

        let p2 = ensure_agy_worker_settings(&plugin_dir, Some(&ws2)).unwrap();
        assert_eq!(p2, p1);
        let v2: Value = serde_json::from_str(&fs::read_to_string(&p2).unwrap()).unwrap();
        let tw2: HashSet<String> = v2["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(tw2, HashSet::from([c1.clone(), c2.clone()]));

        // Idempotent when re-called with ws1 (no duplicates).
        ensure_agy_worker_settings(&plugin_dir, Some(&ws1)).unwrap();
        let v3: Value = serde_json::from_str(&fs::read_to_string(&p1).unwrap()).unwrap();
        let arr3 = v3["trustedWorkspaces"].as_array().unwrap();
        assert_eq!(arr3.len(), 2);
    }

    #[test]
    fn pty_warm_reuse_dismisses_feedback_survey_banner_before_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let argv_log = root.join("pty-argv.json");
        let env_log = root.join("pty-env.json");
        let transcript = root.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-feedback-banner"),
            &format!(
                r#"{PY_HOOK_HELPER}
with open({argv_log:?}, "w", encoding="utf-8") as af:
    af.write(json.dumps(sys.argv[1:]))
with open({env_log:?}, "w", encoding="utf-8") as ef:
    ef.write(json.dumps(dict(os.environ)))
set_noncanon()
print("> \r\n? for shortcuts", flush=True)
buf = bytearray()
tp = {tp:?}

# Turn 1
p1 = read_prompt(buf)
assert p1 is not None
common = {{"conversationId": "sid-fb-1", "transcriptPath": tp}}
with open(tp, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": p1}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "fb-turn-1"}}) + "\n")
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})

# Render inline feedback survey banner before Turn 2 starts.
sys.stdout.write("\x1b[2J\x1b[H")
print("> \r\n? for shortcuts\r\n↑/↓ navigate · 1-3 select · enter confirm · esc dismiss", flush=True)

# Must receive standalone Esc BEFORE any bracketed paste (\x1b[200~).
fd = sys.stdin.fileno()
while True:
    if b"\x1b" in buf:
        idx = buf.index(b"\x1b")
        if buf[idx:idx+6] == b"\x1b[200~":
            raise AssertionError(f"received bracketed paste while feedback banner open: {{bytes(buf)!r}}")
        del buf[:idx + 1]
        break
    chunk = os.read(fd, 64)
    assert chunk, "EOF waiting for Escape"
    buf.extend(chunk)

sys.stdout.write("\x1b[2J\x1b[H")
print("> \r\n? for shortcuts", flush=True)
p2 = read_prompt(buf)
assert p2 is not None
with open(tp, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"type": "USER_INPUT", "content": p2}}) + "\n")
    fh.write(json.dumps({{"type": "PLANNER_RESPONSE", "content": "fb-turn-2"}}) + "\n")
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                argv_log = argv_log.to_string_lossy(),
                env_log = env_log.to_string_lossy(),
                tp = transcript.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let r1 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-fb-1", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r1.state, "completed");

        let argv: Vec<String> =
            serde_json::from_str(&fs::read_to_string(&argv_log).unwrap()).unwrap();
        let settings_idx = argv
            .iter()
            .position(|a| a == "--settings")
            .expect("expected --settings in PTY argv");
        let settings_arg = &argv[settings_idx + 1];
        assert!(
            settings_arg.ends_with("chobits-bridge/worker-settings.json"),
            "unexpected --settings path: {settings_arg}"
        );
        let settings_val: Value =
            serde_json::from_str(&fs::read_to_string(settings_arg).unwrap()).unwrap();
        assert_eq!(settings_val["showFeedbackSurvey"], false);
        assert_eq!(settings_val["showTips"], false);
        assert_eq!(settings_val["sharedServer"], "off");
        assert_eq!(settings_val["editorMode"], "default");
        assert_eq!(settings_val["agentViewOnStart"], false);
        let expected_ws = realpath_best_effort(
            &root
                .join("workspaces")
                .join("7c9e6679-7425-40de-944b-e07fc1f90ae7"),
        )
        .to_string_lossy()
        .into_owned();
        assert!(
            settings_val["trustedWorkspaces"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some(expected_ws.as_str())),
            "expected {expected_ws} in trustedWorkspaces: {settings_val}"
        );

        let child_env: HashMap<String, String> =
            serde_json::from_str(&fs::read_to_string(&env_log).unwrap()).unwrap();
        assert_eq!(child_env.get("AGY_CLI_HIDE_LOGO").map(String::as_str), Some("1"));
        assert_eq!(
            child_env.get("AGY_CLI_DISABLE_AUTO_UPDATE").map(String::as_str),
            Some("1")
        );
        assert_eq!(child_env.get("AGY_CLI_OSC94").map(String::as_str), Some("off"));
        assert_eq!(child_env.get("AGY_CLI_OSC7501").map(String::as_str), Some("off"));
        assert_eq!(child_env.get("AGY_CLI_GRAPHICS").map(String::as_str), Some("off"));
        assert_eq!(
            child_env
                .get("AGY_CLI_DISABLE_ESCAPE_SEQUENCE_OPTIMIZATIONS")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            child_env
                .get("AGY_CLI_DISABLE_INLINE_MERMAID")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            child_env.get("AGY_CLI_DISABLE_LATEX").map(String::as_str),
            Some("1")
        );

        api.clear();
        let r2 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-fb-2", "sid-fb-1", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(r2.state, "completed");
        let st = lock_unpoisoned(&api.state);
        assert_eq!(st.checkpoints.last().unwrap()["final_text"], "fb-turn-2");
        adapter.shutdown();
    }

    #[test]
    fn pty_transcript_lazy_full_lookup_enriches_bytes_and_reports_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        let logs = root.join("logs");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&logs).unwrap();
        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let compact_path = logs.join("transcript.jsonl");
        let full_path = logs.join("transcript_full.jsonl");
        let fake = write_fake_agy(
            &root.join("fake-agy-lazy-full"),
            &format!(
                r#"{PY_HOOK_HELPER}
set_noncanon()
print("> \n? for shortcuts", flush=True)
buf = bytearray()
prompt = read_prompt(buf)
compact_p = {cp:?}
full_p = {fp:?}
big_out = "O" * 20000
big_reply = "R" * 5200
compact_records = [
    {{"step_index": 0, "type": "USER_INPUT", "content": prompt}},
    {{"step_index": 1, "type": "PLANNER_RESPONSE", "input_tokens": 1200, "cache_read_tokens": 0, "output_tokens": 250, "tool_calls": [{{"name": "run_command", "args": {{"CommandLine": "cargo test"}}}}]}},
    {{"step_index": 2, "type": "GENERIC", "content": big_out[:4096], "truncated_fields": ["content"]}},
    {{"step_index": 3, "type": "PLANNER_RESPONSE", "input_tokens": 400, "cache_read_tokens": 1200, "output_tokens": 300, "content": big_reply[:4096], "truncated_fields": ["content"]}},
]
full_records = [
    {{"step_index": 0, "type": "USER_INPUT", "content": prompt}},
    {{"step_index": 1, "type": "PLANNER_RESPONSE", "input_tokens": 1200, "cache_read_tokens": 0, "output_tokens": 250, "tool_calls": [{{"name": "run_command", "args": {{"CommandLine": "cargo test"}}}}]}},
    {{"step_index": 2, "type": "GENERIC", "content": big_out}},
    {{"step_index": 3, "type": "PLANNER_RESPONSE", "input_tokens": 400, "cache_read_tokens": 1200, "output_tokens": 300, "content": big_reply}},
]
with open(compact_p, "w", encoding="utf-8") as fh:
    for r in compact_records:
        fh.write(json.dumps(r) + "\n")
with open(full_p, "w", encoding="utf-8") as fh:
    for r in full_records:
        fh.write(json.dumps(r) + "\n")
common = {{"conversationId": "sid-lazy-1", "transcriptPath": compact_p}}
post_hook("SessionStart", common)
post_hook("PreInvocation", {{**common, "invocationNum": 0}})
post_hook("PostInvocation", {{**common, "invocationNum": 0}})
post_hook("Stop", {{**common, "terminationReason": "NO_TOOL_CALL", "fullyIdle": True, "error": ""}})
"#,
                cp = compact_path.to_string_lossy(),
                fp = full_path.to_string_lossy(),
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-lazy-1", "", json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");

        let st = lock_unpoisoned(&api.state);
        assert_eq!(
            st.checkpoints.last().unwrap()["final_text"]
                .as_str()
                .unwrap()
                .len(),
            5200
        );

        let all_frames: Vec<String> = st
            .checkpoints
            .iter()
            .filter_map(|cp| cp.get("raw_frames").and_then(Value::as_array))
            .flatten()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect();
        let generic_frame = all_frames
            .iter()
            .find_map(|raw| {
                let v: Value = serde_json::from_str(raw).ok()?;
                (v.get("type").and_then(Value::as_str) == Some("GENERIC")).then_some((raw.len(), v))
            })
            .expect("expected compact GENERIC frame");
        assert!(generic_frame.0 < 8 * 1024, "GENERIC frame should stay compact: {} bytes", generic_frame.0);
        assert!(
            generic_frame.1.get("untruncated_content_bytes").is_none(),
            "raw_frames must not be polluted with synthetic byte-count keys"
        );

        let reported_usage = st
            .checkpoints
            .iter()
            .rev()
            .find_map(|cp| cp.get("usage").filter(|u| !u.is_null()))
            .expect("expected PTY usage in checkpoints");
        assert_eq!(reported_usage["inputTokens"], 1600);
        assert_eq!(reported_usage["cachedInputTokens"], 1200);
        assert_eq!(reported_usage["outputTokens"], 550);
        assert_eq!(reported_usage["contextUsedTokens"], 1600);
        let tools = reported_usage["toolUsage"]
            .as_array()
            .expect("expected structured toolUsage in checkpoints");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "run_command");
        assert_eq!(tools[0]["calls"], 1);
        assert_eq!(tools[0]["resultBytes"], 20_000);
        assert!(tools[0]["callBytes"].as_u64().unwrap() > 0);
        drop(st);

        // Idle pooled PTY must not keep transcript FDs open between turns.
        if let Some(idle_warm) = adapter.warm_pool.take_existing_for_slot(
            &chobits_core::parse_address("agy@home~1").unwrap(),
            "sid-lazy-1",
            "full-access",
            root,
            None,
            None,
            None,
        ) {
            assert!(
                !lock_unpoisoned(&idle_warm.transcript).has_open_files(),
                "idle pooled warm PTY should close cached transcript FDs"
            );
            idle_warm.close();
        }

        adapter.shutdown();
    }

    #[test]
    fn cold_resume_pipe_fallback_reads_new_transcript_usage_and_skips_history() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        let sid = "sid-cold-resume-1";
        let logs = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("brain")
            .join(sid)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs).unwrap();
        let compact_path = logs.join("transcript.jsonl");
        let full_path = logs.join("transcript_full.jsonl");

        // Pre-existing turn 1 history that cold resume MUST snap past.
        let old_compact = [
            json!({"step_index": 0, "type": "USER_INPUT", "content": "old prompt"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "input_tokens": 9999, "output_tokens": 888, "tool_calls": [{"name": "old_tool", "args": {"x": 1}}]}),
            json!({"step_index": 2, "type": "GENERIC", "content": "old output"}),
        ];
        fs::write(
            &compact_path,
            old_compact
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        fs::write(
            &full_path,
            old_compact
                .iter()
                .map(|v| serde_json::to_string(v).unwrap())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let cfg = make_pty_cfg(root, None);
        let api = MockWorkerApi::new();
        let fake = write_fake_agy(
            &root.join("fake-agy-cold-resume"),
            &format!(
                r#"import json, sys
_ = sys.stdin.read()
compact_p = {cp:?}
full_p = {fp:?}
big_out = "D" * 18000
new_compact = [
    {{"step_index": 3, "type": "USER_INPUT", "content": "turn 2"}},
    {{"step_index": 4, "type": "PLANNER_RESPONSE", "input_tokens": 500, "cache_read_tokens": 300, "output_tokens": 120, "tool_calls": [{{"name": "read_file", "args": {{"Path": "Cargo.toml"}}}}]}},
    {{"step_index": 5, "type": "GENERIC", "content": big_out[:4096], "truncated_fields": ["content"]}},
    {{"step_index": 6, "type": "PLANNER_RESPONSE", "input_tokens": 200, "cache_read_tokens": 800, "output_tokens": 80, "content": "All set."}},
]
new_full = [
    {{"step_index": 3, "type": "USER_INPUT", "content": "turn 2"}},
    {{"step_index": 4, "type": "PLANNER_RESPONSE", "input_tokens": 500, "cache_read_tokens": 300, "output_tokens": 120, "tool_calls": [{{"name": "read_file", "args": {{"Path": "Cargo.toml"}}}}]}},
    {{"step_index": 5, "type": "GENERIC", "content": big_out}},
    {{"step_index": 6, "type": "PLANNER_RESPONSE", "input_tokens": 200, "cache_read_tokens": 800, "output_tokens": 80, "content": "All set."}},
]
with open(compact_p, "a", encoding="utf-8") as fh:
    for r in new_compact:
        fh.write(json.dumps(r) + "\n")
with open(full_p, "a", encoding="utf-8") as fh:
    for r in new_full:
        fh.write(json.dumps(r) + "\n")
print(json.dumps({{"event": "init", "session_id": {sid:?}}}), flush=True)
print(json.dumps({{"event": "step_update", "step_update": {{"step_index": 5, "step_type": "tool", "state": "completed", "tool_name": "read_file", "tool_info": {{"parameters": {{"Path": "Cargo.toml"}}}}}}}}), flush=True)
print(json.dumps({{"event": "result", "result": {{"status": "SUCCESS", "response": "All set."}}}}), flush=True)
"#,
                cp = compact_path.to_string_lossy(),
                fp = full_path.to_string_lossy(),
                sid = sid,
            ),
        );
        let adapter = Arc::new(AgyWorkerAdapter::new(cfg.clone(), fake.to_string_lossy()));
        adapter.set_env_override_for_test(Some(pty_test_env(&home)));

        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-cold-resume-1", sid, json!({})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");

        let st = lock_unpoisoned(&api.state);
        let reported_usage = st
            .checkpoints
            .iter()
            .rev()
            .find_map(|cp| cp.get("usage").filter(|u| !u.is_null()))
            .expect("expected usage from cold-resume pipe transcript drain");
        assert_eq!(reported_usage["inputTokens"], 700);
        assert_eq!(reported_usage["cachedInputTokens"], 1100);
        assert_eq!(reported_usage["outputTokens"], 200);
        assert_eq!(reported_usage["contextUsedTokens"], 1000);
        let tools = reported_usage["toolUsage"]
            .as_array()
            .expect("expected toolUsage from transcript_full.jsonl");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "read_file");
        assert_eq!(tools[0]["calls"], 1);
        assert_eq!(tools[0]["resultBytes"], 18_000);
        adapter.shutdown();
    }
    #[test]
    fn acp_transport_helpers_and_stale_plugin_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_default = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        if std::env::var("CHOBITS_AGY_TRANSPORT")
            .unwrap_or_default()
            .is_empty()
        {
            assert_eq!(resolve_agy_transport(&cfg_default), "acp");
            let cfg_pipe = make_pipe_cfg(tmp.path(), None);
            assert_eq!(resolve_agy_transport(&cfg_pipe), "pipe");
        }

        assert_eq!(acp_mode_for_permission("full-access", false), "auto");
        assert_eq!(
            acp_mode_for_permission("workspace-write", false),
            "accept-edits"
        );
        assert_eq!(acp_mode_for_permission("read-only", false), "plan");
        assert_eq!(acp_mode_for_permission("full-access", true), "default");
        assert_eq!(acp_mode_for_permission("workspace-write", true), "default");
        assert_eq!(acp_mode_for_permission("read-only", true), "plan");

        let opts = vec![
            json!({"optionId": "allow", "name": "Allow", "kind": "allow_once"}),
            json!({"optionId": "deny", "name": "Deny", "kind": "reject_once"}),
        ];
        assert_eq!(
            choose_acp_permission_option(&opts, true).as_deref(),
            Some("allow")
        );
        assert_eq!(
            choose_acp_permission_option(&opts, false).as_deref(),
            Some("deny")
        );

        assert_eq!(
            is_acp_quota_banner(
                "\n⚠ Individual quota reached. Please upgrade your subscription. Resets in 1h54m25s.\n"
            )
            .as_deref(),
            Some("Individual quota reached. Please upgrade your subscription. Resets in 1h54m25s.")
        );
        assert!(is_acp_quota_banner("Here is how to fix quota reached errors.").is_none());

        // Stale chobits-bridge plugin is removed while unrelated plugins remain intact.
        let home = tmp.path().join("home");
        let stale = home.join(".gemini/config/plugins/chobits-bridge");
        let other = home.join(".gemini/config/plugins/user-plugin");
        fs::create_dir_all(&stale).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(stale.join("hooks.json"), "{}").unwrap();
        fs::write(other.join("plugin.json"), "{}").unwrap();
        remove_stale_agy_bridge_plugin(&home);
        assert!(!stale.exists(), "stale chobits-bridge dir must be removed");
        assert!(other.exists(), "unrelated plugins must be preserved");
    }

    fn acp_test_env(home: &Path) -> HashMap<String, String> {
        let mut env = HashMap::new();
        env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
        env
    }

    #[test]
    fn acp_session_new_tool_thought_usage_and_warm_pool_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();
        let log_path = root.join("acp-events.jsonl");

        let fake_agy = write_fake_agy(
            &root.join("fake-agy-acp"),
            &format!(
                r#"
import json, os, sys

log_path = {log_path:?}
def record(entry):
    with open(log_path, "a") as fh:
        fh.write(json.dumps(entry) + "\n")

def send(obj):
    print(json.dumps(obj), flush=True)

record({{"spawn_pid": os.getpid(), "args": sys.argv[1:]}})
turn = 0
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    record({{"pid": os.getpid(), "method": method, "params": params}})

    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "acp-sid-1"}}}})
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        turn += 1
        sid = params["sessionId"]
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "agent_thought_chunk", "messageId": f"t-{{turn}}", "content": {{"type": "text", "text": "Analyzing "}}}}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "agent_thought_chunk", "messageId": f"t-{{turn}}", "content": {{"type": "text", "text": "workspace"}}}}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "tool_call", "toolCallId": f"call-{{turn}}", "name": "run_command", "args": {{"CommandLine": "ls -la"}}, "status": "in_progress"}}
        }}}})
        # Duplicate pending/in_progress transitions must not emit duplicate running events.
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "tool_call_update", "toolCallId": f"call-{{turn}}", "name": "run_command", "status": "pending"}}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "tool_call_update", "toolCallId": f"call-{{turn}}", "name": "run_command", "status": "completed"}}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{
                "sessionUpdate": "usage_update",
                "used": 12000,
                "size": 1048576,
                "_meta": {{"antigravity": {{"turnUsage": {{
                    "inputTokens": 1000, "outputTokens": 50,
                    "cachedReadTokens": 400, "cachedWriteTokens": 0,
                    "thoughtTokens": 25, "totalTokens": 1450
                }}}}}}
            }}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "agent_message_chunk", "messageId": "step-1", "content": {{"type": "text", "text": f"part1-{{turn}}"}}}}
        }}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": sid,
            "update": {{"sessionUpdate": "agent_message_chunk", "messageId": "step-2", "content": {{"type": "text", "text": f"part2-{{turn}}"}}}}
        }}}})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{
            "stopReason": "end_turn",
            "usage": {{"inputTokens": 1200, "outputTokens": 80, "cachedReadTokens": 500, "cachedWriteTokens": 0, "thoughtTokens": 30}}
        }}}})
"#,
                log_path = log_path.to_string_lossy()
            ),
        );

        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_agy.to_string_lossy(),
        ));
        adapter.set_env_override_for_test(Some(acp_test_env(root)));

        let turn1 = default_turn(
            "a-acp-1",
            "",
            json!({
                "permission": "full-access",
                "model": "gemini-4-neon",
                "reasoning_effort": "low"
            }),
        );
        let res1 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn1,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res1.state, "completed");
        assert_eq!(adapter.acp_pool.len(), 1);

        let cps1 = lock_unpoisoned(&api.state).checkpoints.clone();
        let last1 = cps1.last().unwrap();
        assert_eq!(last1["final_text"], "part1-1\n\npart2-1");
        assert_eq!(last1["harness_binding"]["session_id"], "acp-sid-1");
        let usage = cps1
            .iter()
            .rev()
            .find_map(|cp| cp.get("usage").filter(|u| u.is_object()))
            .expect("expected usage payload in checkpoints");
        assert_eq!(usage["inputTokens"], 1200);
        assert_eq!(usage["cachedInputTokens"], 500);
        assert_eq!(usage["outputTokens"], 80);
        assert_eq!(usage["reasoningTokens"], 30);
        assert_eq!(usage["contextUsedTokens"], 12000);
        assert_eq!(usage["contextLimitTokens"], 1048576);

        let status_events: Vec<&Value> = cps1
            .iter()
            .filter_map(|cp| cp.get("status_events").and_then(Value::as_array))
            .flatten()
            .collect();
        let running_thought_count = status_events
            .iter()
            .filter(|e| {
                e["id"] == "agy-thought-t-1"
                    && e["kind"] == "thought"
                    && e["status"] == "running"
                    && e["label"] == "thinking"
                    && e["detail"] == "Analyzing"
            })
            .count();
        assert_eq!(
            running_thought_count, 1,
            "first non-empty thought chunk should emit exactly one running thinking status event"
        );
        assert!(status_events.iter().any(|e| {
            e["id"] == "agy-thought-t-1"
                && e["kind"] == "thought"
                && e["status"] == "done"
                && e["detail"] == "Analyzing workspace"
                && e["durationMs"].is_u64()
        }));
        let running_tool_count = status_events
            .iter()
            .filter(|e| {
                e["kind"] == "tool" && e["status"] == "running" && e["label"] == "run_command"
            })
            .count();
        assert_eq!(running_tool_count, 1);
        assert!(status_events.iter().any(|e| {
            e["kind"] == "tool"
                && e["status"] == "done"
                && e["label"] == "run_command"
                && e["detail"] == "ls -la"
                && e["durationMs"].is_u64()
        }));

        // Turn 2 on the same bound session reuses the warm ACP child without re-initializing.
        api.clear();
        let turn2 = default_turn(
            "a-acp-2",
            "acp-sid-1",
            json!({
                "permission": "full-access",
                "model": "gemini-4-neon",
                "reasoning_effort": "low"
            }),
        );
        let res2 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn2,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res2.state, "completed");
        let last2 = lock_unpoisoned(&api.state)
            .checkpoints
            .last()
            .unwrap()
            .clone();
        assert_eq!(last2["final_text"], "part1-2\n\npart2-2");
        assert_eq!(adapter.acp_pool.len(), 1);

        let entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let spawns: Vec<&Value> = entries
            .iter()
            .filter(|e| e.get("spawn_pid").is_some())
            .collect();
        assert_eq!(
            spawns.len(),
            1,
            "warm ACP process must be reused: {entries:?}"
        );
        let args: Vec<&str> = spawns[0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(args, vec!["acp", "--dangerously-skip-permissions"]);
        assert_eq!(
            entries
                .iter()
                .filter(|e| e["method"] == "initialize")
                .count(),
            1
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| e["method"] == "session/set_mode")
                .count(),
            1
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| e["method"] == "session/set_model")
                .count(),
            1
        );
        assert_eq!(
            entries
                .iter()
                .filter(|e| e["method"] == "session/set_config_option")
                .count(),
            1
        );
        adapter.shutdown();
    }

    #[test]
    fn acp_background_task_and_mid_turn_steer_stay_open_and_ack() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();
        {
            let mut st = lock_unpoisoned(&api.state);
            st.steer_on_seq = Some((
                1,
                TurnSteerDirective {
                    id: "st-7".to_owned(),
                    steer_seq: 7,
                    post_seq: 1,
                    instruction: "what is 6*7?".to_owned(),
                    requested_by: "user@site".to_owned(),
                    created_at: "2026-12-25T16:55:00Z".to_owned(),
                    input_snapshot: None,
                },
            ));
        }

        let fake_agy = write_fake_agy(
            &root.join("fake-agy-acp-steer"),
            r#"
import json, sys

def send(obj):
    print(json.dumps(obj), flush=True)

primary_id = None
sid = "acp-bg-1"
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": sid}})
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        if primary_id is None:
            primary_id = req_id
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "tool_call", "toolCallId": "bg-1", "name": "run_command", "args": {"CommandLine": "sleep 1"}, "status": "in_progress"}
            }})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": "m-1", "content": {"type": "text", "text": "started"}}
            }})
            # Keep turn open waiting for steer prompt before finishing background task.
        else:
            # Steer arrived while background task is still running.
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": "m-2", "content": {"type": "text", "text": "42"}}
            }})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "tool_call_update", "toolCallId": "bg-1", "name": "run_command", "status": "completed"}
            }})
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": "m-3", "content": {"type": "text", "text": "\n\nBG-OK"}}
            }})
            # Mirror empirical agy 1.6.4 behavior: both prompt results return together at the end.
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "stopReason": "end_turn",
                "usage": {"inputTokens": 400, "outputTokens": 20, "cachedReadTokens": 100, "thoughtTokens": 5}
            }})
            send({"jsonrpc": "2.0", "id": primary_id, "result": {
                "stopReason": "end_turn",
                "usage": {"inputTokens": 1000, "outputTokens": 40, "cachedReadTokens": 300, "thoughtTokens": 10}
            }})
            primary_id = None
"#,
        );

        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_agy.to_string_lossy(),
        ));
        adapter.set_env_override_for_test(Some(acp_test_env(root)));
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-steer", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "completed");
        let st = lock_unpoisoned(&api.state);
        let last = st.checkpoints.last().unwrap();
        assert_eq!(last["final_text"], "started\n\n42\n\nBG-OK");
        let usage = st
            .checkpoints
            .iter()
            .rev()
            .find_map(|cp| cp.get("usage").filter(|u| u.is_object()))
            .expect("expected usage payload in checkpoints");
        assert_eq!(usage["inputTokens"], 1400);
        assert_eq!(usage["outputTokens"], 60);
        assert_eq!(usage["cachedInputTokens"], 400);
        assert_eq!(usage["reasoningTokens"], 15);
        assert!(
            st.checkpoints
                .iter()
                .any(|cp| cp.get("acked_steer_seq").and_then(Value::as_u64) == Some(7)),
            "steer seq 7 must be acknowledged"
        );
        assert_eq!(adapter.acp_pool.len(), 1);
        adapter.shutdown();
    }

    #[test]
    fn acp_cold_resume_load_fallback_suppresses_replay_and_session_lost_emits_zero_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();

        let fake_agy = write_fake_agy(
            &root.join("fake-agy-acp-resume"),
            r#"
import json, sys

def send(obj):
    print(json.dumps(obj), flush=True)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1}})
    elif method == "session/resume":
        sid = params["sessionId"]
        send({"jsonrpc": "2.0", "id": req_id, "error": {
            "code": -32603,
            "message": f"Failed to read session {sid}; retry, or load it with session/load"
        }})
    elif method == "session/load":
        sid = params["sessionId"]
        if sid == "sid-missing":
            send({"jsonrpc": "2.0", "id": req_id, "error": {
                "code": -32002,
                "message": f"Session not found: {sid}"
            }})
        else:
            # Replay historical chunks during session/load; must NOT leak into new turn!
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": "old", "content": {"type": "text", "text": "OLD-HISTORY"}}
            }})
            send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        sid = params["sessionId"]
        text = params["prompt"][0]["text"]
        if "WARM_LOST" in text:
            send({"jsonrpc": "2.0", "id": req_id, "error": {
                "code": -32002,
                "message": f"Session not found: {sid}"
            }})
        else:
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "messageId": "new", "content": {"type": "text", "text": "FRESH-REPLY"}}
            }})
            send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
        );

        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_agy.to_string_lossy(),
        ));
        adapter.set_env_override_for_test(Some(acp_test_env(root)));

        // 1) Cold resume falls back from session/resume (-32603) to session/load without leaking replay.
        let res_load = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-load", "sid-exists", json!({"permission": "full-access"})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_load.state, "completed");
        let cps_load = lock_unpoisoned(&api.state).checkpoints.clone();
        assert_eq!(cps_load.last().unwrap()["final_text"], "FRESH-REPLY");
        let all_json = serde_json::to_string(&cps_load).unwrap();
        assert!(
            !all_json.contains("OLD-HISTORY"),
            "load replay must not leak"
        );

        // 2) Warm process returning -32002 on session/prompt commits session_lost with zero frames.
        api.clear();
        let mut turn_warm_lost = default_turn(
            "a-warm-lost",
            "sid-exists",
            json!({"permission": "full-access"}),
        );
        turn_warm_lost.input_snapshot.payload.text = "WARM_LOST".to_owned();
        let res_warm_lost = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn_warm_lost,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_warm_lost.state, "session_lost");
        let cps_wl = lock_unpoisoned(&api.state).checkpoints.clone();
        assert!(cps_wl.iter().all(|cp| {
            cp.get("raw_frames")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        }));

        // 3) Cold resume missing session (-32002 on session/load) commits session_lost with zero frames.
        api.clear();
        let res_missing = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn(
                "a-missing",
                "sid-missing",
                json!({"permission": "full-access"}),
            ),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_missing.state, "session_lost");
        let cps_m = lock_unpoisoned(&api.state).checkpoints.clone();
        assert!(cps_m.iter().all(|cp| {
            cp.get("raw_frames")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        }));
        adapter.shutdown();
    }

    #[test]
    fn acp_permission_requests_respect_tier_and_require_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();
        let log_path = root.join("perm-seen.jsonl");

        let fake_agy = write_fake_agy(
            &root.join("fake-agy-acp-perm"),
            &format!(
                r#"
import json, sys

log_path = {log_path:?}
def record(entry):
    with open(log_path, "a") as fh:
        fh.write(json.dumps(entry) + "\n")

def send(obj):
    print(json.dumps(obj), flush=True)

record({{"args": sys.argv[1:]}})
pending_prompt_id = None
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {{}}
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "acp-perm-1"}}}})
    elif method == "session/set_mode":
        record({{"mode": params.get("modeId")}})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method in ("session/set_model", "session/set_config_option"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        pending_prompt_id = req_id
        send({{
            "jsonrpc": "2.0",
            "id": "perm-1",
            "method": "session/request_permission",
            "params": {{
                "sessionId": params["sessionId"],
                "toolCall": {{"name": "run_command", "title": "touch x"}},
                "options": [
                    {{"optionId": "allow", "name": "Allow", "kind": "allow_once"}},
                    {{"optionId": "deny", "name": "Deny", "kind": "reject_once"}}
                ]
            }}
        }})
    elif msg.get("id") == "perm-1":
        outcome = (msg.get("result") or {{}}).get("outcome") or {{}}
        record({{"decision": outcome.get("optionId")}})
        if outcome.get("optionId") == "allow":
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
                "sessionId": "acp-perm-1",
                "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": "allowed"}}}}
            }}}})
        send({{"jsonrpc": "2.0", "id": pending_prompt_id, "result": {{"stopReason": "end_turn"}}}})
"#,
                log_path = log_path.to_string_lossy()
            ),
        );

        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_agy.to_string_lossy(),
        ));
        adapter.set_env_override_for_test(Some(acp_test_env(root)));

        // 1) Read-only -> plan mode, no --dangerously-skip-permissions, denies permission (empty reply ok).
        let res_ro = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-ro", "", json!({"permission": "read-only"})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_ro.state, "completed");

        // 3) Full-access default -> auto mode, --dangerously-skip-permissions, allows permission.
        api.clear();
        let res_fa = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-fa", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_fa.state, "completed");
        assert_eq!(
            lock_unpoisoned(&api.state).checkpoints.last().unwrap()["final_text"],
            "allowed"
        );

        let entries: Vec<Value> = fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let modes: Vec<&str> = entries
            .iter()
            .filter_map(|e| e.get("mode").and_then(Value::as_str))
            .collect();
        assert_eq!(modes, vec!["plan", "auto"]);
        let decisions: Vec<&str> = entries
            .iter()
            .filter_map(|e| e.get("decision").and_then(Value::as_str))
            .collect();
        assert_eq!(decisions, vec!["deny", "allow"]);
        adapter.shutdown();
    }

    #[test]
    fn acp_cancel_sends_notification_and_terminates_unresponsive_child() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);
        let api = MockWorkerApi::new();
        let cancel_log = root.join("cancel-seen.txt");

        let fake_clean = write_fake_agy(
            &root.join("fake-agy-acp-cancel-clean"),
            &format!(
                r#"
import json, sys

def send(obj):
    print(json.dumps(obj), flush=True)

active_prompt = None
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "acp-c-1"}}}})
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        active_prompt = req_id
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": "acp-c-1",
            "update": {{"sessionUpdate": "tool_call", "toolCallId": "tc-1", "name": "run_command", "status": "in_progress"}}
        }}}})
    elif method == "session/cancel":
        with open({cancel_log:?}, "w") as fh:
            fh.write("cancelled")
        if active_prompt is not None:
            send({{"jsonrpc": "2.0", "id": active_prompt, "result": {{"stopReason": "cancelled"}}}})
"#,
                cancel_log = cancel_log.to_string_lossy()
            ),
        );

        let adapter = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_clean.to_string_lossy(),
        ));
        adapter.set_env_override_for_test(Some(acp_test_env(root)));
        {
            let mut st = lock_unpoisoned(&api.state);
            st.cancel_on_seq = Some(2);
            st.cancel_reason = "User requested stop".to_owned();
        }
        let res = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            default_turn("a-cancel-1", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.state, "cancelled");
        assert_eq!(fs::read_to_string(&cancel_log).unwrap(), "cancelled");
        assert_eq!(adapter.acp_pool.len(), 0);

        // Unresponsive child ignoring session/cancel is killed after cancel grace.
        let pid_file = root.join("stuck-pid.txt");
        let fake_stuck = write_fake_agy(
            &root.join("fake-agy-acp-cancel-stuck"),
            &format!(
                r#"
import json, os, sys, time

with open({pid_file:?}, "w") as fh:
    fh.write(str(os.getpid()))

def send(obj):
    print(json.dumps(obj), flush=True)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "acp-c-2"}}}})
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{}}}})
    elif method == "session/prompt":
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{
            "sessionId": "acp-c-2",
            "update": {{"sessionUpdate": "tool_call", "toolCallId": "tc-2", "name": "run_command", "status": "in_progress"}}
        }}}})
        time.sleep(60)
"#,
                pid_file = pid_file.to_string_lossy()
            ),
        );
        let api2 = MockWorkerApi::new();
        {
            let mut st = lock_unpoisoned(&api2.state);
            st.cancel_on_seq = Some(2);
            st.cancel_reason = "Force stop".to_owned();
        }
        let adapter2 = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_stuck.to_string_lossy(),
        ));
        adapter2.set_env_override_for_test(Some(acp_test_env(root)));
        adapter2.set_acp_cancel_grace_for_test(Some(Duration::from_millis(150)));
        let res2 = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api2),
            default_turn("a-cancel-2", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter2),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res2.state, "cancelled");
        let stuck_pid: i64 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_pids_dead(&[stuck_pid], Duration::from_secs(5));
        assert_eq!(adapter2.acp_pool.len(), 0);
    }

    #[test]
    fn acp_auth_required_and_quota_banner_fail_and_large_line_parses() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cfg = make_cfg(root, None);

        // 1) Auth required (-32000 on session/new) fails fast with SSH hint.
        let fake_auth = write_fake_agy(
            &root.join("fake-agy-acp-auth"),
            r#"
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": 1}}), flush=True)
    elif msg.get("method") == "session/new":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": "Authentication required"}}), flush=True)
"#,
        );
        let api_auth = MockWorkerApi::new();
        let adapter_auth = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_auth.to_string_lossy(),
        ));
        let mut ssh_env = HashMap::new();
        ssh_env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        ssh_env.insert("HOME".to_owned(), root.to_string_lossy().into_owned());
        ssh_env.insert(
            "SSH_CONNECTION".to_owned(),
            "10.0.0.1 12345 10.0.0.2 22".to_owned(),
        );
        adapter_auth.set_env_override_for_test(Some(ssh_env));
        let res_auth = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_auth),
            default_turn("a-auth", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter_auth),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_auth.state, "failed");
        let summary_auth = lock_unpoisoned(&api_auth.state).checkpoints.last().unwrap()["summary"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(summary_auth.contains("Authentication required"));
        assert!(summary_auth.contains("SSH session detected"));

        // 2) Quota banner without tool/usage fails turn with stripped message.
        let fake_quota = write_fake_agy(
            &root.join("fake-agy-acp-quota"),
            r#"
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": 1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"sessionId": "acp-q-1"}}), flush=True)
    elif m in ("session/set_mode", "session/set_model", "session/set_config_option"):
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "acp-q-1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "\n⚠ Individual quota reached. Resets in 1h54m25s.\n"}}
        }}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn"}}), flush=True)
"#,
        );
        let api_q = MockWorkerApi::new();
        let adapter_q = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_quota.to_string_lossy(),
        ));
        adapter_q.set_env_override_for_test(Some(acp_test_env(root)));
        let res_q = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_q),
            default_turn("a-quota", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter_q),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_q.state, "failed");
        assert_eq!(
            lock_unpoisoned(&api_q.state).checkpoints.last().unwrap()["summary"],
            "Individual quota reached. Resets in 1h54m25s."
        );
        assert_eq!(adapter_q.acp_pool.len(), 0);

        // 3) Large >300 KiB ACP JSON-RPC line parses completely while raw_frames stay capped <= 256 KiB.
        let fake_big = write_fake_agy(
            &root.join("fake-agy-acp-big"),
            r#"
import json, sys
for raw in sys.stdin:
    msg = json.loads(raw)
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": 1}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"sessionId": "acp-big-1"}}), flush=True)
    elif m in ("session/set_mode", "session/set_model", "session/set_config_option"):
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "acp-big-1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "B" * 330000}}
        }}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn"}}), flush=True)
"#,
        );
        let api_big = MockWorkerApi::new();
        let adapter_big = Arc::new(AgyWorkerAdapter::new(
            cfg.clone(),
            fake_big.to_string_lossy(),
        ));
        adapter_big.set_env_override_for_test(Some(acp_test_env(root)));
        let res_big = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_big),
            default_turn("a-big-acp", "", json!({"permission": "full-access"})),
            Arc::clone(&adapter_big),
            None,
            None,
            Duration::from_millis(10),
            CheckpointerOptions::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res_big.state, "completed");
        let st_big = lock_unpoisoned(&api_big.state);
        assert_eq!(
            st_big.checkpoints.last().unwrap()["final_text"]
                .as_str()
                .unwrap()
                .len(),
            330_000
        );
        for cp in &st_big.checkpoints {
            if let Some(frames) = cp.get("raw_frames").and_then(Value::as_array) {
                for f in frames {
                    assert!(
                        f.as_str().unwrap_or("").len() <= MAX_FRAME_LINE_BYTES,
                        "ACP raw frame must stay capped at 256 KiB"
                    );
                }
            }
        }
        adapter_big.shutdown();
    }
}
