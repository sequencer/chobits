//! Process startup configuration. File and environment inputs are merged once, then
//! resolved into the settings for the selected service.
mod site;

pub use chobits_config::{AuthGateway, StudioStatic, StudioStaticConfig, parse_gateway_net};
pub use site::{
    AigisSiteSettings, BabylonSiteSettings, ResolvedAigisSettings, ResolvedBabylonSettings,
    ResolvedInternalSettings, SiteSettings, is_trusted_gateway_peer,
};

use anyhow::{Context, Result};

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::Path;

mod schema;
pub use schema::Settings;

use std::path::PathBuf;

pub(crate) trait TextSetting {
    fn trimmed(&self) -> Option<&str>;
    fn trimmed_string(&self) -> Option<String>;
    fn addr(&self, default: &str, name: &str) -> Result<SocketAddr>;
}

impl TextSetting for Option<String> {
    fn trimmed(&self) -> Option<&str> {
        self.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    fn trimmed_string(&self) -> Option<String> {
        self.trimmed().map(str::to_owned)
    }
    fn addr(&self, default: &str, name: &str) -> Result<SocketAddr> {
        self.as_deref()
            .unwrap_or(default)
            .parse()
            .with_context(|| format!("{name} must be an IP address and port"))
    }
}

pub const CONFIG_FILENAME: &str = "config.json";
pub const SYSTEM_CONFIG_DIR: &str = "/etc/chobits";
pub const SYSTEM_STATE_DIR: &str = "/var/lib/chobits";
pub const SYSTEM_RUNTIME_DIR: &str = "/run/chobits";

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

/// Return true when `path` is a system path where dot-prefixed XDG directories
/// (`.config`, `.local`) must never be placed.
pub fn is_system_home_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() || path == Path::new("/") || path == Path::new("/var") {
        return true;
    }
    SYSTEM_HOME_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(Path::new(prefix)))
}

/// Return true when `path` refers to a system configuration directory (`/etc/...`
/// or `$CHOBITS_SYSTEM_CONFIG_DIR/...`).
pub fn is_system_config_path_with(path: &Path, env: impl Fn(&str) -> Option<OsString>) -> bool {
    if path.starts_with(Path::new("/etc")) {
        return true;
    }
    if let Some(sys_dir) = env("CHOBITS_SYSTEM_CONFIG_DIR")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return path.starts_with(Path::new(&sys_dir));
    }
    false
}

/// Return true when the current effective UID is a system account (`0` or `< 1000`).
pub fn is_running_as_system_uid() -> bool {
    #[cfg(unix)]
    {
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return false;
        };
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(euid_str) = rest.split_whitespace().nth(1)
                    && let Ok(euid) = euid_str.parse::<u32>()
                {
                    return euid == 0 || euid < 1000;
                }
                break;
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn non_empty_env_str(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<String> {
    env(key)
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn default_config_dir_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = non_empty_env_str(&env, "XDG_CONFIG_HOME") {
        return Some(PathBuf::from(dir).join("chobits"));
    }
    let home = non_empty_env_str(&env, "HOME")?;
    let home_path = Path::new(&home);
    if is_system_home_path(home_path) {
        return None;
    }
    Some(home_path.join(".config").join("chobits"))
}

pub fn default_config_path_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    Some(default_config_dir_with(env)?.join(CONFIG_FILENAME))
}

pub fn system_config_path_in(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(CONFIG_FILENAME);
    candidate.is_file().then_some(candidate)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfigDefaults {
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub is_system: bool,
}

fn system_config_file_with(env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    non_empty_env_str(&env, "CHOBITS_SYSTEM_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(SYSTEM_CONFIG_DIR))
        .join(CONFIG_FILENAME)
}

/// Select one edit target. Never implicitly edit a system file just because
/// a regular user's configuration does not exist yet.
fn resolve_config_defaults_with(
    explicit_config: Option<&Path>,
    is_system_uid: bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> ResolvedConfigDefaults {
    let config_path = explicit_config
        .map(Path::to_path_buf)
        .or_else(|| non_empty_env_str(&env, "CHOBITS_CONFIG_FILE").map(PathBuf::from))
        .or_else(|| {
            if is_system_uid && non_empty_env_str(&env, "XDG_CONFIG_HOME").is_none() {
                None
            } else {
                default_config_path_with(&env)
            }
        })
        .unwrap_or_else(|| system_config_file_with(&env));

    let has_xdg_data = non_empty_env_str(&env, "XDG_DATA_HOME").is_some();
    let state_is_system = is_system_config_path_with(&config_path, &env)
        || (!has_xdg_data && (is_system_uid || default_state_dir_with(&env).is_none()));

    let state_dir = if state_is_system && !has_xdg_data {
        PathBuf::from(SYSTEM_STATE_DIR)
    } else {
        default_state_dir_with(&env).unwrap_or_else(|| PathBuf::from(SYSTEM_STATE_DIR))
    };

    let runtime_dir = if state_is_system {
        PathBuf::from(SYSTEM_RUNTIME_DIR)
    } else {
        default_runtime_dir_with(&env).unwrap_or_else(|| state_dir.join("run"))
    };

    ResolvedConfigDefaults {
        config_path,
        state_dir,
        runtime_dir,
        is_system: state_is_system,
    }
}

pub fn resolve_config_defaults(explicit_config: Option<&Path>) -> ResolvedConfigDefaults {
    resolve_config_defaults_with(explicit_config, is_running_as_system_uid(), |key| {
        std::env::var_os(key)
    })
}

/// Resolve the active config file path using precedence:
/// 1. Explicit `--config <PATH>`
/// 2. `CHOBITS_CONFIG_FILE`
/// 3. XDG config (`$XDG_CONFIG_HOME/chobits/config.json` or `~/.config/chobits/config.json`) if present
/// 4. System config dir (`$CHOBITS_SYSTEM_CONFIG_DIR/config.json` or `/etc/chobits/config.json` when `allow_default_etc` is true)
pub fn resolve_active_config_path_with(
    explicit_config: Option<&Path>,
    env: impl Fn(&str) -> Option<OsString>,
    allow_default_etc: bool,
) -> Option<PathBuf> {
    if let Some(p) = explicit_config {
        return Some(p.to_path_buf());
    }
    if let Some(env_cfg) = env("CHOBITS_CONFIG_FILE")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(env_cfg));
    }
    if let Some(xdg) = default_config_path_with(&env).filter(|p| p.is_file()) {
        return Some(xdg);
    }
    let sys_dir = env("CHOBITS_SYSTEM_CONFIG_DIR")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| allow_default_etc.then(|| PathBuf::from("/etc/chobits")));
    sys_dir.as_deref().and_then(system_config_path_in)
}

pub fn default_config_path() -> Option<PathBuf> {
    default_config_path_with(|key| std::env::var_os(key))
}

pub fn default_state_dir_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = non_empty_env_str(&env, "XDG_DATA_HOME") {
        return Some(PathBuf::from(dir).join("chobits"));
    }
    let home = non_empty_env_str(&env, "HOME")?;
    let home_path = Path::new(&home);
    if is_system_home_path(home_path) {
        return None;
    }
    Some(home_path.join(".local").join("share").join("chobits"))
}

