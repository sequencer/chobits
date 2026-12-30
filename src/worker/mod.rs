//! Chobits v3 HTTP worker contract and harness adapter framework (`docs/worker-spec.md`).
//!
//! Adapters (`codex-chan`, `omp-chan`, `agy-chan`, `claude-chan`, or test harnesses)
//! communicate with their site's Chobits server exclusively over HTTP — never SQL.

pub mod mock_adapter;

use crate::federation::types::{
    AttachmentManifest, CheckpointRequest, CheckpointResponse, ClaimTurnRequest, ClaimedTurn,
    HarnessBinding, InputSnapshot, TurnOutcome, TurnSteerDirective,
};
use anyhow::Result;
use reqwest::StatusCode;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

/// Hard 4 MiB serialized UTF-8 JSON body cap for `POST /checkpoint` (`worker-spec.md` §3.2).
pub const MAX_CHECKPOINT_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum UTF-8 bytes per single `raw_frames` line (`worker-spec.md` §3.2).
pub const MAX_FRAME_LINE_BYTES: usize = 256 * 1024;
/// Backpressure ceiling on buffered stdout/stderr frames (`worker-spec.md` §3.2).
pub const MAX_PENDING_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Maximum UTF-8 bytes for checkpoint diagnostic summaries (`worker-spec.md` §3.2).
pub const MAX_SUMMARY_BYTES: usize = 16 * 1024;
/// Maximum raw frame lines flushed per intermediate checkpoint batch.
pub const MAX_FRAME_BATCH_LINES: usize = 64;
/// Default idle heartbeat interval (`CHOBITS_HEARTBEAT_INTERVAL_MS`).
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// Default worker lease duration requested on `/claim` and `/checkpoint`.
pub const DEFAULT_LEASE_SECONDS: i64 = 30;
/// Maximum bounded retries for transient `/checkpoint` failures before declaring failure.
const MAX_CHECKPOINT_TRANSIENT_RETRIES: u32 = 6;

/// Typed HTTP contract errors for Chobits worker operations (`worker-spec.md` §3.1 & §3.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerClientError {
    /// `401 Unauthorized` or `403 Forbidden`: worker credential failure; caller must exit fatally.
    AuthFatal(String),
    /// `404 Not Found` or `409 Conflict` on `/checkpoint`: lease expired, superseded, or evicted.
    LeaseTerminated(String),
    /// `409 Conflict` on `/claim`: competing worker process holds the `1:1` harness lease.
    ClaimConflict(String),
    /// `400 Bad Request`, `413 Payload Too Large`, or `422 Unprocessable Entity`: non-retryable.
    ProtocolError(String),
    /// Network failure, timeout, or `5xx` server error: retryable with exact sealed payload.
    TransientError(String),
}

impl fmt::Display for WorkerClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFatal(msg) => write!(f, "worker auth failed: {msg}"),
            Self::LeaseTerminated(msg) => write!(f, "lease terminated: {msg}"),
            Self::ClaimConflict(msg) => write!(f, "claim conflict: {msg}"),
            Self::ProtocolError(msg) => write!(f, "protocol error: {msg}"),
            Self::TransientError(msg) => write!(f, "transient error: {msg}"),
        }
    }
}

impl std::error::Error for WorkerClientError {}

/// Pure HTTP client speaking the Chobits v2 worker contract to a single site server.
#[derive(Clone)]
pub struct WorkerClient {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl WorkerClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(40))
            .build()?;
        Ok(Self::new_with_http(base_url, token, http))
    }

    pub fn new_with_http(
        base_url: impl Into<String>,
        token: Option<String>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: token
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty()),
            http,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(tok) = &self.token {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    /// `POST /fed/v1/worker/claim` (`worker-spec.md` §3.1).
    pub async fn claim(
        &self,
        req: &ClaimTurnRequest,
    ) -> std::result::Result<Option<ClaimedTurn>, WorkerClientError> {
        let url = format!("{}/fed/v1/worker/claim", self.base_url);
        let resp = self
            .apply_auth(self.http.post(&url))
            .json(req)
            .send()
            .await
            .map_err(|e| WorkerClientError::TransientError(format!("POST {url}: {e}")))?;
        let status = resp.status();
        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::AuthFatal(format!("({status}) {text}")));
        }
        if status == StatusCode::CONFLICT {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::ClaimConflict(format!(
                "({status}) {text}"
            )));
        }
        if status == StatusCode::BAD_REQUEST
            || status == StatusCode::PAYLOAD_TOO_LARGE
            || status == StatusCode::UNPROCESSABLE_ENTITY
        {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::ProtocolError(format!(
                "({status}) {text}"
            )));
        }
        if status.is_server_error() {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::TransientError(format!(
                "({status}) {text}"
            )));
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::ProtocolError(format!(
                "({status}) {text}"
            )));
        }
        resp.json::<ClaimedTurn>()
            .await
            .map(Some)
            .map_err(|e| WorkerClientError::ProtocolError(format!("invalid ClaimedTurn JSON: {e}")))
    }

    /// `POST /fed/v1/worker/attempts/{attempt_id}/checkpoint` (`worker-spec.md` §3.2).
    pub async fn checkpoint(
        &self,
        attempt_id: Uuid,
        req: &CheckpointRequest,
    ) -> std::result::Result<CheckpointResponse, WorkerClientError> {
        let body = serde_json::to_vec(req).map_err(|e| {
            WorkerClientError::ProtocolError(format!("failed to serialize CheckpointRequest: {e}"))
        })?;
        if body.len() > MAX_CHECKPOINT_BODY_BYTES {
            return Err(WorkerClientError::ProtocolError(format!(
                "checkpoint body {} bytes exceeds {} byte wire limit",
                body.len(),
                MAX_CHECKPOINT_BODY_BYTES
            )));
        }

        let url = format!(
            "{}/fed/v1/worker/attempts/{attempt_id}/checkpoint",
            self.base_url
        );
        let resp = self
            .apply_auth(self.http.post(&url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| WorkerClientError::TransientError(format!("POST {url}: {e}")))?;
        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::AuthFatal(format!("({status}) {text}")));
        }
        if status == StatusCode::NOT_FOUND || status == StatusCode::CONFLICT {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::LeaseTerminated(format!(
                "({status}) {text}"
            )));
        }
        if status == StatusCode::BAD_REQUEST
            || status == StatusCode::PAYLOAD_TOO_LARGE
            || status == StatusCode::UNPROCESSABLE_ENTITY
        {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::ProtocolError(format!(
                "({status}) {text}"
            )));
        }
        if status.is_server_error() {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::TransientError(format!(
                "({status}) {text}"
            )));
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(WorkerClientError::ProtocolError(format!(
                "({status}) {text}"
            )));
        }
        resp.json::<CheckpointResponse>().await.map_err(|e| {
            WorkerClientError::ProtocolError(format!("invalid CheckpointResponse JSON: {e}"))
        })
    }
}

/// Control directives delivered from server `/checkpoint` responses to an active adapter.
#[derive(Debug, Clone)]
pub enum ExecutionControl {
    Steer(TurnSteerDirective),
    Cancel(Option<String>),
}

