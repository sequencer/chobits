//! Rust Chobits worker adapter for Oh My Pi (`omp --mode rpc`).

use anyhow::{Result, anyhow};
use chobits_core::checkpoint::AbortCallback;
use chobits_core::{
    ActiveAgentTurn, ActiveTurnGuard, AgentBridgeServer, AgentSessionHandle, BtwRequest,
    ControlKind, HarnessAdapter, HarnessModelSpec, InspectedSlotAuth, MAX_FRAME_LINE_BYTES,
    SlotBalanceReport, TurnContext, TurnResult, TurnState, WarmChild, WarmPoolKey,
    WarmSessionPool, WorkerConfig, WorkerError, WorkerStatusEvent,
    build_auth_expired_balance_report, build_exhausted_balance_report,
    build_logged_out_balance_report,
    build_unavailable_balance_report, decode_utf8_lossy, ensure_slot_home_dir, expand_user,
    get_default_spawner, hash_slot_home_contents, is_auth_expired_error, is_rate_limit_error,
    is_timeout_or_unavailable_error, make_status_event,
    resolve_slot_home, scrub_child_environment,
    sha256_hex, slot_home_has_credentials, stream_process_pipes, terminate_child_process_group,
    validate_slot_id, which, wipe_dir_contents_safe,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const HANDSHAKE_TIMEOUT_SECS: f64 = 30.0;
pub const CANCEL_GRACE_SECS: f64 = 2.0;

/// Parse `omp models --json` output into normalized [`HarnessModelSpec`] items.
pub fn parse_omp_models_json(raw: &str) -> Vec<HarnessModelSpec> {
    let val: Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(_) => {
            let Some(found) = raw
                .lines()
                .rev()
                .map(str::trim)
                .filter(|l| l.starts_with('{') || l.starts_with('['))
                .find_map(|l| serde_json::from_str::<Value>(l).ok())
            else {
                return Vec::new();
            };
            found
        }
    };
    let arr = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    let Some(items) = arr else {
        return Vec::new();
    };

    let mut id_counts: HashMap<String, usize> = HashMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("chat")
            .trim();
        if !kind.is_empty() && !kind.eq_ignore_ascii_case("chat") {
            continue;
        }
        if let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *id_counts.entry(id.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("chat")
            .trim();
        if !kind.is_empty() && !kind.eq_ignore_ascii_case("chat") {
            continue;
        }
        let Some(base_id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let selector = obj
            .get("selector")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let chosen_id = if id_counts
            .get(&base_id.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
            > 1
        {
            selector.unwrap_or(base_id)
        } else {
            base_id
        };
        if !seen.insert(chosen_id.to_ascii_lowercase()) {
            continue;
        }
        let display_name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let mut reasoning_efforts = Vec::new();
        let mut seen_eff = HashSet::new();
        if let Some(th_arr) = obj.get("thinking").and_then(Value::as_array) {
            for th in th_arr {
                if let Some(norm) = th.as_str().and_then(|s| normalize_omp_effort(Some(s)))
                    && seen_eff.insert(norm.clone())
                {
                    reasoning_efforts.push(norm);
                }
            }
        }
        let is_default = obj.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
        out.push(HarnessModelSpec {
            id: chosen_id.to_owned(),
            display_name,
            is_default,
            reasoning_efforts,
            default_reasoning_effort: None,
        });
    }
    out
}

const STDERR_TAIL_MAX: usize = 32;
const PREFLIGHT_TIMEOUT_SECS: f64 = 10.0;
const RPC_POLL_INTERVAL: Duration = Duration::from_millis(200);
const PROMPT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const EXIT_EOF_GRACE: Duration = Duration::from_millis(200);

const MISSING_SESSION_PHRASES: &[&str] = &[
    "not found",
    "no such",
    "unknown session",
    "does not exist",
    "session_not_found",
    "missing session",
    "cannot find session",
    "could not find session",
    "enoent",
];

const NON_LOST_SESSION_PHRASES: &[&str] = &[
    "timed out",
    "disconnected",
    "permission denied",
    "unauthorized",
    "authentication",
    "429",
    "rate limit",
    "rate_limit",
    "usage limit",
    "usage_limit",
    "quota exceeded",
    "too many requests",
];

const UNSUPPORTED_CMD_PHRASES: &[&str] = &[
    "unknown command",
    "unsupported command",
    "unrecognized command",
    "not supported",
    "invalid command",
    "unknown type",
    "unsupported",
];

pub type FrameCallback = Arc<dyn Fn(&str) + Send + Sync>;

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Error classification & event translation helpers
// ---------------------------------------------------------------------------

/// Return `true` strictly when a session lookup/switch error reports a missing session.
pub fn is_missing_session_error(err: &str) -> bool {
    let msg = err.to_ascii_lowercase();
    if NON_LOST_SESSION_PHRASES.iter().any(|p| msg.contains(p)) {
        return false;
    }
    MISSING_SESSION_PHRASES.iter().any(|p| msg.contains(p))
}

/// Return `true` when an RPC error indicates the server does not support the command.
pub fn is_unsupported_command_error(err: &str) -> bool {
    let msg = err.to_ascii_lowercase();
    UNSUPPORTED_CMD_PHRASES.iter().any(|p| msg.contains(p))
}

pub fn normalize_omp_effort(raw: Option<&str>) -> Option<String> {
    let norm = raw?.trim().to_ascii_lowercase();
    match norm.as_str() {
        "" => None,
        "none" => Some("off".to_owned()),
        _ => (!norm.starts_with('-')).then_some(norm),
    }
}

fn is_truthy_json(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn first_truthy_value<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| map.get(*k))
        .find(|v| is_truthy_json(Some(v)))
}

fn value_to_display_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn first_nonempty_str(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = map.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn first_truthy_display(map: &Map<String, Value>, keys: &[&str]) -> String {
    first_truthy_value(map, keys)
        .map(value_to_display_string)
        .unwrap_or_default()
}

fn summarize_omp_args(args: Option<&Value>) -> String {
    let Some(val) = args else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.trim().to_owned();
    }
    let Some(map) = val.as_object() else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    for key in [
        "command",
        "cmd",
        "path",
        "file_path",
        "filePath",
        "query",
        "pattern",
        "url",
    ] {
        if let Some(s) = map.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    for v in map.values() {
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

fn extract_content_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    let Some(arr) = val.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in arr {
        if let Some(map) = block.as_object() {
            let btype = map
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(btype.as_str(), "thinking" | "thought" | "reasoning") {
                continue;
            }
            if let Some(txt) = map.get("text").and_then(Value::as_str)
                && !txt.is_empty()
            {
                parts.push(txt);
            }
        } else if let Some(s) = block.as_str()
            && !s.is_empty()
        {
            parts.push(s);
        }
    }
    parts.concat()
}

fn extract_assistant_text_from_message(msg: Option<&Value>) -> String {
    let Some(map) = msg.and_then(Value::as_object) else {
        return String::new();
    };
    match map.get("role") {
        None | Some(Value::Null) => {}
        Some(Value::String(role)) if role == "assistant" => {}
        _ => return String::new(),
    }
    if map.contains_key("content") {
        return extract_content_text(map.get("content"));
    }
    for key in ["text", "response", "answer", "message"] {
        if let Some(s) = map.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return s.to_owned();
        }
    }
    String::new()
}

fn extract_btw_response_text(data: &Map<String, Value>) -> String {
    for key in ["answer", "text", "response", "final_text"] {
        if let Some(s) = data.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return s.to_owned();
        }
    }
    match data.get("message") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(msg @ Value::Object(_)) => extract_assistant_text_from_message(Some(msg)),
        _ => String::new(),
    }
}

fn extract_session_identity(data: &Map<String, Value>) -> (String, String) {
    let sid = first_nonempty_str(data, &["sessionId", "session_id", "id"]).unwrap_or_default();
    let sfile = first_nonempty_str(data, &["sessionFile", "session_file", "sessionPath", "path"])
        .unwrap_or_default();
    (sid, sfile)
}

/// Translate `omp --mode rpc` events into the common v1 working-status ABI.
pub fn translate_omp_event(
    msg: &Value,
    tool_started_at: &mut std::collections::HashMap<String, Instant>,
    tool_meta: &mut std::collections::HashMap<String, (String, String)>,
) -> Option<WorkerStatusEvent> {
    let map = msg.as_object()?;
    let ev_type = map.get("type").and_then(Value::as_str)?.trim();
    if ev_type.is_empty() {
        return None;
    }

    match ev_type {
        "tool_execution_start" => {
            let call_id = first_truthy_display(map, &["toolCallId", "callId", "id"])
                .trim()
                .to_owned();
            let ev_id = (!call_id.is_empty()).then(|| format!("omp-{call_id}"));
            let tool_name = {
                let raw = first_truthy_display(map, &["toolName", "name"]);
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    "tool".to_owned()
                } else {
                    trimmed.to_owned()
                }
            };
            let detail = summarize_omp_args(first_truthy_value(map, &["args", "arguments", "input"]));
            if !call_id.is_empty() {
                tool_started_at.insert(call_id.clone(), Instant::now());
                tool_meta.insert(call_id, (tool_name.clone(), detail.clone()));
            }
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                "running",
                &tool_name,
                &detail,
                None,
                None,
            ))
        }
        "tool_execution_end" => {
            let call_id = first_truthy_display(map, &["toolCallId", "callId", "id"])
                .trim()
                .to_owned();
            let ev_id = (!call_id.is_empty()).then(|| format!("omp-{call_id}"));
            let (prev_name, prev_detail) = if !call_id.is_empty() {
                tool_meta
                    .remove(&call_id)
                    .unwrap_or_else(|| ("tool".to_owned(), String::new()))
            } else {
                ("tool".to_owned(), String::new())
            };
            let tool_name = {
                let raw = first_truthy_display(map, &["toolName", "name"]);
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    trimmed.to_owned()
                } else if !prev_name.is_empty() {
                    prev_name
                } else {
                    "tool".to_owned()
                }
            };
            let detail = {
                let from_args = summarize_omp_args(first_truthy_value(map, &["args", "arguments"]));
                if from_args.is_empty() {
                    prev_detail
                } else {
                    from_args
                }
            };
            let status_raw = map
                .get("status")
                .map(value_to_display_string)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let is_err =
                is_truthy_json(map.get("isError")) || matches!(status_raw.as_str(), "error" | "failed");

            let duration_ms = if let Some(dur_num) = map.get("durationMs").and_then(Value::as_f64) {
                if !call_id.is_empty() {
                    tool_started_at.remove(&call_id);
                }
                if dur_num.is_finite() {
                    Some(dur_num.trunc().max(0.0) as u64)
                } else {
                    None
                }
            } else if !call_id.is_empty()
                && let Some(started) = tool_started_at.remove(&call_id)
            {
                Some((started.elapsed().as_secs_f64() * 1000.0).round().max(0.0) as u64)
            } else {
                None
            };

            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                if is_err { "error" } else { "done" },
                &tool_name,
                &detail,
                None,
                duration_ms,
            ))
        }
        "message_update" => {
            let ame = map.get("assistantMessageEvent")?.as_object()?;
            let sub_type = ame
                .get("type")
                .map(value_to_display_string)
                .unwrap_or_default();
            let sub_type = sub_type.trim();
            if matches!(
                sub_type,
                "thinking_start" | "thinking_delta" | "thinking_end"
            ) {
                let status = if sub_type == "thinking_end" {
                    "done"
                } else {
                    "running"
                };
                let detail = first_truthy_display(ame, &["delta", "content", "text"])
                    .trim()
                    .to_owned();
                return Some(make_status_event(
                    Some("omp-thinking"),
                    "thought",
                    status,
                    "thinking",
                    &detail,
                    None,
                    None,
                ));
            }
            None
        }
        "message_end" => {
            let m = map.get("message")?;
            if m.as_object()
                .and_then(|obj| obj.get("role"))
                .and_then(Value::as_str)
                == Some("assistant")
            {
                let preview = extract_assistant_text_from_message(Some(m));
                return Some(make_status_event(
                    Some("omp-response"),
                    "response",
                    "done",
                    "responding",
                    preview.trim(),
                    None,
                    None,
                ));
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Path & binary resolution helpers
// ---------------------------------------------------------------------------

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                } else if out.as_os_str().is_empty() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn trimmed_non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn nested_cfg_str(cfg: &WorkerConfig, section: &str, key: &str) -> Option<String> {
    let val = cfg
        .worker_section()
        .and_then(|w| w.get(section))
        .and_then(Value::as_object)
        .and_then(|m| m.get(key))?;
    if !is_truthy_json(Some(val)) {
        return None;
    }
    let s = value_to_display_string(val);
    (!s.is_empty()).then_some(s)
}

pub fn resolve_omp_binary(cfg: &WorkerConfig) -> String {
    non_empty_env("CHOBITS_OMP_BIN")
        .or_else(|| non_empty_env("CHOBITS_OH_MY_PI_BIN"))
        .or_else(|| nested_cfg_str(cfg, "omp", "binary"))
        .or_else(|| nested_cfg_str(cfg, "oh_my_pi", "binary"))
        .or_else(|| which("omp").map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "omp".to_owned())
}

pub fn default_omp_session_dir() -> String {
    let agent_dir = non_empty_env("OMP_CODING_AGENT_DIR")
        .or_else(|| non_empty_env("PI_CODING_AGENT_DIR"))
        .unwrap_or_else(|| "~/.omp/agent".to_owned());
    expand_user(&agent_dir)
        .join("sessions")
        .to_string_lossy()
        .into_owned()
}

pub fn default_omp_state_dirs(session_dir: &str) -> Vec<String> {
    let mut dirs = vec![expand_user("~/.omp")];
    for env_key in ["OMP_CODING_AGENT_DIR", "PI_CODING_AGENT_DIR"] {
        if let Some(val) = trimmed_non_empty_env(env_key) {
            dirs.push(expand_user(&val));
        }
    }
    if !session_dir.is_empty() {
        dirs.push(expand_user(session_dir));
    }
    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for d in dirs {
        let norm = normalize_path(&d).to_string_lossy().into_owned();
        if seen.insert(norm.clone()) {
            deduped.push(norm);
        }
    }
    deduped
}

fn find_session_file_walk(dir: &Path, session_id: &str) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                subdirs.push(path);
            } else if ft.is_file()
                && let Some(fname) = entry.file_name().to_str()
                && fname.ends_with(".jsonl")
                && fname.contains(session_id)
            {
                return Some(path.to_string_lossy().into_owned());
            }
        }
    }
    for sub in subdirs {
        if let Some(found) = find_session_file_walk(&sub, session_id) {
            return Some(found);
        }
    }
    None
}

pub fn find_session_file_in_dir(session_dir: &str, session_id: &str) -> Option<String> {
    if session_dir.is_empty() || session_id.is_empty() {
        return None;
    }
    let root = Path::new(session_dir);
    if !root.is_dir() {
        return None;
    }
    find_session_file_walk(root, session_id)
}

