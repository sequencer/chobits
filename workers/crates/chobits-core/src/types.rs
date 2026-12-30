//! Shared wire types, UTF-8/JSON helpers, address parsing, and error definitions.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_LEASE_SECONDS: i64 = 30;
pub const DEFAULT_WAIT_MS: u64 = 25_000;
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 200;
pub const DEFAULT_MAX_CONCURRENCY: usize = 4;
pub const DEFAULT_MAX_WARM_SESSIONS: usize = 8;
pub const DEFAULT_SESSION_IDLE_TTL_SECS: u64 = 180;
pub const HTTP_TIMEOUT_SECS: u64 = 40;

pub const MAX_CHECKPOINT_BODY_BYTES: usize = 4 * 1024 * 1024; // 4 MiB
pub const MAX_FRAME_LINE_BYTES: usize = 256 * 1024; // 256 KiB
pub const MAX_PENDING_FRAME_BYTES: usize = 16 * 1024 * 1024; // 16 MiB
pub const MAX_SUMMARY_BYTES: usize = 16 * 1024; // 16 KiB
pub const MAX_CHECKPOINT_BATCH_LINES: usize = 64;
pub const MAX_PENDING_STATUS_EVENTS: usize = 256;
pub const MAX_CHECKPOINT_STATUS_EVENTS: usize = 64;
pub const MAX_STATUS_LABEL_BYTES: usize = 96;
pub const MAX_STATUS_DETAIL_BYTES: usize = 240;

pub const DEFAULT_RETRY_TIMEOUT_SECS: f64 = 15.0;
pub const SHUTDOWN_TERMINAL_TIMEOUT_SECS: f64 = 3.0;
pub const EXIT_PREFLIGHT_FAILED: i32 = 78;

pub const VALID_PERMISSIONS: [&str; 3] = ["read-only", "workspace-write", "full-access"];

#[derive(Debug, Error, Clone)]
pub enum WorkerError {
    #[error("Worker authentication failed: {0}")]
    AuthFatal(String),
    #[error("Worker preflight failed: {0}")]
    Preflight(String),
    #[error("Provider login required: {0}")]
    ProviderLogin(String),
    #[error("Claim conflict (another live worker owns harness): {0}")]
    ClaimConflict(String),
    #[error("Lease terminated: {0}")]
    LeaseTerminated(String),
    #[error("Protocol error: {0}")]
    Protocol(String),
    #[error("Transient error: {0}")]
    Transient(String),
    #[error("Configuration error: {0}")]
    Config(String),
}

// ---------------------------------------------------------------------------
// UTF-8 & JSON helpers
// ---------------------------------------------------------------------------

/// Decode bytes with U+FFFD replacement on invalid UTF-8 sequences.
pub fn decode_utf8_lossy(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// Truncate `text` so its UTF-8 encoding is `<= max_bytes` without splitting chars.
pub fn truncate_valid_utf8(text: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Serialize a value deterministically to compact UTF-8 JSON bytes.
pub fn encode_checkpoint_json<T: Serialize>(obj: &T) -> Vec<u8> {
    serde_json::to_vec(obj).expect("checkpoint serialization must not fail")
}

/// Return the exact UTF-8 wire byte length of `encode_checkpoint_json(obj)`.
pub fn serialized_utf8_json_bytes<T: Serialize>(obj: &T) -> usize {
    encode_checkpoint_json(obj).len()
}

/// Split a newline-delimited setting value into trimmed non-empty entries.
pub fn setting_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Build nested CLI settings JSON strictly from fixed allowlisted dotted paths.
pub fn build_native_settings(
    advanced: &serde_json::Map<String, Value>,
    allowed: &[&str],
    list_keys: &[&str],
) -> serde_json::Map<String, Value> {
    let mut root = serde_json::Map::new();
    for &key in allowed {
        let Some(raw_val) = advanced.get(key) else {
            continue;
        };
        let converted = if list_keys.contains(&key) {
            if let Some(s) = raw_val.as_str() {
                Value::Array(setting_lines(s).into_iter().map(Value::String).collect())
            } else {
                raw_val.clone()
            }
        } else {
            raw_val.clone()
        };
        let parts: Vec<&str> = key.split('.').collect();
        let mut cursor = &mut root;
        for part in &parts[..parts.len() - 1] {
            let entry = cursor
                .entry((*part).to_owned())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(serde_json::Map::new());
            }
            cursor = entry.as_object_mut().expect("object inserted above");
        }
        if let Some(leaf) = parts.last() {
            cursor.insert((*leaf).to_owned(), converted);
        }
    }
    root
}

pub fn utc_now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn collapse_ws_and_truncate(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for part in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    truncate_valid_utf8(&out, max_bytes)
}

/// Build a normalized v1 working-status event for checkpoint emission.
pub fn make_status_event(
    event_id: Option<&str>,
    kind: &str,
    status: &str,
    label: &str,
    detail: &str,
    time_iso: Option<&str>,
    duration_ms: Option<u64>,
) -> WorkerStatusEvent {
    let norm_kind = match kind.trim().to_ascii_lowercase().as_str() {
        "tool" => "tool",
        "thought" => "thought",
        "response" => "response",
        "blob" => "blob",
        _ => "tool",
    };
    let norm_status = match status.trim().to_ascii_lowercase().as_str() {
        "running" => "running",
        "done" => "done",
        "error" => "error",
        _ => "running",
    };
    let norm_label = {
        let s = collapse_ws_and_truncate(label, MAX_STATUS_LABEL_BYTES);
        if s.is_empty() {
            "working".to_owned()
        } else {
            s
        }
    };
    let norm_detail = collapse_ws_and_truncate(detail, MAX_STATUS_DETAIL_BYTES);
    let norm_time = time_iso
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(utc_now_iso);
    let norm_id = event_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_valid_utf8(s, 128));

    WorkerStatusEvent {
        id: norm_id,
        kind: norm_kind.to_owned(),
        status: norm_status.to_owned(),
        label: norm_label,
        detail: norm_detail,
        time: norm_time,
        duration_ms,
    }
}