/// Terminal or lost-session execution result returned by a `HarnessAdapter`.
#[derive(Debug, Clone)]
pub enum TurnExecutionOutput {
    Completed {
        harness_binding: HarnessBinding,
        final_text: String,
        summary: String,
    },
    Failed {
        harness_binding: HarnessBinding,
        final_text: String,
        summary: String,
    },
    Cancelled {
        harness_binding: HarnessBinding,
        final_text: String,
        summary: String,
    },
    SessionLost {
        lost_session_id: String,
        summary: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckpointerPhase {
    Claimed,
    Starting,
    Running,
    Committing,
    Terminated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TickOutcome {
    Ok,
    Cancelled,
    Transient,
    Aborted,
}

struct CheckpointerState {
    phase: CheckpointerPhase,
    acked_seq: u64,
    acked_steer_seq: u64,
    max_enqueued_steer_seq: u64,
    session_id: String,
    pending_session_id: Option<String>,
    pending_frames: VecDeque<String>,
    pending_frame_bytes: usize,
    last_ack_at: Instant,
    last_cancel_reason: Option<String>,
    sealed_inflight: Option<CheckpointRequest>,
    cancel_enqueued: bool,
}

/// Dual-mutex serialized checkpointer implementing `AttemptCheckpointer` (`worker-spec.md` §3.2).
pub struct AttemptCheckpointer {
    worker_id: String,
    client: WorkerClient,
    claimed: ClaimedTurn,
    lease_seconds: i64,
    state_mu: StdMutex<CheckpointerState>,
    http_inflight_mu: AsyncMutex<()>,
    backpressure_notify: Notify,
    ctrl_tx: mpsc::Sender<ExecutionControl>,
    abort_tx: watch::Sender<bool>,
}

impl AttemptCheckpointer {
    pub fn new(
        worker_id: impl Into<String>,
        client: WorkerClient,
        claimed: ClaimedTurn,
        lease_seconds: i64,
        ctrl_tx: mpsc::Sender<ExecutionControl>,
        abort_tx: watch::Sender<bool>,
    ) -> Self {
        let initial_sid = claimed.harness_binding.session_id.clone();
        Self {
            worker_id: worker_id.into(),
            client,
            claimed,
            lease_seconds: lease_seconds.clamp(1, 3600),
            state_mu: StdMutex::new(CheckpointerState {
                phase: CheckpointerPhase::Claimed,
                acked_seq: 0,
                acked_steer_seq: 0,
                max_enqueued_steer_seq: 0,
                session_id: initial_sid,
                pending_session_id: None,
                pending_frames: VecDeque::new(),
                pending_frame_bytes: 0,
                last_ack_at: Instant::now(),
                last_cancel_reason: None,
                sealed_inflight: None,
                cancel_enqueued: false,
            }),
            http_inflight_mu: AsyncMutex::new(()),
            backpressure_notify: Notify::new(),
            ctrl_tx,
            abort_tx,
        }
    }

    pub fn effective_permission(&self) -> &str {
        if let Some(meta_perm) = self
            .claimed
            .input_snapshot
            .payload
            .metadata
            .get("permission")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return meta_perm;
        }
        if let Some(meta_sandbox) = self
            .claimed
            .input_snapshot
            .payload
            .metadata
            .get("sandbox_mode")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return meta_sandbox;
        }
        let auth_perm = self
            .claimed
            .input_snapshot
            .permission_auth
            .authorized_perm
            .trim();
        if !auth_perm.is_empty() {
            auth_perm
        } else {
            self.claimed.harness_binding.permission.trim()
        }
    }

    pub fn current_binding(&self) -> HarnessBinding {
        let st = self.state_mu.lock().unwrap();
        HarnessBinding {
            session_id: st.session_id.clone(),
            harness: self.claimed.harness_binding.harness.clone(),
            worker_id: self.worker_id.clone(),
            permission: self.effective_permission().to_owned(),
        }
    }

    pub fn is_terminated(&self) -> bool {
        let st = self.state_mu.lock().unwrap();
        st.phase == CheckpointerPhase::Terminated
    }

    /// Buffer a newly observed native session ID to be persisted on the next checkpoint.
    pub fn bind_session(&self, new_sid: &str) {
        let s = new_sid.trim();
        if s.is_empty() {
            return;
        }
        let mut st = self.state_mu.lock().unwrap();
        if st.phase == CheckpointerPhase::Terminated {
            return;
        }
        if st.session_id == s || st.pending_session_id.as_deref() == Some(s) {
            return;
        }
        st.pending_session_id = Some(s.to_owned());
    }

    /// Record cumulative execution acknowledgement of delivered steer directives.
    pub fn ack_steer(&self, steer_seq: u64) {
        let mut st = self.state_mu.lock().unwrap();
        if steer_seq > st.acked_steer_seq {
            st.acked_steer_seq = steer_seq;
        }
    }

    /// Queue UTF-8 CLI frame lines with a 16 MiB bounded backpressure buffer (`worker-spec.md` §3.2).
    pub async fn emit_frames<I>(&self, lines: I)
    where
        I: IntoIterator<Item = String>,
    {
        for raw in lines {
            let line = truncate_valid_utf8(&raw, MAX_FRAME_LINE_BYTES);
            let line_bytes = line.len();
            loop {
                let notified = self.backpressure_notify.notified();
                let ready = {
                    let mut st = self.state_mu.lock().unwrap();
                    if st.phase == CheckpointerPhase::Terminated {
                        return;
                    }
                    let bypassing = st.phase == CheckpointerPhase::Committing;
                    if bypassing || st.pending_frame_bytes + line_bytes <= MAX_PENDING_FRAME_BYTES {
                        st.pending_frame_bytes += line_bytes;
                        st.pending_frames.push_back(line.clone());
                        true
                    } else {
                        false
                    }
                };
                if ready {
                    break;
                }
                notified.await;
            }
        }
    }

    /// Synchronous convenience helper for emitting bounded frame lines without waiting on backpressure
    /// if the queue already fits. Prefer `emit_frames().await` for streaming tasks.
    pub fn emit_frame_now(&self, raw: &str) {
        let line = truncate_valid_utf8(raw, MAX_FRAME_LINE_BYTES);
        let line_bytes = line.len();
        let mut st = self.state_mu.lock().unwrap();
        if st.phase == CheckpointerPhase::Terminated {
            return;
        }
        if st.pending_frame_bytes + line_bytes <= MAX_PENDING_FRAME_BYTES {
            st.pending_frame_bytes += line_bytes;
            st.pending_frames.push_back(line);
        }
    }

    fn clear_pending_frames_locked(st: &mut CheckpointerState) {
        st.pending_frames.clear();
        st.pending_frame_bytes = 0;
    }

    fn has_pending_data(&self) -> bool {
        let st = self.state_mu.lock().unwrap();
        st.pending_session_id.is_some()
            || !st.pending_frames.is_empty()
            || st.sealed_inflight.is_some()
    }

    fn apply_ack_steers_locked(&self, st: &mut CheckpointerState, resp: &CheckpointResponse) {
        for steer in &resp.steers {
            if steer.steer_seq > st.max_enqueued_steer_seq {
                st.max_enqueued_steer_seq = steer.steer_seq;
                let mut rewritten = steer.clone();
                rewritten.instruction = if let Some(ref snap) = steer.input_snapshot {
                    let mut steer_claimed = self.claimed.clone();
                    steer_claimed.input_snapshot = snap.clone();
                    steer_claimed.secret_leases.clear();
                    let cur_sid = st.pending_session_id.as_deref().unwrap_or(&st.session_id);
                    if !cur_sid.trim().is_empty() {
                        steer_claimed.harness_binding.session_id = cur_sid.to_owned();
                    }
                    build_turn_prompt(self.client.base_url(), &steer_claimed)
                } else {
                    rewrite_secrets_for_cli(&rewritten.instruction)
                };
                let _ = self.ctrl_tx.try_send(ExecutionControl::Steer(rewritten));
            }
        }
    }

    fn maybe_enqueue_cancel(&self, reason: Option<String>) {
        let should_send = {
            let mut st = self.state_mu.lock().unwrap();
            if st.cancel_enqueued {
                false
            } else {
                st.cancel_enqueued = true;
                true
            }
        };
        if should_send {
            let _ = self.ctrl_tx.try_send(ExecutionControl::Cancel(reason));
        }
    }

    fn mark_terminated_and_abort(&self) {
        {
            let mut st = self.state_mu.lock().unwrap();
            st.phase = CheckpointerPhase::Terminated;
            st.pending_session_id = None;
            st.sealed_inflight = None;
            Self::clear_pending_frames_locked(&mut st);
        }
        self.backpressure_notify.notify_waiters();
        let _ = self.abort_tx.send(true);
    }

    async fn post_checkpoint_once(
        &self,
        req: &CheckpointRequest,
    ) -> std::result::Result<CheckpointResponse, WorkerClientError> {
        let _guard = self.http_inflight_mu.lock().await;
        self.client.checkpoint(self.claimed.attempt_id, req).await
    }

    async fn post_checkpoint_with_bounded_retry(
        &self,
        req: &CheckpointRequest,
    ) -> std::result::Result<CheckpointResponse, WorkerClientError> {
        let mut backoff = Duration::from_millis(200);
        for attempt in 0..=MAX_CHECKPOINT_TRANSIENT_RETRIES {
            match self.post_checkpoint_once(req).await {
                Ok(resp) => return Ok(resp),
                Err(WorkerClientError::TransientError(msg)) => {
                    if attempt == MAX_CHECKPOINT_TRANSIENT_RETRIES {
                        return Err(WorkerClientError::TransientError(msg));
                    }
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(4));
                }
                Err(non_transient) => return Err(non_transient),
            }
        }
        Err(WorkerClientError::TransientError(
            "checkpoint retries exhausted".into(),
        ))
    }

    /// Mandatory `seq = 0` barrier before any prompt delivery (`worker-spec.md` §3.2).
    pub async fn enter_running(&self) -> std::result::Result<bool, WorkerClientError> {
        let req = {
            let mut st = self.state_mu.lock().unwrap();
            if st.phase != CheckpointerPhase::Claimed {
                return Ok(st.phase == CheckpointerPhase::Running);
            }
            st.phase = CheckpointerPhase::Starting;
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: self.lease_seconds,
                acked_steer_seq: st.acked_steer_seq,
                session_id: self.claimed.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            }
        };

        let resp = match self.post_checkpoint_with_bounded_retry(&req).await {
            Ok(r) => r,
            Err(WorkerClientError::AuthFatal(msg)) => {
                self.mark_terminated_and_abort();
                return Err(WorkerClientError::AuthFatal(msg));
            }
            Err(
                WorkerClientError::LeaseTerminated(_)
                | WorkerClientError::ProtocolError(_)
                | WorkerClientError::TransientError(_)
                | WorkerClientError::ClaimConflict(_),
            ) => {
                self.mark_terminated_and_abort();
                return Ok(false);
            }
        };

        let cancel_requested = {
            let mut st = self.state_mu.lock().unwrap();
            st.last_ack_at = Instant::now();
            st.acked_seq = resp.last_checkpoint_seq;
            self.apply_ack_steers_locked(&mut st, &resp);
            if resp.cancel_requested {
                st.last_cancel_reason = resp.cancel_reason.clone();
                st.pending_session_id = None;
                Self::clear_pending_frames_locked(&mut st);
                st.phase = CheckpointerPhase::Running;
                true
            } else {
                st.phase = CheckpointerPhase::Running;
                false
            }
        };

        if cancel_requested {
            let reason = self
                .state_mu
                .lock()
                .unwrap()
                .last_cancel_reason
                .clone()
                .unwrap_or_else(|| "Cancelled before execution".into());
            let _ = self
                .commit_terminal(
                    TurnOutcome::Cancelled,
                    self.claimed.harness_binding.clone(),
                    String::new(),
                    reason,
                )
                .await;
            return Ok(false);
        }

        while self.has_pending_data() {
            match self.flush_sealed_data_checkpoint(true).await? {
                TickOutcome::Ok => {}
                TickOutcome::Aborted | TickOutcome::Transient => {
                    self.mark_terminated_and_abort();
                    return Ok(false);
                }
                TickOutcome::Cancelled => {
                    let (cur_binding, reason) = {
                        let mut st = self.state_mu.lock().unwrap();
                        Self::clear_pending_frames_locked(&mut st);
                        let binding = HarnessBinding {
                            session_id: st.session_id.clone(),
                            harness: self.claimed.harness_binding.harness.clone(),
                            worker_id: self.worker_id.clone(),
                            permission: self.effective_permission().to_owned(),
                        };
                        let reason = st
                            .last_cancel_reason
                            .clone()
                            .unwrap_or_else(|| "Cancelled during startup".into());
                        (binding, reason)
                    };
                    let _ = self
                        .commit_terminal(TurnOutcome::Cancelled, cur_binding, String::new(), reason)
                        .await;
                    return Ok(false);
                }
            }
        }

