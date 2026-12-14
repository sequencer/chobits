//! Local worker discovery (`PATH` / explicit entries) and child process supervision.

use crate::config::SiteSettings;
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{RwLock, watch};
use tokio::task::JoinHandle;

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
        let workers = discover_workers(site, server_url, extra_wrapper_dirs);
        if !workers.is_empty() {
            std::fs::create_dir_all(&site.workspaces_dir).with_context(|| {
                format!(
                    "Creating workspaces directory {}",
                    site.workspaces_dir.display()
                )
            })?;
        }

        let initial_statuses: Vec<WorkerStatus> = workers
            .iter()
            .map(|w| WorkerStatus {
                name: w.name.clone(),
                harness: w.harness.clone(),
                wrapper_path: w.wrapper_path.to_string_lossy().into_owned(),
                state: "starting".into(),
                pid: None,
                restarts: 0,
                last_error: None,
            })
            .collect();

        let statuses = Arc::new(RwLock::new(initial_statuses));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = Vec::with_capacity(workers.len());

        for (idx, worker) in workers.into_iter().enumerate() {
            let rx = shutdown_rx.clone();
            let statuses_ref = Arc::clone(&statuses);
            tasks.push(tokio::spawn(async move {
                supervise_worker(idx, worker, statuses_ref, rx).await;
            }));
        }

        Ok(Self {
            view: WorkerSupervisorView {
                managed: site.managed_workers,
                workspaces_dir: site.workspaces_dir.to_string_lossy().into_owned(),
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

async fn supervise_worker(
    idx: usize,
    worker: ResolvedWorker,
    statuses: Arc<RwLock<Vec<WorkerStatus>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff_secs = 1u64;
    let mut restarts = 0u64;

    loop {
        if *shutdown_rx.borrow() {
            update_status(&statuses, idx, |st| {
                st.state = "stopped".into();
                st.pid = None;
            })
            .await;
            return;
        }

        let started_at = Instant::now();
        let mut cmd = Command::new(&worker.wrapper_path);
        cmd.kill_on_drop(true).stdin(Stdio::null());
        if !worker.env.contains_key("MISAKAS_CONFIG_FILE") {
            cmd.env_remove("MISAKAS_CONFIG_FILE");
        }
        cmd.envs(&worker.env);

        match cmd.spawn() {
            Ok(mut child) => {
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

                let exited_err = tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        tracing::info!(worker = %worker.name, pid = ?pid, "Stopping managed worker");
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        update_status(&statuses, idx, |st| {
                            st.state = "stopped".into();
                            st.pid = None;
                        }).await;
                        return;
                    }
                    res = child.wait() => {
                        match res {
                            Ok(status) => format!("exited with status {status}"),
                            Err(err) => format!("wait failed: {err}"),
                        }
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
    let pythonpath = std::env::var("PYTHONPATH").ok();
    discover_workers_with_env(
        site,
        server_url,
        extra_wrapper_dirs,
        path_var.as_deref(),
        pythonpath.as_deref(),
    )
}

fn build_worker_env(
    site: &SiteSettings,
    server_url: &str,
    name: &str,
    harness: &str,
    wrapper_path: &Path,
    harness_bin: Option<&str>,
    meka_url: Option<&str>,
    permission: Option<&str>,
    extra_env: &BTreeMap<String, String>,
    current_pythonpath: Option<&str>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("MISAKAS_SERVER_URL".into(), server_url.to_owned());
    env.insert("MISAKAS_WORKER_ID".into(), format!("local-{name}"));
    env.insert("MISAKAS_HARNESS_NAME".into(), harness.to_owned());
    env.insert(
        "MISAKAS_WORKSPACES_DIR".into(),
        site.workspaces_dir.to_string_lossy().into_owned(),
    );
    if let Some(tok) = &site.worker_token {
        env.insert("MISAKAS_WORKER_TOKEN".into(), tok.clone());
    }
    if let Some(bin) = harness_bin {
        env.insert("MISAKAS_CODEX_BIN".into(), bin.to_owned());
    }
    if let Some(url) = meka_url {
        env.insert("MISAKAS_MEKA_URL".into(), url.to_owned());
    }
    if let Some(perm) = permission.or(site.default_worker_permission.as_deref()) {
        env.insert("MISAKAS_AGENT_PERMISSION".into(), perm.to_owned());
    }
    if let Some(sandbox) = site.default_codex_sandbox.as_deref() {
        env.insert("MISAKAS_CODEX_SANDBOX".into(), sandbox.to_owned());
    }
    if let Some(policy) = site.default_codex_approval_policy.as_deref() {
        env.insert("MISAKAS_CODEX_APPROVAL_POLICY".into(), policy.to_owned());
    }
    if let Some(mperm) = site.default_meka_permission.as_deref() {
        env.insert("MISAKAS_MEKA_PERMISSION".into(), mperm.to_owned());
    }
    if let Some(parent) = wrapper_path.parent()
        && parent.join("misaka_worker.py").is_file()
    {
        let parent_str = parent.to_string_lossy();
        let merged = match current_pythonpath.map(str::trim).filter(|s| !s.is_empty()) {
            Some(existing)
                if !std::env::split_paths(existing).any(|p| p == parent) =>
            {
                format!("{parent_str}:{existing}")
            }
            Some(existing) => existing.to_owned(),
            None => parent_str.into_owned(),
        };
        env.insert("PYTHONPATH".into(), merged);
    }
    for (k, v) in extra_env {
        env.insert(k.clone(), v.clone());
    }
    env
}

pub fn discover_workers_with_env(
    site: &SiteSettings,
    server_url: &str,
    extra_wrapper_dirs: &[PathBuf],
    path_var: Option<&OsStr>,
    current_pythonpath: Option<&str>,
) -> Vec<ResolvedWorker> {
    if !site.managed_workers {
        return Vec::new();
    }

    let mut resolved = Vec::new();
    for entry in &site.worker_entries {
        if entry.enabled == Some(false) {
            continue;
        }
        let harness = entry
            .harness
            .clone()
            .unwrap_or_else(|| entry.name.clone());
        let default_wrapper = format!("misaka-worker-{}", entry.name);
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

        let harness_bin = entry.harness_bin.as_deref().or_else(|| {
            harness
                .starts_with("codex")
                .then_some(site.default_codex_bin.as_deref())
                .flatten()
        });
        let meka_url = entry.meka_url.as_deref().or_else(|| {
            harness
                .starts_with("meka")
                .then_some(site.default_meka_url.as_deref())
                .flatten()
        });

        let env = build_worker_env(
            site,
            server_url,
            &entry.name,
            &harness,
            &wrapper_path,
            harness_bin,
            meka_url,
            entry.permission.as_deref(),
            &entry.env,
            current_pythonpath,
        );
        resolved.push(ResolvedWorker {
            name: entry.name.clone(),
            harness,
            wrapper_path,
            env,
        });
    }

    if site.auto_discover_workers {
        let has_codex = site
            .worker_entries
            .iter()
            .any(|e| e.name == "codex" || e.harness.as_deref() == Some("codex"));
        if !has_codex
            && let Some(wrapper_path) =
                find_executable_with_path("misaka-worker-codex", path_var, extra_wrapper_dirs)
        {
            let codex_query = site.default_codex_bin.as_deref().unwrap_or("codex");
            if let Some(codex_bin) = find_executable_with_path(codex_query, path_var, &[]) {
                let codex_bin_str = codex_bin.to_string_lossy().into_owned();
                let env = build_worker_env(
                    site,
                    server_url,
                    "codex",
                    "codex",
                    &wrapper_path,
                    Some(&codex_bin_str),
                    None,
                    None,
                    &BTreeMap::new(),
                    current_pythonpath,
                );
                resolved.push(ResolvedWorker {
                    name: "codex".into(),
                    harness: "codex".into(),
                    wrapper_path,
                    env,
                });
            } else {
                tracing::info!(
                    harness_bin = %codex_query,
                    "Found misaka-worker-codex wrapper, but Codex binary was not found; skipping auto-start"
                );
            }
        }

        let has_meka = site
            .worker_entries
            .iter()
            .any(|e| e.name == "meka" || e.harness.as_deref() == Some("meka"));
        if !has_meka
            && let Some(meka_url) = site.default_meka_url.as_deref()
            && let Some(wrapper_path) =
                find_executable_with_path("misaka-worker-meka", path_var, extra_wrapper_dirs)
        {
            let env = build_worker_env(
                site,
                server_url,
                "meka",
                "meka",
                &wrapper_path,
                None,
                Some(meka_url),
                None,
                &BTreeMap::new(),
                current_pythonpath,
            );
            resolved.push(ResolvedWorker {
                name: "meka".into(),
                harness: "meka".into(),
                wrapper_path,
                env,
            });
        }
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
    fn discover_workers_handles_auto_discovery_explicit_entries_and_disabled_mode() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let workers_dir = dir.path().join("workers");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&workers_dir).unwrap();

        let wrapper_codex = workers_dir.join("misaka-worker-codex");
        make_exec(&wrapper_codex, "#!/bin/sh\nexit 0\n");
        std::fs::write(workers_dir.join("misaka_worker.py"), "# lib\n").unwrap();

        let settings: Settings = serde_json::from_value(json!({
            "site": { "state_dir": dir.path().join("state") }
        }))
        .unwrap();
        let site = settings.site().unwrap();

        // Without `codex` in PATH, auto-discovery skips starting the wrapper.
        let none = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
            None,
        );
        assert!(none.is_empty());

        // Once `codex` is on PATH, auto-discovery resolves it and sets PYTHONPATH + workspaces.
        let codex_bin = bin_dir.join("codex");
        make_exec(&codex_bin, "#!/bin/sh\nexit 0\n");
        let found = discover_workers_with_env(
            &site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
            Some("/existing/py"),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "codex");
        assert_eq!(found[0].wrapper_path, wrapper_codex);
        assert_eq!(
            found[0].env.get("MISAKAS_CODEX_BIN").map(String::as_str),
            Some(codex_bin.to_str().unwrap())
        );
        assert_eq!(
            found[0].env.get("PYTHONPATH").map(String::as_str),
            Some(format!("{}:/existing/py", workers_dir.display()).as_str())
        );

        // Explicit entry overrides harness name, disables auto-discover, or disables management.
        let mut custom_site = settings.site().unwrap();
        custom_site.auto_discover_workers = false;
        custom_site.worker_entries = vec![ManagedWorkerSpec {
            name: "review".into(),
            wrapper: Some("misaka-worker-codex".into()),
            harness: Some("codex-review".into()),
            harness_bin: Some(codex_bin.to_string_lossy().into_owned()),
            meka_url: None,
            permission: None,
            enabled: Some(true),
            env: BTreeMap::from([("CUSTOM_VAR".into(), "1".into())]),
        }];
        let explicit = discover_workers_with_env(
            &custom_site,
            "http://127.0.0.1:8787",
            std::slice::from_ref(&workers_dir),
            Some(bin_dir.as_os_str()),
            None,
        );
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].harness, "codex-review");
        assert_eq!(
            explicit[0].env.get("CUSTOM_VAR").map(String::as_str),
            Some("1")
        );

        custom_site.managed_workers = false;
        assert!(
            discover_workers_with_env(
                &custom_site,
                "http://127.0.0.1:8787",
                std::slice::from_ref(&workers_dir),
                Some(bin_dir.as_os_str()),
                None,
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
                "state_dir": dir.path().join("state"),
                "workers": {
                    "managed": true,
                    "auto_discover": false,
                    "entries": [
                        {
                            "name": "mock",
                            "wrapper": wrapper.to_string_lossy(),
                            "harness": "codex"
                        }
                    ]
                }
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
}
