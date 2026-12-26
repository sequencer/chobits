//! Internal settings (`deny_unknown_fields`) and environment bindings.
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
    #[serde(skip)]
    pub(crate) config_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "SiteOptions::is_empty")]
    pub(crate) site: SiteOptions,
    #[serde(skip_serializing_if = "DirectoryOptions::is_empty")]
    pub(crate) directory: DirectoryOptions,
    #[serde(skip_serializing_if = "WorkerOptions::is_empty")]
    pub(crate) worker: WorkerOptions,
    #[serde(skip_serializing_if = "SandboxOptions::is_empty")]
    pub(crate) sandbox: SandboxOptions,
    #[serde(skip_serializing_if = "SpiffeOptions::is_empty")]
    pub(crate) spiffe: SpiffeOptions,
    #[serde(skip_serializing_if = "LoggingOptions::is_empty")]
    pub(crate) logging: LoggingOptions,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SiteStudioOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_agent_hop_depth: Option<u32>,
}

impl SiteStudioOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.max_agent_hop_depth.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SiteOptions {
    #[serde(skip_serializing_if = "Option::is_none", alias = "domain")]
    pub(crate) id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) allow_loopback_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_worker_permission: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) features: Option<SiteFeatures>,
    #[serde(skip_serializing_if = "SiteHttpOptions::is_empty")]
    pub(crate) http: SiteHttpOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) database_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) directory_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) state_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) runtime_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workspaces_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) studio_dist: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) secrets_key_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "SiteStudioOptions::is_empty")]
    pub(crate) studio: SiteStudioOptions,
    #[serde(skip_serializing_if = "SiteWorkersOptions::is_empty")]
    pub(crate) workers: SiteWorkersOptions,
    #[serde(skip_serializing_if = "SiteStorageOptions::is_empty")]
    pub(crate) storage: SiteStorageOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) require_spiffe_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) directory_spiffe_path: Option<String>,
}

impl SiteOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.id.is_none()
            && self.allow_loopback_peers.is_none()
            && self.default_worker_permission.is_none()
            && self.description.is_none()
            && self.features.is_none()
            && self.http.is_empty()
            && self.database_url.is_none()
            && self.directory_url.is_none()
            && self.state_dir.is_none()
            && self.runtime_dir.is_none()
            && self.workspaces_dir.is_none()
            && self.studio_dist.is_none()
            && self.secrets_key_file.is_none()
            && self.studio.is_empty()
            && self.workers.is_empty()
            && self.storage.is_empty()
            && self.require_spiffe_peers.is_none()
            && self.directory_spiffe_path.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SiteStorageOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) access_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) secret_access_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_blob_bytes: Option<u64>,
}

impl SiteStorageOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.backend.is_none()
            && self.root.is_none()
            && self.bucket.is_none()
            && self.prefix.is_none()
            && self.region.is_none()
            && self.endpoint.is_none()
            && self.access_key_id.is_none()
            && self.secret_access_key.is_none()
            && self.max_blob_bytes.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SiteHttpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) proxy_listen_addr: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "string_list"
    )]
    pub(crate) trusted_proxies: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) proxy_socket: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enable_proxy_socket: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) admin_socket: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enable_admin_socket: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) peer_listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) allow_non_loopback: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_body_bytes: Option<usize>,
}

impl SiteHttpOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.public_url.is_none()
            && self.listen_addr.is_none()
            && self.proxy_listen_addr.is_none()
            && self.trusted_proxies.is_none()
            && self.proxy_socket.is_none()
            && self.enable_proxy_socket.is_none()
            && self.admin_socket.is_none()
            && self.enable_admin_socket.is_none()
            && self.peer_listen_addr.is_none()
            && self.allow_non_loopback.is_none()
            && self.max_body_bytes.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SiteWorkersOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) entries: Option<Vec<ManagedWorkerSpec>>,
}

impl SiteWorkersOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_none()
    }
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
pub(crate) struct DirectoryOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) listen_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) require_spiffe_read: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) database_path: Option<String>,
}