// ---------------------------------------------------------------------------
// RPC error & managed child process
// ---------------------------------------------------------------------------

/// Error returned by an `omp --mode rpc` response frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmpRpcError {
    pub command: String,
    pub code: Option<String>,
    pub rpc_message: String,
}

impl OmpRpcError {
    pub fn new(
        command: impl Into<String>,
        message: impl Into<String>,
        code: Option<String>,
    ) -> Self {
        Self {
            command: command.into(),
            code,
            rpc_message: message.into(),
        }
    }
}

impl fmt::Display for OmpRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.code {
            Some(code) => write!(f, "{} ({}): {}", self.command, code, self.rpc_message),
            None => write!(f, "{}: {}", self.command, self.rpc_message),
        }
    }
}

impl StdError for OmpRpcError {}

#[derive(Debug)]
enum ReadNextError {
    Timeout,
    Disconnected(String),
}

struct OmpRpcState {
    closed: bool,
    exited: bool,
    rpc_seq: u64,
    frame_cb: Option<FrameCallback>,
    stderr_tail: VecDeque<String>,
    active_session_id: Option<String>,
    active_session_file: Option<String>,
}

struct StdoutEofGuard {
    flag: Arc<AtomicBool>,
    tx: mpsc::Sender<Option<Value>>,
}

impl Drop for StdoutEofGuard {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        let _ = self.tx.send(None);
    }
}

struct OmpRpcInner {
    pid: u32,
    proc: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    close_mu: Mutex<()>,
    terminated: AtomicBool,
    stdout_eof: Arc<AtomicBool>,
    agent_session: Option<AgentSessionHandle>,
    state: Mutex<OmpRpcState>,
    tx: mpsc::Sender<Option<Value>>,
    rx: Mutex<mpsc::Receiver<Option<Value>>>,
    _reader_threads: Mutex<(Option<JoinHandle<()>>, Option<JoinHandle<()>>)>,
    _temp_dir: Option<tempfile::TempDir>,
}

impl OmpRpcInner {
    fn emit_raw_frame(&self, line: &str) {
        let cb = lock_unpoisoned(&self.state).frame_cb.clone();
        if let Some(f) = cb {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(line)));
        }
    }

    fn stderr_summary(&self) -> String {
        let st = lock_unpoisoned(&self.state);
        let mut out = String::new();
        for (idx, line) in st.stderr_tail.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        out.trim().to_owned()
    }

    fn disconnected_error(&self, prefix: &str) -> String {
        let detail = self.stderr_summary();
        if detail.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix} ({detail})")
        }
    }

    fn send(&self, obj: &Value) -> Result<()> {
        let mut payload = serde_json::to_vec(obj)?;
        payload.push(b'\n');

        let closed = lock_unpoisoned(&self.state).closed;
        if closed {
            return Err(anyhow!("omp RPC process is closed"));
        }

        let mut stdin_guard = lock_unpoisoned(&self.stdin);
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(anyhow!("omp RPC stdin is closed"));
        };
        stdin.write_all(&payload)?;
        stdin.flush()?;
        Ok(())
    }

    fn handle_extension_ui_request(&self, parsed: &Map<String, Value>) {
        let Some(req_id) = parsed.get("id") else {
            return;
        };
        if req_id.is_null() {
            return;
        }
        let resp = json!({
            "type": "extension_ui_response",
            "id": req_id,
            "cancelled": true,
        });
        let _ = self.send(&resp);
    }

    fn on_stdout_line(&self, line: String) {
        self.emit_raw_frame(&line);
        if line.trim().is_empty() {
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let Some(obj) = parsed.as_object() else {
            return;
        };
        if obj.get("type").and_then(Value::as_str) == Some("extension_ui_request") {
            self.handle_extension_ui_request(obj);
            return;
        }
        let _ = self.tx.send(Some(parsed));
    }

    fn on_stderr_line(&self, line: String) {
        {
            let mut st = lock_unpoisoned(&self.state);
            if st.stderr_tail.len() >= STDERR_TAIL_MAX {
                st.stderr_tail.pop_front();
            }
            st.stderr_tail.push_back(line.clone());
        }
        self.emit_raw_frame(&line);
    }

    fn poll_exit(&self) -> bool {
        if lock_unpoisoned(&self.state).exited {
            return true;
        }
        let exited = {
            let mut child = lock_unpoisoned(&self.proc);
            matches!(child.try_wait(), Ok(Some(_)) | Err(_))
        };
        if exited {
            lock_unpoisoned(&self.state).exited = true;
        }
        exited
    }

    fn terminate_and_reap(&self, grace: Duration) {
        let _close_guard = lock_unpoisoned(&self.close_mu);
        if self.terminated.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut child = lock_unpoisoned(&self.proc);
        terminate_child_process_group(&mut child, grace);
        let exited = matches!(child.try_wait(), Ok(Some(_)) | Err(_));
        drop(child);
        if exited {
            lock_unpoisoned(&self.state).exited = true;
        }
    }

    fn close_impl(&self) {
        // 1. Mark closed and clear frame callback before dropping state lock.
        {
            let mut st = lock_unpoisoned(&self.state);
            st.closed = true;
            st.frame_cb = None;
        }
        // 2. Wake blocked rpc()/read_next() waiters immediately.
        let _ = self.tx.send(None);
        // 3. Opportunistically close stdin without blocking on a stuck write_all().
        match self.stdin.try_lock() {
            Ok(mut g) => drop(g.take()),
            Err(std::sync::TryLockError::Poisoned(p)) => drop(p.into_inner().take()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        // 4. Terminate and reap the child process group without stalling on zombies.
        self.terminate_and_reap(Duration::from_secs_f64(CANCEL_GRACE_SECS));
        // 5. Unconditionally close stdin now that the child is dead (unblocks write_all with EPIPE).
        let stale_stdin = lock_unpoisoned(&self.stdin).take();
        drop(stale_stdin);
    }
}

impl Drop for OmpRpcInner {
    fn drop(&mut self) {
        self.close_impl();
    }
}

/// Managed `omp --mode rpc` child process with concurrent stdout/stderr pipe streaming.
#[derive(Clone)]
pub struct OmpRpcProcess {
    inner: Arc<OmpRpcInner>,
}

impl OmpRpcProcess {
    pub fn new(proc: Child) -> Self {
        Self::new_with_session_and_temp_dir(proc, None, None)
    }

    pub fn new_with_session(proc: Child, agent_session: Option<AgentSessionHandle>) -> Self {
        Self::new_with_session_and_temp_dir(proc, agent_session, None)
    }

    pub fn new_with_session_and_temp_dir(
        mut proc: Child,
        agent_session: Option<AgentSessionHandle>,
        temp_dir: Option<tempfile::TempDir>,
    ) -> Self {
        let pid = proc.id();
        let stdin = proc.stdin.take();
        let stdout = proc.stdout.take();
        let stderr = proc.stderr.take();
        let (tx, rx) = mpsc::channel::<Option<Value>>();
        let stdout_eof = Arc::new(AtomicBool::new(false));

        let inner = Arc::new(OmpRpcInner {
            pid,
            proc: Mutex::new(proc),
            stdin: Mutex::new(stdin),
            close_mu: Mutex::new(()),
            terminated: AtomicBool::new(false),
            stdout_eof: Arc::clone(&stdout_eof),
            agent_session,
            state: Mutex::new(OmpRpcState {
                closed: false,
                exited: false,
                rpc_seq: 0,
                frame_cb: None,
                stderr_tail: VecDeque::with_capacity(STDERR_TAIL_MAX),
                active_session_id: None,
                active_session_file: None,
            }),
            tx: tx.clone(),
            rx: Mutex::new(rx),
            _reader_threads: Mutex::new((None, None)),
            _temp_dir: temp_dir,
        });

        let weak_out = Arc::downgrade(&inner);
        let eof_guard = StdoutEofGuard {
            flag: stdout_eof,
            tx,
        };
        let on_stdout: Box<dyn FnMut(String) + Send> = Box::new(move |line: String| {
            let _keep_eof = &eof_guard;
            if let Some(strong) = weak_out.upgrade() {
                strong.on_stdout_line(line);
            }
        });

        let weak_err = Arc::downgrade(&inner);
        let on_stderr: Box<dyn FnMut(String) + Send> = Box::new(move |line: String| {
            if let Some(strong) = weak_err.upgrade() {
                strong.on_stderr_line(line);
            }
        });

        const MAX_OMP_RPC_LINE_BYTES: usize = 16 * 1024 * 1024;
        let threads = stream_process_pipes(
            stdout,
            stderr,
            Some(on_stdout),
            Some(on_stderr),
            MAX_OMP_RPC_LINE_BYTES,
            MAX_FRAME_LINE_BYTES,
        );
        *lock_unpoisoned(&inner._reader_threads) = threads;

        Self { inner }
    }

    pub fn pid(&self) -> u32 {
        self.inner.pid
    }

    pub fn agent_session(&self) -> Option<&AgentSessionHandle> {
        self.inner.agent_session.as_ref()
    }

    pub fn next_rpc_id(&self) -> String {
        let mut st = lock_unpoisoned(&self.inner.state);
        st.rpc_seq += 1;
        format!("omp-rpc-{}", st.rpc_seq)
    }

    pub fn set_frame_callback(&self, cb: Option<FrameCallback>) {
        lock_unpoisoned(&self.inner.state).frame_cb = cb;
    }

    pub fn active_session_id(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state).active_session_id.clone()
    }

    pub fn set_active_session_id(&self, sid: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_session_id = sid;
    }

    pub fn active_session_file(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state)
            .active_session_file
            .clone()
    }

    pub fn set_active_session_file(&self, sfile: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_session_file = sfile;
    }

    pub fn stderr_summary(&self) -> String {
        self.inner.stderr_summary()
    }

    pub fn poll_exit(&self) -> bool {
        self.inner.poll_exit()
    }

    pub fn stdout_eof(&self) -> bool {
        self.inner.stdout_eof.load(Ordering::Acquire)
    }

    pub fn send(&self, obj: &Value) -> Result<()> {
        self.inner.send(obj)
    }

    pub fn terminate_group(&self, grace: Duration) {
        self.inner.terminate_and_reap(grace);
    }

    fn read_next(&self, timeout: Option<Duration>) -> std::result::Result<Value, ReadNextError> {
        let rx = lock_unpoisoned(&self.inner.rx);
        let item = match timeout {
            Some(dur) => match rx.recv_timeout(dur) {
                Ok(v) => Some(v),
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(ReadNextError::Timeout),
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            },
            None => rx.recv().ok(),
        };
        match item {
            Some(Some(val)) => Ok(val),
            Some(None) | None => Err(ReadNextError::Disconnected(
                self.inner.disconnected_error("omp RPC disconnected"),
            )),
        }
    }

    pub fn rpc(
        &self,
        cmd_type: &str,
        payload: Option<&Map<String, Value>>,
        timeout: Duration,
    ) -> Result<Map<String, Value>> {
        let rpc_id = self.next_rpc_id();
        let mut req = Map::new();
        req.insert("id".to_owned(), Value::String(rpc_id.clone()));
        req.insert("type".to_owned(), Value::String(cmd_type.to_owned()));
        if let Some(extra) = payload {
            for (k, v) in extra {
                req.insert(k.clone(), v.clone());
            }
        }
        self.send(&Value::Object(req))?;

        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(anyhow!("omp RPC '{cmd_type}' timed out"));
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.read_next(Some(remaining.min(RPC_POLL_INTERVAL))) {
                Err(ReadNextError::Timeout) => {
                    if self.poll_exit() {
                        return Err(anyhow!(
                            self.inner
                                .disconnected_error(&format!("omp RPC exited during '{cmd_type}'"))
                        ));
                    }
                }
                Err(ReadNextError::Disconnected(msg)) => return Err(anyhow!(msg)),
                Ok(msg) => {
                    let Some(obj) = msg.as_object() else {
                        continue;
                    };
                    if obj.get("type").and_then(Value::as_str) == Some("response")
                        && obj.get("id").and_then(Value::as_str) == Some(rpc_id.as_str())
                    {
                        if obj.get("success") == Some(&Value::Bool(false)) {
                            let err_msg = match obj.get("error") {
                                Some(v) if is_truthy_json(Some(v)) => value_to_display_string(v),
                                _ => "RPC command failed".to_owned(),
                            };
                            let code = obj
                                .get("code")
                                .filter(|v| !v.is_null())
                                .map(value_to_display_string);
                            return Err(OmpRpcError::new(cmd_type, err_msg, code).into());
                        }
                        return Ok(obj
                            .get("data")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default());
                    }
                }
            }
        }
    }
}

impl WarmChild for OmpRpcProcess {
    fn is_alive(&self) -> bool {
        if lock_unpoisoned(&self.inner.state).closed {
            return false;
        }
        !self.inner.poll_exit()
    }

    fn close(&self) {
        self.inner.close_impl();
    }
}

// ---------------------------------------------------------------------------
// OmpWorkerAdapter
// ---------------------------------------------------------------------------

struct PromptLoopOutcome {
    state: TurnState,
    final_text: String,
    summary: String,
    cancelled_or_aborted: bool,
}

/// v2 `HarnessAdapter` for `omp --mode rpc` (Oh My Pi).
pub struct OmpWorkerAdapter {
    pub cfg: WorkerConfig,
    pub harness_name: String,
    pub omp_bin: String,
    pub session_dir: String,
    agent_bridge: Arc<AgentBridgeServer>,
    warm_pool: Option<Arc<WarmSessionPool<OmpRpcProcess>>>,
    active_aborts: Mutex<HashMap<String, (Option<String>, AbortCallback)>>,
    abort_seq: AtomicU64,
    #[cfg(test)]
    test_source_env: Option<HashMap<String, String>>,
}

impl OmpWorkerAdapter {
    /// Construct an adapter whose `WarmSessionPool` is initialized from `cfg`.
    pub fn new(
        cfg: WorkerConfig,
        omp_bin: impl Into<String>,
        session_dir: Option<String>,
    ) -> Self {
        let pool = (cfg.max_warm_sessions > 0).then(|| {
            Arc::new(WarmSessionPool::new(
                cfg.max_warm_sessions,
                Duration::from_secs(cfg.session_idle_ttl_secs.max(1)),
            ))
        });
        Self::with_warm_pool(cfg, omp_bin, session_dir, pool)
    }

