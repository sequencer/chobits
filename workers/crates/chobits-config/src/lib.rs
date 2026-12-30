//! Shared JSON boundary for the site, console and independent worker executables.
//! Keep the operator-facing vocabulary here. The runtime structs and adapter
//! environment remain independent of file format changes.
use anyhow::{Context, Result, bail, ensure};
use ipnet::{IpNet, Ipv4Net};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use url::Url;

pub const DEFAULT_PERMISSION: &str = "workspace-write";

/// Both peers use a text Authorization header and trim the bearer credential.
pub fn check_worker_token(token: &str) -> Result<()> {
    ensure!(
        !token.is_empty()
            && token.trim() == token
            && token.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~')),
        "Invalid worker token for HTTP authorization"
    );
    Ok(())
}

/// Wildcard addresses are valid bind targets. Clients on this host dial loopback.
pub fn connect_target_for_bind_addr(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        other => other,
    };
    SocketAddr::new(ip, addr.port())
}

pub fn deserialize_nullable<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Chobits authorization tier for worker claims and agent commands.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Human-readable description of site capabilities for discovery (default: `""`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Absolute path to the site SQLite database file (default: `<state_dir>/site.db`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_path: Option<String>,
    /// Absolute path to the site secrets encryption key file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_key_file: Option<String>,
    /// Custom text for the signed-in Studio header (default: "Chobits Studio").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_banner: Option<String>,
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
    /// Studio authentication gateway. Omit for the default Unix socket, use null to disable, or specify one transport.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub auth_gateway: Option<Option<AuthGatewayConfig>>,
    /// Public static Studio SPA asset listener. Omit for the default Unix socket (or disabled when auth_gateway is disabled), use null to disable, or specify one transport.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub studio_static: Option<Option<StudioStaticConfig>>,
    /// Console control Unix socket path (default: `<runtime_dir>/admin.sock`). Set to `null` to disable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub admin_socket_path: Option<Option<String>>,
    /// Site-to-site federation peering settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federation: Option<FederationConfig>,
    /// Artifact blob storage settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blobs: Option<BlobsConfig>,
    /// Standalone Babylon artifact storage ingress, peer transfer, and internal mTLS settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babylon: Option<BabylonServiceConfig>,
    /// Optional Aigis workspace + preview service settings. Omit for defaults, set to `null` or `enabled: false` to disable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable"
    )]
    pub aigis: Option<Option<AigisServiceConfig>>,
    /// Loopback internal mTLS listener and PKI bundle settings for Core, Babylon, and Aigis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<InternalMtlsConfig>,
}

/// Standalone Babylon artifact storage settings (`site.babylon`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BabylonServiceConfig {
    /// IP:port bind address for Babylon client ingress (default: `127.0.0.1:8791`).
    #[serde(default, alias = "ingress_listen_addr", skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Allow binding `listen_addr` to a non-loopback address (default: `false`).
    #[serde(
        default,
        alias = "allow_non_loopback_ingress",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_non_loopback: Option<bool>,
    /// Public HTTP(S) origin advertised to Studio and workers (`babylonOrigin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    /// Optional IP:port bind address for Babylon peer mTLS blob transfers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_listen_addr: Option<String>,
    /// Optional HTTPS origin advertised to paired peers in `features.babylon_origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_origin: Option<String>,
    /// Loopback IP:port for internal Core <-> Babylon mTLS RPC (default: `127.0.0.1:8792`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_listen_addr: Option<String>,
    /// Optional exact Studio origin allowed for cross-origin CORS requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_origin: Option<String>,
}

/// Installed preview plugin declaration under `site.aigis.preview.plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePreviewPluginConfig {
    /// Absolute path to the operator-owned preview plugin directory.
    pub directory: String,
    /// Optional absolute path to extra tool binaries mounted inside the preview sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    /// Optional absolute path to static viewer assets mounted at `/assets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<String>,
}

/// Preview runtime and wildcard domain settings hosted on the unified Aigis ingress listener.
/// Legacy `listen_addr` and `port` fields are retired and rejected.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePreviewConfig {
    /// Wildcard DNS suffix for preview instances (e.g. `preview.example.org`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Exact HTTPS Studio origin permitted to launch and frame previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_origin: Option<String>,
    /// Installed operator-owned preview plugins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<WorkspacePreviewPluginConfig>>,
}

/// Standalone Aigis workspace + preview service settings (`site.aigis`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AigisServiceConfig {
    /// Enable or disable the Aigis service (default: `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// IP:port bind address for unified Aigis workspace + preview client ingress (default: `127.0.0.1:8793`).
    #[serde(default, alias = "ingress_listen_addr", skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Allow binding `listen_addr` to a non-loopback address (default: `false`).
    #[serde(
        default,
        alias = "allow_non_loopback_ingress",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_non_loopback: Option<bool>,
    /// Public HTTP(S) origin advertised to Studio (`aigisOrigin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    /// Loopback IP:port for internal Core <-> Aigis mTLS RPC (default: `127.0.0.1:8794`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_listen_addr: Option<String>,
    /// Absolute workspaces root directory override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Alias for absolute workspaces root directory override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces_dir: Option<String>,
    /// Maximum raw workspace upload size in bytes (default: `536870912`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_upload_bytes: Option<u64>,
    /// Optional exact Studio origin allowed for cross-origin CORS requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_origin: Option<String>,
    /// Optional preview gateway configuration sharing the Aigis ingress listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<WorkspacePreviewConfig>,
}

