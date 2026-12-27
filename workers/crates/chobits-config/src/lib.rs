//! Shared JSON boundary for the site, console and independent worker executables.
//! Keep the operator-facing vocabulary here. The runtime structs and adapter
//! environment remain independent of file format changes.
use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use url::Url;

pub const DEFAULT_PERMISSION: &str = "workspace-write";

/// Wildcard addresses are valid bind targets. Clients on this host dial loopback.
pub fn connect_target_for_bind_addr(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        other => other,
    };
    SocketAddr::new(ip, addr.port())
}

fn deserialize_nullable<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Execution permission ceiling tier for workers and harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    /// Read-only workspace access.
    ReadOnly,
    /// Read and write within the assigned workspace.
    WorkspaceWrite,
    /// Unrestricted host access.
    FullAccess,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::ReadOnly => "read-only",
            Permission::WorkspaceWrite => "workspace-write",
            Permission::FullAccess => "full-access",
        }
    }
}

/// Blob storage backend selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BlobBackend {
    /// Local filesystem blob store under `root_dir` (default: `<state_dir>/blobs`).
    #[default]
    Fs,
    /// S3-compatible object storage backend.
    S3,
    /// Ephemeral in-memory blob store (for disposable tests).
    Memory,
}

/// Canonical top-level Chobits configuration document.
/// The invoked executable selects the role; credentials are resolved at startup.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigDocument {
    /// Site server configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<SiteConfig>,
    /// Worker runtime and harness configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerSection>,
    /// Federation directory service configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<DirectoryConfig>,
    /// Filesystem directory overrides for state, runtime, and workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<PathsConfig>,
    /// SPIFFE/mTLS transport identity configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spiffe: Option<SpiffeConfig>,
    /// Tracing log filter directive (default: `info`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_filter: Option<String>,
}

/// Site server configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    /// Stable site identifier used as the address suffix (1-128 lowercase ASCII chars, digits, `.`, `_`, `-`).
    pub id: String,
    /// Human-readable description of site capabilities for discovery (default: `""`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Absolute path to the site SQLite database file (default: `<state_dir>/site.db`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_path: Option<String>,
    /// Absolute path to the site secrets encryption key file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_key_file: Option<String>,
    /// Absolute path to the prebuilt Studio SPA assets directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_assets_dir: Option<String>,
    /// Autonomous agent hop budget (1..=256, default: `16`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agent_hop_depth: Option<u32>,
    /// Maximum HTTP JSON request body size in bytes (default: `16777216`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_request_bytes: Option<u64>,
    /// Site-wide worker permission ceiling (default: `workspace-write`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_worker_permission: Option<Permission>,
    /// Per-harness permission ceilings keyed by harness name (can only lower `max_worker_permission`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_permission_limits: Option<BTreeMap<String, Permission>>,
    /// Worker and per-turn agent HTTP API listener settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_api: Option<WorkerApiConfig>,
    /// Studio listener transport settings. Omit for default Unix socket, set to `null` to disable, or specify an object.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub studio: Option<Option<StudioConfig>>,
    /// Console control Unix socket path (default: `<runtime_dir>/admin.sock`). Set to `null` to disable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub admin_socket_path: Option<Option<String>>,
    /// Site-to-site federation peering and directory discovery settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federation: Option<FederationConfig>,
    /// Artifact blob storage settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blobs: Option<BlobsConfig>,
}

/// Worker and per-turn agent HTTP API listener settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerApiConfig {
    /// IP:port bind address for the worker/agent HTTP listener (default: `127.0.0.1:8787`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Allow binding `listen_addr` to a non-loopback address (default: `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_non_loopback: Option<bool>,
}

/// Human/Studio reverse-proxy listener settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StudioConfig {
    /// Absolute path to the Studio reverse-proxy Unix domain socket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    /// IP:port bind address for the TCP Studio listener (requires `trusted_proxies`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Nonempty list of trusted proxy IP addresses or CIDRs (required for TCP Studio, omitted for Unix-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxies: Option<Vec<String>>,
}

/// Federation peering and directory discovery settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FederationConfig {
    /// IP:port bind address for the SPIFFE mTLS peer listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// HTTPS origin advertised to remote peers (required with `listen_addr`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_url: Option<String>,
    /// HTTP/HTTPS URL of the federation directory service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_url: Option<String>,
    /// Expected SPIFFE path for the directory service (requires `directory_url`, default: `/directory`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_spiffe_path: Option<String>,
    /// List of HTTPS origin bootstrap peer URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap_peers: Option<Vec<String>>,
    /// List of auto-accepted peer SPIFFE/site patterns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_accept_peers: Option<Vec<String>>,
    /// Allow loopback peer endpoints during pairing (default: `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_loopback_peers: Option<bool>,
}

/// Blob storage configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlobsConfig {
    /// Storage backend: `fs`, `s3`, or `memory` (default: `fs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BlobBackend>,
    /// Maximum blob upload size in bytes (default: `536870912`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_blob_bytes: Option<u64>,
    /// Absolute root directory for `fs` blob storage (default: `<state_dir>/blobs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_dir: Option<String>,
    /// S3 bucket name (required when `backend` is `s3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Optional S3 object key prefix (only valid for `s3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Optional S3 region name (only valid for `s3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Optional custom S3 endpoint URL (only valid for `s3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
}

/// Filesystem directory overrides shared by site, worker, and directory roles.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathsConfig {
    /// Absolute path to the persistent state/database directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_dir: Option<String>,
    /// Absolute path to the ephemeral runtime socket directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_dir: Option<String>,
    /// Absolute path to the per-thread workspaces root directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces_dir: Option<String>,
}

/// Worker runtime and harness configuration section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerSection {
    /// HTTP/HTTPS URL of the site worker API (default: local listener or `http://127.0.0.1:8787`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// Absolute path to the file containing the shared worker bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    /// Worker heartbeat interval in milliseconds (1..30000, default: `5000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_interval_ms: Option<u64>,
    /// Worker poll interval in milliseconds (default: `200`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    /// Maximum concurrent turns executed per worker (default: `4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u64>,
    /// Maximum warm idle harness sessions kept per worker (`0` disables pooling, default: `8`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_idle_sessions: Option<u64>,
    /// Idle warm session time-to-live in seconds (default: `180`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_session_timeout_secs: Option<u64>,
    /// Bubblewrap sandbox configuration for restricted turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxConfig>,
    /// Per-harness settings keyed by harness name (e.g. `codex`, `claude`, `agy`, `omp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harnesses: Option<BTreeMap<String, HarnessConfig>>,
}

/// Bubblewrap sandbox configuration for worker execution.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Bubblewrap (`bwrap`) executable name or path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bubblewrap_binary: Option<String>,
    /// Absolute paths masked inside the sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_paths: Option<Vec<String>>,
    /// Absolute harness state directories mounted writable inside the sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writable_state_dirs: Option<Vec<String>>,
}

/// Configuration for a single worker harness entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HarnessConfig {
    /// Whether the site supervises and launches this harness adapter (default: `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<bool>,
    /// Optional display/worker label overriding the harness map key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Default agent resource policy applied to agents spawned on this harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<DefaultAgentPolicyConfig>,
    /// Default Codex approval policy (`codex` harness only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    /// Default CLI permission tier (`codex`, `agy`, `omp`, or `claude` harnesses only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_permission: Option<Permission>,
    /// Adapter wrapper binary name or path (e.g. `codex-chan`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_binary: Option<String>,
    /// Underlying harness CLI binary name or path (e.g. `codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_binary: Option<String>,
    /// Extra environment variables passed to the harness adapter subprocess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_env: Option<BTreeMap<String, String>>,
    /// MCP server entries forwarded to Codex (`codex` harness only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<McpServerConfig>>,
}

