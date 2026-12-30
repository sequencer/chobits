//! Rust Chobits worker adapter for Codex (`codex app-server --listen stdio://`).

use chobits_core::checkpoint::AbortCallback;
use chobits_core::{
    ActiveAgentTurn, ActiveTurnGuard, AgentBridgeServer, AgentSessionHandle, BtwRequest,
    ControlKind, HarnessAdapter, HarnessModelSpec, InspectedSlotAuth, SlotBalanceReport,
    TurnContext, TurnResult, TurnState, WarmChild, WarmPoolKey, WarmSessionPool, WorkerConfig,
    WorkerError, WorkerStatusEvent, build_auth_expired_balance_report, build_exhausted_balance_report,
    build_logged_out_balance_report,
    build_unavailable_balance_report, ensure_slot_home_dir,
    get_default_spawner, hash_slot_home_contents, inspect_codex_auth_json, is_auth_expired_error,
    is_rate_limit_error, is_timeout_or_unavailable_error, make_status_event,
    merge_codex_rate_limit_snapshots, parse_codex_rate_limits,
    resolve_slot_home, scrub_child_environment,
    sha256_hex, slot_home_has_credentials, stream_process_pipes, terminate_child_process_group,
    validate_slot_id, which, wipe_dir_contents_safe,
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

pub const HANDSHAKE_TIMEOUT_SECS: f64 = 30.0;
pub const CANCEL_GRACE_SECS: f64 = 2.0;

const CODEX_SETTINGS: &[&str] = &[
    "compact_prompt",
    "plan_mode_reasoning_effort",
    "review_model",
    "model_context_window",
    "model_auto_compact_token_limit",
    "model_auto_compact_token_limit_scope",
    "model_post_turn_compact_threshold_percent",
    "tool_output_token_limit",
    "project_doc_max_bytes",
    "project_doc_fallback_filenames",
    "include_environment_context",
    "include_environment_context_time",
    "include_apps_instructions",
    "include_collaboration_mode_instructions",
    "memories.use_memories",
    "memories.generate_memories",
    "memories.disable_on_external_context",
    "tools.web_search.context_size",
    "tools.web_search.allowed_domains",
    "tools.web_search.location.country",
    "tools.web_search.location.region",
    "tools.web_search.location.city",
    "tools.web_search.location.timezone",
    "background_terminal_max_timeout",
    "allow_login_shell",
    "tools.update_plan.enabled",
    "features.shell_tool",
    "features.view_image",
    "features.image_generation",
    "features.apps",
    "features.plugins",
    "features.apply_patch_preserve_line_endings",
    "features.image_detail_original",
    "agents.enabled",
    "agents.default_subagent_model",
    "agents.default_subagent_reasoning_effort",
    "agents.max_depth",
    "agents.max_concurrent_threads_per_session",
    "agents.interrupt_message",
];

const CODEX_LIST_SETTINGS: &[&str] = &[
    "project_doc_fallback_filenames",
    "tools.web_search.allowed_domains",
];
const LOGIN_STATUS_TIMEOUT_SECS: f64 = 15.0;
const MAX_STDERR_TAIL_LINES: usize = 32;
const MAX_RPC_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = chobits_core::MAX_FRAME_LINE_BYTES;
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(100);

const MISSING_SESSION_PHRASES: &[&str] = &[
    "not found",
    "no such",
    "unknown thread",
    "unknown session",
    "does not exist",
    "session_not_found",
    "thread_not_found",
    "missing thread",
    "missing session",
    "cannot find thread",
    "could not find thread",
    "rollout not found",
    "no rollout found",
];

const NON_LOST_EXCLUSIONS: &[&str] = &[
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

static MCP_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_-]+\z").expect("valid MCP name regex"));

pub type FrameCallback = Arc<dyn Fn(String) + Send + Sync>;

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

/// Return `true` strictly when a `thread/resume` error reports an unknown/missing session.
pub fn is_missing_session_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if NON_LOST_EXCLUSIONS.iter().any(|excl| lower.contains(excl)) {
        return false;
    }
    MISSING_SESSION_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
}

fn codex_short_path(raw_path: &str) -> String {
    let p = raw_path.trim().trim_end_matches('/');
    if p.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = p.split('/').filter(|seg| !seg.is_empty()).collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else if let Some(first) = parts.first() {
        (*first).to_owned()
    } else {
        p.to_owned()
    }
}

fn codex_summarize_args(args: Option<&Value>) -> String {
    match args {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Object(map)) if !map.is_empty() => {
            for key in [
                "command",
                "cmd",
                "path",
                "file_path",
                "query",
                "pattern",
                "url",
            ] {
                if let Some(Value::String(s)) = map.get(key) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
            for val in map.values() {
                if let Value::String(s) = val {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn value_to_trimmed_string(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn is_json_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(arr) => !arr.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn extract_thread_id(res: &Value) -> Option<String> {
    let from_nested = res
        .get("thread")
        .and_then(Value::as_object)
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str);
    let raw = from_nested.or_else(|| res.get("threadId").and_then(Value::as_str));
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_turn_id(params: &Value) -> Option<String> {
    let from_nested = params
        .get("turn")
        .and_then(Value::as_object)
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str);
    let raw = from_nested.or_else(|| params.get("turnId").and_then(Value::as_str));
    raw.filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

fn non_bool_i64(val: Option<&Value>) -> Option<i64> {
    val.and_then(|v| {
        if v.is_boolean() {
            None
        } else {
            v.as_i64()
        }
    })
}

/// Translate Codex `item/started` and `item/completed` notifications into v1 working-status ABI.
pub fn translate_codex_notification(
    method: &str,
    params: &Value,
    item_started_at: &mut HashMap<String, Instant>,
) -> Option<WorkerStatusEvent> {
    if method != "item/started" && method != "item/completed" {
        return None;
    }
    let item = params.get("item")?.as_object()?;
    let item_type = value_to_trimmed_string(item.get("type"));
    if item_type.is_empty() {
        return None;
    }
    let item_id = value_to_trimmed_string(item.get("id"));
    let ev_id = if item_id.is_empty() {
        None
    } else {
        Some(format!("codex-{item_id}"))
    };

    let (status, duration_ms) = if method == "item/started" {
        if !item_id.is_empty() {
            item_started_at.insert(item_id.clone(), Instant::now());
        }
        ("running", None)
    } else {
        let raw_status = value_to_trimmed_string(item.get("status")).to_ascii_lowercase();
        let exit_code = non_bool_i64(item.get("exitCode"));
        let is_err = matches!(
            raw_status.as_str(),
            "failed" | "error" | "cancelled" | "canceled" | "declined"
        ) || exit_code.is_some_and(|code| code != 0);
        let status = if is_err { "error" } else { "done" };
        let duration_ms = match item.get("durationMs") {
            Some(v) if v.is_number() && !v.is_boolean() => {
                v.as_f64().map(|f| if f <= 0.0 { 0 } else { f as u64 })
            }
            _ if !item_id.is_empty() => item_started_at.remove(&item_id).map(|started| {
                (started.elapsed().as_secs_f64() * 1000.0)
                    .round()
                    .max(0.0) as u64
            }),
            _ => None,
        };
        (status, duration_ms)
    };

    let lower_type = item_type.to_ascii_lowercase();
    match item_type.as_str() {
        "commandExecution" => {
            let detail = match item.get("command") {
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter(|x| !x.is_null())
                    .map(|x| match x {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                status,
                "shell",
                &detail,
                None,
                duration_ms,
            ))
        }
        "fileChange" => {
            let detail = match item.get("changes") {
                Some(Value::Array(changes)) if !changes.is_empty() => {
                    let mut paths = Vec::new();
                    for ch in changes.iter().take(3) {
                        match ch {
                            Value::Object(obj) => {
                                if let Some(Value::String(p)) = obj.get("path") {
                                    let short = codex_short_path(p);
                                    if !short.is_empty() {
                                        paths.push(short);
                                    }
                                }
                            }
                            Value::String(p) => {
                                let short = codex_short_path(p);
                                if !short.is_empty() {
                                    paths.push(short);
                                }
                            }
                            _ => {}
                        }
                    }
                    let joined = paths.join(", ");
                    if changes.len() > 3 && !joined.is_empty() {
                        format!("{joined} (+{})", changes.len() - 3)
                    } else {
                        joined
                    }
                }
                _ => match item.get("path") {
                    Some(Value::String(p)) => codex_short_path(p),
                    _ => String::new(),
                },
            };
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                status,
                "file_change",
                &detail,
                None,
                duration_ms,
            ))
        }
        "mcpToolCall" => {
            let tool_name = value_to_trimmed_string(item.get("tool"));
            let server_name = value_to_trimmed_string(item.get("server"));
            let label = if !server_name.is_empty() && !tool_name.is_empty() {
                format!("{server_name}.{tool_name}")
            } else if !tool_name.is_empty() {
                tool_name
            } else if !server_name.is_empty() {
                server_name
            } else {
                "mcp_tool".to_owned()
            };
            let raw_args = item
                .get("arguments")
                .filter(|v| is_json_truthy(v))
                .or_else(|| item.get("args"));
            let detail = codex_summarize_args(raw_args);
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                status,
                &label,
                &detail,
                None,
                duration_ms,
            ))
        }
        "webSearch" => {
            let detail = match item.get("query") {
                Some(Value::String(q)) => q.clone(),
                _ => String::new(),
            };
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                status,
                "web_search",
                &detail,
                None,
                duration_ms,
            ))
        }
        "reasoning" => {
            let detail = match item.get("summary") {
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()))
                    .collect::<Vec<_>>()
                    .join(" "),
                Some(Value::String(s)) => s.clone(),
                _ => match item.get("text") {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                },
            };
            Some(make_status_event(
                ev_id.as_deref(),
                "thought",
                status,
                "thinking",
                &detail,
                None,
                duration_ms,
            ))
        }
        "agentMessage" => {
            let detail = match item.get("text") {
                Some(Value::String(t)) => t.clone(),
                _ => String::new(),
            };
            Some(make_status_event(
                ev_id.as_deref(),
                "response",
                status,
                "responding",
                &detail,
                None,
                duration_ms,
            ))
        }
        _ if lower_type.contains("tool") || lower_type.contains("call") => {
            let raw_args = item
                .get("arguments")
                .filter(|v| is_json_truthy(v))
                .or_else(|| item.get("input"));
            let detail = codex_summarize_args(raw_args);
            Some(make_status_event(
                ev_id.as_deref(),
                "tool",
                status,
                &item_type,
                &detail,
                None,
                duration_ms,
            ))
        }
        _ => None,
    }
}

/// JSON-RPC error returned by `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexRpcError {
    pub method: String,
    pub code: Option<i64>,
    pub rpc_message: String,
}

impl CodexRpcError {
    pub fn new(method: impl Into<String>, rpc_message: impl Into<String>, code: Option<i64>) -> Self {
        Self {
            method: method.into(),
            code,
            rpc_message: rpc_message.into(),
        }
    }
}

impl fmt::Display for CodexRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) => write!(f, "{} ({code}): {}", self.method, self.rpc_message),
            None => write!(f, "{}: {}", self.method, self.rpc_message),
        }
    }
}

impl std::error::Error for CodexRpcError {}

#[derive(Debug)]
pub enum CodexReadError {
    Timeout,
    Disconnected(String),
}

impl fmt::Display for CodexReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "timeout"),
            Self::Disconnected(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for CodexReadError {}

#[derive(Debug)]
pub enum CodexRpcCallError {
    Rpc(CodexRpcError),
    Timeout(String),
    Runtime(String),
}

impl fmt::Display for CodexRpcCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(err) => write!(f, "{err}"),
            Self::Timeout(msg) | Self::Runtime(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for CodexRpcCallError {}

#[derive(Serialize)]
struct ClientInfo<'a> {
    name: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
struct InitializeParams<'a> {
    #[serde(rename = "clientInfo")]
    client_info: ClientInfo<'a>,
}

struct ProcessState {
    rpc_seq: u64,
    initialized: bool,
    active_thread_id: Option<String>,
    frame_cb: Option<FrameCallback>,
    stderr_tail: VecDeque<String>,
}

struct ProcessInner {
    pid: u32,
    closed: AtomicBool,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    reaped: AtomicBool,
    stdout_eof: AtomicBool,
    agent_session: Option<AgentSessionHandle>,
    state: Mutex<ProcessState>,
    msg_tx: mpsc::Sender<Option<Value>>,
    msg_rx: Mutex<mpsc::Receiver<Option<Value>>>,
}

impl Drop for ProcessInner {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        drop(self.stdin.get_mut().unwrap_or_else(|e| e.into_inner()).take());
        self.terminate_and_reap(Duration::from_secs_f64(CANCEL_GRACE_SECS));
    }
}

/// Managed `codex app-server` child with concurrent non-blocking stdout/stderr streaming.
#[derive(Clone)]
pub struct CodexAppServerProcess {
    inner: Arc<ProcessInner>,
}

impl CodexAppServerProcess {
    pub fn new(child: Child) -> Self {
        Self::new_with_session(child, None)
    }

    pub fn new_with_session(mut child: Child, agent_session: Option<AgentSessionHandle>) -> Self {
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (msg_tx, msg_rx) = mpsc::channel::<Option<Value>>();

        let inner = Arc::new(ProcessInner {
            pid,
            closed: AtomicBool::new(false),
            stdin: Mutex::new(stdin),
            child: Mutex::new(Some(child)),
            reaped: AtomicBool::new(false),
            stdout_eof: AtomicBool::new(false),
            agent_session,
            state: Mutex::new(ProcessState {
                rpc_seq: 0,
                initialized: false,
                active_thread_id: None,
                frame_cb: None,
                stderr_tail: VecDeque::with_capacity(MAX_STDERR_TAIL_LINES),
            }),
            msg_tx,
            msg_rx: Mutex::new(msg_rx),
        });

        struct InnerEofGuard(Weak<ProcessInner>);
        impl Drop for InnerEofGuard {
            fn drop(&mut self) {
                if let Some(inner) = self.0.upgrade() {
                    inner.stdout_eof.store(true, Ordering::Release);
                    let _ = inner.msg_tx.send(None);
                }
            }
        }

        let out_guard = InnerEofGuard(Arc::downgrade(&inner));
        let err_inner = Arc::downgrade(&inner);

        let _ = stream_process_pipes(
            stdout,
            stderr,
            Some(Box::new(move |line: String| {
                if let Some(inner) = out_guard.0.upgrade() {
                    inner.on_stdout_line(line);
                }
            })),
            Some(Box::new(move |line: String| {
                if let Some(inner) = err_inner.upgrade() {
                    inner.on_stderr_line(line);
                }
            })),
            MAX_RPC_LINE_BYTES,
            MAX_STDERR_LINE_BYTES,
        );

        Self { inner }
    }

    pub fn pid(&self) -> u32 {
        self.inner.pid
    }

    pub fn agent_session(&self) -> Option<&AgentSessionHandle> {
        self.inner.agent_session.as_ref()
    }

    pub fn is_initialized(&self) -> bool {
        lock_unpoisoned(&self.inner.state).initialized
    }

    pub fn set_initialized(&self, initialized: bool) {
        lock_unpoisoned(&self.inner.state).initialized = initialized;
    }

    pub fn active_thread_id(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state).active_thread_id.clone()
    }

    pub fn set_active_thread_id(&self, tid: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_thread_id = tid;
    }

    pub fn next_rpc_id(&self) -> u64 {
        let mut st = lock_unpoisoned(&self.inner.state);
        st.rpc_seq += 1;
        st.rpc_seq
    }

    pub fn set_frame_callback(&self, cb: Option<FrameCallback>) {
        lock_unpoisoned(&self.inner.state).frame_cb = cb;
    }

    pub fn stderr_summary(&self) -> String {
        let st = lock_unpoisoned(&self.inner.state);
        st.stderr_tail
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    }

    pub fn has_exited(&self) -> bool {
        if self.inner.reaped.load(Ordering::Acquire) {
            return true;
        }
        let Ok(mut child_guard) = self.inner.child.try_lock() else {
            return false;
        };
        let Some(child) = child_guard.as_mut() else {
            self.inner.reaped.store(true, Ordering::Release);
            return true;
        };
        match child.try_wait() {
            Ok(Some(_)) => {
                self.inner.reaped.store(true, Ordering::Release);
                *child_guard = None;
                true
            }
            Ok(None) => false,
            Err(_) => {
                self.inner.reaped.store(true, Ordering::Release);
                *child_guard = None;
                true
            }
        }
    }

    pub fn send(&self, obj: &Value) -> Result<(), String> {
        let mut payload =
            serde_json::to_vec(obj).map_err(|err| format!("Failed to serialize RPC JSON: {err}"))?;
        payload.push(b'\n');
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("Codex app-server is closed".to_owned());
        }
        let mut stdin_guard = lock_unpoisoned(&self.inner.stdin);
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("Codex app-server is closed".to_owned());
        }
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err("Codex app-server stdin is closed".to_owned());
        };
        stdin
            .write_all(&payload)
            .map_err(|err| format!("Codex app-server stdin write failed: {err}"))?;
        stdin
            .flush()
            .map_err(|err| format!("Codex app-server stdin flush failed: {err}"))?;
        Ok(())
    }

    fn disconnected_error(&self) -> CodexReadError {
        let detail = self.stderr_summary();
        let msg = if detail.is_empty() {
            "Codex app-server disconnected".to_owned()
        } else {
            format!("Codex app-server disconnected ({detail})")
        };
        CodexReadError::Disconnected(msg)
    }

    pub fn read_next(&self, timeout: Duration) -> Result<Value, CodexReadError> {
        let rx = lock_unpoisoned(&self.inner.msg_rx);
        match rx.recv_timeout(timeout) {
            Ok(Some(val)) => Ok(val),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(rx);
                Err(self.disconnected_error())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(CodexReadError::Timeout),
        }
    }

    pub fn try_read_next(&self) -> Result<Option<Value>, CodexReadError> {
        let rx = lock_unpoisoned(&self.inner.msg_rx);
        match rx.try_recv() {
            Ok(Some(val)) => Ok(Some(val)),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                drop(rx);
                Err(self.disconnected_error())
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
        }
    }

    pub fn stdout_eof(&self) -> bool {
        self.inner.stdout_eof.load(Ordering::Acquire)
    }

    pub fn terminate_pgid(&self, grace: Duration) {
        self.inner.terminate_and_reap(grace);
    }

    pub fn rpc(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, CodexRpcCallError> {
        let rpc_id = self.next_rpc_id();
        self.send(&json!({
            "id": rpc_id,
            "method": method,
            "params": params,
        }))
        .map_err(CodexRpcCallError::Runtime)?;

        let deadline = Instant::now() + timeout;
        let expected_id = json!(rpc_id);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(CodexRpcCallError::Timeout(format!(
                    "Codex RPC '{method}' timed out"
                )));
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(200));
            let msg = match self.read_next(slice) {
                Ok(m) => m,
                Err(CodexReadError::Timeout) => {
                    if self.has_exited() {
                        match self.try_read_next() {
                            Ok(Some(m)) => m,
                            _ => {
                                let detail = self.stderr_summary();
                                let suffix = if detail.is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({detail})")
                                };
                                return Err(CodexRpcCallError::Runtime(format!(
                                    "Codex app-server exited during '{method}'{suffix}"
                                )));
                            }
                        }
                    } else {
                        continue;
                    }
                }
                Err(CodexReadError::Disconnected(err)) => {
                    return Err(CodexRpcCallError::Runtime(err));
                }
            };

            if msg.get("method").is_some() {
                if let Some(req_id) = msg.get("id") {
                    self.send(&json!({
                        "id": req_id,
                        "error": {
                            "code": -32601,
                            "message": "Unsupported client request",
                        }
                    }))
                    .map_err(CodexRpcCallError::Runtime)?;
                }
            } else if msg.get("id") == Some(&expected_id) {
                if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                    if let Some(obj) = err.as_object() {
                        let message = obj
                            .get("message")
                            .filter(|v| is_json_truthy(v))
                            .map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_else(|| "RPC error".to_owned());
                        let code = non_bool_i64(obj.get("code"));
                        return Err(CodexRpcCallError::Rpc(CodexRpcError::new(
                            method, message, code,
                        )));
                    }
                    let msg_str = match err {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    return Err(CodexRpcCallError::Rpc(CodexRpcError::new(
                        method, msg_str, None,
                    )));
                }
                return Ok(match msg.get("result") {
                    Some(v) if v.is_object() => v.clone(),
                    _ => Value::Object(Map::new()),
                });
            }
        }
    }
}

