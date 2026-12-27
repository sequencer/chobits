//! Environment scrubbing, bubblewrap command wrapping, dedicated OS spawner thread,
//! process-group cleanup, and bounded lossy-UTF-8 stream line readers.

use crate::config::{expand_user, is_executable_file, realpath_best_effort, which};
use crate::types::{VALID_PERMISSIONS, WorkerError, decode_utf8_lossy, truncate_valid_utf8};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock, mpsc};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

const STREAM_CHUNK_SIZE: usize = 65_536;
const KILL_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MIN_TERMINATE_GRACE: Duration = Duration::from_millis(50);
const POST_SIGKILL_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// Environment scrubbing
// ---------------------------------------------------------------------------

/// Return `true` for env vars that must never leak into harness child processes.
pub fn is_sensitive_sandbox_env(key: &str) -> bool {
    let u = key.to_uppercase();
    u.contains("SPIFFE")
        || u.contains("SPIRE")
        || u.starts_with("BAO_")
        || u.starts_with("VAULT_")
        || u.starts_with("CHOBITS_BAO")
        || u.starts_with("CHOBITS_MCP")
        || u.starts_with("CHOBITS_TLS_")
        || u.starts_with("CHOBITS_DATABASE_")
        || matches!(
            u.as_str(),
            "CHOBITS_CONFIG_FILE"
                | "CHOBITS_WORKER_TOKEN"
                | "CHOBITS_WORKER_TOKEN_FILE"
                | "CHOBITS_SECRETS_KEY_FILE"
                | "CHOBITS_AGENT_TOKEN"
                | "CHOBITS_AUTH_PROXY_TOKEN"
                | "CHOBITS_AGENT_URL"
                | "CHOBITS_AGENT_URL_FILE"
                | "CREDENTIALS_DIRECTORY"
                | "DATABASE_URL"
        )
}

