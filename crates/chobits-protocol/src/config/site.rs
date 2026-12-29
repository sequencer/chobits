use super::{Settings, TextSetting, detect_site_features};
use crate::blobs::BlobStorageConfig;
use crate::types::{SiteFeatures, normalize_permission};
use anyhow::{Context, Result};
use chobits_config::{AuthGateway, WorkspacePreviewConfig};
use ipnet::IpNet;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// Resolved Share Server runtime settings (`site.share`).
#[derive(Debug, Clone)]
pub struct ResolvedShareSettings {
    pub listen_addr: SocketAddr,
    pub public_origin: Option<String>,
    pub peer_listen_addr: Option<SocketAddr>,
    pub peer_origin: Option<String>,
    pub internal_listen_addr: SocketAddr,
    pub studio_origin: Option<String>,
}

/// Resolved Workspace + Preview runtime settings (`site.workspace`).
#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceSettings {
    pub enabled: bool,
    pub listen_addr: SocketAddr,
    pub public_origin: Option<String>,
    pub internal_listen_addr: SocketAddr,
    pub workspaces_dir: PathBuf,
    pub max_upload_bytes: u64,
    pub studio_origin: Option<String>,
    pub preview: Option<WorkspacePreviewConfig>,
}

/// Resolved internal loopback mTLS settings (`site.internal`).
#[derive(Debug, Clone)]
pub struct ResolvedInternalSettings {
    pub core_listen_addr: SocketAddr,
    pub ca_cert_file: Option<PathBuf>,
    pub cert_file: Option<PathBuf>,
    pub key_file: Option<PathBuf>,
    pub core_cert: Option<PathBuf>,
    pub core_key: Option<PathBuf>,
    pub share_cert: Option<PathBuf>,
    pub share_key: Option<PathBuf>,
    pub workspace_cert: Option<PathBuf>,
    pub workspace_key: Option<PathBuf>,
    pub trust_domain: Option<String>,
}

impl ResolvedInternalSettings {
    pub fn cert_and_key_for(
        &self,
        service: &str,
    ) -> (Option<&std::path::Path>, Option<&std::path::Path>) {
        match service {
            "core" => (
                self.core_cert.as_deref().or(self.cert_file.as_deref()),
                self.core_key.as_deref().or(self.key_file.as_deref()),
            ),
            "share" => (
                self.share_cert.as_deref().or(self.cert_file.as_deref()),
                self.share_key.as_deref().or(self.key_file.as_deref()),
            ),
            "workspace" => (
                self.workspace_cert.as_deref().or(self.cert_file.as_deref()),
                self.workspace_key.as_deref().or(self.key_file.as_deref()),
            ),
            _ => (self.cert_file.as_deref(), self.key_file.as_deref()),
        }
    }
}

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

/// Aigis has no access to resolved worker credentials, database settings or storage.
pub struct WorkspaceSiteSettings {
    pub site_id: String,
    pub state_dir: PathBuf,
    pub internal: ResolvedInternalSettings,
    pub workspace: ResolvedWorkspaceSettings,
}

/// Babylon needs only the preview suffix for browser origin checks.
pub struct ShareSiteSettings {
    pub site_id: String,
    pub state_dir: PathBuf,
    pub internal: ResolvedInternalSettings,
    pub share: ResolvedShareSettings,
    pub storage: BlobStorageConfig,
    pub max_blob_bytes: u64,
    pub preview_domain: Option<String>,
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
    pub database_url: String,
    pub directory_url: Option<String>,
    pub require_peers: bool,
    pub directory_path: Option<String>,
    pub share: ResolvedShareSettings,
    pub workspace: ResolvedWorkspaceSettings,
    pub internal: ResolvedInternalSettings,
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

    pub fn admin_socket_enabled(&self) -> bool {
        self.site.http.enable_admin_socket.unwrap_or(true)
    }