/// Default agent resource policy settings for a harness.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefaultAgentPolicyConfig {
    /// Default access mode for agents on this harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<String>,
    /// Identities or patterns automatically allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    /// Identities or patterns held for approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Vec<String>>,
    /// Approver identities for held requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvers: Option<Vec<String>>,
    /// Whether agents on this harness are sharable by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharable: Option<bool>,
    /// Action taken when a request does not match `allow` or `hold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmatched_action: Option<String>,
}

/// MCP server definition forwarded to Codex.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Unique MCP server identifier (`[a-zA-Z0-9_-]+`).
    pub name: String,
    /// HTTP/HTTPS URL of the MCP server endpoint.
    pub url: String,
    /// Optional per-tool call timeout in seconds (`>= 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_timeout_secs: Option<u64>,
}

/// Federation directory service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DirectoryConfig {
    /// IP:port bind address for the directory HTTP/mTLS listener (default: `127.0.0.1:8700`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Absolute path to the directory SQLite database file (default: `<state_dir>/directory.db`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_path: Option<String>,
    /// Require a SPIFFE client certificate for directory read requests (default: `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_spiffe_read: Option<bool>,
}

/// SPIFFE/mTLS identity transport configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpiffeConfig {
    /// Allowed SPIFFE trust domains (omit to use the identity's own trust domain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_domains: Option<Vec<String>>,
    /// Absolute path to the SPIRE Workload API Unix socket (mutually exclusive with `tls_files`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload_socket: Option<String>,
    /// Static PEM certificate, private key, and CA bundle files (mutually exclusive with `workload_socket`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_files: Option<TlsFilesConfig>,
}

/// Static mTLS PEM credential file paths.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TlsFilesConfig {
    /// Absolute path to the PEM certificate chain file.
    pub certificate: String,
    /// Absolute path to the PEM private key file.
    pub private_key: String,
    /// Absolute path to the PEM CA trust bundle file.
    pub ca_bundle: String,
}

type Object = Map<String, Value>;

// serde_json::Value alone silently discards duplicate keys, including duplicate
// worker harnesses. Check each object while the original keys are still visible.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Unique, A::Error> {
                let mut map = Object::new();
                while let Some((k, Unique(v))) = input.next_entry::<String, Unique>()? {
                    if map.contains_key(&k) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate configuration key '{k}'"
                        )));
                    }
                    map.insert(k, v);
                }
                Ok(Unique(Value::Object(map)))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Unique, A::Error> {
                let mut items = vec![];
                while let Some(Unique(v)) = input.next_element()? {
                    items.push(v)
                }
                Ok(Unique(Value::Array(items)))
            }
            fn visit_u64<E>(self, x: u64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_i64<E>(self, x: i64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_f64<E>(self, x: f64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_str<E>(self, x: &str) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_bool<E>(self, x: bool) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
        }
        d.deserialize_any(Visitor)
    }
}

fn check_non_empty_text(name: &str, s: &str) -> Result<()> {
    ensure!(!s.trim().is_empty(), "invalid value for {name}");
    Ok(())
}

fn check_abs_path(name: &str, s: &str) -> Result<()> {
    ensure!(
        s.starts_with('/') && s.len() > 1 && !s.contains('\0'),
        "invalid value for {name}"
    );
    Ok(())
}

fn check_addr(name: &str, s: &str) -> Result<SocketAddr> {
    let addr = s
        .parse::<SocketAddr>()
        .with_context(|| format!("invalid value for {name}"))?;
    ensure!(addr.port() != 0, "invalid value for {name}");
    Ok(addr)
}

fn check_http_url(name: &str, s: &str) -> Result<()> {
    let valid = Url::parse(s).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.has_host()
            && !s.contains(char::is_whitespace)
            && !s.contains(['?', '#', '@'])
            && s.split_once("://")
                .is_some_and(|(_, rest)| !rest.is_empty() && !rest.starts_with('/'))
    });
    ensure!(valid, "invalid value for {name}");
    Ok(())
}

fn https_origin(s: &str) -> bool {
    s.starts_with("https://")
        && !s.contains(['@', '?', '#'])
        && Url::parse(s).is_ok_and(|url| url.has_host() && url.path() == "/")
}

fn check_unique_texts(name: &str, items: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for item in items {
        check_non_empty_text(name, item)?;
        ensure!(seen.insert(item.as_str()), "invalid value for {name}");
    }
    Ok(())
}

fn check_unique_paths(name: &str, items: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for item in items {
        check_abs_path(name, item)?;
        ensure!(seen.insert(item.as_str()), "invalid value for {name}");
    }
    Ok(())
}

fn validate_harness_name(h: &str) -> Result<()> {
    ensure!(
        h.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && h.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-'),
        "invalid harness name '{h}'"
    );
    Ok(())
}