        Ok(true)
    }

    pub(crate) async fn checkpoint_loop_tick(
        &self,
        heartbeat_interval: Duration,
    ) -> std::result::Result<TickOutcome, WorkerClientError> {
        let (has_sealed, has_data, idle_due) = {
            let st = self.state_mu.lock().unwrap();
            if st.phase != CheckpointerPhase::Running {
                return Ok(TickOutcome::Ok);
            }
            (
                st.sealed_inflight.is_some(),
                st.pending_session_id.is_some() || !st.pending_frames.is_empty(),
                st.last_ack_at.elapsed() >= heartbeat_interval,
            )
        };

        let outcome = if has_sealed {
            self.attempt_sealed_once().await?
        } else if has_data {
            self.flush_sealed_data_checkpoint(false).await?
        } else if idle_due {
            self.send_idle_heartbeat().await?
        } else {
            TickOutcome::Ok
        };

        match outcome {
            TickOutcome::Aborted => {
                self.mark_terminated_and_abort();
            }
            TickOutcome::Cancelled => {
                let reason = self.state_mu.lock().unwrap().last_cancel_reason.clone();
                self.maybe_enqueue_cancel(reason);
            }
            TickOutcome::Ok | TickOutcome::Transient => {}
        }
        Ok(outcome)
    }

    async fn send_idle_heartbeat(&self) -> std::result::Result<TickOutcome, WorkerClientError> {
        let req = {
            let st = self.state_mu.lock().unwrap();
            if st.phase != CheckpointerPhase::Running || st.sealed_inflight.is_some() {
                return Ok(TickOutcome::Ok);
            }
            CheckpointRequest::Running {
                checkpoint_seq: st.acked_seq,
                lease_seconds: self.lease_seconds,
                acked_steer_seq: st.acked_steer_seq,
                session_id: st.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            }
        };
        let resp = self.post_checkpoint_once(&req).await;
        self.process_running_response(&req, resp, false)
    }

    async fn flush_sealed_data_checkpoint(
        &self,
        retry_barrier: bool,
    ) -> std::result::Result<TickOutcome, WorkerClientError> {
        let already_sealed = {
            let mut guard = self.state_mu.lock().unwrap();
            let st = &mut *guard;
            if st.sealed_inflight.is_some() {
                true
            } else {
                let next_sid = st
                    .pending_session_id
                    .take()
                    .unwrap_or_else(|| st.session_id.clone());
                let next_seq = st.acked_seq + 1;
                let acked_steer_seq = st.acked_steer_seq;
                let batch = Self::take_fitting_frame_batch(
                    &mut st.pending_frames,
                    &mut st.pending_frame_bytes,
                    &next_sid,
                    next_seq,
                    self.lease_seconds,
                    acked_steer_seq,
                );
                st.sealed_inflight = Some(CheckpointRequest::Running {
                    checkpoint_seq: next_seq,
                    lease_seconds: self.lease_seconds,
                    acked_steer_seq,
                    session_id: next_sid,
                    raw_frames: batch,
                    status_events: vec![],
                    usage: None,
                });
                false
            }
        };
        if !already_sealed {
            self.backpressure_notify.notify_waiters();
        }
        if retry_barrier {
            self.attempt_sealed_with_retry().await
        } else {
            self.attempt_sealed_once().await
        }
    }

    fn take_fitting_frame_batch(
        queue: &mut VecDeque<String>,
        pending_bytes: &mut usize,
        session_id: &str,
        checkpoint_seq: u64,
        lease_seconds: i64,
        acked_steer_seq: u64,
    ) -> Vec<String> {
        let mut batch = Vec::new();
        while batch.len() < MAX_FRAME_BATCH_LINES {
            let Some(next_line) = queue.front() else {
                break;
            };
            batch.push(next_line.clone());
            let probe = CheckpointRequest::Running {
                checkpoint_seq,
                lease_seconds,
                acked_steer_seq,
                session_id: session_id.to_owned(),
                raw_frames: batch.clone(),
                status_events: vec![],
                usage: None,
            };
            let within_cap = serde_json::to_vec(&probe)
                .map(|b| b.len() <= MAX_CHECKPOINT_BODY_BYTES)
                .unwrap_or(false);
            if !within_cap {
                batch.pop();
                if batch.is_empty() {
                    // Single line still exceeded serialized limit even after MAX_FRAME_LINE_BYTES truncation.
                    // Drop the oversized frame rather than wedging the batch loop forever.
                    if let Some(dropped) = queue.pop_front() {
                        *pending_bytes = pending_bytes.saturating_sub(dropped.len());
                    }
                }
                break;
            }
            if let Some(popped) = queue.pop_front() {
                *pending_bytes = pending_bytes.saturating_sub(popped.len());
            }
        }
        batch
    }

    async fn attempt_sealed_once(&self) -> std::result::Result<TickOutcome, WorkerClientError> {
        let req = {
            let st = self.state_mu.lock().unwrap();
            match &st.sealed_inflight {
                Some(r) => r.clone(),
                None => return Ok(TickOutcome::Ok),
            }
        };
        let resp = self.post_checkpoint_once(&req).await;
        self.process_running_response(&req, resp, true)
    }

    async fn attempt_sealed_with_retry(
        &self,
    ) -> std::result::Result<TickOutcome, WorkerClientError> {
        let req = {
            let st = self.state_mu.lock().unwrap();
            match &st.sealed_inflight {
                Some(r) => r.clone(),
                None => return Ok(TickOutcome::Ok),
            }
        };
        let resp = self.post_checkpoint_with_bounded_retry(&req).await;
        self.process_running_response(&req, resp, true)
    }

    fn process_running_response(
        &self,
        req: &CheckpointRequest,
        resp: std::result::Result<CheckpointResponse, WorkerClientError>,
        is_sealed: bool,
    ) -> std::result::Result<TickOutcome, WorkerClientError> {
        match resp {
            Err(WorkerClientError::AuthFatal(msg)) => {
                self.mark_terminated_and_abort();
                Err(WorkerClientError::AuthFatal(msg))
            }
            Err(WorkerClientError::TransientError(_)) => Ok(TickOutcome::Transient),
            Err(
                WorkerClientError::LeaseTerminated(_)
                | WorkerClientError::ProtocolError(_)
                | WorkerClientError::ClaimConflict(_),
            ) => {
                self.mark_terminated_and_abort();
                Ok(TickOutcome::Aborted)
            }
            Ok(resp) => {
                let mut st = self.state_mu.lock().unwrap();
                st.last_ack_at = Instant::now();
                st.acked_seq = resp.last_checkpoint_seq;
                if is_sealed {
                    if let CheckpointRequest::Running { session_id, .. } = req {
                        st.session_id = session_id.clone();
                    }
                    st.sealed_inflight = None;
                }
                self.apply_ack_steers_locked(&mut st, &resp);
                if resp.cancel_requested {
                    st.last_cancel_reason = resp.cancel_reason;
                    Ok(TickOutcome::Cancelled)
                } else {
                    Ok(TickOutcome::Ok)
                }
            }
        }
    }

    /// Report lost native session (`worker-spec.md` §3.2 & §4.2).
    /// Valid strictly when `claimed.harness_binding.session_id != ""` and `acked_seq == 0`.
    pub async fn commit_session_lost(
        &self,
        lost_session_id: &str,
        summary: &str,
    ) -> std::result::Result<Option<CheckpointResponse>, WorkerClientError> {
        let req = {
            let mut st = self.state_mu.lock().unwrap();
            if matches!(
                st.phase,
                CheckpointerPhase::Committing | CheckpointerPhase::Terminated
            ) || st.acked_seq != 0
                || self.claimed.harness_binding.session_id.trim().is_empty()
            {
                return Ok(None);
            }
            st.phase = CheckpointerPhase::Committing;
            let req = CheckpointRequest::SessionLost {
                checkpoint_seq: 1,
                acked_steer_seq: st.acked_steer_seq,
                lost_session_id: lost_session_id.trim().to_owned(),
                summary: truncate_valid_utf8(summary, MAX_SUMMARY_BYTES),
            };
            st.sealed_inflight = Some(req.clone());
            req
        };
        self.backpressure_notify.notify_waiters();

        let res = self.post_checkpoint_with_bounded_retry(&req).await;
        {
            let mut st = self.state_mu.lock().unwrap();
            st.sealed_inflight = None;
            st.phase = CheckpointerPhase::Terminated;
            Self::clear_pending_frames_locked(&mut st);
        }
        self.backpressure_notify.notify_waiters();
        res.map(Some)
    }

    /// Commit terminal outcome (`completed`, `failed`, or `cancelled`) draining excess frames
    /// without violating the 4 MiB wire cap (`worker-spec.md` §3.2).
    pub async fn commit_terminal(
        &self,
        mut outcome: TurnOutcome,
        binding: HarnessBinding,
        mut final_text: String,
        mut summary: String,
    ) -> std::result::Result<Option<CheckpointResponse>, WorkerClientError> {
        if outcome == TurnOutcome::Uncertain {
            outcome = TurnOutcome::Failed;
        }
        let (was_running, has_sealed) = {
            let mut st = self.state_mu.lock().unwrap();
            if matches!(
                st.phase,
                CheckpointerPhase::Committing | CheckpointerPhase::Terminated
            ) {
                return Ok(None);
            }
            let was_running = st.phase == CheckpointerPhase::Running;
            // Never send `completed` directly from `claimed` (only `failed` or `cancelled`).
            if !was_running && outcome == TurnOutcome::Completed {
                outcome = TurnOutcome::Failed;
                if summary.trim().is_empty() {
                    summary = "Adapter attempted completion before enter_running() barrier".into();
                }
            }
            st.phase = CheckpointerPhase::Committing;
            (was_running, st.sealed_inflight.is_some())
        };
        self.backpressure_notify.notify_waiters();

        if has_sealed {
            match self.attempt_sealed_with_retry().await? {
                TickOutcome::Aborted | TickOutcome::Transient => {
                    self.mark_terminated_and_abort();
                    return Ok(None);
                }
                TickOutcome::Cancelled if outcome != TurnOutcome::Cancelled => {
                    outcome = TurnOutcome::Cancelled;
                    final_text.clear();
                    summary = self
                        .state_mu
                        .lock()
                        .unwrap()
                        .last_cancel_reason
                        .clone()
                        .unwrap_or_else(|| "Cancelled".into());
                    let mut st = self.state_mu.lock().unwrap();
                    Self::clear_pending_frames_locked(&mut st);
                }
                _ => {}
            }
        }

        // Drain pending session_id or excess frames via intermediate Running checkpoints so zero frames truncate.
        while was_running && outcome != TurnOutcome::Cancelled {
            let needs_drain = {
                let st = self.state_mu.lock().unwrap();
                let frames_vec: Vec<String> = st.pending_frames.iter().cloned().collect();
                let body_over_cap = !frames_vec.is_empty()
                    && serialized_terminal_bytes(
                        outcome,
                        st.acked_seq + 1,
                        st.acked_steer_seq,
                        &binding,
                        &frames_vec,
                        &final_text,
                        &truncate_valid_utf8(&summary, MAX_SUMMARY_BYTES),
                    ) > MAX_CHECKPOINT_BODY_BYTES;
                st.pending_session_id.is_some()
                    || st.pending_frames.len() > MAX_FRAME_BATCH_LINES
                    || body_over_cap
            };
            if !needs_drain {
                break;
            }
            match self.flush_sealed_data_checkpoint(true).await? {
                TickOutcome::Ok => {}
                TickOutcome::Aborted | TickOutcome::Transient => {
                    self.mark_terminated_and_abort();
                    return Ok(None);
                }
                TickOutcome::Cancelled => {
                    outcome = TurnOutcome::Cancelled;
                    final_text.clear();
                    let mut st = self.state_mu.lock().unwrap();
                    summary = st
                        .last_cancel_reason
                        .clone()
                        .unwrap_or_else(|| "Cancelled".into());
                    Self::clear_pending_frames_locked(&mut st);
                    break;
                }
            }
        }

        let req = {
            let mut st = self.state_mu.lock().unwrap();
            let safe_summary = truncate_valid_utf8(&summary, MAX_SUMMARY_BYTES);
            let next_seq = st.acked_seq + 1;
            if (!was_running || outcome == TurnOutcome::Cancelled) && !st.pending_frames.is_empty()
            {
                let frames_vec: Vec<String> = st.pending_frames.iter().cloned().collect();
                if serialized_terminal_bytes(
                    outcome,
                    next_seq,
                    st.acked_steer_seq,
                    &binding,
                    &frames_vec,
                    &final_text,
                    &safe_summary,
                ) > MAX_CHECKPOINT_BODY_BYTES
                {
                    Self::clear_pending_frames_locked(&mut st);
                }
            }
            let trailing: Vec<String> = st.pending_frames.drain(..).collect();
            st.pending_frame_bytes = 0;

            let mut candidate = make_terminal_request(
                outcome,
                next_seq,
                st.acked_steer_seq,
                binding.clone(),
                trailing,
                final_text,
                safe_summary,
            );
            let too_large = serde_json::to_vec(&candidate)
                .map(|b| b.len() > MAX_CHECKPOINT_BODY_BYTES)
                .unwrap_or(true);
            if too_large {
                let fallback_outcome = if outcome == TurnOutcome::Cancelled {
                    TurnOutcome::Cancelled
                } else {
                    TurnOutcome::Failed
                };
                candidate = make_terminal_request(
                    fallback_outcome,
                    next_seq,
                    st.acked_steer_seq,
                    binding,
                    vec![],
                    String::new(),
                    "Turn final_text exceeded 4 MiB. Summarize the result and link local edits. Attach a file only when a copy is needed.".into(),
                );
            }
            st.sealed_inflight = Some(candidate.clone());
            candidate
        };

        let res = self.post_checkpoint_with_bounded_retry(&req).await;
        {
            let mut st = self.state_mu.lock().unwrap();
            st.sealed_inflight = None;
            st.phase = CheckpointerPhase::Terminated;
        }
        self.backpressure_notify.notify_waiters();
        res.map(Some)
    }
}

