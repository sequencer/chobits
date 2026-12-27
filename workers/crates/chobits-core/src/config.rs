//! Worker configuration loading, permission normalization, and workspace resolution.

use crate::types::{
    ClaimedTurn, DEFAULT_HEARTBEAT_INTERVAL_MS, DEFAULT_LEASE_SECONDS, DEFAULT_MAX_CONCURRENCY,
    DEFAULT_MAX_WARM_SESSIONS, DEFAULT_POLL_INTERVAL_MS, DEFAULT_SESSION_IDLE_TTL_SECS,
    WorkerError, is_valid_lowercase_uuid_v4,
};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Expand leading `~` or `~/` using `HOME`.
pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn expand_user_with(raw: &str, env: &HashMap<String, String>) -> PathBuf {
    if let Some(home) = trimmed_env(env, "HOME") {
        if raw == "~" {
            return PathBuf::from(home);
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return PathBuf::from(home).join(rest);
        }
        return PathBuf::from(raw);
    }
    expand_user(raw)
}

/// Normalize permission strings into `"read-only" | "workspace-write" | "full-access" | None`.
///
/// Empty string, None, `"default"`, and `"inherit"` return `Ok(None)`.
/// Unknown or non-string values return `Err(WorkerError::Config(_))`.
pub fn normalize_permission(raw: Option<&str>) -> Result<Option<String>, WorkerError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let norm = s.trim().to_ascii_lowercase().replace('_', "-");
    match norm.as_str() {
        "" | "default" | "inherit" => Ok(None),
        "read-only" | "readonly" | "read" | "ro" => Ok(Some("read-only".to_owned())),
        "workspace-write" | "write" | "rw" => Ok(Some("workspace-write".to_owned())),
        "full-access" | "danger-full-access" | "full" | "admin" => {
            Ok(Some("full-access".to_owned()))
        }
        _ => Err(WorkerError::Config(format!("Unknown permission tier: {s:?}"))),
    }
}

pub fn normalize_permission_value(raw: Option<&Value>) -> Result<Option<String>, WorkerError> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => normalize_permission(Some(s.as_str())),
        Some(other) => Err(WorkerError::Config(format!(
            "Invalid permission value (expected string): {other}"
        ))),
    }
}

pub fn codex_sandbox_for_permission(permission: Option<&str>) -> Result<&'static str, WorkerError> {
    match normalize_permission(permission)?.as_deref() {
        Some("workspace-write") => Ok("workspace-write"),
        Some("full-access") => Ok("danger-full-access"),
        _ => Ok("read-only"),
    }
}

pub fn omp_flags_for_permission(permission: Option<&str>) -> Result<Vec<String>, WorkerError> {
    let norm = normalize_permission(permission)?.unwrap_or_else(|| "full-access".to_owned());
    let mut base = vec!["--mode".to_owned(), "rpc".to_owned()];
    if norm == "read-only" {
        base.push("--tools".to_owned());
        base.push("read,grep,find,ls".to_owned());
    }
    Ok(base)
}