impl ConfigDocument {
    /// Validate every cross-field and value constraint on this configuration document.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.site.is_some() || self.worker.is_some() || self.directory.is_some(),
            "expected a site, worker or directory section"
        );

        if let Some(log_filter) = &self.log_filter {
            check_non_empty_text("log_filter", log_filter)?;
        }

        if let Some(paths) = &self.paths {
            if let Some(p) = &paths.state_dir {
                check_abs_path("paths.state_dir", p)?;
            }
            if let Some(p) = &paths.runtime_dir {
                check_abs_path("paths.runtime_dir", p)?;
            }
            if let Some(p) = &paths.workspaces_dir {
                check_abs_path("paths.workspaces_dir", p)?;
            }
        }

        if let Some(site) = &self.site {
            ensure!(
                !site.id.is_empty()
                    && site.id.len() <= 128
                    && site
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)),
                "invalid site.id"
            );
            if let Some(p) = &site.database_path {
                check_abs_path("site.database_path", p)?;
            }
            if let Some(p) = &site.secrets_key_file {
                check_abs_path("site.secrets_key_file", p)?;
            }
            if let Some(p) = &site.studio_assets_dir {
                check_abs_path("site.studio_assets_dir", p)?;
            }
            if let Some(depth) = site.max_agent_hop_depth {
                ensure!(
                    (1..=256).contains(&depth),
                    "site.max_agent_hop_depth must be in 1..=256"
                );
            }
            if let Some(bytes) = site.max_request_bytes {
                ensure!(bytes > 0, "invalid value for site.max_request_bytes");
            }
            if let Some(limits) = &site.harness_permission_limits {
                for name in limits.keys() {
                    validate_harness_name(name)?;
                }
            }
            if let Some(api) = &site.worker_api
                && let Some(addr) = &api.listen_addr
            {
                let bind = check_addr("site.worker_api.listen_addr", addr)?;
                ensure!(
                    bind.ip().is_loopback() || api.allow_non_loopback == Some(true),
                    "site.worker_api.listen_addr needs a loopback address or explicit allow_non_loopback"
                );
            }
            if let Some(Some(studio)) = &site.studio {
                if let Some(sock) = &studio.socket_path {
                    check_abs_path("site.studio.socket_path", sock)?;
                }
                if let Some(addr) = &studio.listen_addr {
                    check_addr("site.studio.listen_addr", addr)?;
                }
                if let Some(peers) = &studio.trusted_proxies {
                    check_unique_texts("site.studio.trusted_proxies", peers)?;
                    for raw in peers {
                        ensure!(
                            raw.parse::<IpAddr>().is_ok() || raw.parse::<ipnet::IpNet>().is_ok(),
                            "invalid IP or CIDR in site.studio.trusted_proxies"
                        );
                    }
                }
                let tcp = studio.listen_addr.is_some();
                ensure!(
                    tcp || studio.socket_path.is_some(),
                    "site.studio requires listen_addr or socket_path"
                );
                ensure!(
                    tcp == studio.trusted_proxies.is_some()
                        && (!tcp
                            || studio
                                .trusted_proxies
                                .as_ref()
                                .is_some_and(|a| !a.is_empty())),
                    "site.studio.trusted_proxies must be nonempty for TCP and omitted for Unix-only Studio"
                );
            }
            if let Some(Some(admin_sock)) = &site.admin_socket_path {
                check_abs_path("site.admin_socket_path", admin_sock)?;
            }
            if let Some(fed) = &site.federation {
                if let Some(addr) = &fed.listen_addr {
                    check_addr("site.federation.listen_addr", addr)?;
                }
                if let Some(url) = &fed.advertised_url {
                    check_http_url("site.federation.advertised_url", url)?;
                }
                if let Some(url) = &fed.directory_url {
                    check_http_url("site.federation.directory_url", url)?;
                }
                if let Some(path) = &fed.directory_spiffe_path {
                    check_abs_path("site.federation.directory_spiffe_path", path)?;
                }
                if let Some(peers) = &fed.auto_accept_peers {
                    check_unique_texts("site.federation.auto_accept_peers", peers)?;
                }
                if fed.listen_addr.is_some()
                    || fed.advertised_url.is_some()
                    || fed.directory_url.is_none()
                {
                    ensure!(
                        fed.listen_addr.is_some()
                            && fed.advertised_url.as_deref().is_some_and(https_origin),
                        "site.federation requires listen_addr and an HTTPS advertised_url for peering"
                    );
                }
                if let Some(urls) = &fed.bootstrap_peers {
                    check_unique_texts("site.federation.bootstrap_peers", urls)?;
                    ensure!(
                        urls.iter().all(|u| https_origin(u)),
                        "site.federation.bootstrap_peers must be HTTPS origins"
                    );
                }
                ensure!(
                    fed.directory_spiffe_path.is_none() || fed.directory_url.is_some(),
                    "directory_spiffe_path requires directory_url"
                );
            }
            if let Some(blobs) = &site.blobs {
                let backend = blobs.backend.unwrap_or(BlobBackend::Fs);
                if let Some(n) = blobs.max_blob_bytes {
                    ensure!(n > 0, "invalid value for site.blobs.max_blob_bytes");
                }
                if let Some(p) = &blobs.root_dir {
                    check_abs_path("site.blobs.root_dir", p)?;
                }
                if let Some(b) = &blobs.bucket {
                    check_non_empty_text("site.blobs.bucket", b)?;
                }
                if let Some(r) = &blobs.region {
                    check_non_empty_text("site.blobs.region", r)?;
                }
                if let Some(u) = &blobs.endpoint_url {
                    check_http_url("site.blobs.endpoint_url", u)?;
                }
                if backend == BlobBackend::S3 {
                    ensure!(
                        blobs.bucket.is_some(),
                        "site.blobs.bucket is required for s3"
                    );
                } else {
                    ensure!(
                        blobs.bucket.is_none()
                            && blobs.prefix.is_none()
                            && blobs.region.is_none()
                            && blobs.endpoint_url.is_none(),
                        "S3 options require site.blobs.backend = s3"
                    );
                }
                ensure!(
                    backend == BlobBackend::Fs || blobs.root_dir.is_none(),
                    "site.blobs.root_dir requires fs"
                );
            }
        }

        if let Some(worker) = &self.worker {
            if let Some(url) = &worker.api_url {
                check_http_url("worker.api_url", url)?;
            }
            if let Some(p) = &worker.token_file {
                check_abs_path("worker.token_file", p)?;
            }
            if let Some(n) = worker.heartbeat_interval_ms {
                ensure!(n > 0, "invalid value for worker.heartbeat_interval_ms");
                ensure!(
                    n < 30_000,
                    "worker.heartbeat_interval_ms must be shorter than the 30s lease"
                );
            }
            if let Some(n) = worker.poll_interval_ms {
                ensure!(n > 0, "invalid value for worker.poll_interval_ms");
            }
            if let Some(n) = worker.max_concurrency {
                ensure!(n > 0, "invalid value for worker.max_concurrency");
            }
            if let Some(n) = worker.idle_session_timeout_secs {
                ensure!(n > 0, "invalid value for worker.idle_session_timeout_secs");
            }
            if let Some(sandbox) = &worker.sandbox {
                if let Some(bin) = &sandbox.bubblewrap_binary {
                    check_non_empty_text("worker.sandbox.bubblewrap_binary", bin)?;
                }
                if let Some(paths) = &sandbox.mask_paths {
                    check_unique_paths("worker.sandbox.mask_paths", paths)?;
                }
                if let Some(paths) = &sandbox.writable_state_dirs {
                    check_unique_paths("worker.sandbox.writable_state_dirs", paths)?;
                }
            }
            if let Some(harnesses) = &worker.harnesses {
                for (name, h) in harnesses {
                    validate_harness_name(name)?;
                    ensure!(
                        h.managed != Some(true) || self.site.is_some(),
                        "managed harness '{name}' requires a site"
                    );
                    if let Some(v) = &h.adapter_binary {
                        check_non_empty_text("adapter_binary", v)?;
                    }
                    if let Some(v) = &h.cli_binary {
                        check_non_empty_text("cli_binary", v)?;
                    }
                    if let Some(v) = &h.label {
                        check_non_empty_text("label", v)?;
                    }
                    if let Some(vars) = &h.adapter_env {
                        for (key, value) in vars {
                            ensure!(
                                !key.is_empty()
                                    && !key.contains(['=', '\0'])
                                    && !value.contains('\0')
                                    && !matches!(
                                        key.as_str(),
                                        "CHOBITS_WORKER_TOKEN"
                                            | "CHOBITS_WORKER_TOKEN_FILE"
                                            | "CHOBITS_CONFIG_FILE"
                                            | "CHOBITS_HARNESS_NAME"
                                            | "CHOBITS_SERVER_URL"
                                            | "CHOBITS_WORKSPACES_DIR"
                                            | "CHOBITS_STATE_DIR"
                                    ),
                                "invalid or reserved adapter_env key {key}"
                            );
                        }
                    }
                    if let Some(policy) = &h.default_agent_policy {
                        if let Some(v) = &policy.access_mode {
                            check_non_empty_text("access_mode", v)?;
                        }
                        if let Some(v) = &policy.unmatched_action {
                            check_non_empty_text("unmatched_action", v)?;
                        }
                        if let Some(v) = &policy.allow {
                            check_unique_texts("allow", v)?;
                        }
                        if let Some(v) = &policy.hold {
                            check_unique_texts("hold", v)?;
                        }
                        if let Some(v) = &policy.approvers {
                            check_unique_texts("approvers", v)?;
                        }
                    }
                    if let Some(servers) = &h.mcp_servers {
                        ensure!(
                            name == "codex",
                            "unknown field worker.harnesses.{name}.mcp_servers"
                        );
                        let mut names = BTreeSet::new();
                        for server in servers {
                            let id = server.name.as_str();
                            ensure!(
                                !id.is_empty()
                                    && id.bytes().all(|c| {
                                        c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
                                    })
                                    && names.insert(id),
                                "invalid or duplicate MCP server name"
                            );
                            check_http_url("MCP server URL", &server.url)?;
                            if let Some(timeout) = server.tool_timeout_secs {
                                ensure!(timeout > 0, "invalid value for tool_timeout_secs");
                            }
                        }
                    }
                    if let Some(policy) = &h.approval_policy {
                        ensure!(
                            name == "codex",
                            "unknown field worker.harnesses.{name}.approval_policy"
                        );
                        check_non_empty_text("approval_policy", policy)?;
                    }
                    if h.cli_permission.is_some() {
                        ensure!(
                            matches!(name.as_str(), "codex" | "agy" | "omp" | "claude"),
                            "unknown field worker.harnesses.{name}.cli_permission"
                        );
                    }
                }
            }
        }

        if let Some(dir) = &self.directory {
            if let Some(addr) = &dir.listen_addr {
                check_addr("directory.listen_addr", addr)?;
            }
            if let Some(p) = &dir.database_path {
                check_abs_path("directory.database_path", p)?;
            }
        }

        if let Some(spiffe) = &self.spiffe {
            if let Some(domains) = &spiffe.trust_domains {
                check_unique_texts("spiffe.trust_domains", domains)?;
                ensure!(
                    !domains.is_empty(),
                    "omit spiffe.trust_domains to use the identity trust domain"
                );
            }
            ensure!(
                spiffe.workload_socket.is_some() ^ spiffe.tls_files.is_some(),
                "select exactly one of spiffe.workload_socket and spiffe.tls_files"
            );
            if let Some(sock) = &spiffe.workload_socket {
                check_abs_path("spiffe.workload_socket", sock)?;
            }
            if let Some(files) = &spiffe.tls_files {
                check_abs_path("spiffe.tls_files.certificate", &files.certificate)?;
                check_abs_path("spiffe.tls_files.private_key", &files.private_key)?;
                check_abs_path("spiffe.tls_files.ca_bundle", &files.ca_bundle)?;
            }
        }

        Ok(())
    }
}

