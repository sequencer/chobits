//! Agent Client Protocol (ACP) stdio JSON-RPC 2.0 transport for `agy-chan`.
//!
//! Communicates with `agy acp` over persistent newline-delimited JSON-RPC stdio pipes,
//! pooling warm processes in `WarmSessionPool` and supporting native background-task turns,
//! mid-turn steering (`session/prompt` while active), cancellation (`session/cancel`),
//! permission handling (`session/request_permission`), and real usage telemetry.

use crate::{
    AgyHarnessOptions, AgyWorkerAdapter, CONTROL_POLL_TIMEOUT, MAX_NDJSON_LINE_BYTES,
    MAX_STDERR_TAIL_LINES, TERMINATE_GRACE, format_agy_auth_error, is_auth_required_message,
    is_session_lost_message, lock_unpoisoned, summarize_agy_tool_params,
};
use chobits_core::checkpoint::AbortCallback;
use chobits_core::sandbox::{stream_process_pipes, terminate_child_process_group};
use chobits_core::{
    ActiveAgentTurn, ActiveTurnGuard, AgentSessionHandle, ControlKind, MAX_FRAME_LINE_BYTES,
    TurnContext, TurnResult, TurnState, UsageAccumulator, WarmChild, WarmPoolKey, WarmSessionPool,
    WorkerError, build_auth_expired_balance_report, is_auth_expired_error, is_rate_limit_error,
    make_status_event, normalize_permission, which,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const ACP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const ACP_CANCEL_GRACE: Duration = Duration::from_secs(2);
const ACP_EOF_EXIT_GRACE: Duration = Duration::from_millis(1500);
const ACP_EXIT_DRAIN_GRACE: Duration = Duration::from_millis(250);
const AGY_LEGACY_BRIDGE_PLUGIN_NAME: &str = "chobits-bridge";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AcpSpawnSignature {
    pub(crate) allow_permissions: bool,
    pub(crate) acp_args: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct AcpRpcError {
    pub(crate) method: String,
    pub(crate) message: String,
    pub(crate) code: Option<i64>,
}

impl AcpRpcError {
    fn new(method: impl Into<String>, message: impl Into<String>, code: Option<i64>) -> Self {
        Self {
            method: method.into(),
            message: message.into(),
            code,
        }
    }
}

impl fmt::Display for AcpRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(code) = self.code {
            write!(f, "{} failed ({code}): {}", self.method, self.message)
        } else {
            write!(f, "{} failed: {}", self.method, self.message)
        }
    }
}

#[derive(Debug)]
pub(crate) enum AcpRpcCallError {
    Rpc(AcpRpcError),
    Timeout(String),
    Runtime(String),
}

impl fmt::Display for AcpRpcCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(e) => write!(f, "{e}"),
            Self::Timeout(s) | Self::Runtime(s) => f.write_str(s),
        }
    }
}

#[derive(Debug)]
pub(crate) enum AcpReadError {
    Timeout,
    Disconnected(String),
}

struct AcpProcessState {
    rpc_seq: u64,
    initialized: bool,
    active_session_id: Option<String>,
    active_mode_id: Option<String>,
    active_model_id: Option<String>,
    active_thought_level: Option<String>,
    stderr_tail: VecDeque<String>,
}

struct AcpProcessInner {
    closed: AtomicBool,
    reaped: AtomicBool,
    stdout_eof: AtomicBool,
    spawn_signature: AcpSpawnSignature,
    agent_session: AgentSessionHandle,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    state: Mutex<AcpProcessState>,
    msg_tx: mpsc::Sender<Option<(String, Value)>>,
    msg_rx: Mutex<mpsc::Receiver<Option<(String, Value)>>>,
}

impl Drop for AcpProcessInner {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        drop(self.stdin.get_mut().unwrap_or_else(|e| e.into_inner()).take());
        self.terminate_and_reap(TERMINATE_GRACE);
    }
}

impl AcpProcessInner {
    fn wait_eof_then_terminate(&self, eof_grace: Duration, term_grace: Duration) {
        if self.reaped.load(Ordering::Acquire) {
            return;
        }
        let deadline = Instant::now() + eof_grace;
        loop {
            {
                let mut child_guard = lock_unpoisoned(&self.child);
                if self.reaped.load(Ordering::Acquire) {
                    return;
                }
                let Some(child) = child_guard.as_mut() else {
                    self.reaped.store(true, Ordering::Release);
                    return;
                };
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        *child_guard = None;
                        self.reaped.store(true, Ordering::Release);
                        return;
                    }
                    Ok(None) => {}
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        self.terminate_and_reap(term_grace);
    }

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

    fn push_stderr(&self, line: String) {
        let mut st = lock_unpoisoned(&self.state);
        if st.stderr_tail.len() >= MAX_STDERR_TAIL_LINES {
            st.stderr_tail.pop_front();
        }
        st.stderr_tail.push_back(line);
    }

    fn on_stdout_line(&self, line: String) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(parsed @ Value::Object(_)) => {
                let _ = self.msg_tx.send(Some((line, parsed)));
            }
            Err(_) if line.len() >= MAX_NDJSON_LINE_BYTES => {
                self.push_stderr(format!(
                    "agy acp JSON-RPC line exceeded {} bytes and was truncated",
                    MAX_NDJSON_LINE_BYTES
                ));
                let _ = self.msg_tx.send(None);
            }
            _ => {
                self.push_stderr(trimmed.to_owned());
            }
        }
    }
}

/// Managed `agy acp` child process speaking newline-delimited JSON-RPC 2.0 over stdio.
#[derive(Clone)]
pub(crate) struct AgyAcpProcess {
    inner: Arc<AcpProcessInner>,
}

