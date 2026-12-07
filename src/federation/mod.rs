//! Misakas Federation Agent Framework (`docs/harness-design.md`).
//!
//! One message model, one execution queue per site, PostgreSQL-backed durable state,
//! signed JSON envelopes over HTTP/HTTPS, human stop-control gates, fenced worker leases,
//! and portable canonical history for cross-harness handoff (`misaka-codex` <-> `misaka-meka`).

pub mod crypto;
pub mod db;
pub mod directory;
pub mod gate;
pub mod http;
pub mod mail;
pub mod outbox;
pub mod types;
pub mod worker_api;

use crate::config::SiteSettings;
use crate::spiffe::SpiffeTransport;
use anyhow::Result;
use chrono::{DateTime, Utc};
use crypto::SiteIdentity;
use db::FedDb;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};
use typed_builder::TypedBuilder;
use types::{Actor, Address, CorrespondentKind, FedError, FedResult};
use uuid::Uuid;

/// Configuration for a Misakas federation site server.
#[derive(Debug, Clone, TypedBuilder)]
pub struct SiteConfig {
    #[builder(setter(into))]
    pub site_id: String,
    /// Reachable base HTTP(S) URL peers use to reach this site (e.g. `http://127.0.0.1:8787`).
    #[builder(setter(into))]
    pub endpoint: String,
    /// PostgreSQL connection string owned exclusively by this site server.
    #[builder(setter(into))]
    pub database_url: String,
    /// Optional shared directory / fleet manifest URL for dynamic resource discovery.
    #[builder(default, setter(into))]
    pub shared_directory_url: Option<String>,
    /// Optional path to persist/load the site's ML-DSA-44 seed. If None, uses `signing_seed_b64` or generates one.
    #[builder(default, setter(into))]
    pub key_path: Option<PathBuf>,
    /// Optional base64 ML-DSA-44 seed (useful for deterministic configs or restarts in tests).
    #[builder(default, setter(into))]
    pub signing_seed_b64: Option<String>,
    /// Bearer token required on `/fed/v1/worker/*` endpoints (if None, loopback dev mode allows local workers).
    #[builder(default, setter(into))]
    pub worker_token: Option<String>,
    /// Outbox polling interval.
    #[builder(default = Duration::from_millis(250))]
    pub outbox_poll_interval: Duration,
    /// Lease sweeper interval.
    #[builder(default = Duration::from_secs(2))]
    pub lease_sweep_interval: Duration,
    /// Optional automatic compaction trigger: max uncompacted completed turns before queuing `/compact`.
    #[builder(default, setter(into))]
    pub auto_compact_max_turns: Option<usize>,
    /// Optional automatic compaction trigger: max uncompacted canonical characters before queuing `/compact`.
    #[builder(default, setter(into))]
    pub auto_compact_max_chars: Option<usize>,
    /// Optional hot-reloading SPIFFE X.509-SVID source for mTLS peering, directory, and worker auth.
    #[builder(default, setter(into))]
    pub spiffe_svid: Option<Arc<crate::spiffe::SpiffeSvidSource>>,
    /// Trust domains authorized to connect over SPIFFE mTLS (defaults to local SVID trust domain if empty).
    #[builder(default)]
    pub spiffe_trust_domains: Vec<String>,
    /// Require verified SPIFFE `/site/<origin_site>` mTLS identity on `/fed/v1/inbox` and `/fed/v1/peer/*`.
    #[builder(default)]
    pub require_spiffe_peers: bool,
    /// Require verified SPIFFE `/worker/<site_id>/<name>` mTLS identity on `/fed/v1/worker/*`.
    #[builder(default)]
    pub require_spiffe_workers: bool,
    /// Expected SPIFFE path of the shared directory service (default `/directory`).
    #[builder(default = "/directory".to_owned(), setter(into))]
    pub directory_spiffe_path: String,
}