// Each row gives the public path and the internal runtime path.
// The writer uses the same rows in reverse so it never silently loses an option.
const FIELDS: &[(&str, &str)] = &[
    ("site.id", "site.id"),
    ("site.description", "site.description"),
    ("site.database_path", "site.database_url"),
    ("site.secrets_key_file", "site.secrets_key_file"),
    ("site.studio_assets_dir", "site.studio_dist"),
    (
        "site.max_agent_hop_depth",
        "site.studio.max_agent_hop_depth",
    ),
    ("site.max_request_bytes", "site.http.max_body_bytes"),
    (
        "site.max_worker_permission",
        "site.default_worker_permission",
    ),
    ("site.worker_api.listen_addr", "site.http.listen_addr"),
    (
        "site.worker_api.allow_non_loopback",
        "site.http.allow_non_loopback",
    ),
    ("site.studio.listen_addr", "site.http.proxy_listen_addr"),
    ("site.studio.trusted_proxies", "site.http.trusted_proxies"),
    ("site.studio.socket_path", "site.http.proxy_socket"),
    ("site.admin_socket_path", "site.http.admin_socket"),
    ("site.federation.listen_addr", "site.http.peer_listen_addr"),
    ("site.federation.advertised_url", "site.http.public_url"),
    ("site.federation.directory_url", "site.directory_url"),
    (
        "site.federation.directory_spiffe_path",
        "site.directory_spiffe_path",
    ),
    ("site.federation.bootstrap_peers", "spiffe.peers"),
    (
        "site.federation.auto_accept_peers",
        "spiffe.auto_accept_peers",
    ),
    (
        "site.federation.allow_loopback_peers",
        "site.allow_loopback_peers",
    ),
    ("site.blobs.backend", "site.storage.backend"),
    ("site.blobs.root_dir", "site.storage.root"),
    ("site.blobs.max_blob_bytes", "site.storage.max_blob_bytes"),
    ("site.blobs.bucket", "site.storage.bucket"),
    ("site.blobs.prefix", "site.storage.prefix"),
    ("site.blobs.region", "site.storage.region"),
    ("site.blobs.endpoint_url", "site.storage.endpoint"),
    ("paths.state_dir", "site.state_dir"),
    ("paths.runtime_dir", "site.runtime_dir"),
    ("paths.workspaces_dir", "site.workspaces_dir"),
    ("worker.api_url", "worker.server_url"),
    ("worker.token_file", "worker.token_file"),
    (
        "worker.heartbeat_interval_ms",
        "worker.heartbeat_interval_ms",
    ),
    ("worker.poll_interval_ms", "worker.poll_interval_ms"),
    ("worker.max_concurrency", "worker.max_concurrency"),
    ("worker.max_idle_sessions", "worker.max_warm_sessions"),
    (
        "worker.idle_session_timeout_secs",
        "worker.session_idle_ttl_secs",
    ),
    ("worker.sandbox.bubblewrap_binary", "sandbox.bwrap_bin"),
    ("worker.sandbox.mask_paths", "sandbox.mask_paths"),
    (
        "worker.sandbox.writable_state_dirs",
        "sandbox.harness_state_dirs",
    ),
    ("directory.listen_addr", "directory.listen_addr"),
    ("directory.database_path", "directory.database_path"),
    (
        "directory.require_spiffe_read",
        "directory.require_spiffe_read",
    ),
    ("spiffe.workload_socket", "spiffe.socket"),
    ("spiffe.trust_domains", "spiffe.trust_domains"),
    ("spiffe.tls_files.certificate", "spiffe.tls.cert"),
    ("spiffe.tls_files.private_key", "spiffe.tls.key"),
    ("spiffe.tls_files.ca_bundle", "spiffe.tls.bundle"),
    ("log_filter", "logging.filter"),
];

fn take(root: &mut Value, path: &str) -> Option<Value> {
    let Some((head, rest)) = path.split_once('.') else {
        return root.as_object_mut()?.remove(path);
    };
    let child = root.get_mut(head)?;
    let out = take(child, rest);
    if child.as_object().is_some_and(Object::is_empty) {
        root.as_object_mut()?.remove(head);
    }
    out
}

fn put(root: &mut Value, path: &str, value: Value) {
    let mut ptr = root;
    for key in path.split('.') {
        ptr = &mut ptr[key];
    }
    *ptr = value;
}

fn translate(input: &mut Value, output: &mut Value, write: bool) -> Result<()> {
    for &(public, internal) in FIELDS {
        let (from, to) = if write {
            (internal, public)
        } else {
            (public, internal)
        };
        if let Some(v) = take(input, from) {
            put(output, to, v);
        }
    }
    Ok(())
}

fn leftovers(input: &Value, prefix: &str) -> Result<()> {
    if let Some(map) = input.as_object() {
        for (key, val) in map {
            let name = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if val.as_object().is_some_and(|o| !o.is_empty()) {
                leftovers(val, &name)?
            }
            bail!("unknown or unsupported configuration field '{name}'")
        }
    }
    Ok(())
}

fn old_format(doc: &Value) -> bool {
    let has = |v: &Value, keys: &[&str]| keys.iter().any(|k| v.get(k).is_some());
    has(doc, &["sandbox", "logging"])
        || has(
            &doc["site"],
            &[
                "http",
                "domain",
                "workers",
                "storage",
                "features",
                "state_dir",
                "workspaces_dir",
                "runtime_dir",
                "database_url",
                "directory_url",
                "studio_dist",
                "default_worker_permission",
                "directory_spiffe_path",
                "allow_loopback_peers",
                "require_spiffe_peers",
            ],
        )
        || doc["site"]["studio"].get("max_agent_hop_depth").is_some()
        || has(
            &doc["worker"],
            &[
                "server_url",
                "token",
                "harness_name",
                "id",
                "permission",
                "state_dir",
                "workspaces_dir",
                "max_warm_sessions",
                "session_idle_ttl_secs",
                "server_spiffe_path",
                "codex",
                "agy",
                "claude",
                "omp",
                "mcp",
            ],
        )
        || has(
            &doc["spiffe"],
            &["socket", "peers", "auto_accept_peers", "tls"],
        )
}

