//! Fenced, dual-mutex `/checkpoint` state machine for a single `ClaimedTurn` attempt.

use crate::client::WorkerApi;
use crate::config::WorkerConfig;
use crate::types::{
    CheckpointRequest, CheckpointResponse, ClaimedTurn, ControlEvent, ControlKind,
    DEFAULT_RETRY_TIMEOUT_SECS, HarnessBinding, MAX_CHECKPOINT_BATCH_LINES,
    MAX_CHECKPOINT_BODY_BYTES, MAX_CHECKPOINT_STATUS_EVENTS, MAX_FRAME_LINE_BYTES,
    MAX_PENDING_FRAME_BYTES, MAX_PENDING_STATUS_EVENTS, MAX_SUMMARY_BYTES,
    SHUTDOWN_TERMINAL_TIMEOUT_SECS, TurnState, WorkerError, WorkerRunUsage, WorkerStatusEvent,
    encode_checkpoint_json, make_status_event, serialized_utf8_json_bytes, truncate_valid_utf8,
};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub type AbortCallback = Arc<dyn Fn() + Send + Sync>;
pub type FatalCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Per-attempt best-effort protection for text leaving the worker. Values are
/// registered before the bridge hands them to a harness and wiped on drop.
#[derive(Clone, Default)]
pub struct SecretRedactor(Arc<Mutex<Vec<zeroize::Zeroizing<String>>>>);

impl std::fmt::Debug for SecretRedactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretRedactor")
    }
}

