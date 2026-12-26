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
use uuid::Uuid;

const MAX_OUTBOX_BATCH: i64 = 64;
const OUTBOX_BASE_BACKOFF_MS: i64 = 200;
const OUTBOX_MAX_BACKOFF_MS: i64 = 30_000;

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
}

impl FederationEngine {
    /// Enqueue a signed v3 peer thread operation inside the caller's write transaction.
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
        sqlx::query(
            "INSERT INTO peer_outbox (
                id, site_id, operation_id, destination_site, path,
                home_site, thread_id, signed_op_json, status, attempts,
                next_attempt_at, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending', 0, $9, $9, $9)",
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
        let url = format!("{endpoint}/fed/v1/peer{path}");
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

    /// Flush queued outbound v3 peer operations once.
    pub async fn flush_outbox_once(&self) -> FedResult<(usize, usize, usize)> {
        let now_ms = dt_to_ms(Utc::now());
        let rows = sqlx::query(
            "SELECT id, operation_id, destination_site, path, home_site, thread_id,
                    signed_op_json, attempts
             FROM peer_outbox
             WHERE site_id = $1 AND status = 'pending' AND next_attempt_at <= $2
             ORDER BY created_at ASC, id ASC
             LIMIT $3",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .bind(MAX_OUTBOX_BATCH)
        .fetch_all(self.db.pool())
        .await?;

        // Group ready outbox items by (destination_site, home_site, thread_id) to preserve
        // strict per-thread FIFO order while dispatching independent groups concurrently (R19).
        let mut groups: std::collections::BTreeMap<(String, String, String), Vec<OutboxRow>> =
            std::collections::BTreeMap::new();
        for row in rows {
            let item = OutboxRow {
                id: parse_uuid(&row.try_get::<String, _>("id")?)?,
                operation_id: parse_uuid(&row.try_get::<String, _>("operation_id")?)?,
                destination_site: row.try_get("destination_site")?,
                path: row.try_get("path")?,
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
                signed_op_json: row.try_get("signed_op_json")?,
                attempts: row.try_get("attempts")?,
            };
            let key = (
                item.destination_site.clone(),
                item.home_site.clone(),
                item.thread_id.clone(),
            );
            groups.entry(key).or_default().push(item);
        }

        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        let mut join_set = tokio::task::JoinSet::new();
        for (_key, group_items) in groups {
            let eng = self.clone();
            let sem_c = sem.clone();
            join_set.spawn(async move {
                let _permit = sem_c.acquire().await.ok();
                let mut g_delivered = 0usize;
                let mut g_retried = 0usize;
                let mut g_failed = 0usize;
                for item in group_items {
                    if item.destination_site == eng.site_id() {
                        if let Ok(mut conn) = eng.db.pool().acquire().await {
                            let _ = eng
                                .mark_outbox_failed(&mut conn, item.id, "refusing loopback outbox item")
                                .await;
                        }
                        g_failed += 1;
                        continue;
                    }
                    let signed: SignedThreadOp = match serde_json::from_str(&item.signed_op_json) {
                        Ok(s) => s,
                        Err(e) => {
                            if let Ok(mut conn) = eng.db.pool().acquire().await {
                                let _ = eng
                                    .mark_outbox_failed(&mut conn, item.id, &format!("invalid json: {e}"))
                                    .await;
                            }
                            g_failed += 1;
                            continue;
                        }
                    };
                    match eng.send_signed_peer_op(&item.path, &signed).await {
                        Ok(receipt) if receipt.payload.status == "pending" => {
                            let Ok(receipt_json) = to_json(&receipt) else {
                                g_retried += 1;
                                break;
                            };
                            if let Ok(mut tx) = eng.db.begin_write().await {
                                let _ = sqlx::query(
                                    "UPDATE peer_outbox SET receipt_json = $2, updated_at = $3 WHERE id = $1",
                                )
                                .bind(item.id.to_string())
                                .bind(&receipt_json)
                                .bind(dt_to_ms(Utc::now()))
                                .execute(&mut *tx)
                                .await;
                                let _ = eng
                                    .schedule_outbox_retry(&mut *tx, item.id, item.attempts, "peer receipt status=pending")
                                    .await;
                                let _ = tx.commit().await;
                            }
                            g_retried += 1;
                            // Preserve per-thread FIFO: pause remaining ops for this thread until committed.
                            break;
                        }
                        Ok(receipt) if receipt.payload.status == "rejected" => {
                            let Ok(receipt_json) = to_json(&receipt) else {
                                g_failed += 1;
                                continue;
                            };
                            let msg = receipt
                                .payload
                                .result
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or("rejected by peer")
                                .to_owned();
                            if let Ok(mut tx) = eng.db.begin_write().await {
                                let _ = sqlx::query(
                                    "UPDATE peer_outbox SET status = 'failed_permanent', receipt_json = $2, last_error = $3, updated_at = $4 WHERE id = $1",
                                )
                                .bind(item.id.to_string())
                                .bind(&receipt_json)
                                .bind(&msg)
                                .bind(dt_to_ms(Utc::now()))
                                .execute(&mut *tx)
                                .await;
                                let needs_admit = eng
                                    .apply_outbox_receipt_tx(&mut *tx, &item, &signed.payload, &receipt)
                                    .await
                                    .unwrap_or(false);
                                let _ = tx.commit().await;
                                if needs_admit {
                                    eng.notify_wake_admission();
                                }
                            }
                            g_failed += 1;
                        }
                        Ok(receipt) => {
                            let Ok(receipt_json) = to_json(&receipt) else {
                                g_delivered += 1;
                                continue;
                            };
                            if let Ok(mut tx) = eng.db.begin_write().await {
                                let _ = eng
                                    .mark_outbox_delivered(&mut *tx, item.id, &receipt_json)
                                    .await;
                                let needs_admit = eng
                                    .apply_outbox_receipt_tx(&mut *tx, &item, &signed.payload, &receipt)
                                    .await
                                    .unwrap_or(false);
                                let _ = tx.commit().await;
                                if needs_admit {
                                    eng.notify_wake_admission();
                                }
                            }
                            g_delivered += 1;
                        }
                        Err(FedError::BadRequest(msg))
                        | Err(FedError::Forbidden(msg))
                        | Err(FedError::Unauthorized(msg)) => {
                            if let Ok(mut tx) = eng.db.begin_write().await {
                                let _ = eng.mark_outbox_failed(&mut *tx, item.id, &msg).await;
                                let _ = eng
                                    .mark_pending_submission_rejected_tx(&mut *tx, item.operation_id, &msg)
                                    .await;
                                let _ = tx.commit().await;
                            }
                            g_failed += 1;
                        }
                        Err(FedError::Conflict { message, .. }) => {
                            if let Ok(mut tx) = eng.db.begin_write().await {
                                let _ = eng.mark_outbox_failed(&mut *tx, item.id, &message).await;
                                let _ = eng
                                    .mark_pending_submission_rejected_tx(&mut *tx, item.operation_id, &message)
                                    .await;
                                let _ = tx.commit().await;
                            }
                            g_failed += 1;
                        }
                        Err(err) => {
                            if let Ok(mut conn) = eng.db.pool().acquire().await {
                                let _ = eng
                                    .schedule_outbox_retry(&mut conn, item.id, item.attempts, &err.to_string())
                                    .await;
                            }
                            g_retried += 1;
                            // Preserve per-thread FIFO order when a transient delivery error hits.
                            break;
                        }
                    }
                }
                (g_delivered, g_retried, g_failed)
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
    ) -> FedResult<bool> {
        let now_str = Utc::now().to_rfc3339();
        let now_ms = dt_to_ms(Utc::now());
        let status = receipt.payload.status.as_str();
        let mut needs_admit = false;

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

            // Reconcile /threads/decide invitation receipts.
            if op.kind == "decide"
                && let Some(inv_id) = op.body.get("invitation_id").and_then(Value::as_str)
                && let Some(decision) = op.body.get("decision").and_then(Value::as_str)
            {
                let new_st = if decision == "accept" { "accepted" } else { "declined" };
                let mid = receipt.payload.result.get("membership_id").and_then(Value::as_str);
                sqlx::query(
                    "UPDATE thread_invitations
                     SET status = $5, decided_at = $6, membership_id = COALESCE($7, membership_id), updated_at = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
                )
                .bind(self.site_id())
                .bind(&item.home_site)
                .bind(&item.thread_id)
                .bind(inv_id)
                .bind(new_st)
                .bind(&now_str)
                .bind(mid)
                .execute(&mut *tx)
                .await?;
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
        Ok(needs_admit)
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
