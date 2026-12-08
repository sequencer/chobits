//! Process startup configuration. File and environment inputs are merged once, then
//! resolved into the settings for the selected service.
mod bao;
mod site;
mod worker;

pub use bao::{GateSettings, McpSettings};
pub use site::SiteSettings;
pub use worker::WorkerSettings;

use anyhow::{Context, Result};

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::Path;
use zeroize::Zeroizing;

mod schema;
pub use schema::Settings;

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

impl Settings {
    pub fn load() -> Result<Self> {
        Self::load_with(|key| std::env::var_os(key))
    }

    fn load_with(env: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let mut settings: Settings = match env("MISAKAS_CONFIG_FILE") {
            Some(path) => {
                let path = Path::new(&path);
                let input = std::fs::File::open(path)
                    .with_context(|| format!("Opening configuration file {}", path.display()))?;
                serde_json::from_reader(input)
                    .with_context(|| format!("Parsing configuration file {}", path.display()))?
            }
            None => Settings::default(),
        };
        settings.apply_environment(env)?;
        Ok(settings)
    }

    pub fn log_filter(&self) -> &str {
        self.logging.filter.as_deref().unwrap_or("info")
    }

    pub fn directory(&self) -> Result<DirectorySettings> {
        let default_db = self
            .site
            .state_dir
            .as_deref()
            .unwrap_or_else(|| Path::new(".misakas"))
            .join("directory.db")
            .to_string_lossy()
            .into_owned();
        Ok(DirectorySettings {
            listen_addr: self
                .directory
                .listen_addr
                .addr("127.0.0.1:8700", "MISAKAS_DIRECTORY_LISTEN_ADDR")?,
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
        crate::sandbox::SandboxConfig {
            bwrap_bin,
            mask_paths,
        }
    }
}

fn split_list(raw: &str, separator: char) -> impl Iterator<Item = &str> {
    raw.split(separator)
        .map(str::trim)
        .filter(|s| !s.is_empty())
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
        let path = dir.path().join("misakas.json");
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
            "MISAKAS_CONFIG_FILE" => Some(path.as_os_str().to_owned()),
            "MISAKAS_SITE_ID" => Some("from-env".into()),
            "MISAKAS_WORKER_TOKEN" => Some("".into()),
            "MISAKAS_MAX_BODY_BYTES" => Some("1024".into()),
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
        let file = dir.path().join("misakas.json");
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
                "MISAKAS_CONFIG_FILE" => Some(file.clone().into_os_string()),
                "MISAKAS_SPIFFE_SOCKET" if with_socket => Some(socket.clone().into_os_string()),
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
            "worker": {"mcp": {"servers": [{"name":"one", "url":"http://localhost/mcp"}]}},
            "sandbox": {"mask_paths": ["/run/one", "/run/with:colon"]},
            "openbao": {"allowed_prefixes": [" ", " secret/data/one/ "]}
        }))
        .unwrap();
        assert_eq!(
            settings.openbao.allowed_prefixes.as_ref().unwrap(),
            &["secret/data/one/"]
        );
        let codex = settings.codex().unwrap();
        let meka = settings.meka().unwrap();
        assert_eq!(codex.mcp_servers.len(), 1);
        assert_eq!(codex.sandbox_mask_paths[1], Path::new("/run/with:colon"));
        assert_eq!(codex.mcp_servers, meka.mcp_servers);
        assert_eq!(
            settings.worker("codex").unwrap().server_url,
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            settings.site().unwrap().database_url,
            ".misakas/site.db"
        );
    }

    #[test]
    fn explicit_missing_malformed_or_unknown_configuration_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let load = || {
            Settings::load_with(|k| {
                (k == "MISAKAS_CONFIG_FILE").then(|| path.clone().into_os_string())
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
}