/// Live event broadcast on a conversation's SSE channel (ephemeral; durable state lives in PG).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveEvent {
    pub seq: i64,
    pub turn_id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub emitted_at: DateTime<Utc>,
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
            .endpoint(
                settings
                    .endpoint
                    .clone()
                    .unwrap_or_else(|| format!("{scheme}://{local}")),
            )
            .database_url(&settings.database_url)
            .key_path(settings.state_dir.join("site-ml-dsa-44.key"))
            .shared_directory_url(settings.directory_url.clone())
            .worker_token(settings.worker_token.clone())
            .auto_compact_max_turns(settings.compact_turns)
            .auto_compact_max_chars(settings.compact_chars)
            .spiffe_svid(transport.svid.clone())
            .spiffe_trust_domains(transport.domains.clone())
            .require_spiffe_peers(tls && settings.require_peers)
            .require_spiffe_workers(tls && settings.require_workers);
        match settings.directory_path.as_deref() {
            Some(path) if tls => builder.directory_spiffe_path(path).build(),
            _ => builder.build(),
        }
    }
}

/// Site-scoped federation engine: owns this site's PostgreSQL access, ML-DSA-44 identity,
/// durable outbox notifications, and ephemeral live event channels.
#[derive(Clone)]
pub struct FederationEngine {
    pub config: Arc<SiteConfig>,
    pub identity: Arc<SiteIdentity>,
    pub db: FedDb,
    pub http_client: reqwest::Client,
    peer_clients: Arc<Mutex<HashMap<String, reqwest::Client>>>,
    outbox_notify: Arc<Notify>,
    live_channels: Arc<Mutex<HashMap<String, broadcast::Sender<LiveEvent>>>>,
}

impl FederationEngine {
    /// Open the site's PostgreSQL schema, initialize ML-DSA-44 identity, record site metadata,
    /// and run startup recovery (sweeping expired leases and admitting waiting requests).
    pub async fn open(mut config: SiteConfig) -> Result<Self> {
        if config.require_spiffe_peers || config.require_spiffe_workers {
            anyhow::ensure!(
                config.spiffe_svid.is_some(),
                "SPIFFE enforcement enabled without an initialized SpiffeSvidSource"
            );
        }
        if let Some(svid) = &config.spiffe_svid
            && config.spiffe_trust_domains.is_empty()
        {
            config.spiffe_trust_domains =
                vec![svid.current_spiffe_id().trust_domain().to_owned()];
        }

        let identity = if let Some(seed) = &config.signing_seed_b64 {
            SiteIdentity::from_seed_b64(&config.site_id, seed)?
        } else if let Some(path) = &config.key_path {
            SiteIdentity::load_or_create(&config.site_id, path)?
        } else {
            SiteIdentity::generate(&config.site_id)
        };

        let db = FedDb::open(&config.database_url).await?;
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?;

        let engine = Self {
            config: Arc::new(config),
            identity: Arc::new(identity),
            db,
            http_client,
            peer_clients: Arc::new(Mutex::new(HashMap::new())),
            outbox_notify: Arc::new(Notify::new()),
            live_channels: Arc::new(Mutex::new(HashMap::new())),
        };

        // Persist site config row.
        let client = engine.db.connect().await?;
        client
            .execute(
                "INSERT INTO fed_site_config (site_id, public_key_b64, endpoint)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (site_id) DO UPDATE SET
                    public_key_b64 = EXCLUDED.public_key_b64,
                    endpoint = EXCLUDED.endpoint,
                    updated_at = now()",
                &[
                    &engine.site_id(),
                    &engine.identity.public_key_b64(),
                    &engine.config.endpoint,
                ],
            )
            .await?;

        // Run startup recovery: sweep expired leases & admit waiting requests.
        // Never touches legacy `misakas_prompt_submissions`.
        engine.recover_on_startup().await?;
        Ok(engine)
    }

    pub fn site_id(&self) -> &str {
        &self.config.site_id
    }

    pub fn public_key_b64(&self) -> String {
        self.identity.public_key_b64()
    }