    /// Construct an adapter with an explicit optional `WarmSessionPool` (useful for tests).
    pub fn with_warm_pool(
        cfg: WorkerConfig,
        omp_bin: impl Into<String>,
        session_dir: Option<String>,
        warm_pool: Option<Arc<WarmSessionPool<OmpRpcProcess>>>,
    ) -> Self {
        let resolved_session_dir =
            session_dir.unwrap_or_else(default_omp_session_dir);
        let harness_name = cfg.harness_name.clone();
        let agent_bridge = AgentBridgeServer::bind(&cfg.server_url)
            .expect("failed to bind omp agent bridge server");
        Self {
            cfg,
            harness_name,
            omp_bin: omp_bin.into(),
            session_dir: resolved_session_dir,
            agent_bridge,
            warm_pool,
            active_aborts: Mutex::new(std::collections::HashMap::new()),
            abort_seq: AtomicU64::new(0),
            #[cfg(test)]
            test_source_env: None,
        }
    }

    pub fn warm_pool(&self) -> Option<&Arc<WarmSessionPool<OmpRpcProcess>>> {
        self.warm_pool.as_ref()
    }

    fn next_abort_key(&self, prefix: &str, attempt_id: &str) -> String {
        if !attempt_id.is_empty() {
            if prefix.is_empty() {
                return attempt_id.to_owned();
            }
            return format!("{prefix}-{attempt_id}");
        }
        let seq = self.abort_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if prefix.is_empty() {
            format!("attempt-{seq}")
        } else {
            format!("{prefix}-{seq}")
        }
    }

    fn register_abort(&self, key: String, slot_id: Option<&str>, cb: AbortCallback) {
        lock_unpoisoned(&self.active_aborts).insert(key, (slot_id.map(ToOwned::to_owned), cb));
    }

    fn unregister_abort(&self, key: &str) {
        lock_unpoisoned(&self.active_aborts).remove(key);
    }

    fn resolve_active_slot_home(&self, ctx: &TurnContext) -> std::result::Result<Option<PathBuf>, String> {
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
        let _ = ensure_slot_home_dir(&home);
        Ok(Some(home))
    }

    fn report_slot_error_if_needed(ctx: &TurnContext, err_msg: &str) {
        let Some(slot_id) = ctx.account_slot_id.as_deref() else {
            return;
        };
        if is_rate_limit_error(err_msg) {
            ctx.report_slot_balance(build_exhausted_balance_report(slot_id, err_msg));
        } else if is_auth_expired_error(err_msg) {
            ctx.report_slot_balance(build_auth_expired_balance_report(slot_id, err_msg));
        } else if is_timeout_or_unavailable_error(err_msg) {
            ctx.report_slot_balance(build_unavailable_balance_report(slot_id, err_msg));
        }
    }

    fn resolve_binary(&self) -> Option<String> {
        which(&self.omp_bin).map(|p| p.to_string_lossy().into_owned())
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_rpc(
        &self,
        ctx: &TurnContext,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        no_session: bool,
        active_slot_home: Option<&Path>,
    ) -> Result<OmpRpcProcess> {
        let resolved_bin = self
            .resolve_binary()
            .unwrap_or_else(|| self.omp_bin.clone());
        let mut raw_cmd = vec![resolved_bin, "--mode".into(), "rpc".into()];
        let options = ctx.harness_config();
        let advanced = ctx.harness_advanced();
        let disabled_tools: Vec<String> = options
            .and_then(|o| o.get("disabledTools"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !disabled_tools.is_empty() {
            let base_tools: &[&str] = if ctx.effective_permission == "read-only" {
                &["read", "grep", "find", "ls"]
            } else {
                &["read", "bash", "edit", "write", "grep", "find", "ls"]
            };
            let allowed: Vec<&str> = base_tools
                .iter()
                .copied()
                .filter(|t| !disabled_tools.iter().any(|d| d == t))
                .collect();
            if allowed.is_empty() {
                raw_cmd.push("--no-tools".to_owned());
            } else {
                raw_cmd.push("--tools".to_owned());
                raw_cmd.push(allowed.join(","));
            }
        }
        let mut prompt_temp_dir: Option<tempfile::TempDir> = None;
        if !no_session
            && let Some(adv) = advanced
        {
            for (key, flag) in [
                ("systemPrompt", "--system-prompt"),
                ("appendSystemPrompt", "--append-system-prompt"),
            ] {
                if let Some(text) = adv.get(key).and_then(Value::as_str) {
                    let td = match prompt_temp_dir.as_ref() {
                        Some(existing) => existing,
                        None => {
                            let created = tempfile::Builder::new()
                                .prefix("chobits-omp-")
                                .tempdir_in("/tmp")
                                .or_else(|_| {
                                    tempfile::Builder::new().prefix("chobits-omp-").tempdir()
                                })?;
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = fs::set_permissions(
                                    created.path(),
                                    fs::Permissions::from_mode(0o700),
                                );
                            }
                            prompt_temp_dir = Some(created);
                            prompt_temp_dir.as_ref().unwrap()
                        }
                    };
                    let path = td.path().join(format!("{key}.txt"));
                    fs::write(&path, text)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                    }
                    raw_cmd.push(flag.to_owned());
                    raw_cmd.push(path.to_string_lossy().into_owned());
                }
            }
            if adv.get("disableSkills").and_then(Value::as_bool) == Some(true) {
                raw_cmd.push("--no-skills".to_owned());
            }
            if adv.get("disableRules").and_then(Value::as_bool) == Some(true) {
                raw_cmd.push("--no-rules".to_owned());
            }
            if adv.get("disableExtensions").and_then(Value::as_bool) == Some(true) {
                raw_cmd.push("--no-extensions".to_owned());
            }
            if adv.get("noLsp").and_then(Value::as_bool) == Some(true) {
                raw_cmd.push("--no-lsp".to_owned());
            }
        }
        if no_session {
            raw_cmd.push("--no-session".to_owned());
        } else if let Some(slot_home) = active_slot_home {
            let slot_sessions = slot_home.join(".omp").join("agent").join("sessions");
            fs::create_dir_all(&slot_sessions)?;
            raw_cmd.push("--session-dir".to_owned());
            raw_cmd.push(slot_sessions.to_string_lossy().into_owned());
        } else if !self.session_dir.is_empty() {
            fs::create_dir_all(&self.session_dir)?;
            raw_cmd.push("--session-dir".to_owned());
            raw_cmd.push(self.session_dir.clone());
        }
        if let Some(model) = model_hint
            && !model.is_empty()
        {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model.to_owned());
        }
        if let Some(effort) = normalize_omp_effort(effort_hint) {
            raw_cmd.push("--thinking".to_owned());
            raw_cmd.push(effort);
        }

        let agent_session = self.agent_bridge.register_session();
        let mut cmd = ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home,
            Some(agent_session.url_file_dir()),
        )?;
        if let Some(ref td) = prompt_temp_dir
            && let Some(chdir_pos) = cmd.iter().position(|arg| arg == "--chdir")
        {
            let td_str = td.path().to_string_lossy().into_owned();
            cmd.splice(
                chdir_pos..chdir_pos,
                ["--ro-bind".to_owned(), td_str.clone(), td_str],
            );
        }

        #[cfg(test)]
        let mut env = match self.test_source_env.as_ref() {
            Some(source_env) => scrub_child_environment(Some(source_env)),
            None => ctx.scrubbed_env(),
        };
        #[cfg(not(test))]
        let mut env = ctx.scrubbed_env();
        agent_session.apply_env(&mut env);
        if let Some(slot_home) = active_slot_home {
            let home_str = slot_home.to_string_lossy().into_owned();
            env.insert("HOME".to_owned(), home_str.clone());
            env.insert("OMP_HOME".to_owned(), home_str);
            let agent_dir = slot_home.join(".omp").join("agent");
            if agent_dir.is_dir() {
                let agent_dir_str = agent_dir.to_string_lossy().into_owned();
                env.insert("OMP_CODING_AGENT_DIR".to_owned(), agent_dir_str.clone());
                env.insert("PI_CODING_AGENT_DIR".to_owned(), agent_dir_str);
            }
            let auth_file = agent_dir.join("auth.json");
            if let Ok(raw_auth) = fs::read_to_string(&auth_file)
                && let Ok(Value::Object(auth_map)) = serde_json::from_str::<Value>(&raw_auth)
            {
                for (prov, env_key) in [
                    ("anthropic", "ANTHROPIC_API_KEY"),
                    ("openai", "OPENAI_API_KEY"),
                    ("google", "GEMINI_API_KEY"),
                ] {
                    if let Some(k) = auth_map
                        .get(prov)
                        .and_then(|v| v.get("key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        env.insert(env_key.to_owned(), k.to_owned());
                    }
                }
            }
        }
        let proc = ctx.spawner().spawn(
            &cmd,
            Some(working_dir),
            Some(&env),
            Stdio::piped(),
            Stdio::piped(),
            Stdio::piped(),
        )?;
        Ok(OmpRpcProcess::new_with_session_and_temp_dir(
            proc,
            Some(agent_session),
            prompt_temp_dir,
        ))
    }

    fn switch_to_session(
        &self,
        child: &OmpRpcProcess,
        bound_sid: &str,
        active_slot_home: Option<&Path>,
    ) -> Result<(String, String)> {
        let use_path = bound_sid.ends_with(".jsonl") || bound_sid.contains(std::path::MAIN_SEPARATOR);
        let mut payload = Map::new();
        if use_path {
            payload.insert("sessionPath".to_owned(), Value::String(bound_sid.to_owned()));
        } else {
            payload.insert("sessionId".to_owned(), Value::String(bound_sid.to_owned()));
        }
        let timeout = Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS);
        let data = match child.rpc("switch_session", Some(&payload), timeout) {
            Ok(d) => d,
            Err(err) => {
                // If server requires sessionPath rather than sessionId, try matching file in active session dir.
                let is_rpc_err = err.downcast_ref::<OmpRpcError>().is_some();
                if !use_path && is_rpc_err && !is_missing_session_error(&err.to_string()) {
                    let search_dir = active_slot_home
                        .map(|h| h.join(".omp").join("agent").join("sessions").to_string_lossy().into_owned())
                        .unwrap_or_else(|| self.session_dir.clone());
                    if let Some(candidate) = find_session_file_in_dir(&search_dir, bound_sid) {
                        let mut path_payload = Map::new();
                        path_payload.insert("sessionPath".to_owned(), Value::String(candidate));
                        child.rpc("switch_session", Some(&path_payload), timeout)?
                    } else {
                        return Err(err);
                    }
                } else {
                    return Err(err);
                }
            }
        };
        let (sid, sfile) = extract_session_identity(&data);
        Ok((if sid.is_empty() { bound_sid.to_owned() } else { sid }, sfile))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_prompt_loop(
        &self,
        child: &OmpRpcProcess,
        ctx: &TurnContext,
        prompt: &str,
        aborted_event: &AtomicBool,
        allow_steer: bool,
        initial_rpc_id: Option<String>,
        initial_cmd_type: &str,
    ) -> Result<PromptLoopOutcome> {
        let rpc_id = initial_rpc_id.unwrap_or_else(|| child.next_rpc_id());
        match initial_cmd_type {
            "prompt" => child.send(&json!({
                "id": rpc_id,
                "type": "prompt",
                "message": prompt,
            }))?,
            "btw" => child.send(&json!({
                "id": rpc_id,
                "type": "btw",
                "question": prompt,
            }))?,
            other => return Err(anyhow!("Unsupported initial_cmd_type: {other:?}")),
        }

        let mut streamed_deltas: Vec<String> = Vec::new();
        let mut last_assistant_text = String::new();
        let outcome;
        let mut summary = String::new();
        let mut cancelled_or_aborted = false;
        let mut cancel_requested = false;
        let mut cancel_deadline: Option<Instant> = None;
        let mut exit_seen_at: Option<Instant> = None;
        let mut tool_started_at = std::collections::HashMap::new();
        let mut tool_meta = std::collections::HashMap::new();
        let mut usage_acc = chobits_core::UsageAccumulator::new();

        loop {
            while let Some(ctrl) = ctx.poll_control(None) {
                match ctrl.kind {
                    ControlKind::Steer if allow_steer => {
                        let req = json!({
                            "id": child.next_rpc_id(),
                            "type": "steer",
                            "message": ctrl.instruction,
                        });
                        if child.send(&req).is_ok() && ctrl.steer_seq > 0 {
                            ctx.ack_steer(ctrl.steer_seq);
                        }
                    }
                    ControlKind::Steer => {}
                    ControlKind::Cancel if !cancel_requested => {
                        cancel_requested = true;
                        cancelled_or_aborted = true;
                        summary = if ctrl.instruction.is_empty() {
                            "Cancelled by server".to_owned()
                        } else {
                            ctrl.instruction
                        };
                        cancel_deadline = Some(Instant::now() + Duration::from_secs_f64(CANCEL_GRACE_SECS));
                        if initial_cmd_type == "btw" {
                            let _ = child.send(&json!({
                                "id": child.next_rpc_id(),
                                "type": "btw_cancel",
                            }));
                        }
                        let _ = child.send(&json!({
                            "id": child.next_rpc_id(),
                            "type": "abort",
                        }));
                    }
                    ControlKind::Cancel => {}
                }
            }

            if aborted_event.load(Ordering::Acquire) {
                cancelled_or_aborted = true;
                outcome = if cancel_requested {
                    TurnState::Cancelled
                } else {
                    TurnState::Failed
                };
                if summary.is_empty() {
                    summary = if cancel_requested {
                        "Cancelled".to_owned()
                    } else {
                        "Execution aborted".to_owned()
                    };
                }
                break;
            }

            if cancel_requested
                && let Some(deadline) = cancel_deadline
                && Instant::now() >= deadline
            {
                cancelled_or_aborted = true;
                child.terminate_group(Duration::from_secs_f64(CANCEL_GRACE_SECS));
                outcome = TurnState::Cancelled;
                break;
            }

            let msg = match child.read_next(Some(PROMPT_POLL_INTERVAL)) {
                Ok(m) => m,
                Err(ReadNextError::Timeout) => {
                    if child.poll_exit() {
                        let seen = *exit_seen_at.get_or_insert_with(Instant::now);
                        if child.stdout_eof() || seen.elapsed() >= EXIT_EOF_GRACE {
                            cancelled_or_aborted = true;
                            if cancel_requested {
                                outcome = TurnState::Cancelled;
                            } else {
                                outcome = TurnState::Failed;
                                let detail = child.stderr_summary();
                                summary = if detail.is_empty() {
                                    "omp RPC exited unexpectedly".to_owned()
                                } else {
                                    format!("omp RPC exited unexpectedly ({detail})")
                                };
                            }
                            break;
                        }
                    }
                    continue;
                }
                Err(ReadNextError::Disconnected(err)) => {
                    cancelled_or_aborted = true;
                    if cancel_requested {
                        outcome = TurnState::Cancelled;
                    } else {
                        outcome = TurnState::Failed;
                        summary = err;
                    }
                    break;
                }
            };

            let Some(obj) = msg.as_object() else {
                continue;
            };
            let ev_type = obj
                .get("type")
                .map(value_to_display_string)
                .unwrap_or_default();
            let ev_type = ev_type.trim();

            if ev_type == "response"
                && obj.get("id").and_then(Value::as_str) == Some(rpc_id.as_str())
            {
                if obj.get("success") == Some(&Value::Bool(false)) {
                    let err_msg = match obj.get("error") {
                        Some(v) if is_truthy_json(Some(v)) => value_to_display_string(v),
                        _ => format!("omp rejected {initial_cmd_type}"),
                    };
                    if initial_cmd_type == "btw" && is_unsupported_command_error(&err_msg) {
                        return Err(OmpRpcError::new("btw", err_msg, Some("UNSUPPORTED".to_owned())).into());
                    }
                    outcome = if cancel_requested {
                        TurnState::Cancelled
                    } else {
                        TurnState::Failed
                    };
                    summary = err_msg;
                    cancelled_or_aborted = true;
                    break;
                }
                if initial_cmd_type == "btw"
                    && let Some(data) = obj.get("data").and_then(Value::as_object)
                    && data.get("status").and_then(Value::as_str) != Some("running")
                {
                    let txt = extract_btw_response_text(data);
                    if !txt.is_empty() {
                        last_assistant_text = txt;
                        if data.get("done") == Some(&Value::Bool(true))
                            || data.get("final") == Some(&Value::Bool(true))
                            || data.get("status").and_then(Value::as_str) == Some("complete")
                        {
                            outcome = if cancel_requested {
                                TurnState::Cancelled
                            } else {
                                TurnState::Completed
                            };
                            break;
                        }
                    }
                }
                continue;
            }

            if ev_type == "btw_delta" {
                if let Some(delta) = obj.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    streamed_deltas.push(delta.to_owned());
                }
                continue;
            }

            if ev_type == "btw_update" {
                if let Some(delta) = first_truthy_value(obj, &["delta", "text"]).and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    streamed_deltas.push(delta.to_owned());
                }
                continue;
            }