impl ProcessInner {
    fn terminate_and_reap(&self, grace: Duration) {
        if self.reaped.load(Ordering::Acquire) {
            return;
        }
        let mut child_guard = lock_unpoisoned(&self.child);
        if self.reaped.load(Ordering::Acquire) {
            return;
        }
        if let Some(child) = child_guard.as_mut() {
            terminate_child_process_group(child, grace);
            *child_guard = None;
        }
        self.reaped.store(true, Ordering::Release);
    }

    fn emit_raw_frame(&self, line: String) {
        let cb = lock_unpoisoned(&self.state).frame_cb.clone();
        if let Some(callback) = cb {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(line)));
        }
    }

    fn on_stdout_line(&self, line: String) {
        self.emit_raw_frame(line.clone());
        if line.trim().is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(parsed @ Value::Object(_)) => {
                let _ = self.msg_tx.send(Some(parsed));
            }
            Err(_) if line.len() >= MAX_RPC_LINE_BYTES => {
                self.on_stderr_line(format!(
                    "Codex app-server JSON-RPC line exceeded {} bytes and was truncated",
                    MAX_RPC_LINE_BYTES
                ));
                let _ = self.msg_tx.send(None);
            }
            _ => {}
        }
    }

    fn on_stderr_line(&self, line: String) {
        {
            let mut st = lock_unpoisoned(&self.state);
            if st.stderr_tail.len() >= MAX_STDERR_TAIL_LINES {
                st.stderr_tail.pop_front();
            }
            st.stderr_tail.push_back(line.clone());
        }
        self.emit_raw_frame(line);
    }
}

impl WarmChild for CodexAppServerProcess {
    fn is_alive(&self) -> bool {
        !self.inner.closed.load(Ordering::Acquire) && !self.has_exited()
    }

    fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        {
            let mut st = lock_unpoisoned(&self.inner.state);
            st.frame_cb = None;
        }
        // Wake any caller blocked in rpc()/read_next() immediately before waiting on child teardown.
        let _ = self.inner.msg_tx.send(None);
        if let Ok(mut g) = self.inner.stdin.try_lock() {
            drop(g.take());
        }
        self.inner
            .terminate_and_reap(Duration::from_secs_f64(CANCEL_GRACE_SECS));
        drop(lock_unpoisoned(&self.inner.stdin).take());
    }
}

fn has_authority_userinfo(raw_url: &str) -> bool {
    let Some((_, rest)) = raw_url.split_once("://") else {
        return false;
    };
    let authority = rest.split(&['/', '?', '#'][..]).next().unwrap_or(rest);
    authority.contains('@')
}

/// Translate operator-configured HTTP MCP servers into Codex `-c` TOML overrides.
pub fn mcp_config_args(cfg: &WorkerConfig) -> Result<Vec<String>, WorkerError> {
    let env_raw = std::env::var("CHOBITS_MCP_SERVERS").ok();
    mcp_config_args_from_raw(cfg, env_raw.as_deref())
}

/// Testable variant of [`mcp_config_args`] taking an explicit optional `CHOBITS_MCP_SERVERS` value.
pub fn mcp_config_args_from_raw(
    cfg: &WorkerConfig,
    raw_env: Option<&str>,
) -> Result<Vec<String>, WorkerError> {
    let servers_val = if let Some(raw) = raw_env {
        serde_json::from_str::<Value>(raw).map_err(|err| {
            WorkerError::Config(format!("Invalid CHOBITS_MCP_SERVERS JSON: {err}"))
        })?
    } else {
        cfg.worker_section()
            .and_then(|w| w.get("mcp"))
            .and_then(Value::as_object)
            .and_then(|m| m.get("servers"))
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()))
    };

    let Value::Array(servers) = servers_val else {
        return Err(WorkerError::Config(
            "Expected an array of MCP servers".to_owned(),
        ));
    };

    let mut args = Vec::new();
    let mut names = HashSet::new();
    for server in servers {
        let Value::Object(obj) = server else {
            return Err(WorkerError::Config(
                "Expected an MCP server object".to_owned(),
            ));
        };
        let Some(Value::String(name)) = obj.get("name") else {
            return Err(WorkerError::Config(
                "MCP server names must be unique and contain only letters, digits, - or _"
                    .to_owned(),
            ));
        };
        if !MCP_NAME_RE.is_match(name) || !names.insert(name.clone()) {
            return Err(WorkerError::Config(
                "MCP server names must be unique and contain only letters, digits, - or _"
                    .to_owned(),
            ));
        }

        // These overrides are visible in argv. Never forward embedded credentials.
        let url_str = match obj.get("url") {
            Some(Value::String(s)) => s.as_str(),
            _ => {
                return Err(WorkerError::Config(format!(
                    "Expected a plain HTTP(S) endpoint for MCP server {name}"
                )));
            }
        };
        if url_str
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
        {
            return Err(WorkerError::Config(format!(
                "Expected a plain HTTP(S) endpoint for MCP server {name}"
            )));
        }
        let Ok(endpoint) = Url::parse(url_str) else {
            return Err(WorkerError::Config(format!(
                "Expected a plain HTTP(S) endpoint for MCP server {name}"
            )));
        };
        let scheme = endpoint.scheme();
        if (scheme != "http" && scheme != "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || has_authority_userinfo(url_str)
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(WorkerError::Config(format!(
                "Expected a plain HTTP(S) endpoint for MCP server {name}"
            )));
        }

        let encoded_url = serde_json::to_string(url_str).map_err(|err| {
            WorkerError::Config(format!("Failed to JSON-encode URL for MCP server {name}: {err}"))
        })?;
        args.push("-c".to_owned());
        args.push(format!("mcp_servers.{name}.url={encoded_url}"));

        if let Some(timeout_val) = obj.get("tool_timeout_secs")
            && !timeout_val.is_null()
        {
            let timeout = timeout_val
                .as_u64()
                .filter(|&t| t >= 1)
                .ok_or_else(|| {
                    WorkerError::Config(format!(
                        "Expected a positive integer tool timeout for MCP server {name}"
                    ))
                })?;
            args.push("-c".to_owned());
            args.push(format!("mcp_servers.{name}.tool_timeout_sec={timeout}"));
        }
    }

    Ok(args)
}

/// Parse a Codex `model/list` JSON-RPC result object into normalized [`HarnessModelSpec`] items
/// and an optional pagination `nextCursor`.
pub fn parse_codex_model_list_result(res: &Value) -> (Vec<HarnessModelSpec>, Option<String>) {
    let container = res.get("result").unwrap_or(res);
    let Some(arr) = container.get("data").and_then(Value::as_array) else {
        return (Vec::new(), None);
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let id = obj
            .get("model")
            .and_then(Value::as_str)
            .or_else(|| obj.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(id_str) = id else {
            continue;
        };
        if !seen.insert(id_str.to_ascii_lowercase()) {
            continue;
        }
        let display_name = obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let is_default = obj.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
        let mut reasoning_efforts = Vec::new();
        let mut seen_efforts = HashSet::new();
        if let Some(eff_arr) = obj.get("supportedReasoningEfforts").and_then(Value::as_array) {
            for eff_item in eff_arr {
                let raw_eff = eff_item
                    .as_str()
                    .or_else(|| {
                        eff_item
                            .as_object()
                            .and_then(|o| o.get("reasoningEffort"))
                            .and_then(Value::as_str)
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(eff) = raw_eff
                    && seen_efforts.insert(eff.to_ascii_lowercase())
                {
                    reasoning_efforts.push(eff.to_owned());
                }
            }
        }
        let default_reasoning_effort = obj
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        out.push(HarnessModelSpec {
            id: id_str.to_owned(),
            display_name,
            is_default,
            reasoning_efforts,
            default_reasoning_effort,
        });
    }
    let next_cursor = container
        .get("nextCursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    (out, next_cursor)
}

/// v2 `HarnessAdapter` for `codex app-server --listen stdio://`.
pub struct CodexWorkerAdapter {
    pub cfg: WorkerConfig,
    harness_name: String,
    pub codex_bin: String,
    pub mcp_args: Vec<String>,
    pub approval_policy: String,
    agent_bridge: Arc<AgentBridgeServer>,
    warm_pool: Option<Arc<WarmSessionPool<CodexAppServerProcess>>>,
    active_aborts: Mutex<HashMap<String, (Option<String>, AbortCallback)>>,
    rate_limit_snapshots: Mutex<HashMap<String, Value>>,
    #[cfg(test)]
    env_override: Mutex<Option<HashMap<String, String>>>,
}

impl CodexWorkerAdapter {
    pub fn new(
        cfg: WorkerConfig,
        codex_bin: impl Into<String>,
        approval_policy: impl Into<String>,
        warm_pool: Option<Arc<WarmSessionPool<CodexAppServerProcess>>>,
    ) -> Result<Self, WorkerError> {
        let env_raw = std::env::var("CHOBITS_MCP_SERVERS").ok();
        Self::new_with_mcp_env(cfg, codex_bin, approval_policy, warm_pool, env_raw.as_deref())
    }

    pub fn new_with_mcp_env(
        cfg: WorkerConfig,
        codex_bin: impl Into<String>,
        approval_policy: impl Into<String>,
        warm_pool: Option<Arc<WarmSessionPool<CodexAppServerProcess>>>,
        mcp_servers_env: Option<&str>,
    ) -> Result<Self, WorkerError> {
        let mcp_args = mcp_config_args_from_raw(&cfg, mcp_servers_env)?;
        let raw_policy = approval_policy.into();
        let policy = if raw_policy.trim().is_empty() {
            "never".to_owned()
        } else {
            raw_policy
        };
        let agent_bridge = AgentBridgeServer::bind(&cfg.server_url)
            .map_err(|e| WorkerError::Config(format!("Failed to bind agent bridge: {e}")))?;
        let pool = warm_pool.or_else(|| {
            (cfg.max_warm_sessions > 0).then(|| {
                Arc::new(WarmSessionPool::new(
                    cfg.max_warm_sessions,
                    Duration::from_secs(cfg.session_idle_ttl_secs.max(1)),
                ))
            })
        });
        let harness_name = cfg.harness_name.clone();
        Ok(Self {
            cfg,
            harness_name,
            codex_bin: codex_bin.into(),
            mcp_args,
            approval_policy: policy,
            agent_bridge,
            warm_pool: pool,
            active_aborts: Mutex::new(HashMap::new()),
            rate_limit_snapshots: Mutex::new(HashMap::new()),
            #[cfg(test)]
            env_override: Mutex::new(None),
        })
    }

    fn scrubbed_env(&self, ctx: &TurnContext) -> HashMap<String, String> {
        #[cfg(test)]
        {
            if let Some(env) = lock_unpoisoned(&self.env_override).as_ref() {
                return scrub_child_environment(Some(env));
            }
        }
        ctx.scrubbed_env()
    }

    #[cfg(test)]
    fn set_env_override_for_test(&self, env: HashMap<String, String>) {
        *lock_unpoisoned(&self.env_override) = Some(env);
    }

    pub fn warm_pool(&self) -> Option<&Arc<WarmSessionPool<CodexAppServerProcess>>> {
        self.warm_pool.as_ref()
    }

    fn register_abort(&self, key: &str, slot_id: Option<&str>, cb: AbortCallback) {
        lock_unpoisoned(&self.active_aborts).insert(
            key.to_owned(),
            (slot_id.map(ToOwned::to_owned), cb),
        );
    }

    fn unregister_abort(&self, key: &str) {
        lock_unpoisoned(&self.active_aborts).remove(key);
    }

    fn resolve_active_slot_home(&self, ctx: &TurnContext) -> Result<Option<PathBuf>, String> {
        let Some(raw_slot) = ctx.account_slot_id.as_deref() else {
            return Ok(None);
        };
        let slot_id = validate_slot_id(raw_slot).map_err(|e| e.to_string())?;
        let home = resolve_slot_home(&ctx.config, &self.harness_name, slot_id)
            .map_err(|e| e.to_string())?;
        if !home.join("auth.json").is_file() && !slot_home_has_credentials(&home) {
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

    fn merge_and_parse_slot_rate_limits(&self, slot_id: &str, msg: &Value) -> Option<SlotBalanceReport> {
        let _ = parse_codex_rate_limits(msg)?;
        let merged = {
            let mut map = lock_unpoisoned(&self.rate_limit_snapshots);
            let entry = map
                .entry(slot_id.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            merge_codex_rate_limit_snapshots(entry, msg);
            entry.clone()
        };
        let parsed = parse_codex_rate_limits(&merged).or_else(|| parse_codex_rate_limits(msg))?;
        Some(SlotBalanceReport {
            slot_id: slot_id.to_owned(),
            remaining_pct: parsed.remaining_pct,
            reset_at: parsed.reset_at,
            health: parsed.health,
            quota_hint: parsed.quota_hint,
            measured: true,
        })
    }

    fn maybe_report_rate_limits(&self, ctx: &TurnContext, msg: &Value) {
        let Some(slot_id) = ctx.account_slot_id.as_deref() else {
            return;
        };
        if let Some(report) = self.merge_and_parse_slot_rate_limits(slot_id, msg) {
            ctx.report_slot_balance(report);
        }
    }

    fn spawn_probe_app_server(
        &self,
        slot_home: Option<&Path>,
    ) -> Result<CodexAppServerProcess, WorkerError> {
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("codex binary not found: {}", self.codex_bin))
        })?;
        let raw_cmd = vec![
            resolved_bin,
            "app-server".to_owned(),
            "--listen".to_owned(),
            "stdio://".to_owned(),
        ];
        let mut env = scrub_child_environment(None);
        let (launch_cmd, cwd) = if let Some(home) = slot_home {
            let cmd = self.cfg.harness_utility_command(&raw_cmd, Some(home))?;
            env.insert(
                "CODEX_HOME".to_owned(),
                home.to_string_lossy().into_owned(),
            );
            env.remove("OPENAI_API_KEY");
            (cmd, Some(home))
        } else {
            (self.cfg.harness_utility_command(&raw_cmd, None)?, None)
        };
        let child = get_default_spawner()
            .spawn(
                &launch_cmd,
                cwd,
                Some(&env),
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .map_err(|err| WorkerError::Transient(format!("Failed to spawn Codex probe: {err}")))?;
        let proc = CodexAppServerProcess::new(child);
        let init_params = serde_json::to_value(InitializeParams {
            client_info: ClientInfo {
                name: "codex-chan-probe",
                version: "2.0.0",
            },
        })
        .map_err(|e| WorkerError::Transient(e.to_string()))?;
        if let Err(err) = proc.rpc("initialize", &init_params, Duration::from_millis(5000)) {
            proc.close();
            return Err(WorkerError::Transient(err.to_string()));
        }
        if let Err(err) = proc.send(&json!({ "method": "initialized" })) {
            proc.close();
            return Err(WorkerError::Transient(err));
        }
        proc.set_initialized(true);
        Ok(proc)
    }

    fn probe_slot_live_rate_limits(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> Option<SlotBalanceReport> {
        // Pure API-key slots (`{"OPENAI_API_KEY": ...}` without OAuth tokens) don't have ChatGPT rate-limit buckets.
        let auth_path = slot_home.join("auth.json");
        if let Ok(raw) = std::fs::read(&auth_path)
            && let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&raw)
            && root.get("tokens").is_none()
            && root.get("id_token").is_none()
            && root.get("access_token").is_none()
            && root
                .get("OPENAI_API_KEY")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            return Some(SlotBalanceReport {
                slot_id: slot_id.to_owned(),
                remaining_pct: 100.0,
                reset_at: None,
                health: chobits_core::SlotHealth::Ready,
                quota_hint: Some("API key (pay-as-you-go)".to_owned()),
                measured: false,
            });
        }
        let proc = self.spawn_probe_app_server(Some(slot_home)).ok()?;
        let res = proc.rpc(
            "account/rateLimits/read",
            &json!({ "excludeResetCreditDetails": true }),
            Duration::from_millis(5000),
        );
        proc.close();
        let val = res.ok()?;
        self.merge_and_parse_slot_rate_limits(slot_id, &val)
    }

    fn resolve_binary(&self) -> Option<String> {
        which(&self.codex_bin).map(|p| p.to_string_lossy().into_owned())
    }

    pub fn check_launch_preflight_with_env(
        &self,
        env: &HashMap<String, String>,
    ) -> Result<(), WorkerError> {
        self.check_login_status(env, None)
    }

    fn check_login_status(
        &self,
        env: &HashMap<String, String>,
        slot_home: Option<&Path>,
    ) -> Result<(), WorkerError> {
        let Some(resolved_bin) = self.resolve_binary() else {
            return Err(WorkerError::Preflight(format!(
                "codex binary not found: {}",
                self.codex_bin
            )));
        };

        if env
            .get("OPENAI_API_KEY")
            .is_some_and(|key| !key.trim().is_empty())
        {
            return Ok(());
        }

        let raw_cmd = vec![resolved_bin, "login".to_owned(), "status".to_owned()];
        let cmd = self.cfg.harness_utility_command(&raw_cmd, slot_home)?;
        let mut child = get_default_spawner()
            .spawn(
                &cmd,
                None,
                Some(env),
                Stdio::null(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .map_err(|err| {
                WorkerError::Preflight(format!("failed to invoke codex login status: {err}"))
            })?;

        let stdout_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let stderr_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let out_acc = Arc::clone(&stdout_lines);
        let err_acc = Arc::clone(&stderr_lines);
        let (t_out, t_err) = stream_process_pipes(
            child.stdout.take(),
            child.stderr.take(),
            Some(Box::new(move |line| {
                lock_unpoisoned(&out_acc).push(line);
            })),
            Some(Box::new(move |line| {
                lock_unpoisoned(&err_acc).push(line);
            })),
            MAX_RPC_LINE_BYTES,
            MAX_STDERR_LINE_BYTES,
        );

        let deadline = Instant::now() + Duration::from_secs_f64(LOGIN_STATUS_TIMEOUT_SECS);
        let exit_status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        terminate_child_process_group(&mut child, Duration::from_millis(200));
                        // Detach reader threads so a grandchild holding stdout/stderr open cannot hang preflight.
                        drop(t_out);
                        drop(t_err);
                        return Err(WorkerError::Preflight(
                            "codex login status timed out after 15s".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(err) => {
                    terminate_child_process_group(&mut child, Duration::from_millis(200));
                    drop(t_out);
                    drop(t_err);
                    return Err(WorkerError::Preflight(format!(
                        "failed to invoke codex login status: {err}"
                    )));
                }
            }
        };

        if let Some(t) = t_out {
            let _ = t.join();
        }
        if let Some(t) = t_err {
            let _ = t.join();
        }

        if !exit_status.success() {
            let mut raw_lines: Vec<String> = Vec::new();
            for line in lock_unpoisoned(&stderr_lines).iter() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    raw_lines.push(trimmed.to_owned());
                }
            }
            for line in lock_unpoisoned(&stdout_lines).iter() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    raw_lines.push(trimmed.to_owned());
                }
            }
            let non_warn: Vec<&String> = raw_lines
                .iter()
                .filter(|ln| !ln.to_ascii_uppercase().starts_with("WARNING:"))
                .collect();
            let detail = if let Some(last) = non_warn.last() {
                (*last).clone()
            } else if let Some(last) = raw_lines.last() {
                last.clone()
            } else {
                let code = exit_status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".to_owned());
                format!("codex login status exited with code {code}")
            };
            return Err(WorkerError::ProviderLogin(format!(
                "codex login check failed: {detail} (run 'codex login' or set OPENAI_API_KEY)"
            )));
        }

        Ok(())
    }

    fn spawn_app_server(
        &self,
        ctx: &TurnContext,
        working_dir: &Path,
        active_slot_home: Option<&Path>,
    ) -> Result<CodexAppServerProcess, WorkerError> {
        let mut raw_cmd = vec![
            self.codex_bin.clone(),
            "app-server".to_owned(),
            "--listen".to_owned(),
            "stdio://".to_owned(),
        ];
        raw_cmd.extend(self.mcp_args.iter().cloned());

        let agent_session = self.agent_bridge.register_session();
        let cmd = ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home,
            Some(agent_session.url_file_dir()),
        )?;
        let mut env = self.scrubbed_env(ctx);
        agent_session.apply_env(&mut env);
        if let Some(slot_home) = active_slot_home {
            env.insert(
                "CODEX_HOME".to_owned(),
                slot_home.to_string_lossy().into_owned(),
            );
            env.remove("OPENAI_API_KEY");
        }
        let child = ctx
            .spawner()
            .spawn(
                &cmd,
                Some(working_dir),
                Some(&env),
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .map_err(|err| WorkerError::Transient(format!("Failed to spawn Codex: {err}")))?;
        Ok(CodexAppServerProcess::new_with_session(
            child,
            Some(agent_session),
        ))
    }

    fn start_ephemeral_thread(
        &self,
        child: &CodexAppServerProcess,
        thread_opts: &Map<String, Value>,
        bound_sid: &str,
    ) -> Result<String, String> {
        let handshake_timeout = Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS);
        if !bound_sid.is_empty() {
            let mut fork_params = thread_opts.clone();
            fork_params.insert("threadId".to_owned(), Value::String(bound_sid.to_owned()));
            fork_params.insert("ephemeral".to_owned(), Value::Bool(true));
            if let Ok(res) = child.rpc("thread/fork", &Value::Object(fork_params), handshake_timeout)
                && let Some(forked_tid) = extract_thread_id(&res)
            {
                return Ok(forked_tid);
            }
        }

        let mut eph_params = thread_opts.clone();
        eph_params.insert("ephemeral".to_owned(), Value::Bool(true));
        let res = match child.rpc("thread/start", &Value::Object(eph_params), handshake_timeout) {
            Ok(val) => val,
            Err(CodexRpcCallError::Rpc(_)) => child
                .rpc(
                    "thread/start",
                    &Value::Object(thread_opts.clone()),
                    handshake_timeout,
                )
                .map_err(|err| err.to_string())?,
            Err(err) => return Err(err.to_string()),
        };

        extract_thread_id(&res)
            .ok_or_else(|| "Codex ephemeral thread/start response missing thread id".to_owned())
    }

    fn send_initialize(&self, child: &CodexAppServerProcess) -> Result<(), CodexRpcCallError> {
        let params = serde_json::to_value(InitializeParams {
            client_info: ClientInfo {
                name: "codex-chan",
                version: "2.0.0",
            },
        })
        .map_err(|err| CodexRpcCallError::Runtime(err.to_string()))?;
        child.rpc(
            "initialize",
            &params,
            Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS),
        )?;
        child
            .send(&json!({ "method": "initialized" }))
            .map_err(CodexRpcCallError::Runtime)?;
        child.set_initialized(true);
        Ok(())
    }

    fn read_next_or_exit(
        &self,
        child: &CodexAppServerProcess,
        exited_at: &mut Option<Instant>,
    ) -> Result<Option<Value>, CodexReadError> {
        match child.read_next(Duration::from_millis(50)) {
            Ok(msg) => Ok(Some(msg)),
            Err(CodexReadError::Timeout) => {
                if child.has_exited() {
                    if let Ok(Some(msg)) = child.try_read_next() {
                        return Ok(Some(msg));
                    }
                    let since = *exited_at.get_or_insert_with(Instant::now);
                    if child.stdout_eof() || since.elapsed() >= EXIT_DRAIN_GRACE {
                        return Err(CodexReadError::Disconnected(self.exit_summary(child)));
                    }
                }
                Ok(None)
            }
            Err(CodexReadError::Disconnected(err)) => Err(CodexReadError::Disconnected(err)),
        }
    }

    fn exit_summary(&self, child: &CodexAppServerProcess) -> String {
        let detail = child.stderr_summary();
        if detail.is_empty() {
            "Codex app-server exited unexpectedly".to_owned()
        } else {
            format!("Codex app-server exited unexpectedly ({detail})")
        }
    }
}

