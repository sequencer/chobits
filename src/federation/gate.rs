//! Chobits v3 Execution Gate (`docs/server-spec.md` §6.1).
//!
//! Replaces the retired Mail Gate with wake-bound execution approvals, independent
//! agent/worker policy evaluation, standing 1-hop resource shares, monotonic policy
//! versions, and server-authoritative permission derivation/revalidation.

use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, parse_uuid};
use crate::federation::peering::{ShareSource, address_matches_any, is_valid_share_policy};
use crate::federation::types::{
    Actor, Address, AgentAccessDecision, FedError, FedResult, HoldHashBinding,
    PERM_READ_ONLY, PermissionAuthorization, RelatedHoldSummary, RelatedHoldWarningDetails,
    ThreadRef, min_perm, normalize_permission, normalize_permission_or_default,
    normalize_permission_strict, perm_rank, same_account_id,
};
use crate::federation::studio_replay::EventAudience;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct HoldEventNotice {
    pub kind: &'static str,
    pub hold_id: String,
    pub thread: ThreadRef,
    pub status: String,
    pub approvers: Vec<String>,
    pub requester: String,
    pub released_hold_ids: Option<Vec<Uuid>>,
}

impl HoldEventNotice {
    pub(crate) fn created(
        hold_id: impl Into<String>,
        thread: ThreadRef,
        approvers: Vec<String>,
        requester: impl Into<String>,
    ) -> Self {
        Self {
            kind: "hold_created",
            hold_id: hold_id.into(),
            thread,
            status: "pending".to_owned(),
            approvers,
            requester: requester.into(),
            released_hold_ids: None,
        }
    }

    pub(crate) fn updated(
        hold_id: impl Into<String>,
        thread: ThreadRef,
        status: impl Into<String>,
        approvers: Vec<String>,
        requester: impl Into<String>,
    ) -> Self {
        Self {
            kind: "hold_updated",
            hold_id: hold_id.into(),
            thread,
            status: status.into(),
            approvers,
            requester: requester.into(),
            released_hold_ids: None,
        }
    }

    pub(crate) fn invalidated(row: &sqlx::sqlite::SqliteRow) -> FedResult<Self> {
        Ok(Self::updated(
            row.try_get::<String, _>("id")?,
            ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            },
            "invalidated",
            serde_json::from_str(&row.try_get::<String, _>("approvers_json")?)?,
            row.try_get::<String, _>("requester_address")?,
        ))
    }

    pub(crate) fn audience(&self) -> EventAudience {
        let mut users = self.approvers.clone();
        if !self.requester.is_empty() {
            users.push(self.requester.clone());
        }
        if self.thread.thread_id != "_slot_borrow" && self.approvers.is_empty() {
            EventAudience::ThreadOrUsers {
                thread: self.thread.clone(),
                addresses: users,
                include_site_admins: true,
            }
        } else {
            EventAudience::users_or_admin(users)
        }
    }
}

/// Server-owned execution metadata keys stripped from caller-supplied `Payload.metadata`.
pub const SERVER_OWNED_META_KEYS: &[&str] = &[
    "permission",
    "sandbox_mode",
    "thread_iid",
    "thread_title",
    "post_seq",
    "in_reply_to",
    "wake_mode",
    "invoked_by",
    "sponsored_by",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionHoldRecord {
    pub id: Uuid,
    pub wake_id: Uuid,
    pub thread: ThreadRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_post_seq: Option<u64>,
    pub target_membership_id: String,
    pub resource_kind: String,
    pub resource_address: Address,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_unavailable_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reservation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawn_config: Option<Value>,
    pub target_address: Address,
    pub requester_address: Address,
    pub authorized_input_hash: String,
    pub permission_ceiling: String,
    pub approvers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_hold_id: Option<Uuid>,
    pub reason: String,
    pub payload_preview: String,
    pub attachments: Value,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldDecisionAction {
    Release,
    Reject,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldDecisionRequest {
    pub action: HoldDecisionAction,
    #[serde(default, alias = "wake_id")]
    pub wake_id: Option<Uuid>,
    #[serde(default, alias = "authorized_input_hash")]
    pub authorized_input_hash: Option<String>,
    #[serde(default, alias = "permission_ceiling")]
    pub permission_ceiling: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, alias = "reasoning_effort")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, alias = "grant_policy")]
    pub grant_policy: Option<String>,
    #[serde(default, alias = "confirm_related_holds")]
    pub confirm_related_holds: bool,
    #[serde(default, alias = "confirmed_related_holds")]
    pub confirmed_related_holds: Vec<HoldHashBinding>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldDecisionResponse {
    pub hold: ExecutionHoldRecord,
    pub hold_id: Uuid,
    pub status: String,
    pub released_hold_ids: Vec<Uuid>,
    pub grant_expires_at: Option<String>,
}

pub fn resolve_worker_ceiling(
    worker_perm: Option<&str>,
    default_worker_perm: Option<&str>,
) -> &'static str {
    let site = normalize_permission_or_default(default_worker_perm, chobits_config::DEFAULT_PERMISSION)
        .unwrap_or(PERM_READ_ONLY);
    let harness = normalize_permission_or_default(worker_perm, site).unwrap_or(PERM_READ_ONLY);
    min_perm(site, harness)
}

pub fn resolve_configured_permission(
    agent_sandbox_mode: &str,
    worker_perm: Option<&str>,
    default_worker_perm: Option<&str>,
) -> &'static str {
    let ceiling = resolve_worker_ceiling(worker_perm, default_worker_perm);
    let trimmed = agent_sandbox_mode.trim();
    if trimmed.is_empty() {
        return ceiling;
    }
    match normalize_permission_strict(trimmed) {
        Ok(p) => min_perm(p, ceiling),
        Err(_) => PERM_READ_ONLY,
    }
}

