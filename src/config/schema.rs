//! Nested TOML/JSON configuration schema (`deny_unknown_fields`) and environment bindings.
use crate::federation::types::SiteFeatures;
use crate::worker::WorkerMcpServer;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub(super) site: SiteOptions,
    pub(super) federation: FederationOptions,
    pub(super) directory: DirectoryOptions,
    pub(super) worker: WorkerOptions,
    pub(super) openbao: OpenBaoOptions,
    pub(super) sandbox: SandboxOptions,
    pub(crate) spiffe: SpiffeOptions,
    pub(super) logging: LoggingOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agents: Option<Vec<AutoPublishSpec>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct FederationOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_agent_hop_depth: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(super) outbound_approvers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allow_loopback_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) default_worker_permission: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteStudioOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_agent_hop_depth: Option<u32>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteOptions {
    #[serde(skip_serializing_if = "Option::is_none", alias = "domain")]
    pub(super) id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(super) outbound_approvers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allow_loopback_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) default_worker_permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) features: Option<SiteFeatures>,
    pub(super) http: SiteHttpOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) database_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) directory_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) state_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) runtime_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) studio_dist: Option<PathBuf>,
    pub(super) studio: SiteStudioOptions,
    pub(super) federation: FederationOptions,
    pub(super) compaction: SiteCompactionOptions,
    pub(super) workers: SiteWorkersOptions,
    pub(super) storage: SiteStorageOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) publish: Option<Vec<AutoPublishSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agents: Option<Vec<AutoPublishSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) auto_wake_on_result: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) require_spiffe_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) directory_spiffe_path: Option<String>,
}

fn default_publish_kind() -> String {
    "service".to_owned()
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteStorageOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) access_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) secret_access_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_blob_bytes: Option<u64>,
}

/// Local correspondent registered & published automatically on server startup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoPublishSpec {
    #[serde(default)]
    pub address: String,
    #[serde(default = "default_publish_kind")]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub capabilities: serde_json::Value,
    #[serde(default)]
    pub hold_inbound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_owners: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hold: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmatched: Option<String>,
}

impl Default for AutoPublishSpec {
    fn default() -> Self {
        Self {
            address: String::new(),
            kind: default_publish_kind(),
            description: String::new(),
            capabilities: serde_json::Value::Null,
            hold_inbound: false,
            name: None,
            harness: None,
            model: None,
            permission: None,
            local_owners: Vec::new(),
            allow: Vec::new(),
            hold: Vec::new(),
            approvers: Vec::new(),
            sharable: None,
            unmatched: None,
        }
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteHttpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) proxy_listen_addr: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(super) trusted_proxies: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) proxy_socket: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) enable_proxy_socket: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) admin_socket: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) enable_admin_socket: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) peer_listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allow_non_loopback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_body_bytes: Option<usize>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteCompactionOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_chars: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_turns: Option<usize>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SiteWorkersOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) workspaces_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) local_owners: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) entries: Option<Vec<ManagedWorkerSpec>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultAgentPolicySpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "string_list_vec")]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "string_list_vec")]
    pub hold: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "string_list_vec")]
    pub approvers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unmatched_action: Option<String>,
}