impl AgyAcpProcess {
    pub(crate) fn new(
        mut child: Child,
        spawn_signature: AcpSpawnSignature,
        agent_session: AgentSessionHandle,
    ) -> Self {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (msg_tx, msg_rx) = mpsc::channel::<Option<(String, Value)>>();

        let inner = Arc::new(AcpProcessInner {
            closed: AtomicBool::new(false),
            reaped: AtomicBool::new(false),
            stdout_eof: AtomicBool::new(false),
            spawn_signature,
            agent_session,
            stdin: Mutex::new(stdin),
            child: Mutex::new(Some(child)),
            state: Mutex::new(AcpProcessState {
                rpc_seq: 0,
                initialized: false,
                active_session_id: None,
                active_mode_id: None,
                active_model_id: None,
                active_thought_level: None,
                stderr_tail: VecDeque::with_capacity(MAX_STDERR_TAIL_LINES),
            }),
            msg_tx,
            msg_rx: Mutex::new(msg_rx),
        });

        struct EofGuard(Weak<AcpProcessInner>);
        impl Drop for EofGuard {
            fn drop(&mut self) {
                if let Some(inner) = self.0.upgrade() {
                    inner.stdout_eof.store(true, Ordering::Release);
                    let _ = inner.msg_tx.send(None);
                }
            }
        }

        let out_guard = EofGuard(Arc::downgrade(&inner));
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
                    inner.push_stderr(line);
                }
            })),
            MAX_NDJSON_LINE_BYTES,
            MAX_FRAME_LINE_BYTES,
        );

        Self { inner }
    }

    fn spawn_signature(&self) -> &AcpSpawnSignature {
        &self.inner.spawn_signature
    }

    fn agent_session(&self) -> &AgentSessionHandle {
        &self.inner.agent_session
    }

    fn is_initialized(&self) -> bool {
        lock_unpoisoned(&self.inner.state).initialized
    }

    fn set_initialized(&self, initialized: bool) {
        lock_unpoisoned(&self.inner.state).initialized = initialized;
    }

    fn active_session_id(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state).active_session_id.clone()
    }

    fn set_active_session_id(&self, sid: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_session_id = sid;
    }

    fn active_mode_id(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state).active_mode_id.clone()
    }

    fn set_active_mode_id(&self, mode: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_mode_id = mode;
    }

    fn active_model_id(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state).active_model_id.clone()
    }

    fn set_active_model_id(&self, model: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_model_id = model;
    }

    fn active_thought_level(&self) -> Option<String> {
        lock_unpoisoned(&self.inner.state)
            .active_thought_level
            .clone()
    }

    fn set_active_thought_level(&self, level: Option<String>) {
        lock_unpoisoned(&self.inner.state).active_thought_level = level;
    }

    fn next_rpc_id(&self) -> u64 {
        let mut st = lock_unpoisoned(&self.inner.state);
        st.rpc_seq += 1;
        st.rpc_seq
    }

    fn stderr_summary(&self) -> String {
        let st = lock_unpoisoned(&self.inner.state);
        st.stderr_tail
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    }

    fn has_exited(&self) -> bool {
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
            Ok(Some(_)) | Err(_) => {
                self.inner.reaped.store(true, Ordering::Release);
                *child_guard = None;
                true
            }
            Ok(None) => false,
        }
    }

    fn stdout_eof(&self) -> bool {
        self.inner.stdout_eof.load(Ordering::Acquire)
    }

    fn send_raw(&self, obj: &Value) -> Result<(), String> {
        let mut payload = serde_json::to_vec(obj)
            .map_err(|err| format!("Failed to serialize ACP JSON-RPC payload: {err}"))?;
        payload.push(b'\n');
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("agy acp process is closed".to_owned());
        }
        let mut stdin_guard = lock_unpoisoned(&self.inner.stdin);
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("agy acp process is closed".to_owned());
        }
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err("agy acp stdin is closed".to_owned());
        };
        stdin
            .write_all(&payload)
            .map_err(|err| format!("agy acp stdin write failed: {err}"))?;
        stdin
            .flush()
            .map_err(|err| format!("agy acp stdin flush failed: {err}"))?;
        Ok(())
    }

    fn send_request(&self, method: &str, params: Value) -> Result<u64, String> {
        let rpc_id = self.next_rpc_id();
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": method,
            "params": params,
        }))?;
        Ok(rpc_id)
    }

    fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        self.send_raw(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    fn disconnected_error(&self) -> AcpReadError {
        let detail = self.stderr_summary();
        let msg = if detail.is_empty() {
            "agy acp disconnected".to_owned()
        } else {
            format!("agy acp disconnected ({detail})")
        };
        AcpReadError::Disconnected(msg)
    }

    fn read_next(&self, timeout: Duration) -> Result<(String, Value), AcpReadError> {
        let rx = lock_unpoisoned(&self.inner.msg_rx);
        match rx.recv_timeout(timeout) {
            Ok(Some(item)) => Ok(item),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(rx);
                Err(self.disconnected_error())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(AcpReadError::Timeout),
        }
    }

    fn try_read_next(&self) -> Result<Option<(String, Value)>, AcpReadError> {
        let rx = lock_unpoisoned(&self.inner.msg_rx);
        match rx.try_recv() {
            Ok(Some(item)) => Ok(Some(item)),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                drop(rx);
                Err(self.disconnected_error())
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
        }
    }

    fn read_next_or_exit(
        &self,
        exited_at: &mut Option<Instant>,
    ) -> Result<Option<(String, Value)>, AcpReadError> {
        match self.read_next(CONTROL_POLL_TIMEOUT) {
            Ok(item) => Ok(Some(item)),
            Err(AcpReadError::Disconnected(err)) => Err(AcpReadError::Disconnected(err)),
            Err(AcpReadError::Timeout) => {
                if self.has_exited() {
                    if let Ok(Some(item)) = self.try_read_next() {
                        return Ok(Some(item));
                    }
                    let first_seen = *exited_at.get_or_insert_with(Instant::now);
                    if self.stdout_eof() || first_seen.elapsed() >= ACP_EXIT_DRAIN_GRACE {
                        return Err(self.disconnected_error());
                    }
                }
                Ok(None)
            }
        }
    }

    fn rpc(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, AcpRpcCallError> {
        let rpc_id = self
            .send_request(method, params)
            .map_err(AcpRpcCallError::Runtime)?;
        let expected_id = json!(rpc_id);
        let deadline = Instant::now() + timeout;

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(AcpRpcCallError::Timeout(format!(
                    "agy acp RPC '{method}' timed out"
                )));
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            let (_, msg) = match self.read_next(slice) {
                Ok(item) => item,
                Err(AcpReadError::Timeout) => {
                    if self.has_exited() {
                        match self.try_read_next() {
                            Ok(Some(item)) => item,
                            _ => {
                                let detail = self.stderr_summary();
                                let suffix = if detail.is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({detail})")
                                };
                                return Err(AcpRpcCallError::Runtime(format!(
                                    "agy acp exited during '{method}'{suffix}"
                                )));
                            }
                        }
                    } else {
                        continue;
                    }
                }
                Err(AcpReadError::Disconnected(err)) => {
                    return Err(AcpRpcCallError::Runtime(err));
                }
            };

            if msg.get("method").is_some() {
                if let Some(req_id) = msg.get("id") {
                    self.send_raw(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32601,
                            "message": "Unsupported client request",
                        }
                    }))
                    .map_err(AcpRpcCallError::Runtime)?;
                }
                continue;
            }

            if msg.get("id") == Some(&expected_id) {
                if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                    let (code, message) = parse_rpc_error_object(err);
                    return Err(AcpRpcCallError::Rpc(AcpRpcError::new(method, message, code)));
                }
                return Ok(match msg.get("result") {
                    Some(v) if v.is_object() => v.clone(),
                    _ => Value::Object(Map::new()),
                });
            }
        }
    }

    pub(crate) fn terminate_now(&self) {
        self.inner.closed.store(true, Ordering::Release);
        let _ = self.inner.msg_tx.send(None);
        if let Ok(mut g) = self.inner.stdin.try_lock() {
            drop(g.take());
        }
        self.inner.terminate_and_reap(TERMINATE_GRACE);
        drop(lock_unpoisoned(&self.inner.stdin).take());
    }
}

