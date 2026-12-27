//! Turn execution context, `/btw` wrapper, single-attempt runner, preflight, and claim loop.

use crate::account_pool::{
    AccountControlOptions, InspectedSlotAuth, sha256_hex, spawn_account_control_loop,
    wipe_dir_contents_safe,
};
use crate::checkpoint::{
    AbortCallback, AttemptCheckpointer, CheckpointerOptions, FatalCallback, SteerSecretSink,
};
use crate::client::WorkerApi;
use crate::config::{
    WorkerConfig, resolve_accounts_root, resolve_effective_permission, resolve_turn_workspace,
    resolve_workspaces_root,
};
use crate::prompt::{BtwRequest, build_btw_prompt, build_turn_prompt, parse_btw_request};
use crate::pty::{PtySession, ScreenSnapshot};
use crate::sandbox::{
    ProcessSpawner, build_sandboxed_command_for_slot_with_bridge, get_default_spawner,
    scrub_child_environment,
};
use crate::types::{
    BatchBalanceReportRequest, CheckpointResponse, ClaimTurnRequest, ClaimedTurn, ControlEvent,
    DEFAULT_WAIT_MS, EXIT_PREFLIGHT_FAILED, HarnessBinding, HarnessModelSpec, ParsedAddress,
    SHUTDOWN_TERMINAL_TIMEOUT_SECS, SlotBalanceReport, TurnResult, TurnState,
    WorkerError, WorkerRunUsage, WorkerStatusEvent, parse_address,
};
use serde_json::Value;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

/// Harness execution adapter contract (`worker-spec.md` §7.1).
pub trait HarnessAdapter: Send + Sync {
    fn harness_name(&self) -> &str;

    fn supports_steer(&self) -> bool {
        false
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
    }

    fn check_launch_preflight(&self) -> Result<(), WorkerError> {
        Ok(())
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult;

    fn execute_btw(&self, ctx: &TurnContext, _btw: &BtwRequest) -> TurnResult {
        self.execute_turn(&ctx.as_btw_fallback())
    }

    fn abort_execution(&self);

    fn shutdown(&self) {}

    /// Build the fixed interactive CLI login command and extra environment for a staging slot home.
    fn build_login_command(
        &self,
        _slot_home: &Path,
    ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        Err(WorkerError::Config(format!(
            "Interactive CLI login is not implemented for harness '{}'",
            self.harness_name()
        )))
    }

    /// Perform non-interactive API-key authentication inside `slot_home` without spawning a PTY.
    fn authenticate_with_api_key(
        &self,
        _slot_home: &Path,
        _api_key: &str,
        _provider: Option<&str>,
    ) -> Result<(), WorkerError> {
        Err(WorkerError::Config(format!(
            "Direct API-key authentication is not supported for harness '{}'; use Browser OAuth",
            self.harness_name()
        )))
    }

    /// Verify credentials inside `slot_home` and return a blinded fingerprint + initial balance.
    fn verify_and_inspect_slot(
        &self,
        _slot_home: &Path,
        slot_id: &str,
    ) -> Result<InspectedSlotAuth, WorkerError> {
        Ok(InspectedSlotAuth {
            account_fingerprint: sha256_hex(&format!("{}:{slot_id}", self.harness_name())),
            suggested_label: None,
            balance: SlotBalanceReport::unmeasured_ready(slot_id),
        })
    }

    /// Discover live models and per-model reasoning efforts supported by this harness.
    fn discover_models(&self, _slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        Vec::new()
    }

    /// Wipe credential files from `slot_home` upon logout.
    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    /// Evict pooled warm processes and abort active attempts bound to `slot_id`.
    fn on_slot_logged_out(&self, _slot_id: &str) {}

    /// Inspect an `alacritty_terminal` [`ScreenSnapshot`] during interactive PTY login to
    /// auto-advance TUI prompts via `pty` or abort early with a sanitized error message.
    fn on_login_screen_snapshot(
        &self,
        _snap: &ScreenSnapshot,
        _pty: &PtySession,
        _code_submitted: bool,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Execution context passed to `HarnessAdapter::execute_turn` and `execute_btw`.
#[derive(Clone)]
pub struct TurnContext {
    pub config: WorkerConfig,
    pub claimed: ClaimedTurn,
    pub working_dir: PathBuf,
    pub effective_permission: String,
    pub turn_id: String,
    pub attempt_id: String,
    pub conversation_address: String,
    pub parsed_address: ParsedAddress,
    pub worker_id: String,
    pub server_url: String,
    pub agent_token: String,
    pub harness: String,
    pub account_slot_id: Option<String>,
    checkpointer: Arc<AttemptCheckpointer>,
    spawner: &'static ProcessSpawner,
    btw: Option<BtwRequest>,
    is_btw_fallback: bool,
}

impl TurnContext {
    pub fn new(
        config: WorkerConfig,
        claimed: ClaimedTurn,
        checkpointer: Arc<AttemptCheckpointer>,
        working_dir: PathBuf,
        effective_permission: String,
        btw: Option<BtwRequest>,
    ) -> Result<Self, WorkerError> {
        let parsed_address = parse_address(&claimed.conversation_address)?;
        let turn_id = claimed.turn_id.clone();
        let attempt_id = claimed.attempt_id.clone();
        let conversation_address = claimed.conversation_address.clone();
        let worker_id = config.worker_id.clone();
        let server_url = config.server_url.clone();
        let agent_token = claimed.agent_token.clone();
        let harness = if claimed.harness_binding.harness.is_empty() {
            config.harness_name.clone()
        } else {
            claimed.harness_binding.harness.clone()
        };
        let account_slot_id = claimed
            .account_slot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Ok(Self {
            config,
            claimed,
            working_dir,
            effective_permission,
            turn_id,
            attempt_id,
            conversation_address,
            parsed_address,
            worker_id,
            server_url,
            agent_token,
            harness,
            account_slot_id,
            checkpointer,
            spawner: get_default_spawner(),
            btw,
            is_btw_fallback: false,
        })
    }

    /// Build a stateless read-only fallback context for adapters without native `execute_btw`.
    pub fn as_btw_fallback(&self) -> Self {
        let mut fallback = self.clone();
        fallback.effective_permission = "read-only".to_owned();
        fallback.is_btw_fallback = true;
        fallback
    }

    pub fn is_btw_fallback(&self) -> bool {
        self.is_btw_fallback
    }

    pub fn bound_session_id(&self) -> String {
        if self.is_btw_fallback {
            return String::new();
        }
        self.checkpointer.current_session_id()
    }

    pub fn btw_request(&self) -> Option<&BtwRequest> {
        self.btw.as_ref()
    }

    pub fn is_btw(&self) -> bool {
        self.btw.is_some() || self.is_btw_fallback
    }

    pub fn build_prompt(&self) -> String {
        if self.is_btw_fallback {
            self.build_btw_prompt()
        } else {
            build_turn_prompt(&self.server_url, &self.claimed)
        }
    }

    pub fn build_btw_prompt(&self) -> String {
        build_btw_prompt(&self.server_url, &self.claimed, self.btw.as_ref())
    }

    pub fn model_hint(&self) -> Option<String> {
        self.claimed
            .input_snapshot
            .payload
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    pub fn reasoning_effort_hint(&self) -> Option<String> {
        let payload = &self.claimed.input_snapshot.payload;
        if let Some(meta) = payload.metadata_map() {
            for key in ["reasoning_effort", "effort"] {
                if let Some(s) = meta
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_owned());
                }
            }
        }
        None
    }

    pub fn poll_control(&self, timeout: Option<Duration>) -> Option<ControlEvent> {
        self.checkpointer.poll_control(timeout)
    }

    pub fn ack_steer(&self, steer_seq: u64) {
        self.checkpointer.ack_steer(steer_seq);
    }

    pub fn enter_running(&self) -> Result<bool, WorkerError> {
        self.checkpointer.enter_running()
    }

    pub fn bind_session(&self, session_id: &str) {
        if self.is_btw_fallback {
            return;
        }
        self.checkpointer.bind_session(session_id);
    }

    pub fn emit_frames(&self, lines: &[String]) {
        self.checkpointer.emit_frames(lines);
    }

    pub fn emit_status_event(&self, event: WorkerStatusEvent) {
        self.checkpointer.emit_status_event(event);
    }

    pub fn report_usage(&self, usage: WorkerRunUsage) {
        self.checkpointer.report_usage(usage);
    }

    pub fn set_abort_handler(&self, cb: Option<AbortCallback>) {
        self.checkpointer.set_abort_handler(cb);
    }

    pub fn set_steer_secret_sink(&self, sink: Option<SteerSecretSink>) {
        self.checkpointer.set_steer_secret_sink(sink);
    }

    pub fn make_binding(&self, session_id_override: &str) -> HarnessBinding {
        if self.is_btw_fallback {
            self.checkpointer.current_binding("")
        } else {
            self.checkpointer.current_binding(session_id_override)
        }
    }

    pub fn scrubbed_env(&self) -> HashMap<String, String> {
        scrub_child_environment(None)
    }

    pub fn build_sandboxed_command(&self, cmd: &[String]) -> Result<Vec<String>, WorkerError> {
        self.build_sandboxed_command_for_slot(cmd, None)
    }

    pub fn build_sandboxed_command_for_slot(
        &self,
        cmd: &[String],
        active_slot_home: Option<&Path>,
    ) -> Result<Vec<String>, WorkerError> {
        self.build_sandboxed_command_for_slot_with_bridge(cmd, active_slot_home, None)
    }

    pub fn build_sandboxed_command_for_slot_with_bridge(
        &self,
        cmd: &[String],
        active_slot_home: Option<&Path>,
        agent_bridge_dir: Option<&Path>,
    ) -> Result<Vec<String>, WorkerError> {
        let perm = if self.is_btw_fallback {
            "read-only"
        } else {
            self.effective_permission.as_str()
        };
        let ws_root = resolve_workspaces_root(&self.config);
        let accounts_root = resolve_accounts_root(&self.config);
        let state_dir = self.config.state_dir.as_deref().map(Path::new);
        build_sandboxed_command_for_slot_with_bridge(
            cmd,
            perm,
            &self.working_dir,
            &ws_root,
            state_dir,
            Some(&accounts_root),
            active_slot_home,
            agent_bridge_dir,
            self.config.bwrap_bin.as_deref(),
            &self.config.sandbox_mask_paths,
            &self.config.harness_state_dirs,
            Some(&self.config.working_dir),
        )
    }

    /// Best-effort report of a single slot's live balance / health back to the site server.
    pub fn report_slot_balance(&self, report: SlotBalanceReport) {
        let req = BatchBalanceReportRequest {
            harness: self.harness.clone(),
            reports: vec![report],
        };
        let _ = self.checkpointer.api().report_slot_balances(&req);
    }

    pub fn spawner(&self) -> &'static ProcessSpawner {
        self.spawner
    }
}

/// Wraps any `HarnessAdapter` to route `/btw` side requests without mutating session state.
pub struct BtwWorkerWrapper<A: HarnessAdapter>(pub A);

impl<A: HarnessAdapter> HarnessAdapter for BtwWorkerWrapper<A> {
    fn harness_name(&self) -> &str {
        self.0.harness_name()
    }

