use super::{
    AutoPublishSpec, ManagedWorkerSpec, Settings, TextSetting, detect_site_features,
};
use crate::federation::blobs::BlobStorageConfig;
use crate::federation::types::{SiteFeatures, normalize_permission};
use anyhow::{Context, Result};
use rand::Rng as _;
use std::collections::HashSet;
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use zeroize::Zeroizing;

pub struct SiteSettings {
    pub listen_addr: SocketAddr,
    pub proxy_socket: PathBuf,
    pub peer_listen_addr: Option<SocketAddr>,
    pub max_body_bytes: usize,
    pub max_blob_bytes: u64,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub workspaces_dir: PathBuf,
    pub storage: BlobStorageConfig,
    pub studio_dist: Option<PathBuf>,
    pub managed_workers: bool,
    pub auto_discover_workers: bool,
    pub worker_entries: Vec<ManagedWorkerSpec>,
    pub default_codex_bin: Option<String>,
    pub default_meka_url: Option<String>,
    pub default_worker_permission: Option<String>,
    pub default_codex_sandbox: Option<String>,
    pub default_codex_approval_policy: Option<String>,
    pub default_meka_permission: Option<String>,
    pub worker_token: Option<String>,
    pub site_id: String,
    pub site_id_explicit: bool,
    pub admins: Vec<String>,
    pub outbound_approvers: Vec<String>,
    pub worker_local_owners: std::collections::BTreeMap<String, Vec<String>>,
    pub allow_loopback_peers: bool,
    pub max_agent_hop_depth: u32,
    pub description: String,
    pub features: SiteFeatures,
    pub publish: Vec<AutoPublishSpec>,
    pub agents: Vec<AutoPublishSpec>,
    pub auto_accept_peers: Vec<String>,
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
    /// Directory holding site-local credentials (`site-ml-dsa-44.key`, `worker-token`).
    pub fn credentials_dir(&self) -> PathBuf {
        self.state_dir.join("credentials")
    }

    /// Default path to the persisted worker bearer token (`0600`).
    pub fn worker_token_path(&self) -> PathBuf {
        self.credentials_dir().join("worker-token")
    }

    /// Enforce non-empty `worker_token` (`MISAKAS_WORKER_TOKEN`) at startup.
    pub fn validate_worker_token(&self) -> Result<()> {
        let has_worker = self
            .worker_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        anyhow::ensure!(
            has_worker,
            "non-empty worker_token (MISAKAS_WORKER_TOKEN) is required"
        );
        Ok(())
    }

    /// Use an explicitly configured `worker_token`, or load/generate one at
    /// `<state_dir>/credentials/worker-token` (`0600`). Returns `true` if newly generated.
    pub fn load_or_create_worker_token(&mut self) -> Result<bool> {
        if let Some(tok) = self
            .worker_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.worker_token = Some(tok.to_owned());
            return Ok(false);
        }

        let creds_dir = self.credentials_dir();
        let path = self.worker_token_path();
        let read_token = || -> Result<String> {
            let raw = Zeroizing::new(
                std::fs::read_to_string(&path)
                    .with_context(|| format!("Reading worker token {}", path.display()))?,
            );
            let trimmed = raw.trim().to_owned();
            anyhow::ensure!(
                !trimmed.is_empty(),
                "Worker token file {} is empty",
                path.display()
            );
            Ok(trimmed)
        };

        match std::fs::read_to_string(&path).map(Zeroizing::new) {
            Ok(raw) => {
                let trimmed = raw.trim().to_owned();
                anyhow::ensure!(
                    !trimmed.is_empty(),
                    "Worker token file {} is empty",
                    path.display()
                );
                self.worker_token = Some(trimmed);
                return Ok(false);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Reading worker token {}", path.display()));
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&creds_dir)
                .with_context(|| {
                    format!("Creating credentials directory {}", creds_dir.display())
                })?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&creds_dir).with_context(|| {
            format!("Creating credentials directory {}", creds_dir.display())
        })?;

        let mut bytes = Zeroizing::new([0u8; 32]);
        rand::rng().fill_bytes(&mut *bytes);
        let token = Zeroizing::new(hex::encode(&*bytes));

        let mut tmp = tempfile::NamedTempFile::new_in(&creds_dir)
            .with_context(|| format!("Creating temporary worker token in {}", creds_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .context("Setting permissions on worker token file")?;
        }
        tmp.write_all(token.as_bytes())?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(&path) {
            Ok(_) => {
                self.worker_token = Some(token.to_string());
                Ok(true)
            }
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                self.worker_token = Some(read_token()?);
                Ok(false)
            }
            Err(err) => Err(err.error)
                .with_context(|| format!("Persisting worker token {}", path.display())),
        }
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
            .addr("127.0.0.1:8787", "MISAKAS_LISTEN_ADDR")?;
        anyhow::ensure!(
            listen_addr.ip().is_loopback() || self.site.http.allow_non_loopback.unwrap_or(false),
            "MISAKAS_LISTEN_ADDR requires a loopback address"
        );
        let peer_listen_addr = self
            .site
            .http
            .peer_listen_addr
            .trimmed()
            .map(|raw| {
                raw.parse::<SocketAddr>()
                    .with_context(|| "MISAKAS_PEER_LISTEN_ADDR must be an IP address and port")
            })
            .transpose()?;
        let state_dir: PathBuf = self
            .site
            .state_dir
            .clone()
            .unwrap_or_else(|| ".misakas".into());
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
        let workspaces_dir: PathBuf = self
            .site
            .workers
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
        let site_id_explicit = self.site.id.trimmed().is_some();
        let site_id = self.site.id.trimmed().unwrap_or("local").to_owned();
        validate_site_id(&site_id)?;

        let admins = self.site.admins.clone().unwrap_or_default();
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

        let worker_token = self.worker.token.clone();

        let auto_accept_peers = self.spiffe.auto_accept_peers.clone().unwrap_or_default();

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
            proxy_socket,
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
            storage,
            studio_dist: self.site.studio_dist.clone(),
            managed_workers: self.site.workers.managed.unwrap_or(true),
            auto_discover_workers: self.site.workers.auto_discover.unwrap_or(true),
            worker_entries,
            default_codex_bin: self.worker.codex.binary.trimmed_string(),
            default_meka_url: self.worker.meka.url.trimmed_string(),
            default_worker_permission,
            default_codex_sandbox: self.worker.codex.sandbox.trimmed_string(),
            default_codex_approval_policy: self.worker.codex.approval_policy.trimmed_string(),
            default_meka_permission: self.worker.meka.permission.trimmed_string(),
            worker_token,
            site_id,
            site_id_explicit,
            admins,
            outbound_approvers,
            worker_local_owners: self.site.workers.local_owners.clone().unwrap_or_default(),
            allow_loopback_peers,
            max_agent_hop_depth,
            description: self.site.description.trimmed_string().unwrap_or_default(),
            features,
            publish,
            agents,
            auto_accept_peers,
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
