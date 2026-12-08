//! Durable remote outbox dispatcher (`docs/harness-design.md` Sections 1, 3, 6).
//!
//! - Delivers signed JSON envelopes and remote control actions (edit/withdraw) over HTTP/HTTPS.
//! - Retries transient failures and lost acknowledgements against the SAME target site with
//!   exponential backoff. **Never reroutes a timed-out job to a different site automatically.**
//! - On confirmed receipt, updates `fed_origin_deliveries` and reconciles any out-of-order
//!   `fed_pending_correlations` that arrived before the receipt identified the child address.

use crate::federation::FederationEngine;
use crate::federation::db::parse_json;
use crate::federation::types::{DeliveryReceipt, FedResult};
use sqlx::Row;

impl FederationEngine {
    /// Drain all currently due `fed_outbox` rows once. Returns `(delivered, retried, failed)`.
    pub async fn flush_outbox_once(&self) -> FedResult<(usize, usize, usize)> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rows = sqlx::query(
            "SELECT id, kind, target_site, target_recipient, message_id, payload_json, attempts
             FROM fed_outbox
             WHERE site_id = $1 AND status = 'pending' AND next_attempt_at <= $2
             ORDER BY created_at ASC
             LIMIT 64",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .fetch_all(self.db.pool())
        .await?;

        let mut delivered = 0usize;
        let mut retried = 0usize;
        let mut failed = 0usize;

        for row in rows {
            let outbox_id: String = row.get(0);
            let kind: String = row.get(1);
            let target_site: String = row.get(2);
            let target_recipient: String = row.get(3);
            let message_id: String = row.get(4);
            let payload_json = parse_json(row.get::<&str, _>(5))?;
            let attempts: i32 = row.get(6);

            let peer = match self.resolve_peer_site(&target_site).await {
                Ok(p) if !p.blocked => p,
                Ok(_) => {
                    self.mark_outbox_permanent_failure(
                        &outbox_id,
                        &message_id,
                        &target_recipient,
                        "Target site is blocked",
                    )
                    .await?;
                    failed += 1;
                    continue;
                }
                Err(err) => {
                    self.schedule_outbox_retry(&outbox_id, attempts, &err.to_string())
                        .await?;
                    retried += 1;
                    continue;
                }
            };

            let endpoint = peer.endpoint.trim_end_matches('/');
            let url = match kind.as_str() {
                "envelope" => format!("{endpoint}/fed/v1/inbox"),
                "control" => format!("{endpoint}/fed/v1/peer/control"),
                "receipt" => format!("{endpoint}/fed/v1/peer/receipt"),
                _ => {
                    self.mark_outbox_permanent_failure(
                        &outbox_id,
                        &message_id,
                        &target_recipient,
                        "Unknown outbox kind",
                    )
                    .await?;
                    failed += 1;
                    continue;
                }
            };

            let http_client = match self.http_client_for_spiffe_path(&format!("/site/{target_site}")) {
                Ok(c) => c,
                Err(err) => {
                    self.schedule_outbox_retry(&outbox_id, attempts, &err.to_string())
                        .await?;
                    retried += 1;
                    continue;
                }
            };
            let resp = http_client
                .post(&url)
                .header("x-misakas-peer-site", self.site_id())
                .json(&payload_json)
                .send()
                .await;

            match resp {
                Ok(r) if r.status().is_success() => {
                    if kind == "envelope" {
                        match r.json::<DeliveryReceipt>().await {
                            Ok(receipt) => {
                                let mut tx = self.db.begin_write().await?;
                                sqlx::query(
                                    "UPDATE fed_outbox
                                     SET status = 'delivered', attempts = attempts + 1,
                                         last_error = NULL,
                                         updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                                     WHERE id = $1",
                                )
                                .bind(&outbox_id)
                                .execute(&mut *tx)
                                .await?;
                                Self::apply_receipt_to_origin_delivery_tx(
                                    &mut *tx,
                                    self.site_id(),
                                    &message_id,
                                    &target_recipient,
                                    &receipt,
                                )
                                .await?;
                                tx.commit().await?;
                                delivered += 1;
                            }
                            Err(err) => {
                                // Acknowledgement body corrupted / lost: retry same envelope!
                                // Destination deduplicates by (origin_site, message_id, local_recipient).
                                self.schedule_outbox_retry(
                                    &outbox_id,
                                    attempts,
                                    &format!("Invalid receipt body: {err}"),
                                )
                                .await?;
                                retried += 1;
                            }
                        }
                    } else {
                        sqlx::query(
                            "UPDATE fed_outbox
                             SET status = 'delivered', attempts = attempts + 1,
                                 last_error = NULL,
                                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                             WHERE id = $1",
                        )
                        .bind(&outbox_id)
                        .execute(self.db.pool())
                        .await?;
                        delivered += 1;
                    }
                }
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    let err_msg = format!("Peer returned HTTP {status}: {body}");
                    if status.is_client_error() && status.as_u16() != 429 && status.as_u16() != 408 {
                        // Permanent 4xx rejection (e.g. 400/403/404/409). Never reroute to another site.
                        self.mark_outbox_permanent_failure(
                            &outbox_id,
                            &message_id,
                            &target_recipient,
                            &err_msg,
                        )
                        .await?;
                        failed += 1;
                    } else {
                        self.schedule_outbox_retry(&outbox_id, attempts, &err_msg)
                            .await?;
                        retried += 1;
                    }
                }
                Err(err) => {
                    // Network failure / timeout / dropped ack: retry against the SAME target site.
                    self.schedule_outbox_retry(
                        &outbox_id,
                        attempts,
                        &format!("Transport error: {err}"),
                    )
                    .await?;
                    retried += 1;
                }
            }
        }

        Ok((delivered, retried, failed))
    }

    async fn schedule_outbox_retry(
        &self,
        outbox_id: &str,
        attempts: i32,
        error: &str,
    ) -> FedResult<()> {
        // Fast initial retry (200ms -> 400ms -> 800ms ... capped at 30s) so dropped acks
        // recover quickly in both production and multi-site tests.
        let shift = attempts.clamp(0, 8) as u32;
        let delay_ms = (200i64.saturating_mul(1i64 << shift)).min(30_000);
        sqlx::query(
            "UPDATE fed_outbox
             SET attempts = attempts + 1,
                 next_attempt_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER) + $2,
                 last_error = $3,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(outbox_id)
        .bind(delay_ms)
        .bind(error)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    async fn mark_outbox_permanent_failure(
        &self,
        outbox_id: &str,
        message_id: &str,
        target_recipient: &str,
        error: &str,
    ) -> FedResult<()> {
        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE fed_outbox
             SET status = 'failed_permanent', attempts = attempts + 1,
                 last_error = $2,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(outbox_id)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE fed_origin_deliveries
             SET status = 'rejected', last_error = $4,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND message_id = $2 AND recipient_address = $3
               AND status = 'pending_delivery'",
        )
        .bind(self.site_id())
        .bind(message_id)
        .bind(target_recipient)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