/// Loopback internal mTLS listener and credential paths (`site.internal`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InternalMtlsConfig {
    /// Loopback IP:port for Core's internal callback mTLS listener (default: `127.0.0.1:8790`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_listen_addr: Option<String>,
    /// Absolute path to the internal mTLS CA certificate PEM bundle.
    #[serde(default, alias = "ca_bundle", skip_serializing_if = "Option::is_none")]
    pub ca_cert_file: Option<String>,
    /// Absolute path to this service's internal mTLS leaf certificate PEM file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_file: Option<String>,
    /// Absolute path to this service's internal mTLS private key PEM file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_file: Option<String>,
    /// Per-service internal mTLS leaf certificate PEM path for Core (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_cert: Option<String>,
    /// Per-service internal mTLS private key PEM path for Core (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_key: Option<String>,
    /// Per-service internal mTLS leaf certificate PEM path for Babylon (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babylon_cert: Option<String>,
    /// Per-service internal mTLS private key PEM path for Babylon (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babylon_key: Option<String>,
    /// Per-service internal mTLS leaf certificate PEM path for Aigis (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aigis_cert: Option<String>,
    /// Per-service internal mTLS private key PEM path for Aigis (shared config files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aigis_key: Option<String>,
    /// Optional SPIFFE trust domain for local internal mTLS certificates (default: `chobits.local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_domain: Option<String>,
}

/// Worker and per-turn agent HTTP API listener settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerApiConfig {
    /// Absolute path to the server's worker API token file (defaults to `worker.token_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    /// IP:port bind address for the worker/agent HTTP listener (default: `127.0.0.1:8787`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Allow binding `listen_addr` to a non-loopback address (default: `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_non_loopback: Option<bool>,
}

/// How the authentication gateway forwards authenticated Studio requests.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthGatewayConfig {
    /// Absolute Unix socket path, mutually exclusive with TCP settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    /// IP:port for TCP requests from the authentication gateway. Requires trusted_ips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Immediate gateway IPs or CIDRs allowed to assert human identity over TCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_ips: Option<Vec<String>>,
}

/// Resolved listener for the human APIs behind the authentication gateway.
/// The editable document can be partial, but a running site always uses exactly one of these modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthGateway {
    Disabled,
    Unix {
        socket_path: PathBuf,
    },
    Tcp {
        listen_addr: SocketAddr,
        trusted_ips: Vec<IpNet>,
    },
}

/// Public static asset listener for the Studio SPA (`site.studio_static`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StudioStaticConfig {
    /// Absolute Unix socket path, mutually exclusive with TCP settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    /// IP:port for unauthenticated static Studio SPA assets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// Allow binding `listen_addr` to a non-loopback address (default: `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_non_loopback: Option<bool>,
}

/// Resolved listener for unauthenticated static Studio SPA assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StudioStatic {
    Disabled,
    Unix { socket_path: PathBuf },
    Tcp { listen_addr: SocketAddr },
}

impl StudioStaticConfig {
    pub fn resolve(&self) -> Result<StudioStatic> {
        match (
            &self.socket_path,
            &self.listen_addr,
            self.allow_non_loopback,
        ) {
            (Some(path), None, None) => {
                check_abs_path("site.studio_static.socket_path", path)?;
                Ok(StudioStatic::Unix {
                    socket_path: path.into(),
                })
            }
            (Some(_), _, _) => bail!(
                "site.studio_static.socket_path cannot be combined with listen_addr or allow_non_loopback"
            ),
            (None, Some(addr), allow_non_loopback) => {
                let bind = check_addr("site.studio_static.listen_addr", addr)?;
                ensure!(
                    bind.ip().is_loopback() || allow_non_loopback == Some(true),
                    "site.studio_static.listen_addr needs a loopback address or explicit allow_non_loopback"
                );
                Ok(StudioStatic::Tcp { listen_addr: bind })
            }
            _ => bail!("site.studio_static requires socket_path or listen_addr"),
        }
    }
}

pub fn parse_gateway_net(raw: &str) -> Result<IpNet> {
    let net = if raw.contains('/') {
        raw.parse::<IpNet>()
            .with_context(|| format!("Invalid CIDR in site.auth_gateway.trusted_ips: {raw}"))?
    } else {
        let ip = raw
            .parse::<IpAddr>()
            .with_context(|| format!("Invalid IP in site.auth_gateway.trusted_ips: {raw}"))?;
        IpNet::from(ip.to_canonical())
    };
    // Normalize IPv4-mapped subnets just as we normalize dual-stack TCP peers.
    if let IpNet::V6(v6) = net
        && let Some(ip) = v6.addr().to_ipv4_mapped()
        && v6.prefix_len() >= 96
    {
        return Ok(Ipv4Net::new(ip, v6.prefix_len() - 96)?.trunc().into());
    }
    Ok(net.trunc())
}

impl AuthGatewayConfig {
    pub fn resolve(&self) -> Result<AuthGateway> {
        match (&self.socket_path, &self.listen_addr, &self.trusted_ips) {
            (Some(path), None, None) => {
                check_abs_path("site.auth_gateway.socket_path", path)?;
                Ok(AuthGateway::Unix {
                    socket_path: path.into(),
                })
            }
            (Some(_), _, _) => bail!(
                "site.auth_gateway.socket_path cannot be combined with listen_addr or trusted_ips"
            ),
            (None, Some(addr), Some(peers)) if !peers.is_empty() => {
                check_unique_texts("site.auth_gateway.trusted_ips", peers)?;
                Ok(AuthGateway::Tcp {
                    listen_addr: check_addr("site.auth_gateway.listen_addr", addr)?,
                    trusted_ips: peers
                        .iter()
                        .map(|peer| parse_gateway_net(peer))
                        .collect::<Result<_>>()?,
                })
            }
            _ => bail!(
                "site.auth_gateway requires socket_path or both listen_addr and nonempty trusted_ips"
            ),
        }
    }
}