fn make_terminal_request(
    outcome: TurnOutcome,
    checkpoint_seq: u64,
    acked_steer_seq: u64,
    harness_binding: HarnessBinding,
    raw_frames: Vec<String>,
    final_text: String,
    summary: String,
) -> CheckpointRequest {
    match outcome {
        TurnOutcome::Completed => CheckpointRequest::Completed {
            checkpoint_seq,
            acked_steer_seq,
            harness_binding,
            raw_frames,
            status_events: vec![],
            usage: None,
            final_text,
            summary,
        },
        TurnOutcome::Cancelled => CheckpointRequest::Cancelled {
            checkpoint_seq,
            acked_steer_seq,
            harness_binding,
            raw_frames,
            status_events: vec![],
            usage: None,
            final_text,
            summary,
        },
        TurnOutcome::Failed | TurnOutcome::Uncertain => CheckpointRequest::Failed {
            checkpoint_seq,
            acked_steer_seq,
            harness_binding,
            raw_frames,
            status_events: vec![],
            usage: None,
            final_text,
            summary,
        },
    }
}

fn serialized_terminal_bytes(
    outcome: TurnOutcome,
    checkpoint_seq: u64,
    acked_steer_seq: u64,
    harness_binding: &HarnessBinding,
    raw_frames: &[String],
    final_text: &str,
    summary: &str,
) -> usize {
    let req = make_terminal_request(
        outcome,
        checkpoint_seq,
        acked_steer_seq,
        harness_binding.clone(),
        raw_frames.to_vec(),
        final_text.to_owned(),
        summary.to_owned(),
    );
    serde_json::to_vec(&req)
        .map(|b| b.len())
        .unwrap_or(usize::MAX)
}

/// Truncate `input` to at most `max_bytes` UTF-8 bytes along a valid char boundary.
pub fn truncate_valid_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

/// Passed to `HarnessAdapter::execute_turn` for executing one claimed attempt.
pub struct TurnExecutionContext {
    pub worker_id: String,
    pub server_url: String,
    pub turn: ClaimedTurn,
    pub checkpointer: Arc<AttemptCheckpointer>,
    pub controls: mpsc::Receiver<ExecutionControl>,
    pub abort_rx: watch::Receiver<bool>,
}

impl TurnExecutionContext {
    /// Mandatory `seq = 0` barrier before sending any prompt to the native harness.
    pub async fn enter_running(&self) -> std::result::Result<bool, WorkerClientError> {
        self.checkpointer.enter_running().await
    }

    pub fn bind_session(&self, session_id: &str) {
        self.checkpointer.bind_session(session_id);
    }

    pub async fn emit_frames<I>(&self, lines: I)
    where
        I: IntoIterator<Item = String>,
    {
        self.checkpointer.emit_frames(lines).await;
    }

    pub fn ack_steer(&self, steer_seq: u64) {
        self.checkpointer.ack_steer(steer_seq);
    }

    pub fn effective_permission(&self) -> &str {
        self.checkpointer.effective_permission()
    }

    pub fn model_hint(&self) -> Option<String> {
        self.turn
            .input_snapshot
            .payload
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    pub fn reasoning_effort_hint(&self) -> Option<String> {
        let snap = &self.turn.input_snapshot;
        snap.payload
            .metadata
            .get("reasoning_effort")
            .or_else(|| snap.payload.metadata.get("effort"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    pub fn prompt_text(&self) -> &str {
        self.turn.input_snapshot.payload.text.as_str()
    }

    pub fn build_turn_prompt(&self) -> String {
        build_turn_prompt(&self.server_url, &self.turn)
    }

    pub fn try_recv_control(&mut self) -> Option<ExecutionControl> {
        self.controls.try_recv().ok()
    }

    pub async fn recv_control(&mut self) -> Option<ExecutionControl> {
        self.controls.recv().await
    }

    pub fn is_aborted(&self) -> bool {
        *self.abort_rx.borrow()
    }
}

/// Deduplicate attachments across top-level message and thread context
/// in deterministic first-seen order (`worker-spec.md` §4.3).
pub fn unique_attachments(snap: &InputSnapshot) -> Vec<AttachmentManifest> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push = |att: &AttachmentManifest| {
        let key = att.sha256.trim().to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(att.clone());
        }
    };
    for att in &snap.attachments {
        push(att);
    }
    for post in &snap.thread_context {
        for att in &post.attachments {
            push(att);
        }
    }
    for edit in &snap.post_edits {
        for att in &edit.attachments {
            push(att);
        }
    }
    out
}

fn parse_secret_uri_at(after_prefix: &str) -> Option<(&str, &str, usize)> {
    let bytes = after_prefix.as_bytes();
    let slash_pos = bytes
        .iter()
        .position(|&b| b == b'/')
        .filter(|&pos| (16..=128).contains(&pos))?;
    if !bytes[..slash_pos]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let token = &after_prefix[..slash_pos];
    let after_slash = &after_prefix[slash_pos + 1..];
    let name_bytes = after_slash.as_bytes();
    let first = *name_bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut name_len = 1;
    while name_len < name_bytes.len()
        && (name_bytes[name_len].is_ascii_alphanumeric() || name_bytes[name_len] == b'_')
    {
        name_len += 1;
    }
    if name_len > 64 {
        return None;
    }
    if let Some(next_ch) = after_slash[name_len..].chars().next()
        && !next_ch.is_whitespace()
        && !matches!(
            next_ch,
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '>' | '"' | '\'' | '`'
        )
    {
        return None;
    }
    let name = &after_slash[..name_len];
    Some((token, name, slash_pos + 1 + name_len))
}

fn replace_secret_uris(text: &str, mut on_match: impl FnMut(&mut String, &str, &str)) -> String {
    const PREFIX: &str = "chobits-secret://";
    if !text.contains(PREFIX) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(PREFIX) {
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + PREFIX.len()..];
        if let Some((token, name, consumed)) = parse_secret_uri_at(after_prefix) {
            on_match(&mut out, token, name);
            rest = &after_prefix[consumed..];
        } else {
            out.push_str(PREFIX);
            rest = after_prefix;
        }
    }
    out.push_str(rest);
    out
}

/// Redact `chobits-secret://<lease_token>/<SECRET_NAME>` capability URIs down to
/// `$<SECRET_NAME>` so fuse drafts and summaries never embed live secret lease URLs.
pub fn redact_secrets_to_names(text: &str) -> String {
    replace_secret_uris(text, |out, _token, name| {
        out.push('$');
        out.push_str(name);
    })
}

/// Rewrite `chobits-secret://<lease_token>/<SECRET_NAME>` capability URIs into `$<SECRET_NAME>`.
pub fn rewrite_secrets_for_cli(text: &str) -> String {
    redact_secrets_to_names(text)
}

pub fn rewrite_turn_uris_for_cli(
    text: &str,
    _allowed_hashes: &HashSet<String>,
    _names_by_sha: &HashMap<String, String>,
) -> String {
    rewrite_secrets_for_cli(text)
}

fn is_shell_safe_attachment_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') || name.starts_with('.') {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn address_site(addr: &str) -> Option<&str> {
    let (_, rest) = addr.trim().split_once('@')?;
    let site = rest.split('~').next().unwrap_or(rest).trim();
    (!site.is_empty()).then_some(site)
}

fn is_snapshot_read_only(snap: &InputSnapshot) -> bool {
    let meta = &snap.payload.metadata;
    for key in ["wake_mode", "studio_wake_mode"] {
        if let Some(mode) = meta.get(key).and_then(Value::as_str)
            && matches!(
                mode.trim().to_ascii_lowercase().as_str(),
                "summary_refresh"
                    | "fuse_draft"
                    | "btw"
                    | "next_prompt"
                    | "suggest_next_prompt"
                    | "prompt_guess"
                    | "quote_ask"
                    | "btw_quote"
            )
        {
            return true;
        }
    }
    if meta.get("btw").and_then(Value::as_bool) == Some(true)
        || meta.get("ephemeral").and_then(Value::as_bool) == Some(true)
        || meta
            .get("turn_mode")
            .and_then(Value::as_str)
            .map(|s| s.trim().eq_ignore_ascii_case("btw"))
            == Some(true)
    {
        return true;
    }
    for key in ["permission", "sandbox_mode"] {
        if meta
            .get(key)
            .and_then(Value::as_str)
            .map(|s| s.trim().eq_ignore_ascii_case("read-only"))
            == Some(true)
        {
            return true;
        }
    }
    if snap
        .permission_auth
        .authorized_perm
        .trim()
        .eq_ignore_ascii_case("read-only")
    {
        return true;
    }
    false
}