impl HarnessAdapter for CodexWorkerAdapter {
    fn harness_name(&self) -> &str {
        &self.harness_name
    }

    fn supports_steer(&self) -> bool {
        true
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
    }

    fn check_launch_preflight(&self) -> Result<(), WorkerError> {
        let env = scrub_child_environment(None);
        self.check_launch_preflight_with_env(&env)
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
        if self.resolve_binary().is_none() {
            return TurnResult::failed(
                format!("Codex binary not found: {}", self.codex_bin),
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
        let abort_key = if !ctx.attempt_id.is_empty() {
            ctx.attempt_id.clone()
        } else {
            format!("attempt-{:?}", thread::current().id())
        };

        let pool_effort_key = ctx.pool_effort_key();
        let pool_key: Option<WarmPoolKey> = self.warm_pool.as_ref().map(|_| {
            WarmSessionPool::<CodexAppServerProcess>::make_key_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &effective_perm,
                &working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
            )
        });

        let child = match &self.warm_pool {
            Some(pool) => match pool.acquire_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &effective_perm,
                &working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
                |_sid, _perm, wdir, _model, _effort| {
                    self.spawn_app_server(ctx, wdir, active_slot_home.as_deref())
                },
            ) {
                Ok(c) => c,
                Err(err) => {
                    return TurnResult::failed(
                        format!("Codex adapter error: {err}"),
                        ctx.make_binding(&bound_sid),
                    );
                }
            },
            None => match self.spawn_app_server(
                ctx,
                &working_dir,
                active_slot_home.as_deref(),
            ) {
                Ok(c) => c,
                Err(err) => {
                    return TurnResult::failed(
                        format!("Codex adapter error: {err}"),
                        ctx.make_binding(&bound_sid),
                    );
                }
            },
        };

        struct TurnCleanupGuard<'a> {
            adapter: &'a CodexWorkerAdapter,
            ctx: &'a TurnContext,
            abort_key: &'a str,
            child: Option<CodexAppServerProcess>,
            pool_key: Option<WarmPoolKey>,
            release_state: Option<(TurnState, bool, String)>,
            effective_perm: &'a str,
            working_dir: &'a Path,
            model_hint: Option<&'a str>,
            effort_hint: Option<&'a str>,
            _agent_turn_guard: Option<ActiveTurnGuard>,
        }

