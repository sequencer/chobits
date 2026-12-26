//! v2 Worker Execution Protocol, Admission, Fencing, Checkpointing, JIT Expiry & Startup Recovery
//! (`docs/server-spec.md` §1.5.6, §3.4, §4.2, §4.3, §5, §7.3, §8).

use crate::federation::FederationEngine;
use crate::federation::blobs::{
    CHOBITS_FILE_PREFIX, publish_staged_blobs, purge_staging_dir, stage_workspace_files_privately,
};
use crate::federation::crypto::{checkpoint_hash, sha256_hex};
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_uuid, to_json};
use crate::federation::gate::{RevalidateMetadataResult, StudioWakeContext};
use crate::federation::mail::{inline_uploads_within_threshold, store_attachments_tx};
use crate::federation::studio_store::{
    RunToolEventDto, RunUsageMetricsDto, StudioRunUpdate, derive_stream_preview,
    merge_status_events, merge_worker_usage,
};
pub use crate::federation::types::{
    CheckpointRequest, CheckpointResponse, ClaimTurnRequest, ClaimedTurn, CorrespondenceItem,
    HarnessBinding, InputSnapshot, PermissionAuthorization, ThreadContextPost, TurnSteerDirective,
    WorkerRunUsage, WorkerStatusEvent,
};
use crate::federation::types::{
    Actor, Address, AgentAccessDecision, AttachmentManifest, AttachmentUpload, ENVELOPE_VERSION,
    Envelope, FedError, FedResult, MessageKind, Payload, TurnOutcome, deleted_sentinel_address,
    new_uuid_v4,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeSet;
use std::str::FromStr;
use uuid::Uuid;

pub const CLAIM_HOLD_MARGIN_SECS: i64 = 15;
pub const MAX_UNSTARTED_REQUEUES: i64 = 5;
pub const MAX_THREAD_CONTEXT_POSTS: usize = 50;
pub const MAX_THREAD_CONTEXT_BYTES: usize = 65_536;
pub const MAX_CHECKPOINT_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum ExpiryScope {
    All,
    Conversation(Address),
    Harness(String),
}

#[derive(Debug, Clone)]
pub struct AttemptTokenContext {
    pub attempt_id: Uuid,
    pub turn_id: Uuid,
    pub conversation_address: Address,
    pub worker_id: String,
    pub harness: String,
    pub lease_expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CancelTurnRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelTurnResponse {
    pub turn_id: Uuid,
    pub status: String,
    pub idempotent: bool,
    pub cancel_requested_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerTurnRequest {
    pub instruction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileTurnRequest {
    pub outcome: TurnOutcome,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileTurnResponse {
    pub turn_id: Uuid,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnFrameDto {
    pub frame_seq: u64,
    pub raw_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnFramesResponse {
    pub turn_id: Uuid,
    pub attempt_id: Option<Uuid>,
    pub last_frame_seq: u64,
    pub frames: Vec<TurnFrameDto>,
}

const SUPERSEDED_WORKER_SUMMARY: &str =
    "Worker was replaced before reporting a result. Outcome unknown; not replayed.";

#[derive(Default)]
pub(crate) struct PostCommitEffects {
    notify_outbox: bool,
    notify_turns_all: bool,
    notify_harnesses: Vec<String>,
    refresh_deadline: bool,
    studio_events: Vec<(String, Option<String>, Option<String>, Value)>,
}

impl PostCommitEffects {
    fn notify_harness(&mut self, harness: &str) {
        let h = harness.trim();
        if !h.is_empty() && !self.notify_harnesses.iter().any(|x| x.eq_ignore_ascii_case(h)) {
            self.notify_harnesses.push(h.to_owned());
        }
    }

    fn push_run_update(&mut self, upd: StudioRunUpdate) {
        let kind = upd
            .event_kind
            .unwrap_or_else(|| "run_updated".to_owned());
        self.studio_events.push((
            kind,
            Some(upd.thread_id),
            upd.project_id,
            upd.payload,
        ));
    }

    pub(crate) fn apply(self, engine: &FederationEngine) {
        for (kind, tid, pid, payload) in self.studio_events {
            engine.publish_studio_event(&kind, tid.as_deref(), pid.as_deref(), &payload);
        }
        if self.notify_outbox {
            engine.notify_outbox();
        }
        if self.notify_turns_all {
            engine.notify_turn_queued();
        } else {
            for harness in &self.notify_harnesses {
                engine.notify_turn_queued_for_harness(harness);
            }
        }
        if self.refresh_deadline {
            engine.refresh_deadline_timer();
        }
    }
}

#[derive(Clone)]
struct AgentRecord {
    address: Address,
    name: String,
    display_name: String,
    worker_address: Address,
    harness: String,
    workspace_id: Uuid,
    model: String,
    reasoning_effort: String,
    harness_config: Option<String>,
    sandbox_mode: String,
    permission_policy_version: i64,
    permission_updated_at: i64,
    creator_address: String,
    account_slot_id: String,
    origin_thread_id: Option<String>,
    hold_inbound: bool,
    mailbox_cursor: i64,
    harness_binding: HarnessBinding,
}

fn non_empty_trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn studio_thread_id_from_snapshot(snap: &InputSnapshot) -> Option<String> {
    snap.payload
        .metadata
        .get("studio_thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn studio_post_seq_from_snapshot(snap: &InputSnapshot) -> Option<i64> {
    snap.payload
        .metadata
        .get("studio_post_seq")
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)))
}

fn studio_wake_mode_from_snapshot(snap: &InputSnapshot) -> String {
    snap.payload
        .metadata
        .get("studio_wake_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("thread_wake")
        .to_owned()
}

fn is_studio_turn(snap: &InputSnapshot) -> bool {
    studio_thread_id_from_snapshot(snap).is_some()
}

fn is_ephemeral_btw_wake_mode(mode: &str) -> bool {
    matches!(
        mode.trim(),
        "summary_refresh" | "fuse_draft" | "btw" | "next_prompt" | "quote_ask"
    )
}

fn truncate_valid_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn generate_ephemeral_agent_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn load_active_agent_by_identity_tx(
    tx: &mut SqliteConnection,
    site_id: &str,
    addr: &Address,
) -> FedResult<Option<AgentRecord>> {
    let row = if let Some(id) = addr.discriminator_id() {
        sqlx::query(
            "SELECT sa.address, sa.name, sa.display_name, sa.worker_address, sa.harness,
                    sa.workspace_id, sa.model, sa.reasoning_effort, sa.sandbox_mode,
                    sa.permission_policy_version, sa.permission_updated_at,
                    sa.creator_address, sa.origin_thread_id,
                    fc.hold_inbound, fc.mailbox_cursor, fc.harness_binding, sa.account_slot_id,
                    sa.harness_config
             FROM studio_agents sa
             JOIN fed_correspondents fc
               ON fc.site_id = sa.site_id AND fc.address = sa.address
             WHERE sa.site_id = $1 AND (sa.agent_id = $2 OR sa.address = $3)
               AND sa.archived = 0 AND fc.archived = 0",
        )
        .bind(site_id)
        .bind(id)
        .bind(addr.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "SELECT sa.address, sa.name, sa.display_name, sa.worker_address, sa.harness,
                    sa.workspace_id, sa.model, sa.reasoning_effort, sa.sandbox_mode,
                    sa.permission_policy_version, sa.permission_updated_at,
                    sa.creator_address, sa.origin_thread_id,
                    fc.hold_inbound, fc.mailbox_cursor, fc.harness_binding, sa.account_slot_id,
                    sa.harness_config
             FROM studio_agents sa
             JOIN fed_correspondents fc
               ON fc.site_id = sa.site_id AND fc.address = sa.address
             WHERE sa.site_id = $1 AND sa.address = $2
               AND sa.archived = 0 AND fc.archived = 0",
        )
        .bind(site_id)
        .bind(addr.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
    };
    let Some(r) = row else {
        return Ok(None);
    };
    parse_agent_record_row(r).map(Some)
}

async fn load_agent_by_identity_any_status_tx(
    tx: &mut SqliteConnection,
    site_id: &str,
    addr: &Address,
) -> FedResult<Option<AgentRecord>> {
    let row = if let Some(id) = addr.discriminator_id() {
        sqlx::query(
            "SELECT sa.address, sa.name, sa.display_name, sa.worker_address, sa.harness,
                    sa.workspace_id, sa.model, sa.reasoning_effort, sa.sandbox_mode,
                    sa.permission_policy_version, sa.permission_updated_at,
                    sa.creator_address, sa.origin_thread_id,
                    fc.hold_inbound, fc.mailbox_cursor, fc.harness_binding, sa.account_slot_id,
                    sa.harness_config
             FROM studio_agents sa
             JOIN fed_correspondents fc
               ON fc.site_id = sa.site_id AND fc.address = sa.address
             WHERE sa.site_id = $1 AND (sa.agent_id = $2 OR sa.address = $3)",
        )
        .bind(site_id)
        .bind(id)
        .bind(addr.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
    } else {
        sqlx::query(
            "SELECT sa.address, sa.name, sa.display_name, sa.worker_address, sa.harness,
                    sa.workspace_id, sa.model, sa.reasoning_effort, sa.sandbox_mode,
                    sa.permission_policy_version, sa.permission_updated_at,
                    sa.creator_address, sa.origin_thread_id,
                    fc.hold_inbound, fc.mailbox_cursor, fc.harness_binding, sa.account_slot_id,
                    sa.harness_config
             FROM studio_agents sa
             JOIN fed_correspondents fc
               ON fc.site_id = sa.site_id AND fc.address = sa.address
             WHERE sa.site_id = $1 AND sa.address = $2",
        )
        .bind(site_id)
        .bind(addr.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
    };
    let Some(r) = row else {
        return Ok(None);
    };
    parse_agent_record_row(r).map(Some)
}

fn parse_agent_record_row(r: sqlx::sqlite::SqliteRow) -> FedResult<AgentRecord> {
    let address = Address::from_str(r.get::<&str, _>(0))?;
    let worker_address = Address::from_str(r.get::<&str, _>(3))?;
    let harness: String = r.get(4);
    let ws_raw: String = r.get(5);
    let workspace_id = if ws_raw.trim().is_empty() {
        address.id_uuid().unwrap_or_else(new_uuid_v4)
    } else {
        parse_uuid(&ws_raw)?
    };
    let binding_raw: String = r.get(15);
    let mut harness_binding: HarnessBinding =
        serde_json::from_str(&binding_raw).unwrap_or_default();
    if harness_binding.harness.is_empty() {
        harness_binding.harness = harness.clone();
    }
    Ok(AgentRecord {
        address,
        name: r.get(1),
        display_name: r.get(2),
        worker_address,
        harness,
        workspace_id,
        model: r.get(6),
        reasoning_effort: r.get(7),
        harness_config: r.get(17),
        sandbox_mode: r.get(8),
        permission_policy_version: r.get(9),
        permission_updated_at: r.get(10),
        creator_address: r.get(11),
        account_slot_id: r.get::<String, _>(16).trim().to_owned(),
        origin_thread_id: r.get(12),
        hold_inbound: r.get::<i64, _>(13) != 0,
        mailbox_cursor: r.get(14),
        harness_binding,
    })
}

impl FederationEngine {
    /// Authenticate an attempt-scoped `agent_token` in `federation` mode (§2.1).
    pub async fn authenticate_agent_token(&self, token: &str) -> FedResult<Actor> {
        Ok(self.authenticate_agent_token_context(token).await?.0)
    }

    /// Authenticate an attempt-scoped `agent_token`, returning both the conversation `Actor`
    /// and the verified `(attempt_id, turn_id, worker_id, harness)` execution context.
    pub async fn authenticate_agent_token_context(
        &self,
        token: &str,
    ) -> FedResult<(Actor, AttemptTokenContext)> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(FedError::Unauthorized("Empty bearer token".into()));
        }
        let ctx = self
            .resolve_agent_token_attempt(trimmed, Utc::now())
            .await?
            .ok_or_else(|| {
                FedError::Unauthorized("Invalid or expired agent attempt token".into())
            })?;
        let actor = Actor {
            address: ctx.conversation_address.clone(),
            is_human: false,
            user_id: None,
        };
        Ok((actor, ctx))
    }

    pub async fn resolve_agent_token_attempt(
        &self,
        token: &str,
        now: DateTime<Utc>,
    ) -> FedResult<Option<AttemptTokenContext>> {
        let token_hash = sha256_hex(token.as_bytes());
        let now_ms = dt_to_ms(now);
        let row = sqlx::query(
            "SELECT a.id, a.turn_id, a.status, a.lease_expires_at,
                    t.current_attempt_id, t.status, t.conversation_address,
                    a.worker_id, a.harness
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.agent_token_hash = $2",
        )
        .bind(self.site_id())
        .bind(&token_hash)
        .fetch_optional(self.db.pool())
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };
        let attempt_id = parse_uuid(r.get::<&str, _>(0))?;
        let turn_id = parse_uuid(r.get::<&str, _>(1))?;
        let att_status: String = r.get(2);
        let lease_expires_ms: i64 = r.get(3);
        let cur_att = r
            .get::<Option<String>, _>(4)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let turn_status: String = r.get(5);
        let conv_addr = Address::from_str(r.get::<&str, _>(6))?;
        let worker_id: String = r.get(7);
        let harness: String = r.get(8);

        if cur_att != Some(attempt_id)
            || !matches!(turn_status.as_str(), "claimed" | "running")
            || !matches!(att_status.as_str(), "claimed" | "running")
            || now_ms >= lease_expires_ms
        {
            return Ok(None);
        }

        Ok(Some(AttemptTokenContext {
            attempt_id,
            turn_id,
            conversation_address: conv_addr,
            worker_id,
            harness,
            lease_expires_at: ms_to_dt(lease_expires_ms),
        }))
    }

    // -----------------------------------------------------------------------
    // Startup Recovery & Managed Worker Dead-Claim Cleanup (§8)
    // -----------------------------------------------------------------------

    /// Run v2 startup recovery (§8).
    pub async fn recover_on_startup(&self) -> FedResult<()> {
        purge_staging_dir(self.blobs.staging_root())
            .map_err(|e| FedError::Internal(e))?;

        let now = Utc::now();
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;

        self.reconcile_all_worker_policy_states_tx(&mut *tx, now)
            .await?;
        for entry in &self.config.worker_entries {
            if entry.enabled == Some(false) {
                continue;
            }
            let harness = entry.harness.as_deref().unwrap_or(&entry.name);
            self.clear_dead_managed_worker_claims_tx(&mut *tx, Some(harness), now, &mut effects)
                .await?;
        }
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::All,
            now,
            &mut effects,
        )
        .await?;
        self.reconcile_orphaned_thread_runs_tx(&mut *tx, now)
            .await?;
        self.recover_cronjobs_on_startup_tx(&mut *tx, now)
            .await?;

        let conv_addrs: Vec<String> = sqlx::query_scalar(
            "SELECT fc.address
             FROM fed_correspondents fc
             WHERE fc.site_id = $1 AND fc.kind = 'conversation' AND fc.archived = 0
             ORDER BY fc.created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        for addr_str in conv_addrs {
            if let Ok(addr) = Address::from_str(&addr_str)
                && self
                    .admit_next_turn_with_effects_tx(&mut *tx, &addr, now, &mut effects)
                    .await?
                    .is_some()
            {
                effects.notify_turns_all = true;
                effects.notify_outbox = true;
                effects.refresh_deadline = true;
            }
        }

        tx.commit().await?;
        effects.refresh_deadline = true;
        effects.apply(self);
        Ok(())
    }

    async fn reconcile_all_worker_policy_states_tx(
        &self,
        tx: &mut SqliteConnection,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let worker_addrs: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM fed_correspondents
             WHERE site_id = $1 AND kind = 'service' AND archived = 0",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        for raw in worker_addrs {
            if let Ok(addr) = Address::from_str(&raw) {
                self.sync_worker_policy_state_tx(&mut *tx, &addr, now)
                    .await?;
            }
        }
        Ok(())
    }

    /// Clear dead managed worker leases immediately when a managed worker exits (`waitpid`)
    /// or on startup (§8).
    pub async fn clear_dead_managed_worker_claims(
        &self,
        harness: Option<&str>,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;
        self.clear_dead_managed_worker_claims_tx(&mut *tx, harness, now, &mut effects)
            .await?;
        tx.commit().await?;
        effects.apply(self);
        Ok(())
    }

    async fn is_live_managed_worker_for_harness(&self, harness: &str) -> bool {
        let Some(snap) = self.worker_supervisor_snapshot().await else {
            return false;
        };
        if !snap.managed {
            return false;
        }
        snap.workers.iter().any(|w| {
            w.harness.eq_ignore_ascii_case(harness) && w.state == "running" && w.pid.is_some()
        })
    }

    async fn clear_dead_managed_worker_claims_tx(
        &self,
        tx: &mut SqliteConnection,
        harness_filter: Option<&str>,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(now);
        let leases = if let Some(h) = harness_filter {
            sqlx::query(
                "SELECT harness, worker_instance_id
                 FROM fed_harness_worker_leases
                 WHERE site_id = $1 AND harness = $2",
            )
            .bind(self.site_id())
            .bind(h)
            .fetch_all(&mut *tx)
            .await?
        } else {
            sqlx::query(
                "SELECT harness, worker_instance_id
                 FROM fed_harness_worker_leases
                 WHERE site_id = $1",
            )
            .bind(self.site_id())
            .fetch_all(&mut *tx)
            .await?
        };

        for row in leases {
            let harness: String = row.get(0);
            let instance_id: String = row.get(1);
            if self.is_live_managed_worker_for_harness(&harness).await {
                continue;
            }
            sqlx::query(
                "DELETE FROM fed_harness_worker_leases WHERE site_id = $1 AND harness = $2",
            )
            .bind(self.site_id())
            .bind(&harness)
            .execute(&mut *tx)
            .await?;

            // Force immediate expiry transition for unstarted claimed attempts owned by the dead managed worker.
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET lease_expires_at = $4
                 WHERE site_id = $1
                   AND worker_instance_id = $2
                   AND harness = $3
                   AND status = 'claimed'
                   AND last_checkpoint_seq = 0
                   AND id IN (SELECT current_attempt_id FROM fed_turns WHERE site_id = $1 AND current_attempt_id IS NOT NULL)",
            )
            .bind(self.site_id())
            .bind(&instance_id)
            .bind(&harness)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            self.materialize_expired_state_with_effects_tx(
                &mut *tx,
                ExpiryScope::Harness(harness),
                now,
                effects,
            )
            .await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Admission-Time Thread Context & JIT Expiry Materialization (§4.3, §5.3, §7.3)
    // -----------------------------------------------------------------------

    pub(crate) async fn evaluate_unseen_post_for_agent_tx(
        &self,
        tx: &mut SqliteConnection,
        thread_id: &str,
        conv_addr: &Address,
        post_seq: i64,
        post_author: &Address,
        hold_inbound_opt: Option<bool>,
        now: DateTime<Utc>,
    ) -> FedResult<&'static str> {
        if post_author.same_account_id(conv_addr) {
            return Ok("finalized_non_admitted");
        }
        let conv_str = conv_addr.as_canonical();

        let hold_statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM fed_holds
             WHERE site_id = $1 AND thread_id = $2 AND thread_post_seq = $3
               AND target_address = $4 AND direction = 'inbound'",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(post_seq)
        .bind(&conv_str)
        .fetch_all(&mut *tx)
        .await?;

        let pr_statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM fed_pending_requests
             WHERE site_id = $1
               AND COALESCE(conversation_address, target_address) = $2
               AND local_studio_ctx IS NOT NULL
               AND json_extract(local_studio_ctx, '$.thread_id') = $3
               AND CAST(json_extract(local_studio_ctx, '$.post_seq') AS INTEGER) = $4",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(thread_id)
        .bind(post_seq)
        .fetch_all(&mut *tx)
        .await?;

        let all_states: Vec<&str> = hold_statuses
            .iter()
            .chain(pr_statuses.iter())
            .map(String::as_str)
            .collect();

        if all_states.iter().any(|s| matches!(*s, "pending" | "held")) {
            return Ok("held");
        }
        if all_states
            .iter()
            .any(|s| matches!(*s, "rejected" | "invalidated" | "withdrawn" | "expired"))
        {
            return Ok("finalized_non_admitted");
        }
        if all_states
            .iter()
            .any(|s| matches!(*s, "released" | "waiting" | "admitted"))
        {
            return Ok("eligible");
        }

        // Unseen post without an existing wake/hold for conv_addr: enforce full inbound access policy,
        // `has_active_local_gate_share_tx`, and `conv.hold_inbound` (§3.3, §7.3).
        let hold_inbound = match hold_inbound_opt {
            Some(h) => h,
            None => sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE(hold_inbound, 0) FROM fed_correspondents
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .fetch_optional(&mut *tx)
            .await?
            .is_some_and(|v| v != 0),
        };
        let decision = self
            .evaluate_inbound_access_tx(&mut *tx, conv_addr, post_author, None, None, now)
            .await?;
        if matches!(decision, AgentAccessDecision::Reject { .. }) {
            return Ok("finalized_non_admitted");
        }
        let routine_hold = matches!(decision, AgentAccessDecision::Hold { .. }) || hold_inbound;
        if routine_hold {
            let local_gate_share_active = (post_author.site == self.site_id())
                && self
                    .has_active_local_gate_share_tx(&mut *tx, conv_addr, post_author, now)
                    .await?;
            if local_gate_share_active {
                return Ok("eligible");
            }
            let _ = self
                .create_lazy_context_hold_tx(
                    &mut *tx,
                    thread_id,
                    post_seq,
                    conv_addr,
                    post_author,
                    now,
                )
                .await?;
            return Ok("held");
        }
        Ok("eligible")
    }

    pub(crate) async fn advance_contiguous_thread_seen_cursor_tx(
        &self,
        tx: &mut SqliteConnection,
        thread_id: &str,
        conv_addr: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<i64> {
        let conv_str = conv_addr.as_canonical();
        let Some(part_row) = sqlx::query(
            "SELECT last_seen_post_seq, consumed_post_seqs
             FROM studio_thread_participants
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(thread_id)
        .bind(&conv_str)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(0);
        };

        let mut cursor: i64 = part_row.get(0);
        let mut consumed: BTreeSet<i64> =
            serde_json::from_str::<Vec<i64>>(part_row.get::<&str, _>(1))
                .unwrap_or_default()
                .into_iter()
                .collect();

        let post_rows = sqlx::query(
            "SELECT seq, author, fused_into_seq FROM studio_thread_posts
             WHERE thread_id = $1 AND seq > $2
             ORDER BY seq ASC",
        )
        .bind(thread_id)
        .bind(cursor)
        .fetch_all(&mut *tx)
        .await?;

        let hold_inbound = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(hold_inbound, 0) FROM fed_correspondents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_optional(&mut *tx)
        .await?
        .is_some_and(|v| v != 0);

        for row in post_rows {
            let seq: i64 = row.get(0);
            let fused_into_seq: Option<i64> = row.get(2);
            if fused_into_seq.is_some() || consumed.contains(&seq) {
                cursor = seq;
                continue;
            }
            let author_raw: String = row.get(1);
            let Ok(author) = Address::from_str(&author_raw) else {
                cursor = seq;
                continue;
            };
            let state = self
                .evaluate_unseen_post_for_agent_tx(
                    &mut *tx,
                    thread_id,
                    conv_addr,
                    seq,
                    &author,
                    Some(hold_inbound),
                    now,
                )
                .await?;
            if state == "finalized_non_admitted" {
                cursor = seq;
                continue;
            }
            break;
        }

        consumed.retain(|&s| s > cursor);
        let consumed_vec: Vec<i64> = consumed.into_iter().collect();
        let consumed_json = to_json(&consumed_vec)?;
        sqlx::query(
            "UPDATE studio_thread_participants
             SET last_seen_post_seq = $3,
                 consumed_post_seqs = $4,
                 updated_at = $5
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(thread_id)
        .bind(&conv_str)
        .bind(cursor)
        .bind(&consumed_json)
        .bind(dt_to_ms(now))
        .execute(&mut *tx)
        .await?;

        Ok(cursor)
    }

    async fn select_and_consume_thread_context_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_addr: &Address,
        hold_inbound: bool,
        ctx: &StudioWakeContext,
        now: DateTime<Utc>,
    ) -> FedResult<Result<(Vec<ThreadContextPost>, u64, bool), ()>> {
        let conv_str = conv_addr.as_canonical();
        let Some(part_row) = sqlx::query(
            "SELECT last_seen_post_seq, consumed_post_seqs
             FROM studio_thread_participants
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(&ctx.thread_id)
        .bind(&conv_str)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(Err(()));
        };

        if ctx.wake_mode == "fuse_draft" {
            return Ok(Ok((Vec::new(), 0, false)));
        }

        let last_seen: i64 = part_row.get(0);
        let mut consumed: BTreeSet<i64> =
            serde_json::from_str::<Vec<i64>>(part_row.get::<&str, _>(1))
                .unwrap_or_default()
                .into_iter()
                .collect();

        let is_ephemeral_btw = is_ephemeral_btw_wake_mode(&ctx.wake_mode);
        let post_rows = if is_ephemeral_btw {
            sqlx::query(
                "SELECT seq, author, in_reply_to, body, attachments_json, created_at
                 FROM studio_thread_posts
                 WHERE thread_id = $1 AND seq > $2 AND fused_into_seq IS NULL
                 ORDER BY seq ASC",
            )
            .bind(&ctx.thread_id)
            .bind(last_seen)
            .fetch_all(&mut *tx)
            .await?
        } else {
            sqlx::query(
                "SELECT seq, author, in_reply_to, body, attachments_json, created_at
                 FROM studio_thread_posts
                 WHERE thread_id = $1 AND seq > $2 AND seq <> $3 AND fused_into_seq IS NULL
                 ORDER BY seq ASC",
            )
            .bind(&ctx.thread_id)
            .bind(last_seen)
            .bind(ctx.post_seq)
            .fetch_all(&mut *tx)
            .await?
        };

        let mut all_eligible: Vec<ThreadContextPost> = Vec::new();
        for row in post_rows {
            let seq: i64 = row.get(0);
            if consumed.contains(&seq) {
                continue;
            }
            let author_raw: String = row.get(1);
            let Ok(author) = Address::from_str(&author_raw) else {
                continue;
            };
            if self
                .evaluate_unseen_post_for_agent_tx(
                    &mut *tx,
                    &ctx.thread_id,
                    conv_addr,
                    seq,
                    &author,
                    Some(hold_inbound),
                    now,
                )
                .await?
                != "eligible"
            {
                continue;
            }
            let in_reply_to: Option<u64> = row.get::<Option<i64>, _>(2).map(|v| v as u64);
            let body: String = row.get(3);
            let atts_raw: String = row.get(4);
            let attachments =
                parse_studio_post_attachments_tx(&mut *tx, self.site_id(), &atts_raw, false).await;
            let created_str: String = row.get(5);
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or(now);
            all_eligible.push(ThreadContextPost {
                seq: seq as u64,
                author,
                in_reply_to,
                body,
                attachments,
                created_at,
            });
        }

        if !is_ephemeral_btw {
            for p in &all_eligible {
                consumed.insert(p.seq as i64);
            }
            consumed.insert(ctx.post_seq);
            let consumed_vec: Vec<i64> = consumed.into_iter().collect();
            let consumed_json = to_json(&consumed_vec)?;
            sqlx::query(
                "UPDATE studio_thread_participants
                 SET consumed_post_seqs = $3, updated_at = $4
                 WHERE thread_id = $1 AND address = $2",
            )
            .bind(&ctx.thread_id)
            .bind(&conv_str)
            .bind(&consumed_json)
            .bind(dt_to_ms(now))
            .execute(&mut *tx)
            .await?;

            let _ = self
                .advance_contiguous_thread_seen_cursor_tx(&mut *tx, &ctx.thread_id, conv_addr, now)
                .await?;
        }

        let total_eligible = all_eligible.len();
        let mut kept_rev = Vec::new();
        let mut total_bytes = 0usize;
        for p in all_eligible.into_iter().rev() {
            let p_bytes = p.body.len();
            if kept_rev.len() >= MAX_THREAD_CONTEXT_POSTS
                || (!kept_rev.is_empty() && total_bytes + p_bytes > MAX_THREAD_CONTEXT_BYTES)
            {
                break;
            }
            total_bytes += p_bytes;
            kept_rev.push(p);
        }
        kept_rev.reverse();
        let omitted_count = (total_eligible - kept_rev.len()) as u64;
        let collab_note = (!ctx.trigger_is_mention) || ctx.triggered_by_agent;
        Ok(Ok((kept_rev, omitted_count, collab_note)))
    }

    /// Roll back ONLY passive bundled correspondence and `thread_context` when a Turn terminates
    /// before `checkpoint_seq = 0` commits `claimed -> running` (§4.2).
    async fn rollback_unstarted_turn_context_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        snap: &InputSnapshot,
        conv_addr: &Address,
        now: DateTime<Utc>,
        mark_result_wake_failed: bool,
    ) -> FedResult<()> {
        let turn_id_str = turn_id.to_string();
        let conv_str = conv_addr.as_canonical();

        if !snap.included_delivery_seqs.is_empty() {
            let mut min_seq: Option<i64> = None;
            for &seq_u64 in &snap.included_delivery_seqs {
                let seq = seq_u64 as i64;
                min_seq = Some(min_seq.map_or(seq, |m| m.min(seq)));
                let row = sqlx::query(
                    "SELECT included_in_turn_id, kind, delivery_role
                     FROM fed_mailbox_deliveries WHERE seq = $1",
                )
                .bind(seq)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(r) = row {
                    let incl: Option<String> = r.get(0);
                    let kind: String = r.get(1);
                    let role: String = r.get(2);
                    if incl.as_deref() == Some(turn_id_str.as_str()) {
                        if mark_result_wake_failed
                            && snap.request_id.is_none()
                            && kind == "result"
                            && role == "to"
                        {
                            sqlx::query(
                                "UPDATE fed_mailbox_deliveries SET wake_attempted = 1 WHERE seq = $1",
                            )
                            .bind(seq)
                            .execute(&mut *tx)
                            .await?;
                        } else {
                            sqlx::query(
                                "UPDATE fed_mailbox_deliveries SET included_in_turn_id = NULL WHERE seq = $1",
                            )
                            .bind(seq)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                }
            }
            if let Some(mseq) = min_seq {
                sqlx::query(
                    "UPDATE fed_correspondents
                     SET mailbox_cursor = MIN(mailbox_cursor, $3)
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(&conv_str)
                .bind((mseq - 1).max(0))
                .execute(&mut *tx)
                .await?;
                let new_cursor = self
                    .advance_contiguous_mailbox_cursor_tx(&mut *tx, conv_addr, now)
                    .await?;
                sqlx::query(
                    "UPDATE fed_correspondents
                     SET mailbox_cursor = $3
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(&conv_str)
                .bind(new_cursor)
                .execute(&mut *tx)
                .await?;
            }
        }

        if let Some(thread_id) = studio_thread_id_from_snapshot(snap)
            && !is_ephemeral_btw_wake_mode(&studio_wake_mode_from_snapshot(snap))
            && !snap.thread_context.is_empty()
            && let Some(part_row) = sqlx::query(
                "SELECT last_seen_post_seq, consumed_post_seqs
                 FROM studio_thread_participants
                 WHERE thread_id = $1 AND address = $2",
            )
            .bind(&thread_id)
            .bind(&conv_str)
            .fetch_optional(&mut *tx)
            .await?
        {
            let cur_last_seen: i64 = part_row.get(0);
            let mut consumed: BTreeSet<i64> =
                serde_json::from_str::<Vec<i64>>(part_row.get::<&str, _>(1))
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
            let mut min_ctx_seq: Option<i64> = None;
            for p in &snap.thread_context {
                let s = p.seq as i64;
                consumed.remove(&s);
                min_ctx_seq = Some(min_ctx_seq.map_or(s, |m| m.min(s)));
            }
            if let Some(mctx) = min_ctx_seq {
                let rolled_cursor = cur_last_seen.min((mctx - 1).max(0));
                let consumed_vec: Vec<i64> = consumed.into_iter().collect();
                let consumed_json = to_json(&consumed_vec)?;
                sqlx::query(
                    "UPDATE studio_thread_participants
                     SET last_seen_post_seq = $3, consumed_post_seqs = $4, updated_at = $5
                     WHERE thread_id = $1 AND address = $2",
                )
                .bind(&thread_id)
                .bind(&conv_str)
                .bind(rolled_cursor)
                .bind(&consumed_json)
                .bind(dt_to_ms(now))
                .execute(&mut *tx)
                .await?;
                let _ = self
                    .advance_contiguous_thread_seen_cursor_tx(&mut *tx, &thread_id, conv_addr, now)
                    .await?;
            }
        }

        Ok(())
    }

    /// **THE ONE ADMISSION OPERATION** (§4.3).
    pub async fn admit_next_turn(
        &self,
        conv_address: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<Option<Uuid>> {
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;
        let admitted = self
            .admit_next_turn_with_effects_tx(&mut *tx, conv_address, now, &mut effects)
            .await?;
        tx.commit().await?;
        effects.apply(self);
        Ok(admitted)
    }

    pub(crate) async fn admit_next_turn_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_address: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<Option<Uuid>> {
        let mut effects = PostCommitEffects::default();
        let admitted = self
            .admit_next_turn_with_effects_tx(&mut *tx, conv_address, now, &mut effects)
            .await?;
        if admitted.is_some() {
            for h in &effects.notify_harnesses {
                self.notify_turn_queued_for_harness(h);
            }
            if effects.notify_turns_all {
                self.notify_turn_queued();
            }
            self.refresh_deadline_timer();
        }
        if effects.notify_outbox {
            self.notify_outbox();
        }
        Ok(admitted)
    }

    pub(crate) async fn admit_next_turn_with_effects_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_address: &Address,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<Option<Uuid>> {
        loop {
            let Some(conv) = load_active_agent_by_identity_tx(tx, self.site_id(), conv_address).await? else {
                return Ok(None);
            };
            let conv_str = conv.address.as_canonical();

            let active_exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (
                    SELECT 1 FROM fed_turns
                    WHERE site_id = $1 AND conversation_address = $2
                      AND status IN ('queued', 'claimed', 'running', 'reconciling')
                )",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if active_exists {
                return Ok(None);
            }

            let now_ms = dt_to_ms(now);
            let candidate_rows = sqlx::query(
                "SELECT pr.id, pr.delivery_seq, pr.origin_site, pr.message_id,
                        pr.original_from, pr.target_address, pr.local_studio_ctx,
                        pr.current_revision, pr.effective_payload, pr.effective_attachments,
                        pr.authorized_content_hash, pr.permission_auth
                 FROM fed_pending_requests pr
                 WHERE pr.site_id = $1
                   AND COALESCE(pr.conversation_address, pr.target_address) = $2
                   AND pr.status = 'waiting'
                   AND (pr.expires_at IS NULL OR pr.expires_at > $3)
                   AND NOT EXISTS (
                       SELECT 1 FROM fed_holds h
                       WHERE h.site_id = pr.site_id
                         AND h.pending_request_id = pr.id
                         AND h.status = 'pending'
                   )
                 ORDER BY pr.created_at ASC, pr.delivery_seq ASC",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(now_ms)
            .fetch_all(&mut *tx)
            .await?;

            let mut chosen = None;
            for row in candidate_rows {
                let pr_id = parse_uuid(row.get::<&str, _>(0))?;
                if self
                    .pending_causal_ancestors_for_request_tx(&mut *tx, pr_id, &conv.address)
                    .await?
                {
                    continue;
                }
                chosen = Some(row);
                break;
            }

            let Some(pr_row) = chosen else {
                return self
                    .try_admit_result_wake_tx(&mut *tx, &conv, now, effects)
                    .await;
            };

            let pr_id_str: String = pr_row.get(0);
            let pr_id = parse_uuid(&pr_id_str)?;
            let delivery_seq: i64 = pr_row.get(1);
            let origin_site: String = pr_row.get(2);
            let origin_message_id: String = pr_row.get(3);
            let original_from = Address::from_str(pr_row.get::<&str, _>(4))?;
            let target_address = Address::from_str(pr_row.get::<&str, _>(5))?;
            let local_studio_ctx_raw: Option<String> = pr_row.get(6);
            let current_revision: i64 = pr_row.get(7);
            let effective_payload: Payload =
                serde_json::from_str(pr_row.get::<&str, _>(8)).map_err(anyhow::Error::from)?;
            let effective_attachments: Vec<AttachmentManifest> =
                serde_json::from_str(pr_row.get::<&str, _>(9)).map_err(anyhow::Error::from)?;
            let authorized_content_hash: String = pr_row.get(10);
            let permission_auth: PermissionAuthorization =
                serde_json::from_str(pr_row.get::<&str, _>(11)).map_err(anyhow::Error::from)?;

            let studio_ctx: Option<StudioWakeContext> = match local_studio_ctx_raw.as_deref() {
                Some(raw) if !raw.trim().is_empty() && raw.trim() != "null" => {
                    Some(serde_json::from_str(raw).map_err(anyhow::Error::from)?)
                }
                _ => None,
            };

            let (thread_context, omitted_count, studio_collab_note) = if let Some(ref sctx) = studio_ctx {
                match self
                    .select_and_consume_thread_context_tx(
                        &mut *tx,
                        &conv.address,
                        conv.hold_inbound,
                        sctx,
                        now,
                    )
                    .await?
                {
                    Ok(res) => res,
                    Err(()) => {
                        sqlx::query(
                            "UPDATE fed_pending_requests
                             SET status = 'withdrawn', updated_at = $2
                             WHERE id = $1",
                        )
                        .bind(&pr_id_str)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        self.invalidate_open_holds_tx(&mut *tx, pr_id, now).await?;
                        if let Some(upd) = self
                            .finalize_pre_admission_thread_run_tx(
                                &mut *tx,
                                pr_id,
                                "cancelled",
                                "Participant removed from Thread",
                                now,
                            )
                            .await?
                        {
                            effects.push_run_update(upd);
                        }
                        if self
                            .sync_origin_delivery_and_optional_peer_receipt_tx(
                                &mut *tx, pr_id, true, None, now,
                            )
                            .await?
                        {
                            effects.notify_outbox = true;
                        }
                        continue;
                    }
                }
            } else {
                (Vec::new(), 0u64, false)
            };

            let correspondence = self
                .collect_eligible_correspondence_tx(&mut *tx, &conv.address, conv.mailbox_cursor, Some(delivery_seq), now)
                .await?;
            let included_seqs: Vec<u64> = correspondence.iter().map(|c| c.seq).collect();

            let turn_id = new_uuid_v4();
            let turn_id_str = turn_id.hyphenated().to_string();

            sqlx::query(
                "UPDATE fed_mailbox_deliveries SET included_in_turn_id = $1 WHERE seq = $2",
            )
            .bind(&turn_id_str)
            .bind(delivery_seq)
            .execute(&mut *tx)
            .await?;
            for c in &correspondence {
                sqlx::query(
                    "UPDATE fed_mailbox_deliveries SET included_in_turn_id = $1 WHERE seq = $2",
                )
                .bind(&turn_id_str)
                .bind(c.seq as i64)
                .execute(&mut *tx)
                .await?;
            }

            let cursor_after = self
                .advance_contiguous_mailbox_cursor_tx(&mut *tx, &conv.address, now)
                .await?;
            sqlx::query(
                "UPDATE fed_correspondents
                 SET mailbox_cursor = $3, updated_at = $4
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(cursor_after)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            let raw_snapshot = InputSnapshot {
                request_id: Some(pr_id),
                origin_site: origin_site.clone(),
                origin_message_id: origin_message_id.clone(),
                from: original_from,
                target_address,
                conversation_address: conv.address.clone(),
                revision: current_revision as u64,
                content_hash: authorized_content_hash,
                payload: effective_payload,
                attachments: effective_attachments,
                correspondence,
                thread_context,
                omitted_thread_context_count: omitted_count,
                studio_collaboration_note: studio_collab_note,
                permission_auth,
                included_delivery_seqs: included_seqs.clone(),
                mailbox_cursor_after: cursor_after as u64,
                session_recovery_count: 0,
            };

            let snapshot = match self
                .revalidate_turn_execution_metadata_tx(&mut *tx, &raw_snapshot, &conv.address, now)
                .await?
            {
                RevalidateMetadataResult::Ok(s) => s,
                RevalidateMetadataResult::ParticipantEvicted(_) => {
                    self.rollback_unstarted_turn_context_tx(
                        &mut *tx,
                        turn_id,
                        &raw_snapshot,
                        &conv.address,
                        now,
                        false,
                    )
                    .await?;
                    sqlx::query(
                        "UPDATE fed_pending_requests
                         SET status = 'withdrawn', updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&pr_id_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    self.invalidate_open_holds_tx(&mut *tx, pr_id, now).await?;
                    if let Some(upd) = self
                        .finalize_pre_admission_thread_run_tx(
                            &mut *tx,
                            pr_id,
                            "cancelled",
                            "Participant removed from Thread",
                            now,
                        )
                        .await?
                    {
                        effects.push_run_update(upd);
                    }
                    if self
                        .sync_origin_delivery_and_optional_peer_receipt_tx(
                            &mut *tx, pr_id, true, None, now,
                        )
                        .await?
                    {
                        effects.notify_outbox = true;
                    }
                    continue;
                }
            };

            let snapshot_str = to_json(&snapshot)?;
            let included_seqs_str = to_json(&included_seqs)?;

            sqlx::query(
                "INSERT INTO fed_turns
                    (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                     input_snapshot, included_delivery_seqs, mailbox_cursor_after, status, unstarted_requeue_count)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'queued', 0)",
            )
            .bind(&turn_id_str)
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(&pr_id_str)
            .bind(&origin_site)
            .bind(&origin_message_id)
            .bind(&snapshot_str)
            .bind(&included_seqs_str)
            .bind(cursor_after)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE fed_pending_requests
                 SET status = 'admitted', conversation_address = $2, admitted_turn_id = $3,
                     updated_at = $4
                 WHERE id = $1",
            )
            .bind(&pr_id_str)
            .bind(&conv_str)
            .bind(&turn_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            if studio_ctx.is_some() {
                sqlx::query(
                    "UPDATE studio_thread_runs
                     SET turn_id = $2, stream_preview = NULL
                     WHERE pending_request_id = $1 AND status = 'running'",
                )
                .bind(&pr_id_str)
                .bind(&turn_id_str)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE studio_thread_fuse_drafts
                     SET turn_id = $2
                     WHERE pending_request_id = $1 AND status = 'drafting'",
                )
                .bind(&pr_id_str)
                .bind(&turn_id_str)
                .execute(&mut *tx)
                .await?;
                if let Some(upd) = self.load_run_update_for_turn_tx(&mut *tx, turn_id).await? {
                    effects.push_run_update(upd);
                }
            }

            if self
                .sync_origin_delivery_and_optional_peer_receipt_tx(
                    &mut *tx, pr_id, true, None, now,
                )
                .await?
            {
                effects.notify_outbox = true;
            }
            effects.notify_harness(&conv.harness);
            return Ok(Some(turn_id));
        }
    }

    async fn try_admit_result_wake_tx(
        &self,
        tx: &mut SqliteConnection,
        conv: &AgentRecord,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<Option<Uuid>> {
        if !self.config.auto_wake_on_result {
            return Ok(None);
        }
        let conv_str = conv.address.as_canonical();
        let suffix_like = conv
            .address
            .id
            .as_deref()
            .map(|id| format!("%@{}~{}", conv.address.site, id));
        let candidate_rows = sqlx::query(
            "SELECT seq, COALESCE(bound_child_address, local_recipient)
             FROM fed_mailbox_deliveries
             WHERE site_id = $1
               AND (COALESCE(bound_child_address, local_recipient) = $2
                    OR ($3 IS NOT NULL AND LOWER(COALESCE(bound_child_address, local_recipient)) LIKE LOWER($3)))
               AND seq > $4
               AND kind = 'result'
               AND delivery_role = 'to'
               AND wake_attempted = 0
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(suffix_like.as_deref())
        .bind(conv.mailbox_cursor)
        .fetch_all(&mut *tx)
        .await?;

        let mut has_eligible_result = false;
        for row in candidate_rows {
            let seq: i64 = row.get(0);
            let eff_addr_str: String = row.get(1);
            if Address::from_str(&eff_addr_str)
                .ok()
                .is_none_or(|a| !a.same_account_id(&conv.address))
            {
                continue;
            }
            if self.is_eligible_correspondence_tx(&mut *tx, seq, now).await? {
                has_eligible_result = true;
                break;
            }
        }
        if !has_eligible_result {
            return Ok(None);
        }

        let correspondence = self
            .collect_eligible_correspondence_tx(&mut *tx, &conv.address, conv.mailbox_cursor, None, now)
            .await?;
        if correspondence.is_empty() {
            return Ok(None);
        }
        let included_seqs: Vec<u64> = correspondence.iter().map(|c| c.seq).collect();

        let turn_id = new_uuid_v4();
        let turn_id_str = turn_id.hyphenated().to_string();
        for c in &correspondence {
            sqlx::query(
                "UPDATE fed_mailbox_deliveries SET included_in_turn_id = $1 WHERE seq = $2",
            )
            .bind(&turn_id_str)
            .bind(c.seq as i64)
            .execute(&mut *tx)
            .await?;
        }

        let cursor_after = self
            .advance_contiguous_mailbox_cursor_tx(&mut *tx, &conv.address, now)
            .await?;
        let now_ms = dt_to_ms(now);
        sqlx::query(
            "UPDATE fed_correspondents
             SET mailbox_cursor = $3, updated_at = $4
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(cursor_after)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let worker_policy = self
            .sync_worker_policy_state_tx(&mut *tx, &conv.worker_address, now)
            .await?;
        let configured_perm = self
            .resolve_configured_permission_tx(&mut *tx, &conv.address, now)
            .await?;
        let default_perm_auth = PermissionAuthorization {
            requested_override: None,
            authorized_perm: configured_perm.to_owned(),
            gate_approved: false,
            escalation_authorized: false,
            requester: conv.address.clone(),
            authorized_at: now,
            agent_policy_version: conv.permission_policy_version as u64,
            worker_policy_version: worker_policy.permission_policy_version,
        };

        let raw_snapshot = InputSnapshot {
            request_id: None,
            origin_site: self.site_id().to_owned(),
            origin_message_id: String::new(),
            from: conv.address.clone(),
            target_address: conv.address.clone(),
            conversation_address: conv.address.clone(),
            revision: 0,
            content_hash: String::new(),
            payload: Payload {
                text: String::new(),
                model: if conv.model.trim().is_empty() {
                    None
                } else {
                    Some(conv.model.clone())
                },
                harness: Some(conv.harness.clone()),
                outcome: None,
                turn_id: None,
                request_message_id: None,
                metadata: Value::Object(Map::new()),
            },
            attachments: Vec::new(),
            correspondence,
            thread_context: Vec::new(),
            omitted_thread_context_count: 0,
            studio_collaboration_note: false,
            permission_auth: default_perm_auth,
            included_delivery_seqs: included_seqs.clone(),
            mailbox_cursor_after: cursor_after as u64,
            session_recovery_count: 0,
        };

        let snapshot = match self
            .revalidate_turn_execution_metadata_tx(&mut *tx, &raw_snapshot, &conv.address, now)
            .await?
        {
            RevalidateMetadataResult::Ok(s) => s,
            RevalidateMetadataResult::ParticipantEvicted(_) => raw_snapshot,
        };

        let snapshot_str = to_json(&snapshot)?;
        let included_seqs_str = to_json(&included_seqs)?;
        sqlx::query(
            "INSERT INTO fed_turns
                (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                 input_snapshot, included_delivery_seqs, mailbox_cursor_after, status, unstarted_requeue_count)
             VALUES ($1, $2, $3, NULL, $4, '', $5, $6, $7, 'queued', 0)",
        )
        .bind(&turn_id_str)
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(self.site_id())
        .bind(&snapshot_str)
        .bind(&included_seqs_str)
        .bind(cursor_after)
        .execute(&mut *tx)
        .await?;

        effects.notify_harness(&conv.harness);
        Ok(Some(turn_id))
    }

    async fn collect_eligible_correspondence_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_addr: &Address,
        mailbox_cursor: i64,
        exclude_seq: Option<i64>,
        now: DateTime<Utc>,
    ) -> FedResult<Vec<CorrespondenceItem>> {
        let conv_str = conv_addr.as_canonical();
        let suffix_like = conv_addr
            .id
            .as_deref()
            .map(|id| format!("%@{}~{}", conv_addr.site, id));
        let rows = sqlx::query(
            "SELECT md.seq, md.origin_site, md.message_id, md.from_address,
                    md.delivery_role, md.kind, e.envelope_json, md.received_at,
                    COALESCE(md.bound_child_address, md.local_recipient) AS eff_addr,
                    md.effective_payload, md.effective_attachments
             FROM fed_mailbox_deliveries md
             JOIN fed_envelopes e
               ON e.site_id = md.site_id
              AND e.origin_site = md.origin_site
              AND e.message_id = md.message_id
             WHERE md.site_id = $1
               AND (COALESCE(md.bound_child_address, md.local_recipient) = $2
                    OR ($3 IS NOT NULL AND LOWER(COALESCE(md.bound_child_address, md.local_recipient)) LIKE LOWER($3)))
               AND md.seq > $4
               AND ($5 IS NULL OR md.seq <> $5)
             ORDER BY md.seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(suffix_like.as_deref())
        .bind(mailbox_cursor)
        .bind(exclude_seq)
        .fetch_all(&mut *tx)
        .await?;

        let mut items = Vec::new();
        for row in rows {
            let eff_addr_str: String = row.get(8);
            if Address::from_str(&eff_addr_str)
                .ok()
                .is_none_or(|a| !a.same_account_id(conv_addr))
            {
                continue;
            }
            let seq: i64 = row.get(0);
            if !self.is_eligible_correspondence_tx(&mut *tx, seq, now).await? {
                continue;
            }
            let origin_site: String = row.get(1);
            let message_id: String = row.get(2);
            let from = Address::from_str(row.get::<&str, _>(3))?;
            let delivery_role: String = row.get(4);
            let kind = MessageKind::from_str(row.get::<&str, _>(5))?;
            let env: Envelope =
                serde_json::from_str(row.get::<&str, _>(6)).map_err(anyhow::Error::from)?;
            let received_at = ms_to_dt(row.get(7));
            let payload = match row.get::<Option<String>, _>(9) {
                Some(raw) => serde_json::from_str(&raw).map_err(anyhow::Error::from)?,
                None => env.payload,
            };
            let attachments = match row.get::<Option<String>, _>(10) {
                Some(raw) => serde_json::from_str(&raw).map_err(anyhow::Error::from)?,
                None => env.attachments,
            };
            items.push(CorrespondenceItem {
                seq: seq as u64,
                origin_site,
                message_id,
                from,
                delivery_role,
                kind,
                payload,
                attachments,
                issued_at: env.issued_at,
                received_at,
            });
        }
        Ok(items)
    }

    pub async fn materialize_expired_state(
        &self,
        scope: ExpiryScope,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;
        self.materialize_expired_state_with_effects_tx(&mut *tx, scope, now, &mut effects)
            .await?;
        tx.commit().await?;
        effects.apply(self);
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) async fn materialize_expired_state_conv_tx(
        &self,
        tx: &mut SqliteConnection,
        scope_conv: Option<&str>,
        now_ms: i64,
    ) -> FedResult<()> {
        let scope = match scope_conv {
            Some(raw) => ExpiryScope::Conversation(Address::from_str(raw)?),
            None => ExpiryScope::All,
        };
        self.materialize_expired_state_tx(&mut *tx, scope, ms_to_dt(now_ms))
            .await
    }

    pub(crate) async fn materialize_expired_state_tx(
        &self,
        tx: &mut SqliteConnection,
        scope: ExpiryScope,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let mut effects = PostCommitEffects::default();
        self.materialize_expired_state_with_effects_tx(&mut *tx, scope, now, &mut effects)
            .await?;
        effects.apply(self);
        Ok(())
    }

    async fn materialize_expired_state_with_effects_tx(
        &self,
        tx: &mut SqliteConnection,
        scope: ExpiryScope,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(now);
        let (scope_conv, scope_harness) = match &scope {
            ExpiryScope::All => (None, None),
            ExpiryScope::Conversation(addr) => (Some(addr.as_canonical()), None),
            ExpiryScope::Harness(h) => (None, Some(h.as_str())),
        };

        // 1. Expired unstarted 'claimed' Attempts (current_attempt_id == att.id and status == 'claimed' and lease_expires_at <= now):
        let unstarted_rows = sqlx::query(
            "SELECT a.id, a.turn_id, a.harness,
                    t.conversation_address, t.request_id, t.input_snapshot,
                    t.unstarted_requeue_count, t.cancel_requested_at, t.cancel_reason
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.current_attempt_id = a.id
             WHERE a.site_id = $1
               AND a.status = 'claimed'
               AND a.lease_expires_at <= $2
               AND ($3 IS NULL OR t.conversation_address = $3)
               AND ($4 IS NULL OR a.harness = $4)",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(&scope_conv)
        .bind(scope_harness)
        .fetch_all(&mut *tx)
        .await?;

        for row in unstarted_rows {
            let att_id_str: String = row.get(0);
            let turn_id_str: String = row.get(1);
            let turn_id = parse_uuid(&turn_id_str)?;
            let harness: String = row.get(2);
            let conv_addr = Address::from_str(row.get::<&str, _>(3))?;
            let request_id = row
                .get::<Option<String>, _>(4)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let snap: InputSnapshot =
                serde_json::from_str(row.get::<&str, _>(5)).map_err(anyhow::Error::from)?;
            let requeue_count: i64 = row.get(6);
            let cancel_requested = row.get::<Option<i64>, _>(7).is_some();
            let cancel_reason: Option<String> = row.get(8);

            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = 'expired_requeued', finished_at = $2, agent_token_hash = NULL
                 WHERE id = $1",
            )
            .bind(&att_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            if cancel_requested {
                let reason = cancel_reason
                    .as_deref()
                    .unwrap_or("Cancelled before execution");
                sqlx::query(
                    "UPDATE fed_turns
                     SET status = 'cancelled', current_attempt_id = NULL,
                         outcome_summary = $2, finished_at = $3, updated_at = $3
                     WHERE id = $1",
                )
                .bind(&turn_id_str)
                .bind(reason)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                self.rollback_unstarted_turn_context_tx(
                    &mut *tx, turn_id, &snap, &conv_addr, now, false,
                )
                .await?;
                if let Some(upd) = self
                    .finalize_active_thread_run_tx(&mut *tx, turn_id, "cancelled", reason, None, now)
                    .await?
                {
                    effects.push_run_update(upd);
                }
                if request_id.is_some() && !is_studio_turn(&snap) {
                    self.emit_result_status_envelope_tx(
                        &mut *tx,
                        turn_id,
                        TurnOutcome::Cancelled,
                        "",
                        &[],
                        now,
                        effects,
                    )
                    .await?;
                }
                let _ = self
                    .admit_next_turn_with_effects_tx(&mut *tx, &conv_addr, now, effects)
                    .await?;
            } else if requeue_count + 1 > MAX_UNSTARTED_REQUEUES {
                let summary = "Exceeded maximum unstarted claim requeues";
                sqlx::query(
                    "UPDATE fed_turns
                     SET status = 'failed', current_attempt_id = NULL,
                         outcome_summary = $2, finished_at = $3, updated_at = $3
                     WHERE id = $1",
                )
                .bind(&turn_id_str)
                .bind(summary)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                self.rollback_unstarted_turn_context_tx(
                    &mut *tx, turn_id, &snap, &conv_addr, now, true,
                )
                .await?;
                if let Some(upd) = self
                    .finalize_active_thread_run_tx(&mut *tx, turn_id, "failed", summary, None, now)
                    .await?
                {
                    effects.push_run_update(upd);
                }
                if request_id.is_some() && !is_studio_turn(&snap) {
                    self.emit_result_status_envelope_tx(
                        &mut *tx,
                        turn_id,
                        TurnOutcome::Failed,
                        "",
                        &[],
                        now,
                        effects,
                    )
                    .await?;
                }
                let _ = self
                    .admit_next_turn_with_effects_tx(&mut *tx, &conv_addr, now, effects)
                    .await?;
            } else {
                sqlx::query(
                    "UPDATE fed_turns
                     SET status = 'queued', current_attempt_id = NULL,
                         unstarted_requeue_count = unstarted_requeue_count + 1,
                         updated_at = $2
                     WHERE id = $1",
                )
                .bind(&turn_id_str)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                if let Some(upd) = self.load_run_update_for_turn_tx(&mut *tx, turn_id).await? {
                    effects.push_run_update(upd);
                }
                effects.notify_harness(&harness);
            }
            effects.refresh_deadline = true;
        }

        // 2. Expired started 'running' Attempts -> 'expired_reconciling' / Turn 'reconciling'
        let started_rows = sqlx::query(
            "SELECT a.id, a.turn_id
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.current_attempt_id = a.id
             WHERE a.site_id = $1
               AND a.status = 'running'
               AND a.lease_expires_at <= $2
               AND ($3 IS NULL OR t.conversation_address = $3)
               AND ($4 IS NULL OR a.harness = $4)",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(&scope_conv)
        .bind(scope_harness)
        .fetch_all(&mut *tx)
        .await?;

        for row in started_rows {
            let att_id_str: String = row.get(0);
            let turn_id_str: String = row.get(1);
            let turn_id = parse_uuid(&turn_id_str)?;
            sqlx::query("UPDATE fed_turn_attempts SET status = 'expired_reconciling' WHERE id = $1")
                .bind(&att_id_str)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE fed_turns SET status = 'reconciling', updated_at = $2 WHERE id = $1",
            )
            .bind(&turn_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if let Some(upd) = self.load_run_update_for_turn_tx(&mut *tx, turn_id).await? {
                effects.push_run_update(upd);
            }
            effects.refresh_deadline = true;
        }

        // 3. Expired pending requests (status in {'held', 'waiting'} and expires_at <= now):
        let expired_prs = sqlx::query(
            "SELECT pr.id, COALESCE(pr.conversation_address, pr.target_address)
             FROM fed_pending_requests pr
             WHERE pr.site_id = $1
               AND pr.status IN ('held', 'waiting')
               AND pr.expires_at IS NOT NULL
               AND pr.expires_at <= $2
               AND ($3 IS NULL OR COALESCE(pr.conversation_address, pr.target_address) = $3)
               AND ($4 IS NULL OR EXISTS (
                   SELECT 1 FROM studio_agents sa
                   WHERE sa.site_id = pr.site_id
                     AND sa.address = COALESCE(pr.conversation_address, pr.target_address)
                     AND sa.harness = $4
               ))",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(&scope_conv)
        .bind(scope_harness)
        .fetch_all(&mut *tx)
        .await?;

        for row in expired_prs {
            let pr_id = parse_uuid(row.get::<&str, _>(0))?;
            let conv_addr = Address::from_str(row.get::<&str, _>(1))?;
            sqlx::query(
                "UPDATE fed_pending_requests SET status = 'expired', updated_at = $2 WHERE id = $1",
            )
            .bind(pr_id.hyphenated().to_string())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            self.invalidate_open_holds_tx(&mut *tx, pr_id, now).await?;
            if let Some(upd) = self
                .finalize_pre_admission_thread_run_tx(
                    &mut *tx,
                    pr_id,
                    "expired",
                    "Request expired before admission",
                    now,
                )
                .await?
            {
                effects.push_run_update(upd);
            }
            if self
                .sync_origin_delivery_and_optional_peer_receipt_tx(&mut *tx, pr_id, true, None, now)
                .await?
            {
                effects.notify_outbox = true;
            }
            let new_cursor = self
                .advance_contiguous_mailbox_cursor_tx(&mut *tx, &conv_addr, now)
                .await?;
            sqlx::query(
                "UPDATE fed_correspondents SET mailbox_cursor = $3 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(conv_addr.as_canonical())
            .bind(new_cursor)
            .execute(&mut *tx)
            .await?;
            effects.refresh_deadline = true;
        }

        // 4. Expired standalone passive GateHolds (pending_request_id IS NULL and expires_at <= now):
        let expired_holds = sqlx::query(
            "SELECT h.id, h.target_address
             FROM fed_holds h
             WHERE h.site_id = $1
               AND h.status = 'pending'
               AND h.pending_request_id IS NULL
               AND h.expires_at IS NOT NULL
               AND h.expires_at <= $2
               AND ($3 IS NULL OR h.target_address = $3)
               AND ($4 IS NULL OR EXISTS (
                   SELECT 1 FROM studio_agents sa
                   WHERE sa.site_id = h.site_id AND sa.address = h.target_address AND sa.harness = $4
               ))",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(&scope_conv)
        .bind(scope_harness)
        .fetch_all(&mut *tx)
        .await?;

        for row in expired_holds {
            let hold_id_str: String = row.get(0);
            let conv_addr = Address::from_str(row.get::<&str, _>(1))?;
            sqlx::query(
                "UPDATE fed_holds SET status = 'invalidated', decided_at = $2 WHERE id = $1",
            )
            .bind(&hold_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            let new_cursor = self
                .advance_contiguous_mailbox_cursor_tx(&mut *tx, &conv_addr, now)
                .await?;
            sqlx::query(
                "UPDATE fed_correspondents SET mailbox_cursor = $3 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(conv_addr.as_canonical())
            .bind(new_cursor)
            .execute(&mut *tx)
            .await?;
            let _ = self
                .admit_next_turn_with_effects_tx(&mut *tx, &conv_addr, now, effects)
                .await?;
            effects.refresh_deadline = true;
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Claim & Persistent HarnessWorkerLease (§5.1)
    // -----------------------------------------------------------------------

    pub async fn claim_turn_wait(&self, req: ClaimTurnRequest) -> FedResult<Option<ClaimedTurn>> {
        let wait_ms = req.wait_ms.min(25_000);
        if req.worker_id.trim().is_empty() || req.harness.trim().is_empty() {
            return Err(FedError::BadRequest(
                "worker_id and harness must be non-empty".into(),
            ));
        }
        let wait_secs = (wait_ms + 999) / 1000;
        let lease_secs = req.lease_seconds.clamp(1, 3600);

        // 1. Pre-wait fencing + immediate claim attempt.
        let now = Utc::now();
        let hold_until = now + ChronoDuration::seconds(wait_secs as i64 + CLAIM_HOLD_MARGIN_SECS);
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::Harness(req.harness.clone()),
            now,
            &mut effects,
        )
        .await?;
        self.check_and_acquire_harness_lease_tx(
            &mut *tx,
            &req.harness,
            req.worker_instance_id,
            &req.worker_id,
            hold_until,
            now,
            &mut effects,
        )
        .await?;
        let immediate = self
            .try_claim_queued_turn_in_tx(&mut *tx, &req, lease_secs, now, &mut effects)
            .await?;
        tx.commit().await?;
        effects.apply(self);
        if let Some(claimed) = immediate {
            return Ok(Some(claimed));
        }

        if wait_ms == 0 {
            return Ok(None);
        }

        // 2. Bounded single long-poll wait. Dropping this future on client disconnect aborts
        //    before phase 2 runs, so no post-wait lease extension is issued.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        let harness_notify = self.turn_notify_for_harness(&req.harness);
        loop {
            let notified = harness_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let after_wait = Utc::now();
            let post_hold_until = after_wait + ChronoDuration::seconds(CLAIM_HOLD_MARGIN_SECS);
            let mut effects2 = PostCommitEffects::default();
            let mut tx2 = self.db.begin_write().await?;
            self.materialize_expired_state_with_effects_tx(
                &mut *tx2,
                ExpiryScope::Harness(req.harness.clone()),
                after_wait,
                &mut effects2,
            )
            .await?;
            self.check_and_acquire_harness_lease_tx(
                &mut *tx2,
                &req.harness,
                req.worker_instance_id,
                &req.worker_id,
                post_hold_until,
                after_wait,
                &mut effects2,
            )
            .await?;
            if let Some(claimed) = self
                .try_claim_queued_turn_in_tx(&mut *tx2, &req, lease_secs, after_wait, &mut effects2)
                .await?
            {
                tx2.commit().await?;
                effects2.apply(self);
                return Ok(Some(claimed));
            }

            if tokio::time::Instant::now() >= deadline {
                self.extend_harness_worker_lease_if_owned_tx(
                    &mut *tx2,
                    &req.harness,
                    req.worker_instance_id,
                    Some(&req.worker_id),
                    post_hold_until,
                    after_wait,
                )
                .await?;
                tx2.commit().await?;
                effects2.apply(self);
                return Ok(None);
            }
            tx2.commit().await?;
            effects2.apply(self);

            tokio::select! {
                _ = &mut notified => continue,
                _ = tokio::time::sleep_until(deadline) => {
                    let final_now = Utc::now();
                    let final_hold = final_now + ChronoDuration::seconds(CLAIM_HOLD_MARGIN_SECS);
                    let mut effects3 = PostCommitEffects::default();
                    let mut tx3 = self.db.begin_write().await?;
                    self.materialize_expired_state_with_effects_tx(
                        &mut *tx3,
                        ExpiryScope::Harness(req.harness.clone()),
                        final_now,
                        &mut effects3,
                    )
                    .await?;
                    self.check_and_acquire_harness_lease_tx(
                        &mut *tx3,
                        &req.harness,
                        req.worker_instance_id,
                        &req.worker_id,
                        final_hold,
                        final_now,
                        &mut effects3,
                    )
                    .await?;
                    let res = self
                        .try_claim_queued_turn_in_tx(&mut *tx3, &req, lease_secs, final_now, &mut effects3)
                        .await?;
                    if res.is_none() {
                        self.extend_harness_worker_lease_if_owned_tx(
                            &mut *tx3,
                            &req.harness,
                            req.worker_instance_id,
                            Some(&req.worker_id),
                            final_hold,
                            final_now,
                        )
                        .await?;
                    }
                    tx3.commit().await?;
                    effects3.apply(self);
                    return Ok(res);
                }
            }
        }
    }

    pub async fn claim_turn(&self, mut req: ClaimTurnRequest) -> FedResult<Option<ClaimedTurn>> {
        req.wait_ms = 0;
        self.claim_turn_wait(req).await
    }

    async fn check_and_acquire_harness_lease_tx(
        &self,
        tx: &mut SqliteConnection,
        harness: &str,
        worker_instance_id: Uuid,
        worker_id: &str,
        hold_until: DateTime<Utc>,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(now);
        let hold_ms = dt_to_ms(hold_until);
        let inst_str = worker_instance_id.hyphenated().to_string();

        let existing = sqlx::query(
            "SELECT worker_instance_id, lease_expires_at
             FROM fed_harness_worker_leases
             WHERE site_id = $1 AND harness = $2",
        )
        .bind(self.site_id())
        .bind(harness)
        .fetch_optional(&mut *tx)
        .await?;

        let newly_online = existing
            .as_ref()
            .is_none_or(|row| row.get::<i64, _>(1) <= now_ms);

        let mut existing_until = now_ms;
        if let Some(ref row) = existing {
            let reg_inst: String = row.get(0);
            let reg_exp: i64 = row.get(1);
            if reg_inst != inst_str && reg_exp > now_ms {
                return Err(FedError::conflict(format!(
                    "Another live worker owns harness '{harness}'"
                )));
            }
            if reg_inst == inst_str {
                existing_until = reg_exp;
            }
        }

        let rival_att: bool = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS (
                SELECT 1 FROM fed_turn_attempts
                WHERE site_id = $1 AND harness = $2
                  AND status IN ('claimed', 'running')
                  AND lease_expires_at > $3
                  AND worker_instance_id <> $4
            )",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(now_ms)
        .bind(&inst_str)
        .fetch_one(&mut *tx)
        .await?
            != 0;
        if rival_att {
            return Err(FedError::conflict(format!(
                "Another live worker owns active attempts on harness '{harness}'"
            )));
        }

        let max_att_lease: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(lease_expires_at)
             FROM fed_turn_attempts
             WHERE site_id = $1 AND harness = $2
               AND status IN ('claimed', 'running')
               AND worker_instance_id = $3",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(&inst_str)
        .fetch_one(&mut *tx)
        .await?;

        let new_lease_until = existing_until
            .max(max_att_lease.unwrap_or(now_ms))
            .max(hold_ms);

        sqlx::query(
            "INSERT INTO fed_harness_worker_leases
                (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (site_id, harness) DO UPDATE SET
                worker_instance_id = excluded.worker_instance_id,
                worker_id = excluded.worker_id,
                lease_expires_at = excluded.lease_expires_at,
                updated_at = excluded.updated_at",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(&inst_str)
        .bind(worker_id)
        .bind(new_lease_until)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        self.finalize_superseded_reconciling_turns_tx(&mut *tx, harness, &inst_str, now, effects)
            .await?;
        if newly_online {
            let in_managed_entries = self.config.worker_entries.iter().any(|e| {
                let h = e.harness.as_deref().unwrap_or(&e.name);
                h.eq_ignore_ascii_case(harness) || e.name.eq_ignore_ascii_case(harness)
            });
            let expected_addr = format!("{}@{}", harness.to_ascii_lowercase(), self.site_id());
            let in_correspondents: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (
                    SELECT 1 FROM fed_correspondents
                    WHERE site_id = $1
                      AND parent_service_address IS NULL
                      AND kind = 'service'
                      AND archived = 0
                      AND (LOWER(address) = $2 OR LOWER(COALESCE(last_harness, '')) = LOWER($3))
                )",
            )
            .bind(self.site_id())
            .bind(&expected_addr)
            .bind(harness)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if !in_managed_entries && !in_correspondents {
                effects.studio_events.push((
                    "worker_resources_updated".to_owned(),
                    None,
                    None,
                    json!({ "harness": harness }),
                ));
            }
        }
        Ok(())
    }

    async fn extend_harness_worker_lease_if_owned_tx(
        &self,
        tx: &mut SqliteConnection,
        harness: &str,
        worker_instance_id: Uuid,
        worker_id: Option<&str>,
        candidate_until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(now);
        let cand_ms = dt_to_ms(candidate_until);
        let inst_str = worker_instance_id.hyphenated().to_string();

        let existing = sqlx::query(
            "SELECT worker_instance_id, worker_id, lease_expires_at
             FROM fed_harness_worker_leases
             WHERE site_id = $1 AND harness = $2",
        )
        .bind(self.site_id())
        .bind(harness)
        .fetch_optional(&mut *tx)
        .await?;

        let mut existing_until = now_ms;
        let mut eff_worker_id = worker_id.unwrap_or("").to_owned();
        if let Some(ref row) = existing {
            let reg_inst: String = row.get(0);
            if reg_inst != inst_str {
                return Ok(());
            }
            if eff_worker_id.is_empty() {
                eff_worker_id = row.get(1);
            }
            existing_until = row.get(2);
        }

        let max_att_lease: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(lease_expires_at)
             FROM fed_turn_attempts
             WHERE site_id = $1 AND harness = $2
               AND status IN ('claimed', 'running')
               AND worker_instance_id = $3",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(&inst_str)
        .fetch_one(&mut *tx)
        .await?;

        let monotonic_until = existing_until
            .max(max_att_lease.unwrap_or(now_ms))
            .max(cand_ms);

        sqlx::query(
            "INSERT INTO fed_harness_worker_leases
                (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (site_id, harness) DO UPDATE SET
                worker_id = excluded.worker_id,
                lease_expires_at = excluded.lease_expires_at,
                updated_at = excluded.updated_at",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(&inst_str)
        .bind(&eff_worker_id)
        .bind(monotonic_until)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    async fn try_claim_queued_turn_in_tx(
        &self,
        tx: &mut SqliteConnection,
        req: &ClaimTurnRequest,
        lease_secs: i64,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<Option<ClaimedTurn>> {
        let now_ms = dt_to_ms(now);
        loop {
            let turn_row = sqlx::query(
                "SELECT t.id, t.conversation_address, t.origin_site, t.origin_message_id,
                        t.input_snapshot, t.request_id
                 FROM fed_turns t
                 JOIN studio_agents sa
                   ON sa.site_id = t.site_id AND sa.address = t.conversation_address
                 JOIN fed_correspondents fc
                   ON fc.site_id = t.site_id AND fc.address = t.conversation_address
                 WHERE t.site_id = $1
                   AND t.status = 'queued'
                   AND sa.harness = $2
                   AND sa.archived = 0
                   AND fc.archived = 0
                 ORDER BY t.created_at ASC, t.id ASC
                 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&req.harness)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(row) = turn_row else {
                return Ok(None);
            };

            let turn_id_str: String = row.get(0);
            let turn_id = parse_uuid(&turn_id_str)?;
            let conv_addr = Address::from_str(row.get::<&str, _>(1))?;
            let origin_site: String = row.get(2);
            let origin_message_id: String = row.get(3);
            let snap: InputSnapshot =
                serde_json::from_str(row.get::<&str, _>(4)).map_err(anyhow::Error::from)?;
            let request_id = row
                .get::<Option<String>, _>(5)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;

            let Some(conv) = load_active_agent_by_identity_tx(&mut *tx, self.site_id(), &conv_addr).await? else {
                continue;
            };
            // Verify conversation.harness_binding.harness matches strictly.
            if conv.harness_binding.harness != req.harness {
                continue;
            }

            let authorized_snapshot = match self
                .revalidate_turn_execution_metadata_tx(&mut *tx, &snap, &conv.address, now)
                .await?
            {
                RevalidateMetadataResult::Ok(s) => s,
                RevalidateMetadataResult::ParticipantEvicted(_) => {
                    let cancel_reason = "Participant removed from Thread";
                    sqlx::query(
                        "UPDATE fed_turns
                         SET status = 'cancelled', finished_at = $2, cancel_reason = $3,
                             outcome_summary = $3, updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&turn_id_str)
                    .bind(now_ms)
                    .bind(cancel_reason)
                    .execute(&mut *tx)
                    .await?;
                    self.rollback_unstarted_turn_context_tx(
                        &mut *tx,
                        turn_id,
                        &snap,
                        &conv.address,
                        now,
                        false,
                    )
                    .await?;
                    if let Some(upd) = self
                        .finalize_active_thread_run_tx(
                            &mut *tx,
                            turn_id,
                            "cancelled",
                            cancel_reason,
                            None,
                            now,
                        )
                        .await?
                    {
                        effects.push_run_update(upd);
                    }
                    if request_id.is_some() && !is_studio_turn(&snap) {
                        self.emit_result_status_envelope_tx(
                            &mut *tx,
                            turn_id,
                            TurnOutcome::Cancelled,
                            "",
                            &[],
                            now,
                            effects,
                        )
                        .await?;
                    }
                    let _ = self
                        .admit_next_turn_with_effects_tx(&mut *tx, &conv.address, now, effects)
                        .await?;
                    continue;
                }
            };

            let attempt_id = new_uuid_v4();
            let attempt_id_str = attempt_id.hyphenated().to_string();
            let lease_until = now + ChronoDuration::seconds(lease_secs);
            let lease_until_ms = dt_to_ms(lease_until);
            let (agent_token, agent_token_hash) = {
                let tok = generate_ephemeral_agent_token();
                let hash = sha256_hex(tok.as_bytes());
                (tok, Some(hash))
            };

            sqlx::query(
                "INSERT INTO fed_turn_attempts
                    (id, turn_id, site_id, worker_id, worker_instance_id, harness, supports_steer,
                     status, lease_expires_at, last_checkpoint_seq, last_checkpoint_hash,
                     claimed_session_id, session_id, agent_token_hash)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'claimed', $8, 0, '', $9, $9, $10)",
            )
            .bind(&attempt_id_str)
            .bind(&turn_id_str)
            .bind(self.site_id())
            .bind(&req.worker_id)
            .bind(req.worker_instance_id.hyphenated().to_string())
            .bind(&conv.harness_binding.harness)
            .bind(req.supports_steer)
            .bind(lease_until_ms)
            .bind(&conv.harness_binding.session_id)
            .bind(&agent_token_hash)
            .execute(&mut *tx)
            .await?;

            let hold_until = lease_until.max(now + ChronoDuration::seconds(CLAIM_HOLD_MARGIN_SECS));
            self.extend_harness_worker_lease_if_owned_tx(
                &mut *tx,
                &conv.harness_binding.harness,
                req.worker_instance_id,
                Some(&req.worker_id),
                hold_until,
                now,
            )
            .await?;

            let snapshot_str = to_json(&authorized_snapshot)?;
            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'claimed', current_attempt_id = $2, input_snapshot = $3, updated_at = $4
                 WHERE id = $1",
            )
            .bind(&turn_id_str)
            .bind(&attempt_id_str)
            .bind(&snapshot_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            effects.refresh_deadline = true;
            if let Some(upd) = self
                .load_run_update_for_turn_tx(&mut *tx, turn_id)
                .await?
            {
                effects.push_run_update(upd);
            }

            let account_slot_id = (!conv.account_slot_id.is_empty()).then_some(conv.account_slot_id);
            let harness_config = super::agent_config::parse_stored_harness_config(
                conv.harness_config.as_deref(),
            )
            .and_then(|cfg| serde_json::to_value(cfg).ok());
            return Ok(Some(ClaimedTurn {
                turn_id,
                attempt_id,
                conversation_address: conv.address,
                workspace_id: conv.workspace_id,
                origin_site,
                origin_message_id,
                input_snapshot: authorized_snapshot,
                harness_config,
                harness_binding: conv.harness_binding,
                agent_token,
                lease_expires_at: lease_until,
                account_slot_id,
            }));
        }
    }

    // -----------------------------------------------------------------------
    // Unified `/checkpoint` Persistence (§5.2 & §1.5.6)
    // -----------------------------------------------------------------------

    pub async fn checkpoint(
        &self,
        attempt_id: Uuid,
        req: CheckpointRequest,
    ) -> FedResult<CheckpointResponse> {
        let raw_hash = checkpoint_hash(&req);
        let attempt_id_str = attempt_id.hyphenated().to_string();

        // Pre-lock private staging for eligible "completed" commits (§5.2, §6).
        let mut staged_artifacts = None;
        if let CheckpointRequest::Completed {
            checkpoint_seq,
            final_text,
            ..
        } = &req
            && final_text.contains(CHOBITS_FILE_PREFIX)
        {
            let peek = sqlx::query(
                "SELECT a.status, a.last_checkpoint_seq,
                        t.current_attempt_id, t.status, t.cancel_requested_at,
                        t.conversation_address, t.input_snapshot, sa.workspace_id
                 FROM fed_turn_attempts a
                 JOIN fed_turns t ON t.id = a.turn_id
                 JOIN studio_agents sa
                   ON sa.site_id = t.site_id AND sa.address = t.conversation_address
                 WHERE a.site_id = $1 AND a.id = $2",
            )
            .bind(self.site_id())
            .bind(&attempt_id_str)
            .fetch_optional(self.db.pool())
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

            let att_status: String = peek.get(0);
            let last_seq: i64 = peek.get(1);
            let cur_att: Option<String> = peek.get(2);
            let turn_status: String = peek.get(3);
            let cancel_req: Option<i64> = peek.get(4);
            let _conv_addr_str: String = peek.get(5);
            let snap: InputSnapshot =
                serde_json::from_str(peek.get::<&str, _>(6)).map_err(anyhow::Error::from)?;
            let ws_id: String = peek.get(7);

            if cur_att.as_deref() == Some(attempt_id_str.as_str())
                && cancel_req.is_none()
                && matches!(att_status.as_str(), "running" | "expired_reconciling")
                && matches!(turn_status.as_str(), "running" | "reconciling")
                && *checkpoint_seq == (last_seq as u64) + 1
            {
                let ws_key = studio_thread_id_from_snapshot(&snap)
                    .unwrap_or_else(|| format!("conv-{}-{}", self.site_id(), ws_id));
                let staged = stage_workspace_files_privately(
                    self.blobs.staging_root(),
                    &self.config.effective_workspaces_dir(),
                    &ws_key,
                    attempt_id,
                    final_text,
                    self.config.max_blob_bytes,
                )
                .await?;
                staged_artifacts = Some(staged);
            }
        }

        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;

        let att_row = sqlx::query(
            "SELECT a.turn_id, a.worker_id, a.worker_instance_id, a.harness, a.status,
                    a.lease_expires_at, a.last_checkpoint_seq, a.last_checkpoint_hash,
                    a.claimed_session_id, a.session_id,
                    t.current_attempt_id, t.status, t.conversation_address, t.request_id,
                    t.origin_site, t.origin_message_id, t.input_snapshot,
                    t.cancel_requested_at, t.cancel_reason
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

        let turn_id = parse_uuid(att_row.get::<&str, _>(0))?;
        let turn_id_str = turn_id.hyphenated().to_string();
        let att_status: String = att_row.get(4);
        let att_last_seq = att_row.get::<i64, _>(6) as u64;
        let att_last_hash: String = att_row.get(7);
        let att_lease_ms: i64 = att_row.get(5);
        let cancel_requested_at: Option<i64> = att_row.get(17);
        let cancel_reason: Option<String> = att_row.get(18);

        // 1. Terminal idempotent replay (including checkpoints previously coerced to "cancelled").
        if matches!(
            att_status.as_str(),
            "completed" | "failed" | "cancelled" | "session_lost"
        ) {
            let state_matches = req.state_str() == att_status
                || (att_status == "cancelled"
                    && cancel_requested_at.is_some()
                    && matches!(
                        req.state_str(),
                        "completed" | "failed" | "cancelled" | "session_lost"
                    ));
            if state_matches
                && req.checkpoint_seq() == att_last_seq
                && raw_hash == att_last_hash
            {
                tx.commit().await?;
                return Ok(CheckpointResponse {
                    attempt_id,
                    turn_id,
                    state: att_status,
                    last_checkpoint_seq: att_last_seq,
                    lease_expires_at: ms_to_dt(att_lease_ms),
                    cancel_requested: cancel_requested_at.is_some(),
                    cancel_reason,
                    steers: Vec::new(),
                });
            }
            return Err(FedError::conflict(
                "Attempt already terminated with a different checkpoint payload or sequence",
            ));
        }

        // 2. JIT expiry pre-effect + strict sole-owner fencing.
        let conv_addr_pre = Address::from_str(att_row.get::<&str, _>(12))?;
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::Conversation(conv_addr_pre),
            now,
            &mut effects,
        )
        .await?;

        let att_row = sqlx::query(
            "SELECT a.turn_id, a.worker_id, a.worker_instance_id, a.harness, a.status,
                    a.lease_expires_at, a.last_checkpoint_seq, a.last_checkpoint_hash,
                    a.claimed_session_id, a.session_id,
                    t.current_attempt_id, t.status, t.conversation_address, t.request_id,
                    t.origin_site, t.origin_message_id, t.input_snapshot,
                    t.cancel_requested_at, t.cancel_reason
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let att_worker_id: String = att_row.get(1);
        let att_worker_instance = parse_uuid(att_row.get::<&str, _>(2))?;
        let att_harness: String = att_row.get(3);
        let att_status: String = att_row.get(4);
        let mut att_lease_ms: i64 = att_row.get(5);
        let att_last_seq = att_row.get::<i64, _>(6) as u64;
        let att_last_hash: String = att_row.get(7);
        let att_claimed_sid: String = att_row.get(8);
        let mut att_sid: String = att_row.get(9);
        let current_attempt_id = att_row
            .get::<Option<String>, _>(10)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let turn_status: String = att_row.get(11);
        let conv_addr = Address::from_str(att_row.get::<&str, _>(12))?;
        let request_id = att_row
            .get::<Option<String>, _>(13)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let origin_site: String = att_row.get(14);
        let origin_message_id: String = att_row.get(15);
        let snap: InputSnapshot =
            serde_json::from_str(att_row.get::<&str, _>(16)).map_err(anyhow::Error::from)?;
        let cancel_requested_at: Option<i64> = att_row.get(17);
        let cancel_reason: Option<String> = att_row.get(18);

        if current_attempt_id != Some(attempt_id) {
            return Err(FedError::conflict(
                "Attempt is fenced: no longer the active attempt for this turn",
            ));
        }

        // Sole-owner HarnessWorkerLease check (deliberately omits lease_expires_at > now so sole owner can self-heal).
        if let Some(reg_inst) = sqlx::query_scalar::<_, String>(
            "SELECT worker_instance_id FROM fed_harness_worker_leases WHERE site_id = $1 AND harness = $2",
        )
        .bind(self.site_id())
        .bind(&att_harness)
        .fetch_optional(&mut *tx)
        .await?
            && reg_inst != att_worker_instance.hyphenated().to_string()
        {
            return Err(FedError::conflict(
                "Attempt fenced: another worker instance owns this harness",
            ));
        }

        let conv = load_agent_by_identity_any_status_tx(&mut *tx, self.site_id(), &conv_addr)
            .await?
            .ok_or_else(|| FedError::conflict("Agent account no longer exists"))?;

        match &req {
            CheckpointRequest::Running { checkpoint_seq, .. } => {
                if *checkpoint_seq == 0 {
                    if !matches!(att_status.as_str(), "claimed" | "running")
                        || !matches!(turn_status.as_str(), "claimed" | "running")
                        || now_ms >= att_lease_ms
                    {
                        return Err(FedError::conflict(
                            "Claimed attempt expired or is not in claimable state for seq=0",
                        ));
                    }
                } else if !matches!(att_status.as_str(), "running" | "expired_reconciling")
                    || !matches!(turn_status.as_str(), "running" | "reconciling")
                {
                    return Err(FedError::conflict(
                        "Attempt is not in running or reconciling state",
                    ));
                }
            }
            CheckpointRequest::SessionLost { .. } => {
                if !matches!(att_status.as_str(), "claimed" | "running")
                    || !matches!(turn_status.as_str(), "claimed" | "running")
                    || now_ms >= att_lease_ms
                    || att_last_seq != 0
                {
                    return Err(FedError::conflict(
                        "session_lost requires an active un-checkpointed attempt",
                    ));
                }
            }
            CheckpointRequest::Completed { .. }
            | CheckpointRequest::Failed { .. }
            | CheckpointRequest::Cancelled { .. } => {
                if att_status == "claimed" {
                    if matches!(req, CheckpointRequest::Completed { .. })
                        || turn_status != "claimed"
                        || now_ms >= att_lease_ms
                    {
                        return Err(FedError::conflict(
                            "Cannot commit completed or expired claimed attempt before running",
                        ));
                    }
                } else if !(matches!(att_status.as_str(), "running" | "expired_reconciling")
                    && matches!(turn_status.as_str(), "running" | "reconciling"))
                {
                    return Err(FedError::conflict(
                        "Attempt is not in running or reconciling state for terminal commit",
                    ));
                }
            }
        }

        // 3. Monotonic sequence check.
        let req_seq = req.checkpoint_seq();
        if req_seq < att_last_seq || req_seq > att_last_seq + 1 {
            return Err(FedError::BadRequest(format!(
                "Out-of-order checkpoint_seq {req_seq} (last_checkpoint_seq={att_last_seq})"
            )));
        }

        // Branch A: Same-sequence replay, idle heartbeat, or initial seq=0 claimed -> running.
        if req_seq == att_last_seq {
            if let CheckpointRequest::Running {
                lease_seconds,
                acked_steer_seq,
                session_id,
                raw_frames,
                status_events,
                usage,
                ..
            } = &req
            {
                let is_dup_replay = att_last_seq >= 1 && raw_hash == att_last_hash;
                let has_usage = usage.as_ref().is_some_and(|u| !u.is_empty());
                let is_idle_or_start = raw_frames.is_empty()
                    && status_events.is_empty()
                    && !has_usage
                    && session_id == &att_sid;
                if is_dup_replay || is_idle_or_start {
                    if matches!(att_status.as_str(), "claimed" | "expired_reconciling") {
                        sqlx::query("UPDATE fed_turn_attempts SET status = 'running' WHERE id = $1")
                            .bind(&attempt_id_str)
                            .execute(&mut *tx)
                            .await?;
                        sqlx::query(
                            "UPDATE fed_turns SET status = 'running', updated_at = $2 WHERE id = $1",
                        )
                        .bind(&turn_id_str)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        if let Some(upd) = self
                            .load_run_update_for_turn_tx(&mut *tx, turn_id)
                            .await?
                        {
                            effects.push_run_update(upd);
                        }
                    }
                    let new_lease = now + ChronoDuration::seconds((*lease_seconds).clamp(1, 3600));
                    att_lease_ms = dt_to_ms(new_lease);
                    sqlx::query(
                        "UPDATE fed_turn_attempts SET lease_expires_at = $2 WHERE id = $1",
                    )
                    .bind(&attempt_id_str)
                    .bind(att_lease_ms)
                    .execute(&mut *tx)
                    .await?;
                    let hold_until =
                        new_lease.max(now + ChronoDuration::seconds(CLAIM_HOLD_MARGIN_SECS));
                    self.extend_harness_worker_lease_if_owned_tx(
                        &mut *tx,
                        &att_harness,
                        att_worker_instance,
                        Some(&att_worker_id),
                        hold_until,
                        now,
                    )
                    .await?;
                    let steers = self
                        .acknowledge_and_fetch_steers_tx(
                            &mut *tx,
                            attempt_id,
                            *acked_steer_seq,
                            now,
                        )
                        .await?;
                    effects.refresh_deadline = true;
                    tx.commit().await?;
                    effects.apply(self);
                    return Ok(CheckpointResponse {
                        attempt_id,
                        turn_id,
                        state: "running".into(),
                        last_checkpoint_seq: att_last_seq,
                        lease_expires_at: new_lease,
                        cancel_requested: cancel_requested_at.is_some(),
                        cancel_reason,
                        steers,
                    });
                }
            }
            if att_last_seq == 0 {
                return Err(FedError::BadRequest(
                    "checkpoint_seq=0 is reserved strictly for claimed->running with raw_frames=[] and unchanged session_id".into(),
                ));
            }
            return Err(FedError::conflict(
                "Conflicting data or state reusing committed checkpoint_seq",
            ));
        }

        // Branch B: New in-flight frame/session update (req_seq == att_last_seq + 1).
        if let CheckpointRequest::Running {
            checkpoint_seq,
            lease_seconds,
            acked_steer_seq,
            session_id,
            raw_frames,
            status_events,
            usage,
        } = &req
        {
            let existing_sid = non_empty_trimmed(Some(att_sid.as_str()))
                .or_else(|| non_empty_trimmed(Some(conv.harness_binding.session_id.as_str())));
            let incoming_sid = session_id.trim();
            let has_usage = usage.as_ref().is_some_and(|u| !u.is_empty());
            if (raw_frames.is_empty()
                && status_events.is_empty()
                && !has_usage
                && (incoming_sid.is_empty() || incoming_sid == att_sid))
                || (existing_sid.is_some() && incoming_sid.is_empty())
                || (existing_sid.is_some() && existing_sid != Some(incoming_sid))
            {
                return Err(FedError::BadRequest(
                    "Invalid or conflicting session_id on running checkpoint".into(),
                ));
            }

            if att_status == "expired_reconciling" {
                sqlx::query("UPDATE fed_turn_attempts SET status = 'running' WHERE id = $1")
                    .bind(&attempt_id_str)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE fed_turns SET status = 'running', updated_at = $2 WHERE id = $1")
                    .bind(&turn_id_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                if let Some(upd) = self
                    .load_run_update_for_turn_tx(&mut *tx, turn_id)
                    .await?
                {
                    effects.push_run_update(upd);
                }
            }

            let new_lease = now + ChronoDuration::seconds((*lease_seconds).clamp(1, 3600));
            let new_lease_ms = dt_to_ms(new_lease);
            if !incoming_sid.is_empty() {
                att_sid = incoming_sid.to_owned();
                if conv.harness_binding.session_id.is_empty() {
                    let mut updated_binding = conv.harness_binding.clone();
                    updated_binding.session_id = incoming_sid.to_owned();
                    let binding_json = to_json(&updated_binding)?;
                    sqlx::query(
                        "UPDATE fed_correspondents
                         SET harness_binding = $3, updated_at = $4
                         WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(conv.address.as_canonical())
                    .bind(&binding_json)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET lease_expires_at = $2, last_checkpoint_seq = $3,
                     last_checkpoint_hash = $4, session_id = $5
                 WHERE id = $1",
            )
            .bind(&attempt_id_str)
            .bind(new_lease_ms)
            .bind(*checkpoint_seq as i64)
            .bind(&raw_hash)
            .bind(&att_sid)
            .execute(&mut *tx)
            .await?;

            let hold_until = new_lease.max(now + ChronoDuration::seconds(CLAIM_HOLD_MARGIN_SECS));
            self.extend_harness_worker_lease_if_owned_tx(
                &mut *tx,
                &att_harness,
                att_worker_instance,
                Some(&att_worker_id),
                hold_until,
                now,
            )
            .await?;

            if !raw_frames.is_empty() {
                let (first_seq, last_seq) = self
                    .append_turn_frames_tx(&mut *tx, attempt_id, raw_frames, now_ms)
                    .await?;
                if let Some((thread_id, project_id, run_id)) = self
                    .load_run_ids_for_turn_tx(&mut *tx, turn_id)
                    .await?
                {
                    effects.studio_events.push((
                        "run_frames".to_owned(),
                        Some(thread_id),
                        project_id,
                        json!({
                            "runId": run_id,
                            "turnId": turn_id,
                            "attemptId": attempt_id,
                            "harness": att_harness,
                            "firstFrameSeq": first_seq,
                            "lastFrameSeq": last_seq,
                            "rawFrames": raw_frames,
                        }),
                    ));
                }
            }

            let effective_usage = usage
                .as_ref()
                .filter(|u| !u.is_empty())
                .cloned()
                .or_else(|| extract_usage_from_raw_frames(raw_frames));
            let usage_upd = if let Some(ref u) = effective_usage {
                self.apply_run_usage_tx(&mut *tx, turn_id, u, !status_events.is_empty())
                    .await?
            } else {
                None
            };

            let status_upd = if !status_events.is_empty() {
                self.apply_run_status_events_tx(&mut *tx, turn_id, attempt_id, status_events, now, false)
                    .await?
            } else {
                None
            };
            if let Some(upd) = status_upd.or(usage_upd) {
                effects.push_run_update(upd);
            }

            let steers = self
                .acknowledge_and_fetch_steers_tx(&mut *tx, attempt_id, *acked_steer_seq, now)
                .await?;
            effects.refresh_deadline = true;
            tx.commit().await?;
            effects.apply(self);
            return Ok(CheckpointResponse {
                attempt_id,
                turn_id,
                state: "running".into(),
                last_checkpoint_seq: *checkpoint_seq,
                lease_expires_at: new_lease,
                cancel_requested: cancel_requested_at.is_some(),
                cancel_reason,
                steers,
            });
        }

        // Branch C: Terminal commit ("completed" | "failed" | "cancelled") at seq == last_checkpoint_seq + 1.
        let is_completed_req = matches!(req, CheckpointRequest::Completed { .. });
        let req_state_str = req.state_str();
        match req {
            CheckpointRequest::Completed {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            }
            | CheckpointRequest::Failed {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            }
            | CheckpointRequest::Cancelled {
                checkpoint_seq,
                acked_steer_seq,
                harness_binding,
                raw_frames,
                status_events,
                usage,
                final_text,
                summary,
            } => {
                if harness_binding.harness != conv.harness_binding.harness {
                    return Err(FedError::BadRequest(format!(
                        "Harness mismatch: expected '{}', got '{}'",
                        conv.harness_binding.harness, harness_binding.harness
                    )));
                }
                let existing_sid = non_empty_trimmed(Some(att_sid.as_str()))
                    .or_else(|| non_empty_trimmed(Some(conv.harness_binding.session_id.as_str())));
                let incoming_sid = harness_binding.session_id.trim();
                if is_completed_req && incoming_sid.is_empty() {
                    return Err(FedError::BadRequest(
                        "Completed turn MUST bind a non-empty native session_id".into(),
                    ));
                }
                if let Some(ex) = existing_sid
                    && !incoming_sid.is_empty()
                    && incoming_sid != ex
                {
                    return Err(FedError::BadRequest(
                        "Cannot silently rebind existing session_id; use session_lost".into(),
                    ));
                }
                let final_sid = if !incoming_sid.is_empty() {
                    incoming_sid.to_owned()
                } else {
                    existing_sid.unwrap_or("").to_owned()
                };
                let final_binding = HarnessBinding {
                    session_id: final_sid.clone(),
                    harness: conv.harness_binding.harness.clone(),
                    worker_id: harness_binding.worker_id.clone(),
                    permission: harness_binding.permission.clone(),
                };

                let was_unstarted = att_status == "claimed" && att_last_seq == 0;
                if !raw_frames.is_empty() {
                    let (first_seq, last_seq) = self
                        .append_turn_frames_tx(&mut *tx, attempt_id, &raw_frames, now_ms)
                        .await?;
                    if let Some((thread_id, project_id, run_id)) = self
                        .load_run_ids_for_turn_tx(&mut *tx, turn_id)
                        .await?
                    {
                        effects.studio_events.push((
                            "run_frames".to_owned(),
                            Some(thread_id),
                            project_id,
                            json!({
                                "runId": run_id,
                                "turnId": turn_id,
                                "attemptId": attempt_id,
                                "harness": att_harness,
                                "firstFrameSeq": first_seq,
                                "lastFrameSeq": last_seq,
                                "rawFrames": raw_frames,
                            }),
                        ));
                    }
                }

                let effective_state = if cancel_requested_at.is_some() {
                    "cancelled"
                } else {
                    req_state_str
                };
                let binding_json = to_json(&final_binding)?;
                sqlx::query(
                    "UPDATE fed_correspondents
                     SET harness_binding = $3, last_harness = $4, updated_at = $5
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(conv.address.as_canonical())
                .bind(&binding_json)
                .bind(&conv.harness_binding.harness)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                let _ = self
                    .acknowledge_and_fetch_steers_tx(&mut *tx, attempt_id, acked_steer_seq, now)
                    .await?;

                sqlx::query(
                    "UPDATE fed_turn_attempts
                     SET status = $2, last_checkpoint_seq = $3, last_checkpoint_hash = $4,
                         session_id = $5, agent_token_hash = NULL, finished_at = $6
                     WHERE id = $1",
                )
                .bind(&attempt_id_str)
                .bind(effective_state)
                .bind(checkpoint_seq as i64)
                .bind(&raw_hash)
                .bind(&final_sid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                let summary_text = if !summary.trim().is_empty() {
                    summary.clone()
                } else if effective_state == "cancelled" {
                    cancel_reason
                        .clone()
                        .unwrap_or_else(|| "Cancelled".to_owned())
                } else {
                    truncate_valid_utf8(&final_text, 16 * 1024)
                };

                sqlx::query(
                    "UPDATE fed_turns
                     SET status = $2, current_attempt_id = NULL,
                         outcome_summary = $3, finished_at = $4, updated_at = $4
                     WHERE id = $1",
                )
                .bind(&turn_id_str)
                .bind(effective_state)
                .bind(&summary_text)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                if !status_events.is_empty() {
                    let _ = self
                        .apply_run_status_events_tx(&mut *tx, turn_id, attempt_id, &status_events, now, true)
                        .await?;
                }

                let effective_usage = usage
                    .filter(|u| !u.is_empty())
                    .or_else(|| extract_usage_from_raw_frames(&raw_frames));
                if let Some(ref u) = effective_usage {
                    let _ = self.apply_run_usage_tx(&mut *tx, turn_id, u, true).await?;
                }

                if effective_state == "completed" {
                    let (candidate_text, imported_blobs, staging_warnings) =
                        if let Some(mut staged) = staged_artifacts.take() {
                            let imported = publish_staged_blobs(
                                &self.blobs,
                                &mut staged.stage,
                                self.config.max_blob_bytes,
                            )
                            .await?;
                            store_attachments_tx(&mut *tx, self.site_id(), &imported).await?;
                            (staged.rewritten_text, imported, staged.warnings)
                        } else {
                            (final_text.clone(), Vec::new(), Vec::new())
                        };

                    self.publish_completed_turn_outputs_tx(
                        &mut *tx,
                        turn_id,
                        &conv,
                        &snap,
                        request_id,
                        &origin_site,
                        &origin_message_id,
                        &candidate_text,
                        &imported_blobs,
                        &staging_warnings,
                        now,
                        &mut effects,
                    )
                    .await?;
                } else {
                    if was_unstarted {
                        self.rollback_unstarted_turn_context_tx(
                            &mut *tx,
                            turn_id,
                            &snap,
                            &conv.address,
                            now,
                            effective_state == "failed",
                        )
                        .await?;
                    }
                    if let Some(upd) = self
                        .finalize_active_thread_run_tx(
                            &mut *tx,
                            turn_id,
                            effective_state,
                            &summary_text,
                            None,
                            now,
                        )
                        .await?
                    {
                        effects.push_run_update(upd);
                    }
                    if request_id.is_some() && !is_studio_turn(&snap) {
                        let outcome = TurnOutcome::from_str(effective_state)
                            .unwrap_or(TurnOutcome::Failed);
                        self.emit_result_status_envelope_tx(
                            &mut *tx,
                            turn_id,
                            outcome,
                            "",
                            &[],
                            now,
                            &mut effects,
                        )
                        .await?;
                    }
                }

                let _ = self
                    .admit_next_turn_with_effects_tx(&mut *tx, &conv.address, now, &mut effects)
                    .await?;
                effects.refresh_deadline = true;
                tx.commit().await?;
                effects.apply(self);
                return Ok(CheckpointResponse {
                    attempt_id,
                    turn_id,
                    state: effective_state.to_owned(),
                    last_checkpoint_seq: checkpoint_seq,
                    lease_expires_at: ms_to_dt(att_lease_ms),
                    cancel_requested: cancel_requested_at.is_some(),
                    cancel_reason,
                    steers: Vec::new(),
                });
            }
            CheckpointRequest::SessionLost {
                checkpoint_seq,
                lost_session_id,
                summary,
                ..
            } => {
                if att_claimed_sid.is_empty() || lost_session_id != att_claimed_sid {
                    return Err(FedError::BadRequest(
                        "session_lost requires matching non-empty claimed_session_id".into(),
                    ));
                }
                let resp = self
                    .recover_lost_session_tx(
                        &mut *tx,
                        attempt_id,
                        turn_id,
                        &conv,
                        &snap,
                        request_id,
                        checkpoint_seq,
                        &raw_hash,
                        &summary,
                        cancel_requested_at,
                        cancel_reason.as_deref(),
                        att_lease_ms,
                        now,
                        &mut effects,
                    )
                    .await?;
                tx.commit().await?;
                effects.apply(self);
                return Ok(resp);
            }
            CheckpointRequest::Running { .. } => unreachable!(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn recover_lost_session_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        turn_id: Uuid,
        old_agent: &AgentRecord,
        snap: &InputSnapshot,
        request_id: Option<Uuid>,
        checkpoint_seq: u64,
        raw_hash: &str,
        summary: &str,
        cancel_requested_at: Option<i64>,
        cancel_reason: Option<&str>,
        att_lease_ms: i64,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<CheckpointResponse> {
        let now_ms = dt_to_ms(now);
        let now_iso = now.to_rfc3339();
        let attempt_id_str = attempt_id.hyphenated().to_string();
        let turn_id_str = turn_id.hyphenated().to_string();

        if cancel_requested_at.is_some() {
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = 'cancelled', last_checkpoint_seq = $2, last_checkpoint_hash = $3,
                     agent_token_hash = NULL, finished_at = $4
                 WHERE id = $1",
            )
            .bind(&attempt_id_str)
            .bind(checkpoint_seq as i64)
            .bind(raw_hash)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            let reason = cancel_reason.unwrap_or("Cancelled");
            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'cancelled', current_attempt_id = NULL,
                     outcome_summary = $2, finished_at = $3, updated_at = $3
                 WHERE id = $1",
            )
            .bind(&turn_id_str)
            .bind(reason)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            self.rollback_unstarted_turn_context_tx(
                &mut *tx,
                turn_id,
                snap,
                &old_agent.address,
                now,
                false,
            )
            .await?;
            if let Some(upd) = self
                .finalize_active_thread_run_tx(&mut *tx, turn_id, "cancelled", reason, None, now)
                .await?
            {
                effects.push_run_update(upd);
            }
            if request_id.is_some() && !is_studio_turn(snap) {
                self.emit_result_status_envelope_tx(
                    &mut *tx,
                    turn_id,
                    TurnOutcome::Cancelled,
                    "",
                    &[],
                    now,
                    effects,
                )
                .await?;
            }
            let _ = self
                .admit_next_turn_with_effects_tx(&mut *tx, &old_agent.address, now, effects)
                .await?;
            effects.refresh_deadline = true;
            return Ok(CheckpointResponse {
                attempt_id,
                turn_id,
                state: "cancelled".into(),
                last_checkpoint_seq: checkpoint_seq,
                lease_expires_at: ms_to_dt(att_lease_ms),
                cancel_requested: true,
                cancel_reason: cancel_reason.map(ToOwned::to_owned),
                steers: Vec::new(),
            });
        }

        if snap.session_recovery_count >= 1 {
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = 'session_lost', last_checkpoint_seq = $2, last_checkpoint_hash = $3,
                     agent_token_hash = NULL, finished_at = $4
                 WHERE id = $1",
            )
            .bind(&attempt_id_str)
            .bind(checkpoint_seq as i64)
            .bind(raw_hash)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'failed', current_attempt_id = NULL,
                     outcome_summary = $2, finished_at = $3, updated_at = $3
                 WHERE id = $1",
            )
            .bind(&turn_id_str)
            .bind(summary)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            self.rollback_unstarted_turn_context_tx(
                &mut *tx,
                turn_id,
                snap,
                &old_agent.address,
                now,
                true,
            )
            .await?;
            if let Some(upd) = self
                .finalize_active_thread_run_tx(&mut *tx, turn_id, "failed", summary, None, now)
                .await?
            {
                effects.push_run_update(upd);
            }
            if request_id.is_some() && !is_studio_turn(snap) {
                self.emit_result_status_envelope_tx(
                    &mut *tx,
                    turn_id,
                    TurnOutcome::Failed,
                    "",
                    &[],
                    now,
                    effects,
                )
                .await?;
            }
            let _ = self
                .admit_next_turn_with_effects_tx(&mut *tx, &old_agent.address, now, effects)
                .await?;
            effects.refresh_deadline = true;
            return Ok(CheckpointResponse {
                attempt_id,
                turn_id,
                state: "session_lost".into(),
                last_checkpoint_seq: checkpoint_seq,
                lease_expires_at: ms_to_dt(att_lease_ms),
                cancel_requested: false,
                cancel_reason: None,
                steers: Vec::new(),
            });
        }

        // Recovery-Only Inherit Policy (§1.5.6):
        // Inserts new_addr BEFORE rekeying children and deleting old_addr.
        let old_addr_str = old_agent.address.as_canonical();
        let old_id = old_agent
            .address
            .discriminator_id()
            .unwrap_or_default()
            .to_owned();
        let new_id = new_uuid_v4();
        let new_id_str = new_id.hyphenated().to_string();
        let new_addr = Address::with_id(&old_agent.name, &new_id, self.site_id())?;
        let new_addr_str = new_addr.as_canonical();
        let deleted_addr =
            deleted_sentinel_address(self.site_id(), &self.public_key_b64())?.as_canonical();

        // 1. Retire interrupted attempt/turn and re-attribute finished historical records.
        sqlx::query(
            "UPDATE fed_turn_attempts
             SET status = 'session_lost', last_checkpoint_seq = $2, last_checkpoint_hash = $3,
                 agent_token_hash = NULL, finished_at = $4
             WHERE id = $1",
        )
        .bind(&attempt_id_str)
        .bind(checkpoint_seq as i64)
        .bind(raw_hash)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE fed_turns
             SET status = 'session_lost', current_attempt_id = NULL,
                 outcome_summary = $2, finished_at = $3, updated_at = $3
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(summary)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE studio_thread_posts SET author = $2 WHERE author = $1")
            .bind(&old_addr_str)
            .bind(&deleted_addr)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE studio_thread_events SET actor = $2 WHERE actor = $1")
            .bind(&old_addr_str)
            .bind(&deleted_addr)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE studio_approval_history SET approver_address = $2
             WHERE site_id = $1 AND approver_address = $3",
        )
        .bind(self.site_id())
        .bind(&deleted_addr)
        .bind(&old_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE fed_turns
             SET conversation_address = $3
             WHERE site_id = $1 AND conversation_address = $2
               AND status IN ('completed', 'failed', 'cancelled', 'session_lost', 'uncertain')",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&deleted_addr)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_thread_runs
             SET agent = $2
             WHERE agent = $1
               AND status IN ('completed', 'failed', 'cancelled', 'session_lost', 'uncertain', 'expired')",
        )
        .bind(&old_addr_str)
        .bind(&deleted_addr)
        .execute(&mut *tx)
        .await?;

        // 2. Spawn replacement same-<name> account inheriting workspace_id, policy versions, shares, memberships.
        let fresh_binding = HarnessBinding {
            session_id: String::new(),
            harness: old_agent.harness.clone(),
            worker_id: String::new(),
            permission: old_agent.sandbox_mode.clone(),
        };
        let fresh_binding_json = to_json(&fresh_binding)?;
        let ws_id_str = old_agent.workspace_id.hyphenated().to_string();

        sqlx::query(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, capabilities, published,
                 mailbox_cursor, harness_binding, last_harness, hold_inbound, archived, created_at, updated_at)
             SELECT $3, site_id, $2, kind, description, capabilities, published,
                    $4, $5, last_harness, hold_inbound, 0, $6, $6
             FROM fed_correspondents
             WHERE site_id = $1 AND address = $7",
        )
        .bind(self.site_id())
        .bind(&new_addr_str)
        .bind(&new_id_str)
        .bind(old_agent.mailbox_cursor)
        .bind(&fresh_binding_json)
        .bind(now_ms)
        .bind(&old_addr_str)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_agents
                (address, site_id, agent_id, name, display_name, worker_address, harness,
                 workspace_id, model, reasoning_effort, sandbox_mode,
                 permission_policy_version, permission_updated_at,
                 creator_address, account_slot_id, origin_thread_id, archived,
                 created_at, updated_at, harness_config)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, 0, $17, $17, $18)",
        )
        .bind(&new_addr_str)
        .bind(self.site_id())
        .bind(&new_id_str)
        .bind(&old_agent.name)
        .bind(&old_agent.display_name)
        .bind(old_agent.worker_address.as_canonical())
        .bind(&old_agent.harness)
        .bind(&ws_id_str)
        .bind(&old_agent.model)
        .bind(&old_agent.reasoning_effort)
        .bind(&old_agent.sandbox_mode)
        .bind(old_agent.permission_policy_version)
        .bind(old_agent.permission_updated_at)
        .bind(&old_agent.creator_address)
        .bind(&old_agent.account_slot_id)
        .bind(&old_agent.origin_thread_id)
        .bind(&now_iso)
        .bind(&old_agent.harness_config)
        .execute(&mut *tx)
        .await?;

        if !old_id.is_empty() {
            sqlx::query(
                "INSERT INTO fed_retired_session_aliases (site_id, old_id, target_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (site_id, old_id) DO UPDATE SET target_id = excluded.target_id",
            )
            .bind(self.site_id())
            .bind(&old_id)
            .bind(&new_id_str)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE fed_retired_session_aliases
                 SET target_id = $3
                 WHERE site_id = $1 AND target_id = $2",
            )
            .bind(self.site_id())
            .bind(&old_id)
            .bind(&new_id_str)
            .execute(&mut *tx)
            .await?;
        }

        // Rekey AgentPolicy (address + local allow/hold/approvers refs).
        sqlx::query(
            "UPDATE studio_cronjobs SET agent_address = $3
             WHERE site_id = $1 AND agent_address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE fed_agent_policies SET agent_address = $3
             WHERE site_id = $1 AND agent_address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;

        let pol_rows = sqlx::query(
            "SELECT agent_address, allow_json, hold_json, approvers_json
             FROM fed_agent_policies WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;
        for pr in pol_rows {
            let pol_addr: String = pr.get(0);
            let mut allow: Vec<String> = serde_json::from_str(pr.get::<&str, _>(1)).unwrap_or_default();
            let mut hold: Vec<String> = serde_json::from_str(pr.get::<&str, _>(2)).unwrap_or_default();
            let mut approvers: Vec<String> = serde_json::from_str(pr.get::<&str, _>(3)).unwrap_or_default();
            let mut changed = false;
            for list in [&mut allow, &mut hold, &mut approvers] {
                for item in list.iter_mut() {
                    if let Ok(a) = Address::from_str(item)
                        && a.same_account_id(&old_agent.address)
                    {
                        *item = new_addr_str.clone();
                        changed = true;
                    }
                }
            }
            if changed {
                sqlx::query(
                    "UPDATE fed_agent_policies
                     SET allow_json = $3, hold_json = $4, approvers_json = $5
                     WHERE site_id = $1 AND agent_address = $2",
                )
                .bind(self.site_id())
                .bind(&pol_addr)
                .bind(to_json(&allow)?)
                .bind(to_json(&hold)?)
                .bind(to_json(&approvers)?)
                .execute(&mut *tx)
                .await?;
            }
        }

        // Rekey shares, directory, thread participants, summary agents, receipts.
        sqlx::query(
            "UPDATE fed_resource_shares SET resource_address = $3
             WHERE site_id = $1 AND resource_address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE fed_resource_shares SET grantee_address = $3
             WHERE site_id = $1 AND grantee_address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE fed_directory_resources SET address = $3
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_thread_participants
             SET address = $2, last_seen_post_seq = 0, consumed_post_seqs = '[]'
             WHERE address = $1",
        )
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_threads SET summary_agent = $3
             WHERE site_id = $1 AND summary_agent = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_user_thread_drafts SET summary_agent = $3
             WHERE site_id = $1 AND summary_agent = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_thread_post_receipts SET viewer_address = $2 WHERE viewer_address = $1",
        )
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;

        // Preserve held/waiting PendingRequests without withdrawal.
        let live_prs: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM fed_pending_requests
             WHERE site_id = $1
               AND status IN ('held', 'waiting')
               AND COALESCE(conversation_address, target_address) = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .fetch_all(&mut *tx)
        .await?;
        for pr_str in live_prs {
            let pr_id = parse_uuid(&pr_str)?;
            sqlx::query(
                "UPDATE fed_pending_requests SET conversation_address = $2, updated_at = $3 WHERE id = $1",
            )
            .bind(&pr_str)
            .bind(&new_addr_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if self
                .sync_origin_delivery_and_optional_peer_receipt_tx(
                    &mut *tx,
                    pr_id,
                    true,
                    Some(&new_addr),
                    now,
                )
                .await?
            {
                effects.notify_outbox = true;
            }
        }

        sqlx::query(
            "UPDATE fed_holds SET target_address = $3
             WHERE site_id = $1 AND status = 'pending' AND target_address = $2",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_hold_meta SET recipient = $2
             WHERE recipient = $1
               AND hold_id IN (SELECT id FROM fed_holds WHERE site_id = $3 AND status = 'pending')",
        )
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .bind(self.site_id())
        .execute(&mut *tx)
        .await?;

        // Rebind future deliveries (> mailbox_cursor) and deliveries bundled into the interrupted Turn.
        sqlx::query(
            "UPDATE fed_mailbox_deliveries
             SET bound_child_address = $3
             WHERE site_id = $1
               AND COALESCE(bound_child_address, local_recipient) = $2
               AND (seq > $4 OR included_in_turn_id = $5)",
        )
        .bind(self.site_id())
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .bind(old_agent.mailbox_cursor)
        .bind(&turn_id_str)
        .execute(&mut *tx)
        .await?;

        // Rebind ALL non-terminal ThreadRuns for old_addr (including pre-admission turn_id == NULL).
        sqlx::query(
            "UPDATE studio_thread_runs SET agent = $2
             WHERE agent = $1 AND status = 'running'",
        )
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_thread_fuse_drafts SET agent_address = $2
             WHERE agent_address = $1 AND status IN ('drafting', 'reviewing')",
        )
        .bind(&old_addr_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;

        // Remove retired account rows strictly after all child rekeys complete.
        sqlx::query("DELETE FROM studio_agents WHERE site_id = $1 AND address = $2")
            .bind(self.site_id())
            .bind(&old_addr_str)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM fed_correspondents WHERE site_id = $1 AND address = $2")
            .bind(self.site_id())
            .bind(&old_addr_str)
            .execute(&mut *tx)
            .await?;

        // 3. Replicate interrupted Turn and re-bind request/receipt/Studio run links.
        let new_turn_id = new_uuid_v4();
        let new_turn_id_str = new_turn_id.hyphenated().to_string();
        let mut new_snapshot = match self
            .revalidate_turn_execution_metadata_tx(&mut *tx, snap, &new_addr, now)
            .await?
        {
            RevalidateMetadataResult::Ok(s) => s,
            RevalidateMetadataResult::ParticipantEvicted(_) => snap.clone(),
        };
        new_snapshot.conversation_address = new_addr.clone();
        new_snapshot.session_recovery_count = snap.session_recovery_count.saturating_add(1);
        if let Some(pr_id) = request_id
            && let Some(raw_ctx) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT local_studio_ctx FROM fed_pending_requests WHERE id = $1",
            )
            .bind(pr_id.hyphenated().to_string())
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
            && let Ok(studio_ctx) = serde_json::from_str::<StudioWakeContext>(&raw_ctx)
        {
            let hold_inbound = self
                .load_agent_config_tx(&mut *tx, &new_addr)
                .await?
                .map(|c| c.hold_inbound)
                .unwrap_or(false);
            if let Ok((ctx_posts, omitted, collab_note)) = self
                .select_and_consume_thread_context_tx(
                    &mut *tx,
                    &new_addr,
                    hold_inbound,
                    &studio_ctx,
                    now,
                )
                .await?
            {
                new_snapshot.thread_context = ctx_posts;
                new_snapshot.omitted_thread_context_count = omitted;
                new_snapshot.studio_collaboration_note = collab_note;
            }
        }
        let new_snapshot_str = to_json(&new_snapshot)?;
        let included_seqs_str = to_json(&new_snapshot.included_delivery_seqs)?;

        sqlx::query(
            "INSERT INTO fed_turns
                (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                 input_snapshot, included_delivery_seqs, mailbox_cursor_after, status, unstarted_requeue_count)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'queued', 0)",
        )
        .bind(&new_turn_id_str)
        .bind(self.site_id())
        .bind(&new_addr_str)
        .bind(request_id.map(|u| u.hyphenated().to_string()))
        .bind(&snap.origin_site)
        .bind(&snap.origin_message_id)
        .bind(&new_snapshot_str)
        .bind(&included_seqs_str)
        .bind(new_snapshot.mailbox_cursor_after as i64)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE fed_mailbox_deliveries
             SET included_in_turn_id = $2
             WHERE site_id = $1 AND included_in_turn_id = $3",
        )
        .bind(self.site_id())
        .bind(&new_turn_id_str)
        .bind(&turn_id_str)
        .execute(&mut *tx)
        .await?;

        if let Some(pr_id) = request_id {
            let pr_str = pr_id.hyphenated().to_string();
            sqlx::query(
                "UPDATE fed_pending_requests
                 SET conversation_address = $2, admitted_turn_id = $3, updated_at = $4
                 WHERE id = $1",
            )
            .bind(&pr_str)
            .bind(&new_addr_str)
            .bind(&new_turn_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_mailbox_deliveries
                 SET bound_child_address = $2
                 WHERE seq = (SELECT delivery_seq FROM fed_pending_requests WHERE id = $1)",
            )
            .bind(&pr_str)
            .bind(&new_addr_str)
            .execute(&mut *tx)
            .await?;
            if self
                .sync_origin_delivery_and_optional_peer_receipt_tx(
                    &mut *tx,
                    pr_id,
                    true,
                    Some(&new_addr),
                    now,
                )
                .await?
            {
                effects.notify_outbox = true;
            }
        }

        sqlx::query(
            "UPDATE studio_thread_runs
             SET turn_id = $2, agent = $3
             WHERE turn_id = $1 AND status = 'running'",
        )
        .bind(&turn_id_str)
        .bind(&new_turn_id_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE studio_thread_fuse_drafts
             SET turn_id = $2, agent_address = $3
             WHERE turn_id = $1 AND status = 'drafting'",
        )
        .bind(&turn_id_str)
        .bind(&new_turn_id_str)
        .bind(&new_addr_str)
        .execute(&mut *tx)
        .await?;

        if let Some(thread_id) = studio_thread_id_from_snapshot(&new_snapshot) {
            self.append_thread_event_tx(
                &mut *tx,
                &thread_id,
                &new_addr_str,
                &format!(
                    "Recovered lost native session ({old_addr_str} -> {new_addr_str})"
                ),
                Some(summary),
                now,
            )
            .await?;
            if let Some(upd) = self
                .load_run_update_for_turn_tx(&mut *tx, new_turn_id)
                .await?
            {
                effects.push_run_update(upd);
            }
        }

        effects.notify_harness(&old_agent.harness);
        effects.refresh_deadline = true;
        Ok(CheckpointResponse {
            attempt_id,
            turn_id,
            state: "session_lost".into(),
            last_checkpoint_seq: checkpoint_seq,
            lease_expires_at: ms_to_dt(att_lease_ms),
            cancel_requested: false,
            cancel_reason: None,
            steers: Vec::new(),
        })
    }

    async fn append_turn_frames_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        raw_frames: &[String],
        now_ms: i64,
    ) -> FedResult<(u64, u64)> {
        let att_str = attempt_id.hyphenated().to_string();
        let current_max: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(frame_seq), 0) FROM fed_turn_frames WHERE attempt_id = $1",
        )
        .bind(&att_str)
        .fetch_one(&mut *tx)
        .await?;

        let first_seq = (current_max + 1) as u64;
        // Keep each statement below even SQLite's older 999-bind limit. Normal
        // worker batches (up to 64 frames) take a single insert.
        let mut seq = current_max;
        for frames in raw_frames.chunks(200) {
            let mut insert = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "INSERT INTO fed_turn_frames (attempt_id, frame_seq, raw_json, created_at) ",
            );
            insert.push_values(frames, |mut row, frame| {
                seq += 1;
                row.push_bind(&att_str)
                    .push_bind(seq)
                    .push_bind(frame)
                    .push_bind(now_ms);
            });
            insert.build().execute(&mut *tx).await?;
        }
        Ok((first_seq, seq as u64))
    }

    async fn apply_run_status_events_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        attempt_id: Uuid,
        status_events: &[WorkerStatusEvent],
        now: DateTime<Utc>,
        is_terminal: bool,
    ) -> FedResult<Option<StudioRunUpdate>> {
        if status_events.is_empty() {
            return Ok(None);
        }
        let turn_id_str = turn_id.to_string();
        let row = sqlx::query(
            "SELECT run_id, events_json
             FROM studio_thread_runs
             WHERE turn_id = $1
             LIMIT 1",
        )
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let run_id: String = r.get(0);
        let mut events: Vec<RunToolEventDto> =
            serde_json::from_str(r.get::<&str, _>(1)).unwrap_or_default();
        let fallback_time = now.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let transitions = merge_status_events(&mut events, status_events, &fallback_time);
        if transitions.is_empty() {
            return Ok(None);
        }
        // Append this sealed batch exactly once, in the same transaction as
        // the checkpoint cursor. The uncorrelated MAX is evaluated once.
        sqlx::query(
            "INSERT INTO studio_run_activities (attempt_id, activity_seq, event_json)
             SELECT $1, (SELECT COALESCE(MAX(activity_seq), 0)
                         FROM studio_run_activities WHERE attempt_id = $1) + j.key + 1,
                    j.value
             FROM json_each($2) j",
        )
        .bind(attempt_id.to_string())
        .bind(to_json(&transitions)?)
        .execute(&mut *tx)
        .await?;
        let events_json = to_json(&events)?;
        let stream_preview = if is_terminal {
            None
        } else {
            derive_stream_preview(&events)
        };
        sqlx::query(
            "UPDATE studio_thread_runs
             SET events_json = $2, stream_preview = $3
             WHERE run_id = $1",
        )
        .bind(&run_id)
        .bind(&events_json)
        .bind(&stream_preview)
        .execute(&mut *tx)
        .await?;

        if is_terminal {
            Ok(None)
        } else {
            self.load_run_update_for_turn_tx(tx, turn_id).await
        }
    }

    async fn apply_run_usage_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        usage: &WorkerRunUsage,
        skip_emit: bool,
    ) -> FedResult<Option<StudioRunUpdate>> {
        if usage.is_empty() {
            return Ok(None);
        }
        let turn_id_str = turn_id.to_string();
        let row = sqlx::query(
            "SELECT run_id, usage_json
             FROM studio_thread_runs
             WHERE turn_id = $1
             LIMIT 1",
        )
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let run_id: String = r.get(0);
        let existing: Option<RunUsageMetricsDto> = r
            .get::<Option<String>, _>(1)
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let merged = merge_worker_usage(existing, usage);
        let usage_json = to_json(&merged)?;
        sqlx::query("UPDATE studio_thread_runs SET usage_json = $2 WHERE run_id = $1")
            .bind(&run_id)
            .bind(&usage_json)
            .execute(&mut *tx)
            .await?;

        if skip_emit {
            Ok(None)
        } else {
            self.load_run_update_for_turn_tx(tx, turn_id).await
        }
    }

    async fn acknowledge_and_fetch_steers_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        acked_steer_seq: u64,
        now: DateTime<Utc>,
    ) -> FedResult<Vec<TurnSteerDirective>> {
        let att_str = attempt_id.hyphenated().to_string();
        let now_ms = dt_to_ms(now);
        sqlx::query(
            "UPDATE fed_turn_steers
             SET delivered_at = COALESCE(delivered_at, $3)
             WHERE attempt_id = $1 AND steer_seq <= $2 AND delivered_at IS NULL",
        )
        .bind(&att_str)
        .bind(acked_steer_seq as i64)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let rows = sqlx::query(
            "SELECT steer_seq, id, instruction, requested_by, created_at
             FROM fed_turn_steers
             WHERE attempt_id = $1 AND steer_seq > $2
             ORDER BY steer_seq ASC",
        )
        .bind(&att_str)
        .bind(acked_steer_seq as i64)
        .fetch_all(&mut *tx)
        .await?;

        let mut steers = Vec::with_capacity(rows.len());
        for r in rows {
            steers.push(TurnSteerDirective {
                steer_seq: r.get::<i64, _>(0) as u64,
                id: parse_uuid(r.get::<&str, _>(1))?,
                instruction: r.get(2),
                requested_by: r.get(3),
                created_at: ms_to_dt(r.get(4)),
            });
        }
        Ok(steers)
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish_completed_turn_outputs_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        conv: &AgentRecord,
        snap: &InputSnapshot,
        request_id: Option<Uuid>,
        _origin_site: &str,
        _origin_message_id: &str,
        final_text: &str,
        imported_blobs: &[AttachmentManifest],
        staging_warnings: &[String],
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        if let Some(thread_id) = studio_thread_id_from_snapshot(snap) {
            for w in staging_warnings {
                self.append_thread_event_tx(
                    &mut *tx,
                    &thread_id,
                    &conv.address.as_canonical(),
                    "Attachment warning",
                    Some(w),
                    now,
                )
                .await?;
            }
            let triggered_by_seq = studio_post_seq_from_snapshot(snap);
            let wake_mode = studio_wake_mode_from_snapshot(snap);
            let pub_res = self
                .publish_studio_turn_post_and_wakes_tx(
                    &mut *tx,
                    turn_id,
                    &conv.address,
                    &thread_id,
                    triggered_by_seq,
                    &wake_mode,
                    final_text,
                    imported_blobs,
                    now,
                )
                .await?;
            for h in pub_res.affected_harnesses {
                effects.notify_harness(&h);
            }
            for ev in pub_res.sse_events {
                effects.studio_events.push(ev);
            }
            return Ok(());
        }

        if request_id.is_some() {
            self.emit_result_status_envelope_tx(
                &mut *tx,
                turn_id,
                TurnOutcome::Completed,
                final_text,
                imported_blobs,
                now,
                effects,
            )
            .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_result_status_envelope_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        outcome: TurnOutcome,
        final_text: &str,
        attachments: &[AttachmentManifest],
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let turn_id_str = turn_id.hyphenated().to_string();
        let row = sqlx::query(
            "SELECT conversation_address, origin_site, origin_message_id, input_snapshot
             FROM fed_turns WHERE id = $1",
        )
        .bind(&turn_id_str)
        .fetch_one(&mut *tx)
        .await?;
        let conv_addr = Address::from_str(row.get::<&str, _>(0))?;
        let origin_site: String = row.get(1);
        let origin_message_id: String = row.get(2);
        let snap: InputSnapshot =
            serde_json::from_str(row.get::<&str, _>(3)).map_err(anyhow::Error::from)?;

        let Some(orig_env_str) = sqlx::query_scalar::<_, String>(
            "SELECT envelope_json FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
        )
        .bind(self.site_id())
        .bind(&origin_site)
        .bind(&origin_message_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        let orig_env: Envelope =
            serde_json::from_str(&orig_env_str).map_err(anyhow::Error::from)?;

        let (result_to, result_cc) =
            orig_env.reply_all_recipients(&conv_addr, Some(&snap.target_address));
        if result_to.is_empty() {
            return Ok(());
        }

        let res_msg_id = new_uuid_v4().hyphenated().to_string();
        let mut refs = orig_env.references.clone();
        if !refs.contains(&orig_env.message_id) {
            refs.push(orig_env.message_id.clone());
        }

        let result_envelope = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: self.site_id().to_owned(),
            message_id: res_msg_id.clone(),
            from: conv_addr.clone(),
            to: result_to.clone(),
            cc: result_cc.clone(),
            in_reply_to: Some(orig_env.message_id.clone()),
            references: refs,
            issued_at: now,
            expires_at: None,
            kind: MessageKind::Result,
            payload: Payload {
                text: final_text.to_owned(),
                model: snap.payload.model.clone(),
                harness: snap.payload.harness.clone(),
                outcome: Some(outcome),
                turn_id: Some(turn_id),
                request_message_id: Some(orig_env.message_id.clone()),
                metadata: Value::Object(Map::new()),
            },
            attachments: attachments.to_vec(),
            sponsored_by: None,
            invoked_by: None,
        };

        let signed_result = self
            .identity
            .sign_envelope(result_envelope)
            .map_err(FedError::Internal)?;
        let res_env_str = to_json(&signed_result.envelope)?;
        let refs_json = to_json(&signed_result.envelope.references)?;

        sqlx::query(
            "INSERT INTO fed_envelopes
                (site_id, origin_site, message_id, content_hash, envelope_json, signature_b64,
                 from_address, kind, in_reply_to, references_json, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'result', $8, $9, $10, NULL)",
        )
        .bind(self.site_id())
        .bind(&signed_result.envelope.origin_site)
        .bind(&signed_result.envelope.message_id)
        .bind(&signed_result.content_hash)
        .bind(&res_env_str)
        .bind(&signed_result.signature_b64)
        .bind(signed_result.envelope.from.as_canonical())
        .bind(&signed_result.envelope.in_reply_to)
        .bind(&refs_json)
        .bind(dt_to_ms(signed_result.envelope.issued_at))
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE fed_turns SET result_message_id = $2 WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(&res_msg_id)
        .execute(&mut *tx)
        .await?;

        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for addr in &result_to {
            if seen.insert(addr.clone()) {
                targets.push((addr.clone(), "to"));
            }
        }
        for addr in &result_cc {
            if seen.insert(addr.clone()) {
                targets.push((addr.clone(), "cc"));
            }
        }

        for (recipient, role) in targets {
            let delivery_id = new_uuid_v4().hyphenated().to_string();
            let recip_str = recipient.as_canonical();
            let initial_status = if recipient.site == self.site_id() {
                "delivering_local"
            } else {
                "pending_delivery"
            };
            sqlx::query(
                "INSERT INTO fed_origin_deliveries
                    (id, site_id, message_id, recipient_address, recipient_site, role, status)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(&delivery_id)
            .bind(self.site_id())
            .bind(&res_msg_id)
            .bind(&recip_str)
            .bind(&recipient.site)
            .bind(role)
            .bind(initial_status)
            .execute(&mut *tx)
            .await?;

            if recipient.site == self.site_id() {
                if let Ok(receipt) = self
                    .record_delivery_tx(&mut *tx, &signed_result, &recipient, role)
                    .await
                {
                    if receipt.admitted_turn_id.is_some() {
                        if let Ok(Some(conv_rec)) = self.load_agent_config_tx(&mut *tx, &recipient).await {
                            effects.notify_harness(&conv_rec.harness);
                        } else {
                            effects.notify_turns_all = true;
                        }
                    }
                    self.apply_receipt_to_origin_delivery_tx(
                        &mut *tx,
                        self.site_id(),
                        &res_msg_id,
                        &recip_str,
                        &receipt,
                    )
                    .await?;
                }
            } else {
                let mut uploads = Vec::new();
                for att in attachments {
                    if att.size_bytes <= crate::federation::blobs::INLINE_ATTACHMENT_THRESHOLD_BYTES
                        && let Ok(Some((_, bytes))) = self.get_blob(&att.sha256).await
                    {
                        use base64::{Engine, engine::general_purpose::STANDARD};
                        uploads.push(AttachmentUpload {
                            name: att.name.clone(),
                            media_type: att.media_type.clone(),
                            sha256: att.sha256.clone(),
                            content_b64: STANDARD.encode(&bytes),
                        });
                    }
                }
                let inbox_payload = crate::federation::types::PeerInboxPayload {
                    signed_envelope: signed_result.clone(),
                    target_recipient: recipient.clone(),
                    delivery_role: role.to_owned(),
                    attachments: inline_uploads_within_threshold(&uploads, attachments),
                };
                let payload_json = to_json(&inbox_payload)?;
                let outbox_id = new_uuid_v4().hyphenated().to_string();
                sqlx::query(
                    "INSERT INTO fed_outbox
                        (id, site_id, kind, target_site, target_recipient, message_id, payload_json)
                     VALUES ($1, $2, 'envelope', $3, $4, $5, $6)",
                )
                .bind(&outbox_id)
                .bind(self.site_id())
                .bind(&recipient.site)
                .bind(&recip_str)
                .bind(&res_msg_id)
                .bind(&payload_json)
                .execute(&mut *tx)
                .await?;
                effects.notify_outbox = true;
            }
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // Turn Control & Frame History Queries (§4.2, §5.2, §5.3, §7.1)
    // -----------------------------------------------------------------------

    async fn authorize_turn_control_tx(
        &self,
        tx: &mut SqliteConnection,
        actor: &Actor,
        conv_addr: &Address,
        snap: &InputSnapshot,
    ) -> FedResult<()> {
        if let Some(thread_id) = studio_thread_id_from_snapshot(snap) {
            return self.authorize_thread_control_for_actor(actor, &thread_id).await;
        }
        if actor.address.same_account_id(&snap.from) {
            return Ok(());
        }
        if let Some(conv) = load_agent_by_identity_any_status_tx(&mut *tx, self.site_id(), conv_addr).await? {
            if let Ok(creator) = Address::from_str(&conv.creator_address)
                && actor.address.same_account_id(&creator)
            {
                return Ok(());
            }
            if self
                .is_worker_owner_or_admin_tx(&mut *tx, &actor.address, &conv.worker_address)
                .await?
            {
                return Ok(());
            }
        } else if self.is_site_admin_tx(&mut *tx, actor).await? {
            return Ok(());
        }
        Err(FedError::Forbidden(
            "Actor lacks permission to control this turn".into(),
        ))
    }

    pub async fn steer_turn(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        req: SteerTurnRequest,
    ) -> FedResult<TurnSteerDirective> {
        let instruction = req.instruction.trim();
        if instruction.is_empty() {
            return Err(FedError::BadRequest(
                "Steer instruction cannot be empty".into(),
            ));
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let turn_id_str = turn_id.hyphenated().to_string();
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;

        let pre = sqlx::query(
            "SELECT conversation_address, input_snapshot FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;

        let conv_addr = Address::from_str(pre.get::<&str, _>(0))?;
        let snap: InputSnapshot =
            serde_json::from_str(pre.get::<&str, _>(1)).map_err(anyhow::Error::from)?;
        self.authorize_turn_control_tx(&mut *tx, actor, &conv_addr, &snap)
            .await?;
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::Conversation(conv_addr),
            now,
            &mut effects,
        )
        .await?;

        let row = sqlx::query(
            "SELECT t.status, t.current_attempt_id, t.cancel_requested_at,
                    a.supports_steer, a.lease_expires_at
             FROM fed_turns t
             LEFT JOIN fed_turn_attempts a ON a.id = t.current_attempt_id
             WHERE t.site_id = $1 AND t.id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let status: String = row.get(0);
        let attempt_id = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let cancel_requested = row.get::<Option<i64>, _>(2).is_some();
        let supports_steer = row.get::<Option<i64>, _>(3).map(|v| v != 0);
        let lease_expires_ms: Option<i64> = row.get(4);

        if status != "running"
            || cancel_requested
            || supports_steer != Some(true)
            || lease_expires_ms.is_none_or(|exp| now_ms >= exp)
        {
            return Err(FedError::conflict(format!(
                "Cannot steer turn {turn_id} (status={status}, cancel_requested={cancel_requested})"
            )));
        }
        let attempt_id =
            attempt_id.ok_or_else(|| FedError::conflict("Target turn has no active attempt"))?;
        let attempt_id_str = attempt_id.hyphenated().to_string();

        let next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(steer_seq), 0) + 1
             FROM fed_turn_steers WHERE attempt_id = $1",
        )
        .bind(&attempt_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let steer_id = new_uuid_v4();
        let steer_id_str = steer_id.hyphenated().to_string();
        let requested_by = actor.address.as_canonical();
        sqlx::query(
            "INSERT INTO fed_turn_steers
                (id, site_id, turn_id, attempt_id, steer_seq, instruction, requested_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&steer_id_str)
        .bind(self.site_id())
        .bind(&turn_id_str)
        .bind(&attempt_id_str)
        .bind(next_seq)
        .bind(instruction)
        .bind(&requested_by)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        effects.apply(self);
        Ok(TurnSteerDirective {
            steer_seq: next_seq as u64,
            id: steer_id,
            instruction: instruction.to_owned(),
            requested_by,
            created_at: now,
        })
    }

    pub async fn cancel_turn(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        req: CancelTurnRequest,
    ) -> FedResult<CancelTurnResponse> {
        let now = Utc::now();
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;
        let resp = self
            .cancel_turn_core_tx(
                &mut *tx,
                actor,
                turn_id,
                req.reason.as_deref(),
                false,
                now,
                &mut effects,
            )
            .await?;
        tx.commit().await?;
        effects.apply(self);
        Ok(resp)
    }

    /// Internal-only force cancellation (for Account `Archive`/`DELETE` and `ThreadParticipant` eviction).
    pub(crate) async fn force_cancel_turn_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        actor_addr: &Address,
        reason: &str,
        now_ms: i64,
    ) -> FedResult<()> {
        let actor = Actor {
            address: actor_addr.clone(),
            is_human: true,
            user_id: None,
        };
        let mut effects = PostCommitEffects::default();
        let _ = self
            .cancel_turn_core_tx(
                &mut *tx,
                &actor,
                turn_id,
                Some(reason),
                true,
                ms_to_dt(now_ms),
                &mut effects,
            )
            .await?;
        effects.apply(self);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn cancel_turn_core_tx(
        &self,
        tx: &mut SqliteConnection,
        actor: &Actor,
        turn_id: Uuid,
        reason: Option<&str>,
        internal_force: bool,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<CancelTurnResponse> {
        let now_ms = dt_to_ms(now);
        let turn_id_str = turn_id.hyphenated().to_string();

        let pre = sqlx::query(
            "SELECT conversation_address, input_snapshot FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;
        let conv_addr = Address::from_str(pre.get::<&str, _>(0))?;
        let snap: InputSnapshot =
            serde_json::from_str(pre.get::<&str, _>(1)).map_err(anyhow::Error::from)?;

        if !internal_force {
            self.authorize_turn_control_tx(&mut *tx, actor, &conv_addr, &snap)
                .await?;
        }
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::Conversation(conv_addr.clone()),
            now,
            effects,
        )
        .await?;

        let row = sqlx::query(
            "SELECT status, current_attempt_id, request_id, cancel_requested_at, cancel_reason
             FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let status: String = row.get(0);
        let current_attempt_id = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let request_id = row
            .get::<Option<String>, _>(2)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let existing_cancel_at: Option<i64> = row.get(3);
        let existing_reason: Option<String> = row.get(4);

        if status == "cancelled" {
            return Ok(CancelTurnResponse {
                turn_id,
                status,
                idempotent: true,
                cancel_requested_at: existing_cancel_at.map(ms_to_dt),
            });
        }
        if matches!(
            status.as_str(),
            "completed" | "failed" | "session_lost" | "uncertain"
        ) {
            return Err(FedError::conflict(format!(
                "Turn {turn_id} already reached terminal status '{status}'"
            )));
        }

        let reason_text = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or(existing_reason)
            .unwrap_or_else(|| "Cancelled by request".to_owned());
        let cancel_at_ms = existing_cancel_at.unwrap_or(now_ms);
        let actor_str = actor.address.as_canonical();

        if matches!(status.as_str(), "queued" | "reconciling") || internal_force {
            let mut was_unstarted = status == "queued";
            if let Some(att_id) = current_attempt_id {
                let att_str = att_id.hyphenated().to_string();
                let att_row = sqlx::query(
                    "SELECT status, last_checkpoint_seq FROM fed_turn_attempts WHERE id = $1",
                )
                .bind(&att_str)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(ar) = att_row {
                    let a_stat: String = ar.get(0);
                    let a_seq: i64 = ar.get(1);
                    if a_stat == "claimed" && a_seq == 0 {
                        was_unstarted = true;
                    }
                    sqlx::query(
                        "UPDATE fed_turn_attempts
                         SET status = 'cancelled', agent_token_hash = NULL, finished_at = $2
                         WHERE id = $1",
                    )
                    .bind(&att_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'cancelled', current_attempt_id = NULL,
                     cancel_requested_at = $2, cancel_reason = $3, cancel_requested_by = $4,
                     outcome_summary = $3, finished_at = $5, updated_at = $5
                 WHERE id = $1",
            )
            .bind(&turn_id_str)
            .bind(cancel_at_ms)
            .bind(&reason_text)
            .bind(&actor_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            if was_unstarted {
                self.rollback_unstarted_turn_context_tx(
                    &mut *tx, turn_id, &snap, &conv_addr, now, false,
                )
                .await?;
            }
            if let Some(upd) = self
                .finalize_active_thread_run_tx(
                    &mut *tx,
                    turn_id,
                    "cancelled",
                    &reason_text,
                    None,
                    now,
                )
                .await?
            {
                effects.push_run_update(upd);
            }
            if request_id.is_some() && !is_studio_turn(&snap) {
                self.emit_result_status_envelope_tx(
                    &mut *tx,
                    turn_id,
                    TurnOutcome::Cancelled,
                    "",
                    &[],
                    now,
                    effects,
                )
                .await?;
            }
            let _ = self
                .admit_next_turn_with_effects_tx(&mut *tx, &conv_addr, now, effects)
                .await?;
            effects.refresh_deadline = true;
            return Ok(CancelTurnResponse {
                turn_id,
                status: "cancelled".into(),
                idempotent: false,
                cancel_requested_at: Some(ms_to_dt(cancel_at_ms)),
            });
        }

        // status in {"claimed", "running"} and not internal_force: cooperative fence
        sqlx::query(
            "UPDATE fed_turns
             SET cancel_requested_at = $2, cancel_reason = $3, cancel_requested_by = $4, updated_at = $5
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(cancel_at_ms)
        .bind(&reason_text)
        .bind(&actor_str)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        if let Some(upd) = self.load_run_update_for_turn_tx(&mut *tx, turn_id).await? {
            effects.push_run_update(upd);
        }
        Ok(CancelTurnResponse {
            turn_id,
            status,
            idempotent: false,
            cancel_requested_at: Some(ms_to_dt(cancel_at_ms)),
        })
    }

    /// Commit a terminal outcome for a `reconciling` Turn and admit the next request (§4.2).
    /// Shared by operator `/reconcile` and dead-worker takeover (§5.1).
    #[allow(clippy::too_many_arguments)]
    async fn finalize_reconciling_turn_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        attempt_id: Option<&str>,
        request_id: Option<Uuid>,
        snap: &InputSnapshot,
        conv_addr: &Address,
        outcome: TurnOutcome,
        summary_text: &str,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(now);
        let turn_id_str = turn_id.hyphenated().to_string();
        let eff_str = outcome.as_str();
        if let Some(att_str) = attempt_id {
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = $2, agent_token_hash = NULL, finished_at = $3
                 WHERE id = $1",
            )
            .bind(att_str)
            .bind(eff_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "UPDATE fed_turns
             SET status = $2, current_attempt_id = NULL, outcome_summary = $3,
                 finished_at = $4, updated_at = $4
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(eff_str)
        .bind(summary_text)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        if let Some(upd) = self
            .finalize_active_thread_run_tx(&mut *tx, turn_id, eff_str, summary_text, None, now)
            .await?
        {
            effects.push_run_update(upd);
        }
        if request_id.is_some() && !is_studio_turn(snap) {
            self.emit_result_status_envelope_tx(
                &mut *tx,
                turn_id,
                outcome,
                "",
                &[],
                now,
                effects,
            )
            .await?;
        }
        let _ = self
            .admit_next_turn_with_effects_tx(&mut *tx, conv_addr, now, effects)
            .await?;
        effects.refresh_deadline = true;
        Ok(())
    }

    /// Once `worker_instance_id` owns the harness lease, started attempts left by any other
    /// instance are permanently fenced from self-healing. Close them as `uncertain` (never
    /// replayed, since side effects may have happened) so they stop blocking the conversation.
    async fn finalize_superseded_reconciling_turns_tx(
        &self,
        tx: &mut SqliteConnection,
        harness: &str,
        worker_instance_id: &str,
        now: DateTime<Utc>,
        effects: &mut PostCommitEffects,
    ) -> FedResult<()> {
        let rows = sqlx::query(
            "SELECT t.id, t.current_attempt_id, t.request_id, t.input_snapshot,
                    t.conversation_address, t.cancel_requested_at, t.cancel_reason
             FROM fed_turns t
             JOIN fed_turn_attempts a ON a.id = t.current_attempt_id
             WHERE t.site_id = $1
               AND t.status = 'reconciling'
               AND a.status = 'expired_reconciling'
               AND a.harness = $2
               AND a.worker_instance_id <> $3
             ORDER BY t.created_at ASC",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(worker_instance_id)
        .fetch_all(&mut *tx)
        .await?;

        for row in rows {
            let turn_id = parse_uuid(row.get::<&str, _>(0))?;
            let attempt_id: Option<String> = row.get(1);
            let request_id = row
                .get::<Option<String>, _>(2)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let snap: InputSnapshot =
                serde_json::from_str(row.get::<&str, _>(3)).map_err(anyhow::Error::from)?;
            let conv_addr = Address::from_str(row.get::<&str, _>(4))?;
            let cancel_reason: Option<String> = row.get(6);
            let (outcome, summary) = if row.get::<Option<i64>, _>(5).is_some() {
                (
                    TurnOutcome::Cancelled,
                    cancel_reason.unwrap_or_else(|| "Cancelled by request".into()),
                )
            } else {
                (TurnOutcome::Uncertain, SUPERSEDED_WORKER_SUMMARY.to_owned())
            };
            tracing::warn!(%turn_id, harness, outcome = outcome.as_str(), "Closing turn left by a replaced worker");
            self.finalize_reconciling_turn_tx(
                &mut *tx,
                turn_id,
                attempt_id.as_deref(),
                request_id,
                &snap,
                &conv_addr,
                outcome,
                &summary,
                now,
                effects,
            )
            .await?;
        }
        Ok(())
    }

    pub async fn reconcile_turn(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        req: ReconcileTurnRequest,
    ) -> FedResult<ReconcileTurnResponse> {
        let now = Utc::now();
        let turn_id_str = turn_id.hyphenated().to_string();
        let mut effects = PostCommitEffects::default();
        let mut tx = self.db.begin_write().await?;

        let pre = sqlx::query(
            "SELECT conversation_address, input_snapshot FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;
        let conv_addr = Address::from_str(pre.get::<&str, _>(0))?;
        let snap: InputSnapshot =
            serde_json::from_str(pre.get::<&str, _>(1)).map_err(anyhow::Error::from)?;

        self.authorize_turn_control_tx(&mut *tx, actor, &conv_addr, &snap)
            .await?;
        self.materialize_expired_state_with_effects_tx(
            &mut *tx,
            ExpiryScope::Conversation(conv_addr.clone()),
            now,
            &mut effects,
        )
        .await?;

        let row = sqlx::query(
            "SELECT status, current_attempt_id, request_id, cancel_requested_at
             FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let status: String = row.get(0);
        if status != "reconciling" {
            return Err(FedError::conflict(format!(
                "Turn {turn_id} is not in 'reconciling' state (status: {status})"
            )));
        }
        let att_id_str: Option<String> = row.get(1);
        let request_id = row
            .get::<Option<String>, _>(2)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let cancel_requested = row.get::<Option<i64>, _>(3).is_some();
        let effective_outcome = if cancel_requested {
            TurnOutcome::Cancelled
        } else {
            req.outcome
        };
        let eff_str = effective_outcome.as_str();
        let summary_text = req
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Reconciled by operator");

        self.finalize_reconciling_turn_tx(
            &mut *tx,
            turn_id,
            att_id_str.as_deref(),
            request_id,
            &snap,
            &conv_addr,
            effective_outcome,
            summary_text,
            now,
            &mut effects,
        )
        .await?;

        effects.refresh_deadline = true;
        tx.commit().await?;
        effects.apply(self);
        Ok(ReconcileTurnResponse {
            turn_id,
            status: eff_str.to_owned(),
        })
    }

    async fn authorized_history_attempt(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        attempt_id: Option<Uuid>,
    ) -> FedResult<Option<Uuid>> {
        let turn_id_str = turn_id.to_string();
        let row = sqlx::query(
            "SELECT conversation_address, current_attempt_id, input_snapshot
             FROM fed_turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;

        let conv_addr = Address::from_str(row.get::<&str, _>(0))?;
        let current_attempt = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let snap: InputSnapshot =
            serde_json::from_str(row.get::<&str, _>(2)).map_err(anyhow::Error::from)?;

        // Authorize viewer ACL (§5.2).
        if let Some(thread_id) = studio_thread_id_from_snapshot(&snap) {
            self.authorize_thread_read_for_actor(actor, &thread_id)
                .await?;
        } else {
            let mut allowed = actor.address.same_account_id(&snap.from)
                || self.is_site_admin_async(actor).await?;
            if !allowed {
                let mut conn = self.db.pool().acquire().await?;
                if let Some(conv) =
                    load_agent_by_identity_any_status_tx(&mut conn, self.site_id(), &conv_addr).await?
                {
                    if let Ok(creator) = Address::from_str(&conv.creator_address)
                        && actor.address.same_account_id(&creator)
                    {
                        allowed = true;
                    } else if self
                        .is_worker_owner_or_admin_tx(&mut conn, &actor.address, &conv.worker_address)
                        .await?
                    {
                        allowed = true;
                    }
                }
            }
            if !allowed {
                return Err(FedError::Forbidden(
                    "Actor lacks permission to inspect history for this turn".into(),
                ));
            }
        }

        let selected_attempt = if let Some(req_att) = attempt_id {
            let exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (
                    SELECT 1 FROM fed_turn_attempts
                    WHERE site_id = $1 AND id = $2 AND turn_id = $3
                )",
            )
            .bind(self.site_id())
            .bind(req_att.hyphenated().to_string())
            .bind(&turn_id_str)
            .fetch_one(self.db.pool())
            .await?
                != 0;
            if !exists {
                return Err(FedError::NotFound(format!(
                    "Attempt {req_att} not found for turn {turn_id}"
                )));
            }
            Some(req_att)
        } else if let Some(cur) = current_attempt {
            Some(cur)
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM fed_turn_attempts
                 WHERE site_id = $1 AND turn_id = $2
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&turn_id_str)
            .fetch_optional(self.db.pool())
            .await?
            .as_deref()
            .map(parse_uuid)
            .transpose()?
        };

        Ok(selected_attempt)
    }

    pub async fn get_turn_activities(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        attempt_id: Option<Uuid>,
        after_seq: u64,
    ) -> FedResult<Value> {
        const PAGE_SIZE: usize = 100;
        let attempt_id = self.authorized_history_attempt(actor, turn_id, attempt_id).await?;
        let mut activities = Vec::new();
        if let Some(id) = attempt_id {
            let rows = sqlx::query(
                "SELECT activity_seq, event_json FROM studio_run_activities
                 WHERE attempt_id = $1 AND activity_seq > $2 ORDER BY activity_seq LIMIT $3",
            )
            .bind(id.to_string())
            .bind(i64::try_from(after_seq).unwrap_or(i64::MAX))
            .bind((PAGE_SIZE + 1) as i64)
            .fetch_all(self.db.pool())
            .await?;
            for row in rows {
                let event = crate::federation::db::parse_json(row.get(1))?;
                activities.push(json!({ "activity_seq": row.get::<i64, _>(0), "event": event }));
            }
        }
        let has_more = activities.len() > PAGE_SIZE;
        activities.truncate(PAGE_SIZE);
        Ok(json!({
            "turn_id": turn_id,
            "attempt_id": attempt_id,
            "activities": activities,
            "has_more": has_more,
        }))
    }

    pub async fn get_turn_frames(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        attempt_id: Option<Uuid>,
        after_seq: u64,
    ) -> FedResult<TurnFramesResponse> {
        let selected_attempt = self.authorized_history_attempt(actor, turn_id, attempt_id).await?;
        let Some(att_id) = selected_attempt else {
            return Ok(TurnFramesResponse {
                turn_id,
                attempt_id: None,
                last_frame_seq: 0,
                frames: Vec::new(),
            });
        };

        let att_str = att_id.hyphenated().to_string();
        let last_frame_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(frame_seq), 0) FROM fed_turn_frames WHERE attempt_id = $1",
        )
        .bind(&att_str)
        .fetch_one(self.db.pool())
        .await?;

        let frame_rows = sqlx::query(
            "SELECT frame_seq, raw_json, created_at
             FROM fed_turn_frames
             WHERE attempt_id = $1 AND frame_seq > $2
             ORDER BY frame_seq ASC",
        )
        .bind(&att_str)
        .bind(i64::try_from(after_seq).unwrap_or(i64::MAX))
        .fetch_all(self.db.pool())
        .await?;

        let mut frames = Vec::with_capacity(frame_rows.len());
        for r in frame_rows {
            let created_ms: i64 = r.get(2);
            frames.push(TurnFrameDto {
                frame_seq: r.get::<i64, _>(0) as u64,
                raw_json: r.get(1),
                created_at: Some(
                    ms_to_dt(created_ms).to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                ),
            });
        }

        Ok(TurnFramesResponse {
            turn_id,
            attempt_id: Some(att_id),
            last_frame_seq: last_frame_seq as u64,
            frames,
        })
    }

    /// List turns for a conversation (pure read with inline expiry projection, §5.3 & §7.1).
    pub async fn list_conversation_turns(
        &self,
        actor: &Actor,
        addr: &Address,
    ) -> FedResult<Vec<Value>> {
        let mut conn = self.db.pool().acquire().await?;
        let conv = load_agent_by_identity_any_status_tx(&mut conn, self.site_id(), addr)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Conversation {addr} not found")))?;

        let mut allowed = actor.address.same_account_id(&conv.address)
            || self.is_site_admin_tx(&mut *conn, actor).await?;
        if !allowed
            && let Ok(creator) = Address::from_str(&conv.creator_address)
            && actor.address.same_account_id(&creator)
        {
            allowed = true;
        }
        if !allowed {
            allowed = self
                .is_worker_owner_or_admin_tx(&mut conn, &actor.address, &conv.worker_address)
                .await?;
        }
        if !allowed {
            return Err(FedError::Forbidden(format!(
                "Actor lacks permission to inspect turns for {}",
                conv.address
            )));
        }
        drop(conn);

        let now_ms = dt_to_ms(Utc::now());
        let rows = sqlx::query(
            "SELECT t.id, t.status, t.request_id, t.origin_site, t.origin_message_id,
                    t.current_attempt_id, t.unstarted_requeue_count, t.outcome_summary,
                    t.result_message_id, t.cancel_requested_at, t.cancel_reason,
                    t.created_at, t.updated_at, t.finished_at,
                    a.status, a.lease_expires_at, a.last_checkpoint_seq, a.session_id
             FROM fed_turns t
             LEFT JOIN fed_turn_attempts a ON a.id = t.current_attempt_id
             WHERE t.site_id = $1 AND t.conversation_address = $2
             ORDER BY t.created_at DESC",
        )
        .bind(self.site_id())
        .bind(conv.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let db_status: String = r.get(1);
            let cancel_req_at: Option<i64> = r.get(9);
            let att_lease_ms: Option<i64> = r.get(15);
            let projected_status = match (db_status.as_str(), att_lease_ms) {
                ("claimed", Some(exp)) if now_ms >= exp => {
                    if cancel_req_at.is_some() {
                        "cancelled"
                    } else {
                        "queued"
                    }
                }
                ("running", Some(exp)) if now_ms >= exp => "reconciling",
                _ => db_status.as_str(),
            };
            out.push(json!({
                "turn_id": r.get::<String, _>(0),
                "conversation_address": conv.address,
                "status": projected_status,
                "request_id": r.get::<Option<String>, _>(2),
                "origin_site": r.get::<String, _>(3),
                "origin_message_id": r.get::<String, _>(4),
                "current_attempt_id": r.get::<Option<String>, _>(5),
                "unstarted_requeue_count": r.get::<i64, _>(6),
                "outcome_summary": r.get::<Option<String>, _>(7),
                "result_message_id": r.get::<Option<String>, _>(8),
                "cancel_requested_at": cancel_req_at.map(ms_to_dt),
                "cancel_reason": r.get::<Option<String>, _>(10),
                "created_at": ms_to_dt(r.get(11)),
                "updated_at": ms_to_dt(r.get(12)),
                "finished_at": r.get::<Option<i64>, _>(13).map(ms_to_dt),
                "attempt_status": r.get::<Option<String>, _>(14),
                "lease_expires_at": att_lease_ms.map(ms_to_dt),
                "last_checkpoint_seq": r.get::<Option<i64>, _>(16),
                "session_id": r.get::<Option<String>, _>(17),
            }));
        }
        Ok(out)
    }

    async fn load_run_ids_for_turn_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
    ) -> FedResult<Option<(String, Option<String>, String)>> {
        let row = sqlx::query(
            "SELECT r.thread_id, th.project_id, r.run_id
             FROM studio_thread_runs r
             JOIN studio_threads th ON th.id = r.thread_id
             WHERE r.turn_id = $1 AND r.status = 'running'
             LIMIT 1",
        )
        .bind(turn_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?;
        Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
    }

    async fn load_run_update_for_turn_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
    ) -> FedResult<Option<StudioRunUpdate>> {
        let Some((thread_id, project_id, run_id)) = self.load_run_ids_for_turn_tx(tx, turn_id).await? else {
            return Ok(None);
        };
        let row = sqlx::query(
            "SELECT r.id, r.run_id, r.agent, r.triggered_by_seq, r.status, r.started_at,
                    r.duration, r.summary, r.stream_preview, r.events_json, r.produced_post_seq,
                    t.status, a.status, a.lease_expires_at, t.cancel_requested_at,
                    r.turn_id, a.id, a.worker_id, a.harness, a.session_id,
                    a.last_checkpoint_seq, a.created_at, r.finished_at, t.finished_at,
                    (SELECT MAX(frame_seq) FROM fed_turn_frames ff WHERE ff.attempt_id = a.id),
                    r.usage_json
             FROM studio_thread_runs r
             LEFT JOIN fed_turns t ON t.id = r.turn_id
             LEFT JOIN fed_turn_attempts a
               ON a.id = COALESCE(
                    t.current_attempt_id,
                    (SELECT a2.id FROM fed_turn_attempts a2
                     WHERE a2.turn_id = t.id
                     ORDER BY a2.created_at DESC, a2.rowid DESC LIMIT 1)
                  )
             WHERE r.run_id = $1",
        )
        .bind(&run_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let run_status: String = r.get(4);
        let turn_status: Option<String> = r.get(11);
        let att_status: Option<String> = r.get(12);
        let att_lease: Option<i64> = r.get(13);
        let cancel_req: Option<i64> = r.get(14);
        let turn_id_val: Option<String> = r.get(15);
        let attempt_id_val: Option<String> = r.get(16);
        let worker_id: Option<String> = r.get(17);
        let harness: Option<String> = r.get(18);
        let session_id: Option<String> = r
            .get::<Option<String>, _>(19)
            .filter(|s| !s.trim().is_empty());
        let last_checkpoint_seq: Option<i64> = r.get(20);
        let claimed_at = r.get::<Option<i64>, _>(21).map(ms_to_dt);
        let row_finished = r
            .get::<Option<String>, _>(22)
            .filter(|s| !s.trim().is_empty());
        let t_finished = r
            .get::<Option<i64>, _>(23)
            .map(|ms| ms_to_dt(ms).to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
        let finished_at = row_finished.or(t_finished);
        let last_frame_seq: Option<i64> = r.get(24);
        let usage_dto: Option<RunUsageMetricsDto> = r
            .get::<Option<String>, _>(25)
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let now_ms = dt_to_ms(Utc::now());
        let delivery_stage = if run_status != "running" {
            None
        } else {
            match turn_status.as_deref() {
                Some("completed" | "failed" | "cancelled" | "session_lost" | "uncertain") => None,
                Some("claimed") if att_lease.is_some_and(|e| now_ms >= e) && cancel_req.is_some() => None,
                Some("reconciling") => Some("reconciling"),
                Some("running") if att_lease.is_some_and(|e| now_ms >= e) => Some("reconciling"),
                Some("running") => Some("running"),
                Some("claimed") if att_lease.is_some_and(|e| now_ms < e) => Some("claimed"),
                Some("queued") | Some("claimed") => Some("queued"),
                _ => None,
            }
        };
        let events_val: Value =
            serde_json::from_str(r.get::<&str, _>(9)).unwrap_or_else(|_| json!([]));
        let mut payload = json!({
            "id": r.get::<String, _>(0),
            "runId": run_id,
            "turnId": turn_id_val,
            "attemptId": attempt_id_val,
            "agent": r.get::<String, _>(2),
            "triggeredBySeq": r.get::<Option<i64>, _>(3).unwrap_or(0),
            "status": run_status,
            "deliveryStage": delivery_stage,
            "turnStatus": turn_status,
            "attemptStatus": att_status,
            "workerId": worker_id,
            "harness": harness,
            "sessionId": session_id,
            "lastCheckpointSeq": last_checkpoint_seq,
            "lastFrameSeq": last_frame_seq,
            "startedAt": r.get::<String, _>(5),
            "claimedAt": claimed_at,
            "finishedAt": finished_at,
            "leaseExpiresAt": att_lease.map(ms_to_dt),
            "cancelRequestedAt": cancel_req.map(ms_to_dt),
            "duration": r.get::<String, _>(6),
            "summary": r.get::<String, _>(7),
            "streamPreview": r.get::<Option<String>, _>(8),
            "events": events_val,
            "producedPostSeq": r.get::<Option<i64>, _>(10),
        });
        if let Some(u) = usage_dto {
            payload["usage"] = serde_json::to_value(u).unwrap_or(Value::Null);
        }
        Ok(Some(StudioRunUpdate {
            event_kind: None,
            thread_id,
            project_id,
            run_id,
            payload,
        }))
    }
}

pub(crate) async fn parse_studio_post_attachments_tx(
    tx: &mut SqliteConnection,
    site_id: &str,
    atts_raw: &str,
    include_non_blob_descriptors: bool,
) -> Vec<AttachmentManifest> {
    let Ok(val) = serde_json::from_str::<Value>(atts_raw) else {
        return Vec::new();
    };
    if let Ok(manifests) = serde_json::from_value::<Vec<AttachmentManifest>>(val.clone()) {
        return manifests;
    }
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("attachment.bin")
            .to_owned();
        let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
        let blob_sha = uri
            .strip_prefix("chobits-blob://sha256/")
            .and_then(|rest| rest.split_once('/').map(|(sha, _)| sha))
            .or_else(|| {
                uri.strip_prefix("/fed/v1/blobs/")
                    .map(|rest| rest.split(['/', '?']).next().unwrap_or(rest))
            })
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(sha) = blob_sha
            && let Ok(Some((media_type, size_bytes))) = sqlx::query_as::<_, (String, i64)>(
                "SELECT media_type, size_bytes FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
            )
            .bind(site_id)
            .bind(sha.to_ascii_lowercase())
            .fetch_optional(&mut *tx)
            .await
        {
            out.push(AttachmentManifest {
                name,
                media_type,
                size_bytes: size_bytes.max(0) as u64,
                sha256: sha.to_ascii_lowercase(),
            });
        } else if include_non_blob_descriptors {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("");
            let size_str = item.get("size").and_then(Value::as_str).unwrap_or("");
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("application/octet-stream")
                .to_owned();
            let size_bytes = item
                .get("size")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| size_str.trim().parse::<u64>().unwrap_or(0));
            if let Ok(digest) = crate::federation::crypto::canonical_hash(&json!({
                "kind": kind,
                "name": name,
                "path": path,
                "size": size_str,
                "uri": uri,
            })) {
                out.push(AttachmentManifest {
                    name,
                    media_type: kind,
                    size_bytes,
                    sha256: digest,
                });
            }
        }
    }
    out
}

/// Lightweight fallback extractor for older workers that emit usage inside raw JSON frames
/// without populating `CheckpointRequest::usage`. Never fabricates missing fields.
fn extract_usage_from_raw_frames(raw_frames: &[String]) -> Option<WorkerRunUsage> {
    fn u64_of(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
        for k in keys {
            if let Some(v) = obj.get(*k)
                && let Some(n) = v.as_u64()
            {
                return Some(n);
            }
        }
        None
    }
    fn cached_of(obj: &Map<String, Value>) -> Option<u64> {
        if let Some(d) = u64_of(
            obj,
            &["cached_input_tokens", "cachedInputTokens", "cache_read_tokens"],
        ) {
            return Some(d);
        }
        let r = u64_of(obj, &["cache_read_input_tokens", "cacheRead"]);
        let w = u64_of(obj, &["cache_creation_input_tokens", "cacheWrite"]);
        match (r, w) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
    fn cost_micros_of(val: Option<&Value>) -> Option<u64> {
        let f = val?.as_f64()?;
        (f.is_finite() && f >= 0.0).then(|| (f * 1_000_000.0).round() as u64)
    }

    let mut out = WorkerRunUsage::default();
    for line in raw_frames {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let mut parsed = WorkerRunUsage::default();
        if obj.get("type").and_then(Value::as_str) == Some("result") {
            if let Some(u) = obj.get("usage").and_then(Value::as_object) {
                parsed.input_tokens = u64_of(u, &["input_tokens", "inputTokens"]);
                parsed.cached_input_tokens = cached_of(u);
                parsed.output_tokens = u64_of(u, &["output_tokens", "outputTokens"]);
                parsed.reasoning_tokens =
                    u64_of(u, &["reasoning_tokens", "reasoningTokens", "thinking_tokens"]);
            }
            parsed.cost_micros_usd = cost_micros_of(obj.get("total_cost_usd"));
            if let Some(models) = obj.get("modelUsage").and_then(Value::as_object) {
                parsed.context_limit_tokens = models
                    .values()
                    .filter_map(Value::as_object)
                    .filter_map(|m| u64_of(m, &["contextWindow", "context_window"]))
                    .max();
            }
        } else if obj.get("method").and_then(Value::as_str) == Some("thread/tokenUsage/updated")
            && let Some(tu) = obj
                .get("params")
                .and_then(|p| p.get("tokenUsage"))
                .and_then(Value::as_object)
        {
            if let Some(total) = tu.get("total").and_then(Value::as_object) {
                parsed.input_tokens = u64_of(total, &["inputTokens", "input_tokens"]);
                parsed.cached_input_tokens = cached_of(total);
                parsed.output_tokens = u64_of(total, &["outputTokens", "output_tokens"]);
                parsed.reasoning_tokens =
                    u64_of(total, &["reasoningOutputTokens", "reasoning_output_tokens"]);
            }
            if let Some(last) = tu.get("last").and_then(Value::as_object) {
                parsed.context_used_tokens = u64_of(last, &["totalTokens", "total_tokens"]);
            }
            parsed.context_limit_tokens =
                u64_of(tu, &["modelContextWindow", "model_context_window"]);
        } else if let Some(u) = obj
            .get("step_update")
            .and_then(|su| su.get("usage"))
            .or_else(|| obj.get("result").and_then(|r| r.get("usage")))
            .and_then(Value::as_object)
        {
            parsed.input_tokens = u64_of(u, &["input_tokens", "inputTokens"]);
            parsed.cached_input_tokens = cached_of(u);
            parsed.output_tokens = u64_of(u, &["output_tokens", "outputTokens"]);
            parsed.reasoning_tokens =
                u64_of(u, &["reasoning_tokens", "reasoningTokens", "thinking_tokens"]);
            parsed.context_used_tokens = u64_of(u, &["context_used_tokens", "contextUsedTokens"]);
            parsed.context_limit_tokens =
                u64_of(u, &["context_limit_tokens", "contextLimitTokens", "context_window"]);
            parsed.cost_micros_usd = cost_micros_of(u.get("total_cost_usd").or_else(|| u.get("cost_usd")));
        }
        if !parsed.is_empty() {
            out.merge_from(&parsed);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn fallback_frame_usage_extractor_reads_real_frames_and_ignores_others() {
        let frames = vec![
            r#"{"event":"init","conversation_id":"s1"}"#.to_owned(),
            r#"{"event":"step_update","step_update":{"step_type":"agent_response","usage":{"input_tokens":1200,"cached_input_tokens":800,"output_tokens":150,"cost_usd":0.0125}}}"#.to_owned(),
        ];
        let u = extract_usage_from_raw_frames(&frames).unwrap();
        assert_eq!(u.input_tokens, Some(1200));
        assert_eq!(u.cached_input_tokens, Some(800));
        assert_eq!(u.output_tokens, Some(150));
        assert_eq!(u.cost_micros_usd, Some(12_500));

        let empty = vec![r#"{"event":"init"}"#.to_owned()];
        assert!(extract_usage_from_raw_frames(&empty).is_none());
    }
}
