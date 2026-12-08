//! Resource discovery, publishing, and shared directory / fleet manifest synchronization.
//!
//! Publishing a 101st site to the shared directory requires no permission or config changes
//! on the first 100 sites: any site can discover and verify the new site's public key and
//! endpoint dynamically unless explicitly blocked.

use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, to_json};
use crate::federation::types::{
    Address, CorrespondentKind, DirectoryResource, FedError, FedResult,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::str::FromStr;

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
        .fetch_one(self.db.pool())
        .await?;
        let refreshed_at = ms_to_dt(updated_ms);
        let resource = DirectoryResource {
            address: address.clone(),
            site_id: self.site_id().to_owned(),
            kind,
            description: description.to_owned(),
            capabilities: caps,
            site_endpoint: self.config.endpoint.clone(),
            site_public_key: self.identity.public_key_b64(),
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
            refreshed_at: ms_to_dt(refreshed_ms),
        })
    }

    /// Sync resources from the configured shared directory URL (or explicit manifest URL).
    /// Enables discovering a newly published 101st site with zero config edits on existing sites.
    pub async fn sync_shared_directory(&self, override_url: Option<&str>) -> FedResult<usize> {
        let Some(base) = override_url.or(self.config.shared_directory_url.as_deref()) else {
            return Ok(0);
        };
        let url = format!("{}/fed/v1/directory/resources", base.trim_end_matches('/'));
        let client = self.http_client_for_spiffe_path(&self.config.directory_spiffe_path)?;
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

    /// `discover(query)`: returns published addresses, descriptions, and refresh timestamps.
    /// If a shared directory is configured, refreshes from it first (best-effort so local cache
    /// still works if the directory is momentarily unreachable).
    pub async fn discover(&self, query: Option<&str>) -> FedResult<Vec<DirectoryResource>> {
        if self.config.shared_directory_url.is_some() {
            let _ = self.sync_shared_directory(None).await;
        }
        let q = query.unwrap_or("").trim().to_lowercase();
        let rows = sqlx::query(
            "SELECT address, resource_site, kind, description, capabilities,
                    site_endpoint, site_public_key, refreshed_at
             FROM fed_directory_resources
             WHERE site_id = $1 AND blocked = 0
             ORDER BY address ASC",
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

            if !words.is_empty() {
                let haystack = format!(
                    "{} {} {}",
                    addr_str.to_lowercase(),
                    description.to_lowercase(),
                    capabilities.to_string().to_lowercase()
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
                refreshed_at,
            });
        }
        Ok(results)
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

    async fn lookup_peer_site_cached(&self, target_site: &str) -> FedResult<Option<PeerSiteInfo>> {
        let row = sqlx::query(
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
        .await?;
        Ok(row.map(|r| PeerSiteInfo {
            site_id: target_site.to_owned(),
            endpoint: r.get(0),
            public_key_b64: r.get(1),
            blocked: r.get::<i64, _>(2) != 0,
        }))
    }
}