impl DirectoryOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.listen_addr.is_none()
            && self.require_spiffe_read.is_none()
            && self.database_path.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) token_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) harness_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) state_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workspaces_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) server_spiffe_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) heartbeat_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) poll_interval_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_concurrency: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_warm_sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_idle_ttl_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) permission: Option<String>,
    #[serde(skip_serializing_if = "WorkerCodexOptions::is_empty")]
    pub(crate) codex: WorkerCodexOptions,
    #[serde(skip_serializing_if = "WorkerAgyOptions::is_empty")]
    pub(crate) agy: WorkerAgyOptions,
    #[serde(skip_serializing_if = "WorkerOmpOptions::is_empty")]
    pub(crate) omp: WorkerOmpOptions,
    #[serde(skip_serializing_if = "WorkerClaudeOptions::is_empty")]
    pub(crate) claude: WorkerClaudeOptions,
    #[serde(skip_serializing_if = "WorkerMcpOptions::is_empty")]
    pub(crate) mcp: WorkerMcpOptions,
}

impl WorkerOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.server_url.is_none()
            && self.id.is_none()
            && self.token.is_none()
            && self.token_file.is_none()
            && self.harness_name.is_none()
            && self.state_dir.is_none()
            && self.workspaces_dir.is_none()
            && self.server_spiffe_path.is_none()
            && self.heartbeat_interval_ms.is_none()
            && self.poll_interval_ms.is_none()
            && self.max_concurrency.is_none()
            && self.max_warm_sessions.is_none()
            && self.session_idle_ttl_secs.is_none()
            && self.permission.is_none()
            && self.codex.is_empty()
            && self.agy.is_empty()
            && self.omp.is_empty()
            && self.claude.is_empty()
            && self.mcp.is_empty()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerAgyOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) permission: Option<String>,
}

impl WorkerAgyOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.binary.is_none() && self.permission.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerCodexOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sandbox: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) approval_policy: Option<String>,
}

impl WorkerCodexOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.binary.is_none() && self.sandbox.is_none() && self.approval_policy.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerOmpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) permission: Option<String>,
}

impl WorkerOmpOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.binary.is_none() && self.permission.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerClaudeOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) binary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) permission: Option<String>,
}

impl WorkerClaudeOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.binary.is_none() && self.permission.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct WorkerMcpOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) servers: Option<Vec<WorkerMcpServer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_timeout_secs: Option<u64>,
    #[serde(skip)]
    pub(crate) env_servers: Option<String>,
}

impl WorkerMcpOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.servers.is_none()
            && self.url.is_none()
            && self.name.is_none()
            && self.tool_timeout_secs.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SandboxOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bwrap_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) mask_paths: Option<Vec<PathBuf>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) harness_state_dirs: Option<Vec<PathBuf>>,
}

impl SandboxOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.bwrap_bin.is_none() && self.mask_paths.is_none() && self.harness_state_dirs.is_none()
    }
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
    #[serde(skip_serializing_if = "SpiffeTlsOptions::is_empty")]
    pub(crate) tls: SpiffeTlsOptions,
}

impl SpiffeOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.socket.is_none()
            && self.trust_domains.is_none()
            && self.auto_accept_peers.is_none()
            && self.peers.is_none()
            && self.tls.is_empty()
    }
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

impl SpiffeTlsOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.cert.is_none() && self.key.is_none() && self.bundle.is_none()
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct LoggingOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) filter: Option<String>,
}