fn decode_harnesses(doc: &mut Value, out: &mut Value) -> Result<()> {
    let mut entries = Vec::new();
    let mut harnesses = take(doc, "worker.harnesses").unwrap_or(json!({}));
    let map = harnesses
        .as_object_mut()
        .context("worker.harnesses must be an object keyed by harness name")?;
    for (name, opts) in map.iter() {
        ensure!(
            opts.get("permission").is_none(),
            "use site.harness_permission_limits.{name}"
        );
    }
    if let Some(limits) = take(doc, "site.harness_permission_limits") {
        for (h, limit) in limits
            .as_object()
            .context("site.harness_permission_limits must be an object")?
        {
            let entry = map.entry(h).or_insert(json!({}));
            let obj = entry
                .as_object_mut()
                .context("expected harness settings object")?;
            obj.insert("permission".into(), limit.clone());
        }
    }
    for (name, options) in map {
        let o = options
            .as_object_mut()
            .context("expected harness settings object")?;
        let managed = o.remove("managed").unwrap_or(Value::Bool(false));
        let mut item = json!({"name": name, "harness": name, "enabled": managed});
        for (k, v) in o {
            match k.as_str() {
                "adapter_binary" => item["wrapper"] = v.clone(),
                "cli_binary" => {
                    item["harness_bin"] = v.clone();
                    if matches!(name.as_str(), "codex" | "agy" | "claude" | "omp") {
                        out["worker"][name]["binary"] = v.clone();
                    }
                }
                "label" => item["name"] = v.clone(),
                "adapter_env" => item["env"] = v.clone(),
                "default_agent_policy" => item[k] = v.clone(),
                "permission" => item["permission"] = v.clone(),
                "mcp_servers" if name == "codex" => out["worker"]["mcp"]["servers"] = v.clone(),
                "approval_policy" if name == "codex" => {
                    out["worker"]["codex"]["approval_policy"] = v.clone()
                }
                "cli_permission" if matches!(name.as_str(), "codex" | "agy" | "omp" | "claude") => {
                    out["worker"][name][if name == "codex" {
                        "sandbox"
                    } else {
                        "permission"
                    }] = v.clone();
                }
                _ => bail!("unknown field worker.harnesses.{name}.{k}"),
            }
        }
        if item["name"] != *name && item.get("wrapper").is_none() {
            item["wrapper"] = format!("{name}-chan").into();
        }
        entries.push(item);
    }
    if !entries.is_empty() {
        out["site"]["workers"]["entries"] = Value::Array(entries)
    }
    Ok(())
}

/// Parse a canonical or legacy JSON configuration into a typed [`ConfigDocument`].
/// Legacy documents are migrated in-memory via [`parse`] + [`encode`].
pub fn parse_document(raw: &str) -> Result<ConfigDocument> {
    let Unique(doc_val) = serde_json::from_str(raw)?;
    ensure!(doc_val.is_object(), "configuration must be a JSON object");
    if old_format(&doc_val) {
        let internal = parse(raw)?;
        let public = encode(internal)?;
        let doc: ConfigDocument = serde_json::from_value(public)?;
        doc.validate()?;
        return Ok(doc);
    }
    let doc: ConfigDocument = serde_json::from_value(doc_val)?;
    doc.validate()?;
    Ok(doc)
}

/// Parse a canonical or legacy JSON configuration into the internal runtime JSON shape.
pub fn parse(raw: &str) -> Result<Value> {
    let Unique(mut doc) = serde_json::from_str(raw)?;
    ensure!(doc.is_object(), "configuration must be a JSON object");
    if old_format(&doc) {
        // Existing files are read in their original shape. Never silently mix
        // old and new listener, worker or state settings.
        for &(public, internal) in FIELDS {
            if public != internal
                && doc
                    .pointer(&format!("/{}", public.replace('.', "/")))
                    .is_some()
            {
                bail!("cannot mix previous configuration keys with '{public}'");
            }
        }
        if let Some(studio) = doc["site"].get("studio") {
            ensure!(
                studio.get("max_agent_hop_depth").is_some(),
                "cannot mix legacy keys and site.studio"
            );
        }
        ensure!(
            doc.get("paths").is_none()
                && doc["worker"].get("sandbox").is_none()
                && doc["site"].get("worker_api").is_none()
                && doc["site"].get("blobs").is_none()
                && doc["site"].get("federation").is_none(),
            "cannot mix legacy and current configuration sections"
        );
        ensure!(
            doc["worker"].get("harnesses").is_none()
                && doc["site"].get("harness_permission_limits").is_none(),
            "cannot mix previous configuration keys and harness maps"
        );
        ensure!(
            doc["site"]["workers"].get("local_owners").is_none(),
            "site.workers.local_owners has been removed; configure resource approvals in the site"
        );
        // In the old format TCP was additive to the default Unix socket.
        if doc["site"]["http"].get("proxy_listen_addr").is_some()
            && doc["site"]["http"].get("enable_proxy_socket").is_none()
        {
            doc["site"]["http"]["enable_proxy_socket"] = true.into();
        }
        return Ok(doc);
    }

    let typed: ConfigDocument = serde_json::from_value(doc.clone())?;
    typed.validate()?;

    let mut out = json!({});
    if let Some(studio) = doc["site"].get("studio") {
        out["site"]["http"]["enable_proxy_socket"] =
            Value::Bool(studio.get("socket_path").is_some());
        if studio.is_null() {
            take(&mut doc, "site.studio");
        }
    }
    if doc["site"]
        .get("admin_socket_path")
        .is_some_and(Value::is_null)
    {
        take(&mut doc, "site.admin_socket_path");
        out["site"]["http"]["enable_admin_socket"] = false.into();
    }

    decode_harnesses(&mut doc, &mut out)?;
    translate(&mut doc, &mut out, false)?;
    leftovers(&doc, "")?;
    Ok(out)
}

fn encode_harnesses(input: &mut Value, out: &mut Value) -> Result<()> {
    if let Some(entries) = take(input, "site.workers.entries") {
        for e in entries.as_array().context("expected worker entries")? {
            let name = e["name"].as_str().context("missing worker name")?;
            let h = e["harness"].as_str().unwrap_or(name);
            validate_harness_name(h)?;
            ensure!(
                out["worker"]["harnesses"].get(h).is_none(),
                "duplicate harness '{h}'"
            );
            let mut opts = json!({});
            if name != h {
                opts["label"] = name.into()
            }
            if e["enabled"] != false {
                opts["managed"] = true.into()
            }
            for (old, new) in [
                ("wrapper", "adapter_binary"),
                ("harness_bin", "cli_binary"),
                ("env", "adapter_env"),
                ("default_agent_policy", "default_agent_policy"),
            ] {
                if let Some(v) = e.get(old) {
                    opts[new] = v.clone()
                }
            }
            if let Some(limit) = e.get("permission") {
                out["site"]["harness_permission_limits"][h] = limit.clone()
            }
            if opts != json!({}) || e.get("permission").is_none() {
                out["worker"]["harnesses"][h] = opts;
            }
        }
    }
    for name in ["codex", "agy", "omp", "claude"] {
        for (key, new) in [
            ("binary", "cli_binary"),
            ("approval_policy", "approval_policy"),
            ("sandbox", "cli_permission"),
            ("permission", "cli_permission"),
        ] {
            if let Some(v) = take(input, &format!("worker.{name}.{key}")) {
                let value = &mut out["worker"]["harnesses"][name][new];
                ensure!(
                    value.is_null() || *value == v,
                    "conflicting values for worker.harnesses.{name}.{new}"
                );
                *value = v;
            }
        }
    }
    if let Some(servers) = take(input, "worker.mcp.servers") {
        out["worker"]["harnesses"]["codex"]["mcp_servers"] = servers;
    }
    Ok(())
}

