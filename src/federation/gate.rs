//! Human stop-control gate (`docs/harness-design.md` Section 4).
//!
//! Ordinary mail proceeds without calling a human or an approval service.
//! A human can:
//! - **Pause a sender** at its home site (holds outbound mail before dispatch; does not unsend
//!   already-dispatched mail or undo a running tool call).
//! - **Hold a particular message** before dispatch (outbound) or before admission (inbound).
//!
//! The site owns the hold; a bridge presents it and submits an authenticated human decision
//! bound to the exact `(revision, content_hash, recipients_hash, attachments_hash)`.
//! Changing the content invalidates any prior release. A bridge outage leaves held mail held
//! and ordinary mail flowing.

use crate::federation::FederationEngine;
use crate::federation::blobs::INLINE_ATTACHMENT_THRESHOLD_BYTES;
use crate::federation::db::{ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::mail::PeerInboxPayload;
use crate::federation::types::{
    Actor, Address, AttachmentUpload, Envelope, FedError, FedResult, SignedEnvelope,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldRecord {
    pub id: Uuid,
    pub direction: String,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_delivery_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_request_id: Option<Uuid>,
    pub target_address: Address,
    pub revision: i32,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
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
    pub revision: i32,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldDecisionResponse {
    pub hold: HoldRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admitted_turn_id: Option<Uuid>,
    pub dispatched_remote: bool,
}

impl FederationEngine {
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

    /// Place a manual inbound hold on an already-delivered waiting request before admission.
    pub async fn hold_waiting_request(
        &self,
        human: &Actor,
        request_id: Uuid,
        reason: &str,
    ) -> FedResult<HoldRecord> {
        if !human.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may place a hold".into(),
            ));
        }
        let req_id_str = request_id.to_string();
        let mut tx = self.db.begin_write().await?;
        let row = sqlx::query(
            "SELECT status, message_id, target_address, current_revision,
                    effective_content_hash, recipients_hash, effective_attachments_hash
             FROM fed_pending_requests
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Pending request {request_id} not found")))?;

        let status: String = row.get(0);
        if status != "waiting" {
            return Err(FedError::conflict(format!(
                "Cannot place hold on request in status '{status}'"
            )));
        }
        let message_id: String = row.get(1);
        let target_address: String = row.get(2);
        let revision: i32 = row.get(3);
        let content_hash: String = row.get(4);
        let recipients_hash: String = row.get(5);
        let attachments_hash: String = row.get(6);

        sqlx::query(
            "UPDATE fed_pending_requests
             SET status = 'held', updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1",
        )
        .bind(&req_id_str)
        .execute(&mut *tx)
        .await?;

        let hold_id = Uuid::new_v4();
        let hold_id_str = hold_id.to_string();
        let created_ms: i64 = sqlx::query_scalar(
            "INSERT INTO fed_holds
                (id, site_id, direction, message_id, pending_request_id, target_address,
                 revision, content_hash, recipients_hash, attachments_hash, reason, status)
             VALUES ($1, $2, 'inbound', $3, $4, $5, $6, $7, $8, $9, $10, 'pending')
             RETURNING created_at",
        )
        .bind(&hold_id_str)
        .bind(self.site_id())
        .bind(&message_id)
        .bind(&req_id_str)
        .bind(&target_address)
        .bind(revision)
        .bind(&content_hash)
        .bind(&recipients_hash)
        .bind(&attachments_hash)
        .bind(reason)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(HoldRecord {
            id: hold_id,
            direction: "inbound".into(),
            message_id,
            origin_delivery_id: None,
            pending_request_id: Some(request_id),
            target_address: Address::from_str(&target_address)?,
            revision,
            content_hash,
            recipients_hash,
            attachments_hash,
            reason: reason.to_owned(),
            status: "pending".into(),
            decided_by: None,
            decided_at: None,
            created_at: ms_to_dt(created_ms),
        })
    }

    /// List holds owned by this site (used by a human UI or approval bridge).
    pub async fn list_holds(&self, status_filter: Option<&str>) -> FedResult<Vec<HoldRecord>> {
        let rows = if let Some(status) = status_filter {
            sqlx::query(
                "SELECT id, direction, message_id, origin_delivery_id, pending_request_id,
                        target_address, revision, content_hash, recipients_hash, attachments_hash,
                        reason, status, decided_by, decided_at, created_at
                 FROM fed_holds
                 WHERE site_id = $1 AND status = $2
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .bind(status)
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT id, direction, message_id, origin_delivery_id, pending_request_id,
                        target_address, revision, content_hash, recipients_hash, attachments_hash,
                        reason, status, decided_by, decided_at, created_at
                 FROM fed_holds
                 WHERE site_id = $1
                 ORDER BY created_at ASC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        };
        let mut holds = Vec::with_capacity(rows.len());
        for row in rows {
            let origin_delivery_id = row
                .get::<Option<String>, _>(3)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let pending_request_id = row
                .get::<Option<String>, _>(4)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let decided_at = row.get::<Option<i64>, _>(13).map(ms_to_dt);
            holds.push(HoldRecord {
                id: parse_uuid(row.get::<&str, _>(0))?,
                direction: row.get(1),
                message_id: row.get(2),
                origin_delivery_id,
                pending_request_id,
                target_address: Address::from_str(row.get::<&str, _>(5))?,
                revision: row.get(6),
                content_hash: row.get(7),
                recipients_hash: row.get(8),
                attachments_hash: row.get(9),
                reason: row.get(10),
                status: row.get(11),
                decided_by: row.get(12),
                decided_at,
                created_at: ms_to_dt(row.get(14)),
            });
        }
        Ok(holds)
    }

    /// Submit an authenticated human decision on a hold, strictly bound to exact
    /// `(revision, content_hash, recipients_hash, attachments_hash)`.
    ///
    /// - Releasing outbound mail means *may send* (dispatches locally or enqueues outbox).
    /// - Releasing inbound mail means *may admit* (sets waiting and invokes `try_admit_next`).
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
        let hold_id_str = hold_id.to_string();

        // Prefetch any small inline attachments from OpenDAL BEFORE opening SQLite's write lock
        // when releasing an outbound hold.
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

        let row = sqlx::query(
            "SELECT direction, message_id, origin_delivery_id, pending_request_id,
                    target_address, revision, content_hash, recipients_hash,
                    attachments_hash, reason, status, created_at
             FROM fed_holds
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&hold_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Hold {hold_id} not found")))?;

        let direction: String = row.get(0);
        let message_id: String = row.get(1);
        let origin_delivery_id_str: Option<String> = row.get(2);
        let origin_delivery_id = origin_delivery_id_str.as_deref().map(parse_uuid).transpose()?;
        let pending_request_id_str: Option<String> = row.get(3);
        let pending_request_id = pending_request_id_str.as_deref().map(parse_uuid).transpose()?;
        let target_address_str: String = row.get(4);
        let hold_revision: i32 = row.get(5);
        let hold_content_hash: String = row.get(6);
        let hold_recipients_hash: String = row.get(7);
        let hold_attachments_hash: String = row.get(8);
        let reason: String = row.get(9);
        let status: String = row.get(10);
        let created_at = ms_to_dt(row.get(11));

        if status != "pending" {
            return Err(FedError::conflict(format!(
                "Hold {hold_id} is no longer pending (status: {status})"
            )));
        }

        // Verify the decision is bound to the exact revision, content, recipients, and attachments!
        if decision.revision != hold_revision
            || decision.content_hash != hold_content_hash
            || decision.recipients_hash != hold_recipients_hash
            || decision.attachments_hash != hold_attachments_hash
        {
            return Err(FedError::conflict(
                "Decision hashes or revision do not match the held content; release rejected",
            ));
        }

        // For inbound holds, double-check that the pending request itself still matches!
        if let Some(req_id_str) = pending_request_id_str.as_deref() {
            let pr = sqlx::query(
                "SELECT current_revision, effective_content_hash, recipients_hash,
                        effective_attachments_hash, status
                 FROM fed_pending_requests WHERE id = $1",
            )
            .bind(req_id_str)
            .fetch_one(&mut *tx)
            .await?;
            let pr_rev: i32 = pr.get(0);
            let pr_hash: String = pr.get(1);
            let pr_recip: String = pr.get(2);
            let pr_att: String = pr.get(3);
            let pr_status: String = pr.get(4);
            if pr_status != "held"
                || pr_rev != decision.revision
                || pr_hash != decision.content_hash
                || pr_recip != decision.recipients_hash
                || pr_att != decision.attachments_hash
            {
                return Err(FedError::conflict(
                    "Pending request changed since hold was created; release invalidated",
                ));
            }
        }

        let new_status = match decision.action {
            HoldDecisionAction::Release => "released",
            HoldDecisionAction::Reject => "rejected",
        };
        let decider = human.address.as_canonical();
        let decided_ms: i64 = sqlx::query_scalar(
            "UPDATE fed_holds
             SET status = $2, decided_by = $3,
                 decided_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE id = $1
             RETURNING decided_at",
        )
        .bind(&hold_id_str)
        .bind(new_status)
        .bind(&decider)
        .fetch_one(&mut *tx)
        .await?;
        let decided_at = ms_to_dt(decided_ms);

        let mut admitted_turn_id = None;
        let mut dispatched_remote = false;

        match (direction.as_str(), decision.action) {
            ("inbound", HoldDecisionAction::Release) => {
                if let Some(req_id_str) = pending_request_id_str.as_deref() {
                    sqlx::query(
                        "UPDATE fed_pending_requests
                         SET status = 'waiting',
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE id = $1 AND status = 'held'",
                    )
                    .bind(req_id_str)
                    .execute(&mut *tx)
                    .await?;
                    // Releasing inbound mail means *may admit*: run the single admission operation.
                    let (admitted, pushed_receipt) = self
                        .try_admit_next_tx(&mut *tx, &target_address_str, true)
                        .await?;
                    admitted_turn_id = admitted;
                    if pushed_receipt {
                        dispatched_remote = true;
                    }
                }
            }
            ("inbound", HoldDecisionAction::Reject) => {
                if let Some(req_id_str) = pending_request_id_str.as_deref() {
                    sqlx::query(
                        "UPDATE fed_pending_requests
                         SET status = 'rejected',
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE id = $1",
                    )
                    .bind(req_id_str)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            ("outbound", HoldDecisionAction::Release) => {
                if let Some(delivery_id_str) = origin_delivery_id_str.as_deref() {
                    let del = sqlx::query(
                        "SELECT recipient_address, recipient_site, role
                         FROM fed_origin_deliveries WHERE id = $1",
                    )
                    .bind(delivery_id_str)
                    .fetch_one(&mut *tx)
                    .await?;
                    let recip_str: String = del.get(0);
                    let recip_site: String = del.get(1);
                    let role: String = del.get(2);
                    let recip_addr = Address::from_str(&recip_str)?;

                    // Reload immutable signed envelope and verified attachment bytes.
                    let env_row = sqlx::query(
                        "SELECT content_hash, envelope_json, signature_b64
                         FROM fed_envelopes
                         WHERE site_id = $1 AND origin_site = $1 AND message_id = $2",
                    )
                    .bind(self.site_id())
                    .bind(&message_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    let content_hash: String = env_row.get(0);
                    let env_json = parse_json(env_row.get::<&str, _>(1))?;
                    let signature_b64: String = env_row.get(2);
                    let envelope: Envelope =
                        serde_json::from_value(env_json).map_err(anyhow::Error::from)?;
                    let signed = SignedEnvelope {
                        envelope: envelope.clone(),
                        content_hash,
                        signature_b64,
                    };

                    if recip_site == self.site_id() {
                        let receipt = self
                            .record_delivery_tx(&mut *tx, &signed, &recip_addr, &role)
                            .await?;
                        admitted_turn_id = receipt.admitted_turn_id;
                        Self::apply_receipt_to_origin_delivery_tx(
                            &mut *tx,
                            self.site_id(),
                            &message_id,
                            &recip_str,
                            &receipt,
                        )
                        .await?;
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
                        .bind(delivery_id_str)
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
                        .bind(&message_id)
                        .bind(&payload_json)
                        .execute(&mut *tx)
                        .await?;
                        dispatched_remote = true;
                    }
                }
            }
            ("outbound", HoldDecisionAction::Reject) => {
                if let Some(delivery_id_str) = origin_delivery_id_str.as_deref() {
                    sqlx::query(
                        "UPDATE fed_origin_deliveries
                         SET status = 'rejected', last_error = 'Rejected by human gate',
                             updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                         WHERE id = $1",
                    )
                    .bind(delivery_id_str)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            _ => {}
        }

        tx.commit().await?;
        if dispatched_remote {
            self.notify_outbox();
        }
        if admitted_turn_id.is_some() {
            self.notify_turn_queued();
        }

        Ok(HoldDecisionResponse {
            hold: HoldRecord {
                id: hold_id,
                direction,
                message_id,
                origin_delivery_id,
                pending_request_id,
                target_address: Address::from_str(&target_address_str)?,
                revision: hold_revision,
                content_hash: hold_content_hash,
                recipients_hash: hold_recipients_hash,
                attachments_hash: hold_attachments_hash,
                reason,
                status: new_status.into(),
                decided_by: Some(decider),
                decided_at: Some(decided_at),
                created_at,
            },
            admitted_turn_id,
            dispatched_remote,
        })
    }
}
