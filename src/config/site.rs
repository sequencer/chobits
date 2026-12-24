use super::{
    AutoPublishSpec, ManagedWorkerSpec, Settings, TextSetting, detect_site_features,
};
use crate::federation::blobs::BlobStorageConfig;
use crate::federation::types::{SiteFeatures, normalize_permission};
use anyhow::{Context, Result};
use ipnet::{IpNet, Ipv4Net};
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

/// Canonicalize IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to `IpAddr::V4` so dual-stack
/// sockets evaluate peer trust consistently against IPv4 and IPv6 allowlists.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

/// Explicitly trusted reverse-proxy peer IP network (`site.http.trusted_proxies`), backed by `ipnet::IpNet`.
pub type TrustedProxyNet = IpNet;

pub fn parse_trusted_proxy_net(raw: &str) -> Result<TrustedProxyNet> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        !trimmed.is_empty(),
        "trusted_proxies entry must not be empty"
    );
    let net = if trimmed.contains('/') {
        trimmed.parse::<IpNet>().with_context(|| {
            format!("Invalid CIDR network in site.http.trusted_proxies entry '{trimmed}'")
        })?
    } else {
        let ip: IpAddr = trimmed.parse().with_context(|| {
            format!("Invalid IP address in site.http.trusted_proxies entry '{trimmed}'")
        })?;
        IpNet::from(canonical_ip(ip))
    };
    if let IpNet::V6(v6net) = net
        && let Some(v4) = v6net.addr().to_ipv4_mapped()
        && v6net.prefix_len() >= 96
    {
        let v4net = Ipv4Net::new(v4, v6net.prefix_len() - 96)
            .with_context(|| format!("Invalid IPv4-mapped prefix in '{trimmed}'"))?
            .trunc();
        return Ok(IpNet::V4(v4net));
    }
    Ok(net.trunc())
}

/// Default-deny check against configured trusted proxy source addresses/CIDRs.
pub fn is_trusted_proxy_peer(trusted: &[TrustedProxyNet], peer: IpAddr) -> bool {
    let peer = canonical_ip(peer);
    !trusted.is_empty() && trusted.iter().any(|net| net.contains(&peer))
}

fn socket_addrs_collide(a: SocketAddr, b: SocketAddr) -> bool {
    if a.port() == 0 || b.port() == 0 || a.port() != b.port() {
        return false;
    }
    let ip_a = canonical_ip(a.ip());
    let ip_b = canonical_ip(b.ip());
    ip_a == ip_b || ip_a.is_unspecified() || ip_b.is_unspecified()
}

pub struct SiteSettings {
    pub listen_addr: SocketAddr,
    pub proxy_listen_addr: Option<SocketAddr>,
    pub trusted_proxies: Vec<TrustedProxyNet>,
    pub proxy_socket: PathBuf,
    pub enable_proxy_socket: bool,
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
    pub worker_entries: Vec<ManagedWorkerSpec>,
    pub default_codex_bin: Option<String>,
    pub default_omp_bin: Option<String>,
    pub default_worker_permission: Option<String>,
    pub default_codex_sandbox: Option<String>,
    pub default_codex_approval_policy: Option<String>,
    pub default_omp_permission: Option<String>,
    pub worker_token: Option<String>,
    pub site_id: String,
    pub outbound_approvers: Vec<String>,
    pub worker_local_owners: std::collections::BTreeMap<String, Vec<String>>,
    pub allow_loopback_peers: bool,
    pub max_agent_hop_depth: u32,
    pub description: String,
    pub features: SiteFeatures,
    pub publish: Vec<AutoPublishSpec>,
    pub agents: Vec<AutoPublishSpec>,
    pub auto_accept_peers: Vec<String>,
    pub bootstrap_peers: Vec<String>,
    pub auto_wake_on_result: bool,
    pub endpoint: Option<String>,
    pub(crate) database_url: String,
    pub(crate) directory_url: Option<String>,
    pub(crate) compact_turns: Option<usize>,
    pub(crate) compact_chars: Option<usize>,
    pub(crate) require_peers: bool,
    pub(crate) directory_path: Option<String>,
    pub sandbox: crate::sandbox::SandboxConfig,
}

impl SiteSettings {
    /// Directory holding site-local credentials (`site-ml-dsa-44.key`).
    pub fn credentials_dir(&self) -> PathBuf {
        self.state_dir.join("credentials")
    }