/// Return a copy of `parent_env` (default process environment) with sensitive variables removed.
pub fn scrub_child_environment(
    parent_env: Option<&HashMap<String, String>>,
) -> HashMap<String, String> {
    match parent_env {
        Some(env) => env
            .iter()
            .filter(|(k, _)| !is_sensitive_sandbox_env(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        None => std::env::vars()
            .filter(|(k, _)| !is_sensitive_sandbox_env(k))
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Bubblewrap filesystem sandboxing
// ---------------------------------------------------------------------------

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn abs_norm(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn is_path_inside(child: &Path, parent: &Path) -> bool {
    child.starts_with(parent)
}

fn collect_broad_roots<F>(get_env: &F) -> Vec<String>
where
    F: Fn(&str) -> Option<String>,
{
    let mut roots: Vec<String> = ["/", "/run", "/run/user", "/tmp", "/home", "/var", "/var/lib", "/etc"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for var in [
        "HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
    ] {
        if let Some(val) = get_env(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                roots.push(trimmed.to_owned());
            }
        }
    }
    roots
}

fn is_broad_root_mask(path: &Path, broad_roots: &[String]) -> bool {
    let expanded = expand_user(&path_to_string(path));
    let norm = abs_norm(&expanded);
    let canon = realpath_best_effort(&norm);
    for root in broad_roots {
        let root_norm = abs_norm(&expand_user(root));
        if norm == root_norm || canon == realpath_best_effort(&root_norm) {
            return true;
        }
    }
    false
}

/// Wrap `cmd` in `bubblewrap` per `docs/worker-spec.md` Section 5.2.
#[allow(clippy::too_many_arguments)]
pub fn build_sandboxed_command(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    harness_state_dirs: &[String],
    process_cwd: Option<&Path>,
) -> Result<Vec<String>, WorkerError> {
    build_sandboxed_command_for_slot(
        cmd,
        effective_permission,
        turn_working_dir,
        workspaces_root,
        state_dir,
        None,
        None,
        bwrap_bin,
        configured_mask_paths,
        harness_state_dirs,
        process_cwd,
    )
}

/// Wrap `cmd` in `bubblewrap` with per-slot credential isolation:
/// - `accounts_root` (if it exists) is ALWAYS masked via `--tmpfs` across ALL permission tiers
///   (`read-only`, `workspace-write`, AND `full-access`).
/// - When `active_slot_home` is `Some`, ONLY `active_slot_home` is bind-mounted writable
///   (`--bind <slot_home> <slot_home>`) AFTER all masks, right alongside the active turn workspace.
#[allow(clippy::too_many_arguments)]
pub fn build_sandboxed_command_for_slot(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    active_slot_home: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    harness_state_dirs: &[String],
    process_cwd: Option<&Path>,
) -> Result<Vec<String>, WorkerError> {
    build_sandboxed_command_for_slot_with_bridge(
        cmd,
        effective_permission,
        turn_working_dir,
        workspaces_root,
        state_dir,
        accounts_root,
        active_slot_home,
        None,
        bwrap_bin,
        configured_mask_paths,
        harness_state_dirs,
        process_cwd,
    )
}

/// Like [`build_sandboxed_command_for_slot`], plus read-only bind-mount of the private
/// per-session `CHOBITS_AGENT_URL_FILE` directory AFTER all `--tmpfs` masks (Finding 9).
#[allow(clippy::too_many_arguments)]
pub fn build_sandboxed_command_for_slot_with_bridge(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    active_slot_home: Option<&Path>,
    agent_bridge_dir: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    harness_state_dirs: &[String],
    process_cwd: Option<&Path>,
) -> Result<Vec<String>, WorkerError> {
    build_sandboxed_command_with_env_and_slot(
        cmd,
        effective_permission,
        turn_working_dir,
        workspaces_root,
        state_dir,
        accounts_root,
        active_slot_home,
        agent_bridge_dir,
        bwrap_bin,
        configured_mask_paths,
        harness_state_dirs,
        process_cwd,
        |key| std::env::var(key).ok(),
    )
}

/// Wrap an interactive CLI login command in `bubblewrap` with read-only root,
/// all sensitive roots (`workspaces_root`, `state_dir`, `accounts_root`, `/run/chobits`, etc.)
/// masked via `--tmpfs`, and ONLY `<staging_home>` bind-mounted writable.
#[allow(clippy::too_many_arguments)]
pub fn build_login_sandboxed_command(
    cmd: &[String],
    staging_home: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    process_cwd: Option<&Path>,
) -> Result<Vec<String>, WorkerError> {
    build_login_sandboxed_command_with_env(
        cmd,
        staging_home,
        workspaces_root,
        state_dir,
        accounts_root,
        bwrap_bin,
        configured_mask_paths,
        process_cwd,
        |key| std::env::var(key).ok(),
    )
}

/// Runtime capability tier detected for `bubblewrap` (especially inside `systemd-nspawn` containers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BwrapCapability {
    /// Full PID + `/proc` + mount namespace isolation (`--unshare-pid --dev /dev --proc /proc`).
    Full,
    /// Mount-only isolation (`--dev /dev` + `--tmpfs` masks without remounting `/proc`),
    /// suitable for containers (`systemd-nspawn --private-users=pick`) where masked `/proc` blocks `procfs`.
    MountOnly,
    /// `bwrap` binary missing or user/mount namespaces blocked by container seccomp/capabilities.
    Unavailable,
}

fn find_probe_noop_command() -> Option<Vec<String>> {
    for candidate in [
        "/run/current-system/sw/bin/true",
        "/usr/bin/true",
        "/bin/true",
    ] {
        let p = Path::new(candidate);
        if is_executable_file(p) {
            return Some(vec![candidate.to_owned()]);
        }
    }
    if let Some(p) = which("true") {
        return Some(vec![p.to_string_lossy().into_owned()]);
    }
    for sh in ["/run/current-system/sw/bin/sh", "/bin/sh"] {
        if is_executable_file(Path::new(sh)) {
            return Some(vec![sh.to_owned(), "-c".to_owned(), ":".to_owned()]);
        }
    }
    which("sh").map(|p| vec![p.to_string_lossy().into_owned(), "-c".to_owned(), ":".to_owned()])
}

/// Probe `bwrap_bin` once per binary path and cache the supported isolation tier.
pub fn probe_bwrap_capability(bwrap_bin: &str) -> BwrapCapability {
    static CACHE: OnceLock<Mutex<HashMap<String, BwrapCapability>>> = OnceLock::new();
    let trimmed = bwrap_bin.trim();
    if trimmed.is_empty() {
        return BwrapCapability::Unavailable;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&cached) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(trimmed)
    {
        return cached;
    }

    let resolved_bwrap = if trimmed.contains('/') {
        let p = Path::new(trimmed);
        is_executable_file(p).then(|| trimmed.to_owned())
    } else {
        which(trimmed).map(|p| p.to_string_lossy().into_owned())
    };
    let Some(bin) = resolved_bwrap else {
        tracing::warn!(
            bwrap_bin = %trimmed,
            "bwrap binary not found; falling back to directory/env isolation"
        );
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(trimmed.to_owned(), BwrapCapability::Unavailable);
        return BwrapCapability::Unavailable;
    };
    let Some(noop_cmd) = find_probe_noop_command() else {
        return BwrapCapability::Unavailable;
    };

    let run_probe = |extra_flags: &[&str]| -> bool {
        Command::new(&bin)
            .args(["--ro-bind", "/", "/"])
            .args(extra_flags)
            .arg("--")
            .args(&noop_cmd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    };

    let detected = if run_probe(&["--unshare-pid", "--dev", "/dev", "--proc", "/proc"]) {
        BwrapCapability::Full
    } else if run_probe(&["--dev", "/dev"]) {
        tracing::warn!(
            "bwrap /proc remount blocked by container; falling back to mount-only bwrap (--tmpfs masks active)"
        );
        BwrapCapability::MountOnly
    } else {
        tracing::warn!(
            "bwrap unavailable in container environment; falling back to directory/env isolation"
        );
        BwrapCapability::Unavailable
    };

    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(trimmed.to_owned(), detected);
    detected
}

fn resolve_effective_bwrap(bwrap_bin: Option<&str>) -> Option<(String, BwrapCapability)> {
    let raw = bwrap_bin.map(str::trim).filter(|s| !s.is_empty())?;
    let auto_target = if raw.eq_ignore_ascii_case("auto") {
        Some("bwrap")
    } else if raw.len() >= 5 && raw[..5].eq_ignore_ascii_case("auto:") {
        let rest = raw[5..].trim();
        Some(if rest.is_empty() { "bwrap" } else { rest })
    } else {
        None
    };

    if let Some(candidate) = auto_target {
        let resolved = if candidate.contains('/') {
            candidate.to_owned()
        } else {
            match which(candidate) {
                Some(p) => p.to_string_lossy().into_owned(),
                None => {
                    let _ = probe_bwrap_capability(candidate);
                    return None;
                }
            }
        };
        match probe_bwrap_capability(&resolved) {
            BwrapCapability::Full => Some((resolved, BwrapCapability::Full)),
            BwrapCapability::MountOnly => Some((resolved, BwrapCapability::MountOnly)),
            BwrapCapability::Unavailable => None,
        }
    } else {
        Some((raw.to_owned(), BwrapCapability::Full))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_login_sandboxed_command_with_env<F>(
    cmd: &[String],
    staging_home: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    process_cwd: Option<&Path>,
    get_env: F,
) -> Result<Vec<String>, WorkerError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some((bwrap, capability)) = resolve_effective_bwrap(bwrap_bin) else {
        return Ok(cmd.to_vec());
    };
    let canon_staging = realpath_best_effort(&abs_norm(staging_home));
    let cwd_base = match process_cwd {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let cwd_real = realpath_best_effort(&abs_norm(&cwd_base));
    let broad_roots = collect_broad_roots(&get_env);

    let masks = collect_sandbox_masks(
        workspaces_root,
        state_dir,
        accounts_root,
        configured_mask_paths,
        &cwd_real,
        &broad_roots,
        &get_env,
    );

    let mut wrapped: Vec<String> = vec![
        bwrap,
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--tmpfs".into(),
        "/tmp".into(),
    ];
    if capability == BwrapCapability::Full {
        wrapped.extend(
            ["--unshare-pid", "--dev", "/dev", "--proc", "/proc"]
                .into_iter()
                .map(str::to_owned),
        );
    } else {
        wrapped.extend(["--dev", "/dev"].into_iter().map(str::to_owned));
    }

    for m in &masks {
        let ms = path_to_string(m);
        if m.is_dir() {
            wrapped.push("--tmpfs".into());
            wrapped.push(ms);
        } else if m.is_file() {
            wrapped.push("--ro-bind".into());
            wrapped.push("/dev/null".into());
            wrapped.push(ms);
        }
    }

    let staging_str = path_to_string(&canon_staging);
    wrapped.push("--bind".into());
    wrapped.push(staging_str.clone());
    wrapped.push(staging_str.clone());
    wrapped.push("--chdir".into());
    wrapped.push(staging_str);
    wrapped.push("--die-with-parent".into());
    wrapped.push("--".into());
    wrapped.extend(cmd.iter().cloned());
    Ok(wrapped)
}

/// Use the same broad-root checks for paths from the shared file and the process environment.
pub(crate) fn safe_runtime_masks(
    runtime_dir: Option<&str>,
    sockets: [Option<&str>; 2],
    get_env: &impl Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let roots = collect_broad_roots(get_env);
    let mut masks = Vec::new();
    if let Some(dir) = runtime_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let path = expand_user(dir);
        if is_broad_root_mask(&path, &roots) {
            masks.push(path.join("proxy"));
        } else {
            masks.push(path);
        }
    }
    for socket in sockets.into_iter().flatten() {
        if let Some(parent) = expand_user(socket.trim()).parent()
            && !parent.as_os_str().is_empty()
            && !is_broad_root_mask(parent, &roots)
        {
            masks.push(parent.to_path_buf());
        }
    }
    masks
}

fn collect_sandbox_masks<F>(
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    configured_mask_paths: &[String],
    cwd_real: &Path,
    broad_roots: &[String],
    get_env: &F,
) -> Vec<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    let mut raw_masks: Vec<PathBuf> = configured_mask_paths
        .iter()
        .map(|m| expand_user(m))
        .collect();
    raw_masks.push(PathBuf::from("/run/spire"));
    raw_masks.push(PathBuf::from("/run/openbao"));
    raw_masks.push(PathBuf::from("/run/chobits"));
    raw_masks.push(PathBuf::from("/run/credentials"));
    raw_masks.push(expand_user(&path_to_string(workspaces_root)));
    raw_masks.push(cwd_real.join(".chobits"));

    for cred_var in [
        "CREDENTIALS_DIRECTORY",
        "CHOBITS_WORKER_TOKEN_FILE",
        "CHOBITS_SECRETS_KEY_FILE",
    ] {
        if let Some(raw_val) = get_env(cred_var) {
            let trimmed = raw_val.trim();
            if !trimmed.is_empty() {
                let expanded = expand_user(trimmed);
                if !is_broad_root_mask(&expanded, broad_roots) {
                    raw_masks.push(expanded);
                }
            }
        }
    }

    let runtime = get_env("CHOBITS_RUNTIME_DIR").or_else(|| {
        get_env("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.trim().is_empty())
            .map(|dir| format!("{}/chobits", dir.trim()))
    });
    raw_masks.extend(safe_runtime_masks(
        runtime.as_deref(),
        [
            get_env("CHOBITS_AUTH_GATEWAY_SOCKET").as_deref(),
            get_env("CHOBITS_ADMIN_SOCKET").as_deref(),
        ],
        get_env,
    ));
    if let Some(sd) = state_dir {
        raw_masks.push(expand_user(&path_to_string(sd)));
    }
    if let Some(ar) = accounts_root {
        raw_masks.push(expand_user(&path_to_string(ar)));
    }

    let mut masks: Vec<PathBuf> = Vec::new();
    let mut seen_masks: HashSet<PathBuf> = HashSet::new();
    for expanded in raw_masks {
        if !expanded.exists() {
            continue;
        }
        let canon_m = realpath_best_effort(&abs_norm(&expanded));
        if canon_m.exists() && seen_masks.insert(canon_m.clone()) {
            masks.push(canon_m);
        }
    }
    masks
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_sandboxed_command_with_env<F>(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    harness_state_dirs: &[String],
    process_cwd: Option<&Path>,
    get_env: F,
) -> Result<Vec<String>, WorkerError>
where
    F: Fn(&str) -> Option<String>,
{
    build_sandboxed_command_with_env_and_slot(
        cmd,
        effective_permission,
        turn_working_dir,
        workspaces_root,
        state_dir,
        None,
        None,
        None,
        bwrap_bin,
        configured_mask_paths,
        harness_state_dirs,
        process_cwd,
        get_env,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_sandboxed_command_with_env_and_slot<F>(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    accounts_root: Option<&Path>,
    active_slot_home: Option<&Path>,
    agent_bridge_dir: Option<&Path>,
    bwrap_bin: Option<&str>,
    configured_mask_paths: &[String],
    harness_state_dirs: &[String],
    process_cwd: Option<&Path>,
    get_env: F,
) -> Result<Vec<String>, WorkerError>
where
    F: Fn(&str) -> Option<String>,
{
    if !VALID_PERMISSIONS.contains(&effective_permission) {
        return Err(WorkerError::Config(format!(
            "Invalid effective_permission: {effective_permission:?}"
        )));
    }
    let Some((bwrap, capability)) = resolve_effective_bwrap(bwrap_bin) else {
        if matches!(effective_permission, "read-only" | "workspace-write") {
            let has_outer_isolation = get_env("CHOBITS_OUTER_ISOLATION")
                .map(|v| v.trim() == "1")
                .unwrap_or(false);
            if !has_outer_isolation {
                return Err(WorkerError::Preflight(format!(
                    "bwrap is required to enforce '{effective_permission}' isolation (set CHOBITS_BWRAP_BIN or explicitly assert CHOBITS_OUTER_ISOLATION=1)"
                )));
            }
        }
        return Ok(cmd.to_vec());
    };

    let canon_turn_dir = realpath_best_effort(&abs_norm(turn_working_dir));
    let cwd_base = match process_cwd {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let cwd_real = realpath_best_effort(&abs_norm(&cwd_base));
    let broad_roots = collect_broad_roots(&get_env);

    let masks = collect_sandbox_masks(
        workspaces_root,
        state_dir,
        accounts_root,
        configured_mask_paths,
        &cwd_real,
        &broad_roots,
        &get_env,
    );

    // 1. Permission-tiered root filesystem mount
    let mut wrapped: Vec<String> = if effective_permission == "full-access" {
        vec![bwrap, "--bind".into(), "/".into(), "/".into()]
    } else {
        vec![
            bwrap,
            "--ro-bind".into(),
            "/".into(),
            "/".into(),
            "--tmpfs".into(),
            "/tmp".into(),
        ]
    };

    // 2. PID & device isolation (--unshare-pid MUST precede --proc /proc; omitted in MountOnly container mode)
    if capability == BwrapCapability::Full {
        wrapped.extend(
            ["--unshare-pid", "--dev", "/dev", "--proc", "/proc"]
                .into_iter()
                .map(str::to_owned),
        );
    } else {
        wrapped.extend(["--dev", "/dev"].into_iter().map(str::to_owned));
    }

    // 3. Under workspace-write / read-only, bind-mount harness_state_dirs writable
    //    (skip global harness_state_dirs when isolated to a dedicated account slot home).
    if active_slot_home.is_none()
        && matches!(effective_permission, "workspace-write" | "read-only")
    {
        let mut seen_state_dirs: HashSet<PathBuf> = HashSet::new();
        for raw_d in harness_state_dirs {
            let expanded = expand_user(raw_d);
            if !expanded.exists() {
                continue;
            }
            let canon_d = realpath_best_effort(&abs_norm(&expanded));
            if !canon_d.exists() || !seen_state_dirs.insert(canon_d.clone()) {
                continue;
            }
            if !masks.iter().any(|m| is_path_inside(&canon_d, m)) {
                let ds = path_to_string(&canon_d);
                wrapped.push("--bind".into());
                wrapped.push(ds.clone());
                wrapped.push(ds);
            }
        }
    }

    // 4. Mask secrets, site state, sibling workspaces, and accounts_root (ALL tiers!)
    for m in &masks {
        let ms = path_to_string(m);
        if m.is_dir() {
            wrapped.push("--tmpfs".into());
            wrapped.push(ms);
        } else if m.is_file() {
            wrapped.push("--ro-bind".into());
            wrapped.push("/dev/null".into());
            wrapped.push(ms);
        }
    }

    // 5. Mount ONLY the active slot home (writable), private agent bridge URL dir (read-only),
    //    and active turn's workspace LAST (after masks).
    if let Some(slot_home) = active_slot_home {
        let canon_slot = realpath_best_effort(&abs_norm(slot_home));
        let slot_str = path_to_string(&canon_slot);
        wrapped.push("--bind".into());
        wrapped.push(slot_str.clone());
        wrapped.push(slot_str);
    }
    if let Some(bridge_dir) = agent_bridge_dir {
        let canon_bridge = realpath_best_effort(&abs_norm(bridge_dir));
        if canon_bridge.exists() {
            let bstr = path_to_string(&canon_bridge);
            wrapped.push("--ro-bind".into());
            wrapped.push(bstr.clone());
            wrapped.push(bstr);
        }
    }

    let turn_str = path_to_string(&canon_turn_dir);
    if effective_permission == "read-only" {
        wrapped.push("--ro-bind".into());
    } else {
        wrapped.push("--bind".into());
    }
    wrapped.push(turn_str.clone());
    wrapped.push(turn_str.clone());

    wrapped.push("--chdir".into());
    wrapped.push(turn_str);
    wrapped.push("--die-with-parent".into());
    wrapped.push("--".into());
    wrapped.extend(cmd.iter().cloned());
    Ok(wrapped)
}

// ---------------------------------------------------------------------------
// Dedicated OS spawner thread & process-group cleanup
// ---------------------------------------------------------------------------

struct SpawnJob {
    cmd: Command,
    reply: mpsc::Sender<io::Result<Child>>,
}

/// Dedicated process-lifetime spawner OS thread so `PR_SET_PDEATHSIG` binds to a
/// long-lived thread rather than an ephemeral caller thread.
pub struct ProcessSpawner {
    tx: Mutex<mpsc::Sender<SpawnJob>>,
    thread_id: ThreadId,
}

impl Default for ProcessSpawner {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessSpawner {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<SpawnJob>();
        let handle = std::thread::Builder::new()
            .name("chobits-spawner".to_owned())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let SpawnJob { mut cmd, reply } = job;
                    let result = cmd.spawn();
                    // Explicitly drop Command before replying so parent-side fd duplicates
                    // (e.g. PTY slave fds) are closed before spawn_command returns.
                    drop(cmd);
                    let _ = reply.send(result);
                }
            })
            .expect("failed to spawn chobits-spawner thread");
        let thread_id = handle.thread().id();
        Self {
            tx: Mutex::new(tx),
            thread_id,
        }
    }

    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Execute `cmd.spawn()` on the dedicated spawner OS thread without altering `pre_exec`.
    pub fn spawn_command(&self, mut cmd: Command) -> io::Result<Child> {
        if std::thread::current().id() == self.thread_id {
            return cmd.spawn();
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(SpawnJob {
                cmd,
                reply: reply_tx,
            })
            .map_err(|_| {
                io::Error::new(io::ErrorKind::BrokenPipe, "ProcessSpawner thread stopped")
            })?;
        reply_rx.recv().map_err(|_| {
            io::Error::new(io::ErrorKind::BrokenPipe, "ProcessSpawner dropped reply")
        })?
    }

    /// Spawn `cmd` on the dedicated spawner OS thread with new session/`setpgid` and
    /// Linux `PR_SET_PDEATHSIG(SIGTERM)`.
    pub fn spawn(
        &self,
        cmd: &[String],
        cwd: Option<&Path>,
        env: Option<&HashMap<String, String>>,
        stdin_cfg: Stdio,
        stdout_cfg: Stdio,
        stderr_cfg: Stdio,
    ) -> io::Result<Child> {
        let (program, args) = cmd.split_first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "command must not be empty")
        })?;
        let mut command = Command::new(program);
        command.args(args);
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        if let Some(env_map) = env {
            command.env_clear();
            command.envs(env_map);
        }
        command.stdin(stdin_cfg).stdout(stdout_cfg).stderr(stderr_cfg);

        // SAFETY: Captured before fork; only async-signal-safe libc calls run in pre_exec.
        let expected_ppid: libc::pid_t = unsafe { libc::getpid() };
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() == -1 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EPERM) {
                        if libc::setpgid(0, 0) == -1 {
                            return Err(io::Error::last_os_error());
                        }
                    } else {
                        return Err(err);
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    let rc = libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGTERM as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                    );
                    if rc != 0 {
                        libc::_exit(127);
                    }
                    if libc::getppid() != expected_ppid {
                        libc::_exit(127);
                    }
                }
                let _ = expected_ppid;
                Ok(())
            });
        }

        self.spawn_command(command)
    }
}