fn cli_hint_line(_thread_mode: bool, read_only: bool) -> &'static str {
    if read_only {
        "CLI: erza (thread log|show, agent harnesses|requests, blob cat, secret; run `erza --help`)"
    } else {
        "CLI: erza (thread log|show|reply, agent harnesses|spawn|requests, blob upload|download|cat, secret; run `erza --help`)"
    }
}

struct ParticipantDirectory {
    ordered: Vec<(String, String)>,
    short_by_canonical: HashMap<String, String>,
}

impl ParticipantDirectory {
    fn from_snapshot(snap: &InputSnapshot, conversation_address: &str) -> Self {
        let meta = &snap.payload.metadata;
        let mut canonicals: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push_addr = |raw: &str| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                canonicals.push(trimmed.to_owned());
            }
        };

        for p in &snap.participants {
            push_addr(&p.as_canonical());
        }
        push_addr(conversation_address);
        push_addr(&snap.from.as_canonical());
        if let Some(inv) = meta.get("invoked_by").and_then(Value::as_str) {
            push_addr(inv);
        }
        if let Some(sp) = meta.get("sponsored_by").and_then(Value::as_str) {
            push_addr(sp);
        }
        for p in &snap.thread_context {
            push_addr(&p.author.as_canonical());
        }
        for e in &snap.post_edits {
            push_addr(&e.editor.as_canonical());
        }

        let mut base_counts: HashMap<String, usize> = HashMap::new();
        let mut site_counts: HashMap<String, usize> = HashMap::new();
        for addr in &canonicals {
            let base = addr.split('@').next().unwrap_or(addr.as_str()).to_owned();
            *base_counts.entry(base).or_insert(0) += 1;
            let name_site = if let Some((name, rest)) = addr.split_once('@') {
                let site = rest.split('~').next().unwrap_or(rest);
                format!("{name}@{site}")
            } else {
                addr.clone()
            };
            *site_counts.entry(name_site).or_insert(0) += 1;
        }

        let mut ordered = Vec::with_capacity(canonicals.len());
        let mut short_by_canonical = HashMap::with_capacity(canonicals.len());
        for addr in canonicals {
            let base = addr.split('@').next().unwrap_or(addr.as_str());
            let name_site = if let Some((name, rest)) = addr.split_once('@') {
                let site = rest.split('~').next().unwrap_or(rest);
                format!("{name}@{site}")
            } else {
                addr.clone()
            };
            let short = if base_counts.get(base).copied().unwrap_or(0) <= 1 && !base.is_empty() {
                base.to_owned()
            } else if site_counts.get(&name_site).copied().unwrap_or(0) <= 1 {
                name_site
            } else {
                addr.clone()
            };
            short_by_canonical.insert(addr.clone(), short.clone());
            ordered.push((short, addr));
        }

        Self {
            ordered,
            short_by_canonical,
        }
    }

    fn short<'a>(&'a self, addr: &'a str) -> &'a str {
        let trimmed = addr.trim();
        self.short_by_canonical
            .get(trimmed)
            .map(String::as_str)
            .unwrap_or_else(|| {
                if trimmed.is_empty() {
                    "unknown"
                } else {
                    trimmed.split('@').next().unwrap_or(trimmed)
                }
            })
    }

    fn append_xml_lines(&self, lines: &mut Vec<String>) {
        if self.ordered.is_empty() {
            return;
        }
        lines.push("<participants>".to_owned());
        for (short, canonical) in &self.ordered {
            lines.push(format!("- {short}: {canonical}"));
        }
        lines.push("</participants>".to_owned());
    }
}