fn string_list_vec<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(string_list(deserializer)?.unwrap_or_default())
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ManagedWorkerSpec {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrapper: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<DefaultAgentPolicySpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct DirectoryOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) require_spiffe_read: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) database_path: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) token_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) harness_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) state_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) workspaces_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) accounts_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agy_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) conversation_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) server_spiffe_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) renew_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) heartbeat_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) poll_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_concurrency: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_warm_sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_idle_ttl_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) permission: Option<String>,
    pub(super) codex: WorkerCodexOptions,
    pub(super) agy: WorkerAgyOptions,
    pub(super) omp: WorkerOmpOptions,
    pub(super) mcp: WorkerMcpOptions,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerAgyOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) permission: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerCodexOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sandbox: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) approval_policy: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerOmpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) permission: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct WorkerMcpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) servers: Option<Vec<WorkerMcpServer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_timeout_secs: Option<u64>,
    #[serde(skip)]
    pub(super) env_servers: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoOptions {
    pub(super) mcp: OpenBaoMcpOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cert_role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ca_cert: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) spiffe_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) approval_timeout_secs: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(super) allowed_prefixes: Option<Vec<String>>,
    pub(super) gate: OpenBaoGateOptions,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoMcpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) allow_non_loopback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) command_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) caller_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) token: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct OpenBaoGateOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) spiffe_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) client_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) plaintext: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) audit_listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) approver_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decision_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) audit_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) im_webhook_url: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SandboxOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bwrap_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) mask_paths: Option<Vec<PathBuf>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) harness_state_dirs: Option<Vec<PathBuf>>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SpiffeOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) socket: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(crate) trust_domains: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(crate) auto_accept_peers: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(crate) peers: Option<Vec<String>>,
    pub(crate) tls: SpiffeTlsOptions,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SpiffeTlsOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cert: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bundle: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct LoggingOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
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
        env.string("CHOBITS_SITE_DOMAIN", &mut self.site.id);
        env.string("CHOBITS_SITE_ID", &mut self.site.id);
        env.list(
            "CHOBITS_OUTBOUND_APPROVERS",
            &mut self.site.outbound_approvers,
        );
        env.flag(
            "CHOBITS_ALLOW_LOOPBACK_PEERS",
            &mut self.site.allow_loopback_peers,
        );
        env.string(
            "CHOBITS_DEFAULT_WORKER_PERMISSION",
            &mut self.site.default_worker_permission,
        );
        if let Some(val) = env.text("CHOBITS_MAX_AGENT_HOP_DEPTH") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                self.site.studio.max_agent_hop_depth = Some(
                    trimmed
                        .parse()
                        .context("CHOBITS_MAX_AGENT_HOP_DEPTH must be an integer in 1..=256")?,
                );
            }
        }
        env.string("CHOBITS_SITE_DESCRIPTION", &mut self.site.description);
        env.string("CHOBITS_SITE_ENDPOINT", &mut self.site.http.public_url);
        env.string("CHOBITS_DATABASE_URL", &mut self.site.database_url);
        env.string("CHOBITS_DIRECTORY_URL", &mut self.site.directory_url);
        env.path("CHOBITS_STATE_DIR", &mut self.site.state_dir);
        env.path("CHOBITS_RUNTIME_DIR", &mut self.site.runtime_dir);
        env.path("CHOBITS_STUDIO_DIST", &mut self.site.studio_dist);
        env.string("CHOBITS_STORAGE_BACKEND", &mut self.site.storage.backend);
        env.path("CHOBITS_STORAGE_ROOT", &mut self.site.storage.root);
        env.string("CHOBITS_S3_BUCKET", &mut self.site.storage.bucket);
        env.string("CHOBITS_S3_PREFIX", &mut self.site.storage.prefix);
        env.string("CHOBITS_S3_REGION", &mut self.site.storage.region);
        env.string("CHOBITS_S3_ENDPOINT", &mut self.site.storage.endpoint);
        env.string(
            "CHOBITS_S3_ACCESS_KEY_ID",
            &mut self.site.storage.access_key_id,
        );
        env.string(
            "CHOBITS_S3_SECRET_ACCESS_KEY",
            &mut self.site.storage.secret_access_key,
        );
        if let Some(value) = env.text("CHOBITS_MAX_BLOB_BYTES") {
            self.site.storage.max_blob_bytes = Some(
                value
                    .parse()
                    .context("CHOBITS_MAX_BLOB_BYTES must be a nonnegative byte count")?,
            );
        }
        env.path(
            "CHOBITS_WORKSPACES_DIR",
            &mut self.site.workers.workspaces_dir,
        );
        if let Some(raw) = read("CHOBITS_LISTEN_ADDR") {
            self.site.http.listen_addr = Some(raw.into_string().map_err(|_| {
                anyhow::anyhow!("CHOBITS_LISTEN_ADDR must be an IP address and port")
            })?);
        }
        env.string(
            "CHOBITS_PROXY_LISTEN_ADDR",
            &mut self.site.http.proxy_listen_addr,
        );
        env.list(
            "CHOBITS_TRUSTED_PROXIES",
            &mut self.site.http.trusted_proxies,
        );
        env.path("CHOBITS_PROXY_SOCKET", &mut self.site.http.proxy_socket);
        env.flag(
            "CHOBITS_ENABLE_PROXY_SOCKET",
            &mut self.site.http.enable_proxy_socket,
        );
        env.path("CHOBITS_ADMIN_SOCKET", &mut self.site.http.admin_socket);
        env.flag(
            "CHOBITS_ENABLE_ADMIN_SOCKET",
            &mut self.site.http.enable_admin_socket,
        );
        env.string(
            "CHOBITS_PEER_LISTEN_ADDR",
            &mut self.site.http.peer_listen_addr,
        );
        env.flag(
            "CHOBITS_FEDERATION_ALLOW_NON_LOOPBACK",
            &mut self.site.http.allow_non_loopback,
        );
        if let Some(value) = env.text("CHOBITS_MAX_BODY_BYTES") {
            self.site.http.max_body_bytes = Some(
                value
                    .parse()
                    .context("CHOBITS_MAX_BODY_BYTES must be a nonnegative byte count")?,
            );
        }
        env.number(
            "CHOBITS_AUTO_COMPACT_MAX_CHARS",
            &mut self.site.compaction.max_chars,
        );
        env.number(
            "CHOBITS_AUTO_COMPACT_MAX_TURNS",
            &mut self.site.compaction.max_turns,
        );
        env.flag(
            "CHOBITS_REQUIRE_SPIFFE_PEERS",
            &mut self.site.require_spiffe_peers,
        );
        env.string(
            "CHOBITS_DIRECTORY_SPIFFE_PATH",
            &mut self.site.directory_spiffe_path,
        );
        env.string(
            "CHOBITS_DIRECTORY_LISTEN_ADDR",
            &mut self.directory.listen_addr,
        );
        env.flag(
            "CHOBITS_DIRECTORY_REQUIRE_SPIFFE_READ",
            &mut self.directory.require_spiffe_read,
        );
        env.string(
            "CHOBITS_DIRECTORY_DB_PATH",
            &mut self.directory.database_path,
        );
        env.string("CHOBITS_SERVER_URL", &mut self.worker.server_url);
        env.string("CHOBITS_WORKER_ID", &mut self.worker.id);
        let has_env_token = read("CHOBITS_WORKER_TOKEN").is_some();
        let env_token_file = read("CHOBITS_WORKER_TOKEN_FILE")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        if has_env_token {
            env.string("CHOBITS_WORKER_TOKEN", &mut self.worker.token);
            self.worker.token_file = None;
        } else if let Some(path) = env_token_file {
            // Explicit runtime CHOBITS_WORKER_TOKEN_FILE overrides any stale inline config token.
            self.worker.token_file = Some(path);
            self.worker.token = None;
        } else if let Some(cred_dir) = env.text("CREDENTIALS_DIRECTORY") {
            let trimmed = cred_dir.trim();
            if !trimmed.is_empty() {
                let candidate = std::path::Path::new(trimmed).join("worker-token");
                if candidate.is_file() {
                    // Systemd LoadCredential overrides any stale inline config token.
                    self.worker.token_file = Some(candidate);
                    self.worker.token = None;
                }
            }
        }
        env.string("CHOBITS_HARNESS_NAME", &mut self.worker.harness_name);
        env.path("CHOBITS_STATE_DIR", &mut self.worker.state_dir);
        env.path("CHOBITS_WORKSPACES_DIR", &mut self.worker.workspaces_dir);
        env.string(
            "CHOBITS_CONVERSATION_ADDRESS",
            &mut self.worker.conversation_address,
        );
        env.string(
            "CHOBITS_SERVER_SPIFFE_PATH",
            &mut self.worker.server_spiffe_path,
        );
        env.number(
            "CHOBITS_RENEW_INTERVAL_MS",
            &mut self.worker.renew_interval_ms,
        );
        env.number(
            "CHOBITS_HEARTBEAT_INTERVAL_MS",
            &mut self.worker.heartbeat_interval_ms,
        );
        env.number("CHOBITS_POLL_INTERVAL_MS", &mut self.worker.poll_interval_ms);
        env.number(
            "CHOBITS_WORKER_MAX_CONCURRENCY",
            &mut self.worker.max_concurrency,
        );
        env.number(
            "CHOBITS_MAX_WARM_SESSIONS",
            &mut self.worker.max_warm_sessions,
        );
        env.number(
            "CHOBITS_SESSION_IDLE_TTL_SECS",
            &mut self.worker.session_idle_ttl_secs,
        );
        env.string("CHOBITS_AGENT_PERMISSION", &mut self.worker.permission);
        env.string("CHOBITS_CODEX_BIN", &mut self.worker.codex.binary);
        env.string("CHOBITS_CODEX_SANDBOX", &mut self.worker.codex.sandbox);
        env.string(
            "CHOBITS_CODEX_APPROVAL_POLICY",
            &mut self.worker.codex.approval_policy,
        );
        env.string("CHOBITS_OMP_BIN", &mut self.worker.omp.binary);
        if self.worker.omp.binary.is_none() {
            env.string("CHOBITS_OH_MY_PI_BIN", &mut self.worker.omp.binary);
        }
        env.path("CHOBITS_OMP_SESSION_DIR", &mut self.worker.omp.session_dir);
        env.string("CHOBITS_OMP_PERMISSION", &mut self.worker.omp.permission);
        self.worker.mcp.env_servers = env.text("CHOBITS_MCP_SERVERS");
        env.string("CHOBITS_MCP_URL", &mut self.worker.mcp.url);
        env.string("CHOBITS_MCP_NAME", &mut self.worker.mcp.name);
        env.trimmed_number(
            "CHOBITS_MCP_TOOL_TIMEOUT_SECS",
            &mut self.worker.mcp.tool_timeout_secs,
        );
        env.string("CHOBITS_BAO_MCP_URL", &mut self.openbao.mcp.url);
        env.string("CHOBITS_BWRAP_BIN", &mut self.sandbox.bwrap_bin);
        env.paths("CHOBITS_SANDBOX_MASK_PATHS", &mut self.sandbox.mask_paths);
        env.paths(
            "CHOBITS_HARNESS_STATE_DIRS",
            &mut self.sandbox.harness_state_dirs,
        );
        if let Some(socket) = env
            .text("CHOBITS_SPIFFE_SOCKET")
            .or_else(|| env.text("SPIFFE_ENDPOINT_SOCKET"))
        {
            self.spiffe.socket = Some(socket);
        }
        env.list(
            "CHOBITS_SPIFFE_TRUST_DOMAINS",
            &mut self.spiffe.trust_domains,
        );
        env.list(
            "CHOBITS_SPIFFE_AUTO_ACCEPT_PEERS",
            &mut self.spiffe.auto_accept_peers,
        );
        env.list("CHOBITS_SPIFFE_PEERS", &mut self.spiffe.peers);
        env.string("CHOBITS_TLS_CERT", &mut self.spiffe.tls.cert);
        env.string("CHOBITS_TLS_KEY", &mut self.spiffe.tls.key);
        env.string("CHOBITS_TLS_BUNDLE", &mut self.spiffe.tls.bundle);
        env.string("CHOBITS_BAO_URL", &mut self.openbao.url);
        env.string("CHOBITS_BAO_CERT_ROLE", &mut self.openbao.cert_role);
        env.string("CHOBITS_BAO_TOKEN", &mut self.openbao.token);
        env.string("CHOBITS_BAO_CA_CERT", &mut self.openbao.ca_cert);
        env.string("CHOBITS_BAO_SPIFFE_PATH", &mut self.openbao.spiffe_path);
        env.number(
            "CHOBITS_BAO_APPROVAL_TIMEOUT_SECS",
            &mut self.openbao.approval_timeout_secs,
        );
        env.list(
            "CHOBITS_BAO_ALLOWED_PREFIXES",
            &mut self.openbao.allowed_prefixes,
        );
        env.string(
            "CHOBITS_BAO_MCP_LISTEN_ADDR",
            &mut self.openbao.mcp.listen_addr,
        );
        env.flag(
            "CHOBITS_BAO_MCP_ALLOW_NON_LOOPBACK",
            &mut self.openbao.mcp.allow_non_loopback,
        );
        env.number(
            "CHOBITS_BAO_MCP_COMMAND_TIMEOUT_SECS",
            &mut self.openbao.mcp.command_timeout_secs,
        );
        env.string("CHOBITS_BAO_MCP_CALLER_ID", &mut self.openbao.mcp.caller_id);
        env.string("CHOBITS_BAO_MCP_TOKEN", &mut self.openbao.mcp.token);
        env.string("CHOBITS_BAO_GATE_URL", &mut self.openbao.gate.url);
        env.string(
            "CHOBITS_BAO_GATE_SPIFFE_PATH",
            &mut self.openbao.gate.spiffe_path,
        );
        env.string(
            "CHOBITS_BAO_GATE_TOKEN",
            &mut self.openbao.gate.client_token,
        );
        env.string(
            "CHOBITS_BAO_GATE_LISTEN_ADDR",
            &mut self.openbao.gate.listen_addr,
        );
        env.flag(
            "CHOBITS_BAO_GATE_PLAINTEXT",
            &mut self.openbao.gate.plaintext,
        );
        env.string(
            "CHOBITS_BAO_GATE_PUBLIC_URL",
            &mut self.openbao.gate.public_url,
        );
        env.string(
            "CHOBITS_BAO_GATE_AUDIT_LISTEN_ADDR",
            &mut self.openbao.gate.audit_listen_addr,
        );
        env.string(
            "CHOBITS_BAO_APPROVER_TOKEN",
            &mut self.openbao.gate.approver_token,
        );
        env.string(
            "CHOBITS_GATE_DECISION_TOKEN",
            &mut self.openbao.gate.decision_token,
        );
        env.string(
            "CHOBITS_GATE_AUDIT_TOKEN",
            &mut self.openbao.gate.audit_token,
        );
        env.string(
            "CHOBITS_IM_WEBHOOK_URL",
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
