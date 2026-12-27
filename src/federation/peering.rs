//! SPIFFE peer pairing, 1:1 site key pinning, per-agent ACL policies, and same-site resource sharing
//! (`docs/server-spec.md` §3.1, §3.3).

use crate::federation::FederationEngine;
use crate::federation::crypto::{
    decode_ml_dsa_44_public_key, extract_raw_json_member, verify_signed_peer_pair,
    verify_signed_peer_pair_ack, verify_signed_peer_pair_ack_verbatim,
    verify_signed_peer_pair_verbatim,
};
use crate::federation::db::{dt_to_ms, parse_json, to_json};
use crate::federation::types::{
    Actor, Address, FedError, FedResult, SiteDirectoryEntry, SiteFeatures, derive_site_uuid,
    same_account_id,
};
pub use crate::federation::types::{
    AgentAccessDecision, AgentPolicyRule, PeerPairAckPayload, PeerPairRequestPayload,
    SignedPeerPair, SignedPeerPairAck,
};
use crate::spiffe::SpiffeId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::net::IpAddr;
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

fn default_share_policy() -> String {
    "always_ask".to_owned()
}

pub const SHARE_POLICIES: &[&str] = &["always_ask", "1d", "1w", "1m", "3m", "1y", "permanent"];

pub fn is_valid_share_policy(policy: &str) -> bool {
    SHARE_POLICIES.contains(&policy)
}

pub fn compute_share_expiry(policy: &str, from: DateTime<Utc>) -> FedResult<Option<String>> {
    match policy {
        "always_ask" | "permanent" => Ok(None),
        "1d" => Ok(Some((from + chrono::Duration::days(1)).to_rfc3339())),
        "1w" => Ok(Some((from + chrono::Duration::weeks(1)).to_rfc3339())),
        "1m" => Ok(Some((from + chrono::Duration::days(30)).to_rfc3339())),
        "3m" => Ok(Some((from + chrono::Duration::days(90)).to_rfc3339())),
        "1y" => Ok(Some((from + chrono::Duration::days(365)).to_rfc3339())),
        other => Err(FedError::BadRequest(format!(
            "Unsupported share policy '{other}'; expected one of: {}",
            SHARE_POLICIES.join(", ")
        ))),
    }
}

pub fn is_share_policy_currently_active(
    policy: &str,
    expires_at: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    match policy {
        "always_ask" => false,
        "permanent" => true,
        "1d" | "1w" | "1m" | "3m" | "1y" => expires_at
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .map(|dt| now < dt.with_timezone(&Utc))
            .unwrap_or(false),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundResourceDecision {
    Allowed {
        sponsor: Option<Address>,
    },
    NeedsApproval {
        owners: Vec<Address>,
        reason: String,
    },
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
    #[serde(default = "default_share_policy")]
    pub policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "expires_at")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "last_requested_at")]
    pub last_requested_at: Option<String>,
    #[serde(default, alias = "request_count")]
    pub request_count: i64,
    #[serde(default)]
    pub active: bool,
    #[serde(alias = "created_at")]
    pub created_at: String,
    #[serde(default, alias = "updated_at")]
    pub updated_at: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "peer_trust_domain")]
    pub peer_trust_domain: Option<String>,
    #[serde(alias = "peer_public_key_b64")]
    pub peer_public_key_b64: String,
    #[serde(alias = "peer_endpoint")]
    pub peer_endpoint: String,
    #[serde(default, alias = "peer_description")]
    pub peer_description: String,
    #[serde(default, alias = "pair_nonce")]
    pub pair_nonce: String,
    pub direction: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "decided_by")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "decided_at")]
    pub decided_at: Option<String>,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Returned on initiation so the operator can relay the receiving site's ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_request_id: Option<Uuid>,
}

/// Pinned peer site record from `site_pins` joined with endpoint/block state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPeer {
    pub site_id: String,
    pub site_uuid: Option<Uuid>,
    pub trust_domain: Option<String>,
    pub public_key_b64: String,
    pub endpoint: String,
    pub blocked: bool,
}

pub(crate) fn address_matches_any(addr: &Address, patterns: &[String]) -> bool {
    patterns.iter().any(|pat| addr.matches_acl_pattern(pat))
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

/// Validate a peer endpoint URL per §3.1:
/// Must be an `https://` origin without userinfo, path, query, fragment, link-local IP
/// (`169.254.0.0/16` / `fe80::/10`), or loopback IP (unless `allow_loopback == true`).
pub fn validate_peer_endpoint_url(endpoint: &str, allow_loopback: bool) -> FedResult<String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest("Peer endpoint must not be empty".into()));
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| FedError::BadRequest(format!("Invalid peer endpoint URL '{trimmed}': {e}")))?;
    if url.scheme() != "https" {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must use https:// scheme"
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must not contain userinfo"
        )));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must be an origin without a path"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must not contain query or fragment"
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| FedError::BadRequest(format!("Peer endpoint '{trimmed}' missing host")))?;
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');

    let check_ip = |ip: IpAddr| -> FedResult<()> {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast() {
                    return Err(FedError::BadRequest(format!(
                        "Peer endpoint host '{host}' uses forbidden IP range"
                    )));
                }
                if v4.is_loopback() && !allow_loopback {
                    return Err(FedError::BadRequest(format!(
                        "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
                    )));
                }
            }
            IpAddr::V6(v6) => {
                if (v6.segments()[0] & 0xffc0) == 0xfe80 || v6.is_unspecified() || v6.is_multicast() {
                    return Err(FedError::BadRequest(format!(
                        "Peer endpoint host '{host}' uses forbidden IPv6 range"
                    )));
                }
                if v6.is_loopback() && !allow_loopback {
                    return Err(FedError::BadRequest(format!(
                        "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
                    )));
                }
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    if mapped.is_link_local() || mapped.is_unspecified() || mapped.is_multicast() {
                        return Err(FedError::BadRequest(format!(
                            "Peer endpoint host '{host}' uses forbidden IPv4-mapped range"
                        )));
                    }
                    if mapped.is_loopback() && !allow_loopback {
                        return Err(FedError::BadRequest(format!(
                            "Loopback peer endpoint '{trimmed}' is disabled"
                        )));
                    }
                }
            }
        }
        Ok(())
    };

    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        check_ip(ip)?;
    } else {
        let lower = host_unbracketed.to_ascii_lowercase();
        if (lower == "localhost" || lower.ends_with(".localhost")) && !allow_loopback {
            return Err(FedError::BadRequest(format!(
                "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
            )));
        }
    }

    Ok(trimmed.trim_end_matches('/').to_owned())
}

/// Evaluate a single `AgentPolicyRule` against `(caller, invoked_by, sponsored_by)` per §3.3.
pub fn evaluate_policy_rule(
    policy: &AgentPolicyRule,
    local_site: &str,
    target_agent: &Address,
    caller: &Address,
    invoked_by: Option<&Address>,
    sponsored_by: Option<&Address>,
) -> AgentAccessDecision {
    let effective_caller = invoked_by.unwrap_or(caller);
    if policy.access_mode == "local"
        && (caller.site != local_site || effective_caller.site != local_site)
    {
        return AgentAccessDecision::Reject {
            reason: format!(
                "Local-mode agent {} rejects non-local caller {}",
                target_agent, effective_caller
            ),
        };
    }

    let is_indirect = !same_account_id(effective_caller, caller);
    let caller_held = is_indirect
        && address_matches_any(caller, &policy.hold)
        && !address_matches_any(caller, &policy.allow);

    if address_matches_any(effective_caller, &policy.allow) {
        if caller_held {
            return AgentAccessDecision::Hold {
                reason: format!(
                    "Indirect caller {} held for approval on {}",
                    caller, target_agent
                ),
                approvers: policy.approvers.clone(),
            };
        }
        return AgentAccessDecision::Allow { sponsor: None };
    }

    if let Some(sponsor) = sponsored_by {
        if policy.sharable
            && sponsor.site == caller.site
            && sponsor.site == effective_caller.site
            && address_matches_any(sponsor, &policy.allow)
        {
            if caller_held {
                return AgentAccessDecision::Hold {
                    reason: format!(
                        "Indirect caller {} held for approval on {}",
                        caller, target_agent
                    ),
                    approvers: policy.approvers.clone(),
                };
            }
            return AgentAccessDecision::Allow {
                sponsor: Some(sponsor.clone()),
            };
        }
        return AgentAccessDecision::Reject {
            reason: format!(
                "Invalid or unauthorized sponsor {} for {} calling {}",
                sponsor, effective_caller, target_agent
            ),
        };
    }

    // Un-sponsored cross-site indirect calls reject; same-site indirect calls evaluate hold / unmatched_action.
    if is_indirect && (caller.site != local_site || effective_caller.site != local_site) {
        return AgentAccessDecision::Reject {
            reason: format!(
                "Cross-site indirect caller {} lacks direct allow or valid sponsor for {}",
                effective_caller, target_agent
            ),
        };
    }

    if address_matches_any(effective_caller, &policy.hold) || caller_held {
        return AgentAccessDecision::Hold {
            reason: format!(
                "Inbound caller {} requires approval to access {}",
                effective_caller, target_agent
            ),
            approvers: policy.approvers.clone(),
        };
    }

    match policy.unmatched_action.as_str() {
        "allow" => AgentAccessDecision::Allow { sponsor: None },
        "hold" => AgentAccessDecision::Hold {
            reason: format!(
                "Unmatched caller {} held for approval on {}",
                effective_caller, target_agent
            ),
            approvers: policy.approvers.clone(),
        },
        _ => AgentAccessDecision::Reject {
            reason: format!(
                "Caller {} is rejected by policy on {}",
                effective_caller, target_agent
            ),
        },
    }
}

const PEER_PAIR_TTL: chrono::Duration = chrono::Duration::minutes(5);

fn parse_pair_time(value: &str) -> FedResult<DateTime<Utc>> {
    value
        .parse()
        .map_err(|_| FedError::conflict("Invalid pairing timestamp"))
}

fn pair_deadline(created_at: DateTime<Utc>) -> FedResult<DateTime<Utc>> {
    created_at
        .checked_add_signed(PEER_PAIR_TTL)
        .ok_or_else(|| FedError::conflict("Invalid pairing timestamp"))
}

fn require_live_pair(created_at: DateTime<Utc>, now: DateTime<Utc>) -> FedResult<()> {
    if now >= pair_deadline(created_at)? {
        return Err(FedError::conflict("Peer pairing request expired"));
    }
    Ok(())
}

fn peer_request_from_row(row: &sqlx::sqlite::SqliteRow) -> FedResult<PeerRequestRecord> {
    let created_at = parse_pair_time(row.try_get("created_at")?)?;
    let expires_at = pair_deadline(created_at)?;
    let mut status: String = row.try_get("status")?;
    if status == "pending" && Utc::now() >= expires_at {
        status = "expired".into();
    }
    Ok(PeerRequestRecord {
        id: row.try_get("id")?,
        peer_site_id: row.try_get("peer_site_id")?,
        peer_site_uuid: row.try_get("peer_site_uuid")?,
        peer_spiffe_id: row.try_get("peer_spiffe_id")?,
        peer_trust_domain: row.try_get("peer_trust_domain")?,
        peer_public_key_b64: row.try_get("peer_public_key_b64")?,
        peer_endpoint: row.try_get("peer_endpoint")?,
        peer_description: row.try_get("peer_description")?,
        pair_nonce: row.try_get("pair_nonce")?,
        direction: row.try_get("direction")?,
        status,
        decided_by: row.try_get("decided_by")?,
        decided_at: row.try_get("decided_at")?,
        created_at,
        expires_at,
        remote_request_id: None,
    })
}

