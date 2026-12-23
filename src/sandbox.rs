//! Shared child-process sandboxing (`bubblewrap`) and environment scrubbing helpers (`worker-spec.md` §5.1-5.2).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Configuration for isolating sandboxed child commands via `bubblewrap`.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub bwrap_bin: Option<String>,
    pub mask_paths: Vec<PathBuf>,
    pub harness_state_dirs: Vec<PathBuf>,
}

/// Normalize a raw permission string to a canonical sandbox tier (`"read-only"`, `"workspace-write"`, `"full-access"`).
pub fn normalize_sandbox_permission(raw: &str) -> &'static str {
    let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
    match norm.as_str() {
        "read-only" | "readonly" | "read" | "ro" => "read-only",
        "workspace-write" | "write" | "rw" => "workspace-write",
        _ => "full-access",
    }
}

fn is_broad_root_mask(path: &Path) -> bool {
    let raw_canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for fixed in ["/", "/run", "/run/user", "/tmp", "/home", "/var"] {
        let fp = Path::new(fixed);
        if path == fp || raw_canon == fp {
            return true;
        }
        if let Ok(fc) = std::fs::canonicalize(fp)
            && raw_canon == fc
        {
            return true;
        }
    }
    for var in [
        "HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
    ] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty()
        {
            let vp = PathBuf::from(val);
            if path == vp || raw_canon == vp {
                return true;
            }
            if let Ok(vc) = std::fs::canonicalize(&vp)
                && raw_canon == vc
            {
                return true;
            }
        }
    }
    false
}

/// Wrap `cmd` in a permission-tiered `bubblewrap` invocation (`worker-spec.md` §5.2).
/// Returns `cmd.to_vec()` unchanged if `cfg.bwrap_bin` is unset/empty.
pub fn build_sandboxed_command(
    cmd: &[String],
    effective_permission: &str,
    turn_working_dir: &Path,
    workspaces_root: &Path,
    state_dir: Option<&Path>,
    cfg: &SandboxConfig,
) -> Vec<String> {
    let Some(bwrap_bin) = cfg
        .bwrap_bin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return cmd.to_vec();
    };

    let tier = normalize_sandbox_permission(effective_permission);
    let canon_turn_dir = std::fs::canonicalize(turn_working_dir)
        .unwrap_or_else(|_| turn_working_dir.to_path_buf());

    let mut raw_masks: Vec<PathBuf> = cfg.mask_paths.clone();
    raw_masks.push(PathBuf::from("/run/spire"));
    raw_masks.push(PathBuf::from("/run/openbao"));
    raw_masks.push(PathBuf::from("/run/chobits"));
    raw_masks.push(PathBuf::from("/run/credentials"));
    for cred_var in ["CREDENTIALS_DIRECTORY", "CHOBITS_WORKER_TOKEN_FILE"] {
        if let Some(val) = std::env::var_os(cred_var)
            && !val.is_empty()
        {
            let p = PathBuf::from(val);
            if !is_broad_root_mask(&p) {
                raw_masks.push(p);
            }
        }
    }
    if let Some(runtime_dir) = std::env::var_os("CHOBITS_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        let rt = PathBuf::from(runtime_dir);
        if is_broad_root_mask(&rt) {
            raw_masks.push(rt.join("proxy"));
        } else {
            raw_masks.push(rt);
        }
    }
    if let Some(proxy_sock) = std::env::var_os("CHOBITS_PROXY_SOCKET")
        && let Some(parent) = Path::new(&proxy_sock).parent()
        && !parent.as_os_str().is_empty()
        && !is_broad_root_mask(parent)
    {
        raw_masks.push(parent.to_path_buf());
    }
    raw_masks.push(workspaces_root.to_path_buf());
    if let Ok(cwd) = std::env::current_dir() {
        raw_masks.push(cwd.join(".chobits"));
    }
    if let Some(sd) = state_dir {
        raw_masks.push(sd.to_path_buf());
    }

    let mut seen_masks = HashSet::new();
    let mut masks = Vec::new();
    for m in raw_masks {
        if m.exists() {
            let canon = std::fs::canonicalize(&m).unwrap_or(m);
            if seen_masks.insert(canon.clone()) {
                masks.push(canon);
            }
        }
    }

    let mut wrapped: Vec<String> = vec![bwrap_bin.to_owned()];
    if tier == "full-access" {
        wrapped.extend(["--bind", "/", "/"].into_iter().map(str::to_owned));
    } else {
        wrapped.extend(
            ["--ro-bind", "/", "/", "--tmpfs", "/tmp"]
                .into_iter()
                .map(str::to_owned),
        );
    }

    wrapped.extend(
        ["--unshare-pid", "--dev", "/dev", "--proc", "/proc"]
            .into_iter()
            .map(str::to_owned),
    );

    if matches!(tier, "workspace-write" | "read-only") {
        let mut seen_state_dirs = HashSet::new();
        for d in &cfg.harness_state_dirs {
            if d.exists() {
                let canon_d = std::fs::canonicalize(d).unwrap_or_else(|_| d.clone());
                if seen_state_dirs.insert(canon_d.clone())
                    && !masks.iter().any(|m| canon_d.starts_with(m))
                {
                    let s = canon_d.to_string_lossy().into_owned();
                    wrapped.push("--bind".into());
                    wrapped.push(s.clone());
                    wrapped.push(s);
                }
            }
        }
    }

    for m in &masks {
        let ms = m.to_string_lossy().into_owned();
        if m.is_dir() {
            wrapped.push("--tmpfs".into());
            wrapped.push(ms);
        } else if m.is_file() {
            wrapped.push("--ro-bind".into());
            wrapped.push("/dev/null".into());
            wrapped.push(ms);
        }
    }

    let turn_str = canon_turn_dir.to_string_lossy().into_owned();
    if tier == "read-only" {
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
    wrapped
}

