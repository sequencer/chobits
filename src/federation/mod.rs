//! Chobits v3 Site Server Federation Engine (`docs/server-spec.md`).
//!
//! Home-authoritative threaded collaboration, SQLite-backed durable state, signed
//! ML-DSA-44 v3 thread operations over HTTP/SPIFFE mTLS, Execution Gate controls,
//! fenced worker leases, and event-driven deadline materialization.

pub mod account_pool;
pub mod blobs;
pub mod checkpoint_fsm;
pub mod cronjob;
pub mod crypto;
pub mod db;
pub mod directory;
pub mod gate;
pub mod http;
pub mod outbox;
pub mod peering;
pub mod secrets;
pub(crate) mod studio_replay;
pub use studio_replay::EventAudience;
pub mod studio_extras;
pub mod studio_store;
pub mod thread_sync;
pub mod types;
pub mod worker_api;
pub mod workspace_fs;

use crate::config::{ManagedWorkerSpec, SiteSettings};
use crate::federation::blobs::{BlobStorageConfig, BlobStore};
use crate::federation::db::{dt_to_ms, ms_to_dt, open_sqlite_pool, parse_json, to_json};
use crate::spiffe::SpiffeTransport;
use anyhow::{Context, Result};
use chrono::Utc;
use crypto::SiteIdentity;
use db::FedDb;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};
use typed_builder::TypedBuilder;
use types::{
    Actor, Address, DirectoryResource, FedError, FedResult, ResourceKind, SiteDirectoryEntry,
    SiteFeatures,
};
use uuid::Uuid;

/// Configuration for a Chobits federation site server.
#[derive(Debug, Clone, TypedBuilder)]
pub struct SiteConfig {
    #[builder(setter(into))]
    pub site_id: String,
    /// Optional human-authored description of this site's hardware/software/network capabilities.
    #[builder(default, setter(into))]
    pub description: String,
    /// Static host/site features advertised to the directory and peer discovery.
    #[builder(default)]
    pub features: SiteFeatures,
    /// Reachable base HTTP(S) URL peers use to reach this site (e.g. `http://127.0.0.1:8787`).
    #[builder(setter(into))]
    pub endpoint: String,
    /// SQLite database path or connection string owned exclusively by this site server.
    #[builder(setter(into))]
    pub database_url: String,
    /// Site state directory (default `.chobits`).
    #[builder(default, setter(into))]
    pub state_dir: Option<PathBuf>,
    /// Optional OpenDAL blob storage configuration (defaults to Fs under state/db dir, or Memory for `:memory:`).
    #[builder(default, setter(into))]
    pub storage: Option<BlobStorageConfig>,
    /// Root directory containing per-Thread and per-Conversation worker workspaces (`<workspaces_dir>/<slug>`).
    #[builder(default, setter(into))]
    pub workspaces_dir: Option<PathBuf>,
    /// Maximum single-blob size allowed on streaming uploads, imports, and remote fetches.
    #[builder(default = crate::federation::blobs::DEFAULT_MAX_BLOB_BYTES)]
    pub max_blob_bytes: u64,
    /// Optional shared directory / fleet manifest URL for dynamic resource discovery.
    #[builder(default, setter(into))]
    pub shared_directory_url: Option<String>,
    /// Periodic directory re-publish/sync interval.
    #[builder(default = Duration::from_secs(30))]
    pub directory_sync_interval: Duration,
    /// Optional path to persist/load the site's ML-DSA-44 seed. If None, uses `signing_seed_b64` or generates one.
    #[builder(default, setter(into))]
    pub key_path: Option<PathBuf>,
    /// Optional base64 ML-DSA-44 seed (useful for deterministic configs or restarts in tests).
    #[builder(default, setter(into))]
    pub signing_seed_b64: Option<String>,
    /// Optional path to persist/load the site's 256-bit AES-GCM user secrets key (`0600`).
    #[builder(default, setter(into))]
    pub secrets_key_path: Option<PathBuf>,
    /// Optional base64/hex 256-bit AES-GCM user secrets key (useful for deterministic tests).
    #[builder(default, setter(into))]
    pub secrets_key_b64: Option<String>,
    /// Bearer token required on `/fed/v1/worker/*` endpoints.
    #[builder(default, setter(into))]
    pub worker_token: Option<String>,
    /// Outbox polling interval (minimum backoff).
    #[builder(default = Duration::from_millis(200))]
    pub outbox_poll_interval: Duration,
    /// Optional hot-reloading SPIFFE X.509-SVID source for mTLS peering and directory auth.
    #[builder(default, setter(into))]
    pub spiffe_svid: Option<Arc<crate::spiffe::SpiffeSvidSource>>,
    /// Trust domains authorized to connect over SPIFFE mTLS (defaults to local SVID trust domain if empty).
    #[builder(default)]
    pub spiffe_trust_domains: Vec<String>,
    /// Require verified SPIFFE `/site/<origin_site>` mTLS identity on `/fed/v1/peer/*`.
    #[builder(default)]
    pub require_spiffe_peers: bool,
    /// Expected SPIFFE path of the shared directory service (default `/directory`).
    #[builder(default = "/directory".to_owned(), setter(into))]
    pub directory_spiffe_path: String,
    /// Configured per-worker-resource local owners (`worker_address_or_name -> [patterns]`).
    #[builder(default)]
    pub worker_local_owners: BTreeMap<String, Vec<String>>,
    /// Allow loopback peer endpoints during pairing/outbox (for local multi-site testing).
    #[builder(default)]
    pub allow_loopback_peers: bool,
    /// Causal autonomous agent hop budget (`1..=256`, default `16`).
    #[builder(default = 16)]
    pub max_agent_hop_depth: u32,
    /// Default fallback worker permission tier (`read-only`, `workspace-write`, `full-access`).
    #[builder(default, setter(into))]
    pub default_worker_permission: Option<String>,
    /// Configured managed worker entries (`1 worker : 1 harness`).
    #[builder(default)]
    pub worker_entries: Vec<ManagedWorkerSpec>,
    /// SPIFFE ID or site patterns automatically accepted for inbound peer pairing.
    #[builder(default)]
    pub auto_accept_peers: Vec<String>,
    /// Declarative peer endpoints automatically bootstrapped over SPIFFE mTLS (`spiffe.peers`).
    #[builder(default)]
    pub bootstrap_peers: Vec<String>,
}

impl SiteConfig {
    /// The advertised endpoint can depend on a port assigned at bind time.
    pub fn from_settings(
        settings: &SiteSettings,
        local: SocketAddr,
        transport: &SpiffeTransport,
    ) -> Self {
        let tls = transport.svid.is_some();
        let scheme = if tls { "https" } else { "http" };
        let builder = SiteConfig::builder()
            .site_id(&settings.site_id)
            .description(settings.description.clone())
            .features(settings.features.clone())
            .endpoint(
                settings
                    .endpoint
                    .clone()
                    .unwrap_or_else(|| format!("{scheme}://{local}")),
            )
            .database_url(&settings.database_url)
            .state_dir(Some(settings.state_dir.clone()))
            .storage(Some(settings.storage.clone()))
            .workspaces_dir(Some(settings.workspaces_dir.clone()))
            .max_blob_bytes(settings.max_blob_bytes)
            .key_path(settings.credentials_dir().join("site-ml-dsa-44.key"))
            .secrets_key_path(Some(
                settings
                    .secrets_key_file
                    .clone()
                    .unwrap_or_else(|| settings.credentials_dir().join("site-secrets.key")),
            ))
            .shared_directory_url(settings.directory_url.clone())
            .worker_token(settings.worker_token.clone())
            .spiffe_svid(transport.svid.clone())
            .spiffe_trust_domains(transport.domains.clone())
            .require_spiffe_peers(tls && settings.require_peers)
            .worker_local_owners(settings.worker_local_owners.clone())
            .allow_loopback_peers(settings.allow_loopback_peers)
            .max_agent_hop_depth(settings.max_agent_hop_depth)
            .default_worker_permission(settings.default_worker_permission.clone())
            .worker_entries(settings.worker_entries.clone())
            .auto_accept_peers(settings.auto_accept_peers.clone())
            .bootstrap_peers(settings.bootstrap_peers.clone());
        match settings.directory_path.as_deref() {
            Some(path) if tls => builder.directory_spiffe_path(path).build(),
            _ => builder.build(),
        }
    }