    pub fn notify_outbox(&self) {
        self.outbox_notify.notify_one();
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

    /// Spawn background outbox dispatcher and database-time lease sweeper loops.
    pub fn spawn_background_tasks(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let outbox_engine = self.clone();
        let outbox_handle = tokio::spawn(async move {
            let interval = outbox_engine.config.outbox_poll_interval;
            loop {
                if let Err(err) = outbox_engine.flush_outbox_once().await {
                    tracing::warn!(site = outbox_engine.site_id(), error = %err, "Outbox flush failed");
                }
                tokio::select! {
                    _ = outbox_engine.outbox_notify.notified() => {}
                    _ = tokio::time::sleep(interval) => {}
                }
            }
        });

        let lease_engine = self.clone();
        let lease_handle = tokio::spawn(async move {
            let interval = lease_engine.config.lease_sweep_interval;
            loop {
                tokio::time::sleep(interval).await;
                if let Err(err) = lease_engine.sweep_expired_leases().await {
                    tracing::warn!(site = lease_engine.site_id(), error = %err, "Lease sweep failed");
                }
            }
        });

        vec![outbox_handle, lease_handle]
    }

    /// Map an external verified `(issuer, subject)` human identity to a local user ID & address
    /// (`docs/harness-design.md` Section 7).
    pub async fn ensure_human_user(
        &self,
        issuer: &str,
        subject: &str,
        local_name: &str,
        display_name: &str,
    ) -> FedResult<Actor> {
        let address = Address::new(local_name, self.site_id())
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let canonical = address.as_canonical();
        let mut client = self.db.connect().await?;
        let tx = client.transaction().await?;
        let user_id = Uuid::new_v4();
        let row = tx
            .query_one(
                "INSERT INTO fed_users (id, site_id, issuer, subject, address, display_name)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (site_id, issuer, subject) DO UPDATE SET
                    display_name = EXCLUDED.display_name
                 RETURNING id, address",
                &[
                    &user_id,
                    &self.site_id(),
                    &issuer,
                    &subject,
                    &canonical,
                    &display_name,
                ],
            )
            .await?;
        let resolved_id: Uuid = row.get(0);
        let resolved_addr_str: String = row.get(1);
        let resolved_addr = Address::from_str(&resolved_addr_str)?;

        let corr_id = Uuid::new_v4();
        tx.execute(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, published)
             VALUES ($1, $2, $3, 'human', $4, false)
             ON CONFLICT (site_id, address) DO NOTHING",
            &[&corr_id, &self.site_id(), &resolved_addr_str, &display_name],
        )
        .await?;
        tx.commit().await?;

        Ok(Actor {
            address: resolved_addr,
            is_human: true,
            user_id: Some(resolved_id),
        })
    }

    /// Resolve an external `(issuer, subject)` pair to a local human actor.
    pub async fn resolve_human_identity(
        &self,
        issuer: &str,
        subject: &str,
    ) -> FedResult<Option<Actor>> {
        let client = self.db.connect().await?;
        let row = client
            .query_opt(
                "SELECT id, address FROM fed_users
                 WHERE site_id = $1 AND issuer = $2 AND subject = $3",
                &[&self.site_id(), &issuer, &subject],
            )
            .await?;
        match row {
            Some(r) => Ok(Some(Actor {
                user_id: Some(r.get(0)),
                address: Address::from_str(r.get::<_, &str>(1))?,
                is_human: true,
            })),
            None => Ok(None),
        }
    }