/// Federation peering settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FederationConfig {
    /// IP:port bind address for the SPIFFE mTLS peer listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    /// HTTPS origin advertised to remote peers (required with `listen_addr`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_url: Option<String>,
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

/// Filesystem directory overrides shared by site and worker roles.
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
    /// Optional filesystem settings for workers started with `--fs-isolate`.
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
    /// Executable for `--fs-isolate` (default: `bwrap` on PATH). Setting this alone does not enable isolation.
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
    /// Default Codex approval policy (`codex` harness only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    /// Retained for configuration compatibility. Does not restrict harness tools or file access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_permission: Option<Permission>,
    /// Underlying harness CLI binary name or path (e.g. `codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_binary: Option<String>,
    /// MCP server entries forwarded to Codex (`codex` harness only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<McpServerConfig>>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    /// Absolute path to the PEM private key file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    /// Absolute path to the PEM CA trust bundle file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle: Option<String>,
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

pub fn check_addr(name: &str, s: &str) -> Result<SocketAddr> {
    let addr = s
        .parse::<SocketAddr>()
        .with_context(|| format!("invalid value for {name}"))?;
    ensure!(addr.port() != 0, "invalid value for {name}");
    Ok(addr)
}

pub fn check_http_url(name: &str, s: &str) -> Result<()> {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    All,
    Server,
    Worker,
}

impl ConfigDocument {
    /// Validate every cross-field and value constraint on this configuration document.
    pub fn validate(&self) -> Result<()> {
        self.validate_for(Role::All)
    }

    /// Validate the site settings, allowing an incomplete worker section.
    pub fn validate_server(&self) -> Result<()> {
        self.validate_for(Role::Server)?;
        if let Some(Some(gateway)) = self.site.as_ref().and_then(|s| s.auth_gateway.as_ref()) {
            gateway.resolve()?;
        }
        if let Some(Some(studio_static)) = self.site.as_ref().and_then(|s| s.studio_static.as_ref())
        {
            studio_static.resolve()?;
        }
        Ok(())
    }