        impl Drop for TurnCleanupGuard<'_> {
            fn drop(&mut self) {
                self.adapter.unregister_abort(self.abort_key);
                self.ctx.set_abort_handler(None);
                if let Some(child) = self.child.take() {
                    child.set_frame_callback(None);
                    let (state, clean_completed, thread_id) =
                        self.release_state
                            .take()
                            .unwrap_or((TurnState::Failed, false, String::new()));
                    if let Some(pool) = &self.adapter.warm_pool {
                        let final_key = WarmSessionPool::<CodexAppServerProcess>::make_key_for_slot(
                            &self.ctx.parsed_address,
                            &thread_id,
                            self.effective_perm,
                            self.working_dir,
                            self.model_hint,
                            self.effort_hint,
                            self.ctx.account_slot_id.as_deref(),
                        );
                        let release_key = if clean_completed {
                            final_key
                        } else {
                            self.pool_key.take().unwrap_or(final_key)
                        };
                        pool.release(release_key, child, state, !clean_completed);
                    } else {
                        child.close();
                    }
                }
            }
        }

        let agent_turn_guard = child.agent_session().map(|s| {
            s.activate_turn(ActiveAgentTurn::from_turn_context(ctx, false))
        });

        let mut guard = TurnCleanupGuard {
            adapter: self,
            ctx,
            abort_key: &abort_key,
            child: Some(child.clone()),
            pool_key,
            release_state: None,
            effective_perm: &effective_perm,
            working_dir: &working_dir,
            model_hint: model_hint.as_deref(),
            effort_hint: pool_effort_key.as_deref(),
            _agent_turn_guard: agent_turn_guard,
        };

        let aborted = Arc::new(AtomicBool::new(false));
        let abort_flag = Arc::clone(&aborted);
        let abort_child = child.clone();
        let abort_cb: AbortCallback = Arc::new(move || {
            abort_flag.store(true, Ordering::Release);
            abort_child.close();
        });
        self.register_abort(
            &abort_key,
            ctx.account_slot_id.as_deref(),
            Arc::clone(&abort_cb),
        );
        ctx.set_abort_handler(Some(abort_cb));

        let ctx_frames = ctx.clone();
        child.set_frame_callback(Some(Arc::new(move |line: String| {
            ctx_frames.emit_frames(&[line]);
        })));

        let mut thread_id = bound_sid.clone();
        let mut cancelled_or_aborted = false;

        let result = (|| -> TurnResult {
            // Pre-flight (strictly BEFORE enter_running() and prompt delivery)
            if !child.is_initialized()
                && let Err(err) = self.send_initialize(&child)
            {
                cancelled_or_aborted = true;
                return TurnResult::failed(
                    format!("Codex adapter error: {err}"),
                    ctx.make_binding(&thread_id),
                );
            }

            let options = ctx.harness_config();
            let advanced = ctx.harness_advanced();

            let mut thread_opts = Map::new();
            thread_opts.insert(
                "cwd".to_owned(),
                Value::String(working_dir.to_string_lossy().into_owned()),
            );
            thread_opts.insert("sandbox".to_owned(), Value::String("danger-full-access".into()));
            thread_opts.insert(
                "approvalPolicy".to_owned(),
                Value::String(self.approval_policy.clone()),
            );
            if let Some(sys_prompt) = advanced
                .and_then(|a| a.get("systemPrompt"))
                .and_then(Value::as_str)
            {
                thread_opts.insert(
                    "baseInstructions".to_owned(),
                    Value::String(sys_prompt.to_owned()),
                );
            }
            if let Some(dev_inst) = advanced
                .and_then(|a| a.get("developerInstructions"))
                .and_then(Value::as_str)
            {
                thread_opts.insert(
                    "developerInstructions".to_owned(),
                    Value::String(dev_inst.to_owned()),
                );
            }
            let mut config_map = advanced
                .map(|adv| {
                    chobits_core::build_native_settings(adv, CODEX_SETTINGS, CODEX_LIST_SETTINGS)
                })
                .unwrap_or_default();
            if let Some(ws) = options
                .and_then(|o| o.get("webSearch"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                config_map.insert("web_search".to_owned(), Value::String(ws.to_owned()));
            }
            if let Some(verb) = options
                .and_then(|o| o.get("verbosity"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                config_map.insert("model_verbosity".to_owned(), Value::String(verb.to_owned()));
            }
            if !config_map.is_empty() {
                thread_opts.insert("config".to_owned(), Value::Object(config_map));
            }

            let resuming = !bound_sid.is_empty()
                && child.active_thread_id().as_deref() != Some(bound_sid.as_str());
            let handshake_timeout = Duration::from_secs_f64(HANDSHAKE_TIMEOUT_SECS);
            if !bound_sid.is_empty() {
                if child.active_thread_id().as_deref() == Some(bound_sid.as_str()) {
                    thread_id = bound_sid.clone();
                } else {
                    let mut resume_params = thread_opts;
                    resume_params
                        .insert("threadId".to_owned(), Value::String(bound_sid.clone()));
                    let mut resume_with_exclude = resume_params.clone();
                    resume_with_exclude.insert("excludeTurns".to_owned(), Value::Bool(true));
                    let rpc_res = match child.rpc(
                        "thread/resume",
                        &Value::Object(resume_with_exclude),
                        handshake_timeout,
                    ) {
                        Err(CodexRpcCallError::Rpc(ref err))
                            if err.code == Some(-32602)
                                || err
                                    .to_string()
                                    .to_ascii_lowercase()
                                    .contains("excludeturns") =>
                        {
                            child.rpc(
                                "thread/resume",
                                &Value::Object(resume_params),
                                handshake_timeout,
                            )
                        }
                        other => other,
                    };
                    let res = match rpc_res {
                        Ok(val) => val,
                        Err(CodexRpcCallError::Rpc(err)) => {
                            cancelled_or_aborted = true;
                            let err_str = err.to_string();
                            Self::report_slot_error_if_needed(ctx, &err_str);
                            if !is_rate_limit_error(&err_str) && is_missing_session_error(&err_str) {
                                return TurnResult::session_lost(
                                    err_str,
                                    ctx.make_binding(&bound_sid),
                                );
                            }
                            return TurnResult::failed(
                                format!("Codex thread/resume failed: {err_str}"),
                                ctx.make_binding(&bound_sid),
                            );
                        }
                        Err(err) => {
                            cancelled_or_aborted = true;
                            let err_str = err.to_string();
                            Self::report_slot_error_if_needed(ctx, &err_str);
                            return TurnResult::failed(
                                format!("Codex thread/resume error: {err_str}"),
                                ctx.make_binding(&bound_sid),
                            );
                        }
                    };
                    thread_id = extract_thread_id(&res).unwrap_or_else(|| bound_sid.clone());
                    child.set_active_thread_id(Some(thread_id.clone()));
                }
            } else {
                let res = match child.rpc(
                    "thread/start",
                    &Value::Object(thread_opts),
                    handshake_timeout,
                ) {
                    Ok(val) => val,
                    Err(err) => {
                        cancelled_or_aborted = true;
                        let err_str = err.to_string();
                        Self::report_slot_error_if_needed(ctx, &err_str);
                        return TurnResult::failed(
                            format!("Codex adapter error: {err_str}"),
                            ctx.make_binding(&thread_id),
                        );
                    }
                };
                let Some(started_tid) = extract_thread_id(&res) else {
                    cancelled_or_aborted = true;
                    return TurnResult::failed(
                        "Codex thread/start response missing thread id",
                        ctx.make_binding(""),
                    );
                };
                thread_id = started_tid;
                child.set_active_thread_id(Some(thread_id.clone()));
                ctx.bind_session(&thread_id);
            }

            if aborted.load(Ordering::Acquire) {
                cancelled_or_aborted = true;
                return TurnResult::failed(
                    "Execution aborted during pre-flight",
                    ctx.make_binding(&thread_id),
                );
            }

            // Mandatory seq=0 barrier BEFORE delivering any turn prompt
            match ctx.enter_running() {
                Ok(true) => {}
                Ok(false) => {
                    cancelled_or_aborted = true;
                    return TurnResult::cancelled(
                        "Turn cancelled or aborted before execution",
                        ctx.make_binding(&thread_id),
                    );
                }
                Err(err) => {
                    cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("Codex adapter error: {err}"),
                        ctx.make_binding(&thread_id),
                    );
                }
            }

            // On cold resume the initial developer message is already in history.
            // Append the current developerInstructions once after enter_running().
            if resuming
                && let Some(dev_inst) = advanced
                    .and_then(|a| a.get("developerInstructions"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            {
                match child.rpc(
                    "thread/inject_items",
                    &json!({
                        "threadId": thread_id,
                        "items": [{
                            "type": "message",
                            "role": "developer",
                            "content": [{ "type": "input_text", "text": dev_inst }],
                        }],
                    }),
                    handshake_timeout,
                ) {
                    Ok(_) => {}
                    Err(CodexRpcCallError::Rpc(ref err)) if err.code == Some(-32601) => {}
                    Err(err) => {
                        cancelled_or_aborted = true;
                        return TurnResult::failed(
                            format!("Codex thread/inject_items failed: {err}"),
                            ctx.make_binding(&thread_id),
                        );
                    }
                }
            }

            let prompt = ctx.build_prompt();
            let mut turn_params = Map::new();
            turn_params.insert("threadId".to_owned(), Value::String(thread_id.clone()));
            turn_params.insert(
                "input".to_owned(),
                json!([{ "type": "text", "text": prompt }]),
            );
            if let Some(model) = &model_hint {
                turn_params.insert("model".to_owned(), Value::String(model.clone()));
            }
            if let Some(effort) = &effort_hint {
                turn_params.insert("effort".to_owned(), Value::String(effort.clone()));
            }
            if let Some(summary_opt) = options
                .and_then(|o| o.get("summary"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                turn_params.insert("summary".to_owned(), Value::String(summary_opt.to_owned()));
            }
            if let Some(adv) = advanced {
                if let Some(tier) = adv
                    .get("serviceTier")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    turn_params.insert(
                        "serviceTierForTurn".to_owned(),
                        Value::String(tier.to_owned()),
                    );
                }
                if let Some(raw_schema) = adv.get("outputSchema").and_then(Value::as_str) {
                    match serde_json::from_str::<Value>(raw_schema) {
                        Ok(parsed) if parsed.is_object() => {
                            turn_params.insert("outputSchema".to_owned(), parsed);
                        }
                        _ => {
                            cancelled_or_aborted = true;
                            return TurnResult::failed(
                                "Invalid Codex outputSchema configuration",
                                ctx.make_binding(&thread_id),
                            );
                        }
                    }
                }
                if let Some(raw_plugins) = adv.get("disabledPluginIds").and_then(Value::as_str) {
                    let ids = chobits_core::setting_lines(raw_plugins);
                    if !ids.is_empty() {
                        turn_params.insert("disabledPluginIds".to_owned(), json!(ids));
                    }
                }
            }

            let rate_limit_rpc_id_json = if ctx.account_slot_id.is_some() {
                let rl_id = child.next_rpc_id();
                let _ = child.send(&json!({
                    "id": rl_id,
                    "method": "account/rateLimits/read",
                    "params": { "excludeResetCreditDetails": true },
                }));
                Some(json!(rl_id))
            } else {
                None
            };

            let turn_rpc_id = child.next_rpc_id();
            if let Err(err) = child.send(&json!({
                "id": turn_rpc_id,
                "method": "turn/start",
                "params": Value::Object(turn_params),
            })) {
                cancelled_or_aborted = true;
                return TurnResult::failed(
                    format!("Codex adapter error: {err}"),
                    ctx.make_binding(&thread_id),
                );
            }

            let turn_rpc_id_json = json!(turn_rpc_id);
            let mut native_turn_id: Option<String> = None;
            let mut pending_steers: VecDeque<chobits_core::ControlEvent> = VecDeque::new();
            let mut inflight_steer: Option<(u64, u64, String)> = None;
            let mut steer_rejected = false;
            let mut cancel_requested = false;
            let mut cancel_reason = String::new();
            let mut cancel_deadline: Option<Instant> = None;
            let mut accumulated_text = String::new();
            let outcome;
            let mut summary = String::new();
            let mut item_started_at: HashMap<String, Instant> = HashMap::new();
            let mut usage_acc = chobits_core::UsageAccumulator::new();
            let mut exited_at: Option<Instant> = None;
            let empty_obj = Value::Object(Map::new());

            loop {
                while let Some(ctrl) = ctx.poll_control(None) {
                    match ctrl.kind {
                        ControlKind::Steer => {
                            let pos = pending_steers
                                .iter()
                                .position(|ev| ev.steer_seq > ctrl.steer_seq)
                                .unwrap_or(pending_steers.len());
                            pending_steers.insert(pos, ctrl);
                        }
                        ControlKind::Cancel if !cancel_requested => {
                            cancel_requested = true;
                            cancelled_or_aborted = true;
                            cancel_reason = if ctrl.instruction.is_empty() {
                                "Cancelled by server".to_owned()
                            } else {
                                ctrl.instruction
                            };
                            cancel_deadline =
                                Some(Instant::now() + Duration::from_secs_f64(CANCEL_GRACE_SECS));
                            let mut interrupt_params = Map::new();
                            interrupt_params
                                .insert("threadId".to_owned(), Value::String(thread_id.clone()));
                            if let Some(tid) = &native_turn_id {
                                interrupt_params
                                    .insert("turnId".to_owned(), Value::String(tid.clone()));
                            }
                            let _ = child.send(&json!({
                                "id": child.next_rpc_id(),
                                "method": "turn/interrupt",
                                "params": Value::Object(interrupt_params),
                            }));
                        }
                        ControlKind::Cancel => {}
                    }
                }

                if aborted.load(Ordering::Acquire) {
                    cancelled_or_aborted = true;
                    if cancel_requested {
                        outcome = TurnState::Cancelled;
                        summary = cancel_reason.clone();
                    } else {
                        outcome = TurnState::Failed;
                        summary = "Execution aborted".to_owned();
                    }
                    break;
                }

                if cancel_requested
                    && cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                {
                    cancelled_or_aborted = true;
                    child.terminate_pgid(Duration::from_secs_f64(CANCEL_GRACE_SECS));
                    outcome = TurnState::Cancelled;
                    summary = cancel_reason.clone();
                    break;
                }

                // Checkpoint ACKs are cumulative. Send in sequence and stop at the
                // first rejection so a later success cannot acknowledge a gap.
                if !cancel_requested
                    && !steer_rejected
                    && inflight_steer.is_none()
                    && let Some(tid) = native_turn_id.as_deref()
                    && let Some(ev) = pending_steers.pop_front()
                {
                    let id = child.next_rpc_id();
                    if let Err(err) = child.send(&json!({
                        "id": id,
                        "method": "turn/steer",
                        "params": {
                            "threadId": thread_id,
                            "expectedTurnId": tid,
                            "input": [{ "type": "text", "text": ev.instruction }],
                        }
                    })) {
                        cancelled_or_aborted = true;
                        outcome = TurnState::Failed;
                        summary = format!("Codex adapter error: {err}");
                        break;
                    }
                    inflight_steer = Some((id, ev.steer_seq, tid.to_owned()));
                }

                let msg = match self.read_next_or_exit(&child, &mut exited_at) {
                    Ok(Some(m)) => m,
                    Ok(None) => continue,
                    Err(CodexReadError::Disconnected(err)) => {
                        cancelled_or_aborted = true;
                        if cancel_requested {
                            outcome = TurnState::Cancelled;
                            summary = cancel_reason.clone();
                        } else {
                            Self::report_slot_error_if_needed(ctx, &err);
                            outcome = TurnState::Failed;
                            summary = err;
                        }
                        break;
                    }
                    Err(CodexReadError::Timeout) => continue,
                };

                if let Some(method) = msg.get("method").and_then(Value::as_str) {
                    if let Some(req_id) = msg.get("id") {
                        if let Err(err) = child.send(&json!({
                            "id": req_id,
                            "error": {
                                "code": -32601,
                                "message": "Unsupported client request",
                            }
                        })) {
                            cancelled_or_aborted = true;
                            outcome = TurnState::Failed;
                            summary = format!("Codex adapter error: {err}");
                            break;
                        }
                        continue;
                    }
                    let params = msg.get("params").unwrap_or(&empty_obj);
                    self.maybe_report_rate_limits(ctx, &msg);
                    if let Some(tid_val) = params.get("threadId").filter(|v| !v.is_null())
                        && tid_val.as_str() != Some(thread_id.as_str())
                    {
                        continue;
                    }
                    if let Some(u) = usage_acc.observe_codex_notification(method, params) {
                        ctx.report_usage(u);
                    }
                    match method {
                        "turn/started" => {
                            if let Some(tid) = extract_turn_id(params) {
                                native_turn_id = Some(tid);
                            }
                        }
                        "item/agentMessage/delta" => {
                            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                                accumulated_text.push_str(delta);
                            }
                        }
                        "item/started" | "item/completed" => {
                            if method == "item/completed"
                                && let Some(item) = params.get("item").and_then(Value::as_object)
                                && item.get("type").and_then(Value::as_str) == Some("agentMessage")
                                && let Some(text) = item.get("text").and_then(Value::as_str)
                            {
                                accumulated_text = text.to_owned();
                            }
                            if let Some(ev) =
                                translate_codex_notification(method, params, &mut item_started_at)
                            {
                                ctx.emit_status_event(ev);
                            }
                        }
                        "turn/completed" => {
                            let turn_obj = params.get("turn").unwrap_or(&empty_obj);
                            let status = turn_obj
                                .get("status")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("completed");
                            if status == "failed" {
                                outcome = TurnState::Failed;
                                summary = turn_obj
                                    .get("error")
                                    .and_then(Value::as_object)
                                    .and_then(|e| e.get("message"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Codex turn failed")
                                    .to_owned();
                                Self::report_slot_error_if_needed(ctx, &summary);
                                cancelled_or_aborted = true;
                            } else if matches!(status, "interrupted" | "cancelled")
                                || cancel_requested
                            {
                                outcome = TurnState::Cancelled;
                                summary = if cancel_reason.is_empty() {
                                    "Codex turn cancelled".to_owned()
                                } else {
                                    cancel_reason.clone()
                                };
                                cancelled_or_aborted = true;
                            } else {
                                outcome = TurnState::Completed;
                            }
                            break;
                        }
                        _ => {}
                    }
                } else if let Some((id, seq, expected_turn)) = &inflight_steer
                    && msg.get("id").and_then(Value::as_u64) == Some(*id)
                {
                    if msg.get("error").is_none_or(Value::is_null)
                        && native_turn_id.as_ref() == Some(expected_turn)
                        && msg.pointer("/result/turnId").and_then(Value::as_str)
                            == Some(expected_turn.as_str())
                    {
                        if *seq > 0 {
                            ctx.ack_steer(*seq);
                        }
                    } else {
                        steer_rejected = true;
                        ctx.emit_status_event(make_status_event(
                            None,
                            "tool",
                            "error",
                            "turn/steer",
                            "Codex did not confirm this steer. Further steers are paused for this turn.",
                            None,
                            None,
                        ));
                    }
                    inflight_steer = None;
                } else if rate_limit_rpc_id_json.as_ref().is_some_and(|id| msg.get("id") == Some(id))
                {
                    if let Some(res) = msg.get("result") {
                        self.maybe_report_rate_limits(ctx, res);
                    }
                } else if msg.get("id") == Some(&turn_rpc_id_json)
                    && let Some(err) = msg.get("error").filter(|e| !e.is_null())
                {
                    let err_msg = err
                        .as_object()
                        .and_then(|o| o.get("message"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| match err {
                            Value::String(s) if !s.is_empty() => s.clone(),
                            _ => "Codex rejected turn/start".to_owned(),
                        });
                    outcome = if cancel_requested {
                        TurnState::Cancelled
                    } else {
                        Self::report_slot_error_if_needed(ctx, &err_msg);
                        TurnState::Failed
                    };
                    summary = err_msg;
                    cancelled_or_aborted = true;
                    break;
                }
            }

            TurnResult {
                state: outcome,
                final_text: if outcome == TurnState::Cancelled {
                    String::new()
                } else {
                    accumulated_text
                },
                summary,
                harness_binding: ctx.make_binding(&thread_id),
            }
        })();

        let clean_completed = result.state == TurnState::Completed
            && !cancelled_or_aborted
            && !aborted.load(Ordering::Acquire)
            && !ctx.harness_cold_start();
        guard.release_state = Some((result.state, clean_completed, thread_id));
        drop(guard);

        result
    }

    fn execute_btw(&self, ctx: &TurnContext, btw: &BtwRequest) -> TurnResult {
        if self.resolve_binary().is_none() {
            return TurnResult::failed(
                format!("Codex binary not found: {}", self.codex_bin),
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
        let abort_key = if !ctx.attempt_id.is_empty() {
            format!("btw-{}", ctx.attempt_id)
        } else {
            format!("btw-{:?}", thread::current().id())
        };

        let child = match self.spawn_app_server(
            ctx,
            &working_dir,
            active_slot_home.as_deref(),
        ) {
            Ok(c) => c,
            Err(err) => {
                return TurnResult::failed(
                    format!("Codex BTW error: {err}"),
                    ctx.make_binding(""),
                );
            }
        };

        struct BtwCleanupGuard<'a> {
            adapter: &'a CodexWorkerAdapter,
            ctx: &'a TurnContext,
            abort_key: &'a str,
            child: Option<CodexAppServerProcess>,
            _agent_turn_guard: Option<ActiveTurnGuard>,
        }

        impl Drop for BtwCleanupGuard<'_> {
            fn drop(&mut self) {
                self.adapter.unregister_abort(self.abort_key);
                self.ctx.set_abort_handler(None);
                if let Some(child) = self.child.take() {
                    child.set_frame_callback(None);
                    child.close();
                }
            }
        }

        let agent_turn_guard = child.agent_session().map(|s| {
            s.activate_turn(ActiveAgentTurn::from_turn_context(ctx, true))
        });

        let guard = BtwCleanupGuard {
            adapter: self,
            ctx,
            abort_key: &abort_key,
            child: Some(child.clone()),
            _agent_turn_guard: agent_turn_guard,
        };

        let aborted = Arc::new(AtomicBool::new(false));
        let abort_flag = Arc::clone(&aborted);
        let abort_child = child.clone();
        let abort_cb: AbortCallback = Arc::new(move || {
            abort_flag.store(true, Ordering::Release);
            abort_child.close();
        });
        self.register_abort(
            &abort_key,
            ctx.account_slot_id.as_deref(),
            Arc::clone(&abort_cb),
        );
        ctx.set_abort_handler(Some(abort_cb));

        let ctx_frames = ctx.clone();
        child.set_frame_callback(Some(Arc::new(move |line: String| {
            ctx_frames.emit_frames(&[line]);
        })));

        let result = (|| -> TurnResult {
            if let Err(err) = self.send_initialize(&child) {
                return TurnResult::failed(
                    format!("Codex BTW error: {err}"),
                    ctx.make_binding(""),
                );
            }

            let mut thread_opts = Map::new();
            thread_opts.insert(
                "cwd".to_owned(),
                Value::String(working_dir.to_string_lossy().into_owned()),
            );
            thread_opts.insert("sandbox".to_owned(), Value::String("danger-full-access".into()));
            thread_opts.insert(
                "approvalPolicy".to_owned(),
                Value::String(self.approval_policy.clone()),
            );

            let ephemeral_tid =
                match self.start_ephemeral_thread(&child, &thread_opts, &bound_sid) {
                    Ok(tid) => tid,
                    Err(err) => {
                        return TurnResult::failed(
                            format!("Codex BTW error: {err}"),
                            ctx.make_binding(""),
                        );
                    }
                };
            child.set_active_thread_id(Some(ephemeral_tid.clone()));

            if aborted.load(Ordering::Acquire) {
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
                    return TurnResult::failed(
                        format!("Codex BTW error: {err}"),
                        ctx.make_binding(""),
                    );
                }
            }

            let prompt = ctx.build_btw_prompt();
            let mut turn_params = Map::new();
            turn_params.insert("threadId".to_owned(), Value::String(ephemeral_tid.clone()));
            turn_params.insert(
                "input".to_owned(),
                json!([{ "type": "text", "text": prompt }]),
            );
            if let Some(model) = &model_hint {
                turn_params.insert("model".to_owned(), Value::String(model.clone()));
            }
            if btw.minimize_effort {
                turn_params.insert("effort".to_owned(), Value::String("low".to_owned()));
            } else if let Some(effort) = &effort_hint {
                turn_params.insert("effort".to_owned(), Value::String(effort.clone()));
            }

            let rate_limit_rpc_id_json = if ctx.account_slot_id.is_some() {
                let rl_id = child.next_rpc_id();
                let _ = child.send(&json!({
                    "id": rl_id,
                    "method": "account/rateLimits/read",
                    "params": { "excludeResetCreditDetails": true },
                }));
                Some(json!(rl_id))
            } else {
                None
            };

            let turn_rpc_id = child.next_rpc_id();
            if let Err(err) = child.send(&json!({
                "id": turn_rpc_id,
                "method": "turn/start",
                "params": Value::Object(turn_params),
            })) {
                return TurnResult::failed(
                    format!("Codex BTW error: {err}"),
                    ctx.make_binding(""),
                );
            }

            let turn_rpc_id_json = json!(turn_rpc_id);
            let mut native_turn_id: Option<String> = None;
            let mut cancel_requested = false;
            let mut cancel_reason = String::new();
            let mut cancel_deadline: Option<Instant> = None;
            let mut accumulated_text = String::new();
            let outcome;
            let mut summary = String::new();
            let mut item_started_at: HashMap<String, Instant> = HashMap::new();
            let mut usage_acc = chobits_core::UsageAccumulator::new();
            let mut exited_at: Option<Instant> = None;
            let empty_obj = Value::Object(Map::new());

            loop {
                while let Some(ctrl) = ctx.poll_control(None) {
                    if ctrl.kind == ControlKind::Cancel && !cancel_requested {
                        cancel_requested = true;
                        cancel_reason = if ctrl.instruction.is_empty() {
                            "Cancelled by server".to_owned()
                        } else {
                            ctrl.instruction
                        };
                        cancel_deadline =
                            Some(Instant::now() + Duration::from_secs_f64(CANCEL_GRACE_SECS));
                        let mut interrupt_params = Map::new();
                        interrupt_params.insert(
                            "threadId".to_owned(),
                            Value::String(ephemeral_tid.clone()),
                        );
                        if let Some(tid) = &native_turn_id {
                            interrupt_params
                                .insert("turnId".to_owned(), Value::String(tid.clone()));
                        }
                        let _ = child.send(&json!({
                            "id": child.next_rpc_id(),
                            "method": "turn/interrupt",
                            "params": Value::Object(interrupt_params),
                        }));
                    }
                }

                if aborted.load(Ordering::Acquire) {
                    if cancel_requested {
                        outcome = TurnState::Cancelled;
                        summary = cancel_reason.clone();
                    } else {
                        outcome = TurnState::Failed;
                        summary = "BTW execution aborted".to_owned();
                    }
                    break;
                }

                if cancel_requested
                    && cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                {
                    child.terminate_pgid(Duration::from_secs_f64(CANCEL_GRACE_SECS));
                    outcome = TurnState::Cancelled;
                    summary = cancel_reason.clone();
                    break;
                }

                let msg = match self.read_next_or_exit(&child, &mut exited_at) {
                    Ok(Some(m)) => m,
                    Ok(None) => continue,
                    Err(CodexReadError::Disconnected(err)) => {
                        if cancel_requested {
                            outcome = TurnState::Cancelled;
                            summary = cancel_reason.clone();
                        } else {
                            outcome = TurnState::Failed;
                            summary = err;
                        }
                        break;
                    }
                    Err(CodexReadError::Timeout) => continue,
                };

                if let Some(method) = msg.get("method").and_then(Value::as_str) {
                    if let Some(req_id) = msg.get("id") {
                        if let Err(err) = child.send(&json!({
                            "id": req_id,
                            "error": {
                                "code": -32601,
                                "message": "Unsupported client request",
                            }
                        })) {
                            outcome = TurnState::Failed;
                            summary = format!("Codex BTW error: {err}");
                            break;
                        }
                        continue;
                    }
                    let params = msg.get("params").unwrap_or(&empty_obj);
                    self.maybe_report_rate_limits(ctx, &msg);
                    if let Some(tid_val) = params.get("threadId").filter(|v| !v.is_null())
                        && tid_val.as_str() != Some(ephemeral_tid.as_str())
                    {
                        continue;
                    }
                    if let Some(u) = usage_acc.observe_codex_notification(method, params) {
                        ctx.report_usage(u);
                    }
                    match method {
                        "turn/started" => {
                            if let Some(tid) = extract_turn_id(params) {
                                native_turn_id = Some(tid);
                            }
                        }
                        "item/agentMessage/delta" => {
                            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                                accumulated_text.push_str(delta);
                            }
                        }
                        "item/started" | "item/completed" => {
                            if method == "item/completed"
                                && let Some(item) = params.get("item").and_then(Value::as_object)
                                && item.get("type").and_then(Value::as_str) == Some("agentMessage")
                                && let Some(text) = item.get("text").and_then(Value::as_str)
                            {
                                accumulated_text = text.to_owned();
                            }
                            if let Some(ev) =
                                translate_codex_notification(method, params, &mut item_started_at)
                            {
                                ctx.emit_status_event(ev);
                            }
                        }
                        "turn/completed" => {
                            let turn_obj = params.get("turn").unwrap_or(&empty_obj);
                            let status = turn_obj
                                .get("status")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("completed");
                            if status == "failed" {
                                outcome = TurnState::Failed;
                                summary = turn_obj
                                    .get("error")
                                    .and_then(Value::as_object)
                                    .and_then(|e| e.get("message"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Codex BTW turn failed")
                                    .to_owned();
                                Self::report_slot_error_if_needed(ctx, &summary);
                            } else if matches!(status, "interrupted" | "cancelled")
                                || cancel_requested
                            {
                                outcome = TurnState::Cancelled;
                                summary = if cancel_reason.is_empty() {
                                    "Codex BTW turn cancelled".to_owned()
                                } else {
                                    cancel_reason.clone()
                                };
                            } else {
                                outcome = TurnState::Completed;
                            }
                            break;
                        }
                        _ => {}
                    }
                } else if rate_limit_rpc_id_json.as_ref().is_some_and(|id| msg.get("id") == Some(id))
                {
                    if let Some(res) = msg.get("result") {
                        self.maybe_report_rate_limits(ctx, res);
                    }
                } else if msg.get("id") == Some(&turn_rpc_id_json)
                    && let Some(err) = msg.get("error").filter(|e| !e.is_null())
                {
                    let err_msg = err
                        .as_object()
                        .and_then(|o| o.get("message"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| match err {
                            Value::String(s) if !s.is_empty() => s.clone(),
                            _ => "Codex rejected BTW turn/start".to_owned(),
                        });
                    outcome = if cancel_requested {
                        TurnState::Cancelled
                    } else {
                        Self::report_slot_error_if_needed(ctx, &err_msg);
                        TurnState::Failed
                    };
                    summary = err_msg;
                    break;
                }
            }

            TurnResult {
                state: outcome,
                final_text: if outcome == TurnState::Cancelled {
                    String::new()
                } else {
                    accumulated_text
                },
                summary,
                harness_binding: ctx.make_binding(""),
            }
        })();

        drop(guard);

        result
    }

    fn abort_execution(&self) {
        let callbacks: Vec<AbortCallback> = lock_unpoisoned(&self.active_aborts)
            .values()
            .map(|(_, cb)| Arc::clone(cb))
            .collect();
        for cb in callbacks {
            if let Err(_panic) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()))
            {
                tracing::error!("abort callback panicked");
            }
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
    ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("codex binary not found: {}", self.codex_bin))
        })?;
        let mut cmd = vec![resolved_bin];
        if let Ok(raw_args) = std::env::var("CHOBITS_CODEX_LOGIN_ARGS")
            && !raw_args.trim().is_empty()
        {
            cmd.extend(raw_args.split_whitespace().map(str::to_owned));
        } else {
            cmd.push("login".to_owned());
            cmd.push("--device-auth".to_owned());
        }
        let home_str = slot_home.to_string_lossy().into_owned();
        let mut env = HashMap::new();
        env.insert("CODEX_HOME".to_owned(), home_str.clone());
        env.insert("HOME".to_owned(), home_str);
        env.insert("OPENAI_API_KEY".to_owned(), String::new());
        Ok((cmd, env))
    }

    fn authenticate_with_api_key(
        &self,
        slot_home: &Path,
        api_key: &str,
        _provider: Option<&str>,
    ) -> Result<(), WorkerError> {
        let trimmed = api_key.trim();
        if trimmed.is_empty()
            || trimmed.len() > 4096
            || trimmed.chars().any(|c| c.is_ascii_control())
        {
            return Err(WorkerError::Config("Invalid API key format".to_owned()));
        }
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("codex binary not found: {}", self.codex_bin))
        })?;
        let raw_cmd = vec![
            resolved_bin,
            "login".to_owned(),
            "--with-api-key".to_owned(),
        ];
        let launch_cmd = self.cfg.harness_utility_command(&raw_cmd, Some(slot_home))?;

        let mut env = scrub_child_environment(None);
        let home_str = slot_home.to_string_lossy().into_owned();
        env.insert("CODEX_HOME".to_owned(), home_str.clone());
        env.insert("HOME".to_owned(), home_str);
        env.remove("OPENAI_API_KEY");

        let mut child = get_default_spawner()
            .spawn(
                &launch_cmd,
                Some(slot_home),
                Some(&env),
                Stdio::piped(),
                Stdio::null(),
                Stdio::piped(),
            )
            .map_err(|e| {
                WorkerError::Preflight(format!("Failed to launch codex login --with-api-key: {e}"))
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin
                .write_all(format!("{trimmed}\n").as_bytes())
                .map_err(|e| {
                    WorkerError::Preflight(format!("Failed writing API key to codex login: {e}"))
                })?;
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        return Ok(());
                    }
                    let mut err_buf = String::new();
                    if let Some(mut stderr) = child.stderr.take() {
                        use std::io::Read;
                        let _ = stderr.read_to_string(&mut err_buf);
                    }
                    let code = status.code().unwrap_or(-1);
                    let detail = err_buf.trim();
                    return Err(WorkerError::Preflight(if detail.is_empty() {
                        format!("codex login --with-api-key exited with code {code}")
                    } else {
                        format!("codex login --with-api-key failed ({code}): {detail}")
                    }));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        terminate_child_process_group(&mut child, Duration::from_millis(300));
                        return Err(WorkerError::Preflight(
                            "codex login --with-api-key timed out after 15s".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    terminate_child_process_group(&mut child, Duration::from_millis(300));
                    return Err(WorkerError::Preflight(format!(
                        "Failed waiting for codex login --with-api-key: {e}"
                    )));
                }
            }
        }
    }

    fn verify_and_inspect_slot(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> Result<InspectedSlotAuth, WorkerError> {
        let auth_path = slot_home.join("auth.json");
        if let Some((fp, suggested_label)) = inspect_codex_auth_json(&auth_path) {
            let balance = self
                .probe_slot_live_rate_limits(slot_home, slot_id)
                .unwrap_or_else(|| SlotBalanceReport::unmeasured_ready(slot_id));
            return Ok(InspectedSlotAuth {
                account_fingerprint: fp,
                suggested_label,
                balance,
            });
        }

        let mut env = scrub_child_environment(None);
        env.insert(
            "CODEX_HOME".to_owned(),
            slot_home.to_string_lossy().into_owned(),
        );
        env.remove("OPENAI_API_KEY");
        self.check_login_status(&env, Some(slot_home))?;

        let fp = hash_slot_home_contents(slot_home, "codex")
            .unwrap_or_else(|| sha256_hex(&format!("codex:slot:{slot_id}")));
        let balance = self
            .probe_slot_live_rate_limits(slot_home, slot_id)
            .unwrap_or_else(|| SlotBalanceReport::unmeasured_ready(slot_id));
        Ok(InspectedSlotAuth {
            account_fingerprint: fp,
            suggested_label: None,
            balance,
        })
    }

    fn discover_models(&self, slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        let Ok(proc) = self.spawn_probe_app_server(slot_home) else {
            return Vec::new();
        };
        let mut all_models = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let mut params = Map::new();
            if let Some(c) = cursor.take() {
                params.insert("cursor".to_owned(), Value::String(c));
            }
            let Ok(res) = proc.rpc(
                "model/list",
                &Value::Object(params),
                Duration::from_secs(8),
            ) else {
                break;
            };
            let (batch, next) = parse_codex_model_list_result(&res);
            for m in batch {
                if seen.insert(m.id.to_ascii_lowercase()) {
                    all_models.push(m);
                }
            }
            match next {
                Some(nc) => cursor = Some(nc),
                None => break,
            }
        }
        proc.close();
        all_models
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
        lock_unpoisoned(&self.rate_limit_snapshots).remove(slot_id);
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

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::SlotHealth;
    use chobits_core::checkpoint::CheckpointerOptions;
    use chobits_core::runtime::execute_claimed_attempt;
    use chobits_core::{
        BtwWorkerWrapper, CheckpointResponse, ClaimTurnRequest, ClaimedTurn, HarnessBinding,
        InputSnapshot, Payload, WorkerApi, expand_user, is_sensitive_sandbox_env,
        load_worker_config_from_env,
    };
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    struct RecordingApi {
        checkpoints: Mutex<Vec<Value>>,
        balances: Mutex<Vec<chobits_core::BatchBalanceReportRequest>>,
        next_steers: Mutex<Vec<chobits_core::TurnSteerDirective>>,
        cancel_on_seq: Mutex<Option<u64>>,
        terminate_lease_on_seq: Mutex<Option<u64>>,
    }

    impl RecordingApi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                checkpoints: Mutex::new(Vec::new()),
                balances: Mutex::new(Vec::new()),
                next_steers: Mutex::new(Vec::new()),
                cancel_on_seq: Mutex::new(None),
                terminate_lease_on_seq: Mutex::new(None),
            })
        }

        fn cps(&self) -> Vec<Value> {
            self.checkpoints.lock().unwrap().clone()
        }

        fn balances(&self) -> Vec<chobits_core::BatchBalanceReportRequest> {
            self.balances.lock().unwrap().clone()
        }

        fn clear(&self) {
            self.checkpoints.lock().unwrap().clear();
            self.balances.lock().unwrap().clear();
        }
    }

    impl WorkerApi for RecordingApi {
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
            self.checkpoints.lock().unwrap().push(body.clone());

            if let Some(term_seq) = *self.terminate_lease_on_seq.lock().unwrap()
                && seq >= term_seq
            {
                return Err(WorkerError::LeaseTerminated("LeaseTerminated".to_owned()));
            }

            let steers = std::mem::take(&mut *self.next_steers.lock().unwrap());
            let cancel_req = self
                .cancel_on_seq
                .lock()
                .unwrap()
                .is_some_and(|cseq| seq >= cseq);

            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                turn_id: "t-1".to_owned(),
                state: body["state"].as_str().unwrap_or("running").to_owned(),
                last_checkpoint_seq: seq,
                lease_expires_at: "2026-12-17T12:05:00Z".to_owned(),
                cancel_requested: cancel_req,
                cancel_reason: cancel_req.then(|| "User cancelled".to_owned()),
                steers,
            })
        }

        fn report_slot_balances(
            &self,
            req: &chobits_core::BatchBalanceReportRequest,
        ) -> Result<chobits_core::BatchBalanceReportResponse, WorkerError> {
            self.balances.lock().unwrap().push(req.clone());
            Ok(chobits_core::BatchBalanceReportResponse {
                updated: req.reports.len(),
            })
        }
    }

    fn sample_claimed_turn(
        turn_id: &str,
        attempt_id: &str,
        conv_addr: &str,
        session_id: &str,
        worker_id: &str,
        permission: &str,
        metadata: Value,
        model: Option<&str>,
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
            thread: chobits_core::ThreadRef::new("laptop", "th-codex"),
            wake_id: "42140c51-9d1a-4bb7-b834-71240f670259".to_owned(),
            input_snapshot: InputSnapshot {
                from: "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                revision: 1,
                payload: Payload {
                    text: text.to_owned(),
                    model: model.map(ToOwned::to_owned),
                    harness: Some("codex".to_owned()),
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
                harness: "codex".to_owned(),
                worker_id: worker_id.to_owned(),
                permission: permission.to_owned(),
            },
            agent_token: String::new(),
            lease_expires_at: "2026-12-17T12:00:00Z".to_owned(),
            account_slot_id: None,
            harness_config: None,
            secret_leases: Default::default(),
        }
    }

    const FAKE_CODEX_BODY: &str = r#"
