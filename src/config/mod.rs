//! Process startup configuration. File and environment inputs are merged once, then
//! resolved into the settings for the selected service.
mod bao;
mod site;

pub use bao::{GateSettings, McpSettings};
pub use site::{
    SiteSettings, TrustedProxyNet, canonical_ip, is_trusted_proxy_peer, parse_trusted_proxy_net,
};

use anyhow::{Context, Result};

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::Path;
use zeroize::Zeroizing;

mod schema;
pub use schema::{
    AutoPublishSpec, DefaultAgentPolicySpec, ManagedWorkerSpec, Settings,
};

use std::path::PathBuf;

pub(crate) trait TextSetting {
    fn trimmed(&self) -> Option<&str>;
    fn trimmed_string(&self) -> Option<String>;
    fn secret(&self) -> Option<Zeroizing<String>>;
    fn addr(&self, default: &str, name: &str) -> Result<SocketAddr>;
}

impl TextSetting for Option<String> {
    fn trimmed(&self) -> Option<&str> {
        self.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    fn trimmed_string(&self) -> Option<String> {
        self.trimmed().map(str::to_owned)
    }
    fn secret(&self) -> Option<Zeroizing<String>> {
        self.trimmed_string().map(Zeroizing::new)
    }
    fn addr(&self, default: &str, name: &str) -> Result<SocketAddr> {
        self.as_deref()
            .unwrap_or(default)
            .parse()
            .with_context(|| format!("{name} must be an IP address and port"))
    }
}

fn default_config_dir_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = env("XDG_CONFIG_HOME")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir).join("chobits"));
    }
    let home = env("HOME")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    Some(PathBuf::from(home).join(".config").join("chobits"))
}

pub const CONFIG_FILENAME: &str = "config.json";

pub fn default_config_path_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    Some(default_config_dir_with(env)?.join(CONFIG_FILENAME))
}