// ---------------------------------------------------------------------------
// Identity & workspace helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedAddress {
    pub name: String,
    pub site: String,
    pub id: String,
}

impl ParsedAddress {
    pub fn identity(&self) -> (&str, &str) {
        (&self.site, &self.id)
    }

    pub fn identity_owned(&self) -> (String, String) {
        (self.site.clone(), self.id.clone())
    }

    pub fn canonical(&self) -> String {
        format!("{}@{}~{}", self.name, self.site, self.id)
    }
}

/// Parse canonical `<name>@<site>~<id>` address into immutable components.
pub fn parse_address(address: &str) -> Result<ParsedAddress, WorkerError> {
    let raw = address.trim();
    let Some((name, rest)) = raw.split_once('@') else {
        return Err(WorkerError::Config(format!(
            "Invalid canonical address (missing '@'): {address:?}"
        )));
    };
    let Some((site, acct_id)) = rest.rsplit_once('~') else {
        return Err(WorkerError::Config(format!(
            "Invalid canonical address (missing '~'): {address:?}"
        )));
    };
    if name.is_empty() || site.is_empty() || acct_id.is_empty() {
        return Err(WorkerError::Config(format!(
            "Invalid canonical address: {address:?}"
        )));
    }
    Ok(ParsedAddress {
        name: name.to_owned(),
        site: site.to_owned(),
        id: acct_id.to_owned(),
    })
}

/// Return `true` iff `s` is a canonical lowercase hyphenated RFC 9562 UUIDv4.
pub fn is_valid_lowercase_uuid_v4(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if idx == 14 {
            if b != b'4' {
                return false;
            }
        } else if idx == 19 {
            if !matches!(b, b'8' | b'9' | b'a' | b'b') {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

/// Canonical globally unique thread identifier: `(home_site, thread_id)` (`worker-spec.md` §1, §3.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ThreadRef {
    pub home_site: String,
    pub thread_id: String,
}

impl ThreadRef {
    pub fn new(home_site: impl Into<String>, thread_id: impl Into<String>) -> Self {
        Self {
            home_site: home_site.into(),
            thread_id: thread_id.into(),
        }
    }

    pub fn validate(&self) -> Result<(), WorkerError> {
        let site = self.home_site.trim();
        let tid = self.thread_id.trim();
        if site.is_empty()
            || site.len() > 128
            || !site
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
        {
            return Err(WorkerError::Protocol(format!(
                "Invalid thread.home_site: {:?}",
                self.home_site
            )));
        }
        if tid.is_empty() || tid.contains('/') || tid.contains('\0') {
            return Err(WorkerError::Protocol(format!(
                "Invalid thread.thread_id: {:?}",
                self.thread_id
            )));
        }
        Ok(())
    }
}

impl std::fmt::Display for ThreadRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.home_site, self.thread_id)
    }
}