    fn supports_steer(&self) -> bool {
        self.0.supports_steer()
    }

    fn supports_per_attempt_abort(&self) -> bool {
        self.0.supports_per_attempt_abort()
    }

    fn check_launch_preflight(&self) -> Result<(), WorkerError> {
        self.0.check_launch_preflight()
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
        let Some(btw) = ctx.btw_request().cloned() else {
            return self.0.execute_turn(ctx);
        };
        let res = self.0.execute_btw(ctx, &btw);
        let pinned_binding = ctx.make_binding("");
        let (state, summary) = if res.state == TurnState::SessionLost {
            let msg = if res.summary.is_empty() {
                "BTW side request failed (session unavailable; main session preserved)".to_owned()
            } else {
                res.summary
            };
            (TurnState::Failed, msg)
        } else {
            (res.state, res.summary)
        };
        TurnResult {
            state,
            final_text: res.final_text,
            summary,
            harness_binding: pinned_binding,
        }
    }

    fn execute_btw(&self, ctx: &TurnContext, btw: &BtwRequest) -> TurnResult {
        let res = self.0.execute_btw(ctx, btw);
        let pinned_binding = ctx.make_binding("");
        let (state, summary) = if res.state == TurnState::SessionLost {
            let msg = if res.summary.is_empty() {
                "BTW side request failed (session unavailable; main session preserved)".to_owned()
            } else {
                res.summary
            };
            (TurnState::Failed, msg)
        } else {
            (res.state, res.summary)
        };
        TurnResult {
            state,
            final_text: res.final_text,
            summary,
            harness_binding: pinned_binding,
        }
    }

    fn abort_execution(&self) {
        self.0.abort_execution();
    }

    fn shutdown(&self) {
        self.0.shutdown();
    }

    fn build_login_command(
        &self,
        slot_home: &Path,
    ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        self.0.build_login_command(slot_home)
    }

    fn authenticate_with_api_key(
        &self,
        slot_home: &Path,
        api_key: &str,
        provider: Option<&str>,
    ) -> Result<(), WorkerError> {
        self.0
            .authenticate_with_api_key(slot_home, api_key, provider)
    }