/// Return the process-lifetime singleton [`ProcessSpawner`].
pub fn get_default_spawner() -> &'static ProcessSpawner {
    static DEFAULT_SPAWNER: OnceLock<ProcessSpawner> = OnceLock::new();
    DEFAULT_SPAWNER.get_or_init(ProcessSpawner::new)
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat_is_zombie_or_dead(stat: &str) -> bool {
    // Format: "<pid> (<comm>) <state> ..."; comm may contain spaces and ')', so split on the last ')'.
    let Some((_, after_comm)) = stat.rsplit_once(')') else {
        return false;
    };
    matches!(after_comm.trim_start().as_bytes().first(), Some(b'Z' | b'X'))
}

#[cfg(target_os = "linux")]
fn is_linux_zombie_or_dead(pid: libc::pid_t) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    parse_proc_stat_is_zombie_or_dead(&stat)
}

fn process_alive(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        #[cfg(target_os = "linux")]
        if is_linux_zombie_or_dead(pid) {
            return false;
        }
        true
    } else {
        io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

fn resolve_target_pgid(pid: libc::pid_t) -> libc::pid_t {
    let self_pgid = unsafe { libc::getpgrp() };
    let pgid = unsafe { libc::getpgid(pid) };
    if pgid > 0 && pgid != self_pgid {
        pgid
    } else {
        0
    }
}

fn send_group_signal(pgid: libc::pid_t, fallback_pid: libc::pid_t, sig: libc::c_int) {
    if pgid > 0 {
        let rc = unsafe { libc::kill(-pgid, sig) };
        if rc == 0 {
            return;
        }
        let err = io::Error::last_os_error().raw_os_error();
        if err == Some(libc::ESRCH) {
            return;
        }
    }
    if fallback_pid > 0 {
        unsafe {
            libc::kill(fallback_pid, sig);
        }
    }
}

/// Terminate a process group by PID: `SIGTERM` -> poll `kill(pid, 0)` up to `grace` -> `SIGKILL`.
pub fn terminate_process_group(pid: u32, grace: Duration) {
    if pid == 0 {
        return;
    }
    let Ok(pid_i32) = libc::pid_t::try_from(pid) else {
        return;
    };
    if !process_alive(pid_i32) {
        return;
    }
    let pgid = resolve_target_pgid(pid_i32);
    send_group_signal(pgid, pid_i32, libc::SIGTERM);

    let deadline = Instant::now() + grace.max(MIN_TERMINATE_GRACE);
    while Instant::now() < deadline {
        if !process_alive(pid_i32) {
            return;
        }
        std::thread::sleep(KILL_POLL_INTERVAL);
    }
    if !process_alive(pid_i32) {
        return;
    }
    send_group_signal(pgid, pid_i32, libc::SIGKILL);
}

/// Terminate a child's entire process group (`-pgid`): `SIGTERM` -> `grace` -> `SIGKILL`,
/// then perform a bounded reap wait.
pub fn terminate_child_process_group(child: &mut Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let Ok(pid_i32) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    if pid_i32 <= 0 {
        return;
    }
    let pgid = resolve_target_pgid(pid_i32);
    send_group_signal(pgid, pid_i32, libc::SIGTERM);

    let deadline = Instant::now() + grace.max(MIN_TERMINATE_GRACE);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(KILL_POLL_INTERVAL),
            Err(_) => return,
        }
    }
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }

    send_group_signal(pgid, pid_i32, libc::SIGKILL);

    let kill_deadline = Instant::now() + POST_SIGKILL_WAIT_TIMEOUT;
    while Instant::now() < kill_deadline {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(KILL_POLL_INTERVAL),
            Err(_) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// Stdin delivery & bounded lossy-UTF-8 stream line readers
// ---------------------------------------------------------------------------

/// Write `prompt` UTF-8 bytes to `stdin` and flush.
pub fn deliver_prompt_stdin(stdin: &mut ChildStdin, prompt: &str) -> io::Result<()> {
    stdin.write_all(prompt.as_bytes())?;
    stdin.flush()
}

/// Write `prompt` UTF-8 bytes to `stdin`, flush, and drop `stdin` to send EOF.
pub fn deliver_prompt_stdin_owned(mut stdin: ChildStdin, prompt: &str) -> io::Result<()> {
    let result = deliver_prompt_stdin(&mut stdin, prompt);
    drop(stdin);
    result
}

fn emit_stream_line<F: FnMut(String)>(buf: &mut Vec<u8>, max_line_bytes: usize, on_line: &mut F) {
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if !buf.is_empty() {
        let decoded = decode_utf8_lossy(buf);
        let line = truncate_valid_utf8(&decoded, max_line_bytes);
        buf.clear();
        on_line(line);
    } else {
        buf.clear();
    }
}

/// Read `stream` chunk-by-chunk (64 KiB) with lossy UTF-8 decoding and a bounded per-line cap.
///
/// Lines longer than `max_line_bytes` are truncated and remaining bytes up to the next `\n`
/// are discarded. Empty lines (after stripping trailing `\r`) are skipped.
pub fn read_stream_lines<R: Read, F: FnMut(String)>(
    mut stream: R,
    mut on_line: F,
    max_line_bytes: usize,
) {
    let mut chunk = vec![0u8; STREAM_CHUNK_SIZE];
    let mut buf: Vec<u8> = Vec::new();
    let mut discarding = false;

    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let slice = &chunk[..n];
        let mut start = 0;
        while start < slice.len() {
            match slice[start..].iter().position(|&b| b == b'\n') {
                None => {
                    let segment = &slice[start..];
                    if !discarding {
                        let remaining = max_line_bytes.saturating_sub(buf.len());
                        if segment.len() > remaining {
                            if remaining > 0 {
                                buf.extend_from_slice(&segment[..remaining]);
                            }
                            discarding = true;
                        } else {
                            buf.extend_from_slice(segment);
                        }
                    }
                    break;
                }
                Some(rel_nl) => {
                    let nl = start + rel_nl;
                    let segment = &slice[start..nl];
                    if !discarding {
                        let remaining = max_line_bytes.saturating_sub(buf.len());
                        if segment.len() > remaining {
                            if remaining > 0 {
                                buf.extend_from_slice(&segment[..remaining]);
                            }
                        } else {
                            buf.extend_from_slice(segment);
                        }
                    }
                    emit_stream_line(&mut buf, max_line_bytes, &mut on_line);
                    discarding = false;
                    start = nl + 1;
                }
            }
        }
    }

    if !buf.is_empty() {
        emit_stream_line(&mut buf, max_line_bytes, &mut on_line);
    }
}

