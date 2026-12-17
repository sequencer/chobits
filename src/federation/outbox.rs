use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;

use crate::federation::{
    crypto::ENVELOPE_CONTEXT,
    db::{dt_to_ms, ms_to_dt, parse_json, parse_uuid, to_json},
    types::{
        DeliveryReceipt, FedError, FedResult, SignedPeerControl, SignedReceipt,
    },
    FederationEngine,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OutboxRow {
    id: Uuid,
    site_id: String,
    kind: String,
    target_site: String,
    target_recipient: String,
    message_id: Option<String>,
    payload_json: String,
    attempts: i64,
    next_attempt_at: DateTime<Utc>,
}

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

impl FederationEngine {
    /// Flush queued outbound federation deliveries (`envelope`, `control`, `receipt`).
    ///
    /// Security & reliability guarantees (spec §2.2, §4.1):
    /// - Strictly requires a pinned peer entry in `fed_site_pins` (`require_pinned_peer`)
    ///   with a valid origin endpoint; unsigned directory entries are never trusted.
    /// - Uses `http_client_for_pinned_peer` so mTLS pins
    ///   `spiffe://<pinned_trust_domain>/site/<target_site>`.
    /// - Never fails over delivery to another site on failure.
    /// - Retries transient failures (`5xx`, `408`, `429`, transport, receipt mismatch)
    ///   with bounded exponential backoff (`200ms` -> `30s`).
    pub async fn flush_outbox_once(&self) -> FedResult<(usize, usize, usize)> {
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let rows = {
            let mut conn = self.db.pool().acquire().await?;
            sqlx::query(
                "SELECT id, site_id, kind, target_site, target_recipient, message_id,
                        payload_json, attempts, next_attempt_at
                 FROM fed_outbox
                 WHERE site_id = $1 AND status = 'pending' AND next_attempt_at <= $2
                 ORDER BY created_at ASC, id ASC
                 LIMIT $3",
            )
            .bind(self.site_id())
            .bind(now_ms)
            .bind(MAX_OUTBOX_BATCH)
            .fetch_all(&mut *conn)
            .await?
        };

        let mut delivered = 0usize;
        let mut retried = 0usize;
        let mut failed = 0usize;

        for row in rows {
            let item = OutboxRow {
                id: parse_uuid(&row.try_get::<String, _>("id")?)?,
                site_id: row.try_get("site_id")?,
                kind: row.try_get("kind")?,
                target_site: row.try_get("target_site")?,
                target_recipient: row.try_get("target_recipient")?,
                message_id: row.try_get("message_id")?,
                payload_json: row.try_get("payload_json")?,
                attempts: row.try_get("attempts")?,
                next_attempt_at: ms_to_dt(row.try_get("next_attempt_at")?),
            };

            if item.site_id != self.site_id() {
                let mut conn = self.db.pool().acquire().await?;
                self.mark_outbox_permanent_failure(
                    &mut conn,
                    item.id,
                    "outbox row site_id mismatch",
                )
                .await?;
                failed += 1;
                continue;
            }

            if item.target_site == self.site_id() {
                let mut conn = self.db.pool().acquire().await?;
                self.mark_outbox_permanent_failure(
                    &mut conn,
                    item.id,
                    "refusing to route outbox item to local site",
                )
                .await?;
                failed += 1;
                continue;
            }

            // Strictly resolve pinned peer (`fed_site_pins`) — never fall back to
            // unpinned directory entries.
            let peer = match self.require_pinned_peer(&item.target_site).await {
                Ok(peer) if !peer.blocked => peer,
                Ok(_) => {
                    let mut conn = self.db.pool().acquire().await?;
                    self.mark_outbox_permanent_failure(
                        &mut conn,
                        item.id,
                        &format!("target site '{}' is blocked", item.target_site),
                    )
                    .await?;
                    failed += 1;
                    continue;
                }
                Err(FedError::BadRequest(msg))
                | Err(FedError::Forbidden(msg))
                | Err(FedError::NotFound(msg)) => {
                    let mut conn = self.db.pool().acquire().await?;
                    self.mark_outbox_permanent_failure(&mut conn, item.id, &msg)
                        .await?;
                    failed += 1;
                    continue;
                }
                Err(err) => {
                    let mut conn = self.db.pool().acquire().await?;
                    self.schedule_outbox_retry(
                        &mut conn,
                        item.id,
                        item.attempts,
                        &format!("peer pin lookup error: {err}"),
                    )
                    .await?;
                    retried += 1;
                    continue;
                }
            };

            let endpoint = peer.endpoint.trim_end_matches('/');
            if endpoint.is_empty() {
                let mut conn = self.db.pool().acquire().await?;
                self.schedule_outbox_retry(
                    &mut conn,
                    item.id,
                    item.attempts,
                    &format!("pinned peer '{}' has empty endpoint", item.target_site),
                )
                .await?;
                retried += 1;
                continue;
            }

            let client = match self.http_client_for_pinned_peer(&item.target_site).await {
                Ok(c) => c,
                Err(err) => {
                    let mut conn = self.db.pool().acquire().await?;
                    self.schedule_outbox_retry(
                        &mut conn,
                        item.id,
                        item.attempts,
                        &format!("client build error: {err}"),
                    )
                    .await?;
                    retried += 1;
                    continue;
                }
            };

            match item.kind.as_str() {
                "envelope" => {
                    let url = format!("{endpoint}/fed/v1/inbox");
                    let body: serde_json::Value = match parse_json(&item.payload_json) {
                        Ok(v) => v,
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_permanent_failure(
                                &mut conn,
                                item.id,
                                &format!("invalid queued envelope json: {err}"),
                            )
                            .await?;
                            failed += 1;
                            continue;
                        }
                    };
                    let send_res = client
                        .post(&url)
                        .header("content-type", "application/json")
                        .json(&body)
                        .send()
                        .await;
                    match send_res {
                        Ok(resp) => {
                            let status = resp.status();
                            if status.is_success() {
                                match resp.json::<DeliveryReceipt>().await {
                                    Ok(receipt) => {
                                        if receipt.origin_site != self.site_id()
                                            || receipt.local_recipient.site != item.target_site
                                        {
                                            let mut conn = self.db.pool().acquire().await?;
                                            self.schedule_outbox_retry(
                                                &mut conn,
                                                item.id,
                                                item.attempts,
                                                "peer receipt site mismatch",
                                            )
                                            .await?;
                                            retried += 1;
                                            continue;
                                        }
                                        if let Some(ref msg_id) = item.message_id {
                                            if receipt.message_id != *msg_id {
                                                let mut conn = self.db.pool().acquire().await?;
                                                self.schedule_outbox_retry(
                                                    &mut conn,
                                                    item.id,
                                                    item.attempts,
                                                    "peer receipt message_id mismatch",
                                                )
                                                .await?;
                                                retried += 1;
                                                continue;
                                            }
                                            let mut tx = self.db.begin_write().await?;
                                            self.apply_receipt_to_origin_delivery_tx(
                                                &mut *tx,
                                                self.site_id(),
                                                msg_id,
                                                &item.target_recipient,
                                                &receipt,
                                            )
                                            .await?;
                                            self.mark_outbox_delivered(&mut *tx, item.id)
                                                .await?;
                                            tx.commit().await?;
                                        } else {
                                            let mut conn = self.db.pool().acquire().await?;
                                            self.mark_outbox_delivered(&mut conn, item.id)
                                                .await?;
                                        }
                                        delivered += 1;
                                    }
                                    Err(err) => {
                                        let mut conn = self.db.pool().acquire().await?;
                                        self.schedule_outbox_retry(
                                            &mut conn,
                                            item.id,
                                            item.attempts,
                                            &format!("invalid receipt response: {err}"),
                                        )
                                        .await?;
                                        retried += 1;
                                    }
                                }
                            } else if is_permanent_http_status(status) {
                                let text = resp.text().await.unwrap_or_default();
                                let mut conn = self.db.pool().acquire().await?;
                                self.mark_outbox_permanent_failure(
                                    &mut conn,
                                    item.id,
                                    &format!("http {status}: {text}"),
                                )
                                .await?;
                                failed += 1;
                            } else {
                                let text = resp.text().await.unwrap_or_default();
                                let mut conn = self.db.pool().acquire().await?;
                                self.schedule_outbox_retry(
                                    &mut conn,
                                    item.id,
                                    item.attempts,
                                    &format!("http {status}: {text}"),
                                )
                                .await?;
                                retried += 1;
                            }
                        }
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.schedule_outbox_retry(
                                &mut conn,
                                item.id,
                                item.attempts,
                                &format!("transport error: {err}"),
                            )
                            .await?;
                            retried += 1;
                        }
                    }
                }
                "control" => {
                    let url = format!("{endpoint}/fed/v1/peer/control");
                    let body: SignedPeerControl = match serde_json::from_str(&item.payload_json) {
                        Ok(v) => v,
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_permanent_failure(
                                &mut conn,
                                item.id,
                                &format!("invalid queued control json: {err}"),
                            )
                            .await?;
                            failed += 1;
                            continue;
                        }
                    };
                    match client
                        .post(&url)
                        .header("content-type", "application/json")
                        .json(&body)
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_delivered(&mut conn, item.id).await?;
                            delivered += 1;
                        }
                        Ok(resp) if is_permanent_http_status(resp.status()) => {
                            let status = resp.status();
                            let text = resp.text().await.unwrap_or_default();
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_permanent_failure(
                                &mut conn,
                                item.id,
                                &format!("http {status}: {text}"),
                            )
                            .await?;
                            failed += 1;
                        }
                        Ok(resp) => {
                            let status = resp.status();
                            let text = resp.text().await.unwrap_or_default();
                            let mut conn = self.db.pool().acquire().await?;
                            self.schedule_outbox_retry(
                                &mut conn,
                                item.id,
                                item.attempts,
                                &format!("http {status}: {text}"),
                            )
                            .await?;
                            retried += 1;
                        }
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.schedule_outbox_retry(
                                &mut conn,
                                item.id,
                                item.attempts,
                                &format!("transport error: {err}"),
                            )
                            .await?;
                            retried += 1;
                        }
                    }
                }
                "receipt" => {
                    let url = format!("{endpoint}/fed/v1/peer/receipt");
                    let body: SignedReceipt = match serde_json::from_str(&item.payload_json) {
                        Ok(v) => v,
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_permanent_failure(
                                &mut conn,
                                item.id,
                                &format!("invalid queued receipt json: {err}"),
                            )
                            .await?;
                            failed += 1;
                            continue;
                        }
                    };
                    match client
                        .post(&url)
                        .header("content-type", "application/json")
                        .json(&body)
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_delivered(&mut conn, item.id).await?;
                            delivered += 1;
                        }
                        Ok(resp) if is_permanent_http_status(resp.status()) => {
                            let status = resp.status();
                            let text = resp.text().await.unwrap_or_default();
                            let mut conn = self.db.pool().acquire().await?;
                            self.mark_outbox_permanent_failure(
                                &mut conn,
                                item.id,
                                &format!("http {status}: {text}"),
                            )
                            .await?;
                            failed += 1;
                        }
                        Ok(resp) => {
                            let status = resp.status();
                            let text = resp.text().await.unwrap_or_default();
                            let mut conn = self.db.pool().acquire().await?;
                            self.schedule_outbox_retry(
                                &mut conn,
                                item.id,
                                item.attempts,
                                &format!("http {status}: {text}"),
                            )
                            .await?;
                            retried += 1;
                        }
                        Err(err) => {
                            let mut conn = self.db.pool().acquire().await?;
                            self.schedule_outbox_retry(
                                &mut conn,
                                item.id,
                                item.attempts,
                                &format!("transport error: {err}"),
                            )
                            .await?;
                            retried += 1;
                        }
                    }
                }
                other => {
                    let mut conn = self.db.pool().acquire().await?;
                    self.mark_outbox_permanent_failure(
                        &mut conn,
                        item.id,
                        &format!("unknown outbox kind '{other}'"),
                    )
                    .await?;
                    failed += 1;
                }
            }
        }

        Ok((delivered, retried, failed))
    }

    #[allow(dead_code)]
    pub(crate) async fn enqueue_outbox_envelope_tx(
        &self,
        tx: &mut SqliteConnection,
        target_site: &str,
        target_recipient: &str,
        message_id: &str,
        envelope_json: &str,
        now: DateTime<Utc>,
    ) -> FedResult<Uuid> {
        // Ensure target is a known pinned peer before queuing remote delivery.
        let pin = sqlx::query(
            "SELECT blocked FROM fed_site_pins WHERE site_id = $1 AND remote_site_id = $2",
        )
        .bind(self.site_id())
        .bind(target_site)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(pin) = pin else {
            return Err(FedError::BadRequest(format!(
                "remote site '{}' is not pinned",
                target_site
            )));
        };
        if pin.try_get::<i64, _>("blocked")? != 0 {
            return Err(FedError::Forbidden(format!(
                "remote site '{}' is blocked",
                target_site
            )));
        }

        // Note: `envelope_json` is expected to be the already-canonical signed
        // JSON envelope (including `signature` and `signed_envelope_hash` or
        // `PeerInboxPayload`), stored verbatim for replay and signature integrity.
        let _ = ENVELOPE_CONTEXT;
        let id = Uuid::new_v4();
        let now_ms = dt_to_ms(now);
        sqlx::query(
            "INSERT INTO fed_outbox (
                id, site_id, kind, target_site, target_recipient, message_id,
                payload_json, status, attempts, next_attempt_at, last_error,
                created_at, updated_at
             ) VALUES ($1, $2, 'envelope', $3, $4, $5, $6, 'pending', 0, $7, NULL, $7, $7)",
        )
        .bind(id.to_string())
        .bind(self.site_id())
        .bind(target_site)
        .bind(target_recipient)
        .bind(message_id)
        .bind(envelope_json)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        Ok(id)
    }

    #[allow(dead_code)]
    pub(crate) async fn enqueue_outbox_control_tx(
        &self,
        tx: &mut SqliteConnection,
        target_site: &str,
        target_recipient: &str,
        message_id: &str,
        control: &SignedPeerControl,
        now: DateTime<Utc>,
    ) -> FedResult<Uuid> {
        let id = Uuid::new_v4();
        let now_ms = dt_to_ms(now);
        let payload_json = to_json(control)?;
        sqlx::query(
            "INSERT INTO fed_outbox (
                id, site_id, kind, target_site, target_recipient, message_id,
                payload_json, status, attempts, next_attempt_at, last_error,
                created_at, updated_at
             ) VALUES ($1, $2, 'control', $3, $4, $5, $6, 'pending', 0, $7, NULL, $7, $7)",
        )
        .bind(id.to_string())
        .bind(self.site_id())
        .bind(target_site)
        .bind(target_recipient)
        .bind(message_id)
        .bind(payload_json)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        Ok(id)
    }

    #[allow(dead_code)]
    pub(crate) async fn enqueue_outbox_receipt_tx(
        &self,
        tx: &mut SqliteConnection,
        target_site: &str,
        target_recipient: &str,
        message_id: &str,
        signed_receipt: &SignedReceipt,
        now: DateTime<Utc>,
    ) -> FedResult<Uuid> {
        let id = Uuid::new_v4();
        let now_ms = dt_to_ms(now);
        let payload_json = to_json(signed_receipt)?;
        sqlx::query(
            "INSERT INTO fed_outbox (
                id, site_id, kind, target_site, target_recipient, message_id,
                payload_json, status, attempts, next_attempt_at, last_error,
                created_at, updated_at
             ) VALUES ($1, $2, 'receipt', $3, $4, $5, $6, 'pending', 0, $7, NULL, $7, $7)",
        )
        .bind(id.to_string())
        .bind(self.site_id())
        .bind(target_site)
        .bind(target_recipient)
        .bind(message_id)
        .bind(payload_json)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        Ok(id)
    }

    async fn mark_outbox_delivered(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(Utc::now());
        sqlx::query(
            "UPDATE fed_outbox
             SET status = 'delivered', last_error = NULL, updated_at = $1
             WHERE id = $2 AND site_id = $3",
        )
        .bind(now_ms)
        .bind(id.to_string())
        .bind(self.site_id())
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn schedule_outbox_retry(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
        previous_attempts: i64,
        error: &str,
    ) -> FedResult<()> {
        let now = Utc::now();
        let backoff_ms = compute_retry_backoff_ms(previous_attempts);
        let next = now + Duration::milliseconds(backoff_ms);
        sqlx::query(
            "UPDATE fed_outbox
             SET attempts = attempts + 1,
                 next_attempt_at = $1,
                 last_error = $2,
                 updated_at = $3
             WHERE id = $4 AND site_id = $5",
        )
        .bind(dt_to_ms(next))
        .bind(error)
        .bind(dt_to_ms(now))
        .bind(id.to_string())
        .bind(self.site_id())
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn mark_outbox_permanent_failure(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
        error: &str,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(Utc::now());
        sqlx::query(
            "UPDATE fed_outbox
             SET status = 'failed_permanent', last_error = $1, updated_at = $2
             WHERE id = $3 AND site_id = $4",
        )
        .bind(error)
        .bind(now_ms)
        .bind(id.to_string())
        .bind(self.site_id())
        .execute(conn)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_bounded_and_monotonic() {
        assert_eq!(compute_retry_backoff_ms(0), 200);
        assert_eq!(compute_retry_backoff_ms(1), 400);
        assert_eq!(compute_retry_backoff_ms(2), 800);
        assert_eq!(compute_retry_backoff_ms(7), 25_600);
        assert_eq!(compute_retry_backoff_ms(8), 30_000);
        assert_eq!(compute_retry_backoff_ms(100), 30_000);
    }

    #[test]
    fn permanent_vs_retryable_http_statuses() {
        use reqwest::StatusCode;
        assert!(is_permanent_http_status(StatusCode::BAD_REQUEST));
        assert!(is_permanent_http_status(StatusCode::UNAUTHORIZED));
        assert!(is_permanent_http_status(StatusCode::FORBIDDEN));
        assert!(is_permanent_http_status(StatusCode::NOT_FOUND));
        assert!(is_permanent_http_status(StatusCode::CONFLICT));
        assert!(!is_permanent_http_status(StatusCode::REQUEST_TIMEOUT));
        assert!(!is_permanent_http_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_permanent_http_status(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(!is_permanent_http_status(StatusCode::BAD_GATEWAY));
        assert!(!is_permanent_http_status(StatusCode::SERVICE_UNAVAILABLE));
    }
}