/// Convert settings loaded for editing, before runtime credentials or environment
/// overrides have been applied. Never drop an unrepresentable setting silently.
pub fn encode(mut input: Value) -> Result<Value> {
    let mut out = json!({});
    let tcp = input["site"]["http"].get("proxy_listen_addr").is_some();
    let socket = take(&mut input, "site.http.enable_proxy_socket")
        .and_then(|v| v.as_bool())
        .unwrap_or(!tcp);
    if !socket {
        take(&mut input, "site.http.proxy_socket");
        if !tcp {
            out["site"]["studio"] = Value::Null;
        }
    } else if tcp && input["site"]["http"].get("proxy_socket").is_none() {
        let runtime = input["site"]["runtime_dir"]
            .as_str()
            .context("explicit proxy socket path required with TCP")?;
        input["site"]["http"]["proxy_socket"] = format!("{runtime}/proxy/http.sock").into();
    }
    if take(&mut input, "site.http.enable_admin_socket") == Some(Value::Bool(false)) {
        take(&mut input, "site.http.admin_socket");
        out["site"]["admin_socket_path"] = Value::Null;
    }
    if let Some(require) = take(&mut input, "site.require_spiffe_peers") {
        ensure!(
            require == true,
            "disabling peer authentication is unsupported"
        );
    }
    ensure!(
        input["site"].get("features").is_none(),
        "site.features is now detected automatically. Review and remove legacy feature overrides before editing"
    );
    if input["site"]["storage"]["backend"] == "filesystem" {
        input["site"]["storage"]["backend"] = "fs".into();
    }
    ensure!(
        input["worker"].get("token").is_none(),
        "move worker.token to worker.token_file or a systemd credential before editing"
    );
    ensure!(
        input["site"]["storage"].get("access_key_id").is_none()
            && input["site"]["storage"].get("secret_access_key").is_none(),
        "move inline S3 credentials to runtime credentials before editing"
    );
    encode_harnesses(&mut input, &mut out)?;
    translate(&mut input, &mut out, true)?;
    leftovers(&input, "")?;
    let typed: ConfigDocument = serde_json::from_value(out)?;
    typed.validate()?;
    Ok(serde_json::to_value(typed)?)
}

// ---------------------------------------------------------------------------
// Generic schema-driven IR helpers backed by schemars::schema_for!(ConfigDocument)
// ---------------------------------------------------------------------------

/// A mutation operation applied to a [`ConfigDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOp {
    /// Set a dotted key to a value (coerced via the generated JSON Schema unless `raw_json` is true).
    Set {
        key: String,
        value: String,
        raw_json: bool,
    },
    /// Append an item to a list key (`+key=val`).
    ListAdd { key: String, value: String },
    /// Remove matching item(s) from a list key (`-key=val`).
    ListRemove { key: String, value: String },
    /// Remove a key and prune empty parent objects.
    Unset { key: String },
}

/// Documentation entry for a configuration key extracted from `schemars::schema_for!(ConfigDocument)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyDoc {
    /// Dotted key path (using `<name>` placeholders for dynamic map keys).
    pub key: String,
    /// Expected JSON type or enum variants.
    pub kind: String,
    /// Whether explicit `null` is accepted (disables the feature).
    pub nullable: bool,
    /// Rust doc comment extracted from the schema.
    pub description: String,
}

/// Parse an assignment expression (`key=val`, `+list.key=item`, `-list.key=item`) into a [`ConfigOp`].
pub fn parse_expr(expr: &str) -> Result<ConfigOp> {
    let Some((raw_key, value)) = expr.split_once('=') else {
        bail!("Invalid config expression '{expr}'; expected key=value, +key=value, or -key=value");
    };
    let (op_kind, key) = if let Some(rest) = raw_key.strip_prefix('+') {
        ("add", rest.trim())
    } else if let Some(rest) = raw_key.strip_prefix('-') {
        ("remove", rest.trim())
    } else {
        ("set", raw_key.trim())
    };
    ensure!(
        !key.is_empty() && key.split('.').all(|seg| !seg.is_empty()),
        "Invalid config key in '{expr}'"
    );
    Ok(match op_kind {
        "add" => ConfigOp::ListAdd {
            key: key.to_owned(),
            value: value.to_owned(),
        },
        "remove" => ConfigOp::ListRemove {
            key: key.to_owned(),
            value: value.to_owned(),
        },
        _ => ConfigOp::Set {
            key: key.to_owned(),
            value: value.to_owned(),
            raw_json: false,
        },
    })
}

fn root_schema_value() -> Value {
    serde_json::to_value(schemars::schema_for!(ConfigDocument))
        .expect("ConfigDocument schema serialization must succeed")
}

fn deref_schema<'a>(root: &'a Value, mut node: &'a Value) -> &'a Value {
    for _ in 0..16 {
        if let Some(ref_path) = node.get("$ref").and_then(Value::as_str)
            && let Some(ptr) = ref_path.strip_prefix('#')
            && let Some(target) = root.pointer(ptr)
        {
            node = target;
            continue;
        }
        break;
    }
    node
}

fn unwrap_nullable<'a>(root: &'a Value, raw: &'a Value) -> (&'a Value, bool) {
    let node = deref_schema(root, raw);
    if let Some(types) = node.get("type").and_then(Value::as_array) {
        let has_null = types.iter().any(|t| t.as_str() == Some("null"));
        return (node, has_null);
    }
    for kw in ["anyOf", "oneOf"] {
        if let Some(variants) = node.get(kw).and_then(Value::as_array) {
            let mut has_null = false;
            let mut non_null = Vec::new();
            for v in variants {
                let dv = deref_schema(root, v);
                if dv.get("type").and_then(Value::as_str) == Some("null") {
                    has_null = true;
                } else {
                    non_null.push(dv);
                }
            }
            if has_null && non_null.len() == 1 {
                return (deref_schema(root, non_null[0]), true);
            }
        }
    }
    (node, false)
}

fn schema_has_type(node: &Value, expected: &str) -> bool {
    match node.get("type") {
        Some(Value::String(s)) => s == expected,
        Some(Value::Array(arr)) => arr.iter().any(|t| t.as_str() == Some(expected)),
        _ => false,
    }
}

fn resolve_schema_at_path<'a>(
    root: &'a Value,
    segments: &[&str],
) -> Option<(&'a Value, bool)> {
    let mut current = root;
    let mut nullable = false;
    for seg in segments {
        let (node, _) = unwrap_nullable(root, current);
        if let Some(next) = node.get("properties").and_then(|p| p.get(*seg)) {
            let (dn, is_null) = unwrap_nullable(root, next);
            current = dn;
            nullable = is_null;
        } else if let Some(addl) = node.get("additionalProperties").filter(|v| v.is_object()) {
            let (dn, is_null) = unwrap_nullable(root, addl);
            current = dn;
            nullable = is_null;
        } else {
            return None;
        }
    }
    Some((current, nullable))
}