            if ev_type == "btw_record" {
                if let Some(record) = obj.get("record").and_then(Value::as_object) {
                    let latest_turn = record
                        .get("followUps")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.last())
                        .and_then(Value::as_object)
                        .unwrap_or(record);
                    let status = latest_turn
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    match status {
                        "complete" | "completed" => {
                            let txt = extract_btw_response_text(latest_turn);
                            if !txt.is_empty() {
                                last_assistant_text = txt;
                            }
                            outcome = if cancel_requested {
                                TurnState::Cancelled
                            } else {
                                TurnState::Completed
                            };
                            break;
                        }
                        "error" | "failed" => {
                            outcome = if cancel_requested {
                                TurnState::Cancelled
                            } else {
                                TurnState::Failed
                            };
                            summary = latest_turn
                                .get("error")
                                .map(value_to_display_string)
                                .unwrap_or_else(|| "omp /btw side turn failed".to_owned());
                            cancelled_or_aborted = true;
                            break;
                        }
                        "cancelled" | "interrupted" => {
                            outcome = TurnState::Cancelled;
                            cancelled_or_aborted = true;
                            break;
                        }
                        _ => {}
                    }
                }
                continue;
            }

            if ev_type == "btw_end" {
                let txt = extract_btw_response_text(obj);
                if !txt.is_empty() {
                    last_assistant_text = txt;
                }
                if is_truthy_json(obj.get("error")) {
                    outcome = if cancel_requested {
                        TurnState::Cancelled
                    } else {
                        TurnState::Failed
                    };
                    summary = obj
                        .get("error")
                        .map(value_to_display_string)
                        .unwrap_or_default();
                    cancelled_or_aborted = true;
                } else if cancel_requested {
                    outcome = TurnState::Cancelled;
                } else {
                    outcome = TurnState::Completed;
                }
                break;
            }

            if ev_type == "message_update" {
                if let Some(ame) = obj.get("assistantMessageEvent").and_then(Value::as_object)
                    && ame.get("type").and_then(Value::as_str) == Some("text_delta")
                    && let Some(delta) = ame.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    streamed_deltas.push(delta.to_owned());
                }
                if let Some(status_ev) =
                    translate_omp_event(&msg, &mut tool_started_at, &mut tool_meta)
                {
                    ctx.emit_status_event(status_ev);
                }
                continue;
            }

            if ev_type == "message_end" {
                if let Some(u) = usage_acc.observe_omp_event(&ev_type, obj) {
                    ctx.report_usage(u);
                }
                let txt = extract_assistant_text_from_message(obj.get("message"));
                if !txt.is_empty() {
                    last_assistant_text = txt;
                }
                if let Some(status_ev) =
                    translate_omp_event(&msg, &mut tool_started_at, &mut tool_meta)
                {
                    ctx.emit_status_event(status_ev);
                }
                continue;
            }

            if matches!(ev_type, "tool_execution_start" | "tool_execution_end") {
                if let Some(status_ev) =
                    translate_omp_event(&msg, &mut tool_started_at, &mut tool_meta)
                {
                    ctx.emit_status_event(status_ev);
                }
                continue;
            }

            if ev_type == "turn_end" {
                if let Some(u) = usage_acc.observe_omp_event(&ev_type, obj) {
                    ctx.report_usage(u);
                }
                continue;
            }

            if ev_type == "agent_end" {
                if let Some(u) = usage_acc.observe_omp_event(&ev_type, obj) {
                    ctx.report_usage(u);
                }
                if let Some(msgs) = obj.get("messages").and_then(Value::as_array) {
                    for m in msgs.iter().rev() {
                        if m.as_object()
                            .and_then(|mo| mo.get("role"))
                            .and_then(Value::as_str)
                            == Some("assistant")
                        {
                            let txt = extract_assistant_text_from_message(Some(m));
                            if !txt.is_empty() {
                                last_assistant_text = txt;
                                break;
                            }
                        }
                    }
                }
                let status_raw = obj
                    .get("status")
                    .map(value_to_display_string)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if is_truthy_json(obj.get("error")) {
                    outcome = if cancel_requested {
                        TurnState::Cancelled
                    } else {
                        TurnState::Failed
                    };
                    summary = obj
                        .get("error")
                        .map(value_to_display_string)
                        .unwrap_or_default();
                    cancelled_or_aborted = true;
                } else if cancel_requested
                    || matches!(
                        status_raw.as_str(),
                        "aborted" | "cancelled" | "canceled" | "interrupted"
                    )
                {
                    outcome = TurnState::Cancelled;
                    if summary.is_empty() {
                        summary = "omp turn cancelled".to_owned();
                    }
                    cancelled_or_aborted = true;
                } else {
                    outcome = TurnState::Completed;
                }
                break;
            }
        }

        let final_text = if outcome == TurnState::Cancelled {
            String::new()
        } else if !last_assistant_text.is_empty() {
            last_assistant_text
        } else {
            streamed_deltas.concat()
        };
        Ok(PromptLoopOutcome {
            state: outcome,
            final_text,
            summary,
            cancelled_or_aborted,
        })
    }
}

struct ExecuteTurnGuard<'a> {
    adapter: &'a OmpWorkerAdapter,
    ctx: &'a TurnContext,
    abort_key: String,
    aborted_event: Arc<AtomicBool>,
    pool: Option<Arc<WarmSessionPool<OmpRpcProcess>>>,
    effective_perm: String,
    working_dir: PathBuf,
    model_hint: Option<String>,
    effort_hint: Option<String>,
    child_opt: Option<OmpRpcProcess>,
    session_id: String,
    outcome: TurnState,
    cancelled_or_aborted: bool,
    pool_key: Option<WarmPoolKey>,
    _agent_turn_guard: Option<ActiveTurnGuard>,
}

impl Drop for ExecuteTurnGuard<'_> {
    fn drop(&mut self) {
        self.adapter.unregister_abort(&self.abort_key);
        self.ctx.set_abort_handler(None);
        if let Some(child) = self.child_opt.take() {
            child.set_frame_callback(None);
            let clean_completed = self.outcome == TurnState::Completed
                && !self.cancelled_or_aborted
                && !self.aborted_event.load(Ordering::Acquire)
                && !self.ctx.harness_cold_start();
            if let Some(ref p) = self.pool {
                let final_key = WarmSessionPool::<OmpRpcProcess>::make_key_for_slot(
                    &self.ctx.parsed_address,
                    &self.session_id,
                    &self.effective_perm,
                    &self.working_dir,
                    self.model_hint.as_deref(),
                    self.effort_hint.as_deref(),
                    self.ctx.account_slot_id.as_deref(),
                );
                let release_key = if clean_completed {
                    final_key
                } else {
                    self.pool_key.take().unwrap_or(final_key)
                };
                p.release(release_key, child, self.outcome, !clean_completed);
            } else {
                child.close();
            }
        }
    }
}

struct ExecuteBtwGuard<'a> {
    adapter: &'a OmpWorkerAdapter,
    ctx: &'a TurnContext,
    abort_key: String,
    child_ref: Arc<Mutex<Option<OmpRpcProcess>>>,
    temp_session_files: Vec<String>,
    parent_session_file: Option<String>,
    agent_turn_guard: Option<ActiveTurnGuard>,
}

impl ExecuteBtwGuard<'_> {
    fn replace_child(&mut self, new_child: Option<OmpRpcProcess>) {
        self.agent_turn_guard = None;
        let old = {
            let mut slot = lock_unpoisoned(&self.child_ref);
            std::mem::replace(&mut *slot, new_child.clone())
        };
        if let Some(old_c) = old {
            old_c.set_frame_callback(None);
            old_c.close();
        }
        if let Some(new_c) = new_child {
            if let Some(s) = new_c.agent_session() {
                let guard = s.activate_turn(ActiveAgentTurn::from_turn_context(self.ctx, true));
                self.agent_turn_guard = Some(guard);
            }
            let ctx_for_frame = self.ctx.clone();
            new_c.set_frame_callback(Some(Arc::new(move |line: &str| {
                ctx_for_frame.emit_frames(&[line.to_owned()]);
            })));
        }
    }
}

impl Drop for ExecuteBtwGuard<'_> {
    fn drop(&mut self) {
        self.adapter.unregister_abort(&self.abort_key);
        self.ctx.set_abort_handler(None);
        self.agent_turn_guard = None;
        self.replace_child(None);
        for tmp_file in self.temp_session_files.drain(..) {
            let p = Path::new(&tmp_file);
            if p.is_file() && Some(tmp_file.as_str()) != self.parent_session_file.as_deref() {
                let _ = fs::remove_file(p);
            }
        }
    }
}

impl HarnessAdapter for OmpWorkerAdapter {
    fn harness_name(&self) -> &str {
        &self.harness_name
    }

    fn supports_steer(&self) -> bool {
        true
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
    }

    fn check_launch_preflight(&self) -> std::result::Result<(), WorkerError> {
        let Some(resolved_bin) = self.resolve_binary() else {
            return Err(WorkerError::Preflight(format!(
                "omp binary not found: {}",
                self.omp_bin
            )));
        };

        let env = scrub_child_environment(None);
        let raw_cmd = vec![resolved_bin, "--version".to_owned()];
        let cmd = self.cfg.harness_utility_command(&raw_cmd, None)?;
        let mut child = get_default_spawner()
            .spawn(
                &cmd,
                None,
                Some(&env),
                Stdio::null(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .map_err(|err| {
                WorkerError::Preflight(format!("failed to invoke omp --version: {err}"))
            })?;

        let stdout_handle = child.stdout.take().map(|mut s| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_handle = child.stderr.take().map(|mut s| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });

        let deadline = Instant::now() + Duration::from_secs_f64(PREFLIGHT_TIMEOUT_SECS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        terminate_child_process_group(&mut child, Duration::from_secs(1));
                        return Err(WorkerError::Preflight(
                            "omp --version timed out after 10s".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => {
                    terminate_child_process_group(&mut child, Duration::from_secs(1));
                    return Err(WorkerError::Preflight(format!(
                        "failed to invoke omp --version: {err}"
                    )));
                }
            }
        };

        let out_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let err_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if !status.success() {
            let err_txt = decode_utf8_lossy(&err_bytes).trim().to_owned();
            let out_txt = decode_utf8_lossy(&out_bytes).trim().to_owned();
            let combined = if !err_txt.is_empty() {
                err_txt
            } else {
                out_txt
            };
            let detail = combined
                .lines()
                .last()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "exit code {}",
                        status
                            .code()
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "unknown".to_owned())
                    )
                });
            return Err(WorkerError::Preflight(format!(
                "omp --version failed: {detail}"
            )));
        }
        Ok(())
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
        if self.resolve_binary().is_none() {
            return TurnResult::failed(
                format!("omp binary not found: {}", self.omp_bin),
                ctx.make_binding(""),
            );
        }

        let bound_sid = ctx.bound_session_id();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let effective_perm = ctx.effective_permission.clone();
        let working_dir = ctx.working_dir.clone();
        let model_hint = ctx.model_hint();
        let effort_hint = ctx.reasoning_effort_hint();
        let pool_effort_key = ctx.pool_effort_key();
        let pool = self.warm_pool.clone();

        let aborted_event = Arc::new(AtomicBool::new(false));
        let mut guard = ExecuteTurnGuard {
            adapter: self,
            ctx,
            abort_key: self.next_abort_key("", &ctx.attempt_id),
            aborted_event: Arc::clone(&aborted_event),
            pool: pool.clone(),
            effective_perm: effective_perm.clone(),
            working_dir: working_dir.clone(),
            model_hint: model_hint.clone(),
            effort_hint: pool_effort_key.clone(),
            child_opt: None,
            session_id: bound_sid.clone(),
            outcome: TurnState::Failed,
            cancelled_or_aborted: false,
            pool_key: None,
            _agent_turn_guard: None,
        };