    pub fn admin_socket_path(&self) -> PathBuf {
        self.site
            .http
            .admin_socket
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| self.site_paths().1.join("admin.sock"))
    }

    fn site_id(&self) -> Result<String> {
        let site_id = self
            .site
            .id
            .trimmed()
            .ok_or_else(|| {
                anyhow::anyhow!("site.id is required. Run `chobits config init --site-id <DOMAIN>`")
            })?
            .to_owned();
        validate_site_id(&site_id)?;
        Ok(site_id)
    }

    /// Offline provisioning must not require the running service's worker credentials.
    pub fn site_database(&self) -> Result<(String, String)> {
        let site_id = self.site_id()?;
        let database_url = self.site.database_url.trimmed_string().unwrap_or_else(|| {
            self.site_paths()
                .0
                .join("site.db")
                .to_string_lossy()
                .into_owned()
        });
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
        let enable_admin_socket = self.admin_socket_enabled();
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
        let (site_id, database_url) = self.site_database()?;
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

        let share = self.share_settings()?;
        let workspace = self.workspace_settings(&state_dir)?;
        let internal = self.internal_settings()?;
        Ok(SiteSettings {
            listen_addr,
            auth_gateway,
            admin_socket,
            enable_admin_socket,
            peer_listen_addr,
            max_body_bytes: self.site.http.max_body_bytes.unwrap_or(16 * 1024 * 1024),
            max_blob_bytes: self.max_blob_bytes(),
            state_dir,
            runtime_dir,
            workspaces_dir: workspace.workspaces_dir.clone(),
            secrets_key_file: self
                .site
                .secrets_key_file
                .clone()
                .filter(|p| !p.as_os_str().is_empty()),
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
            share,
            workspace,
            internal,
        })
    }

    pub fn apply_workspace_overrides(
        &mut self,
        listen: Option<String>,
        internal: Option<String>,
        dir: Option<PathBuf>,
    ) {
        if let Some(ws) = self
            .site
            .workspace
            .get_or_insert_with(|| Some(Default::default()))
        {
            if let Some(addr) = listen {
                ws.listen_addr = Some(addr);
            }
            if let Some(addr) = internal {
                ws.internal_listen_addr = Some(addr);
            }
            if let Some(dir) = dir {
                self.site.workspaces_dir = Some(dir);
                ws.dir = None;
                ws.workspaces_dir = None;
            }
        }
    }

    pub fn apply_share_overrides(
        &mut self,
        listen: Option<String>,
        internal: Option<String>,
        peer: Option<String>,
    ) {
        let share = self.site.share.get_or_insert_with(Default::default);
        if let Some(addr) = listen {
            share.listen_addr = Some(addr);
        }
        if let Some(addr) = internal {
            share.internal_listen_addr = Some(addr);
        }
        if let Some(addr) = peer {
            share.peer_listen_addr = Some(addr);
        }
    }

    pub fn workspace_site(&self) -> Result<WorkspaceSiteSettings> {
        let (state_dir, _) = self.site_paths();
        Ok(WorkspaceSiteSettings {
            site_id: self.site_id()?,
            workspace: self.workspace_settings(&state_dir)?,
            internal: self.internal_settings()?,
            state_dir,
        })
    }

    pub fn share_site(&self) -> Result<ShareSiteSettings> {
        let (state_dir, _) = self.site_paths();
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
                let bucket = self.site.storage.bucket.trimmed_string().ok_or_else(|| {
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

        Ok(ShareSiteSettings {
            site_id: self.site_id()?,
            share: self.share_settings()?,
            internal: self.internal_settings()?,
            max_blob_bytes: self.max_blob_bytes(),
            storage,
            state_dir,
            preview_domain: self
                .site
                .workspace
                .as_ref()
                .and_then(Option::as_ref)
                .filter(|ws| ws.enabled != Some(false))
                .and_then(|ws| ws.preview.as_ref())
                .and_then(|preview| preview.domain.clone()),
        })
    }

    fn max_blob_bytes(&self) -> u64 {
        self.site
            .storage
            .max_blob_bytes
            .unwrap_or(crate::blobs::DEFAULT_MAX_BLOB_BYTES)
    }

    fn share_settings(&self) -> Result<ResolvedShareSettings> {
        let allow_loopback_peers = self.site.allow_loopback_peers.unwrap_or(false);
        // Resolve `site.share`.
        let share_raw = self.site.share.as_ref();
        let share_listen_addr: SocketAddr = share_raw
            .and_then(|s| s.listen_addr.as_deref())
            .unwrap_or("127.0.0.1:8791")
            .parse()
            .with_context(|| "site.share.listen_addr must be an IP address and port")?;
        anyhow::ensure!(
            share_listen_addr.ip().is_loopback()
                || share_raw
                    .and_then(|s| s.allow_non_loopback)
                    .unwrap_or(false),
            "site.share.listen_addr must be loopback unless allow_non_loopback is true"
        );
        let share_internal_listen_addr: SocketAddr = share_raw
            .and_then(|s| s.internal_listen_addr.as_deref())
            .unwrap_or("127.0.0.1:8792")
            .parse()
            .with_context(|| "site.share.internal_listen_addr must be an IP address and port")?;
        anyhow::ensure!(
            share_internal_listen_addr.ip().is_loopback(),
            "site.share.internal_listen_addr must be a loopback address"
        );
        let share_peer_listen_addr = share_raw
            .and_then(|s| s.peer_listen_addr.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                raw.parse::<SocketAddr>()
                    .with_context(|| "site.share.peer_listen_addr must be an IP address and port")
            })
            .transpose()?;
        let share_peer_origin = share_raw
            .and_then(|s| s.peer_origin.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|origin| {
                crate::validate_peer_endpoint_url(origin, allow_loopback_peers)
                    .map_err(|e| anyhow::anyhow!("Invalid site.share.peer_origin: {e}"))
            })
            .transpose()?;
        let share_public_origin = share_raw
            .and_then(|s| s.public_origin.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_owned());
        let share_studio_origin = share_raw
            .and_then(|s| s.studio_origin.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_owned());
        Ok(ResolvedShareSettings {
            listen_addr: share_listen_addr,
            public_origin: share_public_origin,
            peer_listen_addr: share_peer_listen_addr,
            peer_origin: share_peer_origin,
            internal_listen_addr: share_internal_listen_addr,
            studio_origin: share_studio_origin,
        })
    }

    fn workspace_settings(&self, state_dir: &std::path::Path) -> Result<ResolvedWorkspaceSettings> {
        let workspaces_dir: PathBuf = self
            .site
            .workspaces_dir
            .clone()
            .unwrap_or_else(|| state_dir.join("workspaces"));
        // Resolve `site.workspace` (nullable: `Some(None)` or `enabled: false` disables workspace).
        let (ws_enabled, ws_raw) = match &self.site.workspace {
            Some(None) => (false, None),
            Some(Some(cfg)) => (cfg.enabled.unwrap_or(true), Some(cfg)),
            None => (true, None),
        };
        let ws_listen_addr: SocketAddr = ws_raw
            .and_then(|w| w.listen_addr.as_deref())
            .unwrap_or("127.0.0.1:8793")
            .parse()
            .with_context(|| "site.workspace.listen_addr must be an IP address and port")?;
        anyhow::ensure!(
            ws_listen_addr.ip().is_loopback()
                || ws_raw.and_then(|w| w.allow_non_loopback).unwrap_or(false),
            "site.workspace.listen_addr must be loopback unless allow_non_loopback is true"
        );
        let ws_internal_listen_addr: SocketAddr = ws_raw
            .and_then(|w| w.internal_listen_addr.as_deref())
            .unwrap_or("127.0.0.1:8794")
            .parse()
            .with_context(
                || "site.workspace.internal_listen_addr must be an IP address and port",
            )?;
        anyhow::ensure!(
            ws_internal_listen_addr.ip().is_loopback(),
            "site.workspace.internal_listen_addr must be a loopback address"
        );
        let effective_ws_dir = ws_raw
            .and_then(|w| w.dir.as_deref().or(w.workspaces_dir.as_deref()))
            .map(PathBuf::from)
            .unwrap_or(workspaces_dir);
        let ws_public_origin = ws_raw
            .and_then(|w| w.public_origin.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_owned());
        let ws_studio_origin = ws_raw
            .and_then(|w| w.studio_origin.as_deref())
            .or_else(|| ws_raw.and_then(|w| w.preview.as_ref()?.studio_origin.as_deref()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_owned());
        Ok(ResolvedWorkspaceSettings {
            enabled: ws_enabled,
            listen_addr: ws_listen_addr,
            public_origin: ws_public_origin,
            internal_listen_addr: ws_internal_listen_addr,
            workspaces_dir: effective_ws_dir,
            max_upload_bytes: ws_raw
                .and_then(|w| w.max_upload_bytes)
                .unwrap_or(512 * 1024 * 1024),
            studio_origin: ws_studio_origin,
            preview: ws_raw.and_then(|w| w.preview.clone()),
        })
    }

    fn internal_settings(&self) -> Result<ResolvedInternalSettings> {
        // Resolve `site.internal`.
        let internal_raw = self.site.internal.as_ref();
        let core_internal_listen_addr: SocketAddr = internal_raw
            .and_then(|i| i.core_listen_addr.as_deref())
            .unwrap_or("127.0.0.1:8790")
            .parse()
            .with_context(|| "site.internal.core_listen_addr must be an IP address and port")?;
        anyhow::ensure!(
            core_internal_listen_addr.ip().is_loopback(),
            "site.internal.core_listen_addr must be a loopback address"
        );
        Ok(ResolvedInternalSettings {
            core_listen_addr: core_internal_listen_addr,
            ca_cert_file: internal_raw
                .and_then(|i| i.ca_cert_file.as_deref())
                .map(PathBuf::from),
            cert_file: internal_raw
                .and_then(|i| i.cert_file.as_deref())
                .map(PathBuf::from),
            key_file: internal_raw
                .and_then(|i| i.key_file.as_deref())
                .map(PathBuf::from),
            core_cert: internal_raw
                .and_then(|i| i.core_cert.as_deref())
                .map(PathBuf::from),
            core_key: internal_raw
                .and_then(|i| i.core_key.as_deref())
                .map(PathBuf::from),
            share_cert: internal_raw
                .and_then(|i| i.share_cert.as_deref())
                .map(PathBuf::from),
            share_key: internal_raw
                .and_then(|i| i.share_key.as_deref())
                .map(PathBuf::from),
            workspace_cert: internal_raw
                .and_then(|i| i.workspace_cert.as_deref())
                .map(PathBuf::from),
            workspace_key: internal_raw
                .and_then(|i| i.workspace_key.as_deref())
                .map(PathBuf::from),
            trust_domain: internal_raw
                .and_then(|i| i.trust_domain.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }
}