pub fn default_state_dir() -> Option<PathBuf> {
    default_state_dir_with(|key| std::env::var_os(key))
}

pub fn default_runtime_dir_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let dir = env("XDG_RUNTIME_DIR")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    Some(PathBuf::from(dir).join("chobits"))
}

pub fn default_runtime_dir() -> Option<PathBuf> {
    default_runtime_dir_with(|key| std::env::var_os(key))
}

pub fn parse_settings_str(raw: &str, _path: Option<&Path>) -> Result<Settings> {
    Ok(serde_json::from_value(chobits_config::parse(raw)?)?)
}

impl Settings {
    pub fn load() -> Result<Self> {
        Self::load_from_path(None)
    }

    pub fn load_from_path(explicit_config: Option<&Path>) -> Result<Self> {
        Self::load_inner(explicit_config, |key| std::env::var_os(key), true)
    }

    pub fn load_with(env: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        Self::load_with_override(None, env)
    }

    pub fn load_with_override(
        explicit_config: Option<&Path>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self> {
        Self::load_inner(explicit_config, env, false)
    }

    pub fn load_for_status(
        explicit_config: Option<&Path>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<(Self, Option<PathBuf>)> {
        let mut settings = Self::load_inner(explicit_config, env, true)?;
        if let Some(path) = settings.worker_token_file()
            && path.starts_with("/run/credentials")
            && !path.exists()
        {
            // Status can run outside the service's private credentials directory.
            settings.site.http.token_file = None;
            settings.worker.token_file = None;
            settings.worker.token = None;
        }
        let path = settings.config_path.clone();
        Ok((settings, path))
    }

    fn load_inner(
        explicit_config: Option<&Path>,
        env: impl Fn(&str) -> Option<OsString>,
        allow_default_etc: bool,
    ) -> Result<Self> {
        let resolved_config =
            resolve_active_config_path_with(explicit_config, &env, allow_default_etc);

        let mut settings: Settings = match resolved_config.as_deref() {
            Some(path) => {
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Reading configuration file {}", path.display()))?;
                chobits_config::parse_for_server(&raw)
                    .and_then(|value| Ok(serde_json::from_value(value)?))
                    .with_context(|| format!("Parsing configuration file {}", path.display()))?
            }
            None => Settings::default(),
        };
        settings.apply_environment(&env)?;
        let using_system_config = resolved_config
            .as_deref()
            .is_some_and(|p| is_system_config_path_with(p, &env));
        let has_xdg_data = non_empty_env_str(&env, "XDG_DATA_HOME").is_some();
        if settings.site.state_dir.is_none() && !(using_system_config && !has_xdg_data) {
            settings.site.state_dir = default_state_dir_with(&env);
        }
        if settings.site.runtime_dir.is_none() {
            let system_home = non_empty_env_str(&env, "HOME")
                .is_some_and(|home| is_system_home_path(Path::new(&home)));
            settings.site.runtime_dir = if using_system_config
                || (system_home
                    && settings.site.state_dir.is_none()
                    && default_runtime_dir_with(&env).is_none())
            {
                Some(PathBuf::from("/run/chobits"))
            } else {
                default_runtime_dir_with(&env)
            };
        }
        settings.config_path = resolved_config;
        Ok(settings)
    }

    /// Apply one source at a time. Switching transport replaces all settings of
    /// the previous mode. A TCP override can refine an existing TCP listener.
    pub fn apply_auth_gateway(
        &mut self,
        socket_path: Option<String>,
        listen_addr: Option<String>,
        trusted_ips: Option<Vec<String>>,
        disabled: bool,
    ) -> Result<()> {
        use chobits_config::AuthGatewayConfig;
        let current = &mut self.site.auth_gateway;
        match (
            disabled,
            socket_path,
            listen_addr.is_some() || trusted_ips.is_some(),
        ) {
            (false, None, false) => {}
            (true, None, false) => *current = Some(None),
            (false, Some(path), false) => {
                *current = Some(Some(AuthGatewayConfig {
                    socket_path: Some(path),
                    ..Default::default()
                }));
            }
            (false, None, true) => {
                let old = current
                    .take()
                    .flatten()
                    .filter(|gateway| gateway.socket_path.is_none())
                    .unwrap_or_default();
                *current = Some(Some(AuthGatewayConfig {
                    socket_path: None,
                    listen_addr: listen_addr.or(old.listen_addr),
                    trusted_ips: trusted_ips.or(old.trusted_ips),
                }));
            }
            _ => anyhow::bail!(
                "Choose one auth gateway mode: disabled, Unix socket, or TCP with trusted IPs"
            ),
        }
        Ok(())
    }

    /// Apply one source at a time for `site.studio_static`. Switching transport
    /// replaces all settings of the previous mode. A TCP override can refine an
    /// existing TCP listener.
    pub fn apply_studio_static(
        &mut self,
        socket_path: Option<String>,
        listen_addr: Option<String>,
        allow_non_loopback: Option<bool>,
        disabled: bool,
    ) -> Result<()> {
        use chobits_config::StudioStaticConfig;
        let current = &mut self.site.studio_static;
        match (
            disabled,
            socket_path,
            listen_addr.is_some() || allow_non_loopback.is_some(),
        ) {
            (false, None, false) => {}
            (true, None, false) => *current = Some(None),
            (false, Some(path), false) => {
                *current = Some(Some(StudioStaticConfig {
                    socket_path: Some(path),
                    ..Default::default()
                }));
            }
            (false, None, true) => {
                let old = current
                    .take()
                    .flatten()
                    .filter(|studio| studio.socket_path.is_none())
                    .unwrap_or_default();
                *current = Some(Some(StudioStaticConfig {
                    socket_path: None,
                    listen_addr: listen_addr.or(old.listen_addr),
                    allow_non_loopback: allow_non_loopback.or(old.allow_non_loopback),
                }));
            }
            _ => anyhow::bail!(
                "Choose one studio_static mode: disabled, Unix socket, or TCP listen address"
            ),
        }
        Ok(())
    }

    pub fn apply_cli_serve_overrides(
        &mut self,
        listen_addr: Option<&str>,
        admin_socket: Option<&Path>,
        no_admin_socket: bool,
        state_dir: Option<&Path>,
        runtime_dir: Option<&Path>,
        site_id: Option<&str>,
    ) {
        if let Some(addr) = listen_addr {
            self.site.http.listen_addr = Some(addr.to_owned());
        }
        if let Some(sock) = admin_socket {
            self.site.http.enable_admin_socket = Some(true);
            self.site.http.admin_socket = Some(sock.to_path_buf());
        }
        if no_admin_socket {
            self.site.http.enable_admin_socket = Some(false);
        }
        if let Some(dir) = state_dir {
            self.site.state_dir = Some(dir.to_path_buf());
        }
        if let Some(dir) = runtime_dir {
            self.site.runtime_dir = Some(dir.to_path_buf());
        }
        if let Some(id) = site_id {
            self.site.id = Some(id.to_owned());
        }
    }

    pub fn log_filter(&self) -> &str {
        self.logging.filter.as_deref().unwrap_or("info")
    }
}

fn split_list(raw: &str, separator: char) -> impl Iterator<Item = &str> {
    raw.split(separator)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Parse total physical memory in GiB (rounded to nearest GiB, >= 1) from `/proc/meminfo`.
pub fn parse_proc_meminfo_gb(content: &str) -> Option<u64> {
    for line in content.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else {
            continue;
        };
        let kb_str = rest.split_whitespace().next()?;
        let kb: u64 = kb_str.parse().ok()?;
        if kb == 0 {
            return None;
        }
        return Some(((kb.saturating_add(524_288)) / 1_048_576).max(1));
    }
    None
}

fn detect_hostname() -> Option<String> {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Suggest a sanitized lowercase site domain derived from system hostname, excluding `localhost`/`local`.
pub fn detect_default_site_domain() -> Option<String> {
    let raw = detect_hostname()?;
    let candidate: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-'))
        .collect();
    let trimmed = candidate.trim_matches('.').to_owned();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || matches!(
            trimmed.as_str(),
            "local" | "localhost" | "localhost.localdomain"
        )
    {
        None
    } else {
        Some(trimmed)
    }
}

/// Detect static host capabilities (OS, arch, hostname, CPU cores, memory) via stdlib.
pub fn detect_site_features() -> crate::types::SiteFeatures {
    let memory_gb = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .as_deref()
        .and_then(parse_proc_meminfo_gb);
    crate::types::SiteFeatures {
        os: Some(std::env::consts::OS.to_owned()),
        arch: Some(std::env::consts::ARCH.to_owned()),
        hostname: detect_hostname(),
        cpu_cores: std::thread::available_parallelism().ok().map(|n| n.get()),
        memory_gb,
        harnesses: Vec::new(),
        protocol_version: Some(crate::types::PROTOCOL_VERSION),
        babylon_origin: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spiffe::{SpiffeSettings, SvidSourceSettings};
    use serde_json::json;

    #[test]
    fn companions_resolve_settings_without_the_worker_token_or_each_others_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        let pki = dir.path().join("internal-pki");
        crate::spiffe::internal_pki::ensure_dev_internal_pki(&pki, "dev", "chobits.local").unwrap();
        std::fs::write(
            &file,
            json!({
                "site": {
                    "id":"dev",
                    "internal": {
                        "ca_cert_file": pki.join("ca.crt"),
                        "aigis_cert": pki.join("aigis.crt"),
                        "aigis_key": pki.join("aigis.key"),
                        "babylon_cert": pki.join("babylon.crt"),
                        "babylon_key": pki.join("missing.key")
                    }
                },
                "worker": {"token_file": dir.path().join("missing-token")}
            })
            .to_string(),
        )
        .unwrap();
        let settings = Settings::load_with_override(Some(&file), |name| match name {
            "CHOBITS_STUDIO_ORIGIN" => Some("http://127.0.0.1:8080".into()),
            _ => None,
        })
        .unwrap();
        assert!(settings.site().is_err());
        let aigis = settings.aigis_site().unwrap();
        use crate::spiffe::internal_pki::configured_internal_mtls;
        let transport = crate::spiffe::SpiffeTransport::default();
        configured_internal_mtls(&aigis.internal, "dev", "aigis", &transport).unwrap();
        assert!(configured_internal_mtls(&aigis.internal, "other", "aigis", &transport).is_err());
        let babylon = settings.babylon_site().unwrap();
        assert!(
            configured_internal_mtls(&babylon.internal, "dev", "babylon", &transport).is_err()
        );
        assert_eq!(
            aigis.aigis.studio_origin.as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(aigis.aigis.studio_origin, babylon.babylon.studio_origin);
    }

    #[test]
    fn file_and_env_resolve_to_a_stable_site_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chobits.json");
        let file = json!({
            "site": {
                "id": "from-file", "database_url": "dbname=test",
                "http": {"listen_addr": "127.0.0.1:0", "max_body_bytes": 512}
            },
            "worker": {"token": "from-file"}
        });
        std::fs::write(&path, file.to_string()).unwrap();
        let settings = Settings::load_with(|key| match key {
            "CHOBITS_CONFIG_FILE" => Some(path.as_os_str().to_owned()),
            "CHOBITS_SITE_ID" => Some("from-env".into()),
            "CHOBITS_WORKER_TOKEN" => Some("".into()),
            "CHOBITS_MAX_BODY_BYTES" => Some("1024".into()),
            _ => None,
        })
        .unwrap();
        std::fs::remove_file(path).unwrap();
        let server = settings.site().unwrap();
        assert_eq!(server.listen_addr.port(), 0);
        assert_eq!(server.max_body_bytes, 1024);
        assert_eq!(server.site_id, "from-env");
        assert_eq!(server.database_url, "dbname=test");
        assert_eq!(server.worker_token.as_deref(), Some(""));
        assert!(server.validate_worker_token().is_err());
        assert!(
            parse_settings_str(r#"{"directory":{"listen_addr":"127.0.0.1:8700"}}"#, None).is_err()
        );
        assert!(
            parse_settings_str(
                r#"{"site":{"id":"x","federation":{"directory_url":"https://dir.example"}}}"#,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn spiffe_settings_resolve_without_a_socket_or_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("cert.pem");
        let key = dir.path().join("key.pem");
        let bundle = dir.path().join("bundle.pem");
        let socket = dir.path().join("workload.sock");
        let file = dir.path().join("chobits.json");
        std::fs::write(
            &file,
            json!({
                "spiffe": {
                    "tls": {"cert": cert, "key": key, "bundle": bundle},
                    "trust_domains": ["example.org"]
                }
            })
            .to_string(),
        )
        .unwrap();

        let load = |with_socket| {
            Settings::load_with(|name| match name {
                "CHOBITS_CONFIG_FILE" => Some(file.clone().into_os_string()),
                "CHOBITS_SPIFFE_SOCKET" if with_socket => Some(socket.clone().into_os_string()),
                _ => None,
            })
            .unwrap()
        };
        let settings = load(false);
        let spiffe = SpiffeSettings::from(&settings);
        assert_eq!(spiffe.trust_domains, ["example.org"]);
        assert_eq!(
            spiffe.source,
            Some(SvidSourceSettings::PemFiles { cert, key, bundle })
        );
        assert_eq!(
            SpiffeSettings::from(&load(true)).source,
            Some(SvidSourceSettings::WorkloadApi(
                socket.to_str().unwrap().into()
            ))
        );
    }

    #[test]
    fn workers_accept_mcp_arrays_without_a_database() {
        let settings: Settings = serde_json::from_value(json!({
            "site": {"domain": "worker-node.example.org"},
            "worker": {"mcp": {"servers": [{"name":"one", "url":"http://localhost/mcp"}]}},
            "sandbox": {"mask_paths": ["/run/one", "/run/with:colon"]}
        }))
        .unwrap();
        let mcp_servers = settings.worker.mcp.servers.as_ref().unwrap();
        assert_eq!(mcp_servers.len(), 1);
        assert_eq!(mcp_servers[0].name, "one");
        let sandbox = settings.sandbox.mask_paths.as_ref().unwrap();
        assert_eq!(sandbox[1], Path::new("/run/with:colon"));
        assert_eq!(
            settings.site().unwrap().database_url,
            "/var/lib/chobits/site.db"
        );
    }

    #[test]
    fn explicit_missing_malformed_or_unknown_configuration_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let load = || {
            Settings::load_with(|k| {
                (k == "CHOBITS_CONFIG_FILE").then(|| path.clone().into_os_string())
            })
        };
        assert!(load().is_err());
        std::fs::write(&path, "{").unwrap();
        assert!(load().is_err());
        std::fs::write(&path, r#"{"site":{"http":{"max_body_bytes":"large"}}}"#).unwrap();
        assert!(load().is_err());
        std::fs::write(&path, r#"{"site":{"http":{"max_body_byts":20}}}"#).unwrap();
        assert!(load().is_err());
    }

    #[test]
    fn xdg_default_config_and_state_dir_and_explicit_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let xdg_cfg_dir = dir.path().join("xdg-cfg").join("chobits");
        let xdg_data_dir = dir.path().join("xdg-data");
        std::fs::create_dir_all(&xdg_cfg_dir).unwrap();
        std::fs::write(
            xdg_cfg_dir.join("config.json"),
            json!({
                "site": {
                    "id": "from-xdg",
                    "harness_permission_limits": {"codex":"read-only"}
                }
            })
            .to_string(),
        )
        .unwrap();

        let explicit_path = dir.path().join("explicit.json");
        std::fs::write(
            &explicit_path,
            json!({
                "site": {
                    "id": "from-explicit"
                }
            })
            .to_string(),
        )
        .unwrap();

        let xdg_loaded = Settings::load_with_override(None, |key| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().join("xdg-cfg").into_os_string()),
            "XDG_DATA_HOME" => Some(xdg_data_dir.clone().into_os_string()),
            _ => None,
        })
        .unwrap();
        let xdg_site = xdg_loaded.site().unwrap();
        assert_eq!(xdg_site.site_id, "from-xdg");
        assert_eq!(xdg_site.state_dir, xdg_data_dir.join("chobits"));
        assert_eq!(
            xdg_site.workspaces_dir,
            xdg_data_dir.join("chobits").join("workspaces")
        );
        assert_eq!(xdg_site.harness_permission_limits["codex"], "read-only");

        let explicit_loaded = Settings::load_with_override(Some(&explicit_path), |key| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().join("xdg-cfg").into_os_string()),
            "CHOBITS_CONFIG_FILE" => Some(dir.path().join("nonexistent.json").into_os_string()),
            "HOME" => Some(dir.path().as_os_str().to_owned()),
            _ => None,
        })
        .unwrap();
        let explicit_site = explicit_loaded.site().unwrap();
        assert_eq!(explicit_site.site_id, "from-explicit");
        assert!(explicit_site.harness_permission_limits.is_empty());
        assert_eq!(
            explicit_site.state_dir,
            dir.path().join(".local").join("share").join("chobits")
        );
    }

    #[test]
    fn storage_config_defaults_to_fs_and_supports_s3_and_rejects_unknown() {
        let dir = tempfile::tempdir().unwrap();
        // Missing site.id is rejected (no silent "local" fallback).
        let missing_id = Settings::load_with_override(None, |key| match key {
            "XDG_DATA_HOME" => Some(dir.path().as_os_str().to_owned()),
            _ => None,
        })
        .unwrap();
        assert!(missing_id.site().is_err());

        let default_settings = Settings::load_with_override(None, |key| match key {
            "CHOBITS_SITE_DOMAIN" => Some("fs.example.org".into()),
            "XDG_DATA_HOME" => Some(dir.path().as_os_str().to_owned()),
            _ => None,
        })
        .unwrap();
        let default_site = default_settings.babylon_site().unwrap();
        assert_eq!(default_site.site_id, "fs.example.org");
        assert_eq!(
            default_site.storage,
            crate::blobs::BlobStorageConfig::Fs {
                root: dir.path().join("chobits").join("blobs"),
            }
        );

        let s3_settings = Settings::load_with_override(None, |key| match key {
            "CHOBITS_SITE_ID" => Some("s3.example.org".into()),
            "CHOBITS_STORAGE_BACKEND" => Some("s3".into()),
            "CHOBITS_S3_BUCKET" => Some("chobits-blobs".into()),
            "CHOBITS_S3_PREFIX" => Some("prod/".into()),
            "CHOBITS_S3_ENDPOINT" => Some("http://127.0.0.1:9000".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            s3_settings.babylon_site().unwrap().storage,
            crate::blobs::BlobStorageConfig::S3 {
                bucket: "chobits-blobs".into(),
                root: Some("prod/".into()),
                region: None,
                endpoint: Some("http://127.0.0.1:9000".into()),
                access_key_id: None,
                secret_access_key: None,
                disable_config_load: false,
            }
        );

        let bad_settings = Settings::load_with_override(None, |key| match key {
            "CHOBITS_SITE_ID" => Some("bad.example.org".into()),
            "CHOBITS_STORAGE_BACKEND" => Some("bogus".into()),
            _ => None,
        })
        .unwrap();
        assert!(bad_settings.babylon_site().is_err());
        assert!(bad_settings.site().is_ok());
    }

    #[test]
    fn xdg_json_discovery_and_federation_spiffe_validation() {
        let dir = tempfile::tempdir().unwrap();
        let xdg_cfg_dir = dir.path().join("xdg-cfg").join("chobits");
        std::fs::create_dir_all(&xdg_cfg_dir).unwrap();
        // Legacy config.toml is ignored
        std::fs::write(
            xdg_cfg_dir.join("config.toml"),
            "[site]\nid = \"ignored\"\n",
        )
        .unwrap();
        std::fs::write(
            xdg_cfg_dir.join("config.json"),
            json!({
                "site": {
                    "id": "fed-node-1",
                    "default_worker_permission": "workspace-write"
                }
            })
            .to_string(),
        )
        .unwrap();

        let loaded = Settings::load_with_override(None, |key| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().join("xdg-cfg").into_os_string()),
            _ => None,
        })
        .unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.site_id, "fed-node-1");
        assert_eq!(
            site.default_worker_permission.as_deref(),
            Some("workspace-write")
        );
        assert!(parse_settings_str(r#"{"site":{"id":"x","publish":[]}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"id":"x","agents":[]}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"id":"x"},"agents":[]}"#, None).is_err());
        assert_eq!(site.runtime_dir, PathBuf::from("/var/lib/chobits/run"));
        assert_eq!(
            site.auth_gateway,
            AuthGateway::Unix {
                socket_path: PathBuf::from("/var/lib/chobits/run/proxy/http.sock")
            }
        );
        assert_eq!(
            site.admin_socket,
            PathBuf::from("/var/lib/chobits/run/admin.sock")
        );
        assert_eq!(
            site.credentials_dir(),
            PathBuf::from("/var/lib/chobits/credentials")
        );

        let xdg_rt_dir = dir.path().join("xdg-rt");
        let rt_loaded = Settings::load_with_override(None, |key| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().join("xdg-cfg").into_os_string()),
            "XDG_RUNTIME_DIR" => Some(xdg_rt_dir.clone().into_os_string()),
            _ => None,
        })
        .unwrap();
        let rt_site = rt_loaded.site().unwrap();
        assert_eq!(rt_site.runtime_dir, xdg_rt_dir.join("chobits"));
        assert_eq!(
            rt_site.auth_gateway,
            AuthGateway::Unix {
                socket_path: xdg_rt_dir.join("chobits/proxy/http.sock")
            }
        );
    }

    #[test]
    fn rejects_retired_worker_entries_and_invalid_hop_depth_and_validates_v2_federation_config() {
        let dup_json = json!({
            "site": {
                "id": "site-a",
                "workers": {
                    "entries": [
                        {"name": "codex-1", "harness": "codex"},
                        {"name": "codex-2", "harness": "codex"}
                    ]
                }
            }
        })
        .to_string();
        assert!(parse_settings_str(&dup_json, Some(Path::new("config.json"))).is_err());

        let bad_hop = r#"{"site":{"id":"site-a","studio":{"max_agent_hop_depth":257}}}"#;
        let bad_hop_settings = parse_settings_str(bad_hop, Some(Path::new("cfg.json"))).unwrap();
        assert!(bad_hop_settings.site().is_err());

        // Unknown fields and TOML inputs rejected (including removed legacy fallbacks)
        assert!(
            parse_settings_str("[site]\nid = \"site-a\"\n", Some(Path::new("config.toml")))
                .is_err()
        );
        assert!(parse_settings_str(r#"{"federation":{"unknown_key":1}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"federation":{"workspaces_dir":"/tmp/x"}}"#, None).is_err());
        assert!(
            parse_settings_str(r#"{"site":{"workers":{"workspaces_dir":"/tmp/x"}}}"#, None)
                .is_err()
        );
        assert!(parse_settings_str(r#"{"worker":{"accounts_dir":"/tmp/x"}}"#, None).is_err());
        assert!(
            parse_settings_str(r#"{"worker":{"omp":{"session_dir":"/tmp/x"}}}"#, None).is_err()
        );
        assert!(parse_settings_str(r#"{"federation":{"worker_token":"x"}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"token":"x"}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"managed":true}}}"#, None).is_err());
        assert!(
            parse_settings_str(r#"{"site":{"workers":{"auto_discover":true}}}"#, None).is_err()
        );
        assert!(parse_settings_str(r#"{"site":{"admins":["alice@site-a"]}}"#, None).is_err());
        assert!(
            parse_settings_str(
                r#"{"site":{"id":"site-a","workers":{"local_owners":{}}}}"#,
                None
            )
            .is_err()
        );

        // Valid v2 config resolves all v2 fields
        let v2_json = json!({
            "site": {
                "id": "site-a",
                "allow_loopback_peers": true,
                "workspaces_dir": "/tmp/ws-a",
                "http": {
                    "proxy_socket": "/run/chobits/proxy/custom.sock"
                },
                "studio": {
                    "max_agent_hop_depth": 12
                }
            },
            "worker": {
                "token": "worker-secret",
                "heartbeat_interval_ms": 5000,
                "max_concurrency": 4,
                "max_warm_sessions": 8,
                "session_idle_ttl_secs": 180
            },
            "sandbox": {
                "harness_state_dirs": ["/home/user/.codex"]
            }
        })
        .to_string();
        let v2_settings = parse_settings_str(&v2_json, Some(Path::new("config.json"))).unwrap();
        let site = v2_settings.site().unwrap();
        assert_eq!(
            site.auth_gateway,
            AuthGateway::Unix {
                socket_path: "/run/chobits/proxy/custom.sock".into()
            }
        );
        assert_eq!(site.worker_token.as_deref(), Some("worker-secret"));
        assert_eq!(site.workspaces_dir, PathBuf::from("/tmp/ws-a"));
        assert_eq!(site.max_agent_hop_depth, 12);
        assert!(site.allow_loopback_peers);
        site.validate_worker_token().unwrap();

        // Missing worker_token fails validation
        let missing_tok = parse_settings_str(r#"{"site":{"id":"site-a"}}"#, None).unwrap();
        assert!(missing_tok.site().unwrap().validate_worker_token().is_err());
    }

    #[test]
    fn auth_gateway_trusted_cidrs_token_file_and_collision_validation() {
        let dir = tempfile::tempdir().unwrap();
        let tok_file = dir.path().join("worker-token");
        std::fs::write(&tok_file, "  file-backed-worker-secret \n").unwrap();

        let cfg = parse_settings_str(
            &json!({
                "site": {
                    "id": "app-site",
                    "http": {
                        "listen_addr": "127.0.0.1:8787",
                        "proxy_listen_addr": "0.0.0.0:8789",
                        "trusted_proxies": ["127.0.0.1", "10.233.1.0/24", "::1", "fd00:1234::/64"],
                        "enable_proxy_socket": false
                    }
                },
                "worker": {
                    "token_file": tok_file
                }
            })
            .to_string(),
            Some(Path::new("config.json")),
        )
        .unwrap();
        let site = cfg.site().unwrap();
        let AuthGateway::Tcp {
            listen_addr,
            trusted_ips,
        } = &site.auth_gateway
        else {
            panic!("expected TCP auth gateway")
        };
        assert_eq!(*listen_addr, "0.0.0.0:8789".parse().unwrap());
        assert_eq!(
            site.worker_token.as_deref(),
            Some("file-backed-worker-secret")
        );
        site.validate_worker_token().unwrap();

        // Default-deny when empty
        assert!(!is_trusted_gateway_peer(&[], "127.0.0.1".parse().unwrap()));

        // Exact & CIDR matching including IPv4-mapped IPv6 addresses
        assert!(is_trusted_gateway_peer(
            trusted_ips,
            "127.0.0.1".parse().unwrap()
        ));
        assert!(is_trusted_gateway_peer(
            trusted_ips,
            "::ffff:127.0.0.1".parse().unwrap()
        ));
        assert!(!is_trusted_gateway_peer(
            trusted_ips,
            "127.0.0.2".parse().unwrap()
        ));
        assert!(is_trusted_gateway_peer(
            trusted_ips,
            "10.233.1.42".parse().unwrap()
        ));
        assert!(is_trusted_gateway_peer(
            trusted_ips,
            "::ffff:10.233.1.254".parse().unwrap()
        ));
        assert!(!is_trusted_gateway_peer(
            trusted_ips,
            "10.233.2.1".parse().unwrap()
        ));
        assert!(is_trusted_gateway_peer(trusted_ips, "::1".parse().unwrap()));
        assert!(is_trusted_gateway_peer(
            trusted_ips,
            "fd00:1234::abcd".parse().unwrap()
        ));
        assert!(!is_trusted_gateway_peer(
            trusted_ips,
            "fd00:9999::1".parse().unwrap()
        ));

        // Reject invalid CIDR and listener port collisions
        assert!(parse_gateway_net("10.0.0.1/33").is_err());
        assert!(parse_gateway_net("::1/129").is_err());
        assert!(parse_gateway_net("gateway.internal").is_err());

        let colliding = parse_settings_str(
            r#"{"site":{"id":"site-a","http":{"listen_addr":"127.0.0.1:8787","proxy_listen_addr":"0.0.0.0:8787","enable_proxy_socket":false,"trusted_proxies":["127.0.0.1"]}}}"#,
            None,
        )
        .unwrap();
        assert!(colliding.site().is_err());
    }

    #[test]
    fn external_worker_token_file_and_credentials_directory_override_stale_inline_token() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("chobits.json");
        std::fs::write(
            &cfg_path,
            json!({
                "site": { "id": "rot-site" },
                "worker": { "token": "dummy-stale-inline-token" }
            })
            .to_string(),
        )
        .unwrap();

        let runtime_file = dir.path().join("rotated-worker-token");
        std::fs::write(&runtime_file, "dummy-file-token-v1\n").unwrap();

        // 1. CHOBITS_WORKER_TOKEN_FILE takes precedence over inline worker.token and picks up rotation.
        let load_with_file = || {
            Settings::load_with_override(Some(&cfg_path), |k| match k {
                "CHOBITS_WORKER_TOKEN_FILE" => Some(runtime_file.clone().into_os_string()),
                _ => None,
            })
            .unwrap()
            .site()
            .unwrap()
        };
        assert_eq!(
            load_with_file().worker_token.as_deref(),
            Some("dummy-file-token-v1")
        );

        std::fs::write(&runtime_file, "dummy-file-token-v2\n").unwrap();
        assert_eq!(
            load_with_file().worker_token.as_deref(),
            Some("dummy-file-token-v2")
        );

        // 2. Systemd CREDENTIALS_DIRECTORY (`worker-token`) also overrides stale inline worker.token.
        let cred_dir = dir.path().join("creds");
        std::fs::create_dir_all(&cred_dir).unwrap();
        std::fs::write(cred_dir.join("worker-token"), "dummy-cred-dir-token\n").unwrap();
        let from_cred = Settings::load_with_override(Some(&cfg_path), |k| match k {
            "CREDENTIALS_DIRECTORY" => Some(cred_dir.clone().into_os_string()),
            _ => None,
        })
        .unwrap()
        .site()
        .unwrap();
        assert_eq!(
            from_cred.worker_token.as_deref(),
            Some("dummy-cred-dir-token")
        );

        // 3. Config-file `worker.token_file` also beats stale inline `worker.token`.
        let both_cfg = parse_settings_str(
            &json!({
                "site": { "id": "both-site" },
                "worker": {
                    "token": "dummy-stale-inline-token",
                    "token_file": runtime_file,
                }
            })
            .to_string(),
            None,
        )
        .unwrap();
        assert_eq!(
            both_cfg.site().unwrap().worker_token.as_deref(),
            Some("dummy-file-token-v2")
        );
    }

    #[test]
    fn system_paths_never_use_dot_prefixed_xdg_dirs() {
        for sys_home in [
            "/var/lib/chobits",
            "/var/lib",
            "/var/empty",
            "/var",
            "/run/chobits",
            "/etc/chobits",
            "/root",
            "/",
            "/nonexistent",
        ] {
            let env = |k: &str| (k == "HOME").then(|| OsString::from(sys_home));
            assert!(
                is_system_home_path(Path::new(sys_home)),
                "expected system path: {sys_home}"
            );
            assert_eq!(default_config_path_with(env), None, "home={sys_home}");
            assert_eq!(default_state_dir_with(env), None, "home={sys_home}");

            let loaded = Settings::load_with_override(None, |k| match k {
                "HOME" => Some(OsString::from(sys_home)),
                "CHOBITS_SITE_ID" => Some(OsString::from("sys.example.org")),
                _ => None,
            })
            .unwrap();
            let site = loaded.site().unwrap();
            assert_eq!(site.state_dir, PathBuf::from("/var/lib/chobits"));
            assert_eq!(site.runtime_dir, PathBuf::from("/run/chobits"));
            let state_str = site.state_dir.to_string_lossy();
            assert!(
                !state_str.contains("/.local"),
                "home={sys_home}: {state_str}"
            );
            assert!(
                !state_str.contains("/.config"),
                "home={sys_home}: {state_str}"
            );

            let resolved = resolve_config_defaults_with(None, false, env);
            assert!(resolved.is_system, "home={sys_home}");
            assert_eq!(
                resolved.config_path,
                PathBuf::from("/etc/chobits/config.json")
            );
            assert_eq!(resolved.state_dir, PathBuf::from("/var/lib/chobits"));
            assert_eq!(resolved.runtime_dir, PathBuf::from("/run/chobits"));
        }

        // System config path defaults state/runtime to /var/lib/chobits and /run/chobits even for regular user HOME
        let dir = tempfile::tempdir().unwrap();
        let sys_cfg_dir = dir.path().join("etc-chobits");
        std::fs::create_dir_all(&sys_cfg_dir).unwrap();
        std::fs::write(
            sys_cfg_dir.join("config.json"),
            r#"{"site":{"id":"etc-site.example.org"}}"#,
        )
        .unwrap();
        let env_user = |k: &str| match k {
            "HOME" => Some(OsString::from("/home/alice")),
            "CHOBITS_SYSTEM_CONFIG_DIR" => Some(sys_cfg_dir.clone().into_os_string()),
            _ => None,
        };
        let sys_loaded =
            Settings::load_with_override(Some(&sys_cfg_dir.join("config.json")), env_user).unwrap();
        assert_eq!(
            sys_loaded.site().unwrap().state_dir,
            PathBuf::from("/var/lib/chobits")
        );

        let sys_defaults =
            resolve_config_defaults_with(Some(&sys_cfg_dir.join("config.json")), false, env_user);
        assert!(sys_defaults.is_system);
        assert_eq!(sys_defaults.config_path, sys_cfg_dir.join("config.json"));
        assert_eq!(sys_defaults.state_dir, PathBuf::from("/var/lib/chobits"));
        assert_eq!(sys_defaults.runtime_dir, PathBuf::from("/run/chobits"));

        // A system file existing on disk is no reason to write to it.
        let edit = resolve_config_defaults_with(None, false, env_user);
        assert_eq!(
            edit.config_path,
            Path::new("/home/alice/.config/chobits/config.json")
        );

        // Normal user HOME uses XDG paths
        let user_defaults = resolve_config_defaults_with(None, false, |k| {
            (k == "HOME").then(|| OsString::from("/home/alice"))
        });
        assert!(!user_defaults.is_system);
        assert_eq!(
            user_defaults.config_path,
            PathBuf::from("/home/alice/.config/chobits/config.json")
        );
        assert_eq!(
            user_defaults.state_dir,
            PathBuf::from("/home/alice/.local/share/chobits")
        );
        assert_eq!(
            user_defaults.runtime_dir,
            PathBuf::from("/home/alice/.local/share/chobits/run")
        );

        // System UID uses system paths even if HOME is /home/svc
        let uid_defaults = resolve_config_defaults_with(None, true, |k| {
            (k == "HOME").then(|| OsString::from("/home/svc"))
        });
        assert!(uid_defaults.is_system);
        assert_eq!(
            uid_defaults.config_path,
            PathBuf::from("/etc/chobits/config.json")
        );
        assert_eq!(uid_defaults.state_dir, PathBuf::from("/var/lib/chobits"));
        assert_eq!(uid_defaults.runtime_dir, PathBuf::from("/run/chobits"));
    }
}