import json
import os
import sys
import time

mode = __MODE__
log_path = __LOG__
pid = os.getpid()

def record(event):
    if not log_path:
        return
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"pid": pid, **event}) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

sys.stderr.write(f"fake-codex-stderr-boot pid={pid}\n")
sys.stderr.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    rpc_id = msg.get("id")
    params = msg.get("params") or {}
    record({"method": method, "params": params, "env_proxy_tok": os.environ.get("CHOBITS_AUTH_PROXY_TOKEN")})

    if method == "initialize":
        send({"id": rpc_id, "result": {"serverInfo": {"name": "fake-codex", "version": "1.0"}}})
    elif method == "initialized":
        continue
    elif method == "thread/start":
        tid = f"thr-{pid}"
        send({"id": rpc_id, "result": {"thread": {"id": tid}}})
    elif method == "thread/fork":
        tid = params.get("threadId", "")
        if mode == "fork_fail":
            send({"id": rpc_id, "error": {"code": -32601, "message": "thread/fork unsupported"}})
        else:
            send({"id": rpc_id, "result": {"thread": {"id": f"fork-{tid}"}}})
    elif method == "thread/resume":
        tid = params.get("threadId", "")
        if mode == "missing_session":
            send({"id": rpc_id, "error": {"code": -32001, "message": f"Thread not found: {tid}"}})
        elif mode == "resume_perm_error":
            send({"id": rpc_id, "error": {"code": -32000, "message": "Permission denied opening thread"}})
        else:
            send({"id": rpc_id, "result": {"thread": {"id": tid}}})
    elif method == "turn/start":
        tid = params.get("threadId", "")
        turn_id = f"turn-{pid}-{int(time.time() * 1000)}"
        if mode == "wait_for_steer" or mode.startswith("steer_"):
            send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})
            steers = []
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({"method": smsg.get("method"), "params": smsg.get("params") or {}})
                if smsg.get("method") == "turn/steer":
                    request = smsg["params"]
                    if request.get("expectedTurnId") != turn_id or request.get("threadId") != tid:
                        send({"id": smsg["id"], "error": {"code": -32600, "message": "Invalid turn/steer params"}})
                        break
                    if mode == "steer_rejected" or (mode == "steer_second_rejected" and steers):
                        send({"id": smsg["id"], "error": {"code": -32600, "message": "Turn no longer active"}})
                        break
                    if mode == "steer_wrong_turn":
                        send({"id": smsg["id"], "result": {"turnId": "other-turn"}})
                        break
                    if mode == "steer_missing_turn":
                        send({"id": smsg["id"], "result": {"ok": True}})
                        break
                    if mode in ("steer_late", "steer_unrelated_response"):
                        send({"id": smsg["id"] + 1000, "result": {"turnId": turn_id}})
                        if mode == "steer_late":
                            break
                    send({"id": smsg["id"], "result": {"turnId": turn_id}})
                    text = ((smsg.get("params") or {}).get("input") or [{}])[0].get("text", "")
                    steers.append(text)
                    if len(steers) >= 2:
                        break
            send({"method": "item/completed", "params": {"threadId": tid, "item": {"type": "agentMessage", "text": "steered:" + "|".join(steers)}}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
            if mode == "steer_late":
                send({"id": smsg["id"], "result": {"turnId": turn_id}})
        elif mode == "wait_for_cancel":
            send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({"method": smsg.get("method"), "params": smsg.get("params") or {}})
                if smsg.get("method") == "turn/interrupt":
                    send({"id": smsg["id"], "result": {"ok": True}})
                    send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "interrupted"}}})
                    break
        elif mode == "ignore_interrupt":
            send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})
            while True:
                time.sleep(0.1)
        elif mode == "server_request":
            send({"id": 999, "method": "unsupported/ping", "params": {}})
            for sline in sys.stdin:
                sline = sline.strip()
                if not sline:
                    continue
                smsg = json.loads(sline)
                record({"reply": smsg})
                if smsg.get("id") == 999:
                    break
            send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})
            send({"method": "item/completed", "params": {"threadId": tid, "item": {"type": "agentMessage", "text": "after-ping"}}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
        else:
            send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "delta": "Hello "}})
            send({"method": "item/completed", "params": {"threadId": tid, "item": {"type": "agentMessage", "text": f"Hello from codex pid={pid}"}}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
"#;

    fn make_fake_codex(dir: &Path, name: &str, mode: &str, log_path: &Path) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("fake-codex-{name}-{id}"));
        let body = FAKE_CODEX_BODY
            .replace("__MODE__", &serde_json::to_string(mode).unwrap())
            .replace(
                "__LOG__",
                &serde_json::to_string(&log_path.to_string_lossy().into_owned()).unwrap(),
            );
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        let content = format!("{py_shebang}\n{body}");
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn read_log(log_path: &Path) -> Vec<Value> {
        if !log_path.exists() {
            return Vec::new();
        }
        fs::read_to_string(log_path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .collect()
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

    fn make_cfg(tmp: &Path, worker_id: &str) -> WorkerConfig {
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.worker_id = worker_id.to_owned();
        let ws_root = tmp.join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        cfg.bwrap_bin = Some(make_passthrough_bwrap(tmp));
        cfg.heartbeat_interval_ms = 200;
        cfg
    }

    fn default_cp_opts() -> CheckpointerOptions {
        CheckpointerOptions::default()
    }

    #[test]
    fn test_is_missing_session_error() {
        assert!(is_missing_session_error("Thread not found: thr-1"));
        assert!(is_missing_session_error("NO ROLLOUT FOUND"));
        assert!(is_missing_session_error("session_not_found"));
        assert!(!is_missing_session_error("Permission denied opening thread"));
        assert!(!is_missing_session_error("Thread not found: timed out"));
        assert!(!is_missing_session_error("disconnected: missing thread"));
        assert!(!is_missing_session_error("unauthorized: unknown session"));
        assert!(!is_missing_session_error("authentication failed"));
    }

    #[test]
    fn test_mcp_overrides_and_environment() {
        let servers = json!([
            {"name": "chobits_bao", "url": "http://127.0.0.1:8792/mcp", "tool_timeout_secs": 210},
            {"name": "docs-api", "url": "https://docs.example.org/mcp"},
        ]);
        let mut cfg = WorkerConfig::test_default("codex", "http://localhost");
        cfg.file_cfg
            .insert("worker".to_owned(), json!({"mcp": {"servers": servers}}));

        assert_eq!(
            mcp_config_args_from_raw(&cfg, None).unwrap(),
            vec![
                "-c",
                "mcp_servers.chobits_bao.url=\"http://127.0.0.1:8792/mcp\"",
                "-c",
                "mcp_servers.chobits_bao.tool_timeout_sec=210",
                "-c",
                "mcp_servers.docs-api.url=\"https://docs.example.org/mcp\"",
            ]
        );

        let override_json = serde_json::to_string(&json!([servers[0]])).unwrap();
        let adapter =
            CodexWorkerAdapter::new_with_mcp_env(cfg, "codex", "never", None, Some(&override_json))
                .unwrap();
        assert_eq!(adapter.mcp_args.len(), 4);
        assert!(is_sensitive_sandbox_env("CHOBITS_MCP_SERVERS"));
    }

    #[test]
    fn test_invalid_mcp_overrides_fail_before_launch() {
        let cfg = WorkerConfig::test_default("codex", "http://localhost");
        let server = json!({"name": "docs", "url": "https://docs.example.org/mcp"});
        let invalid_cases = vec![
            json!({}),
            json!([server.clone(), server.clone()]),
            json!([{"name": "docs.extra", "url": "https://docs.example.org/mcp"}]),
            json!([{"name": "docs", "url": "https://user:pass@example.org/mcp"}]),
            json!([{"name": "docs", "url": "https://example.org/mcp?token=test"}]),
            json!([{"name": "docs", "url": "https://example.org/mcp#frag"}]),
            json!([{"name": "docs", "url": "https://docs.example.org/mcp", "tool_timeout_secs": true}]),
            json!([{"name": "docs", "url": "https://docs.example.org/mcp", "tool_timeout_secs": 0}]),
            json!([{"name": "docs", "url": "https://docs.example.org/mcp", "tool_timeout_secs": 1.5}]),
            json!([{"name": "docs", "url": " https://docs.example.org/mcp"}]),
            json!([{"name": "docs", "url": "https://docs.example.org/mcp\n"}]),
            json!([{"name": "docs", "url": "https://docs.example.org/m\tcp"}]),
            json!([{"name": "docs", "url": "https://docs.example.org/my mcp"}]),
        ];
        for case in invalid_cases {
            let raw = serde_json::to_string(&case).unwrap();
            assert!(
                CodexWorkerAdapter::new_with_mcp_env(cfg.clone(), "codex", "never", None, Some(&raw))
                    .is_err(),
                "expected invalid MCP override to fail: {raw}"
            );
        }
    }

    #[test]
    fn test_codex_config_defaults_and_fail_fast_permission() {
        let empty_env = HashMap::new();
        let default_dir = expand_user("~/.codex").to_string_lossy().into_owned();
        let cfg = load_worker_config_from_env(
            "codex",
            Some(std::slice::from_ref(&default_dir)),
            &empty_env,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        assert_eq!(cfg.harness_name, "codex");
        assert_eq!(cfg.harness_state_dirs, vec![default_dir.clone()]);

        let mut bad_env = HashMap::new();
        bad_env.insert("CHOBITS_AGENT_PERMISSION".to_owned(), "bogus-perm".to_owned());
        assert!(
            load_worker_config_from_env(
                "codex",
                Some(&[default_dir]),
                &bad_env,
                PathBuf::from("/tmp"),
            )
            .is_err()
        );
    }

    #[test]
    fn test_codex_missing_binary_fails_before_enter_running() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = make_cfg(tmp.path(), "w-codex");
        let api = RecordingApi::new();
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                "/nonexistent/codex-bin",
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        assert!(adapter.supports_steer());
        assert!(adapter.supports_per_attempt_abort());

        let claimed = sample_claimed_turn(
            "t-1",
            "a-1",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        let resp = execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed,
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert!(resp.is_some());
        let cps = api.cps();
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0]["state"], "failed");
        assert_eq!(cps[0]["checkpoint_seq"], 1);
    }

    #[test]
    fn test_codex_enter_running_barrier_permissions_env_scrub_and_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "barrier", "normal", &log_path);
        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            0,
            Duration::from_secs(60),
            None,
            false,
        ));

        for perm in ["full-access", "workspace-write", "read-only"] {
            api.clear();
            let _ = fs::remove_file(&log_path);
            let cfg = make_cfg(tmp.path(), "w-codex");
            let adapter = Arc::new(
                CodexWorkerAdapter::new_with_mcp_env(
                    cfg.clone(),
                    fake_bin.to_string_lossy().into_owned(),
                    "never",
                    Some(Arc::clone(&pool)),
                    None,
                )
                .unwrap(),
            );
            let mut source_env: HashMap<String, String> = std::env::vars().collect();
            source_env.insert(
                "CHOBITS_AUTH_PROXY_TOKEN".to_owned(),
                "secret-proxy-token".to_owned(),
            );
            adapter.set_env_override_for_test(source_env);
            let claimed = sample_claimed_turn(
                "t-1",
                &format!("att-{perm}"),
                "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                "",
                "",
                "",
                json!({"permission": perm, "reasoning_effort": "high"}),
                Some("gpt-5.2"),
                "Run diagnostics",
            );
            execute_claimed_attempt(
                &cfg,
                Arc::clone(&api),
                claimed,
                adapter,
                None,
                None,
                Duration::from_millis(20),
                default_cp_opts(),
            )
            .unwrap();

            let cps = api.cps();
            assert!(cps.len() >= 2);
            assert_eq!(cps[0]["state"], "running");
            assert_eq!(cps[0]["checkpoint_seq"], 0);
            assert_eq!(cps[0]["session_id"], "");

            assert_eq!(cps[1]["checkpoint_seq"], 1);
            assert!(cps[1]["session_id"].as_str().unwrap().starts_with("thr-"));

            let terminal = cps.last().unwrap();
            assert_eq!(terminal["state"], "completed");
            assert!(
                terminal["final_text"]
                    .as_str()
                    .unwrap()
                    .contains("Hello from codex")
            );
            assert_eq!(terminal["harness_binding"]["permission"], perm);
            assert_eq!(terminal["harness_binding"]["worker_id"], "w-codex");
            assert!(
                terminal["harness_binding"]["session_id"]
                    .as_str()
                    .unwrap()
                    .starts_with("thr-")
            );

            let has_stderr = cps.iter().any(|cp| {
                cp["raw_frames"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|f| f.as_str().unwrap_or("").contains("fake-codex-stderr-boot")))
            });
            let has_completed = cps.iter().any(|cp| {
                cp["raw_frames"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|f| f.as_str().unwrap_or("").contains("turn/completed")))
            });
            assert!(has_stderr);
            assert!(has_completed);

            let events = read_log(&log_path);
            let tstart = events.iter().find(|e| e["method"] == "thread/start").unwrap();
            assert_eq!(tstart["params"]["sandbox"], "danger-full-access");
            assert_eq!(tstart["params"]["approvalPolicy"], "never");
            let turn_ev = events.iter().find(|e| e["method"] == "turn/start").unwrap();
            assert_eq!(turn_ev["params"]["model"], "gpt-5.2");
            assert_eq!(turn_ev["params"]["effort"], "high");
            assert!(turn_ev["env_proxy_tok"].is_null());
        }
        pool.close();
    }

    #[test]
    fn test_codex_session_lost_vs_worker_id_change_and_non_lost_error() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_ok = make_fake_codex(tmp.path(), "ok", "normal", &log_path);
        let fake_lost = make_fake_codex(tmp.path(), "lost", "missing_session", &log_path);
        let fake_perm = make_fake_codex(tmp.path(), "perm", "resume_perm_error", &log_path);
        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(60),
            None,
            false,
        ));
        let cfg = make_cfg(tmp.path(), "new-worker-id");

        // 1. Worker ID changed, session exists -> resumes cleanly
        let adapter_ok = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_ok.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed_ok = sample_claimed_turn(
            "t-1",
            "att-resume-ok",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-existing",
            "old-worker-id",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_ok,
            adapter_ok,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert_eq!(api.cps().last().unwrap()["state"], "completed");
        assert_eq!(
            api.cps().last().unwrap()["harness_binding"]["session_id"],
            "thr-existing"
        );
        assert_eq!(pool.len(), 1);

        // 2. Missing session -> session_lost at seq=1, no prompt sent, stale warm slot evicted
        api.clear();
        let _ = fs::remove_file(&log_path);
        let adapter_lost = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_lost.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed_lost = sample_claimed_turn(
            "t-1",
            "att-lost",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-gone",
            "old-worker-id",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_lost,
            adapter_lost,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        let cps = api.cps();
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0]["state"], "session_lost");
        assert_eq!(cps[0]["checkpoint_seq"], 1);
        assert_eq!(cps[0]["lost_session_id"], "thr-gone");
        assert!(!read_log(&log_path).iter().any(|e| e["method"] == "turn/start"));
        assert_eq!(pool.len(), 0);

        // 3. Non-missing RPC error -> failed (NOT session_lost)
        api.clear();
        let adapter_perm = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_perm.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed_perm = sample_claimed_turn(
            "t-1",
            "att-err",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-perm-err",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_perm,
            adapter_perm,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert_eq!(api.cps().last().unwrap()["state"], "failed");
        pool.close();
    }

    #[test]
    fn test_codex_warm_pool_reuse_and_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "pool", "normal", &log_path);
        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(60),
            None,
            false,
        ));
        let cfg = make_cfg(tmp.path(), "w-codex");
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );

        // Turn 1: fresh spawn
        let c1 = sample_claimed_turn(
            "t-1",
            "a1",
            "alice@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({"permission": "workspace-write", "reasoning_effort": "medium"}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c1, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let sid1 = api.cps().last().unwrap()["harness_binding"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let pid1 = read_log(&log_path)[0]["pid"].as_u64().unwrap();
        assert_eq!(pool.len(), 1);

        // Turn 2: renamed <name>, same identity & config -> reuses pid1 without initialize
        let _ = fs::remove_file(&log_path);
        let c2 = sample_claimed_turn(
            "t-1",
            "a2",
            "renamed@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &sid1,
            "",
            "",
            json!({"permission": "workspace-write", "reasoning_effort": "medium"}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c2, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let ev2 = read_log(&log_path);
        assert_eq!(ev2[0]["pid"].as_u64().unwrap(), pid1);
        assert!(!ev2.iter().any(|e| e["method"] == "initialize"));

        // Turn 3: permission change -> invalidates pid1, spawns pid2 with thread/resume
        let _ = fs::remove_file(&log_path);
        let c3 = sample_claimed_turn(
            "t-1",
            "a3",
            "renamed@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &sid1,
            "",
            "",
            json!({"permission": "read-only", "reasoning_effort": "medium"}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c3, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let ev3 = read_log(&log_path);
        let pid2 = ev3[0]["pid"].as_u64().unwrap();
        assert_ne!(pid2, pid1);
        assert!(ev3.iter().any(|e| e["method"] == "thread/resume"));

        // Turn 4: model change -> spawns pid3
        let _ = fs::remove_file(&log_path);
        let c4 = sample_claimed_turn(
            "t-1",
            "a4",
            "renamed@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &sid1,
            "",
            "",
            json!({"permission": "read-only", "reasoning_effort": "medium"}),
            Some("gpt-5.2"),
            "Run diagnostics",
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c4, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let pid3 = read_log(&log_path)[0]["pid"].as_u64().unwrap();
        assert_ne!(pid3, pid2);

        // Turn 5: effort change -> spawns pid4
        let _ = fs::remove_file(&log_path);
        let c5 = sample_claimed_turn(
            "t-1",
            "a5",
            "renamed@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &sid1,
            "",
            "",
            json!({"permission": "read-only", "reasoning_effort": "high"}),
            Some("gpt-5.2"),
            "Run diagnostics",
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c5, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let pid4 = read_log(&log_path)[0]["pid"].as_u64().unwrap();
        assert_ne!(pid4, pid3);

        // Turn 6: working_dir change (different workspace_id) -> spawns pid5
        let _ = fs::remove_file(&log_path);
        let mut c6 = sample_claimed_turn(
            "t-1",
            "a6",
            "renamed@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            &sid1,
            "",
            "",
            json!({"permission": "read-only", "reasoning_effort": "high"}),
            Some("gpt-5.2"),
            "Run diagnostics",
        );
        c6.workspace_id = "8c9e6679-7425-40de-944b-e07fc1f90ae8".to_owned();
        let _ = fs::create_dir_all(
            chobits_core::resolve_workspaces_root(&cfg).join(&c6.workspace_id),
        );
        execute_claimed_attempt(&cfg, Arc::clone(&api), c6, Arc::clone(&adapter), None, None, Duration::from_millis(20), default_cp_opts()).unwrap();
        let pid5 = read_log(&log_path)[0]["pid"].as_u64().unwrap();
        assert_ne!(pid5, pid4);

        pool.close();
    }

    fn run_steer_case(mode: &str) -> (Value, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "steer", mode, &log_path);
        let api = RecordingApi::new();
        *api.next_steers.lock().unwrap() = vec![
            chobits_core::TurnSteerDirective {
                steer_seq: 2,
                id: "s2".to_owned(),
                post_seq: 2,
                instruction: "second".to_owned(),
                requested_by: "a".to_owned(),
                created_at: "t".to_owned(),
                input_snapshot: None,
            },
            chobits_core::TurnSteerDirective {
                steer_seq: 1,
                id: "s1".to_owned(),
                post_seq: 1,
                instruction: "first".to_owned(),
                requested_by: "a".to_owned(),
                created_at: "t".to_owned(),
                input_snapshot: None,
            },
        ];
        let pool = Arc::new(WarmSessionPool::new_with_options(
            2,
            Duration::from_secs(60),
            None,
            false,
        ));
        let cfg = make_cfg(tmp.path(), "w-codex");
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed = sample_claimed_turn(
            "t-1",
            "att-steer",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed,
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let cps = api.cps();
        let terminal = cps.last().unwrap().clone();
        assert_eq!(terminal["state"], "completed");
        let steer_msgs: Vec<String> = read_log(&log_path)
            .into_iter()
            .filter(|e| e["method"] == "turn/steer")
            .map(|e| {
                e["params"]["input"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        pool.close();
        (terminal, steer_msgs)
    }

    #[test]
    fn test_codex_steer_ordering_and_ack() {
        let (terminal, sent) = run_steer_case("wait_for_steer");
        assert_eq!(sent, vec!["first", "second"]);
        assert_eq!(terminal["final_text"], "steered:first|second");
        assert_eq!(terminal["acked_steer_seq"], 2);
    }

    #[test]
    fn test_codex_steer_requires_matching_native_confirmation() {
        let (terminal, _) = run_steer_case("steer_unrelated_response");
        assert_eq!(terminal["acked_steer_seq"], 2);
        for mode in [
            "steer_rejected",
            "steer_wrong_turn",
            "steer_missing_turn",
            "steer_late",
        ] {
            let (terminal, sent) = run_steer_case(mode);
            assert_eq!(terminal["acked_steer_seq"], 0, "{mode}");
            assert_eq!(sent, vec!["first"], "{mode}");
        }
        let (terminal, _) = run_steer_case("steer_second_rejected");
        assert_eq!(terminal["acked_steer_seq"], 1);
    }

    #[test]
    fn test_codex_server_request_replies_32601() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "srvreq", "server_request", &log_path);
        let api = RecordingApi::new();
        let cfg = make_cfg(tmp.path(), "w-codex");
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let claimed = sample_claimed_turn(
            "t-1",
            "att-srvreq",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed,
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        let cps = api.cps();
        let terminal = cps.last().unwrap();
        assert_eq!(terminal["state"], "completed");
        assert_eq!(terminal["final_text"], "after-ping");
        let reply = read_log(&log_path)
            .into_iter()
            .find_map(|e| e.get("reply").cloned())
            .expect("server-initiated request reply recorded");
        assert_eq!(reply["id"], 999);
        assert_eq!(reply["error"]["code"], -32601);
    }

    #[test]
    fn test_codex_cancel_and_abort_pgid_kill() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_cancel = make_fake_codex(tmp.path(), "cancel", "wait_for_cancel", &log_path);
        let fake_ignore = make_fake_codex(tmp.path(), "ignore", "ignore_interrupt", &log_path);
        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(60),
            None,
            false,
        ));
        let mut cfg = make_cfg(tmp.path(), "w-codex");
        cfg.heartbeat_interval_ms = 80;

        // 1. Cancel on seq=1 (inside enter_running flush) -> never sends turn/start
        *api.cancel_on_seq.lock().unwrap() = Some(1);
        let adapter_cancel = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_cancel.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed_pre = sample_claimed_turn(
            "t-1",
            "att-cancel-pre",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_pre,
            Arc::clone(&adapter_cancel),
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert_eq!(api.cps().last().unwrap()["state"], "cancelled");
        assert_eq!(pool.len(), 0);
        assert!(!read_log(&log_path).iter().any(|e| e["method"] == "turn/start"));

        // 2. Mid-turn cancel -> forwards turn/interrupt and commits cancelled
        api.clear();
        *api.cancel_on_seq.lock().unwrap() = None;
        let _ = fs::remove_file(&log_path);
        let api_bg = Arc::clone(&api);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            *api_bg.cancel_on_seq.lock().unwrap() = Some(0);
        });
        let claimed_mid = sample_claimed_turn(
            "t-1",
            "att-cancel-mid",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_mid,
            adapter_cancel,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        trigger.join().unwrap();
        assert_eq!(api.cps().last().unwrap()["state"], "cancelled");
        assert_eq!(pool.len(), 0);
        assert!(read_log(&log_path).iter().any(|e| e["method"] == "turn/interrupt"));

        // 3. LeaseTerminated -> abort kills stubborn child (-pgid)
        api.clear();
        *api.cancel_on_seq.lock().unwrap() = None;
        *api.terminate_lease_on_seq.lock().unwrap() = Some(2);
        let _ = fs::remove_file(&log_path);
        let adapter_ignore = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_ignore.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed_abort = sample_claimed_turn(
            "t-1",
            "att-abort",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed_abort,
            adapter_ignore,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert_eq!(pool.len(), 0);
        let pid = read_log(&log_path)[0]["pid"].as_u64().unwrap();
        thread::sleep(Duration::from_millis(50));
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "expected aborted codex process {pid} to be dead");
        pool.close();
    }

    #[test]
    fn test_codex_bwrap_sandbox_command_and_state_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-events.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "bwrap", "normal", &log_path);
        let codex_state = tmp.path().join(".codex");
        fs::create_dir_all(&codex_state).unwrap();
        let bwrap_log = tmp.path().join("bwrap-args.json");
        let fake_bwrap = tmp.path().join("fake-bwrap");
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        fs::write(
            &fake_bwrap,
            format!(
                "{py_shebang}\nimport json, os, sys\nwith open({:?}, 'w') as fh:\n    json.dump(sys.argv[1:], fh)\nidx = sys.argv.index('--') + 1\nos.execv(sys.argv[idx], sys.argv[idx:])\n",
                bwrap_log.to_string_lossy().into_owned()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();

        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            0,
            Duration::from_secs(60),
            None,
            false,
        ));
        let mut cfg = make_cfg(tmp.path(), "w-codex");
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        cfg.harness_state_dirs = vec![codex_state.to_string_lossy().into_owned()];
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        );
        let claimed = sample_claimed_turn(
            "t-1",
            "att-bwrap",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "",
            json!({"permission": "workspace-write"}),
            Some("gpt-5"),
            "Run diagnostics",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed,
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        assert_eq!(api.cps().last().unwrap()["state"], "completed");
        let args: Vec<String> = serde_json::from_str(&fs::read_to_string(&bwrap_log).unwrap()).unwrap();
        assert!(args.iter().any(|a| a == "--ro-bind"));
        let canon_state = fs::canonicalize(&codex_state).unwrap();
        assert!(args.iter().any(|a| a == &canon_state.to_string_lossy().into_owned()));
        assert!(!args.iter().any(|a| a == "--unshare-pid"));
        pool.close();
    }

    #[test]
    fn test_codex_launch_preflight_checks_login_status_and_api_key() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_ok = tmp.path().join("fake-codex-ok");
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        fs::write(
            &fake_ok,
            format!("{py_shebang}\nimport sys\nif sys.argv[1:3] == ['login', 'status']:\n    print('Logged in using ChatGPT', flush=True)\n    sys.exit(0)\nsys.exit(2)\n"),
        )
        .unwrap();
        fs::set_permissions(&fake_ok, fs::Permissions::from_mode(0o755)).unwrap();

        let fake_fail = tmp.path().join("fake-codex-fail");
        fs::write(
            &fake_fail,
            format!("{py_shebang}\nimport sys\nif sys.argv[1:3] == ['login', 'status']:\n    print('WARNING: helper warning', file=sys.stderr, flush=True)\n    print('Not logged in', flush=True)\n    sys.exit(1)\nsys.exit(2)\n"),
        )
        .unwrap();
        fs::set_permissions(&fake_fail, fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = make_cfg(tmp.path(), "w-codex");
        let adapter_ok = CodexWorkerAdapter::new_with_mcp_env(
            cfg.clone(),
            fake_ok.to_string_lossy().into_owned(),
            "never",
            None,
            None,
        )
        .unwrap();
        let adapter_fail = CodexWorkerAdapter::new_with_mcp_env(
            cfg.clone(),
            fake_fail.to_string_lossy().into_owned(),
            "never",
            None,
            None,
        )
        .unwrap();
        let adapter_missing = CodexWorkerAdapter::new_with_mcp_env(
            cfg,
            "/nonexistent/codex-bin",
            "never",
            None,
            None,
        )
        .unwrap();

        let mut base_env = HashMap::new();
        if let Ok(path) = std::env::var("PATH") {
            base_env.insert("PATH".to_owned(), path);
        }
        assert!(adapter_missing.check_launch_preflight_with_env(&base_env).is_err());
        assert!(adapter_ok.check_launch_preflight_with_env(&base_env).is_ok());

        let err = adapter_fail
            .check_launch_preflight_with_env(&base_env)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Not logged in"), "got: {err}");
        assert!(err.contains("codex login"), "got: {err}");

        let mut key_env = base_env;
        key_env.insert("OPENAI_API_KEY".to_owned(), "sk-test".to_owned());
        assert!(adapter_fail.check_launch_preflight_with_env(&key_env).is_ok());
    }

    #[test]
    fn test_codex_translates_item_notifications_to_working_status_abi() {
        let mut started_at = HashMap::new();
        let ev_start = translate_codex_notification(
            "item/started",
            &json!({
                "item": {
                    "id": "cmd-1",
                    "type": "commandExecution",
                    "command": ["git", "status"],
                }
            }),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_start.id.as_deref(), Some("codex-cmd-1"));
        assert_eq!(ev_start.kind, "tool");
        assert_eq!(ev_start.status, "running");
        assert_eq!(ev_start.label, "shell");
        assert_eq!(ev_start.detail, "git status");

        let ev_done = translate_codex_notification(
            "item/completed",
            &json!({
                "item": {
                    "id": "cmd-1",
                    "type": "commandExecution",
                    "command": "git status",
                    "exitCode": 1,
                    "durationMs": 320,
                }
            }),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_done.status, "error");
        assert_eq!(ev_done.duration_ms, Some(320));

        let ev_fc = translate_codex_notification(
            "item/completed",
            &json!({
                "item": {
                    "id": "fc-1",
                    "type": "fileChange",
                    "changes": [{"path": "/repo/src/main.rs"}],
                    "status": "completed",
                }
            }),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_fc.label, "file_change");
        assert_eq!(ev_fc.detail, "src/main.rs");
        assert_eq!(ev_fc.status, "done");

        let ev_fc_many = translate_codex_notification(
            "item/completed",
            &json!({
                "item": {
                    "id": "fc-2",
                    "type": "fileChange",
                    "changes": [
                        {"path": "/repo/a/1.rs"},
                        {"path": "/repo/a/2.rs"},
                        {"path": "/repo/a/3.rs"},
                        {"path": "/repo/a/4.rs"},
                    ],
                }
            }),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_fc_many.detail, "a/1.rs, a/2.rs, a/3.rs (+1)");

        let ev_mcp = translate_codex_notification(
            "item/started",
            &json!({
                "item": {
                    "id": "mcp-1",
                    "type": "mcpToolCall",
                    "server": "docs",
                    "tool": "search",
                    "arguments": {"query": "tokio"},
                }
            }),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_mcp.label, "docs.search");
        assert_eq!(ev_mcp.detail, "tokio");

        let ev_ws = translate_codex_notification(
            "item/started",
            &json!({"item": {"id": "ws-1", "type": "webSearch", "query": "rust 2024"}}),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_ws.label, "web_search");
        assert_eq!(ev_ws.detail, "rust 2024");

        let ev_reason = translate_codex_notification(
            "item/started",
            &json!({"item": {"id": "rs-1", "type": "reasoning", "summary": ["Planning edit"]}}),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_reason.kind, "thought");
        assert_eq!(ev_reason.label, "thinking");
        assert_eq!(ev_reason.detail, "Planning edit");

        let ev_msg = translate_codex_notification(
            "item/completed",
            &json!({"item": {"id": "msg-1", "type": "agentMessage", "text": "Done"}}),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_msg.kind, "response");
        assert_eq!(ev_msg.label, "responding");
        assert_eq!(ev_msg.detail, "Done");

        let ev_fallback = translate_codex_notification(
            "item/started",
            &json!({"item": {"id": "x-1", "type": "customTool", "input": {"cmd": "echo hi"}}}),
            &mut started_at,
        )
        .unwrap();
        assert_eq!(ev_fallback.kind, "tool");
        assert_eq!(ev_fallback.label, "customTool");
        assert_eq!(ev_fallback.detail, "echo hi");
    }

    #[test]
    fn test_codex_btw_uses_ephemeral_fork_and_falls_back_to_thread_start() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-btw.jsonl");
        let fake_ok = make_fake_codex(tmp.path(), "btw-ok", "normal", &log_path);
        let fake_fork_fail = make_fake_codex(tmp.path(), "btw-fail", "fork_fail", &log_path);
        let api = RecordingApi::new();
        let pool = Arc::new(WarmSessionPool::new_with_options(
            4,
            Duration::from_secs(60),
            None,
            false,
        ));
        let cfg = make_cfg(tmp.path(), "w-codex");

        // 1. summary_refresh with bound session -> thread/fork ephemeral=true, pool untouched
        let adapter_ok = Arc::new(BtwWorkerWrapper(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_ok.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        ));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "t-1",
                "att-btw-sum",
                "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                "thr-main-1",
                "",
                "full-access",
                json!({"wake_mode": "summary_refresh"}),
                Some("gpt-5"),
                "",
            ),
            adapter_ok,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        let cps = api.cps();
        let terminal = cps.last().unwrap();
        assert_eq!(terminal["state"], "completed");
        assert_eq!(terminal["harness_binding"]["session_id"], "thr-main-1");
        assert_eq!(terminal["harness_binding"]["permission"], "full-access");
        assert_eq!(pool.len(), 0);
        let evs = read_log(&log_path);
        let fork_ev = evs.iter().find(|e| e["method"] == "thread/fork").unwrap();
        assert_eq!(fork_ev["params"]["threadId"], "thr-main-1");
        assert_eq!(fork_ev["params"]["ephemeral"], true);
        assert_eq!(fork_ev["params"]["sandbox"], "danger-full-access");
        let turn_ev = evs.iter().find(|e| e["method"] == "turn/start").unwrap();
        assert_eq!(turn_ev["params"]["threadId"], "fork-thr-main-1");
        assert!(
            turn_ev["params"]["input"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<btw_request ")
        );

        // 2. thread/fork failure falls back to ephemeral thread/start (never session_lost)
        let adapter_fail = Arc::new(BtwWorkerWrapper(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_fork_fail.to_string_lossy().into_owned(),
                "never",
                Some(Arc::clone(&pool)),
                None,
            )
            .unwrap(),
        ));
        for (label, meta, text) in [
            ("next_prompt", json!({"wake_mode": "next_prompt"}), ""),
            ("quote_ask", json!({"wake_mode": "quote_ask", "quote": "lock order"}), "Check deadlock"),
        ] {
            api.clear();
            let _ = fs::remove_file(&log_path);
            execute_claimed_attempt(
                &cfg,
                Arc::clone(&api),
                sample_claimed_turn(
                    "t-1",
                    &format!("att-btw-{label}"),
                    "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                    "thr-main-1",
                    "",
                    "workspace-write",
                    meta,
                    Some("gpt-5"),
                    text,
                ),
                Arc::clone(&adapter_fail),
                None,
                None,
                Duration::from_millis(20),
                default_cp_opts(),
            )
            .unwrap();
            let cps2 = api.cps();
            assert_eq!(cps2.last().unwrap()["state"], "completed");
            assert_eq!(
                cps2.last().unwrap()["harness_binding"]["session_id"],
                "thr-main-1"
            );
            let evs2 = read_log(&log_path);
            let start_ev = evs2.iter().find(|e| e["method"] == "thread/start").unwrap();
            assert_eq!(start_ev["params"]["ephemeral"], true);
            assert_eq!(start_ev["params"]["sandbox"], "danger-full-access");
        }
        pool.close();
    }

    #[test]
    fn test_codex_btw_uses_same_mounts_as_ordinary_turns() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("codex-btw-bwrap.jsonl");
        let fake_bin = make_fake_codex(tmp.path(), "btw-bwrap", "normal", &log_path);
        let bwrap_log = tmp.path().join("btw-bwrap-args.json");
        let fake_bwrap = tmp.path().join("fake-bwrap-btw");
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        fs::write(
            &fake_bwrap,
            format!(
                "{py_shebang}\nimport json, os, sys\nwith open({:?}, 'w') as fh:\n    json.dump(sys.argv[1:], fh)\nidx = sys.argv.index('--') + 1\nos.execv(sys.argv[idx], sys.argv[idx:])\n",
                bwrap_log.to_string_lossy().into_owned()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();

        let api = RecordingApi::new();
        let mut cfg = make_cfg(tmp.path(), "w-codex");
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        let adapter = Arc::new(BtwWorkerWrapper(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_bin.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        ));
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            sample_claimed_turn(
                "t-1",
                "att-btw-bwrap",
                "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
                "thr-main-1",
                "",
                "full-access",
                json!({"wake_mode": "summary_refresh"}),
                Some("gpt-5"),
                "",
            ),
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let terminal = api.cps().last().unwrap().clone();
        assert_eq!(terminal["state"], "completed");
        assert_eq!(terminal["harness_binding"]["permission"], "full-access");

        let args: Vec<String> = serde_json::from_str(&fs::read_to_string(&bwrap_log).unwrap()).unwrap();
        assert_eq!(&args[..3], &["--ro-bind", "/", "/"]);
        let chdir_idx = args.iter().position(|a| a == "--chdir").unwrap();
        assert!(chdir_idx >= 3);
        assert_eq!(args[chdir_idx - 3], "--bind");
        assert_eq!(args[chdir_idx - 2], args[chdir_idx - 1]);
    }

    #[test]
    fn test_codex_drop_reaps_unclosed_process() {
        let py = chobits_core::which("python3")
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "python3".to_owned());
        let child = get_default_spawner()
            .spawn(
                &[py, "-c".to_owned(), "import time; time.sleep(60)".to_owned()],
                None,
                None,
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .unwrap();
        let proc = CodexAppServerProcess::new(child);
        let pid = proc.pid();
        drop(proc);
        thread::sleep(Duration::from_millis(50));
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "expected dropped unclosed codex process {pid} to be reaped");
    }

    #[test]
    fn test_codex_slot_isolation_rate_limit_fail_fast_and_logout_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let accounts_root = root.join("accounts");
        let slot_id = "slot-alpha-1";
        let slot_home = accounts_root.join("codex").join(slot_id).join("home");
        fs::create_dir_all(&slot_home).unwrap();
        fs::write(slot_home.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-slot"}"#).unwrap();

        let py = chobits_core::which("python3")
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "python3".to_owned());
        let env_log = root.join("codex_env.log");
        let fake_ok = root.join("fake_codex_slot_ok.py");
        fs::write(
            &fake_ok,
            format!(
                r#"#!{py}
import json, os, sys
with open({log:?}, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"codex_home": os.environ.get("CODEX_HOME"), "api_key": os.environ.get("OPENAI_API_KEY")}}) + "\n")
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    meth = m.get("method")
    rid = m.get("id")
    if meth == "initialize":
        send({{"id": rid, "result": {{}}}})
    elif meth == "thread/start":
        send({{"id": rid, "result": {{"thread": {{"id": "thr-slot-1"}}}}}})
    elif meth == "turn/start":
        tid = m["params"]["threadId"]
        send({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "turn-1"}}}}}})
        send({{"method": "account/rateLimits/updated", "params": {{"rateLimits": {{"primary": {{"usedPercent": 28.0, "windowDurationMins": 300, "resetsAt": 1798056000}}, "secondary": {{"usedPercent": 9.0, "windowDurationMins": 10080}}}}}}}})
        send({{"method": "item/completed", "params": {{"threadId": tid, "item": {{"type": "agentMessage", "text": "slot-ok"}}}}}})
        send({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "turn-1", "status": "completed"}}}}}})