pub fn system_config_path_in(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(CONFIG_FILENAME);
    candidate.is_file().then_some(candidate)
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
    if let Some(dir) = env("XDG_DATA_HOME")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir).join("chobits"));
    }
    let home = env("HOME")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("chobits"),
    )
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
    Ok(serde_json::from_str::<Settings>(raw)?)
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
        let resolved_config = resolve_active_config_path_with(explicit_config, &env, true);
        let mut settings: Settings = match resolved_config.as_deref() {
            Some(path) => {
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Reading configuration file {}", path.display()))?;
                parse_settings_str(&raw, Some(path))
                    .with_context(|| format!("Parsing configuration file {}", path.display()))?
            }
            None => Settings::default(),
        };
        settings.apply_environment(&env)?;
        if let Some(ref tf) = settings.worker.token_file
            && tf.starts_with("/run/credentials")
            && !tf.exists()
        {
            settings.worker.token_file = None;
        }
        if settings.site.state_dir.is_none() {
            settings.site.state_dir = default_state_dir_with(&env);
        }
        if settings.site.runtime_dir.is_none() {
            let sys_rt = PathBuf::from("/run/chobits");
            let xdg_rt = default_runtime_dir_with(&env);
            if sys_rt.join("proxy").join("http.sock").exists() {
                settings.site.runtime_dir = Some(sys_rt);
            } else if let Some(xdg) = xdg_rt
                .as_ref()
                .filter(|d| d.join("proxy").join("http.sock").exists())
            {
                settings.site.runtime_dir = Some(xdg.clone());
            } else if sys_rt.is_dir() {
                settings.site.runtime_dir = Some(sys_rt);
            } else {
                settings.site.runtime_dir = xdg_rt;
            }
        }
        Ok((settings, resolved_config))
    }

    fn load_inner(
        explicit_config: Option<&Path>,
        env: impl Fn(&str) -> Option<OsString>,
        allow_default_etc: bool,
    ) -> Result<Self> {
        let resolved_config = resolve_active_config_path_with(explicit_config, &env, allow_default_etc);

        let mut settings: Settings = match resolved_config.as_deref() {
            Some(path) => {
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Reading configuration file {}", path.display()))?;
                parse_settings_str(&raw, Some(path))
                    .with_context(|| format!("Parsing configuration file {}", path.display()))?
            }
            None => Settings::default(),
        };
        settings.apply_environment(&env)?;
        if settings.site.state_dir.is_none() {
            settings.site.state_dir = default_state_dir_with(&env);
        }
        if settings.site.runtime_dir.is_none() {
            settings.site.runtime_dir = default_runtime_dir_with(&env);
        }
        Ok(settings)
    }

    pub fn apply_cli_serve_overrides(
        &mut self,
        listen_addr: Option<&str>,
        proxy_listen_addr: Option<&str>,
        trusted_proxies: Option<&[String]>,
        proxy_socket: Option<&Path>,
        no_proxy_socket: bool,
        admin_socket: Option<&Path>,
        no_admin_socket: bool,
        state_dir: Option<&Path>,
        runtime_dir: Option<&Path>,
        site_id: Option<&str>,
    ) {
        if let Some(addr) = listen_addr {
            self.site.http.listen_addr = Some(addr.to_owned());
        }
        if let Some(addr) = proxy_listen_addr {
            self.site.http.proxy_listen_addr = Some(addr.to_owned());
        }
        if let Some(trusted) = trusted_proxies {
            self.site.http.trusted_proxies = Some(trusted.to_vec());
        }
        if let Some(sock) = proxy_socket {
            self.site.http.proxy_socket = Some(sock.to_path_buf());
        }
        if no_proxy_socket {
            self.site.http.enable_proxy_socket = Some(false);
        }
        if let Some(sock) = admin_socket {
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

    pub fn directory(&self) -> Result<DirectorySettings> {
        let default_db = self
            .site
            .state_dir
            .as_deref()
            .unwrap_or_else(|| Path::new("/var/lib/chobits"))
            .join("directory.db")
            .to_string_lossy()
            .into_owned();
        Ok(DirectorySettings {
            listen_addr: self
                .directory
                .listen_addr
                .addr("127.0.0.1:8700", "CHOBITS_DIRECTORY_LISTEN_ADDR")?,
            require_read: self.directory.require_spiffe_read.unwrap_or(true),
            database_path: self
                .directory
                .database_path
                .trimmed_string()
                .unwrap_or(default_db),
        })
    }

    fn sandbox(&self) -> crate::sandbox::SandboxConfig {
        let bwrap_bin = self.sandbox.bwrap_bin.trimmed_string();
        let mask_paths = self.sandbox.mask_paths.clone().unwrap_or_else(|| {
            if bwrap_bin.is_some() {
                vec!["/run/spire".into(), "/run/openbao".into()]
            } else {
                Vec::new()
            }
        });
        let harness_state_dirs = self.sandbox.harness_state_dirs.clone().unwrap_or_default();
        crate::sandbox::SandboxConfig {
            bwrap_bin,
            mask_paths,
            harness_state_dirs,
        }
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
        || matches!(trimmed.as_str(), "local" | "localhost" | "localhost.localdomain")
    {
        None
    } else {
        Some(trimmed)
    }
}

/// Detect static host capabilities (OS, arch, hostname, CPU cores, memory, harnesses) via stdlib.
pub fn detect_site_features(harnesses: Vec<String>) -> crate::federation::types::SiteFeatures {
    let memory_gb = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .as_deref()
        .and_then(parse_proc_meminfo_gb);
    let mut clean_harnesses: Vec<String> = harnesses
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    clean_harnesses.sort();
    clean_harnesses.dedup();
    crate::federation::types::SiteFeatures {
        os: Some(std::env::consts::OS.to_owned()),
        arch: Some(std::env::consts::ARCH.to_owned()),
        hostname: detect_hostname(),
        cpu_cores: std::thread::available_parallelism().ok().map(|n| n.get()),
        memory_gb,
        harnesses: clean_harnesses,
    }
}

pub struct DirectorySettings {
    pub listen_addr: SocketAddr,
    pub require_read: bool,
    pub database_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spiffe::{SpiffeSettings, SvidSourceSettings};
    use serde_json::json;

    #[test]
    fn file_and_env_resolve_to_a_stable_site_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chobits.json");
        let file = json!({
            "site": {
                "id": "from-file", "database_url": "dbname=test",
                "http": {"listen_addr": "127.0.0.1:0", "max_body_bytes": 512},
                "compaction": {"max_turns": 8}
            },
            "directory": {"require_spiffe_read": false},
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
        let local = "127.0.0.1:54321".parse().unwrap();
        let site =
            crate::federation::SiteConfig::from_settings(&server, local, &Default::default());
        assert_eq!(site.site_id, "from-env");
        assert_eq!(site.endpoint, "http://127.0.0.1:54321");
        assert_eq!(site.database_url, "dbname=test");
        assert_eq!(site.worker_token.as_deref(), Some(""));
        assert_eq!(site.auto_compact_max_turns, Some(8));
        assert!(!settings.directory().unwrap().require_read);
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
                },
                "openbao": {"url": "https://bao.example.org", "ca_cert": bundle}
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
        settings.bao_mcp().unwrap();
        settings.bao_gate().unwrap();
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
            "sandbox": {"mask_paths": ["/run/one", "/run/with:colon"]},
            "openbao": {"allowed_prefixes": [" ", " secret/data/one/ "]}
        }))
        .unwrap();
        assert_eq!(
            settings.openbao.allowed_prefixes.as_ref().unwrap(),
            &["secret/data/one/"]
        );
        let mcp_servers = settings.worker.mcp.servers.as_ref().unwrap();
        assert_eq!(mcp_servers.len(), 1);
        assert_eq!(mcp_servers[0].name, "one");
        let sandbox = settings.sandbox();
        assert_eq!(sandbox.mask_paths[1], Path::new("/run/with:colon"));
        assert_eq!(settings.site().unwrap().database_url, "/var/lib/chobits/site.db");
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
                    "workers": {
                        "entries": [
                            {"name": "codex", "harness": "codex", "env": {"FOO": "bar"}}
                        ]
                    }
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
        assert_eq!(xdg_site.worker_entries.len(), 1);
        assert_eq!(xdg_site.worker_entries[0].env.get("FOO").map(String::as_str), Some("bar"));

        let explicit_loaded = Settings::load_with_override(Some(&explicit_path), |key| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().join("xdg-cfg").into_os_string()),
            "CHOBITS_CONFIG_FILE" => Some(dir.path().join("nonexistent.json").into_os_string()),
            "HOME" => Some(dir.path().as_os_str().to_owned()),
            _ => None,
        })
        .unwrap();
        let explicit_site = explicit_loaded.site().unwrap();
        assert_eq!(explicit_site.site_id, "from-explicit");
        assert!(explicit_site.worker_entries.is_empty());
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
        let default_site = default_settings.site().unwrap();
        assert_eq!(default_site.site_id, "fs.example.org");
        assert_eq!(
            default_site.storage,
            crate::federation::blobs::BlobStorageConfig::Fs {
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
            s3_settings.site().unwrap().storage,
            crate::federation::blobs::BlobStorageConfig::S3 {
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
        assert!(bad_settings.site().is_err());
    }

    #[test]
    fn xdg_json_discovery_and_federation_spiffe_validation() {
        let dir = tempfile::tempdir().unwrap();
        let xdg_cfg_dir = dir.path().join("xdg-cfg").join("chobits");
        std::fs::create_dir_all(&xdg_cfg_dir).unwrap();
        // Legacy config.toml is ignored
        std::fs::write(xdg_cfg_dir.join("config.toml"), "[site]\nid = \"ignored\"\n").unwrap();
        std::fs::write(
            xdg_cfg_dir.join("config.json"),
            json!({
                "site": {
                    "id": "fed-node-1",
                    "agents": [
                        {
                            "name": "reviewer",
                            "allow": ["alice@fed-node-1"],
                            "unmatched": "hold"
                        }
                    ]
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
        assert_eq!(site.agents.len(), 1);
        assert_eq!(site.agents[0].address, "reviewer@fed-node-1");
        assert_eq!(site.runtime_dir, PathBuf::from("/var/lib/chobits/run"));
        assert_eq!(
            site.proxy_socket,
            PathBuf::from("/var/lib/chobits/run/proxy/http.sock")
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
            rt_site.proxy_socket,
            xdg_rt_dir.join("chobits").join("proxy").join("http.sock")
        );
    }

    #[test]
    fn rejects_duplicate_harnesses_and_invalid_hop_depth_and_validates_v2_federation_config() {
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
        let dup_settings = parse_settings_str(&dup_json, Some(Path::new("config.json"))).unwrap();
        assert!(dup_settings.site().is_err());

        let bad_hop = r#"{"site":{"id":"site-a","studio":{"max_agent_hop_depth":257}}}"#;
        let bad_hop_settings = parse_settings_str(bad_hop, Some(Path::new("cfg.json"))).unwrap();
        assert!(bad_hop_settings.site().is_err());

        // Unknown fields and TOML inputs rejected (including removed legacy fallbacks)
        assert!(parse_settings_str("[site]\nid = \"site-a\"\n", Some(Path::new("config.toml"))).is_err());
        assert!(parse_settings_str(r#"{"federation":{"unknown_key":1}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"federation":{"workspaces_dir":"/tmp/x"}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"workspaces_dir":"/tmp/x"}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"worker":{"accounts_dir":"/tmp/x"}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"worker":{"omp":{"session_dir":"/tmp/x"}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"federation":{"worker_token":"x"}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"token":"x"}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"managed":true}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"workers":{"auto_discover":true}}}"#, None).is_err());
        assert!(parse_settings_str(r#"{"site":{"admins":["alice@site-a"]}}"#, None).is_err());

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
        assert_eq!(site.proxy_socket, PathBuf::from("/run/chobits/proxy/custom.sock"));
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
    fn proxy_listener_trusted_cidrs_token_file_and_collision_validation() {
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
        assert_eq!(
            site.proxy_listen_addr,
            Some("0.0.0.0:8789".parse().unwrap())
        );
        assert!(!site.enable_proxy_socket);
        assert_eq!(site.worker_token.as_deref(), Some("file-backed-worker-secret"));
        site.validate_worker_token().unwrap();

        // Default-deny when empty
        assert!(!is_trusted_proxy_peer(&[], "127.0.0.1".parse().unwrap()));

        // Exact & CIDR matching including IPv4-mapped IPv6 addresses
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "127.0.0.1".parse().unwrap()
        ));
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "::ffff:127.0.0.1".parse().unwrap()
        ));
        assert!(!is_trusted_proxy_peer(
            &site.trusted_proxies,
            "127.0.0.2".parse().unwrap()
        ));
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "10.233.1.42".parse().unwrap()
        ));
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "::ffff:10.233.1.254".parse().unwrap()
        ));
        assert!(!is_trusted_proxy_peer(
            &site.trusted_proxies,
            "10.233.2.1".parse().unwrap()
        ));
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "::1".parse().unwrap()
        ));
        assert!(is_trusted_proxy_peer(
            &site.trusted_proxies,
            "fd00:1234::abcd".parse().unwrap()
        ));
        assert!(!is_trusted_proxy_peer(
            &site.trusted_proxies,
            "fd00:9999::1".parse().unwrap()
        ));

        // Reject invalid CIDR and listener port collisions
        assert!(parse_trusted_proxy_net("10.0.0.1/33").is_err());
        assert!(parse_trusted_proxy_net("::1/129").is_err());
        assert!(parse_trusted_proxy_net("gateway.internal").is_err());

        let colliding = parse_settings_str(
            r#"{"site":{"id":"site-a","http":{"listen_addr":"127.0.0.1:8787","proxy_listen_addr":"0.0.0.0:8787"}}}"#,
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
}
