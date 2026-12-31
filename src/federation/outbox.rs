//! Durable v3 peer operation outbox (`docs/server-spec.md` §4.2, §4.4).
//!
//! Dispatches signed `ThreadOpPayload` requests to pinned peer sites over SPIFFE mTLS
//! and verifies signed `ThreadReceiptPayload` responses (`chobits/thread-receipt/v3`).

use crate::federation::FederationEngine;
use crate::federation::crypto::{extract_raw_json_member, verify_signed_thread_receipt_verbatim};
use crate::federation::db::{dt_to_ms, parse_uuid, to_json};
use crate::federation::types::{
    FedError, FedResult, SignedThreadOp, SignedThreadReceipt, ThreadOpPayload, ThreadRef,
    new_uuid_v4,
};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

const MAX_OUTBOX_BATCH: i64 = 64;
const OUTBOX_BASE_BACKOFF_MS: i64 = 200;
const OUTBOX_MAX_BACKOFF_MS: i64 = 30_000;

type OutboxStreamKey = (Uuid, String, String, String);

fn outbox_stream_locks() -> &'static Mutex<HashMap<OutboxStreamKey, Arc<tokio::sync::Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<OutboxStreamKey, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn acquire_outbox_stream_lock(
    boot_id: Uuid,
    destination_site: &str,
    home_site: &str,
    thread_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    let key = (
        boot_id,
        destination_site.to_owned(),
        home_site.to_owned(),
        thread_id.to_owned(),
    );
    let mut map = outbox_stream_locks()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() > 512 {
        map.retain(|_, v| Arc::strong_count(v) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn compute_retry_backoff_ms(attempts: i64) -> i64 {
    let shift = attempts.clamp(0, 8) as u32;
    (OUTBOX_BASE_BACKOFF_MS * (1i64 << shift)).min(OUTBOX_MAX_BACKOFF_MS)
}

fn is_permanent_http_status(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && status != reqwest::StatusCode::REQUEST_TIMEOUT
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OutboxRow {
    id: Uuid,
    operation_id: Uuid,
    destination_site: String,
    path: String,
    home_site: String,
    thread_id: String,
    signed_op_json: String,
    attempts: i64,
    next_attempt_at: i64,
}

enum OutboxDispatchOutcome {
    Delivered(SignedThreadReceipt),
    PendingRetry(Option<SignedThreadReceipt>),
    FailedPermanent(Option<SignedThreadReceipt>),
}

impl FederationEngine {
    /// Enqueue a signed v3 peer thread operation inside the caller's write transaction,
    /// assigning a strictly monotonic `enqueue_seq` immune to millisecond timestamp ties (`server-spec.md` §4.4).
    /// Verifies v3 peer capability support before persisting deliverable non-revocation ops (R18, S §8.3).
    pub(crate) async fn enqueue_peer_op_tx(
        &self,
        tx: &mut SqliteConnection,
        path: &str,
        op: ThreadOpPayload,
    ) -> FedResult<SignedThreadOp> {
        if path != "/threads/changes" {
            self.require_peer_supports_v3_tx(tx, &op.destination_site)
                .await?;
        }
        let signed = self.identity.sign_thread_op(op)?;
        let op_json = to_json(&signed)?;
        let now_ms = dt_to_ms(Utc::now());
        let enqueue_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(enqueue_seq), 0) + 1 FROM peer_outbox WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO peer_outbox (
                id, site_id, operation_id, destination_site, path,
                home_site, thread_id, signed_op_json, status, attempts,
                next_attempt_at, created_at, updated_at, enqueue_seq
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending', 0, $9, $9, $9, $10)",
        )
        .bind(new_uuid_v4().to_string())
        .bind(self.site_id())
        .bind(signed.payload.operation_id.to_string())
        .bind(&signed.payload.destination_site)
        .bind(path)
        .bind(&signed.payload.thread.home_site)
        .bind(&signed.payload.thread.thread_id)
        .bind(&op_json)
        .bind(now_ms)
        .bind(enqueue_seq)
        .execute(&mut *tx)
        .await?;
        Ok(signed)
    }

    /// Perform an immediate signed v3 peer operation call over pinned SPIFFE mTLS,
    /// verifying the returned signed `chobits/thread-receipt/v3` verbatim.
    pub(crate) async fn send_signed_peer_op(
        &self,
        path: &str,
        signed: &SignedThreadOp,
    ) -> FedResult<SignedThreadReceipt> {
        let dest = &signed.payload.destination_site;
        if path != "/threads/changes" {
            self.require_peer_supports_v3(dest).await?;
        }
        let peer = self.require_pinned_peer(dest).await?;
        if peer.blocked {
            return Err(FedError::Forbidden(format!("Peer site '{dest}' is blocked")));
        }
        let endpoint = peer.endpoint.trim_end_matches('/');
        if endpoint.is_empty() {
            return Err(FedError::Unavailable(format!(
                "Pinned peer '{dest}' has empty endpoint"
            )));
        }
        let client = self.http_client_for_pinned_peer(dest).await?;
        let url = format!("{endpoint}/peer/v1{path}");
        let req_hash = crate::federation::crypto::canonical_hash(&signed.payload)?;

        let resp = client
            .post(&url)
            .header("content-type", "application/json")
            .json(signed)
            .send()
            .await
            .map_err(|e| FedError::Unavailable(format!("Peer request to {url} failed: {e}")))?;

        let status = resp.status();
        // Stream-read peer response with a strict 32 MiB byte cap to avoid unbounded allocation (R19).
        const MAX_PEER_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
        let mut resp = resp;
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            FedError::Unavailable(format!("Failed reading receipt from {url}: {e}"))
        })? {
            if buf.len().saturating_add(chunk.len()) > MAX_PEER_RESPONSE_BYTES {
                return Err(FedError::BadRequest(format!(
                    "Peer response from {url} exceeded {MAX_PEER_RESPONSE_BYTES} byte limit"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        let body_text = String::from_utf8(buf).map_err(|e| {
            FedError::BadRequest(format!("Peer receipt from {url} is not valid UTF-8: {e}"))
        })?;

        if !status.is_success() {
            if is_permanent_http_status(status) {
                return Err(FedError::Conflict {
                    message: format!("Peer {dest} rejected {path} with HTTP {status}: {body_text}"),
                    details: serde_json::from_str(&body_text).ok(),
                });
            }
            return Err(FedError::Unavailable(format!(
                "Peer {dest} returned HTTP {status} on {path}: {body_text}"
            )));
        }

        let raw_payload = extract_raw_json_member(&body_text, "payload")?
            .ok_or_else(|| FedError::BadRequest("Peer receipt missing 'payload'".into()))?;
        let sig_val: Value = serde_json::from_str(&body_text)
            .map_err(|e| FedError::BadRequest(format!("Invalid receipt JSON: {e}")))?;
        let sig_b64 = sig_val
            .get("signature_b64")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Peer receipt missing 'signature_b64'".into()))?;

        let receipt_payload =
            verify_signed_thread_receipt_verbatim(&raw_payload, sig_b64, &peer.public_key_b64)
                .map_err(|e| {
                    FedError::Unauthorized(format!(
                        "Peer receipt signature verification failed for '{dest}': {e}"
                    ))
                })?;

        if receipt_payload.operation_id != signed.payload.operation_id {
            return Err(FedError::BadRequest(
                "Peer receipt operation_id mismatch".into(),
            ));
        }
        if receipt_payload.origin_site != *dest
            || receipt_payload.destination_site != self.site_id()
        {
            return Err(FedError::BadRequest(
                "Peer receipt origin/destination mismatch".into(),
            ));
        }
        if receipt_payload.request_hash != req_hash {
            return Err(FedError::BadRequest(
                "Peer receipt request_hash mismatch".into(),
            ));
        }

        Ok(SignedThreadReceipt {
            payload: receipt_payload,
            signature_b64: sig_b64.to_owned(),
        })
    }

    /// Earliest due timestamp across per-stream FIFO heads (and any pending final revocations).
    /// Unlike a naive `MIN(next_attempt_at)` over all pending rows, blocked followers behind a
    /// backing-off stream head do not cause spurious wakeups.
    pub async fn next_outbox_stream_due_ms(&self) -> FedResult<Option<i64>> {
        let min_dl: Option<i64> = sqlx::query_scalar(
            "WITH ranked AS (
                SELECT next_attempt_at, path, signed_op_json,
                       ROW_NUMBER() OVER (
                           PARTITION BY destination_site, home_site, thread_id
                           ORDER BY enqueue_seq ASC, rowid ASC
                       ) AS rn
                FROM peer_outbox
                WHERE site_id = $1 AND status = 'pending'
             )
             SELECT MIN(next_attempt_at) FROM ranked
             WHERE rn = 1
                OR (path = '/threads/changes'
                    AND json_extract(signed_op_json, '$.payload.body.final_revocation') = 1)",
        )
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;
        Ok(min_dl)
    }

    fn parse_outbox_row(row: &sqlx::sqlite::SqliteRow) -> FedResult<OutboxRow> {
        Ok(OutboxRow {
            id: parse_uuid(&row.try_get::<String, _>("id")?)?,
            operation_id: parse_uuid(&row.try_get::<String, _>("operation_id")?)?,
            destination_site: row.try_get("destination_site")?,
            path: row.try_get("path")?,
            home_site: row.try_get("home_site")?,
            thread_id: row.try_get("thread_id")?,
            signed_op_json: row.try_get("signed_op_json")?,
            attempts: row.try_get("attempts")?,
            next_attempt_at: row.try_get("next_attempt_at")?,
        })
    }

    /// Unified single-head dispatch decision shared by immediate submissions (`studio_store.rs`)
    /// and background retries (`flush_outbox_once`) (`docs/server-spec.md` §4.4).
    ///
    /// Serializes per `(destination_site, home_site, thread_id)` stream so at most one operation
    /// is ever in flight per stream. When `force_if_head_op` is `Some(op_id)` and an earlier
    /// unresolved operation is still pending ahead of `op_id`, `op_id` is NOT sent immediately
    /// and remains queued behind the stream head (returning `Ok(None)`).
    pub async fn dispatch_outbox_stream_head(
        &self,
        destination_site: &str,
        home_site: &str,
        thread_id: &str,
        force_if_head_op: Option<Uuid>,
    ) -> FedResult<Option<SignedThreadReceipt>> {
        let stream_lock =
            acquire_outbox_stream_lock(self.boot_id, destination_site, home_site, thread_id);
        let _guard = stream_lock.lock().await;

        let head_row = sqlx::query(
            "SELECT id, operation_id, destination_site, path, home_site, thread_id,
                    signed_op_json, attempts, next_attempt_at, enqueue_seq
             FROM peer_outbox
             WHERE site_id = $1 AND status = 'pending'
               AND destination_site = $2 AND home_site = $3 AND thread_id = $4
             ORDER BY enqueue_seq ASC, rowid ASC
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(destination_site)
        .bind(home_site)
        .bind(thread_id)
        .fetch_optional(self.db.pool())
        .await?;

        let Some(row) = head_row else {
            return Ok(None);
        };
        let item = Self::parse_outbox_row(&row)?;

        match force_if_head_op {
            Some(target_op_id) => {
                if item.operation_id != target_op_id {
                    // Earlier operation is still pending ahead of target_op_id; preserve strict FIFO.
                    self.notify_outbox();
                    return Ok(None);
                }
            }
            None => {
                if item.next_attempt_at > dt_to_ms(Utc::now()) {
                    return Ok(None);
                }
            }
        }

        let outcome = self.dispatch_outbox_item(&item).await;
        match outcome {
            OutboxDispatchOutcome::Delivered(receipt) => {
                self.notify_outbox();
                Ok(Some(receipt))
            }
            OutboxDispatchOutcome::FailedPermanent(receipt_opt) => {
                self.notify_outbox();
                Ok(receipt_opt)
            }
            OutboxDispatchOutcome::PendingRetry(receipt_opt) => {
                self.notify_outbox();
                Ok(receipt_opt)
            }
        }
    }

    async fn dispatch_outbox_item(&self, item: &OutboxRow) -> OutboxDispatchOutcome {
        if item.destination_site == self.site_id() {
            if let Ok(mut tx) = self.db.begin_write().await {
                let _ = self
                    .mark_outbox_failed(&mut *tx, item.id, "refusing loopback outbox item")
                    .await;
                let _ = self
                    .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                    .await;
                let _ = tx.commit().await;
            }
            return OutboxDispatchOutcome::FailedPermanent(None);
        }

        let signed: SignedThreadOp = match serde_json::from_str(&item.signed_op_json) {
            Ok(s) => s,
            Err(e) => {
                if let Ok(mut tx) = self.db.begin_write().await {
                    let _ = self
                        .mark_outbox_failed(&mut *tx, item.id, &format!("invalid json: {e}"))
                        .await;
                    let _ = self
                        .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                        .await;
                    let _ = tx.commit().await;
                }
                return OutboxDispatchOutcome::FailedPermanent(None);
            }
        };

        match self.send_signed_peer_op(&item.path, &signed).await {
            Ok(receipt) if receipt.payload.status == "pending" => {
                if let Ok(receipt_json) = to_json(&receipt)
                    && let Ok(mut tx) = self.db.begin_write().await
                {
                    let _ = sqlx::query(
                        "UPDATE peer_outbox SET receipt_json = $2, updated_at = $3 WHERE id = $1",
                    )
                    .bind(item.id.to_string())
                    .bind(&receipt_json)
                    .bind(dt_to_ms(Utc::now()))
                    .execute(&mut *tx)
                    .await;
                    let _ = self
                        .schedule_outbox_retry(
                            &mut *tx,
                            item.id,
                            item.attempts,
                            "peer receipt status=pending",
                        )
                        .await;
                    let _ = tx.commit().await;
                }
                OutboxDispatchOutcome::PendingRetry(Some(receipt))
            }
            Ok(receipt) if receipt.payload.status == "rejected" => {
                if let Ok(receipt_json) = to_json(&receipt) {
                    let msg = receipt
                        .payload
                        .result
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("rejected by peer")
                        .to_owned();
                    if let Ok(mut tx) = self.db.begin_write().await {
                        let _ = sqlx::query(
                            "UPDATE peer_outbox
                             SET status = 'failed_permanent', receipt_json = $2, last_error = $3, updated_at = $4
                             WHERE id = $1",
                        )
                        .bind(item.id.to_string())
                        .bind(&receipt_json)
                        .bind(&msg)
                        .bind(dt_to_ms(Utc::now()))
                        .execute(&mut *tx)
                        .await;
                        let _ = self
                            .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                            .await;
                        let (needs_admit, inv_events) = self
                            .apply_outbox_receipt_tx(&mut *tx, item, &signed.payload, &receipt)
                            .await
                            .unwrap_or_default();
                        if tx.commit().await.is_ok() {
                            for ev in &inv_events {
                                self.publish_invitation_event(ev);
                            }
                            if needs_admit {
                                self.notify_wake_admission();
                            }
                        }
                    }
                }
                OutboxDispatchOutcome::FailedPermanent(Some(receipt))
            }
            Ok(receipt) => {
                if let Ok(receipt_json) = to_json(&receipt)
                    && let Ok(mut tx) = self.db.begin_write().await
                {
                    let _ = self
                        .mark_outbox_delivered(&mut *tx, item.id, &receipt_json)
                        .await;
                    let _ = self
                        .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                        .await;
                    let (needs_admit, inv_events) = self
                        .apply_outbox_receipt_tx(&mut *tx, item, &signed.payload, &receipt)
                        .await
                        .unwrap_or_default();
                    if tx.commit().await.is_ok() {
                        for ev in &inv_events {
                            self.publish_invitation_event(ev);
                        }
                        if needs_admit {
                            self.notify_wake_admission();
                        }
                    }
                }
                OutboxDispatchOutcome::Delivered(receipt)
            }
            Err(FedError::BadRequest(msg))
            | Err(FedError::Forbidden(msg))
            | Err(FedError::Unauthorized(msg)) => {
                if let Ok(mut tx) = self.db.begin_write().await {
                    let _ = self.mark_outbox_failed(&mut *tx, item.id, &msg).await;
                    let _ = self
                        .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                        .await;
                    let _ = self
                        .mark_pending_submission_rejected_tx(&mut *tx, item.operation_id, &msg)
                        .await;
                    let _ = tx.commit().await;
                }
                OutboxDispatchOutcome::FailedPermanent(None)
            }
            Err(FedError::Conflict { message, .. }) => {
                if let Ok(mut tx) = self.db.begin_write().await {
                    let _ = self.mark_outbox_failed(&mut *tx, item.id, &message).await;
                    let _ = self
                        .release_outbox_blob_holds_tx(&mut *tx, item.operation_id)
                        .await;
                    let _ = self
                        .mark_pending_submission_rejected_tx(&mut *tx, item.operation_id, &message)
                        .await;
                    let _ = tx.commit().await;
                }
                OutboxDispatchOutcome::FailedPermanent(None)
            }
            Err(err) => {
                if let Ok(mut tx) = self.db.begin_write().await {
                    let _ = self
                        .schedule_outbox_retry(&mut *tx, item.id, item.attempts, &err.to_string())
                        .await;
                    let _ = tx.commit().await;
                }
                OutboxDispatchOutcome::PendingRetry(None)
            }
        }
    }

    async fn release_outbox_blob_holds_tx(
        &self,
        tx: &mut SqliteConnection,
        operation_id: Uuid,
    ) -> FedResult<()> {
        let op_str = operation_id.hyphenated().to_string();
        sqlx::query(
            "DELETE FROM blob_pending_holds WHERE site_id = $1 AND operation_id = $2",
        )
        .bind(self.site_id())
        .bind(&op_str)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM blob_transfer_grants WHERE site_id = $1 AND operation_id = $2",
        )
        .bind(self.site_id())
        .bind(&op_str)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    /// Flush queued outbound v3 peer operations once with strict per-stream FIFO ordering (`server-spec.md` §4.4).
    ///
    /// Selects the oldest unresolved (`status = 'pending'`) entry by `enqueue_seq ASC` for EACH
    /// `(destination_site, home_site, thread_id)` stream BEFORE filtering by `next_attempt_at <= now`
    /// or applying `LIMIT 64`. Preserves the final-revocation exception for blocked streams.
    pub async fn flush_outbox_once(&self) -> FedResult<(usize, usize, usize)> {
        let now_ms = dt_to_ms(Utc::now());

        // 1. Per-stream FIFO head selection BEFORE filtering by retry time or batch limit.
        let head_rows = sqlx::query(
            "WITH ranked AS (
                SELECT id, operation_id, destination_site, path, home_site, thread_id,
                       signed_op_json, attempts, next_attempt_at, enqueue_seq,
                       ROW_NUMBER() OVER (
                           PARTITION BY destination_site, home_site, thread_id
                           ORDER BY enqueue_seq ASC, rowid ASC
                       ) AS rn
                FROM peer_outbox
                WHERE site_id = $1 AND status = 'pending'
             )
             SELECT id, operation_id, destination_site, path, home_site, thread_id,
                    signed_op_json, attempts, next_attempt_at, enqueue_seq
             FROM ranked
             WHERE rn = 1 AND next_attempt_at <= $2
             ORDER BY enqueue_seq ASC
             LIMIT $3",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(MAX_OUTBOX_BATCH)
        .fetch_all(self.db.pool())
        .await?;

        // 2. Final-revocation exception: if a stream's head is currently backing off,
        // still allow due `final_revocation: true` changes to be delivered.
        let rev_rows = sqlx::query(
            "WITH blocked_streams AS (
                SELECT destination_site, home_site, thread_id
                FROM (
                    SELECT destination_site, home_site, thread_id, next_attempt_at,
                           ROW_NUMBER() OVER (
                               PARTITION BY destination_site, home_site, thread_id
                               ORDER BY enqueue_seq ASC, rowid ASC
                           ) AS rn
                    FROM peer_outbox
                    WHERE site_id = $1 AND status = 'pending'
                )
                WHERE rn = 1 AND next_attempt_at > $2
             ),
             rev_ranked AS (
                SELECT o.id, o.operation_id, o.destination_site, o.path, o.home_site, o.thread_id,
                       o.signed_op_json, o.attempts, o.next_attempt_at, o.enqueue_seq,
                       ROW_NUMBER() OVER (
                           PARTITION BY o.destination_site, o.home_site, o.thread_id
                           ORDER BY o.enqueue_seq ASC, o.rowid ASC
                       ) AS rn
                FROM peer_outbox o
                JOIN blocked_streams b
                  ON b.destination_site = o.destination_site
                 AND b.home_site = o.home_site
                 AND b.thread_id = o.thread_id
                WHERE o.site_id = $1 AND o.status = 'pending'
                  AND o.path = '/threads/changes'
                  AND json_extract(o.signed_op_json, '$.payload.body.final_revocation') = 1
                  AND o.next_attempt_at <= $2
             )
             SELECT id, operation_id, destination_site, path, home_site, thread_id,
                    signed_op_json, attempts, next_attempt_at, enqueue_seq
             FROM rev_ranked
             WHERE rn = 1
             ORDER BY enqueue_seq ASC
             LIMIT $3",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(MAX_OUTBOX_BATCH)
        .fetch_all(self.db.pool())
        .await?;

        let mut head_items: Vec<(OutboxRow, bool)> = Vec::with_capacity(head_rows.len() + rev_rows.len());
        for row in head_rows {
            head_items.push((Self::parse_outbox_row(&row)?, false));
        }
        for row in rev_rows {
            head_items.push((Self::parse_outbox_row(&row)?, true));
        }

        let sem = Arc::new(tokio::sync::Semaphore::new(8));
        let mut join_set = tokio::task::JoinSet::new();
        for (candidate, is_final_rev_bypass) in head_items {
            let eng = self.clone();
            let sem_c = sem.clone();
            join_set.spawn(async move {
                let _permit = sem_c.acquire().await.ok();
                let stream_lock = acquire_outbox_stream_lock(
                    eng.boot_id,
                    &candidate.destination_site,
                    &candidate.home_site,
                    &candidate.thread_id,
                );
                let _stream_guard = stream_lock.lock().await;

                // Re-verify under the per-stream lock so we never race with `dispatch_outbox_stream_head`.
                let fresh_opt = if is_final_rev_bypass {
                    sqlx::query(
                        "SELECT id, operation_id, destination_site, path, home_site, thread_id,
                                signed_op_json, attempts, next_attempt_at, enqueue_seq
                         FROM peer_outbox
                         WHERE id = $1 AND status = 'pending'",
                    )
                    .bind(candidate.id.to_string())
                    .fetch_optional(eng.db.pool())
                    .await
                    .ok()
                    .flatten()
                } else {
                    sqlx::query(
                        "SELECT id, operation_id, destination_site, path, home_site, thread_id,
                                signed_op_json, attempts, next_attempt_at, enqueue_seq
                         FROM peer_outbox
                         WHERE site_id = $1 AND status = 'pending'
                           AND destination_site = $2 AND home_site = $3 AND thread_id = $4
                         ORDER BY enqueue_seq ASC, rowid ASC
                         LIMIT 1",
                    )
                    .bind(eng.site_id())
                    .bind(&candidate.destination_site)
                    .bind(&candidate.home_site)
                    .bind(&candidate.thread_id)
                    .fetch_optional(eng.db.pool())
                    .await
                    .ok()
                    .flatten()
                };

                let Some(fresh_row) = fresh_opt else {
                    return (0usize, 0usize, 0usize);
                };
                let Ok(item) = Self::parse_outbox_row(&fresh_row) else {
                    return (0usize, 0usize, 0usize);
                };
                if item.next_attempt_at > dt_to_ms(Utc::now()) {
                    return (0usize, 0usize, 0usize);
                }

                match eng.dispatch_outbox_item(&item).await {
                    OutboxDispatchOutcome::Delivered(_) => (1usize, 0usize, 0usize),
                    OutboxDispatchOutcome::PendingRetry(_) => (0usize, 1usize, 0usize),
                    OutboxDispatchOutcome::FailedPermanent(_) => (0usize, 0usize, 1usize),
                }
            });
        }

        let mut delivered = 0usize;
        let mut retried = 0usize;
        let mut failed = 0usize;
        while let Some(res) = join_set.join_next().await {
            if let Ok((d, r, f)) = res {
                delivered += d;
                retried += r;
                failed += f;
            }
        }

        Ok((delivered, retried, failed))
    }

    async fn apply_outbox_receipt_tx(
        &self,
        tx: &mut SqliteConnection,
        item: &OutboxRow,
        op: &ThreadOpPayload,
        receipt: &SignedThreadReceipt,
    ) -> FedResult<(bool, Vec<crate::federation::studio_store::InvitationEventNotice>)> {
        let now_str = Utc::now().to_rfc3339();
        let now_ms = dt_to_ms(Utc::now());
        let status = receipt.payload.status.as_str();
        let mut needs_admit = false;
        let mut inv_events = Vec::new();

        if status == "committed" {
            let committed_seq = receipt.payload.result.get("seq").and_then(Value::as_i64);
            sqlx::query(
                "UPDATE thread_pending_submissions
                 SET status = 'committed', committed_revision = $3, committed_seq = $4, updated_at = $5
                 WHERE site_id = $1 AND operation_id = $2",
            )
            .bind(self.site_id())
            .bind(item.operation_id.to_string())
            .bind(receipt.payload.revision.map(|r| r as i64))
            .bind(committed_seq)
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;

            if op.kind == "post" && item.path == "/threads/submit" {
                self.settle_remote_grants_tx(tx, op, committed_seq).await?;
            }

            // Settle any local idempotency_keys row waiting on this peer operation (R12, S §4.4).
            let settled_resp = json!({
                "operationId": item.operation_id.to_string(),
                "homeSite": item.home_site,
                "status": "committed",
                "revision": receipt.payload.revision,
                "seq": committed_seq,
                "result": receipt.payload.result,
            });
            self.settle_idempotency_key_tx(&mut *tx, item.operation_id, 200, &settled_resp)
                .await?;

            // Complete home-side membership creation & wake delivery after remote /threads/provision commits.
            if op.kind == "provision"
                && let Some(req_id) = op.body.get("request_id").and_then(Value::as_str)
            {
                self.complete_remote_provision_tx(
                    &mut *tx,
                    &op.thread,
                    req_id,
                    true,
                    &receipt.payload.result,
                )
                .await?;
            }

            // Reconcile /threads/decide invitation receipts.
            if op.kind == "decide"
                && let Some(inv_id) = op.body.get("invitation_id").and_then(Value::as_str)
                && let Some(decision) = op.body.get("decision").and_then(Value::as_str)
            {
                let new_st = if decision == "accept" { "accepted" } else { "declined" };
                let mid = receipt.payload.result.get("membership_id").and_then(Value::as_str);
                let updated = sqlx::query(
                    "UPDATE thread_invitations
                     SET status = $5, decided_at = $6, membership_id = COALESCE($7, membership_id), updated_at = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4
                     RETURNING thread_title, inviter_address, invitee_address, role, expires_at, created_at",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(inv_id)
                .bind(new_st)
                .bind(&now_str)
                .bind(mid)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(r) = updated {
                    inv_events.push(crate::federation::studio_store::InvitationEventNotice {
                        kind: "invitation_updated",
                        invitation_id: inv_id.to_owned(),
                        thread: ThreadRef {
                            home_site: item.home_site.clone(),
                            thread_id: item.thread_id.clone(),
                        },
                        thread_title: r.try_get("thread_title")?,
                        inviter: r.try_get("inviter_address")?,
                        invitee: r.try_get("invitee_address")?,
                        role: r.try_get("role")?,
                        status: new_st.to_owned(),
                        expires_at: r.try_get("expires_at")?,
                        created_at: r.try_get("created_at")?,
                        updated_at: Some(now_str.clone()),
                    });
                }
            }

            // Handle confirmed session-lost replacement membership on joined executing site (Finding 19).
            if op.kind == "run"
                && op.body.get("status").and_then(Value::as_str) == Some("session_lost")
                && let Some(wake_id) = op.body.get("wake_id").and_then(Value::as_str)
                && let Some(new_mid) = receipt
                    .payload
                    .result
                    .get("replacement_membership_id")
                    .and_then(Value::as_str)
            {
                let pending_json: Option<String> = sqlx::query_scalar(
                    "SELECT pending_replacement_json FROM thread_wakes
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(wake_id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
                if let Some(pjson) = pending_json
                    && let Ok(pv) = serde_json::from_str::<Value>(&pjson)
                    && let (Some(old_mid), Some(new_addr_str), Some(new_id)) = (
                        pv.get("old_membership_id").and_then(Value::as_str),
                        pv.get("new_address").and_then(Value::as_str),
                        pv.get("new_agent_id").and_then(Value::as_str),
                    )
                {
                    let admitted_rev = receipt.payload.revision.unwrap_or(0) as i64;
                    sqlx::query(
                        "UPDATE thread_memberships SET active = 0, revoked_revision = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(old_mid)
                    .bind(admitted_rev)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "INSERT INTO thread_memberships (
                            membership_id, site_id, home_site, thread_id, member_address,
                            member_site, member_account_id, member_kind, role, trigger_policy,
                            active, admitted_revision, created_at, updated_at
                         ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'agent', 'talk', 'mention', 1, $8, $9, $9)
                         ON CONFLICT (site_id, home_site, thread_id, membership_id) DO UPDATE SET
                            active = 1, admitted_revision = excluded.admitted_revision, updated_at = excluded.updated_at",
                    )
                    .bind(new_mid)
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(new_addr_str)
                    .bind(self.site_id())
                    .bind(new_id)
                    .bind(admitted_rev)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                    // Charge recovery ONLY to the affected wake (Finding 19).
                    sqlx::query(
                        "UPDATE thread_wakes
                         SET target_membership_id = $5, target_address = $6, status = 'waiting',
                             admitted_turn_id = NULL, pending_replacement_json = NULL,
                             session_recovery_count = session_recovery_count + 1, updated_at = $7
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(wake_id)
                    .bind(new_mid)
                    .bind(new_addr_str)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    // Transfer other waiting/held wakes WITHOUT incrementing their recovery count.
                    sqlx::query(
                        "UPDATE thread_wakes
                         SET target_membership_id = $5, target_address = $6, updated_at = $7
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                           AND target_membership_id = $4 AND wake_id != $8
                           AND status IN ('waiting', 'held')",
                    )
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(old_mid)
                    .bind(new_mid)
                    .bind(new_addr_str)
                    .bind(now_ms)
                    .bind(wake_id)
                    .execute(&mut *tx)
                    .await?;
                    needs_admit = true;
                }
            } else if op.kind == "run"
                && let Some(wake_id) = op.body.get("wake_id").and_then(Value::as_str)
                && op.body.get("final").and_then(Value::as_bool) == Some(true)
            {
                let pub_status = receipt
                    .payload
                    .result
                    .get("publication_status")
                    .and_then(Value::as_str)
                    .unwrap_or(if committed_seq.is_some() {
                        "committed"
                    } else {
                        "silent"
                    });
                sqlx::query(
                    "UPDATE thread_wakes
                     SET final_publication_status = $5, final_post_seq = COALESCE($6, final_post_seq),
                         updated_at = $7
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(wake_id)
                .bind(pub_status)
                .bind(committed_seq)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs
                     SET publication_status = $5, produced_post_seq = COALESCE($6, produced_post_seq)
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(wake_id)
                .bind(pub_status)
                .bind(committed_seq)
                .execute(&mut *tx)
                .await?;
            }
        } else if status == "rejected" {
            let msg = receipt
                .payload
                .result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("rejected by home");
            self.mark_pending_submission_rejected_tx(&mut *tx, item.operation_id, msg)
                .await?;
            if op.kind == "provision"
                && let Some(req_id) = op.body.get("request_id").and_then(Value::as_str)
            {
                self.complete_remote_provision_tx(
                    &mut *tx,
                    &op.thread,
                    req_id,
                    false,
                    &receipt.payload.result,
                )
                .await?;
            }
            if op.kind == "run"
                && let Some(wake_id) = op.body.get("wake_id").and_then(Value::as_str)
            {
                if op.body.get("status").and_then(Value::as_str) == Some("session_lost") {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'failed', final_publication_status = 'rejected',
                             final_summary = $5, pending_replacement_json = NULL, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(wake_id)
                    .bind(msg)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE thread_wakes SET final_publication_status = 'rejected', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&item.home_site)
                    .bind(&item.thread_id)
                    .bind(wake_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query(
                    "UPDATE thread_runs SET publication_status = 'rejected'
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(wake_id)
                .execute(&mut *tx)
                .await?;
            }
        }

        if item.path == "/threads/changes"
            && let Ok(_tref) = ThreadRef::new(&item.home_site, &item.thread_id)
        {
            let _ = status;
        }
        Ok((needs_admit, inv_events))
    }

    pub(crate) async fn settle_idempotency_key_tx(
        &self,
        tx: &mut SqliteConnection,
        operation_id: Uuid,
        status_code: i64,
        response_json: &Value,
    ) -> FedResult<()> {
        sqlx::query(
            "UPDATE idempotency_keys
             SET status_code = $3, response_json = $4
             WHERE site_id = $1 AND peer_operation_id = $2",
        )
        .bind(self.site_id())
        .bind(operation_id.to_string())
        .bind(status_code)
        .bind(to_json(response_json)?)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    async fn mark_pending_submission_rejected_tx(
        &self,
        tx: &mut SqliteConnection,
        operation_id: Uuid,
        err_msg: &str,
    ) -> FedResult<()> {
        let now_str = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE thread_pending_submissions
             SET status = 'rejected', error_message = $3, updated_at = $4
             WHERE site_id = $1 AND operation_id = $2",
        )
        .bind(self.site_id())
        .bind(operation_id.to_string())
        .bind(err_msg)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;
        self.reject_pending_grants_tx(tx, operation_id).await?;
        let rej_resp = json!({
            "operationId": operation_id.to_string(),
            "status": "rejected",
            "error": err_msg,
        });
        self.settle_idempotency_key_tx(tx, operation_id, 409, &rej_resp)
            .await?;
        Ok(())
    }

    async fn mark_outbox_delivered(
        &self,
        tx: &mut SqliteConnection,
        id: Uuid,
        receipt_json: &str,
    ) -> FedResult<()> {
        sqlx::query(
            "UPDATE peer_outbox
             SET status = 'delivered', receipt_json = $2, last_error = NULL, updated_at = $3
             WHERE id = $1",
        )
        .bind(id.to_string())
        .bind(receipt_json)
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    async fn mark_outbox_failed(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
        err: &str,
    ) -> FedResult<()> {
        sqlx::query(
            "UPDATE peer_outbox
             SET status = 'failed_permanent', last_error = $2, updated_at = $3
             WHERE id = $1",
        )
        .bind(id.to_string())
        .bind(err)
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    async fn schedule_outbox_retry(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
        attempts: i64,
        err: &str,
    ) -> FedResult<()> {
        let next_attempts = attempts + 1;
        let backoff_ms = compute_retry_backoff_ms(attempts);
        let next_at = dt_to_ms(Utc::now() + Duration::milliseconds(backoff_ms));
        sqlx::query(
            "UPDATE peer_outbox
             SET attempts = $2, next_attempt_at = $3, last_error = $4, updated_at = $5
             WHERE id = $1",
        )
        .bind(id.to_string())
        .bind(next_attempts)
        .bind(next_at)
        .bind(err)
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}