"#,
                log = env_log.to_string_lossy().to_string()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_ok, fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:0");
        cfg.state_dir = Some(root.to_string_lossy().into_owned());
        let ws_root = root.join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        cfg.bwrap_bin = Some(make_passthrough_bwrap(root));
        cfg.max_warm_sessions = 4;

        let api = RecordingApi::new();
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_ok.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let mut turn = sample_claimed_turn(
            "t-slot-1",
            "att-slot-1",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "workspace-write",
            json!({}),
            None,
            "hello",
        );
        turn.account_slot_id = Some(slot_id.to_owned());

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let term = api.cps().last().unwrap().clone();
        assert_eq!(term["state"], "completed");
        assert_eq!(term["final_text"], "slot-ok");

        // Verify CODEX_HOME pointed to slot_home and host OPENAI_API_KEY was stripped
        let env_line: Value =
            serde_json::from_str(fs::read_to_string(&env_log).unwrap().trim()).unwrap();
        assert_eq!(
            env_line["codex_home"].as_str().unwrap(),
            slot_home.to_string_lossy()
        );
        assert!(env_line["api_key"].is_null());

        // Verify normalized rateLimits notification was reported
        let bals = api.balances();
        assert!(!bals.is_empty());
        let rep = &bals[0].reports[0];
        assert_eq!(rep.slot_id, slot_id);
        assert!((rep.remaining_pct - 72.0).abs() < 0.1);
        assert_eq!(rep.health, SlotHealth::Ready);
        assert_eq!(
            rep.quota_hint.as_deref(),
            Some("5h: 72% left · 7d: 91% left")
        );

        // Verify warm pool holds the slot process, and on_slot_logged_out evicts it!
        assert_eq!(adapter.warm_pool().unwrap().len(), 1);
        adapter.on_slot_logged_out(slot_id);
        assert_eq!(adapter.warm_pool().unwrap().len(), 0);

        // Now test fail-fast rate limit (429 / usage_limit_reached) -> Failed (NEVER session_lost!) + exhausted report
        let fake_429 = root.join("fake_codex_429.py");
        fs::write(
            &fake_429,
            format!(
                r#"#!{py}
import json, sys
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    meth = m.get("method")
    rid = m.get("id")
    if meth == "initialize":
        send({{"id": rid, "result": {{}}}})
    elif meth == "thread/resume":
        send({{"id": rid, "result": {{"thread": {{"id": m["params"]["threadId"]}}}}}})
    elif meth == "turn/start":
        tid = m["params"]["threadId"]
        send({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "turn-429"}}}}}})
        send({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "turn-429", "status": "failed", "error": {{"message": "HTTP 429 usage_limit_reached: try again in 30 minutes"}}}}}}}})
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_429, fs::Permissions::from_mode(0o755)).unwrap();

        api.clear();
        let adapter_429 = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_429.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let mut turn_429 = sample_claimed_turn(
            "t-slot-429",
            "att-slot-429",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-slot-1",
            "",
            "workspace-write",
            json!({}),
            None,
            "hello again",
        );
        turn_429.account_slot_id = Some(slot_id.to_owned());

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn_429,
            adapter_429,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let term_429 = api.cps().last().unwrap().clone();
        assert_eq!(term_429["state"], "failed");
        assert!(term_429["summary"].as_str().unwrap().contains("usage_limit_reached"));
        let bals_429 = api.balances();
        assert_eq!(bals_429.len(), 1);
        assert_eq!(bals_429[0].reports[0].remaining_pct, 0.0);
        assert_eq!(bals_429[0].reports[0].health, SlotHealth::Exhausted);
        assert!(bals_429[0].reports[0].reset_at.is_some());

        // Wipe credentials and verify immediate logged-out failure
        api.clear();
        adapter.wipe_slot_credentials(&slot_home).unwrap();
        let mut turn_missing = sample_claimed_turn(
            "t-slot-missing",
            "att-slot-missing",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "workspace-write",
            json!({}),
            None,
            "hello missing",
        );
        turn_missing.account_slot_id = Some(slot_id.to_owned());

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn_missing,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let term_m = api.cps().last().unwrap().clone();
        assert_eq!(term_m["state"], "failed");
        assert_eq!(
            term_m["summary"].as_str().unwrap(),
            format!("Account slot '{slot_id}' is not logged in")
        );
        let bals_m = api.balances();
        assert_eq!(bals_m.len(), 1);
        assert_eq!(bals_m[0].reports[0].health, SlotHealth::LoggedOut);
    }

    #[test]
    fn test_codex_live_rate_limits_read_sparse_merge_and_model_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let slot_id = "slot-live-14";
        let slot_home = root.join("accounts").join("codex").join(slot_id).join("home");
        fs::create_dir_all(&slot_home).unwrap();
        // Write valid OAuth-style auth.json
        fs::write(
            slot_home.join("auth.json"),
            r#"{"tokens":{"id_token":"eyJhbGciOiJub25lIn0.eyJzdWIiOiJ1c2VyLTE0IiwiZW1haWwiOiJhbGljZUBleGFtcGxlLmNvbSJ9.sig","access_token":"tok"}}"#,
        )
        .unwrap();

        let py = chobits_core::which("python3")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/usr/bin/env python3".to_owned());
        let fake_live = root.join("fake_codex_live.py");
        fs::write(
            &fake_live,
            format!(
                r#"#!{py}
import json, sys
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    meth = m.get("method")
    rid = m.get("id")
    if meth == "initialize":
        send({{"id": rid, "result": {{}}}})
    elif meth == "account/rateLimits/read":
        send({{
            "id": rid,
            "result": {{
                "ordinaryUsageAllowed": True,
                "rateLimits": {{
                    "limitId": "codex",
                    "primary": {{"usedPercent": 20.0, "windowDurationMins": 300, "resetsAt": 1798056000}},
                    "secondary": {{"usedPercent": 86.0, "windowDurationMins": 10080, "resetsAt": 1798321866}},
                }},
                "rateLimitsByLimitId": {{
                    "codex": {{
                        "limitId": "codex",
                        "primary": {{"usedPercent": 20.0, "windowDurationMins": 300, "resetsAt": 1798056000}},
                        "secondary": {{"usedPercent": 86.0, "windowDurationMins": 10080, "resetsAt": 1798321866}},
                    }}
                }}
            }}
        }})
    elif meth == "model/list":
        send({{
            "id": rid,
            "result": {{
                "data": [
                    {{
                        "id": "gpt-6.3-astra",
                        "model": "gpt-6.3-astra",
                        "displayName": "GPT-6.3-Astra",
                        "hidden": False,
                        "isDefault": True,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [
                            {{"reasoningEffort": "low", "description": "Fast"}},
                            {{"reasoningEffort": "medium", "description": "Balanced"}},
                            {{"reasoningEffort": "high", "description": "Deep"}},
                            {{"reasoningEffort": "xhigh", "description": "Extra"}},
                            {{"reasoningEffort": "max", "description": "Max"}},
                            {{"reasoningEffort": "ultra", "description": "Ultra"}},
                            {{"reasoningEffort": "persistent", "description": "Persistent"}}
                        ]
                    }},
                    {{
                        "id": "gpt-6-luna",
                        "model": "gpt-6-luna",
                        "displayName": "GPT-6-Luna",
                        "hidden": False,
                        "isDefault": False,
                        "defaultReasoningEffort": "medium",
                        "supportedReasoningEfforts": [
                            {{"reasoningEffort": "low", "description": "Fast"}},
                            {{"reasoningEffort": "medium", "description": "Balanced"}},
                            {{"reasoningEffort": "high", "description": "Deep"}},
                            {{"reasoningEffort": "xhigh", "description": "Extra"}},
                            {{"reasoningEffort": "max", "description": "Max"}}
                        ]
                    }},
                    {{
                        "id": "internal-hidden",
                        "model": "internal-hidden",
                        "displayName": "Hidden",
                        "hidden": True,
                        "isDefault": False,
                        "defaultReasoningEffort": "low",
                        "supportedReasoningEfforts": []
                    }}
                ],
                "nextCursor": None
            }}
        }})
    elif meth == "thread/start":
        send({{"id": rid, "result": {{"thread": {{"id": "thr-live-1"}}}}}})
    elif meth == "turn/start":
        tid = m["params"]["threadId"]
        send({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "turn-live-1"}}}}}})
        # Sparse rolling update only sends primary (usedPercent: 30 -> 70% left), preserving secondary (14% left)!
        send({{"method": "account/rateLimits/updated", "params": {{"rateLimits": {{"primary": {{"usedPercent": 30.0, "windowDurationMins": 300}}}}}}}})
        send({{"method": "item/completed", "params": {{"threadId": tid, "item": {{"type": "agentMessage", "text": "live-ok"}}}}}})
        send({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "turn-live-1", "status": "completed"}}}}}})
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_live, fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:0");
        cfg.state_dir = Some(root.to_string_lossy().into_owned());
        let ws_root = root.join("ws");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        cfg.bwrap_bin = Some(make_passthrough_bwrap(root));

        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_live.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );

        // 1. verify_and_inspect_slot actively reads 14% left via account/rateLimits/read (measured = true)
        let inspected = adapter.verify_and_inspect_slot(&slot_home, slot_id).unwrap();
        assert!(inspected.balance.measured);
        assert!((inspected.balance.remaining_pct - 14.0).abs() < 0.1);
        assert_eq!(inspected.balance.health, SlotHealth::Ready);
        assert_eq!(
            inspected.balance.quota_hint.as_deref(),
            Some("5h: 80% left · 7d: 14% left")
        );

        // 2. discover_models queries model/list, filters hidden models, and extracts real efforts
        let models = adapter.discover_models(Some(&slot_home));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-6.3-astra");
        assert!(models[0].is_default);
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(
            models[0].reasoning_efforts,
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        assert_eq!(models[1].id, "gpt-6-luna");
        assert_eq!(
            models[1].reasoning_efforts,
            vec!["low", "medium", "high", "xhigh", "max"]
        );

        // 3. During turn, sparse account/rateLimits/updated merges with secondary (14% left) instead of jumping to 70%!
        let api = RecordingApi::new();
        let mut turn = sample_claimed_turn(
            "t-live-1",
            "att-live-1",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "",
            "",
            "workspace-write",
            json!({}),
            Some("gpt-6.3-astra"),
            "hello",
        );
        turn.account_slot_id = Some(slot_id.to_owned());
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn,
            adapter,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();

        let bals = api.balances();
        assert!(!bals.is_empty());
        let last_rep = &bals.last().unwrap().reports[0];
        assert!(last_rep.measured);
        assert!((last_rep.remaining_pct - 14.0).abs() < 0.1);
        assert_eq!(
            last_rep.quota_hint.as_deref(),
            Some("5h: 70% left · 7d: 14% left")
        );
    }

    #[test]
    fn test_codex_resume_exclude_turns_large_rpc_and_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = make_cfg(tmp.path(), "w-large");
        let api = RecordingApi::new();
        let seen_file = tmp.path().join("seen_resumes.jsonl");

        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        // 1. Verify excludeTurns=true is sent AND a >300 KiB single-line JSON-RPC response parses cleanly.
        let fake_large = tmp.path().join("fake-codex-large");
        fs::write(
            &fake_large,
            format!(
                r#"{py_shebang}
import json, sys
seen_path = {seen:?}
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    meth = m.get("method")
    rid = m.get("id")
    if meth == "initialize":
        send({{"id": rid, "result": {{}}}})
    elif meth == "thread/resume":
        params = m.get("params", {{}})
        with open(seen_path, "a") as f:
            f.write(json.dumps(params) + "\n")
        send({{"id": rid, "result": {{"thread": {{"id": params["threadId"], "blob": "X" * 330000}}}}}})
    elif meth == "turn/start":
        tid = m["params"]["threadId"]
        send({{"id": rid, "result": {{"turn": {{"id": "t-big"}}}}}})
        send({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "t-big"}}}}}})
        send({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "turnId": "t-big", "delta": "large-ok"}}}})
        send({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "t-big", "status": "completed"}}}}}})
