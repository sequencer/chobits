use super::{AutoPublishSpec, ManagedWorkerSpec, Settings, TextSetting, detect_site_features};
use crate::federation::blobs::BlobStorageConfig;
use crate::federation::types::SiteFeatures;
use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::path::PathBuf;

pub struct SiteSettings {
    pub listen_addr: SocketAddr,
    pub peer_listen_addr: Option<SocketAddr>,
    pub max_body_bytes: usize,
    pub max_blob_bytes: u64,
    pub state_dir: PathBuf,
    pub workspaces_dir: PathBuf,
    pub storage: BlobStorageConfig,
    pub studio_dist: Option<PathBuf>,
    pub managed_workers: bool,
    pub auto_discover_workers: bool,
    pub worker_entries: Vec<ManagedWorkerSpec>,
    pub default_codex_bin: Option<String>,
    pub default_meka_url: Option<String>,
    pub worker_token: Option<String>,
    pub site_id: String,
    pub description: String,
    pub features: SiteFeatures,
    pub publish: Vec<AutoPublishSpec>,
    pub auto_wake_on_result: bool,
    pub endpoint: Option<String>,
    pub(crate) database_url: String,
    pub(crate) directory_url: Option<String>,
    pub(crate) compact_turns: Option<usize>,
    pub(crate) compact_chars: Option<usize>,
    pub(crate) require_peers: bool,
    pub(crate) directory_path: Option<String>,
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
                    .ok_or_else(|| anyhow::anyhow!("site.storage.bucket is required for S3 backend"))?;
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
        let configured_harnesses: Vec<String> = worker_entries
            .iter()
            .filter(|e| e.enabled.unwrap_or(true))
            .map(|e| e.harness.clone().unwrap_or_else(|| e.name.clone()))
            .collect();
        let detected_features = detect_site_features(configured_harnesses);
        let features = match &self.site.features {
            Some(overrides) => detected_features.merge_overrides(overrides),
            None => detected_features,
        };
        Ok(SiteSettings {
            listen_addr,
            peer_listen_addr,
            max_body_bytes: self.site.http.max_body_bytes.unwrap_or(16 * 1024 * 1024),
            max_blob_bytes: self
                .site
                .storage
                .max_blob_bytes
                .unwrap_or(crate::federation::blobs::DEFAULT_MAX_BLOB_BYTES),
            state_dir,
            workspaces_dir,
            storage,
            studio_dist: self.site.studio_dist.clone(),
            managed_workers: self.site.workers.managed.unwrap_or(true),
            auto_discover_workers: self.site.workers.auto_discover.unwrap_or(true),
            worker_entries,
            default_codex_bin: self.worker.codex.binary.trimmed_string(),
            default_meka_url: self.worker.meka.url.trimmed_string(),
            worker_token: self.worker.token.clone(),
            site_id: self.site.id.trimmed().unwrap_or("local").to_owned(),
            description: self.site.description.trimmed_string().unwrap_or_default(),
            features,
            publish: self.site.publish.clone().unwrap_or_default(),
            auto_wake_on_result: self.site.auto_wake_on_result.unwrap_or(true),
            endpoint: self.site.http.public_url.clone(),
            database_url,
            directory_url: self.site.directory_url.clone(),
            compact_turns: self.site.compaction.max_turns,
            compact_chars: self.site.compaction.max_chars,
            require_peers: self.site.require_spiffe_peers.unwrap_or(true),
            directory_path: self.site.directory_spiffe_path.trimmed_string(),
        })
    }
}
