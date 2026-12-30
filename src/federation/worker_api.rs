//! Chobits v3 Worker Execution Protocol, Admission, Fencing, Checkpointing,
//! Bounded `session_lost` Recovery & Startup Recovery (`docs/server-spec.md` §6, §8.2; `docs/worker-spec.md` §3).

use crate::federation::FederationEngine;
use crate::federation::crypto::{checkpoint_hash, sha256_hex};
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::gate::{resolve_authorized_permission, resolve_configured_permission};
use crate::federation::types::{
    Address, AgentAccessDecision, AttachmentManifest, CheckpointRequest, CheckpointResponse,
    ClaimTurnRequest, ClaimedTurn, FedError, FedResult, HarnessBinding, InputSnapshot,
    PERM_READ_ONLY, PROTOCOL_VERSION, Payload, PermissionAuthorization, RevisionEffect,
    ThreadContextPost, ThreadContextPostEdit, ThreadOpPayload, ThreadRef, TurnOutcome,
    TurnSteerDirective, min_perm, new_uuid_v4,
};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use uuid::Uuid;

pub const MAX_UNSTARTED_REQUEUES: i64 = 5;
pub const MAX_THREAD_CONTEXT_POSTS: usize = 50;
pub const MAX_THREAD_CONTEXT_BYTES: usize = 65_536;
pub const MAX_CHECKPOINT_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const EXECUTION_HOLD_TTL_MS: i64 = 24 * 60 * 60 * 1000;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn is_ephemeral_wake_mode(mode: &str) -> bool {
    matches!(
        mode.trim(),
        "summary_refresh" | "fuse_draft" | "next_prompt" | "quote_ask"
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

pub(crate) fn compute_wake_input_hash(
    wake_id: &str,
    wake_mode: &str,
    trigger_seq: Option<i64>,
    trigger_from: &Address,
    trigger_text: &str,
    trigger_attachments: &[AttachmentManifest],
    request_payload_json: &str,
) -> FedResult<String> {
    compute_wake_input_hash_with_edit(
        wake_id,
        wake_mode,
        trigger_seq,
        0,
        trigger_from,
        trigger_text,
        trigger_attachments,
        request_payload_json,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_wake_input_hash_with_edit(
    wake_id: &str,
    wake_mode: &str,
    trigger_seq: Option<i64>,
    trigger_edit_seq: i64,
    trigger_from: &Address,
    trigger_text: &str,
    trigger_attachments: &[AttachmentManifest],
    request_payload_json: &str,
) -> FedResult<String> {
    let payload_part = if trigger_seq.is_none() {
        request_payload_json
    } else {
        ""
    };
    let seq_part = if trigger_edit_seq > 0 {
        format!("{}:e{trigger_edit_seq}", trigger_seq.unwrap_or(0))
    } else {
        trigger_seq.unwrap_or(0).to_string()
    };
    Ok(sha256_hex(
        format!(
            "{wake_id}|{wake_mode}|{seq_part}|{}|{}|{}|{payload_part}",
            trigger_from.as_canonical(),
            trigger_text,
            to_json(&trigger_attachments)?
        )
        .as_bytes(),
    ))
}

#[derive(Debug, Clone)]
pub enum ExpiryScope {
    All,
    Harness(String),
}

enum ClaimAttemptOutcome {
    Claimed(Box<ClaimedTurn>),
    InitWorkspace(ThreadRef),
    Empty,
}

#[derive(Debug, Clone)]
pub struct AttemptTokenContext {
    pub attempt_id: Uuid,
    pub turn_id: Uuid,
    pub conversation_address: Address,
    pub membership_id: String,
    pub thread: ThreadRef,
    pub wake_id: Uuid,
    pub worker_id: String,
    pub harness: String,
    pub lease_expires_at: DateTime<Utc>,
    pub read_only: bool,
    pub post_seq: Option<i64>,
    pub hop_depth: u32,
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
    pub post_seq: u64,
    #[serde(default)]
    pub instruction: Option<String>,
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

impl FederationEngine {
    /// Materialize due lease and hold expirations inside an existing write transaction.
    pub(crate) async fn materialize_due_expirations_tx(
        &self,
        tx: &mut SqliteConnection,
        scope: ExpiryScope,
        now_ms: i64,
    ) -> FedResult<(usize, Vec<String>)> {
        let now_str = ms_to_dt(now_ms).to_rfc3339_opts(SecondsFormat::Micros, true);
        let mut count = 0usize;
        let mut notify_harnesses: Vec<String> = Vec::new();

        // 0. Remove expired harness worker leases so dead owners never block takeover.
        match &scope {
            ExpiryScope::All => {
                sqlx::query(
                    "DELETE FROM harness_worker_leases WHERE site_id = $1 AND lease_expires_at <= $2",
                )
                .bind(self.site_id())
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
            ExpiryScope::Harness(h) => {
                sqlx::query(
                    "DELETE FROM harness_worker_leases
                     WHERE site_id = $1 AND LOWER(harness) = LOWER($2) AND lease_expires_at <= $3",
                )
                .bind(self.site_id())
                .bind(h)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
        }

        // 1. Expire due pending execution holds.
        let expired_holds = sqlx::query(
            "SELECT id, home_site, thread_id, wake_id FROM execution_holds
             WHERE site_id = $1 AND status = 'pending' AND expires_at IS NOT NULL AND expires_at <= $2",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;
        for h in expired_holds {
            let hid: String = h.try_get("id")?;
            let hs: String = h.try_get("home_site")?;
            let tid: String = h.try_get("thread_id")?;
            let wid: String = h.try_get("wake_id")?;
            sqlx::query(
                "UPDATE execution_holds SET status = 'expired', decided_at = $2 WHERE id = $1",
            )
            .bind(&hid)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_wakes SET status = 'expired', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND wake_id = $4 AND status = 'held'",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wid)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_runs SET status = 'expired', finished_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND wake_id = $4 AND status = 'held'",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wid)
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;
            count += 1;
        }

        // 2. Expire due waiting/held wakes.
        let expired_wakes = sqlx::query(
            "SELECT home_site, thread_id, wake_id FROM thread_wakes
             WHERE site_id = $1 AND status IN ('held', 'waiting')
               AND expires_at IS NOT NULL AND expires_at <= $2",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;
        for w in expired_wakes {
            let hs: String = w.try_get("home_site")?;
            let tid: String = w.try_get("thread_id")?;
            let wid: String = w.try_get("wake_id")?;
            sqlx::query(
                "UPDATE thread_wakes SET status = 'expired', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wid)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_runs SET status = 'expired', finished_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND wake_id = $4 AND status IN ('held', 'waiting')",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wid)
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;
            count += 1;
        }

        // 3. Expire due turn attempts.
        let rows = match &scope {
            ExpiryScope::All => {
                sqlx::query(
                    "SELECT a.id, a.turn_id, a.harness, a.status,
                            t.home_site, t.thread_id, t.wake_id,
                            t.unstarted_requeue_count, t.cancel_requested_at
                     FROM turn_attempts a
                     JOIN turns t ON t.id = a.turn_id
                     WHERE a.site_id = $1 AND t.current_attempt_id = a.id
                       AND a.status IN ('claimed', 'running') AND a.lease_expires_at <= $2",
                )
                .bind(self.site_id())
                .bind(now_ms)
                .fetch_all(&mut *tx)
                .await?
            }
            ExpiryScope::Harness(harness) => {
                sqlx::query(
                    "SELECT a.id, a.turn_id, a.harness, a.status,
                            t.home_site, t.thread_id, t.wake_id,
                            t.unstarted_requeue_count, t.cancel_requested_at
                     FROM turn_attempts a
                     JOIN turns t ON t.id = a.turn_id
                     WHERE a.site_id = $1 AND t.current_attempt_id = a.id
                       AND LOWER(a.harness) = LOWER($3)
                       AND a.status IN ('claimed', 'running') AND a.lease_expires_at <= $2",
                )
                .bind(self.site_id())
                .bind(now_ms)
                .bind(harness)
                .fetch_all(&mut *tx)
                .await?
            }
        };

        for r in rows {
            let att_id: String = r.try_get("id")?;
            let turn_id: String = r.try_get("turn_id")?;
            let harness: String = r.try_get("harness")?;
            let status: String = r.try_get("status")?;
            let hs: String = r.try_get("home_site")?;
            let tid: String = r.try_get("thread_id")?;
            let wake_id: String = r.try_get("wake_id")?;
            let requeues: i64 = r.try_get("unstarted_requeue_count")?;
            let cancel_requested: bool = r.try_get::<Option<i64>, _>("cancel_requested_at")?.is_some();

            if status == "claimed" {
                if cancel_requested {
                    // Never requeue a cancelled claimed turn.
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'cancelled', agent_token_hash = NULL, finished_at = $2
                         WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'cancelled', finished_at = $2, updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = 'cancelled', finished_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wake_id)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                } else if requeues < MAX_UNSTARTED_REQUEUES {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'expired_requeued', agent_token_hash = NULL, finished_at = $2
                         WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'queued', current_attempt_id = NULL,
                             unstarted_requeue_count = unstarted_requeue_count + 1, updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    notify_harnesses.push(harness);
                } else {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'failed', agent_token_hash = NULL, finished_at = $2
                         WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'failed', outcome_summary = 'Exceeded max unstarted requeues',
                             finished_at = $2, updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'failed', final_summary = 'Exceeded max unstarted requeues',
                             updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = 'failed', summary = 'Exceeded max unstarted requeues',
                             finished_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wake_id)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                }
            } else {
                // Running expiry: never auto-repeat possible side effects.
                sqlx::query(
                    "UPDATE turn_attempts SET status = 'expired_reconciling', agent_token_hash = NULL, finished_at = $2
                     WHERE id = $1",
                )
                .bind(&att_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turns SET status = 'reconciling', updated_at = $2 WHERE id = $1",
                )
                .bind(&turn_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs SET status = 'reconciling'
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&hs)
                .bind(&tid)
                .bind(&wake_id)
                .execute(&mut *tx)
                .await?;
            }
            count += 1;
        }

        Ok((count, notify_harnesses))
    }

    /// Materialize due lease and hold expirations before serving or committing state changes.
    pub async fn materialize_due_expirations(&self, scope: ExpiryScope) -> FedResult<usize> {
        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        let (count, notify_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, scope, now_ms)
            .await?;
        tx.commit().await?;
        for h in notify_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        if count > 0 {
            self.refresh_deadline_timer();
        }
        Ok(count)
    }

    /// Fence any active attempts belonging to superseded `worker_instance_id` on harness takeover.
    async fn fence_superseded_harness_attempts_tx(
        &self,
        tx: &mut SqliteConnection,
        harness: &str,
        live_instance_id: &str,
        now_ms: i64,
    ) -> FedResult<Vec<String>> {
        let mut notify_harnesses = Vec::new();
        let rows = sqlx::query(
            "SELECT a.id, a.turn_id, a.harness, a.status,
                    t.home_site, t.thread_id, t.wake_id,
                    t.unstarted_requeue_count, t.cancel_requested_at
             FROM turn_attempts a
             JOIN turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND LOWER(a.harness) = LOWER($2)
               AND a.worker_instance_id != $3
               AND t.current_attempt_id = a.id
               AND a.status IN ('claimed', 'running', 'expired_reconciling')",
        )
        .bind(self.site_id())
        .bind(harness)
        .bind(live_instance_id)
        .fetch_all(&mut *tx)
        .await?;

        let now_str = ms_to_dt(now_ms).to_rfc3339_opts(SecondsFormat::Micros, true);
        for r in rows {
            let att_id: String = r.try_get("id")?;
            let turn_id: String = r.try_get("turn_id")?;
            let h: String = r.try_get("harness")?;
            let st: String = r.try_get("status")?;
            let hs: String = r.try_get("home_site")?;
            let tid: String = r.try_get("thread_id")?;
            let wid: String = r.try_get("wake_id")?;
            let requeues: i64 = r.try_get("unstarted_requeue_count")?;
            let cancel_requested = r.try_get::<Option<i64>, _>("cancel_requested_at")?.is_some();

            if st == "claimed" {
                if cancel_requested {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'cancelled', agent_token_hash = NULL, finished_at = $2 WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'cancelled', finished_at = $2, updated_at = $2 WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wid)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = 'cancelled', finished_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&hs)
                    .bind(&tid)
                    .bind(&wid)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                } else if requeues < MAX_UNSTARTED_REQUEUES {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'expired_requeued', agent_token_hash = NULL, finished_at = $2 WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'queued', current_attempt_id = NULL,
                             unstarted_requeue_count = unstarted_requeue_count + 1, updated_at = $2
                         WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    notify_harnesses.push(h);
                } else {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'failed', agent_token_hash = NULL, finished_at = $2 WHERE id = $1",
                    )
                    .bind(&att_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'failed', outcome_summary = 'Exceeded max unstarted requeues',
                             finished_at = $2, updated_at = $2 WHERE id = $1",
                    )
                    .bind(&turn_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
            } else if st == "expired_reconciling" {
                // Takeover strictly fences previously expired reconciling attempts so the old process
                // can no longer submit recovery checkpoints (R03, S §6.3).
                sqlx::query(
                    "UPDATE turn_attempts SET status = 'uncertain', agent_token_hash = NULL, finished_at = $2 WHERE id = $1",
                )
                .bind(&att_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turns SET status = 'uncertain', current_attempt_id = NULL,
                         outcome_summary = 'Superseded by worker takeover while reconciling',
                         finished_at = $2, updated_at = $2 WHERE id = $1",
                )
                .bind(&turn_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs SET status = 'uncertain',
                         summary = 'Superseded by worker takeover while reconciling',
                         finished_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&hs)
                .bind(&tid)
                .bind(&wid)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "UPDATE turn_attempts SET status = 'expired_reconciling', agent_token_hash = NULL, finished_at = $2 WHERE id = $1",
                )
                .bind(&att_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turns SET status = 'reconciling', updated_at = $2 WHERE id = $1",
                )
                .bind(&turn_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs SET status = 'reconciling'
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&hs)
                .bind(&tid)
                .bind(&wid)
                .execute(&mut *tx)
                .await?;
            }
        }
        Ok(notify_harnesses)
    }

    /// Startup recovery (`server-spec.md` §8.2).
    /// Core recovery touches only core state (`site.db`); services clean up their own files.
    pub async fn recover_on_startup(&self) -> FedResult<()> {
        // Workers survive site restarts. Only elapsed deadlines release ownership
        // or requeue unstarted attempts, exactly as during normal operation.
        self.materialize_due_expirations(ExpiryScope::All).await?;

        let mut tx = self.db.begin_write().await?;
        // On startup, invalidate cached remote sync readiness so no remote wake/turn executes
        // on stale pre-restart authority before catch-up confirms with the home (R06, S §8.2).
        self.clear_all_remote_threads_confirmed();
        sqlx::query(
            "UPDATE threads SET sync_state = 'stale', next_sync_at = COALESCE(next_sync_at, $2)
             WHERE site_id = $1 AND home_site != $1 AND sync_state != 'revoked'",
        )
        .bind(self.site_id())
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *tx)
        .await?;
        // Include previously seen resources so removing a limit or changing
        // the site-wide ceiling also advances the affected policy versions.
        let known: Vec<String> = sqlx::query_scalar(
            "SELECT worker_address FROM worker_policy_states WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;
        for raw in known {
            let addr = Address::from_str(&raw)?;
            if addr.site == self.site_id() && addr.is_worker_resource() {
                self.ensure_worker_policy_version_tx(&mut tx, &addr).await?;
            }
        }
        tx.commit().await?;

        self.notify_outbox();
        self.notify_wake_admission();
        self.notify_sync_catchup();
        self.refresh_deadline_timer();
        Ok(())
    }

    /// Background wake admission sweep for all threads with waiting wakes on this site.
    /// Returns `true` if any remote thread still awaits sync catch-up before admission.
    pub async fn admit_all_waiting_wakes(&self) -> FedResult<bool> {
        let rows = sqlx::query(
            "SELECT w.home_site, w.thread_id, MAX(w.min_revision) AS max_min_rev,
                    t.sync_state, t.current_revision
             FROM thread_wakes w
             LEFT JOIN threads t
               ON t.site_id = w.site_id AND t.home_site = w.home_site AND t.thread_id = w.thread_id
             WHERE w.site_id = $1 AND w.executing_site = $1 AND w.status = 'waiting'
             GROUP BY w.home_site, w.thread_id, t.sync_state, t.current_revision",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut needs_retry = false;
        for r in rows {
            let home_site: String = r.try_get("home_site")?;
            let thread_id: String = r.try_get("thread_id")?;
            let max_min_rev: i64 = r.try_get("max_min_rev")?;
            let sync_state: Option<String> = r.try_get("sync_state")?;
            let cur_rev: Option<i64> = r.try_get("current_revision")?;
            let tref = ThreadRef {
                home_site: home_site.clone(),
                thread_id,
            };
            if home_site != self.site_id() {
                let is_synced = sync_state.as_deref() == Some("synced")
                    && self.is_remote_thread_confirmed(&tref);
                let behind = cur_rev.unwrap_or(0) < max_min_rev;
                if !is_synced || behind {
                    if let Err(err) = self.sync_remote_thread(&tref).await {
                        tracing::debug!(thread = %tref, error = %err, "Sync before wake admission deferred");
                        needs_retry = true;
                        continue;
                    }
                }
            }
            if let Err(err) = self.admit_waiting_wakes_for_thread(&tref).await {
                tracing::warn!(thread = %tref, error = %err, "Wake admission failed for thread");
                needs_retry = true;
            }
        }
        Ok(needs_retry)
    }

    /// Admit eligible waiting wakes for a thread in durable arrival order (`server-spec.md` §6.2).
    pub async fn admit_waiting_wakes_for_thread(&self, thread: &ThreadRef) -> FedResult<usize> {
        let mut admitted = 0usize;
        let now_ms = dt_to_ms(Utc::now());
        let now_str = now_iso();
        let mut tx = self.db.begin_write().await?;

        let (_, mut notify_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, ExpiryScope::All, now_ms)
            .await?;

        let trow = sqlx::query(
            "SELECT iid, title, status, current_revision, sync_state, needs_snapshot, next_sync_at, summary, summary_updated_at
             FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(trow) = trow else {
            tx.commit().await?;
            return Ok(0);
        };
        let thread_iid: i64 = trow.try_get("iid")?;
        let thread_title: String = trow.try_get("title")?;
        let thread_status: String = trow.try_get("status")?;
        let current_rev: i64 = trow.try_get("current_revision")?;
        let sync_state: String = trow.try_get("sync_state")?;
        let needs_snapshot: i64 = trow.try_get("needs_snapshot")?;
        let next_sync_at: Option<i64> = trow.try_get("next_sync_at")?;
        let thread_summary: String = trow.try_get("summary")?;
        let thread_summary_updated_at: Option<String> = trow.try_get("summary_updated_at")?;

        // Remote threads must have confirmed, gap-free catch-up before admitting wakes (R06).
        if thread.home_site != self.site_id()
            && (sync_state != "synced"
                || needs_snapshot != 0
                || next_sync_at.is_some()
                || !self.is_remote_thread_confirmed(thread))
        {
            tx.commit().await?;
            return Ok(0);
        }

        let wakes = sqlx::query(
            "SELECT wake_id, target_membership_id, target_address, trigger_post_seq,
                    trigger_edit_seq, min_revision, wake_mode, requester_address, hop_depth,
                    request_payload_json, authorized_input_hash, permission_auth_json,
                    session_recovery_count, expires_at
             FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND executing_site = $1 AND status = 'waiting'
               AND min_revision <= $4
             ORDER BY created_at ASC, wake_id ASC",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(current_rev)
        .fetch_all(&mut *tx)
        .await?;

        let mut coalesced_skip_wakes: BTreeSet<String> = BTreeSet::new();
        let mut coalesced_sse_updates: Vec<(String, String)> = Vec::new();
        let mut promoted_coalesced_sse_updates: Vec<(String, Vec<i64>)> = Vec::new();
        let mut notify_outbox_after = false;

        for (wake_idx, w) in wakes.iter().enumerate() {
            let mut wake_id: String = w.try_get("wake_id")?;
            if coalesced_skip_wakes.contains(&wake_id) {
                continue;
            }
            let target_mid: String = w.try_get("target_membership_id")?;
            let target_addr_str: String = w.try_get("target_address")?;
            let mut trigger_seq: Option<i64> = w.try_get("trigger_post_seq")?;
            let trigger_edit_seq: i64 = w.try_get::<i64, _>("trigger_edit_seq").unwrap_or(0);
            let wake_mode: String = w.try_get("wake_mode")?;
            let requester_str: String = w.try_get("requester_address")?;
            let wake_hop_depth: i64 = w.try_get("hop_depth")?;
            let req_payload_str: String = w.try_get("request_payload_json")?;
            let session_recovery_count: i64 = w.try_get("session_recovery_count")?;
            let expires_at: Option<i64> = w.try_get("expires_at")?;

            if expires_at.is_some_and(|exp| exp <= now_ms) {
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'expired', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs SET status = 'expired', finished_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            // If thread closed, cancel waiting ordinary wakes.
            if thread_status != "open" && wake_mode == "thread_wake" {
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            // Target address MUST belong to this site.
            let target_addr = match Address::from_str(&target_addr_str) {
                Ok(a) if a.site == self.site_id() => a,
                _ => {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Invalid target site', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    continue;
                }
            };

            // Check if target agent already has an active nonterminal turn.
            // If eligible, auto-steer this ordinary wake onto that turn's active attempt.
            struct ActiveTurnForSteer {
                turn_id: String,
                attempt_id: String,
                context_cursor_after: i64,
                snapshot_revision: i64,
                input_snapshot: InputSnapshot,
            }
            let active_row = sqlx::query(
                "SELECT t.id, t.home_site, t.thread_id, t.status, t.cancel_requested_at,
                        t.context_cursor_after, t.snapshot_revision, t.input_snapshot, t.current_attempt_id,
                        a.status AS attempt_status, a.supports_steer,
                        w.wake_mode AS active_wake_mode
                 FROM turns t
                 LEFT JOIN turn_attempts a ON a.id = t.current_attempt_id
                 LEFT JOIN thread_wakes w
                   ON w.site_id = t.site_id AND w.home_site = t.home_site
                  AND w.thread_id = t.thread_id AND w.wake_id = t.wake_id
                 WHERE t.site_id = $1 AND t.conversation_address = $2
                   AND t.status IN ('queued', 'claimed', 'running', 'reconciling')
                 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(target_addr.as_canonical())
            .fetch_optional(&mut *tx)
            .await?;
            let active_turn_for_steer: Option<ActiveTurnForSteer> = if let Some(ar_turn) = active_row {
                let at_home: String = ar_turn.try_get("home_site")?;
                let at_tid: String = ar_turn.try_get("thread_id")?;
                let at_status: String = ar_turn.try_get("status")?;
                let at_cancel: Option<i64> = ar_turn.try_get("cancel_requested_at")?;
                let at_att_id: Option<String> = ar_turn.try_get("current_attempt_id")?;
                let at_att_status: Option<String> = ar_turn.try_get("attempt_status")?;
                let at_supports_steer: Option<i64> = ar_turn.try_get("supports_steer")?;
                let at_wake_mode: Option<String> = ar_turn.try_get("active_wake_mode")?;
                let eligible = wake_mode == "thread_wake"
                    && at_wake_mode.as_deref() == Some("thread_wake")
                    && at_home == thread.home_site
                    && at_tid == thread.thread_id
                    && matches!(at_status.as_str(), "claimed" | "running")
                    && at_cancel.is_none()
                    && at_att_id.is_some()
                    && matches!(at_att_status.as_deref(), Some("claimed" | "running"))
                    && at_supports_steer.unwrap_or(0) != 0;
                if !eligible {
                    continue;
                }
                let att_id = at_att_id.unwrap();
                let dup_steer: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM turn_steers
                     WHERE attempt_id = $1 AND (wake_id = $2 OR ($3 IS NOT NULL AND post_seq = $3 AND edit_seq = $4))
                     LIMIT 1",
                )
                .bind(&att_id)
                .bind(&wake_id)
                .bind(trigger_seq)
                .bind(trigger_edit_seq)
                .fetch_optional(&mut *tx)
                .await?;
                if dup_steer.is_some() {
                    continue;
                }
                let at_snap_json: String = ar_turn.try_get("input_snapshot")?;
                let Ok(at_snap) = serde_json::from_str::<InputSnapshot>(&at_snap_json) else {
                    continue;
                };
                Some(ActiveTurnForSteer {
                    turn_id: ar_turn.try_get("id")?,
                    attempt_id: att_id,
                    context_cursor_after: ar_turn.try_get("context_cursor_after")?,
                    snapshot_revision: ar_turn.try_get("snapshot_revision")?,
                    input_snapshot: at_snap,
                })
            } else {
                None
            };

            // Skip wakes still waiting for remote agent provisioning / membership binding.
            if target_mid.trim().is_empty() {
                continue;
            }
            // Load target active agent bound to THIS ThreadRef.
            let agent_row = sqlx::query(
                "SELECT address, home_site, thread_id, worker_address, harness, model, reasoning_effort,
                        sandbox_mode, permission_policy_version, context_cursor_seq,
                        context_consumed_seqs_json, context_cursor_revision, archived, retired
                 FROM agents
                 WHERE site_id = $1 AND (address = $2 OR agent_id = $3)",
            )
            .bind(self.site_id())
            .bind(target_addr.as_canonical())
            .bind(target_addr.discriminator_id().unwrap_or(""))
            .fetch_optional(&mut *tx)
            .await?;
            let Some(ar) = agent_row else {
                continue;
            };
            let agent_home_site: String = ar.try_get("home_site")?;
            let agent_thread_id: String = ar.try_get("thread_id")?;
            if ar.get::<i64, _>("archived") != 0
                || ar.get::<i64, _>("retired") != 0
                || agent_home_site != thread.home_site
                || agent_thread_id != thread.thread_id
            {
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            // Verify membership is still active and scoped to THIS ThreadRef.
            let mem_active: i64 = if wake_mode == "summary_refresh" && target_mid == "summary" {
                sqlx::query_scalar(
                    "SELECT active FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND LOWER(member_address) = LOWER($4) AND active = 1
                     LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(target_addr.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0)
            } else {
                sqlx::query_scalar(
                    "SELECT active FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND membership_id = $4 AND LOWER(member_address) = LOWER($5)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&target_mid)
                .bind(target_addr.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0)
            };
            if mem_active == 0 {
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            // Derive trigger strictly from committed thread_posts (or thread_post_edits when trigger_edit_seq > 0) (Finding 7).
            let mut trigger_text: String;
            let mut trigger_in_reply_to: Option<i64> = None;
            let mut trigger_attachments: Vec<AttachmentManifest> = Vec::new();
            let mut trigger_edited_at: Option<String> = None;
            let mut trigger_from =
                Address::from_str(&requester_str).unwrap_or_else(|_| target_addr.clone());
            let mut trigger_hop_depth = wake_hop_depth;
            let req_payload_val = parse_json(&req_payload_str).unwrap_or_else(|_| json!({}));

            if wake_mode == "thread_wake" {
                let Some(tseq) = trigger_seq else {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Missing trigger post_seq', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    continue;
                };
                let prow = sqlx::query(
                    "SELECT author, in_reply_to, body, attachments_json, hop_depth, fused_into_seq
                     FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(tseq)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(pr) = prow else {
                    continue;
                };
                if pr.try_get::<Option<i64>, _>("fused_into_seq")?.is_some() {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Trigger superseded by agreement',
                             updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    continue;
                }
                trigger_in_reply_to = pr.try_get("in_reply_to")?;
                if trigger_edit_seq > 0 {
                    let erow = sqlx::query(
                        "SELECT editor, body, attachments_json, created_at
                         FROM thread_post_edits
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                           AND post_seq = $4 AND edit_seq = $5",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(tseq)
                    .bind(trigger_edit_seq)
                    .fetch_optional(&mut *tx)
                    .await?;
                    let Some(er) = erow else {
                        continue;
                    };
                    trigger_text = er.try_get("body")?;
                    trigger_attachments =
                        serde_json::from_str(&er.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default();
                    trigger_edited_at = Some(er.try_get("created_at")?);
                    trigger_hop_depth = wake_hop_depth;
                    if let Ok(a) = Address::from_str(&er.try_get::<String, _>("editor")?) {
                        trigger_from = a;
                    }
                } else {
                    trigger_text = pr.try_get("body")?;
                    trigger_hop_depth = pr.try_get("hop_depth")?;
                    trigger_attachments =
                        serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default();
                    if let Ok(a) = Address::from_str(&pr.try_get::<String, _>("author")?) {
                        trigger_from = a;
                    }
                }
            } else {
                trigger_text = req_payload_val
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
            }

            let worker_addr_str: String = ar.try_get("worker_address")?;
            let worker_addr = Address::from_str(&worker_addr_str)
                .unwrap_or_else(|_| Address::new("codex", self.site_id()).unwrap());
            let harness: String = ar.try_get("harness")?;
            let agent_model: String = ar.try_get("model")?;
            let agent_effort: String = ar.try_get("reasoning_effort")?;
            let agent_sandbox: String = ar.try_get("sandbox_mode")?;
            let _agent_pol_ver: i64 = ar.try_get("permission_policy_version")?;
            let worker_perm_opt = self.load_worker_permission(&worker_addr);
            let _ = self
                .ensure_worker_policy_version_tx(&mut *tx, &worker_addr)
                .await?;

            let configured_perm = resolve_configured_permission(
                &agent_sandbox,
                worker_perm_opt.as_deref(),
                self.config.default_worker_permission.as_deref(),
            );
            let is_ephemeral = is_ephemeral_wake_mode(&wake_mode);
            let mut input_hash = compute_wake_input_hash_with_edit(
                &wake_id,
                &wake_mode,
                trigger_seq,
                trigger_edit_seq,
                &trigger_from,
                &trigger_text,
                &trigger_attachments,
                &req_payload_str,
            )?;

            // Evaluate Execution Gate independently per resource for ALL wake modes (R05, S §6.1).
            let eval = self
                .evaluate_wake_gate_detailed_tx(&mut *tx, &target_addr, &worker_addr, &trigger_from)
                .await?;

            let mut gate_approved = false;
            let mut effective_perm = if is_ephemeral {
                PERM_READ_ONLY
            } else {
                configured_perm
            };
            let hold_perm_ceiling = if is_ephemeral {
                PERM_READ_ONLY
            } else {
                configured_perm
            };

            {
                let hold_rows = sqlx::query(
                    "SELECT id, resource_address, resource_kind, policy_version,
                            authorized_input_hash, permission_ceiling, status
                     FROM execution_holds
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id)
                .fetch_all(&mut *tx)
                .await?;

                // Any rejected/expired/invalidated hold blocks execution permanently.
                let mut blocked_reason: Option<(&str, &str)> = None;
                let mut has_pending = false;
                let mut released_ceiling = hold_perm_ceiling;
                let mut released_count = 0usize;
                let mut released_agent_ok = false;
                let mut released_worker_ok = false;

                for hr in &hold_rows {
                    let st: String = hr.try_get("status")?;
                    match st.as_str() {
                        "rejected" => {
                            blocked_reason = Some(("rejected", "Execution hold rejected"));
                            break;
                        }
                        "expired" => {
                            blocked_reason = Some(("expired", "Execution hold expired"));
                            break;
                        }
                        "invalidated" => {
                            blocked_reason = Some(("cancelled", "Execution hold invalidated"));
                            break;
                        }
                        "pending" => {
                            has_pending = true;
                        }
                        "released" => {
                            let h_hash: String = hr.try_get("authorized_input_hash")?;
                            let h_pver: i64 = hr.try_get("policy_version")?;
                            let h_kind: String = hr.try_get("resource_kind")?;
                            let h_res: String = hr.try_get("resource_address")?;
                            let h_ceil: String = hr.try_get("permission_ceiling")?;
                            if h_hash != input_hash {
                                blocked_reason = Some(("cancelled", "Hold input hash mismatch"));
                                break;
                            }
                            if h_kind == "spawn" {
                                // Unified spawn approval satisfies both agent and worker gate policies for this wake/input hash.
                                released_agent_ok = true;
                                released_worker_ok = true;
                            } else if h_kind == "agent" {
                                if h_res.eq_ignore_ascii_case(&eval.agent_address.as_canonical())
                                    && h_pver as u64 == eval.agent_policy_version
                                {
                                    released_agent_ok = true;
                                }
                            } else if h_kind == "worker"
                                && h_res.eq_ignore_ascii_case(&eval.worker_address.as_canonical())
                                && h_pver as u64 == eval.worker_policy_version
                            {
                                released_worker_ok = true;
                            }
                            let norm_ceil = crate::federation::types::normalize_permission_strict(&h_ceil)
                                .unwrap_or(PERM_READ_ONLY);
                            released_ceiling = min_perm(released_ceiling, norm_ceil);
                            released_count += 1;
                        }
                        _ => {}
                    }
                }
                if let Some((wst, msg)) = blocked_reason {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = $5, final_summary = $6, updated_at = $7
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(wst)
                    .bind(msg)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = $5, summary = $6, finished_at = $7
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(if wst == "expired" { "expired" } else { "cancelled" })
                    .bind(msg)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                    if wake_mode == "fuse_draft"
                        && let Some(did) = req_payload_val.get("draft_id").and_then(Value::as_str)
                    {
                        sqlx::query(
                            "UPDATE thread_fuse_drafts SET status = 'reviewing', error_message = $5, updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4 AND status = 'drafting'",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(did)
                        .bind(msg)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                    }
                    continue;
                }
                if has_pending {
                    continue;
                }

                // Rejection beats hold.
                let reject_reason = match (&eval.agent_decision, &eval.worker_decision) {
                    (AgentAccessDecision::Reject { reason }, _) => Some(reason.clone()),
                    (_, AgentAccessDecision::Reject { reason }) => Some(reason.clone()),
                    _ => None,
                };
                if let Some(reason) = reject_reason {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'rejected', final_summary = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(&reason)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = 'cancelled', summary = $5, finished_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(&reason)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                    if wake_mode == "fuse_draft"
                        && let Some(did) = req_payload_val.get("draft_id").and_then(Value::as_str)
                    {
                        sqlx::query(
                            "UPDATE thread_fuse_drafts SET status = 'reviewing', error_message = $5, updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4 AND status = 'drafting'",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(did)
                        .bind(&reason)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                    }
                    continue;
                }

                let mut new_holds: Vec<(&str, &Address, u64, String, Vec<String>)> = Vec::new();
                if let AgentAccessDecision::Hold { reason, approvers } = &eval.agent_decision {
                    if !released_agent_ok {
                        new_holds.push((
                            "agent",
                            &eval.agent_address,
                            eval.agent_policy_version,
                            reason.clone(),
                            approvers.clone(),
                        ));
                    }
                }
                if let AgentAccessDecision::Hold { reason, approvers } = &eval.worker_decision {
                    if !released_worker_ok {
                        new_holds.push((
                            "worker",
                            &eval.worker_address,
                            eval.worker_policy_version,
                            reason.clone(),
                            approvers.clone(),
                        ));
                    }
                }

                if !new_holds.is_empty() {
                    let hold_exp = now_ms + EXECUTION_HOLD_TTL_MS;
                    for (rkind, raddr, rpver, reason, approvers) in new_holds {
                        let hold_id = new_uuid_v4().hyphenated().to_string();
                        sqlx::query(
                            "INSERT INTO execution_holds (
                                id, site_id, wake_id, home_site, thread_id, trigger_post_seq,
                                trigger_edit_seq, target_membership_id, target_address,
                                resource_address, resource_kind, policy_version, requester_address,
                                authorized_input_hash, permission_ceiling, approvers_json, reason,
                                payload_preview, attachments_json, status, expires_at, created_at
                             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, 'pending', $20, $21)",
                        )
                        .bind(&hold_id)
                        .bind(self.site_id())
                        .bind(&wake_id)
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(trigger_seq)
                        .bind(trigger_edit_seq)
                        .bind(&target_mid)
                        .bind(target_addr.as_canonical())
                        .bind(raddr.as_canonical())
                        .bind(rkind)
                        .bind(rpver as i64)
                        .bind(trigger_from.as_canonical())
                        .bind(&input_hash)
                        .bind(hold_perm_ceiling)
                        .bind(to_json(&approvers)?)
                        .bind(&reason)
                        .bind(truncate_valid_utf8(&trigger_text, 280))
                        .bind(to_json(&trigger_attachments)?)
                        .bind(hold_exp)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                    }
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'held', authorized_input_hash = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .bind(&input_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_runs SET status = 'held'
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id)
                    .execute(&mut *tx)
                    .await?;
                    continue;
                }

                if released_count > 0 {
                    gate_approved = true;
                    effective_perm = if is_ephemeral {
                        min_perm(PERM_READ_ONLY, released_ceiling)
                    } else {
                        released_ceiling
                    };
                }
            }

            // Batch additional waiting same-thread wakes targeting this exact agent into one turn
            // when admitting a brand-new queued turn (never bypassing Execution Gate holds or edits,
            // and never coalescing wakes bound to a specific Execution Gate hold approval).
            let mut coalesced_post_seqs: Vec<i64> = Vec::new();
            if active_turn_for_steer.is_none()
                && !gate_approved
                && wake_mode == "thread_wake"
                && trigger_edit_seq == 0
                && let Some(first_seq) = trigger_seq
            {
                struct CoalescedCandidate {
                    wake_id: String,
                    trigger_seq: i64,
                    trigger_from: Address,
                    trigger_text: String,
                    trigger_in_reply_to: Option<i64>,
                    trigger_attachments: Vec<AttachmentManifest>,
                    hop_depth: i64,
                    input_hash: String,
                }
                let mut candidates: Vec<CoalescedCandidate> = Vec::new();
                for sw in &wakes[wake_idx + 1..] {
                    let sw_id: String = sw.try_get("wake_id")?;
                    if coalesced_skip_wakes.contains(&sw_id) {
                        continue;
                    }
                    let sw_mid: String = sw.try_get("target_membership_id")?;
                    let sw_addr: String = sw.try_get("target_address")?;
                    let sw_mode: String = sw.try_get("wake_mode")?;
                    let sw_edit: i64 = sw.try_get::<i64, _>("trigger_edit_seq").unwrap_or(0);
                    let sw_exp: Option<i64> = sw.try_get("expires_at")?;
                    let Some(sw_seq) = sw.try_get::<Option<i64>, _>("trigger_post_seq")? else {
                        continue;
                    };
                    if sw_mode != "thread_wake"
                        || sw_edit != 0
                        || sw_mid != target_mid
                        || !sw_addr.eq_ignore_ascii_case(&target_addr_str)
                        || sw_exp.is_some_and(|exp| exp <= now_ms)
                    {
                        continue;
                    }
                    let sw_prow = sqlx::query(
                        "SELECT author, in_reply_to, body, attachments_json, hop_depth, fused_into_seq
                         FROM thread_posts
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(sw_seq)
                    .fetch_optional(&mut *tx)
                    .await?;
                    let Some(sw_pr) = sw_prow else {
                        continue;
                    };
                    if sw_pr.try_get::<Option<i64>, _>("fused_into_seq")?.is_some() {
                        continue;
                    }
                    let sw_req_str: String = sw.try_get("requester_address")?;
                    let sw_from = Address::from_str(&sw_pr.try_get::<String, _>("author")?)
                        .or_else(|_| Address::from_str(&sw_req_str))
                        .unwrap_or_else(|_| target_addr.clone());
                    let sw_text: String = sw_pr.try_get("body")?;
                    let sw_in_reply_to: Option<i64> = sw_pr.try_get("in_reply_to")?;
                    let sw_atts: Vec<AttachmentManifest> =
                        serde_json::from_str(&sw_pr.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default();
                    let sw_hop: i64 = sw_pr.try_get("hop_depth")?;
                    let sw_req_payload: String = sw.try_get("request_payload_json")?;
                    let sw_hash = compute_wake_input_hash_with_edit(
                        &sw_id,
                        &sw_mode,
                        Some(sw_seq),
                        0,
                        &sw_from,
                        &sw_text,
                        &sw_atts,
                        &sw_req_payload,
                    )?;
                    let sw_eval = self
                        .evaluate_wake_gate_detailed_tx(&mut *tx, &target_addr, &worker_addr, &sw_from)
                        .await?;
                    let sw_holds = sqlx::query(
                        "SELECT resource_address, resource_kind, policy_version,
                                authorized_input_hash, permission_ceiling, status
                         FROM execution_holds
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&sw_id)
                    .fetch_all(&mut *tx)
                    .await?;
                    let mut sw_ok = true;
                    let mut sw_rel_agent = false;
                    let mut sw_rel_worker = false;
                    let mut sw_rel_ceil = hold_perm_ceiling;
                    let mut sw_rel_cnt = 0usize;
                    for hr in &sw_holds {
                        let st: String = hr.try_get("status")?;
                        match st.as_str() {
                            "released" => {
                                let h_hash: String = hr.try_get("authorized_input_hash")?;
                                let h_pver: i64 = hr.try_get("policy_version")?;
                                let h_kind: String = hr.try_get("resource_kind")?;
                                let h_res: String = hr.try_get("resource_address")?;
                                let h_ceil: String = hr.try_get("permission_ceiling")?;
                                if h_hash != sw_hash {
                                    sw_ok = false;
                                    break;
                                }
                                if h_kind == "spawn" {
                                    sw_rel_agent = true;
                                    sw_rel_worker = true;
                                } else if h_kind == "agent"
                                    && h_res.eq_ignore_ascii_case(&sw_eval.agent_address.as_canonical())
                                    && h_pver as u64 == sw_eval.agent_policy_version
                                {
                                    sw_rel_agent = true;
                                } else if h_kind == "worker"
                                    && h_res.eq_ignore_ascii_case(&sw_eval.worker_address.as_canonical())
                                    && h_pver as u64 == sw_eval.worker_policy_version
                                {
                                    sw_rel_worker = true;
                                }
                                let nc = crate::federation::types::normalize_permission_strict(&h_ceil)
                                    .unwrap_or(PERM_READ_ONLY);
                                sw_rel_ceil = min_perm(sw_rel_ceil, nc);
                                sw_rel_cnt += 1;
                            }
                            _ => {
                                sw_ok = false;
                                break;
                            }
                        }
                    }
                    let sw_rejected = matches!(
                        (&sw_eval.agent_decision, &sw_eval.worker_decision),
                        (AgentAccessDecision::Reject { .. }, _)
                            | (_, AgentAccessDecision::Reject { .. })
                    );
                    let need_a =
                        matches!(sw_eval.agent_decision, AgentAccessDecision::Hold { .. })
                            && !sw_rel_agent;
                    let need_w =
                        matches!(sw_eval.worker_decision, AgentAccessDecision::Hold { .. })
                            && !sw_rel_worker;
                    let sw_eff_perm = if sw_rel_cnt > 0 {
                        if is_ephemeral {
                            min_perm(PERM_READ_ONLY, sw_rel_ceil)
                        } else {
                            sw_rel_ceil
                        }
                    } else {
                        configured_perm
                    };
                    if !sw_ok
                        || !sw_holds.is_empty()
                        || sw_rejected
                        || need_a
                        || need_w
                        || sw_eff_perm != effective_perm
                    {
                        continue;
                    }
                    candidates.push(CoalescedCandidate {
                        wake_id: sw_id,
                        trigger_seq: sw_seq,
                        trigger_from: sw_from,
                        trigger_text: sw_text,
                        trigger_in_reply_to: sw_in_reply_to,
                        trigger_attachments: sw_atts,
                        hop_depth: sw_hop,
                        input_hash: sw_hash,
                    });
                }

                if let Some(promoted) = candidates.pop() {
                    let mut seqs = vec![first_seq];
                    let mut superseded_wakes = vec![wake_id.clone()];
                    let mut max_hop = trigger_hop_depth.max(promoted.hop_depth);
                    for mid in candidates {
                        seqs.push(mid.trigger_seq);
                        max_hop = max_hop.max(mid.hop_depth);
                        coalesced_skip_wakes.insert(mid.wake_id.clone());
                        superseded_wakes.push(mid.wake_id);
                    }
                    seqs.push(promoted.trigger_seq);
                    seqs.sort_unstable();
                    seqs.dedup();
                    coalesced_post_seqs = seqs;
                    coalesced_skip_wakes.insert(promoted.wake_id.clone());

                    let batch_summary = format!("Batched into #{}", promoted.trigger_seq);
                    let is_home = thread.home_site == self.site_id();
                    let batch_now = Utc::now();
                    for sup_wid in superseded_wakes {
                        sqlx::query(
                            "UPDATE thread_wakes
                             SET status = 'completed',
                                 final_publication_status = 'silent',
                                 final_summary = $5,
                                 updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND wake_id = $4 AND status = 'waiting'",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&sup_wid)
                        .bind(&batch_summary)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        sqlx::query(
                            "UPDATE thread_runs
                             SET status = 'completed',
                                 publication_status = 'silent',
                                 summary = $5,
                                 finished_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&sup_wid)
                        .bind(&batch_summary)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                        if is_home {
                            let _ = self
                                .record_home_run_update_tx(&mut *tx, thread, &sup_wid)
                                .await;
                            notify_outbox_after = true;
                        } else if let Some(wr) = sqlx::query(
                            "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1, updated_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                             RETURNING last_run_seq, target_membership_id",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&sup_wid)
                        .bind(now_ms)
                        .fetch_optional(&mut *tx)
                        .await?
                        {
                            let run_seq: i64 = wr.try_get("last_run_seq")?;
                            let s_mid: String = wr.try_get("target_membership_id")?;
                            let op = ThreadOpPayload {
                                version: PROTOCOL_VERSION,
                                operation_id: new_uuid_v4(),
                                origin_site: self.site_id().to_owned(),
                                destination_site: thread.home_site.clone(),
                                thread: thread.clone(),
                                actor: None,
                                membership_id: Uuid::parse_str(&s_mid).ok(),
                                kind: "run".into(),
                                issued_at: batch_now,
                                body: json!({
                                    "wake_id": sup_wid,
                                    "run_seq": run_seq,
                                    "final": true,
                                    "status": "completed",
                                    "final_text": "",
                                    "summary": batch_summary,
                                    "attachments": [],
                                }),
                            };
                            self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                            notify_outbox_after = true;
                        }
                        coalesced_sse_updates.push((sup_wid, batch_summary.clone()));
                    }

                    wake_id = promoted.wake_id;
                    trigger_seq = Some(promoted.trigger_seq);
                    trigger_from = promoted.trigger_from;
                    trigger_text = promoted.trigger_text;
                    trigger_in_reply_to = promoted.trigger_in_reply_to;
                    trigger_attachments = promoted.trigger_attachments;
                    trigger_hop_depth = max_hop;
                    input_hash = promoted.input_hash;
                    promoted_coalesced_sse_updates
                        .push((wake_id.clone(), coalesced_post_seqs.clone()));
                }
            }

            if let Some(ref at) = active_turn_for_steer {
                // Permission match guard: never steer a wake into a turn with a different tier.
                let active_perm = crate::federation::types::normalize_permission_strict(
                    &at.input_snapshot.permission_auth.authorized_perm,
                )
                .ok();
                if active_perm != Some(effective_perm) {
                    continue;
                }
            }

            let perm_auth = PermissionAuthorization {
                requested_override: None,
                authorized_perm: effective_perm.to_owned(),
                gate_approved,
                escalation_authorized: false,
                requester: trigger_from.clone(),
                authorized_at: Utc::now(),
                agent_policy_version: eval.agent_policy_version,
                worker_policy_version: eval.worker_policy_version,
            };

            // Build active participant roster.
            let part_rows: Vec<String> = sqlx::query_scalar(
                "SELECT member_address FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_all(&mut *tx)
            .await?;
            let participants: Vec<Address> = part_rows
                .into_iter()
                .filter_map(|s| Address::from_str(&s).ok())
                .collect();

            // Build bounded unseen thread context (Finding 26: bounded SQL, no cursor advance at admission).
            let cursor_seq: i64 = ar.try_get("context_cursor_seq")?;
            let cursor_rev: i64 = ar.try_get("context_cursor_revision")?;
            let (effective_cursor_seq, effective_cursor_rev): (i64, i64) =
                if let Some(ref at) = active_turn_for_steer {
                    let steer_max = sqlx::query(
                        "SELECT COALESCE(MAX(context_cursor_after), 0) AS max_seq,
                                COALESCE(MAX(snapshot_revision), 0) AS max_rev
                         FROM turn_steers WHERE attempt_id = $1",
                    )
                    .bind(&at.attempt_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    let max_steer_cursor: i64 = steer_max.try_get("max_seq")?;
                    let max_steer_rev: i64 = steer_max.try_get("max_rev")?;
                    (
                        cursor_seq.max(at.context_cursor_after).max(max_steer_cursor),
                        cursor_rev.max(at.snapshot_revision).max(max_steer_rev),
                    )
                } else {
                    (cursor_seq, cursor_rev)
                };
            let consumed_set: BTreeSet<i64> = serde_json::from_str::<Vec<i64>>(
                &ar.try_get::<String, _>("context_consumed_seqs_json")?,
            )
            .unwrap_or_default()
            .into_iter()
            .collect();

            let mut thread_context: Vec<ThreadContextPost> = Vec::new();
            let mut post_edits: Vec<ThreadContextPostEdit> = Vec::new();
            let mut omitted_count: u64 = 0;
            let mut unseen_agreement_seqs: Vec<u64> = Vec::new();
            let mut cursor_after = effective_cursor_seq;

            if !is_ephemeral {
                let total_unseen: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND seq > $4 AND fused_into_seq IS NULL
                       AND seq != COALESCE($5, -1)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(effective_cursor_seq)
                .bind(trigger_seq)
                .fetch_one(&mut *tx)
                .await?;

                let prows = sqlx::query(
                    "SELECT p.seq, p.author, p.in_reply_to,
                            COALESCE(le.body, p.body) AS body,
                            COALESCE(le.attachments_json, p.attachments_json) AS attachments_json,
                            p.fused_source_seqs_json, p.is_agreement, p.created_at,
                            COALESCE(le.edit_seq, 0) AS edit_seq,
                            le.created_at AS edited_at
                     FROM thread_posts p
                     LEFT JOIN thread_post_edits le
                       ON le.site_id = p.site_id AND le.home_site = p.home_site
                      AND le.thread_id = p.thread_id AND le.post_seq = p.seq
                      AND le.edit_seq = (
                          SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                          WHERE e2.site_id = p.site_id AND e2.home_site = p.home_site
                            AND e2.thread_id = p.thread_id AND e2.post_seq = p.seq
                      )
                     WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3
                       AND p.seq > $4 AND p.fused_into_seq IS NULL
                       AND p.seq != COALESCE($5, -1)
                     ORDER BY p.seq DESC
                     LIMIT 51",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(effective_cursor_seq)
                .bind(trigger_seq)
                .fetch_all(&mut *tx)
                .await?;

                let mut total_bytes = 0usize;
                let mut kept = Vec::new();
                for pr in prows {
                    let seq: i64 = pr.try_get("seq")?;
                    if consumed_set.contains(&seq) {
                        continue;
                    }
                    let is_agreement = pr.try_get::<i64, _>("is_agreement")? != 0;
                    if is_agreement {
                        unseen_agreement_seqs.push(seq as u64);
                    }
                    if seq > cursor_after {
                        cursor_after = seq;
                    }
                    let body: String = pr.try_get("body")?;
                    // Enforce strict newest contiguous suffix (oldest-first eviction): stop at first cap hit (R19).
                    if kept.len() >= MAX_THREAD_CONTEXT_POSTS
                        || total_bytes + body.len() > MAX_THREAD_CONTEXT_BYTES
                    {
                        break;
                    }
                    total_bytes += body.len();
                    let author = Address::from_str(&pr.try_get::<String, _>("author")?)
                        .unwrap_or_else(|_| target_addr.clone());
                    let fused_sources: Vec<u64> =
                        serde_json::from_str(&pr.try_get::<String, _>("fused_source_seqs_json")?)
                            .unwrap_or_default();
                    let atts: Vec<AttachmentManifest> =
                        serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default();
                    let created_at =
                        DateTime::parse_from_rfc3339(&pr.try_get::<String, _>("created_at")?)
                            .map(|d| d.with_timezone(&Utc))
                            .unwrap_or_else(|_| Utc::now());
                    let edit_seq = pr.try_get::<i64, _>("edit_seq")?.max(0) as u64;
                    let edited_at = pr
                        .try_get::<Option<String>, _>("edited_at")?
                        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        .map(|d| d.with_timezone(&Utc));
                    kept.push(ThreadContextPost {
                        seq: seq as u64,
                        author,
                        in_reply_to: pr.try_get::<Option<i64>, _>("in_reply_to")?.map(|x| x as u64),
                        body,
                        fused_source_seqs: fused_sources,
                        attachments: atts,
                        created_at,
                        edit_seq,
                        edited_at,
                    });
                }
                let consumed_unseen = if consumed_set.is_empty() {
                    0u64
                } else {
                    consumed_set
                        .iter()
                        .filter(|&&s| s > effective_cursor_seq && Some(s) != trigger_seq)
                        .count() as u64
                };
                let eligible_unseen = (total_unseen as u64).saturating_sub(consumed_unseen);
                omitted_count = eligible_unseen.saturating_sub(kept.len() as u64);
                // Independently compute ALL unseen agreement seqs without LIMIT 50 truncation (R19).
                let ag_rows: Vec<i64> = sqlx::query_scalar(
                    "SELECT seq FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND seq > $4 AND fused_into_seq IS NULL AND is_agreement = 1
                       AND seq != COALESCE($5, -1)
                     ORDER BY seq DESC",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(effective_cursor_seq)
                .bind(trigger_seq)
                .fetch_all(&mut *tx)
                .await?;
                unseen_agreement_seqs = ag_rows
                    .into_iter()
                    .filter(|s| !consumed_set.contains(s))
                    .map(|s| s as u64)
                    .collect();
                kept.reverse();
                unseen_agreement_seqs.reverse();
                thread_context = kept;

                // Surface unseen append-only edits to posts this agent already consumed in earlier turns.
                if effective_cursor_seq > 0 && effective_cursor_rev > 0 {
                    let erows = sqlx::query(
                        "SELECT e.post_seq, e.edit_seq, e.editor, e.body, e.attachments_json, e.created_at
                         FROM thread_post_edits e
                         JOIN thread_posts p
                           ON p.site_id = e.site_id AND p.home_site = e.home_site
                          AND p.thread_id = e.thread_id AND p.seq = e.post_seq
                         WHERE e.site_id = $1 AND e.home_site = $2 AND e.thread_id = $3
                           AND p.fused_into_seq IS NULL
                           AND e.post_seq <= $4
                           AND e.revision > $5
                           AND e.edit_seq = (
                               SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                               WHERE e2.site_id = e.site_id AND e2.home_site = e.home_site
                                 AND e2.thread_id = e.thread_id AND e2.post_seq = e.post_seq
                           )
                         ORDER BY e.revision ASC, e.post_seq ASC
                         LIMIT 50",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(effective_cursor_seq)
                    .bind(effective_cursor_rev)
                    .fetch_all(&mut *tx)
                    .await?;
                    for er in erows {
                        let pseq: i64 = er.try_get("post_seq")?;
                        let eseq: i64 = er.try_get("edit_seq")?;
                        if trigger_seq == Some(pseq) && trigger_edit_seq == eseq {
                            continue;
                        }
                        let body: String = er.try_get("body")?;
                        if total_bytes + body.len() > MAX_THREAD_CONTEXT_BYTES {
                            break;
                        }
                        total_bytes += body.len();
                        let editor = Address::from_str(&er.try_get::<String, _>("editor")?)
                            .unwrap_or_else(|_| target_addr.clone());
                        let atts: Vec<AttachmentManifest> =
                            serde_json::from_str(&er.try_get::<String, _>("attachments_json")?)
                                .unwrap_or_default();
                        let created_at =
                            DateTime::parse_from_rfc3339(&er.try_get::<String, _>("created_at")?)
                                .map(|d| d.with_timezone(&Utc))
                                .unwrap_or_else(|_| Utc::now());
                        post_edits.push(ThreadContextPostEdit {
                            post_seq: pseq as u64,
                            edit_seq: eseq as u64,
                            editor,
                            body,
                            attachments: atts,
                            created_at,
                        });
                    }
                }

                if let Some(tseq) = trigger_seq {
                    cursor_after = cursor_after.max(tseq);
                }
            } else if wake_mode == "summary_refresh" {
                let mut parts = Vec::new();
                if let Some(cur_sum) = req_payload_val
                    .get("current_summary")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!thread_summary.is_empty()).then_some(thread_summary.as_str()))
                {
                    parts.push(format!("Current summary:\n{cur_sum}"));
                }
                let prows = sqlx::query(
                    "SELECT p.seq, p.author, p.in_reply_to,
                            COALESCE(le.body, p.body) AS body,
                            COALESCE(le.attachments_json, p.attachments_json) AS attachments_json,
                            p.fused_source_seqs_json, p.created_at,
                            COALESCE(le.edit_seq, 0) AS edit_seq,
                            le.created_at AS edited_at
                     FROM thread_posts p
                     LEFT JOIN thread_post_edits le
                       ON le.site_id = p.site_id AND le.home_site = p.home_site
                      AND le.thread_id = p.thread_id AND le.post_seq = p.seq
                      AND le.edit_seq = (
                          SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                          WHERE e2.site_id = p.site_id AND e2.home_site = p.home_site
                            AND e2.thread_id = p.thread_id AND e2.post_seq = p.seq
                      )
                     WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3 AND p.fused_into_seq IS NULL
                     ORDER BY p.seq DESC LIMIT 50",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .fetch_all(&mut *tx)
                .await?;
                let mut total_bytes = 0usize;
                for pr in prows.into_iter().rev() {
                    let body: String = pr.try_get("body")?;
                    if total_bytes + body.len() > MAX_THREAD_CONTEXT_BYTES {
                        omitted_count += 1;
                        continue;
                    }
                    total_bytes += body.len();
                    let seq: i64 = pr.try_get("seq")?;
                    let author = Address::from_str(&pr.try_get::<String, _>("author")?)
                        .unwrap_or_else(|_| target_addr.clone());
                    let fused_sources: Vec<u64> =
                        serde_json::from_str(&pr.try_get::<String, _>("fused_source_seqs_json")?)
                            .unwrap_or_default();
                    let atts: Vec<AttachmentManifest> =
                        serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default();
                    let created_at =
                        DateTime::parse_from_rfc3339(&pr.try_get::<String, _>("created_at")?)
                            .map(|d| d.with_timezone(&Utc))
                            .unwrap_or_else(|_| Utc::now());
                    let edit_seq = pr.try_get::<i64, _>("edit_seq")?.max(0) as u64;
                    let edited_at = pr
                        .try_get::<Option<String>, _>("edited_at")?
                        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        .map(|d| d.with_timezone(&Utc));
                    thread_context.push(ThreadContextPost {
                        seq: seq as u64,
                        author,
                        in_reply_to: pr.try_get::<Option<i64>, _>("in_reply_to")?.map(|x| x as u64),
                        body,
                        fused_source_seqs: fused_sources,
                        attachments: atts,
                        created_at,
                        edit_seq,
                        edited_at,
                    });
                }
                if trigger_text.trim().is_empty() {
                    trigger_text = "Refresh the thread summary concisely from the thread context.".into();
                }
                if !parts.is_empty() {
                    trigger_text = format!("{trigger_text}\n\n{}", parts.join("\n\n"));
                }
            } else if wake_mode == "fuse_draft" {
                let source_seqs: Vec<i64> = req_payload_val
                    .get("source_seqs")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default();
                let mut total_bytes = 0usize;
                for s in source_seqs {
                    if let Some(pr) = sqlx::query(
                        "SELECT p.seq, p.author, p.in_reply_to,
                                COALESCE(le.body, p.body) AS body,
                                COALESCE(le.attachments_json, p.attachments_json) AS attachments_json,
                                p.fused_source_seqs_json, p.created_at,
                                COALESCE(le.edit_seq, 0) AS edit_seq,
                                le.created_at AS edited_at
                         FROM thread_posts p
                         LEFT JOIN thread_post_edits le
                           ON le.site_id = p.site_id AND le.home_site = p.home_site
                          AND le.thread_id = p.thread_id AND le.post_seq = p.seq
                          AND le.edit_seq = (
                              SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                              WHERE e2.site_id = p.site_id AND e2.home_site = p.home_site
                                AND e2.thread_id = p.thread_id AND e2.post_seq = p.seq
                          )
                         WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3 AND p.seq = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(s)
                    .fetch_optional(&mut *tx)
                    .await?
                    {
                        let body: String = pr.try_get("body")?;
                        if total_bytes + body.len() > MAX_THREAD_CONTEXT_BYTES {
                            omitted_count += 1;
                            continue;
                        }
                        total_bytes += body.len();
                        let author = Address::from_str(&pr.try_get::<String, _>("author")?)
                            .unwrap_or_else(|_| target_addr.clone());
                        let fused_sources: Vec<u64> =
                            serde_json::from_str(&pr.try_get::<String, _>("fused_source_seqs_json")?)
                                .unwrap_or_default();
                        let atts: Vec<AttachmentManifest> =
                            serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                                .unwrap_or_default();
                        let created_at =
                            DateTime::parse_from_rfc3339(&pr.try_get::<String, _>("created_at")?)
                                .map(|d| d.with_timezone(&Utc))
                                .unwrap_or_else(|_| Utc::now());
                        let edit_seq = pr.try_get::<i64, _>("edit_seq")?.max(0) as u64;
                        let edited_at = pr
                            .try_get::<Option<String>, _>("edited_at")?
                            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                            .map(|d| d.with_timezone(&Utc));
                        thread_context.push(ThreadContextPost {
                            seq: s as u64,
                            author,
                            in_reply_to: pr.try_get::<Option<i64>, _>("in_reply_to")?.map(|x| x as u64),
                            body,
                            fused_source_seqs: fused_sources,
                            attachments: atts,
                            created_at,
                            edit_seq,
                            edited_at,
                        });
                    }
                }
            }

            let mut meta = Map::new();
            meta.insert("thread_iid".into(), json!(thread_iid));
            meta.insert("thread_title".into(), json!(thread_title));
            meta.insert("post_seq".into(), json!(trigger_seq));
            if trigger_edit_seq > 0 {
                meta.insert("edit_seq".into(), json!(trigger_edit_seq));
                if let Some(ref eat) = trigger_edited_at {
                    meta.insert("edited_at".into(), json!(eat));
                }
            }
            meta.insert("in_reply_to".into(), json!(trigger_in_reply_to));
            if coalesced_post_seqs.len() > 1 {
                meta.insert("coalesced_post_seqs".into(), json!(coalesced_post_seqs));
            }
            meta.insert("wake_mode".into(), json!(wake_mode));
            meta.insert("hop_depth".into(), json!(trigger_hop_depth));
            meta.insert(
                "reasoning_effort".into(),
                if agent_effort.trim().is_empty() {
                    Value::Null
                } else {
                    json!(agent_effort)
                },
            );
            meta.insert("permission".into(), json!(effective_perm));
            if let Some(ref at) = active_turn_for_steer
                && let Some(git_repos) = at.input_snapshot.payload.metadata.get("git_repos")
            {
                meta.insert("git_repos".into(), git_repos.clone());
            }
            if wake_mode == "summary_refresh" {
                meta.insert(
                    "base_summary_updated_at".into(),
                    req_payload_val
                        .get("base_summary_updated_at")
                        .cloned()
                        .unwrap_or_else(|| json!(thread_summary_updated_at)),
                );
            }
            if wake_mode == "fuse_draft" {
                if let Some(did) = req_payload_val.get("draft_id") {
                    meta.insert("draft_id".into(), did.clone());
                }
                if let Some(dv) = req_payload_val.get("draft_version") {
                    meta.insert("draft_version".into(), dv.clone());
                }
                if let Some(md) = req_payload_val.get("draft_markdown") {
                    meta.insert("draft_markdown".into(), md.clone());
                }
                if let Some(cm) = req_payload_val.get("comments") {
                    meta.insert("comments".into(), cm.clone());
                }
                if let Some(ins) = req_payload_val.get("instruction") {
                    meta.insert("instruction".into(), ins.clone());
                }
                if let Some(ins_s) = req_payload_val
                    .get("instruction")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && !trigger_text.contains(ins_s)
                {
                    trigger_text = format!("{trigger_text}\n\n{ins_s}");
                }
            }

            let snapshot = InputSnapshot {
                revision: current_rev as u64,
                from: trigger_from,
                participants,
                payload: Payload {
                    text: trigger_text,
                    model: if agent_model.trim().is_empty() {
                        None
                    } else {
                        Some(agent_model)
                    },
                    harness: Some(harness.clone()),
                    metadata: Value::Object(meta),
                },
                attachments: trigger_attachments,
                thread_context,
                post_edits,
                omitted_thread_context_count: omitted_count,
                unseen_agreement_seqs,
                permission_auth: perm_auth,
                session_recovery_count: session_recovery_count as u32,
            };

            if let Some(at) = active_turn_for_steer {
                let steer_seq: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(MAX(steer_seq), 0) + 1 FROM turn_steers WHERE attempt_id = $1",
                )
                .bind(&at.attempt_id)
                .fetch_one(&mut *tx)
                .await?;
                let steer_id = new_uuid_v4();
                let tseq = trigger_seq.unwrap_or(0);
                let req_by = snapshot.from.as_canonical();
                let instr = snapshot.payload.text.clone();
                let snap_json = to_json(&snapshot)?;
                sqlx::query(
                    "INSERT INTO turn_steers (
                        id, site_id, turn_id, attempt_id, steer_seq, post_seq, edit_seq,
                        instruction, requested_by, wake_id, input_snapshot_json,
                        context_cursor_after, snapshot_revision, hop_depth, created_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
                )
                .bind(steer_id.hyphenated().to_string())
                .bind(self.site_id())
                .bind(&at.turn_id)
                .bind(&at.attempt_id)
                .bind(steer_seq)
                .bind(tseq)
                .bind(trigger_edit_seq)
                .bind(&instr)
                .bind(&req_by)
                .bind(&wake_id)
                .bind(&snap_json)
                .bind(cursor_after)
                .bind(current_rev)
                .bind(trigger_hop_depth)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                // Leave thread_wakes.status = 'waiting' until the worker acknowledges steer_seq,
                // guaranteeing fallback to a normal turn if this attempt ends before delivery.
                admitted += 1;
                continue;
            }

            let turn_id = new_uuid_v4();
            sqlx::query(
                "INSERT INTO turns (
                    id, site_id, home_site, thread_id, wake_id, membership_id,
                    conversation_address, snapshot_revision, context_cursor_after,
                    input_snapshot, status, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'queued', $11, $11)",
            )
            .bind(turn_id.hyphenated().to_string())
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id)
            .bind(&target_mid)
            .bind(target_addr.as_canonical())
            .bind(current_rev)
            .bind(if is_ephemeral { cursor_seq } else { cursor_after })
            .bind(to_json(&snapshot)?)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE thread_wakes SET status = 'admitted', admitted_turn_id = $5,
                     authorized_input_hash = $6, updated_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id)
            .bind(turn_id.hyphenated().to_string())
            .bind(&input_hash)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE thread_runs SET turn_id = $5, status = 'waiting'
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id)
            .bind(turn_id.hyphenated().to_string())
            .execute(&mut *tx)
            .await?;

            notify_harnesses.push(harness);
            admitted += 1;
        }

        tx.commit().await?;
        if notify_outbox_after {
            self.notify_outbox();
        }
        if !coalesced_sse_updates.is_empty() || !promoted_coalesced_sse_updates.is_empty() {
            let local_tid: String = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| thread.thread_id.clone());
            for (sup_wid, summary) in coalesced_sse_updates {
                if let Some(rid) = sqlx::query_scalar::<_, String>(
                    "SELECT run_id FROM thread_runs
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&sup_wid)
                .fetch_optional(self.db.pool())
                .await
                .ok()
                .flatten()
                {
                    self.publish_studio_event_with_audience(
                        "run_updated",
                        Some(&local_tid),
                        None,
                        &json!({
                            "runId": rid,
                            "homeSite": thread.home_site,
                            "threadId": thread.thread_id,
                            "localThreadId": local_tid,
                            "status": "completed",
                            "publicationStatus": "silent",
                            "summary": summary,
                        }),
                        crate::federation::EventAudience::Thread(thread.clone()),
                    );
                }
            }
            for (prom_wid, seqs) in promoted_coalesced_sse_updates {
                if let Some(rid) = sqlx::query_scalar::<_, String>(
                    "SELECT run_id FROM thread_runs
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&prom_wid)
                .fetch_optional(self.db.pool())
                .await
                .ok()
                .flatten()
                {
                    self.publish_studio_event_with_audience(
                        "run_updated",
                        Some(&local_tid),
                        None,
                        &json!({
                            "runId": rid,
                            "homeSite": thread.home_site,
                            "threadId": thread.thread_id,
                            "localThreadId": local_tid,
                            "coalescedPostSeqs": seqs,
                        }),
                        crate::federation::EventAudience::Thread(thread.clone()),
                    );
                }
            }
        }
        for h in notify_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        Ok(admitted)
    }

    /// Broadcast updated `producedPostSeqs` on `run_updated` whenever a running agent publishes
    /// an incremental reply via `erza thread reply` (`/fed/v1/agent/reply`).
    pub(crate) async fn publish_run_produced_posts_sse(
        &self,
        thread: &ThreadRef,
        local_tid: &str,
        wake_id: &str,
    ) {
        let Ok(Some(run_row)) = sqlx::query(
            "SELECT run_id, produced_post_seq FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(wake_id)
        .fetch_optional(self.db.pool())
        .await
        else {
            return;
        };
        let rid: String = run_row.get("run_id");
        let produced_post_seq: Option<i64> = run_row.get("produced_post_seq");
        let mut produced_seqs: Vec<i64> = sqlx::query_scalar(
            "SELECT seq FROM thread_posts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND source_wake_id = $4
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(wake_id)
        .fetch_all(self.db.pool())
        .await
        .unwrap_or_default();
        if let Some(seq) = produced_post_seq
            && !produced_seqs.contains(&seq)
        {
            produced_seqs.push(seq);
            produced_seqs.sort_unstable();
        }
        if produced_seqs.is_empty() {
            return;
        }
        let mut payload = json!({
            "runId": rid,
            "homeSite": thread.home_site,
            "threadId": thread.thread_id,
            "localThreadId": local_tid,
            "producedPostSeqs": produced_seqs,
        });
        if let Some(first_seq) = produced_post_seq.or_else(|| produced_seqs.first().copied()) {
            payload["producedPostSeq"] = json!(first_seq);
        }
        self.publish_studio_event_with_audience(
            "run_updated",
            Some(local_tid),
            None,
            &payload,
            crate::federation::EventAudience::Thread(thread.clone()),
        );
    }

    /// Worker claim with 1-process-per-harness ownership lease and long-poll wakeup (`worker-spec.md` §3.1).
    pub async fn claim_turn(&self, req: ClaimTurnRequest) -> FedResult<Option<ClaimedTurn>> {
        let harness = req.harness.trim();
        if harness.is_empty() {
            return Err(FedError::BadRequest("harness must not be empty".into()));
        }
        let lease_secs = req.lease_seconds.clamp(1, 3600);
        let wait_ms = req.wait_ms.min(25_000);
        // Track live waiter ownership for the exact lifetime of this request (R04).
        let _waiter_guard = self.acquire_harness_waiter(harness, req.worker_instance_id)?;
        // Record worker presence separately from claimed `harness_worker_leases` (R04).
        self.record_worker_seen(harness, lease_secs as u64);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        let notifier = self.turn_notify_for_harness(harness);

        let mut skipped_uninit_threads: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        loop {
            // Register & enable notifier BEFORE querying DB so an enqueue at the boundary is never lost (R04).
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            match self
                .try_claim_once(&req, lease_secs, &skipped_uninit_threads)
                .await?
            {
                ClaimAttemptOutcome::Claimed(claimed) => return Ok(Some(*claimed)),
                ClaimAttemptOutcome::InitWorkspace(tref) => {
                    // Run workspace initialization strictly outside the DB write lock (R01).
                    if let Err(error) = self.ensure_workspace_initialized(&tref).await {
                        let is_conflict = sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM thread_workspaces w JOIN workspace_preparations p USING(workspace_id)
                             WHERE w.site_id=$1 AND w.home_site=$2 AND w.thread_id=$3 AND p.state = 'conflict')",
                        )
                        .bind(self.site_id())
                        .bind(&tref.home_site)
                        .bind(&tref.thread_id)
                        .fetch_one(self.db.pool())
                        .await?;
                        if error.is_aigis_unavailable() || is_conflict {
                            // Queue blocked uninitialized turn and continue scanning for ready initialized turns (`worker-spec.md` §3.1).
                            skipped_uninit_threads
                                .insert((tref.home_site.clone(), tref.thread_id.clone()));
                        } else {
                            return Err(error);
                        }
                    }
                    continue;
                }
                ClaimAttemptOutcome::Empty => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let _ = tokio::time::timeout(remaining, notified).await;
            skipped_uninit_threads.clear();
        }
    }

    async fn try_claim_once(
        &self,
        req: &ClaimTurnRequest,
        lease_secs: i64,
        skipped_uninit_threads: &std::collections::HashSet<(String, String)>,
    ) -> FedResult<ClaimAttemptOutcome> {
        // When workspace is explicitly disabled, queue all tree-dependent claims (`server-spec.md` §8.4).
        if self.workspace.is_disabled() {
            return Ok(ClaimAttemptOutcome::Empty);
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let expires_at = now + ChronoDuration::seconds(lease_secs);
        let expires_ms = dt_to_ms(expires_at);
        let harness = req.harness.trim();
        let inst_id_str = req.worker_instance_id.hyphenated().to_string();

        let mut tx = self.db.begin_write().await?;
        let (_, mut notify_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, ExpiryScope::Harness(harness.to_owned()), now_ms)
            .await?;

        // Enforce 1 live worker process per harness.
        let lease_row = sqlx::query(
            "SELECT worker_instance_id, lease_expires_at FROM harness_worker_leases
             WHERE site_id = $1 AND LOWER(harness) = LOWER($2)",
        )
        .bind(self.site_id())
        .bind(harness)
        .fetch_optional(&mut *tx)
        .await?;

        let mut takeover = false;
        if let Some(lr) = lease_row {
            let owner_str: String = lr.try_get("worker_instance_id")?;
            let owner_exp: i64 = lr.try_get("lease_expires_at")?;
            if owner_exp > now_ms && owner_str != inst_id_str {
                return Err(FedError::conflict(format!(
                    "Another live worker process owns harness '{harness}'"
                )));
            }
            if owner_str != inst_id_str {
                takeover = true;
            }
        } else {
            takeover = true;
        }

        // Fence any superseded worker_instance_id attempts on takeover (R03, Finding 8).
        if takeover {
            let fenced = self
                .fence_superseded_harness_attempts_tx(&mut *tx, harness, &inst_id_str, now_ms)
                .await?;
            notify_harnesses.extend(fenced);
        }

        // Page lightweight candidate keys via partial index `idx_turns_queued_claim`
        // WITHOUT copying `t.input_snapshot` for skipped rows; fetch snapshot only for candidate (R19).
        const CLAIM_PAGE_SIZE: i64 = 32;
        let mut cursor_created_at: Option<i64> = None;
        let mut cursor_id: Option<String> = None;
        'pages: loop {
            let candidates = sqlx::query(
                "SELECT t.id, t.created_at AS turn_created_at, t.home_site, t.thread_id, t.wake_id, t.membership_id,
                        t.conversation_address,
                        a.harness_binding_json, a.account_slot_id, a.sandbox_mode,
                        a.harness_config,
                        a.worker_address, a.permission_policy_version, a.home_site AS agent_home_site,
                        a.thread_id AS agent_thread_id
                 FROM turns t
                 JOIN agents a ON a.site_id = t.site_id AND a.address = t.conversation_address
                 WHERE t.site_id = $1 AND t.status = 'queued'
                   AND LOWER(a.harness) = LOWER($2)
                   AND a.archived = 0 AND a.retired = 0
                   AND NOT EXISTS (SELECT 1 FROM thread_workspaces w JOIN workspace_preparations p USING(workspace_id)
                       WHERE w.site_id=t.site_id AND w.home_site=t.home_site AND w.thread_id=t.thread_id AND p.state = 'conflict')
                   AND ($3 IS NULL OR t.created_at > $3 OR (t.created_at = $3 AND t.id > $4))
                 ORDER BY t.created_at ASC, t.id ASC
                 LIMIT $5",
            )
            .bind(self.site_id())
            .bind(harness)
            .bind(cursor_created_at)
            .bind(cursor_id.as_deref())
            .bind(CLAIM_PAGE_SIZE)
            .fetch_all(&mut *tx)
            .await?;
            let page_len = candidates.len();
            if page_len == 0 {
                break 'pages;
            }
            for trow in candidates {
                let row_created_at: i64 = trow.try_get("turn_created_at")?;
                let row_id: String = trow.try_get("id")?;
                cursor_created_at = Some(row_created_at);
                cursor_id = Some(row_id.clone());
                let turn_id = parse_uuid(&row_id)?;
                let thread = ThreadRef {
                    home_site: trow.try_get("home_site")?,
                    thread_id: trow.try_get("thread_id")?,
                };
                let agent_hs: String = trow.try_get("agent_home_site")?;
                let agent_tid: String = trow.try_get("agent_thread_id")?;
                let wake_id = parse_uuid(&trow.try_get::<String, _>("wake_id")?)?;
                let wake_id_str = wake_id.hyphenated().to_string();
                let target_mid: String = trow.try_get("membership_id")?;
                let conv_addr = Address::from_str(&trow.try_get::<String, _>("conversation_address")?)?;
                let snap_raw: String = sqlx::query_scalar(
                    "SELECT input_snapshot FROM turns WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&row_id)
                .fetch_one(&mut *tx)
                .await?;
                let mut snapshot: InputSnapshot =
                    serde_json::from_str(&snap_raw)
                        .map_err(|e| FedError::Internal(anyhow::anyhow!("Corrupt input_snapshot: {e}")))?;

            let wake_mode = snapshot
                .payload
                .metadata
                .get("wake_mode")
                .and_then(Value::as_str)
                .unwrap_or("thread_wake")
                .to_owned();
            let is_ephemeral = is_ephemeral_wake_mode(&wake_mode);

            // Revalidate agent binding, thread status, confirmed remote authority, and active membership before issuing attempt (R06).
            let thread_row = sqlx::query(
                "SELECT status, sync_state, needs_snapshot, next_sync_at FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (thread_status, remote_authority_ok) = match thread_row {
                Some(tr) => {
                    let st: String = tr.try_get("status")?;
                    let sync_state: String = tr.try_get("sync_state")?;
                    let needs_snapshot: i64 = tr.try_get("needs_snapshot")?;
                    let next_sync_at: Option<i64> = tr.try_get("next_sync_at")?;
                    let ok = thread.home_site == self.site_id()
                        || (sync_state == "synced"
                            && needs_snapshot == 0
                            && next_sync_at.is_none()
                            && self.is_remote_thread_confirmed(&thread));
                    (Some(st), ok)
                }
                None => (None, false),
            };
            if !remote_authority_ok {
                // Do not cancel or claim while remote catch-up is pending/stale; wait for confirmed sync (R06).
                continue;
            }
            let mem_active: i64 = if wake_mode == "summary_refresh" && target_mid == "summary" {
                sqlx::query_scalar(
                    "SELECT active FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND LOWER(member_address) = LOWER($4) AND active = 1 LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(conv_addr.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0)
            } else {
                sqlx::query_scalar(
                    "SELECT active FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND membership_id = $4 AND LOWER(member_address) = LOWER($5)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&target_mid)
                .bind(conv_addr.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0)
            };

            let trigger_ok = if wake_mode == "thread_wake" {
                let trig_seq = snapshot
                    .payload
                    .metadata
                    .get("post_seq")
                    .and_then(Value::as_i64);
                match trig_seq {
                    Some(tseq) => {
                        let fused: Option<Option<i64>> = sqlx::query_scalar(
                            "SELECT fused_into_seq FROM thread_posts
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(tseq)
                        .fetch_optional(&mut *tx)
                        .await?;
                        matches!(fused, Some(None))
                    }
                    None => false,
                }
            } else {
                true
            };
            let binding_ok = agent_hs == thread.home_site
                && agent_tid == thread.thread_id
                && mem_active != 0
                && trigger_ok
                && (!matches!(wake_mode.as_str(), "thread_wake") || thread_status.as_deref() == Some("open"));
            if !binding_ok {
                sqlx::query(
                    "UPDATE turns SET status = 'cancelled', outcome_summary = 'Stale binding/membership at claim',
                         finished_at = $2, updated_at = $2 WHERE id = $1",
                )
                .bind(turn_id.hyphenated().to_string())
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id_str)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            // Revalidate gate & policy versions & released hold ceilings at claim for ALL wake modes (R05, Finding 6).
            let worker_addr = Address::from_str(&trow.try_get::<String, _>("worker_address")?)
                .unwrap_or_else(|_| Address::new(harness, self.site_id()).unwrap());
            let worker_perm_opt = self.load_worker_permission(&worker_addr);
            let worker_pol_ver = self
                .ensure_worker_policy_version_tx(&mut *tx, &worker_addr)
                .await?;
            let agent_pol_ver = trow.try_get::<i64, _>("permission_policy_version")? as u64;
            let configured_perm = resolve_configured_permission(
                &trow.try_get::<String, _>("sandbox_mode")?,
                worker_perm_opt.as_deref(),
                self.config.default_worker_permission.as_deref(),
            );

            let eff_perm = {
                let eval = self
                    .evaluate_wake_gate_detailed_tx(
                        &mut *tx,
                        &conv_addr,
                        &worker_addr,
                        &snapshot.permission_auth.requester,
                    )
                    .await?;
                if matches!(eval.agent_decision, AgentAccessDecision::Reject { .. })
                    || matches!(eval.worker_decision, AgentAccessDecision::Reject { .. })
                {
                    sqlx::query(
                        "UPDATE turns SET status = 'cancelled', outcome_summary = 'Policy rejected before claim',
                             finished_at = $2, updated_at = $2 WHERE id = $1",
                    )
                    .bind(turn_id.hyphenated().to_string())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'rejected', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    if wake_mode == "fuse_draft"
                        && let Some(did) = snapshot.payload.metadata.get("draft_id").and_then(Value::as_str)
                    {
                        sqlx::query(
                            "UPDATE thread_fuse_drafts SET status = 'reviewing', error_message = 'Policy rejected before claim', updated_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4 AND status = 'drafting'",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(did)
                        .bind(now_iso())
                        .execute(&mut *tx)
                        .await?;
                    }
                    continue;
                }

                let mut hold_ceiling = if is_ephemeral {
                    PERM_READ_ONLY
                } else {
                    configured_perm
                };
                let mut released_agent = false;
                let mut released_worker = false;
                let hold_rows = sqlx::query(
                    "SELECT resource_address, resource_kind, policy_version, permission_ceiling, status
                     FROM execution_holds
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id_str)
                .fetch_all(&mut *tx)
                .await?;
                let mut bad_hold = false;
                for hr in hold_rows {
                    let st: String = hr.try_get("status")?;
                    if st != "released" {
                        bad_hold = true;
                        break;
                    }
                    let rk: String = hr.try_get("resource_kind")?;
                    let ra: String = hr.try_get("resource_address")?;
                    let pv: i64 = hr.try_get("policy_version")?;
                    let ceil: String = hr.try_get("permission_ceiling")?;
                    if rk == "agent" && ra.eq_ignore_ascii_case(&conv_addr.as_canonical()) && pv as u64 == agent_pol_ver {
                        released_agent = true;
                    } else if rk == "worker" && ra.eq_ignore_ascii_case(&worker_addr.as_canonical()) && pv as u64 == worker_pol_ver {
                        released_worker = true;
                    }
                    hold_ceiling = min_perm(
                        hold_ceiling,
                        crate::federation::types::normalize_permission_strict(&ceil)
                            .unwrap_or(PERM_READ_ONLY),
                    );
                }
                let still_held = (matches!(eval.agent_decision, AgentAccessDecision::Hold { .. }) && !released_agent)
                    || (matches!(eval.worker_decision, AgentAccessDecision::Hold { .. }) && !released_worker);
                if bad_hold || still_held {
                    // Return wake to waiting so admission re-evaluates holds cleanly.
                    sqlx::query(
                        "UPDATE turns SET status = 'cancelled', outcome_summary = 'Policy changed before claim',
                             finished_at = $2, updated_at = $2 WHERE id = $1",
                    )
                    .bind(turn_id.hyphenated().to_string())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'waiting', admitted_turn_id = NULL, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    continue;
                }
                if is_ephemeral {
                    min_perm(PERM_READ_ONLY, hold_ceiling)
                } else {
                    min_perm(
                        resolve_authorized_permission(
                            configured_perm,
                            agent_pol_ver,
                            worker_pol_ver,
                            &snapshot.permission_auth,
                            false,
                        ),
                        hold_ceiling,
                    )
                }
            };

            snapshot.permission_auth.authorized_perm = eff_perm.to_owned();
            if let Some(obj) = snapshot.payload.metadata.as_object_mut() {
                obj.insert("permission".into(), json!(eff_perm));
            }

            // Claim names are discovery hints. Each retrieval checks current
            // grants, including grants added while the turn was running.
            let secret_leases = if is_ephemeral {
                BTreeMap::new()
            } else {
                self.list_authorized_secret_leases_tx(&mut tx, &thread, &conv_addr, &target_mid, now_ms)
                    .await?
            };

            // Check workspace initialization WITHOUT doing filesystem/Git work inside the DB write lock (R01).
            let ws_state = sqlx::query(
                "SELECT workspace_id, initialized FROM thread_workspaces
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            let workspace_id = match ws_state {
                Some(wsr) if wsr.try_get::<i64, _>("initialized")? != 0 => {
                    let ws_id_str: String = wsr.try_get("workspace_id")?;
                    let git_repos = self
                        .list_workspace_repos_for_claim_tx(&mut *tx, &ws_id_str)
                        .await?;
                    if let Some(meta) = snapshot.payload.metadata.as_object_mut() {
                        meta.remove("git_base");
                        meta.remove("git_repos");
                        if !git_repos.is_empty() {
                            meta.insert("git_repos".into(), Value::Array(git_repos));
                        }
                    }
                    parse_uuid(&ws_id_str)?
                }
                _ => {
                    if skipped_uninit_threads
                        .contains(&(thread.home_site.clone(), thread.thread_id.clone()))
                    {
                        continue;
                    }
                    // Release write lock so claim_turn runs the shared locked initializer outside tx.
                    tx.commit().await?;
                    for h in notify_harnesses {
                        self.notify_turn_queued_for_harness(&h);
                    }
                    return Ok(ClaimAttemptOutcome::InitWorkspace(thread));
                }
            };

            // Only persist/extend harness_worker_leases when actually issuing a claimed attempt (R04).
            sqlx::query(
                "INSERT INTO harness_worker_leases (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (site_id, harness) DO UPDATE SET
                    worker_instance_id = excluded.worker_instance_id,
                    worker_id = excluded.worker_id,
                    lease_expires_at = CASE
                        WHEN harness_worker_leases.worker_instance_id = excluded.worker_instance_id
                             AND harness_worker_leases.lease_expires_at > excluded.lease_expires_at
                        THEN harness_worker_leases.lease_expires_at
                        ELSE excluded.lease_expires_at
                    END,
                    updated_at = excluded.updated_at",
            )
            .bind(self.site_id())
            .bind(harness)
            .bind(&inst_id_str)
            .bind(&req.worker_id)
            .bind(expires_ms)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            let mut binding: HarnessBinding =
                serde_json::from_str(&trow.try_get::<String, _>("harness_binding_json")?)
                    .unwrap_or_default();
            if binding.harness.is_empty() {
                binding.harness = harness.to_owned();
            }
            let account_slot_id: Option<String> = trow
                .try_get::<String, _>("account_slot_id")
                .ok()
                .filter(|s| !s.trim().is_empty());
            let harness_config: Option<Value> = super::agent_config::parse_stored_harness_config(
                trow.try_get::<Option<&str>, _>("harness_config")
                    .ok()
                    .flatten(),
            )
            .and_then(|cfg| serde_json::to_value(cfg).ok());

            let attempt_id = new_uuid_v4();
            let agent_token = generate_ephemeral_agent_token();
            let token_hash = sha256_hex(agent_token.as_bytes());

            sqlx::query(
                "INSERT INTO turn_attempts (
                    id, turn_id, site_id, worker_id, worker_instance_id, harness,
                    supports_steer, status, lease_expires_at, last_checkpoint_seq,
                    last_checkpoint_hash, claimed_session_id, session_id, agent_token_hash, created_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'claimed', $8, 0, '', $9, $9, $10, $11)",
            )
            .bind(attempt_id.hyphenated().to_string())
            .bind(turn_id.hyphenated().to_string())
            .bind(self.site_id())
            .bind(&req.worker_id)
            .bind(&inst_id_str)
            .bind(harness)
            .bind(if req.supports_steer { 1 } else { 0 })
            .bind(expires_ms)
            .bind(&binding.session_id)
            .bind(&token_hash)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE turns SET status = 'claimed', current_attempt_id = $2, updated_at = $3
                 WHERE id = $1",
            )
            .bind(turn_id.hyphenated().to_string())
            .bind(attempt_id.hyphenated().to_string())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE thread_runs SET status = 'running', supports_steer = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id_str)
            .bind(if req.supports_steer { 1 } else { 0 })
            .execute(&mut *tx)
            .await?;

            let mut notify_outbox_claim = false;
            if thread.home_site == self.site_id() {
                if self
                    .record_home_run_update_tx(&mut *tx, &thread, &wake_id_str)
                    .await?
                    .is_some()
                {
                    notify_outbox_claim = true;
                }
            }

            tx.commit().await?;
            if notify_outbox_claim {
                self.notify_outbox();
            }
            for h in notify_harnesses {
                self.notify_turn_queued_for_harness(&h);
            }
            if req.supports_steer {
                // Immediately auto-steer any wakes that arrived while this turn was still queued.
                let _ = self.admit_waiting_wakes_for_thread(&thread).await;
                self.notify_wake_admission();
            }
            self.refresh_deadline_timer();

            return Ok(ClaimAttemptOutcome::Claimed(Box::new(ClaimedTurn {
                turn_id,
                attempt_id,
                conversation_address: conv_addr,
                workspace_id,
                thread,
                wake_id,
                input_snapshot: snapshot,
                harness_config,
                harness_binding: binding,
                agent_token,
                lease_expires_at: expires_at,
                account_slot_id,
                secret_leases,
            })));
        }

            if (page_len as i64) < CLAIM_PAGE_SIZE {
                break 'pages;
            }
        }

        tx.commit().await?;
        for h in notify_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        Ok(ClaimAttemptOutcome::Empty)
    }

    /// Process a worker checkpoint with strict sequence ordering, sealed-batch replay dedup,
    /// `session_lost` bounded recovery, and atomic publication/outbox commit (`worker-spec.md` §3.2).
    pub async fn process_checkpoint(
        &self,
        attempt_id: Uuid,
        req: CheckpointRequest,
    ) -> FedResult<CheckpointResponse> {
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let now_str = now_iso();
        let req_hash = checkpoint_hash(&req);
        let seq = req.checkpoint_seq();
        let acked_steer_seq = req.acked_steer_seq();

        let mut wake_to_admit: Option<ThreadRef> = None;
        let mut notify_outbox = false;
        let mut resolved_steered_wakes: Vec<String> = Vec::new();
        let mut remote_summary_submit: Option<(ThreadRef, String, String, Option<String>)> = None;

        let mut tx = self.db.begin_write().await?;
        let (_, expired_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, ExpiryScope::All, now_ms)
            .await?;

        let arow = sqlx::query(
            "SELECT a.turn_id, a.worker_instance_id, a.worker_id, a.harness, a.status, a.lease_expires_at,
                    a.last_checkpoint_seq, a.last_checkpoint_hash, a.claimed_session_id, a.session_id,
                    t.home_site, t.thread_id, t.wake_id, t.membership_id, t.conversation_address,
                    t.status AS turn_status, t.current_attempt_id, t.cancel_requested_at, t.cancel_reason,
                    t.input_snapshot, t.context_cursor_after, t.snapshot_revision
             FROM turn_attempts a
             JOIN turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(attempt_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt '{attempt_id}' not found")))?;

        let turn_id = parse_uuid(&arow.try_get::<String, _>("turn_id")?)?;
        let cur_att_id: Option<String> = arow.try_get("current_attempt_id")?;
        let is_current_attempt = cur_att_id.as_deref() == Some(&attempt_id.hyphenated().to_string());
        let att_worker_inst: String = arow.try_get("worker_instance_id")?;
        let att_worker_id: String = arow.try_get("worker_id")?;
        let att_status: String = arow.try_get("status")?;
        let turn_status: String = arow.try_get("turn_status")?;
        let last_seq: i64 = arow.try_get("last_checkpoint_seq")?;
        let last_hash: String = arow.try_get("last_checkpoint_hash")?;
        let claimed_sid: String = arow.try_get("claimed_session_id")?;
        let cur_sid: String = arow.try_get("session_id")?;
        let lease_exp_ms: i64 = arow.try_get("lease_expires_at")?;
        let lease_exp = ms_to_dt(lease_exp_ms);
        let cancel_requested = arow.try_get::<Option<i64>, _>("cancel_requested_at")?.is_some();
        let cancel_reason: Option<String> = arow.try_get("cancel_reason")?;
        let thread = ThreadRef {
            home_site: arow.try_get("home_site")?,
            thread_id: arow.try_get("thread_id")?,
        };
        let wake_id = parse_uuid(&arow.try_get::<String, _>("wake_id")?)?;
        let wake_id_str = wake_id.hyphenated().to_string();
        let target_mid: String = arow.try_get("membership_id")?;
        let conv_addr_str: String = arow.try_get("conversation_address")?;
        let harness: String = arow.try_get("harness")?;
        let cursor_after: i64 = arow.try_get("context_cursor_after")?;
        let snapshot_rev: i64 = arow.try_get("snapshot_revision")?;
        let snapshot: InputSnapshot =
            serde_json::from_str(&arow.try_get::<String, _>("input_snapshot")?)
                .map_err(|e| FedError::Internal(e.into()))?;

        let wake_mode = snapshot
            .payload
            .metadata
            .get("wake_mode")
            .and_then(Value::as_str)
            .unwrap_or("thread_wake")
            .to_owned();
        let is_ephemeral = is_ephemeral_wake_mode(&wake_mode);

        let owner_row = sqlx::query(
            "SELECT worker_instance_id, lease_expires_at FROM harness_worker_leases
             WHERE site_id = $1 AND LOWER(harness) = LOWER($2)",
        )
        .bind(self.site_id())
        .bind(&harness)
        .fetch_optional(&mut *tx)
        .await?;
        let (live_owner_instance_id, recorded_owner_instance_id) = match owner_row {
            Some(ref r) => {
                let owner_inst: String = r.try_get("worker_instance_id")?;
                let owner_exp: i64 = r.try_get("lease_expires_at")?;
                (
                    if owner_exp > now_ms {
                        Some(owner_inst.clone())
                    } else {
                        None
                    },
                    Some(owner_inst),
                )
            }
            None => (None, None),
        };

        let att_snap = crate::federation::checkpoint_fsm::AttemptSnapshot {
            is_current_attempt,
            turn_status,
            attempt_status: att_status.clone(),
            worker_instance_id: att_worker_inst.clone(),
            harness: harness.clone(),
            last_seq: last_seq.max(0) as u64,
            last_hash: last_hash.clone(),
            claimed_session_id: claimed_sid.clone(),
            session_id: cur_sid.clone(),
            lease_expires_at_ms: lease_exp_ms,
            cancel_requested,
            is_ephemeral,
            session_recovery_count: snapshot.session_recovery_count as u64,
        };
        let owner_snap = crate::federation::checkpoint_fsm::OwnerSnapshot {
            live_owner_instance_id,
            recorded_owner_instance_id,
        };
        let (fsm_sid, fsm_harness, fsm_lost_sid, fsm_frames_empty, fsm_events_empty, fsm_usage_none) =
            match &req {
                CheckpointRequest::Running {
                    session_id,
                    raw_frames,
                    status_events,
                    usage,
                    ..
                } => (
                    session_id.as_str(),
                    harness.as_str(),
                    "",
                    raw_frames.is_empty(),
                    status_events.is_empty(),
                    usage.is_none(),
                ),
                CheckpointRequest::Completed {
                    harness_binding,
                    raw_frames,
                    status_events,
                    usage,
                    ..
                }
                | CheckpointRequest::Failed {
                    harness_binding,
                    raw_frames,
                    status_events,
                    usage,
                    ..
                }
                | CheckpointRequest::Cancelled {
                    harness_binding,
                    raw_frames,
                    status_events,
                    usage,
                    ..
                } => (
                    harness_binding.session_id.as_str(),
                    harness_binding.harness.as_str(),
                    "",
                    raw_frames.is_empty(),
                    status_events.is_empty(),
                    usage.is_none(),
                ),
                CheckpointRequest::SessionLost {
                    lost_session_id, ..
                } => ("", harness.as_str(), lost_session_id.as_str(), true, true, true),
            };
        let fsm_input = crate::federation::checkpoint_fsm::CheckpointInput {
            state: req.state_str(),
            checkpoint_seq: seq,
            req_hash: &req_hash,
            session_id: fsm_sid,
            harness: fsm_harness,
            lost_session_id: fsm_lost_sid,
            frames_empty: fsm_frames_empty,
            status_events_empty: fsm_events_empty,
            usage_none: fsm_usage_none,
            now_ms,
        };
        let fsm_decision =
            crate::federation::checkpoint_fsm::evaluate_checkpoint(&att_snap, &owner_snap, &fsm_input)?;

        // Settle newly acknowledged steers strictly after FSM validation succeeds so rejected
        // checkpoints roll back cleanly, and before ReplayCommitted returns so replays settle too.
        if acked_steer_seq > 0 {
            let newly_acked = sqlx::query(
                "SELECT steer_seq, wake_id, context_cursor_after, snapshot_revision, hop_depth
                 FROM turn_steers
                 WHERE attempt_id = $1 AND steer_seq <= $2 AND delivered_at IS NULL
                 ORDER BY steer_seq ASC",
            )
            .bind(attempt_id.hyphenated().to_string())
            .bind(acked_steer_seq as i64)
            .fetch_all(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE turn_steers SET delivered_at = $3
                 WHERE attempt_id = $1 AND steer_seq <= $2 AND delivered_at IS NULL",
            )
            .bind(attempt_id.hyphenated().to_string())
            .bind(acked_steer_seq as i64)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            let is_home = thread.home_site == self.site_id();
            for sr in newly_acked {
                let s_wake_id: Option<String> = sr.try_get("wake_id")?;
                let s_cursor: Option<i64> = sr.try_get("context_cursor_after")?;
                let s_rev: Option<i64> = sr.try_get("snapshot_revision")?;
                let s_hop: Option<i64> = sr.try_get("hop_depth")?;
                if !is_ephemeral
                    && let Some(sc) = s_cursor
                {
                    sqlx::query(
                        "UPDATE agents
                         SET context_cursor_seq = MAX(context_cursor_seq, $2),
                             context_cursor_revision = MAX(context_cursor_revision, $3)
                         WHERE site_id = $1 AND address = $4",
                    )
                    .bind(self.site_id())
                    .bind(sc)
                    .bind(s_rev.unwrap_or(0))
                    .bind(&conv_addr_str)
                    .execute(&mut *tx)
                    .await?;
                }
                if let Some(sh) = s_hop {
                    sqlx::query(
                        "UPDATE thread_wakes SET hop_depth = MAX(hop_depth, $5)
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id_str)
                    .bind(sh)
                    .execute(&mut *tx)
                    .await?;
                }
                if let Some(steered_wake_id) = s_wake_id {
                    let upd = sqlx::query(
                        "UPDATE thread_wakes
                         SET status = 'completed',
                             final_publication_status = 'silent',
                             final_summary = 'Delivered via mid-turn steer',
                             updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                           AND wake_id = $4 AND status IN ('waiting', 'held')",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&steered_wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    if upd.rows_affected() > 0 {
                        sqlx::query(
                            "UPDATE thread_runs
                             SET status = 'completed',
                                 publication_status = 'silent',
                                 summary = 'Delivered via mid-turn steer',
                                 finished_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&steered_wake_id)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                        if is_home {
                            let _ = self
                                .record_home_run_update_tx(&mut *tx, &thread, &steered_wake_id)
                                .await?;
                            notify_outbox = true;
                        } else if !is_ephemeral {
                            let wrow = sqlx::query(
                                "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1, updated_at = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                                 RETURNING last_run_seq, target_membership_id",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&steered_wake_id)
                            .bind(now_ms)
                            .fetch_optional(&mut *tx)
                            .await?;
                            if let Some(wr) = wrow {
                                let run_seq: i64 = wr.try_get("last_run_seq")?;
                                let s_mid: String = wr.try_get("target_membership_id")?;
                                let op = ThreadOpPayload {
                                    version: PROTOCOL_VERSION,
                                    operation_id: new_uuid_v4(),
                                    origin_site: self.site_id().to_owned(),
                                    destination_site: thread.home_site.clone(),
                                    thread: thread.clone(),
                                    actor: None,
                                    membership_id: Uuid::parse_str(&s_mid).ok(),
                                    kind: "run".into(),
                                    issued_at: now,
                                    body: json!({
                                        "wake_id": steered_wake_id,
                                        "run_seq": run_seq,
                                        "final": true,
                                        "status": "completed",
                                        "final_text": "",
                                        "summary": "Delivered via mid-turn steer",
                                        "attachments": [],
                                    }),
                                };
                                self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                                notify_outbox = true;
                            }
                        }
                        resolved_steered_wakes.push(steered_wake_id);
                    }
                }
            }
        }

        // Handle exact replay early return (without renewing leases or replaying effects).
        if matches!(
            fsm_decision,
            crate::federation::checkpoint_fsm::CheckpointDecision::ReplayCommitted
        ) {
            let steers = self
                .load_unacked_steers_tx(&mut *tx, attempt_id, acked_steer_seq)
                .await?;
            tx.commit().await?;
            if notify_outbox {
                self.notify_outbox();
            }
            if !resolved_steered_wakes.is_empty() {
                self.publish_steered_wake_events(&thread, &resolved_steered_wakes)
                    .await;
            }
            for h in expired_harnesses {
                self.notify_turn_queued_for_harness(&h);
            }
            return Ok(CheckpointResponse {
                attempt_id,
                turn_id,
                state: att_status,
                last_checkpoint_seq: last_seq as u64,
                lease_expires_at: lease_exp,
                cancel_requested,
                cancel_reason,
                steers,
            });
        }

        let mut sse_raw_frames = Vec::new();
        let mut first_frame_seq = 0;
        let mut sse_events = Vec::new();
        let mut first_activity_seq = 0;
        let sse_summary: String = match &req {
            CheckpointRequest::Completed { summary, .. }
            | CheckpointRequest::Failed { summary, .. }
            | CheckpointRequest::Cancelled { summary, .. }
            | CheckpointRequest::SessionLost { summary, .. } => summary.clone(),
            CheckpointRequest::Running { .. } => String::new(),
        };
        let sse_usage = match &req {
            CheckpointRequest::Running { usage, .. }
            | CheckpointRequest::Completed { usage, .. }
            | CheckpointRequest::Failed { usage, .. }
            | CheckpointRequest::Cancelled { usage, .. } => usage.clone(),
            CheckpointRequest::SessionLost { .. } => None,
        };
        let (resp_state, resp_seq, resp_exp) = match req {
            CheckpointRequest::Running {
                checkpoint_seq,
                lease_seconds,
                raw_frames,
                status_events,
                ..
            } => {
                let new_exp = now + ChronoDuration::seconds(lease_seconds.clamp(1, 3600));
                let final_exp = if new_exp > lease_exp { new_exp } else { lease_exp };
                let final_exp_ms = dt_to_ms(final_exp);

                match fsm_decision {
                    crate::federation::checkpoint_fsm::CheckpointDecision::StartBarrier => {
                        sqlx::query(
                            "UPDATE turn_attempts
                             SET status = 'running', lease_expires_at = $2, last_checkpoint_seq = 0, last_checkpoint_hash = $3
                             WHERE id = $1",
                        )
                        .bind(attempt_id.hyphenated().to_string())
                        .bind(final_exp_ms)
                        .bind(&req_hash)
                        .execute(&mut *tx)
                        .await?;
                        sqlx::query(
                            "UPDATE harness_worker_leases
                             SET lease_expires_at = MAX(lease_expires_at, $3), updated_at = $4
                             WHERE site_id = $1 AND LOWER(harness) = LOWER($2) AND worker_instance_id = $5",
                        )
                        .bind(self.site_id())
                        .bind(&harness)
                        .bind(final_exp_ms)
                        .bind(now_ms)
                        .bind(&att_worker_inst)
                        .execute(&mut *tx)
                        .await?;
                        sqlx::query(
                            "UPDATE turns SET status = 'running', updated_at = $2 WHERE id = $1",
                        )
                        .bind(turn_id.hyphenated().to_string())
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        if !is_ephemeral {
                            sqlx::query(
                                "UPDATE agents SET context_cursor_seq = MAX(context_cursor_seq, $2),
                                     context_cursor_revision = MAX(context_cursor_revision, $3)
                                 WHERE site_id = $1 AND address = $4",
                            )
                            .bind(self.site_id())
                            .bind(cursor_after)
                            .bind(snapshot_rev)
                            .bind(&conv_addr_str)
                            .execute(&mut *tx)
                            .await?;
                        }
                        ("running".to_owned(), 0u64, final_exp)
                    }
                    crate::federation::checkpoint_fsm::CheckpointDecision::HeartbeatRenew {
                        reacquire_lease,
                    } => {
                        // Empty heartbeat extends BOTH attempt and harness lease monotonically
                        // without changing last_checkpoint_hash or replaying effects (R04).
                        sqlx::query(
                            "UPDATE turn_attempts SET lease_expires_at = MAX(lease_expires_at, $2) WHERE id = $1",
                        )
                        .bind(attempt_id.hyphenated().to_string())
                        .bind(final_exp_ms)
                        .execute(&mut *tx)
                        .await?;
                        if reacquire_lease {
                            sqlx::query(
                                "INSERT INTO harness_worker_leases (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
                                 VALUES ($1, $2, $3, $4, $5, $6)
                                 ON CONFLICT (site_id, harness) DO UPDATE SET
                                    worker_instance_id = excluded.worker_instance_id,
                                    worker_id = excluded.worker_id,
                                    lease_expires_at = MAX(harness_worker_leases.lease_expires_at, excluded.lease_expires_at),
                                    updated_at = excluded.updated_at",
                            )
                            .bind(self.site_id())
                            .bind(&harness)
                            .bind(&att_worker_inst)
                            .bind(&att_worker_id)
                            .bind(final_exp_ms)
                            .bind(now_ms)
                            .execute(&mut *tx)
                            .await?;
                        } else {
                            sqlx::query(
                                "UPDATE harness_worker_leases
                                 SET lease_expires_at = MAX(lease_expires_at, $3), updated_at = $4
                                 WHERE site_id = $1 AND LOWER(harness) = LOWER($2) AND worker_instance_id = $5",
                            )
                            .bind(self.site_id())
                            .bind(&harness)
                            .bind(final_exp_ms)
                            .bind(now_ms)
                            .bind(&att_worker_inst)
                            .execute(&mut *tx)
                            .await?;
                        }
                        (att_status.clone(), last_seq as u64, final_exp)
                    }
                    crate::federation::checkpoint_fsm::CheckpointDecision::Progress {
                        bound_session_id,
                        reacquire_lease,
                    } => {
                        first_frame_seq = self.store_frames_tx(&mut tx, attempt_id, &raw_frames).await?;
                        first_activity_seq = self.store_status_events_tx(&mut tx, attempt_id, &status_events).await?;
                        sse_raw_frames = raw_frames;
                        sse_events = status_events;
                        sqlx::query(
                            "UPDATE turn_attempts
                             SET status = 'running', lease_expires_at = $2,
                                 last_checkpoint_seq = $3, last_checkpoint_hash = $4, session_id = $5
                             WHERE id = $1",
                        )
                        .bind(attempt_id.hyphenated().to_string())
                        .bind(final_exp_ms)
                        .bind(checkpoint_seq as i64)
                        .bind(&req_hash)
                        .bind(&bound_session_id)
                        .execute(&mut *tx)
                        .await?;
                        if reacquire_lease {
                            sqlx::query(
                                "INSERT INTO harness_worker_leases (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
                                 VALUES ($1, $2, $3, $4, $5, $6)
                                 ON CONFLICT (site_id, harness) DO UPDATE SET
                                    worker_instance_id = excluded.worker_instance_id,
                                    worker_id = excluded.worker_id,
                                    lease_expires_at = MAX(harness_worker_leases.lease_expires_at, excluded.lease_expires_at),
                                    updated_at = excluded.updated_at",
                            )
                            .bind(self.site_id())
                            .bind(&harness)
                            .bind(&att_worker_inst)
                            .bind(&att_worker_id)
                            .bind(final_exp_ms)
                            .bind(now_ms)
                            .execute(&mut *tx)
                            .await?;
                        } else {
                            sqlx::query(
                                "UPDATE harness_worker_leases
                                 SET lease_expires_at = MAX(lease_expires_at, $3), updated_at = $4
                                 WHERE site_id = $1 AND LOWER(harness) = LOWER($2) AND worker_instance_id = $5",
                            )
                            .bind(self.site_id())
                            .bind(&harness)
                            .bind(final_exp_ms)
                            .bind(now_ms)
                            .bind(&att_worker_inst)
                            .execute(&mut *tx)
                            .await?;
                        }
                        sqlx::query(
                            "UPDATE turns SET status = 'running', updated_at = $2 WHERE id = $1",
                        )
                        .bind(turn_id.hyphenated().to_string())
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        if !is_ephemeral && !bound_session_id.is_empty() {
                            let b = HarnessBinding {
                                session_id: bound_session_id,
                                harness: harness.clone(),
                                worker_id: String::new(),
                                permission: snapshot.permission_auth.authorized_perm.clone(),
                            };
                            sqlx::query(
                                "UPDATE agents SET harness_binding_json = $2 WHERE site_id = $1 AND address = $3",
                            )
                            .bind(self.site_id())
                            .bind(to_json(&b)?)
                            .bind(&conv_addr_str)
                            .execute(&mut *tx)
                            .await?;
                        }
                        ("running".to_owned(), checkpoint_seq, final_exp)
                    }
                    other => {
                        return Err(FedError::Internal(anyhow::anyhow!(
                            "Unexpected FSM decision for running checkpoint: {other:?}"
                        )));
                    }
                }
            }
            CheckpointRequest::SessionLost {
                checkpoint_seq: _,
                lost_session_id: _,
                summary,
                ..
            } => {
                if cancel_requested {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'cancelled', agent_token_hash = NULL,
                             last_checkpoint_seq = 1, last_checkpoint_hash = $2, finished_at = $3
                         WHERE id = $1",
                    )
                    .bind(attempt_id.hyphenated().to_string())
                    .bind(&req_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'cancelled', finished_at = $2, updated_at = $2 WHERE id = $1",
                    )
                    .bind(turn_id.hyphenated().to_string())
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    ("cancelled".to_owned(), 1u64, lease_exp)
                } else {
                    sqlx::query(
                        "UPDATE turn_attempts SET status = 'session_lost', agent_token_hash = NULL,
                             last_checkpoint_seq = 1, last_checkpoint_hash = $2, finished_at = $3
                         WHERE id = $1",
                    )
                    .bind(attempt_id.hyphenated().to_string())
                    .bind(&req_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "UPDATE turns SET status = 'session_lost', outcome_summary = $2,
                             finished_at = $3, updated_at = $3 WHERE id = $1",
                    )
                    .bind(turn_id.hyphenated().to_string())
                    .bind(&summary)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;

                    let old_agent = sqlx::query(
                        "SELECT name, display_name, worker_address, harness, model,
                                reasoning_effort, harness_config, sandbox_mode, permission_policy_version,
                                creator_address, account_slot_id
                         FROM agents WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(&conv_addr_str)
                    .fetch_optional(&mut *tx)
                    .await?;
                    let Some(oa) = old_agent else {
                        return Err(FedError::conflict(
                            "Agent record missing for session_lost recovery",
                        ));
                    };
                    let oa_name: String = oa.try_get("name")?;
                    let oa_display: String = oa.try_get("display_name")?;
                    let oa_worker: String = oa.try_get("worker_address")?;
                    let oa_harness: String = oa.try_get("harness")?;
                    let oa_model: String = oa.try_get("model")?;
                    let oa_effort: String = oa.try_get("reasoning_effort")?;
                    let oa_harness_config: Option<String> = oa.try_get("harness_config")?;
                    let oa_sandbox: String = oa.try_get("sandbox_mode")?;
                    let oa_pver: i64 = oa.try_get("permission_policy_version")?;
                    let oa_creator: String = oa.try_get("creator_address")?;
                    let oa_slot: String = oa.try_get("account_slot_id")?;

                    sqlx::query(
                        "UPDATE agents SET archived = 1, retired = 1, archived_at = $3, updated_at = $3
                         WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(&conv_addr_str)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;

                    let new_agent_id = new_uuid_v4();
                    let new_addr = Address::with_id(&oa_name, &new_agent_id, self.site_id())
                        .map_err(FedError::Internal)?;
                    let empty_binding = HarnessBinding {
                        session_id: String::new(),
                        harness: oa_harness.clone(),
                        worker_id: String::new(),
                        permission: snapshot.permission_auth.authorized_perm.clone(),
                    };
                    sqlx::query(
                        "INSERT INTO agents (
                            address, site_id, agent_id, name, display_name, home_site, thread_id,
                            worker_address, harness, model, reasoning_effort, harness_config, sandbox_mode,
                            permission_policy_version, permission_updated_at, creator_address,
                            account_slot_id, harness_binding_json, context_cursor_seq,
                            context_consumed_seqs_json, context_cursor_revision,
                            archived, retired, created_at, updated_at
                         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, 0, '[]', 0, 0, 0, $19, $19)",
                    )
                    .bind(new_addr.as_canonical())
                    .bind(self.site_id())
                    .bind(new_agent_id.hyphenated().to_string())
                    .bind(&oa_name)
                    .bind(&oa_display)
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&oa_worker)
                    .bind(&oa_harness)
                    .bind(&oa_model)
                    .bind(&oa_effort)
                    .bind(oa_harness_config.as_deref())
                    .bind(&oa_sandbox)
                    .bind(oa_pver)
                    .bind(now_ms)
                    .bind(&oa_creator)
                    .bind(&oa_slot)
                    .bind(to_json(&empty_binding)?)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;

                    // Copy active standing resource_shares granted to old agent.
                    sqlx::query(
                        "INSERT OR IGNORE INTO resource_shares (
                            id, site_id, resource_address, grantor_address, grantee_address,
                            policy, expires_at, last_requested_at, request_count, created_at, updated_at
                         )
                         SELECT lower(hex(randomblob(16))), site_id, resource_address, grantor_address, $3,
                                policy, expires_at, last_requested_at, request_count, $4, $4
                         FROM resource_shares
                         WHERE site_id = $1 AND LOWER(grantee_address) = LOWER($2)",
                    )
                    .bind(self.site_id())
                    .bind(&conv_addr_str)
                    .bind(new_addr.as_canonical())
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;

                    if thread.home_site == self.site_id() {
                        let old_m = sqlx::query(
                            "SELECT role, trigger_policy, active FROM thread_memberships
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&target_mid)
                        .fetch_optional(&mut *tx)
                        .await?;
                        if let Some(om) = old_m
                            && om.try_get::<i64, _>("active")? != 0
                        {
                            let role_s: String = om.try_get("role")?;
                            let tpol: String = om.try_get("trigger_policy")?;
                            let new_mid = new_uuid_v4().to_string();
                            sqlx::query(
                                "UPDATE thread_memberships SET active = 0, updated_at = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&target_mid)
                            .bind(&now_str)
                            .execute(&mut *tx)
                            .await?;
                            sqlx::query(
                                "INSERT INTO thread_memberships (
                                    membership_id, site_id, home_site, thread_id, member_address,
                                    member_site, member_account_id, member_kind, role, trigger_policy,
                                    active, admitted_revision, created_at, updated_at
                                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'agent', $8, $9, 1, 0, $10, $10)",
                            )
                            .bind(&new_mid)
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(new_addr.as_canonical())
                            .bind(&new_addr.site)
                            .bind(new_agent_id.hyphenated().to_string())
                            .bind(&role_s)
                            .bind(&tpol)
                            .bind(&now_str)
                            .execute(&mut *tx)
                            .await?;

                            // Charge session_recovery_count ONLY to the affected wake (Finding 19).
                            sqlx::query(
                                "UPDATE thread_wakes
                                 SET target_membership_id = $5, target_address = $6,
                                     status = 'waiting', admitted_turn_id = NULL,
                                     session_recovery_count = session_recovery_count + 1, updated_at = $7
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&wake_id_str)
                            .bind(&new_mid)
                            .bind(new_addr.as_canonical())
                            .bind(now_ms)
                            .execute(&mut *tx)
                            .await?;

                            // Transfer other pending wakes WITHOUT incrementing recovery count.
                            sqlx::query(
                                "UPDATE thread_wakes
                                 SET target_membership_id = $5, target_address = $6, updated_at = $7
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                                   AND target_membership_id = $4 AND wake_id != $8
                                   AND status IN ('held', 'waiting')",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&target_mid)
                            .bind(&new_mid)
                            .bind(new_addr.as_canonical())
                            .bind(now_ms)
                            .bind(&wake_id_str)
                            .execute(&mut *tx)
                            .await?;

                            sqlx::query(
                                "UPDATE threads SET summary_agent = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND summary_agent = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&conv_addr_str)
                            .bind(new_addr.as_canonical())
                            .execute(&mut *tx)
                            .await?;

                            let ch = self
                                .append_home_revision_tx(
                                    &mut *tx,
                                    &thread,
                                    vec![
                                        RevisionEffect {
                                            collection: "memberships".into(),
                                            key: target_mid.clone(),
                                            value: Value::Null,
                                        },
                                        RevisionEffect {
                                            collection: "memberships".into(),
                                            key: new_mid.clone(),
                                            value: json!({
                                                "membership_id": new_mid,
                                                "member_address": new_addr.as_canonical(),
                                                "member_site": new_addr.site,
                                                "member_account_id": new_agent_id.hyphenated().to_string(),
                                                "member_kind": "agent",
                                                "role": role_s,
                                                "trigger_policy": tpol,
                                                "active": true,
                                                "admitted_revision": 0,
                                                "revoked_revision": null,
                                                "created_at": now_str,
                                                "updated_at": now_str,
                                            }),
                                        },
                                    ],
                                    &[],
                                )
                                .await?;
                            sqlx::query(
                                "UPDATE thread_memberships SET admitted_revision = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&new_mid)
                            .bind(ch.revision as i64)
                            .execute(&mut *tx)
                            .await?;
                            sqlx::query(
                                "UPDATE thread_memberships SET revoked_revision = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&target_mid)
                            .bind(ch.revision as i64)
                            .execute(&mut *tx)
                            .await?;
                            notify_outbox = true;
                            wake_to_admit = Some(thread.clone());
                        } else {
                            sqlx::query(
                                "UPDATE thread_wakes SET status = 'failed', final_summary = 'Membership revoked during session_lost recovery', updated_at = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&wake_id_str)
                            .bind(now_ms)
                            .execute(&mut *tx)
                            .await?;
                        }
                    } else {
                        // Remote executing site: persist pending_replacement_json and enqueue /threads/run (Finding 19).
                        let pending_rep = json!({
                            "old_address": conv_addr_str,
                            "old_membership_id": target_mid,
                            "replacement_address": new_addr.as_canonical(),
                        });
                        let run_seq: i64 = sqlx::query_scalar(
                            "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1,
                                 pending_replacement_json = $5, updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                             RETURNING last_run_seq",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&wake_id_str)
                        .bind(to_json(&pending_rep)?)
                        .bind(now_ms)
                        .fetch_one(&mut *tx)
                        .await?;
                        let op = ThreadOpPayload {
                            version: PROTOCOL_VERSION,
                            operation_id: new_uuid_v4(),
                            origin_site: self.site_id().to_owned(),
                            destination_site: thread.home_site.clone(),
                            thread: thread.clone(),
                            actor: None,
                            membership_id: Uuid::parse_str(&target_mid).ok(),
                            kind: "run".into(),
                            issued_at: now,
                            body: json!({
                                "wake_id": wake_id_str,
                                "run_seq": run_seq,
                                "final": false,
                                "status": "session_lost",
                                "summary": summary,
                                "replace_agent_request": {
                                    "replacement_address": new_addr.as_canonical(),
                                    "old_address": conv_addr_str,
                                }
                            }),
                        };
                        self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                        notify_outbox = true;
                    }
                    ("session_lost".to_owned(), 1u64, lease_exp)
                }
            }
            CheckpointRequest::Completed {
                checkpoint_seq,
                harness_binding,
                raw_frames,
                status_events,
                final_text,
                summary,
                ..
            }
            | CheckpointRequest::Failed {
                checkpoint_seq,
                harness_binding,
                raw_frames,
                status_events,
                final_text,
                summary,
                ..
            }
            | CheckpointRequest::Cancelled {
                checkpoint_seq,
                harness_binding,
                raw_frames,
                status_events,
                final_text,
                summary,
                ..
            } => {
                let (final_state, bound_sid, reacquire_lease) = match fsm_decision {
                    crate::federation::checkpoint_fsm::CheckpointDecision::Terminal {
                        final_state,
                        bound_session_id,
                        reacquire_lease,
                    } => (final_state, bound_session_id, reacquire_lease),
                    other => {
                        return Err(FedError::Internal(anyhow::anyhow!(
                            "Unexpected FSM decision for terminal checkpoint: {other:?}"
                        )));
                    }
                };
                if reacquire_lease {
                    let final_exp_ms = dt_to_ms(now + ChronoDuration::seconds(30)).max(lease_exp_ms);
                    sqlx::query(
                        "INSERT INTO harness_worker_leases (site_id, harness, worker_instance_id, worker_id, lease_expires_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $6)
                         ON CONFLICT (site_id, harness) DO UPDATE SET
                            worker_instance_id = excluded.worker_instance_id,
                            worker_id = excluded.worker_id,
                            lease_expires_at = MAX(harness_worker_leases.lease_expires_at, excluded.lease_expires_at),
                            updated_at = excluded.updated_at",
                    )
                    .bind(self.site_id())
                    .bind(&harness)
                    .bind(&att_worker_inst)
                    .bind(&att_worker_id)
                    .bind(final_exp_ms)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }

                first_frame_seq = self.store_frames_tx(&mut tx, attempt_id, &raw_frames).await?;
                first_activity_seq = self.store_status_events_tx(&mut tx, attempt_id, &status_events).await?;
                sse_raw_frames = raw_frames;
                sse_events = status_events;
                sqlx::query(
                    "UPDATE turn_attempts
                     SET status = $2, agent_token_hash = NULL, last_checkpoint_seq = $3,
                         last_checkpoint_hash = $4, session_id = CASE WHEN $5 != '' THEN $5 ELSE session_id END,
                         finished_at = $6
                     WHERE id = $1",
                )
                .bind(attempt_id.hyphenated().to_string())
                .bind(final_state)
                .bind(checkpoint_seq as i64)
                .bind(&req_hash)
                .bind(&bound_sid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turns SET status = $2, outcome_summary = $3, finished_at = $4, updated_at = $4
                     WHERE id = $1",
                )
                .bind(turn_id.hyphenated().to_string())
                .bind(final_state)
                .bind(&summary)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                if !is_ephemeral && !bound_sid.is_empty() {
                    let mut hb = harness_binding;
                    hb.session_id = bound_sid;
                    sqlx::query(
                        "UPDATE agents SET harness_binding_json = $2 WHERE site_id = $1 AND address = $3",
                    )
                    .bind(self.site_id())
                    .bind(to_json(&hb)?)
                    .bind(&conv_addr_str)
                    .execute(&mut *tx)
                    .await?;
                }

                let is_home = thread.home_site == self.site_id();
                let mut pub_status = "rejected";
                let mut produced_seq: Option<i64> = None;

                if final_state == "completed" && !is_ephemeral {
                    let trimmed = final_text.trim();
                    let silent = trimmed.is_empty() || trimmed == "[NO_REPLY]";
                    let published_text = if silent {
                        String::new()
                    } else {
                        final_text.clone()
                    };
                    let published_attachments: Vec<AttachmentManifest> = Vec::new();

                    if silent && published_attachments.is_empty() {
                        pub_status = "silent";
                        if !is_home {
                            // Always report silent success to home (Finding 19).
                            let run_seq: i64 = sqlx::query_scalar(
                                "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1, updated_at = $5
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                                 RETURNING last_run_seq",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&wake_id_str)
                            .bind(now_ms)
                            .fetch_one(&mut *tx)
                            .await?;
                            let op = ThreadOpPayload {
                                version: PROTOCOL_VERSION,
                                operation_id: new_uuid_v4(),
                                origin_site: self.site_id().to_owned(),
                                destination_site: thread.home_site.clone(),
                                thread: thread.clone(),
                                actor: None,
                                membership_id: Uuid::parse_str(&target_mid).ok(),
                                kind: "run".into(),
                                issued_at: now,
                                body: json!({
                                    "wake_id": wake_id_str,
                                    "run_seq": run_seq,
                                    "final": true,
                                    "status": "completed",
                                    "final_text": "",
                                    "summary": summary,
                                    "attachments": [],
                                }),
                            };
                            self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                            notify_outbox = true;
                        }
                    } else if is_home {
                        let author = Address::from_str(&conv_addr_str)?;
                        let trigger_seq = snapshot
                            .payload
                            .metadata
                            .get("post_seq")
                            .and_then(Value::as_i64);
                        let hop_depth: i64 = sqlx::query_scalar(
                            "SELECT hop_depth FROM thread_wakes
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&wake_id_str)
                        .fetch_optional(&mut *tx)
                        .await?
                        .unwrap_or(0);
                        match self
                            .commit_home_post_tx(
                                &mut *tx,
                                &thread,
                                &author,
                                trigger_seq,
                                &published_text,
                                &published_attachments,
                                Some(&wake_id_str),
                                (hop_depth + 1) as u32,
                                false,
                                None,
                                vec![],
                                false,
                                &[],
                            )
                            .await
                        {
                            Ok((pseq, _rev, _wakes)) => {
                                produced_seq = Some(pseq);
                                pub_status = "committed";
                                notify_outbox = true;
                            }
                            Err(_) => {
                                pub_status = "rejected";
                            }
                        }
                    } else {
                        pub_status = "pending";
                        let op_id = new_uuid_v4();
                        let run_seq: i64 = sqlx::query_scalar(
                            "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1, updated_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                             RETURNING last_run_seq",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&wake_id_str)
                        .bind(now_ms)
                        .fetch_one(&mut *tx)
                        .await?;
                        let op = ThreadOpPayload {
                            version: PROTOCOL_VERSION,
                            operation_id: op_id,
                            origin_site: self.site_id().to_owned(),
                            destination_site: thread.home_site.clone(),
                            thread: thread.clone(),
                            actor: None,
                            membership_id: Uuid::parse_str(&target_mid).ok(),
                            kind: "run".into(),
                            issued_at: now,
                            body: json!({
                                "wake_id": wake_id_str,
                                "run_seq": run_seq,
                                "final": true,
                                "status": "completed",
                                "final_text": published_text,
                                "summary": summary,
                                "attachments": [],
                            }),
                        };
                        self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                        notify_outbox = true;
                    }
                } else if !is_home && !is_ephemeral {
                    let run_seq: i64 = sqlx::query_scalar(
                        "UPDATE thread_wakes SET last_run_seq = last_run_seq + 1, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                         RETURNING last_run_seq",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wake_id_str)
                    .bind(now_ms)
                    .fetch_one(&mut *tx)
                    .await?;
                    let op = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: new_uuid_v4(),
                        origin_site: self.site_id().to_owned(),
                        destination_site: thread.home_site.clone(),
                        thread: thread.clone(),
                        actor: None,
                        membership_id: Uuid::parse_str(&target_mid).ok(),
                        kind: "run".into(),
                        issued_at: now,
                        body: json!({
                            "wake_id": wake_id_str,
                            "run_seq": run_seq,
                            "final": true,
                            "status": final_state,
                            "final_text": "",
                            "summary": summary,
                            "attachments": [],
                        }),
                    };
                    self.enqueue_peer_op_tx(&mut *tx, "/threads/run", op).await?;
                    notify_outbox = true;
                }

                sqlx::query(
                    "UPDATE thread_wakes
                     SET status = $5, final_publication_status = $6, final_post_seq = COALESCE($7, final_post_seq),
                         final_summary = $8, updated_at = $9
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id_str)
                .bind(final_state)
                .bind(pub_status)
                .bind(produced_seq)
                .bind(&summary)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "UPDATE thread_runs
                     SET status = $5, publication_status = $6, produced_post_seq = COALESCE($7, produced_post_seq),
                         summary = CASE WHEN $8 != '' THEN $8 ELSE summary END, finished_at = $9
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id_str)
                .bind(final_state)
                .bind(pub_status)
                .bind(produced_seq)
                .bind(&summary)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;

                if is_home {
                    let _ = self
                        .record_home_run_update_tx(&mut *tx, &thread, &wake_id_str)
                        .await;
                    notify_outbox = true;
                }

                // Ephemeral summary_refresh & fuse_draft conditional updates (Finding 22).
                if final_state == "completed" && is_ephemeral {
                    if wake_mode == "summary_refresh" && !final_text.trim().is_empty() {
                        let base_ts = snapshot
                            .payload
                            .metadata
                            .get("base_summary_updated_at")
                            .and_then(Value::as_str);
                        if is_home {
                            let updated = sqlx::query(
                                "UPDATE threads SET summary = $4, summary_author = $7, summary_updated_at = $5,
                                     summary_revision = current_revision, summary_post_seq = current_seq
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                                   AND (summary_updated_at IS $6 OR ($6 IS NULL AND summary_updated_at IS NULL))",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(final_text.trim())
                            .bind(&now_str)
                            .bind(base_ts)
                            .bind(&conv_addr_str)
                            .execute(&mut *tx)
                            .await?;
                            if updated.rows_affected() > 0 {
                                let meta_val = self
                                    .build_thread_meta_effect_value_tx(&mut *tx, &thread)
                                    .await?;
                                let _ = self
                                    .append_home_revision_tx(
                                        &mut *tx,
                                        &thread,
                                        vec![RevisionEffect {
                                            collection: "thread".into(),
                                            key: "meta".into(),
                                            value: meta_val,
                                        }],
                                        &[],
                                    )
                                    .await?;
                                notify_outbox = true;
                            }
                        } else {
                            remote_summary_submit = Some((
                                thread.clone(),
                                target_mid.clone(),
                                final_text.trim().to_owned(),
                                base_ts.map(ToOwned::to_owned),
                            ));
                        }
                    } else if wake_mode == "fuse_draft" {
                        if let (Some(draft_id), Some(draft_ver)) = (
                            snapshot.payload.metadata.get("draft_id").and_then(Value::as_str),
                            snapshot.payload.metadata.get("draft_version").and_then(Value::as_i64),
                        ) {
                            sqlx::query(
                                "UPDATE thread_fuse_drafts
                                 SET draft_markdown = $6, status = 'reviewing', updated_at = $7
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                                   AND id = $4 AND version = $5 AND status = 'drafting'",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(draft_id)
                            .bind(draft_ver)
                            .bind(final_text.trim())
                            .bind(&now_str)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                } else if is_ephemeral && wake_mode == "fuse_draft" && final_state != "completed" {
                    if let (Some(draft_id), Some(draft_ver)) = (
                        snapshot.payload.metadata.get("draft_id").and_then(Value::as_str),
                        snapshot.payload.metadata.get("draft_version").and_then(Value::as_i64),
                    ) {
                        sqlx::query(
                            "UPDATE thread_fuse_drafts
                             SET status = 'reviewing', error_message = $6, updated_at = $7
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND id = $4 AND version = $5 AND status = 'drafting'",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(draft_id)
                        .bind(draft_ver)
                        .bind(&summary)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                    }
                }

                wake_to_admit = Some(thread.clone());
                (final_state.to_owned(), checkpoint_seq, lease_exp)
            }
        };

        let steers = self
            .load_unacked_steers_tx(&mut *tx, attempt_id, acked_steer_seq)
            .await?;

        if let Some((tref, mid, new_summary, base_ts)) = remote_summary_submit {
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref,
                actor: Address::from_str(&conv_addr_str).ok(),
                membership_id: Uuid::parse_str(&mid).ok(),
                kind: "summary_update".into(),
                issued_at: now,
                body: json!({
                    "summary": new_summary,
                    "base_summary_updated_at": base_ts,
                }),
            };
            self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            notify_outbox = true;
        }

        // Worker updates can contain only the counters that changed. Preserve
        // earlier measurements and expose the same snapshot to live and reload views.
        let usage_snapshot = if let Some(usage) = sse_usage.filter(|u| !u.is_empty()) {
            let data: Option<String> = sqlx::query_scalar(
                "UPDATE thread_runs SET usage_json = json_patch(COALESCE(usage_json, '{}'), $5)
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                 RETURNING usage_json",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id_str)
            .bind(to_json(&usage)?)
            .fetch_optional(&mut *tx)
            .await?;
            data.as_deref().map(crate::federation::db::parse_json).transpose()?
        } else {
            None
        };
        tx.commit().await?;

        // Emit authorized Studio SSE notifications after commit so live views update without reload (R08).
        {
            let run_row = sqlx::query(
                "SELECT run_id, produced_post_seq, summary FROM thread_runs
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wake_id_str)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten();
            let local_tid: String = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| thread.thread_id.clone());
            let mut produced_post_seq_sse: Option<i64> = None;
            if let Some(rr) = run_row {
                let rid: String = rr.get(0);
                produced_post_seq_sse = rr.get(1);
                let db_summary: String = rr.get(2);
                let eff_summary = if !sse_summary.is_empty() {
                    sse_summary.as_str()
                } else {
                    db_summary.as_str()
                };
                let mut payload = json!({
                    "runId": rid,
                    "turnId": turn_id.hyphenated().to_string(),
                    "attemptId": attempt_id.hyphenated().to_string(),
                    "homeSite": thread.home_site,
                    "threadId": thread.thread_id,
                    "localThreadId": local_tid,
                    "status": resp_state,
                    "lastCheckpointSeq": resp_seq,
                });
                if !sse_events.is_empty() {
                    payload["activityDelta"] = json!(sse_events);
                    payload["firstActivitySeq"] = json!(first_activity_seq);
                }
                if resp_state == "running" {
                    payload["deliveryStage"] = json!("running");
                }
                if !eff_summary.is_empty() {
                    payload["summary"] = json!(eff_summary);
                }
                if let Some(seq) = produced_post_seq_sse {
                    payload["producedPostSeq"] = json!(seq);
                }
                let mut produced_seqs_sse: Vec<i64> = sqlx::query_scalar(
                    "SELECT seq FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND source_wake_id = $4
                     ORDER BY seq ASC",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wake_id_str)
                .fetch_all(self.db.pool())
                .await
                .unwrap_or_default();
                if let Some(seq) = produced_post_seq_sse
                    && !produced_seqs_sse.contains(&seq)
                {
                    produced_seqs_sse.push(seq);
                    produced_seqs_sse.sort_unstable();
                }
                if !produced_seqs_sse.is_empty() {
                    payload["producedPostSeqs"] = json!(produced_seqs_sse);
                }
                if let Some(u) = usage_snapshot.as_ref() {
                    payload["usage"] = json!(u);
                }
                self.publish_studio_event_with_audience(
                    "run_updated",
                    Some(&local_tid),
                    None,
                    &payload,
                    crate::federation::EventAudience::Thread(thread.clone()),
                );
                if !sse_raw_frames.is_empty() {
                    self.publish_studio_event_with_audience(
                        "run_frames",
                        Some(&local_tid),
                        None,
                        &json!({
                            "runId": rid,
                            "turnId": turn_id.hyphenated().to_string(),
                            "attemptId": attempt_id.hyphenated().to_string(),
                            "homeSite": thread.home_site,
                            "threadId": thread.thread_id,
                            "firstFrameSeq": first_frame_seq,
                            "lastFrameSeq": first_frame_seq + sse_raw_frames.len() as i64 - 1,
                            "rawFrames": sse_raw_frames,
                        }),
                        crate::federation::EventAudience::Thread(thread.clone()),
                    );
                }
            }
            if produced_post_seq_sse.is_some()
                && matches!(resp_state.as_str(), "completed" | "failed" | "cancelled")
            {
                self.publish_studio_event_with_audience(
                    "post_created",
                    Some(&local_tid),
                    None,
                    &json!({
                        "homeSite": thread.home_site,
                        "threadId": thread.thread_id,
                        "localThreadId": local_tid,
                        "seq": produced_post_seq_sse,
                    }),
                    crate::federation::EventAudience::Thread(thread.clone()),
                );
            }
        }

        for h in expired_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        if notify_outbox {
            self.notify_outbox();
        }
        if !resolved_steered_wakes.is_empty() {
            self.publish_steered_wake_events(&thread, &resolved_steered_wakes)
                .await;
        }
        if wake_to_admit.is_some() {
            self.notify_wake_admission();
        }
        if let Some(tref) = wake_to_admit {
            let _ = self.admit_waiting_wakes_for_thread(&tref).await;
        }
        self.refresh_deadline_timer();

        Ok(CheckpointResponse {
            attempt_id,
            turn_id,
            state: resp_state,
            last_checkpoint_seq: resp_seq,
            lease_expires_at: resp_exp,
            cancel_requested,
            cancel_reason,
            steers,
        })
    }

    pub(crate) async fn build_thread_meta_effect_value_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
    ) -> FedResult<Value> {
        let trow = sqlx::query(
            "SELECT iid, title, status, creator, labels_json, current_seq, current_revision,
                    summary_agent, summary_author, summary, summary_updated_at, summary_revision, summary_post_seq,
                    created_at, updated_at
             FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_one(&mut *tx)
        .await?;
        Ok(json!({
            "home_site": thread.home_site,
            "thread_id": thread.thread_id,
            "iid": trow.try_get::<i64, _>("iid")?,
            "title": trow.try_get::<String, _>("title")?,
            "status": trow.try_get::<String, _>("status")?,
            "creator": trow.try_get::<String, _>("creator")?,
            "labels": parse_json(&trow.try_get::<String, _>("labels_json")?)?,
            "current_seq": trow.try_get::<i64, _>("current_seq")?,
            "current_revision": trow.try_get::<i64, _>("current_revision")?,
            "summary_agent": trow.try_get::<Option<String>, _>("summary_agent")?,
            "summary_author": trow.try_get::<Option<String>, _>("summary_author")?,
            "summary": trow.try_get::<String, _>("summary")?,
            "summary_updated_at": trow.try_get::<Option<String>, _>("summary_updated_at")?,
            "summary_revision": trow.try_get::<i64, _>("summary_revision")?,
            "summary_post_seq": trow.try_get::<i64, _>("summary_post_seq")?,
            "created_at": trow.try_get::<String, _>("created_at")?,
            "updated_at": trow.try_get::<String, _>("updated_at")?,
        }))
    }

    async fn store_status_events_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        events: &[crate::federation::types::WorkerStatusEvent],
    ) -> FedResult<i64> {
        if events.is_empty() {
            return Ok(0);
        }
        let aid = attempt_id.hyphenated().to_string();
        let mut next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(activity_seq), 0) + 1 FROM run_activities WHERE attempt_id = $1",
        )
        .bind(&aid)
        .fetch_one(&mut *tx)
        .await?;
        let first_seq = next_seq;
        for ev in events {
            sqlx::query(
                "INSERT INTO run_activities (attempt_id, activity_seq, event_json)
                 VALUES ($1, $2, $3)",
            )
            .bind(&aid)
            .bind(next_seq)
            .bind(to_json(ev)?)
            .execute(&mut *tx)
            .await?;
            next_seq += 1;
        }
        Ok(first_seq)
    }

    async fn store_frames_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        frames: &[String],
    ) -> FedResult<i64> {
        if frames.is_empty() {
            return Ok(0);
        }
        let mut next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(frame_seq), 0) + 1 FROM turn_frames WHERE attempt_id = $1",
        )
        .bind(attempt_id.hyphenated().to_string())
        .fetch_one(&mut *tx)
        .await?;
        let now_ms = dt_to_ms(Utc::now());
        let first_seq = next_seq;
        for raw in frames {
            sqlx::query(
                "INSERT INTO turn_frames (attempt_id, frame_seq, raw_json, created_at)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(attempt_id.hyphenated().to_string())
            .bind(next_seq)
            .bind(raw)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            next_seq += 1;
        }
        Ok(first_seq)
    }

    async fn publish_steered_wake_events(&self, thread: &ThreadRef, wake_ids: &[String]) {
        let local_tid: String = sqlx::query_scalar(
            "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(self.db.pool())
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| thread.thread_id.clone());
        for wid in wake_ids {
            let run_id: Option<String> = sqlx::query_scalar(
                "SELECT run_id FROM thread_runs
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(wid)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten();
            if let Some(rid) = run_id {
                self.publish_studio_event_with_audience(
                    "run_updated",
                    Some(&local_tid),
                    None,
                    &json!({
                        "runId": rid,
                        "homeSite": thread.home_site,
                        "threadId": thread.thread_id,
                        "localThreadId": local_tid,
                        "status": "completed",
                        "publicationStatus": "silent",
                        "summary": "Delivered via mid-turn steer",
                    }),
                    crate::federation::EventAudience::Thread(thread.clone()),
                );
            }
        }
    }

    async fn load_unacked_steers_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt_id: Uuid,
        acked_steer_seq: u64,
    ) -> FedResult<Vec<TurnSteerDirective>> {
        let rows = sqlx::query(
            "SELECT steer_seq, id, post_seq, instruction, requested_by, created_at, input_snapshot_json
             FROM turn_steers
             WHERE attempt_id = $1 AND steer_seq > $2
             ORDER BY steer_seq ASC",
        )
        .bind(attempt_id.hyphenated().to_string())
        .bind(acked_steer_seq as i64)
        .fetch_all(&mut *tx)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let snap_raw: Option<String> = r.try_get("input_snapshot_json")?;
            let input_snapshot = snap_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<InputSnapshot>(s).ok());
            out.push(TurnSteerDirective {
                steer_seq: r.try_get::<i64, _>("steer_seq")? as u64,
                id: parse_uuid(&r.try_get::<String, _>("id")?)?,
                post_seq: r.try_get::<i64, _>("post_seq")? as u64,
                instruction: r.try_get("instruction")?,
                requested_by: r.try_get("requested_by")?,
                created_at: ms_to_dt(r.try_get("created_at")?),
                input_snapshot,
            });
        }
        Ok(out)
    }

    /// Resolve a live attempt bearer token for the `erza` bridge (Finding 8).
    pub async fn resolve_attempt_token(&self, bearer: &str) -> FedResult<AttemptTokenContext> {
        let token_hash = sha256_hex(bearer.trim().as_bytes());
        let now_ms = dt_to_ms(Utc::now());
        let row = sqlx::query(
            "SELECT a.id, a.turn_id, a.worker_id, a.worker_instance_id, a.harness,
                    a.lease_expires_at, a.status,
                    t.home_site, t.thread_id, t.wake_id, t.membership_id,
                    t.conversation_address, t.current_attempt_id, t.input_snapshot,
                    t.status AS turn_status, t.cancel_requested_at,
                    w.hop_depth,
                    hl.worker_instance_id AS lease_owner_inst,
                    hl.lease_expires_at AS harness_lease_exp,
                    ag.archived AS agent_archived, ag.retired AS agent_retired,
                    tm.active AS mem_active
             FROM turn_attempts a
             JOIN turns t ON t.id = a.turn_id
             JOIN thread_wakes w
               ON w.site_id = t.site_id AND w.home_site = t.home_site
              AND w.thread_id = t.thread_id AND w.wake_id = t.wake_id
             LEFT JOIN harness_worker_leases hl
               ON hl.site_id = a.site_id AND LOWER(hl.harness) = LOWER(a.harness)
             LEFT JOIN agents ag
               ON ag.site_id = t.site_id AND ag.address = t.conversation_address
             LEFT JOIN thread_memberships tm
               ON tm.site_id = t.site_id AND tm.home_site = t.home_site
              AND tm.thread_id = t.thread_id AND tm.membership_id = t.membership_id
             WHERE a.site_id = $1 AND a.agent_token_hash = $2",
        )
        .bind(self.site_id())
        .bind(&token_hash)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::Unauthorized("Invalid or expired attempt token".into()))?;

        let att_id_str: String = row.try_get("id")?;
        let cur_att_id: Option<String> = row.try_get("current_attempt_id")?;
        if cur_att_id.as_deref() != Some(&att_id_str) {
            return Err(FedError::Unauthorized("Attempt has been superseded".into()));
        }
        let status: String = row.try_get("status")?;
        let turn_status: String = row.try_get("turn_status")?;
        if !matches!(status.as_str(), "claimed" | "running")
            || !matches!(turn_status.as_str(), "claimed" | "running")
        {
            return Err(FedError::Unauthorized("Attempt is no longer active".into()));
        }
        if row.try_get::<Option<i64>, _>("cancel_requested_at")?.is_some() {
            return Err(FedError::Unauthorized("Turn has been cancelled".into()));
        }
        let exp_ms: i64 = row.try_get("lease_expires_at")?;
        if exp_ms <= now_ms {
            return Err(FedError::Unauthorized("Attempt lease expired".into()));
        }
        let att_inst: String = row.try_get("worker_instance_id")?;
        let lease_owner: Option<String> = row.try_get("lease_owner_inst")?;
        let harness_exp: Option<i64> = row.try_get("harness_lease_exp")?;
        if lease_owner.as_deref() != Some(&att_inst) || harness_exp.unwrap_or(0) <= now_ms {
            return Err(FedError::Unauthorized("Harness worker lease expired or superseded".into()));
        }
        let archived: Option<i64> = row.try_get("agent_archived")?;
        let retired: Option<i64> = row.try_get("agent_retired")?;
        if archived != Some(0) || retired != Some(0) {
            return Err(FedError::Unauthorized("Agent is archived or retired".into()));
        }
        let mem_active: Option<i64> = row.try_get("mem_active")?;
        let target_mid: String = row.try_get("membership_id")?;
        let snapshot: InputSnapshot =
            serde_json::from_str(&row.try_get::<String, _>("input_snapshot")?)
                .map_err(|e| FedError::Internal(e.into()))?;
        let wake_mode = snapshot
            .payload
            .metadata
            .get("wake_mode")
            .and_then(Value::as_str)
            .unwrap_or("thread_wake");
        if !(wake_mode == "summary_refresh" && target_mid == "summary") && mem_active != Some(1) {
            return Err(FedError::Unauthorized("Thread membership is inactive".into()));
        }

        let read_only = is_ephemeral_wake_mode(wake_mode)
            || snapshot.permission_auth.authorized_perm == PERM_READ_ONLY;
        let post_seq = snapshot
            .payload
            .metadata
            .get("post_seq")
            .and_then(Value::as_i64);

        Ok(AttemptTokenContext {
            attempt_id: parse_uuid(&att_id_str)?,
            turn_id: parse_uuid(&row.try_get::<String, _>("turn_id")?)?,
            conversation_address: Address::from_str(&row.try_get::<String, _>("conversation_address")?)?,
            membership_id: target_mid,
            thread: ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            },
            wake_id: parse_uuid(&row.try_get::<String, _>("wake_id")?)?,
            worker_id: row.try_get("worker_id")?,
            harness: row.try_get("harness")?,
            lease_expires_at: ms_to_dt(exp_ms),
            read_only,
            post_seq,
            hop_depth: row.try_get::<i64, _>("hop_depth")? as u32,
        })
    }

    pub async fn cancel_turn(
        &self,
        turn_id: Uuid,
        requested_by: &str,
        reason: Option<&str>,
    ) -> FedResult<CancelTurnResponse> {
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut tx = self.db.begin_write().await?;
        let (_, expired_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, ExpiryScope::All, now_ms)
            .await?;

        let row = sqlx::query(
            "SELECT home_site, thread_id, status, cancel_requested_at, wake_id
             FROM turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(turn_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn '{turn_id}' not found")))?;
        let hs: String = row.try_get("home_site")?;
        let tid: String = row.try_get("thread_id")?;
        let status: String = row.try_get("status")?;
        let existing_cancel: Option<i64> = row.try_get("cancel_requested_at")?;
        let wake_id: String = row.try_get("wake_id")?;

        if matches!(
            status.as_str(),
            "completed" | "failed" | "cancelled" | "session_lost" | "uncertain"
        ) {
            tx.commit().await?;
            for h in expired_harnesses {
                self.notify_turn_queued_for_harness(&h);
            }
            return Ok(CancelTurnResponse {
                turn_id,
                status,
                idempotent: true,
                cancel_requested_at: existing_cancel.map(ms_to_dt),
            });
        }

        let new_status = if matches!(status.as_str(), "queued" | "reconciling") {
            "cancelled"
        } else {
            &status
        };
        sqlx::query(
            "UPDATE turns
             SET status = $2, cancel_requested_at = COALESCE(cancel_requested_at, $3),
                 cancel_reason = COALESCE($4, cancel_reason),
                 cancel_requested_by = COALESCE(cancel_requested_by, $5),
                 finished_at = CASE WHEN $2 = 'cancelled' THEN $3 ELSE finished_at END,
                 updated_at = $3
             WHERE id = $1",
        )
        .bind(turn_id.hyphenated().to_string())
        .bind(new_status)
        .bind(now_ms)
        .bind(reason)
        .bind(requested_by)
        .execute(&mut *tx)
        .await?;

        if new_status == "cancelled" {
            sqlx::query(
                "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wake_id)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_runs SET status = 'cancelled', finished_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&hs)
            .bind(&tid)
            .bind(&wake_id)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        for h in expired_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        if new_status == "cancelled" {
            self.notify_wake_admission();
        }

        Ok(CancelTurnResponse {
            turn_id,
            status: new_status.to_owned(),
            idempotent: existing_cancel.is_some(),
            cancel_requested_at: Some(existing_cancel.map(ms_to_dt).unwrap_or(now)),
        })
    }

    pub async fn steer_turn(
        &self,
        turn_id: Uuid,
        requested_by: &str,
        req: SteerTurnRequest,
    ) -> FedResult<TurnSteerDirective> {
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut tx = self.db.begin_write().await?;
        let trow = sqlx::query(
            "SELECT current_attempt_id, home_site, thread_id, membership_id, status
             FROM turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(turn_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn '{turn_id}' not found")))?;
        let status: String = trow.try_get("status")?;
        if !matches!(status.as_str(), "claimed" | "running") {
            return Err(FedError::conflict(format!(
                "Cannot steer turn in status '{status}'"
            )));
        }
        let att_id_str = trow
            .try_get::<Option<String>, _>("current_attempt_id")?
            .ok_or_else(|| FedError::conflict("Turn has no active attempt"))?;
        let home_site: String = trow.try_get("home_site")?;
        let thread_id: String = trow.try_get("thread_id")?;
        let target_mid: String = trow.try_get("membership_id")?;

        let supports_steer: i64 = sqlx::query_scalar(
            "SELECT supports_steer FROM turn_attempts WHERE id = $1",
        )
        .bind(&att_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(0);
        if supports_steer == 0 {
            return Err(FedError::conflict(
                "Active worker attempt does not support mid-turn steering",
            ));
        }

        // Load exact text from committed post (or latest edit) in the same thread (`server-spec.md` §6.3).
        let post_body: String = sqlx::query_scalar(
            "SELECT COALESCE(
                 (SELECT e.body FROM thread_post_edits e
                  WHERE e.site_id = p.site_id AND e.home_site = p.home_site
                    AND e.thread_id = p.thread_id AND e.post_seq = p.seq
                  ORDER BY e.edit_seq DESC LIMIT 1),
                 p.body
             ) FROM thread_posts p
             WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3 AND p.seq = $4",
        )
        .bind(self.site_id())
        .bind(&home_site)
        .bind(&thread_id)
        .bind(req.post_seq as i64)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            FedError::BadRequest(format!(
                "Steer must reference an existing committed post #{}",
                req.post_seq
            ))
        })?;

        let dup: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2 LIMIT 1",
        )
        .bind(&att_id_str)
        .bind(req.post_seq as i64)
        .fetch_optional(&mut *tx)
        .await?;
        if dup.is_some() {
            return Err(FedError::conflict(format!(
                "Steer directive for post #{} already queued on attempt",
                req.post_seq
            )));
        }

        let steer_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(steer_seq), 0) + 1 FROM turn_steers WHERE attempt_id = $1",
        )
        .bind(&att_id_str)
        .fetch_one(&mut *tx)
        .await?;
        let id = new_uuid_v4();
        sqlx::query(
            "INSERT INTO turn_steers (id, site_id, turn_id, attempt_id, steer_seq, post_seq, instruction, requested_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id.hyphenated().to_string())
        .bind(self.site_id())
        .bind(turn_id.hyphenated().to_string())
        .bind(&att_id_str)
        .bind(steer_seq)
        .bind(req.post_seq as i64)
        .bind(&post_body)
        .bind(requested_by)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        // Suppress any ordinary waiting wake for the same (ThreadRef, post_seq, target_membership_id) (Finding 28).
        sqlx::query(
            "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Delivered via mid-turn steer', updated_at = $6
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND trigger_post_seq = $4 AND target_membership_id = $5
               AND wake_mode = 'thread_wake' AND status IN ('held', 'waiting')",
        )
        .bind(self.site_id())
        .bind(&home_site)
        .bind(&thread_id)
        .bind(req.post_seq as i64)
        .bind(&target_mid)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(TurnSteerDirective {
            steer_seq: steer_seq as u64,
            id,
            post_seq: req.post_seq,
            instruction: post_body,
            requested_by: requested_by.to_owned(),
            created_at: now,
            input_snapshot: None,
        })
    }

    pub async fn reconcile_turn(
        &self,
        turn_id: Uuid,
        req: ReconcileTurnRequest,
    ) -> FedResult<ReconcileTurnResponse> {
        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        let (_, expired_harnesses) = self
            .materialize_due_expirations_tx(&mut *tx, ExpiryScope::All, now_ms)
            .await?;

        let trow = sqlx::query(
            "SELECT home_site, thread_id, status, current_attempt_id, wake_id
             FROM turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(turn_id.hyphenated().to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn '{turn_id}' not found")))?;
        let hs: String = trow.try_get("home_site")?;
        let tid: String = trow.try_get("thread_id")?;
        let status: String = trow.try_get("status")?;
        if status != "reconciling" {
            return Err(FedError::conflict(format!(
                "Turn '{turn_id}' is in status '{status}', not 'reconciling'"
            )));
        }
        let outcome = req.outcome.as_str();
        sqlx::query(
            "UPDATE turns SET status = $2, outcome_summary = COALESCE($3, outcome_summary),
                 finished_at = $4, updated_at = $4
             WHERE id = $1",
        )
        .bind(turn_id.hyphenated().to_string())
        .bind(outcome)
        .bind(req.summary.as_deref())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        if let Some(att_id) = trow.try_get::<Option<String>, _>("current_attempt_id")? {
            sqlx::query(
                "UPDATE turn_attempts SET status = $2, agent_token_hash = NULL, finished_at = $3
                 WHERE id = $1",
            )
            .bind(&att_id)
            .bind(outcome)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }
        let wake_id: String = trow.try_get("wake_id")?;
        sqlx::query(
            "UPDATE thread_runs
             SET status = $5,
                 summary = CASE WHEN COALESCE($7, '') != '' THEN $7 ELSE summary END,
                 finished_at = $6
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
        )
        .bind(self.site_id())
        .bind(&hs)
        .bind(&tid)
        .bind(&wake_id)
        .bind(outcome)
        .bind(now_iso())
        .bind(req.summary.as_deref())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        for h in expired_harnesses {
            self.notify_turn_queued_for_harness(&h);
        }
        self.notify_wake_admission();

        Ok(ReconcileTurnResponse {
            turn_id,
            status: outcome.to_owned(),
        })
    }

    pub async fn get_turn_frames(&self, turn_id: Uuid, after_seq: u64) -> FedResult<TurnFramesResponse> {
        self.get_attempt_frames(turn_id, None, after_seq).await
    }

    pub(super) async fn get_attempt_frames(
        &self,
        turn_id: Uuid,
        attempt_id: Option<Uuid>,
        after_seq: u64,
    ) -> FedResult<TurnFramesResponse> {
        let att_id: Option<String> = sqlx::query_scalar(
            "SELECT a.id FROM turns t JOIN turn_attempts a
               ON a.site_id = t.site_id AND a.turn_id = t.id
              AND a.id = COALESCE($3, t.current_attempt_id)
             WHERE t.site_id = $1 AND t.id = $2",
        )
        .bind(self.site_id())
        .bind(turn_id.to_string())
        .bind(attempt_id.map(|id| id.to_string()))
        .fetch_optional(self.db.pool())
        .await?;
        if attempt_id.is_some() && att_id.is_none() {
            return Err(FedError::NotFound("Attempt not found for this turn".into()));
        }
        let Some(att_id_str) = att_id else {
            return Ok(TurnFramesResponse {
                turn_id,
                attempt_id: None,
                last_frame_seq: 0,
                frames: Vec::new(),
            });
        };
        let rows = sqlx::query(
            "SELECT frame_seq, raw_json, created_at FROM turn_frames
             WHERE attempt_id = $1 AND frame_seq > $2
             ORDER BY frame_seq ASC",
        )
        .bind(&att_id_str)
        .bind(i64::try_from(after_seq).unwrap_or(i64::MAX))
        .fetch_all(self.db.pool())
        .await?;
        let mut last = if rows.is_empty() {
            sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE(MAX(frame_seq), 0) FROM turn_frames WHERE attempt_id = $1",
            )
            .bind(&att_id_str)
            .fetch_one(self.db.pool())
            .await? as u64
        } else {
            0
        };
        let mut frames = Vec::with_capacity(rows.len());
        for r in rows {
            let fseq = r.try_get::<i64, _>("frame_seq")? as u64;
            last = fseq;
            frames.push(TurnFrameDto {
                frame_seq: fseq,
                raw_json: r.try_get("raw_json")?,
                created_at: Some(ms_to_dt(r.try_get("created_at")?).to_rfc3339()),
            });
        }
        Ok(TurnFramesResponse {
            turn_id,
            attempt_id: Uuid::parse_str(&att_id_str).ok(),
            last_frame_seq: last,
            frames,
        })
    }

    pub async fn get_turn_activities(&self, turn_id: Uuid) -> FedResult<Vec<Value>> {
        let att_id: Option<String> = sqlx::query_scalar(
            "SELECT current_attempt_id FROM turns WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(turn_id.hyphenated().to_string())
        .fetch_optional(self.db.pool())
        .await?
        .flatten();
        let Some(att_id_str) = att_id else {
            return Ok(Vec::new());
        };
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT event_json FROM run_activities WHERE attempt_id = $1 ORDER BY activity_seq ASC",
        )
        .bind(&att_id_str)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
            .collect())
    }
}
