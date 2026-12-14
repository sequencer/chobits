//! Worker execution contract, fenced leases, reconciliation, turn-bound steering,
//! portable canonical history, and atomic outcome publication (`docs/harness-design.md` Section 5).

use crate::federation::FederationEngine;
use crate::federation::db::{ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::mail::{
    PeerInboxPayload, inline_uploads_within_threshold, store_attachments_tx,
};
use crate::federation::types::{
    Actor, Address, AttachmentManifest, AttachmentUpload, CorrespondentKind, ENVELOPE_VERSION,
    Envelope, FedError, FedResult, MessageKind, Payload, TurnOutcome,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, SqliteExecutor};
use std::collections::BTreeSet;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimTurnRequest {
    pub worker_id: String,
    pub harness: String,
    #[serde(default)]
    pub supports_steer: bool,
    #[serde(default = "default_lease_seconds")]
    pub lease_seconds: i64,
    /// Optional conversation filter (e.g. worker scoped to a specific conversation).
    #[serde(default)]
    pub conversation_address: Option<Address>,
    /// Optional long-poll duration in milliseconds (0 / None = immediate return; capped at 25_000).
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

fn default_lease_seconds() -> i64 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalMessage {
    pub seq: i64,
    pub id: Uuid,
    pub turn_id: Option<Uuid>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub content: String,
    #[serde(default)]
    pub artifacts: Vec<AttachmentManifest>,
    pub created_at: DateTime<Utc>,
}

fn default_turn_kind() -> String {
    "normal".into()
}

/// Durable compaction checkpoint committed to `fed_compactions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionRecord {
    pub seq: i64,
    pub id: Uuid,
    pub through_seq: i64,
    pub summary: String,
    pub trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_worker_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompactConversationRequest {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub through_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactConversationResponse {
    pub conversation_address: Address,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimedTurn {
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub conversation_address: Address,
    pub origin_site: String,
    pub origin_message_id: String,
    #[serde(default = "default_turn_kind")]
    pub turn_kind: String,
    pub input_snapshot: Value,
    pub canonical_history: Vec<CanonicalMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_compaction: Option<CompactionRecord>,
    pub harness_binding: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_harness: Option<String>,
    pub lease_expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchAck {
    pub attempt_id: Uuid,
    pub turn_id: Uuid,
    pub dispatched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewLeaseRequest {
    #[serde(default = "default_lease_seconds")]
    pub lease_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnSteerDirective {
    pub id: Uuid,
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub instruction: String,
    pub requested_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewLeaseResponse {
    pub attempt_id: Uuid,
    pub lease_expires_at: DateTime<Utc>,
    pub cancel_requested: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    pub steers: Vec<TurnSteerDirective>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRequest {
    pub kind: String,
    pub payload: Value,
    #[serde(default)]
    pub harness_binding: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointResponse {
    pub seq: i64,
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishTurnRequest {
    pub outcome: TurnOutcome,
    pub final_text: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub harness_binding: Option<Value>,
    /// True when the native harness also compacted its active thread/session (`encrypted_content`
    /// or native Meka summary) and `harness_binding` still corresponds to `latest_compaction`.
    #[serde(default)]
    pub native_compacted: bool,
    /// Only declared artifacts are attached to the published terminal Result.
    #[serde(default)]
    pub declared_artifacts: Vec<AttachmentUpload>,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishTurnResponse {
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub outcome: TurnOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_message_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_admitted_turn_id: Option<Uuid>,
    pub idempotent_replay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileTurnRequest {
    pub outcome: TurnOutcome,
    pub final_text: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub declared_artifacts: Vec<AttachmentUpload>,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerTurnRequest {
    pub instruction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelTurnRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnEventRecord {
    pub seq: i64,
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationSnapshot {
    pub conversation_address: Address,
    pub watermark: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_turn_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_compaction: Option<CompactionRecord>,
    pub canonical_history: Vec<CanonicalMessage>,
    pub events: Vec<TurnEventRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseSweepSummary {
    pub requeued_before_dispatch: u64,
    pub moved_to_reconciling: u64,
}

struct CommittedOutcome {
    final_message_id: Option<Uuid>,
    result_message_id: Option<String>,
    compaction_id: Option<Uuid>,
    next_admitted_turn_id: Option<Uuid>,
    woke_other_turn: bool,
    remote_enqueued: bool,
    finish_seq: i64,
    compaction_event: Option<(i64, Value)>,
}

impl FederationEngine {
    /// Long-polling wrapper around [`Self::claim_turn`]. When `req.wait_ms` is non-zero,
    /// waits up to `min(wait_ms, 25_000)` ms for a turn to be queued and returns immediately upon
    /// wakeup instead of polling at a fixed interval.
    pub async fn claim_turn_wait(&self, req: ClaimTurnRequest) -> FedResult<Option<ClaimedTurn>> {
        let wait_ms = req.wait_ms.unwrap_or(0).min(25_000);
        if wait_ms == 0 {
            return self.claim_turn(req).await;
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            let notified = self.turn_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(turn) = self.claim_turn(req.clone()).await? {
                return Ok(Some(turn));
            }
            tokio::select! {
                _ = &mut notified => continue,
                _ = tokio::time::sleep_until(deadline) => return Ok(None),
            }
        }
    }

    /// Claim one eligible queued turn in a short immediate SQLite write transaction.
    ///
    /// - Requeues expired pre-dispatch leases first so stalled claims recover promptly.
    /// - Creates a fresh `attempt_id` and database-time lease (`now + lease_seconds`).
    /// - Returns the pinned `input_snapshot` and portable `canonical_history`.
    pub async fn claim_turn(&self, req: ClaimTurnRequest) -> FedResult<Option<ClaimedTurn>> {
        if req.worker_id.trim().is_empty() || req.harness.trim().is_empty() {
            return Err(FedError::BadRequest(
                "worker_id and harness must be non-empty".into(),
            ));
        }
        let lease_ms = req.lease_seconds.clamp(1, 3600) * 1000;
        let mut tx = self.db.begin_write().await?;

        // Sweep expired leases before claiming.
        Self::sweep_expired_leases_tx(&mut *tx, self.site_id()).await?;

        // Claim the oldest queued turn whose explicit harness (or conversation's pinned
        // `last_harness` when `payload.harness` is omitted) matches this worker.
        let conv_filter = req
            .conversation_address
            .as_ref()
            .map(Address::as_canonical);
        let turn_row = sqlx::query(
            "SELECT t.id, t.conversation_address, t.origin_site, t.origin_message_id,
                    t.input_snapshot, t.turn_kind, c.harness_binding, c.last_harness
             FROM fed_turns t
             JOIN fed_correspondents c
               ON c.site_id = t.site_id AND c.address = t.conversation_address
             WHERE t.site_id = $1
               AND t.status = 'queued'
               AND ($2 IS NULL OR t.conversation_address = $2)
               AND (
                   CASE
                       WHEN json_extract(t.input_snapshot, '$.payload.harness') IS NOT NULL
                           THEN json_extract(t.input_snapshot, '$.payload.harness') = $3
                       WHEN c.last_harness IS NOT NULL
                           THEN c.last_harness = $3
                       ELSE 1
                   END
               )
             ORDER BY t.created_at ASC
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&conv_filter)
        .bind(&req.harness)
        .fetch_optional(&mut *tx)
        .await?;

        let Some(turn_row) = turn_row else {
            tx.commit().await?;
            return Ok(None);
        };

        let turn_id_str: String = turn_row.get(0);
        let turn_id = parse_uuid(&turn_id_str)?;
        let conv_str: String = turn_row.get(1);
        let origin_site: String = turn_row.get(2);
        let origin_message_id: String = turn_row.get(3);
        let input_snapshot = parse_json(turn_row.get::<&str, _>(4))?;
        let turn_kind: String = turn_row.get(5);
        let harness_binding = parse_json(turn_row.get::<&str, _>(6))?;
        let last_harness: Option<String> = turn_row.get(7);

        let attempt_id = Uuid::new_v4();
        let attempt_id_str = attempt_id.to_string();
        let lease_expires_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_turn_attempts
                (id, turn_id, site_id, worker_id, harness, supports_steer,
                 lease_expires_at, status)
             VALUES ($1, $2, $3, $4, $5, $6,
                     CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER) + $7, 'claimed')
             RETURNING lease_expires_at",
        )
        .bind(&attempt_id_str)
        .bind(&turn_id_str)
        .bind(self.site_id())
        .bind(&req.worker_id)
        .bind(&req.harness)
        .bind(req.supports_steer)
        .bind(lease_ms)
        .fetch_one(&mut *tx)
        .await?;
        let lease_expires_at = ms_to_dt(lease_expires_ms);

        sqlx::query(
            "UPDATE fed_turns
             SET status = 'claimed', current_attempt_id = $2,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(&attempt_id_str)
        .execute(&mut *tx)
        .await?;

        let latest_compaction =
            Self::fetch_latest_compaction_q(&mut *tx, self.site_id(), &conv_str).await?;

        let hist_rows = sqlx::query(
            "SELECT seq, id, turn_id, role, harness, content, artifacts, created_at
             FROM fed_canonical_history
             WHERE site_id = $1 AND conversation_address = $2
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_all(&mut *tx)
        .await?;

        let mut canonical_history = Vec::with_capacity(hist_rows.len());
        for row in hist_rows {
            let atts_val = parse_json(row.get::<&str, _>(6))?;
            let artifacts: Vec<AttachmentManifest> =
                serde_json::from_value(atts_val).unwrap_or_default();
            canonical_history.push(CanonicalMessage {
                seq: row.get(0),
                id: parse_uuid(row.get::<&str, _>(1))?,
                turn_id: row
                    .get::<Option<String>, _>(2)
                    .as_deref()
                    .map(parse_uuid)
                    .transpose()?,
                role: row.get(3),
                harness: row.get(4),
                content: row.get(5),
                artifacts,
                created_at: ms_to_dt(row.get(7)),
            });
        }

        tx.commit().await?;
        Ok(Some(ClaimedTurn {
            turn_id,
            attempt_id,
            conversation_address: Address::from_str(&conv_str)?,
            origin_site,
            origin_message_id,
            turn_kind,
            input_snapshot,
            canonical_history,
            latest_compaction,
            harness_binding,
            last_harness,
            lease_expires_at,
        }))
    }

    /// Record pre-invocation dispatch marker BEFORE calling the native harness!
    ///
    /// Section 5: "Before invoking the harness, record that dispatch may occur. If a lease expires
    /// before that point, requeue; afterwards, reconcile against the original execution."
    pub async fn mark_dispatched(&self, attempt_id: Uuid) -> FedResult<DispatchAck> {
        let attempt_id_str = attempt_id.to_string();
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT a.turn_id, a.status, a.dispatched_at,
                    a.lease_expires_at <= CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER),
                    t.current_attempt_id
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

        let turn_id_str: String = row.get(0);
        let turn_id = parse_uuid(&turn_id_str)?;
        let attempt_status: String = row.get(1);
        let already_dispatched = row.get::<Option<i64>, _>(2).map(ms_to_dt);
        let lease_expired: bool = row.get::<i64, _>(3) != 0;
        let current_attempt_id = row
            .get::<Option<String>, _>(4)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;

        if current_attempt_id != Some(attempt_id) {
            return Err(FedError::conflict(
                "Attempt is fenced: no longer the active attempt for this turn",
            ));
        }
        if let Some(ts) = already_dispatched {
            tx.commit().await?;
            return Ok(DispatchAck {
                attempt_id,
                turn_id,
                dispatched_at: ts,
            });
        }
        if lease_expired || attempt_status != "claimed" {
            return Err(FedError::conflict(
                "Lease expired before dispatch; attempt fenced and cannot invoke harness",
            ));
        }

        let dispatched_ms: i64 = sqlx::query_scalar(
            "UPDATE fed_turn_attempts
             SET dispatched_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER),
                 status = 'dispatched'
             WHERE id = $1
             RETURNING dispatched_at",
        )
        .bind(&attempt_id_str)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE fed_turns
             SET status = 'running',
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(DispatchAck {
            attempt_id,
            turn_id,
            dispatched_at: ms_to_dt(dispatched_ms),
        })
    }

    /// Renew an attempt's database-time lease and fetch pending cancellation / turn-bound steers.
    pub async fn renew_lease(
        &self,
        attempt_id: Uuid,
        req: RenewLeaseRequest,
    ) -> FedResult<RenewLeaseResponse> {
        let lease_ms = req.lease_seconds.clamp(1, 3600) * 1000;
        let attempt_id_str = attempt_id.to_string();
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT a.turn_id, a.status,
                    a.lease_expires_at <= CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER),
                    t.current_attempt_id, t.cancel_requested_at IS NOT NULL, t.cancel_reason
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

        let turn_id_str: String = row.get(0);
        let _turn_id = parse_uuid(&turn_id_str)?;
        let status: String = row.get(1);
        let expired = row.get::<i64, _>(2) != 0;
        let current_attempt = row
            .get::<Option<String>, _>(3)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let cancel_requested = row.get::<i64, _>(4) != 0;
        let cancel_reason: Option<String> = row.get(5);

        if current_attempt != Some(attempt_id)
            || !matches!(status.as_str(), "claimed" | "dispatched")
            || expired
        {
            return Err(FedError::conflict(
                "Attempt lease is expired or fenced by a newer attempt",
            ));
        }

        let lease_expires_ms: i64 = sqlx::query_scalar(
            "UPDATE fed_turn_attempts
             SET lease_expires_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER) + $2
             WHERE id = $1
             RETURNING lease_expires_at",
        )
        .bind(&attempt_id_str)
        .bind(lease_ms)
        .fetch_one(&mut *tx)
        .await?;

        // Fetch and mark delivered any pending turn-bound steers for THIS exact (turn_id, attempt_id).
        let steer_rows = sqlx::query(
            "UPDATE fed_turn_steers
             SET delivered_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND turn_id = $2 AND attempt_id = $3 AND delivered_at IS NULL
             RETURNING id, turn_id, attempt_id, instruction, requested_by, created_at",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .bind(&attempt_id_str)
        .fetch_all(&mut *tx)
        .await?;

        let mut steers = Vec::with_capacity(steer_rows.len());
        for r in steer_rows {
            steers.push(TurnSteerDirective {
                id: parse_uuid(r.get::<&str, _>(0))?,
                turn_id: parse_uuid(r.get::<&str, _>(1))?,
                attempt_id: parse_uuid(r.get::<&str, _>(2))?,
                instruction: r.get(3),
                requested_by: r.get(4),
                created_at: ms_to_dt(r.get(5)),
            });
        }

        tx.commit().await?;
        Ok(RenewLeaseResponse {
            attempt_id,
            lease_expires_at: ms_to_dt(lease_expires_ms),
            cancel_requested,
            cancel_reason,
            steers,
        })
    }

    /// Append a fenced durable checkpoint event (with monotonic watermark) and optional harness binding.
    pub async fn checkpoint(
        &self,
        attempt_id: Uuid,
        req: CheckpointRequest,
    ) -> FedResult<CheckpointResponse> {
        let attempt_id_str = attempt_id.to_string();
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT a.turn_id, a.status, t.current_attempt_id, t.conversation_address
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

        let turn_id_str: String = row.get(0);
        let turn_id = parse_uuid(&turn_id_str)?;
        let status: String = row.get(1);
        let current_attempt = row
            .get::<Option<String>, _>(2)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let conv_addr: String = row.get(3);

        if current_attempt != Some(attempt_id)
            || !matches!(status.as_str(), "claimed" | "dispatched")
        {
            return Err(FedError::conflict(
                "Attempt is fenced; checkpoint rejected",
            ));
        }

        let payload_str = to_json(&req.payload)?;
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO fed_turn_events
                (site_id, conversation_address, turn_id, attempt_id, kind, payload)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING seq",
        )
        .bind(self.site_id())
        .bind(&conv_addr)
        .bind(&turn_id_str)
        .bind(&attempt_id_str)
        .bind(&req.kind)
        .bind(&payload_str)
        .fetch_one(&mut *tx)
        .await?;

        if let Some(binding) = &req.harness_binding {
            let binding_str = to_json(binding)?;
            sqlx::query("UPDATE fed_turn_attempts SET binding_snapshot = $2 WHERE id = $1")
                .bind(&attempt_id_str)
                .bind(&binding_str)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE fed_correspondents
                 SET harness_binding = json_patch(harness_binding, $3),
                     updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&conv_addr)
            .bind(&binding_str)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        self.publish_live_event(&conv_addr, seq, turn_id, &req.kind, &req.payload);
        Ok(CheckpointResponse {
            seq,
            turn_id,
            attempt_id,
        })
    }

    /// Finish a turn and atomically publish ONE terminal Result outcome.
    ///
    /// Section 5:
    /// - Fenced to `current_attempt_id == attempt_id`.
    /// - An identical finish retry returns the committed outcome (idempotent!).
    /// - Commits final canonical content, outcome, and terminal `Result` outbox/local deliveries
    ///   in the SAME SQLite transaction.
    /// - Uses Reply All rules (and omits parent service address when child replies for a service).
    /// - Only declared artifacts are attached.
    /// - On the local Studio path (local human sender), references the final canonical message
    ///   already displayed rather than duplicating the answer.
    /// - Invokes `try_admit_next` for the conversation so waiting requests advance.
    pub async fn finish_turn(
        &self,
        attempt_id: Uuid,
        mut req: FinishTurnRequest,
    ) -> FedResult<FinishTurnResponse> {
        let attempt_id_str = attempt_id.to_string();
        if req.outcome == TurnOutcome::Completed
            && req
                .final_text
                .contains(crate::federation::blobs::MISAKA_FILE_PREFIX)
        {
            if let Some(meta) = sqlx::query(
                "SELECT t.current_attempt_id, t.status, t.conversation_address, t.turn_kind, t.input_snapshot
                 FROM fed_turn_attempts a
                 JOIN fed_turns t ON t.id = a.turn_id
                 WHERE a.site_id = $1 AND a.id = $2",
            )
            .bind(self.site_id())
            .bind(&attempt_id_str)
            .fetch_optional(self.db.pool())
            .await?
            {
                let cur_attempt: Option<String> = meta.get(0);
                let cur_status: String = meta.get(1);
                let conv_addr: String = meta.get(2);
                let kind: String = meta.get(3);
                let input_snapshot: String = meta.get(4);
                let ws_key = Self::workspace_key_for_input_snapshot(&input_snapshot, &conv_addr);
                let terminal = matches!(
                    cur_status.as_str(),
                    "completed" | "failed" | "cancelled" | "uncertain"
                );
                if cur_attempt.as_deref() == Some(attempt_id_str.as_str())
                    && !terminal
                    && kind == "normal"
                {
                    let (rewritten, imported) = self
                        .rewrite_outbound_file_refs(&ws_key, &req.final_text)
                        .await?;
                    req.final_text = rewritten;
                    for m in imported {
                        if !req.attachment_refs.iter().any(|existing| existing.sha256 == m.sha256) {
                            req.attachment_refs.push(m);
                        }
                    }
                }
            }
        }

        let (manifests, _verified_atts) = self
            .prepare_attachments(&req.declared_artifacts, &req.attachment_refs)
            .await?;
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT a.turn_id, a.status, a.harness, a.worker_id,
                    t.current_attempt_id, t.status, t.conversation_address,
                    t.origin_site, t.origin_message_id, t.turn_kind,
                    t.request_id, t.input_snapshot, t.final_message_id, t.result_message_id
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1 AND a.id = $2",
        )
        .bind(self.site_id())
        .bind(&attempt_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Attempt {attempt_id} not found")))?;

        let turn_id_str: String = row.get(0);
        let turn_id = parse_uuid(&turn_id_str)?;
        let attempt_status: String = row.get(1);
        let harness: String = row.get(2);
        let attempt_worker_id: String = row.get(3);
        let current_attempt = row
            .get::<Option<String>, _>(4)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let turn_status: String = row.get(5);
        let conv_addr_str: String = row.get(6);
        let origin_site: String = row.get(7);
        let origin_message_id: String = row.get(8);
        let turn_kind: String = row.get(9);
        let request_id = row
            .get::<Option<String>, _>(10)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let input_snapshot = parse_json(row.get::<&str, _>(11))?;
        let existing_final_msg = row
            .get::<Option<String>, _>(12)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let existing_result_msg: Option<String> = row.get(13);

        if current_attempt != Some(attempt_id) {
            return Err(FedError::conflict(
                "Attempt is fenced: no longer the active attempt for this turn",
            ));
        }

        // Idempotent finish retry: if THIS attempt already committed a terminal outcome, return it!
        if matches!(
            turn_status.as_str(),
            "completed" | "failed" | "cancelled" | "uncertain"
        ) {
            let committed_outcome = TurnOutcome::from_str(&turn_status)?;
            if committed_outcome != req.outcome {
                return Err(FedError::conflict(format!(
                    "Turn already finished with outcome '{turn_status}', cannot finish with '{}'",
                    req.outcome.as_str()
                )));
            }
            let existing_compaction_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM fed_compactions WHERE site_id = $1 AND turn_id = $2 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&turn_id_str)
            .fetch_optional(&mut *tx)
            .await?
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
            tx.commit().await?;
            return Ok(FinishTurnResponse {
                turn_id,
                attempt_id,
                outcome: committed_outcome,
                final_message_id: existing_final_msg,
                result_message_id: existing_result_msg,
                compaction_id: existing_compaction_id,
                next_admitted_turn_id: None,
                idempotent_replay: true,
            });
        }

        if !matches!(
            attempt_status.as_str(),
            "claimed" | "dispatched" | "expired_reconciling"
        ) {
            return Err(FedError::conflict(format!(
                "Attempt in status '{attempt_status}' cannot finish turn"
            )));
        }

        let committed = self
            .commit_terminal_outcome_tx(
                &mut *tx,
                turn_id,
                Some(attempt_id),
                Some(attempt_worker_id.as_str()),
                &conv_addr_str,
                &origin_site,
                &origin_message_id,
                &turn_kind,
                request_id,
                &input_snapshot,
                &harness,
                req.outcome,
                &req.final_text,
                req.summary.as_deref(),
                req.harness_binding.as_ref(),
                req.native_compacted,
                &manifests,
                &req.declared_artifacts,
            )
            .await?;

        tx.commit().await?;
        if committed.remote_enqueued {
            self.notify_outbox();
        }
        if committed.next_admitted_turn_id.is_some() || committed.woke_other_turn {
            self.notify_turn_queued();
        }
        if let Some((comp_seq, comp_payload)) = committed.compaction_event {
            self.publish_live_event(
                &conv_addr_str,
                comp_seq,
                turn_id,
                "context_compacted",
                &comp_payload,
            );
        }
        self.publish_live_event(
            &conv_addr_str,
            committed.finish_seq,
            turn_id,
            "turn_finished",
            &json!({
                "turn_id": turn_id,
                "outcome": req.outcome,
                "final_message_id": committed.final_message_id,
                "result_message_id": committed.result_message_id,
                "compaction_id": committed.compaction_id,
            }),
        );

        Ok(FinishTurnResponse {
            turn_id,
            attempt_id,
            outcome: req.outcome,
            final_message_id: committed.final_message_id,
            result_message_id: committed.result_message_id,
            compaction_id: committed.compaction_id,
            next_admitted_turn_id: committed.next_admitted_turn_id,
            idempotent_replay: false,
        })
    }

    /// Reconcile a turn whose lease expired AFTER dispatch (status = `reconciling`).
    ///
    /// Section 5: "afterwards, reconcile against the original execution. If the outcome cannot be
    /// determined, report **uncertain** rather than rerunning possible side effects."
    pub async fn reconcile_turn(
        &self,
        turn_id: Uuid,
        req: ReconcileTurnRequest,
    ) -> FedResult<FinishTurnResponse> {
        let (manifests, _verified_atts) = self
            .prepare_attachments(&req.declared_artifacts, &req.attachment_refs)
            .await?;
        let turn_id_str = turn_id.to_string();
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT t.status, t.current_attempt_id, t.conversation_address,
                    t.origin_site, t.origin_message_id, t.turn_kind,
                    t.request_id, t.input_snapshot, a.harness, a.worker_id
             FROM fed_turns t
             LEFT JOIN fed_turn_attempts a ON a.id = t.current_attempt_id
             WHERE t.site_id = $1 AND t.id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;

        let turn_status: String = row.get(0);
        let attempt_id = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?
            .unwrap_or_else(Uuid::new_v4);
        let conv_addr_str: String = row.get(2);
        let origin_site: String = row.get(3);
        let origin_message_id: String = row.get(4);
        let turn_kind: String = row.get(5);
        let request_id = row
            .get::<Option<String>, _>(6)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let input_snapshot = parse_json(row.get::<&str, _>(7))?;
        let harness: String = row
            .get::<Option<String>, _>(8)
            .unwrap_or_else(|| "reconciler".into());
        let attempt_worker_id: Option<String> = row.get(9);

        if turn_status != "reconciling" {
            return Err(FedError::conflict(format!(
                "Turn {turn_id} is not in 'reconciling' state (status: {turn_status})"
            )));
        }

        let committed = self
            .commit_terminal_outcome_tx(
                &mut *tx,
                turn_id,
                Some(attempt_id),
                attempt_worker_id.as_deref(),
                &conv_addr_str,
                &origin_site,
                &origin_message_id,
                &turn_kind,
                request_id,
                &input_snapshot,
                &harness,
                req.outcome,
                &req.final_text,
                req.summary.as_deref(),
                None,
                false,
                &manifests,
                &req.declared_artifacts,
            )
            .await?;

        tx.commit().await?;
        if committed.remote_enqueued {
            self.notify_outbox();
        }
        if committed.next_admitted_turn_id.is_some() || committed.woke_other_turn {
            self.notify_turn_queued();
        }
        if let Some((comp_seq, comp_payload)) = committed.compaction_event {
            self.publish_live_event(
                &conv_addr_str,
                comp_seq,
                turn_id,
                "context_compacted",
                &comp_payload,
            );
        }
        self.publish_live_event(
            &conv_addr_str,
            committed.finish_seq,
            turn_id,
            "turn_finished",
            &json!({
                "turn_id": turn_id,
                "outcome": req.outcome,
                "final_message_id": committed.final_message_id,
                "result_message_id": committed.result_message_id,
                "compaction_id": committed.compaction_id,
            }),
        );

        Ok(FinishTurnResponse {
            turn_id,
            attempt_id,
            outcome: req.outcome,
            final_message_id: committed.final_message_id,
            result_message_id: committed.result_message_id,
            compaction_id: committed.compaction_id,
            next_admitted_turn_id: committed.next_admitted_turn_id,
            idempotent_replay: false,
        })
    }

    async fn fetch_latest_compaction_q<'e, E: SqliteExecutor<'e>>(
        executor: E,
        site_id: &str,
        conv_addr: &str,
    ) -> FedResult<Option<CompactionRecord>> {
        let row = sqlx::query(
            "SELECT seq, id, through_seq, summary, trigger, created_by_harness,
                    created_by_worker_id, turn_id, created_at
             FROM fed_compactions
             WHERE site_id = $1 AND conversation_address = $2
             ORDER BY seq DESC
             LIMIT 1",
        )
        .bind(site_id)
        .bind(conv_addr)
        .fetch_optional(executor)
        .await?;
        Ok(match row {
            Some(r) => Some(CompactionRecord {
                seq: r.get(0),
                id: parse_uuid(r.get::<&str, _>(1))?,
                through_seq: r.get(2),
                summary: r.get(3),
                trigger: r.get(4),
                created_by_harness: r.get(5),
                created_by_worker_id: r.get(6),
                turn_id: r
                    .get::<Option<String>, _>(7)
                    .as_deref()
                    .map(parse_uuid)
                    .transpose()?,
                created_at: ms_to_dt(r.get(8)),
            }),
            None => None,
        })
    }

    /// Manually trigger conversation compaction (`POST /fed/v1/conversations/{address}/compact`).
    ///
    /// - If `summary` is supplied directly, commits an append-only compaction checkpoint immediately
    ///   and clears `synced_compaction_id` so subsequent turns start fresh from the new summary.
    /// - Otherwise enqueues a fenced `compact` turn for the conversation's active/requested harness
    ///   (rejecting if no uncompacted history exists).
    pub async fn compact_conversation(
        &self,
        actor: &Actor,
        conversation_address: &Address,
        req: CompactConversationRequest,
    ) -> FedResult<CompactConversationResponse> {
        let conv_str = conversation_address.as_canonical();
        let mut tx = self.db.begin_write().await?;

        let conv_row = sqlx::query(
            "SELECT kind, last_harness
             FROM fed_correspondents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Conversation {conv_str} not found")))?;
        let kind = CorrespondentKind::from_str(conv_row.get::<&str, _>(0))?;
        if kind != CorrespondentKind::Conversation {
            return Err(FedError::BadRequest(format!(
                "Address {conv_str} is a {}, not a conversation",
                kind.as_str()
            )));
        }
        let last_harness: Option<String> = conv_row.get(1);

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
            return Err(FedError::conflict(format!(
                "Conversation {conv_str} has an active turn; wait or cancel before compacting"
            )));
        }

        let last_through: i64 = sqlx::query_scalar::<_, i64>(
            "SELECT through_seq FROM fed_compactions
             WHERE site_id = $1 AND conversation_address = $2
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(0);

        let max_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0)
             FROM fed_canonical_history
             WHERE site_id = $1 AND conversation_address = $2",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_one(&mut *tx)
        .await?;
        let target_through = req.through_seq.unwrap_or(max_seq).min(max_seq);

        if let Some(summary) = req.summary {
            if summary.trim().is_empty() {
                return Err(FedError::BadRequest(
                    "Explicit compaction summary must not be empty".into(),
                ));
            }
            let ev_turn_id = Uuid::new_v4();
            let ev_turn_id_str = ev_turn_id.to_string();
            let ev_snapshot = json!({
                "turn_kind": "compact",
                "trigger": "manual",
                "requested_by": actor.address.as_canonical(),
                "through_seq": target_through,
                "explicit_summary": true,
            });
            let ev_snapshot_str = to_json(&ev_snapshot)?;
            sqlx::query(
                "INSERT INTO fed_turns
                    (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                     input_snapshot, included_delivery_seqs, mailbox_cursor_after, turn_kind,
                     status, outcome_summary, finished_at)
                 VALUES ($1, $2, $3, NULL, $4, $5, $6, '[]', 0, 'compact', 'completed', $7,
                         CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))",
            )
            .bind(&ev_turn_id_str)
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(self.site_id())
            .bind(format!("compact-{ev_turn_id}"))
            .bind(&ev_snapshot_str)
            .bind(&summary)
            .execute(&mut *tx)
            .await?;

            let cid = Uuid::new_v4();
            let cid_str = cid.to_string();
            let comp_row = sqlx::query(
                "INSERT INTO fed_compactions
                    (id, site_id, conversation_address, through_seq, summary, trigger, created_by_harness, turn_id)
                 VALUES ($1, $2, $3, $4, $5, 'manual', $6, $7)
                 RETURNING seq, created_at",
            )
            .bind(&cid_str)
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(target_through)
            .bind(&summary)
            .bind(&req.harness)
            .bind(Some(&ev_turn_id_str))
            .fetch_one(&mut *tx)
            .await?;
            let compaction = CompactionRecord {
                seq: comp_row.get(0),
                id: cid,
                through_seq: target_through,
                summary,
                trigger: "manual".into(),
                created_by_harness: req.harness,
                created_by_worker_id: None,
                turn_id: Some(ev_turn_id),
                created_at: ms_to_dt(comp_row.get(1)),
            };

            // Out-of-band summary invalidates any native thread's synced compaction pointer.
            sqlx::query(
                "UPDATE fed_correspondents
                 SET harness_binding = json_remove(harness_binding, '$.synced_compaction_id'),
                     updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .execute(&mut *tx)
            .await?;

            let ev_payload = json!({
                "compaction_id": compaction.id,
                "through_seq": compaction.through_seq,
                "trigger": compaction.trigger,
                "native_compacted": false,
            });
            let ev_payload_str = to_json(&ev_payload)?;
            let ev_seq: i64 = sqlx::query_scalar(
                "INSERT INTO fed_turn_events
                    (site_id, conversation_address, turn_id, attempt_id, kind, payload)
                 VALUES ($1, $2, $3, $3, 'context_compacted', $4)
                 RETURNING seq",
            )
            .bind(self.site_id())
            .bind(&conv_str)
            .bind(&ev_turn_id_str)
            .bind(&ev_payload_str)
            .fetch_one(&mut *tx)
            .await?;

            tx.commit().await?;
            self.publish_live_event(&conv_str, ev_seq, ev_turn_id, "context_compacted", &ev_payload);

            return Ok(CompactConversationResponse {
                conversation_address: conversation_address.clone(),
                status: "completed".into(),
                compaction: Some(compaction),
                turn_id: None,
            });
        }

        if target_through <= last_through {
            return Err(FedError::BadRequest(
                "No uncompacted canonical history to compact".into(),
            ));
        }

        let effective_harness = req.harness.or(last_harness);
        let turn_id = Uuid::new_v4();
        let turn_id_str = turn_id.to_string();
        let snapshot = json!({
            "turn_kind": "compact",
            "trigger": "manual",
            "requested_by": actor.address.as_canonical(),
            "through_seq": target_through,
            "instructions": req.instructions,
            "payload": {
                "text": "/compact",
                "harness": effective_harness,
            },
        });
        let snapshot_str = to_json(&snapshot)?;
        sqlx::query(
            "INSERT INTO fed_turns
                (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                 input_snapshot, included_delivery_seqs, mailbox_cursor_after, turn_kind, status)
             VALUES ($1, $2, $3, NULL, $4, $5, $6, '[]', 0, 'compact', 'queued')",
        )
        .bind(&turn_id_str)
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(self.site_id())
        .bind(format!("compact-{turn_id}"))
        .bind(&snapshot_str)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.notify_turn_queued();

        Ok(CompactConversationResponse {
            conversation_address: conversation_address.clone(),
            status: "queued".into(),
            compaction: None,
            turn_id: Some(turn_id),
        })
    }

    pub async fn list_compactions(
        &self,
        conversation_address: &Address,
    ) -> FedResult<Vec<CompactionRecord>> {
        let conv_str = conversation_address.as_canonical();
        let exists: bool = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS (
                SELECT 1 FROM fed_correspondents WHERE site_id = $1 AND address = $2
            )",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_one(self.db.pool())
        .await?
            != 0;
        if !exists {
            return Err(FedError::NotFound(format!(
                "Conversation {conv_str} not found"
            )));
        }
        let rows = sqlx::query(
            "SELECT seq, id, through_seq, summary, trigger, created_by_harness,
                    created_by_worker_id, turn_id, created_at
             FROM fed_compactions
             WHERE site_id = $1 AND conversation_address = $2
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_all(self.db.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(CompactionRecord {
                seq: r.get(0),
                id: parse_uuid(r.get::<&str, _>(1))?,
                through_seq: r.get(2),
                summary: r.get(3),
                trigger: r.get(4),
                created_by_harness: r.get(5),
                created_by_worker_id: r.get(6),
                turn_id: r
                    .get::<Option<String>, _>(7)
                    .as_deref()
                    .map(parse_uuid)
                    .transpose()?,
                created_at: ms_to_dt(r.get(8)),
            });
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_terminal_outcome_tx(
        &self,
        tx: &mut SqliteConnection,
        turn_id: Uuid,
        attempt_id: Option<Uuid>,
        attempt_worker_id: Option<&str>,
        conv_addr_str: &str,
        origin_site: &str,
        origin_message_id: &str,
        turn_kind: &str,
        request_id: Option<Uuid>,
        input_snapshot: &Value,
        harness: &str,
        outcome: TurnOutcome,
        final_text: &str,
        summary: Option<&str>,
        harness_binding: Option<&Value>,
        native_compacted: bool,
        manifests: &[AttachmentManifest],
        raw_uploads: &[AttachmentUpload],
    ) -> FedResult<CommittedOutcome> {
        store_attachments_tx(&mut *tx, self.site_id(), manifests).await?;
        let manifests_json_str = to_json(&manifests)?;

        let turn_id_str = turn_id.to_string();
        let event_attempt_str = attempt_id.unwrap_or(turn_id).to_string();
        let mut final_message_id: Option<Uuid> = None;
        let mut compaction_id: Option<Uuid> = None;
        let mut compaction_event: Option<(i64, Value)> = None;
        let mut compact_through_seq: Option<i64> = None;

        if turn_kind == "compact" {
            if outcome == TurnOutcome::Completed {
                let through_seq = match input_snapshot.get("through_seq").and_then(Value::as_i64) {
                    Some(s) => s,
                    None => sqlx::query_scalar(
                        "SELECT COALESCE(MAX(seq), 0)
                         FROM fed_canonical_history
                         WHERE site_id = $1 AND conversation_address = $2",
                    )
                    .bind(self.site_id())
                    .bind(conv_addr_str)
                    .fetch_one(&mut *tx)
                    .await?,
                };
                compact_through_seq = Some(through_seq);
                let trigger = input_snapshot
                    .get("trigger")
                    .and_then(Value::as_str)
                    .unwrap_or("manual");
                let cid = Uuid::new_v4();
                let cid_str = cid.to_string();
                sqlx::query(
                    "INSERT INTO fed_compactions
                        (id, site_id, conversation_address, through_seq, summary, trigger,
                         created_by_harness, created_by_worker_id, turn_id)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                )
                .bind(&cid_str)
                .bind(self.site_id())
                .bind(conv_addr_str)
                .bind(through_seq)
                .bind(final_text)
                .bind(trigger)
                .bind(Some(harness))
                .bind(attempt_worker_id)
                .bind(Some(&turn_id_str))
                .execute(&mut *tx)
                .await?;
                compaction_id = Some(cid);

                let incoming_binding = harness_binding.cloned().unwrap_or_else(|| json!({}));
                let incoming_binding_str = to_json(&incoming_binding)?;
                if native_compacted {
                    let mut sync_patch = json!({
                        "synced_compaction_id": cid.to_string(),
                        "bound_harness": harness,
                    });
                    if let Some(wid) = attempt_worker_id {
                        sync_patch["bound_worker_id"] = json!(wid);
                    }
                    let sync_patch_str = to_json(&sync_patch)?;
                    sqlx::query(
                        "UPDATE fed_correspondents
                         SET last_harness = $3,
                             harness_binding = json_patch(json_patch(harness_binding, $4), $5),
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(conv_addr_str)
                    .bind(harness)
                    .bind(&incoming_binding_str)
                    .bind(&sync_patch_str)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE fed_correspondents
                         SET last_harness = CASE WHEN $3 = 'reconciler' THEN last_harness ELSE $3 END,
                             harness_binding = json_remove(json_patch(harness_binding, $4), '$.synced_compaction_id'),
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(conv_addr_str)
                    .bind(harness)
                    .bind(&incoming_binding_str)
                    .execute(&mut *tx)
                    .await?;
                }

                let comp_ev_payload = json!({
                    "compaction_id": cid,
                    "through_seq": through_seq,
                    "trigger": trigger,
                    "native_compacted": native_compacted,
                });
                let comp_ev_str = to_json(&comp_ev_payload)?;
                let comp_seq: i64 = sqlx::query_scalar(
                    "INSERT INTO fed_turn_events
                        (site_id, conversation_address, turn_id, attempt_id, kind, payload)
                     VALUES ($1, $2, $3, $4, 'context_compacted', $5)
                     RETURNING seq",
                )
                .bind(self.site_id())
                .bind(conv_addr_str)
                .bind(&turn_id_str)
                .bind(&event_attempt_str)
                .bind(&comp_ev_str)
                .fetch_one(&mut *tx)
                .await?;
                compaction_event = Some((comp_seq, comp_ev_payload));
            }
        } else {
            // 1. Commit final canonical assistant message to SQLite portable history.
            let msg_id = Uuid::new_v4();
            let msg_id_str = msg_id.to_string();
            sqlx::query(
                "INSERT INTO fed_canonical_history
                    (id, site_id, conversation_address, turn_id, role, harness, content, artifacts)
                 VALUES ($1, $2, $3, $4, 'assistant', $5, $6, $7)",
            )
            .bind(&msg_id_str)
            .bind(self.site_id())
            .bind(conv_addr_str)
            .bind(&turn_id_str)
            .bind(harness)
            .bind(final_text)
            .bind(&manifests_json_str)
            .execute(&mut *tx)
            .await?;
            final_message_id = Some(msg_id);

            // Update conversation harness tracking & binding.
            if let Some(binding) = harness_binding {
                let binding_str = to_json(binding)?;
                sqlx::query(
                    "UPDATE fed_correspondents
                     SET last_harness = $3,
                         harness_binding = json_patch(harness_binding, $4),
                         updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(conv_addr_str)
                .bind(harness)
                .bind(&binding_str)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "UPDATE fed_correspondents
                     SET last_harness = $3,
                         updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(conv_addr_str)
                .bind(harness)
                .execute(&mut *tx)
                .await?;
            }
        }

        // 2. Build and publish ONE terminal Result envelope for request-backed turns
        //    (omitted for out-of-band `/compact`, auto-compaction, and automatic `result_wake`
        //    turns where `request_id` is None so we never trigger a ping-pong Result loop).
        let mut result_message_id: Option<String> = None;
        let mut remote_enqueued = false;
        let mut woke_other_turn = false;
        if request_id.is_some() {
            let conv_addr = Address::from_str(conv_addr_str)?;
            let parent_service_str: Option<String> = sqlx::query_scalar(
                "SELECT parent_service_address FROM fed_correspondents
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(conv_addr_str)
            .fetch_one(&mut *tx)
            .await?;
            let parent_service = parent_service_str
                .as_deref()
                .map(Address::from_str)
                .transpose()?;

            let orig_env_str: String = sqlx::query_scalar(
                "SELECT envelope_json FROM fed_envelopes
                 WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
            )
            .bind(self.site_id())
            .bind(origin_site)
            .bind(origin_message_id)
            .fetch_one(&mut *tx)
            .await?;
            let orig_env: Envelope =
                serde_json::from_str(&orig_env_str).map_err(anyhow::Error::from)?;

            let (result_to, result_cc) =
                orig_env.reply_all_recipients(&conv_addr, parent_service.as_ref());

            // Check if this is the local Studio path (sender is a local human on this site).
            // Section 5: "On the local Studio path, the result references the final message already
            // displayed rather than adding a duplicate answer."
            let is_local_studio_sender = if orig_env.from.site == self.site_id() {
                sqlx::query_scalar::<_, String>(
                    "SELECT kind FROM fed_correspondents WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(orig_env.from.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .is_some_and(|k| k == CorrespondentKind::Human.as_str())
            } else {
                false
            };

            let res_msg_id = Uuid::new_v4().to_string();
            let mut refs = orig_env.references.clone();
            if !refs.contains(&orig_env.message_id) {
                refs.push(orig_env.message_id.clone());
            }
            let result_text = if turn_kind == "compact" {
                final_text.to_owned()
            } else if is_local_studio_sender {
                summary
                    .unwrap_or("Turn finished; see referenced canonical message.")
                    .to_owned()
            } else {
                final_text.to_owned()
            };

            let metadata = if turn_kind == "compact" {
                let mut meta = serde_json::Map::new();
                if let Some(cid) = compaction_id {
                    meta.insert("compaction_id".into(), json!(cid));
                }
                if let Some(tseq) = compact_through_seq {
                    meta.insert("through_seq".into(), json!(tseq));
                }
                if let Some(s) = summary {
                    meta.insert("summary".into(), json!(s));
                }
                if meta.is_empty() {
                    None
                } else {
                    Some(Value::Object(meta))
                }
            } else {
                summary.map(|s| json!({ "summary": s }))
            };

            let result_envelope = Envelope {
                version: ENVELOPE_VERSION,
                origin_site: self.site_id().to_owned(),
                message_id: res_msg_id.clone(),
                from: conv_addr.clone(),
                sponsored_by: None,
                invoked_by: None,
                to: result_to.clone(),
                cc: result_cc.clone(),
                in_reply_to: Some(orig_env.message_id.clone()),
                references: refs,
                issued_at: Utc::now(),
                expires_at: None,
                kind: MessageKind::Result,
                payload: Payload {
                    text: result_text,
                    model: None,
                    harness: Some(harness.to_owned()),
                    outcome: Some(outcome),
                    turn_id: Some(turn_id),
                    request_message_id: Some(orig_env.message_id.clone()),
                    canonical_message_id: final_message_id,
                    metadata,
                },
                attachments: manifests.to_vec(),
            };
            let signed_result = self
                .identity
                .sign_envelope(result_envelope)
                .map_err(FedError::Internal)?;

            // Persist the Result envelope.
            let res_env_str = to_json(&signed_result.envelope)?;
            sqlx::query(
                "INSERT INTO fed_envelopes
                    (site_id, origin_site, message_id, content_hash, envelope_json, signature_b64,
                     from_address, kind, in_reply_to, issued_at, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'result', $8, $9, NULL)",
            )
            .bind(self.site_id())
            .bind(&signed_result.envelope.origin_site)
            .bind(&signed_result.envelope.message_id)
            .bind(&signed_result.content_hash)
            .bind(&res_env_str)
            .bind(&signed_result.signature_b64)
            .bind(signed_result.envelope.from.as_canonical())
            .bind(&signed_result.envelope.in_reply_to)
            .bind(crate::federation::db::dt_to_ms(signed_result.envelope.issued_at))
            .execute(&mut *tx)
            .await?;

            // Deliver result to each recipient (local direct or durable remote outbox) atomically!
            let mut seen = BTreeSet::new();
            let mut targets: Vec<(Address, &'static str)> = Vec::new();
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
                let delivery_id = Uuid::new_v4().to_string();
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
                        woke_other_turn |= receipt.admitted_turn_id.is_some();
                        Self::apply_receipt_to_origin_delivery_tx(
                            &mut *tx,
                            self.site_id(),
                            &res_msg_id,
                            &recip_str,
                            &receipt,
                        )
                        .await?;
                    }
                } else {
                    let outbox_id = Uuid::new_v4().to_string();
                    let inbox_payload = PeerInboxPayload {
                        signed_envelope: signed_result.clone(),
                        target_recipient: recipient.clone(),
                        delivery_role: role.to_owned(),
                        attachments: inline_uploads_within_threshold(raw_uploads, manifests),
                    };
                    let payload_json = to_json(&inbox_payload)?;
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
                    remote_enqueued = true;
                }
            }
            result_message_id = Some(res_msg_id);
        }

        // 3. Mark attempt & turn terminal BEFORE queueing any next/auto-compact turn so
        //    `fed_turns_one_active_per_conv` stays satisfied.
        let outcome_str = outcome.as_str();
        if let Some(att_id) = attempt_id {
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = $2,
                     finished_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE id = $1",
            )
            .bind(att_id.to_string())
            .bind(outcome_str)
            .execute(&mut *tx)
            .await?;
        }

        let summary_text = summary.unwrap_or(final_text);
        let final_msg_str = final_message_id.map(|u| u.to_string());
        sqlx::query(
            "UPDATE fed_turns
             SET status = $2,
                 outcome_summary = $3,
                 final_message_id = $4,
                 result_message_id = $5,
                 finished_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER),
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(&turn_id_str)
        .bind(outcome_str)
        .bind(summary_text)
        .bind(&final_msg_str)
        .bind(&result_message_id)
        .execute(&mut *tx)
        .await?;

        let finish_payload_str = to_json(&json!({
            "outcome": outcome,
            "final_message_id": final_message_id,
            "result_message_id": result_message_id,
            "compaction_id": compaction_id,
        }))?;
        let finish_seq: i64 = sqlx::query_scalar(
            "INSERT INTO fed_turn_events
                (site_id, conversation_address, turn_id, attempt_id, kind, payload)
             VALUES ($1, $2, $3, $4, 'turn_finished', $5)
             RETURNING seq",
        )
        .bind(self.site_id())
        .bind(conv_addr_str)
        .bind(&turn_id_str)
        .bind(&event_attempt_str)
        .bind(&finish_payload_str)
        .fetch_one(&mut *tx)
        .await?;

        // 4. Advance the queue (or queue an auto-compaction turn before admitting waiting work).
        let mut next_admitted = None;
        let mut pushed_receipt = false;
        let mut auto_queued = false;
        if turn_kind == "normal"
            && outcome == TurnOutcome::Completed
            && (self.config.auto_compact_max_turns.is_some()
                || self.config.auto_compact_max_chars.is_some())
        {
            let last_through: i64 = sqlx::query_scalar::<_, i64>(
                "SELECT through_seq FROM fed_compactions
                 WHERE site_id = $1 AND conversation_address = $2
                 ORDER BY seq DESC LIMIT 1",
            )
            .bind(self.site_id())
            .bind(conv_addr_str)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0);

            let stats = sqlx::query(
                "SELECT COALESCE(COUNT(DISTINCT turn_id) FILTER (WHERE role = 'assistant'), 0),
                        COALESCE(SUM(length(content)), 0),
                        COALESCE(MAX(seq), 0)
                 FROM fed_canonical_history
                 WHERE site_id = $1 AND conversation_address = $2 AND seq > $3",
            )
            .bind(self.site_id())
            .bind(conv_addr_str)
            .bind(last_through)
            .fetch_one(&mut *tx)
            .await?;
            let uncompacted_turns: i64 = stats.get(0);
            let uncompacted_chars: i64 = stats.get(1);
            let max_seq: i64 = stats.get(2);

            let over_turns = self
                .config
                .auto_compact_max_turns
                .is_some_and(|limit| uncompacted_turns >= limit as i64);
            let over_chars = self
                .config
                .auto_compact_max_chars
                .is_some_and(|limit| uncompacted_chars >= limit as i64);

            if max_seq > last_through && (over_turns || over_chars) {
                let auto_turn_id = Uuid::new_v4();
                let auto_turn_str = auto_turn_id.to_string();
                let auto_snapshot = json!({
                    "turn_kind": "compact",
                    "trigger": "auto",
                    "through_seq": max_seq,
                    "instructions": Value::Null,
                    "payload": {
                        "text": "/compact",
                        "harness": harness,
                    },
                });
                let auto_snapshot_str = to_json(&auto_snapshot)?;
                sqlx::query(
                    "INSERT INTO fed_turns
                        (id, site_id, conversation_address, request_id, origin_site, origin_message_id,
                         input_snapshot, included_delivery_seqs, mailbox_cursor_after, turn_kind, status)
                     VALUES ($1, $2, $3, NULL, $4, $5, $6, '[]', 0, 'compact', 'queued')",
                )
                .bind(&auto_turn_str)
                .bind(self.site_id())
                .bind(conv_addr_str)
                .bind(self.site_id())
                .bind(format!("compact-{auto_turn_id}"))
                .bind(&auto_snapshot_str)
                .execute(&mut *tx)
                .await?;
                next_admitted = Some(auto_turn_id);
                auto_queued = true;
            }
        }
        if !auto_queued {
            let (next, pushed) = self.try_admit_next_tx(&mut *tx, conv_addr_str, true).await?;
            next_admitted = next;
            pushed_receipt = pushed;
        }

        Ok(CommittedOutcome {
            final_message_id,
            result_message_id,
            compaction_id,
            next_admitted_turn_id: next_admitted,
            woke_other_turn,
            remote_enqueued: remote_enqueued || pushed_receipt,
            finish_seq,
            compaction_event,
        })
    }

    /// Turn-bound steering (`docs/harness-design.md` Section 5).
    ///
    /// Explicitly targets an existing `turn_id` and is supported ONLY when the active adapter
    /// advertised `supports_steer == true`. If the target turn already ended, returns 409 Conflict
    /// and NEVER steers the next turn!
    pub async fn steer_turn(
        &self,
        actor: &Actor,
        turn_id: Uuid,
        req: SteerTurnRequest,
    ) -> FedResult<TurnSteerDirective> {
        if req.instruction.trim().is_empty() {
            return Err(FedError::BadRequest("Steer instruction cannot be empty".into()));
        }
        let turn_id_str = turn_id.to_string();
        let mut tx = self.db.begin_write().await?;

        let row = sqlx::query(
            "SELECT t.status, t.current_attempt_id, a.supports_steer
             FROM fed_turns t
             LEFT JOIN fed_turn_attempts a ON a.id = t.current_attempt_id
             WHERE t.site_id = $1 AND t.id = $2",
        )
        .bind(self.site_id())
        .bind(&turn_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;

        let status: String = row.get(0);
        let attempt_id = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let supports_steer = row.get::<Option<i64>, _>(2).map(|v| v != 0);

        if matches!(
            status.as_str(),
            "completed" | "failed" | "cancelled" | "uncertain"
        ) {
            return Err(FedError::conflict(format!(
                "Target turn {turn_id} has already ended ({status}); will not steer a subsequent turn"
            )));
        }
        if status != "running" {
            return Err(FedError::conflict(format!(
                "Target turn {turn_id} is not actively running (status: {status})"
            )));
        }
        let attempt_id = attempt_id
            .ok_or_else(|| FedError::conflict("Target turn has no active attempt"))?;
        if supports_steer != Some(true) {
            return Err(FedError::conflict(
                "Active harness adapter does not support turn-bound steering",
            ));
        }

        let steer_id = Uuid::new_v4();
        let steer_id_str = steer_id.to_string();
        let attempt_id_str = attempt_id.to_string();
        let created_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_turn_steers
                (id, site_id, turn_id, attempt_id, instruction, requested_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING created_at",
        )
        .bind(&steer_id_str)
        .bind(self.site_id())
        .bind(&turn_id_str)
        .bind(&attempt_id_str)
        .bind(&req.instruction)
        .bind(actor.address.as_canonical())
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(TurnSteerDirective {
            id: steer_id,
            turn_id,
            attempt_id,
            instruction: req.instruction,
            requested_by: actor.address.as_canonical(),
            created_at: ms_to_dt(created_ms),
        })
    }

    /// Request cancellation of an active turn (a request, not proof of termination).
    pub async fn cancel_turn(
        &self,
        _actor: &Actor,
        turn_id: Uuid,
        req: CancelTurnRequest,
    ) -> FedResult<Value> {
        let row = sqlx::query(
            "UPDATE fed_turns
             SET cancel_requested_at = COALESCE(cancel_requested_at, CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
                 cancel_reason = COALESCE($3, cancel_reason, 'Cancelled by request'),
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND id = $2
             RETURNING status, cancel_requested_at",
        )
        .bind(self.site_id())
        .bind(turn_id.to_string())
        .bind(&req.reason)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Turn {turn_id} not found")))?;
        let status: String = row.get(0);
        let cancel_requested_at = row.get::<Option<i64>, _>(1).map(ms_to_dt);
        Ok(json!({
            "turn_id": turn_id,
            "status": status,
            "cancel_requested_at": cancel_requested_at,
            "note": "Cancellation requested; not proof of termination until turn finishes."
        }))
    }

    /// Sweep expired worker leases using database time:
    /// - Lease expired BEFORE `dispatched_at` was recorded -> safe to requeue (`queued`).
    /// - Lease expired AFTER `dispatched_at` was recorded -> move to `reconciling` (NEVER blindly rerun!).
    pub async fn sweep_expired_leases(&self) -> FedResult<LeaseSweepSummary> {
        let mut tx = self.db.begin_write().await?;
        let summary = Self::sweep_expired_leases_tx(&mut *tx, self.site_id()).await?;
        tx.commit().await?;
        if summary.requeued_before_dispatch > 0 {
            self.notify_turn_queued();
        }
        Ok(summary)
    }

    pub(crate) async fn sweep_expired_leases_tx(
        tx: &mut SqliteConnection,
        site_id: &str,
    ) -> FedResult<LeaseSweepSummary> {
        // 1. Pre-dispatch expired leases -> requeue safely.
        let pre_rows = sqlx::query(
            "SELECT a.id, a.turn_id
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1
               AND t.current_attempt_id = a.id
               AND a.status = 'claimed'
               AND a.dispatched_at IS NULL
               AND a.lease_expires_at <= CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(site_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut requeued = 0u64;
        for row in pre_rows {
            let att_id: String = row.get(0);
            let turn_id: String = row.get(1);
            sqlx::query(
                "UPDATE fed_turn_attempts
                 SET status = 'expired_requeued',
                     finished_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE id = $1",
            )
            .bind(&att_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'queued', current_attempt_id = NULL,
                     updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE id = $1",
            )
            .bind(&turn_id)
            .execute(&mut *tx)
            .await?;
            requeued += 1;
        }

        // 2. Post-dispatch expired leases -> move to reconciling (never blindly rerun!).
        let post_rows = sqlx::query(
            "SELECT a.id, a.turn_id
             FROM fed_turn_attempts a
             JOIN fed_turns t ON t.id = a.turn_id
             WHERE a.site_id = $1
               AND t.current_attempt_id = a.id
               AND a.status = 'dispatched'
               AND a.dispatched_at IS NOT NULL
               AND a.lease_expires_at <= CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(site_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut reconciling = 0u64;
        for row in post_rows {
            let att_id: String = row.get(0);
            let turn_id: String = row.get(1);
            sqlx::query("UPDATE fed_turn_attempts SET status = 'expired_reconciling' WHERE id = $1")
                .bind(&att_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE fed_turns
                 SET status = 'reconciling',
                     updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                 WHERE id = $1",
            )
            .bind(&turn_id)
            .execute(&mut *tx)
            .await?;
            reconciling += 1;
        }

        Ok(LeaseSweepSummary {
            requeued_before_dispatch: requeued,
            moved_to_reconciling: reconciling,
        })
    }

    /// Restart recovery (`docs/harness-design.md` Section 3):
    /// - Sweeps expired leases (requeue pre-dispatch, reconcile post-dispatch).
    /// - Runs `try_admit_next` on every target that still has eligible waiting requests.
    /// - Never reads or imports legacy `misakas_prompt_submissions`.
    pub async fn recover_on_startup(&self) -> FedResult<(LeaseSweepSummary, usize)> {
        let sweep = self.sweep_expired_leases().await?;
        let targets: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT target_address FROM fed_pending_requests
             WHERE site_id = $1 AND status = 'waiting'",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let mut admitted = 0usize;
        for target in targets {
            if self.try_admit_next(&target).await?.is_some() {
                admitted += 1;
            }
        }
        if self.config.auto_wake_on_result {
            let wake_targets: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT c.address
                 FROM fed_correspondents c
                 JOIN fed_mailbox_deliveries md
                   ON md.site_id = c.site_id AND md.local_recipient = c.address
                 WHERE c.site_id = $1
                   AND c.kind = 'conversation'
                   AND md.seq > c.mailbox_cursor
                   AND md.delivery_role = 'to'
                   AND md.kind = 'result'",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?;
            for conv in wake_targets {
                if self.try_admit_next(&conv).await?.is_some() {
                    admitted += 1;
                }
            }
        }
        Ok((sweep, admitted))
    }

    /// Snapshot + watermark for reconnect recovery (`docs/harness-design.md` Section 5).
    pub async fn get_conversation_snapshot(
        &self,
        conversation_address: &Address,
        after_watermark: Option<i64>,
    ) -> FedResult<ConversationSnapshot> {
        let conv_str = conversation_address.as_canonical();
        let conv_row = sqlx::query(
            "SELECT last_harness, harness_binding
             FROM fed_correspondents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Conversation {conv_str} not found")))?;
        let last_harness: Option<String> = conv_row.get(0);
        let harness_binding = parse_json(conv_row.get::<&str, _>(1))?;
        let bound_worker_id = harness_binding
            .get("bound_worker_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let latest_compaction =
            Self::fetch_latest_compaction_q(self.db.pool(), self.site_id(), &conv_str).await?;

        let active_row = sqlx::query(
            "SELECT id, status FROM fed_turns
             WHERE site_id = $1 AND conversation_address = $2
               AND status IN ('queued', 'claimed', 'running', 'reconciling')
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_optional(self.db.pool())
        .await?;
        let (active_turn_id, active_turn_status) = match active_row {
            Some(r) => (Some(parse_uuid(r.get::<&str, _>(0))?), Some(r.get(1))),
            None => (None, None),
        };

        let hist_rows = sqlx::query(
            "SELECT seq, id, turn_id, role, harness, content, artifacts, created_at
             FROM fed_canonical_history
             WHERE site_id = $1 AND conversation_address = $2
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .fetch_all(self.db.pool())
        .await?;
        let mut canonical_history = Vec::with_capacity(hist_rows.len());
        for row in hist_rows {
            let atts_val = parse_json(row.get::<&str, _>(6))?;
            canonical_history.push(CanonicalMessage {
                seq: row.get(0),
                id: parse_uuid(row.get::<&str, _>(1))?,
                turn_id: row
                    .get::<Option<String>, _>(2)
                    .as_deref()
                    .map(parse_uuid)
                    .transpose()?,
                role: row.get(3),
                harness: row.get(4),
                content: row.get(5),
                artifacts: serde_json::from_value(atts_val).unwrap_or_default(),
                created_at: ms_to_dt(row.get(7)),
            });
        }

        let min_seq = after_watermark.unwrap_or(0);
        let ev_rows = sqlx::query(
            "SELECT seq, turn_id, attempt_id, kind, payload, created_at
             FROM fed_turn_events
             WHERE site_id = $1 AND conversation_address = $2 AND seq > $3
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(min_seq)
        .fetch_all(self.db.pool())
        .await?;
        let mut watermark = min_seq;
        let mut events = Vec::with_capacity(ev_rows.len());
        for row in ev_rows {
            let seq: i64 = row.get(0);
            if seq > watermark {
                watermark = seq;
            }
            events.push(TurnEventRecord {
                seq,
                turn_id: parse_uuid(row.get::<&str, _>(1))?,
                attempt_id: parse_uuid(row.get::<&str, _>(2))?,
                kind: row.get(3),
                payload: parse_json(row.get::<&str, _>(4))?,
                created_at: ms_to_dt(row.get(5)),
            });
        }

        Ok(ConversationSnapshot {
            conversation_address: conversation_address.clone(),
            watermark,
            active_turn_id,
            active_turn_status,
            last_harness,
            bound_worker_id,
            latest_compaction,
            canonical_history,
            events,
        })
    }
}