    /// Enforce non-empty `worker_token` (`worker.token` / `CHOBITS_WORKER_TOKEN`) at startup.
    pub fn validate_worker_token(&self) -> Result<()> {
        let has_worker = self
            .worker_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        anyhow::ensure!(
            has_worker,
            "non-empty worker_token (worker.token or CHOBITS_WORKER_TOKEN) is required"
        );
        Ok(())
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

fn resolve_agent_spec(mut spec: AutoPublishSpec, site_id: &str) -> Result<AutoPublishSpec> {
    let trimmed_addr = spec.address.trim();
    if trimmed_addr.is_empty() {
        let name = spec
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("Agent/publish entry requires either 'name' or 'address'")
            })?;
        spec.address = format!("{name}@{site_id}");
    } else if !trimmed_addr.contains('@') {
        spec.address = format!("{trimmed_addr}@{site_id}");
    } else {
        spec.address = trimmed_addr.to_owned();
    }
    if let Some(ref unmatched) = spec.unmatched {
        let norm = unmatched.trim().to_ascii_lowercase();
        anyhow::ensure!(
            matches!(norm.as_str(), "allow" | "hold" | "reject"),
            "Unsupported agent unmatched action '{unmatched}' (expected 'allow', 'hold', or 'reject')"
        );
        spec.unmatched = Some(norm);
    }
    if let Some(ref perm) = spec.permission {
        normalize_permission(perm)
            .map_err(|e| anyhow::anyhow!("Invalid permission for '{}': {e}", spec.address))?;
    }
    Ok(spec)
}

