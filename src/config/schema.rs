//! Nested JSON configuration schema and the legacy environment bindings.
use crate::worker::WorkerMcpServer;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub(super) site: SiteOptions,
    pub(super) directory: DirectoryOptions,
    pub(super) worker: WorkerOptions,
    pub(super) openbao: OpenBaoOptions,
    pub(super) sandbox: SandboxOptions,
    pub(crate) spiffe: SpiffeOptions,
    pub(super) logging: LoggingOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteOptions {
    pub(super) id: Option<String>,
    pub(super) http: SiteHttpOptions,
    pub(super) database_url: Option<String>,
    pub(super) directory_url: Option<String>,
    pub(super) state_dir: Option<PathBuf>,
    pub(super) studio_dist: Option<PathBuf>,
    pub(super) compaction: SiteCompactionOptions,
    pub(super) require_spiffe_peers: Option<bool>,
    pub(super) require_spiffe_workers: Option<bool>,
    pub(super) directory_spiffe_path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteHttpOptions {
    pub(super) public_url: Option<String>,
    pub(super) listen_addr: Option<String>,
    pub(super) allow_non_loopback: Option<bool>,
    pub(super) max_body_bytes: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteCompactionOptions {
    pub(super) max_chars: Option<usize>,
    pub(super) max_turns: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct DirectoryOptions {
    pub(super) listen_addr: Option<String>,
    pub(super) require_spiffe_read: Option<bool>,
    pub(super) database_path: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerOptions {
    pub(super) server_url: Option<String>,
    pub(super) id: Option<String>,
    pub(super) token: Option<String>,
    pub(super) harness_name: Option<String>,
    pub(super) conversation_address: Option<String>,
    pub(super) server_spiffe_path: Option<String>,
    pub(super) renew_interval_ms: Option<u64>,
    pub(super) poll_interval_ms: Option<u64>,
    pub(super) codex: WorkerCodexOptions,
    pub(super) meka: WorkerMekaOptions,
    pub(super) mcp: WorkerMcpOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerCodexOptions {
    pub(super) binary: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerMekaOptions {
    pub(super) url: Option<String>,
    pub(super) profile: Option<String>,
    pub(super) permission: Option<String>,
    pub(super) token: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerMcpOptions {
    pub(super) servers: Option<Vec<WorkerMcpServer>>,
    pub(super) url: Option<String>,
    pub(super) name: Option<String>,
    pub(super) tool_timeout_secs: Option<u64>,
    #[serde(skip)]
    pub(super) env_servers: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoOptions {
    pub(super) mcp: OpenBaoMcpOptions,
    pub(super) url: Option<String>,
    pub(super) cert_role: Option<String>,
    pub(super) token: Option<String>,
    pub(super) ca_cert: Option<String>,
    pub(super) spiffe_path: Option<String>,
    pub(super) approval_timeout_secs: Option<u64>,
    #[serde(deserialize_with = "string_list")]
    pub(super) allowed_prefixes: Option<Vec<String>>,
    pub(super) gate: OpenBaoGateOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoMcpOptions {
    pub(super) url: Option<String>,
    pub(super) listen_addr: Option<String>,
    pub(super) allow_non_loopback: Option<bool>,
    pub(super) command_timeout_secs: Option<u64>,
    pub(super) caller_id: Option<String>,
    pub(super) token: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoGateOptions {
    pub(super) url: Option<String>,
    pub(super) spiffe_path: Option<String>,
    pub(super) client_token: Option<String>,
    pub(super) listen_addr: Option<String>,
    pub(super) plaintext: Option<bool>,
    pub(super) public_url: Option<String>,
    pub(super) audit_listen_addr: Option<String>,
    pub(super) approver_token: Option<String>,
    pub(super) decision_token: Option<String>,
    pub(super) audit_token: Option<String>,
    pub(super) im_webhook_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SandboxOptions {
    pub(super) bwrap_bin: Option<String>,
    pub(super) mask_paths: Option<Vec<PathBuf>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SpiffeOptions {
    pub(crate) socket: Option<String>,
    #[serde(deserialize_with = "string_list")]
    pub(crate) trust_domains: Option<Vec<String>>,
    pub(crate) tls: SpiffeTlsOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SpiffeTlsOptions {
    pub(crate) cert: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) bundle: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct LoggingOptions {
    pub(super) filter: Option<String>,
}

fn string_list<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Vec<String>>, D::Error> {
    let values = Option::<Vec<String>>::deserialize(input)?;
    Ok(values.map(|entries| {
        entries
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }))
}

impl Settings {
    pub(super) fn apply_environment(
        &mut self,
        read: impl Fn(&str) -> Option<OsString>,
    ) -> Result<()> {
        let env = Environment(&read);
        env.string("MISAKAS_SITE_ID", &mut self.site.id);
        env.string("MISAKAS_SITE_ENDPOINT", &mut self.site.http.public_url);
        env.string("MISAKAS_DATABASE_URL", &mut self.site.database_url);
        env.string("MISAKAS_DIRECTORY_URL", &mut self.site.directory_url);
        env.path("MISAKAS_STATE_DIR", &mut self.site.state_dir);
        env.path("MISAKAS_STUDIO_DIST", &mut self.site.studio_dist);
        if let Some(raw) = read("MISAKAS_LISTEN_ADDR") {
            self.site.http.listen_addr = Some(raw.into_string().map_err(|_| {
                anyhow::anyhow!("MISAKAS_LISTEN_ADDR must be an IP address and port")
            })?);
        }
        env.flag(
            "MISAKAS_FEDERATION_ALLOW_NON_LOOPBACK",
            &mut self.site.http.allow_non_loopback,
        );
        if let Some(value) = env.text("MISAKAS_MAX_BODY_BYTES") {
            self.site.http.max_body_bytes = Some(
                value
                    .parse()
                    .context("MISAKAS_MAX_BODY_BYTES must be a nonnegative byte count")?,
            );
        }
        env.number(
            "MISAKAS_AUTO_COMPACT_MAX_CHARS",
            &mut self.site.compaction.max_chars,
        );
        env.number(
            "MISAKAS_AUTO_COMPACT_MAX_TURNS",
            &mut self.site.compaction.max_turns,
        );
        env.flag(
            "MISAKAS_REQUIRE_SPIFFE_PEERS",
            &mut self.site.require_spiffe_peers,
        );
        env.flag(
            "MISAKAS_REQUIRE_SPIFFE_WORKERS",
            &mut self.site.require_spiffe_workers,
        );
        env.string(
            "MISAKAS_DIRECTORY_SPIFFE_PATH",
            &mut self.site.directory_spiffe_path,
        );
        env.string(
            "MISAKAS_DIRECTORY_LISTEN_ADDR",
            &mut self.directory.listen_addr,
        );
        env.flag(
            "MISAKAS_DIRECTORY_REQUIRE_SPIFFE_READ",
            &mut self.directory.require_spiffe_read,
        );
        env.string(
            "MISAKAS_DIRECTORY_DB_PATH",
            &mut self.directory.database_path,
        );
        env.string("MISAKAS_SERVER_URL", &mut self.worker.server_url);
        env.string("MISAKAS_WORKER_ID", &mut self.worker.id);
        env.string("MISAKAS_WORKER_TOKEN", &mut self.worker.token);
        env.string("MISAKAS_HARNESS_NAME", &mut self.worker.harness_name);
        env.string(
            "MISAKAS_CONVERSATION_ADDRESS",
            &mut self.worker.conversation_address,
        );
        env.string(
            "MISAKAS_SERVER_SPIFFE_PATH",
            &mut self.worker.server_spiffe_path,
        );
        env.number(
            "MISAKAS_RENEW_INTERVAL_MS",
            &mut self.worker.renew_interval_ms,
        );
        env.number(
            "MISAKAS_POLL_INTERVAL_MS",
            &mut self.worker.poll_interval_ms,
        );
        env.string("MISAKAS_CODEX_BIN", &mut self.worker.codex.binary);
        env.string("MISAKAS_MEKA_URL", &mut self.worker.meka.url);
        env.string("MISAKAS_MEKA_PROFILE", &mut self.worker.meka.profile);
        env.string("MISAKAS_MEKA_PERMISSION", &mut self.worker.meka.permission);
        env.string("MISAKAS_MEKA_TOKEN", &mut self.worker.meka.token);
        self.worker.mcp.env_servers = env.text("MISAKAS_MCP_SERVERS");
        env.string("MISAKAS_MCP_URL", &mut self.worker.mcp.url);
        env.string("MISAKAS_MCP_NAME", &mut self.worker.mcp.name);
        env.trimmed_number(
            "MISAKAS_MCP_TOOL_TIMEOUT_SECS",
            &mut self.worker.mcp.tool_timeout_secs,
        );
        env.string("MISAKAS_BAO_MCP_URL", &mut self.openbao.mcp.url);
        env.string("MISAKAS_BWRAP_BIN", &mut self.sandbox.bwrap_bin);
        env.paths("MISAKAS_SANDBOX_MASK_PATHS", &mut self.sandbox.mask_paths);
        if let Some(socket) = env
            .text("MISAKAS_SPIFFE_SOCKET")
            .or_else(|| env.text("SPIFFE_ENDPOINT_SOCKET"))
        {
            self.spiffe.socket = Some(socket);
        }
        env.list(
            "MISAKAS_SPIFFE_TRUST_DOMAINS",
            &mut self.spiffe.trust_domains,
        );
        env.string("MISAKAS_TLS_CERT", &mut self.spiffe.tls.cert);
        env.string("MISAKAS_TLS_KEY", &mut self.spiffe.tls.key);
        env.string("MISAKAS_TLS_BUNDLE", &mut self.spiffe.tls.bundle);
        env.string("MISAKAS_BAO_URL", &mut self.openbao.url);
        env.string("MISAKAS_BAO_CERT_ROLE", &mut self.openbao.cert_role);
        env.string("MISAKAS_BAO_TOKEN", &mut self.openbao.token);
        env.string("MISAKAS_BAO_CA_CERT", &mut self.openbao.ca_cert);
        env.string("MISAKAS_BAO_SPIFFE_PATH", &mut self.openbao.spiffe_path);
        env.number(
            "MISAKAS_BAO_APPROVAL_TIMEOUT_SECS",
            &mut self.openbao.approval_timeout_secs,
        );
        env.list(
            "MISAKAS_BAO_ALLOWED_PREFIXES",
            &mut self.openbao.allowed_prefixes,
        );
        env.string(
            "MISAKAS_BAO_MCP_LISTEN_ADDR",
            &mut self.openbao.mcp.listen_addr,
        );
        env.flag(
            "MISAKAS_BAO_MCP_ALLOW_NON_LOOPBACK",
            &mut self.openbao.mcp.allow_non_loopback,
        );
        env.number(
            "MISAKAS_BAO_MCP_COMMAND_TIMEOUT_SECS",
            &mut self.openbao.mcp.command_timeout_secs,
        );
        env.string("MISAKAS_BAO_MCP_CALLER_ID", &mut self.openbao.mcp.caller_id);
        env.string("MISAKAS_BAO_MCP_TOKEN", &mut self.openbao.mcp.token);
        env.string("MISAKAS_BAO_GATE_URL", &mut self.openbao.gate.url);
        env.string(
            "MISAKAS_BAO_GATE_SPIFFE_PATH",
            &mut self.openbao.gate.spiffe_path,
        );
        env.string(
            "MISAKAS_BAO_GATE_TOKEN",
            &mut self.openbao.gate.client_token,
        );
        env.string(
            "MISAKAS_BAO_GATE_LISTEN_ADDR",
            &mut self.openbao.gate.listen_addr,
        );
        env.flag(
            "MISAKAS_BAO_GATE_PLAINTEXT",
            &mut self.openbao.gate.plaintext,
        );
        env.string(
            "MISAKAS_BAO_GATE_PUBLIC_URL",
            &mut self.openbao.gate.public_url,
        );
        env.string(
            "MISAKAS_BAO_GATE_AUDIT_LISTEN_ADDR",
            &mut self.openbao.gate.audit_listen_addr,
        );
        env.string(
            "MISAKAS_BAO_APPROVER_TOKEN",
            &mut self.openbao.gate.approver_token,
        );
        env.string(
            "MISAKAS_GATE_DECISION_TOKEN",
            &mut self.openbao.gate.decision_token,
        );
        env.string(
            "MISAKAS_GATE_AUDIT_TOKEN",
            &mut self.openbao.gate.audit_token,
        );
        env.string(
            "MISAKAS_IM_WEBHOOK_URL",
            &mut self.openbao.gate.im_webhook_url,
        );
        env.string("RUST_LOG", &mut self.logging.filter);
        Ok(())
    }
}

struct Environment<F>(F);

impl<F: Fn(&str) -> Option<OsString>> Environment<F> {
    fn text(&self, key: &str) -> Option<String> {
        (self.0)(key)?.into_string().ok()
    }

    fn string(&self, key: &str, field: &mut Option<String>) {
        if let Some(value) = self.text(key) {
            *field = Some(value);
        }
    }

    fn path(&self, key: &str, field: &mut Option<PathBuf>) {
        if let Some(value) = (self.0)(key) {
            *field = Some(value.into());
        }
    }

    fn flag(&self, key: &str, field: &mut Option<bool>) {
        if let Some(value) = self.text(key) {
            *field = Some(value == "1" || value.eq_ignore_ascii_case("true"));
        }
    }

    fn number<T: std::str::FromStr>(&self, key: &str, field: &mut Option<T>) {
        if let Some(value) = self.text(key) {
            *field = value.parse().ok();
        }
    }

    fn trimmed_number(&self, key: &str, field: &mut Option<u64>) {
        if let Some(value) = self.text(key) {
            *field = value.trim().parse().ok();
        }
    }

    fn list(&self, key: &str, field: &mut Option<Vec<String>>) {
        if let Some(value) = self.text(key) {
            *field = Some(super::split_list(&value, ',').map(str::to_owned).collect());
        }
    }

    fn paths(&self, key: &str, field: &mut Option<Vec<PathBuf>>) {
        if let Some(value) = self.text(key) {
            *field = Some(super::split_list(&value, ':').map(PathBuf::from).collect());
        }
    }
}