fn coerce_scalar(root: &Value, schema: &Value, nullable: bool, raw: &str) -> Result<Value> {
    let (node, inner_null) = unwrap_nullable(root, schema);
    let allow_null = nullable || inner_null;
    if raw == "null" && allow_null {
        return Ok(Value::Null);
    }
    if schema_has_type(node, "boolean") {
        return match raw.trim() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            other => bail!("Expected boolean ('true' or 'false'), got '{other}'"),
        };
    }
    if schema_has_type(node, "integer") {
        let n = raw
            .trim()
            .parse::<i64>()
            .with_context(|| format!("Expected integer, got '{raw}'"))?;
        return Ok(Value::Number(n.into()));
    }
    if schema_has_type(node, "number") {
        let f = raw
            .trim()
            .parse::<f64>()
            .with_context(|| format!("Expected number, got '{raw}'"))?;
        let n = serde_json::Number::from_f64(f)
            .with_context(|| format!("Invalid finite number '{raw}'"))?;
        return Ok(Value::Number(n));
    }
    if schema_has_type(node, "object")
        || node.get("properties").is_some()
        || node.get("additionalProperties").is_some_and(Value::is_object)
    {
        let parsed: Value = serde_json::from_str(raw)
            .with_context(|| format!("Expected JSON object, got '{raw}'"))?;
        ensure!(parsed.is_object(), "Expected JSON object, got '{raw}'");
        return Ok(parsed);
    }
    Ok(Value::String(raw.to_owned()))
}

fn coerce_value(
    root: &Value,
    schema_info: Option<(&Value, bool)>,
    raw: &str,
    raw_json: bool,
) -> Result<Value> {
    if raw_json {
        return serde_json::from_str(raw)
            .with_context(|| format!("Invalid JSON value '{raw}'"));
    }
    let Some((schema, nullable)) = schema_info else {
        // Unknown key path: pass through as string so ConfigDocument's deny_unknown_fields rejects it clearly.
        return Ok(Value::String(raw.to_owned()));
    };
    let (node, inner_null) = unwrap_nullable(root, schema);
    let allow_null = nullable || inner_null;
    if raw == "null" && allow_null {
        return Ok(Value::Null);
    }
    if schema_has_type(node, "array") {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') {
            let parsed: Value = serde_json::from_str(trimmed)
                .with_context(|| format!("Invalid JSON array '{raw}'"))?;
            ensure!(parsed.is_array(), "Expected JSON array, got '{raw}'");
            return Ok(parsed);
        }
        if trimmed.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let item_schema = node.get("items");
        let mut out = Vec::new();
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let val = match item_schema {
                Some(is) => coerce_scalar(root, is, false, part)?,
                None => Value::String(part.to_owned()),
            };
            out.push(val);
        }
        return Ok(Value::Array(out));
    }
    coerce_scalar(root, node, allow_null, raw)
}

fn set_at_path(root: &mut Value, segments: &[&str], value: Value) -> Result<()> {
    let Some((last, parents)) = segments.split_last() else {
        bail!("Config key must not be empty");
    };
    let mut cur = root;
    for seg in parents {
        if !cur.is_object() {
            bail!("Cannot traverse into non-object segment '{seg}'");
        }
        let obj = cur.as_object_mut().unwrap();
        let entry = obj
            .entry((*seg).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            bail!("Cannot set nested key under non-object field '{seg}'");
        }
        cur = entry;
    }
    let obj = cur
        .as_object_mut()
        .context("Target parent is not a JSON object")?;
    obj.insert((*last).to_owned(), value);
    Ok(())
}

fn unset_at_path(root: &mut Value, segments: &[&str]) -> bool {
    let Some((head, rest)) = segments.split_first() else {
        return false;
    };
    let Some(obj) = root.as_object_mut() else {
        return false;
    };
    if rest.is_empty() {
        return obj.remove(*head).is_some();
    }
    let Some(child) = obj.get_mut(*head) else {
        return false;
    };
    let removed = unset_at_path(child, rest);
    if child.as_object().is_some_and(Map::is_empty) {
        obj.remove(*head);
    }
    removed
}

fn get_at_path<'a>(root: &'a Value, segments: &[&str]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in segments {
        cur = cur.as_object()?.get(*seg)?;
    }
    Some(cur)
}

/// Retrieve the full document or a dotted key path from a [`ConfigDocument`].
pub fn get_value(doc: &ConfigDocument, key: Option<&str>) -> Result<Value> {
    let root = serde_json::to_value(doc)?;
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        return Ok(root);
    };
    let segments: Vec<&str> = key.split('.').collect();
    get_at_path(&root, &segments)
        .cloned()
        .with_context(|| format!("Configuration key '{key}' is not set"))
}

/// Apply a single schema-aware [`ConfigOp`] to a [`ConfigDocument`], round-tripping through
/// typed deserialization and [`ConfigDocument::validate`].
pub fn apply_mutation(doc: &ConfigDocument, op: ConfigOp) -> Result<ConfigDocument> {
    apply_mutations(doc, &[op])
}

/// Apply a batch of schema-aware [`ConfigOp`]s atomically to a [`ConfigDocument`], validating
/// once after all operations have been applied so interdependent fields can be set together.
pub fn apply_mutations(doc: &ConfigDocument, ops: &[ConfigOp]) -> Result<ConfigDocument> {
    let schema = root_schema_value();
    let mut root = serde_json::to_value(doc)?;
    for op in ops {
        match op {
            ConfigOp::Set {
                key,
                value,
                raw_json,
            } => {
                let segments: Vec<&str> = key.split('.').collect();
                ensure!(
                    !segments.is_empty() && segments.iter().all(|s| !s.is_empty()),
                    "Invalid config key '{key}'"
                );
                let info = resolve_schema_at_path(&schema, &segments);
                let coerced = coerce_value(&schema, info, value, *raw_json)
                    .with_context(|| format!("Invalid value for '{key}'"))?;
                set_at_path(&mut root, &segments, coerced)?;
            }
            ConfigOp::ListAdd { key, value } => {
                let segments: Vec<&str> = key.split('.').collect();
                let Some((field_schema, _)) = resolve_schema_at_path(&schema, &segments) else {
                    bail!("Unknown configuration key '{key}'");
                };
                let (node, _) = unwrap_nullable(&schema, field_schema);
                ensure!(
                    schema_has_type(node, "array"),
                    "Configuration key '{key}' is not a list"
                );
                let item_schema = node.get("items");
                let item = match item_schema {
                    Some(is) => coerce_scalar(&schema, is, false, value)
                        .with_context(|| format!("Invalid list item for '{key}'"))?,
                    None => Value::String(value.clone()),
                };
                let mut items = match get_at_path(&root, &segments) {
                    Some(Value::Array(arr)) => arr.clone(),
                    Some(_) => bail!("Configuration key '{key}' is not a list"),
                    None => Vec::new(),
                };
                if !items.contains(&item) {
                    items.push(item);
                }
                set_at_path(&mut root, &segments, Value::Array(items))?;
            }
            ConfigOp::ListRemove { key, value } => {
                let segments: Vec<&str> = key.split('.').collect();
                let Some((field_schema, _)) = resolve_schema_at_path(&schema, &segments) else {
                    bail!("Unknown configuration key '{key}'");
                };
                let (node, _) = unwrap_nullable(&schema, field_schema);
                ensure!(
                    schema_has_type(node, "array"),
                    "Configuration key '{key}' is not a list"
                );
                let item_schema = node.get("items");
                let item = match item_schema {
                    Some(is) => coerce_scalar(&schema, is, false, value)
                        .with_context(|| format!("Invalid list item for '{key}'"))?,
                    None => Value::String(value.clone()),
                };
                if let Some(Value::Array(arr)) = get_at_path(&root, &segments) {
                    let mut items = arr.clone();
                    items.retain(|existing| existing != &item);
                    if items.is_empty() {
                        unset_at_path(&mut root, &segments);
                    } else {
                        set_at_path(&mut root, &segments, Value::Array(items))?;
                    }
                }
            }
            ConfigOp::Unset { key } => {
                let segments: Vec<&str> = key.split('.').collect();
                ensure!(
                    !segments.is_empty() && segments.iter().all(|s| !s.is_empty()),
                    "Invalid config key '{key}'"
                );
                unset_at_path(&mut root, &segments);
            }
        }
    }
    let updated: ConfigDocument = serde_json::from_value(root)?;
    updated.validate()?;
    Ok(updated)
}

