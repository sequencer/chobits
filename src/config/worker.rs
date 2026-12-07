use super::{Settings, TextSetting};
use crate::federation::types::Address;
use crate::worker::WorkerMcpServer;
use crate::worker::codex_adapter::CodexWorkerAdapter;
use crate::worker::meka_adapter::MekaConfig;
use anyhow::{Context, Result};
use std::time::Duration;

pub struct WorkerSettings {
    pub server_url: String,
    pub worker_id: String,
    pub(crate) token: Option<String>,
    pub(crate) server_path: Option<String>,
    pub(crate) filter: Option<Address>,
    pub(crate) renew: Option<Duration>,
    pub(crate) poll: Option<Duration>,
}

impl Settings {
    pub fn worker(&self, name: &str) -> Result<WorkerSettings> {
        Ok(WorkerSettings {
            server_url: self
                .worker
                .server_url
                .as_deref()
                .unwrap_or("http://127.0.0.1:8787")
                .to_owned(),
            worker_id: self
                .worker
                .id
                .clone()
                .unwrap_or_else(|| format!("misaka-{name}-{}", std::process::id())),
            token: self.worker.token.clone(),
            server_path: self.worker.server_spiffe_path.trimmed_string(),
            filter: self
                .worker
                .conversation_address
                .trimmed()
                .map(str::parse)
                .transpose()
                .context("Invalid MISAKAS_CONVERSATION_ADDRESS")?,
            renew: self.worker.renew_interval_ms.map(Duration::from_millis),
            poll: self.worker.poll_interval_ms.map(Duration::from_millis),
        })
    }

    fn mcp_servers(&self) -> Result<Vec<WorkerMcpServer>> {
        let mcp = &self.worker.mcp;
        let entries = match mcp.env_servers.as_deref().map(str::trim) {
            Some("") => None,
            Some(raw) => {
                Some(serde_json::from_str(raw).context("Parsing MISAKAS_MCP_SERVERS JSON")?)
            }
            None => mcp.servers.clone(),
        };
        if let Some(mut entries) = entries {
            for entry in &mut entries {
                entry.name = entry.name.trim().to_owned();
                entry.url = entry.url.trim().to_owned();
                anyhow::ensure!(
                    !entry.name.is_empty() && !entry.url.is_empty(),
                    "Each worker.mcp.servers entry requires a name and URL"
                );
            }
            return Ok(entries);
        }
        let Some(url) = mcp.url.trimmed().or(self.openbao.mcp.url.trimmed()) else {
            return Ok(Vec::new());
        };
        Ok(vec![WorkerMcpServer {
            name: mcp.name.trimmed().unwrap_or("misakas_bao").to_owned(),
            url: url.to_owned(),
            tool_timeout_secs: Some(mcp.tool_timeout_secs.unwrap_or(210)),
        }])
    }

    pub fn codex(&self) -> Result<CodexWorkerAdapter> {
        let sandbox = self.sandbox();
        Ok(CodexWorkerAdapter {
            harness_name: self
                .worker
                .harness_name
                .as_deref()
                .unwrap_or("codex")
                .to_owned(),
            codex_bin: self
                .worker
                .codex
                .binary
                .as_deref()
                .unwrap_or("codex")
                .to_owned(),
            bwrap_bin: sandbox.bwrap_bin,
            sandbox_mask_paths: sandbox.mask_paths,
            mcp_servers: self.mcp_servers()?,
            ..CodexWorkerAdapter::default()
        })
    }

    pub fn meka(&self) -> Result<MekaConfig> {
        Ok(MekaConfig {
            harness_name: self
                .worker
                .harness_name
                .as_deref()
                .unwrap_or("meka")
                .to_owned(),
            meka_url: self
                .worker
                .meka
                .url
                .as_deref()
                .unwrap_or("http://127.0.0.1:4100")
                .trim_end_matches('/')
                .to_owned(),
            bearer_token: self.worker.meka.token.clone(),
            profile: self.worker.meka.profile.clone(),
            permission: self
                .worker
                .meka
                .permission
                .as_deref()
                .unwrap_or("read")
                .to_owned(),
            working_directory: std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned()),
            enable_steer: false,
            mcp_servers: self.mcp_servers()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_mcp_server_parses_json_and_single_env_fallback() {
        let read = |servers: &str| {
            let mut settings = Settings::default();
            settings
                .apply_environment(|key| match key {
                    "MISAKAS_MCP_SERVERS" => Some(servers.into()),
                    "MISAKAS_MCP_URL" => Some("http://localhost/mcp".into()),
                    "MISAKAS_MCP_NAME" => Some("fallback".into()),
                    "MISAKAS_MCP_TOOL_TIMEOUT_SECS" => Some(" 300 ".into()),
                    _ => None,
                })
                .unwrap();
            settings.mcp_servers()
        };
        let servers = read(r#"[{"name":"primary","url":"http://localhost/mcp"}]"#).unwrap();
        assert_eq!(servers[0].name, "primary");
        assert!(servers[0].tool_timeout_secs.is_none());
        let fallback = read("").unwrap();
        assert_eq!(fallback[0].name, "fallback");
        assert_eq!(fallback[0].tool_timeout_secs, Some(300));
        assert!(read(r#"[{"name":"","url":"http://localhost"}]"#).is_err());
        assert!(Settings::default().mcp_servers().unwrap().is_empty());
    }
}
