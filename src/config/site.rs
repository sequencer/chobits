use super::{Settings, TextSetting, detect_site_features};
use crate::federation::blobs::BlobStorageConfig;
use crate::federation::types::{SiteFeatures, normalize_permission};
use anyhow::{Context, Result};
use chobits_config::AuthGateway;
use ipnet::IpNet;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// Compare only the immediate TCP peer, including dual-stack listener addresses.
pub fn is_trusted_gateway_peer(trusted: &[IpNet], peer: IpAddr) -> bool {
    let peer = peer.to_canonical();
    trusted.iter().any(|net| net.contains(&peer))
}

fn socket_addrs_collide(a: SocketAddr, b: SocketAddr) -> bool {
    if a.port() == 0 || b.port() == 0 || a.port() != b.port() {
        return false;
    }
    let ip_a = a.ip().to_canonical();
    let ip_b = b.ip().to_canonical();
    ip_a == ip_b || ip_a.is_unspecified() || ip_b.is_unspecified()
}

pub struct SiteSettings {
    pub listen_addr: SocketAddr,
    pub auth_gateway: AuthGateway,
    pub admin_socket: PathBuf,
    pub enable_admin_socket: bool,
    pub peer_listen_addr: Option<SocketAddr>,
    pub max_body_bytes: usize,
    pub max_blob_bytes: u64,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub workspaces_dir: PathBuf,
    pub secrets_key_file: Option<PathBuf>,
    pub storage: BlobStorageConfig,
    pub studio_dist: Option<PathBuf>,
    pub harness_permission_limits: BTreeMap<String, String>,
    pub default_worker_permission: Option<String>,
    pub worker_token: Option<String>,
    pub site_id: String,
    pub allow_loopback_peers: bool,
    pub max_agent_hop_depth: u32,
    pub description: String,
    pub features: SiteFeatures,
    pub auto_accept_peers: Vec<String>,
    pub endpoint: Option<String>,
    pub(crate) database_url: String,
    pub(crate) directory_url: Option<String>,
    pub(crate) require_peers: bool,
    pub(crate) directory_path: Option<String>,
}

impl SiteSettings {
    /// Directory holding site-local credentials (`site-ml-dsa-44.key`).
    pub fn credentials_dir(&self) -> PathBuf {
        self.state_dir.join("credentials")
    }

    pub fn validate_worker_token(&self) -> Result<()> {
        let token = self.worker_token.as_deref().context(
            "Worker token required: supply site.worker_api.token_file, worker.token_file, systemd worker-token, CHOBITS_WORKER_TOKEN_FILE or CHOBITS_WORKER_TOKEN"
        )?;
        chobits_config::check_worker_token(token)
    }
}

fn validate_site_id(site_id: &str) -> Result<()> {
    anyhow::ensure!(
        !site_id.is_empty()
            && site_id.len() <= 128
            && site_id
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')),
        "Invalid site_id '{site_id}': must be 1..=128 lowercase ASCII [a-z0-9._-]"
    );
    Ok(())
}

impl Settings {
    pub(super) fn worker_token_file(&self) -> Option<&std::path::Path> {
        self.site
            .http
            .token_file
            .as_deref()
            .or(self.worker.token_file.as_deref())
    }

