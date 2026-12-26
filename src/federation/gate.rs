//! Mail Gate stop-control, hold state machine, causal reply-chain ancestor confirmation,
//! lazy Thread context holds, and server-authoritative execution metadata derivation
//! (`docs/server-spec.md` §3.4, §4.2, §7.3).

use crate::federation::FederationEngine;
use crate::federation::blobs::INLINE_ATTACHMENT_THRESHOLD_BYTES;
use crate::federation::crypto::{canonical_hash, sha256_hex};
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::peering::{address_matches_any, is_valid_share_policy};
use crate::federation::types::{
    Actor, Address, AncestorHoldSummary, AncestorHoldWarningDetails, AttachmentManifest,
    AttachmentUpload, Envelope, FedError, FedResult, HoldHashBinding, InputSnapshot,
    PERM_FULL_ACCESS, PERM_READ_ONLY, Payload, PeerInboxPayload, PermissionAuthorization,
    WorkerPolicyState, min_perm, normalize_permission, normalize_permission_or_default,
    normalize_permission_strict, perm_rank, same_account_id,
};
use crate::federation::worker_api::ExpiryScope;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::str::FromStr;
use uuid::Uuid;

pub const MAX_REPLY_ANCESTOR_WALK: usize = 256;

/// Server-owned execution metadata keys stripped from caller-supplied `Payload.metadata` (§3.4).
pub const SERVER_OWNED_META_KEYS: &[&str] = &[
    "permission",
    "sandbox_mode",
    "studio_thread_id",
    "studio_thread_iid",
    "studio_thread_title",
    "studio_post_seq",
    "studio_in_reply_to",
    "studio_thread_path",
    "studio_wake_mode",
    "studio_participants",
    "wake_link",
    "invoked_by",
    "sponsored_by",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMetadataSource {
    LocalStudioWake,
    LocalSubmission,
    LocalEdit,
    PeerInbox,
    PeerControlEdit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StudioWakeContext {
    pub thread_id: String,
    pub thread_iid: i64,
    pub thread_title: String,
    pub post_seq: i64,
    #[serde(default)]
    pub in_reply_to: Option<i64>,
    pub wake_mode: String,
    pub wake_link: String,
    #[serde(default)]
    pub trigger_is_mention: bool,
    #[serde(default)]
    pub triggered_by_agent: bool,
    #[serde(default)]
    pub hop_depth: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevalidateMetadataResult {
    Ok(InputSnapshot),
    ParticipantEvicted(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldRecord {
    pub id: Uuid,
    pub direction: String,
    pub origin_site: String,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_delivery_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_request_id: Option<Uuid>,
    pub target_address: Address,
    pub revision: u64,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
    pub manual_hold: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_post_seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_hold_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: String,
    pub status: String,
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
pub struct HoldDecisionRequest {
    pub action: HoldDecisionAction,
    pub revision: u64,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
    #[serde(default)]
    pub grant_policy: Option<String>,
    #[serde(default)]
    pub confirm_ancestor_approval: bool,
    #[serde(default)]
    pub confirmed_ancestor_holds: Vec<HoldHashBinding>,
    #[serde(default)]
    pub confirm_rejected_ancestors: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldDecisionResponse {
    pub hold: HoldRecord,
    pub hold_id: Uuid,
    pub status: String,
    pub released_hold_ids: Vec<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admitted_turn_id: Option<Uuid>,
    pub dispatched_remote: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct LoadedWorkerResource {
    pub permission: Option<String>,
    pub local_owners: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LoadedAgentConfig {
    pub address: Address,
    pub worker_address: Address,
    pub harness: String,
    pub model: String,
    pub reasoning_effort: String,
    pub sandbox_mode: String,
    pub permission_policy_version: u64,
    pub creator_address: Address,
    pub hold_inbound: bool,
    pub archived: bool,
}

/// Resolve the maximum permission ceiling for a Worker Resource (§3.4).
pub fn resolve_worker_ceiling(
    worker_perm: Option<&str>,
    default_worker_perm: Option<&str>,
) -> &'static str {
    let first = worker_perm
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            default_worker_perm
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    normalize_permission_or_default(first, PERM_FULL_ACCESS).unwrap_or(PERM_FULL_ACCESS)
}

/// Resolve the configured permission tier for a Conversation clamped to its Worker ceiling (§3.4).
pub fn resolve_configured_permission(
    conv_sandbox_mode: &str,
    worker_perm: Option<&str>,
    default_worker_perm: Option<&str>,
) -> &'static str {
    let ceiling = resolve_worker_ceiling(worker_perm, default_worker_perm);
    let trimmed = conv_sandbox_mode.trim();
    if trimmed.is_empty() {
        return ceiling;
    }
    match normalize_permission_strict(trimmed) {
        Ok(p) => min_perm(p, ceiling),
        Err(_) => PERM_READ_ONLY,
    }
}

/// Extract and validate `permission` / `sandbox_mode` override hints from caller metadata (§3.4).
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

/// Pure §3.4 permission revalidation function using monotonic policy versions.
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

impl FederationEngine {
    /// Load static worker configuration (`permission`, `local_owners`) for `worker_address`.
    pub(crate) fn load_worker_resource_config(
        &self,
        worker_address: &Address,
    ) -> LoadedWorkerResource {
        let mut permission: Option<String> = None;
        let mut owners: Vec<String> = Vec::new();
        let short = worker_address.short_name();
        let canon = worker_address.as_canonical();

        for entry in &self.config.worker_entries {
            let eff_harness = entry
                .harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| entry.name.trim());
            if eff_harness.eq_ignore_ascii_case(short) || entry.name.eq_ignore_ascii_case(short) {
                if let Some(ref perm) = entry.permission
                    && !perm.trim().is_empty()
                {
                    permission = Some(perm.clone());
                }
                break;
            }
        }

        for (k, list) in &self.config.worker_local_owners {
            if k == &canon || k.eq_ignore_ascii_case(short) {
                for o in list {
                    if !owners.contains(o) {
                        owners.push(o.clone());
                    }
                }
            }
        }

        LoadedWorkerResource {
            permission,
            local_owners: owners,
        }
    }

    pub(crate) async fn load_agent_config_tx(
        &self,
        conn: &mut SqliteConnection,
        target_conv: &Address,
    ) -> FedResult<Option<LoadedAgentConfig>> {
        if let Some(id) = target_conv.discriminator_id()
            && let Some(row) = sqlx::query(
                "SELECT a.address, a.worker_address, a.harness, a.model, a.reasoning_effort,
                        a.sandbox_mode, a.permission_policy_version, a.creator_address,
                        a.archived, COALESCE(c.hold_inbound, 0)
                 FROM studio_agents a
                 LEFT JOIN fed_correspondents c
                   ON c.site_id = a.site_id AND c.address = a.address
                 WHERE a.site_id = $1 AND a.agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?
        {
            let addr = Address::from_str(row.get::<&str, _>(0))?;
            let worker_str: String = row.get(1);
            let harness: String = row.get(2);
            let worker_address = if worker_str.trim().is_empty() {
                Address::new(
                    if harness.trim().is_empty() {
                        "default"
                    } else {
                        harness.trim()
                    },
                    self.site_id(),
                )?
            } else {
                Address::from_str(&worker_str)?
            };
            let creator_str: String = row.get(7);
            let creator_address = Address::from_str(&creator_str).unwrap_or_else(|_| addr.clone());
            return Ok(Some(LoadedAgentConfig {
                address: addr,
                worker_address,
                harness,
                model: row.get(3),
                reasoning_effort: row.get(4),
                sandbox_mode: row.get(5),
                permission_policy_version: (row.get::<i64, _>(6).max(1)) as u64,
                creator_address,
                hold_inbound: row.get::<i64, _>(9) != 0,
                archived: row.get::<i64, _>(8) != 0,
            }));
        }

        // Fallback for non-studio correspondent rows.
        if let Some(row) = sqlx::query(
            "SELECT address, COALESCE(last_harness, ''), capabilities, hold_inbound, archived
             FROM fed_correspondents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(target_conv.as_canonical())
        .fetch_optional(&mut *conn)
        .await?
        {
            let addr = Address::from_str(row.get::<&str, _>(0))?;
            let mut harness: String = row.get(1);
            let caps = parse_json(row.get::<&str, _>(2)).unwrap_or_else(|_| json!({}));
            if harness.trim().is_empty() {
                harness = caps
                    .get("harness")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
            }
            let worker_name = if harness.trim().is_empty() {
                addr.short_name()
            } else {
                harness.trim()
            };
            let worker_address = Address::new(worker_name, self.site_id())?;
            return Ok(Some(LoadedAgentConfig {
                address: addr.clone(),
                worker_address,
                harness,
                model: caps
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                reasoning_effort: String::new(),
                sandbox_mode: String::new(),
                permission_policy_version: 1,
                creator_address: addr,
                hold_inbound: row.get::<i64, _>(3) != 0,
                archived: row.get::<i64, _>(4) != 0,
            }));
        }

        Ok(None)
    }

    /// Persist and bump `WorkerPolicyState` whenever worker/site permissions or owner/admin lists change (§3.4).
    pub(crate) async fn sync_worker_policy_state_tx(
        &self,
        tx: &mut SqliteConnection,
        worker_address: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<WorkerPolicyState> {
        let worker_res = self.load_worker_resource_config(worker_address);
        let default_worker_perm = normalize_permission_or_default(
            self.config.default_worker_permission.as_deref(),
            PERM_FULL_ACCESS,
        )?;
        let worker_perm = match worker_res.permission.as_deref() {
            Some(p) => normalize_permission(p)?.unwrap_or(""),
            None => "",
        };
        let mut local_owners: Vec<String> = worker_res
            .local_owners
            .iter()
            .map(|o| o.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        local_owners.sort();
        local_owners.dedup();

        let site_admins: Vec<String> = sqlx::query_scalar(
            "SELECT LOWER(address) FROM fed_users
             WHERE site_id = $1 AND archived = 0 AND is_admin = 1
             ORDER BY LOWER(address) ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        let fingerprint = canonical_hash(&json!({
            "default_worker_permission": default_worker_perm,
            "local_owners": local_owners,
            "site_admins": site_admins,
            "worker_permission": worker_perm,
        }))
        .map_err(FedError::Internal)?;

        let worker_canon = worker_address.as_canonical();
        let now_ms = dt_to_ms(now);
        if let Some(row) = sqlx::query(
            "SELECT config_fingerprint, permission_policy_version, permission_updated_at
             FROM fed_worker_policy_states
             WHERE site_id = $1 AND worker_address = $2",
        )
        .bind(self.site_id())
        .bind(&worker_canon)
        .fetch_optional(&mut *tx)
        .await?
        {
            let prev_fp: String = row.get(0);
            let prev_ver = (row.get::<i64, _>(1).max(1)) as u64;
            let prev_updated = ms_to_dt(row.get(2));
            if prev_fp != fingerprint {
                let next_ver = prev_ver + 1;
                sqlx::query(
                    "UPDATE fed_worker_policy_states
                     SET config_fingerprint = $3,
                         permission_policy_version = $4,
                         permission_updated_at = $5
                     WHERE site_id = $1 AND worker_address = $2",
                )
                .bind(self.site_id())
                .bind(&worker_canon)
                .bind(&fingerprint)
                .bind(next_ver as i64)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                return Ok(WorkerPolicyState {
                    worker_address: worker_address.clone(),
                    config_fingerprint: fingerprint,
                    permission_policy_version: next_ver,
                    permission_updated_at: now,
                });
            }
            return Ok(WorkerPolicyState {
                worker_address: worker_address.clone(),
                config_fingerprint: prev_fp,
                permission_policy_version: prev_ver,
                permission_updated_at: prev_updated,
            });
        }

        sqlx::query(
            "INSERT INTO fed_worker_policy_states
                (site_id, worker_address, config_fingerprint, permission_policy_version, permission_updated_at)
             VALUES ($1, $2, $3, 1, $4)",
        )
        .bind(self.site_id())
        .bind(&worker_canon)
        .bind(&fingerprint)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        Ok(WorkerPolicyState {
            worker_address: worker_address.clone(),
            config_fingerprint: fingerprint,
            permission_policy_version: 1,
            permission_updated_at: now,
        })
    }

    pub(crate) async fn resolve_configured_permission_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_addr: &Address,
        _now: DateTime<Utc>,
    ) -> FedResult<&'static str> {
        let Some(conv) = self.load_agent_config_tx(tx, conv_addr).await? else {
            return Ok(PERM_FULL_ACCESS);
        };
        let worker_res = self.load_worker_resource_config(&conv.worker_address);
        Ok(resolve_configured_permission(
            &conv.sandbox_mode,
            worker_res.permission.as_deref(),
            self.config.default_worker_permission.as_deref(),
        ))
    }

    /// Check whether `requester` is an active local human holding `worker_owner` or `site_admin` (§3.4).
    pub(crate) async fn is_worker_owner_or_admin_tx(
        &self,
        conn: &mut SqliteConnection,
        requester: &Address,
        worker_address: &Address,
    ) -> FedResult<bool> {
        if requester.site != self.site_id() {
            return Ok(false);
        }
        let admin_flag: Option<i64> = sqlx::query_scalar(
            "SELECT is_admin FROM fed_users WHERE site_id = $1 AND address = $2 AND archived = 0",
        )
        .bind(self.site_id())
        .bind(requester.as_canonical())
        .fetch_optional(&mut *conn)
        .await?;
        let Some(is_admin) = admin_flag else {
            return Ok(false);
        };
        if is_admin != 0 {
            return Ok(true);
        }
        let worker_res = self.load_worker_resource_config(worker_address);
        for owner_pat in &worker_res.local_owners {
            if self
                .matches_principal_entry_tx(conn, requester, owner_pat)
                .await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check whether `requester` may escalate `conv` to `target_perm` (§3.4).
    pub(crate) async fn can_escalate_to_tx(
        &self,
        conn: &mut SqliteConnection,
        requester: &Address,
        target_perm: &str,
        conv_creator: &Address,
        worker_address: &Address,
    ) -> FedResult<bool> {
        if requester.site != self.site_id() || !self.is_account_active_tx(conn, requester).await? {
            return Ok(false);
        }
        if self
            .is_worker_owner_or_admin_tx(conn, requester, worker_address)
            .await?
        {
            return Ok(true);
        }
        let worker_res = self.load_worker_resource_config(worker_address);
        let ceiling = resolve_worker_ceiling(
            worker_res.permission.as_deref(),
            self.config.default_worker_permission.as_deref(),
        );
        let target_rank = perm_rank(target_perm).unwrap_or(2);
        let ceil_rank = perm_rank(ceiling).unwrap_or(0);
        Ok(same_account_id(requester, conv_creator) && target_rank <= ceil_rank)
    }

    /// Server-authoritative execution metadata derivation & escalation guard (§3.4).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn authorize_execution_metadata_tx(
        &self,
        tx: &mut SqliteConnection,
        source: AuthMetadataSource,
        requester: &Address,
        requester_is_human: bool,
        target_conv: &Address,
        raw_payload: &Payload,
        invoked_by: Option<&Address>,
        sponsored_by: Option<&Address>,
        local_studio_ctx: Option<&StudioWakeContext>,
        now: DateTime<Utc>,
    ) -> FedResult<(Payload, PermissionAuthorization)> {
        let conv = self
            .load_agent_config_tx(tx, target_conv)
            .await?
            .ok_or_else(|| {
                FedError::NotFound(format!("Target agent {} not found", target_conv))
            })?;
        let worker_res = self.load_worker_resource_config(&conv.worker_address);
        let worker_policy = self
            .sync_worker_policy_state_tx(tx, &conv.worker_address, now)
            .await?;
        let configured_perm = resolve_configured_permission(
            &conv.sandbox_mode,
            worker_res.permission.as_deref(),
            self.config.default_worker_permission.as_deref(),
        );

        let (requested_override, escalation_authorized, effective_perm) =
            if local_studio_ctx.is_some_and(|ctx| {
                matches!(
                    ctx.wake_mode.as_str(),
                    "summary_refresh" | "fuse_draft" | "btw" | "next_prompt" | "quote_ask"
                )
            }) {
                (Some(PERM_READ_ONLY.to_owned()), false, PERM_READ_ONLY)
            } else {
                match extract_permission_hint(&raw_payload.metadata)? {
                    None => (None, false, configured_perm),
                    Some(hint) => {
                        let hint_rank = perm_rank(hint).unwrap_or(0);
                        let cfg_rank = perm_rank(configured_perm).unwrap_or(0);
                        if hint_rank <= cfg_rank {
                            (Some(hint.to_owned()), false, hint)
                        } else {
                            let is_local_src = matches!(
                                source,
                                AuthMetadataSource::LocalStudioWake
                                    | AuthMetadataSource::LocalSubmission
                                    | AuthMetadataSource::LocalEdit
                            );
                            let allowed = is_local_src
                                && requester_is_human
                                && self
                                    .can_escalate_to_tx(
                                        tx,
                                        requester,
                                        hint,
                                        &conv.creator_address,
                                        &conv.worker_address,
                                    )
                                    .await?;
                            if !allowed {
                                return Err(FedError::Forbidden(format!(
                                    "Requester {} is not authorized to escalate execution permission to '{}'",
                                    requester, hint
                                )));
                            }
                            (Some(hint.to_owned()), true, hint)
                        }
                    }
                }
            };

        if let Some(ref raw_harness) = raw_payload.harness {
            let trimmed_h = raw_harness.trim();
            if !trimmed_h.is_empty() && !conv.harness.is_empty() && trimmed_h != conv.harness {
                return Err(FedError::BadRequest(format!(
                    "Payload harness '{}' does not match target conversation harness '{}'",
                    trimmed_h, conv.harness
                )));
            }
        }

        let perm_auth = PermissionAuthorization {
            requested_override,
            authorized_perm: effective_perm.to_owned(),
            gate_approved: false,
            escalation_authorized,
            requester: requester.clone(),
            authorized_at: now,
            agent_policy_version: conv.permission_policy_version,
            worker_policy_version: worker_policy.permission_policy_version,
        };

        let mut sanitized_map = Map::new();
        if let Some(obj) = raw_payload.metadata.as_object() {
            for (k, v) in obj {
                if !SERVER_OWNED_META_KEYS.contains(&k.as_str()) {
                    sanitized_map.insert(k.clone(), v.clone());
                }
            }
        }
        sanitized_map.insert("permission".to_owned(), json!(effective_perm));
        sanitized_map.insert("sandbox_mode".to_owned(), json!(effective_perm));
        if let Some(inv) = invoked_by {
            sanitized_map.insert("invoked_by".to_owned(), json!(inv.as_canonical()));
        }
        if let Some(sp) = sponsored_by {
            sanitized_map.insert("sponsored_by".to_owned(), json!(sp.as_canonical()));
        }
        if let Some(ctx) = local_studio_ctx {
            sanitized_map.insert("studio_thread_id".to_owned(), json!(ctx.thread_id));
            sanitized_map.insert("studio_thread_iid".to_owned(), json!(ctx.thread_iid));
            sanitized_map.insert("studio_thread_title".to_owned(), json!(ctx.thread_title));
            sanitized_map.insert("studio_post_seq".to_owned(), json!(ctx.post_seq));
            sanitized_map.insert("studio_in_reply_to".to_owned(), json!(ctx.in_reply_to));
            sanitized_map.insert(
                "studio_thread_path".to_owned(),
                json!(format!("/threads/{}", ctx.thread_id)),
            );
            sanitized_map.insert("studio_wake_mode".to_owned(), json!(ctx.wake_mode));
            sanitized_map.insert("wake_link".to_owned(), json!(ctx.wake_link));
        }

        let sanitized_payload = Payload {
            text: raw_payload.text.clone(),
            model: raw_payload.model.clone(),
            harness: raw_payload.harness.clone(),
            outcome: raw_payload.outcome,
            turn_id: raw_payload.turn_id,
            request_message_id: raw_payload.request_message_id.clone(),
            metadata: Value::Object(sanitized_map),
        };

        Ok((sanitized_payload, perm_auth))
    }

    /// Revalidate execution metadata at Turn admission and `/claim` using immutable
    /// `PermissionAuthorization` provenance (§3.4).
    pub(crate) async fn revalidate_turn_execution_metadata_tx(
        &self,
        tx: &mut SqliteConnection,
        snapshot: &InputSnapshot,
        conv_addr: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<RevalidateMetadataResult> {
        let mut snap = snapshot.clone();

        let thread_id = snap
            .payload
            .metadata
            .get("studio_thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        if !thread_id.is_empty() {
            let thread_title: Option<String> = sqlx::query_scalar(
                "SELECT title FROM studio_threads WHERE site_id = $1 AND id = $2",
            )
            .bind(self.site_id())
            .bind(&thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(title) = thread_title else {
                return Ok(RevalidateMetadataResult::ParticipantEvicted(thread_id));
            };
            let part_rows = sqlx::query_scalar::<_, String>(
                "SELECT address FROM studio_thread_participants WHERE thread_id = $1",
            )
            .bind(&thread_id)
            .fetch_all(&mut *tx)
            .await?;
            let is_part = part_rows
                .iter()
                .filter_map(|s| Address::from_str(s).ok())
                .any(|a| same_account_id(&a, conv_addr));
            if !is_part {
                return Ok(RevalidateMetadataResult::ParticipantEvicted(thread_id));
            }
            if let Some(obj) = snap.payload.metadata.as_object_mut() {
                obj.insert("studio_thread_title".to_owned(), json!(title));
                let mut sorted_parts = part_rows;
                sorted_parts.sort();
                sorted_parts.dedup();
                obj.insert("studio_participants".to_owned(), json!(sorted_parts));
            }
        }

        let conv = self
            .load_agent_config_tx(tx, conv_addr)
            .await?
            .ok_or_else(|| {
                FedError::NotFound(format!("Conversation agent {} not found", conv_addr))
            })?;
        let worker_res = self.load_worker_resource_config(&conv.worker_address);
        let worker_policy = self
            .sync_worker_policy_state_tx(tx, &conv.worker_address, now)
            .await?;
        let configured_perm = resolve_configured_permission(
            &conv.sandbox_mode,
            worker_res.permission.as_deref(),
            self.config.default_worker_permission.as_deref(),
        );

        let can_still_escalate = if let Some(ref ov) = snap.permission_auth.requested_override {
            if let Ok(ov_tier) = normalize_permission_strict(ov) {
                if perm_rank(ov_tier).unwrap_or(0) > perm_rank(configured_perm).unwrap_or(0) {
                    self.can_escalate_to_tx(
                        tx,
                        &snap.permission_auth.requester,
                        ov_tier,
                        &conv.creator_address,
                        &conv.worker_address,
                    )
                    .await?
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        let effective_perm = resolve_authorized_permission(
            configured_perm,
            conv.permission_policy_version,
            worker_policy.permission_policy_version,
            &snap.permission_auth,
            can_still_escalate,
        );

        snap.conversation_address = conv.address.clone();
        if let Some(obj) = snap.payload.metadata.as_object_mut() {
            obj.insert("permission".to_owned(), json!(effective_perm));
            obj.insert("sandbox_mode".to_owned(), json!(effective_perm));
            let empty_effort = obj
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .is_empty();
            if empty_effort && !conv.reasoning_effort.trim().is_empty() {
                obj.insert(
                    "reasoning_effort".to_owned(),
                    json!(conv.reasoning_effort.trim()),
                );
            }
        }
        if snap
            .payload
            .model
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
            && !conv.model.trim().is_empty()
        {
            snap.payload.model = Some(conv.model.clone());
        }

        Ok(RevalidateMetadataResult::Ok(snap))
    }

    /// Pause or resume an outbound sender at its home site.
    pub async fn set_sender_paused(
        &self,
        human: &Actor,
        sender_address: &Address,
        paused: bool,
        reason: &str,
    ) -> FedResult<()> {
        if !human.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may pause or resume a sender".into(),
            ));
        }
        if sender_address.site != self.site_id() {
            return Err(FedError::BadRequest(
                "A sender can only be paused at its home site".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO fed_sender_pauses (site_id, sender_address, paused, reason, updated_by)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (site_id, sender_address) DO UPDATE SET
                paused = excluded.paused,
                reason = excluded.reason,
                updated_by = excluded.updated_by,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(self.site_id())
        .bind(sender_address.as_canonical())
        .bind(paused)
        .bind(reason)
        .bind(human.address.as_canonical())
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// Enable or disable inbound holds on a local service or conversation.
    pub async fn set_inbound_hold_policy(
        &self,
        human: &Actor,
        target: &Address,
        hold_inbound: bool,
    ) -> FedResult<()> {
        if !human.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may update inbound hold policy".into(),
            ));
        }
        let updated = sqlx::query(
            "UPDATE fed_correspondents
             SET hold_inbound = $3, updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(target.as_canonical())
        .bind(hold_inbound)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if updated == 0 {
            return Err(FedError::NotFound(format!(
                "Correspondent {} not found",
                target
            )));
        }
        Ok(())
    }

    /// Invalidate all `'pending'` or `'released'` holds for `request_id` (§4.2).
    pub(crate) async fn invalidate_open_holds_tx(
        &self,
        tx: &mut SqliteConnection,
        request_id: Uuid,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let _ = self
            .invalidate_open_holds_count_tx(tx, request_id, now)
            .await?;
        Ok(())
    }

    pub(crate) async fn invalidate_open_holds_count_tx(
        &self,
        tx: &mut SqliteConnection,
        request_id: Uuid,
        now: DateTime<Utc>,
    ) -> FedResult<u64> {
        let count = sqlx::query(
            "UPDATE fed_holds
             SET status = 'invalidated',
                 decided_at = COALESCE(decided_at, $3)
             WHERE site_id = $1 AND pending_request_id = $2
               AND status IN ('pending', 'released')",
        )
        .bind(self.site_id())
        .bind(request_id.to_string())
        .bind(dt_to_ms(now))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        Ok(count)
    }

    /// Determine the effective executing Conversation for a `GateHold` (§4.2).
    pub(crate) async fn effective_hold_conversation_tx(
        &self,
        conn: &mut SqliteConnection,
        hold: &HoldRecord,
    ) -> FedResult<Address> {
        if let Some(pr_id) = hold.pending_request_id
            && let Some(row) = sqlx::query(
                "SELECT conversation_address, target_address FROM fed_pending_requests WHERE id = $1",
            )
            .bind(pr_id.to_string())
            .fetch_optional(&mut *conn)
            .await?
        {
            let conv_opt: Option<String> = row.get(0);
            let target_str: String = row.get(1);
            let chosen = conv_opt.unwrap_or(target_str);
            return Ok(Address::from_str(&chosen)?);
        }
        Ok(hold.target_address.clone())
    }

    /// Check whether `actor` is an authorized approver for `hold_id` (§4.2).
    #[allow(dead_code)]
    pub(crate) async fn is_authorized_hold_approver_tx(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
        hold_id: &str,
    ) -> FedResult<bool> {
        let Some(hold) = self.load_hold_record_tx(conn, hold_id).await? else {
            return Ok(false);
        };
        self.is_authorized_for_loaded_hold_tx(conn, actor, &hold)
            .await
    }

    pub(crate) async fn is_authorized_for_loaded_hold_tx(
        &self,
        conn: &mut SqliteConnection,
        actor: &Actor,
        hold: &HoldRecord,
    ) -> FedResult<bool> {
        if !actor.is_human || !self.is_account_active_tx(conn, &actor.address).await? {
            return Ok(false);
        }
        if hold.direction == "outbound" {
            if self.is_site_admin_tx(conn, actor).await? {
                return Ok(true);
            }
            for pat in &self.config.outbound_approvers {
                if self
                    .matches_principal_entry_tx(conn, &actor.address, pat)
                    .await?
                {
                    return Ok(true);
                }
            }
            if let Some(app_json) = sqlx::query_scalar::<_, String>(
                "SELECT approvers_json FROM studio_hold_meta WHERE hold_id = $1",
            )
            .bind(hold.id.to_string())
            .fetch_optional(&mut *conn)
            .await?
                && let Ok(approvers) = serde_json::from_str::<Vec<String>>(&app_json)
            {
                for app in &approvers {
                    if Address::from_str(app).is_ok_and(|a| same_account_id(&a, &actor.address))
                        || actor.address.matches_acl_pattern(app)
                    {
                        return Ok(true);
                    }
                }
            }
            return Ok(false);
        }

        let target_conv = self.effective_hold_conversation_tx(conn, hold).await?;
        if let Some((slot_id, origin_site)) =
            crate::federation::account_pool::parse_slot_resource_address(&target_conv)
        {
            if self.is_site_admin_tx(conn, actor).await? {
                return Ok(true);
            }
            return Ok(self
                .resolve_slot_local_authority_tx(conn, slot_id, origin_site)
                .await?
                .is_some_and(|auth| same_account_id(&auth, &actor.address)));
        }

        let conv = self.load_agent_config_tx(conn, &target_conv).await?;
        let worker_addr = conv
            .as_ref()
            .map(|c| c.worker_address.clone())
            .unwrap_or_else(|| target_conv.clone());
        if self
            .is_worker_owner_or_admin_tx(conn, &actor.address, &worker_addr)
            .await?
        {
            return Ok(true);
        }
        // If target_conv is bound to an account slot, allow that slot's owner/custodian to approve slot holds.
        if let Some(agent_id) = target_conv.discriminator_id()
            && let Some(slot_id) = sqlx::query_scalar::<_, String>(
                "SELECT account_slot_id FROM studio_agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(agent_id)
            .fetch_optional(&mut *conn)
            .await?
            && !slot_id.trim().is_empty()
            && self
                .resolve_slot_local_authority_tx(conn, slot_id.trim(), self.site_id())
                .await?
                .is_some_and(|auth| same_account_id(&auth, &actor.address))
        {
            return Ok(true);
        }
        let policy = self.load_agent_policy_tx(conn, &target_conv).await?;
        if let Some(ref pol) = policy
            && !pol.approvers.is_empty()
        {
            return Ok(address_matches_any(&actor.address, &pol.approvers));
        }
        if let Some(ref c) = conv {
            return Ok(same_account_id(&actor.address, &c.creator_address));
        }
        Ok(false)
    }

    /// Create a lazy passive Studio context hold for an unseen `Hold`-tier `ThreadPost` (§4.2, §7.3).
    pub(crate) async fn create_lazy_context_hold_tx(
        &self,
        tx: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_address: &Address,
        author: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<Uuid> {
        // Deduplicate existing pending hold for (thread_id, post_seq, target_address).
        let existing_rows = sqlx::query(
            "SELECT id, target_address FROM fed_holds
             WHERE site_id = $1 AND direction = 'inbound'
               AND thread_id = $2 AND thread_post_seq = $3
               AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(post_seq)
        .fetch_all(&mut *tx)
        .await?;
        for r in existing_rows {
            if let Ok(addr) = Address::from_str(r.get::<&str, _>(1))
                && same_account_id(&addr, target_address)
            {
                return parse_uuid(r.get::<&str, _>(0));
            }
        }

        let post_row = sqlx::query(
            "SELECT body, attachments_json FROM studio_thread_posts
             WHERE thread_id = $1 AND seq = $2",
        )
        .bind(thread_id)
        .bind(post_seq)
        .fetch_optional(&mut *tx)
        .await?;
        let (body, atts): (String, Vec<AttachmentManifest>) = match post_row {
            Some(r) => {
                let b: String = r.get(0);
                let raw_atts: String = r.get(1);
                let a = crate::federation::worker_api::parse_studio_post_attachments_tx(
                    &mut *tx,
                    self.site_id(),
                    &raw_atts,
                    true,
                )
                .await;
                (b, a)
            }
            None => (String::new(), Vec::new()),
        };

        let auth_hash = canonical_hash(&json!({
            "author": author.as_canonical(),
            "body": body,
            "post_seq": post_seq,
            "thread_id": thread_id,
        }))
        .map_err(FedError::Internal)?;
        let recip_hash = crate::federation::crypto::recipients_hash(
            std::slice::from_ref(target_address),
            &[],
        )
        .map_err(FedError::Internal)?;
        let att_hash =
            crate::federation::crypto::attachments_hash(&atts).map_err(FedError::Internal)?;

        let hold_id = Uuid::new_v4();
        let hold_id_str = hold_id.to_string();
        let msg_id = format!("studio-ctx-{thread_id}-seq{post_seq}");
        let reason = "Unseen Thread context post requires Mail Gate approval";

        sqlx::query(
            "INSERT INTO fed_holds
                (id, site_id, direction, origin_site, message_id, pending_request_id,
                 target_address, revision, authorized_content_hash, recipients_hash,
                 attachments_hash, manual_hold, thread_id, thread_post_seq, reason, status, created_at)
             VALUES ($1, $2, 'inbound', $2, $3, NULL, $4, 1, $5, $6, $7, 0, $8, $9, $10, 'pending', $11)",
        )
        .bind(&hold_id_str)
        .bind(self.site_id())
        .bind(&msg_id)
        .bind(target_address.as_canonical())
        .bind(&auth_hash)
        .bind(&recip_hash)
        .bind(&att_hash)
        .bind(thread_id)
        .bind(post_seq)
        .bind(reason)
        .bind(dt_to_ms(now))
        .execute(&mut *tx)
        .await?;

        let preview: String = body.chars().take(180).collect();
        let att_paths_json = crate::federation::mail::attachment_names_json(&atts);
        let recip_harness = self
            .lookup_correspondent_harness_tx(&mut *tx, &target_address.as_canonical())
            .await;
        sqlx::query(
            "INSERT INTO studio_hold_meta
                (hold_id, thread_id, triggered_by_seq, run_id, sender, sender_harness,
                 sender_site, recipient, recipient_harness, recipient_site, scope,
                 payload_preview, attachment_paths_json, approvers_json)
             VALUES ($1, $2, $3, NULL, $4, 'studio', $5, $6, $7, $8, 'context-hold', $9, $10, '[]')
             ON CONFLICT (hold_id) DO UPDATE SET
                thread_id = excluded.thread_id,
                triggered_by_seq = excluded.triggered_by_seq,
                sender = excluded.sender,
                recipient = excluded.recipient,
                recipient_harness = excluded.recipient_harness,
                payload_preview = excluded.payload_preview,
                attachment_paths_json = excluded.attachment_paths_json",
        )
        .bind(&hold_id_str)
        .bind(thread_id)
        .bind(post_seq)
        .bind(author.as_canonical())
        .bind(&author.site)
        .bind(target_address.as_canonical())
        .bind(&recip_harness)
        .bind(&target_address.site)
        .bind(&preview)
        .bind(&att_paths_json)
        .execute(&mut *tx)
        .await?;

        Ok(hold_id)
    }

    /// Materialize lazy context holds for unseen `Hold`-tier posts in `thread_id` for `target_conv` (§4.2, §7.3).
    pub(crate) async fn materialize_lazy_context_holds_for_wake_tx(
        &self,
        tx: &mut SqliteConnection,
        thread_id: &str,
        target_conv: &Address,
        triggered_by_seq: Option<i64>,
        now: DateTime<Utc>,
    ) -> FedResult<Vec<HoldRecord>> {
        let part_rows = sqlx::query(
            "SELECT address, last_seen_post_seq, consumed_post_seqs
             FROM studio_thread_participants
             WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_all(&mut *tx)
        .await?;

        let mut last_seen = 0i64;
        let mut consumed: HashSet<i64> = HashSet::new();
        let mut found_part = false;
        for pr in part_rows {
            if let Ok(addr) = Address::from_str(pr.get::<&str, _>(0))
                && same_account_id(&addr, target_conv)
            {
                found_part = true;
                last_seen = pr.get(1);
                let arr: Vec<i64> =
                    serde_json::from_str(pr.get::<&str, _>(2)).unwrap_or_default();
                consumed.extend(arr);
                break;
            }
        }
        if !found_part {
            return Ok(Vec::new());
        }

        let unseen_posts = sqlx::query(
            "SELECT seq, author FROM studio_thread_posts
             WHERE thread_id = $1 AND seq > $2 AND fused_into_seq IS NULL
             ORDER BY seq ASC",
        )
        .bind(thread_id)
        .bind(last_seen)
        .fetch_all(&mut *tx)
        .await?;

        let mut pending_holds = Vec::new();
        for post in unseen_posts {
            let p_seq: i64 = post.get(0);
            if Some(p_seq) == triggered_by_seq || consumed.contains(&p_seq) {
                continue;
            }
            let Ok(author) = Address::from_str(post.get::<&str, _>(1)) else {
                continue;
            };
            if same_account_id(&author, target_conv) {
                continue;
            }

            // Check existing holds / pending requests for (thread_id, p_seq, target_conv).
            let existing_holds = self
                .list_holds_for_thread_post_tx(tx, thread_id, p_seq, target_conv)
                .await?;
            if let Some(pending) = existing_holds.iter().find(|h| h.status == "pending") {
                pending_holds.push(pending.clone());
                continue;
            }
            if existing_holds
                .iter()
                .any(|h| matches!(h.status.as_str(), "released" | "rejected" | "invalidated"))
            {
                continue;
            }
            if self
                .has_any_pending_request_for_thread_post_tx(tx, thread_id, p_seq, target_conv)
                .await?
            {
                continue;
            }

            let decision = self
                .evaluate_inbound_access_tx(tx, target_conv, &author, None, None, now)
                .await?;
            if matches!(decision, crate::federation::peering::AgentAccessDecision::Hold { .. }) {
                let local_share = author.site == self.site_id()
                    && target_conv.site == self.site_id()
                    && self
                        .has_active_local_gate_share_tx(tx, target_conv, &author, now)
                        .await?;
                if !local_share {
                    let hid = self
                        .create_lazy_context_hold_tx(tx, thread_id, p_seq, target_conv, &author, now)
                        .await?;
                    if let Some(loaded) = self.load_hold_record_tx(tx, &hid.to_string()).await? {
                        pending_holds.push(loaded);
                    }
                }
            }
        }
        Ok(pending_holds)
    }

    /// Check whether `pr_id` has any pending causal ancestor holds or held/waiting ancestor requests (§4.2, §4.3).
    pub(crate) async fn pending_causal_ancestors_for_request_tx(
        &self,
        tx: &mut SqliteConnection,
        pr_id: Uuid,
        conv_addr: &Address,
    ) -> FedResult<bool> {
        let pr_row = sqlx::query(
            "SELECT origin_site, message_id, local_studio_ctx
             FROM fed_pending_requests WHERE id = $1",
        )
        .bind(pr_id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(pr_row) = pr_row else {
            return Ok(false);
        };
        let origin_site: String = pr_row.get(0);
        let message_id: String = pr_row.get(1);
        let studio_ctx_raw: Option<String> = pr_row.get(2);
        let studio_ctx: Option<StudioWakeContext> = studio_ctx_raw
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|s| serde_json::from_str(s).ok());

        // 1. Studio Thread reply ancestry + lazy unseen context holds.
        if let Some(ref ctx) = studio_ctx {
            let mut cur_seq = ctx.in_reply_to;
            let mut steps = 0usize;
            while let Some(parent_seq) = cur_seq
                && steps < MAX_REPLY_ANCESTOR_WALK
            {
                let holds = self
                    .list_holds_for_thread_post_tx(tx, &ctx.thread_id, parent_seq, conv_addr)
                    .await?;
                if holds.iter().any(|h| h.status == "pending") {
                    return Ok(true);
                }
                if self
                    .has_open_pending_request_for_thread_post_tx(
                        tx,
                        &ctx.thread_id,
                        parent_seq,
                        conv_addr,
                        Some(pr_id),
                    )
                    .await?
                {
                    return Ok(true);
                }
                let next_parent: Option<Option<i64>> = sqlx::query_scalar(
                    "SELECT in_reply_to FROM studio_thread_posts
                     WHERE thread_id = $1 AND seq = $2",
                )
                .bind(&ctx.thread_id)
                .bind(parent_seq)
                .fetch_optional(&mut *tx)
                .await?;
                cur_seq = match next_parent {
                    Some(Some(p)) if p < parent_seq => Some(p),
                    _ => None,
                };
                steps += 1;
            }

            let lazy = self
                .materialize_lazy_context_holds_for_wake_tx(
                    tx,
                    &ctx.thread_id,
                    conv_addr,
                    Some(ctx.post_seq),
                    Utc::now(),
                )
                .await?;
            if !lazy.is_empty() {
                return Ok(true);
            }
        }

        // 2. Envelope reply-chain ancestry (`in_reply_to` and `references`).
        if let Some(start_env) = self.load_envelope_tx(tx, &origin_site, &message_id).await? {
            let mut queue: VecDeque<String> = VecDeque::new();
            if let Some(ref r) = start_env.in_reply_to {
                queue.push_back(r.clone());
            }
            for r in start_env.references.iter().rev() {
                if start_env.in_reply_to.as_deref() != Some(r.as_str()) {
                    queue.push_back(r.clone());
                }
            }
            let mut visited: HashSet<String> = HashSet::from([message_id]);
            let mut walked = 0usize;
            while let Some(msg_id) = queue.pop_front()
                && walked < MAX_REPLY_ANCESTOR_WALK
            {
                if !visited.insert(msg_id.clone()) {
                    continue;
                }
                walked += 1;
                let holds = self
                    .latest_inbound_holds_for_message_tx(tx, &msg_id, conv_addr)
                    .await?;
                if holds.iter().any(|h| h.status == "pending") {
                    return Ok(true);
                }
                if self
                    .has_open_pending_request_for_message_tx(tx, &msg_id, conv_addr, Some(pr_id))
                    .await?
                {
                    return Ok(true);
                }
                if let Some(parent_env) = self
                    .load_envelope_for_conversation_message_tx(tx, conv_addr, &msg_id)
                    .await?
                {
                    if let Some(ref r) = parent_env.in_reply_to
                        && !visited.contains(r)
                    {
                        queue.push_back(r.clone());
                    }
                    for r in parent_env.references.iter().rev() {
                        if !visited.contains(r) {
                            queue.push_back(r.clone());
                        }
                    }
                }
            }
        }

        Ok(false)
    }

    /// Collect pending and rejected causal ancestor holds oldest-first for `target_hold` (§4.2).
    pub(crate) async fn collect_causal_ancestors_tx(
        &self,
        tx: &mut SqliteConnection,
        target_hold: &HoldRecord,
        now: DateTime<Utc>,
    ) -> FedResult<(Vec<HoldRecord>, Vec<HoldRecord>)> {
        let target_conv = self.effective_hold_conversation_tx(tx, target_hold).await?;
        let mut pending_ancestors: Vec<HoldRecord> = Vec::new();
        let mut rejected_ancestors: Vec<HoldRecord> = Vec::new();
        let mut seen_hold_ids: HashSet<Uuid> = HashSet::from([target_hold.id]);

        // 1. Studio Thread ancestry + linked lazy unseen context holds.
        let mut studio_thread_id = target_hold.thread_id.clone();
        let mut triggered_by_seq = target_hold.thread_post_seq;
        if (studio_thread_id.is_none() || triggered_by_seq.is_none())
            && let Some(meta_row) = sqlx::query(
                "SELECT thread_id, triggered_by_seq FROM studio_hold_meta WHERE hold_id = $1",
            )
            .bind(target_hold.id.to_string())
            .fetch_optional(&mut *tx)
            .await?
        {
            if studio_thread_id.is_none() {
                studio_thread_id = Some(meta_row.get(0));
            }
            if triggered_by_seq.is_none() {
                triggered_by_seq = meta_row.get(1);
            }
        }

        if let (Some(tid), Some(seq)) = (studio_thread_id.as_deref(), triggered_by_seq) {
            let mut cur_in_reply_to: Option<i64> = sqlx::query_scalar(
                "SELECT in_reply_to FROM studio_thread_posts WHERE thread_id = $1 AND seq = $2",
            )
            .bind(tid)
            .bind(seq)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();

            let mut cur_child_seq = seq;
            let mut steps = 0usize;
            while let Some(parent_seq) = cur_in_reply_to
                && steps < MAX_REPLY_ANCESTOR_WALK
            {
                if parent_seq >= cur_child_seq {
                    break;
                }
                let parent_row = sqlx::query(
                    "SELECT in_reply_to FROM studio_thread_posts WHERE thread_id = $1 AND seq = $2",
                )
                .bind(tid)
                .bind(parent_seq)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(parent_row) = parent_row else {
                    break;
                };
                if let Some(cur_hold) = self
                    .latest_inbound_hold_for_thread_post_tx(tx, tid, parent_seq, &target_conv)
                    .await?
                    && seen_hold_ids.insert(cur_hold.id)
                {
                    if cur_hold.status == "pending" {
                        pending_ancestors.push(cur_hold);
                    } else if matches!(cur_hold.status.as_str(), "rejected" | "invalidated")
                        && self
                            .post_request_is_terminal_non_admitted_tx(
                                tx,
                                tid,
                                parent_seq,
                                &target_conv,
                            )
                            .await?
                    {
                        rejected_ancestors.push(cur_hold);
                    }
                }
                cur_child_seq = parent_seq;
                cur_in_reply_to = parent_row.get(0);
                steps += 1;
            }

            for ch in self
                .materialize_lazy_context_holds_for_wake_tx(tx, tid, &target_conv, Some(seq), now)
                .await?
            {
                if seen_hold_ids.insert(ch.id) {
                    pending_ancestors.push(ch);
                }
            }
        }

        // 2. Envelope reply-chain ancestry (`in_reply_to` before `references`).
        if let Some(start_env) = self
            .load_envelope_tx(tx, &target_hold.origin_site, &target_hold.message_id)
            .await?
        {
            let mut queue: VecDeque<String> = VecDeque::new();
            if let Some(ref r) = start_env.in_reply_to {
                queue.push_back(r.clone());
            }
            for r in start_env.references.iter().rev() {
                if start_env.in_reply_to.as_deref() != Some(r.as_str()) {
                    queue.push_back(r.clone());
                }
            }
            let mut visited_msg_ids: HashSet<String> =
                HashSet::from([target_hold.message_id.clone()]);
            let mut walked = 0usize;
            while let Some(msg_id) = queue.pop_front()
                && walked < MAX_REPLY_ANCESTOR_WALK
            {
                if !visited_msg_ids.insert(msg_id.clone()) {
                    continue;
                }
                walked += 1;
                for h in self
                    .latest_inbound_holds_for_message_tx(tx, &msg_id, &target_conv)
                    .await?
                {
                    if seen_hold_ids.insert(h.id) {
                        if h.status == "pending" {
                            pending_ancestors.push(h);
                        } else if h.status == "rejected" {
                            rejected_ancestors.push(h);
                        }
                    }
                }
                if let Some(parent_env) = self
                    .load_envelope_for_conversation_message_tx(tx, &target_conv, &msg_id)
                    .await?
                {
                    if let Some(ref r) = parent_env.in_reply_to
                        && !visited_msg_ids.contains(r)
                    {
                        queue.push_back(r.clone());
                    }
                    for r in parent_env.references.iter().rev() {
                        if !visited_msg_ids.contains(r) {
                            queue.push_back(r.clone());
                        }
                    }
                }
            }
        }

        let sort_key = |h: &HoldRecord| {
            (
                h.thread_post_seq.unwrap_or(i64::MAX),
                h.delivery_seq.unwrap_or(i64::MAX),
                h.id.to_string(),
            )
        };
        pending_ancestors.sort_by_key(|h| sort_key(h));
        rejected_ancestors.sort_by_key(|h| sort_key(h));

        Ok((pending_ancestors, rejected_ancestors))
    }

    /// Cascade causal hold downward to any already-`'waiting'` reply-chain descendants (§4.2).
    pub(crate) async fn cascade_causal_hold_to_waiting_descendants_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        message_id: &str,
        thread_id: Option<&str>,
        thread_post_seq: Option<i64>,
        target_conv: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let waiting_rows = sqlx::query(
            "SELECT id, delivery_seq, origin_site, message_id, target_address,
                    conversation_address, local_studio_ctx, current_revision,
                    authorized_content_hash, recipients_hash, effective_attachments_hash, expires_at
             FROM fed_pending_requests
             WHERE site_id = $1 AND status = 'waiting'",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        for r in waiting_rows {
            let eff_str: Option<String> = r.get(5);
            let target_str: String = r.get(4);
            let pr_conv_str = eff_str.unwrap_or(target_str);
            let Ok(pr_conv) = Address::from_str(&pr_conv_str) else {
                continue;
            };
            if !same_account_id(&pr_conv, target_conv) {
                continue;
            }
            let pr_id_str: String = r.get(0);
            let pr_origin: String = r.get(2);
            let pr_msg: String = r.get(3);
            let studio_ctx_raw: Option<String> = r.get(6);
            let studio_ctx: Option<StudioWakeContext> = studio_ctx_raw
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| serde_json::from_str(s).ok());

            let mut is_descendant = false;
            if let (Some(tid), Some(anc_seq), Some(ctx)) = (thread_id, thread_post_seq, &studio_ctx)
                && ctx.thread_id == tid
            {
                let mut cur = ctx.in_reply_to;
                let mut steps = 0usize;
                while let Some(p_seq) = cur
                    && steps < MAX_REPLY_ANCESTOR_WALK
                {
                    if p_seq == anc_seq {
                        is_descendant = true;
                        break;
                    }
                    let next: Option<Option<i64>> = sqlx::query_scalar(
                        "SELECT in_reply_to FROM studio_thread_posts WHERE thread_id = $1 AND seq = $2",
                    )
                    .bind(tid)
                    .bind(p_seq)
                    .fetch_optional(&mut *tx)
                    .await?;
                    cur = match next {
                        Some(Some(n)) if n < p_seq => Some(n),
                        _ => None,
                    };
                    steps += 1;
                }
            }

            if !is_descendant
                && let Some(env) = self.load_envelope_tx(tx, &pr_origin, &pr_msg).await?
            {
                let mut queue: VecDeque<String> = VecDeque::new();
                if let Some(ref ir) = env.in_reply_to {
                    queue.push_back(ir.clone());
                }
                for rf in env.references.iter().rev() {
                    if env.in_reply_to.as_deref() != Some(rf.as_str()) {
                        queue.push_back(rf.clone());
                    }
                }
                let mut visited = HashSet::from([pr_msg.clone()]);
                let mut walked = 0usize;
                while let Some(mid) = queue.pop_front()
                    && walked < MAX_REPLY_ANCESTOR_WALK
                {
                    if mid == message_id {
                        is_descendant = true;
                        break;
                    }
                    if !visited.insert(mid.clone()) {
                        continue;
                    }
                    walked += 1;
                    if let Some(p_env) = self
                        .load_envelope_for_conversation_message_tx(tx, target_conv, &mid)
                        .await?
                    {
                        if let Some(ref ir) = p_env.in_reply_to
                            && !visited.contains(ir)
                        {
                            queue.push_back(ir.clone());
                        }
                        for rf in p_env.references.iter().rev() {
                            if !visited.contains(rf) {
                                queue.push_back(rf.clone());
                            }
                        }
                    }
                }
            }

            if !is_descendant {
                continue;
            }

            let delivery_seq: i64 = r.get(1);
            let rev: i64 = r.get(7);
            let auth_hash: String = r.get(8);
            let recip_hash: String = r.get(9);
            let att_hash: String = r.get(10);
            let expires_at: Option<i64> = r.get(11);

            sqlx::query(
                "UPDATE fed_pending_requests
                 SET status = 'held', updated_at = $2
                 WHERE id = $1 AND status = 'waiting'",
            )
            .bind(&pr_id_str)
            .bind(dt_to_ms(now))
            .execute(&mut *tx)
            .await?;

            let new_hold_id = Uuid::new_v4().to_string();
            let tid_opt = studio_ctx.as_ref().map(|c| c.thread_id.clone());
            let tseq_opt = studio_ctx.as_ref().map(|c| c.post_seq);
            sqlx::query(
                "INSERT INTO fed_holds
                    (id, site_id, direction, origin_site, message_id, delivery_seq,
                     pending_request_id, target_address, revision, authorized_content_hash,
                     recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                     expires_at, reason, status, created_at)
                 VALUES ($1, $2, 'inbound', $3, $4, $5, $6, $7, $8, $9, $10, $11, 0, $12, $13, $14,
                         'Ancestor correspondence in reply chain awaits approval', 'pending', $15)",
            )
            .bind(&new_hold_id)
            .bind(self.site_id())
            .bind(&pr_origin)
            .bind(&pr_msg)
            .bind(delivery_seq)
            .bind(&pr_id_str)
            .bind(pr_conv.as_canonical())
            .bind(rev)
            .bind(&auth_hash)
            .bind(&recip_hash)
            .bind(&att_hash)
            .bind(tid_opt.as_deref())
            .bind(tseq_opt)
            .bind(expires_at)
            .bind(dt_to_ms(now))
            .execute(&mut *tx)
            .await?;

            sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                .bind(delivery_seq)
                .bind(&new_hold_id)
                .execute(&mut *tx)
                .await?;

            let pr_uuid = parse_uuid(&pr_id_str)?;
            let _ = self
                .sync_origin_delivery_and_optional_peer_receipt_tx(
                    tx,
                    pr_uuid,
                    pr_origin != self.site_id(),
                    None,
                    now,
                )
                .await?;
            let _ = origin_site;
        }
        Ok(())
    }

    /// Place a manual inbound hold on a waiting `PendingRequest` OR passive `MailboxDelivery` (§4.2).
    pub async fn place_manual_hold(
        &self,
        actor: &Actor,
        request_id: Option<Uuid>,
        delivery_seq: Option<i64>,
        reason: &str,
    ) -> FedResult<HoldRecord> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may place a hold".into(),
            ));
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut tx = self.db.begin_write().await?;

        let hold = match (request_id, delivery_seq) {
            (Some(req_id), _) => {
                let req_id_str = req_id.to_string();
                let pre = sqlx::query(
                    "SELECT target_address, conversation_address FROM fed_pending_requests
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&req_id_str)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| {
                    FedError::NotFound(format!("Pending request {req_id} not found"))
                })?;
                let eff_str: Option<String> = pre.get(1);
                let target_str: String = pre.get(0);
                let conv_addr = Address::from_str(&eff_str.unwrap_or(target_str))?;

                self.materialize_expired_state_tx(&mut *tx, ExpiryScope::Conversation(conv_addr.clone()), now)
                    .await?;

                let row = sqlx::query(
                    "SELECT status, origin_site, message_id, delivery_seq, target_address,
                            conversation_address, current_revision, authorized_content_hash,
                            recipients_hash, effective_attachments_hash, local_studio_ctx, expires_at
                     FROM fed_pending_requests
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&req_id_str)
                .fetch_one(&mut *tx)
                .await?;

                let status: String = row.get(0);
                if !matches!(status.as_str(), "waiting" | "held") {
                    return Err(FedError::conflict(format!(
                        "Cannot place hold on request in status '{status}'"
                    )));
                }
                let origin_site: String = row.get(1);
                let message_id: String = row.get(2);
                let del_seq: i64 = row.get(3);
                let conv_str: Option<String> = row.get(5);
                let tgt_str: String = row.get(4);
                let target_conv = Address::from_str(&conv_str.unwrap_or(tgt_str))?;
                let revision = (row.get::<i64, _>(6).max(1)) as u64;
                let auth_hash: String = row.get(7);
                let recip_hash: String = row.get(8);
                let att_hash: String = row.get(9);
                let studio_ctx: Option<StudioWakeContext> = row
                    .get::<Option<String>, _>(10)
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok());
                let expires_at_ms: Option<i64> = row.get(11);

                let candidate_hold = HoldRecord {
                    id: Uuid::new_v4(),
                    direction: "inbound".into(),
                    origin_site: origin_site.clone(),
                    message_id: message_id.clone(),
                    origin_delivery_id: None,
                    delivery_seq: Some(del_seq),
                    pending_request_id: Some(req_id),
                    target_address: target_conv.clone(),
                    revision,
                    content_hash: auth_hash.clone(),
                    recipients_hash: recip_hash.clone(),
                    attachments_hash: att_hash.clone(),
                    manual_hold: true,
                    thread_id: studio_ctx.as_ref().map(|c| c.thread_id.clone()),
                    thread_post_seq: studio_ctx.as_ref().map(|c| c.post_seq),
                    parent_hold_id: None,
                    expires_at: expires_at_ms.map(ms_to_dt),
                    reason: reason.to_owned(),
                    status: "pending".into(),
                    decided_by: None,
                    decided_at: None,
                    created_at: now,
                };
                if !self
                    .is_authorized_for_loaded_hold_tx(&mut *tx, actor, &candidate_hold)
                    .await?
                {
                    return Err(FedError::Forbidden(
                        "Not authorized to place a manual hold on this target".into(),
                    ));
                }

                // Invalidate any prior open hold and rebind StudioHoldMeta.
                let old_hold_ids: Vec<String> = sqlx::query_scalar(
                    "SELECT id FROM fed_holds
                     WHERE site_id = $1 AND pending_request_id = $2 AND status IN ('pending', 'released')",
                )
                .bind(self.site_id())
                .bind(&req_id_str)
                .fetch_all(&mut *tx)
                .await?;
                self.invalidate_open_holds_tx(&mut *tx, req_id, now).await?;

                sqlx::query(
                    "UPDATE fed_pending_requests SET status = 'held', updated_at = $2 WHERE id = $1",
                )
                .bind(&req_id_str)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                let hold_id_str = candidate_hold.id.to_string();
                sqlx::query(
                    "INSERT INTO fed_holds
                        (id, site_id, direction, origin_site, message_id, delivery_seq,
                         pending_request_id, target_address, revision, authorized_content_hash,
                         recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                         expires_at, reason, status, created_at)
                     VALUES ($1, $2, 'inbound', $3, $4, $5, $6, $7, $8, $9, $10, $11, 1, $12, $13, $14, $15, 'pending', $16)",
                )
                .bind(&hold_id_str)
                .bind(self.site_id())
                .bind(&origin_site)
                .bind(&message_id)
                .bind(del_seq)
                .bind(&req_id_str)
                .bind(target_conv.as_canonical())
                .bind(revision as i64)
                .bind(&auth_hash)
                .bind(&recip_hash)
                .bind(&att_hash)
                .bind(candidate_hold.thread_id.as_deref())
                .bind(candidate_hold.thread_post_seq)
                .bind(expires_at_ms)
                .bind(reason)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                    .bind(del_seq)
                    .bind(&hold_id_str)
                    .execute(&mut *tx)
                    .await?;

                for old_hid in old_hold_ids {
                    sqlx::query("UPDATE studio_hold_meta SET hold_id = $2 WHERE hold_id = $1")
                        .bind(&old_hid)
                        .bind(&hold_id_str)
                        .execute(&mut *tx)
                        .await?;
                }

                self.cascade_causal_hold_to_waiting_descendants_tx(
                    &mut *tx,
                    &origin_site,
                    &message_id,
                    candidate_hold.thread_id.as_deref(),
                    candidate_hold.thread_post_seq,
                    &target_conv,
                    now,
                )
                .await?;

                let _ = self
                    .sync_origin_delivery_and_optional_peer_receipt_tx(
                        &mut *tx,
                        req_id,
                        origin_site != self.site_id(),
                        None,
                        now,
                    )
                    .await?;

                candidate_hold
            }
            (None, Some(del_seq)) => {
                let d_row = sqlx::query(
                    "SELECT origin_site, message_id, local_recipient, bound_child_address,
                            content_hash, included_in_turn_id, retracted, expires_at,
                            pending_request_id, hold_id
                     FROM fed_mailbox_deliveries
                     WHERE site_id = $1 AND seq = $2",
                )
                .bind(self.site_id())
                .bind(del_seq)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| {
                    FedError::NotFound(format!("Mailbox delivery {del_seq} not found"))
                })?;

                let included: Option<String> = d_row.get(5);
                let retracted = d_row.get::<i64, _>(6) != 0;
                let expires_at_ms: Option<i64> = d_row.get(7);
                if included.is_some() || retracted {
                    return Err(FedError::conflict(
                        "Cannot place manual hold on already consumed or retracted delivery",
                    ));
                }
                if expires_at_ms.is_some_and(|exp| exp <= now_ms) {
                    return Err(FedError::conflict(
                        "Cannot place manual hold on expired delivery",
                    ));
                }
                if let Some(pr_str) = d_row.get::<Option<String>, _>(8) {
                    let pr_uuid = parse_uuid(&pr_str)?;
                    drop(tx);
                    return Box::pin(self.place_manual_hold(actor, Some(pr_uuid), None, reason))
                        .await;
                }

                let origin_site: String = d_row.get(0);
                let message_id: String = d_row.get(1);
                let local_recip: String = d_row.get(2);
                let bound_child: Option<String> = d_row.get(3);
                let content_hash: String = d_row.get(4);
                let old_hold_id: Option<String> = d_row.get(9);
                let target_conv = Address::from_str(&bound_child.unwrap_or(local_recip))?;

                let (recip_hash, att_hash) = if let Some(env) =
                    self.load_envelope_tx(&mut *tx, &origin_site, &message_id).await?
                {
                    (
                        crate::federation::crypto::recipients_hash(&env.to, &env.cc)
                            .map_err(FedError::Internal)?,
                        crate::federation::crypto::attachments_hash(&env.attachments)
                            .map_err(FedError::Internal)?,
                    )
                } else {
                    (sha256_hex(b"{}"), sha256_hex(b"[]"))
                };

                let candidate_hold = HoldRecord {
                    id: Uuid::new_v4(),
                    direction: "inbound".into(),
                    origin_site: origin_site.clone(),
                    message_id: message_id.clone(),
                    origin_delivery_id: None,
                    delivery_seq: Some(del_seq),
                    pending_request_id: None,
                    target_address: target_conv.clone(),
                    revision: 1,
                    content_hash: content_hash.clone(),
                    recipients_hash: recip_hash.clone(),
                    attachments_hash: att_hash.clone(),
                    manual_hold: true,
                    thread_id: None,
                    thread_post_seq: None,
                    parent_hold_id: None,
                    expires_at: expires_at_ms.map(ms_to_dt),
                    reason: reason.to_owned(),
                    status: "pending".into(),
                    decided_by: None,
                    decided_at: None,
                    created_at: now,
                };
                if !self
                    .is_authorized_for_loaded_hold_tx(&mut *tx, actor, &candidate_hold)
                    .await?
                {
                    return Err(FedError::Forbidden(
                        "Not authorized to place a manual hold on this passive delivery".into(),
                    ));
                }

                if let Some(ref old_hid) = old_hold_id {
                    sqlx::query(
                        "UPDATE fed_holds SET status = 'invalidated', decided_at = $2
                         WHERE site_id = $1 AND id = $3 AND status IN ('pending', 'released')",
                    )
                    .bind(self.site_id())
                    .bind(now_ms)
                    .bind(old_hid)
                    .execute(&mut *tx)
                    .await?;
                }

                let hold_id_str = candidate_hold.id.to_string();
                sqlx::query(
                    "INSERT INTO fed_holds
                        (id, site_id, direction, origin_site, message_id, delivery_seq,
                         pending_request_id, target_address, revision, authorized_content_hash,
                         recipients_hash, attachments_hash, manual_hold, expires_at, reason, status, created_at)
                     VALUES ($1, $2, 'inbound', $3, $4, $5, NULL, $6, 1, $7, $8, $9, 1, $10, $11, 'pending', $12)",
                )
                .bind(&hold_id_str)
                .bind(self.site_id())
                .bind(&origin_site)
                .bind(&message_id)
                .bind(del_seq)
                .bind(target_conv.as_canonical())
                .bind(&content_hash)
                .bind(&recip_hash)
                .bind(&att_hash)
                .bind(expires_at_ms)
                .bind(reason)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                    .bind(del_seq)
                    .bind(&hold_id_str)
                    .execute(&mut *tx)
                    .await?;

                if let Some(ref old_hid) = old_hold_id {
                    sqlx::query("UPDATE studio_hold_meta SET hold_id = $2 WHERE hold_id = $1")
                        .bind(old_hid)
                        .bind(&hold_id_str)
                        .execute(&mut *tx)
                        .await?;
                }

                self.cascade_causal_hold_to_waiting_descendants_tx(
                    &mut *tx,
                    &origin_site,
                    &message_id,
                    None,
                    None,
                    &target_conv,
                    now,
                )
                .await?;

                candidate_hold
            }
            (None, None) => {
                return Err(FedError::BadRequest(
                    "Either request_id or delivery_seq is required to place a hold".into(),
                ));
            }
        };

        tx.commit().await?;
        self.notify_outbox();
        self.refresh_deadline_timer();
        Ok(hold)
    }

    /// Backwards-compatible alias for placing a manual hold on a waiting request.
    pub async fn hold_waiting_request(
        &self,
        human: &Actor,
        request_id: Uuid,
        reason: &str,
    ) -> FedResult<HoldRecord> {
        self.place_manual_hold(human, Some(request_id), None, reason)
            .await
    }

    /// List holds owned by this site visible to `actor` (admins see all; others see holds they can approve).
    pub async fn list_holds(
        &self,
        actor: &Actor,
        status_filter: Option<&str>,
    ) -> FedResult<Vec<HoldRecord>> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may list holds".into(),
            ));
        }
        let mut conn = self.db.pool().acquire().await?;
        let rows = if let Some(status) = status_filter {
            sqlx::query(
                "SELECT id, direction, origin_site, message_id, origin_delivery_id, delivery_seq,
                        pending_request_id, target_address, revision, authorized_content_hash,
                        recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                        parent_hold_id, expires_at, reason, status, decided_by, decided_at, created_at
                 FROM fed_holds
                 WHERE site_id = $1 AND status = $2
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(status)
            .fetch_all(&mut *conn)
            .await?
        } else {
            sqlx::query(
                "SELECT id, direction, origin_site, message_id, origin_delivery_id, delivery_seq,
                        pending_request_id, target_address, revision, authorized_content_hash,
                        recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                        parent_hold_id, expires_at, reason, status, decided_by, decided_at, created_at
                 FROM fed_holds
                 WHERE site_id = $1
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .fetch_all(&mut *conn)
            .await?
        };
        let is_admin = self.is_site_admin_tx(&mut *conn, actor).await?;
        let mut holds = Vec::new();
        for row in rows {
            let rec = hold_record_from_row(&row)?;
            if is_admin
                || self
                    .is_authorized_for_loaded_hold_tx(&mut *conn, actor, &rec)
                    .await?
            {
                holds.push(rec);
            }
        }
        Ok(holds)
    }

    async fn verify_hold_bindings_tx(
        &self,
        tx: &mut SqliteConnection,
        hold: &HoldRecord,
        expected: &HoldHashBinding,
    ) -> FedResult<bool> {
        if hold.status != "pending" {
            return Ok(false);
        }
        if expected.revision != hold.revision
            || expected.content_hash != hold.content_hash
            || expected.recipients_hash != hold.recipients_hash
            || expected.attachments_hash != hold.attachments_hash
        {
            return Ok(false);
        }
        if let Some(pr_id) = hold.pending_request_id {
            let pr = sqlx::query(
                "SELECT current_revision, authorized_content_hash, recipients_hash,
                        effective_attachments_hash, status
                 FROM fed_pending_requests WHERE id = $1",
            )
            .bind(pr_id.to_string())
            .fetch_optional(&mut *tx)
            .await?;
            let Some(pr) = pr else {
                return Ok(false);
            };
            let pr_rev = (pr.get::<i64, _>(0).max(0)) as u64;
            let pr_hash: String = pr.get(1);
            let pr_recip: String = pr.get(2);
            let pr_att: String = pr.get(3);
            let pr_status: String = pr.get(4);
            if pr_status != "held"
                || pr_rev != expected.revision
                || pr_hash != expected.content_hash
                || pr_recip != expected.recipients_hash
                || pr_att != expected.attachments_hash
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Submit an authenticated human decision on a hold (§4.2):
    /// - Verifies `authorized_content_hash`, revision, recipients_hash, attachments_hash.
    /// - Enforces `is_authorized_hold_approver`.
    /// - Warns with `409 Conflict` (`AncestorHoldWarningDetails`) on `unapproved_ancestor_holds`
    ///   or `rejected_ancestor_holds` unless confirmed with matching `HoldHashBinding`s.
    /// - Atomically approves causal ancestors oldest-first, sets `gate_approved = true`,
    ///   resets Studio `hop_depth = 0`, applies standing share policy, and calls `admit_next_turn_tx`.
    pub async fn decide_hold(
        &self,
        human: &Actor,
        hold_id: Uuid,
        decision: HoldDecisionRequest,
    ) -> FedResult<HoldDecisionResponse> {
        if !human.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may decide a hold".into(),
            ));
        }
        if let Some(ref gp) = decision.grant_policy
            && !is_valid_share_policy(gp.trim())
        {
            return Err(FedError::BadRequest(format!(
                "Invalid grant_policy '{gp}'"
            )));
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let hold_id_str = hold_id.to_string();

        // Prefetch small inline attachments before opening SQLite write lock on outbound release.
        let mut prefetched_inline: HashMap<String, Vec<u8>> = HashMap::new();
        if decision.action == HoldDecisionAction::Release
            && let Some(env_row) = sqlx::query(
                "SELECT e.envelope_json
                 FROM fed_holds h
                 JOIN fed_envelopes e
                   ON e.site_id = h.site_id AND e.origin_site = h.site_id AND e.message_id = h.message_id
                 WHERE h.site_id = $1 AND h.id = $2 AND h.direction = 'outbound'",
            )
            .bind(self.site_id())
            .bind(&hold_id_str)
            .fetch_optional(self.db.pool())
            .await?
        {
            let env_json = parse_json(env_row.get::<&str, _>(0))?;
            if let Ok(envelope) = serde_json::from_value::<Envelope>(env_json) {
                for att in &envelope.attachments {
                    if att.size_bytes <= INLINE_ATTACHMENT_THRESHOLD_BYTES
                        && let Some((_, bytes)) = self.get_blob(&att.sha256).await?
                    {
                        prefetched_inline.insert(att.sha256.clone(), bytes);
                    }
                }
            }
        }

        let mut tx = self.db.begin_write().await?;

        let pre_hold = self
            .load_hold_record_tx(&mut *tx, &hold_id_str)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Hold {hold_id} not found")))?;
        let target_conv = self
            .effective_hold_conversation_tx(&mut *tx, &pre_hold)
            .await?;

        self.materialize_expired_state_tx(
            &mut *tx,
            ExpiryScope::Conversation(target_conv.clone()),
            now,
        )
        .await?;

        let mut target_hold = self
            .load_hold_record_tx(&mut *tx, &hold_id_str)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Hold {hold_id} not found")))?;

        let target_binding = HoldHashBinding {
            hold_id,
            revision: decision.revision,
            content_hash: decision.content_hash.clone(),
            recipients_hash: decision.recipients_hash.clone(),
            attachments_hash: decision.attachments_hash.clone(),
        };
        if !self
            .verify_hold_bindings_tx(&mut *tx, &target_hold, &target_binding)
            .await?
        {
            return Err(FedError::conflict(
                "Hold is not pending or hash/revision binding mismatch",
            ));
        }

        if !self
            .is_authorized_for_loaded_hold_tx(&mut *tx, human, &target_hold)
            .await?
        {
            return Err(FedError::Forbidden(format!(
                "Actor {} is not an authorized approver for hold {}",
                human.address, hold_id
            )));
        }

        let decider = human.address.as_canonical();

        if decision.action == HoldDecisionAction::Reject {
            sqlx::query(
                "UPDATE fed_holds
                 SET status = 'rejected', decided_by = $2, decided_at = $3
                 WHERE id = $1",
            )
            .bind(&hold_id_str)
            .bind(&decider)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            target_hold.status = "rejected".into();
            target_hold.decided_by = Some(decider.clone());
            target_hold.decided_at = Some(now);

            let mut pushed_receipt = false;
            if target_hold.direction == "inbound" {
                if let Some(pr_id) = target_hold.pending_request_id {
                    let pr_row = sqlx::query(
                        "SELECT origin_site, message_id FROM fed_pending_requests WHERE id = $1",
                    )
                    .bind(pr_id.to_string())
                    .fetch_optional(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE fed_pending_requests SET status = 'rejected', updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(pr_id.to_string())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let _ = self
                        .finalize_pre_admission_thread_run_tx(
                            &mut *tx,
                            pr_id,
                            "cancelled",
                            "Rejected at Mail Gate",
                            now,
                        )
                        .await?;
                    if let Some(r) = pr_row {
                        let pr_origin: String = r.get(0);
                        let pr_msg: String = r.get(1);
                        let _ = self
                            .retract_unconsumed_cc_deliveries_tx(&mut *tx, &pr_origin, &pr_msg, now)
                            .await?;
                        pushed_receipt = self
                            .sync_origin_delivery_and_optional_peer_receipt_tx(
                                &mut *tx,
                                pr_id,
                                pr_origin != self.site_id(),
                                None,
                                now,
                            )
                            .await?;
                    }
                }
                let _ = self
                    .advance_contiguous_mailbox_cursor_tx(&mut *tx, &target_conv, now)
                    .await?;
            } else if let Some(del_id) = target_hold.origin_delivery_id {
                sqlx::query(
                    "UPDATE fed_origin_deliveries
                     SET status = 'rejected', last_error = 'Rejected by human gate', updated_at = $2
                     WHERE id = $1",
                )
                .bind(del_id.to_string())
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }

            self.append_approval_history_tx(
                &mut *tx,
                &target_hold,
                &target_conv,
                "rejected",
                None,
                human,
                now,
            )
            .await?;

            tx.commit().await?;
            if pushed_receipt {
                self.notify_outbox();
            }
            self.refresh_deadline_timer();
            return Ok(HoldDecisionResponse {
                hold: target_hold,
                hold_id,
                status: "rejected".into(),
                released_hold_ids: Vec::new(),
                admitted_turn_id: None,
                dispatched_remote: false,
            });
        }

        // Release: validate grant_policy upfront BEFORE mutating any holds.
        let grant_policy = decision
            .grant_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut share_grantee: Option<Address> = None;
        if let Some(ref gp) = grant_policy
            && gp != "always_ask"
        {
            if target_hold.direction != "inbound" {
                return Err(FedError::Forbidden(
                    "Standing share grants apply strictly to inbound holds".into(),
                ));
            }
            let grantee = self
                .resolve_hold_grantee_tx(&mut *tx, &target_hold)
                .await?
                .ok_or_else(|| {
                    FedError::Forbidden("Cannot determine grantee for standing share".into())
                })?;
            if grantee.site != self.site_id() {
                return Err(FedError::Forbidden(format!(
                    "Cross-site standing share forbidden for remote grantee {}",
                    grantee
                )));
            }
            if !self
                .is_creator_or_owner_or_admin_tx(&mut *tx, &human.address, &target_conv)
                .await?
            {
                return Err(FedError::Forbidden(format!(
                    "Actor {} must be creator, worker owner, or site admin to grant standing share",
                    human.address
                )));
            }
            share_grantee = Some(grantee);
        }

        // Outbound holds release independently.
        if target_hold.direction == "outbound" {
            sqlx::query(
                "UPDATE fed_holds
                 SET status = 'released', decided_by = $2, decided_at = $3
                 WHERE id = $1",
            )
            .bind(&hold_id_str)
            .bind(&decider)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            target_hold.status = "released".into();
            target_hold.decided_by = Some(decider.clone());
            target_hold.decided_at = Some(now);

            let (admitted_turn_id, dispatched_remote) = self
                .dispatch_released_outbound_delivery_tx(
                    &mut *tx,
                    &target_hold,
                    &prefetched_inline,
                    human,
                    now,
                )
                .await?;
            self.append_approval_history_tx(
                &mut *tx,
                &target_hold,
                &target_conv,
                "approved",
                None,
                human,
                now,
            )
            .await?;

            tx.commit().await?;
            if dispatched_remote {
                self.notify_outbox();
            }
            if admitted_turn_id.is_some() {
                self.notify_turn_queued_for_agent(&target_conv).await;
            }
            self.refresh_deadline_timer();
            return Ok(HoldDecisionResponse {
                hold: target_hold,
                hold_id,
                status: "released".into(),
                released_hold_ids: vec![hold_id],
                admitted_turn_id,
                dispatched_remote,
            });
        }

        // Inbound release: verify causal reply-chain & lazy unseen Studio context holds.
        let (ancestors, rejected_ancestors) = self
            .collect_causal_ancestors_tx(&mut *tx, &target_hold, now)
            .await?;

        if !ancestors.is_empty() && !decision.confirm_ancestor_approval {
            let summaries = self.summarize_holds_tx(&mut *tx, &ancestors).await?;
            let details = AncestorHoldWarningDetails {
                code: "unapproved_ancestor_holds".into(),
                requires_confirmation: true,
                target_hold_id: hold_id,
                conversation_address: target_conv,
                ancestor_holds: summaries,
            };
            // Persist any newly materialized lazy context holds (and expired state)
            // before returning 409 so their hold_ids remain stable when the caller confirms.
            tx.commit().await?;
            self.refresh_deadline_timer();
            return Err(FedError::conflict_with_details(
                "Unapproved causal ancestor holds require confirmation before releasing",
                serde_json::to_value(details).map_err(anyhow::Error::from)?,
            ));
        }

        if !rejected_ancestors.is_empty() && !decision.confirm_rejected_ancestors {
            let summaries = self
                .summarize_holds_tx(&mut *tx, &rejected_ancestors)
                .await?;
            let details = AncestorHoldWarningDetails {
                code: "rejected_ancestor_holds".into(),
                requires_confirmation: true,
                target_hold_id: hold_id,
                conversation_address: target_conv,
                ancestor_holds: summaries,
            };
            tx.commit().await?;
            self.refresh_deadline_timer();
            return Err(FedError::conflict_with_details(
                "Rejected or invalidated causal ancestor holds require confirmation before releasing",
                serde_json::to_value(details).map_err(anyhow::Error::from)?,
            ));
        }

        if !ancestors.is_empty() {
            if decision.confirmed_ancestor_holds.len() != ancestors.len() {
                tx.commit().await?;
                self.refresh_deadline_timer();
                return Err(FedError::conflict(
                    "Confirmed ancestor hold list is stale or incomplete",
                ));
            }
            for (anc, binding) in ancestors.iter().zip(decision.confirmed_ancestor_holds.iter()) {
                if anc.id != binding.hold_id
                    || !self.verify_hold_bindings_tx(&mut *tx, anc, binding).await?
                {
                    tx.commit().await?;
                    self.refresh_deadline_timer();
                    return Err(FedError::conflict(
                        "Ancestor hold changed while awaiting confirmation",
                    ));
                }
                if !self
                    .is_authorized_for_loaded_hold_tx(&mut *tx, human, anc)
                    .await?
                {
                    tx.commit().await?;
                    self.refresh_deadline_timer();
                    return Err(FedError::Forbidden(format!(
                        "Actor {} lacks approval permission for ancestor hold {}",
                        human.address, anc.id
                    )));
                }
            }
        }

        // Atomic causal release: inbound ancestors oldest-first, then target_hold.
        let mut batch = ancestors;
        batch.push(target_hold.clone());
        let mut released_ids: Vec<Uuid> = Vec::with_capacity(batch.len());
        let mut any_receipt_pushed = false;

        for mut h in batch {
            sqlx::query(
                "UPDATE fed_holds
                 SET status = 'released', decided_by = $2, decided_at = $3
                 WHERE id = $1",
            )
            .bind(h.id.to_string())
            .bind(&decider)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            h.status = "released".into();
            h.decided_by = Some(decider.clone());
            h.decided_at = Some(now);

            if let Some(pr_id) = h.pending_request_id {
                let pr_id_str = pr_id.to_string();
                let pr_row = sqlx::query(
                    "SELECT origin_site, permission_auth, local_studio_ctx
                     FROM fed_pending_requests WHERE id = $1",
                )
                .bind(&pr_id_str)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(pr_r) = pr_row {
                    let pr_origin: String = pr_r.get(0);
                    let mut perm_auth_val = parse_json(pr_r.get::<&str, _>(1))?;
                    if let Some(obj) = perm_auth_val.as_object_mut() {
                        obj.insert("gate_approved".to_owned(), json!(true));
                    }
                    let perm_auth_str = to_json(&perm_auth_val)?;

                    let updated_ctx_str: Option<String> =
                        if let Some(raw_ctx) = pr_r.get::<Option<String>, _>(2)
                            && !raw_ctx.trim().is_empty()
                        {
                            let mut ctx_val = parse_json(&raw_ctx)?;
                            if let Some(obj) = ctx_val.as_object_mut() {
                                obj.insert("hop_depth".to_owned(), json!(0));
                            }
                            Some(to_json(&ctx_val)?)
                        } else {
                            None
                        };

                    sqlx::query(
                        "UPDATE fed_pending_requests
                         SET status = 'waiting',
                             permission_auth = $2,
                             local_studio_ctx = COALESCE($3, local_studio_ctx),
                             updated_at = $4
                         WHERE id = $1 AND status = 'held'",
                    )
                    .bind(&pr_id_str)
                    .bind(&perm_auth_str)
                    .bind(updated_ctx_str.as_deref())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;

                    sqlx::query(
                        "UPDATE studio_thread_runs
                         SET hop_depth = 0, stream_preview = NULL
                         WHERE pending_request_id = $1 AND status = 'running'",
                    )
                    .bind(&pr_id_str)
                    .execute(&mut *tx)
                    .await?;

                    if self
                        .sync_origin_delivery_and_optional_peer_receipt_tx(
                            &mut *tx,
                            pr_id,
                            pr_origin != self.site_id(),
                            None,
                            now,
                        )
                        .await?
                    {
                        any_receipt_pushed = true;
                    }
                }
            }

            let applied_pol = if h.id == hold_id {
                grant_policy.as_deref()
            } else {
                None
            };
            self.append_approval_history_tx(
                &mut *tx,
                &h,
                &target_conv,
                "approved",
                applied_pol,
                human,
                now,
            )
            .await?;

            let is_slot_hold =
                crate::federation::account_pool::parse_slot_resource_address(&target_conv)
                    .is_some();
            if let Some(pol) = applied_pol {
                let grantee = match &share_grantee {
                    Some(g) => Some(g.clone()),
                    None => self.resolve_hold_grantee_tx(&mut *tx, &h).await?,
                };
                if let Some(g) = grantee
                    && g.site == self.site_id()
                {
                    if is_slot_hold && pol == "always_ask" {
                        // "Approve Once" on a standalone slot borrow hold grants a short 1-hour lease
                        // so the borrower can immediately spawn without hitting the CHECK constraint.
                        if !self
                            .has_active_slot_share_tx(&mut *tx, &target_conv, &g, now)
                            .await?
                        {
                            let once_exp = (now + chrono::Duration::hours(1)).to_rfc3339();
                            let now_iso = now.to_rfc3339();
                            sqlx::query(
                                "INSERT INTO fed_resource_shares
                                    (id, site_id, resource_address, grantor_address, grantee_address,
                                     policy, expires_at, last_requested_at, request_count, created_at, updated_at)
                                 VALUES ($1, $2, $3, $4, $5, '1d', $6, NULL, 1, $7, $7)
                                 ON CONFLICT (site_id, resource_address, grantor_address, grantee_address) DO UPDATE SET
                                    policy = '1d',
                                    expires_at = excluded.expires_at,
                                    updated_at = excluded.updated_at",
                            )
                            .bind(Uuid::new_v4().to_string())
                            .bind(self.site_id())
                            .bind(target_conv.as_canonical())
                            .bind(human.address.as_canonical())
                            .bind(g.as_canonical())
                            .bind(&once_exp)
                            .bind(&now_iso)
                            .execute(&mut *tx)
                            .await?;
                        }
                    } else if is_slot_hold {
                        let _ = self
                            .set_resource_share_policy_tx(
                                &mut *tx,
                                human,
                                &target_conv,
                                &g,
                                pol,
                                now,
                            )
                            .await?;
                    } else {
                        // Agent hold: if bound to a slot and human is slot owner/admin, grant share on slot too.
                        let mut granted_slot = false;
                        if let Some(agent_id) = target_conv.discriminator_id()
                            && let Some(slot_id) = sqlx::query_scalar::<_, String>(
                                "SELECT account_slot_id FROM studio_agents WHERE site_id = $1 AND agent_id = $2",
                            )
                            .bind(self.site_id())
                            .bind(agent_id)
                            .fetch_optional(&mut *tx)
                            .await?
                            && !slot_id.trim().is_empty()
                            && let Ok(slot_res) =
                                crate::federation::account_pool::slot_resource_address(
                                    slot_id.trim(),
                                    self.site_id(),
                                )
                            && (self.is_site_admin_tx(&mut *tx, human).await?
                                || self
                                    .resolve_slot_local_authority_tx(
                                        &mut *tx,
                                        slot_id.trim(),
                                        self.site_id(),
                                    )
                                    .await?
                                    .is_some_and(|auth| same_account_id(&auth, &human.address)))
                        {
                            let _ = self
                                .set_resource_share_policy_tx(
                                    &mut *tx, human, &slot_res, &g, pol, now,
                                )
                                .await?;
                            granted_slot = true;
                        }
                        if self
                            .set_resource_share_policy_tx(
                                &mut *tx,
                                human,
                                &target_conv,
                                &g,
                                pol,
                                now,
                            )
                            .await
                            .is_err()
                            && !granted_slot
                        {
                            return Err(FedError::Forbidden(format!(
                                "Actor {} is not an authorized owner of resource {}",
                                human.address, target_conv
                            )));
                        }
                    }
                }
            } else if is_slot_hold && h.id == hold_id {
                // No grant_policy specified ("Approve Once") on a standalone slot borrow hold:
                // grant a short 1-hour borrow lease if the grantee does not already have one.
                if let Some(g) = self.resolve_hold_grantee_tx(&mut *tx, &h).await?
                    && g.site == self.site_id()
                    && !self
                        .has_active_slot_share_tx(&mut *tx, &target_conv, &g, now)
                        .await?
                {
                    let once_exp = (now + chrono::Duration::hours(1)).to_rfc3339();
                    let now_iso = now.to_rfc3339();
                    sqlx::query(
                        "INSERT INTO fed_resource_shares
                            (id, site_id, resource_address, grantor_address, grantee_address,
                             policy, expires_at, last_requested_at, request_count, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, '1d', $6, NULL, 1, $7, $7)
                         ON CONFLICT (site_id, resource_address, grantor_address, grantee_address) DO UPDATE SET
                            policy = '1d',
                            expires_at = excluded.expires_at,
                            updated_at = excluded.updated_at",
                    )
                    .bind(Uuid::new_v4().to_string())
                    .bind(self.site_id())
                    .bind(target_conv.as_canonical())
                    .bind(human.address.as_canonical())
                    .bind(g.as_canonical())
                    .bind(&once_exp)
                    .bind(&now_iso)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            if h.id == hold_id {
                target_hold = h.clone();
            }
            released_ids.push(h.id);
        }

        let is_slot_hold =
            crate::federation::account_pool::parse_slot_resource_address(&target_conv).is_some();
        let mut admit_effects = crate::federation::worker_api::PostCommitEffects::default();
        let admitted_turn_id: Option<Uuid> = if is_slot_hold {
            None
        } else {
            self.admit_next_turn_with_effects_tx(&mut *tx, &target_conv, now, &mut admit_effects)
                .await?
        };

        tx.commit().await?;
        admit_effects.apply(self);
        if is_slot_hold {
            self.publish_studio_event("worker_accounts_updated", None, None, &json!({}));
        }
        if any_receipt_pushed {
            self.notify_outbox();
        }
        if admitted_turn_id.is_some() {
            self.notify_turn_queued();
        }
        self.refresh_deadline_timer();

        Ok(HoldDecisionResponse {
            hold: target_hold,
            hold_id,
            status: "released".into(),
            released_hold_ids: released_ids,
            admitted_turn_id,
            dispatched_remote: any_receipt_pushed,
        })
    }

    async fn is_creator_or_owner_or_admin_tx(
        &self,
        conn: &mut SqliteConnection,
        actor_addr: &Address,
        target_conv: &Address,
    ) -> FedResult<bool> {
        if let Some((slot_id, origin_site)) =
            crate::federation::account_pool::parse_slot_resource_address(target_conv)
        {
            let tmp_actor = Actor {
                address: actor_addr.clone(),
                is_human: true,
                user_id: actor_addr.id_uuid(),
            };
            if self.is_site_admin_tx(conn, &tmp_actor).await? {
                return Ok(true);
            }
            return Ok(self
                .resolve_slot_local_authority_tx(conn, slot_id, origin_site)
                .await?
                .is_some_and(|auth| same_account_id(&auth, actor_addr)));
        }
        let conv = self.load_agent_config_tx(conn, target_conv).await?;
        let worker_addr = conv
            .as_ref()
            .map(|c| c.worker_address.clone())
            .unwrap_or_else(|| target_conv.clone());
        if self
            .is_worker_owner_or_admin_tx(conn, actor_addr, &worker_addr)
            .await?
        {
            return Ok(true);
        }
        if let Some(agent_id) = target_conv.discriminator_id()
            && let Some(slot_id) = sqlx::query_scalar::<_, String>(
                "SELECT account_slot_id FROM studio_agents WHERE site_id = $1 AND agent_id = $2",
            )
            .bind(self.site_id())
            .bind(agent_id)
            .fetch_optional(&mut *conn)
            .await?
            && !slot_id.trim().is_empty()
            && self
                .resolve_slot_local_authority_tx(conn, slot_id.trim(), self.site_id())
                .await?
                .is_some_and(|auth| same_account_id(&auth, actor_addr))
        {
            return Ok(true);
        }
        Ok(conv.is_some_and(|c| same_account_id(actor_addr, &c.creator_address)))
    }

    async fn resolve_hold_grantee_tx(
        &self,
        conn: &mut SqliteConnection,
        hold: &HoldRecord,
    ) -> FedResult<Option<Address>> {
        if let Some(pr_id) = hold.pending_request_id
            && let Some(row) = sqlx::query(
                "SELECT invoked_by, original_from FROM fed_pending_requests WHERE id = $1",
            )
            .bind(pr_id.to_string())
            .fetch_optional(&mut *conn)
            .await?
        {
            let inv: Option<String> = row.get(0);
            let orig: String = row.get(1);
            if let Some(inv_s) = inv.as_deref().filter(|s| !s.trim().is_empty()) {
                return Ok(Address::from_str(inv_s).ok());
            }
            return Ok(Address::from_str(&orig).ok());
        }
        if let Some(sender_str) = sqlx::query_scalar::<_, String>(
            "SELECT sender FROM studio_hold_meta WHERE hold_id = $1",
        )
        .bind(hold.id.to_string())
        .fetch_optional(&mut *conn)
        .await?
            && let Ok(addr) = Address::from_str(&sender_str)
        {
            return Ok(Some(addr));
        }
        if let Some(env) = self
            .load_envelope_tx(conn, &hold.origin_site, &hold.message_id)
            .await?
        {
            return Ok(Some(env.invoked_by.unwrap_or(env.from)));
        }
        Ok(None)
    }

    async fn dispatch_released_outbound_delivery_tx(
        &self,
        tx: &mut SqliteConnection,
        hold: &HoldRecord,
        prefetched_inline: &HashMap<String, Vec<u8>>,
        approver: &Actor,
        _now: DateTime<Utc>,
    ) -> FedResult<(Option<Uuid>, bool)> {
        let Some(del_id) = hold.origin_delivery_id else {
            return Ok((None, false));
        };
        let del = sqlx::query(
            "SELECT recipient_address, recipient_site, role
             FROM fed_origin_deliveries WHERE id = $1",
        )
        .bind(del_id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        let recip_str: String = del.get(0);
        let recip_site: String = del.get(1);
        let role: String = del.get(2);
        let recip_addr = Address::from_str(&recip_str)?;

        let env_row = sqlx::query(
            "SELECT content_hash, envelope_json, signature_b64
             FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $1 AND message_id = $2",
        )
        .bind(self.site_id())
        .bind(&hold.message_id)
        .fetch_one(&mut *tx)
        .await?;
        let content_hash: String = env_row.get(0);
        let env_json = parse_json(env_row.get::<&str, _>(1))?;
        let signature_b64: String = env_row.get(2);
        let mut envelope: Envelope = serde_json::from_value(env_json).map_err(anyhow::Error::from)?;
        let hold_scope: Option<String> = sqlx::query_scalar(
            "SELECT scope FROM studio_hold_meta WHERE hold_id = $1",
        )
        .bind(hold.id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        let signed = if recip_site != self.site_id()
            && hold_scope.as_deref() == Some("account-borrow")
            && envelope.sponsored_by.is_none()
            && approver.address.site == self.site_id()
            && !same_account_id(&approver.address, &envelope.from)
        {
            envelope.sponsored_by = Some(approver.address.clone());
            self.identity
                .sign_envelope(envelope.clone())
                .map_err(FedError::Internal)?
        } else {
            crate::federation::types::SignedEnvelope {
                envelope: envelope.clone(),
                content_hash,
                signature_b64,
            }
        };

        if recip_site == self.site_id() {
            let receipt = self
                .record_delivery_tx(&mut *tx, &signed, &recip_addr, &role)
                .await?;
            self.apply_receipt_to_origin_delivery_tx(
                &mut *tx,
                self.site_id(),
                &hold.message_id,
                &recip_str,
                &receipt,
            )
            .await?;
            Ok((receipt.admitted_turn_id, false))
        } else {
            let mut uploads = Vec::new();
            for att in &envelope.attachments {
                if att.size_bytes <= INLINE_ATTACHMENT_THRESHOLD_BYTES
                    && let Some(bytes) = prefetched_inline.get(&att.sha256)
                {
                    uploads.push(AttachmentUpload {
                        name: att.name.clone(),
                        media_type: att.media_type.clone(),
                        sha256: att.sha256.clone(),
                        content_b64: STANDARD.encode(bytes),
                    });
                }
            }
            sqlx::query(
                "UPDATE fed_origin_deliveries
                 SET status = 'pending_delivery',
                     updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE id = $1",
            )
            .bind(del_id.to_string())
            .execute(&mut *tx)
            .await?;
            let outbox_id = Uuid::new_v4().to_string();
            let inbox_payload = PeerInboxPayload {
                signed_envelope: signed,
                target_recipient: recip_addr,
                delivery_role: role,
                attachments: uploads,
            };
            let payload_json = to_json(&inbox_payload)?;
            sqlx::query(
                "INSERT INTO fed_outbox
                    (id, site_id, kind, target_site, target_recipient, message_id, payload_json)
                 VALUES ($1, $2, 'envelope', $3, $4, $5, $6)",
            )
            .bind(&outbox_id)
            .bind(self.site_id())
            .bind(&recip_site)
            .bind(&recip_str)
            .bind(&hold.message_id)
            .bind(&payload_json)
            .execute(&mut *tx)
            .await?;
            Ok((None, true))
        }
    }

    async fn append_approval_history_tx(
        &self,
        tx: &mut SqliteConnection,
        hold: &HoldRecord,
        target_conv: &Address,
        decision_str: &str,
        policy_applied: Option<&str>,
        approver: &Actor,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let requester_addr = self
            .resolve_hold_grantee_tx(tx, hold)
            .await?
            .map(|a| a.as_canonical())
            .unwrap_or_else(|| approver.address.as_canonical());
        let id = format!("aph-{}", Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO studio_approval_history
                (id, site_id, hold_id, thread_id, resource_address, requester_address,
                 approver_address, decision, policy_applied, reason, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(hold.id.to_string())
        .bind(hold.thread_id.as_deref())
        .bind(target_conv.as_canonical())
        .bind(&requester_addr)
        .bind(approver.address.as_canonical())
        .bind(decision_str)
        .bind(policy_applied)
        .bind(&hold.reason)
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    async fn summarize_holds_tx(
        &self,
        conn: &mut SqliteConnection,
        holds: &[HoldRecord],
    ) -> FedResult<Vec<AncestorHoldSummary>> {
        let mut out = Vec::with_capacity(holds.len());
        for h in holds {
            let meta = sqlx::query(
                "SELECT thread_id, triggered_by_seq, sender, payload_preview
                 FROM studio_hold_meta WHERE hold_id = $1",
            )
            .bind(h.id.to_string())
            .fetch_optional(&mut *conn)
            .await?;
            let (tid, tseq, sender, preview) = if let Some(m) = meta {
                let s_addr = Address::from_str(m.get::<&str, _>(2))
                    .unwrap_or_else(|_| h.target_address.clone());
                (
                    Some(m.get::<String, _>(0)),
                    m.get::<Option<i64>, _>(1).map(|v| v as u64),
                    s_addr,
                    m.get::<String, _>(3),
                )
            } else {
                let s_addr = self
                    .resolve_hold_grantee_tx(conn, h)
                    .await?
                    .unwrap_or_else(|| h.target_address.clone());
                (
                    h.thread_id.clone(),
                    h.thread_post_seq.map(|v| v as u64),
                    s_addr,
                    String::new(),
                )
            };
            out.push(AncestorHoldSummary {
                hold_id: h.id,
                direction: h.direction.clone(),
                origin_site: h.origin_site.clone(),
                message_id: h.message_id.clone(),
                thread_id: tid,
                triggered_by_seq: tseq,
                sender,
                revision: h.revision,
                content_hash: h.content_hash.clone(),
                recipients_hash: h.recipients_hash.clone(),
                attachments_hash: h.attachments_hash.clone(),
                reason: h.reason.clone(),
                payload_preview: preview,
            });
        }
        Ok(out)
    }

    pub(crate) async fn load_hold_record_tx(
        &self,
        conn: &mut SqliteConnection,
        hold_id: &str,
    ) -> FedResult<Option<HoldRecord>> {
        let row = sqlx::query(
            "SELECT id, direction, origin_site, message_id, origin_delivery_id, delivery_seq,
                    pending_request_id, target_address, revision, authorized_content_hash,
                    recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                    parent_hold_id, expires_at, reason, status, decided_by, decided_at, created_at
             FROM fed_holds
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(hold_id)
        .fetch_optional(&mut *conn)
        .await?;
        row.map(|r| hold_record_from_row(&r)).transpose()
    }

    async fn list_holds_for_thread_post_tx(
        &self,
        conn: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_conv: &Address,
    ) -> FedResult<Vec<HoldRecord>> {
        let rows = sqlx::query(
            "SELECT h.id, h.direction, h.origin_site, h.message_id, h.origin_delivery_id, h.delivery_seq,
                    h.pending_request_id, h.target_address, h.revision, h.authorized_content_hash,
                    h.recipients_hash, h.attachments_hash, h.manual_hold, h.thread_id, h.thread_post_seq,
                    h.parent_hold_id, h.expires_at, h.reason, h.status, h.decided_by, h.decided_at, h.created_at
             FROM fed_holds h
             LEFT JOIN studio_hold_meta m ON m.hold_id = h.id
             WHERE h.site_id = $1 AND h.direction = 'inbound'
               AND ((h.thread_id = $2 AND h.thread_post_seq = $3)
                    OR (m.thread_id = $2 AND m.triggered_by_seq = $3))
             ORDER BY h.created_at DESC",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(post_seq)
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::new();
        for r in rows {
            let rec = hold_record_from_row(&r)?;
            let eff = self.effective_hold_conversation_tx(conn, &rec).await?;
            if same_account_id(&eff, target_conv) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    async fn latest_inbound_hold_for_thread_post_tx(
        &self,
        conn: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_conv: &Address,
    ) -> FedResult<Option<HoldRecord>> {
        Ok(self
            .list_holds_for_thread_post_tx(conn, thread_id, post_seq, target_conv)
            .await?
            .into_iter()
            .next())
    }

    async fn latest_inbound_holds_for_message_tx(
        &self,
        conn: &mut SqliteConnection,
        message_id: &str,
        target_conv: &Address,
    ) -> FedResult<Vec<HoldRecord>> {
        let rows = sqlx::query(
            "SELECT id, direction, origin_site, message_id, origin_delivery_id, delivery_seq,
                    pending_request_id, target_address, revision, authorized_content_hash,
                    recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                    parent_hold_id, expires_at, reason, status, decided_by, decided_at, created_at
             FROM fed_holds
             WHERE site_id = $1 AND direction = 'inbound' AND message_id = $2
             ORDER BY created_at DESC",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_all(&mut *conn)
        .await?;
        let mut out = Vec::new();
        let mut seen_prs: BTreeSet<Option<Uuid>> = BTreeSet::new();
        for r in rows {
            let rec = hold_record_from_row(&r)?;
            let eff = self.effective_hold_conversation_tx(conn, &rec).await?;
            if same_account_id(&eff, target_conv) && seen_prs.insert(rec.pending_request_id) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    async fn has_any_pending_request_for_thread_post_tx(
        &self,
        conn: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_conv: &Address,
    ) -> FedResult<bool> {
        let rows = sqlx::query(
            "SELECT conversation_address, target_address, local_studio_ctx
             FROM fed_pending_requests
             WHERE site_id = $1 AND local_studio_ctx IS NOT NULL",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        for r in rows {
            let Some(ctx_s) = r.get::<Option<String>, _>(2) else {
                continue;
            };
            let Ok(ctx) = serde_json::from_str::<StudioWakeContext>(&ctx_s) else {
                continue;
            };
            if ctx.thread_id != thread_id || ctx.post_seq != post_seq {
                continue;
            }
            let eff = r
                .get::<Option<String>, _>(0)
                .unwrap_or_else(|| r.get::<String, _>(1));
            if let Ok(addr) = Address::from_str(&eff)
                && same_account_id(&addr, target_conv)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn has_open_pending_request_for_thread_post_tx(
        &self,
        conn: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_conv: &Address,
        exclude_pr: Option<Uuid>,
    ) -> FedResult<bool> {
        let rows = sqlx::query(
            "SELECT id, conversation_address, target_address, local_studio_ctx
             FROM fed_pending_requests
             WHERE site_id = $1 AND status IN ('held', 'waiting') AND local_studio_ctx IS NOT NULL",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        for r in rows {
            if let Some(ex) = exclude_pr
                && r.get::<String, _>(0) == ex.to_string()
            {
                continue;
            }
            let Some(ctx_s) = r.get::<Option<String>, _>(3) else {
                continue;
            };
            let Ok(ctx) = serde_json::from_str::<StudioWakeContext>(&ctx_s) else {
                continue;
            };
            if ctx.thread_id != thread_id || ctx.post_seq != post_seq {
                continue;
            }
            let eff = r
                .get::<Option<String>, _>(1)
                .unwrap_or_else(|| r.get::<String, _>(2));
            if let Ok(addr) = Address::from_str(&eff)
                && same_account_id(&addr, target_conv)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn post_request_is_terminal_non_admitted_tx(
        &self,
        conn: &mut SqliteConnection,
        thread_id: &str,
        post_seq: i64,
        target_conv: &Address,
    ) -> FedResult<bool> {
        let rows = sqlx::query(
            "SELECT status, conversation_address, target_address, local_studio_ctx
             FROM fed_pending_requests
             WHERE site_id = $1 AND local_studio_ctx IS NOT NULL",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        let mut matched_any = false;
        for r in rows {
            let Some(ctx_s) = r.get::<Option<String>, _>(3) else {
                continue;
            };
            let Ok(ctx) = serde_json::from_str::<StudioWakeContext>(&ctx_s) else {
                continue;
            };
            if ctx.thread_id != thread_id || ctx.post_seq != post_seq {
                continue;
            }
            let eff = r
                .get::<Option<String>, _>(1)
                .unwrap_or_else(|| r.get::<String, _>(2));
            if let Ok(addr) = Address::from_str(&eff)
                && same_account_id(&addr, target_conv)
            {
                matched_any = true;
                let st: String = r.get(0);
                if matches!(st.as_str(), "admitted" | "waiting" | "held") {
                    return Ok(false);
                }
            }
        }
        Ok(matched_any)
    }

    async fn has_open_pending_request_for_message_tx(
        &self,
        conn: &mut SqliteConnection,
        message_id: &str,
        target_conv: &Address,
        exclude_pr: Option<Uuid>,
    ) -> FedResult<bool> {
        let rows = sqlx::query(
            "SELECT id, conversation_address, target_address
             FROM fed_pending_requests
             WHERE site_id = $1 AND message_id = $2 AND status IN ('held', 'waiting')",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_all(&mut *conn)
        .await?;
        for r in rows {
            if let Some(ex) = exclude_pr
                && r.get::<String, _>(0) == ex.to_string()
            {
                continue;
            }
            let eff = r
                .get::<Option<String>, _>(1)
                .unwrap_or_else(|| r.get::<String, _>(2));
            if let Ok(addr) = Address::from_str(&eff)
                && same_account_id(&addr, target_conv)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) async fn load_envelope_tx(
        &self,
        conn: &mut SqliteConnection,
        origin_site: &str,
        message_id: &str,
    ) -> FedResult<Option<Envelope>> {
        let raw = sqlx::query_scalar::<_, String>(
            "SELECT envelope_json FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(message_id)
        .fetch_optional(&mut *conn)
        .await?;
        match raw {
            Some(s) => Ok(serde_json::from_str(&s).ok()),
            None => Ok(None),
        }
    }

    async fn load_envelope_for_conversation_message_tx(
        &self,
        conn: &mut SqliteConnection,
        conv_addr: &Address,
        message_id: &str,
    ) -> FedResult<Option<Envelope>> {
        let rows = sqlx::query(
            "SELECT e.envelope_json, md.bound_child_address, md.local_recipient
             FROM fed_mailbox_deliveries md
             JOIN fed_envelopes e
               ON e.site_id = md.site_id
              AND e.origin_site = md.origin_site
              AND e.message_id = md.message_id
             WHERE md.site_id = $1 AND md.message_id = $2
             ORDER BY md.seq DESC",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_all(&mut *conn)
        .await?;
        for r in rows {
            let eff = r
                .get::<Option<String>, _>(1)
                .unwrap_or_else(|| r.get::<String, _>(2));
            if let Ok(addr) = Address::from_str(&eff)
                && same_account_id(&addr, conv_addr)
            {
                return Ok(serde_json::from_str(r.get::<&str, _>(0)).ok());
            }
        }
        Ok(None)
    }
}

fn hold_record_from_row(row: &sqlx::sqlite::SqliteRow) -> FedResult<HoldRecord> {
    let origin_delivery_id = row
        .get::<Option<String>, _>(4)
        .as_deref()
        .map(parse_uuid)
        .transpose()?;
    let pending_request_id = row
        .get::<Option<String>, _>(6)
        .as_deref()
        .map(parse_uuid)
        .transpose()?;
    let parent_hold_id = row
        .get::<Option<String>, _>(15)
        .as_deref()
        .map(parse_uuid)
        .transpose()?;
    let expires_at = row.get::<Option<i64>, _>(16).map(ms_to_dt);
    let decided_at = row.get::<Option<i64>, _>(20).map(ms_to_dt);
    Ok(HoldRecord {
        id: parse_uuid(row.get::<&str, _>(0))?,
        direction: row.get(1),
        origin_site: row.get(2),
        message_id: row.get(3),
        origin_delivery_id,
        delivery_seq: row.get(5),
        pending_request_id,
        target_address: Address::from_str(row.get::<&str, _>(7))?,
        revision: (row.get::<i64, _>(8).max(0)) as u64,
        content_hash: row.get(9),
        recipients_hash: row.get(10),
        attachments_hash: row.get(11),
        manual_hold: row.get::<i64, _>(12) != 0,
        thread_id: row.get(13),
        thread_post_seq: row.get(14),
        parent_hold_id,
        expires_at,
        reason: row.get(17),
        status: row.get(18),
        decided_by: row.get(19),
        decided_at,
        created_at: ms_to_dt(row.get(21)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::{PERM_WORKSPACE_WRITE, new_uuid_v4};

    #[test]
    fn permission_hint_extraction_and_revalidation() {
        assert_eq!(extract_permission_hint(&json!({})).unwrap(), None);
        assert_eq!(
            extract_permission_hint(&json!({ "permission": "default" })).unwrap(),
            None
        );
        assert_eq!(
            extract_permission_hint(&json!({ "permission": "ro", "sandbox_mode": "read-only" }))
                .unwrap(),
            Some(PERM_READ_ONLY)
        );
        assert!(matches!(
            extract_permission_hint(&json!({ "permission": "read-only", "sandbox_mode": "full-access" })),
            Err(FedError::BadRequest(_))
        ));

        let requester = Address::with_id("alice", &new_uuid_v4(), "site-a").unwrap();
        let auth = PermissionAuthorization {
            requested_override: Some(PERM_FULL_ACCESS.into()),
            authorized_perm: PERM_FULL_ACCESS.into(),
            gate_approved: false,
            escalation_authorized: true,
            requester,
            authorized_at: Utc::now(),
            agent_policy_version: 2,
            worker_policy_version: 3,
        };
        // Unchanged policy versions + escalation authority -> preserves full-access override
        assert_eq!(
            resolve_authorized_permission(PERM_WORKSPACE_WRITE, 2, 3, &auth, true),
            PERM_FULL_ACCESS
        );
        // Policy version bumped -> drops upward override back to configured_perm!
        assert_eq!(
            resolve_authorized_permission(PERM_WORKSPACE_WRITE, 3, 3, &auth, true),
            PERM_WORKSPACE_WRITE
        );
        assert_eq!(
            resolve_authorized_permission(PERM_WORKSPACE_WRITE, 2, 4, &auth, true),
            PERM_WORKSPACE_WRITE
        );

        // gate_approved clamps null-override widening at authorized_perm
        let gate_auth = PermissionAuthorization {
            requested_override: None,
            authorized_perm: PERM_WORKSPACE_WRITE.into(),
            gate_approved: true,
            escalation_authorized: false,
            requester: auth.requester,
            authorized_at: Utc::now(),
            agent_policy_version: 1,
            worker_policy_version: 1,
        };
        assert_eq!(
            resolve_authorized_permission(PERM_FULL_ACCESS, 1, 1, &gate_auth, false),
            PERM_WORKSPACE_WRITE
        );
    }
}