impl Settings {
    pub fn site(&self) -> Result<SiteSettings> {
        let listen_addr = self
            .site
            .http
            .listen_addr
            .addr("127.0.0.1:8787", "CHOBITS_LISTEN_ADDR")?;
        anyhow::ensure!(
            listen_addr.ip().is_loopback() || self.site.http.allow_non_loopback.unwrap_or(false),
            "CHOBITS_LISTEN_ADDR requires a loopback address"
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
        let proxy_listen_addr = self
            .site
            .http
            .proxy_listen_addr
            .trimmed()
            .map(|raw| {
                raw.parse::<SocketAddr>()
                    .with_context(|| "CHOBITS_PROXY_LISTEN_ADDR must be an IP address and port")
            })
            .transpose()?;
        if let Some(p_addr) = proxy_listen_addr {
            anyhow::ensure!(
                !socket_addrs_collide(p_addr, listen_addr),
                "site.http.proxy_listen_addr ({p_addr}) must not collide with worker listen_addr ({listen_addr})"
            );
            if let Some(peer_addr) = peer_listen_addr {
                anyhow::ensure!(
                    !socket_addrs_collide(p_addr, peer_addr),
                    "site.http.proxy_listen_addr ({p_addr}) must not collide with peer_listen_addr ({peer_addr})"
                );
            }
        }
        let trusted_proxies = self
            .site
            .http
            .trusted_proxies
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|entry| parse_trusted_proxy_net(&entry))
            .collect::<Result<Vec<_>>>()?;
        let enable_proxy_socket = self.site.http.enable_proxy_socket.unwrap_or(true);
        let enable_admin_socket = self.site.http.enable_admin_socket.unwrap_or(true);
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
        let proxy_socket: PathBuf = self
            .site
            .http
            .proxy_socket
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| runtime_dir.join("proxy").join("http.sock"));
        let admin_socket: PathBuf = self
            .site
            .http
            .admin_socket
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| runtime_dir.join("admin.sock"));
        let workspaces_dir: PathBuf = self
            .site
            .workspaces_dir
            .clone()
            .unwrap_or_else(|| state_dir.join("workspaces"));
        let database_url = self
            .site
            .database_url
            .trimmed_string()
            .unwrap_or_else(|| state_dir.join("site.db").to_string_lossy().into_owned());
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
                        anyhow::anyhow!("site.storage.bucket is required for S3 backend")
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
                    "Unsupported site.storage.backend '{other}' (expected 'fs', 's3', or 'memory')"
                )
            }
        };

        let worker_entries = self.site.workers.entries.clone().unwrap_or_default();
        // §2.4: Reject duplicate `harness` entries in `site.workers.entries[]` to preserve 1:1 isolation.
        let mut seen_harnesses = HashSet::new();
        for entry in &worker_entries {
            let eff_harness = entry
                .harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| entry.name.trim())
                .to_ascii_lowercase();
            anyhow::ensure!(
                !eff_harness.is_empty(),
                "site.workers.entries[] requires a non-empty 'harness' or 'name'"
            );
            anyhow::ensure!(
                seen_harnesses.insert(eff_harness.clone()),
                "Duplicate harness '{eff_harness}' in site.workers.entries[] (1 worker : 1 harness required)"
            );
            if let Some(perm) = entry.permission.as_deref() {
                normalize_permission(perm).map_err(|e| {
                    anyhow::anyhow!("Invalid permission for worker '{}': {e}", entry.name)
                })?;
            }
        }

        let configured_harnesses: Vec<String> = worker_entries
            .iter()
            .filter(|e| e.enabled.unwrap_or(true))
            .map(|e| e.harness.clone().unwrap_or_else(|| e.name.clone()))
            .collect();
        let site_id = self
            .site
            .id
            .trimmed()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "site.id (or --domain / CHOBITS_SITE_ID) is required; run `chobits configure --domain <DOMAIN>`"
                )
            })?
            .to_owned();
        validate_site_id(&site_id)?;

        let outbound_approvers = self
            .site
            .outbound_approvers
            .clone()
            .or_else(|| self.site.federation.outbound_approvers.clone())
            .or_else(|| self.federation.outbound_approvers.clone())
            .unwrap_or_default();
        let allow_loopback_peers = self
            .site
            .allow_loopback_peers
            .or(self.site.federation.allow_loopback_peers)
            .or(self.federation.allow_loopback_peers)
            .unwrap_or(false);
        let max_agent_hop_depth = self
            .site
            .studio
            .max_agent_hop_depth
            .or(self.site.federation.max_agent_hop_depth)
            .or(self.federation.max_agent_hop_depth)
            .unwrap_or(16);
        anyhow::ensure!(
            (1..=256).contains(&max_agent_hop_depth),
            "max_agent_hop_depth must be within 1..=256 (got {max_agent_hop_depth})"
        );

        let default_worker_permission = self
            .site
            .default_worker_permission
            .trimmed_string()
            .or_else(|| self.site.federation.default_worker_permission.trimmed_string())
            .or_else(|| self.federation.default_worker_permission.trimmed_string())
            .or_else(|| self.worker.permission.trimmed_string());
        if let Some(ref perm) = default_worker_permission {
            normalize_permission(perm)
                .map_err(|e| anyhow::anyhow!("Invalid default_worker_permission: {e}"))?;
        }

        // Explicit token_file takes precedence over any inline config-file worker.token.
        let worker_token = if let Some(ref token_file) = self.worker.token_file
            && !token_file.as_os_str().is_empty()
        {
            let raw = std::fs::read_to_string(token_file).with_context(|| {
                format!("Reading worker token file {}", token_file.display())
            })?;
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
        let bootstrap_peers = self.spiffe.peers.clone().unwrap_or_default();

        let publish: Vec<AutoPublishSpec> = self
            .site
            .publish
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|spec| resolve_agent_spec(spec, &site_id))
            .collect::<Result<Vec<_>>>()?;

        let mut agents = publish.clone();
        for extra in self
            .site
            .agents
            .clone()
            .unwrap_or_default()
            .into_iter()
            .chain(self.agents.clone().unwrap_or_default())
        {
            agents.push(resolve_agent_spec(extra, &site_id)?);
        }

        let detected_features = detect_site_features(configured_harnesses);
        let features = match &self.site.features {
            Some(overrides) => detected_features.merge_overrides(overrides),
            None => detected_features,
        };
        Ok(SiteSettings {
            listen_addr,
            proxy_listen_addr,
            trusted_proxies,
            proxy_socket,
            enable_proxy_socket,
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
            worker_entries,
            default_codex_bin: self.worker.codex.binary.trimmed_string(),
            default_omp_bin: self.worker.omp.binary.trimmed_string(),
            default_worker_permission,
            default_codex_sandbox: self.worker.codex.sandbox.trimmed_string(),
            default_codex_approval_policy: self.worker.codex.approval_policy.trimmed_string(),
            default_omp_permission: self.worker.omp.permission.trimmed_string(),
            worker_token,
            site_id,
            outbound_approvers,
            worker_local_owners: self.site.workers.local_owners.clone().unwrap_or_default(),
            allow_loopback_peers,
            max_agent_hop_depth,
            description: self.site.description.trimmed_string().unwrap_or_default(),
            features,
            publish,
            agents,
            auto_accept_peers,
            bootstrap_peers,
            auto_wake_on_result: self.site.auto_wake_on_result.unwrap_or(true),
            endpoint: self.site.http.public_url.clone(),
            database_url,
            directory_url: self.site.directory_url.clone(),
            compact_turns: self.site.compaction.max_turns,
            compact_chars: self.site.compaction.max_chars,
            require_peers: self.site.require_spiffe_peers.unwrap_or(true),
            directory_path: self.site.directory_spiffe_path.trimmed_string(),
            sandbox: self.sandbox(),
        })
    }
}