impl LoggingOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.filter.is_none()
    }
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
        env.flag(
            "CHOBITS_ALLOW_LOOPBACK_PEERS",
            &mut self.site.allow_loopback_peers,
        )?;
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
        env.path("CHOBITS_SECRETS_KEY_FILE", &mut self.site.secrets_key_file);
        if self.site.secrets_key_file.is_none()
            && let Some(cred_dir) = env.text("CREDENTIALS_DIRECTORY")
        {
            let trimmed = cred_dir.trim();
            if !trimmed.is_empty() {
                let candidate = std::path::Path::new(trimmed).join("secrets-key");
                if candidate.is_file() {
                    self.site.secrets_key_file = Some(candidate);
                }
            }
        }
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
        env.path("CHOBITS_WORKSPACES_DIR", &mut self.site.workspaces_dir);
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
        )?;
        env.path("CHOBITS_ADMIN_SOCKET", &mut self.site.http.admin_socket);
        env.flag(
            "CHOBITS_ENABLE_ADMIN_SOCKET",
            &mut self.site.http.enable_admin_socket,
        )?;
        env.string(
            "CHOBITS_PEER_LISTEN_ADDR",
            &mut self.site.http.peer_listen_addr,
        );
        env.flag(
            "CHOBITS_FEDERATION_ALLOW_NON_LOOPBACK",
            &mut self.site.http.allow_non_loopback,
        )?;
        if let Some(value) = env.text("CHOBITS_MAX_BODY_BYTES") {
            self.site.http.max_body_bytes = Some(
                value
                    .parse()
                    .context("CHOBITS_MAX_BODY_BYTES must be a nonnegative byte count")?,
            );
        }
        env.flag(
            "CHOBITS_REQUIRE_SPIFFE_PEERS",
            &mut self.site.require_spiffe_peers,
        )?;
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
        )?;
        env.string(
            "CHOBITS_DIRECTORY_DB_PATH",
            &mut self.directory.database_path,
        );
        env.string("CHOBITS_SERVER_URL", &mut self.worker.server_url);
        env.string("CHOBITS_WORKER_ID", &mut self.worker.id);
        let has_env_token = read("CHOBITS_WORKER_TOKEN").is_some();
        let env_token_file = read("CHOBITS_WORKER_TOKEN_FILE")
            .map(PathBuf::from);
        if has_env_token {
            env.string("CHOBITS_WORKER_TOKEN", &mut self.worker.token);
            self.worker.token_file = None;
        } else if let Some(path) = env_token_file {
            anyhow::ensure!(!path.as_os_str().is_empty(), "CHOBITS_WORKER_TOKEN_FILE must not be empty");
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
            "CHOBITS_SERVER_SPIFFE_PATH",
            &mut self.worker.server_spiffe_path,
        );
        env.number(
            "CHOBITS_HEARTBEAT_INTERVAL_MS",
            &mut self.worker.heartbeat_interval_ms,
        )?;
        env.number("CHOBITS_POLL_INTERVAL_MS", &mut self.worker.poll_interval_ms)?;
        env.number(
            "CHOBITS_WORKER_MAX_CONCURRENCY",
            &mut self.worker.max_concurrency,
        )?;
        env.number(
            "CHOBITS_MAX_WARM_SESSIONS",
            &mut self.worker.max_warm_sessions,
        )?;
        env.number(
            "CHOBITS_SESSION_IDLE_TTL_SECS",
            &mut self.worker.session_idle_ttl_secs,
        )?;
        env.string("CHOBITS_AGENT_PERMISSION", &mut self.worker.permission);
        env.string("CHOBITS_CODEX_BIN", &mut self.worker.codex.binary);
        env.string("CHOBITS_CODEX_SANDBOX", &mut self.worker.codex.sandbox);
        env.string(
            "CHOBITS_CODEX_APPROVAL_POLICY",
            &mut self.worker.codex.approval_policy,
        );
        env.string("CHOBITS_AGY_BIN", &mut self.worker.agy.binary);
        env.string("CHOBITS_AGY_PERMISSION", &mut self.worker.agy.permission);
        env.string("CHOBITS_OMP_BIN", &mut self.worker.omp.binary);
        if self.worker.omp.binary.is_none() {
            env.string("CHOBITS_OH_MY_PI_BIN", &mut self.worker.omp.binary);
        }
        env.string("CHOBITS_OMP_PERMISSION", &mut self.worker.omp.permission);
        env.string("CHOBITS_CLAUDE_BIN", &mut self.worker.claude.binary);
        env.string("CHOBITS_CLAUDE_PERMISSION", &mut self.worker.claude.permission);
        self.worker.mcp.env_servers = env.text("CHOBITS_MCP_SERVERS");
        env.string("CHOBITS_MCP_URL", &mut self.worker.mcp.url);
        env.string("CHOBITS_MCP_NAME", &mut self.worker.mcp.name);
        env.number(
            "CHOBITS_MCP_TOOL_TIMEOUT_SECS",
            &mut self.worker.mcp.tool_timeout_secs,
        )?;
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
        if let Some(filter) = env.text("RUST_LOG").filter(|s| !s.trim().is_empty()) {
            self.logging.filter = Some(filter);
        }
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

    fn flag(&self, key: &str, field: &mut Option<bool>) -> Result<()> {
        if let Some(value) = self.text(key) {
            *field = Some(match value.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => anyhow::bail!("{key} must be true, false, 1 or 0"),
            });
        }
        Ok(())
    }

    fn number<T: std::str::FromStr>(&self, key: &str, field: &mut Option<T>) -> Result<()> {
        if let Some(value) = self.text(key) {
            *field = Some(value.trim().parse().ok().with_context(|| format!("Invalid integer for {key}"))?);
        }
        Ok(())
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