impl SecretRedactor {
    pub(crate) fn register(&self, value: &str) {
        let mut values = lock_unpoisoned(&self.0);
        if !value.is_empty() && !values.iter().any(|v| v.as_str() == value) {
            values.push(zeroize::Zeroizing::new(value.to_owned()));
            values.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    pub(crate) fn scrub(&self, mut text: String) -> String {
        for value in lock_unpoisoned(&self.0).iter() {
            if text.contains(value.as_str()) {
                text = text.replace(value.as_str(), "[REDACTED]");
            }
        }
        text
    }
}

/// Retry timing configuration for `AttemptCheckpointer`.
#[derive(Debug, Clone)]
pub struct CheckpointerOptions {
    pub retry_base_delay: Duration,
    pub retry_max_delay: Duration,
    pub retry_timeout: Duration,
}

impl Default for CheckpointerOptions {
    fn default() -> Self {
        Self {
            retry_base_delay: Duration::from_millis(200),
            retry_max_delay: Duration::from_secs(2),
            retry_timeout: Duration::from_secs_f64(DEFAULT_RETRY_TIMEOUT_SECS),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Claimed,
    Starting,
    Running,
    Committing,
    Terminated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostKind {
    Ok,
    AuthFatal,
    LeaseTerminated,
    ProtocolError,
    Transient,
    RetryExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TickOutcome {
    Ok,
    Transient,
    Aborted,
    Cancelled,
}

enum ResponseAction {
    Outcome(TickOutcome),
    InvokeAbort,
    AbortFatal(String),
}

struct State {
    phase: Phase,
    acked_seq: u64,
    acked_steer_seq: u64,
    max_enqueued_steer_seq: u64,
    session_id: String,
    pending_session_id: Option<String>,
    pending_frames: VecDeque<String>,
    pending_frame_bytes: usize,
    pending_status_events: VecDeque<WorkerStatusEvent>,
    pending_usage: Option<WorkerRunUsage>,
    last_ack_at: Instant,
    last_cancel_reason: Option<String>,
    cancel_enqueued: bool,
    sealed_inflight: Option<CheckpointRequest>,
    sealed_inflight_bytes: Option<Vec<u8>>,
    shutting_down_unstarted: bool,
    auth_fatal: Option<String>,
    abort_handler: Option<AbortCallback>,
}

const COMPACT_OVERSIZED_FIELD_BYTES: usize = 4 * 1024;

fn compact_json_value(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::Object(map) => {
            let mut max_truncated: usize = 0;
            for (k, v) in map.iter_mut() {
                if k == "untruncated_bytes" || k == "untruncated_content_bytes" {
                    continue;
                }
                match v {
                    serde_json::Value::String(s) if s.len() > COMPACT_OVERSIZED_FIELD_BYTES => {
                        max_truncated = max_truncated.max(s.len());
                        *s = truncate_valid_utf8(s, COMPACT_OVERSIZED_FIELD_BYTES);
                    }
                    other => compact_json_value(other),
                }
            }
            if max_truncated > 0
                && !map.contains_key("untruncated_bytes")
                && !map.contains_key("untruncated_content_bytes")
            {
                map.insert(
                    "untruncated_bytes".to_owned(),
                    serde_json::Value::from(max_truncated as u64),
                );
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                match item {
                    serde_json::Value::String(s) if s.len() > COMPACT_OVERSIZED_FIELD_BYTES => {
                        *s = truncate_valid_utf8(s, COMPACT_OVERSIZED_FIELD_BYTES);
                    }
                    other => compact_json_value(other),
                }
            }
        }
        _ => {}
    }
}

fn compact_oversized_json_frame(scrubbed: &str, max_bytes: usize) -> String {
    if scrubbed.len() <= max_bytes {
        return scrubbed.to_owned();
    }
    if scrubbed.trim_start().starts_with('{')
        && let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(scrubbed)
    {
        compact_json_value(&mut parsed);
        if let Ok(compact) = serde_json::to_string(&parsed)
            && compact.len() <= max_bytes
        {
            return compact;
        }
    }
    truncate_valid_utf8(scrubbed, max_bytes)
}

struct ControlQueue {
    events: Mutex<VecDeque<ControlEvent>>,
    cond: Condvar,
}

impl ControlQueue {
    fn new() -> Self {
        Self {
            events: Mutex::new(VecDeque::new()),
            cond: Condvar::new(),
        }
    }

    fn push(&self, ev: ControlEvent) {
        let mut q = lock_unpoisoned(&self.events);
        q.push_back(ev);
        self.cond.notify_one();
    }

    fn pop(&self, timeout: Option<Duration>) -> Option<ControlEvent> {
        let mut q = lock_unpoisoned(&self.events);
        if let Some(ev) = q.pop_front() {
            return Some(ev);
        }
        let Some(dur) = timeout.filter(|d| !d.is_zero()) else {
            return None;
        };
        let deadline = Instant::now() + dur;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return q.pop_front();
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, wait_res) = self
                .cond
                .wait_timeout(q, remaining)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if let Some(ev) = q.pop_front() {
                return Some(ev);
            }
            if wait_res.timed_out() {
                return None;
            }
        }
    }
}

struct WakeSignal {
    notified: Mutex<bool>,
    cond: Condvar,
}

impl WakeSignal {
    fn new() -> Self {
        Self {
            notified: Mutex::new(false),
            cond: Condvar::new(),
        }
    }

    fn set(&self) {
        let mut flag = lock_unpoisoned(&self.notified);
        *flag = true;
        self.cond.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) {
        let mut flag = lock_unpoisoned(&self.notified);
        if *flag {
            *flag = false;
            return;
        }
        let (mut guard, _) = self
            .cond
            .wait_timeout(flag, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *guard = false;
    }
}

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

const FINAL_TEXT_LIMIT_SUMMARY: &str = "Turn final_text exceeded 4 MiB. Summarize the result and link local edits. Attach a file only when a copy is needed.";

/// Fenced, dual-mutex `/checkpoint` state machine for a single `ClaimedTurn` attempt.
///
/// Lock ordering invariant: whenever both `http_inflight_mu` and `state_mu` are
/// acquired, `http_inflight_mu` MUST be acquired first.
pub struct AttemptCheckpointer {
    config: WorkerConfig,
    client: Arc<dyn WorkerApi>,
    attempt_id: String,
    claimed_turn: ClaimedTurn,
    claimed_binding: HarnessBinding,
    effective_permission: String,
    preserve_session: bool,
    supports_per_attempt_abort: bool,
    global_abort: Option<AbortCallback>,
    on_fatal: Option<FatalCallback>,
    opts: CheckpointerOptions,
    state_mu: Mutex<State>,
    state_cond: Condvar,
    http_inflight_mu: Mutex<()>,
    controls: ControlQueue,
    wake: WakeSignal,
    pub(crate) redactor: SecretRedactor,
}

impl AttemptCheckpointer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: WorkerConfig,
        client: Arc<dyn WorkerApi>,
        claimed_turn: ClaimedTurn,
        effective_permission: String,
        preserve_session: bool,
        supports_per_attempt_abort: bool,
        global_abort: Option<AbortCallback>,
        on_fatal: Option<FatalCallback>,
        opts: CheckpointerOptions,
    ) -> Self {
        let initial_sid = claimed_turn.harness_binding.session_id.clone();
        Self {
            config,
            client,
            attempt_id: claimed_turn.attempt_id.clone(),
            claimed_binding: claimed_turn.harness_binding.clone(),
            claimed_turn,
            effective_permission,
            preserve_session,
            supports_per_attempt_abort,
            global_abort,
            on_fatal,
            opts,
            state_mu: Mutex::new(State {
                phase: Phase::Claimed,
                acked_seq: 0,
                acked_steer_seq: 0,
                max_enqueued_steer_seq: 0,
                session_id: initial_sid,
                pending_session_id: None,
                pending_frames: VecDeque::new(),
                pending_frame_bytes: 0,
                pending_status_events: VecDeque::new(),
                pending_usage: None,
                last_ack_at: Instant::now(),
                last_cancel_reason: None,
                cancel_enqueued: false,
                sealed_inflight: None,
                sealed_inflight_bytes: None,
                shutting_down_unstarted: false,
                auth_fatal: None,
                abort_handler: None,
            }),
            state_cond: Condvar::new(),
            http_inflight_mu: Mutex::new(()),
            controls: ControlQueue::new(),
            wake: WakeSignal::new(),
            redactor: SecretRedactor::default(),
        }
    }

    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }

    pub fn claimed_binding(&self) -> &HarnessBinding {
        &self.claimed_binding
    }

    pub fn effective_permission(&self) -> &str {
        &self.effective_permission
    }

    pub fn preserve_session(&self) -> bool {
        self.preserve_session
    }

    pub fn acked_seq(&self) -> u64 {
        lock_unpoisoned(&self.state_mu).acked_seq
    }

    pub fn shutting_down_unstarted(&self) -> bool {
        lock_unpoisoned(&self.state_mu).shutting_down_unstarted
    }

    pub fn take_auth_fatal(&self) -> Option<String> {
        lock_unpoisoned(&self.state_mu).auth_fatal.take()
    }

    pub fn set_abort_handler(&self, cb: Option<AbortCallback>) {
        lock_unpoisoned(&self.state_mu).abort_handler = cb;
    }

    /// Return the underlying [`WorkerApi`] transport handle.
    pub fn api(&self) -> Arc<dyn WorkerApi> {
        Arc::clone(&self.client)
    }

    /// Wake the background checkpoint tick loop immediately.
    pub fn wake_tick_loop(&self) {
        self.wake.set();
    }

    /// Wait up to `timeout` for a wake signal from buffered data or shutdown.
    pub fn wait_wake(&self, timeout: Duration) {
        self.wake.wait_timeout(timeout);
    }

    pub fn current_session_id(&self) -> String {
        let st = lock_unpoisoned(&self.state_mu);
        st.pending_session_id
            .clone()
            .unwrap_or_else(|| st.session_id.clone())
    }

    pub fn current_binding(&self, session_id_override: &str) -> HarnessBinding {
        if self.preserve_session {
            return HarnessBinding {
                session_id: self.claimed_binding.session_id.clone(),
                harness: self.resolved_harness(),
                worker_id: self.config.worker_id.clone(),
                permission: if self.claimed_binding.permission.is_empty() {
                    self.effective_permission.clone()
                } else {
                    self.claimed_binding.permission.clone()
                },
            };
        }
        let sid = {
            let trimmed = session_id_override.trim();
            if !trimmed.is_empty() {
                trimmed.to_owned()
            } else {
                self.current_session_id()
            }
        };
        HarnessBinding {
            session_id: sid,
            harness: self.resolved_harness(),
            worker_id: self.config.worker_id.clone(),
            permission: self.effective_permission.clone(),
        }
    }

    pub fn ack_steer(&self, steer_seq: u64) {
        let mut st = lock_unpoisoned(&self.state_mu);
        if steer_seq > st.acked_steer_seq {
            st.acked_steer_seq = steer_seq;
        }
    }

    pub fn bind_session(&self, new_sid: &str) {
        if self.preserve_session {
            return;
        }
        let s = new_sid.trim();
        let mut st = lock_unpoisoned(&self.state_mu);
        if st.phase == Phase::Terminated || s.is_empty() {
            return;
        }
        if s == st.session_id || st.pending_session_id.as_deref() == Some(s) {
            return;
        }
        st.pending_session_id = Some(s.to_owned());
        if st.phase == Phase::Running {
            self.wake.set();
        }
    }

    pub fn emit_frames(&self, lines: &[String]) {
        for raw_line in lines {
            let scrubbed = self.redactor.scrub(raw_line.clone());
            let line = compact_oversized_json_frame(&scrubbed, MAX_FRAME_LINE_BYTES);
            let line_bytes = line.len();
            let mut st = lock_unpoisoned(&self.state_mu);
            while !matches!(st.phase, Phase::Committing | Phase::Terminated)
                && st.pending_frame_bytes + line_bytes > MAX_PENDING_FRAME_BYTES
            {
                let (guard, _) = self
                    .state_cond
                    .wait_timeout(st, Duration::from_millis(500))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
            }
            if st.phase == Phase::Terminated {
                return;
            }
            st.pending_frames.push_back(line);
            st.pending_frame_bytes += line_bytes;
            if st.phase == Phase::Running
                && (st.pending_frames.len() >= MAX_CHECKPOINT_BATCH_LINES
                    || st.pending_frame_bytes >= MAX_CHECKPOINT_BODY_BYTES / 2)
            {
                self.wake.set();
            }
        }
    }

    pub fn emit_status_event(&self, mut event: WorkerStatusEvent) {
        event.label = self.redactor.scrub(event.label);
        event.detail = self.redactor.scrub(event.detail);
        let label = event.label.trim();
        if label.is_empty() {
            return;
        }
        let time_opt = (!event.time.trim().is_empty()).then_some(event.time.as_str());
        let norm = make_status_event(
            event.id.as_deref(),
            &event.kind,
            &event.status,
            label,
            &event.detail,
            time_opt,
            event.duration_ms,
        );
        let mut st = lock_unpoisoned(&self.state_mu);
        if st.phase == Phase::Terminated {
            return;
        }
        // Collapse adjacent progress only. Even a very fast tool must retain
        // both its start and its completion in activity history.
        if let Some(ref ev_id) = norm.id
            && let Some(prev) = st.pending_status_events.back_mut()
            && prev.id.as_deref() == Some(ev_id.as_str())
            && prev.kind == norm.kind
            && prev.status == "running"
            && norm.status == "running"
        {
            *prev = norm;
            return;
        }
        while st.phase == Phase::Running && st.pending_status_events.len() >= MAX_PENDING_STATUS_EVENTS
        {
            let (guard, _) = self
                .state_cond
                .wait_timeout(st, Duration::from_millis(500))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        if st.phase == Phase::Terminated {
            return;
        }
        if st.pending_status_events.len() >= MAX_PENDING_STATUS_EVENTS {
            st.pending_status_events.pop_front();
        }
        st.pending_status_events.push_back(norm);
        if st.phase == Phase::Running && st.pending_status_events.len() >= MAX_CHECKPOINT_STATUS_EVENTS
        {
            self.wake.set();
        }
    }

    pub fn report_usage(&self, usage: WorkerRunUsage) {
        if usage.is_empty() {
            return;
        }
        let mut st = lock_unpoisoned(&self.state_mu);
        if st.phase == Phase::Terminated {
            return;
        }
        match &mut st.pending_usage {
            Some(existing) => existing.merge_from(&usage),
            None => st.pending_usage = Some(usage),
        }
    }

    pub fn poll_control(&self, timeout: Option<Duration>) -> Option<ControlEvent> {
        self.controls.pop(timeout)
    }

    /// Mandatory `checkpoint_seq = 0` barrier + pre-flight flush before prompt delivery.
    ///
    /// Returns `Ok(true)` when ready to run, `Ok(false)` on abort/cancel/raced-shutdown,
    /// or `Err(WorkerError::AuthFatal(_))` on HTTP 401/403.
    pub fn enter_running(&self) -> Result<bool, WorkerError> {
        let raw_body = {
            let mut st = lock_unpoisoned(&self.state_mu);
            if st.phase != Phase::Claimed {
                return Ok(false);
            }
            st.phase = Phase::Starting;
            let req = CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: self.config.lease_seconds,
                acked_steer_seq: st.acked_steer_seq,
                session_id: self.claimed_binding.session_id.clone(),
                raw_frames: Vec::new(),
                status_events: Vec::new(),
                usage: None,
            };
            encode_checkpoint_json(&req)
        };

        let (kind, resp, err_msg) = self.post_with_bounded_retry(&raw_body, None, true);
        if kind == PostKind::AuthFatal {
            return Err(self.abort_fatal(
                err_msg.as_deref().unwrap_or("Worker authentication failed"),
            ));
        }
        if matches!(
            kind,
            PostKind::LeaseTerminated | PostKind::ProtocolError | PostKind::RetryExhausted
        ) {
            {
                let mut st = lock_unpoisoned(&self.state_mu);
                st.phase = Phase::Terminated;
                st.pending_session_id = None;
                st.pending_frames.clear();
                st.pending_frame_bytes = 0;
                st.pending_status_events.clear();
                st.pending_usage = None;
                self.state_cond.notify_all();
            }
            self.invoke_abort();
            return Ok(false);
        }

        let resp = resp.unwrap_or_default();
        let mut raced_shutdown = false;
        let cancel_requested = resp.cancel_requested;
        {
            let mut st = lock_unpoisoned(&self.state_mu);
            if st.phase == Phase::Terminated || st.shutting_down_unstarted {
                // Server already transitioned seq=0 to 'running' while shutdown fired;
                // clear unstarted flag so bounded "failed" commit cleans up server state.
                st.shutting_down_unstarted = false;
                st.phase = Phase::Running;
                st.pending_session_id = None;
                st.pending_frames.clear();
                st.pending_frame_bytes = 0;
                st.pending_status_events.clear();
                st.pending_usage = None;
                self.state_cond.notify_all();
                raced_shutdown = true;
            } else {
                st.last_ack_at = Instant::now();
                self.apply_ack_steers_locked(&mut st, &resp);
                if cancel_requested {
                    st.last_cancel_reason = resp.cancel_reason.clone();
                    st.pending_session_id = None;
                    st.pending_frames.clear();
                    st.pending_frame_bytes = 0;
                    st.pending_status_events.clear();
                    st.pending_usage = None;
                }
                st.phase = Phase::Running;
                self.state_cond.notify_all();
            }
        }

        if raced_shutdown {
            self.invoke_abort();
            let binding = self.current_binding(&self.claimed_binding.session_id);
            let _ = self.commit_terminal(
                TurnState::Failed,
                binding,
                "",
                "Worker shutting down",
                Some(Duration::from_secs_f64(SHUTDOWN_TERMINAL_TIMEOUT_SECS)),
            )?;
            return Ok(false);
        }

        if cancel_requested {
            let cancel_binding = HarnessBinding {
                session_id: self.claimed_binding.session_id.clone(),
                harness: self.resolved_harness(),
                worker_id: self.config.worker_id.clone(),
                permission: self.effective_permission.clone(),
            };
            let reason = resp
                .cancel_reason
                .unwrap_or_else(|| "Cancelled before execution".to_owned());
            let _ = self.commit_terminal(TurnState::Cancelled, cancel_binding, "", &reason, None)?;
            return Ok(false);
        }

        loop {
            {
                let mut st = lock_unpoisoned(&self.state_mu);
                if st.phase != Phase::Running {
                    st.pending_session_id = None;
                    st.pending_frames.clear();
                    st.pending_frame_bytes = 0;
                    st.pending_status_events.clear();
                    st.pending_usage = None;
                    self.state_cond.notify_all();
                    return Ok(false);
                }
                if !Self::has_pending_data_locked(&st) {
                    break;
                }
            }
            let flush_res = self.flush_sealed_data_checkpoint(true, None)?;
            if flush_res == TickOutcome::Aborted {
                let mut st = lock_unpoisoned(&self.state_mu);
                st.pending_session_id = None;
                st.pending_frames.clear();
                st.pending_frame_bytes = 0;
                st.pending_status_events.clear();
                st.pending_usage = None;
                self.state_cond.notify_all();
                return Ok(false);
            }
            if flush_res == TickOutcome::Cancelled {
                let (cur_binding, reason) = {
                    let mut st = lock_unpoisoned(&self.state_mu);
                    st.pending_frames.clear();
                    st.pending_frame_bytes = 0;
                    st.pending_status_events.clear();
                    st.pending_usage = None;
                    self.state_cond.notify_all();
                    let b = HarnessBinding {
                        session_id: st.session_id.clone(),
                        harness: self.resolved_harness(),
                        worker_id: self.config.worker_id.clone(),
                        permission: self.effective_permission.clone(),
                    };
                    let r = st
                        .last_cancel_reason
                        .clone()
                        .unwrap_or_else(|| "Cancelled during startup".to_owned());
                    (b, r)
                };
                let _ = self.commit_terminal(TurnState::Cancelled, cur_binding, "", &reason, None)?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Execute strictly `<= 1` HTTP `/checkpoint` attempt per tick.
    pub fn checkpoint_loop_tick(&self) -> Result<(), WorkerError> {
        let (has_sealed, has_data, idle_due) = {
            let st = lock_unpoisoned(&self.state_mu);
            if st.phase != Phase::Running {
                return Ok(());
            }
            let has_sealed = st.sealed_inflight.is_some();
            let has_data = st.pending_session_id.is_some()
                || !st.pending_frames.is_empty()
                || !st.pending_status_events.is_empty()
                || st.pending_usage.is_some();
            let idle_due =
                st.last_ack_at.elapsed() >= Duration::from_millis(self.config.heartbeat_interval_ms);
            (has_sealed, has_data, idle_due)
        };

        let outcome = if has_sealed {
            self.attempt_sealed_once(true)?
        } else if has_data {
            self.flush_sealed_data_checkpoint(false, None)?
        } else if idle_due {
            self.send_idle_heartbeat()?
        } else {
            return Ok(());
        };
        self.handle_tick_outcome(outcome);
        Ok(())
    }

    /// Commit `state = "session_lost"` at `checkpoint_seq = 1` before any seq > 0 commits.
    pub fn commit_session_lost(
        &self,
        lost_session_id: &str,
        summary: &str,
        retry_timeout: Option<Duration>,
    ) -> Result<Option<CheckpointResponse>, WorkerError> {
        let raw_body = {
            let mut st = lock_unpoisoned(&self.state_mu);
            if matches!(st.phase, Phase::Committing | Phase::Terminated)
                || st.acked_seq != 0
                || self.claimed_binding.session_id.is_empty()
            {
                return Ok(None);
            }
            st.phase = Phase::Committing;
            self.state_cond.notify_all();
            let req = CheckpointRequest::SessionLost {
                checkpoint_seq: 1,
                acked_steer_seq: st.acked_steer_seq,
                lost_session_id: lost_session_id.to_owned(),
                summary: truncate_valid_utf8(summary, MAX_SUMMARY_BYTES),
            };
            let bytes = encode_checkpoint_json(&req);
            st.sealed_inflight = Some(req);
            st.sealed_inflight_bytes = Some(bytes.clone());
            bytes
        };

        let (kind, resp, err_msg) = self.post_with_bounded_retry(&raw_body, retry_timeout, false);
        if kind == PostKind::AuthFatal {
            return Err(self.abort_fatal(
                err_msg.as_deref().unwrap_or("Worker authentication failed"),
            ));
        }
        {
            let mut st = lock_unpoisoned(&self.state_mu);
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
            st.phase = Phase::Terminated;
            self.state_cond.notify_all();
        }
        if kind == PostKind::RetryExhausted {
            self.invoke_abort();
        }
        Ok(if kind == PostKind::Ok { resp } else { None })
    }

    /// Drain pending data if running and commit a terminal checkpoint within the 4 MiB wire cap.
    pub fn commit_terminal(
        &self,
        mut outcome: TurnState,
        binding: HarnessBinding,
        final_text: &str,
        summary: &str,
        retry_timeout: Option<Duration>,
    ) -> Result<Option<CheckpointResponse>, WorkerError> {
        let mut final_text = self.redactor.scrub(final_text.to_owned());
        let mut summary = self.redactor.scrub(summary.to_owned());

        let (was_running, has_sealed) = {
            let mut st = lock_unpoisoned(&self.state_mu);
            if matches!(st.phase, Phase::Committing | Phase::Terminated) {
                return Ok(None);
            }
            let was_running = st.phase == Phase::Running;
            if !was_running && outcome == TurnState::Completed {
                outcome = TurnState::Failed;
                if summary.is_empty() {
                    summary = "Attempted to complete turn before entering running state".to_owned();
                }
            }
            st.phase = Phase::Committing;
            self.state_cond.notify_all();
            (was_running, st.sealed_inflight.is_some())
        };

        if has_sealed {
            let prev_res = self.attempt_sealed_with_retry(retry_timeout)?;
            if prev_res == TickOutcome::Aborted {
                return Ok(None);
            }
            if prev_res == TickOutcome::Cancelled && outcome != TurnState::Cancelled {
                outcome = TurnState::Cancelled;
                final_text.clear();
                let mut st = lock_unpoisoned(&self.state_mu);
                summary = st
                    .last_cancel_reason
                    .clone()
                    .unwrap_or_else(|| "Cancelled".to_owned());
                st.pending_frames.clear();
                st.pending_frame_bytes = 0;
                st.pending_status_events.clear();
                st.pending_usage = None;
                self.state_cond.notify_all();
            }
        }

        // Drain excess frames via RunningCheckpoint batches when running and non-cancelled.
        while was_running && outcome != TurnState::Cancelled {
            let needs_drain = {
                let st = lock_unpoisoned(&self.state_mu);
                let safe_sum = truncate_valid_utf8(&summary, MAX_SUMMARY_BYTES);
                let binding_probe = self.make_probe_binding(&st, &binding, true);
                let probe_terminal = CheckpointRequest::terminal(
                    outcome,
                    st.acked_seq + 1,
                    st.acked_steer_seq,
                    binding_probe,
                    st.pending_frames.iter().cloned().collect(),
                    st.pending_status_events.iter().cloned().collect(),
                    st.pending_usage.clone(),
                    final_text.clone(),
                    safe_sum,
                );
                st.pending_session_id.is_some()
                    || st.pending_frames.len() > MAX_CHECKPOINT_BATCH_LINES
                    || st.pending_status_events.len() > MAX_CHECKPOINT_STATUS_EVENTS
                    || ((!st.pending_frames.is_empty() || !st.pending_status_events.is_empty())
                        && serialized_utf8_json_bytes(&probe_terminal) > MAX_CHECKPOINT_BODY_BYTES)
            };
            if !needs_drain {
                break;
            }
            let flush_res = self.flush_sealed_data_checkpoint(true, retry_timeout)?;
            if flush_res == TickOutcome::Aborted {
                return Ok(None);
            }
            if flush_res == TickOutcome::Cancelled {
                outcome = TurnState::Cancelled;
                final_text.clear();
                let mut st = lock_unpoisoned(&self.state_mu);
                summary = st
                    .last_cancel_reason
                    .clone()
                    .unwrap_or_else(|| "Cancelled".to_owned());
                st.pending_frames.clear();
                st.pending_frame_bytes = 0;
                st.pending_status_events.clear();
                st.pending_usage = None;
                self.state_cond.notify_all();
                break;
            }
        }

        let raw_body = {
            let mut st = lock_unpoisoned(&self.state_mu);
            let safe_summary = truncate_valid_utf8(&summary, MAX_SUMMARY_BYTES);
            let final_binding = self.make_probe_binding(&st, &binding, false);

            if (!was_running || outcome == TurnState::Cancelled)
                && (!st.pending_frames.is_empty() || !st.pending_status_events.is_empty())
            {
                let probe_req = CheckpointRequest::terminal(
                    outcome,
                    st.acked_seq + 1,
                    st.acked_steer_seq,
                    final_binding.clone(),
                    st.pending_frames.iter().cloned().collect(),
                    st.pending_status_events.iter().cloned().collect(),
                    st.pending_usage.clone(),
                    final_text.clone(),
                    safe_summary.clone(),
                );
                if serialized_utf8_json_bytes(&probe_req) > MAX_CHECKPOINT_BODY_BYTES {
                    st.pending_frames.clear();
                    st.pending_frame_bytes = 0;
                    st.pending_status_events.clear();
                }
            }

            let trailing: Vec<String> = st.pending_frames.drain(..).collect();
            st.pending_frame_bytes = 0;
            let trailing_status: Vec<WorkerStatusEvent> =
                st.pending_status_events.drain(..).collect();
            let trailing_usage = st.pending_usage.take().filter(|u| !u.is_empty());
            self.state_cond.notify_all();

            let mut req = CheckpointRequest::terminal(
                outcome,
                st.acked_seq + 1,
                st.acked_steer_seq,
                final_binding.clone(),
                trailing,
                trailing_status,
                trailing_usage,
                final_text,
                safe_summary,
            );
            let mut bytes = encode_checkpoint_json(&req);
            if bytes.len() > MAX_CHECKPOINT_BODY_BYTES {
                let fallback_state = if outcome == TurnState::Cancelled {
                    TurnState::Cancelled
                } else {
                    TurnState::Failed
                };
                req = CheckpointRequest::terminal(
                    fallback_state,
                    st.acked_seq + 1,
                    st.acked_steer_seq,
                    final_binding,
                    Vec::new(),
                    Vec::new(),
                    None,
                    String::new(),
                    FINAL_TEXT_LIMIT_SUMMARY.to_owned(),
                );
                bytes = encode_checkpoint_json(&req);
            }
            st.sealed_inflight = Some(req);
            st.sealed_inflight_bytes = Some(bytes.clone());
            bytes
        };

        let (kind, resp, err_msg) = self.post_with_bounded_retry(&raw_body, retry_timeout, false);
        if kind == PostKind::AuthFatal {
            return Err(self.abort_fatal(
                err_msg.as_deref().unwrap_or("Worker authentication failed"),
            ));
        }
        {
            let mut st = lock_unpoisoned(&self.state_mu);
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
            st.phase = Phase::Terminated;
            self.state_cond.notify_all();
        }
        if kind == PostKind::RetryExhausted {
            self.invoke_abort();
        }
        Ok(if kind == PostKind::Ok { resp } else { None })
    }

    /// Handle `SIGINT`/`SIGTERM` cleanly per `worker-spec.md` §2.1.
    pub fn shutdown_abort(&self) {
        enum Action {
            None,
            Unstarted,
            Running(HarnessBinding),
        }

        let action = {
            let mut st = lock_unpoisoned(&self.state_mu);
            match st.phase {
                Phase::Terminated | Phase::Committing => Action::None,
                Phase::Claimed | Phase::Starting => {
                    // Unstarted attempt (prompt not yet delivered): abort pre-flight child, do NOT commit "failed".
                    st.shutting_down_unstarted = true;
                    st.phase = Phase::Terminated;
                    st.pending_session_id = None;
                    st.pending_frames.clear();
                    st.pending_frame_bytes = 0;
                    st.pending_status_events.clear();
                    st.pending_usage = None;
                    self.state_cond.notify_all();
                    Action::Unstarted
                }
                Phase::Running => {
                    let sid = st
                        .pending_session_id
                        .clone()
                        .unwrap_or_else(|| st.session_id.clone());
                    let binding = HarnessBinding {
                        session_id: sid,
                        harness: self.resolved_harness(),
                        worker_id: self.config.worker_id.clone(),
                        permission: self.effective_permission.clone(),
                    };
                    Action::Running(binding)
                }
            }
        };

        match action {
            Action::None => {}
            Action::Unstarted => self.invoke_abort(),
            Action::Running(binding) => {
                self.invoke_abort();
                let _ = self.commit_terminal(
                    TurnState::Failed,
                    binding,
                    "",
                    "Worker shutting down",
                    Some(Duration::from_secs_f64(SHUTDOWN_TERMINAL_TIMEOUT_SECS)),
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn resolved_harness(&self) -> String {
        if self.claimed_binding.harness.is_empty() {
            self.config.harness_name.clone()
        } else {
            self.claimed_binding.harness.clone()
        }
    }

    fn make_probe_binding(
        &self,
        st: &State,
        binding: &HarnessBinding,
        include_pending_sid: bool,
    ) -> HarnessBinding {
        let worker_id = if binding.worker_id.is_empty() {
            self.config.worker_id.clone()
        } else {
            binding.worker_id.clone()
        };
        if self.preserve_session {
            return HarnessBinding {
                session_id: self.claimed_binding.session_id.clone(),
                harness: self.resolved_harness(),
                worker_id,
                permission: if self.claimed_binding.permission.is_empty() {
                    self.effective_permission.clone()
                } else {
                    self.claimed_binding.permission.clone()
                },
            };
        }
        let session_id = if !binding.session_id.is_empty() {
            binding.session_id.clone()
        } else if include_pending_sid {
            st.pending_session_id
                .clone()
                .unwrap_or_else(|| st.session_id.clone())
        } else {
            st.session_id.clone()
        };
        let harness = if !binding.harness.is_empty() {
            binding.harness.clone()
        } else {
            self.resolved_harness()
        };
        let permission = if !binding.permission.is_empty() {
            binding.permission.clone()
        } else {
            self.effective_permission.clone()
        };
        HarnessBinding {
            session_id,
            harness,
            worker_id,
            permission,
        }
    }

    fn invoke_abort(&self) {
        let handler = lock_unpoisoned(&self.state_mu).abort_handler.clone();
        if let Some(cb) = handler {
            cb();
        } else if !self.supports_per_attempt_abort
            && let Some(global) = &self.global_abort
        {
            global();
        }
    }

    fn abort_fatal(&self, message: &str) -> WorkerError {
        {
            let mut st = lock_unpoisoned(&self.state_mu);
            st.phase = Phase::Terminated;
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
            st.pending_session_id = None;
            st.pending_frames.clear();
            st.pending_frame_bytes = 0;
            st.pending_status_events.clear();
            st.pending_usage = None;
            if st.auth_fatal.is_none() {
                st.auth_fatal = Some(message.to_owned());
            }
            self.state_cond.notify_all();
        }
        self.invoke_abort();
        tracing::error!("[chobits-worker] FATAL: {message}");
        if let Some(cb) = &self.on_fatal {
            cb(message);
        }
        WorkerError::AuthFatal(message.to_owned())
    }

    fn has_pending_data_locked(st: &State) -> bool {
        st.pending_session_id.is_some()
            || !st.pending_frames.is_empty()
            || !st.pending_status_events.is_empty()
            || st.pending_usage.is_some()
    }

    fn apply_ack_steers_locked(&self, st: &mut State, resp: &CheckpointResponse) {
        let mut steers = resp.steers.clone();
        steers.sort_by_key(|s| s.steer_seq);
        for s in steers {
            if s.steer_seq > st.max_enqueued_steer_seq {
                st.max_enqueued_steer_seq = s.steer_seq;
                let rewritten = if let Some(ref snap) = s.input_snapshot {
                    let mut steer_claimed = self.claimed_turn.clone();
                    steer_claimed.input_snapshot = snap.clone();
                    // Claim-time discovery can be stale. A steer carries no new grant snapshot.
                    steer_claimed.secret_leases.clear();
                    let cur_sid = st.pending_session_id.as_deref().unwrap_or(&st.session_id);
                    if !cur_sid.trim().is_empty() {
                        steer_claimed.harness_binding.session_id = cur_sid.to_owned();
                    }
                    crate::prompt::build_turn_prompt(&self.config.server_url, &steer_claimed)
                } else {
                    crate::prompt::rewrite_secrets_for_cli(&s.instruction)
                };
                self.controls.push(ControlEvent {
                    kind: ControlKind::Steer,
                    steer_seq: s.steer_seq,
                    instruction: rewritten,
                });
            }
        }
    }

    fn enqueue_cancel_once_locked(&self, st: &mut State, reason: &str) {
        if !st.cancel_enqueued {
            st.cancel_enqueued = true;
            self.controls.push(ControlEvent {
                kind: ControlKind::Cancel,
                steer_seq: 0,
                instruction: reason.to_owned(),
            });
        }
    }

    fn post_once_serialized(
        &self,
        raw_body: &[u8],
    ) -> (PostKind, Option<CheckpointResponse>, Option<String>) {
        let _inflight = lock_unpoisoned(&self.http_inflight_mu);
        self.call_checkpoint_raw(raw_body)
    }

    fn call_checkpoint_raw(
        &self,
        raw_body: &[u8],
    ) -> (PostKind, Option<CheckpointResponse>, Option<String>) {
        match self.client.checkpoint(&self.attempt_id, raw_body) {
            Ok(resp) => (PostKind::Ok, Some(resp), None),
            Err(WorkerError::AuthFatal(msg)) => (PostKind::AuthFatal, None, Some(msg)),
            Err(WorkerError::LeaseTerminated(msg)) => (PostKind::LeaseTerminated, None, Some(msg)),
            Err(WorkerError::Protocol(msg)) => (PostKind::ProtocolError, None, Some(msg)),
            Err(err) => (PostKind::Transient, None, Some(err.to_string())),
        }
    }

    fn post_with_bounded_retry(
        &self,
        raw_body: &[u8],
        timeout: Option<Duration>,
        abort_on_terminated: bool,
    ) -> (PostKind, Option<CheckpointResponse>, Option<String>) {
        let limit = timeout.unwrap_or(self.opts.retry_timeout);
        let deadline = Instant::now() + limit;
        let mut delay = self.opts.retry_base_delay;
        loop {
            if abort_on_terminated && lock_unpoisoned(&self.state_mu).phase == Phase::Terminated {
                return (PostKind::LeaseTerminated, None, None);
            }
            let (kind, resp, err_msg) = self.post_once_serialized(raw_body);
            if kind != PostKind::Transient {
                return (kind, resp, err_msg);
            }
            let now = Instant::now();
            if now >= deadline {
                return (PostKind::RetryExhausted, None, err_msg);
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep_dur = delay.min(remaining.max(Duration::from_millis(1)));
            if abort_on_terminated {
                let mut st = lock_unpoisoned(&self.state_mu);
                if st.phase == Phase::Terminated {
                    return (PostKind::LeaseTerminated, None, None);
                }
                let wait_deadline = Instant::now() + sleep_dur;
                while st.phase != Phase::Terminated {
                    let now2 = Instant::now();
                    if now2 >= wait_deadline {
                        break;
                    }
                    let (guard, res) = self
                        .state_cond
                        .wait_timeout(st, wait_deadline.saturating_duration_since(now2))
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                    if res.timed_out() {
                        break;
                    }
                }
                if st.phase == Phase::Terminated {
                    return (PostKind::LeaseTerminated, None, None);
                }
            } else {
                std::thread::sleep(sleep_dur);
            }
            delay = (delay * 2).min(self.opts.retry_max_delay);
        }
    }

    fn take_sealed_batch_locked(&self, st: &mut State) -> (CheckpointRequest, Vec<u8>) {
        let next_sid = st
            .pending_session_id
            .clone()
            .unwrap_or_else(|| st.session_id.clone());
        let next_seq = st.acked_seq + 1;
        let steer_seq = st.acked_steer_seq;
        let mut batch: Vec<String> = Vec::new();
        let mut status_batch: Vec<WorkerStatusEvent> = Vec::new();

        while let Some(cand_ev) = st.pending_status_events.front().cloned() {
            if status_batch.len() >= MAX_CHECKPOINT_STATUS_EVENTS {
                break;
            }
            let mut probe_status_events = status_batch.clone();
            probe_status_events.push(cand_ev);
            let probe = CheckpointRequest::Running {
                checkpoint_seq: next_seq,
                lease_seconds: self.config.lease_seconds,
                acked_steer_seq: steer_seq,
                session_id: next_sid.clone(),
                raw_frames: Vec::new(),
                status_events: probe_status_events,
                usage: None,
            };
            if serialized_utf8_json_bytes(&probe) <= MAX_CHECKPOINT_BODY_BYTES {
                if let Some(ev) = st.pending_status_events.pop_front() {
                    status_batch.push(ev);
                }
            } else {
                if status_batch.is_empty() {
                    st.pending_status_events.pop_front();
                }
                break;
            }
        }

        while let Some(candidate) = st.pending_frames.front().cloned() {
            if batch.len() >= MAX_CHECKPOINT_BATCH_LINES {
                break;
            }
            let mut probe_frames = batch.clone();
            probe_frames.push(candidate);
            let probe_req = CheckpointRequest::Running {
                checkpoint_seq: next_seq,
                lease_seconds: self.config.lease_seconds,
                acked_steer_seq: steer_seq,
                session_id: next_sid.clone(),
                raw_frames: probe_frames,
                status_events: status_batch.clone(),
                usage: None,
            };
            if serialized_utf8_json_bytes(&probe_req) <= MAX_CHECKPOINT_BODY_BYTES {
                if let Some(frame) = st.pending_frames.pop_front() {
                    batch.push(frame);
                }
            } else {
                if batch.is_empty() && status_batch.is_empty() {
                    // Single frame expanded past 4 MiB due to JSON escaping; trim further to fit.
                    let raw_line = st.pending_frames.pop_front().unwrap_or_default();
                    let raw_len = raw_line.len();
                    let mut trimmed = raw_line;
                    while !trimmed.is_empty() {
                        trimmed = truncate_valid_utf8(&trimmed, trimmed.len() / 2);
                        let trimmed_probe = CheckpointRequest::Running {
                            checkpoint_seq: next_seq,
                            lease_seconds: self.config.lease_seconds,
                            acked_steer_seq: steer_seq,
                            session_id: next_sid.clone(),
                            raw_frames: vec![trimmed.clone()],
                            status_events: Vec::new(),
                            usage: None,
                        };
                        if serialized_utf8_json_bytes(&trimmed_probe) <= MAX_CHECKPOINT_BODY_BYTES {
                            break;
                        }
                    }
                    batch.push(trimmed);
                    st.pending_frame_bytes = st.pending_frame_bytes.saturating_sub(raw_len);
                    st.pending_session_id = None;
                    let batch_usage = st.pending_usage.take().filter(|u| !u.is_empty());
                    self.state_cond.notify_all();
                    let req = CheckpointRequest::Running {
                        checkpoint_seq: next_seq,
                        lease_seconds: self.config.lease_seconds,
                        acked_steer_seq: steer_seq,
                        session_id: next_sid,
                        raw_frames: batch,
                        status_events: Vec::new(),
                        usage: batch_usage,
                    };
                    let raw_bytes = encode_checkpoint_json(&req);
                    st.sealed_inflight = Some(req.clone());
                    st.sealed_inflight_bytes = Some(raw_bytes.clone());
                    return (req, raw_bytes);
                }
                break;
            }
        }

        let removed_bytes: usize = batch.iter().map(String::len).sum();
        st.pending_frame_bytes = st.pending_frame_bytes.saturating_sub(removed_bytes);
        st.pending_session_id = None;
        let batch_usage = st.pending_usage.take().filter(|u| !u.is_empty());
        self.state_cond.notify_all();

        let req = CheckpointRequest::Running {
            checkpoint_seq: next_seq,
            lease_seconds: self.config.lease_seconds,
            acked_steer_seq: steer_seq,
            session_id: next_sid,
            raw_frames: batch,
            status_events: status_batch,
            usage: batch_usage,
        };
        let raw_bytes = encode_checkpoint_json(&req);
        st.sealed_inflight = Some(req.clone());
        st.sealed_inflight_bytes = Some(raw_bytes.clone());
        (req, raw_bytes)
    }

    fn apply_running_response_locked(
        &self,
        req: &CheckpointRequest,
        kind: PostKind,
        resp: Option<CheckpointResponse>,
        err_msg: Option<String>,
        is_sealed: bool,
    ) -> ResponseAction {
        if kind == PostKind::AuthFatal {
            let msg = err_msg.unwrap_or_else(|| "Worker authentication failed".to_owned());
            let mut st = lock_unpoisoned(&self.state_mu);
            st.phase = Phase::Terminated;
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
            st.pending_session_id = None;
            st.pending_frames.clear();
            st.pending_frame_bytes = 0;
            st.pending_status_events.clear();
            st.pending_usage = None;
            if st.auth_fatal.is_none() {
                st.auth_fatal = Some(msg.clone());
            }
            self.state_cond.notify_all();
            return ResponseAction::AbortFatal(msg);
        }
        if matches!(kind, PostKind::Transient | PostKind::RetryExhausted) {
            return ResponseAction::Outcome(TickOutcome::Transient);
        }
        if matches!(kind, PostKind::LeaseTerminated | PostKind::ProtocolError) {
            let mut st = lock_unpoisoned(&self.state_mu);
            st.phase = Phase::Terminated;
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
            self.state_cond.notify_all();
            return ResponseAction::InvokeAbort;
        }

        let resp = resp.unwrap_or_default();
        let mut st = lock_unpoisoned(&self.state_mu);
        st.last_ack_at = Instant::now();
        st.acked_seq = st.acked_seq.max(resp.last_checkpoint_seq);
        if is_sealed {
            if let CheckpointRequest::Running { session_id, .. } = req {
                st.session_id = session_id.clone();
            }
            st.sealed_inflight = None;
            st.sealed_inflight_bytes = None;
        }
        self.apply_ack_steers_locked(&mut st, &resp);
        if resp.cancel_requested {
            let reason = resp
                .cancel_reason
                .clone()
                .unwrap_or_else(|| "Cancelled by server".to_owned());
            st.last_cancel_reason = resp.cancel_reason;
            self.enqueue_cancel_once_locked(&mut st, &reason);
            return ResponseAction::Outcome(TickOutcome::Cancelled);
        }
        ResponseAction::Outcome(TickOutcome::Ok)
    }

    fn finish_running_action(&self, action: ResponseAction) -> Result<TickOutcome, WorkerError> {
        match action {
            ResponseAction::Outcome(outcome) => Ok(outcome),
            ResponseAction::InvokeAbort => {
                self.invoke_abort();
                Ok(TickOutcome::Aborted)
            }
            ResponseAction::AbortFatal(msg) => Err(self.abort_fatal(&msg)),
        }
    }

    fn attempt_sealed_once(&self, from_periodic_tick: bool) -> Result<TickOutcome, WorkerError> {
        let action = {
            let _inflight = lock_unpoisoned(&self.http_inflight_mu);
            let (req, raw_body) = {
                let st = lock_unpoisoned(&self.state_mu);
                if from_periodic_tick && st.phase != Phase::Running {
                    return Ok(TickOutcome::Ok);
                }
                if st.phase == Phase::Terminated {
                    return Ok(TickOutcome::Aborted);
                }
                match (&st.sealed_inflight, &st.sealed_inflight_bytes) {
                    (Some(r), Some(b)) => (r.clone(), b.clone()),
                    _ => return Ok(TickOutcome::Ok),
                }
            };
            let (kind, resp, err_msg) = self.call_checkpoint_raw(&raw_body);
            self.apply_running_response_locked(&req, kind, resp, err_msg, true)
        };
        self.finish_running_action(action)
    }

    fn attempt_sealed_with_retry(
        &self,
        timeout: Option<Duration>,
    ) -> Result<TickOutcome, WorkerError> {
        let limit = timeout.unwrap_or(self.opts.retry_timeout);
        let deadline = Instant::now() + limit;
        let mut delay = self.opts.retry_base_delay;
        loop {
            let res = self.attempt_sealed_once(false)?;
            if res != TickOutcome::Transient {
                return Ok(res);
            }
            if lock_unpoisoned(&self.state_mu).phase == Phase::Terminated {
                return Ok(TickOutcome::Aborted);
            }
            let now = Instant::now();
            if now >= deadline {
                {
                    let mut st = lock_unpoisoned(&self.state_mu);
                    st.phase = Phase::Terminated;
                    st.sealed_inflight = None;
                    st.sealed_inflight_bytes = None;
                    self.state_cond.notify_all();
                }
                self.invoke_abort();
                return Ok(TickOutcome::Aborted);
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep_dur = delay.min(remaining.max(Duration::from_millis(1)));
            std::thread::sleep(sleep_dur);
            delay = (delay * 2).min(self.opts.retry_max_delay);
        }
    }

    fn flush_sealed_data_checkpoint(
        &self,
        retry_barrier: bool,
        timeout: Option<Duration>,
    ) -> Result<TickOutcome, WorkerError> {
        let action = {
            let _inflight = lock_unpoisoned(&self.http_inflight_mu);
            let (req, raw_body) = {
                let mut st = lock_unpoisoned(&self.state_mu);
                if !retry_barrier {
                    if st.phase != Phase::Running
                        || (st.sealed_inflight.is_none() && !Self::has_pending_data_locked(&st))
                    {
                        return Ok(TickOutcome::Ok);
                    }
                } else {
                    if st.phase == Phase::Terminated {
                        return Ok(TickOutcome::Aborted);
                    }
                    if st.sealed_inflight.is_none() && !Self::has_pending_data_locked(&st) {
                        return Ok(TickOutcome::Ok);
                    }
                }
                match (&st.sealed_inflight, &st.sealed_inflight_bytes) {
                    (Some(r), Some(b)) => (r.clone(), b.clone()),
                    _ => self.take_sealed_batch_locked(&mut st),
                }
            };
            let (kind, resp, err_msg) = self.call_checkpoint_raw(&raw_body);
            self.apply_running_response_locked(&req, kind, resp, err_msg, true)
        };
        let res = self.finish_running_action(action)?;
        if res == TickOutcome::Transient && retry_barrier {
            return self.attempt_sealed_with_retry(timeout);
        }
        Ok(res)
    }

    fn send_idle_heartbeat(&self) -> Result<TickOutcome, WorkerError> {
        let action = {
            let _inflight = lock_unpoisoned(&self.http_inflight_mu);
            let (req, raw_body) = {
                let st = lock_unpoisoned(&self.state_mu);
                if st.phase != Phase::Running || st.sealed_inflight.is_some() {
                    return Ok(TickOutcome::Ok);
                }
                let req = CheckpointRequest::Running {
                    checkpoint_seq: st.acked_seq,
                    lease_seconds: self.config.lease_seconds,
                    acked_steer_seq: st.acked_steer_seq,
                    session_id: st.session_id.clone(),
                    raw_frames: Vec::new(),
                    status_events: Vec::new(),
                    usage: None,
                };
                let raw_body = encode_checkpoint_json(&req);
                (req, raw_body)
            };
            let (kind, resp, err_msg) = self.call_checkpoint_raw(&raw_body);
            self.apply_running_response_locked(&req, kind, resp, err_msg, false)
        };
        self.finish_running_action(action)
    }

    fn handle_tick_outcome(&self, res: TickOutcome) {
        match res {
            TickOutcome::Aborted => self.invoke_abort(),
            TickOutcome::Cancelled => {
                let mut st = lock_unpoisoned(&self.state_mu);
                let reason = st
                    .last_cancel_reason
                    .clone()
                    .unwrap_or_else(|| "Cancelled by server".to_owned());
                self.enqueue_cancel_once_locked(&mut st, &reason);
            }
            TickOutcome::Ok | TickOutcome::Transient => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TurnSteerDirective;
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    type HandlerFn = Box<
        dyn Fn(&str, &[u8], usize) -> Result<CheckpointResponse, WorkerError> + Send + Sync,
    >;

    struct MockApi {
        calls: Mutex<Vec<(String, Vec<u8>)>>,
        handler: Mutex<Option<HandlerFn>>,
        inflight: AtomicUsize,
        max_inflight: AtomicUsize,
    }

    impl MockApi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                handler: Mutex::new(None),
                inflight: AtomicUsize::new(0),
                max_inflight: AtomicUsize::new(0),
            })
        }

        fn set_handler<F>(&self, f: F)
        where
            F: Fn(&str, &[u8], usize) -> Result<CheckpointResponse, WorkerError>
                + Send
                + Sync
                + 'static,
        {
            *self.handler.lock().unwrap() = Some(Box::new(f));
        }

        fn recorded(&self) -> Vec<(String, Vec<u8>)> {
            self.calls.lock().unwrap().clone()
        }

        fn parsed_json(&self) -> Vec<Value> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, b)| serde_json::from_slice(b).unwrap())
                .collect()
        }
    }

    impl WorkerApi for MockApi {
        fn claim(
            &self,
            _req: &crate::types::ClaimTurnRequest,
        ) -> Result<Option<ClaimedTurn>, WorkerError> {
            Ok(None)
        }

        fn checkpoint(
            &self,
            attempt_id: &str,
            raw_body: &[u8],
        ) -> Result<CheckpointResponse, WorkerError> {
            let cur = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_inflight.fetch_max(cur, Ordering::SeqCst);
            let idx = {
                let mut calls = self.calls.lock().unwrap();
                let idx = calls.len();
                calls.push((attempt_id.to_owned(), raw_body.to_vec()));
                idx
            };
            let res = if let Some(ref h) = *self.handler.lock().unwrap() {
                h(attempt_id, raw_body, idx)
            } else {
                let v: Value = serde_json::from_slice(raw_body).unwrap();
                let seq = v["checkpoint_seq"].as_u64().unwrap_or(0);
                Ok(CheckpointResponse {
                    attempt_id: attempt_id.to_owned(),
                    last_checkpoint_seq: seq,
                    ..Default::default()
                })
            };
            self.inflight.fetch_sub(1, Ordering::SeqCst);
            res
        }
    }

    fn make_claimed(attempt_id: &str, session_id: &str) -> ClaimedTurn {
        ClaimedTurn {
            turn_id: "turn-1".into(),
            attempt_id: attempt_id.into(),
            conversation_address: "alice@local~acct-1".into(),
            workspace_id: "ws-1".into(),
            harness_binding: HarnessBinding {
                session_id: session_id.into(),
                harness: "codex".into(),
                worker_id: "chobits-codex".into(),
                permission: "workspace-write".into(),
            },
            ..Default::default()
        }
    }

    fn fast_opts() -> CheckpointerOptions {
        CheckpointerOptions {
            retry_base_delay: Duration::from_millis(5),
            retry_max_delay: Duration::from_millis(20),
            retry_timeout: Duration::from_millis(500),
        }
    }

    #[test]
    fn preflight_seq0_flush_sealed_retry_and_steers() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let transient_once = Arc::new(AtomicBool::new(true));
        let transient_flag = Arc::clone(&transient_once);

        api.set_handler(move |attempt_id, raw_body, _idx| {
            let v: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = v["checkpoint_seq"].as_u64().unwrap_or(0);
            if seq == 2 && transient_flag.swap(false, Ordering::SeqCst) {
                return Err(WorkerError::Transient("boom".into()));
            }
            let steers = if seq == 2 {
                vec![
                    TurnSteerDirective {
                        steer_seq: 2,
                        instruction: "second chobits-secret://AbCdEfGhIjKlMnOpQrStUvWxYz0123456789/PAT_TOKEN".into(),
                        ..Default::default()
                    },
                    TurnSteerDirective {
                        steer_seq: 1,
                        instruction: "first".into(),
                        ..Default::default()
                    },
                ]
            } else {
                vec![]
            };
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                last_checkpoint_seq: seq,
                steers,
                ..Default::default()
            })
        });

        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-1", "sess-0"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );

        // Buffer preflight frames and session id before enter_running().
        cp.bind_session("sess-1");
        cp.emit_frames(&["preflight-line".into()]);

        assert!(cp.enter_running().unwrap());
        assert_eq!(cp.acked_seq(), 1);
        assert_eq!(cp.current_session_id(), "sess-1");

        // Verify seq=0 went first with empty frames, then seq=1 flushed preflight data.
        let sent = api.parsed_json();
        assert_eq!(sent[0]["checkpoint_seq"], 0);
        assert_eq!(sent[0]["session_id"], "sess-0");
        assert_eq!(sent[0]["raw_frames"], serde_json::json!([]));
        assert_eq!(sent[1]["checkpoint_seq"], 1);
        assert_eq!(sent[1]["session_id"], "sess-1");
        assert_eq!(sent[1]["raw_frames"], serde_json::json!(["preflight-line"]));

        // Queue seq=2 data; first attempt fails transiently, second must resend EXACT bytes.
        cp.emit_frames(&["line-a".into()]);
        cp.checkpoint_loop_tick().unwrap(); // transient failure -> sealed
        cp.emit_frames(&["line-b".into()]); // must NOT mutate sealed payload
        cp.checkpoint_loop_tick().unwrap(); // retries exact sealed bytes & succeeds

        let raw_calls = api.recorded();
        assert_eq!(raw_calls[2].1, raw_calls[3].1);
        let v2: Value = serde_json::from_slice(&raw_calls[2].1).unwrap();
        assert_eq!(v2["checkpoint_seq"], 2);
        assert_eq!(v2["raw_frames"], serde_json::json!(["line-a"]));

        // Steers must be ordered ascending by steer_seq.
        let s1 = cp.poll_control(None).unwrap();
        let s2 = cp.poll_control(None).unwrap();
        assert_eq!(s1.kind, ControlKind::Steer);
        assert_eq!(s1.steer_seq, 1);
        assert_eq!(s1.instruction, "first");
        assert_eq!(s2.steer_seq, 2);
        assert_eq!(s2.instruction, "second $PAT_TOKEN");
        assert!(!s2.instruction.contains("chobits-secret://"));
        assert!(!s2.instruction.contains("/fed/v1/secret-leases/"));
        assert!(cp.poll_control(None).is_none());

        // Ack steer and finish terminal commit (drains "line-b" first or includes it).
        cp.ack_steer(2);
        let binding = cp.current_binding("");
        let resp = cp
            .commit_terminal(TurnState::Completed, binding, "done", "ok", None)
            .unwrap()
            .unwrap();
        assert_eq!(resp.last_checkpoint_seq, 3);
        let final_v = api.parsed_json().pop().unwrap();
        assert_eq!(final_v["state"], "completed");
        assert_eq!(final_v["acked_steer_seq"], 2);
        assert_eq!(final_v["raw_frames"], serde_json::json!(["line-b"]));
        assert_eq!(api.max_inflight.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn four_mib_drain_and_oversized_final_text_diagnostic() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-4m", ""),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        assert!(cp.enter_running().unwrap());

        // Queue > 64 frames so terminal commit must drain running batches first.
        let frames: Vec<String> = (0..70).map(|i| format!("frame-{i}")).collect();
        cp.emit_frames(&frames);

        // Oversized final_text (> 4 MiB) must turn into diagnostic failed checkpoint.
        let huge = "x".repeat(MAX_CHECKPOINT_BODY_BYTES + 1024);
        let binding = cp.current_binding("");
        cp.commit_terminal(TurnState::Completed, binding, &huge, "ignored", None)
            .unwrap();

        let sent = api.parsed_json();
        assert!(sent.len() >= 3); // seq=0, at least one drain batch, terminal failed
        assert_eq!(sent[1]["state"], "running");
        assert_eq!(sent[1]["raw_frames"].as_array().unwrap().len(), MAX_CHECKPOINT_BATCH_LINES);
        let last = sent.last().unwrap();
        assert_eq!(last["state"], "failed");
        assert_eq!(last["final_text"], "");
        assert_eq!(
            last["summary"].as_str().unwrap(),
            "Turn final_text exceeded 4 MiB. Summarize the result and link local edits. Attach a file only when a copy is needed."
        );
        for (_, body) in api.recorded() {
            assert!(body.len() <= MAX_CHECKPOINT_BODY_BYTES);
        }
    }

    #[test]
    fn commit_terminal_invokes_abort_on_retry_exhausted() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_cb = Arc::clone(&aborted);
        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-term-exhaust", ""),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        cp.set_abort_handler(Some(Arc::new(move || {
            aborted_cb.store(true, Ordering::SeqCst);
        })));
        assert!(cp.enter_running().unwrap());

        // Force all subsequent checkpoint attempts to fail transiently until retry budget exhausts.
        api.set_handler(|_attempt_id, _raw_body, _idx| {
            Err(WorkerError::Transient("503 unavailable".into()))
        });

        let binding = cp.current_binding("");
        let res = cp
            .commit_terminal(
                TurnState::Completed,
                binding,
                "done",
                "ok",
                Some(Duration::from_millis(60)),
            )
            .unwrap();
        assert!(res.is_none());
        assert!(aborted.load(Ordering::SeqCst));
    }

    #[test]
    fn sixteen_mib_backpressure_blocks_until_drained() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let cp = Arc::new(AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-bp", ""),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        ));
        assert!(cp.enter_running().unwrap());

        let chunk = "a".repeat(MAX_FRAME_LINE_BYTES);
        let count = MAX_PENDING_FRAME_BYTES / MAX_FRAME_LINE_BYTES;
        let full_batch: Vec<String> = (0..count).map(|_| chunk.clone()).collect();
        cp.emit_frames(&full_batch);

        let finished = Arc::new(AtomicBool::new(false));
        let cp_prod = Arc::clone(&cp);
        let fin_prod = Arc::clone(&finished);
        let one_more = chunk;
        let t = thread::spawn(move || {
            cp_prod.emit_frames(&[one_more]);
            fin_prod.store(true, Ordering::SeqCst);
        });

        thread::sleep(Duration::from_millis(60));
        assert!(!finished.load(Ordering::SeqCst));

        // Drain one batch to unblock producer.
        cp.checkpoint_loop_tick().unwrap();
        t.join().unwrap();
        assert!(finished.load(Ordering::SeqCst));
    }

    #[test]
    fn redeemed_secrets_are_scrubbed_before_sealing_checkpoints() {
        let api = MockApi::new();
        let cp = AttemptCheckpointer::new(
            WorkerConfig::test_default("codex", "http://127.0.0.1:8787"),
            api.clone(), make_claimed("att-secret", ""), "workspace-write".into(),
            false, true, None, None, fast_opts(),
        );
        assert!(cp.enter_running().unwrap());
        let value = "example-sensitive-value";
        cp.redactor.register(value);
        cp.emit_frames(&[format!("tool printed {value}")]);
        cp.emit_status_event(make_status_event(None, "tool", "done", value, value, None, None));
        cp.commit_terminal(TurnState::Completed, cp.current_binding(""), value, value, None).unwrap();
        let wire = serde_json::to_string(&api.parsed_json()).unwrap();
        assert!(!wire.contains(value));
        assert!(wire.matches("[REDACTED]").count() >= 4);
        assert!(!format!("{:?}", cp.redactor).contains(value));
    }

    #[test]
    fn status_event_coalescing_preserves_running_to_done() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-status", ""),
            "read-only".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        assert!(cp.enter_running().unwrap());

        cp.emit_status_event(make_status_event(
            Some("tool-1"),
            "tool",
            "running",
            "bash",
            "step 1",
            None,
            None,
        ));
        cp.emit_status_event(make_status_event(
            Some("tool-1"),
            "tool",
            "running",
            "bash",
            "step 2",
            None,
            None,
        ));
        cp.emit_status_event(make_status_event(
            Some("tool-1"),
            "tool",
            "done",
            "bash",
            "finished",
            None,
            Some(12),
        ));

        let binding = cp.current_binding("");
        cp.commit_terminal(TurnState::Completed, binding, "ok", "ok", None)
            .unwrap();

        let last = api.parsed_json().pop().unwrap();
        let events = last["status_events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["status"], "running");
        assert_eq!(events[0]["detail"], "step 2");
        assert_eq!(events[1]["status"], "done");
        assert_eq!(events[1]["durationMs"], 12);
    }

    #[test]
    fn four_xx_aborts_and_session_lost_requires_seq0() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_cb = Arc::clone(&aborted);
        api.set_handler(|_att, raw, _idx| {
            let v: Value = serde_json::from_slice(raw).unwrap();
            if v["checkpoint_seq"] == 1 {
                return Err(WorkerError::LeaseTerminated("gone".into()));
            }
            Ok(CheckpointResponse {
                last_checkpoint_seq: 0,
                ..Default::default()
            })
        });

        let cp = AttemptCheckpointer::new(
            cfg.clone(),
            api,
            make_claimed("att-409", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        cp.set_abort_handler(Some(Arc::new(move || {
            aborted_cb.store(true, Ordering::SeqCst);
        })));
        assert!(cp.enter_running().unwrap());
        cp.emit_frames(&["boom".into()]);
        cp.checkpoint_loop_tick().unwrap();
        assert!(aborted.load(Ordering::SeqCst));

        // session_lost succeeds at seq=0 and refuses after seq>0.
        let api2 = MockApi::new();
        let cp2 = AttemptCheckpointer::new(
            cfg,
            api2.clone(),
            make_claimed("att-sl", "sess-lost"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        assert!(cp2.enter_running().unwrap());
        let sl = cp2
            .commit_session_lost("sess-lost", "missing", None)
            .unwrap()
            .unwrap();
        assert_eq!(sl.last_checkpoint_seq, 1);
        let sent = api2.parsed_json();
        assert_eq!(sent[1]["state"], "session_lost");
        assert_eq!(sent[1]["lost_session_id"], "sess-lost");
    }

    #[test]
    fn shutdown_abort_skips_failed_when_unstarted_and_commits_when_running() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api_unstarted = MockApi::new();
        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_cb = Arc::clone(&aborted);
        let cp_unstarted = AttemptCheckpointer::new(
            cfg.clone(),
            api_unstarted.clone(),
            make_claimed("att-u", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        cp_unstarted.set_abort_handler(Some(Arc::new(move || {
            aborted_cb.store(true, Ordering::SeqCst);
        })));
        cp_unstarted.shutdown_abort();
        assert!(cp_unstarted.shutting_down_unstarted());
        assert!(aborted.load(Ordering::SeqCst));
        assert!(api_unstarted.recorded().is_empty());

        let api_running = MockApi::new();
        let cp_running = AttemptCheckpointer::new(
            cfg,
            api_running.clone(),
            make_claimed("att-r", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        assert!(cp_running.enter_running().unwrap());
        cp_running.shutdown_abort();
        let last = api_running.parsed_json().pop().unwrap();
        assert_eq!(last["state"], "failed");
        assert_eq!(last["summary"], "Worker shutting down");
    }

    #[test]
    fn preserve_session_pins_claimed_binding() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-btw", "sess-main"),
            "read-only".into(),
            true,
            true,
            None,
            None,
            fast_opts(),
        );
        cp.bind_session("sess-ephemeral");
        assert_eq!(cp.current_session_id(), "sess-main");
        assert_eq!(cp.current_binding("sess-other").session_id, "sess-main");
        assert_eq!(
            cp.current_binding("sess-other").permission,
            "workspace-write"
        );
        assert!(cp.enter_running().unwrap());
        let bad = HarnessBinding {
            session_id: "sess-ephemeral".into(),
            harness: "codex".into(),
            worker_id: "chobits-codex".into(),
            permission: "read-only".into(),
        };
        cp.commit_terminal(TurnState::Completed, bad, "answer", "ok", None)
            .unwrap();
        let last = api.parsed_json().pop().unwrap();
        assert_eq!(last["harness_binding"]["session_id"], "sess-main");
        assert_eq!(last["harness_binding"]["permission"], "workspace-write");
    }

    #[test]
    fn auth_fatal_on_enter_running_sets_terminated_and_skips_commit_terminal() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        api.set_handler(|_att, _raw, _idx| Err(WorkerError::AuthFatal("bad token".into())));

        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_cb = Arc::clone(&aborted);
        let fatal_seen = Arc::new(Mutex::new(None::<String>));
        let fatal_cb_slot = Arc::clone(&fatal_seen);

        let cp = AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-401", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            Some(Arc::new(move |msg: &str| {
                *fatal_cb_slot.lock().unwrap() = Some(msg.to_owned());
            })),
            fast_opts(),
        );
        cp.set_abort_handler(Some(Arc::new(move || {
            aborted_cb.store(true, Ordering::SeqCst);
        })));

        let err = cp.enter_running().unwrap_err();
        assert!(matches!(err, WorkerError::AuthFatal(ref m) if m.contains("bad token")));
        assert!(aborted.load(Ordering::SeqCst));
        assert_eq!(fatal_seen.lock().unwrap().as_deref(), Some("bad token"));
        assert_eq!(cp.take_auth_fatal().as_deref(), Some("bad token"));
        assert!(cp.take_auth_fatal().is_none());

        // Subsequent commit_terminal must be a no-op and send zero additional HTTP calls.
        let binding = cp.current_binding("");
        assert!(
            cp.commit_terminal(TurnState::Failed, binding, "", "should skip", None)
                .unwrap()
                .is_none()
        );
        assert_eq!(api.recorded().len(), 1);
    }

    #[test]
    fn tick_after_commit_terminal_does_not_emit_conflicting_checkpoint() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);

        api.set_handler(move |attempt_id, raw_body, _idx| {
            let v: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = v["checkpoint_seq"].as_u64().unwrap_or(0);
            if v["state"] == "completed" {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2));
            }
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                last_checkpoint_seq: seq,
                ..Default::default()
            })
        });

        let aborted = Arc::new(AtomicBool::new(false));
        let aborted_cb = Arc::clone(&aborted);
        let cp = Arc::new(AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-race", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        ));
        cp.set_abort_handler(Some(Arc::new(move || {
            aborted_cb.store(true, Ordering::SeqCst);
        })));
        assert!(cp.enter_running().unwrap());

        let cp_commit = Arc::clone(&cp);
        let binding = cp.current_binding("");
        let commit_thread = thread::spawn(move || {
            cp_commit
                .commit_terminal(TurnState::Completed, binding, "done", "ok", None)
                .unwrap()
        });

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // Race a periodic tick flush while commit_terminal holds http_inflight_mu.
        let cp_tick = Arc::clone(&cp);
        let tick_thread = thread::spawn(move || {
            let res = cp_tick.flush_sealed_data_checkpoint(false, None).unwrap();
            assert_eq!(res, TickOutcome::Ok);
        });

        thread::sleep(Duration::from_millis(25));
        release_tx.send(()).unwrap();

        tick_thread.join().unwrap();
        assert!(commit_thread.join().unwrap().is_some());

        // Calling checkpoint_loop_tick after commit_terminal must also be a no-op.
        cp.checkpoint_loop_tick().unwrap();

        assert!(!aborted.load(Ordering::SeqCst));
        let sent = api.parsed_json();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["state"], "running");
        assert_eq!(sent[0]["checkpoint_seq"], 0);
        assert_eq!(sent[1]["state"], "completed");
        assert_eq!(sent[1]["checkpoint_seq"], 1);
    }

    #[test]
    fn empty_checkpoint_response_does_not_rewind_acked_seq() {
        use crate::client::WorkerClient;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // Verify WorkerClient::checkpoint rejects HTTP 204 and empty/whitespace 200 bodies.
        for raw_response in [
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n \n\t",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                stream.write_all(raw_response.as_bytes()).unwrap();
                stream.flush().unwrap();
            });
            let client = WorkerClient::new(format!("http://{addr}"), None, 5).unwrap();
            let err = client.checkpoint("att-empty", b"{}").unwrap_err();
            server.join().unwrap();
            assert!(
                matches!(err, WorkerError::Transient(ref m) if m.contains("empty response body")),
                "unexpected error for empty response: {err:?}"
            );
        }

        // Verify checkpointer also never rewinds acked_seq on a stale/zero response.
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        api.set_handler(|attempt_id, raw_body, idx| {
            let v: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = if idx == 2 {
                0
            } else {
                v["checkpoint_seq"].as_u64().unwrap_or(0)
            };
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                last_checkpoint_seq: seq,
                ..Default::default()
            })
        });
        let cp = AttemptCheckpointer::new(
            cfg,
            api,
            make_claimed("att-no-rewind", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            fast_opts(),
        );
        assert!(cp.enter_running().unwrap()); // idx=0, seq=0
        cp.emit_frames(&["line-1".into()]);
        cp.checkpoint_loop_tick().unwrap(); // idx=1, seq=1
        assert_eq!(cp.acked_seq(), 1);
        cp.emit_frames(&["line-2".into()]);
        cp.checkpoint_loop_tick().unwrap(); // idx=2, server erroneously returns 0
        assert_eq!(cp.acked_seq(), 1);
    }

    #[test]
    fn enter_running_retry_exits_early_on_terminated() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let api = MockApi::new();
        api.set_handler(|_att, _raw, _idx| Err(WorkerError::Transient("network down".into())));

        let opts = CheckpointerOptions {
            retry_base_delay: Duration::from_secs(5),
            retry_max_delay: Duration::from_secs(5),
            retry_timeout: Duration::from_secs(15),
        };
        let cp = Arc::new(AttemptCheckpointer::new(
            cfg,
            api.clone(),
            make_claimed("att-early", "sess-1"),
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            opts,
        ));
        let cp_abort = Arc::clone(&cp);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cp_abort.shutdown_abort();
        });
        let start = Instant::now();
        assert!(!cp.enter_running().unwrap());
        let elapsed = start.elapsed();
        t.join().unwrap();
        assert!(elapsed < Duration::from_secs(2));
        assert_eq!(api.recorded().len(), 1);
    }

    #[test]
    fn auto_steer_with_input_snapshot_renders_normal_turn_prompt() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let base_claimed = make_claimed("att-auto-steer", "sess-existing");
        let mut steer_snap = base_claimed.input_snapshot.clone();
        steer_snap.from = "bob@site-a~11111111-1111-4111-8111-111111111111".to_owned();
        steer_snap.payload.text = "@codex Please include this update too.".to_owned();
        steer_snap.payload.metadata = serde_json::json!({
            "thread_iid": 7,
            "thread_title": "Auto steer thread",
            "post_seq": 5,
            "in_reply_to": 4,
            "wake_mode": "thread_wake",
            "permission": "workspace-write"
        });
        steer_snap.thread_context = vec![crate::types::ThreadContextPost {
            seq: 4,
            author: "bob@site-a~11111111-1111-4111-8111-111111111111".to_owned(),
            in_reply_to: Some(1),
            body: "Intermediate context post.".to_owned(),
            fused_source_seqs: vec![],
            attachments: vec![],
            created_at: "2026-12-29T12:00:00Z".to_owned(),
            ..Default::default()
        }];
        let mut expected_claimed = base_claimed.clone();
        expected_claimed.input_snapshot = steer_snap.clone();
        let expected_prompt = crate::prompt::build_turn_prompt(&cfg.server_url, &expected_claimed);

        let api = MockApi::new();
        let cp = AttemptCheckpointer::new(
            cfg,
            api,
            base_claimed,
            "workspace-write".into(),
            false,
            true,
            None,
            None,
            CheckpointerOptions::default(),
        );
        let resp = CheckpointResponse {
            attempt_id: "att-auto-steer".to_owned(),
            last_checkpoint_seq: 1,
            steers: vec![
                TurnSteerDirective {
                    steer_seq: 1,
                    id: "s-auto".to_owned(),
                    post_seq: 5,
                    instruction: steer_snap.payload.text.clone(),
                    requested_by: steer_snap.from.clone(),
                    created_at: "2026-12-29T12:00:01Z".to_owned(),
                    input_snapshot: Some(steer_snap),
                },
                TurnSteerDirective {
                    steer_seq: 2,
                    id: "s-manual".to_owned(),
                    post_seq: 6,
                    instruction: "Manual raw note".to_owned(),
                    requested_by: "alice@site-a".to_owned(),
                    created_at: "2026-12-29T12:00:02Z".to_owned(),
                    input_snapshot: None,
                },
            ],
            ..Default::default()
        };
        {
            let mut st = lock_unpoisoned(&cp.state_mu);
            cp.apply_ack_steers_locked(&mut st, &resp);
        }
        let ev1 = cp.poll_control(None).expect("expected auto-steer event");
        assert_eq!(ev1.kind, ControlKind::Steer);
        assert_eq!(ev1.steer_seq, 1);
        assert_eq!(ev1.instruction, expected_prompt);
        assert!(ev1.instruction.contains("<context>"));
        assert!(ev1.instruction.contains("<thread_history"));
        assert!(ev1.instruction.contains("Intermediate context post."));
        assert!(ev1.instruction.contains("<message seq=\"5\""));

        let ev2 = cp.poll_control(None).expect("expected manual steer event");
        assert_eq!(ev2.kind, ControlKind::Steer);
        assert_eq!(ev2.steer_seq, 2);
        assert_eq!(ev2.instruction, "Manual raw note");
    }

    #[test]
    fn oversized_json_frame_is_compacted_valid_json_with_untruncated_bytes() {
        let big = "a".repeat(300_000);
        let raw = serde_json::json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "id": "cmd-big",
                    "type": "commandExecution",
                    "command": ["cat", "huge.log"],
                    "aggregatedOutput": big
                }
            }
        })
        .to_string();
        assert!(raw.len() > MAX_FRAME_LINE_BYTES);

        let compacted = compact_oversized_json_frame(&raw, MAX_FRAME_LINE_BYTES);
        assert!(compacted.len() <= MAX_FRAME_LINE_BYTES);
        let parsed: serde_json::Value =
            serde_json::from_str(&compacted).expect("compacted frame must remain valid JSON");
        let item = &parsed["params"]["item"];
        assert_eq!(item["untruncated_bytes"], 300_000);
        assert!(item["aggregatedOutput"].as_str().unwrap().len() <= COMPACT_OVERSIZED_FIELD_BYTES);
    }
}