pub fn agy_flags_for_permission(permission: Option<&str>) -> Result<Vec<String>, WorkerError> {
    let norm = normalize_permission(permission)?.unwrap_or_else(|| "full-access".to_owned());
    let mut base = vec![
        "--input-format".to_owned(),
        "text".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--disable-slash-commands".to_owned(),
    ];
    match norm.as_str() {
        "full-access" => {
            base.extend(["--mode", "auto", "--dangerously-skip-permissions"].into_iter().map(str::to_owned));
        }
        "workspace-write" => {
            base.extend(
                ["--mode", "accept-edits", "--dangerously-skip-permissions"]
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        _ => {
            base.extend(["--mode", "plan"].into_iter().map(str::to_owned));
        }
    }
    Ok(base)
}

pub fn claude_flags_for_permission(permission: Option<&str>) -> Result<Vec<String>, WorkerError> {
    let norm = normalize_permission(permission)?.unwrap_or_else(|| "full-access".to_owned());
    let mut base = vec![
        "-p".to_owned(),
        "--input-format".to_owned(),
        "text".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--disable-slash-commands".to_owned(),
    ];
    match norm.as_str() {
        "full-access" => {
            base.extend(
                [
                    "--permission-mode",
                    "bypassPermissions",
                    "--dangerously-skip-permissions",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
        "workspace-write" => {
            base.extend(
                [
                    "--permission-mode",
                    "acceptEdits",
                    "--dangerously-skip-permissions",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
        _ => {
            base.extend(
                [
                    "--permission-mode",
                    "plan",
                    "--permission-prompts",
                    "none",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
    }
    Ok(base)
}

/// Interactive PTY CLI permission flags for Antigravity (`agy`) without `-p` or `--output-format`.
pub fn agy_pty_flags_for_permission(permission: Option<&str>) -> Result<Vec<String>, WorkerError> {
    let norm = normalize_permission(permission)?.unwrap_or_else(|| "full-access".to_owned());
    let flags = match norm.as_str() {
        "full-access" => vec!["--mode", "auto", "--dangerously-skip-permissions"],
        "workspace-write" => vec!["--mode", "accept-edits", "--dangerously-skip-permissions"],
        _ => vec!["--mode", "plan"],
    };
    Ok(flags.into_iter().map(str::to_owned).collect())
}

/// Interactive PTY CLI permission flags for Claude Code (`claude`) without `-p` or `--output-format`.
pub fn claude_pty_flags_for_permission(
    permission: Option<&str>,
) -> Result<Vec<String>, WorkerError> {
    let norm = normalize_permission(permission)?.unwrap_or_else(|| "full-access".to_owned());
    let flags = match norm.as_str() {
        "full-access" => vec![
            "--permission-mode",
            "bypassPermissions",
            "--dangerously-skip-permissions",
        ],
        "workspace-write" => vec![
            "--permission-mode",
            "acceptEdits",
            "--dangerously-skip-permissions",
        ],
        _ => vec!["--permission-mode", "plan"],
    };
    Ok(flags.into_iter().map(str::to_owned).collect())
}

fn trimmed_env(env: &HashMap<String, String>, name: &str) -> Option<String> {
    env.get(name)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn trimmed_value(val: Option<&Value>) -> Option<String> {
    match val {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        Some(other) => {
            let s = other.to_string();
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
    }
}

fn parse_path_list(
    env: &HashMap<String, String>,
    env_name: &str,
    cfg_val: Option<&Value>,
    default: &[String],
    do_expand_user: bool,
) -> Result<Vec<String>, WorkerError> {
    let items: Vec<String> = if let Some(raw) = env.get(env_name) {
        raw.split(':')
            .filter(|p| !p.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    } else if let Some(val) = cfg_val {
        match val {
            Value::Null => default.to_vec(),
            Value::String(s) => s
                .split(':')
                .filter(|p| !p.is_empty())
                .map(ToOwned::to_owned)
                .collect(),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Null => None,
                    other => {
                        let s = other.to_string();
                        (!s.is_empty()).then_some(s)
                    }
                })
                .collect(),
            other => {
                return Err(WorkerError::Config(format!(
                    "Invalid path list configuration for {env_name}: {other}"
                )));
            }
        }
    } else {
        default.to_vec()
    };

    if do_expand_user {
        Ok(items
            .into_iter()
            .map(|p| expand_user(&p).to_string_lossy().into_owned())
            .collect())
    } else {
        Ok(items)
    }
}

fn parse_int_setting(
    env: &HashMap<String, String>,
    env_name: &str,
    cfg_val: Option<&Value>,
    default: i64,
    minimum: i64,
) -> Result<i64, WorkerError> {
    let val = if let Some(raw) = trimmed_env(env, env_name) {
        raw.parse::<i64>().map_err(|_| {
            WorkerError::Config(format!("Invalid integer setting for {env_name}: {raw:?}"))
        })?
    } else if let Some(v) = cfg_val {
        match v {
            Value::Null => default,
            Value::Bool(_) => {
                return Err(WorkerError::Config(format!(
                    "Invalid integer setting for {env_name}: {v}"
                )));
            }
            Value::Number(n) => n.as_i64().ok_or_else(|| {
                WorkerError::Config(format!("Invalid integer setting for {env_name}: {v}"))
            })?,
            Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
                WorkerError::Config(format!("Invalid integer setting for {env_name}: {s:?}"))
            })?,
            other => {
                return Err(WorkerError::Config(format!(
                    "Invalid integer setting for {env_name}: {other}"
                )));
            }
        }
    } else {
        default
    };

    if val < minimum {
        return Err(WorkerError::Config(format!(
            "Setting {env_name} must be >= {minimum}, got {val}"
        )));
    }
    Ok(val)
}

pub const CONFIG_FILENAME: &str = "config.json";

const SYSTEM_HOME_PREFIXES: &[&str] = &[
    "/var/lib",
    "/var/empty",
    "/var/run",
    "/var/cache",
    "/var/spool",
    "/var/log",
    "/var/db",
    "/var/local",
    "/run",
    "/etc",
    "/srv",
    "/usr",
    "/opt",
    "/sbin",
    "/bin",
    "/lib",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/root",
    "/nonexistent",
    "/nix",
];

fn is_system_home_path(path: &Path) -> bool {
    if path.as_os_str().is_empty()
        || path == Path::new("/")
        || path == Path::new("/var")
    {
        return true;
    }
    SYSTEM_HOME_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(Path::new(prefix)))
}

fn is_system_config_path(path: &Path, env: &HashMap<String, String>) -> bool {
    if path.starts_with(Path::new("/etc")) {
        return true;
    }
    if let Some(sys_dir) = trimmed_env(env, "CHOBITS_SYSTEM_CONFIG_DIR") {
        return path.starts_with(Path::new(&sys_dir));
    }
    false
}

fn default_xdg_config_path(env: &HashMap<String, String>) -> Option<PathBuf> {
    let dir = if let Some(xdg) = trimmed_env(env, "XDG_CONFIG_HOME") {
        PathBuf::from(xdg).join("chobits")
    } else if let Some(home) = trimmed_env(env, "HOME") {
        let home_path = Path::new(&home);
        if is_system_home_path(home_path) {
            return None;
        }
        home_path.join(".config").join("chobits")
    } else {
        return None;
    };
    let json_path = dir.join(CONFIG_FILENAME);
    json_path.is_file().then_some(json_path)
}

fn default_state_dir_from_env(
    env: &HashMap<String, String>,
    allow_default_system: bool,
) -> Option<String> {
    if let Some(xdg) = trimmed_env(env, "XDG_DATA_HOME") {
        return Some(
            PathBuf::from(xdg)
                .join("chobits")
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(home) = trimmed_env(env, "HOME") {
        let home_path = Path::new(&home);
        if !is_system_home_path(home_path) {
            return Some(
                home_path
                    .join(".local")
                    .join("share")
                    .join("chobits")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    allow_default_system.then(|| "/var/lib/chobits".to_owned())
}

fn system_config_path_in(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(CONFIG_FILENAME);
    candidate.is_file().then_some(candidate)
}

/// Resolve active configuration path using the standard Chobits precedence:
/// 1. `CHOBITS_CONFIG_FILE`
/// 2. XDG config (`$XDG_CONFIG_HOME/chobits/config.json` or `$HOME/.config/chobits/config.json`) if present
/// 3. System config dir (`$CHOBITS_SYSTEM_CONFIG_DIR/config.json` or `/etc/chobits/config.json` when `allow_default_etc` is true)
pub fn resolve_worker_config_path(
    env: &HashMap<String, String>,
    allow_default_etc: bool,
) -> Option<PathBuf> {
    if let Some(explicit) = trimmed_env(env, "CHOBITS_CONFIG_FILE") {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = default_xdg_config_path(env) {
        return Some(xdg);
    }
    let sys_dir = trimmed_env(env, "CHOBITS_SYSTEM_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| allow_default_etc.then(|| PathBuf::from("/etc/chobits")));
    sys_dir.as_deref().and_then(system_config_path_in)
}

fn parse_config_object(raw: &str, path: &Path) -> Result<Map<String, Value>, WorkerError> {
    let val = chobits_config::parse_for_worker(raw).map_err(|json_err| {
        WorkerError::Config(format!(
            "Failed to parse configuration file '{}': {json_err:#}",
            path.display()
        ))
    })?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(WorkerError::Config(format!(
            "Configuration file must contain a JSON object: {}",
            path.display()
        ))),
    }
}

/// Load optional JSON configuration resolved from `env` (without implicit `/etc/chobits` fallback).
pub fn load_file_settings(env: &HashMap<String, String>) -> Result<Map<String, Value>, WorkerError> {
    load_file_settings_with(env, false)
}

/// Load optional JSON configuration resolved from `env`, optionally probing `/etc/chobits`.
pub fn load_file_settings_with(
    env: &HashMap<String, String>,
    allow_default_etc: bool,
) -> Result<Map<String, Value>, WorkerError> {
    read_file_settings(resolve_worker_config_path(env, allow_default_etc).as_deref())
}

fn read_file_settings(path: Option<&Path>) -> Result<Map<String, Value>, WorkerError> {
    let Some(path) = path else {
        return Ok(Map::new());
    };
    let raw = fs::read_to_string(path).map_err(|e| {
        WorkerError::Config(format!(
            "Failed to read configuration file '{}': {e}",
            path.display()
        ))
    })?;
    parse_config_object(&raw, path)
}

fn read_non_empty_token_file(path: &Path, source_label: &str) -> Result<String, WorkerError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        WorkerError::Config(format!(
            "Failed to read {source_label} '{}': {e}",
            path.display()
        ))
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkerError::Config(format!(
            "Worker token file ({source_label}) '{}' is empty",
            path.display()
        )));
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub harness_name: String,
    pub worker_id: String,
    pub server_url: String,
    pub token: Option<String>,
    pub state_dir: Option<String>,
    pub workspaces_dir: Option<String>,
    pub default_permission: String,
    pub harness_permission: Option<String>,
    pub heartbeat_interval_ms: u64,
    pub poll_interval_ms: u64,
    pub lease_seconds: i64,
    pub max_concurrency: usize,
    pub max_warm_sessions: usize,
    pub session_idle_ttl_secs: u64,
    pub working_dir: PathBuf,
    pub bwrap_bin: Option<String>,
    pub sandbox_mask_paths: Vec<String>,
    pub harness_state_dirs: Vec<String>,
    pub file_cfg: Map<String, Value>,
}

impl WorkerConfig {
    pub fn test_default(harness_name: impl Into<String>, server_url: impl Into<String>) -> Self {
        let h = harness_name.into();
        Self {
            worker_id: format!("chobits-{h}"),
            harness_name: h,
            server_url: server_url.into().trim_end_matches('/').to_owned(),
            token: None,
            state_dir: None,
            workspaces_dir: None,
            default_permission: "full-access".to_owned(),
            harness_permission: None,
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            max_warm_sessions: DEFAULT_MAX_WARM_SESSIONS,
            session_idle_ttl_secs: DEFAULT_SESSION_IDLE_TTL_SECS,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            bwrap_bin: None,
            sandbox_mask_paths: vec!["/run/spire".to_owned(), "/run/openbao".to_owned()],
            harness_state_dirs: Vec::new(),
            file_cfg: Map::new(),
        }
    }

    pub fn heartbeat_interval(&self) -> Duration {
        Duration::from_millis(self.heartbeat_interval_ms)
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_millis(self.poll_interval_ms)
    }

    pub fn worker_section(&self) -> Option<&Map<String, Value>> {
        self.file_cfg.get("worker").and_then(Value::as_object)
    }

    /// Resolve configured log filter directive from `logging.filter` or top-level `log_filter`.
    pub fn log_filter(&self) -> Option<&str> {
        self.file_cfg
            .get("logging")
            .and_then(Value::as_object)
            .and_then(|l| l.get("filter"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.file_cfg
                    .get("log_filter")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }
}

/// Resolve configuration from process environment -> discovered Chobits config file -> defaults.
pub fn load_worker_config(
    default_harness: &str,
    default_harness_state_dirs: Option<&[String]>,
) -> Result<WorkerConfig, WorkerError> {
    load_runtime_config(
        default_harness,
        default_harness_state_dirs,
        &std::env::vars().collect(),
    )
}

pub(crate) fn load_runtime_config(
    default_harness: &str,
    default_harness_state_dirs: Option<&[String]>,
    env: &HashMap<String, String>,
) -> Result<WorkerConfig, WorkerError> {
    let cwd = std::env::current_dir().map_err(|err| WorkerError::Config(err.to_string()))?;
    let config = load_worker_config_from_env_with(
        default_harness,
        default_harness_state_dirs,
        env,
        cwd,
        true,
    )?;
    let token = config.token.as_deref().ok_or_else(|| WorkerError::Config(
        "A worker token is required. Use --token-file, worker.token_file, CHOBITS_WORKER_TOKEN_FILE or a worker-token credential".into(),
    ))?;
    chobits_config::check_worker_token(token)
        .map_err(|err| WorkerError::Config(err.to_string()))?;
    Ok(config)
}

pub fn load_worker_config_from_env(
    default_harness: &str,
    default_harness_state_dirs: Option<&[String]>,
    env: &HashMap<String, String>,
    working_dir: PathBuf,
) -> Result<WorkerConfig, WorkerError> {
    load_worker_config_from_env_with(
        default_harness,
        default_harness_state_dirs,
        env,
        working_dir,
        false,
    )
}

pub fn load_worker_config_from_env_with(
    default_harness: &str,
    default_harness_state_dirs: Option<&[String]>,
    env: &HashMap<String, String>,
    working_dir: PathBuf,
    allow_default_etc: bool,
) -> Result<WorkerConfig, WorkerError> {
    let config_path = resolve_worker_config_path(env, allow_default_etc);
    let file_cfg = read_file_settings(config_path.as_deref())?;
    let empty_map = Map::new();
    let wcfg = match file_cfg.get("worker") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(m)) => m,
        Some(_) => {
            return Err(WorkerError::Config(
                "Config file 'worker' section must be a JSON object".into(),
            ));
        }
    };
    let scfg = match file_cfg.get("sandbox") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(m)) => m,
        Some(_) => {
            return Err(WorkerError::Config(
                "Config file 'sandbox' section must be a JSON object".into(),
            ));
        }
    };
    let site_cfg = file_cfg
        .get("site")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    let site_fed_cfg = site_cfg
        .get("federation")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);
    let fed_cfg = file_cfg
        .get("federation")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);

    let harness_name = trimmed_env(env, "CHOBITS_HARNESS_NAME")
        .or_else(|| trimmed_value(wcfg.get("harness_name")))
        .unwrap_or_else(|| default_harness.to_owned());

    validate_harness_segment(&harness_name)?;
    let worker_id = trimmed_env(env, "CHOBITS_WORKER_ID")
        .or_else(|| trimmed_value(wcfg.get("id")))
        .unwrap_or_else(|| format!("chobits-{harness_name}"));

    let http = site_cfg.get("http").and_then(Value::as_object).unwrap_or(&empty_map);
    let server_url = if let Some(url) = trimmed_env(env, "CHOBITS_SERVER_URL")
        .or_else(|| trimmed_value(wcfg.get("server_url")))
    {
        url.trim_end_matches('/').to_owned()
    } else if let Some(raw) = http.get("listen_addr").and_then(Value::as_str) {
        let addr = chobits_config::check_addr("site.worker_api.listen_addr", raw)
            .map_err(|err| WorkerError::Config(err.to_string()))?;
        format!(
            "http://{}",
            chobits_config::connect_target_for_bind_addr(addr)
        )
    } else {
        "http://127.0.0.1:8787".to_owned()
    };
    chobits_config::check_http_url("worker API URL", &server_url)
        .map_err(|err| WorkerError::Config(err.to_string()))?;

    let cred_token_path = trimmed_env(env, "CREDENTIALS_DIRECTORY")
        .map(|dir| PathBuf::from(dir).join("worker-token"))
        .filter(|p| p.is_file());

    let token = if env.contains_key("CHOBITS_WORKER_TOKEN") {
        trimmed_env(env, "CHOBITS_WORKER_TOKEN")
    } else if env.contains_key("CHOBITS_WORKER_TOKEN_FILE") {
        let raw_path = trimmed_env(env, "CHOBITS_WORKER_TOKEN_FILE")
            .ok_or_else(|| WorkerError::Config("CHOBITS_WORKER_TOKEN_FILE must not be empty".into()))?;
        let p = expand_user_with(&raw_path, env);
        Some(read_non_empty_token_file(&p, "CHOBITS_WORKER_TOKEN_FILE")?)
    } else if let Some(cred_path) = cred_token_path {
        Some(read_non_empty_token_file(
            &cred_path,
            "systemd worker-token credential",
        )?)
    } else if let Some(cfg_token_file) = trimmed_value(wcfg.get("token_file")) {
        let p = expand_user_with(&cfg_token_file, env);
        Some(read_non_empty_token_file(&p, "worker.token_file")?)
    } else {
        trimmed_value(wcfg.get("token"))
    };

    let using_system_config = config_path
        .as_deref()
        .is_some_and(|p| is_system_config_path(p, env));
    let state_dir = if env.contains_key("CHOBITS_STATE_DIR") {
        trimmed_env(env, "CHOBITS_STATE_DIR")
    } else {
        trimmed_value(wcfg.get("state_dir"))
            .or_else(|| trimmed_value(site_cfg.get("state_dir")))
            .or_else(|| {
                if using_system_config && trimmed_env(env, "XDG_DATA_HOME").is_none() {
                    Some("/var/lib/chobits".to_owned())
                } else {
                    default_state_dir_from_env(env, allow_default_etc)
                }
            })
    };

    let workspaces_dir = if env.contains_key("CHOBITS_WORKSPACES_DIR") {
        trimmed_env(env, "CHOBITS_WORKSPACES_DIR")
    } else {
        trimmed_value(wcfg.get("workspaces_dir"))
            .or_else(|| trimmed_value(site_cfg.get("workspaces_dir")))
    };

    let raw_file_perm = wcfg
        .get("permission")
        .filter(|v| !v.is_null())
        .or_else(|| site_cfg.get("default_worker_permission").filter(|v| !v.is_null()))
        .or_else(|| {
            site_fed_cfg
                .get("default_worker_permission")
                .filter(|v| !v.is_null())
        })
        .or_else(|| {
            fed_cfg
                .get("default_worker_permission")
                .filter(|v| !v.is_null())
        });
    let file_perm = match raw_file_perm {
        None => None,
        Some(v) => normalize_permission_value(Some(v))?,
    };
    let env_perm = match env.get("CHOBITS_AGENT_PERMISSION") {
        None => None,
        Some(s) => normalize_permission(Some(s.as_str()))?,
    };
    let default_permission = env_perm
        .or(file_perm)
        .unwrap_or_else(|| chobits_config::DEFAULT_PERMISSION.to_owned());

    let (setting, key) = match default_harness {
        "codex" => ("CHOBITS_CODEX_SANDBOX", "sandbox"),
        "agy" => ("CHOBITS_AGY_PERMISSION", "permission"),
        "omp" => ("CHOBITS_OMP_PERMISSION", "permission"),
        "claude" => ("CHOBITS_CLAUDE_PERMISSION", "permission"),
        _ => ("CHOBITS_AGENT_PERMISSION", "permission"),
    };
    let harness_permission = match trimmed_env(env, setting) {
        Some(raw) => normalize_permission(Some(&raw))?,
        None => normalize_permission_value(wcfg.get(default_harness).and_then(|w| w.get(key)))?,
    };

    let heartbeat_interval_ms = parse_int_setting(
        env,
        "CHOBITS_HEARTBEAT_INTERVAL_MS",
        wcfg.get("heartbeat_interval_ms"),
        DEFAULT_HEARTBEAT_INTERVAL_MS as i64,
        1,
    )? as u64;
    if heartbeat_interval_ms >= DEFAULT_LEASE_SECONDS as u64 * 1000 {
        return Err(WorkerError::Config("Worker heartbeat must be shorter than the lease".into()));
    }
    let poll_interval_ms = parse_int_setting(
        env,
        "CHOBITS_POLL_INTERVAL_MS",
        wcfg.get("poll_interval_ms"),
        DEFAULT_POLL_INTERVAL_MS as i64,
        1,
    )? as u64;
    let max_concurrency = parse_int_setting(
        env,
        "CHOBITS_WORKER_MAX_CONCURRENCY",
        wcfg.get("max_concurrency"),
        DEFAULT_MAX_CONCURRENCY as i64,
        1,
    )? as usize;
    let max_warm_sessions = parse_int_setting(
        env,
        "CHOBITS_MAX_WARM_SESSIONS",
        wcfg.get("max_warm_sessions"),
        DEFAULT_MAX_WARM_SESSIONS as i64,
        0,
    )? as usize;
    let session_idle_ttl_secs = parse_int_setting(
        env,
        "CHOBITS_SESSION_IDLE_TTL_SECS",
        wcfg.get("session_idle_ttl_secs"),
        DEFAULT_SESSION_IDLE_TTL_SECS as i64,
        1,
    )? as u64;

    let bwrap_bin = if env.contains_key("CHOBITS_BWRAP_BIN") {
        trimmed_env(env, "CHOBITS_BWRAP_BIN")
    } else {
        trimmed_value(scfg.get("bwrap_bin"))
    };

    let default_masks = vec!["/run/spire".to_owned(), "/run/openbao".to_owned()];
    let mut sandbox_mask_paths = parse_path_list(
        env,
        "CHOBITS_SANDBOX_MASK_PATHS",
        scfg.get("mask_paths"),
        &default_masks,
        false,
    )?;

    // CLI overrides are private to this loader. Carry their paths into both turn
    // and account-login sandboxes, including when an environment mask list is set.
    let runtime_masks = crate::sandbox::safe_runtime_masks(
        site_cfg.get("runtime_dir").and_then(Value::as_str),
        [
            site_cfg.get("auth_gateway").and_then(|g| g.get("socket_path")).and_then(Value::as_str),
            http.get("admin_socket").and_then(Value::as_str),
        ],
        &|key| env.get(key).cloned(),
    );
    sandbox_mask_paths.extend(
        runtime_masks
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );
    for path in [
        trimmed_env(env, "CHOBITS_WORKER_TOKEN_FILE"),
        trimmed_value(wcfg.get("token_file")),
        trimmed_value(http.get("token_file")),
        trimmed_value(site_cfg.get("secrets_key_file")),
    ]
    .into_iter()
    .flatten()
    {
        sandbox_mask_paths.push(expand_user_with(&path, env).to_string_lossy().into_owned());
    }
    if let Some(path) = config_path {
        sandbox_mask_paths.push(path.to_string_lossy().into_owned());
    }

    let state_dir_defaults: Vec<String> = if let Some(explicit) = default_harness_state_dirs {
        explicit.to_vec()
    } else {
        match default_harness {
            "codex" => vec!["~/.codex".to_owned()],
            "agy" => vec!["~/.gemini/antigravity-cli".to_owned()],
            "omp" | "oh-my-pi" => vec!["~/.omp".to_owned()],
            "claude" | "claude-code" => vec!["~/.claude".to_owned()],
            _ => Vec::new(),
        }
    };

    let harness_state_dirs = parse_path_list(
        env,
        "CHOBITS_HARNESS_STATE_DIRS",
        scfg.get("harness_state_dirs"),
        &state_dir_defaults,
        true,
    )?;

    let config = WorkerConfig {
        harness_name,
        worker_id,
        server_url,
        token,
        state_dir,
        workspaces_dir,
        default_permission,
        harness_permission,
        heartbeat_interval_ms,
        poll_interval_ms,
        lease_seconds: DEFAULT_LEASE_SECONDS,
        max_concurrency,
        max_warm_sessions,
        session_idle_ttl_secs,
        working_dir,
        bwrap_bin,
        sandbox_mask_paths,
        harness_state_dirs,
        file_cfg,
    };
    validate_worker_paths(&config)?;
    Ok(config)
}

/// Find an executable on `PATH` (or verify explicit path if it contains a separator).
pub fn which(name_or_path: &str) -> Option<PathBuf> {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if trimmed.contains('/') || trimmed.contains(std::path::MAIN_SEPARATOR) {
        return is_executable_file(path).then(|| path.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
}

fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn abs_normalize(path: &Path) -> PathBuf {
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
    out
}

pub fn realpath_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = abs_normalize(path);
    let mut missing = Vec::new();
    let mut cur = abs.as_path();
    while !lexists(cur) {
        if let Some(name) = cur.file_name() {
            missing.push(name.to_os_string());
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    let mut resolved = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn validate_dir_or_creatable(path_val: &str, label: &str) -> Result<(), WorkerError> {
    if path_val.contains('\0') {
        return Err(WorkerError::Config(format!(
            "Invalid {label}: contains NUL byte"
        )));
    }
    let expanded = expand_user(path_val);
    if lexists(&expanded) {
        if !expanded.is_dir() {
            return Err(WorkerError::Config(format!(
                "Invalid {label}: '{}' exists and is not a directory",
                expanded.display()
            )));
        }
        return Ok(());
    }
    let mut cur = abs_normalize(&expanded);
    while !lexists(&cur) {
        match cur.parent() {
            Some(p) if p != cur => cur = p.to_path_buf(),
            _ => break,
        }
    }
    if lexists(&cur) && !cur.is_dir() {
        return Err(WorkerError::Config(format!(
            "Invalid {label}: parent '{}' is not a directory",
            cur.display()
        )));
    }
    Ok(())
}

/// Validate configured worker and sandbox paths at startup (`worker-spec.md` §2.1).
pub fn validate_worker_paths(config: &WorkerConfig) -> Result<(), WorkerError> {
    if let Some(raw_bwrap) = &config.bwrap_bin {
        let bwrap = raw_bwrap.trim();
        if bwrap.contains('\0') {
            return Err(WorkerError::Config(
                "Invalid bwrap_bin: contains NUL byte".into(),
            ));
        }
        let is_auto = bwrap.eq_ignore_ascii_case("auto")
            || bwrap
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("auto:"));
        if !bwrap.is_empty() && !is_auto {
            if bwrap.contains('/') {
                if !is_executable_file(Path::new(bwrap)) {
                    return Err(WorkerError::Config(format!(
                        "Invalid bwrap_bin '{bwrap}': does not exist or is not executable"
                    )));
                }
            } else if which(bwrap).is_none() {
                return Err(WorkerError::Config(format!(
                    "Invalid bwrap_bin '{bwrap}': not found on PATH"
                )));
            }
        }
    }

    if let Some(sd) = config.state_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_dir_or_creatable(sd, "state_dir")?;
    }
    if let Some(wd) = config.workspaces_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_dir_or_creatable(wd, "workspaces_dir")?;
    }
    let ws_root = resolve_workspaces_root(config);
    validate_dir_or_creatable(&ws_root.to_string_lossy(), "workspaces_root")?;
    let acct_root = resolve_accounts_root(config);
    validate_dir_or_creatable(&acct_root.to_string_lossy(), "accounts_root")?;

    for mp in &config.sandbox_mask_paths {
        if mp.contains('\0') {
            return Err(WorkerError::Config(
                "Invalid sandbox_mask_paths entry: contains NUL byte".into(),
            ));
        }
    }
    for hdir in &config.harness_state_dirs {
        if hdir.contains('\0') {
            return Err(WorkerError::Config(
                "Invalid harness_state_dirs entry: contains NUL byte".into(),
            ));
        }
        let expanded = expand_user(hdir);
        if lexists(&expanded) && !expanded.is_dir() {
            return Err(WorkerError::Config(format!(
                "Invalid harness_state_dirs entry '{}': exists and is not a directory",
                expanded.display()
            )));
        }
    }
    Ok(())
}

/// Resolve canonical absolute workspaces root directory (`<workspaces_dir>` -> `<state_dir>/workspaces`).
pub fn resolve_workspaces_root(config: &WorkerConfig) -> PathBuf {
    let raw = if let Some(wd) = config.workspaces_dir.as_deref().filter(|s| !s.is_empty()) {
        expand_user(wd)
    } else if let Some(sd) = config.state_dir.as_deref().filter(|s| !s.is_empty()) {
        expand_user(sd).join("workspaces")
    } else {
        config.working_dir.join("workspaces")
    };
    realpath_best_effort(&raw)
}

/// Resolve canonical absolute accounts root directory (`<state_dir>/accounts`).
pub fn resolve_accounts_root(config: &WorkerConfig) -> PathBuf {
    let raw = if let Some(sd) = config.state_dir.as_deref().filter(|s| !s.is_empty()) {
        expand_user(sd).join("accounts")
    } else {
        config.working_dir.join("accounts")
    };
    realpath_best_effort(&raw)
}

/// Strictly validate an account slot ID or login ID (`[A-Za-z0-9_-]+`, max 128 chars, never `.`/`..`/`/`).
pub fn validate_slot_id(raw: &str) -> Result<&str, WorkerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorkerError::Config(format!(
            "Invalid account slot identifier: {raw:?}"
        )));
    }
    Ok(trimmed)
}

/// Validate a harness directory segment (`[A-Za-z0-9_-]+`).
pub fn validate_harness_segment(raw: &str) -> Result<&str, WorkerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WorkerError::Config(format!(
            "Invalid harness name for account directory: {raw:?}"
        )));
    }
    Ok(trimmed)
}

/// Resolve `<accounts_root>/<harness>/<slot_id>`.
pub fn resolve_slot_dir(
    config: &WorkerConfig,
    harness: &str,
    slot_id: &str,
) -> Result<PathBuf, WorkerError> {
    let h = validate_harness_segment(harness)?;
    let s = validate_slot_id(slot_id)?;
    Ok(resolve_accounts_root(config).join(h).join(s))
}

/// Resolve `<accounts_root>/<harness>/<slot_id>/home`.
pub fn resolve_slot_home(
    config: &WorkerConfig,
    harness: &str,
    slot_id: &str,
) -> Result<PathBuf, WorkerError> {
    Ok(resolve_slot_dir(config, harness, slot_id)?.join("home"))
}

/// Create `<slot_home>` (and its parent dirs) with `0700` permissions on `<slot_home>` and `<slot_dir>`.
pub fn ensure_slot_home_dir(slot_home: &Path) -> Result<(), WorkerError> {
    fs::create_dir_all(slot_home).map_err(|e| {
        WorkerError::Config(format!(
            "Failed to create account slot home '{}': {e}",
            slot_home.display()
        ))
    })?;
    if let Some(parent) = slot_home.parent() {
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    fs::set_permissions(slot_home, fs::Permissions::from_mode(0o700)).map_err(|e| {
        WorkerError::Config(format!(
            "Failed to chmod 0700 account slot home '{}': {e}",
            slot_home.display()
        ))
    })?;
    Ok(())
}

/// Validate and open the server-authoritative Turn workspace directory without following symlinks.
///
/// Requires `claimed.workspace_id` to be a canonical lowercase UUIDv4 and
/// `<workspaces_dir>/<workspace_id>` to already exist as a real directory beneath
/// the configured workspaces root (`worker-spec.md` §4.1).
pub fn resolve_turn_workspace(
    config: &WorkerConfig,
    claimed: &ClaimedTurn,
) -> Result<PathBuf, WorkerError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{FromRawFd, OwnedFd};

    let ws_id = claimed.workspace_id.trim();
    if !is_valid_lowercase_uuid_v4(ws_id) {
        return Err(WorkerError::Preflight(format!(
            "Invalid claimed workspace_id (expected canonical lowercase UUIDv4): {:?}",
            claimed.workspace_id
        )));
    }

    let root = resolve_workspaces_root(config);
    let root_meta = fs::symlink_metadata(&root).map_err(|e| {
        WorkerError::Preflight(format!(
            "Workspaces root '{}' unavailable: {e}",
            root.display()
        ))
    })?;
    if !root_meta.is_dir() {
        return Err(WorkerError::Preflight(format!(
            "Workspaces root '{}' is not a directory",
            root.display()
        )));
    }
    let canon_root = fs::canonicalize(&root).map_err(|e| {
        WorkerError::Preflight(format!(
            "Failed to canonicalize workspaces root '{}': {e}",
            root.display()
        ))
    })?;

    let root_c = CString::new(canon_root.as_os_str().as_bytes()).map_err(|_| {
        WorkerError::Preflight("Workspaces root path contains NUL byte".into())
    })?;
    let ws_c = CString::new(ws_id.as_bytes()).map_err(|_| {
        WorkerError::Preflight("workspace_id contains NUL byte".into())
    })?;

    // Open root directory, then open <workspace_id> strictly beneath it without following symlinks.
    let root_fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(WorkerError::Preflight(format!(
            "Failed to open workspaces root '{}': {}",
            canon_root.display(),
            std::io::Error::last_os_error()
        )));
    }
    let root_owned = unsafe { OwnedFd::from_raw_fd(root_fd) };
    let child_fd = unsafe {
        use std::os::unix::io::AsRawFd;
        libc::openat(
            root_owned.as_raw_fd(),
            ws_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if child_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(WorkerError::Preflight(format!(
            "Turn workspace '{}/{}' is missing, not a directory, or a symlink: {err}",
            canon_root.display(),
            ws_id
        )));
    }
    let _child_owned = unsafe { OwnedFd::from_raw_fd(child_fd) };

    let dir_path = canon_root.join(ws_id);
    let canon_dir = fs::canonicalize(&dir_path).map_err(|e| {
        WorkerError::Preflight(format!(
            "Failed to canonicalize turn workspace '{}': {e}",
            dir_path.display()
        ))
    })?;
    if canon_dir.parent() != Some(canon_root.as_path()) || !canon_dir.starts_with(&canon_root) {
        return Err(WorkerError::Preflight(format!(
            "Turn workspace '{}' escapes workspaces root '{}'",
            canon_dir.display(),
            canon_root.display()
        )));
    }
    Ok(canon_dir)
}

fn permission_rank(perm: &str) -> Option<u8> {
    match perm {
        "read-only" => Some(0),
        "workspace-write" => Some(1),
        "full-access" => Some(2),
        _ => None,
    }
}

fn is_side_query_wake_mode(claimed: &ClaimedTurn) -> bool {
    let mode = claimed
        .input_snapshot
        .payload
        .metadata_map()
        .and_then(|m| m.get("wake_mode"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    matches!(
        mode.as_deref(),
        Some("summary_refresh" | "fuse_draft" | "next_prompt" | "quote_ask")
    )
}

/// Strictly resolve the server-authorized permission tier (`worker-spec.md` §5.3).
///
/// Requires non-null `metadata.permission` AND `permission_auth.authorized_perm`,
/// enforces `tier <= ceiling`, and forces side queries to `"read-only"`.
pub fn resolve_effective_permission(
    _config: &WorkerConfig,
    claimed: &ClaimedTurn,
) -> Result<String, WorkerError> {
    let meta = claimed.input_snapshot.payload.metadata_map().ok_or_else(|| {
        WorkerError::Preflight("ClaimedTurn missing payload.metadata object".into())
    })?;
    let raw_tier = meta.get("permission").ok_or_else(|| {
        WorkerError::Preflight("ClaimedTurn missing required metadata.permission".into())
    })?;
    if raw_tier.is_null() {
        return Err(WorkerError::Preflight(
            "ClaimedTurn metadata.permission cannot be null".into(),
        ));
    }
    let tier = normalize_permission_value(Some(raw_tier))
        .map_err(|e| WorkerError::Preflight(format!("Invalid metadata.permission: {e}")))?
        .ok_or_else(|| {
            WorkerError::Preflight(
                "ClaimedTurn metadata.permission must be an explicit tier (read-only, workspace-write, or full-access)".into(),
            )
        })?;

    let auth = claimed.input_snapshot.permission_auth.as_ref().ok_or_else(|| {
        WorkerError::Preflight(
            "ClaimedTurn missing required input_snapshot.permission_auth".into(),
        )
    })?;
    let ceiling = normalize_permission(Some(auth.authorized_perm.as_str()))
        .map_err(|e| {
            WorkerError::Preflight(format!(
                "Invalid permission_auth.authorized_perm: {e}"
            ))
        })?
        .ok_or_else(|| {
            WorkerError::Preflight(
                "ClaimedTurn permission_auth.authorized_perm must be an explicit tier".into(),
            )
        })?;

    let tier_rank = permission_rank(&tier).ok_or_else(|| {
        WorkerError::Preflight(format!("Unknown metadata.permission tier: {tier}"))
    })?;
    let ceiling_rank = permission_rank(&ceiling).ok_or_else(|| {
        WorkerError::Preflight(format!(
            "Unknown permission_auth.authorized_perm tier: {ceiling}"
        ))
    })?;
    if tier_rank > ceiling_rank {
        return Err(WorkerError::Preflight(format!(
            "Requested permission '{tier}' exceeds authorized ceiling '{ceiling}'"
        )));
    }

    if is_side_query_wake_mode(claimed) {
        Ok("read-only".to_owned())
    } else {
        Ok(tier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_normalization_and_flags() {
        assert_eq!(normalize_permission(None).unwrap(), None);
        assert_eq!(normalize_permission(Some("  ")).unwrap(), None);
        assert_eq!(normalize_permission(Some("default")).unwrap(), None);
        assert_eq!(normalize_permission(Some("inherit")).unwrap(), None);
        assert_eq!(
            normalize_permission(Some("RO")).unwrap().as_deref(),
            Some("read-only")
        );
        assert_eq!(
            normalize_permission(Some("workspace_write"))
                .unwrap()
                .as_deref(),
            Some("workspace-write")
        );
        assert_eq!(
            normalize_permission(Some("danger-full-access"))
                .unwrap()
                .as_deref(),
            Some("full-access")
        );
        assert!(normalize_permission(Some("yolo")).is_err());

        assert_eq!(
            codex_sandbox_for_permission(Some("full-access")).unwrap(),
            "danger-full-access"
        );
        assert_eq!(
            omp_flags_for_permission(Some("read-only")).unwrap(),
            vec!["--mode", "rpc", "--tools", "read,grep,find,ls"]
        );
        assert_eq!(
            agy_flags_for_permission(Some("workspace-write")).unwrap(),
            vec![
                "--input-format",
                "text",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--mode",
                "accept-edits",
                "--dangerously-skip-permissions",
            ]
        );
    }

    #[test]
    fn config_precedence_and_fail_fast_permission() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("cfg.json");
        fs::write(
            &cfg_path,
            serde_json::to_string(&json!({
                "worker": {
                    "id": "file-worker",
                    "server_url": "http://file:9000/",
                    "permission": "workspace-write",
                    "max_concurrency": 2,
                    "harness_name": "codex"
                },
                "sandbox": {
                    "mask_paths": ["/etc/secret"]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut env = HashMap::new();
        env.insert(
            "CHOBITS_CONFIG_FILE".into(),
            cfg_path.to_string_lossy().into_owned(),
        );
        env.insert("CHOBITS_WORKER_ID".into(), "env-worker".into());
        let cfg = load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf())
            .unwrap();
        assert_eq!(cfg.worker_id, "env-worker");
        assert_eq!(cfg.server_url, "http://file:9000");
        assert_eq!(cfg.default_permission, "workspace-write");
        assert_eq!(cfg.max_concurrency, 2);
        assert!(cfg.sandbox_mask_paths.contains(&"/etc/secret".to_owned()));

        env.insert("CHOBITS_AGENT_PERMISSION".into(), "invalid-tier".into());
        assert!(
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).is_err()
        );
    }

    #[test]
    fn turn_workspace_validates_uuid_and_rejects_missing_or_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let ws_root = dir.path().join("ws");
        let ws_id = "b243f03a-79a2-482b-8f88-93a5ecbfec81";
        let ws_dir = ws_root.join(ws_id);
        fs::create_dir_all(&ws_dir).unwrap();

        let mut cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());

        let mut claimed = ClaimedTurn::default();
        claimed.conversation_address = "planner@site1~7c9e6679-7425-40de-944b-e07fc1f90ae7".into();
        claimed.workspace_id = ws_id.into();
        let resolved = resolve_turn_workspace(&cfg, &claimed).unwrap();
        assert_eq!(resolved, fs::canonicalize(&ws_dir).unwrap());

        // Missing workspace directory fails preflight (never auto-created)
        claimed.workspace_id = "11111111-2222-4333-8444-555555555555".into();
        assert!(resolve_turn_workspace(&cfg, &claimed).is_err());
        assert!(!ws_root.join("11111111-2222-4333-8444-555555555555").exists());

        // Non-UUIDv4 workspace_id fails preflight
        claimed.workspace_id = "conv-site1-ws-uuid-1".into();
        assert!(resolve_turn_workspace(&cfg, &claimed).is_err());

        // Symlink workspace directory is rejected
        let target = dir.path().join("outside");
        fs::create_dir_all(&target).unwrap();
        let sym_id = "22222222-3333-4444-9555-666666666666";
        std::os::unix::fs::symlink(&target, ws_root.join(sym_id)).unwrap();
        claimed.workspace_id = sym_id.into();
        assert!(resolve_turn_workspace(&cfg, &claimed).is_err());
    }

    #[test]
    fn effective_permission_enforces_ceiling_and_side_query_read_only() {
        let cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        let mut claimed = ClaimedTurn::default();

        // Missing metadata.permission and permission_auth fail preflight
        assert!(resolve_effective_permission(&cfg, &claimed).is_err());

        claimed.input_snapshot.payload.metadata = json!({ "permission": "workspace-write" });
        assert!(resolve_effective_permission(&cfg, &claimed).is_err());

        // Exceeds ceiling -> rejected
        claimed.input_snapshot.permission_auth = Some(crate::types::PermissionAuthorization {
            authorized_perm: "read-only".into(),
            ..Default::default()
        });
        assert!(resolve_effective_permission(&cfg, &claimed).is_err());

        // Within ceiling -> allowed
        claimed.input_snapshot.permission_auth = Some(crate::types::PermissionAuthorization {
            authorized_perm: "full-access".into(),
            ..Default::default()
        });
        assert_eq!(
            resolve_effective_permission(&cfg, &claimed).unwrap(),
            "workspace-write"
        );

        // Side query forced to read-only even with full-access tier & ceiling
        claimed.input_snapshot.payload.metadata = json!({
            "permission": "full-access",
            "wake_mode": "fuse_draft"
        });
        assert_eq!(
            resolve_effective_permission(&cfg, &claimed).unwrap(),
            "read-only"
        );

        // Unknown / empty / default rejected
        for bad in [json!(null), json!(""), json!("default"), json!("yolo")] {
            claimed.input_snapshot.payload.metadata = json!({ "permission": bad });
            assert!(resolve_effective_permission(&cfg, &claimed).is_err());
        }
    }

    #[test]
    fn accounts_root_resolution_and_slot_id_validation() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.working_dir = dir.path().to_path_buf();

        assert_eq!(
            resolve_accounts_root(&cfg),
            realpath_best_effort(&dir.path().join("accounts"))
        );

        let st = dir.path().join("state");
        cfg.state_dir = Some(st.to_string_lossy().into_owned());
        assert_eq!(
            resolve_accounts_root(&cfg),
            realpath_best_effort(&st.join("accounts"))
        );

        assert_eq!(
            validate_slot_id("9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d").unwrap(),
            "9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d"
        );
        assert_eq!(validate_slot_id("slot_A-1").unwrap(), "slot_A-1");
        for bad in ["", " ", ".", "..", "../escape", "a/b", "a\\b", "slot id", "a\0b"] {
            assert!(validate_slot_id(bad).is_err(), "expected error for {bad:?}");
        }

        let home = resolve_slot_home(&cfg, "codex", "slot-1").unwrap();
        assert!(home.ends_with("codex/slot-1/home"));
        ensure_slot_home_dir(&home).unwrap();
        assert_eq!(fs::metadata(&home).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn shared_site_and_worker_settings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        let token = dir.path().join("token");
        fs::write(&token, "test-token\n").unwrap();
        let settings = serde_json::json!({
            "site": {"id":"dev", "worker_api":{"listen_addr":"127.0.0.1:9000"}},
            "paths": {"state_dir":dir.path(),"workspaces_dir":dir.path().join("ws")},
            "worker": {
                "harnesses": {"codex":{"cli_binary":"/opt/bin/codex"}},
                "token_file":token,"max_concurrency":2, "max_idle_sessions":0
            }
        });
        fs::write(&file, settings.to_string()).unwrap();
        let env = HashMap::from([("CHOBITS_CONFIG_FILE".to_owned(), file.display().to_string())]);
        let cfg = load_worker_config_from_env("codex", None, &env, dir.path().to_owned()).unwrap();
        assert_eq!(cfg.server_url, "http://127.0.0.1:9000");
        assert_eq!(cfg.default_permission, "workspace-write");
        assert_eq!(cfg.token.as_deref(), Some("test-token"));
        assert_eq!(cfg.worker_section().unwrap()["codex"]["binary"], "/opt/bin/codex");
        assert_eq!(cfg.state_dir.as_deref(), dir.path().to_str());
        assert_eq!(cfg.workspaces_dir.as_deref(), dir.path().join("ws").to_str());
        assert_eq!((cfg.max_concurrency, cfg.max_warm_sessions), (2, 0));
    }

    #[test]
    fn validates_only_the_listener_used_to_derive_the_worker_url() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        let mut env =
            HashMap::from([("CHOBITS_CONFIG_FILE".to_owned(), file.display().to_string())]);
        let load = |env: &HashMap<String, String>| {
            load_worker_config_from_env("codex", None, env, dir.path().to_owned())
        };
        fs::write(
            &file,
            r#"{"site":{"worker_api":{"listen_addr":"[::]:9000"}}}"#,
        )
        .unwrap();
        assert_eq!(load(&env).unwrap().server_url, "http://[::1]:9000");
        fs::write(
            &file,
            r#"{"site":{"worker_api":{"listen_addr":"invalid"}}}"#,
        )
        .unwrap();
        assert!(load(&env).is_err());
        env.insert("CHOBITS_SERVER_URL".into(), "http://worker:9010".into());
        assert_eq!(load(&env).unwrap().server_url, "http://worker:9010");
        env.insert("CHOBITS_SERVER_URL".into(), "http://user:pwd@worker".into());
        let error = load(&env).unwrap_err().to_string();
        assert!(error.contains("worker API URL"));
        assert!(!error.contains("pwd"));
    }

    #[test]
    fn json_discovery_system_dir_xdg_and_token_file_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let etc_dir = dir.path().join("etc-chobits");
        let xdg_dir = dir.path().join("xdg");
        let xdg_data_dir = dir.path().join("xdg-data");
        let cred_dir = dir.path().join("creds");
        let ws_dir = dir.path().join("shared-ws");
        let st_dir = dir.path().join("state-root");
        fs::create_dir_all(&etc_dir).unwrap();
        fs::create_dir_all(xdg_dir.join("chobits")).unwrap();
        fs::create_dir_all(&cred_dir).unwrap();

        let cfg_token_file = dir.path().join("cfg-token");
        fs::write(&cfg_token_file, "from-config-token-file\n").unwrap();

        // Legacy config.toml and chobits.json are ignored; only config.json is discovered.
        fs::write(etc_dir.join("config.toml"), "[worker]\nid = \"ignored\"\n").unwrap();
        fs::write(etc_dir.join("chobits.json"), r#"{"worker":{"id":"ignored"}}"#).unwrap();

        // 1. System config dir JSON discovery (`config.json`) + `[site]` fallbacks + `worker.token_file`
        fs::write(
            etc_dir.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "site": {
                    "id": "alpha.example.com",
                    "state_dir": st_dir,
                    "workspaces_dir": ws_dir,
                    "default_worker_permission": "read-only"
                },
                "worker": {
                    "server_url": "http://10.0.0.1:8787/",
                    "id": "sys-json-worker",
                    "token": "inline-fallback",
                    "token_file": cfg_token_file,
                    "max_concurrency": 3,
                    "codex": {
                        "approval_policy": "never"
                    }
                },
                "sandbox": {
                    "mask_paths": ["/run/spire", "/run/openbao"]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut env = HashMap::new();
        env.insert(
            "CHOBITS_SYSTEM_CONFIG_DIR".into(),
            etc_dir.to_string_lossy().into_owned(),
        );

        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.worker_id, "sys-json-worker");
        assert_eq!(cfg.server_url, "http://10.0.0.1:8787");
        assert_eq!(cfg.token.as_deref(), Some("from-config-token-file"));
        assert_eq!(
            cfg.state_dir.as_deref(),
            Some(st_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            cfg.workspaces_dir.as_deref(),
            Some(ws_dir.to_string_lossy().as_ref())
        );
        assert_eq!(cfg.default_permission, "read-only");
        assert_eq!(cfg.max_concurrency, 3);
        assert_eq!(
            cfg.worker_section()
                .and_then(|w| w.get("codex"))
                .and_then(|c| c.get("approval_policy"))
                .and_then(Value::as_str),
            Some("never")
        );

        // 2. Systemd `CREDENTIALS_DIRECTORY/worker-token` overrides `worker.token_file` and inline `worker.token`
        fs::write(cred_dir.join("worker-token"), "from-systemd-cred\r\n").unwrap();
        env.insert(
            "CREDENTIALS_DIRECTORY".into(),
            cred_dir.to_string_lossy().into_owned(),
        );
        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.token.as_deref(), Some("from-systemd-cred"));

        // 3. `CHOBITS_WORKER_TOKEN_FILE` overrides `CREDENTIALS_DIRECTORY`
        let env_token_file = dir.path().join("env-token");
        fs::write(&env_token_file, "from-env-token-file\n").unwrap();
        env.insert(
            "CHOBITS_WORKER_TOKEN_FILE".into(),
            env_token_file.to_string_lossy().into_owned(),
        );
        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.token.as_deref(), Some("from-env-token-file"));

        // 4. `CHOBITS_WORKER_TOKEN` overrides `CHOBITS_WORKER_TOKEN_FILE`
        env.insert("CHOBITS_WORKER_TOKEN".into(), "from-env-inline".into());
        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.token.as_deref(), Some("from-env-inline"));

        // 5. XDG config (`$XDG_CONFIG_HOME/chobits/config.json`) + `$XDG_DATA_HOME/chobits` state_dir default
        fs::write(
            xdg_dir.join("chobits").join("config.json"),
            r#"{"worker":{"id":"xdg-worker","server_url":"http://10.0.0.2:8787"}}"#,
        )
        .unwrap();
        env.insert(
            "XDG_CONFIG_HOME".into(),
            xdg_dir.to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_DATA_HOME".into(),
            xdg_data_dir.to_string_lossy().into_owned(),
        );
        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.worker_id, "xdg-worker");
        assert_eq!(cfg.server_url, "http://10.0.0.2:8787");
        assert_eq!(
            cfg.state_dir.as_deref(),
            Some(xdg_data_dir.join("chobits").to_string_lossy().as_ref())
        );

        // 6. Missing explicit `CHOBITS_WORKER_TOKEN_FILE` fails fast, and TOML files are rejected
        let bad_toml = dir.path().join("bad.toml");
        fs::write(&bad_toml, "[worker]\nid = \"toml\"\n").unwrap();
        let mut toml_env = HashMap::new();
        toml_env.insert(
            "CHOBITS_CONFIG_FILE".into(),
            bad_toml.to_string_lossy().into_owned(),
        );
        assert!(
            load_worker_config_from_env("codex", None, &toml_env, dir.path().to_path_buf()).is_err()
        );

        env.remove("CHOBITS_WORKER_TOKEN");
        env.insert(
            "CHOBITS_WORKER_TOKEN_FILE".into(),
            dir.path().join("missing-token").to_string_lossy().into_owned(),
        );
        assert!(
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).is_err()
        );
    }

    #[test]
    fn pty_permission_flags_for_agy_and_claude() {
        assert_eq!(
            agy_pty_flags_for_permission(Some("full-access")).unwrap(),
            vec!["--mode", "auto", "--dangerously-skip-permissions"]
        );
        assert_eq!(
            agy_pty_flags_for_permission(Some("workspace-write")).unwrap(),
            vec!["--mode", "accept-edits", "--dangerously-skip-permissions"]
        );
        assert_eq!(
            agy_pty_flags_for_permission(Some("read-only")).unwrap(),
            vec!["--mode", "plan"]
        );
        assert!(agy_pty_flags_for_permission(Some("bogus")).is_err());

        assert_eq!(
            claude_pty_flags_for_permission(Some("full-access")).unwrap(),
            vec![
                "--permission-mode",
                "bypassPermissions",
                "--dangerously-skip-permissions"
            ]
        );
        assert_eq!(
            claude_pty_flags_for_permission(Some("workspace-write")).unwrap(),
            vec![
                "--permission-mode",
                "acceptEdits",
                "--dangerously-skip-permissions"
            ]
        );
        assert_eq!(
            claude_pty_flags_for_permission(Some("read-only")).unwrap(),
            vec!["--permission-mode", "plan"]
        );
        assert!(claude_pty_flags_for_permission(Some("bogus")).is_err());
    }

    #[test]
    fn system_home_paths_never_resolve_to_dot_config_or_dot_local() {
        for sys_home in ["/var/lib/chobits", "/var/lib", "/root", "/run/chobits", "/"] {
            let mut env = HashMap::new();
            env.insert("HOME".into(), sys_home.into());
            assert_eq!(default_xdg_config_path(&env), None, "home={sys_home}");
            assert_eq!(
                default_state_dir_from_env(&env, false),
                None,
                "home={sys_home}"
            );
            assert_eq!(
                default_state_dir_from_env(&env, true).as_deref(),
                Some("/var/lib/chobits"),
                "home={sys_home}"
            );
        }

        // System config path defaults state_dir to /var/lib/chobits even if HOME is a user home.
        let dir = tempfile::tempdir().unwrap();
        let sys_dir = dir.path().join("etc-chobits");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::write(
            sys_dir.join("config.json"),
            r#"{"worker":{"id":"sys-w","server_url":"http://127.0.0.1:8787"}}"#,
        )
        .unwrap();
        let mut env = HashMap::new();
        env.insert("HOME".into(), "/home/alice".into());
        env.insert(
            "CHOBITS_SYSTEM_CONFIG_DIR".into(),
            sys_dir.to_string_lossy().into_owned(),
        );
        let cfg =
            load_worker_config_from_env("codex", None, &env, dir.path().to_path_buf()).unwrap();
        assert_eq!(cfg.state_dir.as_deref(), Some("/var/lib/chobits"));
    }

    #[test]
    fn log_filter_reads_nested_and_top_level_keys() {
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        assert_eq!(cfg.log_filter(), None);

        cfg.file_cfg
            .insert("log_filter".into(), Value::String(" warn ".into()));
        assert_eq!(cfg.log_filter(), Some("warn"));

        let mut logging = Map::new();
        logging.insert("filter".into(), Value::String("debug".into()));
        cfg.file_cfg.insert("logging".into(), Value::Object(logging));
        assert_eq!(cfg.log_filter(), Some("debug"));
    }
}