/// Start separate concurrent reader threads for child stdout and stderr pipes.
pub fn stream_process_pipes(
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    on_stdout: Option<Box<dyn FnMut(String) + Send>>,
    on_stderr: Option<Box<dyn FnMut(String) + Send>>,
    max_stdout_line_bytes: usize,
    max_stderr_line_bytes: usize,
) -> (Option<JoinHandle<()>>, Option<JoinHandle<()>>) {
    let t_out = match (stdout, on_stdout) {
        (Some(stream), Some(cb)) => Some(std::thread::spawn(move || {
            read_stream_lines(stream, cb, max_stdout_line_bytes);
        })),
        _ => None,
    };
    let t_err = match (stderr, on_stderr) {
        (Some(stream), Some(cb)) => Some(std::thread::spawn(move || {
            read_stream_lines(stream, cb, max_stderr_line_bytes);
        })),
        _ => None,
    };
    (t_out, t_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MAX_FRAME_LINE_BYTES;
    use std::fs;
    use std::sync::Arc;

    fn find_flag_value(args: &[String], value: &str) -> Option<usize> {
        args.iter().position(|a| a == value)
    }

    #[test]
    fn env_scrubbing_removes_sensitive_keys() {
        let mut env = HashMap::new();
        for (k, v) in [
            ("PATH", "/usr/bin"),
            ("OPENAI_API_KEY", "sk-keep"),
            ("CHOBITS_SPIFFE_SOCKET", "/run/spire/agent.sock"),
            ("SPIRE_AGENT_PATH", "/run/spire"),
            ("BAO_TOKEN", "s.bao"),
            ("VAULT_TOKEN", "s.vault"),
            ("CHOBITS_BAO_ADDR", "http://127.0.0.1:8200"),
            ("CHOBITS_MCP_TOKEN", "mcp-tok"),
            ("CHOBITS_TLS_KEY", "pem"),
            ("CHOBITS_DATABASE_PASS", "pw"),
            ("CHOBITS_CONFIG_FILE", "/etc/chobits.json"),
            ("CHOBITS_WORKER_TOKEN", "wk-tok"),
            ("CHOBITS_WORKER_TOKEN_FILE", "/etc/chobits/worker-token"),
            ("CHOBITS_AGENT_TOKEN", "agent-tok"),
            ("CHOBITS_AUTH_PROXY_TOKEN", "proxy-tok"),
            ("CREDENTIALS_DIRECTORY", "/run/credentials/chobits-worker@codex.service"),
            ("DATABASE_URL", "sqlite://db"),
        ] {
            env.insert(k.to_owned(), v.to_owned());
        }

        let scrubbed = scrub_child_environment(Some(&env));
        assert_eq!(scrubbed.len(), 2);
        assert_eq!(scrubbed.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            scrubbed.get("OPENAI_API_KEY").map(String::as_str),
            Some("sk-keep")
        );
        assert!(is_sensitive_sandbox_env("my_spiffe_var"));
        assert!(is_sensitive_sandbox_env("spire_endpoint"));
        assert!(is_sensitive_sandbox_env("bao_role_id"));
        assert!(is_sensitive_sandbox_env("chobits_worker_token"));
        assert!(is_sensitive_sandbox_env("chobits_worker_token_file"));
        assert!(is_sensitive_sandbox_env("credentials_directory"));
        assert!(!is_sensitive_sandbox_env("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn bwrap_tiers_ordering_masks_and_broad_root_safety() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ws_root = root.join("workspaces");
        let turn_dir = ws_root.join("th-1");
        fs::create_dir_all(&turn_dir).unwrap();
        fs::create_dir_all(ws_root.join("th-2")).unwrap();
        let state_dir = root.join("site-state");
        fs::create_dir_all(&state_dir).unwrap();
        let cwd_dir = root.join("cwd");
        let cwd_chobits = cwd_dir.join(".chobits");
        fs::create_dir_all(&cwd_chobits).unwrap();
        let secret_file = root.join("secret.key");
        fs::write(&secret_file, "secret").unwrap();
        let harness_state = root.join("codex-home");
        fs::create_dir_all(&harness_state).unwrap();
        let masked_sub_state = state_dir.join("nested-harness");
        fs::create_dir_all(&masked_sub_state).unwrap();

        let base_cmd = vec!["codex".to_owned(), "app-server".to_owned()];

        // 1. workspace-write tier
        let cmd_ww = build_sandboxed_command_with_env(
            &base_cmd,
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[path_to_string(&secret_file)],
            &[
                path_to_string(&harness_state),
                path_to_string(&masked_sub_state),
            ],
            Some(&cwd_dir),
            |_| None,
        )
        .unwrap();

        assert_eq!(
            &cmd_ww[..6],
            &["/usr/bin/bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp"]
        );
        assert!(
            find_flag_value(&cmd_ww, "--unshare-pid").unwrap()
                < find_flag_value(&cmd_ww, "--proc").unwrap()
        );

        let canon_hs = path_to_string(&realpath_best_effort(&harness_state));
        assert!(cmd_ww.contains(&canon_hs));
        let canon_nested = path_to_string(&realpath_best_effort(&masked_sub_state));
        assert!(!cmd_ww.contains(&canon_nested));

        let canon_sf = path_to_string(&realpath_best_effort(&secret_file));
        let sf_idx = find_flag_value(&cmd_ww, &canon_sf).unwrap();
        assert_eq!(&cmd_ww[sf_idx - 2..sf_idx], &["--ro-bind", "/dev/null"]);

        for masked_dir in [&ws_root, &state_dir, &cwd_chobits] {
            let canon_md = path_to_string(&realpath_best_effort(masked_dir));
            let md_idx = find_flag_value(&cmd_ww, &canon_md).unwrap();
            assert_eq!(cmd_ww[md_idx - 1], "--tmpfs");
        }

        let canon_turn = path_to_string(&realpath_best_effort(&turn_dir));
        let chdir_idx = find_flag_value(&cmd_ww, "--chdir").unwrap();
        assert_eq!(
            &cmd_ww[chdir_idx - 3..chdir_idx],
            &["--bind", canon_turn.as_str(), canon_turn.as_str()]
        );
        assert_eq!(
            &cmd_ww[chdir_idx..],
            &[
                "--chdir",
                canon_turn.as_str(),
                "--die-with-parent",
                "--",
                "codex",
                "app-server",
            ]
        );

        // 2. read-only tier mounts turn_working_dir LAST with --ro-bind
        let cmd_ro = build_sandboxed_command_with_env(
            &["agy".to_owned()],
            "read-only",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[],
            &[path_to_string(&harness_state)],
            Some(&cwd_dir),
            |_| None,
        )
        .unwrap();
        let chdir_ro = find_flag_value(&cmd_ro, "--chdir").unwrap();
        assert_eq!(
            &cmd_ro[chdir_ro - 3..chdir_ro],
            &["--ro-bind", canon_turn.as_str(), canon_turn.as_str()]
        );

        // 3. full-access tier uses --bind / / and skips harness_state_dirs
        let cmd_fa = build_sandboxed_command_with_env(
            &["codex".to_owned()],
            "full-access",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[],
            &[path_to_string(&harness_state)],
            Some(&cwd_dir),
            |_| None,
        )
        .unwrap();
        assert_eq!(&cmd_fa[..4], &["/usr/bin/bwrap", "--bind", "/", "/"]);
        assert!(!cmd_fa.contains(&canon_hs));

        // 4. No bwrap_bin fails preflight for read-only/workspace-write unless CHOBITS_OUTER_ISOLATION=1; invalid permission returns Err
        assert!(matches!(
            build_sandboxed_command_with_env(
                &["codex".to_owned()],
                "read-only",
                &turn_dir,
                &ws_root,
                None,
                None,
                &[],
                &[],
                Some(&cwd_dir),
                |_| None,
            ),
            Err(WorkerError::Preflight(_))
        ));
        assert_eq!(
            build_sandboxed_command_with_env(
                &["codex".to_owned()],
                "read-only",
                &turn_dir,
                &ws_root,
                None,
                None,
                &[],
                &[],
                Some(&cwd_dir),
                |k| (k == "CHOBITS_OUTER_ISOLATION").then(|| "1".to_owned()),
            )
            .unwrap(),
            vec!["codex"]
        );
        assert!(
            build_sandboxed_command_with_env(
                &["codex".to_owned()],
                "invalid",
                &turn_dir,
                &ws_root,
                None,
                Some("/usr/bin/bwrap"),
                &[],
                &[],
                Some(&cwd_dir),
                |_| None,
            )
            .is_err()
        );

        // 5. CHOBITS_AUTH_GATEWAY_SOCKET parent directory is masked via --tmpfs
        let proxy_dir = root.join("proxy-sock-dir");
        fs::create_dir_all(&proxy_dir).unwrap();
        let proxy_sock = proxy_dir.join("http.sock");
        let cmd_proxy = build_sandboxed_command_with_env(
            &["codex".to_owned()],
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[],
            &[],
            Some(&cwd_dir),
            |k| (k == "CHOBITS_AUTH_GATEWAY_SOCKET").then(|| path_to_string(&proxy_sock)),
        )
        .unwrap();
        let canon_proxy = path_to_string(&realpath_best_effort(&proxy_dir));
        let idx_proxy = find_flag_value(&cmd_proxy, &canon_proxy).unwrap();
        assert_eq!(cmd_proxy[idx_proxy - 1], "--tmpfs");

        // 6. Broad XDG_RUNTIME_DIR is NOT masked, while CHOBITS_RUNTIME_DIR subdir IS masked
        let xdg_rt = root.join("xdg-runtime");
        let rt_sub = xdg_rt.join("chobits");
        fs::create_dir_all(&rt_sub).unwrap();
        let xdg_sock = xdg_rt.join("http.sock");
        let cmd_rt = build_sandboxed_command_with_env(
            &["codex".to_owned()],
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[],
            &[],
            Some(&cwd_dir),
            |k| match k {
                "XDG_RUNTIME_DIR" => Some(path_to_string(&xdg_rt)),
                "CHOBITS_RUNTIME_DIR" => Some(path_to_string(&rt_sub)),
                "CHOBITS_AUTH_GATEWAY_SOCKET" => Some(path_to_string(&xdg_sock)),
                _ => None,
            },
        )
        .unwrap();
        assert!(!cmd_rt.contains(&path_to_string(&realpath_best_effort(&xdg_rt))));
        let canon_rt = path_to_string(&realpath_best_effort(&rt_sub));
        let idx_rt = find_flag_value(&cmd_rt, &canon_rt).unwrap();
        assert_eq!(cmd_rt[idx_rt - 1], "--tmpfs");

        // 7. When CHOBITS_RUNTIME_DIR is itself a broad root, mask <rt>/proxy instead
        let rt_proxy = xdg_rt.join("proxy");
        fs::create_dir_all(&rt_proxy).unwrap();
        let cmd_rt_broad = build_sandboxed_command_with_env(
            &["codex".to_owned()],
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            Some("/usr/bin/bwrap"),
            &[],
            &[],
            Some(&cwd_dir),
            |k| match k {
                "XDG_RUNTIME_DIR" | "CHOBITS_RUNTIME_DIR" => Some(path_to_string(&xdg_rt)),
                _ => None,
            },
        )
        .unwrap();
        assert!(!cmd_rt_broad.contains(&path_to_string(&realpath_best_effort(&xdg_rt))));
        let canon_rt_proxy = path_to_string(&realpath_best_effort(&rt_proxy));
        let idx_rt_proxy = find_flag_value(&cmd_rt_broad, &canon_rt_proxy).unwrap();
        assert_eq!(cmd_rt_broad[idx_rt_proxy - 1], "--tmpfs");
    }

    #[test]
    fn dedicated_spawner_thread_pgid_and_stream_readers() {
        let spawner = Arc::new(ProcessSpawner::new());
        assert_ne!(spawner.thread_id(), std::thread::current().id());

        let spawner_ref = Arc::clone(&spawner);
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let child_slot_clone = Arc::clone(&child_slot);

        let ephemeral = std::thread::spawn(move || {
            let cmd = vec![
                "sh".to_owned(),
                "-c".to_owned(),
                concat!(
                    "printf '%s\\n' \"$$\"; ",
                    "printf 'ok-\\377-line\\n'; ",
                    "printf 'err-\\376-line\\n' >&2; ",
                    "sleep 10"
                )
                .to_owned(),
            ];
            let child = spawner_ref
                .spawn(
                    &cmd,
                    None,
                    None,
                    Stdio::piped(),
                    Stdio::piped(),
                    Stdio::piped(),
                )
                .unwrap();
            *child_slot_clone.lock().unwrap() = Some(child);
        });
        ephemeral.join().unwrap();

        let mut child = child_slot.lock().unwrap().take().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        assert!(child.try_wait().unwrap().is_none());

        let pid = child.id() as libc::pid_t;
        unsafe {
            assert_eq!(libc::getpgid(pid), pid);
            assert_eq!(libc::getsid(pid), pid);
            assert_ne!(libc::getsid(pid), libc::getsid(libc::getpid()));
        }

        let out_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let err_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let out_sink = Arc::clone(&out_lines);
        let err_sink = Arc::clone(&err_lines);

        let (t_out, t_err) = stream_process_pipes(
            child.stdout.take(),
            child.stderr.take(),
            Some(Box::new(move |line| out_sink.lock().unwrap().push(line))),
            Some(Box::new(move |line| err_sink.lock().unwrap().push(line))),
            MAX_FRAME_LINE_BYTES,
            MAX_FRAME_LINE_BYTES,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if out_lines.lock().unwrap().len() >= 2 && err_lines.lock().unwrap().len() >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        terminate_child_process_group(&mut child, Duration::from_millis(300));
        if let Some(h) = t_out {
            h.join().unwrap();
        }
        if let Some(h) = t_err {
            h.join().unwrap();
        }

        assert!(child.try_wait().unwrap().is_some());
        let captured_out = out_lines.lock().unwrap().clone();
        let captured_err = err_lines.lock().unwrap().clone();
        assert!(captured_out.contains(&pid.to_string()));
        assert!(captured_out.contains(&"ok-\u{fffd}-line".to_owned()));
        assert!(captured_err.contains(&"err-\u{fffd}-line".to_owned()));
    }

    #[test]
    fn terminate_process_group_kills_and_handles_dead_pid() {
        terminate_process_group(0, Duration::from_millis(50));

        let mut child = get_default_spawner()
            .spawn(
                &["sh".to_owned(), "-c".to_owned(), "sleep 10".to_owned()],
                None,
                None,
                Stdio::null(),
                Stdio::null(),
                Stdio::null(),
            )
            .unwrap();
        let pid = child.id();
        terminate_process_group(pid, Duration::from_millis(200));
        let status = child.wait().unwrap();
        assert!(!status.success());
        terminate_process_group(pid, Duration::from_millis(50));
    }

    #[test]
    fn deliver_prompt_stdin_sends_utf8_and_eof() {
        let mut child = get_default_spawner()
            .spawn(
                &["cat".to_owned()],
                None,
                None,
                Stdio::piped(),
                Stdio::piped(),
                Stdio::null(),
            )
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        deliver_prompt_stdin_owned(stdin, "hello 🦀 world").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "hello 🦀 world");
    }

    #[test]
    fn read_stream_lines_handles_crlf_lossy_utf8_truncation_and_oversized_discard() {
        // Basic \r\n, blank lines, lossy UTF-8, trailing bytes without newline
        let mut raw = Vec::new();
        raw.extend_from_slice(b"first\r\n\r\n\nsecond\r\r\nbad-\xff-utf8\ntrailing");
        let mut lines = Vec::new();
        read_stream_lines(raw.as_slice(), |l| lines.push(l), 64);
        assert_eq!(lines, vec!["first", "second", "bad-\u{fffd}-utf8", "trailing"]);

        // Oversized line spanning multiple 64 KiB chunks is truncated and remainder discarded
        let mut big = vec![b'a'; STREAM_CHUNK_SIZE + 500];
        big.push(b'\n');
        big.extend_from_slice(b"after-big\n");
        let mut big_lines = Vec::new();
        read_stream_lines(big.as_slice(), |l| big_lines.push(l), 1024);
        assert_eq!(big_lines.len(), 2);
        assert_eq!(big_lines[0].len(), 1024);
        assert!(big_lines[0].bytes().all(|b| b == b'a'));
        assert_eq!(big_lines[1], "after-big");

        // Multi-byte UTF-8 boundary truncation preserves valid UTF-8 <= max_line_bytes
        let mut emojis = Vec::new();
        for _ in 0..(70 * 1024) {
            emojis.extend_from_slice("😀".as_bytes());
        }
        emojis.push(b'\n');
        let mut emoji_lines = Vec::new();
        read_stream_lines(
            emojis.as_slice(),
            |l| emoji_lines.push(l),
            MAX_FRAME_LINE_BYTES,
        );
        assert_eq!(emoji_lines.len(), 1);
        assert!(emoji_lines[0].len() <= MAX_FRAME_LINE_BYTES);
        assert_eq!(emoji_lines[0].len() % 4, 0);

        // Partial multi-byte sequence cut at max_line_bytes still stays <= max_line_bytes
        let mut cut = Vec::new();
        cut.extend_from_slice("ab".as_bytes());
        cut.extend_from_slice("😀".as_bytes());
        cut.push(b'\n');
        let mut cut_lines = Vec::new();
        read_stream_lines(cut.as_slice(), |l| cut_lines.push(l), 4);
        assert_eq!(cut_lines.len(), 1);
        assert!(cut_lines[0].len() <= 4);
    }

    #[test]
    fn proc_stat_zombie_and_dead_detection() {
        assert!(parse_proc_stat_is_zombie_or_dead("42 (sleep) Z 1 42 42 0"));
        assert!(parse_proc_stat_is_zombie_or_dead("42 (my (weird) proc) X 1 42"));
        assert!(!parse_proc_stat_is_zombie_or_dead("42 (sleep) S 1 42 42 0"));
        assert!(!parse_proc_stat_is_zombie_or_dead("42 (proc) R 1 42 42 0"));
        assert!(!parse_proc_stat_is_zombie_or_dead("malformed"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_alive_returns_false_for_zombie_child() {
        let mut child = Command::new("sh")
            .args(["-c", "exit 0"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !is_linux_zombie_or_dead(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!process_alive(pid));
        let start = Instant::now();
        terminate_process_group(child.id(), Duration::from_secs(2));
        assert!(start.elapsed() < Duration::from_millis(500));
        let _ = child.wait();
    }

    #[test]
    fn bwrap_masks_accounts_root_across_all_tiers_and_binds_only_active_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ws_root = root.join("workspaces");
        let turn_dir = ws_root.join("th-1");
        fs::create_dir_all(&turn_dir).unwrap();
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let accounts_root = root.join("accounts");
        let slot_a = accounts_root.join("codex").join("slot-a").join("home");
        let slot_b = accounts_root.join("codex").join("slot-b").join("home");
        fs::create_dir_all(&slot_a).unwrap();
        fs::create_dir_all(&slot_b).unwrap();
        let global_codex = root.join("global-codex");
        fs::create_dir_all(&global_codex).unwrap();

        let canon_accounts = path_to_string(&realpath_best_effort(&accounts_root));
        let canon_slot_a = path_to_string(&realpath_best_effort(&slot_a));
        let canon_slot_b = path_to_string(&realpath_best_effort(&slot_b));
        let canon_global = path_to_string(&realpath_best_effort(&global_codex));

        for tier in ["read-only", "workspace-write", "full-access"] {
            let cmd = build_sandboxed_command_with_env_and_slot(
                &["codex".to_owned(), "app-server".to_owned()],
                tier,
                &turn_dir,
                &ws_root,
                Some(&state_dir),
                Some(&accounts_root),
                Some(&slot_a),
                None,
                Some("/usr/bin/bwrap"),
                &[],
                &[path_to_string(&global_codex)],
                Some(root),
                |_| None,
            )
            .unwrap();

            // accounts_root MUST be masked with --tmpfs across ALL tiers (including full-access!)
            let mask_idx = find_flag_value(&cmd, &canon_accounts)
                .unwrap_or_else(|| panic!("accounts_root missing on tier {tier}: {cmd:?}"));
            assert_eq!(cmd[mask_idx - 1], "--tmpfs", "tier {tier}");

            // Active slot A MUST be bind-mounted writable AFTER the accounts_root mask!
            let slot_a_idx = find_flag_value(&cmd, &canon_slot_a)
                .unwrap_or_else(|| panic!("slot_a missing on tier {tier}: {cmd:?}"));
            assert!(
                slot_a_idx > mask_idx,
                "active slot bind must come AFTER accounts_root --tmpfs mask on tier {tier}"
            );
            assert_eq!(cmd[slot_a_idx - 1], "--bind", "tier {tier}");
            assert_eq!(cmd[slot_a_idx + 1], canon_slot_a, "tier {tier}");

            // Sibling slot B and global harness state dir must NEVER be bind-mounted!
            assert!(!cmd.contains(&canon_slot_b), "tier {tier} leaked slot_b");
            assert!(
                !cmd.contains(&canon_global),
                "tier {tier} mounted global harness_state_dir when slot active"
            );
        }

        // Login sandbox masks workspaces_root, state_dir, accounts_root and mounts only staging_home.
        let staging = accounts_root.join("codex").join(".staging-l1").join("home");
        fs::create_dir_all(&staging).unwrap();
        let login_cmd = build_login_sandboxed_command_with_env(
            &["codex".to_owned(), "login".to_owned(), "--device-auth".to_owned()],
            &staging,
            &ws_root,
            Some(&state_dir),
            Some(&accounts_root),
            Some("/usr/bin/bwrap"),
            &[],
            Some(root),
            |_| None,
        )
        .unwrap();
        assert_eq!(&login_cmd[..4], &["/usr/bin/bwrap", "--ro-bind", "/", "/"]);
        let mask_idx = find_flag_value(&login_cmd, &canon_accounts).unwrap();
        assert_eq!(login_cmd[mask_idx - 1], "--tmpfs");
        let canon_staging = path_to_string(&realpath_best_effort(&staging));
        let st_idx = find_flag_value(&login_cmd, &canon_staging).unwrap();
        assert!(st_idx > mask_idx);
        assert_eq!(login_cmd[st_idx - 1], "--bind");
    }

    #[test]
    fn bwrap_auto_probe_full_mount_only_and_nspawn_fallback() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ws_root = root.join("workspaces");
        let turn_dir = ws_root.join("th-auto");
        let accounts_root = root.join("accounts");
        let slot_a = accounts_root.join("codex").join("slot-a").join("home");
        fs::create_dir_all(&turn_dir).unwrap();
        fs::create_dir_all(&slot_a).unwrap();

        let sh_bin = ["/run/current-system/sw/bin/sh", "/bin/sh"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .unwrap_or("/bin/sh");

        // 1. Full bwrap supported
        let bwrap_full = root.join("fake-bwrap-full.sh");
        fs::write(&bwrap_full, format!("#!{sh_bin}\nexit 0\n")).unwrap();
        fs::set_permissions(&bwrap_full, fs::Permissions::from_mode(0o755)).unwrap();

        // 2. Container with masked /proc (--proc fails EPERM, mount-only succeeds)
        let bwrap_mount_only = root.join("fake-bwrap-nspawn-mount.sh");
        fs::write(
            &bwrap_mount_only,
            format!(
                "#!{sh_bin}\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"--proc\" ]; then exit 1; fi\ndone\nexit 0\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&bwrap_mount_only, fs::Permissions::from_mode(0o755)).unwrap();

        // 3. Locked-down container where bwrap namespaces are completely blocked
        let bwrap_blocked = root.join("fake-bwrap-blocked.sh");
        fs::write(&bwrap_blocked, format!("#!{sh_bin}\nexit 1\n")).unwrap();
        fs::set_permissions(&bwrap_blocked, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            probe_bwrap_capability(&path_to_string(&bwrap_full)),
            BwrapCapability::Full
        );
        assert_eq!(
            probe_bwrap_capability(&path_to_string(&bwrap_mount_only)),
            BwrapCapability::MountOnly
        );
        assert_eq!(
            probe_bwrap_capability(&path_to_string(&bwrap_blocked)),
            BwrapCapability::Unavailable
        );

        let raw_cmd = vec!["codex".to_owned(), "app-server".to_owned()];

        // MountOnly omits --unshare-pid and --proc /proc while preserving --tmpfs accounts_root mask!
        let mount_auto_spec = format!("auto:{}", bwrap_mount_only.display());
        let cmd_mount = build_sandboxed_command_for_slot(
            &raw_cmd,
            "full-access",
            &turn_dir,
            &ws_root,
            None,
            Some(&accounts_root),
            Some(&slot_a),
            Some(&mount_auto_spec),
            &[],
            &[],
            Some(root),
        )
        .unwrap();
        assert_eq!(cmd_mount[0], path_to_string(&bwrap_mount_only));
        assert!(!cmd_mount.iter().any(|a| a == "--unshare-pid"));
        assert!(!cmd_mount.iter().any(|a| a == "--proc"));
        let canon_accounts = path_to_string(&realpath_best_effort(&accounts_root));
        let mask_idx = find_flag_value(&cmd_mount, &canon_accounts).unwrap();
        assert_eq!(cmd_mount[mask_idx - 1], "--tmpfs");

        // Unavailable falls back cleanly to unwrapped command without failing startup or turns!
        let blocked_auto_spec = format!("auto:{}", bwrap_blocked.display());
        let cmd_fallback = build_sandboxed_command_for_slot(
            &raw_cmd,
            "full-access",
            &turn_dir,
            &ws_root,
            None,
            Some(&accounts_root),
            Some(&slot_a),
            Some(&blocked_auto_spec),
            &[],
            &[],
            Some(root),
        )
        .unwrap();
        assert_eq!(cmd_fallback, raw_cmd);

        // Missing/unavailable bwrap fails preflight for read-only and workspace-write unless CHOBITS_OUTER_ISOLATION=1
        for tier in ["read-only", "workspace-write"] {
            let err = build_sandboxed_command_with_env(
                &raw_cmd,
                tier,
                &turn_dir,
                &ws_root,
                None,
                None,
                &[],
                &[],
                Some(root),
                |_| None,
            )
            .unwrap_err();
            assert!(matches!(err, WorkerError::Preflight(_)));

            let ok = build_sandboxed_command_with_env(
                &raw_cmd,
                tier,
                &turn_dir,
                &ws_root,
                None,
                None,
                &[],
                &[],
                Some(root),
                |k| (k == "CHOBITS_OUTER_ISOLATION").then(|| "1".to_owned()),
            )
            .unwrap();
            assert_eq!(ok, raw_cmd);
        }
    }
}