    fn site_paths(&self) -> (PathBuf, PathBuf) {
        let state_dir: PathBuf = self
            .site
            .state_dir
            .clone()
            .unwrap_or_else(|| "/var/lib/chobits".into());
        let runtime_dir: PathBuf = self
            .site
            .runtime_dir
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| state_dir.join("run"));
        (state_dir, runtime_dir)
    }

    pub(crate) fn admin_socket_path(&self) -> PathBuf {
        self.site
            .http
            .admin_socket
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| self.site_paths().1.join("admin.sock"))
    }

    /// Offline provisioning must not require the running service's worker credentials.
    pub(crate) fn site_database(&self) -> Result<(String, String)> {
        let site_id = self
            .site
            .id
            .trimmed()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "site.id is required. Run `chobits config init --site-id <DOMAIN>`"
                )
            })?
            .to_owned();
        validate_site_id(&site_id)?;

        let database_url = self
            .site
            .database_url
            .trimmed_string()
            .unwrap_or_else(|| self.site_paths().0.join("site.db").to_string_lossy().into_owned());
        Ok((site_id, database_url))
    }

    pub fn site(&self) -> Result<SiteSettings> {
        let listen_addr = self
            .site
            .http
            .listen_addr
            .addr("127.0.0.1:8787", "CHOBITS_LISTEN_ADDR")?;
        anyhow::ensure!(
            listen_addr.ip().is_loopback() || self.site.http.allow_non_loopback.unwrap_or(false),
            "site.worker_api.listen_addr must be loopback unless site.worker_api.allow_non_loopback is true"
        );
        let peer_listen_addr = self
            .site
            .http
            .peer_listen_addr
            .trimmed()
            .map(|raw| {
                raw.parse::<SocketAddr>()
                    .with_context(|| "CHOBITS_PEER_LISTEN_ADDR must be an IP address and port")
            })
            .transpose()?;
        if let Some(peer) = peer_listen_addr {
            anyhow::ensure!(
                !socket_addrs_collide(peer, listen_addr),
                "site.federation.listen_addr collides with site.worker_api.listen_addr"
            );
        }
        let enable_admin_socket = self.site.http.enable_admin_socket.unwrap_or(true);
        let (state_dir, runtime_dir) = self.site_paths();
        let auth_gateway = match &self.site.auth_gateway {
            None => AuthGateway::Unix {
                socket_path: runtime_dir.join("proxy/http.sock"),
            },
            Some(None) => AuthGateway::Disabled,
            Some(Some(config)) => config.resolve()?,
        };
        if let AuthGateway::Tcp {
            listen_addr: addr, ..
        } = &auth_gateway
        {
            anyhow::ensure!(
                !socket_addrs_collide(*addr, listen_addr),
                "site.auth_gateway.listen_addr ({addr}) collides with site.worker_api.listen_addr ({listen_addr})"
            );
            if let Some(peer) = peer_listen_addr {
                anyhow::ensure!(
                    !socket_addrs_collide(*addr, peer),
                    "site.auth_gateway.listen_addr ({addr}) collides with site.federation.listen_addr ({peer})"
                );
            }
        }
        let admin_socket = self.admin_socket_path();
        anyhow::ensure!(
            !matches!(&auth_gateway, AuthGateway::Unix { socket_path } if enable_admin_socket && *socket_path == admin_socket),
            "site.admin_socket_path must differ from site.auth_gateway.socket_path"
        );
        let workspaces_dir: PathBuf = self
            .site
            .workspaces_dir
            .clone()
            .unwrap_or_else(|| state_dir.join("workspaces"));
        let (site_id, database_url) = self.site_database()?;
        let storage_backend = self
            .site
            .storage
            .backend
            .trimmed()
            .unwrap_or("fs")
            .to_ascii_lowercase();
        let storage = match storage_backend.as_str() {
            "fs" | "filesystem" => BlobStorageConfig::Fs {
                root: self
                    .site
                    .storage
                    .root
                    .clone()
                    .unwrap_or_else(|| state_dir.join("blobs")),
            },
            "s3" => {
                let bucket = self
                    .site
                    .storage
                    .bucket
                    .trimmed_string()
                    .ok_or_else(|| {
                        anyhow::anyhow!("site.blobs.bucket is required for S3 backend")
                    })?;
                BlobStorageConfig::S3 {
                    bucket,
                    root: self.site.storage.prefix.trimmed_string(),
                    region: self.site.storage.region.trimmed_string(),
                    endpoint: self.site.storage.endpoint.trimmed_string(),
                    access_key_id: self.site.storage.access_key_id.trimmed_string(),
                    secret_access_key: self.site.storage.secret_access_key.trimmed_string(),
                    disable_config_load: false,
                }
            }
            "memory" => BlobStorageConfig::Memory,
            other => {
                anyhow::bail!(
                    "Unsupported site.blobs.backend '{other}' (expected 'fs', 's3', or 'memory')"
                )
            }
        };

        for (harness, permission) in &self.site.harness_permission_limits {
            normalize_permission(permission)
                .with_context(|| format!("Invalid site.harness_permission_limits.{harness}"))?;
        }

        let allow_loopback_peers = self.site.allow_loopback_peers.unwrap_or(false);
        let max_agent_hop_depth = self.site.studio.max_agent_hop_depth.unwrap_or(16);
        anyhow::ensure!(
            (1..=256).contains(&max_agent_hop_depth),
            "max_agent_hop_depth must be within 1..=256 (got {max_agent_hop_depth})"
        );

        let default_worker_permission = self.site.default_worker_permission.trimmed_string();
        if let Some(ref perm) = default_worker_permission {
            normalize_permission(perm)
                .map_err(|e| anyhow::anyhow!("Invalid site.max_worker_permission: {e}"))?;
        }

        // Explicit token_file takes precedence over any inline config-file worker.token.
        let worker_token = if let Some(token_file) = self.worker_token_file()
            && !token_file.as_os_str().is_empty()
        {
            let raw = std::fs::read_to_string(token_file)
                .with_context(|| format!("Reading worker token file {}", token_file.display()))?;
            let trimmed = raw.trim();
            anyhow::ensure!(
                !trimmed.is_empty(),
                "Worker token file {} is empty",
                token_file.display()
            );
            Some(trimmed.to_owned())
        } else {
            self.worker.token.clone()
        };

        let auto_accept_peers = self.spiffe.auto_accept_peers.clone().unwrap_or_default();

        let detected_features = detect_site_features();
        let features = match &self.site.features {
            Some(overrides) => detected_features.merge_overrides(overrides),
            None => detected_features,
        };
        Ok(SiteSettings {
            listen_addr,
            auth_gateway,
            admin_socket,
            enable_admin_socket,
            peer_listen_addr,
            max_body_bytes: self.site.http.max_body_bytes.unwrap_or(16 * 1024 * 1024),
            max_blob_bytes: self
                .site
                .storage
                .max_blob_bytes
                .unwrap_or(crate::federation::blobs::DEFAULT_MAX_BLOB_BYTES),
            state_dir,
            runtime_dir,
            workspaces_dir,
            secrets_key_file: self
                .site
                .secrets_key_file
                .clone()
                .filter(|p| !p.as_os_str().is_empty()),
            storage,
            studio_dist: self.site.studio_dist.clone(),
            harness_permission_limits: self.site.harness_permission_limits.clone(),
            default_worker_permission,
            worker_token,
            site_id,
            allow_loopback_peers,
            max_agent_hop_depth,
            description: self.site.description.trimmed_string().unwrap_or_default(),
            features,
            auto_accept_peers,
            endpoint: self.site.http.public_url.clone(),
            database_url,
            directory_url: self.site.directory_url.clone(),
            require_peers: self.site.require_spiffe_peers.unwrap_or(true),
            directory_path: self.site.directory_spiffe_path.trimmed_string(),
        })
    }
}