    pub fn effective_state_dir(&self) -> PathBuf {
        if let Some(ref dir) = self.state_dir {
            return dir.clone();
        }
        if let Some(ref kp) = self.key_path
            && let Some(dir) = state_dir_from_key_path(kp)
        {
            return dir;
        }
        let trimmed = self.database_url.trim();
        if trimmed != ":memory:" && trimmed != "sqlite::memory:" {
            let raw_db = trimmed
                .strip_prefix("sqlite://")
                .or_else(|| trimmed.strip_prefix("sqlite:"))
                .unwrap_or(trimmed);
            let db_path = std::path::Path::new(raw_db);
            if let Some(parent) = db_path.parent()
                && !parent.as_os_str().is_empty()
            {
                return parent.to_path_buf();
            }
        }
        crate::config::default_state_dir().unwrap_or_else(|| PathBuf::from("/var/lib/chobits"))
    }

    pub fn effective_workspaces_dir(&self) -> PathBuf {
        self.workspaces_dir
            .clone()
            .unwrap_or_else(|| self.effective_state_dir().join("workspaces"))
    }

    pub fn validate_worker_token(&self) -> Result<()> {
        let has_worker = self
            .worker_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        anyhow::ensure!(
            has_worker,
            "non-empty worker_token (CHOBITS_WORKER_TOKEN) is required"
        );
        Ok(())
    }
}

fn state_dir_from_key_path(kp: &std::path::Path) -> Option<PathBuf> {
    let parent = kp.parent().filter(|p| !p.as_os_str().is_empty())?;
    if parent.file_name() == Some(std::ffi::OsStr::new("credentials")) {
        return match parent.parent() {
            Some(grandparent) if !grandparent.as_os_str().is_empty() => {
                Some(grandparent.to_path_buf())
            }
            _ => Some(PathBuf::from(".")),
        };
    }
    Some(parent.to_path_buf())
}

fn resolve_default_storage_config(config: &SiteConfig) -> BlobStorageConfig {
    if let Some(cfg) = &config.storage {
        return cfg.clone();
    }
    let trimmed = config.database_url.trim();
    if trimmed == ":memory:" || trimmed == "sqlite::memory:" {
        return BlobStorageConfig::Memory;
    }
    BlobStorageConfig::Fs {
        root: config.effective_state_dir().join("blobs"),
    }
}

/// Tracks live in-flight `/worker/claim` waiters per harness so ownership persists
/// across waits longer than `lease_seconds` and drops promptly on disconnect/204 (R04).
#[derive(Debug, Clone)]
pub(crate) struct HarnessWaiterEntry {
    pub(crate) owner_instance_id: String,
    pub(crate) waiters: usize,
}

pub(crate) struct HarnessWaiterGuard {
    map: Arc<Mutex<HashMap<String, HarnessWaiterEntry>>>,
    key: String,
    owner_instance_id: String,
}

impl Drop for HarnessWaiterGuard {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap();
        if let Some(entry) = map.get_mut(&self.key)
            && entry.owner_instance_id == self.owner_instance_id
        {
            entry.waiters = entry.waiters.saturating_sub(1);
            if entry.waiters == 0 {
                map.remove(&self.key);
            }
        }
    }
}

/// Site-scoped federation engine: owns this site's SQLite access, ML-DSA-44 identity,
/// durable outbox notifications, long-poll turn wakeups, deadline timer, and Studio SSE events.
#[derive(Clone)]
pub struct FederationEngine {
    pub config: Arc<SiteConfig>,
    pub identity: Arc<SiteIdentity>,
    pub(crate) secrets_key: Arc<secrets::SiteSecretsKey>,
    pub db: FedDb,
    pub blobs: BlobStore,
    pub http_client: reqwest::Client,
    pub poll_http_client: reqwest::Client,
    pub boot_id: Uuid,
    pub(crate) directory_sync_state: Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
    peer_clients: Arc<Mutex<HashMap<String, reqwest::Client>>>,
    outbox_notify: Arc<Notify>,
    wake_admit_notify: Arc<Notify>,
    sync_notify: Arc<Notify>,
    workspace_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    turn_notifiers: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
    harness_waiters: Arc<Mutex<HashMap<String, HarnessWaiterEntry>>>,
    seen_external_workers: Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>,
    boot_confirmed_remote_threads: Arc<Mutex<std::collections::HashSet<(String, String)>>>,
    deadline_notify: Arc<Notify>,
    pub(crate) cronjob_notify: Arc<Notify>,
    studio_events: broadcast::Sender<studio_replay::ReplayRecord>,
    presence_events: broadcast::Sender<(String, String)>,
    studio_replay: Arc<Mutex<studio_replay::StudioReplay>>,
    human_presence: Arc<Mutex<HashMap<String, usize>>>,
    peer_health_cache: Arc<tokio::sync::Mutex<HashMap<String, (String, std::time::Instant)>>>,
    workers: Arc<Mutex<Option<crate::supervisor::WorkerSupervisorView>>>,
    account_pool: Arc<account_pool::AccountPoolRuntime>,
    pub(crate) user_predict: Arc<crate::predict::UserPredictRuntime>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
}

/// Coarse, non-leaking operator readiness snapshot (`GET /fed/v1/ready`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessReport {
    pub ready: bool,
    pub status: &'static str,
    pub database: &'static str,
    pub storage: &'static str,
    pub workers: Option<&'static str>,
}

impl FederationEngine {
    /// Open the site's v3 SQLite schema, validate configuration, initialize ML-DSA-44 identity,
    /// record site metadata, and run v3 startup recovery (§8.2).
    pub async fn open(mut config: SiteConfig) -> Result<Self> {
        config.validate_worker_token()?;
        anyhow::ensure!(
            (1..=256).contains(&config.max_agent_hop_depth),
            "max_agent_hop_depth must be within 1..=256 (got {})",
            config.max_agent_hop_depth
        );
        crate::supervisor::validate_worker_entries(&config.worker_entries)?;
        if config.require_spiffe_peers {
            anyhow::ensure!(
                config.spiffe_svid.is_some(),
                "SPIFFE peer enforcement enabled without an initialized SpiffeSvidSource"
            );
        }
        if let Some(svid) = &config.spiffe_svid {
            if config.spiffe_trust_domains.is_empty() {
                config.spiffe_trust_domains =
                    vec![svid.current_spiffe_id().trust_domain().to_owned()];
            }
            if let Some(svid_site) = svid
                .current_spiffe_id()
                .site_id_in(&config.spiffe_trust_domains)
            {
                anyhow::ensure!(
                    svid_site == config.site_id,
                    "SPIFFE X.509-SVID site '{}' conflicts with configured site_id '{}'",
                    svid_site,
                    config.site_id
                );
            }
        }

        let is_in_memory = matches!(config.database_url.trim(), ":memory:" | "sqlite::memory:");
        if config.workspaces_dir.is_some() || !is_in_memory {
            let ws_root = config.effective_workspaces_dir();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&ws_root)
                    .with_context(|| format!("Creating workspaces root {}", ws_root.display()))?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(&ws_root)
                .with_context(|| format!("Creating workspaces root {}", ws_root.display()))?;
        }

        let identity = if let Some(seed) = &config.signing_seed_b64 {
            SiteIdentity::from_seed_b64(&config.site_id, seed)?
        } else if let Some(path) = &config.key_path {
            SiteIdentity::load_or_create(&config.site_id, path)?
        } else {
            SiteIdentity::generate(&config.site_id)
        };

        let secrets_key = if let Some(encoded) = &config.secrets_key_b64 {
            secrets::SiteSecretsKey::from_encoded(encoded)?
        } else if let Some(path) = &config.secrets_key_path {
            secrets::SiteSecretsKey::load_or_create(path)?
        } else if !is_in_memory || config.state_dir.is_some() || config.key_path.is_some() {
            let default_path = config
                .effective_state_dir()
                .join("credentials")
                .join("site-secrets.key");
            secrets::SiteSecretsKey::load_or_create(&default_path)?
        } else {
            secrets::SiteSecretsKey::generate()
        };