impl FederationEngine {
    /// Check whether `addr` matches a principal pattern (`Address` / ACL pattern or `oidc:<issuer>|<subject>`).
    pub(crate) async fn matches_principal_entry_tx(
        &self,
        conn: &mut SqliteConnection,
        addr: &Address,
        entry: &str,
    ) -> FedResult<bool> {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        if let Some(oidc_spec) = trimmed.strip_prefix("oidc:") {
            let Some((expected_issuer, expected_subject)) = oidc_spec.split_once('|') else {
                return Ok(false);
            };
            let rows = sqlx::query(
                "SELECT address, issuer, subject FROM users WHERE site_id = $1 AND archived = 0",
            )
            .bind(self.site_id())
            .fetch_all(&mut *conn)
            .await?;
            for r in rows {
                let row_addr_str: String = r.get(0);
                if let Ok(parsed) = Address::from_str(&row_addr_str)
                    && same_account_id(&parsed, addr)
                {
                    let iss: String = r.get(1);
                    let sub: String = r.get(2);
                    return Ok(iss == expected_issuer && sub == expected_subject);
                }
            }
            return Ok(false);
        }
        Ok(addr.matches_acl_pattern(trimmed))
    }

    /// Check whether `actor` is an active local site admin (`users.is_admin = 1` and `archived = 0`).
    pub(crate) async fn is_site_admin_tx(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
    ) -> FedResult<bool> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Ok(false);
        }
        let is_admin: Option<i64> = sqlx::query_scalar(
            "SELECT is_admin FROM users WHERE site_id = $1 AND address = $2 AND archived = 0",
        )
        .bind(self.site_id())
        .bind(actor.address.as_canonical())
        .fetch_optional(&mut *conn)
        .await?;
        Ok(is_admin == Some(1))
    }

    /// Async pool-backed convenience wrapper around [`Self::is_site_admin_tx`].
    pub async fn is_site_admin_async(&self, actor: &Actor) -> FedResult<bool> {
        let mut conn = self.db.pool().acquire().await?;
        self.is_site_admin_tx(&mut *conn, actor).await
    }

    /// Console/test-only admin privilege setter (never exposed over HTTP routes).
    /// Accepts a canonical user address, ACL pattern (`alice@site~*`), short name, or `oidc:<issuer>|<subject>`.
    pub async fn grant_console_admin(&self, principal: &str) -> FedResult<Address> {
        let trimmed = principal.trim();
        if trimmed.is_empty() {
            return Err(FedError::BadRequest("Empty admin principal".into()));
        }
        if let Some(oidc_spec) = trimmed.strip_prefix("oidc:")
            && let Some((issuer, subject)) = oidc_spec.split_once('|')
        {
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT address FROM users
                 WHERE site_id = $1 AND issuer = $2 AND subject = $3 AND archived = 0",
            )
            .bind(self.site_id())
            .bind(issuer.trim())
            .bind(subject.trim())
            .fetch_optional(self.db.pool())
            .await?;
            if existing.is_none() {
                let sub = subject.trim();
                let _ = self
                    .ensure_human_user(issuer.trim(), sub, sub, sub)
                    .await?;
            }
        }

        let mut tx = self.db.begin_write().await?;
        let rows = sqlx::query(
            "SELECT id, address, issuer, subject FROM users WHERE site_id = $1 AND archived = 0",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        let mut matched: Option<(String, Address)> = None;
        for row in rows {
            let uid: String = row.get(0);
            let addr_str: String = row.get(1);
            let issuer: String = row.get(2);
            let subject: String = row.get(3);
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let hit = if let Some(spec) = trimmed.strip_prefix("oidc:") {
                spec.split_once('|')
                    .is_some_and(|(i, s)| i.trim() == issuer && s.trim() == subject)
            } else {
                addr.as_canonical().eq_ignore_ascii_case(trimmed)
                    || addr.matches_acl_pattern(trimmed)
                    || addr.short_name().eq_ignore_ascii_case(trimmed)
                    || format!("{}@{}", addr.short_name(), addr.site).eq_ignore_ascii_case(trimmed)
                    || subject == trimmed
            };
            if hit {
                matched = Some((uid, addr));
                break;
            }
        }

        let Some((uid, addr)) = matched else {
            return Err(FedError::NotFound(format!(
                "No active registered user matches '{trimmed}' on site '{}'",
                self.site_id()
            )));
        };

        sqlx::query("UPDATE users SET is_admin = 1 WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(&uid)
            .execute(&mut *tx)
            .await?;

        let now_ms = dt_to_ms(Utc::now());
        sqlx::query(
            "UPDATE worker_policy_states
             SET permission_policy_version = permission_policy_version + 1,
                 permission_updated_at = $2
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(addr)
    }

    /// Check whether `addr` refers to a currently `Active` (non-archived, non-deleted) local account.
    pub(crate) async fn is_account_active_tx(
        &self,
        conn: &mut SqliteConnection,
        addr: &Address,
    ) -> FedResult<bool> {
        if addr.site != self.site_id() || addr.name.eq_ignore_ascii_case("deleted") {
            return Ok(false);
        }
        if let Some(id) = addr.discriminator_id() {
            // Check agents by immutable (site_id, agent_id)
            let agent_archived: Option<i64> = sqlx::query_scalar(
                "SELECT archived FROM agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some(arch) = agent_archived {
                return Ok(arch == 0);
            }

            // Check users by address / id
            let user_rows = sqlx::query(
                "SELECT address, archived FROM users WHERE site_id = $1",
            )
            .bind(self.site_id())
            .fetch_all(&mut *conn)
            .await?;
            for r in user_rows {
                let row_addr_str: String = r.get(0);
                if let Ok(parsed) = Address::from_str(&row_addr_str)
                    && same_account_id(&parsed, addr)
                {
                    return Ok(r.get::<i64, _>(1) == 0);
                }
            }
        }

        // Check agents by address (or matching (site, id))
        let agent_rows = sqlx::query(
            "SELECT address, archived, retired FROM agents WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        for r in agent_rows {
            let row_addr_str: String = r.get(0);
            if let Ok(parsed) = Address::from_str(&row_addr_str)
                && same_account_id(&parsed, addr)
            {
                return Ok(r.get::<i64, _>(1) == 0 && r.get::<i64, _>(2) == 0);
            }
        }
        Ok(false)
    }

    /// Persist or update an agent ACL policy rule in `agent_policies`.
    pub async fn upsert_agent_policy(&self, rule: &AgentPolicyRule) -> FedResult<()> {
        let mut tx = self.db.begin_write().await?;
        self.upsert_agent_policy_tx(&mut *tx, rule).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn upsert_agent_policy_tx(
        &self,
        conn: &mut SqliteConnection,
        rule: &AgentPolicyRule,
    ) -> FedResult<()> {
        let allow_json = to_json(&rule.allow)?;
        let hold_json = to_json(&rule.hold)?;
        let approvers_json = to_json(&rule.approvers)?;
        let sharable_i64: i64 = if rule.sharable { 1 } else { 0 };
        sqlx::query(
            "INSERT INTO agent_policies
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
        .execute(&mut *conn)
        .await?;

        let acl_value = json!({
            "accessMode": rule.access_mode,
            "allow": rule.allow,
            "hold": rule.hold,
            "approvers": rule.approvers,
            "sharable": rule.sharable,
            "unmatchedAction": rule.unmatched_action,
        });
        let mut candidate_addrs = vec![rule.agent_address.clone()];
        if let Ok(parsed) = Address::from_str(&rule.agent_address) {
            let short_addr = format!("{}@{}", parsed.short_name(), parsed.site);
            if short_addr != rule.agent_address {
                candidate_addrs.push(short_addr);
            }
        }
        for candidate in candidate_addrs {
            if let Some(existing_caps) = sqlx::query_scalar::<_, String>(
                "SELECT capabilities FROM directory_resources WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&candidate)
            .fetch_optional(&mut *conn)
            .await?
            {
                let mut caps = parse_json(&existing_caps).unwrap_or_else(|_| json!({}));
                if !caps.is_object() {
                    caps = json!({});
                }
                if let Some(obj) = caps.as_object_mut() {
                    obj.insert("acl".to_owned(), acl_value.clone());
                }
                let caps_str = to_json(&caps)?;
                sqlx::query(
                    "UPDATE directory_resources
                     SET capabilities = $1
                     WHERE site_id = $2 AND address = $3",
                )
                .bind(&caps_str)
                .bind(self.site_id())
                .bind(&candidate)
                .execute(&mut *conn)
                .await?;
            }
        }
        Ok(())
    }

    /// List all configured agent ACL policies for this site.
    pub async fn list_agent_policies(&self) -> FedResult<Vec<AgentPolicyRule>> {
        let rows = sqlx::query(
            "SELECT agent_address, access_mode, allow_json, hold_json,
                    approvers_json, sharable, unmatched_action
             FROM agent_policies
             WHERE site_id = $1
             ORDER BY agent_address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut rules = Vec::with_capacity(rows.len());
        for row in rows {
            rules.push(row_to_agent_policy(&row)?);
        }
        Ok(rules)
    }

    /// Load an `AgentPolicyRule` matching `target_agent` (matching `(site, id)` across renames,
    /// or bare `<worker>@<site>` for worker resources).
    pub(crate) async fn load_agent_policy_tx(
        &self,
        conn: &mut SqliteConnection,
        target_agent: &Address,
    ) -> FedResult<Option<AgentPolicyRule>> {
        let rows = sqlx::query(
            "SELECT agent_address, access_mode, allow_json, hold_json,
                    approvers_json, sharable, unmatched_action
             FROM agent_policies
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        for row in &rows {
            let addr_str: String = row.get(0);
            if let Ok(parsed) = Address::from_str(&addr_str)
                && same_account_id(&parsed, target_agent)
            {
                return Ok(Some(row_to_agent_policy(row)?));
            }
        }
        Ok(None)
    }

    pub(crate) async fn load_effective_resource_acl_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
    ) -> FedResult<Option<AgentPolicyRule>> {
        if let Some(local_policy) = self.load_agent_policy_tx(conn, resource).await? {
            return Ok(Some(local_policy));
        }
        let mut candidates = vec![resource.as_canonical()];
        if resource.discriminator_id().is_some() {
            candidates.push(format!("{}@{}", resource.short_name(), resource.site));
        }
        for addr in candidates {
            for table in ["directory_resources"] {
                let sql = format!(
                    "SELECT capabilities FROM {table} WHERE site_id = $1 AND address = $2"
                );
                if let Some(caps_str) = sqlx::query_scalar::<_, String>(&sql)
                    .bind(self.site_id())
                    .bind(&addr)
                    .fetch_optional(&mut *conn)
                    .await?
                    && let Ok(caps) = parse_json(&caps_str)
                    && let Some(acl) = caps.get("acl")
                {
                    let access_mode = acl
                        .get("accessMode")
                        .and_then(Value::as_str)
                        .unwrap_or("mesh")
                        .to_owned();
                    let parse_list = |key: &str| -> Vec<String> {
                        acl.get(key)
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    return Ok(Some(AgentPolicyRule {
                        agent_address: resource.as_canonical(),
                        access_mode,
                        allow: parse_list("allow"),
                        hold: parse_list("hold"),
                        approvers: parse_list("approvers"),
                        sharable: acl
                            .get("sharable")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        unmatched_action: acl
                            .get("unmatchedAction")
                            .and_then(Value::as_str)
                            .unwrap_or("hold")
                            .to_owned(),
                    }));
                }
            }
        }
        Ok(None)
    }

    /// Resolve human owners / approvers on `self.site_id()` responsible for approving requests to
    /// `resource`.
    pub async fn resolve_local_resource_owners(
        &self,
        resource: &Address,
    ) -> FedResult<Vec<Address>> {
        let mut conn = self.db.pool().acquire().await?;
        self.resolve_local_resource_owners_tx(&mut conn, resource)
            .await
    }

    pub(crate) async fn resolve_local_resource_owners_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
    ) -> FedResult<Vec<Address>> {
        if let Some((slot_id, origin_site)) =
            crate::federation::account_pool::parse_slot_resource_address(resource)
        {
            let mut slot_owners = Vec::new();
            if let Some(auth) = self
                .resolve_slot_local_authority_tx(conn, slot_id, origin_site)
                .await?
            {
                slot_owners.push(auth);
            }
            return Ok(slot_owners);
        }

        let local_humans: Vec<Address> = sqlx::query_scalar::<_, String>(
            "SELECT address FROM users WHERE site_id = $1 AND archived = 0 ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .filter_map(|s| Address::from_str(&s).ok())
        .collect();

        let mut owners: Vec<Address> = Vec::new();
        let mut push_unique = |addr: Address| {
            if !owners.iter().any(|o| same_account_id(o, &addr)) {
                owners.push(addr);
            }
        };

        if let Some(acl) = self.load_effective_resource_acl_tx(conn, resource).await? {
            for pat in acl.approvers.iter().chain(acl.allow.iter()) {
                let pat = pat.trim();
                if pat == "*" || pat.starts_with("*@") {
                    continue;
                }
                let mut matched_existing = false;
                for human in &local_humans {
                    if self.matches_principal_entry_tx(conn, human, pat).await? {
                        push_unique(human.clone());
                        matched_existing = true;
                    }
                }
                if !matched_existing
                    && let Ok(parsed) = Address::from_str(pat)
                    && parsed.site == self.site_id()
                    && parsed.is_account()
                {
                    push_unique(parsed);
                }
            }
        }

        for table in ["directory_resources"] {
            let sql = format!("SELECT capabilities FROM {table} WHERE site_id = $1 AND address = $2");
            if let Some(caps_str) = sqlx::query_scalar::<_, String>(&sql)
                .bind(self.site_id())
                .bind(resource.as_canonical())
                .fetch_optional(&mut *conn)
                .await?
                && let Ok(caps) = parse_json(&caps_str)
            {
                if let Some(single) = caps.get("owner").and_then(Value::as_str)
                    && let Ok(parsed) = Address::from_str(single)
                    && parsed.site == self.site_id()
                    && parsed.is_account()
                {
                    push_unique(parsed);
                }
                if let Some(arr) = caps.get("owners").and_then(Value::as_array) {
                    for item in arr.iter().filter_map(Value::as_str) {
                        if let Ok(parsed) = Address::from_str(item)
                            && parsed.site == self.site_id()
                            && parsed.is_account()
                        {
                            push_unique(parsed);
                        }
                    }
                }
            }
        }

        Ok(owners)
    }

    /// Evaluate inbound ACL access for `target_conv` per §3.3:
    /// - Rejects cross-site `invoked_by` forgery (`invoked_by.site != caller.site`).
    /// - Resolves `conv` by `(target_conv.site, target_conv.id)` and loads its `worker_address`.
    /// - Intersects `worker_res.agent_policy` and `conv`'s `AgentPolicy`.
    /// - Removes any `mesh` empty-list shortcuts.
    pub(crate) async fn evaluate_inbound_access_tx(
        &self,
        tx: &mut SqliteConnection,
        target_conv: &Address,
        original_from: &Address,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
        _now: DateTime<Utc>,
    ) -> FedResult<AgentAccessDecision> {
        if let Some(invoked) = invoked_by
            && invoked.site != original_from.site
        {
            return Ok(AgentAccessDecision::Reject {
                reason: "Cross-site invoked_by forgery rejected".into(),
            });
        }

        // Load agent by immutable (site, id) if present, to find worker_address, account_slot_id, and current canonical address.
        let mut conv_address = target_conv.clone();
        let mut worker_address: Option<Address> = None;
        let mut account_slot_id = String::new();

        if let Some(id) = target_conv.discriminator_id() {
            if let Some(row) = sqlx::query(
                "SELECT address, worker_address, account_slot_id FROM agents
                 WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            {
                let addr_str: String = row.get(0);
                let worker_str: String = row.get(1);
                account_slot_id = row.get::<String, _>(2).trim().to_owned();
                if let Ok(a) = Address::from_str(&addr_str) {
                    conv_address = a;
                }
                if let Ok(w) = Address::from_str(&worker_str) {
                    worker_address = Some(w);
                }
            }
        }

        let worker_decision = if let Some(ref wa) = worker_address {
            if let Some(w_policy) = self.load_agent_policy_tx(tx, wa).await? {
                evaluate_policy_rule(
                    &w_policy,
                    self.site_id(),
                    &conv_address,
                    original_from,
                    invoked_by,
                    sponsored_by,
                )
            } else {
                AgentAccessDecision::Allow { sponsor: None }
            }
        } else {
            AgentAccessDecision::Allow { sponsor: None }
        };

        if matches!(worker_decision, AgentAccessDecision::Reject { .. }) {
            return Ok(worker_decision);
        }

        let agent_decision = if let Some(policy) = self.load_agent_policy_tx(tx, &conv_address).await? {
            evaluate_policy_rule(
                &policy,
                self.site_id(),
                &conv_address,
                original_from,
                invoked_by,
                sponsored_by,
            )
        } else {
            AgentAccessDecision::Allow { sponsor: None }
        };

        if matches!(agent_decision, AgentAccessDecision::Reject { .. }) {
            return Ok(agent_decision);
        }

        // Turn-time bound account slot policy re-evaluation.
        let mut slot_hold: Option<AgentAccessDecision> = None;
        if !account_slot_id.is_empty() {
            let Some(slot) = self
                .load_worker_account_row_tx(tx, &account_slot_id)
                .await?
            else {
                return Ok(AgentAccessDecision::Reject {
                    reason: "Bound account slot not found or logged out".into(),
                });
            };
            if slot.health == "logged_out" {
                return Ok(AgentAccessDecision::Reject {
                    reason: "Bound account slot has been logged out".into(),
                });
            }
            if slot.health == "loading" {
                return Ok(AgentAccessDecision::Reject {
                    reason: "Bound account slot is still loading models and quota information"
                        .into(),
                });
            }
            if slot.health == "unavailable" {
                let detail = slot
                    .quota_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let reason = match detail {
                    Some(d) => format!(
                        "Bound account slot is unavailable: {d}; please fix or wait for periodic check"
                    ),
                    None => "Bound account slot is unavailable; please fix or wait for periodic check"
                        .to_owned(),
                };
                return Ok(AgentAccessDecision::Reject { reason });
            }
            let effective_caller = invoked_by.unwrap_or(original_from);
            match self
                .evaluate_slot_access_tx(tx, &slot, effective_caller, sponsored_by, _now)
                .await?
            {
                crate::federation::account_pool::SlotAccessDecision::Reject(reason) => {
                    return Ok(AgentAccessDecision::Reject { reason });
                }
                crate::federation::account_pool::SlotAccessDecision::Hold { approver, reason } => {
                    slot_hold = Some(AgentAccessDecision::Hold {
                        reason,
                        approvers: vec![approver.as_canonical()],
                    });
                }
                crate::federation::account_pool::SlotAccessDecision::Allow => {}
            }
        }

        if matches!(worker_decision, AgentAccessDecision::Hold { .. }) {
            return Ok(worker_decision);
        }
        if matches!(agent_decision, AgentAccessDecision::Hold { .. }) {
            return Ok(agent_decision);
        }
        if let Some(sh) = slot_hold {
            return Ok(sh);
        }
        Ok(agent_decision)
    }

    /// Evaluate inbound ACL policy (convenience wrapper over `evaluate_inbound_access_tx`).
    pub async fn evaluate_agent_access(
        &self,
        target_agent: &Address,
        caller: &Address,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
    ) -> FedResult<AgentAccessDecision> {
        let mut conn = self.db.pool().acquire().await?;
        self.evaluate_inbound_access_tx(
            &mut conn,
            target_agent,
            caller,
            invoked_by,
            sponsored_by,
            Utc::now(),
        )
        .await
    }

    #[allow(dead_code)]
    pub(crate) async fn evaluate_agent_access_tx(
        &self,
        conn: &mut SqliteConnection,
        target_agent: &Address,
        caller: &Address,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
    ) -> FedResult<AgentAccessDecision> {
        self.evaluate_inbound_access_tx(
            conn,
            target_agent,
            caller,
            invoked_by,
            sponsored_by,
            Utc::now(),
        )
        .await
    }

    /// Check whether a `ResourceShare` row is active at `now`:
    /// - `policy != "always_ask"` and `(expires_at is null or now < expires_at)`
    /// - `grantor`, `grantee`, and (if local) `resource` are all `Active`.
    pub(crate) async fn is_share_row_active_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
        grantor: &Address,
        grantee: &Address,
        policy: &str,
        expires_at: Option<&str>,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        if !is_share_policy_currently_active(policy, expires_at, now) {
            return Ok(false);
        }
        if grantor.site != self.site_id() || grantee.site != self.site_id() {
            return Ok(false);
        }
        if !self.is_account_active_tx(conn, grantor).await? {
            return Ok(false);
        }
        if !self.is_account_active_tx(conn, grantee).await? {
            return Ok(false);
        }
        if let Some((slot_id, origin_site)) =
            crate::federation::account_pool::parse_slot_resource_address(resource)
        {
            if !self
                .is_slot_resource_active_tx(conn, slot_id, origin_site)
                .await?
            {
                return Ok(false);
            }
        } else if resource.site == self.site_id() && !self.is_account_active_tx(conn, resource).await? {
            return Ok(false);
        }
        Ok(true)
    }

    /// Check whether an active standing sponsor share exists for `(resource, grantor, grantee)` at `now`.
    pub(crate) async fn has_active_sponsor_share_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
        grantor: &Address,
        grantee: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        if grantor.site != self.site_id() || grantee.site != self.site_id() {
            return Ok(false);
        }
        let rows = sqlx::query(
            "SELECT resource_address, grantor_address, grantee_address, policy, expires_at
             FROM resource_shares
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        for row in rows {
            let row_res = Address::from_str(row.get::<&str, _>(0))?;
            let row_grantor = Address::from_str(row.get::<&str, _>(1))?;
            let row_grantee = Address::from_str(row.get::<&str, _>(2))?;
            if !same_account_id(&row_res, resource)
                || !same_account_id(&row_grantor, grantor)
                || !same_account_id(&row_grantee, grantee)
            {
                continue;
            }
            let policy: String = row.get(3);
            let expires_at: Option<String> = row.get(4);
            if self
                .is_share_row_active_tx(
                    conn,
                    &row_res,
                    &row_grantor,
                    &row_grantee,
                    &policy,
                    expires_at.as_deref(),
                    now,
                )
                .await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check whether an active target-site local Execution Gate hold-bypass share exists for
    /// `(resource, grantee)` at `now` (§3.3).
    pub(crate) async fn has_active_local_gate_share_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
        grantee: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        if resource.site != self.site_id() || grantee.site != self.site_id() {
            return Ok(false);
        }
        let rows = sqlx::query(
            "SELECT resource_address, grantor_address, grantee_address, policy, expires_at
             FROM resource_shares
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        for row in rows {
            let row_res = Address::from_str(row.get::<&str, _>(0))?;
            let row_grantor = Address::from_str(row.get::<&str, _>(1))?;
            let row_grantee = Address::from_str(row.get::<&str, _>(2))?;
            if !same_account_id(&row_res, resource) || !same_account_id(&row_grantee, grantee) {
                continue;
            }
            let policy: String = row.get(3);
            let expires_at: Option<String> = row.get(4);
            if self
                .is_share_row_active_tx(
                    conn,
                    &row_res,
                    &row_grantor,
                    &row_grantee,
                    &policy,
                    expires_at.as_deref(),
                    now,
                )
                .await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Resolve a same-site 1-hop resource share sponsor for an outbound call from `caller` to `resource`.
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
        conn: &mut SqliteConnection,
        caller: &Address,
        resource: &Address,
    ) -> FedResult<Option<Address>> {
        if caller.site != self.site_id() {
            return Ok(None);
        }
        let now = Utc::now();
        let rows = sqlx::query(
            "SELECT resource_address, grantor_address, grantee_address, policy, expires_at
             FROM resource_shares
             WHERE site_id = $1
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        for row in rows {
            let row_res = Address::from_str(row.get::<&str, _>(0))?;
            if !same_account_id(&row_res, resource) {
                continue;
            }
            let grantor = Address::from_str(row.get::<&str, _>(1))?;
            let grantee = Address::from_str(row.get::<&str, _>(2))?;
            if !same_account_id(&grantee, caller) {
                continue;
            }
            let policy: String = row.get(3);
            let expires_at: Option<String> = row.get(4);
            if self
                .is_share_row_active_tx(
                    conn,
                    &row_res,
                    &grantor,
                    &grantee,
                    &policy,
                    expires_at.as_deref(),
                    now,
                )
                .await?
            {
                return Ok(Some(grantor));
            }
        }
        Ok(None)
    }

    pub(crate) async fn evaluate_outbound_resource_access_tx(
        &self,
        conn: &mut SqliteConnection,
        caller: &Address,
        resource: &Address,
    ) -> FedResult<OutboundResourceDecision> {
        let owners = self.resolve_local_resource_owners_tx(conn, resource).await?;
        let acl = self.load_effective_resource_acl_tx(conn, resource).await?;

        let directly_allowed = match &acl {
            Some(rule) => {
                if rule.access_mode == "local"
                    && (caller.site != self.site_id() || resource.site != self.site_id())
                {
                    false
                } else if address_matches_any(caller, &rule.allow)
                    || address_matches_any(caller, &rule.approvers)
                {
                    true
                } else if address_matches_any(caller, &rule.hold) {
                    false
                } else {
                    rule.unmatched_action == "allow" && owners.is_empty()
                }
            }
            None => {
                owners.is_empty() || owners.iter().any(|o| same_account_id(o, caller))
            }
        };

        if directly_allowed {
            return Ok(OutboundResourceDecision::Allowed { sponsor: None });
        }

        if let Some(sponsor) = self
            .resolve_outbound_sponsor_tx(conn, caller, resource)
            .await?
        {
            return Ok(OutboundResourceDecision::Allowed {
                sponsor: Some(sponsor),
            });
        }

        let effective_owners = if owners.is_empty() {
            sqlx::query_scalar::<_, String>(
                "SELECT address FROM users
                 WHERE site_id = $1 AND archived = 0 AND is_admin = 1",
            )
            .bind(self.site_id())
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .filter_map(|s| Address::from_str(&s).ok())
            .collect()
        } else {
            owners
        };

        if effective_owners.is_empty() {
            return Ok(OutboundResourceDecision::Allowed { sponsor: None });
        }

        Ok(OutboundResourceDecision::NeedsApproval {
            owners: effective_owners,
            reason: format!(
                "{} requests permission to use resource {}",
                caller, resource
            ),
        })
    }

    #[allow(dead_code)]
    pub(crate) async fn record_resource_request_tx(
        &self,
        conn: &mut SqliteConnection,
        resource: &Address,
        grantor: &Address,
        grantee: &Address,
    ) -> FedResult<ResourceShareRecord> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let row = sqlx::query(
            "INSERT INTO resource_shares
                (id, site_id, resource_address, grantor_address, grantee_address,
                 policy, expires_at, last_requested_at, request_count, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'always_ask', NULL, $6, 1, $6, $6)
             ON CONFLICT (site_id, resource_address, grantor_address, grantee_address) DO UPDATE SET
                last_requested_at = excluded.last_requested_at,
                request_count = resource_shares.request_count + 1,
                updated_at = excluded.updated_at
             RETURNING id, policy, expires_at, last_requested_at, request_count, created_at, updated_at",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .bind(grantor.as_canonical())
        .bind(grantee.as_canonical())
        .bind(&now_str)
        .fetch_one(&mut *conn)
        .await?;

        let policy: String = row.get(1);
        let expires_at: Option<String> = row.get(2);
        let active = self
            .is_share_row_active_tx(
                conn,
                resource,
                grantor,
                grantee,
                &policy,
                expires_at.as_deref(),
                now,
            )
            .await?;
        Ok(ResourceShareRecord {
            id: row.get(0),
            resource_address: resource.clone(),
            grantor_address: grantor.clone(),
            grantee_address: grantee.clone(),
            policy,
            expires_at,
            last_requested_at: row.get(3),
            request_count: row.get(4),
            active,
            created_at: row.get(5),
            updated_at: row.get(6),
        })
    }

    /// Update or create the owner's standing share policy (`always_ask`, `1d`, `1w`, `1m`, `3m`, `1y`,
    /// or `permanent`) for `grantee` on `resource`.
    pub async fn set_resource_share_policy(
        &self,
        actor: &Actor,
        resource: &Address,
        grantee: &Address,
        policy: &str,
    ) -> FedResult<ResourceShareRecord> {
        let mut tx = self.db.begin_write().await?;
        let rec = self
            .set_resource_share_policy_tx(&mut *tx, actor, resource, grantee, policy, Utc::now())
            .await?;
        tx.commit().await?;
        Ok(rec)
    }

    pub(crate) async fn set_resource_share_policy_tx(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
        resource: &Address,
        grantee: &Address,
        policy: &str,
        now: DateTime<Utc>,
    ) -> FedResult<ResourceShareRecord> {
        if !actor.is_human || !self.is_account_active_tx(conn, &actor.address).await? {
            return Err(FedError::Forbidden(
                "Only an active authenticated human user may configure resource share policies".into(),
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
        if !self.is_account_active_tx(conn, grantee).await? {
            return Err(FedError::Forbidden(format!(
                "Grantee {} is not an active account on site {}",
                grantee,
                self.site_id()
            )));
        }
        if let Some((slot_id, origin_site)) =
            crate::federation::account_pool::parse_slot_resource_address(resource)
        {
            if !self
                .is_slot_resource_active_tx(conn, slot_id, origin_site)
                .await?
            {
                return Err(FedError::Conflict {
                    message: format!(
                        "Account slot resource {} is not active on site {}",
                        resource,
                        self.site_id()
                    ),
                    details: None,
                });
            }
        } else if resource.site == self.site_id() {
            let active = if resource.is_worker_resource() {
                sqlx::query_scalar::<_, i64>(
                    "SELECT 1 FROM directory_resources
                     WHERE site_id = $1 AND resource_site = $1 AND LOWER(address) = LOWER($2)
                       AND kind = 'service' AND blocked = 0
                     LIMIT 1",
                )
                .bind(self.site_id())
                .bind(resource.as_canonical())
                .fetch_optional(&mut *conn)
                .await?
                .is_some()
            } else {
                self.is_account_active_tx(conn, resource).await?
            };
            if !active {
                return Err(FedError::Conflict {
                    message: format!("Resource {} is not active on site {}", resource, self.site_id()),
                    details: None,
                });
            }
        }

        let expires_at = compute_share_expiry(policy, now)?;
        let now_str = now.to_rfc3339();
        let id = Uuid::new_v4().to_string();

        let owners = self.resolve_local_resource_owners_tx(conn, resource).await?;
        let existing_grantor = sqlx::query_scalar::<_, String>(
            "SELECT grantor_address FROM resource_shares
             WHERE site_id = $1 AND resource_address = $2 AND grantor_address = $3 AND grantee_address = $4",
        )
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .bind(actor.address.as_canonical())
        .bind(grantee.as_canonical())
        .fetch_optional(&mut *conn)
        .await?;

        let is_owner = owners.iter().any(|o| same_account_id(o, &actor.address));
        let is_admin = self.is_site_admin_tx(conn, actor).await?;
        let is_creator = if let Some(res_id) = resource.discriminator_id()
            && resource.site == self.site_id()
        {
            sqlx::query_scalar::<_, String>(
                "SELECT creator_address FROM agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(res_id)
            .fetch_optional(&mut *conn)
            .await?
            .as_deref()
            .and_then(|c| Address::from_str(c).ok())
            .is_some_and(|c| same_account_id(&c, &actor.address))
        } else {
            false
        };

        if !owners.is_empty() {
            if !is_owner && !is_creator && existing_grantor.is_none() && !is_admin {
                return Err(FedError::Forbidden(format!(
                    "Actor {} is not an authorized owner of resource {}",
                    actor.address, resource
                )));
            }
        } else if !is_creator && existing_grantor.is_none() && !is_admin {
            return Err(FedError::Forbidden(format!(
                "Actor {} is not an authorized owner of resource {}",
                actor.address, resource
            )));
        }

        let row = sqlx::query(
            "INSERT INTO resource_shares
                (id, site_id, resource_address, grantor_address, grantee_address,
                 policy, expires_at, last_requested_at, request_count, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 0, $8, $8)
             ON CONFLICT (site_id, resource_address, grantor_address, grantee_address) DO UPDATE SET
                policy = excluded.policy,
                expires_at = excluded.expires_at,
                updated_at = excluded.updated_at
             RETURNING id, policy, expires_at, last_requested_at, request_count, created_at, updated_at",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .bind(actor.address.as_canonical())
        .bind(grantee.as_canonical())
        .bind(policy)
        .bind(&expires_at)
        .bind(&now_str)
        .fetch_one(&mut *conn)
        .await?;

        let stored_policy: String = row.get(1);
        let stored_exp: Option<String> = row.get(2);
        let active = self
            .is_share_row_active_tx(
                conn,
                resource,
                &actor.address,
                grantee,
                &stored_policy,
                stored_exp.as_deref(),
                now,
            )
            .await?;
        Ok(ResourceShareRecord {
            id: row.get(0),
            resource_address: resource.clone(),
            grantor_address: actor.address.clone(),
            grantee_address: grantee.clone(),
            policy: stored_policy,
            expires_at: stored_exp,
            last_requested_at: row.get(3),
            request_count: row.get(4),
            active,
            created_at: row.get(5),
            updated_at: row.get(6),
        })
    }

    /// Grant a same-site resource share (`permanent` policy).
    pub async fn grant_resource_share(
        &self,
        actor: &Actor,
        resource: &Address,
        grantee: &Address,
    ) -> FedResult<ResourceShareRecord> {
        self.set_resource_share_policy(actor, resource, grantee, "permanent")
            .await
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
        let mut conn = self.db.pool().acquire().await?;
        let row = sqlx::query(
            "SELECT grantor_address FROM resource_shares WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(share_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Resource share '{share_id}' not found")))?;

        let grantor_str: String = row.get(0);
        let is_grantor = Address::from_str(&grantor_str)
            .is_ok_and(|g| same_account_id(&g, &actor.address));
        let is_admin = self.is_site_admin_tx(&mut conn, actor).await?;
        if !is_grantor && !is_admin {
            return Err(FedError::Forbidden(
                "Only the share grantor or a site admin may revoke a resource share".into(),
            ));
        }

        sqlx::query("DELETE FROM resource_shares WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(share_id)
            .execute(&mut *conn)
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
        let mut conn = self.db.pool().acquire().await?;
        let is_admin = self.is_site_admin_tx(&mut conn, viewer).await?;
        let rows = sqlx::query(
            "SELECT id, resource_address, grantor_address, grantee_address,
                    policy, expires_at, last_requested_at, request_count, created_at, updated_at
             FROM resource_shares
             WHERE site_id = $1
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        let now = Utc::now();
        let mut records = Vec::new();
        for row in rows {
            let res_addr = Address::from_str(row.get::<&str, _>(1))?;
            let grantor_addr = Address::from_str(row.get::<&str, _>(2))?;
            let grantee_addr = Address::from_str(row.get::<&str, _>(3))?;
            if !is_admin
                && !same_account_id(&grantor_addr, &viewer.address)
                && !same_account_id(&grantee_addr, &viewer.address)
            {
                continue;
            }
            let policy: String = row.get(4);
            let expires_at: Option<String> = row.get(5);
            let active = self
                .is_share_row_active_tx(
                    &mut conn,
                    &res_addr,
                    &grantor_addr,
                    &grantee_addr,
                    &policy,
                    expires_at.as_deref(),
                    now,
                )
                .await?;
            records.push(ResourceShareRecord {
                id: row.get(0),
                resource_address: res_addr,
                grantor_address: grantor_addr,
                grantee_address: grantee_addr,
                policy,
                expires_at,
                last_requested_at: row.get(6),
                request_count: row.get(7),
                active,
                created_at: row.get(8),
                updated_at: row.get(9),
            });
        }
        Ok(records)
    }

    /// Look up a pinned peer in `site_pins` (1:1 per `remote_site_id`), joined with endpoint and block status.
    pub async fn list_pinned_peers(&self) -> FedResult<Vec<PinnedPeer>> {
        let rows = sqlx::query(
            "SELECT sp.remote_site_id, sp.remote_site_uuid, sp.trust_domain,
                    sp.public_key_b64, COALESCE(ds.endpoint, ''), COALESCE(ds.blocked, 0)
             FROM site_pins sp
             LEFT JOIN directory_sites ds
               ON ds.site_id = sp.site_id AND ds.remote_site_id = sp.remote_site_id
             WHERE sp.site_id = $1
             ORDER BY sp.remote_site_id ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let uuid_raw: Option<String> = r.get(1);
                let site_uuid = uuid_raw.as_deref().and_then(|s| Uuid::parse_str(s).ok());
                let blocked_i: i64 = r.get(5);
                PinnedPeer {
                    site_id: r.get(0),
                    site_uuid,
                    trust_domain: r.get(2),
                    public_key_b64: r.get(3),
                    endpoint: r.get(4),
                    blocked: blocked_i != 0,
                }
            })
            .collect())
    }

    pub async fn resolve_pinned_peer(&self, remote_site_id: &str) -> FedResult<Option<PinnedPeer>> {
        let mut conn = self.db.pool().acquire().await?;
        self.resolve_pinned_peer_tx(&mut conn, remote_site_id).await
    }

    pub(crate) async fn resolve_pinned_peer_tx(
        &self,
        conn: &mut SqliteConnection,
        remote_site_id: &str,
    ) -> FedResult<Option<PinnedPeer>> {
        let row = sqlx::query(
            "SELECT p.remote_site_uuid, p.trust_domain, p.public_key_b64,
                    s.endpoint, s.blocked
             FROM site_pins p
             LEFT JOIN directory_sites s
               ON s.site_id = p.site_id AND s.remote_site_id = p.remote_site_id
             WHERE p.site_id = $1 AND p.remote_site_id = $2
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(remote_site_id)
        .fetch_optional(&mut *conn)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let uuid_str: Option<String> = row.get(0);
        let site_uuid = uuid_str.as_deref().and_then(|s| Uuid::parse_str(s).ok());
        let trust_domain: Option<String> = row.get(1);
        let public_key_b64: String = row.get(2);
        let mut endpoint: String = row.get::<Option<String>, _>(3).unwrap_or_default();
        let blocked = row.get::<Option<i64>, _>(4).unwrap_or(0) != 0;

        if endpoint.trim().is_empty()
            && let Some(req_ep) = sqlx::query_scalar::<_, String>(
                "SELECT peer_endpoint FROM peer_requests
                 WHERE site_id = $1 AND peer_site_id = $2 AND status = 'approved'
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(self.site_id())
            .bind(remote_site_id)
            .fetch_optional(&mut *conn)
            .await?
        {
            endpoint = req_ep;
        }

        Ok(Some(PinnedPeer {
            site_id: remote_site_id.to_owned(),
            site_uuid,
            trust_domain,
            public_key_b64,
            endpoint,
            blocked,
        }))
    }

    /// Build an outbound HTTP client configured with SPIFFE URI SAN pinning
    /// (`spiffe://<pinned_trust_domain>/site/<target_site_id>`) when SPIFFE is enabled (§2.3, §3.1).
    pub(crate) async fn http_client_for_pinned_peer(
        &self,
        target_site_id: &str,
    ) -> FedResult<reqwest::Client> {
        let Some(svid) = &self.config.spiffe_svid else {
            return Ok(self.http_client.clone());
        };
        let pinned = self.resolve_pinned_peer(target_site_id).await?;
        let allowed_tds = match pinned.and_then(|p| p.trust_domain) {
            Some(td) if !td.trim().is_empty() => vec![td],
            _ => self.config.spiffe_trust_domains.clone(),
        };
        crate::spiffe::build_reqwest_client(
            svid,
            allowed_tds,
            Some(format!("/site/{target_site_id}")),
            Duration::from_secs(15),
        )
        .map_err(FedError::Internal)
    }

    fn http_client_for_pairing_target(
        &self,
        target_site_id: &str,
        trust_domain: Option<&str>,
        endpoint: &str,
    ) -> FedResult<reqwest::Client> {
        if endpoint.trim().starts_with("https://")
            && let Some(svid) = &self.config.spiffe_svid
        {
            let allowed_tds = match trust_domain.map(str::trim).filter(|s| !s.is_empty()) {
                Some(td) => vec![td.to_owned()],
                None => self.config.spiffe_trust_domains.clone(),
            };
            return crate::spiffe::build_reqwest_client(
                svid,
                allowed_tds,
                Some(format!("/site/{target_site_id}")),
                Duration::from_secs(15),
            )
            .map_err(FedError::Internal);
        }
        Ok(self.http_client.clone())
    }

    /// Pin and verify a remote site's `(trust_domain, site_uuid, public_key_b64)` 1:1 in `site_pins` (§3.1).
    /// Returns `Ok(true)` if already pinned identically, `Ok(false)` if newly pinned, or `409 Conflict` on mismatch.
    pub async fn pin_and_verify_remote_site(
        &self,
        remote_site_id: &str,
        remote_site_uuid: Option<Uuid>,
        trust_domain: Option<&str>,
        public_key_b64: &str,
    ) -> FedResult<()> {
        let mut tx = self.db.begin_write().await?;
        let _ = self
            .pin_and_verify_remote_site_tx(
                &mut *tx,
                remote_site_id,
                remote_site_uuid,
                trust_domain,
                public_key_b64,
            )
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn pin_and_verify_remote_site_tx(
        &self,
        tx: &mut SqliteConnection,
        remote_site_id: &str,
        remote_site_uuid: Option<Uuid>,
        trust_domain: Option<&str>,
        public_key_b64: &str,
    ) -> FedResult<bool> {
        let remote_site_id = remote_site_id.trim();
        let public_key_b64 = public_key_b64.trim();
        if remote_site_id.is_empty() || public_key_b64.is_empty() {
            return Err(FedError::BadRequest(
                "remote_site_id and public_key_b64 must be non-empty".into(),
            ));
        }
        let _ = decode_ml_dsa_44_public_key(public_key_b64)
            .map_err(|e| FedError::BadRequest(format!("Invalid ML-DSA-44 public key: {e}")))?;

        let derived_uuid = derive_site_uuid(public_key_b64);
        if let Some(u) = remote_site_uuid
            && u != derived_uuid
        {
            return Err(FedError::BadRequest(format!(
                "site_uuid {u} does not match public key derivation {derived_uuid}"
            )));
        }
        let effective_uuid = remote_site_uuid.unwrap_or(derived_uuid).to_string();
        let normalized_td = trust_domain.map(str::trim).filter(|s| !s.is_empty());

        if let Some(row) = sqlx::query(
            "SELECT remote_site_uuid, trust_domain, public_key_b64
             FROM site_pins
             WHERE site_id = $1 AND remote_site_id = $2",
        )
        .bind(self.site_id())
        .bind(remote_site_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            let existing_uuid: Option<String> = row.get(0);
            let existing_td: Option<String> = row.get(1);
            let existing_pk: String = row.get(2);

            if existing_pk != public_key_b64
                || existing_td.as_deref() != normalized_td
                || existing_uuid.as_deref() != Some(effective_uuid.as_str())
            {
                return Err(FedError::conflict(format!(
                    "Pinned identity mismatch for remote site '{remote_site_id}' (1:1 key pinning conflict)"
                )));
            }
            return Ok(true);
        }

        sqlx::query(
            "INSERT INTO site_pins
                (site_id, remote_site_id, remote_site_uuid, trust_domain, public_key_b64)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(self.site_id())
        .bind(remote_site_id)
        .bind(&effective_uuid)
        .bind(normalized_td)
        .bind(public_key_b64)
        .execute(&mut *tx)
        .await?;

        Ok(false)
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

    /// Verify and process a raw JSON `SignedPeerPair` (`POST /fed/v1/peer/pair`, §3.1)
    /// using verbatim RFC 8785 canonical JSON bytes.
    pub async fn receive_peer_pair_request_raw(
        &self,
        raw_body: &[u8],
        peer_site: Option<&str>,
        peer_spiffe: Option<&str>,
        peer_trust_domain: Option<&str>,
    ) -> FedResult<PeerRequestRecord> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("Pair payload must be valid UTF-8".into()))?;
        let signed: SignedPeerPair = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerPair JSON: {e}")))?;
        let raw_payload = extract_raw_json_member(raw_str, "payload")
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerPair payload JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'payload' member in SignedPeerPair".into()))?;
        verify_signed_peer_pair_verbatim(&raw_payload, &signed.signature_b64)
            .map_err(|e| FedError::Forbidden(format!("PeerPair PoP verification failed: {e}")))?;
        self.receive_peer_pair_request(signed, peer_site, peer_spiffe, peer_trust_domain)
            .await
    }

    /// Receive a `SignedPeerPair` request (`POST /fed/v1/peer/pair`, §3.1):
    /// - Verifies `payload.site_id == peer_site`, `payload.site_id != local_site`,
    ///   `payload.trust_domain == cert_trust_domain`, `payload.spiffe_id == cert_spiffe_id`,
    ///   valid 1312-byte ML-DSA-44 key, `derive_site_uuid(pk) == site_uuid`, PoP signature (`"chobits/pair/v2"`),
    ///   strict `https://` origin endpoint, `pair_nonce` uniqueness, and 1:1 pinning.
    pub async fn receive_peer_pair_request(
        &self,
        signed: SignedPeerPair,
        peer_site: Option<&str>,
        peer_spiffe: Option<&str>,
        peer_trust_domain: Option<&str>,
    ) -> FedResult<PeerRequestRecord> {
        verify_signed_peer_pair(&signed)
            .map_err(|e| FedError::Forbidden(format!("PeerPair PoP verification failed: {e}")))?;

        let payload = signed.payload;
        let peer_site_id = payload.site_id.trim().to_owned();
        if peer_site_id.is_empty() || peer_site_id == self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Invalid peer site_id '{}'",
                payload.site_id
            )));
        }
        if let Some(expected_site) = peer_site
            && expected_site != peer_site_id
        {
            return Err(FedError::Forbidden(format!(
                "Peer SVID site '{expected_site}' does not match payload.site_id '{peer_site_id}'"
            )));
        }
        if let Some(cert_td) = peer_trust_domain
            && payload.trust_domain.as_deref() != Some(cert_td)
        {
            return Err(FedError::Forbidden(format!(
                "Peer SVID trust_domain '{cert_td}' does not match payload.trust_domain {:?}",
                payload.trust_domain
            )));
        }
        if let Some(cert_spiffe) = peer_spiffe
            && payload.spiffe_id.as_deref() != Some(cert_spiffe)
        {
            return Err(FedError::Forbidden(format!(
                "Peer SVID spiffe_id '{cert_spiffe}' does not match payload.spiffe_id {:?}",
                payload.spiffe_id
            )));
        }

        let endpoint = validate_peer_endpoint_url(&payload.endpoint, self.config.allow_loopback_peers)?;
        let effective_spiffe = peer_spiffe
            .map(str::to_owned)
            .or_else(|| payload.spiffe_id.clone());
        let effective_td = peer_trust_domain
            .map(str::to_owned)
            .or_else(|| {
                effective_spiffe
                    .as_deref()
                    .and_then(|s| SpiffeId::parse(s).ok())
                    .map(|id| id.trust_domain().to_owned())
            })
            .or_else(|| payload.trust_domain.clone());

        let uuid_str = payload.site_uuid.to_string();
        let nonce_str = payload.pair_nonce.to_string();
        let features_json = to_json(&payload.features)?;
        let mut tx = self.db.begin_write().await?;
        let now = Utc::now();
        // Clock skew must never extend the receiving site's approval window.
        let created_at = payload.issued_at.min(now);
        require_live_pair(created_at, now)?;

        // Check pair_nonce uniqueness across prior inbound requests for this peer.
        let nonce_used: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM peer_requests
             WHERE site_id = $1 AND peer_site_id = $2 AND pair_nonce = $3",
        )
        .bind(self.site_id())
        .bind(&peer_site_id)
        .bind(&nonce_str)
        .fetch_one(&mut *tx)
        .await?;
        if nonce_used > 0 {
            return Err(FedError::conflict(format!(
                "Duplicate pair_nonce '{}' for peer '{}'",
                nonce_str, peer_site_id
            )));
        }

        // Check if peer is already 1:1 pinned in site_pins.
        let existing_pin = self.resolve_pinned_peer_tx(&mut *tx, &peer_site_id).await?;
        let already_pinned_match = if let Some(ref pin) = existing_pin {
            if pin.public_key_b64 != payload.public_key_b64
                || pin.trust_domain.as_deref() != effective_td.as_deref()
                || pin.site_uuid != Some(payload.site_uuid)
            {
                return Err(FedError::conflict(format!(
                    "Pinned identity mismatch for peer '{peer_site_id}' (key/trust_domain/site_uuid substitution rejected)"
                )));
            }
            true
        } else {
            false
        };

        let auto_accepted = already_pinned_match
            || self.matches_auto_accept(
                &peer_site_id,
                effective_spiffe.as_deref(),
                peer_spiffe.is_some(),
            );
        let status = if auto_accepted { "approved" } else { "pending" };
        let decided_by = if already_pinned_match {
            Some("pinned_re_pair".to_owned())
        } else if auto_accepted {
            Some("auto_accept".to_owned())
        } else {
            None
        };
        let decided_at = auto_accepted.then(|| now.to_rfc3339());

        if auto_accepted {
            if !already_pinned_match {
                self.pin_and_verify_remote_site_tx(
                    &mut *tx,
                    &peer_site_id,
                    Some(payload.site_uuid),
                    effective_td.as_deref(),
                    &payload.public_key_b64,
                )
                .await?;
            }
            let dir_entry = SiteDirectoryEntry {
                site_id: peer_site_id.clone(),
                endpoint: endpoint.clone(),
                public_key_b64: payload.public_key_b64.clone(),
                site_uuid: Some(payload.site_uuid),
                trust_domain: effective_td.clone(),
                description: payload.description.clone(),
                features: payload.features.clone(),
                refreshed_at: now,
            };
            self.upsert_pinned_directory_site_tx(&mut *tx, &dir_entry)
                .await?;
        }

        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO peer_requests
                (id, site_id, peer_site_id, peer_site_uuid, peer_spiffe_id, peer_trust_domain,
                 peer_public_key_b64, peer_endpoint, peer_description, peer_features_json,
                 pair_nonce, direction, status, decided_by, decided_at, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'inbound', $12, $13, $14, $15)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&peer_site_id)
        .bind(&uuid_str)
        .bind(effective_spiffe.as_deref())
        .bind(effective_td.as_deref())
        .bind(&payload.public_key_b64)
        .bind(&endpoint)
        .bind(&payload.description)
        .bind(&features_json)
        .bind(&nonce_str)
        .bind(status)
        .bind(decided_by.as_deref())
        .bind(decided_at.as_deref())
        .bind(created_at.to_rfc3339())
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(PeerRequestRecord {
            id,
            peer_site_id,
            peer_site_uuid: uuid_str,
            peer_spiffe_id: effective_spiffe,
            peer_trust_domain: effective_td,
            peer_public_key_b64: payload.public_key_b64,
            peer_endpoint: endpoint,
            peer_description: payload.description,
            pair_nonce: nonce_str,
            direction: "inbound".to_owned(),
            status: status.to_owned(),
            decided_by,
            decided_at,
            created_at,
            expires_at: pair_deadline(created_at)?,
            remote_request_id: None,
        })
    }

    /// List inbound and outbound peer pairing requests owned by this site.
    pub async fn list_peer_requests(
        &self,
        status_filter: Option<&str>,
    ) -> FedResult<Vec<PeerRequestRecord>> {
        // Retain expired rows for nonce replay protection. Only pending rows age out.
        let stored_status = status_filter.map(|s| if s == "expired" { "pending" } else { s });
        let rows = sqlx::query(
            "SELECT * FROM peer_requests
             WHERE site_id = $1 AND ($2 IS NULL OR status = $2)
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(stored_status)
        .fetch_all(self.db.pool())
        .await?;
        let mut records = rows
            .iter()
            .map(peer_request_from_row)
            .collect::<FedResult<Vec<_>>>()?;
        if let Some(filter) = status_filter {
            records.retain(|r| r.status == filter);
        }
        Ok(records)
    }

    pub async fn peer_request(&self, request_id: &str) -> FedResult<PeerRequestRecord> {
        let row = sqlx::query("SELECT * FROM peer_requests WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(request_id)
            .fetch_optional(self.db.pool())
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Peer request '{request_id}' not found")))?;
        peer_request_from_row(&row)
    }

    /// Approve or reject a pending peer pairing request from the local console control socket.
    /// On inbound request decision, transmits `SignedPeerPairAck` over SPIFFE mTLS to `/fed/v1/peer/pair/ack`.
    pub async fn decide_peer_request(
        &self,
        request_id: &str,
        approved: bool,
    ) -> FedResult<PeerRequestRecord> {
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT * FROM peer_requests
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Peer request '{request_id}' not found")))?;

        let mut record = peer_request_from_row(&row)?;
        if record.direction != "inbound" {
            return Err(FedError::conflict(
                "Only the receiving site can decide a pairing request",
            ));
        }
        if record.status != "pending" {
            return Err(FedError::conflict(format!(
                "Peer request '{request_id}' is already '{}'",
                record.status
            )));
        }
        let features_raw: String = row.try_get("peer_features_json")?;
        let features: SiteFeatures = serde_json::from_str(&features_raw).unwrap_or_default();

        let new_status = if approved { "approved" } else { "rejected" };
        let decided_by = "console".to_owned();
        let now = Utc::now();
        require_live_pair(record.created_at, now)?;
        let decided_at = now.to_rfc3339();

        if approved {
            let parsed_uuid = Uuid::parse_str(&record.peer_site_uuid).ok();
            let parsed_td = record.peer_trust_domain.clone().or_else(|| {
                record
                    .peer_spiffe_id
                    .as_deref()
                    .and_then(|s| SpiffeId::parse(s).ok())
                    .map(|id| id.trust_domain().to_owned())
            });
            self.pin_and_verify_remote_site_tx(
                &mut *tx,
                &record.peer_site_id,
                parsed_uuid,
                parsed_td.as_deref(),
                &record.peer_public_key_b64,
            )
            .await?;
            self.upsert_pinned_directory_site_tx(
                &mut *tx,
                &SiteDirectoryEntry {
                    site_id: record.peer_site_id.clone(),
                    endpoint: record.peer_endpoint.clone(),
                    public_key_b64: record.peer_public_key_b64.clone(),
                    site_uuid: parsed_uuid,
                    trust_domain: parsed_td,
                    description: record.peer_description.clone(),
                    features,
                    refreshed_at: Utc::now(),
                },
            )
            .await?;
        }

        sqlx::query(
            "UPDATE peer_requests
             SET status = $3, decided_by = $4, decided_at = $5
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(request_id)
        .bind(new_status)
        .bind(&decided_by)
        .bind(&decided_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        record.status = new_status.to_owned();
        record.decided_by = Some(decided_by);
        record.decided_at = Some(decided_at);

        self.send_pair_decision(&record, approved).await?;
        Ok(record)
    }

    async fn send_pair_decision(
        &self,
        record: &PeerRequestRecord,
        approved: bool,
    ) -> FedResult<()> {
        let pair_nonce = Uuid::parse_str(&record.pair_nonce)
            .map_err(|_| FedError::conflict("Invalid pairing nonce"))?;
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
        let ack_payload = PeerPairAckPayload {
            peer_site_id: record.peer_site_id.clone(),
            site_id: self.site_id().to_owned(),
            site_uuid: self.identity.site_uuid(),
            endpoint: self.config.endpoint.clone(),
            public_key_b64: self.identity.public_key_b64(),
            spiffe_id: local_spiffe_id,
            trust_domain: local_td,
            pair_nonce,
            approved,
            responder_entry: approved.then(|| self.local_site_entry()),
        };
        let signed_ack = self
            .identity
            .sign_peer_pair_ack(ack_payload)
            .map_err(FedError::Internal)?;
        let client = self.http_client_for_pairing_target(
            &record.peer_site_id,
            record.peer_trust_domain.as_deref(),
            &record.peer_endpoint,
        )?;
        let ack_url = format!(
            "{}/fed/v1/peer/pair/ack",
            record.peer_endpoint.trim_end_matches('/')
        );
        client.post(ack_url)
                .header("x-chobits-peer-site", self.site_id())
                .json(&signed_ack)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| FedError::Unavailable(format!(
                    "Decision saved locally but peer acknowledgment failed ({e}). Initiate a new pairing."
                )))?;
        Ok(())
    }

    /// Verify and apply a raw JSON `SignedPeerPairAck` (`POST /fed/v1/peer/pair/ack`, §3.1).
    pub async fn apply_peer_pair_ack_raw(
        &self,
        raw_body: &[u8],
        peer_site: Option<&str>,
        peer_trust_domain: Option<&str>,
    ) -> FedResult<()> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("PairAck payload must be valid UTF-8".into()))?;
        let signed: SignedPeerPairAck = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerPairAck JSON: {e}")))?;
        let raw_payload = extract_raw_json_member(raw_str, "payload")
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerPairAck payload JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'payload' member in SignedPeerPairAck".into()))?;
        verify_signed_peer_pair_ack_verbatim(
            &raw_payload,
            &signed.signature_b64,
            &signed.payload.public_key_b64,
        )
        .map_err(|e| FedError::Forbidden(format!("PeerPairAck signature verification failed: {e}")))?;
        self.apply_peer_pair_ack(signed, peer_site, peer_trust_domain)
            .await
    }

    /// Verify and apply a `SignedPeerPairAck` to an active locally initiated outbound pairing record (§3.1).
    pub async fn apply_peer_pair_ack(
        &self,
        signed: SignedPeerPairAck,
        peer_site: Option<&str>,
        peer_trust_domain: Option<&str>,
    ) -> FedResult<()> {
        let ack = &signed.payload;
        if ack.peer_site_id != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "PeerPairAck peer_site_id '{}' does not match local site '{}'",
                ack.peer_site_id,
                self.site_id()
            )));
        }
        if let Some(expected_site) = peer_site
            && expected_site != ack.site_id
        {
            return Err(FedError::Forbidden(format!(
                "Peer SVID site '{expected_site}' does not match ack.site_id '{}'",
                ack.site_id
            )));
        }
        if let Some(cert_td) = peer_trust_domain
            && ack.trust_domain.as_deref() != Some(cert_td)
        {
            return Err(FedError::Forbidden(format!(
                "Peer SVID trust_domain '{cert_td}' does not match ack.trust_domain {:?}",
                ack.trust_domain
            )));
        }

        verify_signed_peer_pair_ack(&signed, &ack.public_key_b64)
            .map_err(|e| FedError::Forbidden(format!("PeerPairAck signature verification failed: {e}")))?;

        let validated_endpoint = if ack.approved {
            Some(validate_peer_endpoint_url(
                &ack.endpoint,
                self.config.allow_loopback_peers,
            )?)
        } else {
            None
        };

        let nonce_str = ack.pair_nonce.to_string();
        let mut tx = self.db.begin_write().await?;

        let req_row = sqlx::query(
            "SELECT id, peer_public_key_b64, peer_site_uuid, peer_trust_domain, created_at
             FROM peer_requests
             WHERE site_id = $1 AND peer_site_id = $2 AND pair_nonce = $3
               AND direction = 'outbound' AND status = 'pending'
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&ack.site_id)
        .bind(&nonce_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            FedError::conflict(format!(
                "Unsolicited or stale PeerPairAck for ({}, {})",
                ack.site_id, nonce_str
            ))
        })?;

        let now = Utc::now();
        require_live_pair(parse_pair_time(req_row.try_get(4)?)?, now)?;
        let req_id: String = req_row.get(0);
        if req_row.get::<String, _>(2) != ack.site_uuid.to_string() {
            return Err(FedError::conflict("PeerPairAck site UUID mismatch"));
        }
        let expected_pk: String = req_row.get(1);
        let expected_td: Option<String> = req_row.get(3);
        if expected_pk != ack.public_key_b64 {
            return Err(FedError::conflict(format!(
                "PeerPairAck public_key_b64 does not match initiated peer '{}'",
                ack.site_id
            )));
        }
        if let (Some(etd), Some(atd)) = (expected_td.as_deref(), ack.trust_domain.as_deref())
            && etd != atd
        {
            return Err(FedError::conflict(format!(
                "PeerPairAck trust_domain '{atd}' does not match initiated trust_domain '{etd}'"
            )));
        }

        let new_status = if ack.approved { "approved" } else { "rejected" };
        let decided_at = now.to_rfc3339();
        sqlx::query(
            "UPDATE peer_requests
             SET status = $3, decided_by = $4, decided_at = $5
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id)
        .bind(new_status)
        .bind(&ack.site_id)
        .bind(&decided_at)
        .execute(&mut *tx)
        .await?;

        if ack.approved {
            self.pin_and_verify_remote_site_tx(
                &mut *tx,
                &ack.site_id,
                Some(ack.site_uuid),
                ack.trust_domain.as_deref(),
                &ack.public_key_b64,
            )
            .await?;

            let dir_entry = if let Some(mut entry) = ack.responder_entry.clone() {
                if entry.site_id != ack.site_id
                    || entry.public_key_b64 != ack.public_key_b64
                {
                    return Err(FedError::conflict(
                        "PeerPairAck responder_entry identity mismatch",
                    ));
                }
                entry.endpoint = validated_endpoint.unwrap_or(entry.endpoint);
                entry.site_uuid = Some(ack.site_uuid);
                entry.trust_domain = ack.trust_domain.clone();
                entry
            } else {
                SiteDirectoryEntry {
                    site_id: ack.site_id.clone(),
                    endpoint: validated_endpoint.unwrap_or_else(|| ack.endpoint.clone()),
                    public_key_b64: ack.public_key_b64.clone(),
                    site_uuid: Some(ack.site_uuid),
                    trust_domain: ack.trust_domain.clone(),
                    description: String::new(),
                    features: SiteFeatures {
                        protocol_version: Some(crate::federation::types::PROTOCOL_VERSION),
                        ..SiteFeatures::default()
                    },
                    refreshed_at: Utc::now(),
                }
            };
            self.upsert_pinned_directory_site_tx(&mut *tx, &dir_entry)
                .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Initiate outbound peer pairing against `peer_endpoint` over SPIFFE mTLS (console, §3.1).
    pub async fn initiate_peer_pairing(
        &self,
        peer_endpoint: &str,
    ) -> FedResult<PeerRequestRecord> {
        let endpoint = validate_peer_endpoint_url(peer_endpoint, self.config.allow_loopback_peers)?;

        let discovery_client = if let Some(svid) = &self.config.spiffe_svid {
            crate::spiffe::build_reqwest_client(
                svid,
                self.config.spiffe_trust_domains.clone(),
                None,
                Duration::from_secs(15),
            )
            .map_err(FedError::Internal)?
        } else {
            self.http_client.clone()
        };
        let site_url = format!("{endpoint}/fed/v1/site");
        let site_info: Value = discovery_client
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
        let _ = decode_ml_dsa_44_public_key(&peer_pk)
            .map_err(|e| FedError::BadRequest(format!("Peer /fed/v1/site invalid ML-DSA-44 key: {e}")))?;

        let peer_uuid = site_info
            .get("site_uuid")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_else(|| derive_site_uuid(&peer_pk));
        if peer_uuid != derive_site_uuid(&peer_pk) {
            return Err(FedError::conflict(
                "Peer /fed/v1/site site_uuid does not match public_key_b64 derivation",
            ));
        }

        let peer_description = site_info
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let mut peer_features: SiteFeatures = site_info
            .get("features")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        if peer_features.protocol_version.is_none()
            && let Some(top_ver) = site_info
                .get("protocol_version")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        {
            peer_features.protocol_version = Some(top_ver);
        }
        let peer_td = site_info
            .get("trust_domain")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let peer_spiffe_id = site_info
            .get("spiffe_id")
            .and_then(Value::as_str)
            .map(str::to_owned);

        // Verify against any existing 1:1 pin BEFORE proceeding (do NOT pin before peer accepts).
        if let Some(existing_pin) = self.resolve_pinned_peer(&peer_site_id).await?
            && (existing_pin.public_key_b64 != peer_pk
                || existing_pin.trust_domain.as_deref() != peer_td.as_deref()
                || existing_pin.site_uuid != Some(peer_uuid))
        {
            return Err(FedError::conflict(format!(
                "Pinned identity mismatch for peer '{peer_site_id}'"
            )));
        }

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
        let pair_nonce = Uuid::new_v4();
        let nonce_str = pair_nonce.to_string();
        let mut local_features = self.config.features.clone();
        if local_features.protocol_version.is_none() {
            local_features.protocol_version = Some(crate::federation::types::PROTOCOL_VERSION);
        }
        let issued_at = Utc::now();
        let payload = PeerPairRequestPayload {
            issued_at,
            site_id: self.site_id().to_owned(),
            site_uuid: self.identity.site_uuid(),
            endpoint: self.config.endpoint.clone(),
            public_key_b64: self.identity.public_key_b64(),
            description: self.config.description.clone(),
            features: local_features,
            spiffe_id: local_spiffe_id,
            trust_domain: local_td,
            pair_nonce,
        };
        let signed_pair = self
            .identity
            .sign_peer_pair(payload)
            .map_err(FedError::Internal)?;

        // Insert outbound pending request BEFORE sending so an immediate async /peer/pair/ack correlates.
        let id = Uuid::new_v4().to_string();
        let peer_uuid_str = peer_uuid.to_string();
        let features_json = to_json(&peer_features)?;
        sqlx::query(
            "INSERT INTO peer_requests
                (id, site_id, peer_site_id, peer_site_uuid, peer_spiffe_id, peer_trust_domain,
                 peer_public_key_b64, peer_endpoint, peer_description, peer_features_json,
                 pair_nonce, direction, status, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'outbound', 'pending', $12)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&peer_site_id)
        .bind(&peer_uuid_str)
        .bind(peer_spiffe_id.as_deref())
        .bind(peer_td.as_deref())
        .bind(&peer_pk)
        .bind(&endpoint)
        .bind(&peer_description)
        .bind(&features_json)
        .bind(&nonce_str)
        .bind(issued_at.to_rfc3339())
        .execute(self.db.pool())
        .await?;

        let client = self.http_client_for_pairing_target(
            &peer_site_id,
            peer_td.as_deref(),
            &endpoint,
        )?;
        let pair_url = format!("{endpoint}/fed/v1/peer/pair");
        let resp = match client
            .post(&pair_url)
            .header("x-chobits-peer-site", self.site_id())
            .json(&signed_pair)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let _ = sqlx::query("DELETE FROM peer_requests WHERE id = $1 AND status = 'pending'")
                    .bind(&id)
                    .execute(self.db.pool())
                    .await;
                return Err(FedError::Unavailable(format!(
                    "Failed to post pair request: {e}"
                )));
            }
        };

        if resp.status().as_u16() == 409 {
            let _ = sqlx::query("DELETE FROM peer_requests WHERE id = $1 AND status = 'pending'")
                .bind(&id)
                .execute(self.db.pool())
                .await;
            return Err(FedError::conflict(format!(
                "Peer {peer_site_id} rejected the pairing request (conflict or expired request)"
            )));
        }
        if !resp.status().is_success() {
            let code = resp.status();
            let _ = sqlx::query("DELETE FROM peer_requests WHERE id = $1 AND status = 'pending'")
                .bind(&id)
                .execute(self.db.pool())
                .await;
            return Err(FedError::Unavailable(format!(
                "Peer pair request returned HTTP {code}"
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

        if approved {
            let mut tx = self.db.begin_write().await?;
            let now = Utc::now();
            require_live_pair(issued_at, now)?;
            let updated = sqlx::query(
                "UPDATE peer_requests SET status = 'approved', decided_by = $2, decided_at = $3
                 WHERE id = $1 AND status = 'pending'",
            )
            .bind(&id)
            .bind(&peer_site_id)
            .bind(now.to_rfc3339())
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() == 0 {
                tx.rollback().await?;
                return self.peer_request(&id).await;
            }
            self.pin_and_verify_remote_site_tx(
                &mut *tx,
                &peer_site_id,
                Some(peer_uuid),
                peer_td.as_deref(),
                &peer_pk,
            )
            .await?;
            self.upsert_pinned_directory_site_tx(
                &mut *tx,
                &SiteDirectoryEntry {
                    site_id: peer_site_id.clone(),
                    endpoint: endpoint.clone(),
                    public_key_b64: peer_pk.clone(),
                    site_uuid: Some(peer_uuid),
                    trust_domain: peer_td.clone(),
                    description: peer_description.clone(),
                    features: peer_features,
                    refreshed_at: Utc::now(),
                },
            )
            .await?;
            tx.commit().await?;
        }

        // The signed acknowledgment can race the initial HTTP response.
        let mut record = self.peer_request(&id).await?;
        record.remote_request_id = resp_val
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok());
        Ok(record)
    }

    /// Upsert a site directory entry during verified pairing (allowed to set pinned site metadata).
    pub(crate) async fn upsert_pinned_directory_site_tx(
        &self,
        tx: &mut SqliteConnection,
        entry: &SiteDirectoryEntry,
    ) -> FedResult<()> {
        let features_str = to_json(&entry.features)?;
        let refreshed_ms = dt_to_ms(entry.refreshed_at);
        let uuid_str = entry.site_uuid.map(|u| u.to_string());
        sqlx::query(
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
                refreshed_at = excluded.refreshed_at",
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
        .execute(&mut *tx)
        .await?;
        Ok(())
    }
}

fn row_to_agent_policy(row: &sqlx::sqlite::SqliteRow) -> FedResult<AgentPolicyRule> {
    let allow: Vec<String> = serde_json::from_value(parse_json(row.get::<&str, _>(2))?)
        .map_err(|e| FedError::Internal(e.into()))?;
    let hold: Vec<String> = serde_json::from_value(parse_json(row.get::<&str, _>(3))?)
        .map_err(|e| FedError::Internal(e.into()))?;
    let approvers: Vec<String> = serde_json::from_value(parse_json(row.get::<&str, _>(4))?)
        .map_err(|e| FedError::Internal(e.into()))?;
    Ok(AgentPolicyRule {
        agent_address: row.get(0),
        access_mode: row.get(1),
        allow,
        hold,
        approvers,
        sharable: row.get::<i64, _>(5) != 0,
        unmatched_action: row.get(6),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::SiteConfig;
    use crate::federation::crypto::SiteIdentity;

    #[test]
    fn endpoint_validation_enforces_https_and_rejects_loopback_and_link_local() {
        assert!(validate_peer_endpoint_url("https://site-b.internal:8788", false).is_ok());
        assert!(validate_peer_endpoint_url("http://site-b.internal:8788", false).is_err());
        assert!(validate_peer_endpoint_url("https://user@site-b.internal:8788", false).is_err());
        assert!(validate_peer_endpoint_url("https://site-b.internal:8788/path", false).is_err());
        assert!(validate_peer_endpoint_url("https://site-b.internal:8788?q=1", false).is_err());
        assert!(validate_peer_endpoint_url("https://169.254.169.254:8788", true).is_err());
        assert!(validate_peer_endpoint_url("https://[fe80::1]:8788", true).is_err());
        assert!(validate_peer_endpoint_url("https://127.0.0.1:8788", false).is_err());
        assert!(validate_peer_endpoint_url("https://127.0.0.1:8788", true).is_ok());
        assert!(validate_peer_endpoint_url("https://localhost:8788", false).is_err());
        assert!(validate_peer_endpoint_url("https://localhost:8788", true).is_ok());
    }

    #[test]
    fn policy_rule_removes_mesh_empty_shortcut_and_checks_caller_held() {
        let local_site = "site-b";
        let uid1 = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let uid2 = Uuid::parse_str("22222222-3333-4444-8555-666666666666").unwrap();
        let uid3 = Uuid::parse_str("33333333-4444-4555-8666-777777777777").unwrap();
        let target = Address::with_id("planner", &uid1, local_site).unwrap();
        let alice = Address::with_id("alice", &uid2, "site-a").unwrap();
        let bob = Address::with_id("bob", &uid3, "site-a").unwrap();

        // Empty mesh rule with unmatched_action = "hold" MUST hold (no empty-list bypass!).
        let empty_mesh = AgentPolicyRule {
            agent_address: target.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![],
            approvers: vec![],
            sharable: true,
            unmatched_action: "hold".into(),
        };
        assert!(matches!(
            evaluate_policy_rule(&empty_mesh, local_site, &target, &alice, None, None),
            AgentAccessDecision::Hold { .. }
        ));

        // caller_held: invoked_by is allowed, but intermediate caller is in hold!
        let indirect_rule = AgentPolicyRule {
            agent_address: target.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![bob.as_canonical()],
            hold: vec![alice.as_canonical()],
            approvers: vec![],
            sharable: true,
            unmatched_action: "reject".into(),
        };
        assert!(matches!(
            evaluate_policy_rule(&indirect_rule, local_site, &target, &alice, Some(&bob), None),
            AgentAccessDecision::Hold { .. }
        ));
    }

    async fn test_engine(
        site_id: &str,
        with_spiffe: bool,
        auto_accept_peers: Vec<String>,
    ) -> FederationEngine {
        let spiffe_svid = if with_spiffe {
            let ca_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
            let leaf_key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
            let snap = crate::spiffe::test_support::make_test_ca_and_svid(
                &ca_key,
                "chobits-test-ca",
                &leaf_key,
                &format!("spiffe://chobits.test/site/{site_id}"),
                1,
            );
            Some(crate::spiffe::SpiffeSvidSource::from_snapshot(snap))
        } else {
            None
        };
        let cfg = SiteConfig::builder()
            .site_id(site_id)
            .endpoint("https://127.0.0.1:8788")
            .database_url(":memory:")
            .auto_accept_peers(auto_accept_peers)
            .allow_loopback_peers(true)
            .spiffe_svid(spiffe_svid)
            .worker_token(Some("test-worker-token".into()))
            .build();
        FederationEngine::open(cfg).await.unwrap()
    }

    #[tokio::test]
    async fn pairing_expires_at_five_minutes_and_cannot_be_revived() {
        let engine = test_engine("site-a", false, vec![]).await;
        let peer = SiteIdentity::generate("site-b");
        let issued_at = Utc::now();
        let expires = issued_at + chrono::Duration::seconds(300);
        assert!(require_live_pair(issued_at, expires - chrono::Duration::nanoseconds(1)).is_ok());
        assert!(require_live_pair(issued_at, expires).is_err());

        let payload = PeerPairRequestPayload {
            issued_at,
            site_id: "site-b".into(),
            site_uuid: peer.site_uuid(),
            endpoint: "https://127.0.0.1:9999".into(),
            public_key_b64: peer.public_key_b64(),
            description: String::new(),
            features: SiteFeatures::default(),
            spiffe_id: None,
            trust_domain: None,
            pair_nonce: Uuid::new_v4(),
        };
        let expired_at = issued_at - PEER_PAIR_TTL;
        let stale = peer
            .sign_peer_pair(PeerPairRequestPayload {
                issued_at: expired_at,
                ..payload.clone()
            })
            .unwrap();
        let err = engine
            .receive_peer_pair_request(stale, None, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("expired"));
        let signed = peer.sign_peer_pair(payload.clone()).unwrap();
        let request = engine
            .receive_peer_pair_request(signed.clone(), None, None, None)
            .await
            .unwrap();
        assert_eq!(request.expires_at, expires);
        assert_eq!(request.status, "pending");

        sqlx::query("UPDATE peer_requests SET created_at = $1 WHERE id = $2")
            .bind(expired_at.to_rfc3339())
            .bind(&request.id)
            .execute(engine.db.pool())
            .await
            .unwrap();
        assert!(
            engine
                .list_peer_requests(Some("pending"))
                .await
                .unwrap()
                .is_empty()
        );
        let expired = engine.list_peer_requests(Some("expired")).await.unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].id, request.id);
        assert_eq!(
            engine.peer_request(&request.id).await.unwrap().status,
            "expired"
        );
        for approve in [true, false] {
            let err = engine
                .decide_peer_request(&request.id, approve)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("expired"));
        }
        assert!(
            engine
                .receive_peer_pair_request(signed, None, None, None)
                .await
                .is_err()
        );

        // A valid late acknowledgment cannot pin the other site either.
        sqlx::query("UPDATE peer_requests SET direction = 'outbound' WHERE id = $1")
            .bind(&request.id)
            .execute(engine.db.pool())
            .await
            .unwrap();
        let ack = peer
            .sign_peer_pair_ack(PeerPairAckPayload {
                site_id: payload.site_id,
                site_uuid: payload.site_uuid,
                peer_site_id: "site-a".into(),
                endpoint: payload.endpoint,
                public_key_b64: payload.public_key_b64,
                spiffe_id: None,
                trust_domain: None,
                pair_nonce: payload.pair_nonce,
                approved: true,
                responder_entry: None,
            })
            .unwrap();
        let err = engine
            .apply_peer_pair_ack(ack, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("expired"));
        assert!(engine.list_pinned_peers().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn strict_1to1_pinning_and_signed_pair_validation() {
        let engine = test_engine(
            "site-a",
            true,
            vec!["spiffe://chobits.test/site/site-b".into()],
        )
        .await;

        let id_b = SiteIdentity::generate("site-b");
        let signed_pair = id_b
            .sign_peer_pair(PeerPairRequestPayload {
                issued_at: Utc::now(),
                site_id: "site-b".into(),
                site_uuid: id_b.site_uuid(),
                endpoint: "https://127.0.0.1:9999".into(),
                public_key_b64: id_b.public_key_b64(),
                description: "Site B".into(),
                features: SiteFeatures::default(),
                spiffe_id: Some("spiffe://chobits.test/site/site-b".into()),
                trust_domain: Some("chobits.test".into()),
                pair_nonce: Uuid::new_v4(),
            })
            .unwrap();

        let rec = engine
            .receive_peer_pair_request(
                signed_pair.clone(),
                Some("site-b"),
                Some("spiffe://chobits.test/site/site-b"),
                Some("chobits.test"),
            )
            .await
            .unwrap();
        assert_eq!(rec.status, "approved");

        // Duplicate pair_nonce rejected
        assert!(matches!(
            engine
                .receive_peer_pair_request(
                    signed_pair,
                    Some("site-b"),
                    Some("spiffe://chobits.test/site/site-b"),
                    Some("chobits.test"),
                )
                .await,
            Err(FedError::Conflict { .. })
        ));

        // Key substitution for same site_id rejected (409 Conflict)
        let id_b_rogue = SiteIdentity::generate("site-b");
        let rogue_pair = id_b_rogue
            .sign_peer_pair(PeerPairRequestPayload {
                issued_at: Utc::now(),
                site_id: "site-b".into(),
                site_uuid: id_b_rogue.site_uuid(),
                endpoint: "https://127.0.0.1:9998".into(),
                public_key_b64: id_b_rogue.public_key_b64(),
                description: "Rogue".into(),
                features: SiteFeatures::default(),
                spiffe_id: Some("spiffe://chobits.test/site/site-b".into()),
                trust_domain: Some("chobits.test".into()),
                pair_nonce: Uuid::new_v4(),
            })
            .unwrap();
        assert!(matches!(
            engine
                .receive_peer_pair_request(
                    rogue_pair,
                    Some("site-b"),
                    Some("spiffe://chobits.test/site/site-b"),
                    Some("chobits.test"),
                )
                .await,
            Err(FedError::Conflict { .. })
        ));
    }
}
