//! SPIFFE peer pairing, TOFU/pinning, per-agent ACL policies, and same-site resource sharing.

use crate::config::{AutoPublishSpec, DeploymentMode};
use crate::federation::FederationEngine;
use crate::federation::db::{parse_json, to_json};
use crate::federation::types::{
    Actor, Address, FedError, FedResult, SiteDirectoryEntry, SiteFeatures,
};
use crate::spiffe::SpiffeId;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPolicyRule {
    pub agent_address: String,
    pub access_mode: String,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub hold: Vec<String>,
    #[serde(default)]
    pub approvers: Vec<String>,
    #[serde(default = "default_true")]
    pub sharable: bool,
    #[serde(default = "default_unmatched")]
    pub unmatched_action: String,
}

fn default_true() -> bool {
    true
}

fn default_unmatched() -> String {
    "allow".to_owned()
}

impl AgentPolicyRule {
    /// Build an `AgentPolicyRule` from a resolved `AutoPublishSpec`.
    pub fn from_auto_publish_spec(
        spec: &AutoPublishSpec,
        site_id: &str,
        mode: DeploymentMode,
    ) -> FedResult<Self> {
        let agent_address = if !spec.address.trim().is_empty() {
            let trimmed = spec.address.trim();
            if trimmed.contains('@') {
                trimmed.to_owned()
            } else {
                format!("{trimmed}@{site_id}")
            }
        } else if let Some(name) = spec.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            format!("{name}@{site_id}")
        } else {
            return Err(FedError::BadRequest(
                "Agent policy requires either 'address' or 'name'".into(),
            ));
        };

        let access_mode = if mode == DeploymentMode::Local
            && spec.allow.is_empty()
            && spec.hold.is_empty()
            && spec.unmatched.is_none()
        {
            "local".to_owned()
        } else {
            "mesh".to_owned()
        };

        let unmatched_action = match spec.unmatched.as_deref() {
            Some(raw) => {
                let norm = raw.trim().to_ascii_lowercase();
                if !matches!(norm.as_str(), "allow" | "hold" | "reject") {
                    return Err(FedError::BadRequest(format!(
                        "Unsupported unmatched action '{raw}' for {agent_address}"
                    )));
                }
                norm
            }
            None if !spec.allow.is_empty() => "hold".to_owned(),
            None => "allow".to_owned(),
        };