        let db = FedDb::open(&config.database_url).await?;
        let storage_cfg = resolve_default_storage_config(&config);
        let blobs = BlobStore::from_config(&storage_cfg)?;
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;
        let poll_http_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(5))
            .user_agent("chobits-cronjob-poller/0.1")
            .timeout(Duration::from_secs(30))
            .build()?;
        let (studio_events, _) = broadcast::channel(256);
        let (presence_events, _) = broadcast::channel(256);
        let boot_id = Uuid::new_v4();

        let engine = Self {
            config: Arc::new(config),
            identity: Arc::new(identity),
            secrets_key: Arc::new(secrets_key),
            db,
            blobs,
            http_client,
            poll_http_client,
            boot_id,
            directory_sync_state: Arc::new(tokio::sync::Mutex::new(None)),
            peer_clients: Arc::new(Mutex::new(HashMap::new())),
            outbox_notify: Arc::new(Notify::new()),
            wake_admit_notify: Arc::new(Notify::new()),
            sync_notify: Arc::new(Notify::new()),
            workspace_locks: Arc::new(Mutex::new(HashMap::new())),
            turn_notifiers: Arc::new(Mutex::new(HashMap::new())),
            harness_waiters: Arc::new(Mutex::new(HashMap::new())),
            seen_external_workers: Arc::new(Mutex::new(HashMap::new())),
            boot_confirmed_remote_threads: Arc::new(Mutex::new(std::collections::HashSet::new())),
            deadline_notify: Arc::new(Notify::new()),
            cronjob_notify: Arc::new(Notify::new()),
            studio_events,
            presence_events,
            studio_replay: Arc::default(),
            human_presence: Arc::new(Mutex::new(HashMap::new())),
            peer_health_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            workers: Arc::new(Mutex::new(None)),
            account_pool: Arc::new(account_pool::AccountPoolRuntime::new()),
            user_predict: Arc::new(crate::predict::UserPredictRuntime::new()),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };

        let existing_other_site: Option<String> = sqlx::query_scalar(
            "SELECT site_id FROM site_config WHERE site_id != $1 LIMIT 1",
        )
        .bind(engine.site_id())
        .fetch_optional(engine.db.pool())
        .await?;
        if let Some(other) = existing_other_site {
            anyhow::bail!(
                "Database is already initialized for site domain '{other}', refusing to open as '{}'",
                engine.site_id()
            );
        }

        let site_uuid = engine.identity.site_uuid().hyphenated().to_string();
        sqlx::query(
            "INSERT INTO site_config (site_id, site_uuid, public_key_b64, endpoint)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (site_id) DO UPDATE SET
                site_uuid = excluded.site_uuid,
                public_key_b64 = excluded.public_key_b64,
                endpoint = excluded.endpoint,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(engine.site_id())
        .bind(&site_uuid)
        .bind(engine.identity.public_key_b64())
        .bind(&engine.config.endpoint)
        .execute(engine.db.pool())
        .await?;

        // Seed our own site entry in local directory cache.
        let local_entry = engine.local_site_entry();
        engine.upsert_directory_site(&local_entry).await?;
        if engine.config.shared_directory_url.is_some() {
            let _ = engine.publish_site_profile_to_shared_directory().await;
        }

        // Run v3 startup recovery (§8.2).
        engine.recover_on_startup().await?;
        Ok(engine)
    }

    pub fn site_id(&self) -> &str {
        &self.config.site_id
    }

    pub fn boot_id(&self) -> Uuid {
        self.boot_id
    }

    pub fn mark_shutting_down(&self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record a live human Studio SSE connection. Returns `true` on `0 -> 1` transition.
    pub fn record_human_sse_connect(&self, addr_canonical: &str) -> bool {
        let mut map = self
            .human_presence
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = map.entry(addr_canonical.to_owned()).or_insert(0);
        *count += 1;
        *count == 1
    }

    /// Record a human Studio SSE disconnect. Returns `true` on `1 -> 0` transition.
    pub fn record_human_sse_disconnect(&self, addr_canonical: &str) -> bool {
        let mut map = self
            .human_presence
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(count) = map.get_mut(addr_canonical) else {
            return false;
        };
        if *count <= 1 {
            map.remove(addr_canonical);
            true
        } else {
            *count -= 1;
            false
        }
    }

    /// Check whether a local human currently has at least one live SSE connection.
    pub fn is_human_online(&self, addr_canonical: &str) -> bool {
        self.human_presence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(addr_canonical)
            .copied()
            .unwrap_or(0)
            > 0
    }

    /// Subscribe to ephemeral live presence transitions (not persisted in replay log).
    pub fn subscribe_presence_events(&self) -> broadcast::Receiver<(String, String)> {
        self.presence_events.subscribe()
    }

    /// Broadcast an ephemeral presence transition to live SSE subscribers without advancing replay seq.
    pub fn broadcast_presence(&self, addr_canonical: &str, status: &str) {
        let _ = self
            .presence_events
            .send((addr_canonical.to_owned(), status.to_owned()));
    }

    /// Persist a human user's last-seen timestamp in SQLite (best-effort).
    pub async fn touch_human_last_seen(&self, addr_canonical: &str) {
        let now_ms = dt_to_ms(Utc::now());
        let _ = sqlx::query(
            "UPDATE users SET last_seen_at = $3 WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(addr_canonical)
        .bind(now_ms)
        .execute(self.db.pool())
        .await;
    }

    /// Resolve a peer site's live connectivity status with a 30s in-memory TTL cache.
    pub async fn resolve_peer_site_status(&self, peer_site_id: &str, blocked: bool) -> String {
        if blocked {
            return "offline".into();
        }
        if peer_site_id == self.site_id() {
            return "online".into();
        }
        const CACHE_TTL: Duration = Duration::from_secs(30);
        {
            let cache = self.peer_health_cache.lock().await;
            if let Some((status, checked_at)) = cache.get(peer_site_id)
                && checked_at.elapsed() < CACHE_TTL
            {
                return status.clone();
            }
        }
        let report = self.check_site_health(peer_site_id).await;
        let status = if report.reachable
            && report
                .status_code
                .map(|c| (200..300).contains(&c))
                .unwrap_or(false)
        {
            "online"
        } else if report.status_code.is_some() {
            "degraded"
        } else {
            "offline"
        }
        .to_owned();
        let mut cache = self.peer_health_cache.lock().await;
        cache.insert(peer_site_id.to_owned(), (status.clone(), std::time::Instant::now()));
        status
    }

    /// Evaluate live database, blob storage, and optional managed-worker readiness without
    /// exposing filesystem paths, DSNs, credentials, or internal backend error strings.
    pub async fn check_readiness(&self) -> ReadinessReport {
        if self.is_shutting_down() {
            return ReadinessReport {
                ready: false,
                status: "shutting_down",
                database: "unavailable",
                storage: "unavailable",
                workers: None,
            };
        }

        let db_ok = match tokio::time::timeout(
            Duration::from_secs(2),
            sqlx::query_scalar::<_, i64>(
                "SELECT 1 FROM site_config WHERE site_id = $1 LIMIT 1",
            )
            .bind(self.site_id())
            .fetch_optional(self.db.pool()),
        )
        .await
        {
            Ok(Ok(Some(1))) => true,
            Ok(Ok(_)) => {
                tracing::warn!(site = self.site_id(), "Readiness check: site_config row missing");
                false
            }
            Ok(Err(err)) => {
                tracing::warn!(site = self.site_id(), error = %err, "Readiness check: SQLite query failed");
                false
            }
            Err(_) => {
                tracing::warn!(site = self.site_id(), "Readiness check: SQLite query timed out");
                false
            }
        };

        let storage_ok = self.blobs.check_ready().await;
        if !storage_ok {
            tracing::warn!(site = self.site_id(), "Readiness check: blob storage unavailable");
        }

        let view_opt = self.workers.lock().unwrap().clone();
        let workers_status = if let Some(view) = view_opt {
            let snap = view.snapshot().await;
            if !snap.managed {
                None
            } else if snap.workers.iter().any(|w| w.state == "failed") {
                Some("degraded")
            } else {
                Some("ok")
            }
        } else {
            None
        };

        let ready = db_ok && storage_ok && workers_status != Some("degraded");
        ReadinessReport {
            ready,
            status: if ready { "ready" } else { "degraded" },
            database: if db_ok { "ok" } else { "unavailable" },
            storage: if storage_ok { "ok" } else { "unavailable" },
            workers: workers_status,
        }
    }

    pub fn current_studio_event_seq(&self) -> i64 {
        self.studio_replay.lock().unwrap().head
    }

    pub fn public_key_b64(&self) -> String {
        self.identity.public_key_b64()
    }

    pub fn notify_outbox(&self) {
        self.outbox_notify.notify_one();
    }

    pub fn notify_wake_admission(&self) {
        self.wake_admit_notify.notify_one();
    }

    pub fn notify_sync_catchup(&self) {
        self.sync_notify.notify_one();
    }

    pub(crate) fn acquire_harness_waiter(
        &self,
        harness: &str,
        worker_instance_id: Uuid,
    ) -> FedResult<HarnessWaiterGuard> {
        let key = harness.trim().to_ascii_lowercase();
        let inst = worker_instance_id.hyphenated().to_string();
        let mut map = self.harness_waiters.lock().unwrap();
        match map.get_mut(&key) {
            Some(entry) if entry.owner_instance_id != inst && entry.waiters > 0 => {
                Err(FedError::conflict(format!(
                    "Another live worker process is polling harness '{}'",
                    harness.trim()
                )))
            }
            Some(entry) => {
                entry.owner_instance_id = inst.clone();
                entry.waiters += 1;
                Ok(HarnessWaiterGuard {
                    map: self.harness_waiters.clone(),
                    key,
                    owner_instance_id: inst,
                })
            }
            None => {
                map.insert(
                    key.clone(),
                    HarnessWaiterEntry {
                        owner_instance_id: inst.clone(),
                        waiters: 1,
                    },
                );
                Ok(HarnessWaiterGuard {
                    map: self.harness_waiters.clone(),
                    key,
                    owner_instance_id: inst,
                })
            }
        }
    }

    pub(crate) fn record_external_worker_seen(&self, harness: &str, ttl_secs: u64) {
        let trimmed = harness.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = trimmed.to_ascii_lowercase();
        let expires_at =
            std::time::Instant::now() + std::time::Duration::from_secs(ttl_secs.clamp(1, 3600));
        let mut map = self.seen_external_workers.lock().unwrap();
        let entry = map
            .entry(key)
            .or_insert_with(|| (trimmed.to_owned(), expires_at));
        entry.0 = trimmed.to_owned();
        if expires_at > entry.1 {
            entry.1 = expires_at;
        }
    }

    pub(crate) fn active_external_worker_harnesses(&self) -> Vec<String> {
        let now = std::time::Instant::now();
        let mut map = self.seen_external_workers.lock().unwrap();
        map.retain(|_, (_, exp)| *exp > now);
        map.values().map(|(h, _)| h.clone()).collect()
    }

    pub(crate) fn mark_remote_thread_confirmed(&self, tref: &crate::federation::types::ThreadRef) {
        if tref.home_site != self.site_id() {
            let mut set = self.boot_confirmed_remote_threads.lock().unwrap();
            set.insert((tref.home_site.clone(), tref.thread_id.clone()));
        }
    }

    pub(crate) fn clear_remote_thread_confirmed(&self, tref: &crate::federation::types::ThreadRef) {
        let mut set = self.boot_confirmed_remote_threads.lock().unwrap();
        set.remove(&(tref.home_site.clone(), tref.thread_id.clone()));
    }

    pub(crate) fn clear_all_remote_threads_confirmed(&self) {
        let mut set = self.boot_confirmed_remote_threads.lock().unwrap();
        set.clear();
    }

    pub(crate) fn is_remote_thread_confirmed(&self, tref: &crate::federation::types::ThreadRef) -> bool {
        if tref.home_site == self.site_id() {
            return true;
        }
        let set = self.boot_confirmed_remote_threads.lock().unwrap();
        set.contains(&(tref.home_site.clone(), tref.thread_id.clone()))
    }

    pub(crate) fn workspace_lock(&self, workspace_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.workspace_locks.lock().unwrap();
        map.entry(workspace_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Unified locked workspace initializer shared by HTTP file routes and worker claims (R01, S §7.1).
    /// All filesystem/Git I/O executes strictly outside SQLite write transactions.
    pub async fn ensure_workspace_initialized(
        &self,
        tref: &crate::federation::types::ThreadRef,
    ) -> FedResult<Uuid> {
        let mut tx = self.db.begin_write().await?;
        let ws_id = workspace_fs::ensure_thread_workspace_tx(&mut *tx, self.site_id(), tref).await?;
        tx.commit().await?;
        let ws_key = ws_id.hyphenated().to_string();
        let ws_root = self.config.effective_workspaces_dir();

        let lock = self.workspace_lock(&ws_key);
        let _guard = lock.lock().await;
        let ws_row = sqlx::query(
            "SELECT repo_url, base_ref, initialized FROM thread_workspaces
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await?;

        if let Some(wr) = ws_row {
            let initialized: i64 = wr.try_get("initialized")?;
            let repo_url: Option<String> = wr.try_get("repo_url")?;
            let base_ref: Option<String> = wr.try_get("base_ref")?;
            if initialized == 0 {
                if let Some(url) = repo_url.as_deref().filter(|s| !s.trim().is_empty()) {
                    let (commit, resolved_ref) = workspace_fs::init_thread_workspace_git(
                        &ws_root,
                        ws_id,
                        url,
                        base_ref.as_deref(),
                    )
                    .await?;
                    sqlx::query(
                        "UPDATE thread_workspaces SET base_commit = $4, base_ref = COALESCE($5, base_ref), initialized = 1,
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&tref.home_site)
                    .bind(&tref.thread_id)
                    .bind(&commit)
                    .bind(resolved_ref.as_deref())
                    .execute(self.db.pool())
                    .await?;
                } else {
                    let _ = workspace_fs::ensure_workspace_uuid_dir_on_disk(&ws_root, ws_id)?;
                    sqlx::query(
                        "UPDATE thread_workspaces SET initialized = 1,
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&tref.home_site)
                    .bind(&tref.thread_id)
                    .execute(self.db.pool())
                    .await?;
                }
            } else {
                let _ = workspace_fs::ensure_workspace_uuid_dir_on_disk(&ws_root, ws_id)?;
            }
        } else {
            let _ = workspace_fs::ensure_workspace_uuid_dir_on_disk(&ws_root, ws_id)?;
        }

        Ok(ws_id)
    }

    pub(crate) fn turn_notify_for_harness(&self, harness: &str) -> Arc<Notify> {
        let key = harness.trim().to_ascii_lowercase();
        let mut map = self.turn_notifiers.lock().unwrap();
        map.entry(key)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub fn notify_turn_queued_for_harness(&self, harness: &str) {
        let key = harness.trim().to_ascii_lowercase();
        let notifier = {
            let map = self.turn_notifiers.lock().unwrap();
            map.get(&key).cloned()
        };
        if let Some(n) = notifier {
            n.notify_waiters();
        }
    }

    pub fn notify_turn_queued(&self) {
        let notifiers: Vec<Arc<Notify>> = {
            let map = self.turn_notifiers.lock().unwrap();
            map.values().cloned().collect()
        };
        for n in notifiers {
            n.notify_waiters();
        }
    }

    pub(crate) async fn notify_turn_queued_for_agent(&self, addr: &Address) {
        let harness = if let Some(id) = addr.discriminator_id() {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT harness FROM agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .flatten()
        } else {
            None
        };
        if let Some(h) = harness.filter(|s| !s.trim().is_empty()) {
            self.notify_turn_queued_for_harness(&h);
        } else {
            self.notify_turn_queued();
        }
    }

    pub(crate) async fn notify_turn_queued_for_wake(&self, wake_id: Uuid) {
        let target_raw: Option<String> = sqlx::query_scalar(
            "SELECT target_address FROM thread_wakes WHERE site_id = $1 AND wake_id = $2",
        )
        .bind(self.site_id())
        .bind(wake_id.hyphenated().to_string())
        .fetch_optional(self.db.pool())
        .await
        .ok()
        .flatten();
        if let Some(raw) = target_raw
            && let Ok(addr) = Address::from_str(&raw)
        {
            self.notify_turn_queued_for_agent(&addr).await;
        } else {
            self.notify_turn_queued();
        }
    }

    pub fn refresh_deadline_timer(&self) {
        self.deadline_notify.notify_one();
    }

    pub fn arm_deadline_timer(&self) {
        self.refresh_deadline_timer();
    }

    /// Return an HTTP client configured with SPIFFE mTLS pinning `expected_path` when SPIFFE
    /// is enabled, or the default plaintext HTTP client otherwise.
    pub fn http_client_for_spiffe_path(&self, expected_path: &str) -> FedResult<reqwest::Client> {
        let Some(svid) = &self.config.spiffe_svid else {
            return Ok(self.http_client.clone());
        };
        let mut cache = self.peer_clients.lock().unwrap();
        if let Some(existing) = cache.get(expected_path) {
            return Ok(existing.clone());
        }
        let client = crate::spiffe::build_reqwest_client(
            svid,
            self.config.spiffe_trust_domains.clone(),
            Some(expected_path.to_owned()),
            Duration::from_secs(15),
        )
        .map_err(FedError::Internal)?;
        cache.insert(expected_path.to_owned(), client.clone());
        Ok(client)
    }

    /// Spawn event-driven outbox, wake admission, catch-up sync, deadline, and cronjob loops.
    /// When idle with zero due deadlines, none of these loops perform periodic SQLite polling.
    pub fn spawn_background_tasks(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let outbox_engine = self.clone();
        let outbox_handle = tokio::spawn(async move {
            let min_backoff = outbox_engine
                .config
                .outbox_poll_interval
                .max(Duration::from_millis(200));
            let max_backoff = Duration::from_secs(30);
            let mut backoff = min_backoff;
            loop {
                let notified = outbox_engine.outbox_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                match outbox_engine.next_outbox_due_ms().await {
                    Ok(Some(next_ms)) => {
                        let now_ms = dt_to_ms(Utc::now());
                        if next_ms <= now_ms {
                            match outbox_engine.flush_outbox_once().await {
                                Ok((delivered, retried, _failed)) => {
                                    if delivered > 0 && retried == 0 {
                                        backoff = min_backoff;
                                    } else if retried > 0 {
                                        backoff = (backoff * 2).min(max_backoff);
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(site = outbox_engine.site_id(), error = %err, "Outbox flush failed");
                                    backoff = (backoff * 2).min(max_backoff);
                                }
                            }
                            continue;
                        }
                        let wait_ms = (next_ms - now_ms) as u64;
                        tokio::select! {
                            _ = &mut notified => { backoff = min_backoff; }
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                        }
                    }
                    Ok(None) => {
                        backoff = min_backoff;
                        notified.await;
                    }
                    Err(err) => {
                        tracing::warn!(site = outbox_engine.site_id(), error = %err, "Failed querying next outbox deadline");
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(backoff) => {
                                backoff = (backoff * 2).min(max_backoff);
                            }
                        }
                    }
                }
            }
        });

        let admit_engine = self.clone();
        let admit_handle = tokio::spawn(async move {
            let mut backoff = Duration::from_millis(200);
            let max_backoff = Duration::from_secs(15);
            loop {
                let notified = admit_engine.wake_admit_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                match admit_engine.admit_all_waiting_wakes().await {
                    Ok(false) => {
                        backoff = Duration::from_millis(200);
                        notified.await;
                    }
                    Ok(true) => {
                        // Pending wakes remain (e.g. awaiting sync or retryable error).
                        let wait = backoff;
                        backoff = (backoff * 2).min(max_backoff);
                        tokio::select! {
                            _ = &mut notified => { backoff = Duration::from_millis(200); }
                            _ = tokio::time::sleep(wait) => {}
                        }
                    }
                    Err(err) => {
                        tracing::warn!(site = admit_engine.site_id(), error = %err, "Wake admission pass failed");
                        let wait = backoff;
                        backoff = (backoff * 2).min(max_backoff);
                        tokio::select! {
                            _ = &mut notified => { backoff = Duration::from_millis(200); }
                            _ = tokio::time::sleep(wait) => {}
                        }
                    }
                }
            }
        });

        let sync_engine = self.clone();
        let sync_handle = tokio::spawn(async move {
            let mut backoff = Duration::from_millis(250);
            let max_backoff = Duration::from_secs(30);
            loop {
                let notified = sync_engine.sync_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                match sync_engine.next_sync_due_ms().await {
                    Ok(Some(next_ms)) => {
                        let now_ms = dt_to_ms(Utc::now());
                        if next_ms <= now_ms {
                            let had_err = sync_engine.run_due_remote_syncs().await;
                            if had_err {
                                let wait = backoff;
                                backoff = (backoff * 2).min(max_backoff);
                                tokio::select! {
                                    _ = &mut notified => { backoff = Duration::from_millis(250); }
                                    _ = tokio::time::sleep(wait) => {}
                                }
                            } else {
                                backoff = Duration::from_millis(250);
                            }
                            continue;
                        }
                        let wait_ms = (next_ms - now_ms) as u64;
                        tokio::select! {
                            _ = &mut notified => { backoff = Duration::from_millis(250); }
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                        }
                    }
                    Ok(None) => {
                        backoff = Duration::from_millis(250);
                        notified.await;
                    }
                    Err(err) => {
                        tracing::warn!(site = sync_engine.site_id(), error = %err, "Failed querying next sync deadline");
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(backoff) => {
                                backoff = (backoff * 2).min(max_backoff);
                            }
                        }
                    }
                }
            }
        });

        let deadline_engine = self.clone();
        let deadline_handle = tokio::spawn(async move {
            loop {
                let notified = deadline_engine.deadline_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                match deadline_engine.next_expiry_deadline_ms().await {
                    Ok(Some(next_ms)) => {
                        let now_ms = dt_to_ms(Utc::now());
                        if next_ms <= now_ms {
                            if let Err(err) = deadline_engine
                                .materialize_due_expirations(worker_api::ExpiryScope::All)
                                .await
                            {
                                tracing::warn!(site = deadline_engine.site_id(), error = %err, "Deadline expiry materialization failed");
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                            continue;
                        }
                        let wait_ms = (next_ms - now_ms) as u64;
                        tokio::select! {
                            _ = &mut notified => continue,
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {
                                if let Err(err) = deadline_engine
                                    .materialize_due_expirations(worker_api::ExpiryScope::All)
                                    .await
                                {
                                    tracing::warn!(site = deadline_engine.site_id(), error = %err, "Deadline expiry materialization failed");
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        // Zero upcoming deadlines: perform zero periodic storage queries until woken.
                        notified.await;
                    }
                    Err(err) => {
                        tracing::warn!(site = deadline_engine.site_id(), error = %err, "Failed querying next deadline");
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        }
                    }
                }
            }
        });

        let cronjob_engine = self.clone();
        let cronjob_handle = tokio::spawn(async move {
            loop {
                let notified = cronjob_engine.cronjob_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                match cronjob_engine.next_cronjob_due_ms().await {
                    Ok(Some(next_ms)) => {
                        let now = Utc::now();
                        let now_ms = dt_to_ms(now);
                        if next_ms <= now_ms {
                            if let Err(err) = cronjob_engine.dispatch_due_cronjobs(now).await {
                                tracing::warn!(site = cronjob_engine.site_id(), error = %err, "Cronjob dispatch failed");
                                tokio::time::sleep(Duration::from_millis(500)).await;
                            } else {
                                // Yield briefly while spawned job tasks mark `running = 0` or advance `next_run_at`.
                                tokio::select! {
                                    _ = &mut notified => {}
                                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                                }
                            }
                            continue;
                        }
                        let wait_ms = (next_ms - now_ms) as u64;
                        tokio::select! {
                            _ = &mut notified => continue,
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {
                                if let Err(err) = cronjob_engine.dispatch_due_cronjobs(Utc::now()).await {
                                    tracing::warn!(site = cronjob_engine.site_id(), error = %err, "Cronjob dispatch failed");
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        // Zero enabled cronjobs: perform zero periodic storage queries until woken.
                        notified.await;
                    }
                    Err(err) => {
                        tracing::warn!(site = cronjob_engine.site_id(), error = %err, "Failed querying next cronjob deadline");
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        }
                    }
                }
            }
        });

        let mut handles = vec![outbox_handle, admit_handle, sync_handle, deadline_handle, cronjob_handle];
        if !self.config.bootstrap_peers.is_empty()
            || (self.config.shared_directory_url.is_some()
                && !self.config.auto_accept_peers.is_empty())
        {
            let boot_engine = self.clone();
            let boot_handle = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let mut backoff = Duration::from_secs(2);
                loop {
                    let all_paired = boot_engine.reconcile_declarative_peers_once().await;
                    let wait = if all_paired {
                        backoff = Duration::from_secs(2);
                        Duration::from_secs(30)
                    } else {
                        let cur = backoff;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                        cur
                    };
                    tokio::time::sleep(wait).await;
                }
            });
            handles.push(boot_handle);
        }
        if self.config.shared_directory_url.is_some() {
            let dir_engine = self.clone();
            let dir_handle = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let interval = dir_engine.config.directory_sync_interval;
                loop {
                    if let Err(err) = dir_engine.publish_all_to_shared_directory().await {
                        tracing::debug!(
                            site = dir_engine.site_id(),
                            error = %err,
                            "Shared directory heartbeat/publish failed"
                        );
                    }
                    tokio::time::sleep(interval).await;
                }
            });
            handles.push(dir_handle);
        }
        handles
    }

    async fn next_outbox_due_ms(&self) -> FedResult<Option<i64>> {
        let min_dl: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(next_attempt_at) FROM peer_outbox
             WHERE site_id = $1 AND status = 'pending'",
        )
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;
        Ok(min_dl)
    }

    async fn next_sync_due_ms(&self) -> FedResult<Option<i64>> {
        let min_dl: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(next_sync_at) FROM threads
             WHERE site_id = $1 AND home_site != $1 AND next_sync_at IS NOT NULL",
        )
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;
        Ok(min_dl)
    }

    async fn next_expiry_deadline_ms(&self) -> FedResult<Option<i64>> {
        let min_dl: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(dl) FROM (
                SELECT MIN(a.lease_expires_at) AS dl
                FROM turn_attempts a
                JOIN turns t ON t.id = a.turn_id
                WHERE a.site_id = $1 AND t.current_attempt_id = a.id
                  AND a.status IN ('claimed', 'running')
                UNION ALL
                SELECT MIN(expires_at) AS dl
                FROM thread_wakes
                WHERE site_id = $1 AND status IN ('held', 'waiting')
                  AND expires_at IS NOT NULL
                UNION ALL
                SELECT MIN(expires_at) AS dl
                FROM execution_holds
                WHERE site_id = $1 AND status = 'pending' AND expires_at IS NOT NULL
            )",
        )
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;
        Ok(min_dl)
    }

    /// Enforce case-insensitive `<name>` uniqueness within `self.site_id()` across `users`
    /// and `agents`, permanently reserving `"deleted"` (§1.3).
    pub(crate) async fn ensure_local_name_unique_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        candidate_short_name: &str,
        exclude_address: Option<&str>,
    ) -> FedResult<()> {
        let target = candidate_short_name.trim().to_ascii_lowercase();
        if target.is_empty() {
            return Err(FedError::BadRequest("Username cannot be empty".into()));
        }
        if target == "deleted" {
            return Err(FedError::conflict(format!(
                "Username '{}' is reserved on site '{}'",
                candidate_short_name,
                self.site_id()
            )));
        }

        let user_rows = sqlx::query_as::<_, (String, String)>(
            "SELECT address, name FROM users WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut **tx)
        .await?;
        for (addr_str, name) in user_rows {
            if exclude_address.is_some_and(|ex| ex.eq_ignore_ascii_case(&addr_str)) {
                continue;
            }
            if name.eq_ignore_ascii_case(&target) {
                return Err(FedError::conflict(format!(
                    "Username '{}' is already taken on site '{}'",
                    candidate_short_name,
                    self.site_id()
                )));
            }
        }

        let agent_rows = sqlx::query_as::<_, (String, String)>(
            "SELECT address, name FROM agents WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut **tx)
        .await?;
        for (addr_str, name) in agent_rows {
            if exclude_address.is_some_and(|ex| ex.eq_ignore_ascii_case(&addr_str)) {
                continue;
            }
            if name.eq_ignore_ascii_case(&target) {
                return Err(FedError::conflict(format!(
                    "Username '{}' is already reserved on site '{}'",
                    candidate_short_name,
                    self.site_id()
                )));
            }
        }
        Ok(())
    }

    /// Map an external verified `(issuer, subject)` human identity to `<name>@<site>~<uuidv4>`.
    pub async fn ensure_human_user(
        &self,
        issuer: &str,
        subject: &str,
        local_name: &str,
        display_name: &str,
    ) -> FedResult<Actor> {
        let mut tx = self.db.begin_write().await?;
        let existing = sqlx::query(
            "SELECT id, address FROM users
             WHERE site_id = $1 AND issuer = $2 AND subject = $3",
        )
        .bind(self.site_id())
        .bind(issuer)
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(row) = existing {
            let resolved_id = db::parse_uuid(row.get::<&str, _>(0))?;
            let resolved_addr = Address::from_str(row.get::<&str, _>(1))?;
            sqlx::query(
                "UPDATE users SET display_name = $4
                 WHERE site_id = $1 AND issuer = $2 AND subject = $3",
            )
            .bind(self.site_id())
            .bind(issuer)
            .bind(subject)
            .bind(display_name)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Actor {
                address: resolved_addr,
                is_human: true,
                user_id: Some(resolved_id),
            });
        }

        let user_id = types::new_uuid_v4();
        let address = Address::with_id(local_name, &user_id, self.site_id())
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let canonical = address.as_canonical();
        self.ensure_local_name_unique_tx(&mut tx, address.short_name(), None)
            .await?;

        let user_id_str = user_id.hyphenated().to_string();
        sqlx::query(
            "INSERT INTO users (id, site_id, issuer, subject, name, address, display_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&user_id_str)
        .bind(self.site_id())
        .bind(issuer)
        .bind(subject)
        .bind(address.short_name())
        .bind(&canonical)
        .bind(display_name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(Actor {
            address,
            is_human: true,
            user_id: Some(user_id),
        })
    }

    /// Resolve an external `(issuer, subject)` pair to an Active local human actor.
    pub async fn resolve_human_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> FedResult<Option<Actor>> {
        let row = sqlx::query(
            "SELECT id, address, archived, retired FROM users
             WHERE site_id = $1 AND issuer = $2 AND subject = $3",
        )
        .bind(self.site_id())
        .bind(issuer)
        .bind(subject)
        .fetch_optional(self.db.pool())
        .await?;
        match row {
            Some(r) => {
                if r.get::<i64, _>(2) != 0 || r.get::<i64, _>(3) != 0 {
                    return Err(FedError::Forbidden(
                        "Human account is archived or deleted".into(),
                    ));
                }
                Ok(Some(Actor {
                    user_id: Some(db::parse_uuid(r.get::<&str, _>(0))?),
                    address: Address::from_str(r.get::<&str, _>(1))?,
                    is_human: true,
                }))
            }
            None => Ok(None),
        }
    }

    /// Resolve any Active local human or agent account as an actor.
    pub async fn resolve_local_actor(&self, address: &Address) -> FedResult<Actor> {
        if address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Address {} does not belong to site {}",
                address,
                self.site_id()
            )));
        }
        if let Ok(sentinel) = types::deleted_sentinel_address(self.site_id(), &self.public_key_b64())
            && address.same_account_id(&sentinel)
        {
            return Err(FedError::Forbidden(
                "Deleted account sentinel cannot authenticate".into(),
            ));
        }

        let id_opt = address.discriminator_id();
        let user_row = if let Some(id) = id_opt {
            sqlx::query(
                "SELECT id, address, archived, retired FROM users
                 WHERE site_id = $1 AND (id = $2 OR address = $3)",
            )
            .bind(self.site_id())
            .bind(id)
            .bind(address.as_canonical())
            .fetch_optional(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT id, address, archived, retired FROM users
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(address.as_canonical())
            .fetch_optional(self.db.pool())
            .await?
        };
        if let Some(ur) = user_row {
            let resolved_addr = Address::from_str(ur.get::<&str, _>(1))?;
            if ur.get::<i64, _>(2) != 0 || ur.get::<i64, _>(3) != 0 {
                return Err(FedError::Forbidden(format!(
                    "Account '{}' is archived or deleted",
                    resolved_addr
                )));
            }
            return Ok(Actor {
                address: resolved_addr,
                is_human: true,
                user_id: Some(db::parse_uuid(ur.get::<&str, _>(0))?),
            });
        }

        let agent_row = if let Some(id) = id_opt {
            sqlx::query(
                "SELECT address, archived, retired FROM agents
                 WHERE site_id = $1 AND (agent_id = $2 OR address = $3)",
            )
            .bind(self.site_id())
            .bind(id)
            .bind(address.as_canonical())
            .fetch_optional(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT address, archived, retired FROM agents
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(address.as_canonical())
            .fetch_optional(self.db.pool())
            .await?
        };
        if let Some(ar) = agent_row {
            let resolved_addr = Address::from_str(ar.get::<&str, _>(0))?;
            if ar.get::<i64, _>(1) != 0 || ar.get::<i64, _>(2) != 0 {
                return Err(FedError::Forbidden(format!(
                    "Agent '{}' is archived or retired",
                    resolved_addr
                )));
            }
            return Ok(Actor {
                address: resolved_addr,
                is_human: false,
                user_id: None,
            });
        }

        Err(FedError::Unauthorized(format!("Unknown local actor: {address}")))
    }

    /// Attach the running local worker supervisor so Studio bootstrap, worker status,
    /// and dead-claim tracking report live state.
    pub fn attach_worker_supervisor(&self, view: crate::supervisor::WorkerSupervisorView) {
        *self.workers.lock().unwrap() = Some(view);
    }

    /// Snapshot live local worker statuses if supervised.
    pub async fn worker_supervisor_snapshot(
        &self,
    ) -> Option<crate::supervisor::WorkerSupervisorSnapshot> {
        let view = self.workers.lock().unwrap().clone();
        match view {
            Some(v) => Some(v.snapshot().await),
            None => None,
        }
    }

    /// Subscribe to Studio live SSE updates (internal records carrying audience metadata).
    pub(crate) fn subscribe_studio_events(&self) -> broadcast::Receiver<studio_replay::ReplayRecord> {
        self.studio_events.subscribe()
    }

    /// Publish an ephemeral Studio live update with an explicit authorization audience.
    pub fn publish_studio_event_with_audience(
        &self,
        kind: &str,
        thread_id: Option<&str>,
        project_id: Option<&str>,
        payload: &Value,
        audience: EventAudience,
    ) {
        let mut event = studio_store::StudioLiveEvent {
            seq: 0,
            kind: kind.to_owned(),
            thread_id: thread_id.map(str::to_owned),
            project_id: project_id.map(str::to_owned),
            payload: payload.clone(),
            emitted_at: Utc::now(),
        };
        // Keep the publish inside this critical section so concurrent senders cannot
        // reorder the live stream relative to the replay history.
        let mut history = self.studio_replay.lock().unwrap();
        let rec = history.append(&mut event, audience);
        let _ = self.studio_events.send(rec);
    }

    /// Publish a site-admin-scoped Studio event (fail-closed default for callers without explicit audience).
    pub fn publish_studio_event(
        &self,
        kind: &str,
        thread_id: Option<&str>,
        project_id: Option<&str>,
        payload: &Value,
    ) {
        self.publish_studio_event_with_audience(
            kind,
            thread_id,
            project_id,
            payload,
            EventAudience::SiteAdmins,
        );
    }

    /// Check current live authorization for `actor` against an SSE event's `EventAudience`.
    pub async fn is_actor_authorized_for_event(
        &self,
        actor: &Actor,
        audience: &EventAudience,
    ) -> bool {
        match audience {
            EventAudience::PublicSite => true,
            EventAudience::SiteAdmins => self.is_site_admin_async(actor).await.unwrap_or(false),
            EventAudience::Users {
                addresses,
                include_site_admins,
            } => {
                let target_canon = actor.address.as_canonical();
                if addresses.iter().any(|a| {
                    a.eq_ignore_ascii_case(&target_canon)
                        || Address::from_str(a)
                            .ok()
                            .is_some_and(|parsed| parsed.same_account_id(&actor.address))
                }) {
                    return true;
                }
                *include_site_admins && self.is_site_admin_async(actor).await.unwrap_or(false)
            }
            EventAudience::Thread(tref) => self
                .get_actor_thread_role_pool(tref, actor)
                .await
                .ok()
                .flatten()
                .is_some(),
            EventAudience::Project(project_id) => self
                .get_project_permission_pool(project_id, actor)
                .await
                .ok()
                .flatten()
                .is_some(),
            EventAudience::Team(team_id) => {
                if self.is_site_admin_async(actor).await.unwrap_or(false) {
                    return true;
                }
                let ok: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM team_members tm
                     JOIN teams t ON t.id = tm.team_id
                     WHERE t.site_id = $1 AND tm.team_id = $2 AND lower(tm.address) = lower($3)
                     LIMIT 1",
                )
                .bind(self.site_id())
                .bind(team_id)
                .bind(actor.address.as_canonical())
                .fetch_optional(self.db.pool())
                .await
                .ok()
                .flatten();
                ok.is_some()
            }
            EventAudience::WorkerAccount {
                owner,
                custodian,
                local_policy,
                team_ids,
            } => {
                if self.is_site_admin_async(actor).await.unwrap_or(false) {
                    return true;
                }
                let me = actor.address.as_canonical();
                if owner.eq_ignore_ascii_case(&me)
                    || custodian
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(&me))
                {
                    return true;
                }
                if matches!(local_policy.as_str(), "allow_global" | "allow_borrow") {
                    return true;
                }
                if local_policy == "allow_team" && !team_ids.is_empty() {
                    for tid in team_ids {
                        let ok: Option<i64> = sqlx::query_scalar(
                            "SELECT 1 FROM team_members tm
                             JOIN teams t ON t.id = tm.team_id
                             WHERE t.site_id = $1 AND tm.team_id = $2 AND lower(tm.address) = lower($3)
                             LIMIT 1",
                        )
                        .bind(self.site_id())
                        .bind(tid)
                        .bind(&me)
                        .fetch_optional(self.db.pool())
                        .await
                        .ok()
                        .flatten();
                        if ok.is_some() {
                            return true;
                        }
                    }
                }
                false
            }
        }
    }
}