        let child = if let Some(ref p) = pool {
            guard.pool_key = Some(WarmSessionPool::<OmpRpcProcess>::make_key_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &effective_perm,
                &working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
            ));
            match p.acquire_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &effective_perm,
                &working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
                |_sid, _perm, wdir, model, _effort| {
                    self.spawn_rpc(
                        ctx,
                        wdir,
                        model,
                        effort_hint.as_deref(),
                        false,
                        active_slot_home.as_deref(),
                    )
                    .map_err(|e| WorkerError::Transient(e.to_string()))
                },
            ) {
                Ok(c) => c,
                Err(err) => {
                    guard.cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("omp adapter error: {err}"),
                        ctx.make_binding(&guard.session_id),
                    );
                }
            }
        } else {
            match self.spawn_rpc(
                ctx,
                &working_dir,
                model_hint.as_deref(),
                effort_hint.as_deref(),
                false,
                active_slot_home.as_deref(),
            ) {
                Ok(c) => c,
                Err(err) => {
                    guard.cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("omp adapter error: {err}"),
                        ctx.make_binding(&guard.session_id),
                    );
                }
            }
        };

        guard.child_opt = Some(child.clone());
        guard._agent_turn_guard = child.agent_session().map(|s| {
            s.activate_turn(ActiveAgentTurn::from_turn_context(ctx, false))
        });

        let child_for_abort = child.clone();
        let aborted_for_cb = Arc::clone(&aborted_event);
        let abort_cb: AbortCallback = Arc::new(move || {
            aborted_for_cb.store(true, Ordering::Release);
            child_for_abort.close();
        });
        self.register_abort(
            guard.abort_key.clone(),
            ctx.account_slot_id.as_deref(),
            Arc::clone(&abort_cb),
        );
        ctx.set_abort_handler(Some(abort_cb));

        let ctx_for_frame = ctx.clone();
        child.set_frame_callback(Some(Arc::new(move |line: &str| {
            ctx_for_frame.emit_frames(&[line.to_owned()]);
        })));

        // -----------------------------------------------------------------
        // Pre-flight (strictly BEFORE enter_running() and prompt delivery)
        // -----------------------------------------------------------------
        if !bound_sid.is_empty() {
            if child.active_session_id().as_deref() == Some(bound_sid.as_str()) {
                guard.session_id = bound_sid.clone();
            } else {
                match self.switch_to_session(&child, &bound_sid, active_slot_home.as_deref()) {
                    Ok((resumed_sid, resumed_file)) => {
                        guard.session_id = resumed_sid;
                        child.set_active_session_id(Some(guard.session_id.clone()));
                        if !resumed_file.is_empty() {
                            child.set_active_session_file(Some(resumed_file));
                        }
                    }
                    Err(err) => {
                        guard.cancelled_or_aborted = true;
                        let err_str = err.to_string();
                        Self::report_slot_error_if_needed(ctx, &err_str);
                        if err.downcast_ref::<OmpRpcError>().is_some() {
                            if !is_rate_limit_error(&err_str) && is_missing_session_error(&err_str) {
                                guard.outcome = TurnState::SessionLost;
                                return TurnResult::session_lost(
                                    err_str,
                                    ctx.make_binding(&bound_sid),
                                );
                            }
                            return TurnResult::failed(
                                format!("omp switch_session failed: {err_str}"),
                                ctx.make_binding(&bound_sid),
                            );
                        }
                        return TurnResult::failed(
                            format!("omp switch_session error: {err_str}"),
                            ctx.make_binding(&bound_sid),
                        );
                    }
                }
            }
        } else {
            let timeout = Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS);
            let rpc_cmd = if child.active_session_id().is_some() {
                "new_session"
            } else {
                "get_state"
            };
            let data = match child.rpc(rpc_cmd, None, timeout) {
                Ok(d) => d,
                Err(err) => {
                    guard.cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("omp adapter error: {err}"),
                        ctx.make_binding(&guard.session_id),
                    );
                }
            };
            let (sid, sfile) = extract_session_identity(&data);
            let chosen_sid = if !sid.is_empty() { sid } else { sfile.clone() };
            if chosen_sid.is_empty() {
                guard.cancelled_or_aborted = true;
                return TurnResult::failed(
                    "omp get_state/new_session response missing sessionId",
                    ctx.make_binding(""),
                );
            }
            guard.session_id = chosen_sid;
            child.set_active_session_id(Some(guard.session_id.clone()));
            if !sfile.is_empty() {
                child.set_active_session_file(Some(sfile));
            }
            ctx.bind_session(&guard.session_id);
        }

        if aborted_event.load(Ordering::Acquire) {
            guard.cancelled_or_aborted = true;
            return TurnResult::failed(
                "Execution aborted during pre-flight",
                ctx.make_binding(&guard.session_id),
            );
        }

        // -----------------------------------------------------------------
        // Mandatory seq=0 barrier BEFORE delivering any turn prompt
        // -----------------------------------------------------------------
        match ctx.enter_running() {
            Ok(true) => {}
            Ok(false) => {
                guard.cancelled_or_aborted = true;
                guard.outcome = TurnState::Cancelled;
                return TurnResult::cancelled(
                    "Turn cancelled or aborted before execution",
                    ctx.make_binding(&guard.session_id),
                );
            }
            Err(err) => {
                guard.cancelled_or_aborted = true;
                return TurnResult::failed(
                    format!("omp adapter error: {err}"),
                    ctx.make_binding(&guard.session_id),
                );
            }
        }

        let prompt = ctx.build_prompt();
        match self.run_prompt_loop(&child, ctx, &prompt, &aborted_event, true, None, "prompt") {
            Ok(loop_out) => {
                if loop_out.state == TurnState::Failed {
                    Self::report_slot_error_if_needed(ctx, &loop_out.summary);
                }
                let harness_binding = ctx.make_binding(&guard.session_id);
                guard.outcome = loop_out.state;
                guard.cancelled_or_aborted = loop_out.cancelled_or_aborted;
                TurnResult {
                    state: loop_out.state,
                    final_text: loop_out.final_text,
                    summary: loop_out.summary,
                    harness_binding,
                }
            }
            Err(err) => {
                guard.cancelled_or_aborted = true;
                let err_str = err.to_string();
                Self::report_slot_error_if_needed(ctx, &err_str);
                TurnResult::failed(
                    format!("omp adapter error: {err_str}"),
                    ctx.make_binding(&guard.session_id),
                )
            }
        }
    }

    fn execute_btw(&self, ctx: &TurnContext, _btw: &BtwRequest) -> TurnResult {
        if self.resolve_binary().is_none() {
            return TurnResult::failed(
                format!("omp binary not found: {}", self.omp_bin),
                ctx.make_binding(""),
            );
        }

        let bound_sid = ctx.bound_session_id();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let working_dir = ctx.working_dir.clone();
        let model_hint = ctx.model_hint();
        let effort_hint = ctx.reasoning_effort_hint();
        let btw_prompt = ctx.build_btw_prompt();

        let aborted_event = Arc::new(AtomicBool::new(false));
        let child_ref: Arc<Mutex<Option<OmpRpcProcess>>> = Arc::new(Mutex::new(None));
        let mut guard = ExecuteBtwGuard {
            adapter: self,
            ctx,
            abort_key: self.next_abort_key("btw", &ctx.attempt_id),
            child_ref: Arc::clone(&child_ref),
            temp_session_files: Vec::new(),
            parent_session_file: None,
            agent_turn_guard: None,
        };

        let aborted_for_cb = Arc::clone(&aborted_event);
        let child_for_abort = Arc::clone(&child_ref);
        let abort_cb: AbortCallback = Arc::new(move || {
            aborted_for_cb.store(true, Ordering::Release);
            let cur = lock_unpoisoned(&child_for_abort).clone();
            if let Some(c) = cur {
                c.close();
            }
        });
        self.register_abort(
            guard.abort_key.clone(),
            ctx.account_slot_id.as_deref(),
            Arc::clone(&abort_cb),
        );
        ctx.set_abort_handler(Some(abort_cb));

        let mut loaded_parent = false;
        if !bound_sid.is_empty() {
            let cand = match self.spawn_rpc(
                ctx,
                &working_dir,
                model_hint.as_deref(),
                effort_hint.as_deref(),
                false,
                active_slot_home.as_deref(),
            ) {
                Ok(c) => c,
                Err(err) => {
                    return TurnResult::failed(
                        format!("omp btw error: {err}"),
                        ctx.make_binding(""),
                    );
                }
            };
            guard.replace_child(Some(cand.clone()));
            match self.switch_to_session(&cand, &bound_sid, active_slot_home.as_deref()) {
                Ok((_, parent_sfile)) => {
                    guard.parent_session_file = (!parent_sfile.is_empty()).then_some(parent_sfile);
                    loaded_parent = true;
                }
                Err(_) => {
                    // Never trigger session_lost on /btw; fall back to stateless --no-session
                    // unless the attempt has already been aborted.
                    guard.replace_child(None);
                    if aborted_event.load(Ordering::Acquire) {
                        return TurnResult::failed("BTW execution aborted", ctx.make_binding(""));
                    }
                    loaded_parent = false;
                }
            }
        }

        if !loaded_parent {
            let ephem = match self.spawn_rpc(
                ctx,
                &working_dir,
                model_hint.as_deref(),
                effort_hint.as_deref(),
                true,
                active_slot_home.as_deref(),
            ) {
                Ok(c) => c,
                Err(err) => {
                    return TurnResult::failed(
                        format!("omp btw error: {err}"),
                        ctx.make_binding(""),
                    );
                }
            };
            guard.replace_child(Some(ephem));
        }

        if aborted_event.load(Ordering::Acquire) {
            return TurnResult::failed(
                "BTW execution aborted during pre-flight",
                ctx.make_binding(""),
            );
        }

        match ctx.enter_running() {
            Ok(true) => {}
            Ok(false) => {
                return TurnResult::cancelled(
                    "BTW cancelled or aborted before execution",
                    ctx.make_binding(""),
                );
            }
            Err(err) => {
                return TurnResult::failed(format!("omp btw error: {err}"), ctx.make_binding(""));
            }
        }

        let mut cur_child = match lock_unpoisoned(&child_ref).clone() {
            Some(c) => c,
            None => {
                return TurnResult::failed(
                    "omp btw error: child missing",
                    ctx.make_binding(""),
                );
            }
        };

        if loaded_parent {
            match self.run_prompt_loop(
                &cur_child,
                ctx,
                &btw_prompt,
                &aborted_event,
                false,
                None,
                "btw",
            ) {
                Ok(loop_out) => {
                    return TurnResult {
                        state: loop_out.state,
                        final_text: loop_out.final_text,
                        summary: loop_out.summary,
                        harness_binding: ctx.make_binding(""),
                    };
                }
                Err(err) => {
                    let is_unsupported = err.downcast_ref::<OmpRpcError>().is_some_and(|e| {
                        e.command == "btw" && e.code.as_deref() == Some("UNSUPPORTED")
                    });
                    if !is_unsupported {
                        return TurnResult::failed(
                            format!("omp btw failed: {err}"),
                            ctx.make_binding(""),
                        );
                    }
                }
            }

            if aborted_event.load(Ordering::Acquire) {
                return TurnResult::failed("BTW execution aborted", ctx.make_binding(""));
            }

            // Fallback 1: fork the loaded session into a temporary file, run prompt, delete on exit.
            let fork_res = (|| -> Result<PromptLoopOutcome> {
                let timeout = Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS);
                let fork_data = cur_child.rpc("fork", None, timeout)?;
                let (_, fork_file) = extract_session_identity(&fork_data);
                if !fork_file.is_empty()
                    && Some(fork_file.as_str()) != guard.parent_session_file.as_deref()
                {
                    guard.temp_session_files.push(fork_file);
                }
                self.run_prompt_loop(
                    &cur_child,
                    ctx,
                    &btw_prompt,
                    &aborted_event,
                    false,
                    None,
                    "prompt",
                )
            })();

            match fork_res {
                Ok(loop_out) => {
                    return TurnResult {
                        state: loop_out.state,
                        final_text: loop_out.final_text,
                        summary: loop_out.summary,
                        harness_binding: ctx.make_binding(""),
                    };
                }
                Err(_) => {
                    if aborted_event.load(Ordering::Acquire) {
                        return TurnResult::failed("BTW execution aborted", ctx.make_binding(""));
                    }
                    // Fallback 2: spawn stateless --no-session child.
                    let ephem = match self.spawn_rpc(
                        ctx,
                        &working_dir,
                        model_hint.as_deref(),
                        effort_hint.as_deref(),
                        true,
                        active_slot_home.as_deref(),
                    ) {
                        Ok(c) => c,
                        Err(err) => {
                            return TurnResult::failed(
                                format!("omp btw error: {err}"),
                                ctx.make_binding(""),
                            );
                        }
                    };
                    guard.replace_child(Some(ephem.clone()));
                    cur_child = ephem;
                }
            }
        }

        match self.run_prompt_loop(
            &cur_child,
            ctx,
            &btw_prompt,
            &aborted_event,
            false,
            None,
            "prompt",
        ) {
            Ok(loop_out) => {
                if loop_out.state == TurnState::Failed {
                    Self::report_slot_error_if_needed(ctx, &loop_out.summary);
                }
                TurnResult {
                    state: loop_out.state,
                    final_text: loop_out.final_text,
                    summary: loop_out.summary,
                    harness_binding: ctx.make_binding(""),
                }
            }
            Err(err) => {
                let err_str = err.to_string();
                Self::report_slot_error_if_needed(ctx, &err_str);
                TurnResult::failed(format!("omp btw error: {err_str}"), ctx.make_binding(""))
            }
        }
    }

    fn abort_execution(&self) {
        let callbacks: Vec<AbortCallback> = lock_unpoisoned(&self.active_aborts)
            .values()
            .map(|(_, cb)| Arc::clone(cb))
            .collect();
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn shutdown(&self) {
        if let Some(pool) = &self.warm_pool {
            pool.close();
        }
    }

    fn build_login_command(
        &self,
        slot_home: &Path,
    ) -> std::result::Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("omp binary not found: {}", self.omp_bin))
        })?;
        let mut cmd = vec![resolved_bin];
        if let Ok(raw_args) = std::env::var("CHOBITS_OMP_LOGIN_ARGS")
            && !raw_args.trim().is_empty()
        {
            cmd.extend(raw_args.split_whitespace().map(str::to_owned));
        } else {
            cmd.push("login".to_owned());
        }
        let home_str = slot_home.to_string_lossy().into_owned();
        let mut env = HashMap::new();
        env.insert("HOME".to_owned(), home_str.clone());
        env.insert("OMP_HOME".to_owned(), home_str);
        Ok((cmd, env))
    }

    fn authenticate_with_api_key(
        &self,
        slot_home: &Path,
        api_key: &str,
        provider: Option<&str>,
    ) -> std::result::Result<(), WorkerError> {
        use std::os::unix::fs::PermissionsExt;
        let trimmed = api_key.trim();
        if trimmed.is_empty()
            || trimmed.len() > 4096
            || trimmed.chars().any(|c| c.is_ascii_control())
        {
            return Err(WorkerError::Config("Invalid API key format".to_owned()));
        }
        let prov = match provider.map(|p| p.trim().to_ascii_lowercase()).as_deref() {
            Some("anthropic" | "claude") => "anthropic",
            Some("google" | "gemini") => "google",
            Some("openai") => "openai",
            Some(other) if !other.is_empty() => {
                return Err(WorkerError::Config(format!(
                    "Unsupported Oh My Pi API key provider: {other}"
                )));
            }
            _ => {
                if trimmed.starts_with("sk-ant-") {
                    "anthropic"
                } else if trimmed.starts_with("AIza") {
                    "google"
                } else {
                    "openai"
                }
            }
        };
        let payload = serde_json::json!({
            prov: {
                "type": "api_key",
                "key": trimmed,
            }
        });
        let serialized = serde_json::to_string_pretty(&payload)
            .map_err(|e| WorkerError::Config(format!("Failed serializing auth.json: {e}")))?;

        let agent_dir = slot_home.join(".omp").join("agent");
        fs::create_dir_all(&agent_dir).map_err(|e| {
            WorkerError::Config(format!("Failed creating omp agent auth dir: {e}"))
        })?;
        let _ = fs::set_permissions(&agent_dir, fs::Permissions::from_mode(0o700));
        let target = agent_dir.join("auth.json");
        fs::write(&target, &serialized).map_err(|e| {
            WorkerError::Config(format!("Failed writing omp credential file: {e}"))
        })?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).map_err(|e| {
            WorkerError::Config(format!("Failed setting 0600 on omp credential file: {e}"))
        })?;
        Ok(())
    }

    fn verify_and_inspect_slot(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> std::result::Result<InspectedSlotAuth, WorkerError> {
        if !slot_home_has_credentials(slot_home) {
            return Err(WorkerError::Preflight(
                "omp login verification failed: no credentials found in slot home".to_owned(),
            ));
        }
        let fp = hash_slot_home_contents(slot_home, "omp")
            .unwrap_or_else(|| sha256_hex(&format!("omp:slot:{slot_id}")));
        let (suggested_label, balance) = inspect_omp_auth_metadata(slot_home, slot_id);
        Ok(InspectedSlotAuth {
            account_fingerprint: fp,
            suggested_label,
            balance,
        })
    }

    fn discover_models(&self, slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        let Some(resolved_bin) = self.resolve_binary() else {
            return Vec::new();
        };
        let raw_cmd = vec![resolved_bin, "models".to_owned(), "--json".to_owned()];
        let mut env = scrub_child_environment(None);
        let (launch_cmd, cwd) = if let Some(home) = slot_home {
            let Ok(cmd) = self.cfg.harness_utility_command(&raw_cmd, Some(home)) else {
                return Vec::new();
            };
            let home_str = home.to_string_lossy().into_owned();
            env.insert("HOME".to_owned(), home_str.clone());
            env.insert("OMP_HOME".to_owned(), home_str);
            let agent_dir = home.join(".omp").join("agent");
            if agent_dir.is_dir() {
                let agent_dir_str = agent_dir.to_string_lossy().into_owned();
                env.insert("OMP_CODING_AGENT_DIR".to_owned(), agent_dir_str.clone());
                env.insert("PI_CODING_AGENT_DIR".to_owned(), agent_dir_str);
            }
            let auth_file = agent_dir.join("auth.json");
            if let Ok(raw_auth) = fs::read_to_string(&auth_file)
                && let Ok(Value::Object(auth_map)) = serde_json::from_str::<Value>(&raw_auth)
            {
                for (prov, env_key) in [
                    ("anthropic", "ANTHROPIC_API_KEY"),
                    ("openai", "OPENAI_API_KEY"),
                    ("google", "GEMINI_API_KEY"),
                ] {
                    if let Some(k) = auth_map
                        .get(prov)
                        .and_then(|v| v.get("key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        env.insert(env_key.to_owned(), k.to_owned());
                    }
                }
            }
            (cmd, Some(home))
        } else {
            let readable_home = env
                .get("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_dir() && fs::read_dir(p).is_ok())
                .or_else(|| {
                    self.cfg
                        .state_dir
                        .as_deref()
                        .map(PathBuf::from)
                        .filter(|p| p.is_dir() && fs::read_dir(p).is_ok())
                })
                .unwrap_or_else(std::env::temp_dir);
            env.insert(
                "HOME".to_owned(),
                readable_home.to_string_lossy().into_owned(),
            );
            let Ok(cmd) = self.cfg.harness_utility_command(&raw_cmd, None) else {
                return Vec::new();
            };
            (cmd, None)
        };
        let Ok(mut child) = get_default_spawner().spawn(
            &launch_cmd,
            cwd,
            Some(&env),
            Stdio::null(),
            Stdio::piped(),
            Stdio::null(),
        ) else {
            return Vec::new();
        };
        let stdout_handle = child.stdout.take().map(|mut s| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });
        let deadline = Instant::now() + Duration::from_secs(12);
        let ok = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.success(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        terminate_child_process_group(&mut child, Duration::from_millis(300));
                        return Vec::new();
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    terminate_child_process_group(&mut child, Duration::from_millis(300));
                    return Vec::new();
                }
            }
        };
        if !ok {
            return Vec::new();
        }
        let out_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        parse_omp_models_json(&decode_utf8_lossy(&out_bytes))
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> std::result::Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
        if let Some(pool) = &self.warm_pool {
            pool.evict_slot(slot_id);
        }
        let callbacks: Vec<AbortCallback> = lock_unpoisoned(&self.active_aborts)
            .values()
            .filter(|(s, _)| s.as_deref() == Some(slot_id))
            .map(|(_, cb)| Arc::clone(cb))
            .collect();
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }
}

