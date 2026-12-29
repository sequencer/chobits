//! Internal settings (`deny_unknown_fields`) and environment bindings.
use crate::types::SiteFeatures;
use anyhow::{Context, Result};
use chobits_config::{
    AuthGatewayConfig, InternalMtlsConfig, McpServerConfig, ShareServiceConfig,
    WorkspaceServiceConfig, deserialize_nullable,
};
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
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub(crate) auth_gateway: Option<Option<AuthGatewayConfig>>,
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) harness_permission_limits: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "SiteStorageOptions::is_empty")]
    pub(crate) storage: SiteStorageOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) require_spiffe_peers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) directory_spiffe_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) share: Option<ShareServiceConfig>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub(crate) workspace: Option<Option<WorkspaceServiceConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) internal: Option<InternalMtlsConfig>,
}

impl SiteOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.id.is_none()
            && self.allow_loopback_peers.is_none()
            && self.default_worker_permission.is_none()
            && self.description.is_none()
            && self.features.is_none()
            && self.auth_gateway.is_none()
            && self.http.is_empty()
            && self.database_url.is_none()
            && self.directory_url.is_none()
            && self.state_dir.is_none()
            && self.runtime_dir.is_none()
            && self.workspaces_dir.is_none()
            && self.studio_dist.is_none()
            && self.secrets_key_file.is_none()
            && self.studio.is_empty()
            && self.harness_permission_limits.is_empty()
            && self.storage.is_empty()
            && self.require_spiffe_peers.is_none()
            && self.directory_spiffe_path.is_none()
            && self.share.is_none()
            && self.workspace.is_none()
            && self.internal.is_none()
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
    pub(crate) token_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) listen_addr: Option<String>,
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
        self.token_file.is_none()
            && self.public_url.is_none()
            && self.listen_addr.is_none()
            && self.admin_socket.is_none()
            && self.enable_admin_socket.is_none()
            && self.peer_listen_addr.is_none()
            && self.allow_non_loopback.is_none()
            && self.max_body_bytes.is_none()
    }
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
    pub(crate) servers: Option<Vec<McpServerConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_timeout_secs: Option<u64>,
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
    #[serde(skip_serializing_if = "SpiffeTlsOptions::is_empty")]
    pub(crate) tls: SpiffeTlsOptions,
}