    fn validate_for(&self, role: Role) -> Result<()> {
        ensure!(
            self.site.is_some() || self.worker.is_some(),
            "expected a site or worker section"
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

        if role != Role::Worker
            && let Some(site) = &self.site
        {
            let id = site.id.as_deref().context("missing site.id")?;
            ensure!(
                !id.is_empty()
                    && id.len() <= 128
                    && id.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b"._-".contains(&b)),
                "invalid site.id"
            );
            if let Some(path) = site
                .worker_api
                .as_ref()
                .and_then(|api| api.token_file.as_deref())
            {
                check_abs_path("site.worker_api.token_file", path)?;
            }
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
            if let Some(api) = &site.worker_api
                && let Some(addr) = &api.listen_addr
            {
                let bind = check_addr("site.worker_api.listen_addr", addr)?;
                ensure!(
                    bind.ip().is_loopback() || api.allow_non_loopback == Some(true),
                    "site.worker_api.listen_addr needs a loopback address or explicit allow_non_loopback"
                );
            }
            if role == Role::All
                && let Some(Some(gateway)) = &site.auth_gateway
            {
                gateway.resolve()?;
            }
            if role == Role::All
                && let Some(Some(studio_static)) = &site.studio_static
            {
                studio_static.resolve()?;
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
                if let Some(peers) = &fed.auto_accept_peers {
                    check_unique_texts("site.federation.auto_accept_peers", peers)?;
                }
                ensure!(
                    fed.listen_addr.is_some()
                        && fed.advertised_url.as_deref().is_some_and(https_origin),
                    "site.federation requires listen_addr and an HTTPS advertised_url for peering"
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
            if let Some(babylon) = &site.babylon {
                if let Some(addr) = &babylon.listen_addr {
                    let bind = check_addr("site.babylon.listen_addr", addr)?;
                    ensure!(
                        bind.ip().is_loopback() || babylon.allow_non_loopback == Some(true),
                        "site.babylon.listen_addr needs a loopback address or explicit allow_non_loopback"
                    );
                }
                if let Some(origin) = &babylon.public_origin {
                    check_http_url("site.babylon.public_origin", origin)?;
                }
                if let Some(addr) = &babylon.peer_listen_addr {
                    check_addr("site.babylon.peer_listen_addr", addr)?;
                }
                if let Some(origin) = &babylon.peer_origin {
                    ensure!(
                        https_origin(origin),
                        "site.babylon.peer_origin must be a valid https:// origin without path, query, fragment, or credentials"
                    );
                }
                if let Some(addr) = &babylon.internal_listen_addr {
                    let bind = check_addr("site.babylon.internal_listen_addr", addr)?;
                    ensure!(
                        bind.ip().is_loopback(),
                        "site.babylon.internal_listen_addr must be a loopback address"
                    );
                }
                if let Some(origin) = &babylon.studio_origin {
                    check_http_url("site.babylon.studio_origin", origin)?;
                }
            }
            if let Some(Some(aigis)) = &site.aigis {
                if let Some(addr) = &aigis.listen_addr {
                    let bind = check_addr("site.aigis.listen_addr", addr)?;
                    ensure!(
                        bind.ip().is_loopback() || aigis.allow_non_loopback == Some(true),
                        "site.aigis.listen_addr needs a loopback address or explicit allow_non_loopback"
                    );
                }
                if let Some(origin) = &aigis.public_origin {
                    check_http_url("site.aigis.public_origin", origin)?;
                }
                if let Some(addr) = &aigis.internal_listen_addr {
                    let bind = check_addr("site.aigis.internal_listen_addr", addr)?;
                    ensure!(
                        bind.ip().is_loopback(),
                        "site.aigis.internal_listen_addr must be a loopback address"
                    );
                }
                if let Some(dir) = &aigis.dir {
                    check_abs_path("site.aigis.dir", dir)?;
                }
                if let Some(dir) = &aigis.workspaces_dir {
                    check_abs_path("site.aigis.workspaces_dir", dir)?;
                }
                if let (Some(a), Some(b)) = (&aigis.dir, &aigis.workspaces_dir) {
                    ensure!(
                        a == b,
                        "site.aigis.dir and site.aigis.workspaces_dir must not conflict"
                    );
                }
                if let Some(bytes) = aigis.max_upload_bytes {
                    ensure!(bytes > 0, "invalid value for site.aigis.max_upload_bytes");
                }
                if let Some(origin) = &aigis.studio_origin {
                    check_http_url("site.aigis.studio_origin", origin)?;
                }
                if let Some(prev) = &aigis.preview {
                    if let Some(domain) = &prev.domain {
                        ensure!(
                            !domain.is_empty()
                                && domain.split('.').all(|s| {
                                    !s.is_empty()
                                        && s.bytes().all(|b| {
                                            b.is_ascii_lowercase()
                                                || b.is_ascii_digit()
                                                || b == b'-'
                                        })
                                }),
                            "invalid value for site.aigis.preview.domain"
                        );
                    }
                    if let Some(origin) = &prev.studio_origin {
                        ensure!(
                            https_origin(origin),
                            "site.aigis.preview.studio_origin must be an HTTPS origin"
                        );
                        if let Some(domain) = &prev.domain
                            && let Ok(parsed) = Url::parse(origin)
                        {
                            let host = parsed.host_str().unwrap_or_default();
                            ensure!(
                                host != domain && !host.ends_with(&format!(".{domain}")),
                                "site.aigis.preview.studio_origin must be outside the preview domain suffix"
                            );
                        }
                    }
                    if let Some(plugins) = &prev.plugins {
                        for p in plugins {
                            check_abs_path("site.aigis.preview.plugins[].directory", &p.directory)?;
                            if let Some(bin) = &p.bin {
                                check_abs_path("site.aigis.preview.plugins[].bin", bin)?;
                            }
                            if let Some(assets) = &p.assets {
                                check_abs_path("site.aigis.preview.plugins[].assets", assets)?;
                            }
                        }
                    }
                }
            }
            if let Some(internal) = &site.internal {
                if let Some(addr) = &internal.core_listen_addr {
                    let bind = check_addr("site.internal.core_listen_addr", addr)?;
                    ensure!(
                        bind.ip().is_loopback(),
                        "site.internal.core_listen_addr must be a loopback address"
                    );
                }
                let mut has_leaf = false;
                for (cert_name, key_name, cert, key) in [
                    (
                        "cert_file",
                        "key_file",
                        &internal.cert_file,
                        &internal.key_file,
                    ),
                    (
                        "core_cert",
                        "core_key",
                        &internal.core_cert,
                        &internal.core_key,
                    ),
                    (
                        "babylon_cert",
                        "babylon_key",
                        &internal.babylon_cert,
                        &internal.babylon_key,
                    ),
                    (
                        "aigis_cert",
                        "aigis_key",
                        &internal.aigis_cert,
                        &internal.aigis_key,
                    ),
                ] {
                    match (cert, key) {
                        (None, None) => continue,
                        (Some(cert), Some(key)) => {
                            check_abs_path(&format!("site.internal.{cert_name}"), cert)?;
                            check_abs_path(&format!("site.internal.{key_name}"), key)?;
                            has_leaf = true;
                        }
                        _ => bail!("site.internal requires {cert_name} and {key_name} together"),
                    }
                }
                ensure!(
                    internal.ca_cert_file.is_some() == has_leaf,
                    "site.internal requires ca_cert_file and at least one certificate/key pair together"
                );
                if let Some(p) = &internal.ca_cert_file {
                    check_abs_path("site.internal.ca_cert_file", p)?;
                }
                if let Some(td) = &internal.trust_domain {
                    ensure!(
                        !td.is_empty()
                            && td.len() <= 255
                            && td.bytes().all(|b| {
                                matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_')
                            }),
                        "invalid value for site.internal.trust_domain"
                    );
                }
            }
        }

        // The server also uses worker.token_file unless it has its own credential.
        if let Some(path) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.token_file.as_deref())
            && (role != Role::Server
                || self
                    .site
                    .as_ref()
                    .and_then(|site| site.worker_api.as_ref())
                    .is_none_or(|api| api.token_file.is_none()))
        {
            check_abs_path("worker.token_file", path)?;
        }

        if role != Role::Server
            && let Some(worker) = &self.worker
        {
            if let Some(url) = &worker.api_url {
                check_http_url("worker.api_url", url)?;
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
                for h in harnesses.values() {
                    if let Some(v) = &h.cli_binary {
                        check_non_empty_text("cli_binary", v)?;
                    }
                    if let Some(servers) = &h.mcp_servers {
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
                        check_non_empty_text("approval_policy", policy)?;
                    }
                }
            }
        }

        if role != Role::Worker
            && let Some(spiffe) = &self.spiffe
        {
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
                check_abs_path(
                    "spiffe.tls_files.certificate",
                    files
                        .certificate
                        .as_deref()
                        .context("missing spiffe.tls_files.certificate")?,
                )?;
                check_abs_path(
                    "spiffe.tls_files.private_key",
                    files
                        .private_key
                        .as_deref()
                        .context("missing spiffe.tls_files.private_key")?,
                )?;
                check_abs_path(
                    "spiffe.tls_files.ca_bundle",
                    files
                        .ca_bundle
                        .as_deref()
                        .context("missing spiffe.tls_files.ca_bundle")?,
                )?;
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
    ("site.studio_banner", "site.studio_banner"),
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
    (
        "site.harness_permission_limits",
        "site.harness_permission_limits",
    ),
    ("site.worker_api.token_file", "site.http.token_file"),
    ("site.worker_api.listen_addr", "site.http.listen_addr"),
    (
        "site.worker_api.allow_non_loopback",
        "site.http.allow_non_loopback",
    ),
    ("site.auth_gateway", "site.auth_gateway"),
    ("site.studio_static", "site.studio_static"),
    ("site.admin_socket_path", "site.http.admin_socket"),
    ("site.federation.listen_addr", "site.http.peer_listen_addr"),
    ("site.federation.advertised_url", "site.http.public_url"),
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
    ("site.babylon", "site.babylon"),
    ("site.aigis", "site.aigis"),
    ("site.internal", "site.internal"),
    ("paths.state_dir", "site.state_dir"),
    ("paths.runtime_dir", "site.runtime_dir"),
    ("paths.workspaces_dir", "site.workspaces_dir"),
    (
        "worker.harnesses.codex.approval_policy",
        "worker.codex.approval_policy",
    ),
    ("worker.harnesses.codex.mcp_servers", "worker.mcp.servers"),
    ("worker.harnesses.codex.cli_binary", "worker.codex.binary"),
    (
        "worker.harnesses.codex.cli_permission",
        "worker.codex.sandbox",
    ),
    ("worker.harnesses.agy.cli_binary", "worker.agy.binary"),
    (
        "worker.harnesses.agy.cli_permission",
        "worker.agy.permission",
    ),
    ("worker.harnesses.omp.cli_binary", "worker.omp.binary"),
    (
        "worker.harnesses.omp.cli_permission",
        "worker.omp.permission",
    ),
    ("worker.harnesses.claude.cli_binary", "worker.claude.binary"),
    (
        "worker.harnesses.claude.cli_permission",
        "worker.claude.permission",
    ),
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
    if let Some((key, val)) = input.as_object().and_then(|map| map.iter().next()) {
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
                "studio_dist",
                "default_worker_permission",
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
            &["socket", "auto_accept_peers", "tls"],
        )
}

// Accept the former public spelling at the file boundary. Edits always use
// the current names. Never choose between two transports during migration.
fn migrate_studio(doc: &mut Value) -> Result<()> {
    if let Some(mut gateway) = doc
        .get_mut("site")
        .and_then(|site| site.as_object_mut())
        .and_then(|site| site.remove("studio"))
    {
        ensure!(
            doc["site"].get("auth_gateway").is_none(),
            "cannot mix site.studio and site.auth_gateway"
        );
        if let Some(peers) = take(&mut gateway, "trusted_proxies") {
            ensure!(
                gateway.get("trusted_ips").is_none(),
                "duplicate gateway trust settings"
            );
            gateway["trusted_ips"] = peers;
        }
        doc["site"]["auth_gateway"] = gateway;
    }
    Ok(())
}

fn migrate_legacy_http(doc: &mut Value) -> Result<()> {
    let tcp = take(doc, "site.http.proxy_listen_addr");
    let peers = take(doc, "site.http.trusted_proxies");
    let path = take(doc, "site.http.proxy_socket");
    let enabled = take(doc, "site.http.enable_proxy_socket")
        .map(serde_json::from_value::<bool>)
        .transpose()?
        .unwrap_or(true);
    if tcp.is_none() && peers.is_none() && path.is_none() && enabled {
        return Ok(());
    }
    ensure!(
        doc["site"].get("auth_gateway").is_none(),
        "cannot mix legacy proxy and auth_gateway settings"
    );
    ensure!(
        !enabled || tcp.is_none(),
        "legacy configuration enables both gateway transports. Choose a Unix socket or TCP in site.auth_gateway"
    );
    if let Some(addr) = tcp {
        doc["site"]["auth_gateway"]["listen_addr"] = addr;
        if let Some(peers) = peers {
            doc["site"]["auth_gateway"]["trusted_ips"] = peers;
        }
    } else {
        ensure!(
            peers.is_none(),
            "legacy trusted_proxies requires a TCP listener"
        );
        if !enabled {
            doc["site"]["auth_gateway"] = Value::Null;
        } else if let Some(path) = path {
            doc["site"]["auth_gateway"]["socket_path"] = path;
        }
    }
    Ok(())
}

/// Read an editable document without requiring complete role configurations.
pub fn parse_for_edit(raw: &str) -> Result<ConfigDocument> {
    let Unique(mut value) = serde_json::from_str(raw)?;
    ensure!(value.is_object(), "configuration must be a JSON object");
    if old_format(&value) {
        value = encode_document(parse(raw)?)?;
    } else {
        migrate_studio(&mut value)?;
    }
    structural_document(&value)
}

fn structural_document(value: &Value) -> Result<ConfigDocument> {
    let doc = ConfigDocument::deserialize(value)?;
    // Serde accepts positional arrays for structs and treats null as an omitted
    // Option. Neither should be silently rewritten when editing JSON.
    ensure!(
        serde_json::to_value(&doc)? == *value,
        "Expected JSON objects for settings and null only for site.auth_gateway, site.studio_static, site.admin_socket_path, or site.aigis"
    );
    if let Some(limits) = doc
        .site
        .as_ref()
        .and_then(|s| s.harness_permission_limits.as_ref())
    {
        for name in limits.keys() {
            validate_harness_name(name)?;
        }
    }
    if let Some(harnesses) = doc.worker.as_ref().and_then(|w| w.harnesses.as_ref()) {
        for (name, options) in harnesses {
            validate_harness_name(name)?;
            ensure!(
                matches!(name.as_str(), "codex" | "agy" | "omp" | "claude"),
                "unknown harness '{name}'"
            );
            if name != "codex" {
                ensure!(
                    options.mcp_servers.is_none(),
                    "unknown field worker.harnesses.{name}.mcp_servers"
                );
                ensure!(
                    options.approval_policy.is_none(),
                    "unknown field worker.harnesses.{name}.approval_policy"
                );
            }
        }
    }
    Ok(doc)
}

/// Read a complete document, validating all configured roles.
pub fn parse_document(raw: &str) -> Result<ConfigDocument> {
    let doc = parse_for_edit(raw)?;
    doc.validate()?;
    Ok(doc)
}

/// Parse into the internal runtime JSON shape and validate all configured roles.
pub fn parse(raw: &str) -> Result<Value> {
    parse_for(raw, Role::All)
}

/// Parse site inputs. Resolve the gateway after CLI and environment overrides.
pub fn parse_for_server(raw: &str) -> Result<Value> {
    parse_for(raw, Role::Server)
}

/// Parse the shared file and validate worker and shared path settings.
pub fn parse_for_worker(raw: &str) -> Result<Value> {
    parse_for(raw, Role::Worker)
}

fn parse_for(raw: &str, role: Role) -> Result<Value> {
    let Unique(mut doc) = serde_json::from_str(raw)?;
    ensure!(doc.is_object(), "configuration must be a JSON object");
    ensure!(
        doc["site"].get("workers").is_none(),
        "site.workers has been removed"
    );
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
        migrate_legacy_http(&mut doc)?;
        if role == Role::All
            && let Some(raw) = doc["site"].get("auth_gateway")
            && !raw.is_null()
        {
            AuthGatewayConfig::deserialize(raw)?.resolve()?;
        }
        return Ok(doc);
    }

    migrate_studio(&mut doc)?;
    let typed = structural_document(&doc)?;
    typed.validate_for(role)?;

    let mut out = json!({});
    if doc["site"]
        .get("admin_socket_path")
        .is_some_and(Value::is_null)
    {
        take(&mut doc, "site.admin_socket_path");
        out["site"]["http"]["enable_admin_socket"] = false.into();
    }

    translate(&mut doc, &mut out, false)?;
    leftovers(&doc, "")?;
    Ok(out)
}

/// Convert settings loaded for editing, before runtime credentials or environment
/// overrides have been applied. Never drop an unrepresentable setting silently.
pub fn encode(input: Value) -> Result<Value> {
    let doc = structural_document(&encode_document(input)?)?;
    doc.validate()?;
    Ok(serde_json::to_value(doc)?)
}

fn encode_document(mut input: Value) -> Result<Value> {
    let mut out = json!({});
    migrate_legacy_http(&mut input)?;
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
    translate(&mut input, &mut out, true)?;
    leftovers(&input, "")?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Generic schema-driven IR helpers backed by schemars::schema_for!(ConfigDocument)
// ---------------------------------------------------------------------------

/// A mutation operation applied to a [`ConfigDocument`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOp {
    /// Set a dotted key to a value coerced via the generated JSON Schema.
    Set { key: String, value: String },
    /// Append an item to a list key.
    ListAdd { key: String, value: String },
    /// Remove matching items from a list key.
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

fn resolve_schema_at_path<'a>(root: &'a Value, segments: &[&str]) -> Option<&'a Value> {
    let mut node = root;
    for seg in segments {
        let property = node
            .get("properties")
            .and_then(|p| p.get(*seg))
            .or_else(|| node.get("additionalProperties").filter(|v| v.is_object()))?;
        node = unwrap_nullable(root, property).0;
    }
    Some(node)
}

fn coerce_value(root: &Value, schema: &Value, raw: &str, nullable: bool) -> Result<Value> {
    let (node, _) = unwrap_nullable(root, schema);
    if raw == "null" && nullable {
        return Ok(Value::Null);
    }
    if schema_has_type(node, "boolean") {
        return Ok(Value::Bool(
            raw.trim().parse().context("Expected true or false")?,
        ));
    }
    if schema_has_type(node, "integer") {
        let n = raw
            .trim()
            .parse::<u64>()
            .context("Expected an unsigned integer")?;
        return Ok(n.into());
    }
    if schema_has_type(node, "object") || node.get("properties").is_some() {
        let Unique(parsed) = serde_json::from_str(raw).context("Expected a JSON object")?;
        ensure!(parsed.is_object(), "Expected a JSON object");
        return Ok(parsed);
    }
    if schema_has_type(node, "array") {
        if raw.trim().starts_with('[') {
            let Unique(parsed) = serde_json::from_str(raw).context("Expected a JSON array")?;
            return Ok(parsed);
        }
        let item = node.get("items").context("Missing list item schema")?;
        let items = raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| coerce_value(root, item, part, false))
            .collect::<Result<Vec<_>>>()?;
        return Ok(Value::Array(items));
    }
    Ok(Value::String(raw.to_owned()))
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
        if entry.is_null() {
            *entry = json!({});
        }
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
    if removed && child.as_object().is_some_and(Map::is_empty) {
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

/// Only these options distinguish an explicit null from an omitted value.
fn nullable_key(key: &str) -> bool {
    matches!(
        key,
        "site.auth_gateway" | "site.studio_static" | "site.admin_socket_path" | "site.aigis"
    )
}

fn key_schema<'a>(schema: &'a Value, segments: &[&str], key: &str) -> Result<&'a Value> {
    ensure!(
        segments.iter().all(|s| !s.is_empty()),
        "Invalid configuration key '{key}'"
    );
    match segments {
        ["site", "harness_permission_limits", name, ..] => validate_harness_name(name)?,
        ["worker", "harnesses", _, ..] => {
            ensure!(
                FIELDS.iter().any(|(field, _)| *field == key
                    || field
                        .strip_prefix(key)
                        .is_some_and(|tail| tail.starts_with('.'))),
                "Unknown configuration key '{key}'"
            );
        }
        _ => {}
    }
    resolve_schema_at_path(schema, segments)
        .with_context(|| format!("Unknown configuration key '{key}'"))
}