"#,
                seen = seen_file.to_string_lossy()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_large, fs::Permissions::from_mode(0o755)).unwrap();

        let adapter_large = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_large.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let turn_large = sample_claimed_turn(
            "t-large",
            "att-large",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-large-1",
            "codex",
            "workspace-write",
            json!({}),
            None,
            "resume big",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn_large,
            adapter_large,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        let term = api.cps().last().unwrap().clone();
        assert_eq!(term["state"], "completed");
        assert_eq!(term["final_text"], "large-ok");
        for cp in api.cps() {
            if let Some(frames) = cp.get("raw_frames").and_then(Value::as_array) {
                for f in frames {
                    assert!(
                        f.as_str().unwrap_or("").len() <= chobits_core::MAX_FRAME_LINE_BYTES,
                        "raw frame must remain capped at 256 KiB"
                    );
                }
            }
        }
        let seen_raw = fs::read_to_string(&seen_file).unwrap();
        let first_params: Value = serde_json::from_str(seen_raw.lines().next().unwrap()).unwrap();
        assert_eq!(first_params.get("excludeTurns"), Some(&json!(true)));

        // 2. Verify -32602 on excludeTurns falls back cleanly to retrying without excludeTurns.
        let seen_fb = tmp.path().join("seen_fallback.jsonl");
        let fake_fb = tmp.path().join("fake-codex-fb");
        fs::write(
            &fake_fb,
            format!(
                r#"{py_shebang}
import json, sys
seen_path = {seen:?}
def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line)
    meth = m.get("method")
    rid = m.get("id")
    if meth == "initialize":
        send({{"id": rid, "result": {{}}}})
    elif meth == "thread/resume":
        params = m.get("params", {{}})
        with open(seen_path, "a") as f:
            f.write(json.dumps(params) + "\n")
        if "excludeTurns" in params:
            send({{"id": rid, "error": {{"code": -32602, "message": "unknown field excludeTurns"}}}})
        else:
            send({{"id": rid, "result": {{"thread": {{"id": params["threadId"]}}}}}})
    elif meth == "turn/start":
        tid = m["params"]["threadId"]
        send({{"id": rid, "result": {{"turn": {{"id": "t-fb"}}}}}})
        send({{"method": "turn/started", "params": {{"threadId": tid, "turn": {{"id": "t-fb"}}}}}})
        send({{"method": "item/agentMessage/delta", "params": {{"threadId": tid, "turnId": "t-fb", "delta": "fallback-ok"}}}})
        send({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "t-fb", "status": "completed"}}}}}})