impl WarmChild for AgyAcpProcess {
    fn is_alive(&self) -> bool {
        !self.inner.closed.load(Ordering::Acquire) && !self.has_exited()
    }

    fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        let _ = self.inner.msg_tx.send(None);
        drop(lock_unpoisoned(&self.inner.stdin).take());
        self.inner
            .wait_eof_then_terminate(ACP_EOF_EXIT_GRACE, TERMINATE_GRACE);
    }
}

fn parse_rpc_error_object(err: &Value) -> (Option<i64>, String) {
    if let Some(obj) = err.as_object() {
        let code = obj.get("code").and_then(Value::as_i64);
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "ACP RPC error".to_owned());
        return (code, message);
    }
    let msg = match err {
        Value::String(s) if !s.trim().is_empty() => s.trim().to_owned(),
        other => other.to_string(),
    };
    (None, msg)
}

/// Map a normalized Chobits permission tier + `require_approval` into an `agy acp` mode ID.
pub fn acp_mode_for_permission(permission: &str, require_approval: bool) -> &'static str {
    match permission {
        "read-only" => "plan",
        "workspace-write" if !require_approval => "accept-edits",
        "full-access" if !require_approval => "auto",
        _ => "default",
    }
}

/// Select the best ACP `optionId` from `session/request_permission` options for `allow` / deny.
pub fn choose_acp_permission_option(options: &[Value], allow: bool) -> Option<String> {
    let preferred_kinds: &[&str] = if allow {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for target_kind in preferred_kinds {
        for opt in options {
            if opt.get("kind").and_then(Value::as_str) == Some(*target_kind)
                && let Some(id) = opt
                    .get("optionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return Some(id.to_owned());
            }
        }
    }
    let fallback_prefix = if allow { "allow" } else { "reject" };
    let fallback_id = if allow { "allow" } else { "deny" };
    for opt in options {
        let kind = opt
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let id = opt
            .get("optionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !id.is_empty()
            && (kind.starts_with(fallback_prefix) || id.eq_ignore_ascii_case(fallback_id))
        {
            return Some(id.to_owned());
        }
    }
    None
}

/// Detect an ACP quota-reached warning banner returned as the sole message of a turn.
pub fn is_acp_quota_banner(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let stripped = trimmed
        .strip_prefix('⚠')
        .map(|s| s.trim_start_matches('\u{fe0f}').trim())?;
    if !stripped.is_empty() && stripped.len() <= 400 && is_rate_limit_error(stripped) {
        return Some(stripped.to_owned());
    }
    None
}

/// Remove a legacy PTY `chobits-bridge` plugin left under `<home>/.gemini/config/plugins/chobits-bridge/`.
///
/// The old PTY transport wrote a `PreToolUse` hook calling `agy-chan --hook-relay`, which fails closed
/// when `CHOBITS_HOOK_BRIDGE_URL` is unset. ACP does not use hooks and must not inherit that plugin.
pub fn remove_stale_agy_bridge_plugin(home_dir: &Path) {
    let plugin_dir = home_dir
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join(AGY_LEGACY_BRIDGE_PLUGIN_NAME);
    if plugin_dir.file_name().and_then(|s| s.to_str()) != Some(AGY_LEGACY_BRIDGE_PLUGIN_NAME) {
        return;
    }
    if plugin_dir.join("hooks.json").is_file() || plugin_dir.join("plugin.json").is_file() {
        let _ = std::fs::remove_dir_all(&plugin_dir);
    }
}

fn is_acp_auth_error(code: Option<i64>, message: &str) -> bool {
    code == Some(-32000) || is_auth_required_message(message) || is_auth_expired_error(message)
}

fn is_acp_session_lost_error(code: Option<i64>, message: &str) -> bool {
    code == Some(-32002) || is_session_lost_message(message)
}

fn is_acp_resume_load_fallback_error(code: Option<i64>, message: &str) -> bool {
    if code != Some(-32603) {
        return false;
    }
    let low = message.to_ascii_lowercase();
    low.contains("session/load") || low.contains("failed to read session")
}

fn extract_acp_chunk_text(update: &Map<String, Value>) -> Option<&str> {
    match update.get("content") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        Some(Value::Object(obj)) => obj
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

struct AcpTurnTracker {
    accumulated_text: String,
    last_message_id: Option<String>,
    pending_thought_id: Option<String>,
    pending_thought_text: String,
    pending_thought_started: Option<Instant>,
    pending_thought_emitted: bool,
    thought_seq: u64,
    open_tools: HashMap<String, (String, String, Instant)>,
    saw_tool_call: bool,
    saw_usage: bool,
    usage_acc: UsageAccumulator,
}

impl AcpTurnTracker {
    fn new() -> Self {
        Self {
            accumulated_text: String::new(),
            last_message_id: None,
            pending_thought_id: None,
            pending_thought_text: String::new(),
            pending_thought_started: None,
            pending_thought_emitted: false,
            thought_seq: 0,
            open_tools: HashMap::new(),
            saw_tool_call: false,
            saw_usage: false,
            usage_acc: UsageAccumulator::new(),
        }
    }

    fn flush_thought(&mut self, ctx: &TurnContext) {
        let text = std::mem::take(&mut self.pending_thought_text);
        let id = self.pending_thought_id.take();
        let started = self.pending_thought_started.take();
        let emitted = std::mem::take(&mut self.pending_thought_emitted);
        let trimmed = text.trim();
        if trimmed.is_empty() && !emitted {
            return;
        }
        let ev_id = id
            .filter(|s| !s.is_empty())
            .map(|s| format!("agy-thought-{s}"));
        let duration_ms = started.map(|s| s.elapsed().as_millis() as u64);
        ctx.emit_status_event(make_status_event(
            ev_id.as_deref(),
            "thought",
            "done",
            "thinking",
            trimmed,
            None,
            duration_ms,
        ));
    }

    fn handle_update(&mut self, update: &Map<String, Value>, ctx: &TurnContext) {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "agent_thought_chunk" => {
                if let Some(chunk) = extract_acp_chunk_text(update) {
                    let msg_id = update
                        .get("messageId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    if self.pending_thought_id.is_some()
                        && msg_id.is_some()
                        && self.pending_thought_id != msg_id
                    {
                        self.flush_thought(ctx);
                    }
                    if self.pending_thought_id.is_none() {
                        let resolved_id = msg_id.unwrap_or_else(|| {
                            self.thought_seq += 1;
                            format!("seq-{}", self.thought_seq)
                        });
                        self.pending_thought_id = Some(resolved_id);
                        self.pending_thought_started = Some(Instant::now());
                        self.pending_thought_emitted = false;
                    }
                    self.pending_thought_text.push_str(chunk);
                    let trimmed = self.pending_thought_text.trim();
                    if !self.pending_thought_emitted && !trimmed.is_empty() {
                        let ev_id = self
                            .pending_thought_id
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| format!("agy-thought-{s}"));
                        ctx.emit_status_event(make_status_event(
                            ev_id.as_deref(),
                            "thought",
                            "running",
                            "thinking",
                            trimmed,
                            None,
                            None,
                        ));
                        self.pending_thought_emitted = true;
                    }
                }
            }
            "agent_message_chunk" => {
                self.flush_thought(ctx);
                if let Some(chunk) = extract_acp_chunk_text(update) {
                    let msg_id = update
                        .get("messageId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    if let Some(ref next_id) = msg_id
                        && let Some(ref prev_id) = self.last_message_id
                        && prev_id != next_id
                        && !self.accumulated_text.is_empty()
                        && !self.accumulated_text.ends_with('\n')
                        && !chunk.starts_with('\n')
                    {
                        self.accumulated_text.push_str("\n\n");
                    }
                    if msg_id.is_some() {
                        self.last_message_id = msg_id;
                    }
                    self.accumulated_text.push_str(chunk);
                }
            }
            "tool_call" | "tool_call_update" => {
                self.flush_thought(ctx);
                self.saw_tool_call = true;
                self.handle_tool_update(update, ctx);
            }
            "usage_update" => {
                if let Some(u) = self.usage_acc.observe_agy_acp_update(update) {
                    self.saw_usage = true;
                    ctx.report_usage(u);
                }
            }
            _ => {}
        }
    }

    fn handle_tool_update(&mut self, update: &Map<String, Value>, ctx: &TurnContext) {
        let tool_id = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("agy-tool")
            .to_owned();
        let raw_status = update
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("in_progress")
            .trim()
            .to_ascii_lowercase();
        let mapped_status = match raw_status.as_str() {
            "completed" | "done" | "succeeded" => "done",
            "failed" | "error" | "cancelled" | "canceled" => "error",
            _ => "running",
        };
        let raw_name = update
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let params_val = update.get("args").or_else(|| update.get("rawInput"));
        let title = update
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("");

        if mapped_status == "running" {
            if self.open_tools.contains_key(&tool_id) {
                return;
            }
            let name = raw_name.unwrap_or("tool").to_owned();
            let mut detail = summarize_agy_tool_params(&name, params_val);
            if detail.is_empty() && !title.is_empty() {
                detail = title.to_owned();
            }
            self.open_tools
                .insert(tool_id.clone(), (name.clone(), detail.clone(), Instant::now()));
            ctx.emit_status_event(make_status_event(
                Some(&tool_id),
                "tool",
                "running",
                &name,
                &detail,
                None,
                None,
            ));
        } else {
            let (name, detail, duration_ms) = if let Some((prev_name, prev_detail, started)) =
                self.open_tools.remove(&tool_id)
            {
                let name = raw_name.map(ToOwned::to_owned).unwrap_or(prev_name);
                let mut detail = summarize_agy_tool_params(&name, params_val);
                if detail.is_empty() {
                    detail = if !prev_detail.is_empty() {
                        prev_detail
                    } else {
                        title.to_owned()
                    };
                }
                (name, detail, Some(started.elapsed().as_millis() as u64))
            } else {
                let name = raw_name.unwrap_or("tool").to_owned();
                let mut detail = summarize_agy_tool_params(&name, params_val);
                if detail.is_empty() && !title.is_empty() {
                    detail = title.to_owned();
                }
                (name, detail, None)
            };
            ctx.emit_status_event(make_status_event(
                Some(&tool_id),
                "tool",
                mapped_status,
                &name,
                &detail,
                None,
                duration_ms,
            ));
        }
    }

    fn handle_prompt_result(&mut self, result: &Map<String, Value>, ctx: &TurnContext) {
        if let Some(u) = self.usage_acc.observe_agy_acp_result(result) {
            self.saw_usage = true;
            ctx.report_usage(u);
        }
    }

    fn finalize_open_events(&mut self, ctx: &TurnContext, terminal_tool_status: &str) {
        self.flush_thought(ctx);
        let open: Vec<_> = self.open_tools.drain().collect();
        for (tool_id, (name, detail, started)) in open {
            ctx.emit_status_event(make_status_event(
                Some(&tool_id),
                "tool",
                terminal_tool_status,
                &name,
                &detail,
                None,
                Some(started.elapsed().as_millis() as u64),
            ));
        }
    }
}

struct AcpTurnCleanup<'a> {
    _agent_turn_guard: Option<ActiveTurnGuard>,
    adapter: &'a AgyWorkerAdapter,
    ctx: &'a TurnContext,
    abort_tok: u64,
    child: Option<AgyAcpProcess>,
    release_state: Option<(WarmPoolKey, TurnState, bool)>,
    force_terminate: bool,
}

impl Drop for AcpTurnCleanup<'_> {
    fn drop(&mut self) {
        self.ctx.set_abort_handler(None);
        self.adapter.unregister_abort(self.abort_tok);
        if let Some(child) = self.child.take() {
            if let Some((key, outcome, clean_completed)) = self.release_state.take()
                && clean_completed
                && !self.force_terminate
            {
                self.adapter.warm_pool.release(key, child, outcome, false);
            } else if self.force_terminate {
                child.terminate_now();
            } else {
                child.close();
            }
        }
    }
}

impl AgyWorkerAdapter {
    fn spawn_acp_process(
        &self,
        ctx: &TurnContext,
        resolved_bin: &Path,
        allow_permissions: bool,
        opts: &AgyHarnessOptions,
        active_slot_home: Option<&Path>,
        child_env: &HashMap<String, String>,
    ) -> Result<AgyAcpProcess, WorkerError> {
        let mut raw_cmd = Vec::with_capacity(opts.acp_args.len() + 3);
        raw_cmd.push(resolved_bin.to_string_lossy().into_owned());
        raw_cmd.push("acp".to_owned());
        if allow_permissions {
            raw_cmd.push("--dangerously-skip-permissions".to_owned());
        }
        raw_cmd.extend(opts.acp_args.iter().cloned());

        let agent_session = self.agent_bridge.register_session();
        let sandboxed_cmd = ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home,
            Some(agent_session.url_file_dir()),
        )?;
        let mut spawn_env = child_env.clone();
        agent_session.apply_env(&mut spawn_env);
        let child = ctx
            .spawner()
            .spawn(
                &sandboxed_cmd,
                Some(&ctx.working_dir),
                Some(&spawn_env),
                Stdio::piped(),
                Stdio::piped(),
                Stdio::piped(),
            )
            .map_err(|err| WorkerError::Transient(format!("Failed to spawn agy acp: {err}")))?;

        Ok(AgyAcpProcess::new(
            child,
            AcpSpawnSignature {
                allow_permissions,
                acp_args: opts.acp_args.clone(),
            },
            agent_session,
        ))
    }

    pub(crate) fn execute_turn_acp(&self, ctx: &TurnContext, opts: &AgyHarnessOptions) -> TurnResult {
        // 1. Pre-flight checks strictly BEFORE ctx.enter_running()
        let Some(resolved_bin) = which(&self.agy_bin) else {
            return TurnResult::failed(
                format!("agy binary not found: {}", self.agy_bin),
                ctx.make_binding(""),
            );
        };
        let raw_effort_val = match ctx.effort_flag_value() {
            Ok(v) => v,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let norm_perm = match normalize_permission(Some(&opts.permission)) {
            Ok(Some(p)) => p,
            Ok(None) => "full-access".to_owned(),
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let is_resume = !bound_sid.is_empty();
        let (model_hint, effort_val) =
            self.resolve_cli_model_and_effort(ctx.model_hint().as_deref(), raw_effort_val.as_deref());
        let cfg_fp = ctx.harness_config_fingerprint();
        let pool_effort_key = if cfg_fp.is_empty() {
            effort_val.clone()
        } else {
            Some(format!("{}|cfg:{cfg_fp}", effort_val.as_deref().unwrap_or("")))
        };

        let allow_permissions =
            matches!(norm_perm.as_str(), "full-access" | "workspace-write") && !opts.require_approval;
        let acp_mode_id = acp_mode_for_permission(&norm_perm, opts.require_approval);
        let desired_sig = AcpSpawnSignature {
            allow_permissions,
            acp_args: opts.acp_args.clone(),
        };

        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        if let Some(ref home) = active_slot_home {
            chobits_core::sandbox::apply_slot_environment(&mut child_env, home, "agy");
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
        if let Some(ref home) = effective_home {
            remove_stale_agy_bridge_plugin(home);
        }

        let cold_start = ctx.harness_cold_start();
        let spawn_fresh = || {
            self.spawn_acp_process(
                ctx,
                &resolved_bin,
                allow_permissions,
                opts,
                active_slot_home.as_deref(),
                &child_env,
            )
        };

        let child = if cold_start {
            match spawn_fresh() {
                Ok(c) => c,
                Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid)),
            }
        } else {
            let acquired = self.warm_pool.acquire_for_slot(
                &ctx.parsed_address,
                &bound_sid,
                &norm_perm,
                &ctx.working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
                |_sid, _perm, _wd, _m, _e| spawn_fresh(),
            );
            match acquired {
                Ok(c) if c.spawn_signature() == &desired_sig => c,
                Ok(stale) => {
                    stale.close();
                    match spawn_fresh() {
                        Ok(c) => c,
                        Err(err) => {
                            return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid));
                        }
                    }
                }
                Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding(&bound_sid)),
            }
        };

        let aborted = Arc::new(AtomicBool::new(false));
        let abort_flag = Arc::clone(&aborted);
        let abort_child = child.clone();
        let abort_cb: AbortCallback = Arc::new(move || {
            abort_flag.store(true, Ordering::Release);
            abort_child.terminate_now();
        });
        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let agent_turn_guard = child
            .agent_session()
            .activate_turn(ActiveAgentTurn::from_turn_context(ctx, false));
        let mut cleanup = AcpTurnCleanup {
            _agent_turn_guard: Some(agent_turn_guard),
            adapter: self,
            ctx,
            abort_tok,
            child: Some(child.clone()),
            release_state: None,
            force_terminate: false,
        };
        ctx.set_abort_handler(Some(abort_cb));

        let handshake_timeout = self.effective_acp_handshake_timeout();
        let working_dir_str = ctx.working_dir.to_string_lossy().into_owned();
        let mut session_id = bound_sid.clone();
        let mut cancelled_or_aborted = false;

        let result = (|| -> TurnResult {
            // 2. ACP initialize handshake
            if !child.is_initialized() {
                if let Err(err) = child.rpc(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {},
                    }),
                    handshake_timeout,
                ) {
                    cancelled_or_aborted = true;
                    let err_str = err.to_string();
                    if is_auth_required_message(&err_str) || is_auth_expired_error(&err_str) {
                        let summary = format_agy_auth_error(&err_str, &child_env);
                        if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                            ctx.report_slot_balance(build_auth_expired_balance_report(
                                slot_id, &summary,
                            ));
                        }
                        return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                    }
                    Self::report_slot_error_if_needed(ctx, &err_str);
                    return TurnResult::failed(
                        format!("agy acp initialize failed: {err_str}"),
                        ctx.make_binding(&bound_sid),
                    );
                }
                child.set_initialized(true);
            }

            // 3. Open or resume ACP session
            let mut opened_fresh_session = false;
            if is_resume {
                if child.active_session_id().as_deref() != Some(bound_sid.as_str()) {
                    let resume_params = json!({
                        "sessionId": bound_sid,
                        "cwd": working_dir_str,
                        "mcpServers": [],
                    });
                    let attach_res = match child.rpc(
                        "session/resume",
                        resume_params.clone(),
                        handshake_timeout,
                    ) {
                        Ok(val) => Ok(val),
                        Err(AcpRpcCallError::Rpc(err))
                            if is_acp_resume_load_fallback_error(err.code, &err.message) =>
                        {
                            child.rpc("session/load", resume_params, handshake_timeout)
                        }
                        Err(err) => Err(err),
                    };
                    match attach_res {
                        Ok(_) => {
                            opened_fresh_session = true;
                            child.set_active_session_id(Some(bound_sid.clone()));
                        }
                        Err(AcpRpcCallError::Rpc(err)) => {
                            cancelled_or_aborted = true;
                            if is_acp_auth_error(err.code, &err.message) {
                                let summary = format_agy_auth_error(&err.message, &child_env);
                                if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                                    ctx.report_slot_balance(build_auth_expired_balance_report(
                                        slot_id, &summary,
                                    ));
                                }
                                return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                            }
                            if !is_rate_limit_error(&err.message)
                                && is_acp_session_lost_error(err.code, &err.message)
                            {
                                return TurnResult::session_lost(
                                    err.message,
                                    ctx.make_binding(&bound_sid),
                                );
                            }
                            Self::report_slot_error_if_needed(ctx, &err.message);
                            return TurnResult::failed(
                                format!("agy acp session resume failed: {err}"),
                                ctx.make_binding(&bound_sid),
                            );
                        }
                        Err(err) => {
                            cancelled_or_aborted = true;
                            let err_str = err.to_string();
                            if is_auth_required_message(&err_str) || is_auth_expired_error(&err_str)
                            {
                                let summary = format_agy_auth_error(&err_str, &child_env);
                                if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                                    ctx.report_slot_balance(build_auth_expired_balance_report(
                                        slot_id, &summary,
                                    ));
                                }
                                return TurnResult::failed(summary, ctx.make_binding(&bound_sid));
                            }
                            Self::report_slot_error_if_needed(ctx, &err_str);
                            return TurnResult::failed(
                                format!("agy acp session resume error: {err_str}"),
                                ctx.make_binding(&bound_sid),
                            );
                        }
                    }
                }
            } else {
                let res = match child.rpc(
                    "session/new",
                    json!({
                        "cwd": working_dir_str,
                        "mcpServers": [],
                    }),
                    handshake_timeout,
                ) {
                    Ok(val) => val,
                    Err(AcpRpcCallError::Rpc(err)) => {
                        cancelled_or_aborted = true;
                        if is_acp_auth_error(err.code, &err.message) {
                            let summary = format_agy_auth_error(&err.message, &child_env);
                            if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                                ctx.report_slot_balance(build_auth_expired_balance_report(
                                    slot_id, &summary,
                                ));
                            }
                            return TurnResult::failed(summary, ctx.make_binding(""));
                        }
                        Self::report_slot_error_if_needed(ctx, &err.message);
                        return TurnResult::failed(
                            format!("agy acp session/new failed: {err}"),
                            ctx.make_binding(""),
                        );
                    }
                    Err(err) => {
                        cancelled_or_aborted = true;
                        let err_str = err.to_string();
                        if is_auth_required_message(&err_str) || is_auth_expired_error(&err_str) {
                            let summary = format_agy_auth_error(&err_str, &child_env);
                            if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                                ctx.report_slot_balance(build_auth_expired_balance_report(
                                    slot_id, &summary,
                                ));
                            }
                            return TurnResult::failed(summary, ctx.make_binding(""));
                        }
                        Self::report_slot_error_if_needed(ctx, &err_str);
                        return TurnResult::failed(
                            format!("agy acp session/new error: {err_str}"),
                            ctx.make_binding(""),
                        );
                    }
                };
                let Some(new_sid) = res
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    cancelled_or_aborted = true;
                    return TurnResult::failed(
                        "agy acp session/new response missing sessionId",
                        ctx.make_binding(""),
                    );
                };
                opened_fresh_session = true;
                session_id = new_sid;
                child.set_active_session_id(Some(session_id.clone()));
                ctx.bind_session(&session_id);
            }

            // 4. Apply session mode, model, and thought level when freshly opened or changed
            if opened_fresh_session || child.active_mode_id().as_deref() != Some(acp_mode_id) {
                match child.rpc(
                    "session/set_mode",
                    json!({
                        "sessionId": session_id,
                        "modeId": acp_mode_id,
                    }),
                    handshake_timeout,
                ) {
                    Ok(_) => child.set_active_mode_id(Some(acp_mode_id.to_owned())),
                    Err(AcpRpcCallError::Rpc(ref err)) if err.code == Some(-32601) => {
                        child.set_active_mode_id(Some(acp_mode_id.to_owned()));
                    }
                    Err(err) => {
                        cancelled_or_aborted = true;
                        return TurnResult::failed(
                            format!("agy acp session/set_mode failed: {err}"),
                            ctx.make_binding(&session_id),
                        );
                    }
                }
            }

            if let Some(ref model) = model_hint
                && (opened_fresh_session
                    || child.active_model_id().as_deref() != Some(model.as_str()))
            {
                match child.rpc(
                    "session/set_model",
                    json!({
                        "sessionId": session_id,
                        "modelId": model,
                    }),
                    handshake_timeout,
                ) {
                    Ok(_) => child.set_active_model_id(Some(model.clone())),
                    Err(AcpRpcCallError::Rpc(ref err)) if err.code == Some(-32601) => {
                        child.set_active_model_id(Some(model.clone()));
                    }
                    Err(err) => {
                        cancelled_or_aborted = true;
                        return TurnResult::failed(
                            format!("agy acp session/set_model failed: {err}"),
                            ctx.make_binding(&session_id),
                        );
                    }
                }
            }

            if let Some(ref effort) = effort_val
                && (opened_fresh_session
                    || child.active_thought_level().as_deref() != Some(effort.as_str()))
            {
                match child.rpc(
                    "session/set_config_option",
                    json!({
                        "sessionId": session_id,
                        "configId": "thought_level",
                        "value": effort,
                    }),
                    handshake_timeout,
                ) {
                    Ok(_) => child.set_active_thought_level(Some(effort.clone())),
                    Err(AcpRpcCallError::Rpc(ref err)) if err.code == Some(-32601) => {
                        child.set_active_thought_level(Some(effort.clone()));
                    }
                    Err(err) => {
                        cancelled_or_aborted = true;
                        return TurnResult::failed(
                            format!("agy acp thought_level configuration failed: {err}"),
                            ctx.make_binding(&session_id),
                        );
                    }
                }
            }

            if aborted.load(Ordering::Acquire) {
                cancelled_or_aborted = true;
                return TurnResult::failed(
                    "Execution aborted during pre-flight",
                    ctx.make_binding(&session_id),
                );
            }

            // 5. Mandatory seq=0 barrier BEFORE delivering the turn prompt
            match ctx.enter_running() {
                Ok(true) => {}
                Ok(false) => {
                    cancelled_or_aborted = true;
                    return TurnResult::cancelled(
                        "Turn cancelled or aborted before execution",
                        ctx.make_binding(&session_id),
                    );
                }
                Err(err) => {
                    cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("agy acp adapter error: {err}"),
                        ctx.make_binding(&session_id),
                    );
                }
            }

            // 6. Send primary prompt and stream ACP updates until all in-flight prompts return
            let prompt = ctx.build_prompt();
            let primary_rpc_id = match child.send_request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": prompt }],
                }),
            ) {
                Ok(id) => id,
                Err(err) => {
                    cancelled_or_aborted = true;
                    return TurnResult::failed(
                        format!("agy acp session/prompt send failed: {err}"),
                        ctx.make_binding(&session_id),
                    );
                }
            };

            let mut in_flight_prompt_ids: HashSet<u64> = HashSet::from([primary_rpc_id]);
            let mut resume_confirmed = !is_resume;
            let mut cancel_requested = false;
            let mut cancel_reason = String::new();
            let mut cancel_deadline: Option<Instant> = None;
            let mut saw_cancelled_stop = false;
            let mut prompt_error: Option<(Option<i64>, String)> = None;
            let mut session_lost_err: Option<String> = None;
            let mut disconnect_err: Option<String> = None;
            let mut exited_at: Option<Instant> = None;
            let mut tracker = AcpTurnTracker::new();

            loop {
                while let Some(ctrl) = ctx.poll_control(None) {
                    match ctrl.kind {
                        ControlKind::Steer => {
                            match child.send_request(
                                "session/prompt",
                                json!({
                                    "sessionId": session_id,
                                    "prompt": [{ "type": "text", "text": ctrl.instruction }],
                                }),
                            ) {
                                Ok(steer_id) => {
                                    in_flight_prompt_ids.insert(steer_id);
                                    if ctrl.steer_seq > 0 {
                                        ctx.ack_steer(ctrl.steer_seq);
                                    }
                                }
                                Err(err) => {
                                    cancelled_or_aborted = true;
                                    disconnect_err =
                                        Some(format!("agy acp steer send failed: {err}"));
                                    break;
                                }
                            }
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
                                Some(Instant::now() + self.effective_acp_cancel_grace());
                            let _ = child.send_notification(
                                "session/cancel",
                                json!({ "sessionId": session_id }),
                            );
                        }
                        ControlKind::Cancel => {}
                    }
                }

                if disconnect_err.is_some() {
                    break;
                }

                if aborted.load(Ordering::Acquire) {
                    cancelled_or_aborted = true;
                    break;
                }

                if cancel_requested
                    && cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                {
                    cancelled_or_aborted = true;
                    child.terminate_now();
                    break;
                }

                let (raw_line, msg) = match child.read_next_or_exit(&mut exited_at) {
                    Ok(Some(item)) => item,
                    Ok(None) | Err(AcpReadError::Timeout) => continue,
                    Err(AcpReadError::Disconnected(err)) => {
                        cancelled_or_aborted = true;
                        if !cancel_requested {
                            if !resume_confirmed
                                && is_session_lost_message(&err)
                                && !is_rate_limit_error(&err)
                            {
                                session_lost_err = Some(err);
                            } else {
                                disconnect_err = Some(err);
                            }
                        }
                        break;
                    }
                };

                if let Some(method) = msg.get("method").and_then(Value::as_str) {
                    if let Some(req_id) = msg.get("id") {
                        resume_confirmed = true;
                        ctx.emit_frames(&[raw_line]);
                        if method == "session/request_permission" {
                            let options = msg
                                .get("params")
                                .and_then(|p| p.get("options"))
                                .and_then(Value::as_array)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            let outcome =
                                match choose_acp_permission_option(options, allow_permissions) {
                                    Some(opt_id) => json!({
                                        "outcome": "selected",
                                        "optionId": opt_id,
                                    }),
                                    None => json!({ "outcome": "cancelled" }),
                                };
                            if let Err(err) = child.send_raw(&json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": { "outcome": outcome },
                            })) {
                                cancelled_or_aborted = true;
                                disconnect_err = Some(format!(
                                    "agy acp permission response failed: {err}"
                                ));
                                break;
                            }
                        } else if let Err(err) = child.send_raw(&json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32601,
                                "message": "Unsupported client request",
                            }
                        })) {
                            cancelled_or_aborted = true;
                            disconnect_err =
                                Some(format!("agy acp client error response failed: {err}"));
                            break;
                        }
                        continue;
                    }

                    if method == "session/update" {
                        let params = msg.get("params");
                        if let Some(sid_val) = params
                            .and_then(|p| p.get("sessionId"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            && sid_val != session_id
                        {
                            continue;
                        }
                        resume_confirmed = true;
                        ctx.emit_frames(&[raw_line]);
                        if let Some(update) = params
                            .and_then(|p| p.get("update"))
                            .and_then(Value::as_object)
                        {
                            tracker.handle_update(update, ctx);
                        }
                    } else if resume_confirmed {
                        ctx.emit_frames(&[raw_line]);
                    }
                    continue;
                }

                if let Some(resp_id) = msg.get("id").and_then(Value::as_u64)
                    && in_flight_prompt_ids.remove(&resp_id)
                {
                    if let Some(err_val) = msg.get("error").filter(|e| !e.is_null()) {
                        let (code, err_msg) = parse_rpc_error_object(err_val);
                        if is_resume
                            && !resume_confirmed
                            && resp_id == primary_rpc_id
                            && !is_rate_limit_error(&err_msg)
                            && is_acp_session_lost_error(code, &err_msg)
                        {
                            cancelled_or_aborted = true;
                            session_lost_err = Some(err_msg);
                            break;
                        }
                        resume_confirmed = true;
                        ctx.emit_frames(&[raw_line]);
                        if prompt_error.is_none() {
                            prompt_error = Some((code, err_msg));
                        }
                        if in_flight_prompt_ids.is_empty() {
                            break;
                        }
                        continue;
                    }

                    resume_confirmed = true;
                    ctx.emit_frames(&[raw_line]);
                    if let Some(res_obj) = msg.get("result").and_then(Value::as_object) {
                        tracker.handle_prompt_result(res_obj, ctx);
                        if let Some(stop_reason) =
                            res_obj.get("stopReason").and_then(Value::as_str)
                            && matches!(
                                stop_reason.to_ascii_lowercase().as_str(),
                                "cancelled" | "canceled"
                            )
                        {
                            saw_cancelled_stop = true;
                        }
                    }
                    if in_flight_prompt_ids.is_empty() {
                        break;
                    }
                }
            }

            if let Some(lost_msg) = session_lost_err {
                return TurnResult::session_lost(lost_msg, ctx.make_binding(&bound_sid));
            }

            if cancel_requested || saw_cancelled_stop {
                tracker.finalize_open_events(ctx, "error");
                let reason = if cancel_reason.is_empty() {
                    "Cancelled by agy".to_owned()
                } else {
                    cancel_reason
                };
                return TurnResult::cancelled(reason, ctx.make_binding(&session_id));
            }

            if aborted.load(Ordering::Acquire) {
                tracker.finalize_open_events(ctx, "error");
                return TurnResult::failed("Execution aborted", ctx.make_binding(&session_id));
            }

            if let Some(err_msg) = disconnect_err {
                tracker.finalize_open_events(ctx, "error");
                if is_auth_required_message(&err_msg) || is_auth_expired_error(&err_msg) {
                    let summary = format_agy_auth_error(&err_msg, &child_env);
                    if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                        ctx.report_slot_balance(build_auth_expired_balance_report(
                            slot_id, &summary,
                        ));
                    }
                    return TurnResult::failed(summary, ctx.make_binding(&session_id));
                }
                Self::report_slot_error_if_needed(ctx, &err_msg);
                return TurnResult::failed(err_msg, ctx.make_binding(&session_id));
            }

            if let Some((code, err_msg)) = prompt_error {
                tracker.finalize_open_events(ctx, "error");
                cancelled_or_aborted = true;
                if is_acp_auth_error(code, &err_msg) {
                    let summary = format_agy_auth_error(&err_msg, &child_env);
                    if let Some(slot_id) = ctx.account_slot_id.as_deref() {
                        ctx.report_slot_balance(build_auth_expired_balance_report(
                            slot_id, &summary,
                        ));
                    }
                    return TurnResult::failed(summary, ctx.make_binding(&session_id));
                }
                Self::report_slot_error_if_needed(ctx, &err_msg);
                return TurnResult::failed(err_msg, ctx.make_binding(&session_id));
            }

            if !tracker.saw_tool_call
                && !tracker.saw_usage
                && let Some(quota_msg) = is_acp_quota_banner(&tracker.accumulated_text)
            {
                tracker.finalize_open_events(ctx, "error");
                cancelled_or_aborted = true;
                Self::report_slot_error_if_needed(ctx, &quota_msg);
                return TurnResult::failed(quota_msg, ctx.make_binding(&session_id));
            }

            tracker.finalize_open_events(ctx, "done");
            TurnResult::completed(
                tracker.accumulated_text,
                "",
                ctx.make_binding(&session_id),
            )
        })();

        let clean_completed = result.state == TurnState::Completed
            && !cancelled_or_aborted
            && !aborted.load(Ordering::Acquire)
            && !cold_start
            && !session_id.is_empty();
        cleanup.force_terminate = aborted.load(Ordering::Acquire);
        if clean_completed {
            let release_key = WarmSessionPool::<AgyAcpProcess>::make_key_for_slot(
                &ctx.parsed_address,
                &session_id,
                &norm_perm,
                &ctx.working_dir,
                model_hint.as_deref(),
                pool_effort_key.as_deref(),
                ctx.account_slot_id.as_deref(),
            );
            cleanup.release_state = Some((release_key, result.state, true));
        }
        drop(cleanup);

        result
    }
}