/// Retrieve the full document or a dotted key path from a [`ConfigDocument`].
pub fn get_value(doc: &ConfigDocument, key: Option<&str>) -> Result<Value> {
    let root = serde_json::to_value(doc)?;
    let Some(key) = key else {
        return Ok(root);
    };
    let segments: Vec<&str> = key.split('.').collect();
    key_schema(&root_schema_value(), &segments, key)?;
    get_at_path(&root, &segments)
        .cloned()
        .with_context(|| format!("Configuration key '{key}' is not set"))
}

/// Apply an edit without requiring a complete startup configuration.
pub fn apply_mutation(doc: &ConfigDocument, op: ConfigOp) -> Result<ConfigDocument> {
    apply_mutations(doc, &[op])
}

/// Apply structural checks before writing any part of the batch.
pub fn apply_mutations(doc: &ConfigDocument, ops: &[ConfigOp]) -> Result<ConfigDocument> {
    let schema = root_schema_value();
    let mut root = serde_json::to_value(doc)?;
    for op in ops {
        let key = match op {
            ConfigOp::Set { key, .. }
            | ConfigOp::ListAdd { key, .. }
            | ConfigOp::ListRemove { key, .. }
            | ConfigOp::Unset { key } => key,
        };
        let segments: Vec<&str> = key.split('.').collect();
        let node = key_schema(&schema, &segments, key)?;
        match op {
            ConfigOp::Set { value, .. } => {
                let coerced = coerce_value(&schema, node, value, nullable_key(key))
                    .with_context(|| format!("Invalid value for '{key}'"))?;
                set_at_path(&mut root, &segments, coerced)?;
            }
            ConfigOp::ListAdd { value, .. } | ConfigOp::ListRemove { value, .. } => {
                let item_schema = node
                    .get("items")
                    .with_context(|| format!("Configuration key '{key}' is not a list"))?;
                let item = coerce_value(&schema, item_schema, value, false)
                    .with_context(|| format!("Invalid list item for '{key}'"))?;
                let mut items = match get_at_path(&root, &segments) {
                    Some(Value::Array(arr)) => arr.clone(),
                    Some(_) => bail!("Configuration key '{key}' is not a list"),
                    None => Vec::new(),
                };
                if matches!(op, ConfigOp::ListAdd { .. }) {
                    if !items.contains(&item) {
                        items.push(item);
                    }
                } else {
                    // Removing a nonexistent object must still check its fields.
                    if item.is_object() {
                        let mut probe = json!({});
                        put(&mut probe, key, json!([&item]));
                        structural_document(&probe)?;
                    }
                    items.retain(|existing| existing != &item);
                    if items.is_empty() {
                        unset_at_path(&mut root, &segments);
                        continue;
                    }
                }
                set_at_path(&mut root, &segments, Value::Array(items))?;
            }
            ConfigOp::Unset { .. } => {
                unset_at_path(&mut root, &segments);
            }
        }
    }
    structural_document(&root)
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
        || node
            .get("additionalProperties")
            .is_some_and(Value::is_object)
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
            nullable: nullable_key(prefix),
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
        let placeholder =
            if prefix.ends_with("harnesses") || prefix.ends_with("harness_permission_limits") {
                "<harness>"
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
    fn site_accepts_separate_internal_tls_identities() {
        let mut doc = serde_json::json!({
            "site": {
                "id": "example",
                "aigis": { "listen_addr": "127.0.0.1:8790" },
                "babylon": { "listen_addr": "127.0.0.1:8791" },
                "internal": {
                    "ca_cert_file": "/ca.pem",
                    "core_cert": "/core.crt", "core_key": "/core.key",
                    "aigis_cert": "/aigis.crt", "aigis_key": "/aigis.key",
                    "babylon_cert": "/babylon.crt", "babylon_key": "/babylon.key"
                }
            }
        });
        parse_for_server(&doc.to_string()).unwrap();
        for field in ["ca_cert_file", "core_cert", "aigis_key", "babylon_cert"] {
            let mut incomplete = doc.clone();
            incomplete["site"]["internal"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(
                parse_for_server(&incomplete.to_string()).is_err(),
                "{field}"
            );
        }
        doc["site"]["internal"]["babylon_key"] = serde_json::json!("relative");
        assert!(parse_for_server(&doc.to_string()).is_err());
        doc["site"]["internal"] = serde_json::json!({
            "ca_cert_file": "/ca.pem", "cert_file": "/leaf.crt", "key_file": "/leaf.key"
        });
        parse_for_server(&doc.to_string()).unwrap();
    }

    #[test]
    fn shared_files_check_shape_globally_and_readiness_per_process() {
        let partial_site = r#"{"site":{"auth_gateway":{"listen_addr":"127.0.0.1:8080"}},"worker":{"max_concurrency":2}}"#;
        assert_eq!(
            parse_for_worker(partial_site).unwrap()["worker"]["max_concurrency"],
            2
        );
        assert!(parse_for_server(partial_site).is_err());

        let partial_worker = r#"{"site":{"id":"dev"},"worker":{"max_concurrency":0}}"#;
        assert!(parse_for_worker(partial_worker).is_err());
        assert_eq!(
            parse_for_server(partial_worker).unwrap()["site"]["id"],
            "dev"
        );
        assert!(
            parse_for_server(r#"{"site":{"id":"dev"},"worker":{"token_file":"relative"}}"#)
                .is_err()
        );

        for invalid in [
            r#"{"site":{"id":"dev","auth_gateway":["/tmp/a.sock"]}}"#,
            r#"{"site":{"id":"dev","max_agent_hop_depth":null}}"#,
            r#"{"site":{"id":"dev","harness_permission_limits":{"a":"bad"}}}"#,
            r#"{"site":{"id":"dev","id":"other"}}"#,
            r#"{"site":{"id":"dev","workers":{"entries":[]}}}"#,
            r#"{"site":{"id":"dev"},"worker":{"harnesses":{"codex":{"managed":true}}}}"#,
            r#"{"site":{"id":"dev"},"worker":{"max_concurrency":false}}"#,
        ] {
            assert!(
                parse_for_edit(invalid).is_err(),
                "editor accepted {invalid}"
            );
            assert!(
                parse_for_server(invalid).is_err(),
                "server accepted {invalid}"
            );
            assert!(
                parse_for_worker(invalid).is_err(),
                "worker accepted {invalid}"
            );
        }
    }

    #[test]
    fn tls_paths_can_be_edited_individually() {
        let doc = parse_for_edit(
            r#"{"site":{"id":"demo"},"spiffe":{"tls_files":{"certificate":"/cert"}}}"#,
        )
        .unwrap();
        assert!(doc.validate_server().is_err());
        let updated = apply_mutations(
            &doc,
            &[
                ConfigOp::Set {
                    key: "spiffe.tls_files.private_key".into(),
                    value: "/key".into(),
                },
                ConfigOp::Set {
                    key: "spiffe.tls_files.ca_bundle".into(),
                    value: "/ca".into(),
                },
            ],
        )
        .unwrap();
        updated.validate_server().unwrap();
    }

    #[test]
    fn federation_configuration_never_initiates_pairing() {
        for source in [
            r#"{"site":{"federation":{"bootstrap_peers":["https://other.example.org"]}}}"#,
            r#"{"spiffe":{"peers":["https://other.example.org"]}}"#,
        ] {
            assert!(parse_for_server(source).is_err());
        }
        assert!(describe_keys(Some("site.federation.bootstrap_peers")).is_empty());
    }

    #[test]
    fn schema_coercion_and_mutations_work() {
        let doc = parse_document(r#"{"site":{"id":"dev"}}"#).unwrap();

        // String field preserves leading zeros and boolean-looking strings
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.description".into(),
                value: "001".into(),
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("site.description")).unwrap(),
            json!("001")
        );

        // Integer coercion
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.max_agent_hop_depth".into(),
                value: "32".into(),
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("site.max_agent_hop_depth")).unwrap(),
            json!(32)
        );

        // Range constraints are deferred until startup.
        let out_of_range = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.max_agent_hop_depth".into(),
                value: "999".into(),
            },
        )
        .unwrap();
        assert!(out_of_range.validate().is_err());
        assert!(
            apply_mutation(
                &doc,
                ConfigOp::Set {
                    key: "site.max_agent_hop_depth".into(),
                    value: "bad".into(),
                },
            )
            .is_err()
        );

        // Boolean coercion
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.worker_api.allow_non_loopback".into(),
                value: "true".into(),
            },
        )
        .unwrap();
        assert_eq!(
            get_value(&doc, Some("site.worker_api.allow_non_loopback")).unwrap(),
            json!(true)
        );

        // Tri-state nullable: null disables, unset restores default
        let doc = apply_mutation(
            &doc,
            ConfigOp::Set {
                key: "site.auth_gateway".into(),
                value: "null".into(),
            },
        )
        .unwrap();
        assert_eq!(doc.site.as_ref().unwrap().auth_gateway, Some(None));
        assert_eq!(
            get_value(&doc, Some("site.auth_gateway")).unwrap(),
            Value::Null
        );

        let doc = apply_mutation(
            &doc,
            ConfigOp::Unset {
                key: "site.auth_gateway".into(),
            },
        )
        .unwrap();
        assert_eq!(doc.site.as_ref().unwrap().auth_gateway, None);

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
        let studio = all.iter().find(|k| k.key == "site.auth_gateway").unwrap();
        assert!(
            studio.nullable,
            "site.auth_gateway should be nullable: {studio:?}"
        );
        assert!(!studio.description.is_empty());

        let worker_keys = describe_keys(Some("worker.harnesses."));
        assert!(
            worker_keys
                .iter()
                .any(|k| k.key == "worker.harnesses.<harness>.cli_binary" && k.kind == "string"),
            "missing cli_binary key in {worker_keys:?}"
        );
        let perm = describe_keys(Some("site.max_worker_permission"));
        assert_eq!(perm.len(), 1);
        assert!(perm[0].kind.contains("workspace-write"), "{:?}", perm[0]);
    }
}