    /// Resolve any local correspondent address as an actor.
    pub async fn resolve_local_actor(&self, address: &Address) -> FedResult<Actor> {
        if address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Address {} does not belong to site {}",
                address,
                self.site_id()
            )));
        }
        let client = self.db.connect().await?;
        let row = client
            .query_opt(
                "SELECT kind FROM fed_correspondents WHERE site_id = $1 AND address = $2",
                &[&self.site_id(), &address.as_canonical()],
            )
            .await?
            .ok_or_else(|| {
                FedError::Unauthorized(format!("Unknown local actor: {address}"))
            })?;
        let kind = CorrespondentKind::from_str(row.get::<_, &str>(0))?;
        let user_id = if kind == CorrespondentKind::Human {
            client
                .query_opt(
                    "SELECT id FROM fed_users WHERE site_id = $1 AND address = $2",
                    &[&self.site_id(), &address.as_canonical()],
                )
                .await?
                .map(|r| r.get(0))
        } else {
            None
        };
        Ok(Actor {
            address: address.clone(),
            is_human: kind == CorrespondentKind::Human,
            user_id,
        })
    }

    /// Subscribe to live ephemeral events for a conversation.
    pub fn subscribe_live(&self, conversation_address: &str) -> broadcast::Receiver<LiveEvent> {
        let mut map = self.live_channels.lock().unwrap();
        let tx = map
            .entry(conversation_address.to_owned())
            .or_insert_with(|| broadcast::channel(256).0);
        tx.subscribe()
    }

    /// Broadcast a durable/ephemeral live event to connected SSE subscribers.
    pub fn publish_live_event(
        &self,
        conversation_address: &str,
        seq: i64,
        turn_id: Uuid,
        kind: &str,
        payload: &Value,
    ) {
        let map = self.live_channels.lock().unwrap();
        if let Some(tx) = map.get(conversation_address) {
            let _ = tx.send(LiveEvent {
                seq,
                turn_id,
                kind: kind.to_owned(),
                payload: payload.clone(),
                emitted_at: Utc::now(),
            });
        }
    }
}

/// Lightweight shared federation directory / fleet manifest service.
/// Sites publish resources to `POST /fed/v1/directory/resources` and discover resources via
/// `GET /fed/v1/directory/resources`. Adding a 101st site requires zero edits on existing peers!
#[derive(Clone, Default)]
pub struct SharedDirectoryService {
    entries: Arc<Mutex<HashMap<String, types::DirectoryResource>>>,
    allowed_trust_domains: Vec<String>,
    require_spiffe_read: bool,
}

impl SharedDirectoryService {
    pub fn new() -> Self {
        Self::default()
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

    pub fn router(self) -> axum::Router {
        use axum::{Extension, Json, extract::State, routing::get};
        axum::Router::new()
            .route(
                "/fed/v1/directory/resources",
                get(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>| async move {
                        if !dir.allowed_trust_domains.is_empty() && dir.require_spiffe_read {
                            let peer = peer.ok_or_else(|| {
                                FedError::Forbidden("Missing SPIFFE client certificate".into())
                            })?;
                            if !crate::spiffe::trust_domain_allowed(
                                peer.0.0.trust_domain(),
                                &dir.allowed_trust_domains,
                            ) {
                                return Err(FedError::Forbidden(format!(
                                    "Untrusted SPIFFE domain {}",
                                    peer.0.0.trust_domain()
                                )));
                            }
                        }
                        let list: Vec<_> = dir.entries.lock().unwrap().values().cloned().collect();
                        Ok::<_, FedError>(Json(list))
                    },
                )
                .post(
                    |State(dir): State<SharedDirectoryService>,
                     peer: Option<Extension<crate::spiffe::PeerSpiffeId>>,
                     Json(mut resource): Json<types::DirectoryResource>| async move {
                        if !dir.allowed_trust_domains.is_empty() {
                            let peer = peer.ok_or_else(|| {
                                FedError::Forbidden(
                                    "Missing SPIFFE X.509-SVID for directory publish".into(),
                                )
                            })?;
                            let caller_site = peer
                                .0
                                .0
                                .site_id_in(&dir.allowed_trust_domains)
                                .ok_or_else(|| {
                                    FedError::Forbidden(format!(
                                        "SPIFFE ID {} is not authorized to publish site resources",
                                        peer.0.0
                                    ))
                                })?;
                            if resource.site_id != caller_site || resource.address.site != caller_site
                            {
                                return Err(FedError::Forbidden(format!(
                                    "SPIFFE site '{caller_site}' cannot publish resource for '{}' ({})",
                                    resource.address, resource.site_id
                                )));
                            }
                        }
                        resource.refreshed_at = Utc::now();
                        dir.entries
                            .lock()
                            .unwrap()
                            .insert(resource.address.as_canonical(), resource.clone());
                        Ok::<_, FedError>(Json(resource))
                    },
                ),
            )
            .with_state(self)
    }
}