/// Persistent SQLite-backed shared federation directory / fleet manifest service ("yellow pages").
/// Sites publish resources to `POST /fed/v1/directory/resources` and discover resources via
/// `GET /fed/v1/directory/resources`. Adding a 101st site requires zero edits on existing peers!
#[derive(Clone)]
pub struct SharedDirectoryService {
    pool: SqlitePool,
    allowed_trust_domains: Vec<String>,
    require_spiffe_read: bool,
}

impl SharedDirectoryService {
    pub async fn open(db_path: &str) -> Result<Self> {
        let pool = open_sqlite_pool(db_path).await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS dir_resources (
                address TEXT PRIMARY KEY,
                site_id TEXT NOT NULL,
                kind TEXT NOT NULL,
                description TEXT NOT NULL,
                capabilities TEXT NOT NULL DEFAULT '{}',
                site_endpoint TEXT NOT NULL,
                site_public_key TEXT NOT NULL,
                refreshed_at INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .context("Initializing directory SQLite schema")?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS dir_sites (
                site_id TEXT PRIMARY KEY,
                endpoint TEXT NOT NULL,
                public_key_b64 TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                features TEXT NOT NULL DEFAULT '{}',
                refreshed_at INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .context("Initializing directory sites SQLite schema")?;
        Ok(Self {
            pool,
            allowed_trust_domains: Vec::new(),
            require_spiffe_read: false,
        })
    }

    pub async fn open_in_memory() -> Result<Self> {
        Self::open(":memory:").await
    }

    /// Require SPIFFE X.509-SVID mTLS on directory writes (binding `/site/<caller_site>` to
    /// `resource.site_id` and `resource.address.site`), and optionally on directory reads.
    pub fn with_spiffe_auth(
        mut self,
        allowed_trust_domains: Vec<String>,
        require_spiffe_read: bool,
    ) -> Self {
        self.allowed_trust_domains = allowed_trust_domains;
        self.require_spiffe_read = require_spiffe_read;
        self
    }

    fn verify_spiffe_read(&self, peer: Option<&crate::spiffe::PeerSpiffeId>) -> FedResult<()> {
        if !self.allowed_trust_domains.is_empty() && self.require_spiffe_read {
            let peer = peer.ok_or_else(|| {
                FedError::Forbidden("Missing SPIFFE client certificate".into())
            })?;
            if !crate::spiffe::trust_domain_allowed(
                peer.0.trust_domain(),
                &self.allowed_trust_domains,
            ) {
                return Err(FedError::Forbidden(format!(
                    "Untrusted SPIFFE domain {}",
                    peer.0.trust_domain()
                )));
            }
        }
        Ok(())
    }

    fn verify_spiffe_write_site(
        &self,
        peer: Option<&crate::spiffe::PeerSpiffeId>,
        claimed_site: &str,
    ) -> FedResult<()> {
        if !self.allowed_trust_domains.is_empty() {
            let peer = peer.ok_or_else(|| {
                FedError::Forbidden("Missing SPIFFE X.509-SVID for directory write".into())
            })?;
            let caller_site = peer
                .0
                .site_id_in(&self.allowed_trust_domains)
                .ok_or_else(|| {
                    FedError::Forbidden(format!(
                        "SPIFFE ID {} is not authorized to publish site entries",
                        peer.0
                    ))
                })?;
            if claimed_site != caller_site {
                return Err(FedError::Forbidden(format!(
                    "SPIFFE site '{caller_site}' cannot modify entry for site '{claimed_site}'"
                )));
            }
        }
        Ok(())
    }

    pub fn router(self) -> axum::Router {
        use axum::{
            Extension, Json,
            extract::{Path, State},
            routing::{delete, get},
        };
        axum::Router::new()
            .route(
                "/fed/v1/health",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "service": "chobits-directory",
                        "version": env!("CARGO_PKG_VERSION"),
                    }))
                }),
            )
            .route(
                "/fed/v1/directory/sites",
                get(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>| async move {
                        dir.verify_spiffe_read(peer.as_ref().map(|p| &p.0))?;
                        let rows = sqlx::query(
                            "SELECT site_id, endpoint, public_key_b64, description, features, refreshed_at
                             FROM dir_sites
                             ORDER BY site_id ASC",
                        )
                        .fetch_all(&dir.pool)
                        .await?;
                        let mut sites = Vec::with_capacity(rows.len());
                        for row in rows {
                            let features: SiteFeatures =
                                serde_json::from_str(row.get::<&str, _>(4)).unwrap_or_default();
                            sites.push(SiteDirectoryEntry {
                                site_id: row.get(0),
                                site_uuid: None,
                                trust_domain: None,
                                endpoint: row.get(1),
                                public_key_b64: row.get(2),
                                description: row.get(3),
                                features,
                                refreshed_at: ms_to_dt(row.get(5)),
                            });
                        }
                        Ok::<_, FedError>(Json(sites))
                    },
                )
                .post(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>,
                     Json(mut entry): Json<SiteDirectoryEntry>| async move {
                        dir.verify_spiffe_write_site(
                            peer.as_ref().map(|p| &p.0),
                            &entry.site_id,
                        )?;
                        let existing_pk: Option<String> = sqlx::query_scalar(
                            "SELECT public_key_b64 FROM dir_sites WHERE site_id = $1",
                        )
                        .bind(&entry.site_id)
                        .fetch_optional(&dir.pool)
                        .await?;
                        if let Some(prev_pk) = existing_pk
                            && prev_pk != entry.public_key_b64
                        {
                            return Err(FedError::conflict(format!(
                                "Site '{}' public key mismatch with pinned directory entry",
                                entry.site_id
                            )));
                        }
                        entry.refreshed_at = Utc::now();
                        let features_str = to_json(&entry.features)?;
                        sqlx::query(
                            "INSERT INTO dir_sites
                                (site_id, endpoint, public_key_b64, description, features, refreshed_at)
                             VALUES ($1, $2, $3, $4, $5, $6)
                             ON CONFLICT (site_id) DO UPDATE SET
                                endpoint = excluded.endpoint,
                                public_key_b64 = excluded.public_key_b64,
                                description = excluded.description,
                                features = excluded.features,
                                refreshed_at = excluded.refreshed_at",
                        )
                        .bind(&entry.site_id)
                        .bind(&entry.endpoint)
                        .bind(&entry.public_key_b64)
                        .bind(&entry.description)
                        .bind(&features_str)
                        .bind(dt_to_ms(entry.refreshed_at))
                        .execute(&dir.pool)
                        .await?;
                        Ok::<_, FedError>(Json(entry))
                    },
                ),
            )
            .route(
                "/fed/v1/directory/resources",
                get(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>| async move {
                        dir.verify_spiffe_read(peer.as_ref().map(|p| &p.0))?;
                        let rows = sqlx::query(
                            "SELECT r.address, r.site_id, r.kind, r.description, r.capabilities,
                                    r.site_endpoint, r.site_public_key, r.refreshed_at,
                                    s.description, s.features
                             FROM dir_resources r
                             LEFT JOIN dir_sites s ON s.site_id = r.site_id
                             ORDER BY r.address ASC",
                        )
                        .fetch_all(&dir.pool)
                        .await?;
                        let mut list = Vec::with_capacity(rows.len());
                        for row in rows {
                            let site_desc: Option<String> = row.get(8);
                            let site_feat_raw: Option<String> = row.get(9);
                            let site_features = site_feat_raw
                                .as_deref()
                                .and_then(|s| serde_json::from_str::<SiteFeatures>(s).ok());
                            list.push(DirectoryResource {
                                address: Address::from_str(row.get::<&str, _>(0))?,
                                site_id: row.get(1),
                                kind: ResourceKind::from_str(row.get::<&str, _>(2))?,
                                description: row.get(3),
                                capabilities: parse_json(row.get::<&str, _>(4))?,
                                site_endpoint: row.get(5),
                                site_public_key: row.get(6),
                                site_description: site_desc.unwrap_or_default(),
                                site_features,
                                refreshed_at: ms_to_dt(row.get(7)),
                            });
                        }
                        Ok::<_, FedError>(Json(list))
                    },
                )
                .post(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>,
                     Json(mut resource): Json<DirectoryResource>| async move {
                        dir.verify_spiffe_write_site(
                            peer.as_ref().map(|p| &p.0),
                            &resource.site_id,
                        )?;
                        if resource.address.site != resource.site_id {
                            return Err(FedError::BadRequest(format!(
                                "Resource site_id '{}' does not match address '{}'",
                                resource.site_id, resource.address
                            )));
                        }
                        resource.refreshed_at = Utc::now();
                        let caps_str = to_json(&resource.capabilities)?;
                        sqlx::query(
                            "INSERT INTO dir_resources
                                (address, site_id, kind, description, capabilities,
                                 site_endpoint, site_public_key, refreshed_at)
                             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                             ON CONFLICT (address) DO UPDATE SET
                                site_id = excluded.site_id,
                                kind = excluded.kind,
                                description = excluded.description,
                                capabilities = excluded.capabilities,
                                site_endpoint = excluded.site_endpoint,
                                site_public_key = excluded.site_public_key,
                                refreshed_at = excluded.refreshed_at",
                        )
                        .bind(resource.address.as_canonical())
                        .bind(&resource.site_id)
                        .bind(resource.kind.as_str())
                        .bind(&resource.description)
                        .bind(&caps_str)
                        .bind(&resource.site_endpoint)
                        .bind(&resource.site_public_key)
                        .bind(dt_to_ms(resource.refreshed_at))
                        .execute(&dir.pool)
                        .await?;
                        Ok::<_, FedError>(Json(resource))
                    },
                ),
            )
            .route(
                "/fed/v1/directory/resources/{address}",
                delete(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>,
                     Path(raw_addr): Path<String>| async move {
                        let address = Address::from_str(&raw_addr)
                            .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
                        dir.verify_spiffe_write_site(
                            peer.as_ref().map(|p| &p.0),
                            &address.site,
                        )?;
                        let res = sqlx::query("DELETE FROM dir_resources WHERE address = $1")
                            .bind(address.as_canonical())
                            .execute(&dir.pool)
                            .await?;
                        Ok::<_, FedError>(Json(json!({
                            "deleted": res.rows_affected() > 0,
                            "address": address,
                        })))
                    },
                ),
            )
            .with_state(self)
    }
}