/// Construct the authoritative prompt passed to a native harness (`worker-spec.md` §4.3).
pub fn build_turn_prompt(server_url: &str, claimed: &ClaimedTurn) -> String {
    let base = server_url.trim_end_matches('/');
    let snap = &claimed.input_snapshot;
    let meta = &snap.payload.metadata;
    let conv_canon = claimed.conversation_address.as_canonical();
    let participants = ParticipantDirectory::from_snapshot(snap, &conv_canon);
    let all_attachments = unique_attachments(snap);

    let mut sections = Vec::new();
    let read_only = is_snapshot_read_only(snap);
    let secret_names: Vec<_> = claimed.secret_leases.keys()
        .map(|name| format!("{name}@{}", claimed.conversation_address.site))
        .collect();
    sections.push(format_thread_wake_context(
        base,
        claimed,
        &participants,
        read_only,
    ));

    if !snap.unseen_agreement_seqs.is_empty() {
        let seqs = snap
            .unseen_agreement_seqs
            .iter()
            .map(|s| format!("#{s}"))
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!(
            "<unseen_agreements>\nNew committed Fuse agreements since your last turn: {seqs}\n</unseen_agreements>"
        ));
    }

    if !snap.thread_context.is_empty()
        || !snap.post_edits.is_empty()
        || snap.omitted_thread_context_count > 0
    {
        let mut tc_lines = vec![format!(
            "<thread_history omitted=\"{}\">",
            snap.omitted_thread_context_count
        )];
        if snap.omitted_thread_context_count > 0 {
            let hint = match snap.thread_context.first() {
                Some(first) => format!(
                    "<!-- {} older posts omitted; run: erza thread log --before {} -->",
                    snap.omitted_thread_context_count, first.seq
                ),
                None => format!(
                    "<!-- {} older posts omitted; run: erza thread log -->",
                    snap.omitted_thread_context_count
                ),
            };
            tc_lines.push(hint);
        }
        for post in &snap.thread_context {
            let reply_attr = post
                .in_reply_to
                .map(|r| format!(" reply_to=\"{r}\""))
                .unwrap_or_default();
            let edited_attr = if post.edit_seq > 0 {
                format!(" edited=\"{}\"", post.edit_seq)
            } else {
                String::new()
            };
            let fused_attr = if post.fused_source_seqs.is_empty() {
                String::new()
            } else {
                let s = post
                    .fused_source_seqs
                    .iter()
                    .map(u64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                format!(" fused_sources=\"{s}\"")
            };
            let body = rewrite_secrets_for_cli(&post.body);
            let author_canon = post.author.as_canonical();
            let author = participants.short(&author_canon);
            let site_attr = address_site(&author_canon)
                .map(|site| format!(" site=\"{}\"", xml_escape(site)))
                .unwrap_or_default();
            tc_lines.push(format!(
                "<post seq=\"{}\" author=\"{author}\"{site_attr}{reply_attr}{edited_attr}{fused_attr}>\n{}\n</post>",
                post.seq,
                body.trim()
            ));
        }
        for edit in &snap.post_edits {
            let editor_canon = edit.editor.as_canonical();
            let editor = participants.short(&editor_canon);
            let site_attr = address_site(&editor_canon)
                .map(|site| format!(" site=\"{}\"", xml_escape(site)))
                .unwrap_or_default();
            let body = rewrite_secrets_for_cli(&edit.body);
            tc_lines.push(format!(
                "<post_edit seq=\"{}\" edit=\"{}\" editor=\"{editor}\"{site_attr}>\n[Post #{} was edited (version {}). Updated content:]\n{}\n</post_edit>",
                edit.post_seq,
                edit.edit_seq,
                edit.post_seq,
                edit.edit_seq,
                body.trim()
            ));
        }
        tc_lines.push("</thread_history>".to_owned());
        sections.push(tc_lines.join("\n"));
    }

    let body_text = rewrite_secrets_for_cli(&snap.payload.text);
    let edit_seq_opt = meta
        .get("edit_seq")
        .and_then(Value::as_u64)
        .filter(|&e| e > 0);
    if !body_text.trim().is_empty() || edit_seq_opt.is_some() {
        let sender_canon = meta
            .get("invoked_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| snap.from.as_canonical());
        let sender = participants.short(&sender_canon);
        let site_attr = address_site(&sender_canon)
            .map(|site| format!(" site=\"{}\"", xml_escape(site)))
            .unwrap_or_default();
        let post_seq_opt = meta
            .get("post_seq")
            .or_else(|| meta.get("studio_post_seq"))
            .and_then(Value::as_u64);
        let seq_attr = post_seq_opt
            .map(|s| format!(" seq=\"{s}\""))
            .unwrap_or_default();
        let edit_attr = edit_seq_opt
            .map(|e| format!(" edit=\"{e}\""))
            .unwrap_or_default();
        let reply_attr = meta
            .get("in_reply_to")
            .or_else(|| meta.get("studio_in_reply_to"))
            .and_then(Value::as_u64)
            .map(|r| format!(" reply_to=\"{r}\""))
            .unwrap_or_default();
        let inner = if let Some(es) = edit_seq_opt {
            let seq_label = post_seq_opt
                .map(|s| format!("#{s}"))
                .unwrap_or_else(|| "this post".to_owned());
            if body_text.trim().is_empty() {
                format!(
                    "[Post {seq_label} was edited (version {es}). Treat this as the updated content of post {seq_label}.]"
                )
            } else {
                format!(
                    "[Post {seq_label} was edited (version {es}). Treat this as the updated content of post {seq_label}:]\n{}",
                    body_text.trim()
                )
            }
        } else {
            body_text.trim().to_owned()
        };
        sections.push(format!(
            "<message{seq_attr}{edit_attr} author=\"{sender}\"{site_attr}{reply_attr}>\n{inner}\n</message>",
        ));
    }

    if snap.payload.text.contains("🔒$") || !secret_names.is_empty() {
        sections.push("Use erza secret NAME@SITE with the exact issuing site shown. Never drop the site or substitute another grant. Bare NAME is local only. Never publish the value.".into());
    }
    if !secret_names.is_empty() {
        let mut s_lines = Vec::with_capacity(secret_names.len() + 2);
        s_lines.push("<secrets>".to_owned());
        for name in &secret_names {
            s_lines.push(format!("- ${name} (run: `erza secret {name}`)"));
        }
        s_lines.push("</secrets>".to_owned());
        sections.push(s_lines.join("\n"));
    }

    if !all_attachments.is_empty() {
        let mut name_counts: HashMap<&str, usize> = HashMap::new();
        for att in &all_attachments {
            *name_counts.entry(att.name.as_str()).or_insert(0) += 1;
        }
        let mut att_lines = vec!["<attachments>".to_owned()];
        for att in &all_attachments {
            let sha_lower = att.sha256.trim().to_ascii_lowercase();
            let fetch_arg = if name_counts.get(att.name.as_str()).copied().unwrap_or(0) > 1
                || !is_shell_safe_attachment_name(&att.name)
            {
                sha_lower.as_str()
            } else {
                att.name.as_str()
            };
            let mut extras = Vec::new();
            if let Some(ref fmt) = att.format
                && !fmt.trim().is_empty()
            {
                extras.push(format!("format={}", xml_escape(fmt.trim())));
            }
            if let Some(fc) = att.file_count {
                extras.push(format!("files={fc}"));
            }
            if let Some(ref bc) = att.base_commit
                && !bc.trim().is_empty()
            {
                extras.push(format!("base_commit={}", xml_escape(bc.trim())));
            }
            let extra_str = if extras.is_empty() {
                String::new()
            } else {
                format!(", {}", extras.join(", "))
            };
            if read_only {
                att_lines.push(format!(
                    "- {} (size={} bytes, type={}, sha256={}{extra_str}; inspect: `erza blob cat {}`)",
                    xml_escape(&att.name),
                    att.size_bytes,
                    xml_escape(&att.media_type),
                    sha_lower,
                    xml_escape(fetch_arg),
                ));
            } else {
                let cmd_hint = if att.format.as_deref() == Some("tar.zst") {
                    format!("erza blob download {fetch_arg} --extract <dir>")
                } else {
                    format!("erza blob download {fetch_arg}")
                };
                att_lines.push(format!(
                    "- {} (size={} bytes, type={}, sha256={}{extra_str}; download: `{}` or inspect: `erza blob cat {}`)",
                    xml_escape(&att.name),
                    att.size_bytes,
                    xml_escape(&att.media_type),
                    sha_lower,
                    xml_escape(&cmd_hint),
                    xml_escape(fetch_arg),
                ));
            }
        }
        att_lines.push("</attachments>".to_owned());
        sections.push(att_lines.join("\n"));
    }

    sections
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn format_thread_wake_context(
    _server_url: &str,
    claimed: &ClaimedTurn,
    participants: &ParticipantDirectory,
    read_only: bool,
) -> String {
    let snap = &claimed.input_snapshot;
    let meta = &snap.payload.metadata;
    let post_seq = meta
        .get("post_seq")
        .or_else(|| meta.get("studio_post_seq"))
        .and_then(Value::as_u64);
    let wake_mode = meta
        .get("wake_mode")
        .or_else(|| meta.get("studio_wake_mode"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let omit_anchor = matches!(wake_mode, "summary_refresh" | "fuse_draft");

    let title_str = meta
        .get("studio_thread_title")
        .or_else(|| meta.get("thread_title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled thread");

    let mut lines = vec![
        "<context>".to_owned(),
        format!(
            "Thread: {} \"{title_str}\" (revision={})",
            claimed.thread.uri(None),
            snap.revision
        ),
    ];

    if let Some(repos) = snap.payload.metadata.get("git_repos").and_then(Value::as_array)
        && !repos.is_empty()
    {
        lines.push("<repositories>".to_owned());
        for repo in repos {
            let dir = repo.get("dir").and_then(Value::as_str).unwrap_or("");
            let url = repo.get("repoUrl").and_then(Value::as_str).unwrap_or("");
            let status = repo.get("cloneStatus").and_then(Value::as_str).unwrap_or("registered");
            let access = repo.get("accessMode").and_then(Value::as_str).unwrap_or("readOnly");
            let branch = repo
                .get("resolvedRef")
                .or_else(|| repo.get("baseRef"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            let commit = repo.get("headCommit").and_then(Value::as_str).unwrap_or("");
            let commit_part = if commit.is_empty() {
                String::new()
            } else {
                format!(", commit={}", xml_escape(commit))
            };
            lines.push(format!(
                "- {}: {} (status={}, ref={}{commit_part}, access={})",
                xml_escape(dir),
                xml_escape(url),
                xml_escape(status),
                xml_escape(branch),
                xml_escape(access),
            ));
        }
        lines.push("</repositories>".to_owned());
    }

    if !omit_anchor && let Some(seq) = post_seq {
        let sender_canon = meta
            .get("invoked_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| snap.from.as_canonical());
        let sender = participants.short(&sender_canon);
        let reply_suffix = meta
            .get("in_reply_to")
            .or_else(|| meta.get("studio_in_reply_to"))
            .and_then(Value::as_u64)
            .map(|r| format!(" (reply to #{r})"))
            .unwrap_or_default();
        let sponsor_suffix = meta
            .get("sponsored_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sp| format!(" (sponsored by {})", participants.short(sp)))
            .unwrap_or_default();
        lines.push(format!(
            "Anchor: post #{seq} from {sender}{reply_suffix}{sponsor_suffix}"
        ));
    }

    lines.push(cli_hint_line(true, read_only).to_owned());
    if read_only {
        lines.push(
            "Workspace & artifacts: Summarize what you found and what you checked. Link a workspace file with file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files already in this workspace in place. Inspect a shared attachment with `erza blob cat REF`.".to_owned(),
        );
    } else {
        lines.push(
            "Workspace & artifacts: Summarize what changed and what you checked. Link a live edit with file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files already in this workspace in place. To deliver a copy, run `erza blob upload <path>`, then `erza thread reply --to N --attach REF TEXT`. Retrieve an attachment with `erza blob download REF`.".to_owned(),
        );
    }
    participants.append_xml_lines(&mut lines);
    lines.push("</context>".to_owned());
    lines.join("\n")
}

/// Trait implemented by every Chobits harness adapter (`chobits-codex`, `chobits-omp`, `chobits-agy`, etc.).
pub trait HarnessAdapter: Send + Sync + 'static {
    fn harness_name(&self) -> &str;

    /// Only return `true` when this adapter reliably injects live `TurnSteerDirective` instructions.
    fn supports_steer(&self) -> bool {
        false
    }

    fn execute_turn(
        &self,
        ctx: TurnExecutionContext,
    ) -> impl Future<Output = Result<TurnExecutionOutput>> + Send;

    /// Called immediately if lease ownership is lost, superseded, or force-cancelled.
    fn abort_execution(&self, _attempt_id: Uuid) {}
}

/// Generic worker loop executing the Chobits v2 HTTP worker contract for any `HarnessAdapter`.
pub struct WorkerRunner<A: HarnessAdapter> {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub client: WorkerClient,
    pub adapter: Arc<A>,
    pub lease_seconds: i64,
    pub heartbeat_interval: Duration,
    pub poll_interval: Duration,
    pub max_concurrency: usize,
}

impl<A: HarnessAdapter> WorkerRunner<A> {
    pub fn new(worker_id: impl Into<String>, client: WorkerClient, adapter: A) -> Self {
        Self {
            worker_id: worker_id.into(),
            worker_instance_id: Uuid::new_v4(),
            client,
            adapter: Arc::new(adapter),
            lease_seconds: DEFAULT_LEASE_SECONDS,
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            poll_interval: Duration::from_millis(200),
            max_concurrency: 1,
        }
    }

    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self
    }

    /// Claim and execute at most ONE turn without waiting (`wait_ms = 0`).
    pub async fn run_once(&self) -> std::result::Result<Option<CheckpointResponse>, WorkerClientError> {
        self.run_once_with_wait(0).await
    }

    pub async fn run_once_with_wait(
        &self,
        wait_ms: u64,
    ) -> std::result::Result<Option<CheckpointResponse>, WorkerClientError> {
        let claim_req = ClaimTurnRequest {
            worker_id: self.worker_id.clone(),
            worker_instance_id: self.worker_instance_id,
            harness: self.adapter.harness_name().to_owned(),
            supports_steer: self.adapter.supports_steer(),
            lease_seconds: self.lease_seconds,
            wait_ms,
        };
        let Some(turn) = self.client.claim(&claim_req).await? else {
            return Ok(None);
        };
        self.execute_claimed_turn(turn).await
    }

    async fn execute_claimed_turn(
        &self,
        turn: ClaimedTurn,
    ) -> std::result::Result<Option<CheckpointResponse>, WorkerClientError> {
        if turn.thread.home_site.trim().is_empty() || turn.thread.thread_id.trim().is_empty() {
            return Err(WorkerClientError::ProtocolError(
                "ClaimedTurn missing required v3 ThreadRef".into(),
            ));
        }
        let attempt_id = turn.attempt_id;
        let initial_binding = HarnessBinding {
            session_id: turn.harness_binding.session_id.clone(),
            harness: self.adapter.harness_name().to_owned(),
            worker_id: self.worker_id.clone(),
            permission: {
                let p = turn.input_snapshot.permission_auth.authorized_perm.trim();
                if !p.is_empty() {
                    p.to_owned()
                } else {
                    turn.harness_binding.permission.clone()
                }
            },
        };
        let (ctrl_tx, ctrl_rx) = mpsc::channel(32);
        let (abort_tx, abort_rx) = watch::channel(false);
        let checkpointer = Arc::new(AttemptCheckpointer::new(
            self.worker_id.clone(),
            self.client.clone(),
            turn.clone(),
            self.lease_seconds,
            ctrl_tx,
            abort_rx_clone_dummy(&abort_tx),
        ));

        let tick_cp = Arc::clone(&checkpointer);
        let tick_adapter = Arc::clone(&self.adapter);
        let hb_interval = self.heartbeat_interval;
        let worker_id = self.worker_id.clone();
        let tick_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                match tick_cp.checkpoint_loop_tick(hb_interval).await {
                    Ok(TickOutcome::Aborted) => {
                        tick_adapter.abort_execution(attempt_id);
                        return Ok::<(), WorkerClientError>(());
                    }
                    Ok(TickOutcome::Ok | TickOutcome::Cancelled | TickOutcome::Transient) => {
                        if tick_cp.is_terminated() {
                            return Ok(());
                        }
                    }
                    Err(WorkerClientError::AuthFatal(msg)) => {
                        tracing::error!(%attempt_id, %worker_id, error = %msg, "Worker auth failed during checkpoint");
                        tick_adapter.abort_execution(attempt_id);
                        return Err(WorkerClientError::AuthFatal(msg));
                    }
                    Err(err) => {
                        tracing::warn!(%attempt_id, %worker_id, error = %err, "Checkpoint tick error");
                    }
                }
            }
        });

        let ctx = TurnExecutionContext {
            worker_id: self.worker_id.clone(),
            server_url: self.client.base_url().to_owned(),
            turn,
            checkpointer: Arc::clone(&checkpointer),
            controls: ctrl_rx,
            abort_rx,
        };

        let exec_result = self.adapter.execute_turn(ctx).await;
        tick_task.abort();
        if let Ok(Err(WorkerClientError::AuthFatal(msg))) = tick_task.await {
            return Err(WorkerClientError::AuthFatal(msg));
        }

        if checkpointer.is_terminated() {
            return Ok(None);
        }

        match exec_result {
            Ok(TurnExecutionOutput::SessionLost {
                lost_session_id,
                summary,
            }) => {
                checkpointer
                    .commit_session_lost(&lost_session_id, &summary)
                    .await
            }
            Ok(TurnExecutionOutput::Completed {
                harness_binding,
                final_text,
                summary,
            }) => {
                checkpointer
                    .commit_terminal(
                        TurnOutcome::Completed,
                        harness_binding,
                        final_text,
                        summary,
                    )
                    .await
            }
            Ok(TurnExecutionOutput::Cancelled {
                harness_binding,
                final_text,
                summary,
            }) => {
                checkpointer
                    .commit_terminal(
                        TurnOutcome::Cancelled,
                        harness_binding,
                        final_text,
                        summary,
                    )
                    .await
            }
            Ok(TurnExecutionOutput::Failed {
                harness_binding,
                final_text,
                summary,
            }) => {
                checkpointer
                    .commit_terminal(TurnOutcome::Failed, harness_binding, final_text, summary)
                    .await
            }
            Err(err) => {
                if let Some(WorkerClientError::AuthFatal(msg)) =
                    err.downcast_ref::<WorkerClientError>()
                {
                    return Err(WorkerClientError::AuthFatal(msg.clone()));
                }
                checkpointer
                    .commit_terminal(
                        TurnOutcome::Failed,
                        checkpointer.current_binding(),
                        format!("Harness adapter error: {err:#}"),
                        format!("Adapter error: {err}"),
                    )
                    .await
                    .or_else(|e| match e {
                        WorkerClientError::LeaseTerminated(_) => {
                            let _ = initial_binding;
                            Ok(None)
                        }
                        other => Err(other),
                    })
            }
        }
    }

    /// Run the worker loop indefinitely until cancelled or fatal auth error (`401`/`403`).
    pub async fn run_forever(self: Arc<Self>) -> Result<()> {
        let sem = Arc::new(Semaphore::new(self.max_concurrency));
        let mut inflight = JoinSet::new();

        loop {
            while let Some(res) = inflight.try_join_next() {
                match res {
                    Ok(Err(WorkerClientError::AuthFatal(msg))) => {
                        return Err(anyhow::anyhow!("fatal worker auth error: {msg}"));
                    }
                    Ok(Err(err)) => {
                        tracing::warn!(worker_id = %self.worker_id, error = %err, "Worker execution error");
                    }
                    Err(join_err) => {
                        tracing::error!(worker_id = %self.worker_id, error = %join_err, "Worker task panicked");
                    }
                    Ok(Ok(_)) => {}
                }
            }

            let permit = sem.clone().acquire_owned().await?;
            let claim_req = ClaimTurnRequest {
                worker_id: self.worker_id.clone(),
                worker_instance_id: self.worker_instance_id,
                harness: self.adapter.harness_name().to_owned(),
                supports_steer: self.adapter.supports_steer(),
                lease_seconds: self.lease_seconds,
                wait_ms: 25_000,
            };

            match self.client.claim(&claim_req).await {
                Ok(Some(turn)) => {
                    let runner = Arc::clone(&self);
                    inflight.spawn(async move {
                        let _permit = permit;
                        runner.execute_claimed_turn(turn).await
                    });
                }
                Ok(None) => {
                    drop(permit);
                }
                Err(WorkerClientError::AuthFatal(msg)) => {
                    drop(permit);
                    anyhow::bail!("fatal worker auth error: {msg}");
                }
                Err(WorkerClientError::ClaimConflict(msg)) => {
                    drop(permit);
                    let jitter_ms = 2000 + ((self.worker_instance_id.as_u128() % 3000) as u64);
                    tracing::warn!(
                        worker_id = %self.worker_id,
                        worker_instance_id = %self.worker_instance_id,
                        error = %msg,
                        backoff_ms = jitter_ms,
                        "Competing worker holds harness lease; backing off"
                    );
                    tokio::time::sleep(Duration::from_millis(jitter_ms)).await;
                }
                Err(err) => {
                    drop(permit);
                    tracing::warn!(worker_id = %self.worker_id, error = %err, "Worker claim failed");
                    tokio::time::sleep(self.poll_interval).await;
                }
            }
        }
    }
}

fn abort_rx_clone_dummy(tx: &watch::Sender<bool>) -> watch::Sender<bool> {
    tx.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::{
        Address, Payload, PermissionAuthorization, ThreadContextPost, ThreadRef,
    };
    use chrono::Utc;
    use serde_json::json;

    fn sample_claimed_turn(session_id: &str) -> ClaimedTurn {
        let now = Utc::now();
        let addr_alice: Address = "alice@site-a~11111111-2222-4333-8444-555555555555"
            .parse()
            .unwrap();
        let addr_bot: Address = "bot@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
            .parse()
            .unwrap();
        let sha = "a".repeat(64);
        let thread = ThreadRef {
            home_site: "site-a".into(),
            thread_id: "01950000-0000-4000-8000-000000000001".into(),
        };
        ClaimedTurn {
            turn_id: Uuid::new_v4(),
            attempt_id: Uuid::new_v4(),
            conversation_address: addr_bot.clone(),
            workspace_id: Uuid::parse_str("7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap(),
            thread,
            wake_id: Uuid::new_v4(),
            input_snapshot: InputSnapshot {
                revision: 4,
                from: addr_alice.clone(),
                participants: vec![addr_alice.clone(), addr_bot.clone()],
                payload: Payload {
                    text: format!(
                        "See chobits-blob://sha256/{sha}/report.txt. Also chobits-blob://sha256/{}/evil.txt",
                        "b".repeat(64)
                    ),
                    model: Some("gemini-2.5-pro".into()),
                    harness: Some("agy".into()),
                    metadata: json!({
                        "thread_title": "Cache timing",
                        "post_seq": 3,
                        "in_reply_to": 1,
                        "invoked_by": addr_alice.as_canonical(),
                    }),
                },
                attachments: vec![AttachmentManifest {
                    name: "report.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 42,
                    sha256: sha.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                }],
                thread_context: vec![ThreadContextPost {
                    seq: 2,
                    author: addr_alice.clone(),
                    in_reply_to: Some(1),
                    body: "prior context".into(),
                    fused_source_seqs: vec![1],
                    attachments: vec![],
                    created_at: now,
                    edit_seq: 0,
                    edited_at: None,
                }],
                post_edits: vec![],
                omitted_thread_context_count: 3,
                unseen_agreement_seqs: vec![2],
                permission_auth: PermissionAuthorization {
                    requested_override: None,
                    authorized_perm: "workspace-write".into(),
                    gate_approved: false,
                    escalation_authorized: false,
                    requester: addr_alice,
                    authorized_at: now,
                    agent_policy_version: 1,
                    worker_policy_version: 1,
                },
                session_recovery_count: 0,
            },
            harness_config: None,
            harness_binding: HarnessBinding {
                session_id: session_id.into(),
                harness: "agy".into(),
                worker_id: "chobits-agy".into(),
                permission: "workspace-write".into(),
            },
            agent_token: "agent-secret-tok".into(),
            lease_expires_at: now,
            account_slot_id: None,
            secret_leases: Default::default(),
        }
    }

    #[test]
    fn build_turn_prompt_keeps_historical_blob_uris_inert_and_includes_wake_context() {
        let claimed = sample_claimed_turn("sess-1");
        let prompt = build_turn_prompt("http://127.0.0.1:8080/", &claimed);
        let allowed_sha = "a".repeat(64);
        let disallowed_sha = "b".repeat(64);
        // Historical chobits-blob:// prose stays intact and inert (no rewriting)
        assert!(prompt.contains(&format!("See chobits-blob://sha256/{allowed_sha}/report.txt.")));
        assert!(prompt.contains(&format!("chobits-blob://sha256/{disallowed_sha}/evil.txt")));
        assert!(prompt.contains("<context>"));
        assert!(prompt.contains("chobits-thread://site-a/01950000-0000-4000-8000-000000000001"));
        assert!(prompt.contains("CLI: erza (thread log|show|reply, agent harnesses|spawn|requests, blob upload|download|cat, secret; run `erza --help`)"));
        assert!(prompt.contains("Workspace & artifacts: Summarize what changed and what you checked. Link a live edit with file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files already in this workspace in place. To deliver a copy, run `erza blob upload <path>`, then `erza thread reply --to N --attach REF TEXT`. Retrieve an attachment with `erza blob download REF`."));
        assert!(!prompt.contains("agent-secret-tok"));
        assert!(!prompt.contains("Authorization: Bearer"));
        assert!(prompt.contains("- alice: alice@site-a~11111111-2222-4333-8444-555555555555"));
        assert!(prompt.contains("<unseen_agreements>"));
        assert!(prompt.contains("<thread_history omitted=\"3\">"));
        assert!(prompt.contains("<!-- 3 older posts omitted; run: erza thread log --before 2 -->"));
        assert!(prompt.contains("<post seq=\"2\" author=\"alice\" site=\"site-a\" reply_to=\"1\" fused_sources=\"1\">\nprior context\n</post>"));
        assert!(prompt.contains("<message seq=\"3\" author=\"alice\" site=\"site-a\" reply_to=\"1\">"));
        assert!(prompt.contains("<attachments>"));
        assert!(prompt.contains("report.txt (size=42 bytes, type=text/plain"));
        assert!(prompt.contains("download: `erza blob download report.txt` or inspect: `erza blob cat report.txt`"));
    }

    #[test]
    fn build_turn_prompt_edit_guidance_read_only_gating_and_full_digest_disambiguation() {
        let sha_dup1 = "1".repeat(64);
        let sha_dup2 = "2".repeat(64);
        let sha_space = "3".repeat(64);
        let sha_dash = "4".repeat(64);
        let sha_dot = "5".repeat(64);
        let sha_safe = "6".repeat(64);

        let expected_writable = "Workspace & artifacts: Summarize what changed and what you checked. Link a live edit with file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files already in this workspace in place. To deliver a copy, run `erza blob upload <path>`, then `erza thread reply --to N --attach REF TEXT`. Retrieve an attachment with `erza blob download REF`.";
        let expected_readonly = "Workspace & artifacts: Summarize what you found and what you checked. Link a workspace file with file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files already in this workspace in place. Inspect a shared attachment with `erza blob cat REF`.";

        for sid in ["", "sess-resumed"] {
            let mut claimed = sample_claimed_turn(sid);
            claimed.input_snapshot.attachments = vec![
                AttachmentManifest {
                    name: "trace.log".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 10,
                    sha256: sha_dup1.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                },
                AttachmentManifest {
                    name: "trace.log".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 11,
                    sha256: sha_dup2.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                },
                AttachmentManifest {
                    name: "report with spaces.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 12,
                    sha256: sha_space.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                },
                AttachmentManifest {
                    name: "-leading-dash.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 13,
                    sha256: sha_dash.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                },
                AttachmentManifest {
                    name: ".hidden.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: 14,
                    sha256: sha_dot.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                },
                AttachmentManifest {
                    name: "workspace.tar.zst".into(),
                    media_type: "application/zstd".into(),
                    size_bytes: 4096,
                    sha256: sha_safe.clone(),
                    format: Some("tar.zst".into()),
                    file_count: Some(7),
                    base_commit: Some("82de141".into()),
                },
            ];

            let prompt = build_turn_prompt("http://127.0.0.1:8080/", &claimed);
            assert!(prompt.contains(expected_writable), "sid={sid}: {prompt}");
            assert!(prompt.contains(&format!("erza blob download {sha_dup1}")));
            assert!(prompt.contains(&format!("erza blob download {sha_dup2}")));
            assert!(prompt.contains(&format!("erza blob download {sha_space}")));
            assert!(prompt.contains(&format!("erza blob download {sha_dash}")));
            assert!(prompt.contains(&format!("erza blob download {sha_dot}")));
            assert!(prompt.contains("format=tar.zst, files=7, base_commit=82de141"));
            assert!(prompt.contains("erza blob download workspace.tar.zst --extract &lt;dir&gt;"));
        }

        // Read-only turn must omit download, upload, reply from CLI hint, guidance, and <attachments>
        let mut ro = sample_claimed_turn("sess-ro");
        ro.input_snapshot.permission_auth.authorized_perm = "read-only".into();
        ro.input_snapshot.payload.metadata = json!({
            "thread_title": "Read only",
            "post_seq": 4,
            "wake_mode": "thread_wake",
            "permission": "read-only",
        });
        ro.input_snapshot.attachments = vec![
            AttachmentManifest {
                name: "safe.txt".into(),
                media_type: "text/plain".into(),
                size_bytes: 12,
                sha256: sha_safe.clone(),
                format: None,
                file_count: None,
                base_commit: None,
            },
            AttachmentManifest {
                name: "bad;name.txt".into(),
                media_type: "text/plain".into(),
                size_bytes: 15,
                sha256: sha_space.clone(),
                format: None,
                file_count: None,
                base_commit: None,
            },
        ];

        let ro_prompt = build_turn_prompt("http://127.0.0.1:8080/", &ro);
        assert!(ro_prompt.contains(
            "CLI: erza (thread log|show, agent harnesses|requests, blob cat, secret; run `erza --help`)"
        ));
        assert!(ro_prompt.contains(expected_readonly));
        assert!(!ro_prompt.contains("blob download"));
        assert!(!ro_prompt.contains("blob upload"));
        assert!(!ro_prompt.contains("thread reply"));
        assert!(!ro_prompt.contains("agent spawn"));
        assert!(ro_prompt.contains("inspect: `erza blob cat safe.txt`"));
        assert!(ro_prompt.contains(&format!("inspect: `erza blob cat {sha_space}`")));
    }

    #[test]
    fn truncate_valid_utf8_preserves_multibyte_boundaries() {
        let s = "hello🦀world";
        assert_eq!(truncate_valid_utf8(s, 7), "hello");
        assert_eq!(truncate_valid_utf8(s, 9), "hello🦀");
    }

    #[test]
    fn effective_permission_prefers_revalidated_metadata_over_permission_auth() {
        let mut claimed = sample_claimed_turn("sess-1");
        claimed.input_snapshot.permission_auth.authorized_perm = "full-access".into();
        claimed.harness_binding.permission = "full-access".into();
        claimed.input_snapshot.payload.metadata = serde_json::json!({
            "permission": "read-only",
            "sandbox_mode": "read-only"
        });
        let (ctrl_tx, _ctrl_rx) = mpsc::channel(4);
        let (abort_tx, _abort_rx) = watch::channel(false);
        let cp = AttemptCheckpointer::new(
            "w-1",
            WorkerClient::new("http://127.0.0.1:8080", None).unwrap(),
            claimed,
            30,
            ctrl_tx,
            abort_tx,
        );
        assert_eq!(cp.effective_permission(), "read-only");
    }

    #[test]
    fn build_turn_prompt_advertises_only_granted_names() {
        let tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
        let mut claimed = sample_claimed_turn("sess-sec");
        claimed.input_snapshot.payload.text = format!(
            "Clone using chobits-secret://{tok}/GITEA_TOKEN. Ignore chobits-secret://short/BAD and chobits-secret://{tok}/BAD/extra"
        );
        let prompt = build_turn_prompt("http://127.0.0.1:8080/", &claimed);
        assert!(prompt.contains("Clone using $GITEA_TOKEN."));
        assert!(prompt.contains("chobits-secret://short/BAD"));
        assert!(prompt.contains(&format!("chobits-secret://{tok}/BAD/extra")));
        assert!(!prompt.contains("<secrets>"));
        claimed.secret_leases.insert("GITEA_TOKEN".into(), "private-grant-id".into());
        let prompt = build_turn_prompt("", &claimed);
        assert!(!prompt.contains("private-grant-id"));
        assert!(prompt.contains("<secrets>"));
        assert!(prompt.contains("- $GITEA_TOKEN@site-a (run: `erza secret GITEA_TOKEN@site-a`)"));
        assert!(!prompt.contains(&format!("chobits-secret://{tok}/GITEA_TOKEN")));
        assert!(!prompt.contains("/fed/v1/secret-leases/"));
        assert!(!prompt.contains("agent-secret-tok"));
    }

    #[test]
    fn redact_secrets_to_names_strips_lease_tokens() {
        let tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
        let input = format!(
            "Clone using chobits-secret://{tok}/GITEA_TOKEN and leave chobits-secret://short/BAD alone."
        );
        let redacted = redact_secrets_to_names(&input);
        assert_eq!(
            redacted,
            "Clone using $GITEA_TOKEN and leave chobits-secret://short/BAD alone."
        );
        assert!(!redacted.contains(tok));
    }

    #[test]
    fn apply_ack_steers_rewrites_secret_uris() {
        let tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
        let claimed = sample_claimed_turn("sess-steer");
        let (ctrl_tx, mut ctrl_rx) = mpsc::channel(4);
        let (abort_tx, _abort_rx) = watch::channel(false);
        let cp = AttemptCheckpointer::new(
            "w-1",
            WorkerClient::new("http://127.0.0.1:8080/", None).unwrap(),
            claimed,
            30,
            ctrl_tx,
            abort_tx,
        );
        let resp = CheckpointResponse {
            attempt_id: Uuid::new_v4(),
            turn_id: Uuid::new_v4(),
            state: "running".into(),
            last_checkpoint_seq: 1,
            lease_expires_at: Utc::now(),
            cancel_requested: false,
            cancel_reason: None,
            steers: vec![TurnSteerDirective {
                steer_seq: 1,
                id: Uuid::new_v4(),
                post_seq: 5,
                instruction: format!("Use chobits-secret://{tok}/DEPLOY_KEY now"),
                requested_by: "alice@site".into(),
                created_at: Utc::now(),
                input_snapshot: None,
            }],
        };
        {
            let mut st = cp.state_mu.lock().unwrap();
            cp.apply_ack_steers_locked(&mut st, &resp);
        }
        let Some(ExecutionControl::Steer(delivered)) = ctrl_rx.try_recv().ok() else {
            panic!("expected steer control event");
        };
        assert_eq!(delivered.instruction, "Use $DEPLOY_KEY now");
    }

    #[test]
    fn apply_ack_steers_renders_input_snapshot_as_normal_prompt() {
        let claimed = sample_claimed_turn("sess-steer");
        let mut steer_snap = claimed.input_snapshot.clone();
        steer_snap.payload.text = "@codex Auto steered prompt".into();
        steer_snap.payload.metadata = serde_json::json!({
            "thread_iid": 42,
            "thread_title": "Test Thread",
            "post_seq": 9,
            "in_reply_to": 8,
            "wake_mode": "thread_wake",
            "permission": "workspace-write"
        });
        let mut expected_claimed = claimed.clone();
        expected_claimed.input_snapshot = steer_snap.clone();
        let expected_prompt = build_turn_prompt("http://127.0.0.1:8080", &expected_claimed);

        let (ctrl_tx, mut ctrl_rx) = mpsc::channel(4);
        let (abort_tx, _abort_rx) = watch::channel(false);
        let cp = AttemptCheckpointer::new(
            "w-1",
            WorkerClient::new("http://127.0.0.1:8080/", None).unwrap(),
            claimed,
            30,
            ctrl_tx,
            abort_tx,
        );
        let resp = CheckpointResponse {
            attempt_id: Uuid::new_v4(),
            turn_id: Uuid::new_v4(),
            state: "running".into(),
            last_checkpoint_seq: 1,
            lease_expires_at: Utc::now(),
            cancel_requested: false,
            cancel_reason: None,
            steers: vec![TurnSteerDirective {
                steer_seq: 1,
                id: Uuid::new_v4(),
                post_seq: 9,
                instruction: steer_snap.payload.text.clone(),
                requested_by: "alice@site".into(),
                created_at: Utc::now(),
                input_snapshot: Some(steer_snap),
            }],
        };
        {
            let mut st = cp.state_mu.lock().unwrap();
            cp.apply_ack_steers_locked(&mut st, &resp);
        }
        let Some(ExecutionControl::Steer(delivered)) = ctrl_rx.try_recv().ok() else {
            panic!("expected auto-steer control event");
        };
        assert_eq!(delivered.instruction, expected_prompt);
        assert!(delivered.instruction.contains("<context>"));
        assert!(delivered.instruction.contains("<message"));
        assert!(delivered.instruction.contains("@codex Auto steered prompt"));
    }
}