impl SpiffeOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.socket.is_none()
            && self.trust_domains.is_none()
            && self.auto_accept_peers.is_none()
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
        for old in [
            "CHOBITS_PROXY_LISTEN_ADDR",
            "CHOBITS_TRUSTED_PROXIES",
            "CHOBITS_PROXY_SOCKET",
            "CHOBITS_ENABLE_PROXY_SOCKET",
        ] {
            anyhow::ensure!(
                read(old).is_none(),
                "{old} was removed. Use CHOBITS_AUTH_GATEWAY_SOCKET, CHOBITS_AUTH_GATEWAY_LISTEN with CHOBITS_TRUSTED_AUTH_GATEWAYS, or CHOBITS_NO_AUTH_GATEWAY"
            );
        }
        let mut disabled = None;
        env.flag("CHOBITS_NO_AUTH_GATEWAY", &mut disabled)?;
        let mut trusted_ips = None;
        env.list("CHOBITS_TRUSTED_AUTH_GATEWAYS", &mut trusted_ips);
        self.apply_auth_gateway(
            env.text("CHOBITS_AUTH_GATEWAY_SOCKET"),
            env.text("CHOBITS_AUTH_GATEWAY_LISTEN"),
            trusted_ips,
            disabled.unwrap_or(false),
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
        // Resolve only the site's credential. The shared worker file is a fallback.
        if let Some(value) = read("CHOBITS_WORKER_TOKEN") {
            let token = value
                .into_string()
                .map_err(|_| anyhow::anyhow!("CHOBITS_WORKER_TOKEN must be valid text"))?;
            self.worker.token = Some(token.trim().to_owned());
            self.worker.token_file = None;
            self.site.http.token_file = None;
        } else if let Some(path) = read("CHOBITS_WORKER_TOKEN_FILE") {
            anyhow::ensure!(
                !path.is_empty(),
                "CHOBITS_WORKER_TOKEN_FILE must not be empty"
            );
            self.site.http.token_file = Some(path.into());
        } else if let Some(dir) = env.text("CREDENTIALS_DIRECTORY")
            && !dir.trim().is_empty()
        {
            let candidate = std::path::Path::new(dir.trim()).join("worker-token");
            if candidate.is_file() {
                self.site.http.token_file = Some(candidate);
            }
        }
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
        env.string("CHOBITS_TLS_CERT", &mut self.spiffe.tls.cert);
        env.string("CHOBITS_TLS_KEY", &mut self.spiffe.tls.key);
        env.string("CHOBITS_TLS_BUNDLE", &mut self.spiffe.tls.bundle);
        // Share, Workspace, and Internal mTLS environment overrides.
        if let Some(v) = env.text("CHOBITS_SHARE_LISTEN_ADDR") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .listen_addr = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_SHARE_PUBLIC_ORIGIN") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .public_origin = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_SHARE_PEER_LISTEN_ADDR") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .peer_listen_addr = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_SHARE_PEER_ORIGIN") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .peer_origin = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_SHARE_INTERNAL_LISTEN_ADDR") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .internal_listen_addr = Some(v);
        }
        let mut ws_enabled_override = None;
        env.flag("CHOBITS_WORKSPACE_ENABLED", &mut ws_enabled_override)?;
        if let Some(enabled) = ws_enabled_override {
            if !enabled {
                self.site.workspace = Some(None);
            } else {
                let ws = self
                    .site
                    .workspace
                    .get_or_insert_with(|| Some(Default::default()))
                    .get_or_insert_with(Default::default);
                ws.enabled = Some(true);
            }
        }
        if let Some(v) = env.text("CHOBITS_WORKSPACE_LISTEN_ADDR") {
            let ws = self
                .site
                .workspace
                .get_or_insert_with(|| Some(Default::default()))
                .get_or_insert_with(Default::default);
            ws.listen_addr = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_WORKSPACE_PUBLIC_ORIGIN") {
            let ws = self
                .site
                .workspace
                .get_or_insert_with(|| Some(Default::default()))
                .get_or_insert_with(Default::default);
            ws.public_origin = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_WORKSPACE_INTERNAL_LISTEN_ADDR") {
            let ws = self
                .site
                .workspace
                .get_or_insert_with(|| Some(Default::default()))
                .get_or_insert_with(Default::default);
            ws.internal_listen_addr = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_STUDIO_ORIGIN") {
            self.site
                .share
                .get_or_insert_with(Default::default)
                .studio_origin = Some(v.clone());
            if let Some(ws) = self
                .site
                .workspace
                .get_or_insert_with(|| Some(Default::default()))
            {
                ws.studio_origin = Some(v);
            }
        }
        if let Some(v) = env.text("CHOBITS_INTERNAL_CORE_LISTEN_ADDR") {
            self.site
                .internal
                .get_or_insert_with(Default::default)
                .core_listen_addr = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_INTERNAL_CA_CERT_FILE") {
            self.site
                .internal
                .get_or_insert_with(Default::default)
                .ca_cert_file = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_INTERNAL_CERT_FILE") {
            self.site
                .internal
                .get_or_insert_with(Default::default)
                .cert_file = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_INTERNAL_KEY_FILE") {
            self.site
                .internal
                .get_or_insert_with(Default::default)
                .key_file = Some(v);
        }
        if let Some(v) = env.text("CHOBITS_INTERNAL_TRUST_DOMAIN") {
            self.site
                .internal
                .get_or_insert_with(Default::default)
                .trust_domain = Some(v);
        }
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

    fn list(&self, key: &str, field: &mut Option<Vec<String>>) {
        if let Some(value) = self.text(key) {
            *field = Some(super::split_list(&value, ',').map(str::to_owned).collect());
        }
    }
}