    fn verify_and_inspect_slot(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> Result<InspectedSlotAuth, WorkerError> {
        self.0.verify_and_inspect_slot(slot_home, slot_id)
    }

    fn discover_models(&self, slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        self.0.discover_models(slot_home)
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        self.0.wipe_slot_credentials(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
        self.0.on_slot_logged_out(slot_id);
    }

    fn on_login_screen_snapshot(
        &self,
        snap: &ScreenSnapshot,
        pty: &PtySession,
        code_submitted: bool,
    ) -> Result<(), String> {
        self.0.on_login_screen_snapshot(snap, pty, code_submitted)
    }
}

/// Options controlling `worker_claim_loop`.
#[derive(Clone)]
pub struct ClaimLoopOptions {
    pub wait_ms: u64,
    pub max_iterations: Option<usize>,
    pub install_signal_handlers: bool,
    pub shutdown_flag: Option<Arc<AtomicBool>>,
    pub tick_interval: Duration,
    pub checkpointer_options: CheckpointerOptions,
    pub enable_account_control: bool,
    pub account_control_options: AccountControlOptions,
}

impl Default for ClaimLoopOptions {
    fn default() -> Self {
        Self {
            wait_ms: DEFAULT_WAIT_MS,
            max_iterations: None,
            install_signal_handlers: true,
            shutdown_flag: None,
            tick_interval: Duration::from_millis(100),
            checkpointer_options: CheckpointerOptions::default(),
            enable_account_control: true,
            account_control_options: AccountControlOptions::default(),
        }
    }
}

struct AttemptHandle {
    attempt_id: String,
    identity: (String, String),
    checkpointer: Mutex<Option<Arc<AttemptCheckpointer>>>,
    done_mu: Mutex<bool>,
    done_cond: Condvar,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AttemptHandle {
    fn new(attempt_id: String, identity: (String, String)) -> Arc<Self> {
        Arc::new(Self {
            attempt_id,
            identity,
            checkpointer: Mutex::new(None),
            done_mu: Mutex::new(false),
            done_cond: Condvar::new(),
            thread: Mutex::new(None),
        })
    }

    fn mark_done(&self) {
        let mut done = lock_unpoisoned(&self.done_mu);
        *done = true;
        self.done_cond.notify_all();
    }

    fn wait_done_timeout(&self, timeout: Duration) -> bool {
        let done = lock_unpoisoned(&self.done_mu);
        if *done {
            return true;
        }
        let (guard, _) = self
            .done_cond
            .wait_timeout(done, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

struct Semaphore {
    mu: Mutex<usize>,
    cond: Condvar,
}

impl Semaphore {
    fn new(permits: usize) -> Self {
        Self {
            mu: Mutex::new(permits),
            cond: Condvar::new(),
        }
    }

    fn acquire_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut permits = lock_unpoisoned(&self.mu);
        loop {
            if *permits > 0 {
                *permits -= 1;
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, res) = self
                .cond
                .wait_timeout(permits, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            permits = guard;
            if *permits > 0 {
                *permits -= 1;
                return true;
            }
            if res.timed_out() {
                return false;
            }
        }
    }

    fn release(&self) {
        let mut permits = lock_unpoisoned(&self.mu);
        *permits += 1;
        self.cond.notify_one();
    }
}

fn sleep_interruptible(stop_flag: &AtomicBool, dur: Duration) {
    let deadline = Instant::now() + dur;
    while !stop_flag.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let slice = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(25));
        thread::sleep(slice);
    }
}

fn jitter_range(min_secs: f64, max_secs: f64) -> Duration {
    let u: f64 = rand::random();
    Duration::from_secs_f64(min_secs + u * (max_secs - min_secs))
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "adapter panicked".to_owned()
    }
}

/// Execute one `ClaimedTurn` with `AttemptCheckpointer`, background ticks, and terminal commit.
#[allow(clippy::too_many_arguments)]
pub fn execute_claimed_attempt<A, C>(
    config: &WorkerConfig,
    client: Arc<C>,
    claimed: ClaimedTurn,
    adapter: Arc<A>,
    on_fatal: Option<FatalCallback>,
    stop_flag: Option<Arc<AtomicBool>>,
    tick_interval: Duration,
    cp_opts: CheckpointerOptions,
) -> Result<Option<CheckpointResponse>, WorkerError>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    execute_claimed_attempt_with_handle(
        config,
        client,
        claimed,
        adapter,
        None,
        None,
        on_fatal,
        stop_flag,
        tick_interval,
        cp_opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_claimed_attempt_with_handle<A, C>(
    config: &WorkerConfig,
    client: Arc<C>,
    claimed: ClaimedTurn,
    adapter: Arc<A>,
    handle: Option<&Arc<AttemptHandle>>,
    active_mu: Option<&Mutex<ActiveState>>,
    on_fatal: Option<FatalCallback>,
    stop_flag: Option<Arc<AtomicBool>>,
    tick_interval: Duration,
    cp_opts: CheckpointerOptions,
) -> Result<Option<CheckpointResponse>, WorkerError>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    if let Some(flag) = &stop_flag
        && flag.load(Ordering::Acquire)
    {
        return Ok(None);
    }

    let btw_req = parse_btw_request(&claimed);
    let is_btw = btw_req.is_some();
    let effective_perm = resolve_effective_permission(config, &claimed)?;
    let working_dir = resolve_turn_workspace(config, &claimed)?;
    let claimed_sid = claimed.harness_binding.session_id.clone();
    let claimed_harness = claimed.harness_binding.harness.clone();

    let adapter_for_abort = Arc::clone(&adapter);
    let global_abort: AbortCallback = Arc::new(move || {
        adapter_for_abort.abort_execution();
    });

    let api: Arc<dyn WorkerApi> = client;
    let checkpointer = Arc::new(AttemptCheckpointer::new(
        config.clone(),
        api,
        claimed.clone(),
        effective_perm.clone(),
        is_btw,
        adapter.supports_per_attempt_abort(),
        Some(global_abort),
        on_fatal,
        cp_opts,
    ));

    if let Some(h) = handle {
        if let Some(mu) = active_mu {
            let _guard = lock_unpoisoned(mu);
            if let Some(flag) = &stop_flag
                && flag.load(Ordering::Acquire)
            {
                return Ok(None);
            }
            *lock_unpoisoned(&h.checkpointer) = Some(Arc::clone(&checkpointer));
        } else {
            if let Some(flag) = &stop_flag
                && flag.load(Ordering::Acquire)
            {
                return Ok(None);
            }
            *lock_unpoisoned(&h.checkpointer) = Some(Arc::clone(&checkpointer));
        }
    }

    let ctx = TurnContext::new(
        config.clone(),
        claimed,
        Arc::clone(&checkpointer),
        working_dir,
        effective_perm.clone(),
        btw_req,
    )?;

    let stop_ticks = Arc::new(AtomicBool::new(false));
    let tick_fatal: Arc<Mutex<Option<WorkerError>>> = Arc::new(Mutex::new(None));
    let cp_tick = Arc::clone(&checkpointer);
    let stop_ticks_bg = Arc::clone(&stop_ticks);
    let tick_fatal_bg = Arc::clone(&tick_fatal);
    let hb_half = Duration::from_millis((config.heartbeat_interval_ms / 2).max(20));
    let interval = tick_interval.min(hb_half);

    let tick_thread = thread::Builder::new()
        .name(format!(
            "chobits-ckpt-{}",
            checkpointer.attempt_id().chars().take(8).collect::<String>()
        ))
        .spawn(move || {
            while !stop_ticks_bg.load(Ordering::Acquire) {
                cp_tick.wait_wake(interval);
                if stop_ticks_bg.load(Ordering::Acquire) {
                    break;
                }
                if let Err(err) = cp_tick.checkpoint_loop_tick() {
                    if matches!(err, WorkerError::AuthFatal(_)) {
                        *lock_unpoisoned(&tick_fatal_bg) = Some(err);
                        return;
                    }
                    tracing::warn!(
                        attempt_id = %cp_tick.attempt_id(),
                        error = %err,
                        "checkpoint tick error"
                    );
                }
            }
        })
        .ok();

    let run_result = catch_unwind(AssertUnwindSafe(|| {
        if is_btw {
            if let Some(btw) = ctx.btw_request().cloned() {
                let res = adapter.execute_btw(&ctx, &btw);
                let pinned = ctx.make_binding("");
                let (state, summary) = if res.state == TurnState::SessionLost {
                    let msg = if res.summary.is_empty() {
                        "BTW side request failed (session unavailable; main session preserved)"
                            .to_owned()
                    } else {
                        res.summary
                    };
                    (TurnState::Failed, msg)
                } else {
                    (res.state, res.summary)
                };
                TurnResult {
                    state,
                    final_text: res.final_text,
                    summary,
                    harness_binding: pinned,
                }
            } else {
                adapter.execute_turn(&ctx)
            }
        } else {
            adapter.execute_turn(&ctx)
        }
    }));

    stop_ticks.store(true, Ordering::Release);
    checkpointer.wake_tick_loop();
    if let Some(t) = tick_thread {
        let _ = t.join();
    }

    if let Some(err) = lock_unpoisoned(&tick_fatal).take() {
        return Err(err);
    }
    if let Some(msg) = checkpointer.take_auth_fatal() {
        return Err(WorkerError::AuthFatal(msg));
    }
    if checkpointer.shutting_down_unstarted() {
        return Ok(None);
    }

    let finish_commit = |res: Result<Option<CheckpointResponse>, WorkerError>| {
        if let Some(msg) = checkpointer.take_auth_fatal() {
            return Err(WorkerError::AuthFatal(msg));
        }
        res
    };

    let result = match run_result {
        Ok(res) => res,
        Err(payload) => {
            let msg = panic_message(payload);
            return finish_commit(checkpointer.commit_terminal(
                TurnState::Failed,
                ctx.make_binding(""),
                "",
                &format!("Harness adapter error: {msg}"),
                None,
            ));
        }
    };

    if result.state == TurnState::SessionLost {
        if is_btw {
            let summary = if result.summary.is_empty() {
                "BTW side request failed (session unavailable; main session preserved)"
            } else {
                result.summary.as_str()
            };
            return finish_commit(checkpointer.commit_terminal(
                TurnState::Failed,
                checkpointer.current_binding(""),
                "",
                summary,
                None,
            ));
        }
        if !claimed_sid.is_empty() && checkpointer.acked_seq() == 0 {
            let summary = if result.summary.is_empty() {
                "Native session not found"
            } else {
                result.summary.as_str()
            };
            return finish_commit(checkpointer.commit_session_lost(&claimed_sid, summary, None));
        }
        let summary = if result.summary.is_empty() {
            "session_lost reported after checkpoint_seq > 0 or without claimed session"
        } else {
            result.summary.as_str()
        };
        return finish_commit(checkpointer.commit_terminal(
            TurnState::Failed,
            ctx.make_binding(&result.harness_binding.session_id),
            "",
            summary,
            None,
        ));
    }

    let binding = if is_btw {
        checkpointer.current_binding("")
    } else {
        let session_id = if result.harness_binding.session_id.is_empty() {
            checkpointer.current_session_id()
        } else {
            result.harness_binding.session_id
        };
        HarnessBinding {
            session_id,
            harness: if claimed_harness.is_empty() {
                config.harness_name.clone()
            } else {
                claimed_harness
            },
            worker_id: config.worker_id.clone(),
            permission: effective_perm,
        }
    };
    finish_commit(checkpointer.commit_terminal(
        result.state,
        binding,
        &result.final_text,
        &result.summary,
        None,
    ))
}

#[derive(Default)]
struct ActiveState {
    by_identity: HashMap<(String, String), Arc<AttemptHandle>>,
    handles: Vec<Arc<AttemptHandle>>,
}

struct AttemptCleanupGuard {
    active: Arc<Mutex<ActiveState>>,
    handle: Arc<AttemptHandle>,
    slots: Arc<Semaphore>,
}

impl Drop for AttemptCleanupGuard {
    fn drop(&mut self) {
        {
            let mut st = lock_unpoisoned(&self.active);
            if st
                .by_identity
                .get(&self.handle.identity)
                .is_some_and(|cur| Arc::ptr_eq(cur, &self.handle))
            {
                st.by_identity.remove(&self.handle.identity);
            }
            st.handles.retain(|h| !Arc::ptr_eq(h, &self.handle));
        }
        self.handle.mark_done();
        self.slots.release();
    }
}

/// Run the v2 `/claim` loop with UUIDv4 instance ID, concurrency fence, and clean shutdown.
pub fn worker_claim_loop<A, C>(
    config: &WorkerConfig,
    client: Arc<C>,
    adapter: Arc<A>,
    opts: ClaimLoopOptions,
) -> Result<Uuid, WorkerError>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    let worker_instance_id = Uuid::new_v4();
    let stop_flag = opts
        .shutdown_flag
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    let mut sig_ids = Vec::new();
    if opts.install_signal_handlers {
        if let Ok(id) = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop_flag)) {
            sig_ids.push(id);
        }
        if let Ok(id) = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop_flag)) {
            sig_ids.push(id);
        }
    }

    let max_conc = config.max_concurrency.max(1);
    let slots = Arc::new(Semaphore::new(max_conc));
    let active = Arc::new(Mutex::new(ActiveState::default()));
    let fatal_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let stop_for_fatal = Arc::clone(&stop_flag);
    let fatal_for_cb = Arc::clone(&fatal_reason);
    let on_fatal: FatalCallback = Arc::new(move |msg: &str| {
        let mut guard = lock_unpoisoned(&fatal_for_cb);
        if guard.is_none() {
            *guard = Some(msg.to_owned());
        }
        stop_for_fatal.store(true, Ordering::Release);
    });

    // Readiness banner consumed by `src/supervisor.rs` (must be line-flushed to stderr).
    tracing::info!(
        "[chobits-worker] worker_id={} worker_instance_id={} harness={} server={} max_concurrency={}",
        config.worker_id, worker_instance_id, config.harness_name, config.server_url, max_conc
    );

    // Spawn background Account Control Manager unless disabled or running bounded unit-test iterations.
    let acct_stop = Arc::new(AtomicBool::new(false));
    let acct_thread = if opts.enable_account_control && opts.max_iterations.is_none() {
        spawn_account_control_loop(
            config.clone(),
            worker_instance_id,
            Arc::clone(&client),
            Arc::clone(&adapter),
            Arc::clone(&acct_stop),
            opts.account_control_options.clone(),
        )
    } else {
        None
    };

    let mut iterations: usize = 0;
    while !stop_flag.load(Ordering::Acquire) {
        if let Some(max_it) = opts.max_iterations
            && iterations >= max_it
        {
            break;
        }

        let mut acquired = false;
        while !stop_flag.load(Ordering::Acquire) {
            if slots.acquire_timeout(Duration::from_millis(100)) {
                acquired = true;
                break;
            }
        }
        if !acquired || stop_flag.load(Ordering::Acquire) {
            if acquired {
                slots.release();
            }
            break;
        }

        iterations += 1;
        let req = ClaimTurnRequest {
            worker_id: config.worker_id.clone(),
            worker_instance_id,
            harness: config.harness_name.clone(),
            supports_steer: adapter.supports_steer(),
            lease_seconds: config.lease_seconds,
            wait_ms: opts.wait_ms,
        };

        let claim_res = {
            let (tx, rx) = mpsc::channel();
            let client_bg = Arc::clone(&client);
            let _ = thread::Builder::new()
                .name("chobits-claim-http".to_owned())
                .spawn(move || {
                    let _ = tx.send(client_bg.claim(&req));
                });
            let mut got = None;
            while !stop_flag.load(Ordering::Acquire) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(res) => {
                        got = Some(res);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        got = Some(Err(WorkerError::Transient(
                            "Claim HTTP thread disconnected".to_owned(),
                        )));
                        break;
                    }
                }
            }
            got
        };

        let Some(claim_outcome) = claim_res else {
            slots.release();
            break;
        };

        let claimed = match claim_outcome {
            Ok(Some(turn)) => turn,
            Ok(None) => {
                slots.release();
                sleep_interruptible(&stop_flag, config.poll_interval());
                continue;
            }
            Err(WorkerError::AuthFatal(msg)) => {
                slots.release();
                on_fatal(&msg);
                break;
            }
            Err(WorkerError::ClaimConflict(_)) => {
                slots.release();
                tracing::warn!(harness = %config.harness_name, "Another live worker owns harness");
                sleep_interruptible(&stop_flag, jitter_range(2.0, 5.0));
                continue;
            }
            Err(_) => {
                slots.release();
                sleep_interruptible(&stop_flag, jitter_range(1.0, 3.0));
                continue;
            }
        };

        let identity = match parse_address(&claimed.conversation_address) {
            Ok(addr) => addr.identity_owned(),
            Err(err) => {
                slots.release();
                tracing::warn!(error = %err, "Invalid claimed conversation_address");
                continue;
            }
        };

        // Worker-local per-(site, id) concurrency fence.
        let handle = loop {
            let existing = {
                let mut st = lock_unpoisoned(&active);
                if let Some(ex) = st.by_identity.get(&identity) {
                    Some(Arc::clone(ex))
                } else if stop_flag.load(Ordering::Acquire) {
                    slots.release();
                    break None;
                } else {
                    let h = AttemptHandle::new(claimed.attempt_id.clone(), identity.clone());
                    st.by_identity.insert(identity.clone(), Arc::clone(&h));
                    st.handles.push(Arc::clone(&h));
                    break Some(h);
                }
            };
            if let Some(ex) = existing {
                ex.wait_done_timeout(Duration::from_millis(200));
            }
            if stop_flag.load(Ordering::Acquire) {
                slots.release();
                break None;
            }
        };

        let Some(handle) = handle else {
            break;
        };

        let cfg_bg = config.clone();
        let client_bg = Arc::clone(&client);
        let adapter_bg = Arc::clone(&adapter);
        let handle_bg = Arc::clone(&handle);
        let active_bg = Arc::clone(&active);
        let on_fatal_bg = Arc::clone(&on_fatal);
        let stop_bg = Arc::clone(&stop_flag);
        let slots_bg = Arc::clone(&slots);
        let tick_interval = opts.tick_interval;
        let cp_opts = opts.checkpointer_options.clone();

        let thread_name = format!(
            "chobits-attempt-{}",
            handle.attempt_id.chars().take(8).collect::<String>()
        );
        let join = thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let handle_for_run = Arc::clone(&handle_bg);
                let active_for_run = Arc::clone(&active_bg);
                let _cleanup = AttemptCleanupGuard {
                    active: active_bg,
                    handle: handle_bg,
                    slots: slots_bg,
                };
                let res = execute_claimed_attempt_with_handle(
                    &cfg_bg,
                    client_bg,
                    claimed,
                    adapter_bg,
                    Some(&handle_for_run),
                    Some(&active_for_run),
                    Some(on_fatal_bg.clone()),
                    Some(stop_bg),
                    tick_interval,
                    cp_opts,
                );
                match res {
                    Ok(_) => {}
                    Err(WorkerError::AuthFatal(msg)) => on_fatal_bg(&msg),
                    Err(err) => {
                        tracing::error!(
                            attempt_id = %handle_for_run.attempt_id,
                            error = %err,
                            "Attempt failed unexpectedly"
                        );
                    }
                }
            });

        match join {
            Ok(j) => *lock_unpoisoned(&handle.thread) = Some(j),
            Err(err) => {
                {
                    let mut st = lock_unpoisoned(&active);
                    st.by_identity.remove(&handle.identity);
                    st.handles.retain(|h| !Arc::ptr_eq(h, &handle));
                }
                handle.mark_done();
                slots.release();
                tracing::error!(error = %err, "Failed to spawn attempt thread");
            }
        }
    }

    // Clean shutdown sequence (worker-spec.md §2.1).
    acct_stop.store(true, Ordering::Release);
    if let Some(h) = acct_thread {
        let _ = h.join();
    }

    // Restore default signal handling before waiting so a second SIGINT/SIGTERM
    // immediately terminates the worker if a child process or HTTP call hangs.
    for id in sig_ids {
        signal_hook::low_level::unregister(id);
    }

    let snapshot: Vec<Arc<AttemptHandle>> = lock_unpoisoned(&active).handles.clone();
    if stop_flag.load(Ordering::Acquire) {
        let (done_tx, done_rx) = mpsc::channel();
        let mut pending = 0usize;
        for h in &snapshot {
            let cp = lock_unpoisoned(&h.checkpointer).clone();
            if let Some(cp) = cp {
                let tx = done_tx.clone();
                let name = format!(
                    "chobits-abort-{}",
                    h.attempt_id.chars().take(8).collect::<String>()
                );
                if thread::Builder::new()
                    .name(name)
                    .spawn(move || {
                        let _ = catch_unwind(AssertUnwindSafe(|| cp.shutdown_abort()));
                        let _ = tx.send(());
                    })
                    .is_ok()
                {
                    pending += 1;
                }
            }
        }
        drop(done_tx);
        let abort_deadline =
            Instant::now() + Duration::from_secs_f64(SHUTDOWN_TERMINAL_TIMEOUT_SECS + 1.0);
        while pending > 0 {
            let now = Instant::now();
            if now >= abort_deadline {
                tracing::warn!(pending, "Timed out waiting for shutdown_abort thread(s)");
                break;
            }
            match done_rx.recv_timeout(abort_deadline.saturating_duration_since(now)) {
                Ok(()) => pending -= 1,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    tracing::warn!(pending, "Timed out waiting for shutdown_abort thread(s)");
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    let join_deadline =
        Instant::now() + Duration::from_secs_f64(SHUTDOWN_TERMINAL_TIMEOUT_SECS + 2.0);
    for h in &snapshot {
        let now = Instant::now();
        if now >= join_deadline {
            tracing::warn!(
                attempt_id = %h.attempt_id,
                "Timed out waiting for attempt thread to exit"
            );
            break;
        }
        let remaining = join_deadline.saturating_duration_since(now);
        if h.wait_done_timeout(remaining) {
            if let Some(handle) = lock_unpoisoned(&h.thread).take() {
                let _ = handle.join();
            }
        } else {
            tracing::warn!(
                attempt_id = %h.attempt_id,
                "Timed out waiting for attempt thread to exit"
            );
        }
    }

    adapter.shutdown();

    if let Some(reason) = lock_unpoisoned(&fatal_reason).take() {
        return Err(WorkerError::AuthFatal(reason));
    }
    Ok(worker_instance_id)
}

/// Run `adapter.check_launch_preflight()`.
///
/// Missing harness binaries remain fatal (exit code 78), while missing global login credentials
/// log a warning so the worker boots cleanly and can serve web CLI-login commands for account slots.
pub fn run_launch_preflight<A: HarnessAdapter>(adapter: &A, harness_name: &str) {
    if let Err(err) = adapter.check_launch_preflight() {
        let label = if harness_name.is_empty() {
            adapter.harness_name()
        } else {
            harness_name
        };
        let msg = err.to_string();
        if msg.to_ascii_lowercase().contains("binary not found") {
            tracing::error!("[chobits-worker] preflight failed ({label}): {err}");
            std::process::exit(EXIT_PREFLIGHT_FAILED);
        }
        tracing::warn!(
            harness = %label,
            error = %err,
            "preflight warning; starting without global login (account-pool web CLI login ready)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{InputSnapshot, Payload};
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    struct FakeApi {
        claims: Mutex<VecDeque<Result<Option<ClaimedTurn>, WorkerError>>>,
        checkpoints: Mutex<Vec<(String, Value)>>,
        claim_count: AtomicUsize,
    }

    impl FakeApi {
        fn new(claims: Vec<Result<Option<ClaimedTurn>, WorkerError>>) -> Arc<Self> {
            Arc::new(Self {
                claims: Mutex::new(claims.into_iter().collect()),
                checkpoints: Mutex::new(Vec::new()),
                claim_count: AtomicUsize::new(0),
            })
        }
    }

    impl WorkerApi for FakeApi {
        fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
            self.claim_count.fetch_add(1, Ordering::SeqCst);
            self.claims.lock().unwrap().pop_front().unwrap_or(Ok(None))
        }

        fn checkpoint(
            &self,
            attempt_id: &str,
            raw_body: &[u8],
        ) -> Result<CheckpointResponse, WorkerError> {
            let v: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = v["checkpoint_seq"].as_u64().unwrap_or(0);
            self.checkpoints
                .lock()
                .unwrap()
                .push((attempt_id.to_owned(), v));
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                last_checkpoint_seq: seq,
                ..Default::default()
            })
        }
    }

    const TEST_WS_ID: &str = "b243f03a-79a2-482b-8f88-93a5ecbfec81";

    fn ensure_test_ws(dir: &Path) {
        std::fs::create_dir_all(dir.join("workspaces").join(TEST_WS_ID)).unwrap();
    }

    fn make_turn(attempt_id: &str, addr: &str, session_id: &str, text: &str, meta: Value) -> ClaimedTurn {
        let mut meta_obj = meta.as_object().cloned().unwrap_or_default();
        meta_obj
            .entry("permission".to_owned())
            .or_insert_with(|| json!("workspace-write"));
        let perm = meta_obj
            .get("permission")
            .and_then(Value::as_str)
            .unwrap_or("workspace-write")
            .to_owned();
        ClaimedTurn {
            turn_id: format!("turn-{attempt_id}"),
            attempt_id: attempt_id.to_owned(),
            conversation_address: addr.to_owned(),
            workspace_id: TEST_WS_ID.to_owned(),
            thread: crate::types::ThreadRef::new("local", "th-test"),
            wake_id: "42140c51-9d1a-4bb7-b834-71240f670259".to_owned(),
            input_snapshot: InputSnapshot {
                payload: Payload {
                    text: text.to_owned(),
                    metadata: Value::Object(meta_obj),
                    ..Default::default()
                },
                permission_auth: Some(crate::types::PermissionAuthorization {
                    authorized_perm: perm,
                    ..Default::default()
                }),
                ..Default::default()
            },
            harness_binding: HarnessBinding {
                session_id: session_id.to_owned(),
                harness: "codex".to_owned(),
                worker_id: "chobits-codex".to_owned(),
                permission: "workspace-write".to_owned(),
            },
            ..Default::default()
        }
    }

    struct BtwTestAdapter {
        return_state: TurnState,
        saw_perm: Mutex<Option<String>>,
        saw_btw: AtomicBool,
    }

    impl HarnessAdapter for BtwTestAdapter {
        fn harness_name(&self) -> &str {
            "codex"
        }

        fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
            *self.saw_perm.lock().unwrap() = Some(ctx.effective_permission.clone());
            TurnResult::completed(
                "main reply",
                "ok",
                HarnessBinding {
                    session_id: "mutated-sid".into(),
                    harness: "codex".into(),
                    worker_id: "chobits-codex".into(),
                    permission: ctx.effective_permission.clone(),
                },
            )
        }

        fn execute_btw(&self, ctx: &TurnContext, _btw: &BtwRequest) -> TurnResult {
            self.saw_btw.store(true, Ordering::SeqCst);
            *self.saw_perm.lock().unwrap() = Some(ctx.effective_permission.clone());
            TurnResult {
                state: self.return_state,
                final_text: "btw answer".into(),
                summary: String::new(),
                harness_binding: HarnessBinding {
                    session_id: "should-not-stick".into(),
                    harness: "codex".into(),
                    worker_id: "other".into(),
                    permission: "read-only".into(),
                },
            }
        }

        fn abort_execution(&self) {}
    }

    #[test]
    fn btw_wrapper_pins_binding_and_blocks_session_lost() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());

        let claimed = make_turn(
            "att-btw",
            "alice@local~1",
            "sess-main",
            "quick question?",
            json!({ "wake_mode": "quote_ask" }),
        );
        let api = FakeApi::new(vec![]);
        let cp = Arc::new(AttemptCheckpointer::new(
            cfg.clone(),
            api,
            claimed.clone(),
            "read-only".into(),
            true,
            true,
            None,
            None,
            CheckpointerOptions::default(),
        ));
        let btw = parse_btw_request(&claimed).unwrap();
        let ctx = TurnContext::new(
            cfg,
            claimed,
            cp,
            dir.path().to_path_buf(),
            "read-only".into(),
            Some(btw),
        )
        .unwrap();

        let wrapper = BtwWorkerWrapper(BtwTestAdapter {
            return_state: TurnState::SessionLost,
            saw_perm: Mutex::new(None),
            saw_btw: AtomicBool::new(false),
        });
        let res = wrapper.execute_turn(&ctx);
        assert!(wrapper.0.saw_btw.load(Ordering::SeqCst));
        assert_eq!(wrapper.0.saw_perm.lock().unwrap().as_deref(), Some("read-only"));
        assert_eq!(res.state, TurnState::Failed);
        assert!(res.summary.contains("main session preserved"));
        assert_eq!(res.harness_binding.session_id, "sess-main");
        assert_eq!(res.harness_binding.permission, "workspace-write");
    }

    struct FenceAdapter {
        active: AtomicUsize,
        max_active: AtomicUsize,
        per_identity_active: Mutex<HashMap<String, usize>>,
        overlap_detected: AtomicBool,
    }

    impl FenceAdapter {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
                per_identity_active: Mutex::new(HashMap::new()),
                overlap_detected: AtomicBool::new(false),
            })
        }
    }

    impl HarnessAdapter for FenceAdapter {
        fn harness_name(&self) -> &str {
            "codex"
        }

        fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(cur, Ordering::SeqCst);
            let key = format!("{}~{}", ctx.parsed_address.site, ctx.parsed_address.id);
            {
                let mut map = self.per_identity_active.lock().unwrap();
                let entry = map.entry(key.clone()).or_insert(0);
                *entry += 1;
                if *entry > 1 {
                    self.overlap_detected.store(true, Ordering::SeqCst);
                }
            }
            if !ctx.enter_running().unwrap_or(false) {
                return TurnResult::cancelled("aborted", ctx.make_binding(""));
            }
            thread::sleep(Duration::from_millis(80));
            {
                let mut map = self.per_identity_active.lock().unwrap();
                if let Some(entry) = map.get_mut(&key) {
                    *entry -= 1;
                }
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            TurnResult::completed("ok", "done", ctx.make_binding("sess-x"))
        }

        fn abort_execution(&self) {}
    }

    #[test]
    fn claim_loop_fences_same_identity_and_handles_204() {
        let dir = tempfile::tempdir().unwrap();
        ensure_test_ws(dir.path());
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());
        cfg.max_concurrency = 2;
        cfg.poll_interval_ms = 10;

        let t1 = make_turn("att-1", "alice@local~1", "", "hi 1", json!({}));
        let t2 = make_turn("att-2", "alice@local~1", "", "hi 2", json!({}));
        let api = FakeApi::new(vec![Ok(Some(t1)), Ok(Some(t2)), Ok(None)]);
        let adapter = FenceAdapter::new();

        let id = worker_claim_loop(
            &cfg,
            api.clone(),
            Arc::clone(&adapter),
            ClaimLoopOptions {
                wait_ms: 10,
                max_iterations: Some(3),
                install_signal_handlers: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(id.get_version_num(), 4);
        assert!(!adapter.overlap_detected.load(Ordering::SeqCst));
        assert_eq!(api.claim_count.load(Ordering::SeqCst), 3);
        let cps = api.checkpoints.lock().unwrap();
        let completed_count = cps
            .iter()
            .filter(|(_, v)| v["state"] == "completed")
            .count();
        assert_eq!(completed_count, 2);
    }

    #[test]
    fn claim_loop_exits_with_auth_fatal_on_401() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());

        let api = FakeApi::new(vec![Err(WorkerError::AuthFatal("bad token".into()))]);
        let adapter = FenceAdapter::new();
        let err = worker_claim_loop(
            &cfg,
            api,
            adapter,
            ClaimLoopOptions {
                wait_ms: 10,
                max_iterations: Some(2),
                install_signal_handlers: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, WorkerError::AuthFatal(_)));
    }

    #[test]
    fn claim_loop_clean_shutdown_aborts_running_attempt() {
        let dir = tempfile::tempdir().unwrap();
        ensure_test_ws(dir.path());
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());

        let started = Arc::new(AtomicBool::new(false));
        let aborted = Arc::new(AtomicBool::new(false));

        struct BlockingAdapter {
            started: Arc<AtomicBool>,
            aborted: Arc<AtomicBool>,
            shutdown_called: Arc<AtomicBool>,
        }

        impl HarnessAdapter for BlockingAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }

            fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
                let ab = Arc::clone(&self.aborted);
                ctx.set_abort_handler(Some(Arc::new(move || {
                    ab.store(true, Ordering::SeqCst);
                })));
                assert!(ctx.enter_running().unwrap());
                self.started.store(true, Ordering::SeqCst);
                while !self.aborted.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
                TurnResult::cancelled("shutdown", ctx.make_binding(""))
            }

            fn abort_execution(&self) {}

            fn shutdown(&self) {
                self.shutdown_called.store(true, Ordering::SeqCst);
            }
        }

        let t1 = make_turn("att-shut", "bob@local~2", "", "wait", json!({}));
        let api = FakeApi::new(vec![Ok(Some(t1)), Ok(None)]);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_trigger = Arc::clone(&stop);
        let started_wait = Arc::clone(&started);
        let trigger = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !started_wait.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            stop_trigger.store(true, Ordering::Release);
        });

        let shutdown_called = Arc::new(AtomicBool::new(false));
        let adapter = Arc::new(BlockingAdapter {
            started,
            aborted: Arc::clone(&aborted),
            shutdown_called: Arc::clone(&shutdown_called),
        });
        let _ = worker_claim_loop(
            &cfg,
            api.clone(),
            adapter,
            ClaimLoopOptions {
                wait_ms: 10,
                max_iterations: None,
                install_signal_handlers: false,
                shutdown_flag: Some(stop),
                ..Default::default()
            },
        )
        .unwrap();
        trigger.join().unwrap();
        assert!(aborted.load(Ordering::SeqCst));
        assert!(shutdown_called.load(Ordering::SeqCst));
        let cps = api.checkpoints.lock().unwrap();
        let terminal = cps
            .iter()
            .find(|(_, v)| v["state"] == "failed")
            .expect("shutdown should commit failed checkpoint");
        assert_eq!(terminal.1["summary"], "Worker shutting down");
    }

    #[test]
    fn reasoning_effort_hint_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());

        let make_ctx = |meta: Value| {
            let claimed = make_turn("att-re", "alice@local~1", "", "hi", meta);
            let api = FakeApi::new(vec![]);
            let cp = Arc::new(AttemptCheckpointer::new(
                cfg.clone(),
                api,
                claimed.clone(),
                "read-only".into(),
                false,
                true,
                None,
                None,
                CheckpointerOptions::default(),
            ));
            TurnContext::new(
                cfg.clone(),
                claimed,
                cp,
                dir.path().to_path_buf(),
                "read-only".into(),
                None,
            )
            .unwrap()
        };

        assert_eq!(
            make_ctx(json!({ "reasoning_effort": " high ", "effort": "low" }))
                .reasoning_effort_hint()
                .as_deref(),
            Some("high")
        );
        assert_eq!(
            make_ctx(json!({ "reasoning_effort": null, "effort": " low " }))
                .reasoning_effort_hint()
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            make_ctx(json!({ "reasoning_effort": "   ", "effort": "low" }))
                .reasoning_effort_hint()
                .as_deref(),
            Some("low")
        );
        assert_eq!(
            make_ctx(json!({ "reasoning_effort": 42, "effort": "xhigh" }))
                .reasoning_effort_hint()
                .as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            make_ctx(json!({ "reasoning_effort": "", "effort": null }))
                .reasoning_effort_hint(),
            None
        );
        assert_eq!(
            make_ctx(Value::Null).reasoning_effort_hint(),
            None
        );
        assert_eq!(
            make_ctx(json!({ "reasoning_effort": " ", "effort": "" }))
                .reasoning_effort_hint(),
            None
        );
    }

    #[test]
    fn claim_loop_releases_slot_and_fence_on_attempt_panic() {
        struct PanicOnCommitApi {
            claims: Mutex<VecDeque<Result<Option<ClaimedTurn>, WorkerError>>>,
            checkpoints: Mutex<Vec<(String, Value)>>,
        }

        impl WorkerApi for PanicOnCommitApi {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                self.claims.lock().unwrap().pop_front().unwrap_or(Ok(None))
            }

            fn checkpoint(
                &self,
                attempt_id: &str,
                raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                let v: Value = serde_json::from_slice(raw_body).unwrap();
                let should_panic = attempt_id == "att-panic" && v["state"] == "completed";
                let seq = v["checkpoint_seq"].as_u64().unwrap_or(0);
                {
                    let mut cps = self.checkpoints.lock().unwrap();
                    cps.push((attempt_id.to_owned(), v));
                }
                if should_panic {
                    panic!("simulated checkpoint panic outside execute_turn");
                }
                Ok(CheckpointResponse {
                    attempt_id: attempt_id.to_owned(),
                    last_checkpoint_seq: seq,
                    ..Default::default()
                })
            }
        }

        struct OkAdapter;

        impl HarnessAdapter for OkAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }

            fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
                assert!(ctx.enter_running().unwrap());
                TurnResult::completed("ok", "done", ctx.make_binding("sess-1"))
            }

            fn abort_execution(&self) {}
        }

        let dir = tempfile::tempdir().unwrap();
        ensure_test_ws(dir.path());
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());
        cfg.max_concurrency = 1;
        cfg.poll_interval_ms = 10;

        let t1 = make_turn("att-panic", "alice@local~1", "", "first", json!({}));
        let t2 = make_turn("att-after", "alice@local~1", "", "second", json!({}));
        let api = Arc::new(PanicOnCommitApi {
            claims: Mutex::new([Ok(Some(t1)), Ok(Some(t2)), Ok(None)].into_iter().collect()),
            checkpoints: Mutex::new(Vec::new()),
        });

        worker_claim_loop(
            &cfg,
            api.clone(),
            Arc::new(OkAdapter),
            ClaimLoopOptions {
                wait_ms: 10,
                max_iterations: Some(3),
                install_signal_handlers: false,
                ..Default::default()
            },
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap();
        assert!(
            cps.iter()
                .any(|(att, v)| att == "att-after" && v["state"] == "completed"),
            "second turn with same identity must run and complete after first attempt panicked"
        );
    }

    #[test]
    fn readiness_banner_emits_supervisor_substring_at_info() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);

        impl Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let make_writer = {
            let buf = Arc::clone(&buf);
            move || BufWriter(Arc::clone(&buf))
        };
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .with_writer(make_writer)
            .with_ansi(false)
            .finish();

        struct NoopAdapter;
        impl HarnessAdapter for NoopAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }
            fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
                TurnResult::completed("ok", "done", ctx.make_binding(""))
            }
            fn abort_execution(&self) {}
        }

        let dir = tempfile::tempdir().unwrap();
        ensure_test_ws(dir.path());
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().to_string_lossy().into_owned());
        cfg.max_concurrency = 1;
        cfg.poll_interval_ms = 10;

        let api = FakeApi::new(vec![Ok(None)]);
        let _guard = tracing::subscriber::set_default(subscriber);
        worker_claim_loop(
            &cfg,
            api,
            Arc::new(NoopAdapter),
            ClaimLoopOptions {
                wait_ms: 10,
                max_iterations: Some(1),
                install_signal_handlers: false,
                ..Default::default()
            },
        )
        .unwrap();

        let output = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            output.contains("[chobits-worker] worker_id="),
            "expected readiness banner substring in tracing info output, got: {output:?}"
        );
    }
}