pub fn extract_permission_hint(meta: &Value) -> FedResult<Option<&'static str>> {
    let Some(obj) = meta.as_object() else {
        return Ok(None);
    };
    let mut candidates: Vec<&'static str> = Vec::new();
    for key in ["permission", "sandbox_mode"] {
        if let Some(val) = obj.get(key) {
            match val {
                Value::Null => continue,
                Value::String(raw) => {
                    if let Some(norm) = normalize_permission(raw)? {
                        candidates.push(norm);
                    }
                }
                _ => {
                    return Err(FedError::BadRequest(format!(
                        "Metadata '{key}' must be a string"
                    )));
                }
            }
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    if candidates.len() == 2 && candidates[0] != candidates[1] {
        return Err(FedError::BadRequest(
            "Conflicting permission and sandbox_mode hints".into(),
        ));
    }
    Ok(Some(candidates[0]))
}

pub fn resolve_authorized_permission(
    configured_perm: &'static str,
    agent_policy_version: u64,
    worker_policy_version: u64,
    auth: &PermissionAuthorization,
    can_still_escalate: bool,
) -> &'static str {
    let Some(ref req_override) = auth.requested_override else {
        return if auth.gate_approved {
            let approved_tier =
                normalize_permission_or_default(Some(&auth.authorized_perm), PERM_READ_ONLY)
                    .unwrap_or(PERM_READ_ONLY);
            min_perm(configured_perm, approved_tier)
        } else {
            configured_perm
        };
    };

    let Ok(override_tier) = normalize_permission_strict(req_override) else {
        return configured_perm;
    };
    let ov_rank = perm_rank(override_tier).unwrap_or(0);
    let cfg_rank = perm_rank(configured_perm).unwrap_or(0);
    if ov_rank <= cfg_rank {
        return override_tier;
    }

    let policy_unchanged = agent_policy_version == auth.agent_policy_version
        && worker_policy_version == auth.worker_policy_version;
    if auth.escalation_authorized && policy_unchanged && can_still_escalate {
        override_tier
    } else {
        configured_perm
    }
}

fn row_to_hold_record(row: &sqlx::sqlite::SqliteRow) -> FedResult<ExecutionHoldRecord> {
    let approvers: Vec<String> =
        serde_json::from_str(&row.try_get::<String, _>("approvers_json")?).unwrap_or_default();
    let attachments: Value =
        parse_json(&row.try_get::<String, _>("attachments_json")?).unwrap_or_else(|_| json!([]));
    let resource_kind: String = row
        .try_get::<String, _>("resource_kind")
        .unwrap_or_else(|_| "agent".to_owned());
    let reservation_id: Option<String> = row
        .try_get::<Option<String>, _>("reservation_id")
        .unwrap_or(None);
    let spawn_config: Option<Value> = row
        .try_get::<Option<String>, _>("spawn_config_json")
        .ok()
        .flatten()
        .and_then(|s| parse_json(&s).ok())
        .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()));
    let target_address = Address::from_str(&row.try_get::<String, _>("target_address")?)?;
    let raw_resource: String = row.try_get("resource_address")?;
    let resource_address = if raw_resource.trim().is_empty() {
        // Account borrowing and legacy holds store the resource in the target.
        target_address.clone()
    } else {
        Address::from_str(&raw_resource)?
    };
    Ok(ExecutionHoldRecord {
        id: parse_uuid(&row.try_get::<String, _>("id")?)?,
        wake_id: parse_uuid(&row.try_get::<String, _>("wake_id")?)?,
        thread: ThreadRef {
            home_site: row.try_get("home_site")?,
            thread_id: row.try_get("thread_id")?,
        },
        trigger_post_seq: row.try_get::<Option<i64>, _>("trigger_post_seq")?.map(|s| s as u64),
        target_membership_id: row.try_get("target_membership_id")?,
        resource_kind,
        reservation_id,
        spawn_config,
        target_address,
        resource_address,
        grant_unavailable_reason: None,
        requester_address: Address::from_str(&row.try_get::<String, _>("requester_address")?)?,
        authorized_input_hash: row.try_get("authorized_input_hash")?,
        permission_ceiling: row.try_get("permission_ceiling")?,
        approvers,
        parent_hold_id: row
            .try_get::<Option<String>, _>("parent_hold_id")?
            .and_then(|s| Uuid::parse_str(&s).ok()),
        reason: row.try_get("reason")?,
        payload_preview: row.try_get("payload_preview")?,
        attachments,
        status: row.try_get("status")?,
        expires_at: row.try_get::<Option<i64>, _>("expires_at")?.map(ms_to_dt),
        decided_by: row.try_get("decided_by")?,
        decided_at: row.try_get::<Option<i64>, _>("decided_at")?.map(ms_to_dt),
        created_at: ms_to_dt(row.try_get("created_at")?),
    })
}

impl FederationEngine {
    pub(crate) fn load_worker_permission(&self, worker_address: &Address) -> Option<String> {
        self.harness_permission(worker_address.short_name()).map(str::to_owned)
    }