/// Returns true for environment variables holding SPIFFE, SPIRE, OpenBao, Vault, MCP config,
/// auth proxy tokens, database, or Chobits credentials that must never be inherited by child processes.
pub fn is_sensitive_sandbox_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.contains("SPIFFE")
        || upper.contains("SPIRE")
        || upper.starts_with("BAO_")
        || upper.starts_with("VAULT_")
        || upper.starts_with("CHOBITS_BAO")
        || upper.starts_with("CHOBITS_MCP")
        || upper.starts_with("CHOBITS_TLS_")
        || upper.starts_with("CHOBITS_DATABASE_")
        || matches!(
            upper.as_str(),
            "CHOBITS_CONFIG_FILE"
                | "CHOBITS_WORKER_TOKEN"
                | "CHOBITS_WORKER_TOKEN_FILE"
                | "CHOBITS_AUTH_PROXY_TOKEN"
                | "CREDENTIALS_DIRECTORY"
                | "DATABASE_URL"
        )
}

/// Removes all sensitive Chobits, SPIFFE, SPIRE, OpenBao, MCP, auth proxy, and database env vars from a child command.
pub fn scrub_sensitive_child_env(cmd: &mut Command) {
    for (raw_key, _) in std::env::vars_os() {
        if raw_key.to_str().is_some_and(is_sensitive_sandbox_env) {
            cmd.env_remove(&raw_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SandboxConfig, build_sandboxed_command, is_sensitive_sandbox_env};

    #[test]
    fn sensitive_sandbox_env_scrubber_filters_credentials_and_allows_normal_vars() {
        for sensitive in [
            "CHOBITS_CONFIG_FILE",
            "CHOBITS_SPIFFE_SOCKET",
            "CHOBITS_BAO_URL",
            "CHOBITS_MCP_SERVERS",
            "CHOBITS_WORKER_TOKEN",
            "CHOBITS_WORKER_TOKEN_FILE",
            "CHOBITS_AUTH_PROXY_TOKEN",
            "chobits_auth_proxy_token",
            "CREDENTIALS_DIRECTORY",
            "credentials_directory",
            "CHOBITS_TLS_KEY",
            "CHOBITS_DATABASE_URL",
            "BAO_TOKEN",
            "DATABASE_URL",
            "vault_addr",
        ] {
            assert!(
                is_sensitive_sandbox_env(sensitive),
                "expected {sensitive} to be scrubbed"
            );
        }
        for allowed in ["PATH", "HOME", "CODEX_HOME", "RUST_LOG", "USER"] {
            assert!(
                !is_sensitive_sandbox_env(allowed),
                "expected {allowed} to remain allowed"
            );
        }
    }

    #[test]
    fn build_sandboxed_command_covers_tiers_and_mask_ordering() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let workspaces_root = state_dir.join("workspaces");
        let turn_dir = workspaces_root.join("th-1");
        let harness_dir = tmp.path().join("codex-home");
        let masked_harness_sub = state_dir.join("secret-sub");
        let secret_file = tmp.path().join("secret.key");
        std::fs::create_dir_all(&turn_dir).unwrap();
        std::fs::create_dir_all(&harness_dir).unwrap();
        std::fs::create_dir_all(&masked_harness_sub).unwrap();
        std::fs::write(&secret_file, "top-secret").unwrap();

        let cfg = SandboxConfig {
            bwrap_bin: Some("/usr/bin/bwrap".into()),
            mask_paths: vec![secret_file.clone()],
            harness_state_dirs: vec![harness_dir.clone(), masked_harness_sub.clone()],
        };
        let cmd = vec!["codex".into(), "--json".into()];

        // 1. workspace-write: ro-bind / /, tmpfs /tmp, bind harness_dir (not masked_harness_sub),
        //    mask state_dir/workspaces/secret.key, bind turn_dir LAST.
        let ww = build_sandboxed_command(
            &cmd,
            "workspace-write",
            &turn_dir,
            &workspaces_root,
            Some(&state_dir),
            &cfg,
        );
        assert_eq!(ww[0..6], ["/usr/bin/bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp"]);
        let canon_harness = std::fs::canonicalize(&harness_dir).unwrap().to_string_lossy().into_owned();
        let canon_masked_sub = std::fs::canonicalize(&masked_harness_sub).unwrap().to_string_lossy().into_owned();
        let canon_turn = std::fs::canonicalize(&turn_dir).unwrap().to_string_lossy().into_owned();
        let canon_ws = std::fs::canonicalize(&workspaces_root).unwrap().to_string_lossy().into_owned();
        let canon_secret = std::fs::canonicalize(&secret_file).unwrap().to_string_lossy().into_owned();
        assert!(ww.windows(3).any(|w| w == ["--bind", &canon_harness, &canon_harness]));
        assert!(!ww.iter().any(|a| a == &canon_masked_sub));
        assert!(ww.windows(3).any(|w| w == ["--ro-bind", "/dev/null", &canon_secret]));
        let ws_mask_idx = ww.windows(2).position(|w| w == ["--tmpfs", &canon_ws]).unwrap();
        let turn_bind_idx = ww.windows(3).position(|w| w == ["--bind", &canon_turn, &canon_turn]).unwrap();
        assert!(ws_mask_idx < turn_bind_idx);

        // 2. read-only: ro-bind turn_dir LAST.
        let ro = build_sandboxed_command(&cmd, "read-only", &turn_dir, &workspaces_root, Some(&state_dir), &cfg);
        assert!(ro.windows(3).any(|w| w == ["--ro-bind", &canon_turn, &canon_turn]));

        // 3. full-access: bind / /
        let fa = build_sandboxed_command(&cmd, "full-access", &turn_dir, &workspaces_root, Some(&state_dir), &cfg);
        assert_eq!(fa[0..4], ["/usr/bin/bwrap", "--bind", "/", "/"]);

        // 4. Unset bwrap_bin returns raw command
        let raw = build_sandboxed_command(
            &cmd,
            "read-only",
            &turn_dir,
            &workspaces_root,
            Some(&state_dir),
            &SandboxConfig {
                bwrap_bin: None,
                mask_paths: vec![],
                harness_state_dirs: vec![],
            },
        );
        assert_eq!(raw, cmd);
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn bwrap_masks_proxy_socket_parent_directory_when_configured() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let ws_root = state_dir.join("workspaces");
        let turn_dir = ws_root.join("th-1");
        let proxy_dir = tmp.path().join("proxy-dir");
        std::fs::create_dir_all(&turn_dir).unwrap();
        std::fs::create_dir_all(&proxy_dir).unwrap();
        let proxy_sock = proxy_dir.join("http.sock");
        let prev = std::env::var_os("CHOBITS_PROXY_SOCKET");
        unsafe {
            std::env::set_var("CHOBITS_PROXY_SOCKET", &proxy_sock);
        }
        let cfg = SandboxConfig {
            bwrap_bin: Some("/usr/bin/bwrap".into()),
            mask_paths: vec![],
            harness_state_dirs: vec![],
        };
        let cmd = vec!["codex".to_owned()];
        let wrapped = build_sandboxed_command(
            &cmd,
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            &cfg,
        );
        match prev {
            Some(v) => unsafe { std::env::set_var("CHOBITS_PROXY_SOCKET", v) },
            None => unsafe { std::env::remove_var("CHOBITS_PROXY_SOCKET") },
        }
        let canon_proxy = std::fs::canonicalize(&proxy_dir)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(wrapped.windows(2).any(|w| w == ["--tmpfs", &canon_proxy]));
    }

    #[test]
    fn bwrap_skips_broad_xdg_runtime_root_and_masks_chobits_runtime_subdir() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let ws_root = state_dir.join("workspaces");
        let turn_dir = ws_root.join("th-1");
        let xdg_rt = tmp.path().join("xdg-runtime");
        let rt_subdir = xdg_rt.join("chobits");
        std::fs::create_dir_all(&turn_dir).unwrap();
        std::fs::create_dir_all(&rt_subdir).unwrap();
        let broad_sock = xdg_rt.join("http.sock");

        let prev_xdg = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_rt = std::env::var_os("CHOBITS_RUNTIME_DIR");
        let prev_sock = std::env::var_os("CHOBITS_PROXY_SOCKET");
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", &xdg_rt);
            std::env::set_var("CHOBITS_RUNTIME_DIR", &rt_subdir);
            std::env::set_var("CHOBITS_PROXY_SOCKET", &broad_sock);
        }
        let cfg = SandboxConfig {
            bwrap_bin: Some("/usr/bin/bwrap".into()),
            mask_paths: vec![],
            harness_state_dirs: vec![],
        };
        let cmd = vec!["codex".to_owned()];
        let wrapped = build_sandboxed_command(
            &cmd,
            "workspace-write",
            &turn_dir,
            &ws_root,
            Some(&state_dir),
            &cfg,
        );
        match prev_xdg {
            Some(v) => unsafe { std::env::set_var("XDG_RUNTIME_DIR", v) },
            None => unsafe { std::env::remove_var("XDG_RUNTIME_DIR") },
        }
        match prev_rt {
            Some(v) => unsafe { std::env::set_var("CHOBITS_RUNTIME_DIR", v) },
            None => unsafe { std::env::remove_var("CHOBITS_RUNTIME_DIR") },
        }
        match prev_sock {
            Some(v) => unsafe { std::env::set_var("CHOBITS_PROXY_SOCKET", v) },
            None => unsafe { std::env::remove_var("CHOBITS_PROXY_SOCKET") },
        }

        let canon_xdg = std::fs::canonicalize(&xdg_rt)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let canon_rt = std::fs::canonicalize(&rt_subdir)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!wrapped.windows(2).any(|w| w == ["--tmpfs", &canon_xdg]));
        assert!(wrapped.windows(2).any(|w| w == ["--tmpfs", &canon_rt]));
    }
}
