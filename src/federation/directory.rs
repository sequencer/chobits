//! Resource discovery, publishing, and shared directory / fleet manifest synchronization.
//!
//! Publishing a 101st site to the shared directory requires no permission or config changes
//! on the first 100 sites: any site can discover and verify the new site's public key and
//! endpoint dynamically unless explicitly blocked.

use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, to_json};
use crate::federation::types::{
    Address, CorrespondentKind, DirectoryResource, FedError, FedResult, SiteConnectivity,
    SiteDirectoryEntry, SiteFeatures,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishResourceRequest {
    pub address: Address,
    pub kind: CorrespondentKind,
    pub description: String,
    #[serde(default)]
    pub capabilities: Value,
    #[serde(default)]
    pub hold_inbound: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertDirectoryResource {
    pub address: Address,
    pub site_id: String,
    pub kind: CorrespondentKind,
    pub description: String,
    #[serde(default)]
    pub capabilities: Value,
    pub site_endpoint: String,
    pub site_public_key: String,
    #[serde(default)]
    pub refreshed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSiteInfo {
    pub site_id: String,
    pub endpoint: String,
    pub public_key_b64: String,
    pub blocked: bool,
}

impl FederationEngine {
    pub fn local_site_entry(&self) -> SiteDirectoryEntry {
        SiteDirectoryEntry {
            site_id: self.site_id().to_owned(),
            site_uuid: Some(self.identity.site_uuid()),
            trust_domain: self
                .config
                .spiffe_svid
                .as_ref()
                .map(|s| s.current_spiffe_id().trust_domain().to_owned()),
            endpoint: self.config.endpoint.clone(),
            public_key_b64: self.identity.public_key_b64(),
            description: self.config.description.clone(),
            features: self.config.features.clone(),
            refreshed_at: Utc::now(),
        }
    }

    /// Upsert a site profile entry into `fed_directory_sites`.
    pub async fn upsert_directory_site(
        &self,
        entry: &SiteDirectoryEntry,
    ) -> FedResult<SiteDirectoryEntry> {
        let features_str = to_json(&entry.features)?;
        let refreshed_ms = dt_to_ms(entry.refreshed_at);
        let stored_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_directory_sites
                (site_id, remote_site_id, endpoint, public_key_b64,
                 description, features, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (site_id, remote_site_id) DO UPDATE SET
                endpoint = excluded.endpoint,
                public_key_b64 = excluded.public_key_b64,
                description = excluded.description,
                features = excluded.features,
                refreshed_at = excluded.refreshed_at
             RETURNING refreshed_at",
        )
        .bind(self.site_id())
        .bind(&entry.site_id)
        .bind(&entry.endpoint)
        .bind(&entry.public_key_b64)
        .bind(&entry.description)
        .bind(&features_str)
        .bind(refreshed_ms)
        .fetch_one(self.db.pool())
        .await?;
        let mut out = entry.clone();
        out.refreshed_at = ms_to_dt(stored_ms);
        Ok(out)
    }

    /// Publish this site's static features and human description to the shared directory.
    pub async fn publish_site_profile_to_shared_directory(&self) -> FedResult<()> {
        let Some(dir_url) = &self.config.shared_directory_url else {
            return Ok(());
        };
        let url = format!("{}/fed/v1/directory/sites", dir_url.trim_end_matches('/'));
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;
        let resp = client
            .post(&url)
            .json(&self.local_site_entry())
            .send()
            .await
            .map_err(|e| FedError::Unavailable(format!("Shared directory unreachable: {e}")))?;
        if !resp.status().is_success() && !matches!(resp.status().as_u16(), 404 | 405) {
            return Err(FedError::Unavailable(format!(
                "Shared directory sites publish returned HTTP {}",
                resp.status()
            )));
        }
        Ok(())
    }

    /// Publish this site's profile and all locally published correspondents to the shared directory.
    pub async fn publish_all_to_shared_directory(&self) -> FedResult<()> {
        let Some(dir_url) = &self.config.shared_directory_url else {
            return Ok(());
        };
        self.publish_site_profile_to_shared_directory().await?;
        let rows = sqlx::query(
            "SELECT address, kind, description, capabilities, updated_at
             FROM fed_correspondents
             WHERE site_id = $1 AND published = 1
             ORDER BY address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;
        let url = format!("{}/fed/v1/directory/resources", dir_url.trim_end_matches('/'));
        for row in rows {
            let resource = DirectoryResource {
                address: Address::from_str(row.get::<&str, _>(0))?,
                site_id: self.site_id().to_owned(),
                kind: CorrespondentKind::from_str(row.get::<&str, _>(1))?,
                description: row.get(2),
                capabilities: parse_json(row.get::<&str, _>(3))?,
                site_endpoint: self.config.endpoint.clone(),
                site_public_key: self.identity.public_key_b64(),
                site_description: self.config.description.clone(),
                site_features: Some(self.config.features.clone()),
                refreshed_at: ms_to_dt(row.get(4)),
            };
            let _ = client.post(&url).json(&resource).send().await;
        }
        Ok(())
    }

    /// Register a local correspondent (human, conversation, or service) on this site.
    /// If `published == true`, also publishes it into the local directory cache and, when
    /// configured, pushes it to the shared federation directory.
    pub async fn register_correspondent(
        &self,
        address: &Address,
        kind: CorrespondentKind,
        description: &str,
        capabilities: Value,
        published: bool,
        hold_inbound: bool,
    ) -> FedResult<DirectoryResource> {
        if address.site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Cannot register address {} on site {}",
                address,
                self.site_id()
            )));
        }
        let canonical = address.as_canonical();
        let id = uuid::Uuid::new_v4().to_string();
        let caps = if capabilities.is_null() {
            serde_json::json!({})
        } else {
            capabilities
        };
        let caps_str = to_json(&caps)?;
        let mut tx = self.db.begin_write().await?;
        self.ensure_local_name_unique_tx(&mut tx, address.short_name(), Some(&canonical))
            .await?;
        let updated_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, capabilities, published, hold_inbound)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (site_id, address) DO UPDATE SET
                kind = excluded.kind,
                description = excluded.description,
                capabilities = excluded.capabilities,
                published = excluded.published,
                hold_inbound = excluded.hold_inbound,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             RETURNING updated_at",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&canonical)
        .bind(kind.as_str())
        .bind(description)
        .bind(&caps_str)
        .bind(published)
        .bind(hold_inbound)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let refreshed_at = ms_to_dt(updated_ms);
        let resource = DirectoryResource {
            address: address.clone(),
            site_id: self.site_id().to_owned(),
            kind,
            description: description.to_owned(),
            capabilities: caps,
            site_endpoint: self.config.endpoint.clone(),
            site_public_key: self.identity.public_key_b64(),
            site_description: self.config.description.clone(),
            site_features: Some(self.config.features.clone()),
            refreshed_at,
        };
        if published {
            self.upsert_directory_resource(&UpsertDirectoryResource {
                address: resource.address.clone(),
                site_id: resource.site_id.clone(),
                kind: resource.kind,
                description: resource.description.clone(),
                capabilities: resource.capabilities.clone(),
                site_endpoint: resource.site_endpoint.clone(),
                site_public_key: resource.site_public_key.clone(),
                refreshed_at: Some(resource.refreshed_at),
            })
            .await?;
            // Best-effort publish to shared directory if configured.
            if let Some(dir_url) = &self.config.shared_directory_url {
                let _ = self.publish_site_profile_to_shared_directory().await;
                let url = format!("{}/fed/v1/directory/resources", dir_url.trim_end_matches('/'));
                if let Ok(client) = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path) {
                    let _ = client.post(&url).json(&resource).send().await;
                }
            }
        }
        Ok(resource)
    }

    /// Upsert a resource entry into this site's directory cache.
    pub async fn upsert_directory_resource(
        &self,
        entry: &UpsertDirectoryResource,
    ) -> FedResult<DirectoryResource> {
        if entry.address.site != entry.site_id {
            return Err(FedError::BadRequest(format!(
                "Directory entry site_id {} does not match address {}",
                entry.site_id, entry.address
            )));
        }
        let canonical = entry.address.as_canonical();
        let caps = if entry.capabilities.is_null() {
            serde_json::json!({})
        } else {
            entry.capabilities.clone()
        };
        let caps_str = to_json(&caps)?;
        let refreshed = entry.refreshed_at.unwrap_or_else(Utc::now);
        let refreshed_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_directory_resources
                (site_id, address, resource_site, kind, description, capabilities,
                 site_endpoint, site_public_key, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (site_id, address) DO UPDATE SET
                resource_site = excluded.resource_site,
                kind = excluded.kind,
                description = excluded.description,
                capabilities = excluded.capabilities,
                site_endpoint = excluded.site_endpoint,
                site_public_key = excluded.site_public_key,
                refreshed_at = excluded.refreshed_at
             RETURNING refreshed_at",
        )
        .bind(self.site_id())
        .bind(&canonical)
        .bind(&entry.site_id)
        .bind(entry.kind.as_str())
        .bind(&entry.description)
        .bind(&caps_str)
        .bind(&entry.site_endpoint)
        .bind(&entry.site_public_key)
        .bind(dt_to_ms(refreshed))
        .fetch_one(self.db.pool())
        .await?;
        Ok(DirectoryResource {
            address: entry.address.clone(),
            site_id: entry.site_id.clone(),
            kind: entry.kind,
            description: entry.description.clone(),
            capabilities: caps,
            site_endpoint: entry.site_endpoint.clone(),
            site_public_key: entry.site_public_key.clone(),
            site_description: String::new(),
            site_features: None,
            refreshed_at: ms_to_dt(refreshed_ms),
        })
    }

    /// Sync site profiles and resources from the configured shared directory URL (or explicit manifest URL).
    /// Enables discovering a newly published 101st site with zero config edits on existing sites.
    pub async fn sync_shared_directory(&self, override_url: Option<&str>) -> FedResult<usize> {
        let Some(base) = override_url.or(self.config.shared_directory_url.as_deref()) else {
            return Ok(0);
        };
        let base_trimmed = base.trim_end_matches('/');
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;

        // 1. Best-effort sync of site profiles (`/fed/v1/directory/sites`).
        let sites_url = format!("{base_trimmed}/fed/v1/directory/sites");
        if let Ok(resp) = client.get(&sites_url).send().await
            && resp.status().is_success()
            && let Ok(sites) = resp.json::<Vec<SiteDirectoryEntry>>().await
        {
            for site_entry in sites {
                self.upsert_directory_site(&site_entry).await?;
            }
        }

        // 2. Sync published resources (`/fed/v1/directory/resources`).
        let url = format!("{base_trimmed}/fed/v1/directory/resources");
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| FedError::Unavailable(format!("Shared directory unreachable: {e}")))?;
        if !resp.status().is_success() {
            return Err(FedError::Unavailable(format!(
                "Shared directory returned HTTP {}",
                resp.status()
            )));
        }
        let entries: Vec<DirectoryResource> = resp
            .json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid shared directory payload: {e}")))?;
        let mut count = 0;
        for item in entries {
            self.upsert_directory_resource(&UpsertDirectoryResource {
                address: item.address,
                site_id: item.site_id,
                kind: item.kind,
                description: item.description,
                capabilities: item.capabilities,
                site_endpoint: item.site_endpoint,
                site_public_key: item.site_public_key,
                refreshed_at: Some(item.refreshed_at),
            })
            .await?;
            count += 1;
        }
        Ok(count)
    }

    async fn query_cached_resources(&self, query: Option<&str>) -> FedResult<Vec<DirectoryResource>> {
        let q = query.unwrap_or("").trim().to_lowercase();
        let rows = sqlx::query(
            "SELECT r.address, r.resource_site, r.kind, r.description, r.capabilities,
                    r.site_endpoint, r.site_public_key, r.refreshed_at,
                    s.description, s.features
             FROM fed_directory_resources r
             LEFT JOIN fed_directory_sites s
               ON s.site_id = r.site_id AND s.remote_site_id = r.resource_site
             WHERE r.site_id = $1 AND r.blocked = 0
             ORDER BY r.address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let words: Vec<&str> = q.split_whitespace().collect();
        let mut results = Vec::new();
        for row in rows {
            let addr_str: String = row.get(0);
            let resource_site: String = row.get(1);
            let kind_str: String = row.get(2);
            let description: String = row.get(3);
            let capabilities = parse_json(row.get::<&str, _>(4))?;
            let site_endpoint: String = row.get(5);
            let site_public_key: String = row.get(6);
            let refreshed_at = ms_to_dt(row.get(7));
            let site_description = row.get::<Option<String>, _>(8).unwrap_or_default();
            let site_feat_raw: Option<String> = row.get(9);
            let site_features = site_feat_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<SiteFeatures>(s).ok());

            if !words.is_empty() {
                let haystack = format!(
                    "{} {} {} {} {}",
                    addr_str.to_lowercase(),
                    description.to_lowercase(),
                    capabilities.to_string().to_lowercase(),
                    site_description.to_lowercase(),
                    site_feat_raw.as_deref().unwrap_or("").to_lowercase()
                );
                if !words.iter().all(|w| haystack.contains(w)) {
                    continue;
                }
            }

            results.push(DirectoryResource {
                address: Address::from_str(&addr_str)?,
                site_id: resource_site,
                kind: CorrespondentKind::from_str(&kind_str)?,
                description,
                capabilities,
                site_endpoint,
                site_public_key,
                site_description,
                site_features,
                refreshed_at,
            });
        }
        Ok(results)
    }

    async fn query_cached_sites(&self, query: Option<&str>) -> FedResult<Vec<SiteDirectoryEntry>> {
        let q = query.unwrap_or("").trim().to_lowercase();
        let rows = sqlx::query(
            "SELECT remote_site_id, endpoint, public_key_b64, description, features, refreshed_at
             FROM fed_directory_sites
             WHERE site_id = $1 AND blocked = 0
             ORDER BY remote_site_id ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let words: Vec<&str> = q.split_whitespace().collect();
        let mut results = Vec::new();
        for row in rows {
            let remote_site_id: String = row.get(0);
            let endpoint: String = row.get(1);
            let public_key_b64: String = row.get(2);
            let description: String = row.get(3);
            let features_raw: String = row.get(4);
            let refreshed_at = ms_to_dt(row.get(5));
            let features: SiteFeatures = serde_json::from_str(&features_raw).unwrap_or_default();

            if !words.is_empty() {
                let haystack = format!(
                    "{} {} {}",
                    remote_site_id.to_lowercase(),
                    description.to_lowercase(),
                    features_raw.to_lowercase()
                );
                if !words.iter().all(|w| haystack.contains(w)) {
                    continue;
                }
            }

            results.push(SiteDirectoryEntry {
                site_id: remote_site_id,
                site_uuid: None,
                trust_domain: None,
                endpoint,
                public_key_b64,
                description,
                features,
                refreshed_at,
            });
        }
        Ok(results)
    }

    /// `discover(query)`: returns published addresses, descriptions, and site metadata.
    pub async fn discover(&self, query: Option<&str>) -> FedResult<Vec<DirectoryResource>> {
        if self.config.shared_directory_url.is_some() {
            let _ = self.sync_shared_directory(None).await;
        }
        self.query_cached_resources(query).await
    }

    /// Return known sites (including static features and human description) matching `query`.
    pub async fn discover_sites(&self, query: Option<&str>) -> FedResult<Vec<SiteDirectoryEntry>> {
        if self.config.shared_directory_url.is_some() {
            let _ = self.sync_shared_directory(None).await;
        }
        self.query_cached_sites(query).await
    }

    /// Sync once from shared directory and return matching `(sites, resources)`.
    pub async fn discover_all(
        &self,
        query: Option<&str>,
    ) -> FedResult<(Vec<SiteDirectoryEntry>, Vec<DirectoryResource>)> {
        if self.config.shared_directory_url.is_some() {
            let _ = self.sync_shared_directory(None).await;
        }
        let sites = self.query_cached_sites(query).await?;
        let resources = self.query_cached_resources(query).await?;
        Ok((sites, resources))
    }

    /// Block or unblock a site or address in the local directory.
    pub async fn set_resource_blocked(&self, address: &Address, blocked: bool) -> FedResult<()> {
        sqlx::query(
            "UPDATE fed_directory_resources SET blocked = $3
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(address.as_canonical())
        .bind(blocked)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// Resolve a peer site's endpoint and ML-DSA-44 public key (trying local cache first,
    /// then syncing from shared directory if unknown so newly published sites work seamlessly).
    pub async fn resolve_peer_site(&self, target_site: &str) -> FedResult<PeerSiteInfo> {
        if target_site == self.site_id() {
            return Ok(PeerSiteInfo {
                site_id: self.site_id().to_owned(),
                endpoint: self.config.endpoint.clone(),
                public_key_b64: self.identity.public_key_b64(),
                blocked: false,
            });
        }
        if let Some(peer) = self.lookup_peer_site_cached(target_site).await? {
            return Ok(peer);
        }
        if self.config.shared_directory_url.is_some() {
            let _ = self.sync_shared_directory(None).await;
            if let Some(peer) = self.lookup_peer_site_cached(target_site).await? {
                return Ok(peer);
            }
        }
        Err(FedError::NotFound(format!(
            "Unknown peer site: {target_site}"
        )))
    }

    /// Probe a target Misakas server's public `/fed/v1/health` endpoint.
    pub async fn check_site_health(&self, target_site: &str) -> SiteConnectivity {
        if target_site == self.site_id() {
            return SiteConnectivity {
                site_id: self.site_id().to_owned(),
                endpoint: self.config.endpoint.clone(),
                reachable: true,
                status_code: Some(200),
                latency_ms: Some(0),
                error: None,
            };
        }
        let peer = match self.resolve_peer_site(target_site).await {
            Ok(p) => p,
            Err(err) => {
                return SiteConnectivity {
                    site_id: target_site.to_owned(),
                    endpoint: String::new(),
                    reachable: false,
                    status_code: None,
                    latency_ms: None,
                    error: Some(err.to_string()),
                };
            }
        };
        if peer.blocked {
            return SiteConnectivity {
                site_id: target_site.to_owned(),
                endpoint: peer.endpoint,
                reachable: false,
                status_code: None,
                latency_ms: None,
                error: Some(format!("Site '{target_site}' is blocked in local directory")),
            };
        }
        let health_url = format!("{}/fed/v1/health", peer.endpoint.trim_end_matches('/'));
        let spiffe_path = format!("/site/{target_site}");
        let client = match self.http_client_for_spiffe_path(&spiffe_path) {
            Ok(c) => c,
            Err(err) => {
                return SiteConnectivity {
                    site_id: target_site.to_owned(),
                    endpoint: peer.endpoint,
                    reachable: false,
                    status_code: None,
                    latency_ms: None,
                    error: Some(err.to_string()),
                };
            }
        };
        let start = Instant::now();
        match client
            .get(&health_url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let latency_ms = start.elapsed().as_millis() as u64;
                let reachable = resp.status().is_success();
                SiteConnectivity {
                    site_id: target_site.to_owned(),
                    endpoint: peer.endpoint,
                    reachable,
                    status_code: Some(code),
                    latency_ms: Some(latency_ms),
                    error: if reachable {
                        None
                    } else {
                        Some(format!("Health endpoint returned HTTP {code}"))
                    },
                }
            }
            Err(err) => SiteConnectivity {
                site_id: target_site.to_owned(),
                endpoint: peer.endpoint,
                reachable: false,
                status_code: None,
                latency_ms: Some(start.elapsed().as_millis() as u64),
                error: Some(err.to_string()),
            },
        }
    }

    async fn lookup_peer_site_cached(&self, target_site: &str) -> FedResult<Option<PeerSiteInfo>> {
        if let Some(row) = sqlx::query(
            "SELECT site_endpoint, site_public_key, MIN(blocked) != 0
             FROM fed_directory_resources
             WHERE site_id = $1 AND resource_site = $2
             GROUP BY site_endpoint, site_public_key
             ORDER BY MAX(refreshed_at) DESC
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(target_site)
        .fetch_optional(self.db.pool())
        .await?
        {
            return Ok(Some(PeerSiteInfo {
                site_id: target_site.to_owned(),
                endpoint: row.get(0),
                public_key_b64: row.get(1),
                blocked: row.get::<i64, _>(2) != 0,
            }));
        }
        let row = sqlx::query(
            "SELECT endpoint, public_key_b64, blocked
             FROM fed_directory_sites
             WHERE site_id = $1 AND remote_site_id = $2
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(target_site)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(|r| PeerSiteInfo {
            site_id: target_site.to_owned(),
            endpoint: r.get(0),
            public_key_b64: r.get(1),
            blocked: r.get::<i64, _>(2) != 0,
        }))
    }
}