    pub(crate) fn harness_permission(&self, short: &str) -> Option<&str> {
        self.config
            .harness_permission_limits
            .get(&short.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub(crate) async fn ensure_worker_policy_version_tx(
        &self,
        tx: &mut SqliteConnection,
        worker_address: &Address,
    ) -> FedResult<u64> {
        let perm = self.load_worker_permission(worker_address);
        let eff_perm = resolve_worker_ceiling(perm.as_deref(), self.config.default_worker_permission.as_deref());
        let fp = crate::federation::crypto::sha256_hex(eff_perm.as_bytes());
        let canon = worker_address.as_canonical();
        let existing = sqlx::query(
            "SELECT config_fingerprint, permission_policy_version FROM worker_policy_states
             WHERE site_id = $1 AND worker_address = $2",
        )
        .bind(self.site_id())
        .bind(&canon)
        .fetch_optional(&mut *tx)
        .await?;

        let now_ms = dt_to_ms(Utc::now());
        if let Some(row) = existing {
            let old_fp: String = row.try_get("config_fingerprint")?;
            let old_ver: i64 = row.try_get("permission_policy_version")?;
            if old_fp == fp {
                return Ok(old_ver as u64);
            }
            let next_ver = old_ver + 1;
            sqlx::query(
                "UPDATE worker_policy_states
                 SET config_fingerprint = $3, permission_policy_version = $4, permission_updated_at = $5
                 WHERE site_id = $1 AND worker_address = $2",
            )
            .bind(self.site_id())
            .bind(&canon)
            .bind(&fp)
            .bind(next_ver)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            return Ok(next_ver as u64);
        }

        sqlx::query(
            "INSERT INTO worker_policy_states (site_id, worker_address, config_fingerprint, permission_policy_version, permission_updated_at)
             VALUES ($1, $2, $3, 1, $4)",
        )
        .bind(self.site_id())
        .bind(&canon)
        .bind(&fp)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        Ok(1)
    }

    /// Existing agents require one interactive approval. The bound worker's
    /// rejection and policy version still apply at admission and claim.
    pub(crate) async fn evaluate_wake_gate_tx(
        &self,
        tx: &mut SqliteConnection,
        target_agent: &Address,
        worker_address: &Address,
        requester: &Address,
    ) -> FedResult<WakeGateEvaluation> {
        let is_same_site = requester.site == self.site_id();
        let (agent_decision, agent_policy_version) = self
            .evaluate_single_resource_policy_tx(tx, target_agent, requester, is_same_site)
            .await?;
        let (worker_decision, worker_policy_version) = self
            .evaluate_single_resource_policy_tx(tx, worker_address, requester, is_same_site)
            .await?;
        // Only a denial on the bound worker overrides the agent decision.
        // Admission and claim must apply exactly the same rule.
        let decision = match (agent_decision, worker_decision) {
            (deny @ AgentAccessDecision::Reject { .. }, _)
            | (_, deny @ AgentAccessDecision::Reject { .. }) => deny,
            (agent, _) => agent,
        };
        Ok(WakeGateEvaluation {
            decision,
            agent_policy_version,
            worker_policy_version,
        })
    }

    pub(crate) async fn evaluate_single_resource_policy_tx(
        &self,
        tx: &mut SqliteConnection,
        resource: &Address,
        requester: &Address,
        is_same_site: bool,
    ) -> FedResult<(AgentAccessDecision, u64)> {
        let policy_version: u64 = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT permission_policy_version FROM agents WHERE site_id = $1 AND lower(address) = lower($2)
             UNION ALL
             SELECT permission_policy_version FROM worker_policy_states WHERE site_id = $1 AND lower(worker_address) = lower($2)
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(resource.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
        .unwrap_or(1)
        .max(1) as u64;

        let Some(policy) = self.load_agent_policy_tx(tx, resource).await? else {
            let row = sqlx::query(
                "SELECT gate_cross_harness, gate_cross_site FROM gate_policy WHERE site_id = $1",
            )
            .bind(self.site_id())
            .fetch_optional(&mut *tx)
            .await?;
            let (gate_cross_h, gate_cross_s) = row
                .map(|r| (r.get::<i64, _>(0) != 0, r.get::<i64, _>(1) != 0))
                .unwrap_or((true, true));

            let needs_gate = if !is_same_site {
                gate_cross_s
            } else if gate_cross_h && requester.is_account() {
                // Check cross-harness same-site agent requester.
                let req_harness: Option<String> = sqlx::query_scalar(
                    "SELECT harness FROM agents WHERE site_id = $1 AND lower(address) = lower($2) AND archived = 0 AND retired = 0",
                )
                .bind(self.site_id())
                .bind(requester.as_canonical())
                .fetch_optional(&mut *tx)
                .await?;
                let res_harness: Option<String> = sqlx::query_scalar(
                    "SELECT harness FROM agents WHERE site_id = $1 AND lower(address) = lower($2)",
                )
                .bind(self.site_id())
                .bind(resource.as_canonical())
                .fetch_optional(&mut *tx)
                .await?;
                match (req_harness, res_harness) {
                    (Some(rh), Some(th)) => !rh.eq_ignore_ascii_case(&th),
                    (Some(rh), None) => !rh.eq_ignore_ascii_case(resource.short_name()),
                    _ => false,
                }
            } else {
                false
            };

            if needs_gate {
                if let Some(sponsor) = self
                    .find_active_resource_share_tx(tx, resource, requester)
                    .await?
                {
                    return Ok((AgentAccessDecision::Allow { sponsor: Some(sponsor) }, policy_version));
                }
                let owners = self.resolve_local_resource_owners_tx(tx, resource).await?;
                let reason = if !is_same_site {
                    format!("Cross-site execution on '{resource}' requires approval")
                } else {
                    format!("Cross-harness execution on '{resource}' requires approval")
                };
                return Ok((
                    AgentAccessDecision::Hold {
                        reason,
                        approvers: owners.into_iter().map(|a| a.as_canonical()).collect(),
                    },
                    policy_version,
                ));
            }
            return Ok((AgentAccessDecision::Allow { sponsor: None }, policy_version));
        };

        if policy.access_mode == "local" && !is_same_site {
            return Ok((
                AgentAccessDecision::Reject {
                    reason: format!("Resource '{resource}' is local-only"),
                },
                policy_version,
            ));
        }
        if address_matches_any(requester, &policy.allow) {
            return Ok((AgentAccessDecision::Allow { sponsor: None }, policy_version));
        }
        if policy.sharable
            && let Some(sponsor) = self
                .find_active_resource_share_tx(tx, resource, requester)
                .await?
        {
            return Ok((AgentAccessDecision::Allow { sponsor: Some(sponsor) }, policy_version));
        }
        if address_matches_any(requester, &policy.hold) {
            return Ok((
                AgentAccessDecision::Hold {
                    reason: format!("Policy holds execution on '{resource}' for '{requester}'"),
                    approvers: policy.approvers,
                },
                policy_version,
            ));
        }
        let decision = match policy.unmatched_action.as_str() {
            "allow" => AgentAccessDecision::Allow { sponsor: None },
            "reject" | "deny" => AgentAccessDecision::Reject {
                reason: format!("Execution on '{resource}' denied by policy"),
            },
            _ => AgentAccessDecision::Hold {
                reason: format!("Unmatched requester '{requester}' held for '{resource}'"),
                approvers: policy.approvers,
            },
        };
        Ok((decision, policy_version))
    }

    pub(crate) async fn find_active_resource_share_tx(
        &self,
        tx: &mut SqliteConnection,
        resource: &Address,
        grantee: &Address,
    ) -> FedResult<Option<Address>> {
        self.active_share_grantor_tx(tx, grantee, resource, Utc::now()).await
    }

    /// List execution holds visible to `actor`.
    pub async fn list_execution_holds(
        &self,
        actor: &Actor,
        status_filter: Option<&str>,
    ) -> FedResult<Vec<ExecutionHoldRecord>> {
        let is_admin = self.is_site_admin_async(actor).await?;
        let rows = if let Some(st) = status_filter {
            sqlx::query(
                "SELECT * FROM execution_holds
                 WHERE site_id = $1 AND status = $2
                 ORDER BY created_at DESC",
            )
            .bind(self.site_id())
            .bind(st)
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT * FROM execution_holds
                 WHERE site_id = $1
                 ORDER BY created_at DESC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        };
        let mut out = Vec::new();
        let mut conn = self.db.pool().acquire().await?;
        for r in rows {
            let mut rec = row_to_hold_record(&r)?;
            let visible = if is_admin
                || address_matches_any(&actor.address, &rec.approvers)
                || same_account_id(&actor.address, &rec.requester_address)
            {
                true
            } else if rec.approvers.is_empty() && rec.thread.thread_id != "_slot_borrow" {
                self.get_actor_thread_role_tx(&mut conn, &rec.thread, actor)
                    .await?
                    .is_some()
            } else {
                false
            };
            if visible {
                if rec.status == "pending" {
                    rec.grant_unavailable_reason = self
                        .grant_unavailable_reason_tx(
                            &mut conn,
                            &rec.resource_address,
                            &actor.address,
                            &rec.requester_address,
                        )
                        .await?;
                }
                out.push(rec);
            }
        }
        Ok(out)
    }

    /// Approve (release) or reject a pending execution hold.
    pub async fn decide_execution_hold(
        &self,
        actor: &Actor,
        hold_id: Uuid,
        req: HoldDecisionRequest,
    ) -> FedResult<HoldDecisionResponse> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human actors may decide execution holds".into(),
            ));
        }
        if let Some(ref gp) = req.grant_policy
            && !is_valid_share_policy(gp)
        {
            return Err(FedError::BadRequest(format!("Invalid grant_policy '{gp}'")));
        }