fn format_schema_kind(root: &Value, raw: &Value) -> String {
    let (node, _) = unwrap_nullable(root, raw);
    if let Some(variants) = node.get("enum").and_then(Value::as_array) {
        let names: Vec<String> = variants
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect();
        return format!("enum({})", names.join("|"));
    }
    if let Some(one_of) = node.get("oneOf").and_then(Value::as_array) {
        let mut names = Vec::new();
        for variant in one_of {
            let dv = deref_schema(root, variant);
            if let Some(c) = dv.get("const").and_then(Value::as_str) {
                names.push(c.to_owned());
            }
        }
        if !names.is_empty() {
            return format!("enum({})", names.join("|"));
        }
    }
    if schema_has_type(node, "array") {
        let item_kind = node
            .get("items")
            .map(|it| format_schema_kind(root, it))
            .unwrap_or_else(|| "any".to_owned());
        return format!("list<{item_kind}>");
    }
    if let Some(t) = node.get("type").and_then(Value::as_str) {
        return t.to_owned();
    }
    if let Some(arr) = node.get("type").and_then(Value::as_array) {
        let filtered: Vec<&str> = arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|t| *t != "null")
            .collect();
        if !filtered.is_empty() {
            return filtered.join("|");
        }
    }
    if node.get("properties").is_some()
        || node.get("additionalProperties").is_some_and(Value::is_object)
    {
        return "object".to_owned();
    }
    "any".to_owned()
}

fn collect_key_docs(
    root: &Value,
    node: &Value,
    prefix: &str,
    nullable: bool,
    outer_desc: Option<&str>,
    out: &mut Vec<KeyDoc>,
) {
    let (resolved, inner_null) = unwrap_nullable(root, node);
    let is_null = nullable || inner_null;
    let desc = outer_desc
        .or_else(|| resolved.get("description").and_then(Value::as_str))
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");

    let has_props = resolved
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let addl = resolved
        .get("additionalProperties")
        .filter(|v| v.is_object());

    if !prefix.is_empty() && (!has_props && addl.is_none() || is_null) {
        out.push(KeyDoc {
            key: prefix.to_owned(),
            kind: format_schema_kind(root, node),
            nullable: is_null,
            description: desc.clone(),
        });
    }

    if let Some(props) = resolved.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            let child_key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            let prop_desc = v.get("description").and_then(Value::as_str);
            collect_key_docs(root, v, &child_key, false, prop_desc, out);
        }
    }

    if let Some(addl_schema) = addl {
        let placeholder = if prefix.ends_with("harnesses")
            || prefix.ends_with("harness_permission_limits")
        {
            "<harness>"
        } else if prefix.ends_with("adapter_env") {
            "<KEY>"
        } else {
            "<name>"
        };
        let child_key = if prefix.is_empty() {
            placeholder.to_owned()
        } else {
            format!("{prefix}.{placeholder}")
        };
        collect_key_docs(root, addl_schema, &child_key, false, outer_desc, out);
    }

    if schema_has_type(resolved, "array")
        && let Some(items) = resolved.get("items")
    {
        let (item_node, _) = unwrap_nullable(root, items);
        if item_node.get("properties").is_some() {
            let child_prefix = format!("{prefix}[]");
            collect_key_docs(root, item_node, &child_prefix, false, None, out);
        }
    }
}

/// Extract dotted key paths, expected types/enum variants, nullability, and doc comments
/// directly from `schemars::schema_for!(ConfigDocument)`.
pub fn describe_keys(prefix: Option<&str>) -> Vec<KeyDoc> {
    let root = root_schema_value();
    let mut docs = Vec::new();
    collect_key_docs(&root, &root, "", false, None, &mut docs);
    docs.sort_by(|a, b| a.key.cmp(&b.key));
    docs.dedup_by(|a, b| a.key == b.key);
    let Some(filter) = prefix.map(str::trim).filter(|p| !p.is_empty()) else {
        return docs;
    };
    docs.into_iter()
        .filter(|d| d.key == filter || d.key.starts_with(filter))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_coercion_and_mutations_work() {
        let doc = parse_document(r#"{"site":{"id":"dev"}}"#).unwrap();

        // String field preserves leading zeros and boolean-looking strings
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.description".into(),
                value: "001".into(),
                raw_json: false,
            },
        )
        .unwrap();
        assert_eq!(get_value(&doc, Some("site.description")).unwrap(), json!("001"));

        // Integer coercion
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.max_agent_hop_depth".into(),
                value: "32".into(),
                raw_json: false,
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("site.max_agent_hop_depth")).unwrap(),
            json!(32)
        );

        // Reject out-of-range integer via validate()
        assert!(
            apply_mutation(
                &doc,
                ConfigOp::Set {
                    key: "site.max_agent_hop_depth".into(),
                    value: "999".into(),
                    raw_json: false,
                },
            )
            .is_err()
        );

        // Boolean coercion
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "worker.harnesses.codex.managed".into(),
                value: "true".into(),
                raw_json: false,
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("worker.harnesses.codex.managed")).unwrap(),
            json!(true)
        );

        // Tri-state nullable: null disables, unset restores default
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.studio".into(),
                value: "null".into(),
                raw_json: false,
            },
        )
        .unwrap();
        assert_eq!(doc.site.as_ref().unwrap().studio, Some(None));
        assert_eq!(get_value(&doc, Some("site.studio")).unwrap(), Value::Null);

        let doc = apply_mutation(
            &doc,
            ConfigOp::Unset {
                key: "site.studio".into(),
            },
        )
        .unwrap();
        assert_eq!(doc.site.as_ref().unwrap().studio, None);

        // List add / remove and non-array rejection
        let doc = apply_mutation(
            &doc,
            ConfigOp::ListAdd {
                key: "worker.sandbox.mask_paths".into(),
                value: "/run/spire".into(),
            },
        )
        .unwrap();
        let doc = apply_mutation(
            &doc,
            ConfigOp::ListAdd {
                key: "worker.sandbox.mask_paths".into(),
                value: "/etc/secret".into(),
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("worker.sandbox.mask_paths")).unwrap(),
            json!(["/run/spire", "/etc/secret"])
        );
        let doc = apply_mutation(
            &doc,
            ConfigOp::ListRemove {
                key: "worker.sandbox.mask_paths".into(),
                value: "/run/spire".into(),
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("worker.sandbox.mask_paths")).unwrap(),
            json!(["/etc/secret"])
        );
        assert!(
            apply_mutation(
                &doc,
                ConfigOp::ListAdd {
                    key: "site.id".into(),
                    value: "x".into(),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn describe_keys_extracts_docs_types_and_nullability() {
        let all = describe_keys(None);
        assert!(all.iter().any(|k| k.key == "site.id"));
        let studio = all.iter().find(|k| k.key == "site.studio").unwrap();
        assert!(studio.nullable, "site.studio should be nullable: {studio:?}");
        assert!(!studio.description.is_empty());

        let worker_keys = describe_keys(Some("worker.harnesses."));
        assert!(
            worker_keys
                .iter()
                .any(|k| k.key == "worker.harnesses.<harness>.managed" && k.kind == "boolean"),
            "missing managed key in {worker_keys:?}"
        );
        let perm = describe_keys(Some("site.max_worker_permission"));
        assert_eq!(perm.len(), 1);
        assert!(perm[0].kind.contains("workspace-write"), "{:?}", perm[0]);
    }
}