"#,
                seen = seen_fb.to_string_lossy()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_fb, fs::Permissions::from_mode(0o755)).unwrap();

        api.clear();
        let adapter_fb = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake_fb.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let turn_fb = sample_claimed_turn(
            "t-fb",
            "att-fb",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-fb-1",
            "codex",
            "workspace-write",
            json!({}),
            None,
            "resume old",
        );
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            turn_fb,
            adapter_fb,
            None,
            None,
            Duration::from_millis(20),
            default_cp_opts(),
        )
        .unwrap();
        let term_fb = api.cps().last().unwrap().clone();
        assert_eq!(term_fb["state"], "completed");
        assert_eq!(term_fb["final_text"], "fallback-ok");
        let fb_lines: Vec<Value> = fs::read_to_string(&seen_fb)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(fb_lines.len(), 2);
        assert_eq!(fb_lines[0].get("excludeTurns"), Some(&json!(true)));
        assert!(fb_lines[1].get("excludeTurns").is_none());
    }

    #[test]
    fn test_codex_harness_config_sends_instructions_config_turn_params_and_cold_start() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("workspaces").join("7c9e6679-7425-40de-944b-e07fc1f90ae7");
        fs::create_dir_all(&ws).unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:0");
        cfg.workspaces_dir = Some(dir.path().join("workspaces").to_string_lossy().into_owned());
        cfg.state_dir = Some(dir.path().join("state").to_string_lossy().into_owned());

        let seen_log = dir.path().join("seen.jsonl");
        let fake = dir.path().join("fake-codex-cfg");
        let py_shebang = chobits_core::which("python3")
            .map(|p| format!("#!{}", p.display()))
            .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
        let script = format!(
            r#"{py_shebang}
import json, sys
log_path = {log:?}
def rec(obj):
    with open(log_path, "a") as fh:
        fh.write(json.dumps(obj) + "\n")
for raw in sys.stdin:
    msg = json.loads(raw)
    m = msg.get("method")
    rid = msg.get("id")
    rec(msg)
    if m == "initialize":
        print(json.dumps({{"id": rid, "result": {{"serverInfo": {{"name": "fake"}}}}}}), flush=True)
    elif m == "thread/resume":
        print(json.dumps({{"id": rid, "result": {{"thread": {{"id": msg["params"]["threadId"]}}}}}}), flush=True)
    elif m == "thread/inject_items":
        print(json.dumps({{"id": rid, "result": {{}}}}), flush=True)
    elif m == "turn/start":
        tid = msg["params"]["threadId"]
        print(json.dumps({{"id": rid, "result": {{"turn": {{"id": "turn-cfg-1"}}}}}}), flush=True)
        print(json.dumps({{"method": "item/agentMessage/delta", "params": {{"delta": "cfg-ok"}}}}), flush=True)
        print(json.dumps({{"method": "turn/completed", "params": {{"threadId": tid, "turn": {{"id": "turn-cfg-1", "status": "completed"}}}}}}), flush=True)
"#,
            log = seen_log.to_string_lossy()
        );
        fs::write(&fake, script).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

        let api = RecordingApi::new();
        let adapter = Arc::new(
            CodexWorkerAdapter::new_with_mcp_env(
                cfg.clone(),
                fake.to_string_lossy().into_owned(),
                "never",
                None,
                None,
            )
            .unwrap(),
        );
        let mut turn = sample_claimed_turn(
            "t-cfg",
            "att-cfg",
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "thr-cfg-1",
            "codex",
            "workspace-write",
            json!({}),
            None,
            "run check",
        );
        turn.harness_config = Some(json!({
            "kind": "codex",
            "webSearch": "live",
            "verbosity": "high",
            "summary": "detailed",
            "coldStart": true,
            "advanced": {
                "systemPrompt": "SYS_BASE",
                "developerInstructions": "DEV_INST",
                "promptPrefix": "PRE_LINE",
                "promptSuffix": "SUF_LINE",
                "serviceTier": "priority",
                "outputSchema": "{\"type\":\"object\"}",
                "disabledPluginIds": "plug-a\nplug-b",
                "tools.web_search.allowed_domains": "docs.rs\nrust-lang.org",
                "features.shell_tool": false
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
            default_cp_opts(),
        )
        .unwrap();
        let term = api.cps().last().unwrap().clone();
        assert_eq!(term["state"], "completed");
        assert_eq!(term["final_text"], "cfg-ok");
        assert!(adapter.warm_pool().unwrap().is_empty(), "coldStart should not pool");

        let seen: Vec<Value> = fs::read_to_string(&seen_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let resume = seen.iter().find(|m| m["method"] == "thread/resume").unwrap();
        assert_eq!(resume["params"]["baseInstructions"], "SYS_BASE");
        assert_eq!(resume["params"]["developerInstructions"], "DEV_INST");
        assert_eq!(resume["params"]["config"]["web_search"], "live");
        assert_eq!(resume["params"]["config"]["model_verbosity"], "high");
        assert_eq!(resume["params"]["config"]["features"]["shell_tool"], false);
        assert_eq!(
            resume["params"]["config"]["tools"]["web_search"]["allowed_domains"],
            json!(["docs.rs", "rust-lang.org"])
        );
        assert!(seen.iter().any(|m| m["method"] == "thread/inject_items"));
        let start = seen.iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!(start["params"]["summary"], "detailed");
        assert_eq!(start["params"]["serviceTierForTurn"], "priority");
        assert_eq!(start["params"]["outputSchema"], json!({"type": "object"}));
        assert_eq!(start["params"]["disabledPluginIds"], json!(["plug-a", "plug-b"]));
        let prompt_txt = start["params"]["input"][0]["text"].as_str().unwrap();
        assert!(prompt_txt.starts_with("PRE_LINE\n\n"));
        assert!(prompt_txt.ends_with("\n\nSUF_LINE"));
    }
}
