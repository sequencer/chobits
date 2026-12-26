//! Local worker discovery (`PATH` / explicit entries) and child process supervision.

use crate::config::{ManagedWorkerSpec, SiteSettings};
use crate::federation::FederationEngine;
use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{RwLock, oneshot, watch};
use tokio::task::JoinHandle;

pub const PREFLIGHT_FAILED_EXIT_CODE: i32 = 78;

fn is_chobits_worker_wrapper(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| {
            name.ends_with("-chan")
                || name.starts_with("chobits-worker-")
                || name.starts_with(".chobits-worker-")
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorker {
    pub name: String,
    pub harness: String,
    pub wrapper_path: PathBuf,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorkerStatus {
    pub name: String,
    pub harness: String,
    pub wrapper_path: String,
    pub state: String,
    pub pid: Option<u32>,
    pub restarts: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkerSupervisorSnapshot {
    pub managed: bool,
    pub workspaces_dir: String,
    pub workers: Vec<WorkerStatus>,
}

#[derive(Clone)]
pub struct WorkerSupervisorView {
    managed: bool,
    workspaces_dir: String,
    statuses: Arc<RwLock<Vec<WorkerStatus>>>,
}

impl WorkerSupervisorView {
    pub fn empty(workspaces_dir: impl Into<String>) -> Self {
        Self {
            managed: false,
            workspaces_dir: workspaces_dir.into(),
            statuses: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub async fn snapshot(&self) -> WorkerSupervisorSnapshot {
        let workers = self.statuses.read().await.clone();
        WorkerSupervisorSnapshot {
            managed: self.managed,
            workspaces_dir: self.workspaces_dir.clone(),
            workers,
        }
    }
}

pub struct WorkerSupervisor {
    view: WorkerSupervisorView,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

fn resolve_absolute_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    if let Ok(canon) = std::fs::canonicalize(&joined) {
        return canon;
    }
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    normalized.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    normalized.pop();
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Validate that `entries` has no duplicate `harness` values (case-insensitive) to enforce
/// `1 Worker Process : 1 harness` isolation (`docs/server-spec.md` §2.4, §8).
pub fn validate_worker_entries(entries: &[ManagedWorkerSpec]) -> Result<()> {
    let mut seen_harnesses = HashSet::new();
    for entry in entries {
        let eff_harness = entry
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| entry.name.trim())
            .to_ascii_lowercase();
        anyhow::ensure!(
            !eff_harness.is_empty(),
            "site.workers.entries[] requires a non-empty 'harness' or 'name'"
        );
        anyhow::ensure!(
            seen_harnesses.insert(eff_harness.clone()),
            "Duplicate harness '{eff_harness}' in site.workers.entries[] (1 worker : 1 harness required)"
        );
    }
    Ok(())
}

impl WorkerSupervisor {
    pub fn view(&self) -> WorkerSupervisorView {
        self.view.clone()
    }

    pub fn shutdown_trigger(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    pub async fn spawn(
        site: &SiteSettings,
        server_url: &str,
        extra_wrapper_dirs: &[PathBuf],
    ) -> Result<Self> {
        Self::spawn_with_engine(site, server_url, extra_wrapper_dirs, None).await
    }

    pub async fn spawn_with_engine(
        site: &SiteSettings,
        server_url: &str,
        extra_wrapper_dirs: &[PathBuf],
        engine: Option<FederationEngine>,
    ) -> Result<Self> {
        site.validate_worker_token()?;
        validate_worker_entries(&site.worker_entries)?;

        let abs_workspaces_dir = resolve_absolute_path(&site.workspaces_dir);
        let workers = discover_workers(site, server_url, extra_wrapper_dirs);
        if !workers.is_empty() {
            std::fs::create_dir_all(&abs_workspaces_dir).with_context(|| {
                format!(
                    "Creating workspaces directory {}",
                    abs_workspaces_dir.display()
                )
            })?;
        }

        let startup_checks: Vec<_> = workers
            .iter()
            .cloned()
            .map(|worker| tokio::spawn(async move { spawn_and_verify_worker(&worker).await }))
            .collect();

        let mut verified_children: Vec<Option<(Child, JoinHandle<()>)>> =
            Vec::with_capacity(workers.len());
        let mut startup_errors: Vec<String> = Vec::new();
        for join_res in startup_checks {
            match join_res.await {
                Ok(Ok(live)) => verified_children.push(Some(live)),
                Ok(Err(err)) => {
                    verified_children.push(None);
                    startup_errors.push(format!("{err:#}"));
                }
                Err(join_err) => {
                    verified_children.push(None);
                    startup_errors.push(format!("worker startup task panicked: {join_err}"));
                }
            }
        }

        if !startup_errors.is_empty() {
            for live in verified_children.into_iter().flatten() {
                let (mut child, stderr_task) = live;
                let _ = child.start_kill();
                let _ = child.wait().await;
                stderr_task.abort();
            }
            anyhow::bail!(
                "Managed worker launch pre-check failed:\n{}",
                startup_errors.join("\n")
            );
        }

        let initial_statuses: Vec<WorkerStatus> = workers
            .iter()
            .zip(verified_children.iter())
            .map(|(w, live)| WorkerStatus {
                name: w.name.clone(),
                harness: w.harness.clone(),
                wrapper_path: w.wrapper_path.to_string_lossy().into_owned(),
                state: "running".into(),
                pid: live.as_ref().and_then(|(child, _)| child.id()),
                restarts: 0,
                last_error: None,
            })
            .collect();

        let managed = !initial_statuses.is_empty();
        let statuses = Arc::new(RwLock::new(initial_statuses));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = Vec::with_capacity(workers.len());

        for (idx, (worker, live)) in workers.into_iter().zip(verified_children).enumerate() {
            let rx = shutdown_rx.clone();
            let statuses_ref = Arc::clone(&statuses);
            let eng_ref = engine.clone();
            tasks.push(tokio::spawn(async move {
                supervise_worker(idx, worker, statuses_ref, rx, eng_ref, live).await;
            }));
        }

        Ok(Self {
            view: WorkerSupervisorView {
                managed,
                workspaces_dir: abs_workspaces_dir.to_string_lossy().into_owned(),
                statuses,
            },
            shutdown_tx,
            tasks,
        })
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

fn spawn_worker_process(
    worker: &ResolvedWorker,
) -> Result<(
    Child,
    Arc<StdMutex<Vec<String>>>,
    oneshot::Receiver<()>,
    JoinHandle<()>,
)> {
    let mut cmd = Command::new(&worker.wrapper_path);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    crate::sandbox::scrub_sensitive_child_env(&mut cmd);
    cmd.envs(&worker.env);

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn worker '{}' ({}) at {}",
            worker.name,
            worker.harness,
            worker.wrapper_path.display()
        )
    })?;

    let captured_stderr = Arc::new(StdMutex::new(Vec::new()));
    let (ready_tx, ready_rx) = oneshot::channel();
    let stderr_handle = if let Some(stderr) = child.stderr.take() {
        let captured_ref = Arc::clone(&captured_stderr);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut ready_opt = Some(ready_tx);
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("{line}");
                if line.contains("[chobits-worker] worker_id=")
                    && let Some(tx) = ready_opt.take()
                {
                    let _ = tx.send(());
                }
                let trimmed = line.trim();
                if !trimmed.is_empty()
                    && let Ok(mut guard) = captured_ref.lock()
                {
                    if guard.len() >= 12 {
                        guard.remove(0);
                    }
                    guard.push(trimmed.to_owned());
                }
            }
        })
    } else {
        tokio::spawn(async move {
            drop(ready_tx);
        })
    };

    Ok((child, captured_stderr, ready_rx, stderr_handle))
}

async fn collect_stderr_tail(
    stderr_task: JoinHandle<()>,
    captured_stderr: &Arc<StdMutex<Vec<String>>>,
) -> String {
    let _ = tokio::time::timeout(Duration::from_millis(500), stderr_task).await;
    captured_stderr
        .lock()
        .map(|lines| lines.join(" | "))
        .unwrap_or_default()
}

async fn spawn_and_verify_worker(worker: &ResolvedWorker) -> Result<(Child, JoinHandle<()>)> {
    let (mut child, captured_stderr, mut ready_rx, mut stderr_task) = spawn_worker_process(worker)?;
    let startup_wait = if is_chobits_worker_wrapper(&worker.wrapper_path) {
        Duration::from_secs(18)
    } else {
        Duration::from_millis(250)
    };

    tokio::select! {
        biased;
        ready = &mut ready_rx => {
            match ready {
                Ok(()) => Ok((child, stderr_task)),
                Err(_) => {
                    let status = child.wait().await;
                    let tail = collect_stderr_tail(stderr_task, &captured_stderr).await;
                    let status_str = match status {
                        Ok(st) => st.to_string(),
                        Err(err) => format!("wait failed: {err}"),
                    };
                    if tail.is_empty() {
                        anyhow::bail!(
                            "worker '{}' (harness '{}') exited before becoming ready ({})",
                            worker.name,
                            worker.harness,
                            status_str
                        );
                    }
                    anyhow::bail!(
                        "worker '{}' (harness '{}') exited before becoming ready ({}): {}",
                        worker.name,
                        worker.harness,
                        status_str,
                        tail
                    );
                }
            }
        }
        status_res = child.wait() => {
            let tail = collect_stderr_tail(stderr_task, &captured_stderr).await;
            let status_str = match status_res {
                Ok(st) => st.to_string(),
                Err(err) => format!("wait failed: {err}"),
            };
            if tail.is_empty() {
                anyhow::bail!(
                    "worker '{}' (harness '{}') exited during launch ({})",
                    worker.name,
                    worker.harness,
                    status_str
                );
            }
            anyhow::bail!(
                "worker '{}' (harness '{}') exited during launch ({}): {}",
                worker.name,
                worker.harness,
                status_str,
                tail
            );
        }
        _ = tokio::time::sleep(startup_wait) => {
            // Re-check if the worker exited right as the startup window elapsed.
            if matches!(
                ready_rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ) && let Ok(Some(status)) = child.try_wait()
            {
                let tail = collect_stderr_tail(stderr_task, &captured_stderr).await;
                let base = format!(
                    "worker '{}' (harness '{}') exited during launch ({})",
                    worker.name, worker.harness, status
                );
                if tail.is_empty() {
                    anyhow::bail!(base);
                }
                anyhow::bail!("{base}: {tail}");
            }
            let _ = &mut stderr_task;
            Ok((child, stderr_task))
        }
    }
}

async fn supervise_worker(
    idx: usize,
    worker: ResolvedWorker,
    statuses: Arc<RwLock<Vec<WorkerStatus>>>,
    mut shutdown_rx: watch::Receiver<bool>,
    engine: Option<FederationEngine>,
    mut initial_child: Option<(Child, JoinHandle<()>)>,
) {
    let mut backoff_secs = 1u64;
    let mut restarts = 0u64;

    loop {
        if *shutdown_rx.borrow() {
            if let Some((mut child, stderr_task)) = initial_child.take() {
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = tokio::time::timeout(Duration::from_millis(200), stderr_task).await;
            }
            update_status(&statuses, idx, |st| {
                st.state = "stopped".into();
                st.pid = None;
            })
            .await;
            return;
        }

        let started_at = Instant::now();
        let spawned = match initial_child.take() {
            Some((child, stderr_task)) => Ok((child, None, stderr_task)),
            None => spawn_worker_process(&worker)
                .map(|(child, captured, _ready_rx, stderr_task)| (child, Some(captured), stderr_task)),
        };

        match spawned {
            Ok((mut child, captured_stderr, stderr_task)) => {
                let pid = child.id();
                tracing::info!(
                    worker = %worker.name,
                    harness = %worker.harness,
                    wrapper = %worker.wrapper_path.display(),
                    pid = ?pid,
                    "Started managed worker"
                );
                update_status(&statuses, idx, |st| {
                    st.state = "running".into();
                    st.pid = pid;
                })
                .await;

                enum ExitOutcome {
                    Shutdown,
                    Exited {
                        reason: String,
                        preflight_failed: bool,
                    },
                }

                let outcome = tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        tracing::info!(worker = %worker.name, pid = ?pid, "Stopping managed worker");
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        let _ = tokio::time::timeout(Duration::from_millis(200), stderr_task).await;
                        update_status(&statuses, idx, |st| {
                            st.state = "stopped".into();
                            st.pid = None;
                        }).await;
                        ExitOutcome::Shutdown
                    }
                    res = child.wait() => {
                        let tail = if let Some(ref captured) = captured_stderr {
                            collect_stderr_tail(stderr_task, captured).await
                        } else {
                            let _ = tokio::time::timeout(Duration::from_millis(200), stderr_task).await;
                            String::new()
                        };
                        let (mut reason, preflight_failed) = match res {
                            Ok(status) => (
                                format!("exited with status {status}"),
                                status.code() == Some(PREFLIGHT_FAILED_EXIT_CODE),
                            ),
                            Err(err) => (format!("wait failed: {err}"), false),
                        };
                        if !tail.is_empty() {
                            reason = format!("{reason}: {tail}");
                        }
                        if let Some(ref eng) = engine
                            && let Err(err) = eng
                                .clear_dead_managed_worker_claims(Some(&worker.harness), Utc::now())
                                .await
                        {
                            tracing::warn!(
                                worker = %worker.name,
                                harness = %worker.harness,
                                error = %err,
                                "Failed clearing dead managed worker claims on exit"
                            );
                        }
                        ExitOutcome::Exited { reason, preflight_failed }
                    }
                };

                let exited_err = match outcome {
                    ExitOutcome::Shutdown => return,
                    ExitOutcome::Exited {
                        reason,
                        preflight_failed: true,
                    } => {
                        tracing::error!(
                            worker = %worker.name,
                            harness = %worker.harness,
                            reason = %reason,
                            "Managed worker failed launch preflight; not restarting"
                        );
                        update_status(&statuses, idx, |st| {
                            st.state = "failed".into();
                            st.pid = None;
                            st.last_error = Some(reason);
                        })
                        .await;
                        return;
                    }
                    ExitOutcome::Exited {
                        reason,
                        preflight_failed: false,
                    } => {
                        update_status(&statuses, idx, |st| {
                            st.state = "restarting".into();
                            st.pid = None;
                        })
                        .await;
                        reason
                    }
                };

                if started_at.elapsed() >= Duration::from_secs(30) {
                    backoff_secs = 1;
                }
                restarts = restarts.saturating_add(1);
                tracing::warn!(
                    worker = %worker.name,
                    restarts,
                    backoff_secs,
                    reason = %exited_err,
                    "Managed worker stopped unexpectedly; scheduling restart"
                );
                update_status(&statuses, idx, |st| {
                    st.state = "restarting".into();
                    st.pid = None;
                    st.restarts = restarts;
                    st.last_error = Some(exited_err);
                })
                .await;
            }
            Err(err) => {
                let msg = format!("spawn failed: {err}");
                restarts = restarts.saturating_add(1);
                tracing::error!(
                    worker = %worker.name,
                    wrapper = %worker.wrapper_path.display(),
                    restarts,
                    error = %msg,
                    "Failed to spawn managed worker"
                );
                update_status(&statuses, idx, |st| {
                    st.state = "restarting".into();
                    st.pid = None;
                    st.restarts = restarts;
                    st.last_error = Some(msg);
                })
                .await;
            }
        }

        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                update_status(&statuses, idx, |st| {
                    st.state = "stopped".into();
                    st.pid = None;
                }).await;
                return;
            }
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
        }
        backoff_secs = (backoff_secs * 2).min(30);
    }
}

