//! Resource discovery, publishing, and shared directory / fleet manifest synchronization
//! (`docs/server-spec.md` §3.2).

use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, to_json};
use crate::federation::types::{
    Address, ResourceKind, DirectoryResource, FedError, FedResult, SiteConnectivity,
    SiteDirectoryEntry, SiteFeatures,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqliteConnection};
use std::str::FromStr;
use std::time::{Duration, Instant};

/// Single-flight remote directory sync cooldown on cache misses (§3.2).
pub const DIRECTORY_SYNC_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishResourceRequest {
    pub address: Address,
    pub kind: ResourceKind,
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
    pub kind: ResourceKind,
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
    /// Read a peer's advertised `features.share_origin` from `directory_sites`, if present.
    pub async fn peer_share_origin(&self, peer_site_id: &str) -> FedResult<Option<String>> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT features FROM directory_sites WHERE site_id = $1 AND remote_site_id = $2",
        )
        .bind(self.site_id())
        .bind(peer_site_id)
        .fetch_optional(self.db.pool())
        .await?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            return Ok(None);
        };
        Ok(val
            .get("share_origin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_owned()))
    }

    pub fn local_site_entry(&self) -> SiteDirectoryEntry {
        let mut features = self.config.features.clone();
        features.protocol_version = Some(crate::federation::types::PROTOCOL_VERSION);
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
            features,
            refreshed_at: Utc::now(),
        }
    }

    /// Upsert a site profile entry into `directory_sites`.
    /// Rejects unsigned overwrites of pinned peers (`site_pins`) or conflicting directory keys (§3.2).
    pub async fn upsert_directory_site(
        &self,
        entry: &SiteDirectoryEntry,
    ) -> FedResult<SiteDirectoryEntry> {
        let mut tx = self.db.begin_write().await?;
        let out = self.upsert_directory_site_tx(&mut *tx, entry).await?;
        tx.commit().await?;
        Ok(out)
    }

    pub(crate) async fn upsert_directory_site_tx(
        &self,
        tx: &mut SqliteConnection,
        entry: &SiteDirectoryEntry,
    ) -> FedResult<SiteDirectoryEntry> {
        if let Some(pin) = self.resolve_pinned_peer_tx(tx, &entry.site_id).await? {
            if pin.public_key_b64 != entry.public_key_b64 {
                return Err(FedError::conflict(format!(
                    "Cannot overwrite pinned peer '{}' public key via unsigned directory entry",
                    entry.site_id
                )));
            }
            // Pinned peer: NEVER overwrite endpoint, trust_domain, site_uuid, or public_key_b64.
            // Only authenticated pairing may set or clear a pinned transfer origin.
            let mut features = entry.features.clone();
            features.share_origin = sqlx::query_scalar::<_, Option<String>>(
                "SELECT json_extract(features, '$.share_origin') FROM directory_sites
                 WHERE site_id = $1 AND remote_site_id = $2",
            )
            .bind(self.site_id())
            .bind(&entry.site_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            let features_str = to_json(&features)?;
            let refreshed_ms = dt_to_ms(entry.refreshed_at);
            let stored_ms: i64 = sqlx::query_scalar(
                "INSERT INTO directory_sites
                    (site_id, remote_site_id, endpoint, public_key_b64, site_uuid, trust_domain,
                     description, features, refreshed_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (site_id, remote_site_id) DO UPDATE SET
                    description = excluded.description,
                    features = excluded.features,
                    refreshed_at = excluded.refreshed_at
                 RETURNING refreshed_at",
            )
            .bind(self.site_id())
            .bind(&entry.site_id)
            .bind(if pin.endpoint.is_empty() {
                &entry.endpoint
            } else {
                &pin.endpoint
            })
            .bind(&pin.public_key_b64)
            .bind(pin.site_uuid.map(|u| u.to_string()))
            .bind(pin.trust_domain.as_deref())
            .bind(&entry.description)
            .bind(&features_str)
            .bind(refreshed_ms)
            .fetch_one(&mut *tx)
            .await?;

            let mut out = entry.clone();
            if !pin.endpoint.is_empty() {
                out.endpoint = pin.endpoint;
            }
            out.features = features;
            out.public_key_b64 = pin.public_key_b64;
            out.site_uuid = pin.site_uuid;
            out.trust_domain = pin.trust_domain;
            out.refreshed_at = ms_to_dt(stored_ms);
            return Ok(out);
        }

        // Unpinned site: prevent silent key substitution if already cached (except self-site refresh).
        if entry.site_id != self.site_id()
            && let Some(existing_pk) = sqlx::query_scalar::<_, String>(
                "SELECT public_key_b64 FROM directory_sites
                 WHERE site_id = $1 AND remote_site_id = $2",
            )
            .bind(self.site_id())
            .bind(&entry.site_id)
            .fetch_optional(&mut *tx)
            .await?
            && existing_pk != entry.public_key_b64
        {
            return Err(FedError::conflict(format!(
                "Directory public key mismatch for site '{}' (unsigned key overwrite rejected)",
                entry.site_id
            )));
        }

        let features_str = to_json(&entry.features)?;
        let refreshed_ms = dt_to_ms(entry.refreshed_at);
        let uuid_str = entry.site_uuid.map(|u| u.to_string());
        let stored_ms: i64 = sqlx::query_scalar(
            "INSERT INTO directory_sites
                (site_id, remote_site_id, endpoint, public_key_b64, site_uuid, trust_domain,
                 description, features, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (site_id, remote_site_id) DO UPDATE SET
                endpoint = excluded.endpoint,
                public_key_b64 = excluded.public_key_b64,
                site_uuid = COALESCE(excluded.site_uuid, directory_sites.site_uuid),
                trust_domain = COALESCE(excluded.trust_domain, directory_sites.trust_domain),
                description = excluded.description,
                features = excluded.features,
                refreshed_at = excluded.refreshed_at
             RETURNING refreshed_at",
        )
        .bind(self.site_id())
        .bind(&entry.site_id)
        .bind(&entry.endpoint)
        .bind(&entry.public_key_b64)
        .bind(uuid_str.as_deref())
        .bind(entry.trust_domain.as_deref())
        .bind(&entry.description)
        .bind(&features_str)
        .bind(refreshed_ms)
        .fetch_one(&mut *tx)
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

    /// Publish this site's profile and non-archived, non-local-only published resources
    /// to the shared directory (§3.2).
    pub async fn publish_all_to_shared_directory(&self) -> FedResult<()> {
        let Some(dir_url) = &self.config.shared_directory_url else {
            return Ok(());
        };
        self.publish_site_profile_to_shared_directory().await?;
        let rows = sqlx::query(
            "SELECT c.address, c.kind, c.description, c.capabilities, c.refreshed_at
             FROM directory_resources c
             WHERE c.site_id = $1 AND c.resource_site = $1 AND c.blocked = 0
               AND NOT EXISTS (
                   SELECT 1 FROM agent_policies p
                   WHERE p.site_id = c.site_id
                     AND p.agent_address = c.address
                     AND p.access_mode = 'local'
               )
             ORDER BY c.address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;
        let url = format!(
            "{}/fed/v1/directory/resources",
            dir_url.trim_end_matches('/')
        );
        for row in rows {
            let addr = Address::from_str(row.get::<&str, _>(0))?;
            // Double check Studio agent archival/policy if an Agent Account.
            if let Some(id) = addr.discriminator_id()
                && let Some(arch) = sqlx::query_scalar::<_, i64>(
                    "SELECT archived FROM agents WHERE site_id = $1 AND agent_id = $2",
                )
                .bind(self.site_id())
                .bind(id)
                .fetch_optional(self.db.pool())
                .await?
                && arch != 0
            {
                continue;
            }
            let resource = DirectoryResource {
                address: addr,
                site_id: self.site_id().to_owned(),
                kind: ResourceKind::from_str(row.get::<&str, _>(1))?,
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

    /// Unpublish an account/resource from local directory storage inside a write transaction (§1.5.5).
    pub(crate) async fn unpublish_directory_resources_tx(
        &self,
        tx: &mut SqliteConnection,
        address: &str,
    ) -> FedResult<()> {
        sqlx::query(
            "DELETE FROM directory_resources WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(address)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    /// Best-effort remote shared directory deletion after account deletion (§1.5.5).
    pub async fn sync_directory_unpublication(&self, address: &Address) -> FedResult<()> {
        let Some(dir_url) = &self.config.shared_directory_url else {
            return Ok(());
        };
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;
        let url = format!(
            "{}/fed/v1/directory/resources/{}",
            dir_url.trim_end_matches('/'),
            address.as_canonical()
        );
        let _ = client.delete(&url).send().await;
        Ok(())
    }

    /// Publish a local resource (human, agent, or worker service) on this site.
    /// Excludes `Archived` accounts and `access_mode == "local"` resources from directory publication (§3.2).
    pub async fn publish_local_resource(
        &self,
        address: &Address,
        kind: ResourceKind,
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
        let _id = uuid::Uuid::new_v4().to_string();
        let caps = if capabilities.is_null() {
            serde_json::json!({})
        } else {
            capabilities
        };
        let caps_str = to_json(&caps)?;
        let mut tx = self.db.begin_write().await?;
        self.ensure_local_name_unique_tx(&mut tx, address.short_name(), Some(&canonical))
            .await?;

        let is_local_only = self
            .load_agent_policy_tx(&mut tx, address)
            .await?
            .is_some_and(|p| p.access_mode == "local");
        let is_archived = if let Some(id) = address.discriminator_id() {
            sqlx::query_scalar::<_, i64>(
                "SELECT archived FROM agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0)
                != 0
        } else {
            false
        };
        let effective_published = published && !is_local_only && !is_archived;

        let updated_ms = dt_to_ms(Utc::now());
        if effective_published {
            sqlx::query(
                "INSERT INTO directory_resources
                    (site_id, address, resource_site, kind, description, capabilities,
                     site_endpoint, site_public_key, blocked, refreshed_at)
                 VALUES ($1, $2, $1, $3, $4, $5, $6, $7, 0, $8)
                 ON CONFLICT (site_id, address) DO UPDATE SET
                    kind = excluded.kind,
                    description = excluded.description,
                    capabilities = excluded.capabilities,
                    site_endpoint = excluded.site_endpoint,
                    site_public_key = excluded.site_public_key,
                    refreshed_at = excluded.refreshed_at",
            )
            .bind(self.site_id())
            .bind(&canonical)
            .bind(kind.as_str())
            .bind(description)
            .bind(&caps_str)
            .bind(&self.config.endpoint)
            .bind(self.identity.public_key_b64())
            .bind(updated_ms)
            .execute(&mut *tx)
            .await?;
        }
        let _ = hold_inbound;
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
        if effective_published {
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
            if let Some(dir_url) = &self.config.shared_directory_url {
                let _ = self.publish_site_profile_to_shared_directory().await;
                let url = format!(
                    "{}/fed/v1/directory/resources",
                    dir_url.trim_end_matches('/')
                );
                if let Ok(client) =
                    self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)
                {
                    let _ = client.post(&url).json(&resource).send().await;
                }
            }
        }
        Ok(resource)
    }

    /// Upsert a resource entry into this site's directory cache.
    /// Rejects unsigned overwrites of pinned peer keys/endpoints (§3.2).
    pub async fn upsert_directory_resource(
        &self,
        entry: &UpsertDirectoryResource,
    ) -> FedResult<DirectoryResource> {
        let mut tx = self.db.begin_write().await?;
        let res = self.upsert_directory_resource_tx(&mut *tx, entry).await?;
        tx.commit().await?;
        Ok(res)
    }

    pub(crate) async fn upsert_directory_resource_tx(
        &self,
        tx: &mut SqliteConnection,
        entry: &UpsertDirectoryResource,
    ) -> FedResult<DirectoryResource> {
        if entry.address.site != entry.site_id {
            return Err(FedError::BadRequest(format!(
                "Directory entry site_id {} does not match address {}",
                entry.site_id, entry.address
            )));
        }

        let mut effective_endpoint = entry.site_endpoint.clone();
        let mut effective_pubkey = entry.site_public_key.clone();

        if let Some(pin) = self.resolve_pinned_peer_tx(tx, &entry.site_id).await? {
            if pin.public_key_b64 != entry.site_public_key {
                return Err(FedError::conflict(format!(
                    "Cannot overwrite pinned peer '{}' key via unsigned directory resource",
                    entry.site_id
                )));
            }
            if !pin.endpoint.is_empty() {
                effective_endpoint = pin.endpoint;
            }
            effective_pubkey = pin.public_key_b64;
        } else if entry.site_id != self.site_id()
            && let Some(existing_pk) = sqlx::query_scalar::<_, String>(
                "SELECT public_key_b64 FROM directory_sites
                 WHERE site_id = $1 AND remote_site_id = $2",
            )
            .bind(self.site_id())
            .bind(&entry.site_id)
            .fetch_optional(&mut *tx)
            .await?
            && existing_pk != entry.site_public_key
        {
            return Err(FedError::conflict(format!(
                "Directory resource public key mismatch for site '{}'",
                entry.site_id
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
            "INSERT INTO directory_resources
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
        .bind(&effective_endpoint)
        .bind(&effective_pubkey)
        .bind(dt_to_ms(refreshed))
        .fetch_one(&mut *tx)
        .await?;

        Ok(DirectoryResource {
            address: entry.address.clone(),
            site_id: entry.site_id.clone(),
            kind: entry.kind,
            description: entry.description.clone(),
            capabilities: caps,
            site_endpoint: effective_endpoint,
            site_public_key: effective_pubkey,
            site_description: String::new(),
            site_features: None,
            refreshed_at: ms_to_dt(refreshed_ms),
        })
    }

    /// Sync site profiles and resources from the configured shared directory URL (or explicit manifest URL).
    /// Never overwrites pinned peer `endpoint`, `trust_domain`, `site_uuid`, or `public_key_b64` (§3.2).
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
                if let Err(err) = self.upsert_directory_site(&site_entry).await {
                    tracing::warn!(
                        site = %site_entry.site_id,
                        error = %err,
                        "Ignored conflicting/unsigned directory site entry"
                    );
                }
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
            match self
                .upsert_directory_resource(&UpsertDirectoryResource {
                    address: item.address.clone(),
                    site_id: item.site_id.clone(),
                    kind: item.kind,
                    description: item.description,
                    capabilities: item.capabilities,
                    site_endpoint: item.site_endpoint,
                    site_public_key: item.site_public_key,
                    refreshed_at: Some(item.refreshed_at),
                })
                .await
            {
                Ok(_) => count += 1,
                Err(err) => {
                    tracing::warn!(
                        address = %item.address,
                        error = %err,
                        "Ignored conflicting/unsigned directory resource entry"
                    );
                }
            }
        }
        Ok(count)
    }

    async fn sync_shared_directory_if_cooldown_elapsed(&self) {
        if self.config.shared_directory_url.is_none() {
            return;
        }
        let mut guard = self.directory_sync_state.lock().await;
        if let Some(last) = *guard
            && last.elapsed() < DIRECTORY_SYNC_COOLDOWN
        {
            return;
        }
        *guard = Some(Instant::now());
        let _ = self.sync_shared_directory(None).await;
    }

    async fn query_cached_resources(&self, query: Option<&str>) -> FedResult<Vec<DirectoryResource>> {
        let q = query.unwrap_or("").trim().to_lowercase();
        let rows = sqlx::query(
            "SELECT r.address, r.resource_site, r.kind, r.description, r.capabilities,
                    r.site_endpoint, r.site_public_key, r.refreshed_at,
                    s.description, s.features
             FROM directory_resources r
             LEFT JOIN directory_sites s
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
                    "{} {} {} {} {} {} {}",
                    addr_str.to_lowercase(),
                    resource_site.to_lowercase(),
                    site_endpoint.to_lowercase(),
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
                kind: ResourceKind::from_str(&kind_str)?,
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
            "SELECT remote_site_id, endpoint, public_key_b64, site_uuid, trust_domain,
                    description, features, refreshed_at
             FROM directory_sites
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
            let site_uuid = row
                .get::<Option<String>, _>(3)
                .as_deref()
                .and_then(|s| uuid::Uuid::parse_str(s).ok());
            let trust_domain: Option<String> = row.get(4);
            let description: String = row.get(5);
            let features_raw: String = row.get(6);
            let refreshed_at = ms_to_dt(row.get(7));
            let features: SiteFeatures = serde_json::from_str(&features_raw).unwrap_or_default();

            if !words.is_empty() {
                let haystack = format!(
                    "{} {} {} {}",
                    remote_site_id.to_lowercase(),
                    endpoint.to_lowercase(),
                    description.to_lowercase(),
                    features_raw.to_lowercase()
                );
                if !words.iter().all(|w| haystack.contains(w)) {
                    continue;
                }
            }

            results.push(SiteDirectoryEntry {
                site_id: remote_site_id,
                site_uuid,
                trust_domain,
                endpoint,
                public_key_b64,
                description,
                features,
                refreshed_at,
            });
        }
        Ok(results)
    }

    /// `discover` respecting `allow_remote_sync` (disabled for `agent_token` callers, 30s single-flight cooldown on cache miss).
    pub async fn discover_for_actor(
        &self,
        query: Option<&str>,
        allow_remote_sync: bool,
    ) -> FedResult<Vec<DirectoryResource>> {
        let cached = self.query_cached_resources(query).await?;
        let cache_miss = if query.is_some_and(|q| !q.trim().is_empty()) {
            cached.is_empty()
        } else {
            cached.iter().all(|r| r.site_id == self.site_id())
        };
        if allow_remote_sync && cache_miss && self.config.shared_directory_url.is_some() {
            self.sync_shared_directory_if_cooldown_elapsed().await;
            return self.query_cached_resources(query).await;
        }
        Ok(cached)
    }

    /// `discover_sites` respecting `allow_remote_sync`.
    pub async fn discover_sites_for_actor(
        &self,
        query: Option<&str>,
        allow_remote_sync: bool,
    ) -> FedResult<Vec<SiteDirectoryEntry>> {
        let cached = self.query_cached_sites(query).await?;
        let cache_miss = if query.is_some_and(|q| !q.trim().is_empty()) {
            cached.is_empty()
        } else {
            cached.iter().all(|s| s.site_id == self.site_id())
        };
        if allow_remote_sync && cache_miss && self.config.shared_directory_url.is_some() {
            self.sync_shared_directory_if_cooldown_elapsed().await;
            return self.query_cached_sites(query).await;
        }
        Ok(cached)
    }

    /// Discover sites and resources, syncing from shared directory on cache miss (30s single-flight cooldown)
    /// strictly when `allow_remote_sync == true` (§3.2).
    pub async fn discover_all_for_actor(
        &self,
        query: Option<&str>,
        allow_remote_sync: bool,
    ) -> FedResult<(Vec<SiteDirectoryEntry>, Vec<DirectoryResource>)> {
        let sites = self.query_cached_sites(query).await?;
        let resources = self.query_cached_resources(query).await?;
        let cache_miss = if query.is_some_and(|q| !q.trim().is_empty()) {
            sites.is_empty() && resources.is_empty()
        } else {
            sites.iter().all(|s| s.site_id == self.site_id())
                && resources.iter().all(|r| r.site_id == self.site_id())
        };
        if allow_remote_sync && cache_miss && self.config.shared_directory_url.is_some() {
            self.sync_shared_directory_if_cooldown_elapsed().await;
            return Ok((
                self.query_cached_sites(query).await?,
                self.query_cached_resources(query).await?,
            ));
        }
        Ok((sites, resources))
    }

    /// Local-cache-only discovery for `agent_token` and agent MCP callers (never triggers remote sync, §3.2).
    pub async fn discover_all_cached(
        &self,
        query: Option<&str>,
    ) -> FedResult<(Vec<SiteDirectoryEntry>, Vec<DirectoryResource>)> {
        self.discover_all_for_actor(query, false).await
    }

    /// `discover(query)`: returns published addresses, descriptions, and site metadata.
    pub async fn discover(&self, query: Option<&str>) -> FedResult<Vec<DirectoryResource>> {
        self.discover_for_actor(query, true).await
    }

    /// Return known sites (including static features and human description) matching `query`.
    pub async fn discover_sites(&self, query: Option<&str>) -> FedResult<Vec<SiteDirectoryEntry>> {
        self.discover_sites_for_actor(query, true).await
    }

    /// Sync on cache miss (bounded by 30s single-flight cooldown) and return matching `(sites, resources)`.
    pub async fn discover_all(
        &self,
        query: Option<&str>,
    ) -> FedResult<(Vec<SiteDirectoryEntry>, Vec<DirectoryResource>)> {
        self.discover_all_for_actor(query, true).await
    }

    /// Block or unblock a site or address in the local directory.
    pub async fn set_resource_blocked(&self, address: &Address, blocked: bool) -> FedResult<()> {
        sqlx::query(
            "UPDATE directory_resources SET blocked = $3
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(address.as_canonical())
        .bind(blocked)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// Resolve a paired/pinned peer site (rejecting unpaired sites with `403 Forbidden`, §3.2).
    pub async fn require_pinned_peer(&self, target_site: &str) -> FedResult<PeerSiteInfo> {
        if target_site == self.site_id() {
            return Ok(PeerSiteInfo {
                site_id: self.site_id().to_owned(),
                endpoint: self.config.endpoint.clone(),
                public_key_b64: self.identity.public_key_b64(),
                blocked: false,
            });
        }
        let pin = self
            .resolve_pinned_peer(target_site)
            .await?
            .ok_or_else(|| {
                FedError::Forbidden(format!(
                    "Remote site '{target_site}' is not paired and pinned"
                ))
            })?;
        Ok(PeerSiteInfo {
            site_id: pin.site_id,
            endpoint: pin.endpoint,
            public_key_b64: pin.public_key_b64,
            blocked: pin.blocked,
        })
    }

    /// Resolve a peer site's endpoint and ML-DSA-44 public key (preferring pinned `site_pins`,
    /// falling back to local directory cache for health probes).
    pub async fn resolve_peer_site(&self, target_site: &str) -> FedResult<PeerSiteInfo> {
        if target_site == self.site_id() {
            return Ok(PeerSiteInfo {
                site_id: self.site_id().to_owned(),
                endpoint: self.config.endpoint.clone(),
                public_key_b64: self.identity.public_key_b64(),
                blocked: false,
            });
        }
        if let Some(pin) = self.resolve_pinned_peer(target_site).await? {
            return Ok(PeerSiteInfo {
                site_id: pin.site_id,
                endpoint: pin.endpoint,
                public_key_b64: pin.public_key_b64,
                blocked: pin.blocked,
            });
        }
        if let Some(peer) = self.lookup_peer_site_cached(target_site).await? {
            return Ok(peer);
        }
        if self.config.shared_directory_url.is_some() {
            self.sync_shared_directory_if_cooldown_elapsed().await;
            if let Some(peer) = self.lookup_peer_site_cached(target_site).await? {
                return Ok(peer);
            }
        }
        Err(FedError::NotFound(format!(
            "Unknown peer site: {target_site}"
        )))
    }

    /// Probe a target Chobits server's public `/fed/v1/health` endpoint.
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
        let client = match self.http_client_for_pinned_peer(target_site).await {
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
            "SELECT endpoint, public_key_b64, blocked
             FROM directory_sites
             WHERE site_id = $1 AND remote_site_id = $2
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
        if let Some(row) = sqlx::query(
            "SELECT site_endpoint, site_public_key, MIN(blocked) != 0
             FROM directory_resources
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
        Ok(None)
    }
}