// ---------------------------------------------------------------------------
// Wire protocol structs (mirrors `crates/chobits-protocol/src/types.rs` & `worker-spec.md`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessBinding {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub harness: String,
    #[serde(default)]
    pub worker_id: String,
    #[serde(default)]
    pub permission: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentManifest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
}

fn default_empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default = "default_empty_object")]
    pub metadata: Value,
}

impl Default for Payload {
    fn default() -> Self {
        Self {
            text: String::new(),
            model: None,
            harness: None,
            metadata: default_empty_object(),
        }
    }
}

impl Payload {
    pub fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.metadata.as_object()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadContextPost {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub in_reply_to: Option<u64>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub fused_source_seqs: Vec<u64>,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub edit_seq: u64,
    #[serde(default)]
    pub edited_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadContextPostEdit {
    #[serde(default)]
    pub post_seq: u64,
    #[serde(default)]
    pub edit_seq: u64,
    #[serde(default)]
    pub editor: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAuthorization {
    #[serde(default)]
    pub requested_override: Option<String>,
    #[serde(default)]
    pub authorized_perm: String,
    #[serde(default)]
    pub gate_approved: bool,
    #[serde(default)]
    pub escalation_authorized: bool,
    #[serde(default)]
    pub requester: String,
    #[serde(default)]
    pub authorized_at: String,
    #[serde(default)]
    pub agent_policy_version: u64,
    #[serde(default)]
    pub worker_policy_version: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSnapshot {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub participants: Vec<String>,
    #[serde(default)]
    pub payload: Payload,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    pub thread_context: Vec<ThreadContextPost>,
    #[serde(default)]
    pub post_edits: Vec<ThreadContextPostEdit>,
    #[serde(default)]
    pub omitted_thread_context_count: u64,
    #[serde(default)]
    pub unseen_agreement_seqs: Vec<u64>,
    #[serde(default)]
    pub permission_auth: Option<PermissionAuthorization>,
    #[serde(default)]
    pub session_recovery_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimTurnRequest {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub harness: String,
    pub supports_steer: bool,
    pub lease_seconds: i64,
    pub wait_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedTurn {
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub attempt_id: String,
    #[serde(default)]
    pub conversation_address: String,
    #[serde(default)]
    pub workspace_id: String,
    pub thread: ThreadRef,
    #[serde(default)]
    pub wake_id: String,
    #[serde(default)]
    pub input_snapshot: InputSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_config: Option<Value>,
    #[serde(default)]
    pub harness_binding: HarnessBinding,
    #[serde(default)]
    pub agent_token: String,
    #[serde(default)]
    pub lease_expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_slot_id: Option<String>,
    /// Local thread grant names at claim time. Redemption always checks live access.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_leases: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerStatusEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub status: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub time: String,
    #[serde(default, alias = "duration_ms", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Real usage/cost telemetry reported by a harness worker on checkpoints.
/// Uses exact integer micro-USD so `CheckpointRequest` retains `Eq` and deterministic hashing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRunUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit_tokens: Option<u64>,
    /// Total cost in micro-USD (`1_000_000` == `$1.00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros_usd: Option<u64>,
}

impl WorkerRunUsage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.cached_input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.context_used_tokens.is_none()
            && self.context_limit_tokens.is_none()
            && self.cost_micros_usd.is_none()
    }

    pub fn merge_from(&mut self, next: &WorkerRunUsage) {
        if let Some(v) = next.input_tokens {
            self.input_tokens = Some(v);
        }
        if let Some(v) = next.cached_input_tokens {
            self.cached_input_tokens = Some(v);
        }
        if let Some(v) = next.output_tokens {
            self.output_tokens = Some(v);
        }
        if let Some(v) = next.reasoning_tokens {
            self.reasoning_tokens = Some(v);
        }
        if let Some(v) = next.context_used_tokens {
            self.context_used_tokens = Some(v);
        }
        if let Some(v) = next.context_limit_tokens {
            self.context_limit_tokens = Some(v);
        }
        if let Some(v) = next.cost_micros_usd {
            self.cost_micros_usd = Some(v);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CheckpointRequest {
    Running {
        checkpoint_seq: u64,
        lease_seconds: i64,
        acked_steer_seq: u64,
        session_id: String,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
    },
    Completed {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    Failed {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    Cancelled {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    SessionLost {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        lost_session_id: String,
        summary: String,
    },
}

impl CheckpointRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn terminal(
        outcome: TurnState,
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        status_events: Vec<WorkerStatusEvent>,
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    ) -> Self {
        let usage = usage.filter(|u| !u.is_empty());
        match outcome {
            TurnState::Completed => Self::Completed {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            },
            TurnState::Cancelled => Self::Cancelled {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            },
            TurnState::Failed | TurnState::SessionLost => Self::Failed {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            },
        }
    }

    pub fn state_str(&self) -> &'static str {
        match self {
            Self::Running { .. } => "running",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled { .. } => "cancelled",
            Self::SessionLost { .. } => "session_lost",
        }
    }

    pub fn checkpoint_seq(&self) -> u64 {
        match self {
            Self::Running { checkpoint_seq, .. }
            | Self::Completed { checkpoint_seq, .. }
            | Self::Failed { checkpoint_seq, .. }
            | Self::Cancelled { checkpoint_seq, .. }
            | Self::SessionLost { checkpoint_seq, .. } => *checkpoint_seq,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSteerDirective {
    #[serde(default)]
    pub steer_seq: u64,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub post_seq: u64,
    #[serde(default)]
    pub instruction: String,
    #[serde(default)]
    pub requested_by: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_snapshot: Option<InputSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointResponse {
    #[serde(default)]
    pub attempt_id: String,
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub last_checkpoint_seq: u64,
    #[serde(default)]
    pub lease_expires_at: String,
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub cancel_reason: Option<String>,
    #[serde(default)]
    pub steers: Vec<TurnSteerDirective>,
}

// ---------------------------------------------------------------------------
// Adapter types (Section 7.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    Completed,
    Failed,
    Cancelled,
    SessionLost,
}

impl TurnState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::SessionLost => "session_lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnResult {
    pub state: TurnState,
    pub final_text: String,
    pub summary: String,
    pub harness_binding: HarnessBinding,
}

impl TurnResult {
    pub fn failed(summary: impl Into<String>, harness_binding: HarnessBinding) -> Self {
        Self {
            state: TurnState::Failed,
            final_text: String::new(),
            summary: summary.into(),
            harness_binding,
        }
    }

    pub fn cancelled(summary: impl Into<String>, harness_binding: HarnessBinding) -> Self {
        Self {
            state: TurnState::Cancelled,
            final_text: String::new(),
            summary: summary.into(),
            harness_binding,
        }
    }

    pub fn session_lost(summary: impl Into<String>, harness_binding: HarnessBinding) -> Self {
        Self {
            state: TurnState::SessionLost,
            final_text: String::new(),
            summary: summary.into(),
            harness_binding,
        }
    }

    pub fn completed(
        final_text: impl Into<String>,
        summary: impl Into<String>,
        harness_binding: HarnessBinding,
    ) -> Self {
        Self {
            state: TurnState::Completed,
            final_text: final_text.into(),
            summary: summary.into(),
            harness_binding,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Steer,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlEvent {
    pub kind: ControlKind,
    pub steer_seq: u64,
    pub instruction: String,
}

// ---------------------------------------------------------------------------
// Worker Account Pool & Web CLI-Login Wire Types (account_pool_contract §2)
// ---------------------------------------------------------------------------

fn default_login_auth_method() -> String {
    "oauth".to_owned()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotHealth {
    Loading,
    #[default]
    Ready,
    Unavailable,
    Exhausted,
    AuthExpired,
    LoggedOut,
}

impl SlotHealth {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Unavailable => "unavailable",
            Self::Exhausted => "exhausted",
            Self::AuthExpired => "auth_expired",
            Self::LoggedOut => "logged_out",
        }
    }
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotBalanceReport {
    pub slot_id: String,
    pub remaining_pct: f64,
    #[serde(default)]
    pub reset_at: Option<String>,
    pub health: SlotHealth,
    #[serde(default)]
    pub quota_hint: Option<String>,
    /// `true` when `remaining_pct` comes from a live upstream quota/error observation;
    /// `false` when only local credential presence was verified (must not clobber measured quota).
    #[serde(default = "default_true_bool")]
    pub measured: bool,
}

impl SlotBalanceReport {
    pub fn unmeasured_ready(slot_id: impl Into<String>) -> Self {
        Self {
            slot_id: slot_id.into(),
            remaining_pct: 100.0,
            reset_at: None,
            health: SlotHealth::Ready,
            quota_hint: None,
            measured: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessModelSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelsReportRequest {
    pub worker_id: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub models: Vec<HarnessModelSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelsReportResponse {
    #[serde(default)]
    pub updated: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchBalanceReportRequest {
    pub harness: String,
    pub reports: Vec<SlotBalanceReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchBalanceReportResponse {
    #[serde(default)]
    pub updated: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountControlPollRequest {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub harness: String,
    pub wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerAccountCommand {
    StartLogin {
        login_id: String,
        target_slot_id: String,
        #[serde(default)]
        is_relogin: bool,
        #[serde(default = "default_login_auth_method")]
        auth_method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    SubmitLoginCode {
        login_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default)]
        confirm: bool,
    },
    CancelLogin {
        login_id: String,
    },
    LogoutSlot {
        slot_id: String,
    },
    ProbeSlot {
        slot_id: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountControlPollResponse {
    #[serde(default)]
    pub commands: Vec<WorkerAccountCommand>,
    #[serde(default)]
    pub models_needed: bool,
}

/// Sanitized structured login challenge extracted internally by the worker.
/// Raw PTY terminal lines, screen text, and cursor coordinates are NEVER sent over the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSnapshotPayload {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    #[serde(default)]
    pub awaiting_code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginSnapshotAck {
    #[serde(default)]
    pub cancel_requested: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginCompletePayload {
    pub outcome: String,
    pub target_slot_id: String,
    #[serde(default)]
    pub account_fingerprint: Option<String>,
    #[serde(default)]
    pub suggested_label: Option<String>,
    #[serde(default)]
    pub balance: Option<SlotBalanceReport>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginCompleteAck {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub committed_slot_id: Option<String>,
    #[serde(default)]
    pub discard_slot_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutSlotAckPayload {
    pub harness: String,
    pub wiped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogoutSlotAckResponse {
    #[serde(default)]
    pub ok: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_and_slug_helpers() {
        let addr = parse_address("planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap();
        assert_eq!(addr.name, "planner");
        assert_eq!(addr.site, "laptop");
        assert_eq!(addr.id, "7c9e6679-7425-40de-944b-e07fc1f90ae7");
        assert_eq!(
            addr.canonical(),
            "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7"
        );
        assert!(parse_address("invalid").is_err());
        assert!(parse_address("a@b").is_err());
        assert!(parse_address("@site~id").is_err());

        assert!(is_valid_lowercase_uuid_v4("b243f03a-79a2-482b-8f88-93a5ecbfec81"));
        assert!(!is_valid_lowercase_uuid_v4("b243f03a-79a2-182b-8f88-93a5ecbfec81")); // v1
        assert!(!is_valid_lowercase_uuid_v4("B243F03A-79A2-482B-8F88-93A5ECBFEC81")); // uppercase
        assert!(!is_valid_lowercase_uuid_v4("b243f03a-79a2-482b-7f88-93a5ecbfec81")); // bad variant
        assert!(!is_valid_lowercase_uuid_v4("../escape"));
    }

    #[test]
    fn claimed_turn_requires_thread_ref() {
        let missing = serde_json::json!({
            "turn_id": "550e8400-e29b-41d4-a716-446655440000",
            "attempt_id": "660e8400-e29b-41d4-a716-446655440001",
            "conversation_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "workspace_id": "b243f03a-79a2-482b-8f88-93a5ecbfec81",
            "wake_id": "42140c51-9d1a-4bb7-b834-71240f670259",
            "input_snapshot": {},
            "harness_binding": {},
            "agent_token": "tok",
            "lease_expires_at": "2026-12-25T07:15:30Z"
        });
        assert!(serde_json::from_value::<ClaimedTurn>(missing).is_err());

        let valid = serde_json::json!({
            "turn_id": "550e8400-e29b-41d4-a716-446655440000",
            "attempt_id": "660e8400-e29b-41d4-a716-446655440001",
            "conversation_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
            "workspace_id": "b243f03a-79a2-482b-8f88-93a5ecbfec81",
            "thread": { "home_site": "workstation", "thread_id": "th-42" },
            "wake_id": "42140c51-9d1a-4bb7-b834-71240f670259",
            "input_snapshot": {
                "revision": 9,
                "from": "alice@workstation~11111111-2222-4333-8444-555555555555",
                "participants": [
                    "alice@workstation~11111111-2222-4333-8444-555555555555",
                    "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7"
                ],
                "payload": {
                    "text": "@planner verify",
                    "model": "gemini-2.5-pro",
                    "harness": "agy",
                    "metadata": {
                        "thread_iid": 42,
                        "thread_title": "SQLite contention",
                        "post_seq": 5,
                        "in_reply_to": 4,
                        "wake_mode": "thread_wake",
                        "reasoning_effort": "high",
                        "permission": "workspace-write"
                    }
                },
                "attachments": [{
                    "name": "workspace.tar.zst",
                    "media_type": "application/zstd",
                    "size_bytes": 100,
                    "sha256": "a".repeat(64),
                    "format": "tar.zst",
                    "file_count": 3,
                    "base_commit": "82de141"
                }],
                "thread_context": [{
                    "seq": 4,
                    "author": "alice@workstation~11111111-2222-4333-8444-555555555555",
                    "in_reply_to": 1,
                    "body": "Agreement",
                    "fused_source_seqs": [2, 3],
                    "attachments": [],
                    "created_at": "2026-12-25T07:14:40Z"
                }],
                "omitted_thread_context_count": 0,
                "unseen_agreement_seqs": [4],
                "permission_auth": {
                    "requested_override": null,
                    "authorized_perm": "workspace-write",
                    "gate_approved": false,
                    "escalation_authorized": false,
                    "requester": "alice@workstation~11111111-2222-4333-8444-555555555555",
                    "authorized_at": "2026-12-25T07:14:55Z",
                    "agent_policy_version": 1,
                    "worker_policy_version": 1
                },
                "session_recovery_count": 0
            },
            "harness_binding": {
                "session_id": "",
                "harness": "agy",
                "worker_id": "",
                "permission": ""
            },
            "agent_token": "tok",
            "lease_expires_at": "2026-12-25T07:15:30Z"
        });
        let claimed: ClaimedTurn = serde_json::from_value(valid).unwrap();
        assert_eq!(claimed.thread.home_site, "workstation");
        assert_eq!(claimed.thread.thread_id, "th-42");
        assert_eq!(claimed.input_snapshot.unseen_agreement_seqs, vec![4]);
        assert_eq!(claimed.input_snapshot.thread_context[0].fused_source_seqs, vec![2, 3]);
        assert_eq!(claimed.input_snapshot.attachments[0].format.as_deref(), Some("tar.zst"));
        assert_eq!(claimed.input_snapshot.attachments[0].file_count, Some(3));
        assert_eq!(claimed.input_snapshot.attachments[0].base_commit.as_deref(), Some("82de141"));
        assert_eq!(make_status_event(None, "mail", "done", "x", "", None, None).kind, "tool");
    }

    #[test]
    fn truncate_utf8_preserves_char_boundaries() {
        let s = "hello🦀world";
        assert_eq!(truncate_valid_utf8(s, 0), "");
        assert_eq!(truncate_valid_utf8(s, 6), "hello");
        assert_eq!(truncate_valid_utf8(s, 9), "hello🦀");
        assert_eq!(truncate_valid_utf8(s, 100), s);
    }

    #[test]
    fn checkpoint_request_wire_format() {
        let ev = make_status_event(
            Some("id-1"),
            "tool",
            "done",
            "run_command",
            "ls  -la",
            Some("2026-01-01T00:00:00Z"),
            Some(42),
        );
        let req = CheckpointRequest::Running {
            checkpoint_seq: 1,
            lease_seconds: 30,
            acked_steer_seq: 0,
            session_id: "s1".into(),
            raw_frames: vec!["line".into()],
            status_events: vec![ev],
            usage: None,
        };
        let v: Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["state"], "running");
        assert_eq!(v["status_events"][0]["durationMs"], 42);
        assert_eq!(v["status_events"][0]["detail"], "ls -la");
        assert!(v.get("usage").is_none());

        let req_empty = CheckpointRequest::Running {
            checkpoint_seq: 0,
            lease_seconds: 30,
            acked_steer_seq: 0,
            session_id: "".into(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        };
        let v2: Value = serde_json::to_value(&req_empty).unwrap();
        assert!(v2.get("status_events").is_none());
        assert!(v2.get("usage").is_none());
    }
}