async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn update_status(
    statuses: &Arc<RwLock<Vec<WorkerStatus>>>,
    idx: usize,
    f: impl FnOnce(&mut WorkerStatus),
) {
    let mut guard = statuses.write().await;
    if let Some(entry) = guard.get_mut(idx) {
        f(entry);
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn find_executable(name_or_path: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    find_executable_with_path(name_or_path, path_var.as_deref(), extra_dirs)
}

pub fn find_executable_with_path(
    name_or_path: &str,
    path_var: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('/') || trimmed.contains(std::path::MAIN_SEPARATOR) {
        let candidate = PathBuf::from(trimmed);
        return is_executable_file(&candidate).then_some(candidate);
    }

    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(trimmed);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for dir in extra_dirs {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    None
}

pub fn discover_workers(
    site: &SiteSettings,
    server_url: &str,
    extra_wrapper_dirs: &[PathBuf],
) -> Vec<ResolvedWorker> {
    let path_var = std::env::var_os("PATH");
    discover_workers_with_env(site, server_url, extra_wrapper_dirs, path_var.as_deref())
}

fn is_broad_shared_root(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches('/');
    if matches!(
        trimmed,
        "" | "/" | "/run" | "/run/user" | "/tmp" | "/home" | "/var" | "/var/lib" | "/etc"
    ) {
        return true;
    }
    for key in ["HOME", "XDG_RUNTIME_DIR", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
        if let Some(val) = std::env::var_os(key) {
            let vp = PathBuf::from(val);
            if path == vp {
                return true;
            }
        }
    }
    false
}

fn safe_runtime_masks(runtime_dir: &Path, proxy_socket: &Path) -> Vec<String> {
    let mut out = Vec::new();
    out.push("/run/chobits".to_owned());
    if is_broad_shared_root(runtime_dir) {
        let proxy_sub = runtime_dir.join("proxy");
        if !is_broad_shared_root(&proxy_sub) {
            out.push(proxy_sub.to_string_lossy().into_owned());
        }
    } else {
        out.push(runtime_dir.to_string_lossy().into_owned());
    }
    if let Some(parent) = proxy_socket.parent()
        && !parent.as_os_str().is_empty()
        && !is_broad_shared_root(parent)
    {
        out.push(parent.to_string_lossy().into_owned());
    }
    out
}

fn append_mask_path(existing: Option<&str>, extra_paths: &[String]) -> String {
    let mut parts: Vec<String> = existing
        .unwrap_or("/run/spire:/run/openbao")
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if parts.is_empty() {
        parts.push("/run/spire".into());
        parts.push("/run/openbao".into());
    }
    for p in extra_paths {
        let trimmed = p.trim();
        if !trimmed.is_empty() && !parts.iter().any(|x| x == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    parts.join(":")
}

fn build_worker_env(
    site: &SiteSettings,
    server_url: &str,
    name: &str,
    harness: &str,
    harness_bin: Option<&str>,
    permission: Option<&str>,
    extra_env: &BTreeMap<String, String>,
    current_mask_paths: Option<&str>,
) -> BTreeMap<String, String> {
    let abs_workspaces_dir = resolve_absolute_path(&site.workspaces_dir);
    let abs_state_dir = resolve_absolute_path(&site.state_dir);
    let abs_runtime_dir = resolve_absolute_path(&site.runtime_dir);
    let abs_proxy_socket = resolve_absolute_path(&site.proxy_socket);
    let state_dir_str = abs_state_dir.to_string_lossy().into_owned();

    let mut env = BTreeMap::new();
    if let Some(path) = &site.config_path {
        env.insert("CHOBITS_CONFIG_FILE".into(), resolve_absolute_path(path).to_string_lossy().into_owned());
    }
    env.insert("CHOBITS_SERVER_URL".into(), server_url.to_owned());
    env.insert("CHOBITS_WORKER_ID".into(), format!("local-{name}"));
    env.insert("CHOBITS_HARNESS_NAME".into(), harness.to_owned());
    env.insert("CHOBITS_STATE_DIR".into(), state_dir_str.clone());
    env.insert(
        "CHOBITS_RUNTIME_DIR".into(),
        abs_runtime_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "CHOBITS_PROXY_SOCKET".into(),
        abs_proxy_socket.to_string_lossy().into_owned(),
    );
    env.insert(
        "CHOBITS_WORKSPACES_DIR".into(),
        abs_workspaces_dir.to_string_lossy().into_owned(),
    );
    if let Some(tok) = &site.worker_token {
        env.insert("CHOBITS_WORKER_TOKEN".into(), tok.clone());
    }
    if let Some(bin) = harness_bin {
        let lower_h = harness.to_ascii_lowercase();
        if lower_h == "agy" || lower_h.starts_with("agy-") {
            env.insert("CHOBITS_AGY_BIN".into(), bin.to_owned());
        } else if lower_h == "omp"
            || lower_h.starts_with("omp-")
            || lower_h == "oh-my-pi"
            || lower_h.starts_with("oh-my-pi-")
        {
            env.insert("CHOBITS_OMP_BIN".into(), bin.to_owned());
        } else if lower_h == "claude" || lower_h.starts_with("claude-") {
            env.insert("CHOBITS_CLAUDE_BIN".into(), bin.to_owned());
        } else {
            env.insert("CHOBITS_CODEX_BIN".into(), bin.to_owned());
        }
    }
    let ceiling = crate::federation::gate::resolve_worker_ceiling(
        permission,
        site.default_worker_permission.as_deref(),
    );
    env.insert("CHOBITS_AGENT_PERMISSION".into(), ceiling.to_owned());
    if let Some(sandbox) = site.default_codex_sandbox.as_deref() {
        env.insert("CHOBITS_CODEX_SANDBOX".into(), sandbox.to_owned());
    }
    if let Some(policy) = site.default_codex_approval_policy.as_deref() {
        env.insert("CHOBITS_CODEX_APPROVAL_POLICY".into(), policy.to_owned());
    }
    if let Some(aperm) = site.default_agy_permission.as_deref() {
        env.insert("CHOBITS_AGY_PERMISSION".into(), aperm.to_owned());
    }
    if let Some(operm) = site.default_omp_permission.as_deref() {
        env.insert("CHOBITS_OMP_PERMISSION".into(), operm.to_owned());
    }
    if let Some(cperm) = site.default_claude_permission.as_deref() {
        env.insert("CHOBITS_CLAUDE_PERMISSION".into(), cperm.to_owned());
    }
    if let Some(bwrap_bin) = site
        .sandbox
        .bwrap_bin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        env.insert("CHOBITS_BWRAP_BIN".into(), bwrap_bin.to_owned());
    }
    if !site.sandbox.harness_state_dirs.is_empty() {
        let joined_dirs: Vec<String> = site
            .sandbox
            .harness_state_dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !joined_dirs.is_empty() {
            env.insert("CHOBITS_HARNESS_STATE_DIRS".into(), joined_dirs.join(":"));
        }
    }
    for (k, v) in extra_env {
        env.insert(k.clone(), v.clone());
    }
    let config_masks: Vec<String> = site
        .sandbox
        .mask_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .collect();
    let base_masks = env
        .get("CHOBITS_SANDBOX_MASK_PATHS")
        .map(String::as_str)
        .or(current_mask_paths)
        .map(str::to_owned);
    let combined_base = match (base_masks, config_masks.is_empty()) {
        (Some(b), true) => Some(b),
        (Some(b), false) => Some(format!("{}:{}", config_masks.join(":"), b)),
        (None, false) => Some(config_masks.join(":")),
        (None, true) => None,
    };
    let mut extra_masks = vec![state_dir_str];
    extra_masks.extend(safe_runtime_masks(&abs_runtime_dir, &abs_proxy_socket));
    let merged_masks = append_mask_path(combined_base.as_deref(), &extra_masks);
    env.insert("CHOBITS_SANDBOX_MASK_PATHS".into(), merged_masks);
    env
}

pub fn discover_workers_with_env(
    site: &SiteSettings,
    server_url: &str,
    extra_wrapper_dirs: &[PathBuf],
    path_var: Option<&OsStr>,
) -> Vec<ResolvedWorker> {
    if let Err(err) = validate_worker_entries(&site.worker_entries) {
        tracing::error!(error = %err, "Invalid worker configuration");
        return Vec::new();
    }

    let current_mask_paths = std::env::var("CHOBITS_SANDBOX_MASK_PATHS").ok();
    let mut resolved = Vec::new();

    for entry in &site.worker_entries {
        if entry.enabled == Some(false) {
            continue;
        }
        let harness = entry
            .harness
            .clone()
            .unwrap_or_else(|| entry.name.clone());
        let harness_lower = harness.trim().to_ascii_lowercase();
        let default_wrapper = format!("{}-chan", entry.name);
        let wrapper_name = entry.wrapper.as_deref().unwrap_or(&default_wrapper);
        let Some(wrapper_path) =
            find_executable_with_path(wrapper_name, path_var, extra_wrapper_dirs)
        else {
            tracing::warn!(
                worker = %entry.name,
                wrapper = %wrapper_name,
                "Configured worker wrapper not found; skipping"
            );
            continue;
        };

        let resolved_harness_bin = entry
            .harness_bin
            .clone()
            .or_else(|| {
                if harness_lower == "codex" || harness_lower.starts_with("codex-") {
                    let q = site.default_codex_bin.as_deref().unwrap_or("codex");
                    find_executable_with_path(q, path_var, &[])
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| site.default_codex_bin.clone())
                } else if harness_lower == "omp"
                    || harness_lower.starts_with("omp-")
                    || harness_lower == "oh-my-pi"
                    || harness_lower.starts_with("oh-my-pi-")
                {
                    let q = site.default_omp_bin.as_deref().unwrap_or("omp");
                    find_executable_with_path(q, path_var, &[])
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| site.default_omp_bin.clone())
                } else if harness_lower == "agy" || harness_lower.starts_with("agy-") {
                    let q = site.default_agy_bin.as_deref().unwrap_or("agy");
                    find_executable_with_path(q, path_var, &[])
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| site.default_agy_bin.clone())
                } else if harness_lower == "claude" || harness_lower.starts_with("claude-") {
                    let q = site.default_claude_bin.as_deref().unwrap_or("claude");
                    find_executable_with_path(q, path_var, &[])
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| site.default_claude_bin.clone())
                } else {
                    None
                }
            });

        let env = build_worker_env(
            site,
            server_url,
            &entry.name,
            &harness,
            resolved_harness_bin.as_deref(),
            entry.permission.as_deref(),
            &entry.env,
            current_mask_paths.as_deref(),
        );
        resolved.push(ResolvedWorker {
            name: entry.name.clone(),
            harness,
            wrapper_path,
            env,
        });
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ManagedWorkerSpec, Settings};
    use serde_json::json;

    fn make_exec(path: &Path, contents: &str) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn find_executable_searches_path_and_extra_dirs_and_requires_exec_bit() {
        let dir = tempfile::tempdir().unwrap();
        let path_dir = dir.path().join("bin");
        let extra_dir = dir.path().join("extra");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&extra_dir).unwrap();

        let non_exec = path_dir.join("tool-a");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        assert_eq!(
            find_executable_with_path("tool-a", Some(path_dir.as_os_str()), &[]),
            None
        );

        let extra_tool = extra_dir.join("tool-a");
        make_exec(&extra_tool, "#!/bin/sh\nexit 0\n");
        assert_eq!(
            find_executable_with_path(
                "tool-a",
                Some(path_dir.as_os_str()),
                std::slice::from_ref(&extra_dir)
            ),
            Some(extra_tool.clone())
        );

        let path_tool = path_dir.join("tool-a");
        make_exec(&path_tool, "#!/bin/sh\nexit 0\n");
        assert_eq!(
            find_executable_with_path(
                "tool-a",
                Some(path_dir.as_os_str()),
                std::slice::from_ref(&extra_dir)
            ),
            Some(path_tool)
        );
        assert_eq!(
            find_executable_with_path(extra_tool.to_str().unwrap(), None, &[]),
            Some(extra_tool)
        );
    }

    #[test]
    fn discover_workers_requires_explicit_entries_and_ignores_unconfigured_path_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let workers_dir = dir.path().join("workers");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&workers_dir).unwrap();

        let wrapper_codex = workers_dir.join("codex-chan");
        make_exec(&wrapper_codex, "#!/bin/sh\nexit 0\n");
        let codex_bin = bin_dir.join("codex");
        make_exec(&codex_bin, "#!/bin/sh\nexit 0\n");

        let settings: Settings = serde_json::from_value(json!({
            "site": { "id": "test.example.org", "state_dir": dir.path().join("state") }
        }))
        .unwrap();
        let site = settings.site().unwrap();

        // Even with both `codex-chan` and `codex` on PATH, empty `entries` spawns 0 local workers.
        let none = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
        );
        assert!(none.is_empty());

        // Explicit entry resolves wrapper + harness binary and custom env.
        let mut custom_site = settings.site().unwrap();
        custom_site.worker_entries = vec![ManagedWorkerSpec {
            name: "review".into(),
            wrapper: Some("codex-chan".into()),
            harness: Some("codex-review".into()),
            harness_bin: None,
            permission: None,
            default_agent_policy: None,
            enabled: Some(true),
            env: BTreeMap::from([("CUSTOM_VAR".into(), "1".into())]),
        }];
        let explicit = discover_workers_with_env(
            &custom_site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
        );
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].harness, "codex-review");
        assert_eq!(explicit[0].wrapper_path, wrapper_codex);
        assert_eq!(
            explicit[0].env.get("CHOBITS_CODEX_BIN").map(String::as_str),
            Some(codex_bin.to_str().unwrap())
        );
        assert!(!explicit[0].env.contains_key("PYTHONPATH"));
        assert_eq!(
            explicit[0].env.get("CUSTOM_VAR").map(String::as_str),
            Some("1")
        );

        custom_site.worker_entries[0].enabled = Some(false);
        assert!(
            discover_workers_with_env(
                &custom_site,
                "http://127.0.0.1:8787",
                std::slice::from_ref(&workers_dir),
                Some(bin_dir.as_os_str()),
            )
            .is_empty()
        );
    }

    #[tokio::test]
    async fn supervisor_spawns_tracks_status_and_stops_children_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let marker = dir.path().join("started");
        let wrapper = bin_dir.join("mock-worker");
        make_exec(
            &wrapper,
            &format!("#!/bin/sh\ntouch {}\nwhile true; do sleep 1; done\n", marker.display()),
        );

        let settings: Settings = serde_json::from_value(json!({
            "site": {
                "id": "test.example.org",
                "state_dir": dir.path().join("state"),
                "workers": {
                    "entries": [
                        {
                            "name": "mock",
                            "wrapper": wrapper.to_string_lossy(),
                            "harness": "codex"
                        }
                    ]
                }
            },
            "worker": {
                "token": "test-worker-token"
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let sup = WorkerSupervisor::spawn(&site, "http://127.0.0.1:8787", &[])
            .await
            .unwrap();
        let view = sup.view();

        let mut pid = None;
        for _ in 0..50 {
            let snap = view.snapshot().await;
            if let Some(w) = snap.workers.first()
                && w.state == "running"
                && marker.is_file()
            {
                pid = w.pid;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(pid.is_some(), "expected running worker with PID");
        assert!(site.workspaces_dir.is_dir());

        sup.shutdown().await;
        let snap_after = view.snapshot().await;
        assert_eq!(snap_after.workers[0].state, "stopped");
        assert_eq!(snap_after.workers[0].pid, None);
    }

    #[tokio::test]
    async fn supervisor_discovers_agy_exports_abs_paths_and_enforces_duplicate_and_federation_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let workers_dir = dir.path().join("workers");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&workers_dir).unwrap();

        let wrapper_agy = workers_dir.join("agy-chan");
        make_exec(&wrapper_agy, "#!/bin/sh\nexit 0\n");
        let agy_bin = bin_dir.join("agy");
        make_exec(&agy_bin, "#!/bin/sh\nexit 0\n");

        let rel_state = PathBuf::from(".tmp-supervisor-test-state");
        let settings: Settings = serde_json::from_value(json!({
            "site": {
                "id": "test.example.org",
                "state_dir": &rel_state,
                "workers": {
                    "entries": [
                        { "name": "agy", "harness": "agy" }
                    ]
                }
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let found = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "agy");
        assert_eq!(found[0].harness, "agy");
        assert_eq!(
            found[0].env.get("CHOBITS_AGY_BIN").map(String::as_str),
            Some(agy_bin.to_str().unwrap())
        );
        let ws_env = found[0].env.get("CHOBITS_WORKSPACES_DIR").unwrap();
        assert!(Path::new(ws_env).is_absolute(), "expected absolute workspaces_dir: {ws_env}");
        let state_env = found[0].env.get("CHOBITS_STATE_DIR").unwrap();
        assert!(Path::new(state_env).is_absolute());
        let mask_env = found[0].env.get("CHOBITS_SANDBOX_MASK_PATHS").unwrap();
        assert!(mask_env.split(':').any(|p| p == state_env));

        // Duplicate harness in worker_entries fails spawn
        let mut dup_site = settings.site().unwrap();
        dup_site.worker_entries = vec![
            ManagedWorkerSpec {
                name: "w1".into(),
                harness: Some("agy".into()),
                ..Default::default()
            },
            ManagedWorkerSpec {
                name: "w2".into(),
                harness: Some("AGY".into()),
                ..Default::default()
            },
        ];
        assert!(WorkerSupervisor::spawn(&dup_site, "http://127.0.0.1:8787", &[]).await.is_err());

        // Missing worker_token fails spawn; empty worker_entries starts in zero-worker mode
        let mut tok_site = settings.site().unwrap();
        assert!(WorkerSupervisor::spawn(&tok_site, "http://127.0.0.1:8787", &[]).await.is_err());
        tok_site.worker_token = Some("worker-secret".into());
        tok_site.worker_entries.clear();
        let sup_empty = WorkerSupervisor::spawn(&tok_site, "http://127.0.0.1:8787", &[]).await.unwrap();
        assert!(!sup_empty.view().snapshot().await.managed);
    }

    #[test]
    fn build_worker_env_exports_sandbox_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings: Settings = serde_json::from_value(json!({
            "site": { "id": "test.example.org", "state_dir": dir.path().join("state") },
            "sandbox": {
                "bwrap_bin": "/usr/bin/bwrap",
                "mask_paths": ["/etc/secrets"],
                "harness_state_dirs": ["/var/lib/codex"]
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let env = build_worker_env(
            &site,
            "http://127.0.0.1:8787",
            "codex",
            "codex",
            None,
            None,
            &BTreeMap::new(),
            None,
        );
        assert_eq!(env.get("CHOBITS_BWRAP_BIN").map(String::as_str), Some("/usr/bin/bwrap"));
        assert_eq!(
            env.get("CHOBITS_HARNESS_STATE_DIRS").map(String::as_str),
            Some("/var/lib/codex")
        );
        let masks: Vec<&str> = env
            .get("CHOBITS_SANDBOX_MASK_PATHS")
            .unwrap()
            .split(':')
            .collect();
        assert!(masks.contains(&"/etc/secrets"), "{masks:?}");
    }

    #[test]
    fn supervisor_discovers_omp_and_exports_bin_and_permission() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let workers_dir = dir.path().join("workers");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&workers_dir).unwrap();

        let wrapper_omp = workers_dir.join("omp-chan");
        make_exec(&wrapper_omp, "#!/bin/sh\nexit 0\n");
        let omp_bin = bin_dir.join("omp");
        make_exec(&omp_bin, "#!/bin/sh\nexit 0\n");

        let settings: Settings = serde_json::from_value(json!({
            "site": {
                "id": "test.example.org",
                "state_dir": dir.path().join("state"),
                "workers": {
                    "entries": [
                        { "name": "omp", "harness": "omp" }
                    ]
                }
            },
            "worker": {
                "omp": {
                    "permission": "workspace-write"
                }
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let found = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "omp");
        assert_eq!(found[0].harness, "omp");
        assert_eq!(
            found[0].env.get("CHOBITS_OMP_BIN").map(String::as_str),
            Some(omp_bin.to_str().unwrap())
        );
        assert_eq!(
            found[0].env.get("CHOBITS_OMP_PERMISSION").map(String::as_str),
            Some("workspace-write")
        );
    }

    #[test]
    fn supervisor_discovers_claude_and_exports_bin_and_permission() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let workers_dir = dir.path().join("workers");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&workers_dir).unwrap();

        let wrapper_claude = workers_dir.join("claude-chan");
        make_exec(&wrapper_claude, "#!/bin/sh\nexit 0\n");
        let claude_bin = bin_dir.join("claude");
        make_exec(&claude_bin, "#!/bin/sh\nexit 0\n");

        let settings: Settings = serde_json::from_value(json!({
            "site": {
                "id": "test.example.org",
                "state_dir": dir.path().join("state"),
                "workers": {
                    "entries": [
                        { "name": "claude", "harness": "claude" }
                    ]
                }
            },
            "worker": {
                "claude": {
                    "permission": "workspace-write"
                }
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let found = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "claude");
        assert_eq!(found[0].harness, "claude");
        assert_eq!(
            found[0].env.get("CHOBITS_CLAUDE_BIN").map(String::as_str),
            Some(claude_bin.to_str().unwrap())
        );
        assert_eq!(
            found[0]
                .env
                .get("CHOBITS_CLAUDE_PERMISSION")
                .map(String::as_str),
            Some("workspace-write")
        );
    }

    #[tokio::test]
    async fn supervisor_propagates_worker_preflight_failure_and_stops_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let healthy_wrapper = dir.path().join("mock-healthy");
        let failing_wrapper = dir.path().join("mock-failing");
        let pid_file = dir.path().join("healthy.pid");

        make_exec(
            &healthy_wrapper,
            &format!(
                "#!/bin/sh\necho $$ > {}\nwhile true; do sleep 1; done\n",
                pid_file.display()
            ),
        );
        make_exec(
            &failing_wrapper,
            "#!/bin/sh\necho '[chobits-worker] preflight failed (agy): Error: not signed in' >&2\nexit 78\n",
        );

        let settings: Settings = serde_json::from_value(json!({
            "site": {
                "id": "test.example.org",
                "state_dir": dir.path().join("state"),
                "workers": {
                    "entries": [
                        {
                            "name": "codex",
                            "wrapper": healthy_wrapper.to_string_lossy(),
                            "harness": "codex"
                        },
                        {
                            "name": "agy",
                            "wrapper": failing_wrapper.to_string_lossy(),
                            "harness": "agy"
                        }
                    ]
                }
            },
            "worker": {
                "token": "test-worker-token"
            }
        }))
        .unwrap();
        let site = settings.site().unwrap();
        let err = match WorkerSupervisor::spawn(&site, "http://127.0.0.1:8787", &[]).await {
            Ok(_) => panic!("expected WorkerSupervisor::spawn to fail when worker preflight exits 78"),
            Err(err) => err,
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("Error: not signed in"), "unexpected error: {msg}");
        assert!(msg.contains("78"), "unexpected error: {msg}");

        if pid_file.is_file() {
            let pid_str = std::fs::read_to_string(&pid_file).unwrap();
            let pid: i32 = pid_str.trim().parse().unwrap();
            let mut stopped = false;
            for _ in 0..40 {
                let status = std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .status();
                if matches!(status, Ok(st) if !st.success()) {
                    stopped = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(stopped, "healthy sibling worker pid {pid} should have been terminated");
        }
    }
}