        // Pre-fetch local worker catalog outside the write transaction if this is a spawn hold.
        let pre_spawn_meta: Option<(String, String, String)> = sqlx::query(
            "SELECT resource_kind, home_site, thread_id FROM execution_holds WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(hold_id.hyphenated().to_string())
        .fetch_optional(self.db.pool())
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2)));
        let local_catalog_opt = if pre_spawn_meta.as_ref().is_some_and(|(k, _, _)| k == "spawn")
            && req.action == HoldDecisionAction::Release
        {
            Some(self.build_local_worker_catalog(Some(self.site_id())).await?)
        } else {
            None
        };

        let mut wake_to_admit: Option<ThreadRef> = None;
        let mut notify_outbox_after = false;
        let mut tx = self.db.begin_write().await?;
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        // Materialize due expirations inside the same write tx (Finding 8).
        let (_, expired_harnesses, mut hold_events) = self
            .materialize_due_expirations_tx(
                &mut tx,
                crate::federation::worker_api::ExpiryScope::All,
                now_ms,
            )
            .await?;
        let mut run_updates: Vec<(ThreadRef, String, &'static str)> = Vec::new();

        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let row = sqlx::query(
            "SELECT * FROM execution_holds WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(hold_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Hold '{hold_id}' not found")))?;

        let hold = row_to_hold_record(&row)?;
        if hold.status != "pending" {
            return Err(FedError::conflict(format!(
                "Hold '{hold_id}' already decided with status '{}'",
                hold.status
            )));
        }
        if let Some(exp_dt) = hold.expires_at
            && exp_dt <= now
        {
            return Err(FedError::conflict(format!("Hold '{hold_id}' has expired")));
        }
        let is_spawn_hold = hold.resource_kind == "spawn";
        let actor_is_thread_admin = if is_spawn_hold {
            self.get_actor_thread_role_tx(&mut *tx, &hold.thread, actor)
                .await?
                .is_some_and(|(_, r)| r.can_admin())
        } else {
            false
        };
        // Fail closed when approvers is empty unless caller is site admin (or human thread admin for spawn holds).
        if !is_admin
            && !(is_spawn_hold && actor_is_thread_admin)
            && (hold.approvers.is_empty() || !address_matches_any(&actor.address, &hold.approvers))
        {
            return Err(FedError::Forbidden(
                "Actor is not authorized to decide this hold".into(),
            ));
        }

        if let Some(expected_hash) = req.authorized_input_hash.as_deref()
            && expected_hash != hold.authorized_input_hash
        {
            return Err(FedError::conflict("Hold authorized_input_hash mismatch"));
        }
        if let Some(expected_wake) = req.wake_id
            && expected_wake != hold.wake_id
        {
            return Err(FedError::conflict("Hold wake_id mismatch"));
        }

        // Recheck open thread, active target membership (or reservation for spawn holds), and unfolded trigger.
        let mut effective_ceiling = hold.permission_ceiling.clone();
        let mut spawn_materialized_local: Option<(String, Address)> = None;
        if req.action == HoldDecisionAction::Release && hold.thread.thread_id != "_slot_borrow" {
            let tstatus: Option<String> = sqlx::query_scalar(
                "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&hold.thread.home_site)
            .bind(&hold.thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            if tstatus.as_deref() != Some("open") {
                return Err(FedError::conflict("Thread is no longer open"));
            }
            if let Some(trig_seq) = hold.trigger_post_seq {
                let fused: Option<Option<i64>> = sqlx::query_scalar(
                    "SELECT fused_into_seq FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                )
                .bind(self.site_id())
                .bind(&hold.thread.home_site)
                .bind(&hold.thread.thread_id)
                .bind(trig_seq as i64)
                .fetch_optional(&mut *tx)
                .await?;
                if fused.flatten().is_some() {
                    return Err(FedError::conflict("Trigger post has been folded into an agreement"));
                }
            }
            if is_spawn_hold {
                let res_id = hold.reservation_id.as_deref().ok_or_else(|| {
                    FedError::conflict("Spawn hold is missing reservation_id")
                })?;
                let rr = sqlx::query(
                    "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                            harness, model, reasoning_effort, sandbox_mode, account_slot_id,
                            trigger_policy, reason, requester_address, requester_is_human,
                            triggered_by_seq, source_wake_id, source_hop_depth, status
                     FROM thread_agent_reservations
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                )
                .bind(self.site_id())
                .bind(&hold.thread.home_site)
                .bind(&hold.thread.thread_id)
                .bind(res_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| FedError::conflict("Reservation not found"))?;
                let rstatus: String = rr.try_get("status")?;
                if matches!(rstatus.as_str(), "rejected" | "cancelled" | "failed") {
                    return Err(FedError::conflict(format!(
                        "Reservation '{res_id}' is already terminal ({rstatus})"
                    )));
                }
                let res_row = crate::federation::studio_store::ActiveReservationRow {
                    id: rr.try_get("id")?,
                    agent_id: rr.try_get("agent_id")?,
                    address: Address::from_str(&rr.try_get::<String, _>("address")?)?,
                    name: rr.try_get("name")?,
                    display_name: rr.try_get("display_name")?,
                    worker_address: rr.try_get("worker_address")?,
                    target_site: rr.try_get("target_site")?,
                    harness: rr.try_get("harness")?,
                    model: rr.try_get("model")?,
                    reasoning_effort: rr.try_get("reasoning_effort")?,
                    sandbox_mode: rr.try_get("sandbox_mode")?,
                    account_slot_id: rr.try_get("account_slot_id")?,
                    trigger_policy: rr.try_get("trigger_policy")?,
                    reason: rr.try_get("reason")?,
                    requester_address: rr.try_get("requester_address")?,
                    requester_is_human: rr.try_get::<i64, _>("requester_is_human")? != 0,
                    status: rstatus.clone(),
                };
                let chosen_model = req
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&res_row.model)
                    .to_owned();
                let chosen_effort: Option<String> = match req.reasoning_effort.as_deref() {
                    Some(raw) => {
                        let t = raw.trim();
                        (!t.is_empty()).then(|| t.to_owned())
                    }
                    None => {
                        if req.model.as_deref().is_some_and(|m| m.trim() != res_row.model) {
                            None
                        } else {
                            res_row.reasoning_effort.clone()
                        }
                    }
                };
                let chosen_perm = match req.permission_ceiling.as_deref() {
                    Some(raw) => crate::federation::types::normalize_permission_strict(raw)?.to_owned(),
                    None => res_row.sandbox_mode.clone(),
                };
                effective_ceiling = chosen_perm.clone();
                let chosen_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(n) => crate::federation::studio_store::validate_agent_name(n)?,
                    None => res_row.name.clone(),
                };

                let is_local_target = res_row.target_site.eq_ignore_ascii_case(self.site_id());
                if is_local_target {
                    if let Some(ref cat) = local_catalog_opt
                        && let Some(err_msg) =
                            crate::federation::studio_store::validate_worker_selection_against_catalog(
                                cat,
                                &res_row.harness,
                                &chosen_model,
                                chosen_effort.as_deref(),
                                &chosen_perm,
                            )
                    {
                        return Err(FedError::BadRequest(err_msg));
                    }
                    if rstatus != "materialized" {
                        let (mid, mat_addr, mat_effects) = self
                            .materialize_local_reservation_tx(
                                &mut *tx,
                                &hold.thread,
                                &res_row,
                                Some((
                                    Some(&chosen_name),
                                    Some(&chosen_model),
                                    Some(chosen_effort.as_deref().unwrap_or("")),
                                    Some(&chosen_perm),
                                )),
                            )
                            .await?;
                        self.append_home_revision_tx(&mut *tx, &hold.thread, mat_effects, &[])
                            .await?;
                        spawn_materialized_local = Some((mid, mat_addr));
                        notify_outbox_after = true;
                    }
                } else if rstatus == "pending_approval" || rstatus == "reserved" {
                    // Remote target: approve disclosure and enqueue /threads/provision carrying pre-allocated agent_id.
                    let prov_op_id = uuid::Uuid::new_v4();
                    let agent_uuid = uuid::Uuid::parse_str(&res_row.agent_id)
                        .map_err(|_| FedError::Internal(anyhow::anyhow!("Invalid reservation agent_id")))?;
                    let updated_addr = Address::with_id(&chosen_name, &agent_uuid, &res_row.target_site)?;
                    let prov_op = crate::federation::types::ThreadOpPayload {
                        version: crate::federation::types::PROTOCOL_VERSION,
                        operation_id: prov_op_id,
                        origin_site: self.site_id().to_owned(),
                        destination_site: res_row.target_site.clone(),
                        thread: hold.thread.clone(),
                        actor: None,
                        membership_id: None,
                        kind: "provision".into(),
                        issued_at: Utc::now(),
                        body: json!({
                            "request_id": res_row.id,
                            "agent_id": res_row.agent_id,
                            "requester": res_row.requester_address,
                            "approver": actor.address.as_canonical(),
                            "worker_address": res_row.worker_address,
                            "harness": res_row.harness,
                            "model": chosen_model,
                            "reasoning_effort": chosen_effort,
                            "sandbox_mode": chosen_perm,
                            "requested_name": chosen_name,
                        }),
                    };
                    let prov_json = crate::federation::db::to_json(&prov_op)?;
                    let now_iso_s = now.to_rfc3339();
                    sqlx::query(
                        "UPDATE thread_agent_reservations
                         SET status = 'provisioning', name = $5, address = $6, model = $7,
                             reasoning_effort = $8, sandbox_mode = $9,
                             provision_operation_id = $10, provision_payload_json = $11,
                             decided_by = $12, decided_at = $13, decision_note = $14, updated_at = $13
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hold.thread.home_site)
                    .bind(&hold.thread.thread_id)
                    .bind(&res_row.id)
                    .bind(&chosen_name)
                    .bind(updated_addr.as_canonical())
                    .bind(&chosen_model)
                    .bind(chosen_effort.as_deref())
                    .bind(&chosen_perm)
                    .bind(prov_op_id.hyphenated().to_string())
                    .bind(&prov_json)
                    .bind(actor.address.as_canonical())
                    .bind(&now_iso_s)
                    .bind(req.reason.as_deref())
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET target_address = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hold.thread.home_site)
                    .bind(&hold.thread.thread_id)
                    .bind(&res_row.id)
                    .bind(updated_addr.as_canonical())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let _ = self
                        .enqueue_peer_op_tx(&mut *tx, "/threads/provision", prov_op)
                        .await?;
                    if let Some(eff) = self
                        .build_reservation_effect_tx(&mut *tx, &hold.thread, &res_row.id)
                        .await?
                    {
                        self.append_home_revision_tx(&mut *tx, &hold.thread, vec![eff], &[])
                            .await?;
                    }
                    notify_outbox_after = true;
                }
            } else {
                let active_mem: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND lower(member_address) = lower($4) AND active = 1",
                )
                .bind(self.site_id())
                .bind(&hold.thread.home_site)
                .bind(&hold.thread.thread_id)
                .bind(hold.target_address.as_canonical())
                .fetch_optional(&mut *tx)
                .await?;
                if active_mem.is_none() {
                    return Err(FedError::conflict("Target agent is no longer an active thread member"));
                }
                if let Some(ref req_ceil_raw) = req.permission_ceiling {
                    let req_ceil = crate::federation::types::normalize_permission_strict(req_ceil_raw)?;
                    let cur_ceil = crate::federation::types::normalize_permission_strict(&hold.permission_ceiling)
                        .unwrap_or(crate::federation::types::PERM_READ_ONLY);
                    if crate::federation::types::perm_rank(req_ceil).unwrap_or(0)
                        > crate::federation::types::perm_rank(cur_ceil).unwrap_or(0)
                    {
                        return Err(FedError::Forbidden(format!(
                            "Requested permission ceiling '{req_ceil}' exceeds hold ceiling '{cur_ceil}'"
                        )));
                    }
                    effective_ceiling = req_ceil.to_owned();
                }
            }
        }

        // Scope related pending holds strictly to the same reply branch (ancestors/descendants of trigger_post_seq)
        // or the same wake_id — NEVER unrelated sibling branches (Finding 6).
        let mut decided_ids: Vec<(Uuid, ExecutionHoldRecord, String)> =
            vec![(hold_id, hold.clone(), effective_ceiling.clone())];
        if req.action == HoldDecisionAction::Release {
            let candidate_rows = sqlx::query(
                "SELECT * FROM execution_holds
                 WHERE site_id = $1 AND target_address = $2 AND status = 'pending' AND id != $3
                   AND home_site = $4 AND thread_id = $5
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(hold.target_address.as_canonical())
            .bind(hold_id.hyphenated().to_string())
            .bind(&hold.thread.home_site)
            .bind(&hold.thread.thread_id)
            .fetch_all(&mut *tx)
            .await?;

            let mut related_holds: Vec<ExecutionHoldRecord> = Vec::new();
            for r in &candidate_rows {
                let Ok(cand) = row_to_hold_record(r) else { continue };
                if cand.wake_id == hold.wake_id {
                    // Sibling hold for another resource on the same wake is independent; do not auto-bundle unless explicitly authorized.
                    continue;
                }
                let same_branch = match (hold.trigger_post_seq, cand.trigger_post_seq) {
                    (Some(a), Some(b)) if a == b => true,
                    (Some(a), Some(b)) => {
                        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
                        let mut cur = Some(hi as i64);
                        let mut found = false;
                        let mut steps = 0usize;
                        while let Some(s) = cur {
                            if s == lo as i64 {
                                found = true;
                                break;
                            }
                            if s < lo as i64 || steps > 256 {
                                break;
                            }
                            steps += 1;
                            cur = sqlx::query_scalar::<_, Option<i64>>(
                                "SELECT in_reply_to FROM thread_posts
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                            )
                            .bind(self.site_id())
                            .bind(&hold.thread.home_site)
                            .bind(&hold.thread.thread_id)
                            .bind(s)
                            .fetch_optional(&mut *tx)
                            .await?
                            .flatten();
                        }
                        found
                    }
                    _ => false,
                };
                if same_branch {
                    related_holds.push(cand);
                }
            }

            if !related_holds.is_empty() && !req.confirm_related_holds {
                let summaries: Vec<RelatedHoldSummary> = related_holds
                    .iter()
                    .map(|h| RelatedHoldSummary {
                        hold_id: h.id,
                        wake_id: h.wake_id,
                        thread: h.thread.clone(),
                        trigger_post_seq: h.trigger_post_seq,
                        requester: h.requester_address.clone(),
                        target_address: h.target_address.clone(),
                        authorized_input_hash: h.authorized_input_hash.clone(),
                        permission_ceiling: h.permission_ceiling.clone(),
                        reason: h.reason.clone(),
                        payload_preview: h.payload_preview.clone(),
                    })
                    .collect();
                let details = RelatedHoldWarningDetails {
                    code: "related_pending_holds".into(),
                    requires_confirmation: true,
                    target_hold_id: hold_id,
                    target_address: hold.target_address,
                    related_holds: summaries,
                };
                return Err(FedError::conflict_with_details(
                    "Related pending execution holds exist; confirm to release together",
                    serde_json::to_value(details).unwrap_or(Value::Null),
                ));
            }
            if req.confirm_related_holds {
                // Validate EVERY batch entry atomically against the related set, hash, wake, ceiling, expiry, and approver (Finding 6).
                for b in &req.confirmed_related_holds {
                    if b.hold_id == hold_id {
                        continue;
                    }
                    let Some(matched) = related_holds.iter().find(|h| h.id == b.hold_id) else {
                        return Err(FedError::conflict(format!(
                            "Batch hold '{}' is not a valid pending hold in the related reply branch",
                            b.hold_id
                        )));
                    };
                    if matched.wake_id != b.wake_id
                        || matched.authorized_input_hash != b.authorized_input_hash
                    {
                        return Err(FedError::conflict(format!(
                            "Batch hold '{}' hash or wake binding mismatch",
                            b.hold_id
                        )));
                    }
                    if matched.expires_at.is_some_and(|e| e <= now) {
                        return Err(FedError::conflict(format!(
                            "Batch hold '{}' has expired",
                            b.hold_id
                        )));
                    }
                    if !is_admin
                        && (matched.approvers.is_empty()
                            || !address_matches_any(&actor.address, &matched.approvers))
                    {
                        return Err(FedError::Forbidden(format!(
                            "Actor is not authorized to decide batch hold '{}'",
                            b.hold_id
                        )));
                    }
                    let b_ceil = crate::federation::types::normalize_permission_strict(&b.permission_ceiling)?;
                    let m_ceil = crate::federation::types::normalize_permission_strict(&matched.permission_ceiling)
                        .unwrap_or(crate::federation::types::PERM_READ_ONLY);
                    if crate::federation::types::perm_rank(b_ceil).unwrap_or(0)
                        > crate::federation::types::perm_rank(m_ceil).unwrap_or(0)
                    {
                        return Err(FedError::Forbidden(format!(
                            "Batch hold '{}' requested ceiling exceeds approved ceiling",
                            b.hold_id
                        )));
                    }
                    if !decided_ids.iter().any(|(id, _, _)| *id == b.hold_id) {
                        decided_ids.push((b.hold_id, matched.clone(), b_ceil.to_owned()));
                    }
                }
            }
        }

        let now_str = now.to_rfc3339();
        let new_status = match req.action {
            HoldDecisionAction::Release => "released",
            HoldDecisionAction::Reject => "rejected",
        };
        let mut released_ids = Vec::with_capacity(decided_ids.len());

        // A related hold confirmation authorizes its current input only.
        // Never propagate standing access across requesters or resources.
        let grant_policy = req.grant_policy.as_deref().filter(|policy| {
            req.action == HoldDecisionAction::Release && *policy != "always_ask"
        });
        let grant_expires_at = if let Some(policy) = grant_policy {
            self.write_resource_share_tx(
                &mut tx,
                actor,
                &hold.resource_address,
                &hold.requester_address,
                policy,
                now,
                ShareSource::Approval,
            )
            .await?
            .expires_at
        } else {
            None
        };

        for (hid, hrec, hceil) in &decided_ids {
            released_ids.push(*hid);
            let upd = sqlx::query(
                "UPDATE execution_holds
                 SET status = $2, decided_by = $3, decided_at = $4, permission_ceiling = $6
                 WHERE site_id = $1 AND id = $5 AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(new_status)
            .bind(actor.address.as_canonical())
            .bind(now_ms)
            .bind(hid.hyphenated().to_string())
            .bind(hceil)
            .execute(&mut *tx)
            .await?;
            if upd.rows_affected() == 0 {
                return Err(FedError::conflict(format!(
                    "Hold '{hid}' is no longer pending"
                )));
            }

            // Record approval audit history for EVERY decided hold (Finding 6).
            sqlx::query(
                "INSERT INTO approval_history (
                    id, site_id, hold_id, home_site, thread_id, resource_address,
                    requester_address, approver_address, decision, policy_applied, reason, created_at, grant_expires_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            )
            .bind(Uuid::new_v4().hyphenated().to_string())
            .bind(self.site_id())
            .bind(hid.hyphenated().to_string())
            .bind(&hrec.thread.home_site)
            .bind(&hrec.thread.thread_id)
            .bind(hrec.resource_address.as_canonical())
            .bind(hrec.requester_address.as_canonical())
            .bind(actor.address.as_canonical())
            .bind(if req.action == HoldDecisionAction::Release { "approved" } else { "rejected" })
            .bind(grant_policy.filter(|_| *hid == hold_id))
            .bind(req.reason.as_deref())
            .bind(&now_str)
            .bind(grant_expires_at.as_deref().filter(|_| *hid == hold_id))
            .execute(&mut *tx)
            .await?;

            let wid = hrec.wake_id.hyphenated().to_string();
            if req.action == HoldDecisionAction::Release {
                // Only transition wake held -> waiting when ZERO holds for this wake remain pending/rejected/expired (Finding 6).
                let blocking: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM execution_holds
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status IN ('pending', 'rejected', 'expired')",
                )
                .bind(self.site_id())
                .bind(&hrec.thread.home_site)
                .bind(&hrec.thread.thread_id)
                .bind(&wid)
                .fetch_one(&mut *tx)
                .await?;
                if blocking == 0 {
                    // An account grant is complete at decision time. It never schedules a turn.
                    sqlx::query(
                        "UPDATE thread_wakes SET status = CASE WHEN thread_id = '_slot_borrow'
                            THEN 'completed' ELSE 'waiting' END, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'held'",
                    )
                    .bind(self.site_id())
                    .bind(&hrec.thread.home_site)
                    .bind(&hrec.thread.thread_id)
                    .bind(&wid)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let updated_rids: Vec<String> = sqlx::query_scalar(
                        "UPDATE thread_runs SET status = 'waiting'
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'held'
                         RETURNING run_id",
                    )
                    .bind(self.site_id())
                    .bind(&hrec.thread.home_site)
                    .bind(&hrec.thread.thread_id)
                    .bind(&wid)
                    .fetch_all(&mut *tx)
                    .await?;
                    for rid in updated_rids {
                        run_updates.push((hrec.thread.clone(), rid, "waiting"));
                    }
                }
            } else {
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'rejected', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'held'",
                )
                .bind(self.site_id())
                .bind(&hrec.thread.home_site)
                .bind(&hrec.thread.thread_id)
                .bind(&wid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                let inv_rows = sqlx::query(
                    "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'pending'
                     RETURNING id, home_site, thread_id, approvers_json, requester_address",
                )
                .bind(self.site_id())
                .bind(&hrec.thread.home_site)
                .bind(&hrec.thread.thread_id)
                .bind(&wid)
                .bind(now_ms)
                .fetch_all(&mut *tx)
                .await?;
                for r in &inv_rows {
                    hold_events.push(HoldEventNotice::invalidated(r)?);
                }
                let updated_rids: Vec<String> = sqlx::query_scalar(
                    "UPDATE thread_runs SET status = 'cancelled', finished_at = $5, summary = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'held'
                     RETURNING run_id",
                )
                .bind(self.site_id())
                .bind(&hrec.thread.home_site)
                .bind(&hrec.thread.thread_id)
                .bind(&wid)
                .bind(&now_str)
                .bind(req.reason.as_deref().unwrap_or("Execution hold rejected"))
                .fetch_all(&mut *tx)
                .await?;
                for rid in updated_rids {
                    run_updates.push((hrec.thread.clone(), rid, "cancelled"));
                }

                if hrec.resource_kind == "spawn"
                    && let Some(ref res_id) = hrec.reservation_id
                {
                    let upd_res = sqlx::query(
                        "UPDATE thread_agent_reservations
                         SET status = 'rejected', decided_by = $5, decided_at = $6,
                             decision_note = $7, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                           AND status IN ('reserved', 'pending_approval')",
                    )
                    .bind(self.site_id())
                    .bind(&hrec.thread.home_site)
                    .bind(&hrec.thread.thread_id)
                    .bind(res_id)
                    .bind(actor.address.as_canonical())
                    .bind(&now_str)
                    .bind(req.reason.as_deref().unwrap_or("Spawn hold rejected"))
                    .execute(&mut *tx)
                    .await?;
                    if upd_res.rows_affected() > 0 {
                        // Invalidate sibling pending spawn holds & reject their wakes for the same unmaterialized reservation.
                        let sib_inv_rows = sqlx::query(
                            "UPDATE execution_holds SET status = 'invalidated', decided_by = $5, decided_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND reservation_id = $4 AND status = 'pending'
                             RETURNING id, home_site, thread_id, approvers_json, requester_address",
                        )
                        .bind(self.site_id())
                        .bind(&hrec.thread.home_site)
                        .bind(&hrec.thread.thread_id)
                        .bind(res_id)
                        .bind(actor.address.as_canonical())
                        .bind(now_ms)
                        .fetch_all(&mut *tx)
                        .await?;
                        for r in &sib_inv_rows {
                            hold_events.push(HoldEventNotice::invalidated(r)?);
                        }
                        sqlx::query(
                            "UPDATE thread_wakes SET status = 'rejected', final_summary = $5, updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND reservation_id = $4 AND status = 'held'",
                        )
                        .bind(self.site_id())
                        .bind(&hrec.thread.home_site)
                        .bind(&hrec.thread.thread_id)
                        .bind(res_id)
                        .bind(req.reason.as_deref().unwrap_or("Spawn hold rejected"))
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        let sib_rids: Vec<String> = sqlx::query_scalar(
                            "UPDATE thread_runs SET status = 'cancelled', finished_at = $5, summary = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND wake_id IN (
                                   SELECT wake_id FROM thread_wakes
                                   WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4
                               ) AND status = 'held'
                             RETURNING run_id",
                        )
                        .bind(self.site_id())
                        .bind(&hrec.thread.home_site)
                        .bind(&hrec.thread.thread_id)
                        .bind(res_id)
                        .bind(&now_str)
                        .bind(req.reason.as_deref().unwrap_or("Spawn hold rejected"))
                        .fetch_all(&mut *tx)
                        .await?;
                        for rid in sib_rids {
                            run_updates.push((hrec.thread.clone(), rid, "cancelled"));
                        }
                        if let Some(eff) = self
                            .build_reservation_effect_tx(&mut *tx, &hrec.thread, res_id)
                            .await?
                        {
                            self.append_home_revision_tx(&mut *tx, &hrec.thread, vec![eff], &[])
                                .await?;
                        }
                        notify_outbox_after = true;
                    }
                }
            }
        }

        let updated_row = sqlx::query(
            "SELECT * FROM execution_holds WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(hold_id.hyphenated().to_string())
        .fetch_one(&mut *tx)
        .await?;
        let updated_hold = row_to_hold_record(&updated_row)?;
        if req.action == HoldDecisionAction::Release && hold.thread.thread_id != "_slot_borrow" {
            if !is_spawn_hold || spawn_materialized_local.is_some() {
                wake_to_admit = Some(hold.thread.clone());
            }
        }
        for (hid, hrec, _) in &decided_ids {
            let mut notice = HoldEventNotice::updated(
                hid.hyphenated().to_string(),
                hrec.thread.clone(),
                new_status,
                hrec.approvers.clone(),
                hrec.requester_address.as_canonical(),
            );
            if *hid == hold_id {
                notice.released_hold_ids = Some(released_ids.clone());
            }
            hold_events.push(notice);
        }

        tx.commit().await?;

        self.publish_hold_events(&hold_events).await;
        self.publish_run_status_updates(&run_updates).await;
        for h in expired_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        if notify_outbox_after {
            self.notify_outbox();
        }
        if let Some(ref tref) = wake_to_admit {
            let _ = self.admit_waiting_wakes_for_thread(tref).await;
            self.notify_wake_admission();
        }


        Ok(HoldDecisionResponse {
            hold: updated_hold,
            hold_id,
            status: new_status.to_owned(),
            released_hold_ids: released_ids,
            grant_expires_at,
        })
    }

    async fn event_local_id(
        &self,
        thread: &ThreadRef,
        cache: &mut HashMap<(String, String), String>,
    ) -> Option<String> {
        if thread.thread_id == "_slot_borrow" {
            return None;
        }
        let key = (thread.home_site.clone(), thread.thread_id.clone());
        if let Some(id) = cache.get(&key) {
            return Some(id.clone());
        }
        let id: String = sqlx::query_scalar(
            "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(self.db.pool())
        .await
        .ok()??;
        cache.insert(key, id.clone());
        Some(id)
    }

    pub(crate) async fn publish_hold_events(&self, notices: &[HoldEventNotice]) {
        if notices.is_empty() {
            return;
        }
        let mut local_ids: HashMap<(String, String), String> = HashMap::new();
        for notice in notices {
            let local_tid = self.event_local_id(&notice.thread, &mut local_ids).await;
            let mut payload = json!({
                "holdId": notice.hold_id,
                "status": notice.status,
                "homeSite": notice.thread.home_site,
                "threadId": notice.thread.thread_id,
            });
            if let Some(ref ltid) = local_tid {
                payload["localThreadId"] = json!(ltid);
            }
            if let Some(ref rids) = notice.released_hold_ids {
                payload["releasedHoldIds"] = json!(rids);
            }
            self.publish_studio_event_with_audience(
                notice.kind,
                local_tid.as_deref(),
                None,
                &payload,
                notice.audience(),
            );
        }
    }

    pub(crate) async fn publish_run_status_updates(&self, updates: &[(ThreadRef, String, &str)]) {
        if updates.is_empty() {
            return;
        }
        let mut local_ids: HashMap<(String, String), String> = HashMap::new();
        for (thread, run_id, status) in updates {
            if thread.thread_id == "_slot_borrow" {
                continue;
            }
            let ltid = self.event_local_id(thread, &mut local_ids).await;
            self.publish_studio_event_with_audience(
                "run_updated",
                ltid.as_deref(),
                None,
                &json!({
                    "runId": run_id,
                    "homeSite": thread.home_site,
                    "threadId": thread.thread_id,
                    "localThreadId": ltid,
                    "status": status,
                }),
                EventAudience::Thread(thread.clone()),
            );
        }
    }

    pub async fn get_gate_policy(&self) -> FedResult<Value> {
        let row = sqlx::query(
            "SELECT gate_cross_harness, gate_cross_site FROM gate_policy WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_optional(self.db.pool())
        .await?;
        let (cross_h, cross_s) = row
            .map(|r| (r.get::<i64, _>(0) != 0, r.get::<i64, _>(1) != 0))
            .unwrap_or((true, true));
        Ok(json!({
            "gateCrossHarness": cross_h,
            "gateCrossSite": cross_s,
        }))
    }

    pub async fn update_gate_policy(
        &self,
        actor: &Actor,
        gate_cross_harness: Option<bool>,
        gate_cross_site: Option<bool>,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may update gate policy".into()));
        }
        let mut tx = self.db.begin_write().await?;
        if !self.is_site_admin_tx(&mut tx, actor).await? {
            return Err(FedError::Forbidden(
                "Site administrator authority required to update execution gate policy".into(),
            ));
        }
        let row = sqlx::query(
            "SELECT gate_cross_harness, gate_cross_site FROM gate_policy WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_optional(&mut *tx)
        .await?;
        let (cur_h, cur_s) = row
            .map(|r| (r.get::<i64, _>(0) != 0, r.get::<i64, _>(1) != 0))
            .unwrap_or((true, true));
        let ch = gate_cross_harness.unwrap_or(cur_h);
        let cs = gate_cross_site.unwrap_or(cur_s);
        sqlx::query(
            "INSERT INTO gate_policy (site_id, gate_cross_harness, gate_cross_site, updated_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (site_id) DO UPDATE SET
                gate_cross_harness = excluded.gate_cross_harness,
                gate_cross_site = excluded.gate_cross_site,
                updated_at = excluded.updated_at",
        )
        .bind(self.site_id())
        .bind(if ch { 1 } else { 0 })
        .bind(if cs { 1 } else { 0 })
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let val = json!({ "gateCrossHarness": ch, "gateCrossSite": cs });
        self.publish_studio_event_with_audience(
            "gate_policy_updated",
            None,
            None,
            &val,
            crate::federation::EventAudience::PublicSite,
        );
        Ok(val)
    }
}

/// One execution decision, with independent policy versions for revalidation.
#[derive(Debug, Clone)]
pub(crate) struct WakeGateEvaluation {
    pub decision: AgentAccessDecision,
    pub agent_policy_version: u64,
    pub worker_policy_version: u64,
}