        Ok(Self {
            agent_address,
            access_mode,
            allow: spec.allow.clone(),
            hold: spec.hold.clone(),
            approvers: spec.approvers.clone(),
            sharable: spec.sharable.unwrap_or(true),
            unmatched_action,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum AgentAccessDecision {
    Allow { sponsor: Option<Address> },
    Hold { reason: String, approvers: Vec<String> },
    Reject { reason: String },
}

impl AgentAccessDecision {
    pub fn denied_reason(&self) -> Option<String> {
        match self {
            Self::Reject { reason } => Some(reason.clone()),
            _ => None,
        }
    }

    pub fn hold_reason(&self) -> Option<String> {
        match self {
            Self::Hold { reason, .. } => Some(reason.clone()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceShareRecord {
    pub id: String,
    #[serde(alias = "resource_address")]
    pub resource_address: Address,
    #[serde(alias = "grantor_address")]
    pub grantor_address: Address,
    #[serde(alias = "grantee_address")]
    pub grantee_address: Address,
    #[serde(alias = "created_at")]
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPairRequestPayload {
    pub site_id: String,
    pub site_uuid: Uuid,
    pub endpoint: String,
    pub public_key_b64: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub features: SiteFeatures,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spiffe_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_domain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPairAckPayload {
    pub peer_site_id: String,
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responder_entry: Option<SiteDirectoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerRequestRecord {
    pub id: String,
    #[serde(alias = "peer_site_id")]
    pub peer_site_id: String,
    #[serde(alias = "peer_site_uuid")]
    pub peer_site_uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "peer_spiffe_id")]
    pub peer_spiffe_id: Option<String>,
    #[serde(alias = "peer_public_key_b64")]
    pub peer_public_key_b64: String,
    #[serde(alias = "peer_endpoint")]
    pub peer_endpoint: String,
    #[serde(default, alias = "peer_description")]
    pub peer_description: String,
    pub direction: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "decided_by")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "decided_at")]
    pub decided_at: Option<String>,
    #[serde(alias = "created_at")]
    pub created_at: String,
}

fn address_matches_any(addr: &Address, patterns: &[String]) -> bool {
    patterns.iter().any(|pat| addr.matches_pattern(pat))
}

fn admin_matches_pattern(addr: &Address, pattern: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if pat == "*" || pat.contains('@') {
        addr.matches_pattern(pat)
    } else {
        addr.short_name() == pat || addr.local == pat
    }
}

fn pattern_matches_wildcard(value: &str, pattern: &str) -> bool {
    let pat = pattern.trim();
    if pat == "*" {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix('*') {
        value.starts_with(prefix)
    } else {
        value == pat
    }
}

fn peer_request_from_row(row: &sqlx::sqlite::SqliteRow) -> PeerRequestRecord {
    PeerRequestRecord {
        id: row.get(0),
        peer_site_id: row.get(1),
        peer_site_uuid: row.get(2),
        peer_spiffe_id: row.get(3),
        peer_public_key_b64: row.get(4),
        peer_endpoint: row.get(5),
        peer_description: row.get(6),
        direction: row.get(7),
        status: row.get(8),
        decided_by: row.get(9),
        decided_at: row.get(10),
        created_at: row.get(11),
    }
}

impl FederationEngine {
    /// True when the site runs in single-machine `DeploymentMode::Local`.
    pub fn is_local_mode(&self) -> bool {
        self.config.mode == DeploymentMode::Local
    }

    /// Check whether `actor` is an authorized administrator for this site.
    ///
    /// In Local mode (or when `site.admins` is empty), any authenticated local human is admin.
    /// Otherwise requires `actor.is_human`, same site, and matching one of `site.admins`.
    pub fn is_site_admin(&self, actor: &Actor) -> bool {
        if !actor.is_human || actor.address.site != self.site_id() {
            return false;
        }
        if self.is_local_mode() || self.config.admins.is_empty() {
            return true;
        }
        self.config
            .admins
            .iter()
            .any(|pat| admin_matches_pattern(&actor.address, pat))
    }

    /// Persist or update an agent ACL policy rule in `fed_agent_policies`.
    pub async fn upsert_agent_policy(&self, rule: &AgentPolicyRule) -> FedResult<()> {
        let allow_json = to_json(&rule.allow)?;
        let hold_json = to_json(&rule.hold)?;
        let approvers_json = to_json(&rule.approvers)?;
        let sharable_i64: i64 = if rule.sharable { 1 } else { 0 };
        sqlx::query(
            "INSERT INTO fed_agent_policies
                (site_id, agent_address, access_mode, allow_json, hold_json,
                 approvers_json, sharable, unmatched_action)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (site_id, agent_address) DO UPDATE SET
                access_mode = excluded.access_mode,
                allow_json = excluded.allow_json,
                hold_json = excluded.hold_json,
                approvers_json = excluded.approvers_json,
                sharable = excluded.sharable,
                unmatched_action = excluded.unmatched_action,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(self.site_id())
        .bind(&rule.agent_address)
        .bind(&rule.access_mode)
        .bind(&allow_json)
        .bind(&hold_json)
        .bind(&approvers_json)
        .bind(sharable_i64)
        .bind(&rule.unmatched_action)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// List all configured agent ACL policies for this site.
    pub async fn list_agent_policies(&self) -> FedResult<Vec<AgentPolicyRule>> {
        let rows = sqlx::query(
            "SELECT agent_address, access_mode, allow_json, hold_json,
                    approvers_json, sharable, unmatched_action
             FROM fed_agent_policies
             WHERE site_id = $1
             ORDER BY agent_address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut rules = Vec::with_capacity(rows.len());
        for row in rows {
            let allow: Vec<String> = serde_json::from_value(parse_json(row.get::<&str, _>(2))?)
                .map_err(|e| FedError::Internal(e.into()))?;
            let hold: Vec<String> = serde_json::from_value(parse_json(row.get::<&str, _>(3))?)
                .map_err(|e| FedError::Internal(e.into()))?;
            let approvers: Vec<String> =
                serde_json::from_value(parse_json(row.get::<&str, _>(4))?)
                    .map_err(|e| FedError::Internal(e.into()))?;
            rules.push(AgentPolicyRule {
                agent_address: row.get(0),
                access_mode: row.get(1),
                allow,
                hold,
                approvers,
                sharable: row.get::<i64, _>(5) != 0,
                unmatched_action: row.get(6),
            });
        }
        Ok(rules)
    }

    pub(crate) async fn load_agent_policy_tx(
        &self,
        conn: &mut sqlx::SqliteConnection,
        target_agent: &Address,
    ) -> FedResult<Option<AgentPolicyRule>> {
        let candidates = if target_agent.discriminator_id().is_some() {
            vec![
                target_agent.as_canonical(),
                format!("{}@{}", target_agent.short_name(), target_agent.site),
            ]
        } else {
            vec![target_agent.as_canonical()]
        };
        for addr in candidates {
            let row = sqlx::query(
                "SELECT agent_address, access_mode, allow_json, hold_json,
                        approvers_json, sharable, unmatched_action
                 FROM fed_agent_policies
                 WHERE site_id = $1 AND agent_address = $2",
            )
            .bind(self.site_id())
            .bind(&addr)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(row) = row {
                let allow: Vec<String> =
                    serde_json::from_value(parse_json(row.get::<&str, _>(2))?)
                        .map_err(|e| FedError::Internal(e.into()))?;
                let hold: Vec<String> =
                    serde_json::from_value(parse_json(row.get::<&str, _>(3))?)
                        .map_err(|e| FedError::Internal(e.into()))?;
                let approvers: Vec<String> =
                    serde_json::from_value(parse_json(row.get::<&str, _>(4))?)
                        .map_err(|e| FedError::Internal(e.into()))?;
                return Ok(Some(AgentPolicyRule {
                    agent_address: row.get(0),
                    access_mode: row.get(1),
                    allow,
                    hold,
                    approvers,
                    sharable: row.get::<i64, _>(5) != 0,
                    unmatched_action: row.get(6),
                }));
            }
        }
        Ok(None)
    }

    /// Resolve a same-site 1-hop resource share sponsor for an outbound call from `caller` to `resource`.
    ///
    /// Strictly refuses to resolve sponsors for cross-site callers.
    pub async fn resolve_outbound_sponsor(
        &self,
        caller: &Address,
        resource: &Address,
    ) -> FedResult<Option<Address>> {
        let mut conn = self.db.pool().acquire().await?;
        self.resolve_outbound_sponsor_tx(&mut conn, caller, resource)
            .await
    }

    pub(crate) async fn resolve_outbound_sponsor_tx(
        &self,
        conn: &mut sqlx::SqliteConnection,
        caller: &Address,
        resource: &Address,
    ) -> FedResult<Option<Address>> {
        if caller.site != self.site_id() {
            return Ok(None);
        }
        let rows = sqlx::query(
            "SELECT grantor_address, grantee_address
             FROM fed_resource_shares
             WHERE site_id = $1 AND resource_address = $2
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .fetch_all(&mut *conn)
        .await?;

        for row in rows {
            let grantor = Address::from_str(row.get::<&str, _>(0))?;
            let grantee = Address::from_str(row.get::<&str, _>(1))?;
            if grantor.site != self.site_id() || grantee.site != self.site_id() {
                continue;
            }
            let grantee_matches = grantee == *caller
                || (grantee.discriminator_id().is_none()
                    && grantee.short_name() == caller.short_name());
            if grantee_matches {
                return Ok(Some(grantor));
            }
        }
        Ok(None)
    }

    /// Grant a same-site resource share allowing `grantee` (at this same site) to use
    /// `resource` under `actor`'s 1-hop sponsorship.
    pub async fn grant_resource_share(
        &self,
        actor: &Actor,
        resource: &Address,
        grantee: &Address,
    ) -> FedResult<ResourceShareRecord> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human user may grant a resource share".into(),
            ));
        }
        if actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Actor {} does not belong to site {}",
                actor.address,
                self.site_id()
            )));
        }
        if grantee.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Cross-site resource sharing is forbidden: grantee {} is not on site {}",
                grantee,
                self.site_id()
            )));
        }

        let id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();
        let row = sqlx::query(
            "INSERT INTO fed_resource_shares
                (id, site_id, resource_address, grantor_address, grantee_address, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (site_id, resource_address, grantor_address, grantee_address) DO UPDATE SET
                created_at = fed_resource_shares.created_at
             RETURNING id, created_at",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .bind(actor.address.as_canonical())
        .bind(grantee.as_canonical())
        .bind(&created_at)
        .fetch_one(self.db.pool())
        .await?;

        Ok(ResourceShareRecord {
            id: row.get(0),
            resource_address: resource.clone(),
            grantor_address: actor.address.clone(),
            grantee_address: grantee.clone(),
            created_at: row.get(1),
        })
    }

    /// Revoke a resource share by ID. Only the original grantor or a site admin may revoke.
    pub async fn revoke_resource_share(&self, actor: &Actor, share_id: &str) -> FedResult<()> {
        if actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Actor {} does not belong to site {}",
                actor.address,
                self.site_id()
            )));
        }
        let row = sqlx::query(
            "SELECT grantor_address FROM fed_resource_shares WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(share_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Resource share '{share_id}' not found")))?;

        let grantor_str: String = row.get(0);
        let is_grantor = grantor_str == actor.address.as_canonical();
        if !is_grantor && !self.is_site_admin(actor) {
            return Err(FedError::Forbidden(
                "Only the share grantor or a site admin may revoke a resource share".into(),
            ));
        }

        sqlx::query("DELETE FROM fed_resource_shares WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(share_id)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// List resource shares visible to `viewer` (all site shares for admins; own grantor/grantee shares otherwise).
    pub async fn list_resource_shares(&self, viewer: &Actor) -> FedResult<Vec<ResourceShareRecord>> {
        if viewer.address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Viewer {} does not belong to site {}",
                viewer.address,
                self.site_id()
            )));
        }
        let rows = if self.is_site_admin(viewer) {
            sqlx::query(
                "SELECT id, resource_address, grantor_address, grantee_address, created_at
                 FROM fed_resource_shares
                 WHERE site_id = $1
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        } else {
            let viewer_addr = viewer.address.as_canonical();
            sqlx::query(
                "SELECT id, resource_address, grantor_address, grantee_address, created_at
                 FROM fed_resource_shares
                 WHERE site_id = $1 AND (grantor_address = $2 OR grantee_address = $2)
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .fetch_all(self.db.pool())
            .await?
        };

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(ResourceShareRecord {
                id: row.get(0),
                resource_address: Address::from_str(row.get::<&str, _>(1))?,
                grantor_address: Address::from_str(row.get::<&str, _>(2))?,
                grantee_address: Address::from_str(row.get::<&str, _>(3))?,
                created_at: row.get(4),
            });
        }
        Ok(records)
    }

    /// Evaluate inbound ACL policy for `caller` (optionally attributed to `invoked_by` and sponsored by `sponsored_by`) targeting `target_agent`.
    pub async fn evaluate_agent_access(
        &self,
        target_agent: &Address,
        caller: &Address,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
    ) -> FedResult<AgentAccessDecision> {
        let mut conn = self.db.pool().acquire().await?;
        self.evaluate_agent_access_tx(&mut conn, target_agent, caller, invoked_by, sponsored_by)
            .await
    }

    pub(crate) async fn evaluate_agent_access_tx(
        &self,
        conn: &mut sqlx::SqliteConnection,
        target_agent: &Address,
        caller: &Address,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
    ) -> FedResult<AgentAccessDecision> {
        let Some(policy) = self.load_agent_policy_tx(conn, target_agent).await? else {
            return Ok(AgentAccessDecision::Allow { sponsor: None });
        };

        let effective_caller = invoked_by.unwrap_or(caller);

        if policy.access_mode == "local"
            && (caller.site != self.site_id() || effective_caller.site != self.site_id())
        {
            return Ok(AgentAccessDecision::Reject {
                reason: format!(
                    "Agent {} is in local mode and rejects caller {} from site {}",
                    target_agent, effective_caller, effective_caller.site
                ),
            });
        }

        if policy.access_mode == "mesh" && policy.allow.is_empty() && policy.hold.is_empty() {
            return Ok(AgentAccessDecision::Allow { sponsor: None });
        }

        // Reject attempts to launder a non-allowlisted guest trigger under an allowlisted starter/caller.
        if effective_caller != caller && !address_matches_any(effective_caller, &policy.allow) {
            if let Some(sponsor) = sponsored_by {
                if policy.sharable
                    && sponsor.site == effective_caller.site
                    && address_matches_any(sponsor, &policy.allow)
                {
                    return Ok(AgentAccessDecision::Allow {
                        sponsor: Some(sponsor.clone()),
                    });
                }
            }
            return Ok(AgentAccessDecision::Reject {
                reason: format!(
                    "Invoking actor {} is not permitted to trigger {} via {}",
                    effective_caller, target_agent, caller
                ),
            });
        }

        if address_matches_any(effective_caller, &policy.allow) {
            return Ok(AgentAccessDecision::Allow { sponsor: None });
        }

        if let Some(sponsor) = sponsored_by {
            if policy.sharable
                && sponsor.site == effective_caller.site
                && address_matches_any(sponsor, &policy.allow)
            {
                return Ok(AgentAccessDecision::Allow {
                    sponsor: Some(sponsor.clone()),
                });
            }
            return Ok(AgentAccessDecision::Reject {
                reason: format!(
                    "Sponsor {} is not permitted to share access to {} for {}",
                    sponsor, target_agent, effective_caller
                ),
            });
        }

        if address_matches_any(effective_caller, &policy.hold) {
            return Ok(AgentAccessDecision::Hold {
                reason: format!(
                    "Inbound caller {} requires approval to access {}",
                    effective_caller, target_agent
                ),
                approvers: policy.approvers,
            });
        }

        match policy.unmatched_action.as_str() {
            "allow" => Ok(AgentAccessDecision::Allow { sponsor: None }),
            "hold" => Ok(AgentAccessDecision::Hold {
                reason: format!(
                    "Unmatched caller {} held for approval on {}",
                    effective_caller, target_agent
                ),
                approvers: policy.approvers,
            }),
            _ => Ok(AgentAccessDecision::Reject {
                reason: format!(
                    "Caller {} is rejected by policy on {}",
                    effective_caller, target_agent
                ),
            }),
        }
    }

    /// Pin and verify a remote site's ML-DSA-44 public key in `fed_site_pins`.
    ///
    /// Rejects conflicting keys for the same `remote_site_id` within the same `trust_domain`
    /// or without `site_uuid` distinction (`FedError::conflict`).
    pub async fn pin_and_verify_remote_site(
        &self,
        remote_site_id: &str,
        remote_site_uuid: Option<Uuid>,
        trust_domain: Option<&str>,
        public_key_b64: &str,
    ) -> FedResult<()> {
        let remote_site_id = remote_site_id.trim();
        let public_key_b64 = public_key_b64.trim();
        if remote_site_id.is_empty() || public_key_b64.is_empty() {
            return Err(FedError::BadRequest(
                "remote_site_id and public_key_b64 must be non-empty".into(),
            ));
        }

        let rows = sqlx::query(
            "SELECT remote_site_uuid, trust_domain, public_key_b64
             FROM fed_site_pins
             WHERE site_id = $1 AND remote_site_id = $2",
        )
        .bind(self.site_id())
        .bind(remote_site_id)
        .fetch_all(self.db.pool())
        .await?;

        let new_uuid_str = remote_site_uuid.map(|u| u.to_string());
        let mut exact_match_exists = false;
        for row in &rows {
            let existing_uuid: Option<String> = row.get(0);
            let existing_td: Option<String> = row.get(1);
            let existing_pk: String = row.get(2);
            if existing_pk == public_key_b64 {
                if existing_td.as_deref() == trust_domain {
                    exact_match_exists = true;
                }
                continue;
            }
            let same_trust_domain = existing_td.as_deref() == trust_domain;
            let uuid_distinct = match (existing_uuid.as_deref(), new_uuid_str.as_deref()) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            };
            if same_trust_domain || !uuid_distinct {
                return Err(FedError::conflict(format!(
                    "Pinned public key mismatch for remote site '{remote_site_id}'"
                )));
            }
        }

        if !exact_match_exists {
            sqlx::query(
                "INSERT INTO fed_site_pins
                    (site_id, remote_site_id, remote_site_uuid, trust_domain, public_key_b64)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (site_id, remote_site_id, public_key_b64) DO NOTHING",
            )
            .bind(self.site_id())
            .bind(remote_site_id)
            .bind(new_uuid_str.as_deref())
            .bind(trust_domain)
            .bind(public_key_b64)
            .execute(self.db.pool())
            .await?;
        }

        Ok(())
    }

    fn matches_auto_accept(&self, site_id: &str, spiffe_id: Option<&str>, verified: bool) -> bool {
        self.config.auto_accept_peers.iter().any(|pat| {
            let pat = pat.trim();
            if pat.is_empty() {
                return false;
            }
            if pat.starts_with("spiffe://") {
                if self.config.require_spiffe_peers && !verified {
                    return false;
                }
                spiffe_id.is_some_and(|sid| pattern_matches_wildcard(sid, pat))
            } else {
                pattern_matches_wildcard(site_id, pat)
            }
        })
    }

    /// Receive an inbound peer pairing request, pin its ML-DSA-44 key, and auto-accept if configured.
    pub async fn receive_peer_pair_request(
        &self,
        payload: PeerPairRequestPayload,
        verified_spiffe_id: Option<&str>,
    ) -> FedResult<PeerRequestRecord> {
        let peer_site_id = payload.site_id.trim();
        if peer_site_id.is_empty() || peer_site_id == self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Invalid peer site_id '{}'",
                payload.site_id
            )));
        }
        if payload.endpoint.trim().is_empty() || payload.public_key_b64.trim().is_empty() {
            return Err(FedError::BadRequest(
                "Peer pair request requires non-empty endpoint and public_key_b64".into(),
            ));
        }

        let effective_spiffe = verified_spiffe_id
            .map(str::to_owned)
            .or_else(|| payload.spiffe_id.clone());
        let parsed_td = effective_spiffe
            .as_deref()
            .and_then(|s| SpiffeId::parse(s).ok())
            .map(|id| id.trust_domain().to_owned())
            .or_else(|| payload.trust_domain.clone());

        self.pin_and_verify_remote_site(
            peer_site_id,
            Some(payload.site_uuid),
            parsed_td.as_deref(),
            &payload.public_key_b64,
        )
        .await?;

        let auto_accepted = self.matches_auto_accept(
            peer_site_id,
            effective_spiffe.as_deref(),
            verified_spiffe_id.is_some(),
        );
        let now_iso = Utc::now().to_rfc3339();
        let status = if auto_accepted { "approved" } else { "pending" };
        let decided_by = auto_accepted.then(|| "auto_accept".to_owned());
        let decided_at = auto_accepted.then(|| now_iso.clone());
        let features_json = to_json(&payload.features)?;
        let uuid_str = payload.site_uuid.to_string();

        let existing = sqlx::query(
            "SELECT id, created_at
             FROM fed_peer_requests
             WHERE site_id = $1 AND peer_site_id = $2 AND direction = 'inbound' AND status = 'pending'
             ORDER BY created_at DESC
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(peer_site_id)
        .fetch_optional(self.db.pool())
        .await?;

        let (id, created_at) = if let Some(row) = existing {
            let existing_id: String = row.get(0);
            let existing_created: String = row.get(1);
            sqlx::query(
                "UPDATE fed_peer_requests
                 SET peer_site_uuid = $2,
                     peer_spiffe_id = $3,
                     peer_public_key_b64 = $4,
                     peer_endpoint = $5,
                     peer_description = $6,
                     peer_features_json = $7,
                     status = $8,
                     decided_by = $9,
                     decided_at = $10
                 WHERE id = $1",
            )
            .bind(&existing_id)
            .bind(&uuid_str)
            .bind(effective_spiffe.as_deref())
            .bind(&payload.public_key_b64)
            .bind(&payload.endpoint)
            .bind(&payload.description)
            .bind(&features_json)
            .bind(status)
            .bind(decided_by.as_deref())
            .bind(decided_at.as_deref())
            .execute(self.db.pool())
            .await?;
            (existing_id, existing_created)
        } else {
            let new_id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO fed_peer_requests
                    (id, site_id, peer_site_id, peer_site_uuid, peer_spiffe_id,
                     peer_public_key_b64, peer_endpoint, peer_description, peer_features_json,
                     direction, status, decided_by, decided_at, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'inbound', $10, $11, $12, $13)",
            )
            .bind(&new_id)
            .bind(self.site_id())
            .bind(peer_site_id)
            .bind(&uuid_str)
            .bind(effective_spiffe.as_deref())
            .bind(&payload.public_key_b64)
            .bind(&payload.endpoint)
            .bind(&payload.description)
            .bind(&features_json)
            .bind(status)
            .bind(decided_by.as_deref())
            .bind(decided_at.as_deref())
            .bind(&now_iso)
            .execute(self.db.pool())
            .await?;
            (new_id, now_iso)
        };

        if auto_accepted {
            self.upsert_directory_site(&SiteDirectoryEntry {
                site_id: peer_site_id.to_owned(),
                endpoint: payload.endpoint.clone(),
                public_key_b64: payload.public_key_b64.clone(),
                site_uuid: Some(payload.site_uuid),
                trust_domain: parsed_td,
                description: payload.description.clone(),
                features: payload.features.clone(),
                refreshed_at: Utc::now(),
            })
            .await?;
        }

        Ok(PeerRequestRecord {
            id,
            peer_site_id: peer_site_id.to_owned(),
            peer_site_uuid: uuid_str,
            peer_spiffe_id: effective_spiffe,
            peer_public_key_b64: payload.public_key_b64,
            peer_endpoint: payload.endpoint,
            peer_description: payload.description,
            direction: "inbound".to_owned(),
            status: status.to_owned(),
            decided_by,
            decided_at,
            created_at,
        })
    }

    /// List inbound and outbound peer pairing requests owned by this site.
    pub async fn list_peer_requests(
        &self,
        status_filter: Option<&str>,
    ) -> FedResult<Vec<PeerRequestRecord>> {
        let rows = if let Some(status) = status_filter {
            sqlx::query(
                "SELECT id, peer_site_id, peer_site_uuid, peer_spiffe_id,
                        peer_public_key_b64, peer_endpoint, peer_description,
                        direction, status, decided_by, decided_at, created_at
                 FROM fed_peer_requests
                 WHERE site_id = $1 AND status = $2
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(status)
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT id, peer_site_id, peer_site_uuid, peer_spiffe_id,
                        peer_public_key_b64, peer_endpoint, peer_description,
                        direction, status, decided_by, decided_at, created_at
                 FROM fed_peer_requests
                 WHERE site_id = $1
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        };

        Ok(rows.iter().map(peer_request_from_row).collect())
    }

    /// Approve or reject a pending peer pairing request (requires site admin).
    pub async fn decide_peer_request(
        &self,
        actor: &Actor,
        request_id: &str,
        approved: bool,
    ) -> FedResult<PeerRequestRecord> {
        if !self.is_site_admin(actor) {
            return Err(FedError::Forbidden(
                "Only a site admin may approve or reject peer requests".into(),
            ));
        }

        let row = sqlx::query(
            "SELECT id, peer_site_id, peer_site_uuid, peer_spiffe_id,
                    peer_public_key_b64, peer_endpoint, peer_description,
                    direction, status, decided_by, decided_at, created_at,
                    peer_features_json
             FROM fed_peer_requests
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(request_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Peer request '{request_id}' not found")))?;

        let mut record = peer_request_from_row(&row);
        if record.status != "pending" {
            return Err(FedError::conflict(format!(
                "Peer request '{request_id}' is already '{}'",
                record.status
            )));
        }
        let features_raw: String = row.get(12);
        let features: SiteFeatures = serde_json::from_str(&features_raw).unwrap_or_default();

        let new_status = if approved { "approved" } else { "rejected" };
        let decided_by = actor.address.as_canonical();
        let decided_at = Utc::now().to_rfc3339();

        sqlx::query(
            "UPDATE fed_peer_requests
             SET status = $3, decided_by = $4, decided_at = $5
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(request_id)
        .bind(new_status)
        .bind(&decided_by)
        .bind(&decided_at)
        .execute(self.db.pool())
        .await?;

        record.status = new_status.to_owned();
        record.decided_by = Some(decided_by);
        record.decided_at = Some(decided_at);

        if approved {
            let parsed_uuid = Uuid::parse_str(&record.peer_site_uuid).ok();
            let parsed_td = record
                .peer_spiffe_id
                .as_deref()
                .and_then(|s| SpiffeId::parse(s).ok())
                .map(|id| id.trust_domain().to_owned());
            self.pin_and_verify_remote_site(
                &record.peer_site_id,
                parsed_uuid,
                parsed_td.as_deref(),
                &record.peer_public_key_b64,
            )
            .await?;
            self.upsert_directory_site(&SiteDirectoryEntry {
                site_id: record.peer_site_id.clone(),
                endpoint: record.peer_endpoint.clone(),
                public_key_b64: record.peer_public_key_b64.clone(),
                site_uuid: parsed_uuid,
                trust_domain: parsed_td,
                description: record.peer_description.clone(),
                features,
                refreshed_at: Utc::now(),
            })
            .await?;
        }

        if record.direction == "inbound" && !record.peer_endpoint.trim().is_empty() {
            let ack = PeerPairAckPayload {
                peer_site_id: self.site_id().to_owned(),
                approved,
                responder_entry: approved.then(|| self.local_site_entry()),
            };
            if let Ok(client) = self.pairing_http_client(&record.peer_endpoint) {
                let ack_url = format!(
                    "{}/fed/v1/peers/pair/ack",
                    record.peer_endpoint.trim_end_matches('/')
                );
                let _ = client.post(&ack_url).json(&ack).send().await;
            }
        }

        Ok(record)
    }

    /// Apply a remote peer's pairing acknowledgement to any pending outbound request.
    pub async fn apply_peer_pair_ack(&self, ack: PeerPairAckPayload) -> FedResult<()> {
        let new_status = if ack.approved { "approved" } else { "rejected" };
        let decided_at = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE fed_peer_requests
             SET status = $3, decided_by = $4, decided_at = $5
             WHERE site_id = $1 AND peer_site_id = $2 AND direction = 'outbound' AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(&ack.peer_site_id)
        .bind(new_status)
        .bind(&ack.peer_site_id)
        .bind(&decided_at)
        .execute(self.db.pool())
        .await?;

        if ack.approved
            && let Some(entry) = ack.responder_entry
        {
            self.pin_and_verify_remote_site(
                &entry.site_id,
                entry.site_uuid,
                entry.trust_domain.as_deref(),
                &entry.public_key_b64,
            )
            .await?;
            self.upsert_directory_site(&entry).await?;
        }
        Ok(())
    }

    fn pairing_http_client(&self, endpoint: &str) -> FedResult<reqwest::Client> {
        if endpoint.trim().starts_with("https://")
            && let Some(svid) = &self.config.spiffe_svid
        {
            return crate::spiffe::build_reqwest_client(
                svid,
                self.config.spiffe_trust_domains.clone(),
                None,
                Duration::from_secs(15),
            )
            .map_err(FedError::Internal);
        }
        Ok(self.http_client.clone())
    }

    /// Initiate outbound peer pairing against `peer_endpoint` (requires site admin).
    pub async fn initiate_peer_pairing(
        &self,
        actor: &Actor,
        peer_endpoint: &str,
    ) -> FedResult<PeerRequestRecord> {
        if !self.is_site_admin(actor) {
            return Err(FedError::Forbidden(
                "Only a site admin may initiate peer pairing".into(),
            ));
        }
        let endpoint = peer_endpoint.trim().trim_end_matches('/').to_owned();
        if endpoint.is_empty() {
            return Err(FedError::BadRequest("Peer endpoint must not be empty".into()));
        }

        let client = self.pairing_http_client(&endpoint)?;
        let site_url = format!("{endpoint}/fed/v1/site");
        let site_info: Value = client
            .get(&site_url)
            .send()
            .await
            .map_err(|e| FedError::Unavailable(format!("Failed to reach peer {site_url}: {e}")))?
            .error_for_status()
            .map_err(|e| FedError::Unavailable(format!("Peer {site_url} returned error: {e}")))?
            .json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid JSON from {site_url}: {e}")))?;

        let peer_site_id = site_info
            .get("site_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| FedError::Unavailable("Peer /fed/v1/site missing site_id".into()))?
            .to_owned();
        if peer_site_id == self.site_id() {
            return Err(FedError::BadRequest("Cannot pair a site with itself".into()));
        }
        let peer_pk = site_info
            .get("public_key_b64")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                FedError::Unavailable("Peer /fed/v1/site missing public_key_b64".into())
            })?
            .to_owned();
        let peer_description = site_info
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let peer_features: SiteFeatures = site_info
            .get("features")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let peer_uuid_opt = site_info
            .get("site_uuid")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok());
        let peer_td = site_info
            .get("trust_domain")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let peer_spiffe_id = site_info
            .get("spiffe_id")
            .and_then(Value::as_str)
            .map(str::to_owned);

        self.pin_and_verify_remote_site(&peer_site_id, peer_uuid_opt, peer_td.as_deref(), &peer_pk)
            .await?;

        let (local_spiffe_id, local_td) = match &self.config.spiffe_svid {
            Some(svid) => {
                let id = svid.current_spiffe_id();
                (
                    Some(id.as_str().to_owned()),
                    Some(id.trust_domain().to_owned()),
                )
            }
            None => (None, None),
        };
        let payload = PeerPairRequestPayload {
            site_id: self.site_id().to_owned(),
            site_uuid: self.identity.site_uuid(),
            endpoint: self.config.endpoint.clone(),
            public_key_b64: self.identity.public_key_b64(),
            description: self.config.description.clone(),
            features: self.config.features.clone(),
            spiffe_id: local_spiffe_id,
            trust_domain: local_td,
        };

        let pair_url = format!("{endpoint}/fed/v1/peers/pair");
        let resp = client
            .post(&pair_url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| FedError::Unavailable(format!("Failed to post pair request: {e}")))?;
        if resp.status().as_u16() == 409 {
            return Err(FedError::conflict(format!(
                "Peer {peer_site_id} rejected pairing due to identity/key conflict"
            )));
        }
        if !resp.status().is_success() {
            return Err(FedError::Unavailable(format!(
                "Peer pair request returned HTTP {}",
                resp.status()
            )));
        }
        let resp_val: Value = resp
            .json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid pair response JSON: {e}")))?;

        let approved = resp_val
            .get("approved")
            .and_then(Value::as_bool)
            .or_else(|| {
                resp_val
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|s| s == "approved")
            })
            .unwrap_or(false);

        let now_iso = Utc::now().to_rfc3339();
        let status = if approved { "approved" } else { "pending" };
        let decided_by = approved.then(|| peer_site_id.clone());
        let decided_at = approved.then(|| now_iso.clone());
        let id = Uuid::new_v4().to_string();
        let peer_uuid_str = peer_uuid_opt
            .unwrap_or_else(Uuid::nil)
            .to_string();
        let features_json = to_json(&peer_features)?;

        sqlx::query(
            "INSERT INTO fed_peer_requests
                (id, site_id, peer_site_id, peer_site_uuid, peer_spiffe_id,
                 peer_public_key_b64, peer_endpoint, peer_description, peer_features_json,
                 direction, status, decided_by, decided_at, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'outbound', $10, $11, $12, $13)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&peer_site_id)
        .bind(&peer_uuid_str)
        .bind(peer_spiffe_id.as_deref())
        .bind(&peer_pk)
        .bind(&endpoint)
        .bind(&peer_description)
        .bind(&features_json)
        .bind(status)
        .bind(decided_by.as_deref())
        .bind(decided_at.as_deref())
        .bind(&now_iso)
        .execute(self.db.pool())
        .await?;

        if approved {
            self.upsert_directory_site(&SiteDirectoryEntry {
                site_id: peer_site_id.clone(),
                endpoint: endpoint.clone(),
                public_key_b64: peer_pk.clone(),
                site_uuid: peer_uuid_opt,
                trust_domain: peer_td,
                description: peer_description.clone(),
                features: peer_features,
                refreshed_at: Utc::now(),
            })
            .await?;
        }

        Ok(PeerRequestRecord {
            id,
            peer_site_id,
            peer_site_uuid: peer_uuid_str,
            peer_spiffe_id,
            peer_public_key_b64: peer_pk,
            peer_endpoint: endpoint,
            peer_description,
            direction: "outbound".to_owned(),
            status: status.to_owned(),
            decided_by,
            decided_at,
            created_at: now_iso,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::SiteConfig;

    async fn test_engine(
        site_id: &str,
        mode: DeploymentMode,
        admins: Vec<String>,
        auto_accept_peers: Vec<String>,
    ) -> FederationEngine {
        let spiffe_svid = if mode == DeploymentMode::Federation {
            let ca_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
            let leaf_key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
            let snap = crate::spiffe::test_support::make_test_ca_and_svid(
                &ca_key,
                "misakas-test-ca",
                &leaf_key,
                &format!("spiffe://misakas.test/site/{site_id}"),
                1,
            );
            Some(crate::spiffe::SpiffeSvidSource::from_snapshot(snap))
        } else {
            None
        };
        let cfg = SiteConfig::builder()
            .site_id(site_id)
            .endpoint(format!("http://127.0.0.1:8787"))
            .database_url(":memory:")
            .mode(mode)
            .admins(admins)
            .auto_accept_peers(auto_accept_peers)
            .spiffe_svid(spiffe_svid)
            .build();
        FederationEngine::open(cfg).await.unwrap()
    }

    #[tokio::test]
    async fn site_admin_and_local_mode_checks() {
        let local = test_engine("home", DeploymentMode::Local, vec![], vec![]).await;
        assert!(local.is_local_mode());
        let owner = Actor {
            address: "owner@home".parse().unwrap(),
            is_human: true,
            user_id: None,
        };
        let bot = Actor {
            address: "codex@home".parse().unwrap(),
            is_human: false,
            user_id: None,
        };
        assert!(local.is_site_admin(&owner));
        assert!(!local.is_site_admin(&bot));

        let fed = test_engine(
            "us-site-01",
            DeploymentMode::Federation,
            vec!["alice@us-site-01".into()],
            vec![],
        )
        .await;
        assert!(!fed.is_local_mode());
        let alice = Actor {
            address: "alice@us-site-01".parse().unwrap(),
            is_human: true,
            user_id: None,
        };
        let bob = Actor {
            address: "bob@us-site-01".parse().unwrap(),
            is_human: true,
            user_id: None,
        };
        assert!(fed.is_site_admin(&alice));
        assert!(!fed.is_site_admin(&bob));
    }

    #[tokio::test]
    async fn same_site_resource_sharing_and_agent_acl_policy() {
        let site1 = test_engine(
            "us-site-01",
            DeploymentMode::Federation,
            vec!["alice@us-site-01".into()],
            vec![],
        )
        .await;
        let site3 = test_engine(
            "us-site-03",
            DeploymentMode::Federation,
            vec!["bob@us-site-03".into()],
            vec![],
        )
        .await;

        site1
            .upsert_agent_policy(&AgentPolicyRule {
                agent_address: "claude@us-site-01".into(),
                access_mode: "mesh".into(),
                allow: vec!["bob@us-site-03".into()],
                hold: vec!["*@us-site-02".into()],
                approvers: vec!["alice@us-site-01".into()],
                sharable: true,
                unmatched_action: "reject".into(),
            })
            .await
            .unwrap();

        let claude: Address = "claude@us-site-01".parse().unwrap();
        let bob_addr: Address = "bob@us-site-03".parse().unwrap();
        let tim_site3: Address = "tim@us-site-03".parse().unwrap();
        let tim_site2: Address = "tim@us-site-02".parse().unwrap();

        let bob_actor = Actor {
            address: bob_addr.clone(),
            is_human: true,
            user_id: None,
        };
        // Cross-site share must be forbidden!
        assert!(matches!(
            site3
                .grant_resource_share(&bob_actor, &claude, &tim_site2)
                .await,
            Err(FedError::Forbidden(_))
        ));

        // Same-site share succeeds
        let share = site3
            .grant_resource_share(&bob_actor, &claude, &tim_site3)
            .await
            .unwrap();
        assert_eq!(
            site3.resolve_outbound_sponsor(&tim_site3, &claude).await.unwrap(),
            Some(bob_addr.clone())
        );
        // Never resolves sponsor for cross-site caller
        assert_eq!(
            site3.resolve_outbound_sponsor(&tim_site2, &claude).await.unwrap(),
            None
        );

        // Destination evaluates sponsored call vs unsponsored hold/reject
        assert_eq!(
            site1
                .evaluate_agent_access(&claude, &tim_site3, None, Some(&bob_addr))
                .await
                .unwrap(),
            AgentAccessDecision::Allow {
                sponsor: Some(bob_addr.clone()),
            }
        );
        assert!(matches!(
            site1
                .evaluate_agent_access(&claude, &tim_site2, None, None)
                .await
                .unwrap(),
            AgentAccessDecision::Hold { .. }
        ));
        assert!(matches!(
            site1
                .evaluate_agent_access(&claude, &"stranger@us-site-99".parse().unwrap(), None, None)
                .await
                .unwrap(),
            AgentAccessDecision::Reject { .. }
        ));

        site3.revoke_resource_share(&bob_actor, &share.id).await.unwrap();
        assert_eq!(
            site3.resolve_outbound_sponsor(&tim_site3, &claude).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn pin_and_peer_pairing_detects_conflicts_and_auto_accepts() {
        let engine = test_engine(
            "us-site-01",
            DeploymentMode::Federation,
            vec!["alice@us-site-01".into()],
            vec!["spiffe://corp.org/site/trusted-*".into()],
        )
        .await;

        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        engine
            .pin_and_verify_remote_site("laptop", Some(u1), Some("corp.org"), "pk1")
            .await
            .unwrap();
        // Same key & trust domain ok
        engine
            .pin_and_verify_remote_site("laptop", Some(u1), Some("corp.org"), "pk1")
            .await
            .unwrap();
        // Different key, same trust domain -> conflict
        assert!(matches!(
            engine
                .pin_and_verify_remote_site("laptop", Some(u2), Some("corp.org"), "pk2")
                .await,
            Err(FedError::Conflict { .. })
        ));
        // Different key, different trust domain, distinct uuid -> allowed
        engine
            .pin_and_verify_remote_site("laptop", Some(u2), Some("other.org"), "pk2")
            .await
            .unwrap();

        let rec = engine
            .receive_peer_pair_request(
                PeerPairRequestPayload {
                    site_id: "trusted-02".into(),
                    site_uuid: Uuid::new_v4(),
                    endpoint: "https://127.0.0.1:9999".into(),
                    public_key_b64: "pk-trusted".into(),
                    description: "Trusted node".into(),
                    features: SiteFeatures::default(),
                    spiffe_id: Some("spiffe://corp.org/site/trusted-02".into()),
                    trust_domain: Some("corp.org".into()),
                },
                Some("spiffe://corp.org/site/trusted-02"),
            )
            .await
            .unwrap();
        assert_eq!(rec.status, "approved");
    }
}