fn inspect_omp_auth_metadata(
    slot_home: &Path,
    slot_id: &str,
) -> (Option<String>, SlotBalanceReport) {
    let auth_file = slot_home.join(".omp").join("agent").join("auth.json");
    let Ok(raw) = fs::read_to_string(&auth_file) else {
        return (None, SlotBalanceReport::unmeasured_ready(slot_id));
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return (None, SlotBalanceReport::unmeasured_ready(slot_id));
    };

    let mut providers: Vec<String> = Vec::new();
    let mut api_key_providers: Vec<String> = Vec::new();
    let mut first_email: Option<String> = None;
    let mut anthropic_oauth_token: Option<String> = None;

    for (prov, val) in &map {
        let prov_clean = prov.trim();
        if prov_clean.is_empty() {
            continue;
        }
        providers.push(prov_clean.to_owned());
        let Some(entry) = val.as_object() else {
            continue;
        };
        if first_email.is_none()
            && let Some(em) = entry
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            first_email = Some(em.to_owned());
        }
        let kind = entry
            .get("type")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let has_key = entry
            .get("key")
            .or_else(|| entry.get("apiKey"))
            .or_else(|| entry.get("api_key"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if kind == "api_key" || has_key {
            api_key_providers.push(prov_clean.to_owned());
        }
        if prov_clean.eq_ignore_ascii_case("anthropic")
            && let Some(tok) = entry
                .get("access")
                .or_else(|| entry.get("access_token"))
                .or_else(|| entry.get("accessToken"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            anthropic_oauth_token = Some(tok.to_owned());
        }
    }
    providers.sort();
    api_key_providers.sort();

    let suggested_label = if let Some(email) = first_email {
        Some(chobits_core::mask_email_or_label(&email))
    } else if api_key_providers.len() == 1 && providers.len() == 1 {
        let p = api_key_providers[0].to_ascii_lowercase();
        Some(match p.as_str() {
            "anthropic" | "claude" => "Anthropic API Key".to_owned(),
            "openai" => "OpenAI API Key".to_owned(),
            "google" | "gemini" => "Google API Key".to_owned(),
            _ => format!("{} API Key", api_key_providers[0]),
        })
    } else if !providers.is_empty() {
        Some(providers.join(", "))
    } else {
        None
    };

    let balance = if let Some(tok) = anthropic_oauth_token.as_deref()
        && let Some(rep) = chobits_core::probe_anthropic_oauth_usage(tok, slot_id)
    {
        rep
    } else if !api_key_providers.is_empty() {
        SlotBalanceReport {
            slot_id: slot_id.to_owned(),
            remaining_pct: 100.0,
            reset_at: None,
            health: chobits_core::SlotHealth::Ready,
            quota_hint: Some(format!(
                "{} API key (pay-as-you-go)",
                api_key_providers.join(", ")
            )),
            measured: false,
        }
    } else {
        SlotBalanceReport::unmeasured_ready(slot_id)
    };

    (suggested_label, balance)
}

// ---------------------------------------------------------------------------
// Tests (ported from `workers/test_worker_omp.py`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::checkpoint::CheckpointerOptions;
    use chobits_core::client::WorkerApi;
    use chobits_core::{
        BtwWorkerWrapper, CheckpointResponse, ClaimTurnRequest, ClaimedTurn, HarnessBinding,
        InputSnapshot, Payload, TurnSteerDirective, execute_claimed_attempt,
        load_worker_config_from_env,
    };
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    fn sample_claimed_turn(
        attempt_id: &str,
        session_id: &str,
        permission: &str,
        metadata: Value,
        text: &str,
    ) -> ClaimedTurn {
        let conv_addr = "pi@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let mut meta_obj = metadata.as_object().cloned().unwrap_or_default();
        let perm = meta_obj
            .get("permission")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default" && *s != "inherit")
            .unwrap_or("full-access")
            .to_owned();
        meta_obj.insert("permission".to_owned(), json!(perm));
        ClaimedTurn {
            turn_id: "t-omp-1".to_owned(),
            attempt_id: attempt_id.to_owned(),
            conversation_address: conv_addr.to_owned(),
            workspace_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            thread: chobits_core::ThreadRef::new("laptop", "th-omp"),
            wake_id: "42140c51-9d1a-4bb7-b834-71240f670259".to_owned(),
            input_snapshot: InputSnapshot {
                from: "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                revision: 1,
                payload: Payload {
                    text: text.to_owned(),
                    model: Some("claude-sonnet-4-5".to_owned()),
                    harness: Some("omp".to_owned()),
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
                harness: "omp".to_owned(),
                worker_id: String::new(),
                permission: permission.to_owned(),
            },
            agent_token: String::new(),
            lease_expires_at: "2026-12-17T12:00:00Z".to_owned(),
            account_slot_id: None,
            harness_config: None,
            secret_leases: Default::default(),
        }
    }

    struct RecordingApi {
        mu: Mutex<RecordingState>,
    }

    struct RecordingState {
        checkpoints: Vec<Value>,
        next_steers: Vec<TurnSteerDirective>,
        cancel_on_seq: Option<u64>,
    }

    impl RecordingApi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                mu: Mutex::new(RecordingState {
                    checkpoints: Vec::new(),
                    next_steers: Vec::new(),
                    cancel_on_seq: None,
                }),
            })
        }

        fn clear(&self) {
            let mut st = lock_unpoisoned(&self.mu);
            st.checkpoints.clear();
            st.cancel_on_seq = None;
            st.next_steers.clear();
        }

        fn set_steers(&self, steers: Vec<TurnSteerDirective>) {
            lock_unpoisoned(&self.mu).next_steers = steers;
        }

        fn set_cancel_on_seq(&self, seq: Option<u64>) {
            lock_unpoisoned(&self.mu).cancel_on_seq = seq;
        }

        fn checkpoints(&self) -> Vec<Value> {
            lock_unpoisoned(&self.mu).checkpoints.clone()
        }
    }

    impl WorkerApi for RecordingApi {
        fn claim(&self, _req: &ClaimTurnRequest) -> std::result::Result<Option<ClaimedTurn>, WorkerError> {
            Ok(None)
        }

        fn checkpoint(
            &self,
            attempt_id: &str,
            raw_body: &[u8],
        ) -> std::result::Result<CheckpointResponse, WorkerError> {
            let body: Value = serde_json::from_slice(raw_body)
                .map_err(|e| WorkerError::Protocol(e.to_string()))?;
            let seq = body["checkpoint_seq"].as_u64().unwrap_or(0);
            let state = body["state"].as_str().unwrap_or("running").to_owned();
            let (steers, cancel_req) = {
                let mut st = lock_unpoisoned(&self.mu);
                st.checkpoints.push(body);
                let s = std::mem::take(&mut st.next_steers);
                let c = st.cancel_on_seq.is_some_and(|target| seq >= target);
                (s, c)
            };
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                turn_id: "t-omp-1".to_owned(),
                state,
                last_checkpoint_seq: seq,
                lease_expires_at: "2026-12-17T12:05:00Z".to_owned(),
                cancel_requested: cancel_req,
                cancel_reason: cancel_req.then(|| "User cancelled".to_owned()),
                steers,
            })
        }
    }

    fn write_fake_omp(
        dir: &Path,
        name: &str,
        mode: &str,
        log_path: Option<&Path>,
        fork_file: Option<&Path>,
    ) -> PathBuf {
        let log_lit = serde_json::to_string(
            &log_path.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        )
        .unwrap();
        let mode_lit = serde_json::to_string(mode).unwrap();
        let fork_lit = serde_json::to_string(
            &fork_file.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        )
        .unwrap();

        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        let script = format!(
            r#"{py_shebang}
import json
import os
import pathlib
import sys

args = sys.argv[1:]
if args == ["--version"]:
    print("fake-omp 1.0.0", flush=True)
    sys.exit(0)

mode = {mode_lit}
log_path = {log_lit}
fork_file = {fork_lit}
pid = os.getpid()
active_sid = f"omp-sid-{{pid}}"

def record(ev):
    if not log_path:
        return
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({{"pid": pid, "args": args, **ev}}) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    cmd = msg.get("type")
    req_id = msg.get("id")
    record({{"cmd": cmd, "msg": msg, "env_proxy_tok": os.environ.get("CHOBITS_AUTH_PROXY_TOKEN"), "env_sentinel": os.environ.get("CHOBITS_TEST_SENTINEL")}})

    if cmd == "extension_ui_response":
        continue
    if cmd == "get_state":
        send({{"id": req_id, "type": "response", "command": "get_state", "success": True, "data": {{"sessionId": active_sid}}}})
    elif cmd == "new_session":
        active_sid = f"omp-sid-new-{{pid}}"
        send({{"id": req_id, "type": "response", "command": "new_session", "success": True, "data": {{"sessionId": active_sid}}}})
    elif cmd == "switch_session":
        target = msg.get("sessionId") or msg.get("sessionPath") or ""
        if mode == "missing_session":
            send({{"id": req_id, "type": "response", "command": "switch_session", "success": False, "error": f"Session not found: {{target}}"}})
        else:
            active_sid = target
            send({{"id": req_id, "type": "response", "command": "switch_session", "success": True, "data": {{"sessionId": active_sid, "sessionFile": f"/tmp/parent-{{active_sid}}.jsonl"}}}})
    elif cmd == "fork":
        if fork_file:
            pathlib.Path(fork_file).write_text("{{}}\n", encoding="utf-8")
        send({{"id": req_id, "type": "response", "command": "fork", "success": True, "data": {{"sessionId": "omp-fork-1", "sessionFile": fork_file}}}})
    elif cmd == "btw":
        if mode == "btw_unsupported":
            send({{"id": req_id, "type": "response", "command": "btw", "success": False, "error": "Unknown command: btw"}})
        elif mode == "btw_record_v19":
            running_rec = {{"id": "rec-1", "leafId": "leaf-1", "question": msg.get("question", ""), "answer": "", "status": "running", "createdAt": 1, "updatedAt": 1}}
            send({{"type": "btw_record", "record": running_rec}})
            send({{"id": req_id, "type": "response", "command": "btw", "success": True, "data": running_rec}})
            send({{"type": "btw_delta", "recordId": "rec-1", "delta": "OMP v19 "}})
            done_rec = dict(running_rec, answer=f"OMP v19 BTW RECORD on {{active_sid}}", status="complete", updatedAt=2)
            send({{"type": "btw_record", "record": done_rec}})
        else:
            send({{"id": req_id, "type": "response", "command": "btw", "success": True, "data": {{}}}})
            send({{"type": "btw_delta", "delta": "Native "}})
            send({{"type": "btw_end", "answer": f"Native BTW on {{active_sid}}"}})
    elif cmd == "prompt":
        if mode == "ui_request":
            send({{"type": "extension_ui_request", "id": "ui-1", "method": "confirm", "title": "Proceed?"}})
        if mode == "wait_for_steer":
            send({{"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {{"disposition": "started"}}}})
            steers = []
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({{"cmd": smsg.get("type"), "msg": smsg}})
                if smsg.get("type") == "steer":
                    steers.append(smsg.get("message", ""))
                    if len(steers) >= 2:
                        break
            send({{"type": "agent_end", "messages": [{{"role": "assistant", "content": [{{"type": "text", "text": "steered:" + "|".join(steers)}}]}}]}})
        elif mode == "wait_for_cancel":
            send({{"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {{"disposition": "started"}}}})
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({{"cmd": smsg.get("type"), "msg": smsg}})
                if smsg.get("type") == "abort":
                    send({{"id": smsg.get("id"), "type": "response", "command": "abort", "success": True, "data": {{}}}})
                    send({{"type": "agent_end", "status": "aborted", "messages": []}})
                    break
        else:
            send({{"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {{"disposition": "started"}}}})
            send({{"type": "tool_execution_start", "toolCallId": "tc-1", "toolName": "read", "args": {{"path": "README.md"}}}})
            send({{"type": "tool_execution_end", "toolCallId": "tc-1", "toolName": "read", "isError": False, "durationMs": 17}})
            send({{"type": "message_update", "assistantMessageEvent": {{"type": "thinking_delta", "delta": "Checking files"}}}})
            send({{"type": "message_update", "assistantMessageEvent": {{"type": "text_delta", "delta": "OMP "}}}})
            send({{"type": "message_end", "message": {{"role": "assistant", "content": [{{"type": "text", "text": f"OMP reply on {{active_sid}}"}}]}}}})
            send({{"type": "agent_end", "messages": [{{"role": "assistant", "content": [{{"type": "text", "text": f"OMP reply on {{active_sid}}"}}]}}]}})
"#
        );
        let path = dir.join(name);
        {
            let mut fh = fs::File::create(&path).unwrap();
            fh.write_all(script.as_bytes()).unwrap();
            fh.sync_all().unwrap();
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn read_log(log_path: &Path) -> Vec<Value> {
        let Ok(raw) = fs::read_to_string(log_path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn helpers_and_event_translation() {
        assert_eq!(normalize_omp_effort(None), None);
        assert_eq!(normalize_omp_effort(Some("   ")), None);
        assert_eq!(normalize_omp_effort(Some("none")).as_deref(), Some("off"));
        assert_eq!(normalize_omp_effort(Some("XHigh")).as_deref(), Some("xhigh"));
        assert_eq!(normalize_omp_effort(Some("--turbo")), None);

        assert!(is_missing_session_error("Session not found: abc"));
        assert!(is_missing_session_error("ENOENT opening session"));
        assert!(!is_missing_session_error("Session not found timed out"));
        assert!(!is_missing_session_error("permission denied"));

        assert!(is_unsupported_command_error("Unknown command: btw"));
        assert!(is_unsupported_command_error("Unsupported type"));
        assert!(!is_unsupported_command_error("internal server error"));

        let err = OmpRpcError::new("btw", "Unknown command", Some("UNSUPPORTED".to_owned()));
        assert_eq!(err.to_string(), "btw (UNSUPPORTED): Unknown command");
        let err_nocode = OmpRpcError::new("get_state", "boom", None);
        assert_eq!(err_nocode.to_string(), "get_state: boom");

        let mut started = std::collections::HashMap::new();
        let mut meta = std::collections::HashMap::new();
        let ev_start = translate_omp_event(
            &json!({
                "type": "tool_execution_start",
                "toolCallId": "tc-42",
                "toolName": "bash",
                "args": {"command": "cargo test"}
            }),
            &mut started,
            &mut meta,
        )
        .unwrap();
        assert_eq!(ev_start.id.as_deref(), Some("omp-tc-42"));
        assert_eq!(ev_start.kind, "tool");
        assert_eq!(ev_start.status, "running");
        assert_eq!(ev_start.label, "bash");
        assert_eq!(ev_start.detail, "cargo test");

        let ev_end = translate_omp_event(
            &json!({
                "type": "tool_execution_end",
                "toolCallId": "tc-42",
                "isError": true,
                "durationMs": 23
            }),
            &mut started,
            &mut meta,
        )
        .unwrap();
        assert_eq!(ev_end.status, "error");
        assert_eq!(ev_end.label, "bash");
        assert_eq!(ev_end.detail, "cargo test");
        assert_eq!(ev_end.duration_ms, Some(23));

        let ev_think = translate_omp_event(
            &json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "thinking_delta", "delta": "pondering"}
            }),
            &mut started,
            &mut meta,
        )
        .unwrap();
        assert_eq!(ev_think.id.as_deref(), Some("omp-thinking"));
        assert_eq!(ev_think.kind, "thought");
        assert_eq!(ev_think.status, "running");

        let ev_resp = translate_omp_event(
            &json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "text": "hidden"},
                        {"type": "text", "text": "hello world"}
                    ]
                }
            }),
            &mut started,
            &mut meta,
        )
        .unwrap();
        assert_eq!(ev_resp.id.as_deref(), Some("omp-response"));
        assert_eq!(ev_resp.kind, "response");
        assert_eq!(ev_resp.status, "done");
        assert_eq!(ev_resp.detail, "hello world");
    }

    #[test]
    fn find_session_file_and_state_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("sub").join("deep");
        fs::create_dir_all(&nested).unwrap();
        let target = nested.join("2026-abc123.jsonl");
        fs::write(&target, "{}\n").unwrap();
        fs::write(nested.join("other.txt"), "abc123").unwrap();

        let found = find_session_file_in_dir(&tmp.path().to_string_lossy(), "abc123");
        assert_eq!(found, Some(target.to_string_lossy().into_owned()));
        assert_eq!(
            find_session_file_in_dir(&tmp.path().to_string_lossy(), "missing"),
            None
        );

        let dirs = default_omp_state_dirs("/tmp/omp-sess/../omp-sess");
        assert!(dirs.iter().any(|d| d == "/tmp/omp-sess"));
        assert_eq!(
            dirs.iter().filter(|d| *d == "/tmp/omp-sess").count(),
            1
        );
    }

    #[test]
    fn config_flags_and_preflight() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = write_fake_omp(tmp.path(), "fake-omp", "normal", None, None);
        let empty_env = HashMap::new();
        let cfg = load_worker_config_from_env("omp", None, &empty_env, tmp.path().to_path_buf())
            .unwrap();
        assert_eq!(cfg.harness_name, "omp");
        assert_eq!(cfg.worker_id, "chobits-omp");
        assert_eq!(
            cfg.harness_state_dirs,
            vec![expand_user("~/.omp").to_string_lossy().into_owned()]
        );

        let mut zero_cfg = cfg.clone();
        zero_cfg.max_warm_sessions = 0;
        let zero_adapter = OmpWorkerAdapter::new(
            zero_cfg,
            fake_bin.to_string_lossy().into_owned(),
            None,
        );
        assert!(zero_adapter.warm_pool().is_none());
        zero_adapter.shutdown();

        let adapter = OmpWorkerAdapter::new(
            cfg.clone(),
            fake_bin.to_string_lossy().into_owned(),
            Some(tmp.path().join("sess").to_string_lossy().into_owned()),
        );
        assert!(adapter.warm_pool().is_some());
        assert!(adapter.supports_steer());
        assert!(adapter.supports_per_attempt_abort());
        adapter.check_launch_preflight().unwrap();
        adapter.shutdown();

        let missing = OmpWorkerAdapter::new(
            cfg,
            tmp.path().join("missing-omp").to_string_lossy().into_owned(),
            None,
        );
        assert!(matches!(
            missing.check_launch_preflight(),
            Err(WorkerError::Preflight(_))
        ));
    }

    #[test]
    fn normal_turn_resume_status_ui_request_and_session_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("omp-events.jsonl");
        let fake_ui = write_fake_omp(tmp.path(), "fake-omp-ui", "ui_request", Some(&log_path), None);
        let fake_lost =
            write_fake_omp(tmp.path(), "fake-omp-lost", "missing_session", Some(&log_path), None);

        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(180),
            None,
            false,
        ));

        let mut cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
        cfg.worker_id = "w-omp".to_owned();
        let ws_root = tmp.path().join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = tmp.path().join("fake-bwrap-passthrough");
        if !fake_bwrap.exists() {
            fs::write(
                &fake_bwrap,
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        }
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        cfg.heartbeat_interval_ms = 200;
        let sess_dir = tmp.path().join("sess").to_string_lossy().into_owned();

        // 1. Fresh turn with extension_ui_request auto-cancel, tool status ABI, and env scrubbing.
        let mut source_env: HashMap<String, String> = std::env::vars().collect();
        source_env.insert(
            "CHOBITS_AUTH_PROXY_TOKEN".to_owned(),
            "secret-proxy-token".to_owned(),
        );
        source_env.insert("CHOBITS_TEST_SENTINEL".to_owned(), "keep-me".to_owned());
        let mut adapter_ui = OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_ui.to_string_lossy().into_owned(),
            Some(sess_dir.clone()),
            Some(Arc::clone(&pool)),
        );
        adapter_ui.test_source_env = Some(source_env);
        let adapter_ui = Arc::new(adapter_ui);
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "a-omp-1",
                "",
                "",
                json!({"permission": "workspace-write", "reasoning_effort": "high"}),
                "Inspect repo",
            ),
            adapter_ui,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints();
        assert_eq!(cps[0]["checkpoint_seq"], 0);
        assert_eq!(cps[0]["state"], "running");
        let terminal = cps.last().unwrap();
        assert_eq!(terminal["state"], "completed");
        let sid = terminal["harness_binding"]["session_id"].as_str().unwrap();
        assert!(sid.starts_with("omp-sid-"));
        assert!(
            terminal["final_text"]
                .as_str()
                .unwrap()
                .contains(&format!("OMP reply on {sid}"))
        );

        let has_read_done = cps.iter().any(|cp| {
            cp.get("status_events")
                .and_then(Value::as_array)
                .is_some_and(|evs| {
                    evs.iter().any(|ev| {
                        ev["label"] == "read" && ev["status"] == "done" && ev["durationMs"] == 17
                    })
                })
        });
        assert!(has_read_done);

        let evs = read_log(&log_path);
        assert!(evs.iter().any(|e| {
            e["cmd"] == "extension_ui_response" && e["msg"]["cancelled"] == json!(true)
        }));
        let prompt_ev = evs.iter().find(|e| e["cmd"] == "prompt").unwrap();
        assert!(prompt_ev["env_proxy_tok"].is_null());
        assert_eq!(prompt_ev["env_sentinel"], "keep-me");
        let args = prompt_ev["args"].as_array().unwrap();
        assert!(args.iter().any(|a| a == "--thinking"));
        assert!(args.iter().any(|a| a == "high"));
        assert_eq!(pool.len(), 1);

        // 2. Resume missing session -> commits session_lost at seq=0 (single checkpoint), not pooled.
        api.clear();
        let _ = fs::remove_file(&log_path);
        let adapter_lost = Arc::new(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_lost.to_string_lossy().into_owned(),
            Some(sess_dir),
            Some(Arc::clone(&pool)),
        ));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn("a-omp-lost", "omp-gone", "", json!({}), "Inspect repo"),
            adapter_lost,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps2 = api.checkpoints();
        assert_eq!(cps2.len(), 1);
        assert_eq!(cps2[0]["state"], "session_lost");
        assert_eq!(cps2[0]["lost_session_id"], "omp-gone");
        assert_eq!(pool.len(), 0);
        pool.close();
    }

    #[test]
    fn steer_and_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_steer =
            write_fake_omp(tmp.path(), "fake-omp-steer", "wait_for_steer", None, None);
        let fake_cancel =
            write_fake_omp(tmp.path(), "fake-omp-cancel", "wait_for_cancel", None, None);

        let api = RecordingApi::new();
        let mut cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
        cfg.worker_id = "w-omp".to_owned();
        let ws_root = tmp.path().join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = tmp.path().join("fake-bwrap-passthrough");
        if !fake_bwrap.exists() {
            fs::write(
                &fake_bwrap,
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        }
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        cfg.heartbeat_interval_ms = 80;
        let sess_dir = tmp.path().join("sess").to_string_lossy().into_owned();

        // Steer
        api.set_steers(vec![
            TurnSteerDirective {
                steer_seq: 1,
                id: "s1".to_owned(),
                post_seq: 1,
                instruction: "first".to_owned(),
                requested_by: "a".to_owned(),
                created_at: "x".to_owned(),
                input_snapshot: None,
            },
            TurnSteerDirective {
                steer_seq: 2,
                id: "s2".to_owned(),
                post_seq: 2,
                instruction: "second".to_owned(),
                requested_by: "a".to_owned(),
                created_at: "x".to_owned(),
                input_snapshot: None,
            },
        ]);
        let adapter_steer = Arc::new(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_steer.to_string_lossy().into_owned(),
            Some(sess_dir.clone()),
            None,
        ));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn("a-omp-steer", "", "", json!({}), "Inspect repo"),
            adapter_steer,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let cps = api.checkpoints();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "completed");
        assert_eq!(term["final_text"], "steered:first|second");
        assert_eq!(term["acked_steer_seq"], 2);

        // Cancel mid-turn
        api.clear();
        let api_bg = Arc::clone(&api);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            api_bg.set_cancel_on_seq(Some(0));
        });
        let adapter_cancel = Arc::new(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_cancel.to_string_lossy().into_owned(),
            Some(sess_dir),
            None,
        ));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn("a-omp-cancel", "", "", json!({}), "Inspect repo"),
            adapter_cancel,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        trigger.join().unwrap();
        assert_eq!(api.checkpoints().last().unwrap()["state"], "cancelled");
    }

    #[test]
    fn btw_native_fork_fallback_and_no_session_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("omp-btw.jsonl");
        let fork_path = tmp.path().join("temp-fork.jsonl");
        let fake_normal =
            write_fake_omp(tmp.path(), "fake-omp-normal", "normal", Some(&log_path), None);
        let fake_fork = write_fake_omp(
            tmp.path(),
            "fake-omp-fork",
            "btw_unsupported",
            Some(&log_path),
            Some(&fork_path),
        );
        let fake_missing = write_fake_omp(
            tmp.path(),
            "fake-omp-missing",
            "missing_session",
            Some(&log_path),
            None,
        );

        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(180),
            None,
            false,
        ));
        let mut cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
        cfg.worker_id = "w-omp".to_owned();
        let ws_root = tmp.path().join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = tmp.path().join("fake-bwrap-passthrough");
        if !fake_bwrap.exists() {
            fs::write(
                &fake_bwrap,
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        }
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        let sess_dir = tmp.path().join("sess").to_string_lossy().into_owned();

        // 1. Native `btw` command on loaded bound_sid (warm pool untouched).
        let adapter_native = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_normal.to_string_lossy().into_owned(),
            Some(sess_dir.clone()),
            Some(Arc::clone(&pool)),
        )));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "a-btw-native",
                "main-omp-1",
                "full-access",
                json!({"wake_mode": "summary_refresh"}),
                "",
            ),
            adapter_native,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let cps1 = api.checkpoints();
        let term1 = cps1.last().unwrap();
        assert_eq!(term1["state"], "completed");
        assert_eq!(term1["final_text"], "Native BTW on main-omp-1");
        assert_eq!(term1["harness_binding"]["session_id"], "main-omp-1");
        assert_eq!(term1["harness_binding"]["permission"], "full-access");
        assert_eq!(pool.len(), 0);
        let evs1 = read_log(&log_path);
        let btw_ev = evs1.iter().find(|e| e["cmd"] == "btw").unwrap();
        let btw_args = btw_ev["args"].as_array().unwrap();
        assert!(!btw_args.iter().any(|a| a == "--tools"));

        // 1b. Real Oh My Pi v19.8+ `btw_record` (`running` -> `btw_delta` -> `complete`) lifecycle.
        api.clear();
        let _ = fs::remove_file(&log_path);
        let fake_v19 =
            write_fake_omp(tmp.path(), "fake-omp-v19", "btw_record_v19", Some(&log_path), None);
        let adapter_v19 = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_v19.to_string_lossy().into_owned(),
            Some(sess_dir.clone()),
            Some(Arc::clone(&pool)),
        )));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "a-btw-v19",
                "main-omp-1",
                "full-access",
                json!({"wake_mode": "summary_refresh"}),
                "",
            ),
            adapter_v19,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let cps_v19 = api.checkpoints();
        let term_v19 = cps_v19.last().unwrap();
        assert_eq!(term_v19["state"], "completed");
        assert_eq!(term_v19["final_text"], "OMP v19 BTW RECORD on main-omp-1");
        assert_eq!(term_v19["harness_binding"]["session_id"], "main-omp-1");

        // 2. Unsupported `btw` falls back to `fork` + temp .jsonl file cleanup.
        api.clear();
        let _ = fs::remove_file(&log_path);
        let adapter_fork = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_fork.to_string_lossy().into_owned(),
            Some(sess_dir.clone()),
            Some(Arc::clone(&pool)),
        )));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "a-btw-fork",
                "main-omp-1",
                "",
                json!({"wake_mode": "quote_ask", "quote": "quoted text"}),
                "explain",
            ),
            adapter_fork,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let cps2 = api.checkpoints();
        let term2 = cps2.last().unwrap();
        assert_eq!(term2["state"], "completed");
        assert_eq!(term2["harness_binding"]["session_id"], "main-omp-1");
        assert!(!fork_path.exists());

        // 3. Missing session on /btw falls back to --no-session (never session_lost).
        api.clear();
        let _ = fs::remove_file(&log_path);
        let adapter_nosess = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::with_warm_pool(
            cfg.clone(),
            fake_missing.to_string_lossy().into_owned(),
            Some(sess_dir),
            Some(Arc::clone(&pool)),
        )));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "a-btw-nosess",
                "main-omp-gone",
                "",
                json!({"wake_mode": "next_prompt"}),
                "",
            ),
            adapter_nosess,
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let cps3 = api.checkpoints();
        let term3 = cps3.last().unwrap();
        assert_eq!(term3["state"], "completed");
        assert_eq!(term3["harness_binding"]["session_id"], "main-omp-gone");
        let evs3 = read_log(&log_path);
        assert!(evs3.iter().any(|e| {
            e["args"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "--no-session"))
        }));

        pool.close();
    }

    #[test]
    fn abort_execution_catches_panic_and_continues() {
        let cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
        let adapter = OmpWorkerAdapter::with_warm_pool(cfg, "omp", None, None);
        let ran = Arc::new(AtomicBool::new(false));
        let ran_cb = Arc::clone(&ran);
        adapter.register_abort(
            "a-panic".to_owned(),
            None,
            Arc::new(|| panic!("boom in abort callback")),
        );
        adapter.register_abort(
            "a-ok".to_owned(),
            None,
            Arc::new(move || {
                ran_cb.store(true, Ordering::Release);
            }),
        );
        adapter.abort_execution();
        assert!(ran.load(Ordering::Acquire));
    }

    #[test]
    fn close_reaps_exited_child_without_stall_and_wakes_reader() {
        let py = chobits_core::which("python3")
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "python3".to_owned());

        // 1. Already-exited zombie should be reaped immediately without waiting CANCEL_GRACE_SECS.
        let exit_cmd = vec![py.clone(), "-c".to_owned(), "import sys; sys.exit(0)".to_owned()];
        let exit_child = get_default_spawner()
            .spawn(
                &exit_cmd,
                None,
                None,
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .unwrap();
        let exit_rpc = OmpRpcProcess::new(exit_child);
        thread::sleep(Duration::from_millis(80));
        let t0 = Instant::now();
        exit_rpc.close();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "close() stalled on exited child: {:?}",
            t0.elapsed()
        );

        // 2. close() should immediately wake a blocked rpc() waiter.
        let sleep_cmd = vec![py, "-c".to_owned(), "import time; time.sleep(10)".to_owned()];
        let sleep_child = get_default_spawner()
            .spawn(
                &sleep_cmd,
                None,
                None,
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .unwrap();
        let sleep_rpc = OmpRpcProcess::new(sleep_child);
        let rpc_handle = sleep_rpc.clone();
        let waiter = thread::spawn(move || rpc_handle.rpc("get_state", None, Duration::from_secs(10)));
        thread::sleep(Duration::from_millis(50));
        let t1 = Instant::now();
        sleep_rpc.close();
        let res = waiter.join().unwrap();
        assert!(res.is_err());
        assert!(
            t1.elapsed() < Duration::from_secs(1),
            "rpc() waiter did not wake promptly after close(): {:?}",
            t1.elapsed()
        );
    }

    #[test]
    fn btw_abort_skips_no_session_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());

        let write_abort_script = |name: &str, log_path: &Path, ready_path: &Path, stage: &str| {
            let log_lit = serde_json::to_string(&log_path.to_string_lossy().into_owned()).unwrap();
            let ready_lit =
                serde_json::to_string(&ready_path.to_string_lossy().into_owned()).unwrap();
            let stage_lit = serde_json::to_string(stage).unwrap();
            let script = format!(
                r#"{py_shebang}
import json
import os
import pathlib
import sys
import time

args = sys.argv[1:]
if args == ["--version"]:
    print("fake-omp 1.0.0", flush=True)
    sys.exit(0)

log_path = {log_lit}
ready_path = {ready_lit}
stage = {stage_lit}

def record(cmd):
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({{"pid": os.getpid(), "args": args, "cmd": cmd}}) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    cmd = msg.get("type")
    req_id = msg.get("id")
    record(cmd)
    if cmd == "switch_session":
        if stage == "switch_session":
            pathlib.Path(ready_path).write_text("ready\n", encoding="utf-8")
            time.sleep(5)
        else:
            send({{"id": req_id, "type": "response", "command": "switch_session", "success": True, "data": {{"sessionId": "main-omp-1"}}}})
    elif cmd == "btw":
        send({{"id": req_id, "type": "response", "command": "btw", "success": False, "error": "Unknown command: btw"}})
    elif cmd == "fork":
        if stage == "fork":
            pathlib.Path(ready_path).write_text("ready\n", encoding="utf-8")
            time.sleep(5)
"#
            );
            let path = tmp.path().join(name);
            {
                let mut fh = fs::File::create(&path).unwrap();
                fh.write_all(script.as_bytes()).unwrap();
                fh.sync_all().unwrap();
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };

        for (stage, attempt_id) in [("switch_session", "a-btw-abort-sw"), ("fork", "a-btw-abort-fk")]
        {
            let log_path = tmp.path().join(format!("{stage}.jsonl"));
            let ready_path = tmp.path().join(format!("{stage}.ready"));
            let fake_bin =
                write_abort_script(&format!("fake-{stage}"), &log_path, &ready_path, stage);

            let api = RecordingApi::new();
            let mut cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
            cfg.worker_id = "w-omp".to_owned();
            let ws_root = tmp.path().join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = tmp.path().join("fake-bwrap-passthrough");
        if !fake_bwrap.exists() {
            fs::write(
                &fake_bwrap,
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
            )
            .unwrap();
            fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        }
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
            let sess_dir = tmp.path().join("sess").to_string_lossy().into_owned();

            let adapter = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::with_warm_pool(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                Some(sess_dir),
                None,
            )));
            let adapter_run = Arc::clone(&adapter);
            let api_run = Arc::clone(&api);
            let cfg_run = cfg.clone();
            let handle = thread::spawn(move || {
                execute_claimed_attempt(
                    &cfg_run,
                    api_run,
                    sample_claimed_turn(
                        attempt_id,
                        "main-omp-1",
                        "",
                        json!({"wake_mode": "quote_ask", "quote": "quoted"}),
                        "explain",
                    ),
                    adapter_run,
                    None,
                    None,
                    Duration::from_millis(20),
                    CheckpointerOptions::default(),
                )
            });

            let wait_deadline = Instant::now() + Duration::from_secs(5);
            while !ready_path.exists() && Instant::now() < wait_deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(ready_path.exists(), "fake omp never reached stage {stage}");
            adapter.abort_execution();

            handle.join().unwrap().unwrap();
            let cps = api.checkpoints();
            let term = cps.last().unwrap();
            assert_eq!(term["state"], "failed", "stage={stage}");
            assert!(
                term["summary"]
                    .as_str()
                    .is_some_and(|s| s.contains("BTW execution aborted")),
                "stage={stage} summary={:?}",
                term["summary"]
            );
            let evs = read_log(&log_path);
            assert!(
                !evs.iter().any(|e| {
                    e["args"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == "--no-session"))
                }),
                "stage={stage} unexpectedly spawned --no-session child: {evs:?}"
            );
        }
    }

    #[test]
    fn test_parse_omp_models_json_and_persistent_effort() {
        assert_eq!(normalize_omp_effort(Some("persistent")).as_deref(), Some("persistent"));
        let raw = r#"{"models":[
            {"provider":"google-ai-ultra","kind":"chat","id":"gemini-4-carbon","selector":"google-ai-ultra/gemini-4-carbon","name":"Gemini 4 Carbon","thinking":["low","medium","high"]},
            {"provider":"google-ai-ultra","kind":"chat","id":"gemini-4-neon","selector":"google-ai-ultra/gemini-4-neon","name":"Gemini 4 Neon","thinking":["low","medium","high","xhigh"]},
            {"provider":"google-ai-ultra","kind":"embedding","id":"text-embed","name":"Embed"}
        ]}"#;
        let models = parse_omp_models_json(raw);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-carbon");
        assert!(!models[0].is_default);
        assert_eq!(models[0].reasoning_efforts, vec!["low", "medium", "high"]);
        assert_eq!(models[0].default_reasoning_effort, None);
        assert_eq!(models[1].id, "gemini-4-neon");
        assert_eq!(models[1].reasoning_efforts, vec!["low", "medium", "high", "xhigh"]);
    }

    #[test]
    fn test_verify_and_inspect_slot_extracts_label_and_api_key_limit_hint() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let agent_dir = home.join(".omp").join("agent");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("auth.json"),
            r#"{"anthropic":{"type":"api_key","key":"sk-ant-test-key"}}"#,
        )
        .unwrap();

        let cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:8787");
        let adapter = OmpWorkerAdapter::new(cfg, "omp", None);
        let inspected = adapter.verify_and_inspect_slot(&home, "slot-omp-1").unwrap();
        assert_eq!(inspected.suggested_label.as_deref(), Some("Anthropic API Key"));
        assert_eq!(inspected.balance.health, chobits_core::SlotHealth::Ready);
        assert!(!inspected.balance.measured);
        assert_eq!(
            inspected.balance.quota_hint.as_deref(),
            Some("anthropic API key (pay-as-you-go)")
        );
    }

    #[test]
    fn harness_config_applies_tools_prompts_flags_and_cold_start() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws").join("7c9e6679-7425-40de-944b-e07fc1f90ae7");
        fs::create_dir_all(&ws).unwrap();
        let mut cfg = WorkerConfig::test_default("omp", "http://127.0.0.1:0");
        cfg.workspaces_dir = Some(dir.path().join("ws").to_string_lossy().into_owned());
        cfg.state_dir = Some(dir.path().join("st").to_string_lossy().into_owned());
        let log_path = dir.path().join("omp-cfg-log.jsonl");
        let fake = write_fake_omp(dir.path(), "fake-omp-cfg", "normal", Some(&log_path), None);

        let api = RecordingApi::new();
        let adapter = Arc::new(OmpWorkerAdapter::new(
            cfg.clone(),
            fake.to_string_lossy().into_owned(),
            Some(dir.path().join("sessions").to_string_lossy().into_owned()),
        ));
        let mut turn = sample_claimed_turn(
            "att-omp-cfg",
            "",
            "workspace-write",
            json!({}),
            "hello omp",
        );
        turn.harness_config = Some(json!({
            "kind": "omp",
            "disabledTools": ["bash", "write"],
            "coldStart": true,
            "advanced": {
                "systemPrompt": "OMP_SYS",
                "appendSystemPrompt": "OMP_APPEND",
                "disableSkills": true,
                "disableRules": true,
                "disableExtensions": true,
                "noLsp": true
            }
        }));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let term = api.checkpoints().last().unwrap().clone();
        assert_eq!(term["state"], "completed");
        assert!(adapter.warm_pool().unwrap().is_empty(), "coldStart should close child");
        let evs = read_log(&log_path);
        let args: Vec<&str> = evs[0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(args.contains(&"--tools"));
        let tools_idx = args.iter().position(|&a| a == "--tools").unwrap();
        assert_eq!(args[tools_idx + 1], "read,edit,grep,find,ls");
        assert!(args.contains(&"--system-prompt"));
        assert!(args.contains(&"--append-system-prompt"));
        assert!(args.contains(&"--no-skills"));
        assert!(args.contains(&"--no-rules"));
        assert!(args.contains(&"--no-extensions"));
        assert!(args.contains(&"--no-lsp"));
    }
}
