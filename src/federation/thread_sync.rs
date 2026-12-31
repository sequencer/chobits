//! Chobits v3 Federation Thread Protocol (`docs/server-spec.md` §3, §4, §5).
//!
//! Handles signed `ThreadOpPayload` verification, `(origin_site, operation_id)` idempotency,
//! contiguous home revisions (`thread_revisions`), atomic replica snapshot/delta sync,
//! remote invitations, member removal/revocation fencing, wake delivery, run updates,
//! remote worker catalogs, agent provisioning, and thread-scoped streaming blob fetches.

use crate::federation::FederationEngine;
use crate::federation::blobs::validate_digest;
use crate::federation::crypto::{
    canonical_hash, extract_raw_json_member, sha256_hex, verify_signed_thread_op_verbatim,
};
use crate::federation::db::{dt_to_ms, parse_json, parse_uuid, to_json};
use crate::federation::gate::HoldEventNotice;
use crate::federation::service_boundaries::{SharePeerFetchReq, ShareService};
use crate::federation::studio_replay::EventAudience;
use crate::federation::studio_store::InvitationEventNotice;
use crate::federation::types::{
    Actor, Address, AgentAccessDecision, AttachmentManifest, FedError, FedResult,
    PROTOCOL_VERSION, RevisionChange, RevisionEffect, SignedThreadReceipt, ThreadOpPayload,
    ThreadReceiptPayload, ThreadRef, ThreadRole, new_uuid_v4,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;
use uuid::Uuid;

const DELTA_PAGE_LIMIT: i64 = 200;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

enum PeerOpLookup {
    Missing,
    Pending(SignedThreadReceipt),
    Terminal(SignedThreadReceipt),
}

fn is_deferrable_blob_fetch_error(err: &FedError) -> bool {
    match err {
        FedError::Unavailable(_) | FedError::UnavailableWithDetails { .. } => true,
        FedError::BadRequest(_)
        | FedError::BadRequestWithDetails { .. }
        | FedError::Unauthorized(_)
        | FedError::UnauthorizedWithDetails { .. }
        | FedError::Forbidden(_)
        | FedError::ForbiddenWithDetails { .. }
        | FedError::NotFound(_)
        | FedError::Gone(_)
        | FedError::Conflict { .. }
        | FedError::PayloadTooLarge(_) => false,
        FedError::Internal(_) => true,
    }
}

/// Verify a raw JSON request body as a `SignedThreadOp` against the pinned peer matching `mTLS_peer_site`.
pub async fn verify_incoming_thread_op(
    engine: &FederationEngine,
    raw_body: &str,
    mtls_peer_site: Option<&str>,
) -> FedResult<(ThreadOpPayload, String)> {
    let raw_payload = extract_raw_json_member(raw_body, "payload")?
        .ok_or_else(|| FedError::BadRequest("Missing 'payload' in signed thread op".into()))?;
    let wrapper: Value = serde_json::from_str(raw_body)
        .map_err(|e| FedError::BadRequest(format!("Invalid JSON in signed thread op: {e}")))?;
    let sig_b64 = wrapper
        .get("signature_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| FedError::BadRequest("Missing 'signature_b64' in signed thread op".into()))?;

    let unverified: ThreadOpPayload = serde_json::from_str(&raw_payload)
        .map_err(|e| FedError::BadRequest(format!("Malformed ThreadOpPayload: {e}")))?;
    unverified
        .validate()
        .map_err(|e| FedError::BadRequest(e.to_string()))?;

    if let Some(peer_site) = mtls_peer_site
        && peer_site != unverified.origin_site
    {
        return Err(FedError::Forbidden(format!(
            "mTLS peer '{peer_site}' conflicts with origin_site '{}'",
            unverified.origin_site
        )));
    }
    if unverified.destination_site != engine.site_id() {
        return Err(FedError::BadRequest(format!(
            "Operation destination_site '{}' does not match local site '{}'",
            unverified.destination_site,
            engine.site_id()
        )));
    }

    let pinned = engine.require_pinned_peer(&unverified.origin_site).await?;
    if pinned.blocked {
        return Err(FedError::Forbidden(format!(
            "Peer site '{}' is blocked",
            unverified.origin_site
        )));
    }

    verify_signed_thread_op_verbatim(&raw_payload, sig_b64, &pinned.public_key_b64)
        .map_err(|e| FedError::Unauthorized(format!("Invalid ThreadOp signature: {e}")))
}

impl FederationEngine {
    /// Ensure a pinned peer explicitly advertises v3 protocol support inside an existing tx (R18, S §8.3).
    /// Fails closed on missing peer site row, malformed JSON, unversioned capabilities, or version < 3.
    pub(crate) async fn require_peer_supports_v3_tx(
        &self,
        tx: &mut SqliteConnection,
        peer_site: &str,
    ) -> FedResult<()> {
        if peer_site == self.site_id() {
            return Ok(());
        }
        let features_raw: Option<String> = sqlx::query_scalar(
            "SELECT features FROM peer_sites WHERE site_id = $1 AND remote_site_id = $2",
        )
        .bind(self.site_id())
        .bind(peer_site)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(raw) = features_raw else {
            return Err(FedError::with_code(
                426,
                "unsupported_protocol_version",
                format!(
                    "Peer site '{peer_site}' has no recorded v{PROTOCOL_VERSION} capability metadata"
                ),
                json!({ "reason": "missing_capabilities", "peer_site": peer_site })
                    .as_object()
                    .cloned(),
            ));
        };
        let features: crate::federation::types::SiteFeatures = match serde_json::from_str(&raw) {
            Ok(f) => f,
            Err(err) => {
                return Err(FedError::with_code(
                    426,
                    "unsupported_protocol_version",
                    format!(
                        "Peer site '{peer_site}' has malformed capability metadata: {err}"
                    ),
                    json!({ "reason": "malformed_capabilities", "peer_site": peer_site })
                        .as_object()
                        .cloned(),
                ));
            }
        };
        match features.protocol_version {
            Some(ver) if ver >= PROTOCOL_VERSION => Ok(()),
            Some(ver) => Err(FedError::with_code(
                426,
                "unsupported_protocol_version",
                format!(
                    "Peer site '{peer_site}' advertises protocol_version {ver}, requiring v{PROTOCOL_VERSION}"
                ),
                json!({
                    "reason": "protocol_too_old",
                    "peer_site": peer_site,
                    "peer_protocol_version": ver,
                    "required_protocol_version": PROTOCOL_VERSION,
                })
                .as_object()
                .cloned(),
            )),
            None => Err(FedError::with_code(
                426,
                "unsupported_protocol_version",
                format!(
                    "Peer site '{peer_site}' does not declare protocol_version (requiring v{PROTOCOL_VERSION})"
                ),
                json!({ "reason": "unversioned_capabilities", "peer_site": peer_site })
                    .as_object()
                    .cloned(),
            )),
        }
    }

    /// Ensure a pinned peer explicitly advertises v3 protocol support (R18, S §8.3).
    pub(crate) async fn require_peer_supports_v3(&self, peer_site: &str) -> FedResult<()> {
        if peer_site == self.site_id() {
            return Ok(());
        }
        let mut conn = self.db.pool().acquire().await?;
        self.require_peer_supports_v3_tx(&mut conn, peer_site).await
    }

    /// Background sync catch-up sweep for remote threads needing snapshots or retries (Finding 17).
    pub(crate) async fn run_due_remote_syncs(&self) -> bool {
        let now_ms = dt_to_ms(Utc::now());
        let rows = match sqlx::query(
            "SELECT home_site, thread_id, needs_snapshot
             FROM threads
             WHERE site_id = $1 AND home_site != $1 AND sync_state != 'revoked'
               AND (needs_snapshot != 0 OR (next_sync_at IS NOT NULL AND next_sync_at <= $2))
             ORDER BY COALESCE(next_sync_at, 0) ASC
             LIMIT 16",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .fetch_all(self.db.pool())
        .await
        {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(site = self.site_id(), error = %err, "Failed querying due remote syncs");
                return true;
            }
        };

        let mut had_err = false;
        for r in rows {
            let home_site: String = match r.try_get("home_site") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let thread_id: String = match r.try_get("thread_id") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let force_snapshot: bool = r.try_get::<i64, _>("needs_snapshot").unwrap_or(0) != 0;
            let tref = ThreadRef {
                home_site,
                thread_id,
            };
            if let Err(err) = self
                .sync_remote_thread_with_mode(&tref, force_snapshot)
                .await
            {
                had_err = true;
                let backoff_ms = dt_to_ms(Utc::now()) + 2_000;
                let _ = sqlx::query(
                    "UPDATE threads SET sync_state = CASE WHEN sync_state = 'revoked' THEN 'revoked' ELSE 'stale' END,
                         next_sync_at = $4
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(backoff_ms)
                .execute(self.db.pool())
                .await;
                tracing::debug!(thread = %tref, error = %err, "Remote sync catch-up deferred");
            }
        }
        had_err
    }

    /// Emit a `"runs"` `RevisionEffect` on the thread's home site for a wake's current `thread_runs` row (Finding 16).
    pub(crate) async fn record_home_run_update_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        wake_id: &str,
    ) -> FedResult<Option<u64>> {
        if thread.home_site != self.site_id() {
            return Ok(None);
        }
        let rrow = sqlx::query(
            "SELECT run_id, wake_id, membership_id, kind, agent, executing_site,
                    triggered_by_seq, hop_depth, status, publication_status, started_at,
                    finished_at, duration, summary, produced_post_seq
             FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(wake_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = rrow else {
            return Ok(None);
        };
        let rid: String = r.try_get("run_id")?;
        let change = self
            .append_home_revision_tx(
                tx,
                thread,
                vec![RevisionEffect {
                    collection: "runs".into(),
                    key: rid.clone(),
                    value: json!({
                        "run_id": rid,
                        "wake_id": r.try_get::<Option<String>, _>("wake_id")?,
                        "membership_id": r.try_get::<Option<String>, _>("membership_id")?,
                        "kind": r.try_get::<String, _>("kind")?,
                        "agent": r.try_get::<String, _>("agent")?,
                        "executing_site": r.try_get::<String, _>("executing_site")?,
                        "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                        "hop_depth": r.try_get::<i64, _>("hop_depth")?,
                        "status": r.try_get::<String, _>("status")?,
                        "publication_status": r.try_get::<Option<String>, _>("publication_status")?,
                        "started_at": r.try_get::<String, _>("started_at")?,
                        "finished_at": r.try_get::<Option<String>, _>("finished_at")?,
                        "duration": r.try_get::<String, _>("duration")?,
                        "summary": r.try_get::<String, _>("summary")?,
                        "produced_post_seq": r.try_get::<Option<i64>, _>("produced_post_seq")?,
                    }),
                }],
                &[],
            )
            .await?;
        Ok(Some(change.revision))
    }

    /// Sign a `ThreadReceiptPayload` and optionally persist `(origin_site, operation_id)` idempotency.
    /// When settling a previously `'pending'` operation, atomically replaces the pending receipt with
    /// the terminal receipt and clears `pending_op_json` while keeping already-terminal rows immutable.
    pub(crate) async fn commit_and_sign_receipt_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        operation_id: Uuid,
        request_hash: &str,
        status: &str,
        revision: Option<u64>,
        result: Value,
        store_idempotency: bool,
    ) -> FedResult<SignedThreadReceipt> {
        let receipt = self.identity.sign_thread_receipt(ThreadReceiptPayload {
            version: PROTOCOL_VERSION,
            operation_id,
            origin_site: self.site_id().to_owned(),
            destination_site: origin_site.to_owned(),
            request_hash: request_hash.to_owned(),
            status: status.to_owned(),
            revision,
            result,
        })?;
        if store_idempotency {
            sqlx::query(
                "INSERT INTO peer_operations (
                    site_id, origin_site, operation_id, request_hash, status,
                    revision, receipt_json, pending_op_json, created_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8)
                 ON CONFLICT (site_id, origin_site, operation_id) DO UPDATE SET
                    status = excluded.status,
                    revision = excluded.revision,
                    receipt_json = excluded.receipt_json,
                    pending_op_json = NULL
                 WHERE peer_operations.status = 'pending'",
            )
            .bind(self.site_id())
            .bind(origin_site)
            .bind(operation_id.to_string())
            .bind(request_hash)
            .bind(status)
            .bind(revision.map(|r| r as i64))
            .bind(to_json(&receipt)?)
            .bind(dt_to_ms(Utc::now()))
            .execute(&mut *tx)
            .await?;
        }
        Ok(receipt)
    }

    /// Look up an existing `(origin_site, operation_id)` row, distinguishing pending vs terminal
    /// receipts and rejecting payload hash mismatches with `409 idempotency_conflict`.
    async fn lookup_peer_operation_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        operation_id: Uuid,
        request_hash: &str,
    ) -> FedResult<PeerOpLookup> {
        let row = sqlx::query(
            "SELECT request_hash, status, receipt_json FROM peer_operations
             WHERE site_id = $1 AND origin_site = $2 AND operation_id = $3",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(operation_id.to_string())
        .fetch_optional(&mut *tx)
        .await?;

        let Some(row) = row else {
            return Ok(PeerOpLookup::Missing);
        };
        let stored_hash: String = row.try_get("request_hash")?;
        if stored_hash != request_hash {
            return Err(FedError::with_code(
                409,
                "idempotency_conflict",
                "operation_id reused with different signed payload",
                None,
            ));
        }
        let status: String = row.try_get("status")?;
        let receipt_json: String = row.try_get("receipt_json")?;
        let receipt: SignedThreadReceipt = serde_json::from_str(&receipt_json)
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Corrupt stored receipt: {e}")))?;
        if status == "pending" {
            Ok(PeerOpLookup::Pending(receipt))
        } else {
            Ok(PeerOpLookup::Terminal(receipt))
        }
    }

    /// Look up an existing terminal `(origin_site, operation_id)` idempotency outcome.
    /// Returns 409 if the same `operation_id` is reused with a different `request_hash`.
    /// Returns `Ok(None)` for `'pending'` rows so callers may retry settling them.
    pub(crate) async fn check_peer_idempotency_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        operation_id: Uuid,
        request_hash: &str,
    ) -> FedResult<Option<SignedThreadReceipt>> {
        match self
            .lookup_peer_operation_tx(tx, origin_site, operation_id, request_hash)
            .await?
        {
            PeerOpLookup::Terminal(receipt) => Ok(Some(receipt)),
            PeerOpLookup::Pending(_) | PeerOpLookup::Missing => Ok(None),
        }
    }

    /// Atomically persist a `'pending'` peer operation receipt, its recoverable `pending_op_json`,
    /// and `blob_pending_holds` for any digests already materialized locally for this `operation_id`.
    async fn persist_pending_peer_submit(
        &self,
        op: &ThreadOpPayload,
        req_hash: &str,
        held_shas: &[String],
        reason: &str,
    ) -> FedResult<SignedThreadReceipt> {
        let op_json = to_json(op)?;
        let op_id_str = op.operation_id.hyphenated().to_string();
        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        match self
            .lookup_peer_operation_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            PeerOpLookup::Terminal(cached) => return Ok(cached),
            PeerOpLookup::Pending(existing) => {
                for sha in held_shas {
                    sqlx::query(
                        "INSERT OR IGNORE INTO blob_pending_holds (
                            site_id, operation_id, home_site, thread_id, sha256, created_at
                         ) VALUES ($1, $2, $3, $4, $5, $6)",
                    )
                    .bind(self.site_id())
                    .bind(&op_id_str)
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(sha)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query(
                    "UPDATE peer_operations
                     SET pending_op_json = COALESCE(pending_op_json, $4)
                     WHERE site_id = $1 AND origin_site = $2 AND operation_id = $3 AND status = 'pending'",
                )
                .bind(self.site_id())
                .bind(&op.origin_site)
                .bind(&op_id_str)
                .bind(&op_json)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(existing);
            }
            PeerOpLookup::Missing => {}
        }

        let receipt = self.identity.sign_thread_receipt(ThreadReceiptPayload {
            version: PROTOCOL_VERSION,
            operation_id: op.operation_id,
            origin_site: self.site_id().to_owned(),
            destination_site: op.origin_site.clone(),
            request_hash: req_hash.to_owned(),
            status: "pending".to_owned(),
            revision: None,
            result: json!({
                "committed_seq": null,
                "reason": reason,
            }),
        })?;

        sqlx::query(
            "INSERT INTO peer_operations (
                site_id, origin_site, operation_id, request_hash, status,
                revision, receipt_json, pending_op_json, created_at
             ) VALUES ($1, $2, $3, $4, 'pending', NULL, $5, $6, $7)",
        )
        .bind(self.site_id())
        .bind(&op.origin_site)
        .bind(&op_id_str)
        .bind(req_hash)
        .bind(to_json(&receipt)?)
        .bind(&op_json)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        for sha in held_shas {
            sqlx::query(
                "INSERT OR IGNORE INTO blob_pending_holds (
                    site_id, operation_id, home_site, thread_id, sha256, created_at
                 ) VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(self.site_id())
            .bind(&op_id_str)
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(sha)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(receipt)
    }

    async fn settle_pending_peer_op_rejected_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        operation_id: Uuid,
        req_hash: &str,
        reason: &str,
    ) -> FedResult<SignedThreadReceipt> {
        let op_id_str = operation_id.hyphenated().to_string();
        sqlx::query(
            "DELETE FROM blob_pending_holds WHERE site_id = $1 AND operation_id = $2",
        )
        .bind(self.site_id())
        .bind(&op_id_str)
        .execute(&mut *tx)
        .await?;
        self.commit_and_sign_receipt_tx(
            tx,
            origin_site,
            operation_id,
            req_hash,
            "rejected",
            None,
            json!({ "error": reason }),
            true,
        )
        .await
    }

    async fn settle_pending_peer_op_rejected(
        &self,
        origin_site: &str,
        operation_id: Uuid,
        req_hash: &str,
        reason: &str,
    ) -> FedResult<SignedThreadReceipt> {
        let mut tx = self.db.begin_write().await?;
        if let PeerOpLookup::Terminal(cached) = self
            .lookup_peer_operation_tx(&mut *tx, origin_site, operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }
        let receipt = self
            .settle_pending_peer_op_rejected_tx(&mut *tx, origin_site, operation_id, req_hash, reason)
            .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Append a contiguous revision to `thread_revisions`, advance `threads.current_revision`,
    /// and enqueue `/threads/changes` outbox operations for every distinct remote participating site.
    pub(crate) async fn append_home_revision_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        effects: Vec<RevisionEffect>,
        extra_notify_sites: &[String],
    ) -> FedResult<RevisionChange> {
        if thread.home_site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Cannot append home revision for non-home thread {thread} on site '{}'",
                self.site_id()
            )));
        }

        let row = sqlx::query(
            "SELECT current_revision FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread {thread} not found")))?;
        let prev_rev: i64 = row.try_get("current_revision")?;
        let next_rev = (prev_rev + 1) as u64;
        let committed_at = Utc::now();
        let committed_at_str = committed_at.to_rfc3339_opts(SecondsFormat::Micros, true);
        let effects_json = to_json(&effects)?;
        let effects_hash = canonical_hash(&effects)?;

        sqlx::query(
            "INSERT INTO thread_revisions (site_id, home_site, thread_id, revision, committed_at, effects_json, effects_hash)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(next_rev as i64)
        .bind(&committed_at_str)
        .bind(&effects_json)
        .bind(&effects_hash)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE threads SET current_revision = $4, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(next_rev as i64)
        .bind(&committed_at_str)
        .execute(&mut *tx)
        .await?;

        let change = RevisionChange {
            revision: next_rev,
            committed_at,
            effects,
        };

        let active_set: BTreeSet<String> = sqlx::query_scalar(
            "SELECT DISTINCT member_site FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND active = 1 AND member_site != $1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();

        let mut targets: BTreeSet<String> = active_set.clone();
        for s in extra_notify_sites {
            if s != self.site_id() {
                targets.insert(s.clone());
            }
        }

        for dest_site in targets {
            let body = if !active_set.contains(&dest_site) {
                let revoked_effects: Vec<RevisionEffect> = change
                    .effects
                    .iter()
                    .filter(|e| e.collection == "memberships" && e.value.is_null())
                    .cloned()
                    .collect();
                json!({
                    "final_revocation": true,
                    "changes": [{
                        "revision": change.revision,
                        "committed_at": change.committed_at,
                        "effects": revoked_effects,
                    }]
                })
            } else {
                json!({
                    "final_revocation": false,
                    "changes": [change]
                })
            };

            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: dest_site,
                thread: thread.clone(),
                actor: None,
                membership_id: None,
                kind: "changes".into(),
                issued_at: committed_at,
                body,
            };
            self.enqueue_peer_op_tx(tx, "/threads/changes", op).await?;
        }

        Ok(change)
    }

    /// Ensure a thread replica row exists locally for a joined remote `ThreadRef`.
    pub(crate) async fn ensure_replica_thread_row_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        title: &str,
        creator: &str,
        status: &str,
        iid: i64,
    ) -> FedResult<String> {
        if let Some(existing) = sqlx::query_scalar::<_, String>(
            "SELECT local_id FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            return Ok(existing);
        }

        let local_id = format!("rth-{}", new_uuid_v4().simple());
        let now = now_iso();
        sqlx::query(
            "INSERT INTO threads (
                local_id, site_id, home_site, thread_id, iid, title, status,
                creator, current_seq, current_revision, sync_state, last_synced_at,
                created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, 0, 'syncing', $9, $9, $9)",
        )
        .bind(&local_id)
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(iid)
        .bind(title)
        .bind(status)
        .bind(creator)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        Ok(local_id)
    }

    /// Verify a peer site currently holds an active membership on the given home thread.
    pub(crate) async fn site_has_active_membership_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        site: &str,
    ) -> FedResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND member_site = $4 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(site)
        .fetch_one(&mut *tx)
        .await?;
        Ok(count > 0)
    }

    /// Verify an actor's `membership_id` is currently active on the home thread and return its role.
    pub(crate) async fn require_active_membership_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        membership_id: Uuid,
        actor: &Address,
    ) -> FedResult<ThreadRole> {
        let row = sqlx::query(
            "SELECT member_site, member_account_id, role, active
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id.to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            FedError::Forbidden(format!(
                "Membership '{membership_id}' does not exist for thread {thread}"
            ))
        })?;

        let active: i64 = row.try_get("active")?;
        if active == 0 {
            return Err(FedError::with_code(
                403,
                "membership_revoked",
                format!("Membership '{membership_id}' has been revoked"),
                None,
            ));
        }
        let m_site: String = row.try_get("member_site")?;
        let m_id: String = row.try_get("member_account_id")?;
        let actor_id = actor
            .discriminator_id()
            .ok_or_else(|| FedError::Forbidden("Actor must be an account address".into()))?;
        if m_site != actor.site || m_id != actor_id {
            return Err(FedError::Forbidden(
                "Membership does not belong to actor".into(),
            ));
        }
        let role_str: String = row.try_get("role")?;
        ThreadRole::from_str(&role_str).map_err(FedError::Internal)
    }

    /// Build a complete thread snapshot for `/threads/sync` (excludes private session IDs,
    /// native frames, approval credentials, local paths, and personal state).
    pub(crate) async fn build_thread_snapshot_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
    ) -> FedResult<Value> {
        let trow = sqlx::query(
            "SELECT local_id, iid, project_id, title, status, creator, labels_json,
                    current_seq, current_revision, summary_agent, summary_author, summary,
                    summary_updated_at, summary_revision, summary_post_seq, created_at, updated_at
             FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread {thread} not found")))?;

        let revision: i64 = trow.try_get("current_revision")?;
        let thread_meta = json!({
            "home_site": thread.home_site,
            "thread_id": thread.thread_id,
            "iid": trow.try_get::<i64, _>("iid")?,
            "title": trow.try_get::<String, _>("title")?,
            "status": trow.try_get::<String, _>("status")?,
            "creator": trow.try_get::<String, _>("creator")?,
            "labels": parse_json(&trow.try_get::<String, _>("labels_json")?)?,
            "current_seq": trow.try_get::<i64, _>("current_seq")?,
            "current_revision": revision,
            "summary_agent": trow.try_get::<Option<String>, _>("summary_agent")?,
            "summary_author": trow.try_get::<Option<String>, _>("summary_author")?,
            "summary": trow.try_get::<String, _>("summary")?,
            "summary_updated_at": trow.try_get::<Option<String>, _>("summary_updated_at")?,
            "summary_revision": trow.try_get::<i64, _>("summary_revision")?,
            "summary_post_seq": trow.try_get::<i64, _>("summary_post_seq")?,
            "created_at": trow.try_get::<String, _>("created_at")?,
            "updated_at": trow.try_get::<String, _>("updated_at")?,
        });

        let mut memberships = Map::new();
        let mrows = sqlx::query(
            "SELECT membership_id, member_address, member_site, member_account_id, member_kind,
                    role, trigger_policy, active, admitted_revision, revoked_revision,
                    created_at, updated_at
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in mrows {
            let mid: String = r.try_get("membership_id")?;
            memberships.insert(
                mid.clone(),
                json!({
                    "membership_id": mid,
                    "member_address": r.try_get::<String, _>("member_address")?,
                    "member_site": r.try_get::<String, _>("member_site")?,
                    "member_account_id": r.try_get::<String, _>("member_account_id")?,
                    "member_kind": r.try_get::<String, _>("member_kind")?,
                    "role": r.try_get::<String, _>("role")?,
                    "trigger_policy": r.try_get::<String, _>("trigger_policy")?,
                    "active": true,
                    "admitted_revision": r.try_get::<i64, _>("admitted_revision")?,
                    "revoked_revision": r.try_get::<Option<i64>, _>("revoked_revision")?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                    "updated_at": r.try_get::<String, _>("updated_at")?,
                }),
            );
        }

        let mut posts = Map::new();
        let prows = sqlx::query(
            "SELECT seq, author, in_reply_to, body, mentions_json, attachments_json, silent, skipped_targets_json,
                    source_wake_id, hop_depth, is_agreement, reviewer, fused_into_seq,
                    fused_source_seqs_json, created_at
             FROM thread_posts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in prows {
            let seq: i64 = r.try_get("seq")?;
            posts.insert(
                seq.to_string(),
                json!({
                    "seq": seq,
                    "author": r.try_get::<String, _>("author")?,
                    "in_reply_to": r.try_get::<Option<i64>, _>("in_reply_to")?,
                    "body": r.try_get::<String, _>("body")?,
                    "mentions": parse_json(&r.try_get::<String, _>("mentions_json")?)?,
                    "silent": r.try_get::<bool, _>("silent")?,
                    "skipped_targets": parse_json(&r.try_get::<String, _>("skipped_targets_json")?)?,
                    "attachments": parse_json(&r.try_get::<String, _>("attachments_json")?)?,
                    "source_wake_id": r.try_get::<Option<String>, _>("source_wake_id")?,
                    "hop_depth": r.try_get::<i64, _>("hop_depth")?,
                    "is_agreement": r.try_get::<i64, _>("is_agreement")? != 0,
                    "reviewer": r.try_get::<Option<String>, _>("reviewer")?,
                    "fused_into_seq": r.try_get::<Option<i64>, _>("fused_into_seq")?,
                    "fused_source_seqs": parse_json(&r.try_get::<String, _>("fused_source_seqs_json")?)?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                }),
            );
        }

        let mut post_edits = Map::new();
        let erows = sqlx::query(
            "SELECT post_seq, edit_seq, revision, editor, body, mentions_json,
                    attachments_json, silent, skipped_targets_json, created_at
             FROM thread_post_edits
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
             ORDER BY post_seq ASC, edit_seq ASC",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in erows {
            let post_seq: i64 = r.try_get("post_seq")?;
            let edit_seq: i64 = r.try_get("edit_seq")?;
            post_edits.insert(
                format!("{post_seq}:{edit_seq}"),
                json!({
                    "post_seq": post_seq,
                    "edit_seq": edit_seq,
                    "revision": r.try_get::<i64, _>("revision")?,
                    "editor": r.try_get::<String, _>("editor")?,
                    "body": r.try_get::<String, _>("body")?,
                    "mentions": parse_json(&r.try_get::<String, _>("mentions_json")?)?,
                    "attachments": parse_json(&r.try_get::<String, _>("attachments_json")?)?,
                    "silent": r.try_get::<bool, _>("silent")?,
                    "skipped_targets": parse_json(&r.try_get::<String, _>("skipped_targets_json")?)?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                }),
            );
        }

        let mut runs = Map::new();
        let rrows = sqlx::query(
            "SELECT run_id, wake_id, membership_id, kind, agent, executing_site,
                    triggered_by_seq, hop_depth, status, publication_status, started_at,
                    finished_at, duration, summary, produced_post_seq
             FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in rrows {
            let rid: String = r.try_get("run_id")?;
            runs.insert(
                rid.clone(),
                json!({
                    "run_id": rid,
                    "wake_id": r.try_get::<Option<String>, _>("wake_id")?,
                    "membership_id": r.try_get::<Option<String>, _>("membership_id")?,
                    "kind": r.try_get::<String, _>("kind")?,
                    "agent": r.try_get::<String, _>("agent")?,
                    "executing_site": r.try_get::<String, _>("executing_site")?,
                    "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                    "hop_depth": r.try_get::<i64, _>("hop_depth")?,
                    "status": r.try_get::<String, _>("status")?,
                    "publication_status": r.try_get::<Option<String>, _>("publication_status")?,
                    "started_at": r.try_get::<String, _>("started_at")?,
                    "finished_at": r.try_get::<Option<String>, _>("finished_at")?,
                    "duration": r.try_get::<String, _>("duration")?,
                    "summary": r.try_get::<String, _>("summary")?,
                    "produced_post_seq": r.try_get::<Option<i64>, _>("produced_post_seq")?,
                }),
            );
        }

        let mut reservations = Map::new();
        let srows = sqlx::query(
            "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, trigger_policy, reason,
                    requester_address, requester_is_human, triggered_by_seq, source_wake_id,
                    source_hop_depth, status, materialized_membership_id, decided_by, decided_at,
                    decision_note, created_at, updated_at
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in srows {
            let sid: String = r.try_get("id")?;
            reservations.insert(
                sid.clone(),
                json!({
                    "id": sid,
                    "agent_id": r.try_get::<String, _>("agent_id")?,
                    "address": r.try_get::<String, _>("address")?,
                    "name": r.try_get::<String, _>("name")?,
                    "display_name": r.try_get::<String, _>("display_name")?,
                    "worker_address": r.try_get::<String, _>("worker_address")?,
                    "target_site": r.try_get::<String, _>("target_site")?,
                    "harness": r.try_get::<String, _>("harness")?,
                    "model": r.try_get::<String, _>("model")?,
                    "reasoning_effort": r.try_get::<Option<String>, _>("reasoning_effort")?,
                    "sandbox_mode": r.try_get::<String, _>("sandbox_mode")?,
                    "trigger_policy": r.try_get::<String, _>("trigger_policy")?,
                    "reason": r.try_get::<String, _>("reason")?,
                    "requester_address": r.try_get::<String, _>("requester_address")?,
                    "requester_is_human": r.try_get::<i64, _>("requester_is_human")? != 0,
                    "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                    "source_wake_id": r.try_get::<Option<String>, _>("source_wake_id")?,
                    "source_hop_depth": r.try_get::<i64, _>("source_hop_depth")?,
                    "status": r.try_get::<String, _>("status")?,
                    "materialized_membership_id": r.try_get::<Option<String>, _>("materialized_membership_id")?,
                    "decided_by": r.try_get::<Option<String>, _>("decided_by")?,
                    "decided_at": r.try_get::<Option<String>, _>("decided_at")?,
                    "decision_note": r.try_get::<Option<String>, _>("decision_note")?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                    "updated_at": r.try_get::<String, _>("updated_at")?,
                }),
            );
        }

        let mut events = Map::new();
        let erows = sqlx::query(
            "SELECT id, revision, actor, action, detail, created_at
             FROM thread_events
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for r in erows {
            let eid: String = r.try_get("id")?;
            events.insert(
                eid.clone(),
                json!({
                    "id": eid,
                    "revision": r.try_get::<i64, _>("revision")?,
                    "actor": r.try_get::<String, _>("actor")?,
                    "action": r.try_get::<String, _>("action")?,
                    "detail": r.try_get::<Option<String>, _>("detail")?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                }),
            );
        }

        let mut thread_obj = Map::new();
        thread_obj.insert("meta".into(), thread_meta);

        Ok(json!({
            "mode": "snapshot",
            "revision": revision as u64,
            "collections": {
                "thread": thread_obj,
                "memberships": memberships,
                "posts": posts,
                "post_edits": post_edits,
                "runs": runs,
                "reservations": reservations,
                "events": events,
            }
        }))
    }

    /// Apply a single replica `RevisionEffect` atomically inside a write transaction (Finding 29).
    pub(crate) async fn apply_effect_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        effect: &RevisionEffect,
        revision: u64,
    ) -> FedResult<Vec<HoldEventNotice>> {
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        match effect.collection.as_str() {
            "thread" => {
                if effect.value.is_null() {
                    return Ok(hold_events);
                }
                let v = &effect.value;
                let title = v.get("title").and_then(Value::as_str).unwrap_or("Thread");
                let status = v.get("status").and_then(Value::as_str).unwrap_or("open");
                let creator = v.get("creator").and_then(Value::as_str).unwrap_or("");
                let iid = v.get("iid").and_then(Value::as_i64).unwrap_or(1);
                let labels_json = v
                    .get("labels")
                    .map(to_json)
                    .transpose()?
                    .unwrap_or_else(|| "[]".into());
                let current_seq = v.get("current_seq").and_then(Value::as_i64).unwrap_or(0);
                let summary_agent = v.get("summary_agent").and_then(Value::as_str);
                let summary_author = v.get("summary_author").and_then(Value::as_str);
                let summary = v.get("summary").and_then(Value::as_str).unwrap_or("");
                let summary_updated_at = v.get("summary_updated_at").and_then(Value::as_str);
                let summary_revision = v.get("summary_revision").and_then(Value::as_i64).unwrap_or(0);
                let summary_post_seq = v.get("summary_post_seq").and_then(Value::as_i64).unwrap_or(0);
                let now = now_iso();
                let created_at = v.get("created_at").and_then(Value::as_str).unwrap_or(&now);
                let updated_at = v.get("updated_at").and_then(Value::as_str).unwrap_or(&now);

                let local_id = self
                    .ensure_replica_thread_row_tx(tx, thread, title, creator, status, iid)
                    .await?;
                sqlx::query(
                    "UPDATE threads
                     SET title = $2, status = $3, labels_json = $4, current_seq = MAX(current_seq, $5),
                         summary_agent = $6, summary_author = $14, summary = $7, summary_updated_at = $8,
                         summary_revision = $9, summary_post_seq = $10,
                         created_at = $11, updated_at = $12,
                         last_synced_at = $13
                     WHERE local_id = $1",
                )
                .bind(&local_id)
                .bind(title)
                .bind(status)
                .bind(&labels_json)
                .bind(current_seq)
                .bind(summary_agent)
                .bind(summary)
                .bind(summary_updated_at)
                .bind(summary_revision)
                .bind(summary_post_seq)
                .bind(created_at)
                .bind(updated_at)
                .bind(&now)
                .bind(summary_author)
                .execute(&mut *tx)
                .await?;
                if status == "closed" {
                    let now_ms = dt_to_ms(Utc::now());
                    let (_, _, retired_holds) = self
                        .retire_thread_work_on_close_tx(tx, thread, &now, now_ms)
                        .await?;
                    hold_events.extend(retired_holds);
                }
            }
            "memberships" => {
                let now_ms = dt_to_ms(Utc::now());
                if effect.value.is_null() {
                    let now = now_iso();
                    sqlx::query(
                        "UPDATE thread_memberships
                         SET active = 0, revoked_revision = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&effect.key)
                    .bind(revision as i64)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    let (_, _, _, retired_holds) = self
                        .retire_membership_work_tx(tx, thread, &effect.key, &now, now_ms)
                        .await?;
                    hold_events.extend(retired_holds);
                    return Ok(hold_events);
                }
                let v = &effect.value;
                let now = now_iso();
                sqlx::query(
                    "INSERT INTO thread_memberships (
                        membership_id, site_id, home_site, thread_id, member_address,
                        member_site, member_account_id, member_kind, role, trigger_policy,
                        active, admitted_revision, revoked_revision, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
                     ON CONFLICT (site_id, home_site, thread_id, membership_id) DO UPDATE SET
                        member_address = excluded.member_address,
                        role = excluded.role,
                        trigger_policy = excluded.trigger_policy,
                        active = excluded.active,
                        revoked_revision = excluded.revoked_revision,
                        updated_at = excluded.updated_at",
                )
                .bind(&effect.key)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(v.get("member_address").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("member_site").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("member_account_id").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("member_kind").and_then(Value::as_str).unwrap_or("human"))
                .bind(v.get("role").and_then(Value::as_str).unwrap_or("read"))
                .bind(v.get("trigger_policy").and_then(Value::as_str).unwrap_or("mention"))
                .bind(if v.get("active").and_then(Value::as_bool).unwrap_or(true) { 1 } else { 0 })
                .bind(v.get("admitted_revision").and_then(Value::as_i64).unwrap_or(revision as i64))
                .bind(v.get("revoked_revision").and_then(Value::as_i64))
                .bind(v.get("created_at").and_then(Value::as_str).unwrap_or(&now))
                .bind(v.get("updated_at").and_then(Value::as_str).unwrap_or(&now))
                .execute(&mut *tx)
                .await?;
            }
            "posts" => {
                if effect.value.is_null() {
                    return Err(FedError::BadRequest("Cannot delete a committed post".into()));
                }
                let v = &effect.value;
                let seq = v
                    .get("seq")
                    .and_then(Value::as_i64)
                    .or_else(|| effect.key.parse::<i64>().ok())
                    .ok_or_else(|| FedError::BadRequest("Post effect missing seq".into()))?;
                let existing = sqlx::query(
                    "SELECT body, author FROM thread_posts
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(seq)
                .fetch_optional(&mut *tx)
                .await?;

                let fused_into = v.get("fused_into_seq").and_then(Value::as_i64);
                let fused_sources_opt = v
                    .get("fused_source_seqs")
                    .map(to_json)
                    .transpose()?;

                if let Some(ex) = existing {
                    let old_body: String = ex.try_get("body")?;
                    let old_author: String = ex.try_get("author")?;
                    if let Some(new_body) = v.get("body").and_then(Value::as_str)
                        && new_body != old_body
                    {
                        return Err(FedError::conflict("Cannot overwrite committed post body"));
                    }
                    if let Some(new_author) = v.get("author").and_then(Value::as_str)
                        && new_author != old_author
                    {
                        return Err(FedError::conflict("Cannot overwrite committed post author"));
                    }
                    sqlx::query(
                        "UPDATE thread_posts
                         SET fused_into_seq = COALESCE($5, fused_into_seq),
                             fused_source_seqs_json = COALESCE($6, fused_source_seqs_json)
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(seq)
                    .bind(fused_into)
                    .bind(fused_sources_opt.as_deref())
                    .execute(&mut *tx)
                    .await?;
                } else {
                    let fused_sources = fused_sources_opt.unwrap_or_else(|| "[]".into());
                    let now = now_iso();
                    let atts_val = v.get("attachments").cloned().unwrap_or_else(|| json!([]));
                    sqlx::query(
                        "INSERT INTO thread_posts (
                            site_id, home_site, thread_id, seq, author, in_reply_to, body,
                            mentions_json, attachments_json, source_wake_id, hop_depth,
                            is_agreement, reviewer, fused_into_seq, fused_source_seqs_json, created_at,
                            silent, skipped_targets_json
                         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(seq)
                    .bind(v.get("author").and_then(Value::as_str).unwrap_or(""))
                    .bind(v.get("in_reply_to").and_then(Value::as_i64))
                    .bind(v.get("body").and_then(Value::as_str).unwrap_or(""))
                    .bind(
                        v.get("mentions")
                            .map(to_json)
                            .transpose()?
                            .unwrap_or_else(|| "[]".into()),
                    )
                    .bind(to_json(&atts_val)?)
                    .bind(v.get("source_wake_id").and_then(Value::as_str))
                    .bind(v.get("hop_depth").and_then(Value::as_i64).unwrap_or(0))
                    .bind(if v.get("is_agreement").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 })
                    .bind(v.get("reviewer").and_then(Value::as_str))
                    .bind(fused_into)
                    .bind(&fused_sources)
                    .bind(v.get("created_at").and_then(Value::as_str).unwrap_or(&now))
                    .bind(v.get("silent").and_then(Value::as_bool).unwrap_or(false))
                    .bind(
                        v.get("skipped_targets")
                            .map(to_json)
                            .transpose()?
                            .unwrap_or_else(|| "[]".into()),
                    )
                    .execute(&mut *tx)
                    .await?;

                    sqlx::query(
                        "UPDATE threads SET current_seq = MAX(current_seq, $4)
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;

                    if let Some(arr) = atts_val.as_array() {
                        for att in arr {
                            if let Some(sha) = att.get("sha256").and_then(Value::as_str) {
                                sqlx::query(
                                    "INSERT OR IGNORE INTO blob_post_refs (site_id, home_site, thread_id, post_seq, sha256)
                                     VALUES ($1, $2, $3, $4, $5)",
                                )
                                .bind(self.site_id())
                                .bind(&thread.home_site)
                                .bind(&thread.thread_id)
                                .bind(seq)
                                .bind(sha.to_ascii_lowercase())
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                    }
                }
            }
            "post_edits" => {
                if effect.value.is_null() {
                    return Err(FedError::BadRequest(
                        "Cannot delete a committed post edit".into(),
                    ));
                }
                let v = &effect.value;
                let (key_post_seq, key_edit_seq) = effect
                    .key
                    .split_once(':')
                    .and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?)))
                    .unzip();
                let post_seq = v
                    .get("post_seq")
                    .and_then(Value::as_i64)
                    .or(key_post_seq)
                    .ok_or_else(|| FedError::BadRequest("post_edits effect missing post_seq".into()))?;
                let edit_seq = v
                    .get("edit_seq")
                    .and_then(Value::as_i64)
                    .or(key_edit_seq)
                    .ok_or_else(|| FedError::BadRequest("post_edits effect missing edit_seq".into()))?;
                if edit_seq <= 0 {
                    return Err(FedError::BadRequest("post_edits edit_seq must be positive".into()));
                }
                let editor = v.get("editor").and_then(Value::as_str).unwrap_or("");
                let body = v.get("body").and_then(Value::as_str).unwrap_or("");
                let atts_val = v.get("attachments").cloned().unwrap_or_else(|| json!([]));
                let atts_json = to_json(&atts_val)?;

                let existing = sqlx::query(
                    "SELECT editor, body, attachments_json FROM thread_post_edits
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND post_seq = $4 AND edit_seq = $5",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(post_seq)
                .bind(edit_seq)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(ex) = existing {
                    let old_editor: String = ex.try_get("editor")?;
                    let old_body: String = ex.try_get("body")?;
                    let old_atts: String = ex.try_get("attachments_json")?;
                    if old_editor != editor || old_body != body || old_atts != atts_json {
                        return Err(FedError::conflict(
                            "Cannot overwrite committed post edit record",
                        ));
                    }
                    return Ok(hold_events);
                }

                let now = now_iso();
                let edit_rev = v
                    .get("revision")
                    .and_then(Value::as_i64)
                    .unwrap_or(revision as i64);
                sqlx::query(
                    "INSERT INTO thread_post_edits (
                        site_id, home_site, thread_id, post_seq, edit_seq, revision,
                        editor, body, mentions_json, attachments_json, silent,
                        skipped_targets_json, created_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(post_seq)
                .bind(edit_seq)
                .bind(edit_rev)
                .bind(editor)
                .bind(body)
                .bind(
                    v.get("mentions")
                        .map(to_json)
                        .transpose()?
                        .unwrap_or_else(|| "[]".into()),
                )
                .bind(&atts_json)
                .bind(v.get("silent").and_then(Value::as_bool).unwrap_or(false))
                .bind(
                    v.get("skipped_targets")
                        .map(to_json)
                        .transpose()?
                        .unwrap_or_else(|| "[]".into()),
                )
                .bind(v.get("created_at").and_then(Value::as_str).unwrap_or(&now))
                .execute(&mut *tx)
                .await?;

                if let Some(arr) = atts_val.as_array() {
                    for att in arr {
                        if let Some(sha) = att.get("sha256").and_then(Value::as_str) {
                            sqlx::query(
                                "INSERT OR IGNORE INTO blob_post_refs (site_id, home_site, thread_id, post_seq, sha256)
                                 VALUES ($1, $2, $3, $4, $5)",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(post_seq)
                            .bind(sha.to_ascii_lowercase())
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                }
            }
            "runs" => {
                if effect.value.is_null() {
                    return Ok(hold_events);
                }
                let v = &effect.value;
                let now = now_iso();
                sqlx::query(
                    "INSERT INTO thread_runs (
                        id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                        kind, agent, executing_site, triggered_by_seq, hop_depth, status,
                        publication_status, started_at, finished_at, duration, summary, produced_post_seq
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
                     ON CONFLICT (site_id, home_site, thread_id, run_id) DO UPDATE SET
                        status = excluded.status,
                        publication_status = COALESCE(excluded.publication_status, thread_runs.publication_status),
                        finished_at = COALESCE(excluded.finished_at, thread_runs.finished_at),
                        duration = excluded.duration,
                        summary = excluded.summary,
                        produced_post_seq = COALESCE(excluded.produced_post_seq, thread_runs.produced_post_seq)",
                )
                .bind(new_uuid_v4().to_string())
                .bind(&effect.key)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(v.get("wake_id").and_then(Value::as_str))
                .bind(v.get("membership_id").and_then(Value::as_str))
                .bind(v.get("kind").and_then(Value::as_str).unwrap_or("thread_wake"))
                .bind(v.get("agent").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("executing_site").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("triggered_by_seq").and_then(Value::as_i64))
                .bind(v.get("hop_depth").and_then(Value::as_i64).unwrap_or(0))
                .bind(v.get("status").and_then(Value::as_str).unwrap_or("waiting"))
                .bind(v.get("publication_status").and_then(Value::as_str))
                .bind(v.get("started_at").and_then(Value::as_str).unwrap_or(&now))
                .bind(v.get("finished_at").and_then(Value::as_str))
                .bind(v.get("duration").and_then(Value::as_str).unwrap_or("0s"))
                .bind(v.get("summary").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("produced_post_seq").and_then(Value::as_i64))
                .execute(&mut *tx)
                .await?;
            }
            "reservations" => {
                if effect.value.is_null() {
                    sqlx::query(
                        "DELETE FROM thread_agent_reservations
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&effect.key)
                    .execute(&mut *tx)
                    .await?;
                    return Ok(hold_events);
                }
                let v = &effect.value;
                let now = now_iso();
                sqlx::query(
                    "INSERT INTO thread_agent_reservations (
                        id, site_id, home_site, thread_id, agent_id, address, name, display_name,
                        worker_address, target_site, harness, model, reasoning_effort, sandbox_mode,
                        trigger_policy, reason, requester_address, requester_is_human,
                        triggered_by_seq, source_wake_id, source_hop_depth, status,
                        materialized_membership_id, decided_by, decided_at, decision_note,
                        created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28)
                     ON CONFLICT (site_id, home_site, thread_id, id) DO UPDATE SET
                        address = excluded.address,
                        name = excluded.name,
                        display_name = excluded.display_name,
                        model = excluded.model,
                        reasoning_effort = excluded.reasoning_effort,
                        sandbox_mode = excluded.sandbox_mode,
                        trigger_policy = excluded.trigger_policy,
                        status = excluded.status,
                        materialized_membership_id = COALESCE(excluded.materialized_membership_id, thread_agent_reservations.materialized_membership_id),
                        decided_by = COALESCE(excluded.decided_by, thread_agent_reservations.decided_by),
                        decided_at = COALESCE(excluded.decided_at, thread_agent_reservations.decided_at),
                        decision_note = excluded.decision_note,
                        updated_at = excluded.updated_at",
                )
                .bind(&effect.key)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(v.get("agent_id").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("address").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("name").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("display_name").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("worker_address").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("target_site").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("harness").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("model").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("reasoning_effort").and_then(Value::as_str))
                .bind(v.get("sandbox_mode").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("trigger_policy").and_then(Value::as_str).unwrap_or("mention"))
                .bind(v.get("reason").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("requester_address").and_then(Value::as_str).unwrap_or(""))
                .bind(if v.get("requester_is_human").and_then(Value::as_bool).unwrap_or(false) { 1 } else { 0 })
                .bind(v.get("triggered_by_seq").and_then(Value::as_i64))
                .bind(v.get("source_wake_id").and_then(Value::as_str))
                .bind(v.get("source_hop_depth").and_then(Value::as_i64).unwrap_or(0))
                .bind(v.get("status").and_then(Value::as_str).unwrap_or("reserved"))
                .bind(v.get("materialized_membership_id").and_then(Value::as_str))
                .bind(v.get("decided_by").and_then(Value::as_str))
                .bind(v.get("decided_at").and_then(Value::as_str))
                .bind(v.get("decision_note").and_then(Value::as_str))
                .bind(v.get("created_at").and_then(Value::as_str).unwrap_or(&now))
                .bind(v.get("updated_at").and_then(Value::as_str).unwrap_or(&now))
                .execute(&mut *tx)
                .await?;
            }
            "events" => {
                if effect.value.is_null() {
                    return Ok(hold_events);
                }
                let v = &effect.value;
                let now = now_iso();
                sqlx::query(
                    "INSERT OR IGNORE INTO thread_events (id, site_id, home_site, thread_id, revision, actor, action, detail, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                )
                .bind(&effect.key)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(v.get("revision").and_then(Value::as_i64).unwrap_or(revision as i64))
                .bind(v.get("actor").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("action").and_then(Value::as_str).unwrap_or(""))
                .bind(v.get("detail").and_then(Value::as_str))
                .bind(v.get("created_at").and_then(Value::as_str).unwrap_or(&now))
                .execute(&mut *tx)
                .await?;
            }
            other => {
                return Err(FedError::BadRequest(format!(
                    "Unknown revision effect collection '{other}'"
                )));
            }
        }
        Ok(hold_events)
    }

    /// Install a full snapshot atomically on a participating non-home site,
    /// preserving local workspaces, personal drafts, read markers, and wake deduplication records.
    pub(crate) async fn apply_snapshot_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        snapshot: &Value,
    ) -> FedResult<(u64, Vec<HoldEventNotice>)> {
        let rev = snapshot
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| FedError::BadRequest("Snapshot missing revision".into()))?;
        let collections = snapshot
            .get("collections")
            .and_then(Value::as_object)
            .ok_or_else(|| FedError::BadRequest("Snapshot missing collections".into()))?;

        for tbl in ["thread_memberships", "thread_post_edits", "thread_posts", "thread_runs", "thread_agent_reservations", "thread_events"] {
            sqlx::query(&format!(
                "DELETE FROM {tbl} WHERE site_id = $1 AND home_site = $2 AND thread_id = $3"
            ))
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .execute(&mut *tx)
            .await?;
        }

        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        for coll in ["thread", "memberships", "posts", "post_edits", "runs", "reservations", "events"] {
            if let Some(map) = collections.get(coll).and_then(Value::as_object) {
                for (k, v) in map {
                    hold_events.extend(
                        self.apply_effect_tx(
                            tx,
                            thread,
                            &RevisionEffect {
                                collection: coll.into(),
                                key: k.clone(),
                                value: v.clone(),
                            },
                            rev,
                        )
                        .await?,
                    );
                }
            }
        }

        let now = now_iso();
        sqlx::query(
            "UPDATE threads
             SET current_revision = $4, sync_state = 'synced',
                 needs_snapshot = 0, next_sync_at = NULL,
                 sync_generation = sync_generation + 1, last_synced_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(rev as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        Ok((rev, hold_events))
    }

    /// Synchronize a joined remote thread from its home site (`delta` or full `snapshot`).
    pub async fn sync_remote_thread(&self, thread: &ThreadRef) -> FedResult<u64> {
        self.sync_remote_thread_with_mode(thread, false).await
    }

    /// Synchronize a joined remote thread with optional forced snapshot and `sync_generation` fencing (Finding 17).
    pub async fn sync_remote_thread_with_mode(
        &self,
        thread: &ThreadRef,
        force_snapshot: bool,
    ) -> FedResult<u64> {
        if thread.home_site == self.site_id() {
            let rev: i64 = sqlx::query_scalar(
                "SELECT current_revision FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(self.db.pool())
            .await?
            .unwrap_or(0);
            return Ok(rev as u64);
        }

        if let Some(rev) = self.try_sync_remote_thread(thread, force_snapshot).await? {
            return Ok(rev);
        }
        let rev: i64 = sqlx::query_scalar(
            "SELECT current_revision FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(self.db.pool())
        .await?
        .unwrap_or(0);
        Ok(rev as u64)
    }

    /// A concurrent sync can advance the generation while a request is in
    /// flight. Retry against the new generation. Security-sensitive callers
    /// require an applied response and must never fall back to a cached revision.
    pub(super) async fn try_sync_remote_thread(
        &self,
        thread: &ThreadRef,
        force_snapshot: bool,
    ) -> FedResult<Option<u64>> {
        for _ in 0..4 {
            if let Some(rev) = self.sync_remote_thread_once(thread, force_snapshot).await? {
                return Ok(Some(rev));
            }
        }
        Ok(None)
    }

    async fn sync_remote_thread_once(
        &self,
        thread: &ThreadRef,
        force_snapshot: bool,
    ) -> FedResult<Option<u64>> {
        let state_row = sqlx::query(
            "SELECT current_revision, sync_state, sync_generation, needs_snapshot
             FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(self.db.pool())
        .await?;

        let (initial_gen, after_rev) = match state_row {
            Some(r) => {
                let st: String = r.try_get("sync_state")?;
                let sync_gen: i64 = r.try_get("sync_generation")?;
                let need_snap: i64 = r.try_get("needs_snapshot")?;
                let rev: i64 = r.try_get("current_revision")?;
                let after = if force_snapshot || need_snap != 0 || st == "revoked" || rev <= 0 {
                    None
                } else {
                    Some(rev as u64)
                };
                (Some(sync_gen), after)
            }
            None => (None, None),
        };

        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: self.site_id().to_owned(),
            destination_site: thread.home_site.clone(),
            thread: thread.clone(),
            actor: None,
            membership_id: None,
            kind: "sync".into(),
            issued_at: Utc::now(),
            body: json!({ "after_revision": after_rev }),
        };
        let signed = self.identity.sign_thread_op(op)?;
        let receipt = match self.send_signed_peer_op("/threads/sync", &signed).await {
            Ok(r) => r,
            Err(e) => {
                let _ = sqlx::query(
                    "UPDATE threads SET sync_state = 'stale'
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND sync_state != 'revoked'",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .execute(self.db.pool())
                .await;
                return Err(e);
            }
        };

        let result = &receipt.payload.result;
        let mode = result.get("mode").and_then(Value::as_str).unwrap_or("");
        let has_more = result.get("has_more").and_then(Value::as_bool).unwrap_or(false);
        let schedule_more = has_more;
        let new_rev_out: Option<u64>;

        let mut tx = self.db.begin_write().await?;
        // Re-check sync_generation so an older in-flight sync never overwrites a newer change or revocation.
        if let Some(expected_gen) = initial_gen {
            let cur_row = sqlx::query(
                "SELECT sync_generation, sync_state, current_revision FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(cr) = cur_row {
                let cur_gen: i64 = cr.try_get("sync_generation")?;
                let cur_st: String = cr.try_get("sync_state")?;
                let cur_rev: i64 = cr.try_get("current_revision")?;
                if cur_st == "revoked" && !force_snapshot && mode == "delta" {
                    tx.commit().await?;
                    return Ok(Some(cur_rev as u64));
                }
                if cur_gen != expected_gen {
                    tx.commit().await?;
                    return Ok(None);
                }
            }
        }

        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        if mode == "snapshot" {
            let (rev, snap_holds) = self.apply_snapshot_tx(&mut *tx, thread, result).await?;
            hold_events.extend(snap_holds);
            new_rev_out = Some(rev);
        } else if mode == "delta" {
            let changes: Vec<RevisionChange> = serde_json::from_value(
                result.get("changes").cloned().unwrap_or_else(|| json!([])),
            )
            .map_err(|e| FedError::BadRequest(format!("Invalid delta changes: {e}")))?;

            let mut cur = after_rev.unwrap_or(0);
            let mut gap_or_conflict = false;
            for ch in &changes {
                if ch.revision <= cur {
                    let existing_hash: Option<String> = sqlx::query_scalar(
                        "SELECT effects_hash FROM thread_revisions
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND revision = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(ch.revision as i64)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some(h) = existing_hash
                        && h != canonical_hash(&ch.effects)?
                    {
                        gap_or_conflict = true;
                        break;
                    }
                    continue;
                }
                if ch.revision != cur + 1 {
                    gap_or_conflict = true;
                    break;
                }
                cur = ch.revision;
            }

            if gap_or_conflict {
                let next_at = dt_to_ms(Utc::now()) + 250;
                sqlx::query(
                    "UPDATE threads SET sync_state = 'stale', needs_snapshot = 1, next_sync_at = $4
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(next_at)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                self.clear_remote_thread_confirmed(thread);
                self.notify_sync_catchup();
                return Err(FedError::conflict("Gap or hash conflict in sync delta; scheduled snapshot"));
            }

            cur = after_rev.unwrap_or(0);
            for ch in changes {
                if ch.revision <= cur {
                    continue;
                }
                for eff in &ch.effects {
                    hold_events.extend(
                        self.apply_effect_tx(&mut *tx, thread, eff, ch.revision)
                            .await?,
                    );
                }
                let eff_hash = canonical_hash(&ch.effects)?;
                sqlx::query(
                    "INSERT OR REPLACE INTO thread_revisions (site_id, home_site, thread_id, revision, committed_at, effects_json, effects_hash)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(ch.revision as i64)
                .bind(ch.committed_at.to_rfc3339())
                .bind(to_json(&ch.effects)?)
                .bind(&eff_hash)
                .execute(&mut *tx)
                .await?;
                cur = ch.revision;
            }

            let now = now_iso();
            let (next_state, next_at) = if schedule_more {
                ("syncing", Some(dt_to_ms(Utc::now())))
            } else {
                ("synced", None)
            };
            sqlx::query(
                "UPDATE threads
                 SET current_revision = $4, sync_state = $5,
                     needs_snapshot = 0, next_sync_at = $6,
                     sync_generation = sync_generation + 1, last_synced_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(cur as i64)
            .bind(next_state)
            .bind(next_at)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            new_rev_out = Some(cur);
        } else {
            return Err(FedError::BadRequest(format!("Unknown sync mode '{mode}'")));
        }

        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;

        let rev = new_rev_out.unwrap_or(0);
        if schedule_more {
            self.clear_remote_thread_confirmed(thread);
            self.notify_sync_catchup();
            self.publish_studio_event_with_audience(
                "thread_sync_updated",
                None,
                None,
                &json!({
                    "homeSite": thread.home_site,
                    "threadId": thread.thread_id,
                    "revision": rev,
                    "syncState": "syncing",
                }),
                EventAudience::Thread(thread.clone()),
            );
        } else {
            self.mark_remote_thread_confirmed(thread);
            self.publish_studio_event_with_audience(
                "thread_sync_updated",
                None,
                None,
                &json!({
                    "homeSite": thread.home_site,
                    "threadId": thread.thread_id,
                    "revision": rev,
                    "syncState": "synced",
                }),
                EventAudience::Thread(thread.clone()),
            );
            self.notify_wake_admission();
        }
        Ok(Some(rev))
    }

    // -----------------------------------------------------------------------
    // Incoming peer endpoint handlers (`/peer/v1/threads/*`)
    // -----------------------------------------------------------------------

    /// `POST /peer/v1/threads/invite` (home -> invited site).
    pub async fn handle_peer_thread_invite(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        let inv_id = op
            .body
            .get("invitation_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing invitation_id".into()))?;
        let invitee_str = op
            .body
            .get("invitee")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing invitee".into()))?;
        let invitee = Address::from_str(invitee_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid invitee address: {e}")))?;
        if invitee.site != self.site_id() {
            return Err(FedError::BadRequest("Invitee does not belong to this site".into()));
        }
        let inviter = op
            .body
            .get("inviter")
            .and_then(Value::as_str)
            .unwrap_or("");
        let role = op.body.get("role").and_then(Value::as_str).unwrap_or("read");
        let title = op
            .body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Thread");
        let expires_at = op.body.get("expires_at").and_then(Value::as_str);
        let now = now_iso();

        sqlx::query(
            "INSERT INTO thread_invitations (
                invitation_id, site_id, home_site, thread_id, thread_title,
                inviter_address, invitee_address, invitee_site, invitee_account_id,
                role, status, expires_at, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', $11, $12, $12)
             ON CONFLICT (site_id, home_site, thread_id, invitation_id) DO UPDATE SET
                thread_title = excluded.thread_title,
                role = excluded.role,
                expires_at = excluded.expires_at,
                updated_at = excluded.updated_at",
        )
        .bind(inv_id)
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(title)
        .bind(inviter)
        .bind(invitee.as_canonical())
        .bind(&invitee.site)
        .bind(invitee.discriminator_id().unwrap_or(""))
        .bind(role)
        .bind(expires_at)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                None,
                json!({ "invitation_id": inv_id, "status": "pending" }),
                true,
            )
            .await?;
        tx.commit().await?;

        self.publish_invitation_event(&InvitationEventNotice {
            kind: "invitation_created",
            invitation_id: inv_id.to_owned(),
            thread: op.thread.clone(),
            thread_title: title.to_owned(),
            inviter: inviter.to_owned(),
            invitee: invitee.as_canonical(),
            role: role.to_owned(),
            status: "pending".to_owned(),
            expires_at: expires_at.map(str::to_owned),
            created_at: now.clone(),
            updated_at: Some(now),
        });
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/decide` (invitee site -> home).
    pub async fn handle_peer_thread_decide(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.thread.home_site != self.site_id() {
            return Err(FedError::BadRequest("Not home site for thread".into()));
        }
        let actor = op
            .actor
            .as_ref()
            .ok_or_else(|| FedError::BadRequest("Decision requires actor".into()))?;
        let inv_id = op
            .body
            .get("invitation_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing invitation_id".into()))?;
        let decision = op
            .body
            .get("decision")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing decision".into()))?;

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        let row = sqlx::query(
            "SELECT thread_title, inviter_address, invitee_site, invitee_account_id, invitee_address, role, status, expires_at, created_at
             FROM thread_invitations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(inv_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Invitation not found".into()))?;

        let status: String = row.try_get("status")?;
        if status != "pending" {
            return Err(FedError::conflict(format!(
                "Invitation already resolved with status '{status}'"
            )));
        }
        let inv_site: String = row.try_get("invitee_site")?;
        let inv_acc: String = row.try_get("invitee_account_id")?;
        let inv_thread_title: String = row.try_get("thread_title")?;
        let inv_inviter: String = row.try_get("inviter_address")?;
        let inv_invitee: String = row.try_get("invitee_address")?;
        let inv_role: String = row.try_get("role")?;
        let inv_expires_at: Option<String> = row.try_get("expires_at")?;
        let inv_created_at: String = row.try_get("created_at")?;
        if inv_site != actor.site || Some(inv_acc.as_str()) != actor.discriminator_id() {
            return Err(FedError::Forbidden("Actor does not match invitee".into()));
        }

        let now = now_iso();
        // Check expiry inside write tx (Finding 17).
        if let Some(ref exp_str) = inv_expires_at
            && let Ok(exp_dt) = DateTime::parse_from_rfc3339(exp_str)
            && exp_dt.with_timezone(&Utc) <= Utc::now()
        {
            sqlx::query(
                "UPDATE thread_invitations SET status = 'expired', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(inv_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "rejected",
                    None,
                    json!({ "invitation_id": inv_id, "status": "expired", "error": "Invitation expired" }),
                    true,
                )
                .await?;
            tx.commit().await?;
            self.publish_invitation_event(&InvitationEventNotice {
                kind: "invitation_updated",
                invitation_id: inv_id.to_owned(),
                thread: op.thread.clone(),
                thread_title: inv_thread_title,
                inviter: inv_inviter,
                invitee: inv_invitee,
                role: inv_role,
                status: "expired".to_owned(),
                expires_at: inv_expires_at,
                created_at: inv_created_at,
                updated_at: Some(now),
            });
            return Ok(receipt);
        }

        if decision == "decline" {
            sqlx::query(
                "UPDATE thread_invitations
                 SET status = 'declined', decided_at = $5, decided_by = $6, updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(inv_id)
            .bind(&now)
            .bind(actor.as_canonical())
            .execute(&mut *tx)
            .await?;
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "committed",
                    None,
                    json!({ "invitation_id": inv_id, "status": "declined" }),
                    true,
                )
                .await?;
            tx.commit().await?;
            self.publish_invitation_event(&InvitationEventNotice {
                kind: "invitation_updated",
                invitation_id: inv_id.to_owned(),
                thread: op.thread.clone(),
                thread_title: inv_thread_title,
                inviter: inv_inviter,
                invitee: inv_invitee,
                role: inv_role,
                status: "declined".to_owned(),
                expires_at: inv_expires_at,
                created_at: inv_created_at,
                updated_at: Some(now),
            });
            return Ok(receipt);
        }
        if decision != "accept" {
            return Err(FedError::BadRequest("Decision must be 'accept' or 'decline'".into()));
        }

        // Revalidate inviter still has admin authority on home thread (or site admin) inside tx (Finding 17).
        let inviter_str: String = row.try_get("inviter_address")?;
        if let Ok(inviter_addr) = Address::from_str(&inviter_str) {
            let inviter_role: Option<String> = sqlx::query_scalar(
                "SELECT role FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1
                 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(inviter_addr.as_canonical())
            .fetch_optional(&mut *tx)
            .await?;
            let inviter_is_site_admin: bool = sqlx::query_scalar::<_, i64>(
                "SELECT is_admin FROM users WHERE site_id = $1 AND LOWER(address) = LOWER($2) AND archived = 0 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(inviter_addr.as_canonical())
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0)
                != 0;
            let inviter_ok = inviter_is_site_admin
                || inviter_role
                    .as_deref()
                    .and_then(|r| ThreadRole::from_str(r).ok())
                    .is_some_and(|r| r.can_admin());
            if !inviter_ok {
                let receipt = self
                    .commit_and_sign_receipt_tx(
                        &mut *tx,
                        &op.origin_site,
                        op.operation_id,
                        req_hash,
                        "rejected",
                        None,
                        json!({ "invitation_id": inv_id, "error": "Inviter no longer holds admin authority" }),
                        true,
                    )
                    .await?;
                tx.commit().await?;
                return Ok(receipt);
            }
        }

        let role_str: String = row.try_get("role")?;
        let invitee_addr: String = row.try_get("invitee_address")?;
        let member_kind = op
            .body
            .get("member_kind")
            .and_then(Value::as_str)
            .unwrap_or("human");
        let membership_id = new_uuid_v4().to_string();

        let next_rev: i64 = sqlx::query_scalar(
            "SELECT current_revision + 1 FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'mention', 1, $10, $11, $11)",
        )
        .bind(&membership_id)
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(&invitee_addr)
        .bind(&inv_site)
        .bind(&inv_acc)
        .bind(member_kind)
        .bind(&role_str)
        .bind(next_rev)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE thread_invitations
             SET status = 'accepted', decided_at = $5, decided_by = $6, membership_id = $7, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(inv_id)
        .bind(&now)
        .bind(actor.as_canonical())
        .bind(&membership_id)
        .execute(&mut *tx)
        .await?;

        let change = self
            .append_home_revision_tx(
                &mut *tx,
                &op.thread,
                vec![RevisionEffect {
                    collection: "memberships".into(),
                    key: membership_id.clone(),
                    value: json!({
                        "membership_id": membership_id,
                        "member_address": invitee_addr,
                        "member_site": inv_site,
                        "member_account_id": inv_acc,
                        "member_kind": member_kind,
                        "role": role_str,
                        "trigger_policy": "mention",
                        "active": true,
                        "admitted_revision": next_rev,
                        "revoked_revision": null,
                        "created_at": now,
                        "updated_at": now,
                    }),
                }],
                &[],
            )
            .await?;

        if change.revision as i64 != next_rev {
            sqlx::query(
                "UPDATE thread_memberships SET admitted_revision = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&membership_id)
            .bind(change.revision as i64)
            .execute(&mut *tx)
            .await?;
        }

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                Some(change.revision),
                json!({
                    "invitation_id": inv_id,
                    "status": "accepted",
                    "membership_id": membership_id,
                }),
                true,
            )
            .await?;
        tx.commit().await?;
        self.notify_outbox();
        self.publish_invitation_event(&InvitationEventNotice {
            kind: "invitation_updated",
            invitation_id: inv_id.to_owned(),
            thread: op.thread.clone(),
            thread_title: inv_thread_title,
            inviter: inv_inviter,
            invitee: inv_invitee,
            role: inv_role,
            status: "accepted".to_owned(),
            expires_at: inv_expires_at,
            created_at: inv_created_at,
            updated_at: Some(now),
        });
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/sync` (member site -> home).
    /// Uses a consistent read transaction, bounded delta pages, and signs OUTSIDE the transaction (Finding 25).
    pub async fn handle_peer_thread_sync(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.thread.home_site != self.site_id() {
            return Err(FedError::BadRequest("Not home site for thread".into()));
        }

        let mut tx = self.db.pool().begin().await?;
        if !self
            .site_has_active_membership_tx(&mut *tx, &op.thread, &op.origin_site)
            .await?
        {
            return Err(FedError::Forbidden(format!(
                "Site '{}' has no active membership on thread {}",
                op.origin_site, op.thread
            )));
        }

        let after_rev = op.body.get("after_revision").and_then(Value::as_u64);
        let result = if let Some(after) = after_rev {
            let current_rev: i64 = sqlx::query_scalar(
                "SELECT current_revision FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound("Thread not found".into()))?;

            let rows = sqlx::query(
                "SELECT revision, committed_at, effects_json
                 FROM thread_revisions
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND revision > $4
                 ORDER BY revision ASC
                 LIMIT $5",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(after as i64)
            .bind(DELTA_PAGE_LIMIT + 1)
            .fetch_all(&mut *tx)
            .await?;

            let has_more = (rows.len() as i64) > DELTA_PAGE_LIMIT;
            let page_rows = if has_more {
                &rows[..DELTA_PAGE_LIMIT as usize]
            } else {
                &rows[..]
            };

            let mut expected = after + 1;
            let mut contiguous = true;
            let mut changes = Vec::with_capacity(page_rows.len());
            for r in page_rows {
                let rev = r.try_get::<i64, _>("revision")? as u64;
                if rev != expected {
                    contiguous = false;
                    break;
                }
                expected += 1;
                let ts_str: String = r.try_get("committed_at")?;
                let committed_at = DateTime::parse_from_rfc3339(&ts_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                let effects: Vec<RevisionEffect> =
                    serde_json::from_str(&r.try_get::<String, _>("effects_json")?)
                        .map_err(|e| FedError::Internal(e.into()))?;
                changes.push(RevisionChange {
                    revision: rev,
                    committed_at,
                    effects,
                });
            }

            let last_delivered = changes.last().map(|c| c.revision).unwrap_or(after);
            let complete_page = if has_more {
                changes.len() == DELTA_PAGE_LIMIT as usize && last_delivered < current_rev as u64
            } else {
                last_delivered == current_rev as u64
            };
            if contiguous && (after as i64) <= current_rev && complete_page {
                json!({
                    "mode": "delta",
                    "after_revision": after,
                    "revision": last_delivered,
                    "has_more": has_more,
                    "changes": changes,
                })
            } else {
                self.build_thread_snapshot_tx(&mut *tx, &op.thread).await?
            }
        } else {
            self.build_thread_snapshot_tx(&mut *tx, &op.thread).await?
        };

        // End read transaction BEFORE ML-DSA-44 signing.
        tx.commit().await?;

        let rev = result.get("revision").and_then(Value::as_u64);
        self.identity
            .sign_thread_receipt(ThreadReceiptPayload {
                version: PROTOCOL_VERSION,
                operation_id: op.operation_id,
                origin_site: self.site_id().to_owned(),
                destination_site: op.origin_site,
                request_hash: req_hash.to_owned(),
                status: "committed".into(),
                revision: rev,
                result,
            })
            .map_err(FedError::from)
    }

    /// `POST /peer/v1/threads/changes` (home -> member site).
    pub async fn handle_peer_thread_changes(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.origin_site != op.thread.home_site {
            return Err(FedError::Forbidden(
                "Only thread home site may push /threads/changes".into(),
            ));
        }

        let final_revocation = op
            .body
            .get("final_revocation")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let changes: Vec<RevisionChange> = serde_json::from_value(
            op.body.get("changes").cloned().unwrap_or_else(|| json!([])),
        )
        .map_err(|e| FedError::BadRequest(format!("Invalid changes payload: {e}")))?;

        let mut needs_resync = false;
        let mut applied_rev: Option<u64> = None;
        let mut stale_revocation_ignored = false;
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        if final_revocation {
            let max_rev = changes.iter().map(|c| c.revision).max().unwrap_or(0);
            // Ignore stale final_revocation if a newer local admission exists (Finding 17).
            let max_active_adm: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(admitted_revision) FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND member_site = $1 AND active = 1",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            if let Some(adm_rev) = max_active_adm
                && adm_rev as u64 > max_rev
            {
                stale_revocation_ignored = true;
                applied_rev = Some(adm_rev as u64);
            } else {
                for ch in &changes {
                    for eff in &ch.effects {
                        hold_events.extend(
                            self.apply_effect_tx(&mut *tx, &op.thread, eff, ch.revision)
                                .await?,
                        );
                    }
                    applied_rev = Some(ch.revision);
                }
                // Sweep ALL remaining local work for the revoked thread on final_revocation (R06).
                let rev_now = now_iso();
                let rev_now_ms = dt_to_ms(Utc::now());
                let (_, _, retired_holds) = self
                    .retire_thread_work_on_close_tx(&mut *tx, &op.thread, &rev_now, rev_now_ms)
                    .await?;
                hold_events.extend(retired_holds);
                sqlx::query(
                    "UPDATE threads
                     SET sync_state = 'revoked',
                         revoked_revision = MAX(COALESCE(revoked_revision, 0), $4),
                         current_revision = MAX(current_revision, $4),
                         sync_generation = sync_generation + 1,
                         needs_snapshot = 0, next_sync_at = NULL
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(max_rev as i64)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let cur_row = sqlx::query(
                "SELECT current_revision, sync_state FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (cur_rev, cur_state): (Option<i64>, Option<String>) = match cur_row {
                Some(r) => (
                    Some(r.try_get("current_revision")?),
                    Some(r.try_get("sync_state")?),
                ),
                None => (None, None),
            };
            if cur_state.as_deref() == Some("revoked") {
                let receipt = self
                    .commit_and_sign_receipt_tx(
                        &mut *tx,
                        &op.origin_site,
                        op.operation_id,
                        req_hash,
                        "committed",
                        cur_rev.map(|r| r as u64),
                        json!({
                            "needs_resync": false,
                            "final_revocation": false,
                            "ignored_while_revoked": true,
                        }),
                        true,
                    )
                    .await?;
                tx.commit().await?;
                return Ok(receipt);
            }

            // Validate whole batch before applying.
            let mut local_rev = cur_rev.unwrap_or(0) as u64;
            for ch in &changes {
                if ch.revision <= local_rev {
                    let existing_hash: Option<String> = sqlx::query_scalar(
                        "SELECT effects_hash FROM thread_revisions
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND revision = $4",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(ch.revision as i64)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some(h) = existing_hash
                        && h != canonical_hash(&ch.effects)?
                    {
                        needs_resync = true;
                        break;
                    }
                    continue;
                }
                if ch.revision != local_rev + 1 {
                    needs_resync = true;
                    break;
                }
                local_rev = ch.revision;
            }

            if needs_resync {
                sqlx::query(
                    "UPDATE threads SET sync_state = 'stale', needs_snapshot = 1, next_sync_at = $4
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(dt_to_ms(Utc::now()))
                .execute(&mut *tx)
                .await?;
            } else {
                let mut cur = cur_rev.unwrap_or(0) as u64;
                for ch in &changes {
                    if ch.revision <= cur {
                        applied_rev = Some(cur);
                        continue;
                    }
                    for eff in &ch.effects {
                        hold_events.extend(
                            self.apply_effect_tx(&mut *tx, &op.thread, eff, ch.revision)
                                .await?,
                        );
                    }
                    let eff_hash = canonical_hash(&ch.effects)?;
                    sqlx::query(
                        "INSERT OR REPLACE INTO thread_revisions (site_id, home_site, thread_id, revision, committed_at, effects_json, effects_hash)
                         VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(ch.revision as i64)
                    .bind(ch.committed_at.to_rfc3339())
                    .bind(to_json(&ch.effects)?)
                    .bind(&eff_hash)
                    .execute(&mut *tx)
                    .await?;
                    cur = ch.revision;
                    applied_rev = Some(cur);
                }
                if let Some(r) = applied_rev {
                    let now = now_iso();
                    sqlx::query(
                        "UPDATE threads
                         SET current_revision = $4, sync_state = 'synced',
                             sync_generation = sync_generation + 1, last_synced_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(r as i64)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                applied_rev,
                json!({
                    "needs_resync": needs_resync,
                    "final_revocation": final_revocation && !stale_revocation_ignored,
                    "stale_revocation_ignored": stale_revocation_ignored,
                }),
                true,
            )
            .await?;
        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;

        if needs_resync {
            self.clear_remote_thread_confirmed(&op.thread);
            self.notify_sync_catchup();
            self.publish_studio_event_with_audience(
                "thread_sync_updated",
                None,
                None,
                &json!({
                    "homeSite": op.thread.home_site,
                    "threadId": op.thread.thread_id,
                    "revision": applied_rev,
                    "syncState": "stale",
                    "finalRevocation": false,
                }),
                EventAudience::Thread(op.thread.clone()),
            );
        } else {
            let is_final_rev = final_revocation && !stale_revocation_ignored;
            if is_final_rev {
                self.clear_remote_thread_confirmed(&op.thread);
            } else if applied_rev.is_some() {
                self.mark_remote_thread_confirmed(&op.thread);
            }
            self.publish_studio_event_with_audience(
                "thread_sync_updated",
                None,
                None,
                &json!({
                    "homeSite": op.thread.home_site,
                    "threadId": op.thread.thread_id,
                    "revision": applied_rev,
                    "syncState": if is_final_rev { "revoked" } else { "synced" },
                    "finalRevocation": is_final_rev,
                }),
                EventAudience::Thread(op.thread.clone()),
            );
            if !is_final_rev {
                self.notify_wake_admission();
            }
        }

        Ok(receipt)
    }

    /// `POST /peer/v1/threads/wake` (home -> executing site).
    pub async fn handle_peer_thread_wake(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.origin_site != op.thread.home_site {
            return Err(FedError::Forbidden(
                "Only thread home site may deliver /threads/wake".into(),
            ));
        }

        let wake_id_str = op
            .body
            .get("wake_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing wake_id".into()))?;
        let wake_id = parse_uuid(wake_id_str)?;
        let target_membership_id = op
            .body
            .get("target_membership_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing target_membership_id".into()))?;
        let target_address = op
            .body
            .get("target_address")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing target_address".into()))?;
        let target_addr = Address::from_str(target_address)
            .map_err(|e| FedError::BadRequest(format!("Invalid target_address: {e}")))?;
        if target_addr.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Wake target_address does not belong to this site".into(),
            ));
        }

        let wake_mode = op
            .body
            .get("wake_mode")
            .and_then(Value::as_str)
            .unwrap_or("thread_wake");
        let trigger_post_seq = op.body.get("trigger_post_seq").and_then(Value::as_i64);
        let trigger_edit_seq = op
            .body
            .get("trigger_edit_seq")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0);
        if wake_mode == "thread_wake" && trigger_post_seq.is_none() {
            return Err(FedError::BadRequest(
                "Ordinary thread_wake requires trigger_post_seq".into(),
            ));
        }
        let min_revision = op.body.get("min_revision").and_then(Value::as_u64).unwrap_or(0);
        let requester_address = op
            .body
            .get("requester_address")
            .and_then(Value::as_str)
            .unwrap_or("");
        let hop_depth = op.body.get("hop_depth").and_then(Value::as_i64).unwrap_or(0);
        let expires_at = op.body.get("expires_at").and_then(Value::as_i64);
        let now_ms = dt_to_ms(Utc::now());
        if let Some(exp) = expires_at
            && exp <= now_ms
        {
            return Err(FedError::conflict("Wake has already expired"));
        }
        let request_payload_json = op
            .body
            .get("payload")
            .map(to_json)
            .transpose()?
            .unwrap_or_else(|| "{}".into());

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        // Verify local agent exists and is bound to this exact ThreadRef (Finding 7).
        let agent_ok: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM agents
             WHERE site_id = $1 AND LOWER(address) = LOWER($2)
               AND home_site = $3 AND thread_id = $4 AND archived = 0 AND retired = 0",
        )
        .bind(self.site_id())
        .bind(target_addr.as_canonical())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?;
        if agent_ok.is_none() {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "rejected",
                    None,
                    json!({ "error": "Target agent is missing, inactive, or not bound to this thread" }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        // Option A for remote executing sites: when a newer edit wake arrives for the same
        // (post_seq, target_membership_id), supersede any older unstarted (held/waiting/queued)
        // wakes while leaving claimed/running turns alive so the new wake auto-steers into them.
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        if wake_mode == "thread_wake"
            && trigger_edit_seq > 0
            && let Some(tseq) = trigger_post_seq
        {
            let older_wakes = sqlx::query(
                "SELECT wake_id, status, admitted_turn_id FROM thread_wakes
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND trigger_post_seq = $4 AND trigger_edit_seq < $5
                   AND target_membership_id = $6 AND wake_mode = 'thread_wake'
                   AND status IN ('held', 'waiting', 'admitted')",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(tseq)
            .bind(trigger_edit_seq)
            .bind(target_membership_id)
            .fetch_all(&mut *tx)
            .await?;
            for ow in older_wakes {
                let ow_id: String = ow.try_get("wake_id")?;
                let ow_status: String = ow.try_get("status")?;
                let ow_turn: Option<String> = ow.try_get("admitted_turn_id")?;
                let is_unstarted = if ow_status == "held" || ow_status == "waiting" {
                    true
                } else if let Some(ref tid) = ow_turn {
                    let tst: Option<String> = sqlx::query_scalar(
                        "SELECT status FROM turns WHERE site_id = $1 AND id = $2",
                    )
                    .bind(self.site_id())
                    .bind(tid)
                    .fetch_optional(&mut *tx)
                    .await?;
                    matches!(tst.as_deref(), Some("queued"))
                } else {
                    false
                };
                if is_unstarted {
                    if let Some(ref tid) = ow_turn {
                        sqlx::query(
                            "UPDATE turns
                             SET status = 'cancelled', cancel_requested_at = COALESCE(cancel_requested_at, $2),
                                 cancel_reason = 'Superseded by post edit', current_attempt_id = NULL,
                                 finished_at = $2, updated_at = $2
                             WHERE id = $1 AND status = 'queued'",
                        )
                        .bind(tid)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                    }
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Superseded by post edit', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(&ow_id)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let inv_rows = sqlx::query(
                        "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'pending'
                         RETURNING id, home_site, thread_id, approvers_json, requester_address",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(&ow_id)
                    .bind(now_ms)
                    .fetch_all(&mut *tx)
                    .await?;
                    for r in &inv_rows {
                        hold_events.push(HoldEventNotice::invalidated(r)?);
                    }
                }
            }
        }

        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO thread_wakes (
                wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                executing_site, trigger_post_seq, trigger_edit_seq, min_revision, wake_mode,
                requester_address, hop_depth, request_payload_json, authorized_input_hash,
                permission_auth_json, status, expires_at, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, '{}', 'waiting', $16, $17, $17)",
        )
        .bind(wake_id.to_string())
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(target_membership_id)
        .bind(target_addr.as_canonical())
        .bind(self.site_id())
        .bind(trigger_post_seq)
        .bind(trigger_edit_seq)
        .bind(min_revision as i64)
        .bind(wake_mode)
        .bind(requester_address)
        .bind(hop_depth)
        .bind(&request_payload_json)
        .bind(sha256_hex(request_payload_json.as_bytes()))
        .bind(expires_at)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                Some(min_revision),
                json!({ "wake_id": wake_id, "deduplicated": inserted.rows_affected() == 0 }),
                true,
            )
            .await?;
        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;

        let local_rev: i64 = sqlx::query_scalar(
            "SELECT current_revision FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .fetch_optional(self.db.pool())
        .await?
        .unwrap_or(0);

        if (local_rev as u64) < min_revision {
            let _ = sqlx::query(
                "UPDATE threads SET next_sync_at = $4
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(now_ms)
            .execute(self.db.pool())
            .await;
            self.notify_sync_catchup();
        }
        self.notify_wake_admission();
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/control` (home -> executing site).
    pub async fn handle_peer_thread_control(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.origin_site != op.thread.home_site {
            return Err(FedError::Forbidden(
                "Only thread home site may send /threads/control".into(),
            ));
        }
        let wake_id = op
            .body
            .get("wake_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing wake_id".into()))?;
        let action = op
            .body
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing action".into()))?;

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        let now_ms = dt_to_ms(Utc::now());
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        match action {
            "cancel" => {
                let reason = op
                    .body
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("Cancelled by home site");
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status IN ('held', 'waiting', 'admitted')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turns SET cancel_requested_at = $5, cancel_reason = $6, updated_at = $5,
                         status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                         finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $5 ELSE finished_at END
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status IN ('queued', 'claimed', 'running', 'reconciling')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(now_ms)
                .bind(reason)
                .execute(&mut *tx)
                .await?;
                let inv_rows = sqlx::query(
                    "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status = 'pending'
                     RETURNING id, home_site, thread_id, approvers_json, requester_address",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(now_ms)
                .fetch_all(&mut *tx)
                .await?;
                for r in &inv_rows {
                    hold_events.push(HoldEventNotice::invalidated(r)?);
                }
            }
            "steer" => {
                // Verify supports_steer, load exact post text from thread_posts, deduplicate, and suppress ordinary wake (Finding 28).
                let post_seq = op
                    .body
                    .get("post_seq")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| FedError::BadRequest("Steer requires post_seq".into()))?;
                let requested_by = op
                    .body
                    .get("requested_by")
                    .and_then(Value::as_str)
                    .unwrap_or("");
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
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(post_seq)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| {
                    FedError::conflict(format!("Committed post #{post_seq} not yet synced for steer"))
                })?;

                let Some(trow) = sqlx::query(
                    "SELECT id, current_attempt_id, membership_id FROM turns
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND wake_id = $4 AND status IN ('claimed', 'running')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .fetch_optional(&mut *tx)
                .await?
                else {
                    return Err(FedError::conflict("No active turn for steer"));
                };
                let turn_id: String = trow.try_get("id")?;
                let target_mid: String = trow.try_get("membership_id")?;
                let att_id = trow
                    .try_get::<Option<String>, _>("current_attempt_id")?
                    .ok_or_else(|| FedError::conflict("Turn has no active attempt"))?;
                let supports_steer: i64 = sqlx::query_scalar(
                    "SELECT supports_steer FROM turn_attempts WHERE id = $1",
                )
                .bind(&att_id)
                .fetch_optional(&mut *tx)
                .await?
                .unwrap_or(0);
                if supports_steer == 0 {
                    return Err(FedError::conflict("Active attempt does not support steering"));
                }
                let dup: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2 LIMIT 1",
                )
                .bind(&att_id)
                .bind(post_seq)
                .fetch_optional(&mut *tx)
                .await?;
                if dup.is_none() {
                    let next_seq: i64 = sqlx::query_scalar(
                        "SELECT COALESCE(MAX(steer_seq), 0) + 1 FROM turn_steers WHERE attempt_id = $1",
                    )
                    .bind(&att_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    sqlx::query(
                        "INSERT INTO turn_steers (id, site_id, turn_id, attempt_id, steer_seq, post_seq, instruction, requested_by, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(new_uuid_v4().to_string())
                    .bind(self.site_id())
                    .bind(&turn_id)
                    .bind(&att_id)
                    .bind(next_seq)
                    .bind(post_seq)
                    .bind(&post_body)
                    .bind(requested_by)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
                sqlx::query(
                    "UPDATE thread_wakes SET status = 'cancelled', final_summary = 'Delivered via mid-turn steer', updated_at = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND trigger_post_seq = $4 AND target_membership_id = $5
                       AND wake_mode = 'thread_wake' AND status IN ('held', 'waiting')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(post_seq)
                .bind(&target_mid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
            "reconcile" => {
                let outcome = op
                    .body
                    .get("outcome")
                    .and_then(Value::as_str)
                    .unwrap_or("uncertain");
                let summary = op
                    .body
                    .get("summary")
                    .or_else(|| op.body.get("reason"))
                    .and_then(Value::as_str);
                sqlx::query(
                    "UPDATE turns SET status = $5, outcome_summary = COALESCE($6, outcome_summary),
                         finished_at = $7, updated_at = $7
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND wake_id = $4 AND status = 'reconciling'",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(outcome)
                .bind(summary)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE turn_attempts SET status = $5, summary = COALESCE($6, summary),
                         finished_at = $7
                     WHERE site_id = $1 AND turn_id IN (
                         SELECT id FROM turns WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                     ) AND status IN ('claimed', 'running', 'expired_reconciling')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(outcome)
                .bind(summary)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE thread_runs SET status = $5,
                         summary = CASE WHEN COALESCE($6, '') != '' THEN $6 ELSE summary END,
                         finished_at = COALESCE(finished_at, $7)
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id)
                .bind(outcome)
                .bind(summary)
                .bind(crate::federation::db::ms_to_dt(now_ms).to_rfc3339())
                .execute(&mut *tx)
                .await?;
            }
            other => {
                return Err(FedError::BadRequest(format!(
                    "Unknown control action '{other}'"
                )));
            }
        }

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                None,
                json!({ "wake_id": wake_id, "action": action }),
                true,
            )
            .await?;
        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/workers` (requester's site -> home, or home -> resource site) (Finding 18).
    pub async fn handle_peer_thread_workers(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        let requester_str = op
            .actor
            .as_ref()
            .map(|a| a.as_canonical())
            .or_else(|| {
                op.body
                    .get("requester")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default();
        let requester = Address::from_str(&requester_str).ok();
        let site_filter = op.body.get("site_filter").and_then(Value::as_str);

        let catalog = if op.thread.home_site == self.site_id() && op.origin_site != self.site_id() {
            // Requester's site querying home: verify active membership and forward to paired resource sites.
            let mut rtx = self.db.pool().begin().await?;
            let has_mem = self
                .site_has_active_membership_tx(&mut *rtx, &op.thread, &op.origin_site)
                .await?;
            if let (Some(mid), Some(req_addr)) = (op.membership_id, requester.as_ref()) {
                let _ = self
                    .require_active_membership_tx(&mut *rtx, &op.thread, mid, req_addr)
                    .await?;
            } else if !has_mem {
                return Err(FedError::Forbidden(
                    "Origin site has no active membership on thread".into(),
                ));
            }
            rtx.commit().await?;

            let req_addr = requester
                .as_ref()
                .ok_or_else(|| FedError::BadRequest("Missing requester for worker catalog".into()))?;
            let mut entries: Vec<Value> = self
                .build_local_worker_catalog_for_requester(Some(req_addr), site_filter)
                .await?
                .into_iter()
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect();
            if site_filter.is_none_or(|s| s != self.site_id()) {
                let peer_ids: Vec<String> = sqlx::query_scalar(
                    "SELECT remote_site_id FROM site_pins WHERE site_id = $1",
                )
                .bind(self.site_id())
                .fetch_all(self.db.pool())
                .await
                .unwrap_or_default();
                for peer_site in peer_ids {
                    if peer_site == self.site_id()
                        || site_filter.is_some_and(|s| s != peer_site)
                    {
                        continue;
                    }
                    let fwd = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: new_uuid_v4(),
                        origin_site: self.site_id().to_owned(),
                        destination_site: peer_site.clone(),
                        thread: op.thread.clone(),
                        actor: None,
                        membership_id: None,
                        kind: "workers".into(),
                        issued_at: Utc::now(),
                        body: json!({
                            "requester": req_addr.as_canonical(),
                            "site_filter": peer_site,
                        }),
                    };
                    if let Ok(signed) = self.identity.sign_thread_op(fwd)
                        && let Ok(receipt) = self.send_signed_peer_op("/threads/workers", &signed).await
                        && let Some(arr) = receipt.payload.result.get("workers").and_then(Value::as_array)
                    {
                        entries.extend(arr.iter().cloned());
                    }
                }
            }
            entries
        } else if op.origin_site == op.thread.home_site {
            // Home querying resource site: return requester-filtered local catalog without write lock.
            self.build_local_worker_catalog_for_requester(requester.as_ref(), site_filter)
                .await?
                .into_iter()
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect()
        } else {
            return Err(FedError::Forbidden(
                "Only thread home site may query resource-site worker catalogs".into(),
            ));
        };

        self.identity
            .sign_thread_receipt(ThreadReceiptPayload {
                version: PROTOCOL_VERSION,
                operation_id: op.operation_id,
                origin_site: self.site_id().to_owned(),
                destination_site: op.origin_site,
                request_hash: req_hash.to_owned(),
                status: "committed".into(),
                revision: None,
                result: json!({ "workers": catalog }),
            })
            .map_err(FedError::from)
    }

    /// `POST /peer/v1/threads/provision` (home -> resource site) (Finding 18, 25).
    pub async fn handle_peer_thread_provision(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.origin_site != op.thread.home_site {
            return Err(FedError::Forbidden(
                "Only thread home site may request agent provisioning".into(),
            ));
        }

        let request_id = op
            .body
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing request_id".into()))?;
        let harness = op
            .body
            .get("harness")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing harness".into()))?;
        let model = op.body.get("model").and_then(Value::as_str).unwrap_or("");
        let reasoning_effort = op
            .body
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .unwrap_or("");
        let sandbox_mode = op
            .body
            .get("sandbox_mode")
            .and_then(Value::as_str)
            .unwrap_or("workspace-write");
        let requested_name = op
            .body
            .get("requested_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let requester_addr = op
            .body
            .get("requester")
            .and_then(Value::as_str)
            .unwrap_or("");

        // Read local worker catalog OUTSIDE the write transaction (Finding 25).
        let catalog = self.build_local_worker_catalog(Some(self.site_id())).await?;

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        // Re-check idempotent provisioning by request_id FIRST.
        if let Some(existing) = sqlx::query(
            "SELECT address, worker_address, harness FROM agents
             WHERE site_id = $1 AND provision_request_id = $2",
        )
        .bind(self.site_id())
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "committed",
                    None,
                    json!({
                        "request_id": request_id,
                        "agent_address": existing.try_get::<String, _>("address")?,
                        "worker_address": existing.try_get::<String, _>("worker_address")?,
                        "harness": existing.try_get::<String, _>("harness")?,
                        "deduplicated": true,
                    }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        // Enforce requester policy fail-closed on target worker resource (R14, Finding 18).
        let worker_addr = format!("{harness}@{}", self.site_id());
        let (req_a, w_a) = match (Address::from_str(requester_addr), Address::from_str(&worker_addr)) {
            (Ok(ra), Ok(wa)) => (ra, wa),
            _ => {
                let receipt = self
                    .commit_and_sign_receipt_tx(
                        &mut *tx,
                        &op.origin_site,
                        op.operation_id,
                        req_hash,
                        "rejected",
                        None,
                        json!({
                            "request_id": request_id,
                            "error": "Invalid or missing requester or worker identity",
                        }),
                        true,
                    )
                    .await?;
                tx.commit().await?;
                return Ok(receipt);
            }
        };
        let (dec, _) = self
            .evaluate_single_resource_policy_tx(&mut *tx, &w_a, &req_a, req_a.site == self.site_id())
            .await?;
        if let AgentAccessDecision::Reject { reason } = dec {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "rejected",
                    None,
                    json!({ "request_id": request_id, "error": reason }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        let cap_err = crate::federation::studio_store::validate_worker_selection_against_catalog(
            &catalog,
            harness,
            model,
            (!reasoning_effort.trim().is_empty()).then_some(reasoning_effort),
            sandbox_mode,
        );
        if let Some(reason) = cap_err {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "rejected",
                    None,
                    json!({ "request_id": request_id, "error": reason }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        // Preserve pre-allocated UUIDv4 `agent_id` when supplied so committed post mentions remain immutable.
        let agent_id = match op.body.get("agent_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_id) => {
                let parsed = Uuid::parse_str(raw_id).map_err(|_| {
                    FedError::with_code(400, "invalid_agent_id", "Invalid pre-allocated agent_id", None)
                })?;
                let id_exists: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM agents WHERE site_id = $1 AND lower(agent_id) = lower($2)",
                )
                .bind(self.site_id())
                .bind(parsed.hyphenated().to_string())
                .fetch_one(&mut *tx)
                .await?;
                if id_exists > 0 {
                    let receipt = self
                        .commit_and_sign_receipt_tx(
                            &mut *tx,
                            &op.origin_site,
                            op.operation_id,
                            req_hash,
                            "rejected",
                            None,
                            json!({ "code": "agent_id_taken", "error": "Pre-allocated agent_id already exists" }),
                            true,
                        )
                        .await?;
                    tx.commit().await?;
                    return Ok(receipt);
                }
                parsed
            }
            None => new_uuid_v4(),
        };
        let raw_name = requested_name
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{harness}-{}", &agent_id.simple().to_string()[..6]));
        let agent_addr = Address::with_id(&raw_name, &agent_id, self.site_id())
            .map_err(|e| FedError::with_code(400, "invalid_name", e.to_string(), None))?;

        let taken: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM users WHERE site_id = $1 AND lower(name) = lower($2))
                  + (SELECT COUNT(*) FROM agents WHERE site_id = $1 AND lower(name) = lower($2))",
        )
        .bind(self.site_id())
        .bind(&raw_name)
        .fetch_one(&mut *tx)
        .await?;
        if taken > 0 {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "rejected",
                    None,
                    json!({ "code": "name_taken", "error": format!("Name '{raw_name}' is already taken") }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        let now = now_iso();
        let binding = to_json(&json!({
            "session_id": "",
            "harness": harness,
            "worker_id": "",
            "permission": sandbox_mode,
        }))?;

        sqlx::query(
            "INSERT INTO agents (
                address, site_id, agent_id, name, display_name, home_site, thread_id,
                worker_address, harness, model, reasoning_effort, sandbox_mode,
                permission_policy_version, permission_updated_at, creator_address,
                provision_request_id, harness_binding_json, archived, retired, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9, $10, $11, 1, $12, $13, $14, $15, 0, 0, $16, $16)",
        )
        .bind(agent_addr.as_canonical())
        .bind(self.site_id())
        .bind(agent_id.hyphenated().to_string())
        .bind(&raw_name)
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(&worker_addr)
        .bind(harness)
        .bind(model)
        .bind(reasoning_effort)
        .bind(sandbox_mode)
        .bind(dt_to_ms(Utc::now()))
        .bind(requester_addr)
        .bind(request_id)
        .bind(&binding)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        crate::federation::workspace_fs::ensure_thread_workspace_tx(
            &mut *tx,
            self.site_id(),
            &op.thread,
        )
        .await?;

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                None,
                json!({
                    "request_id": request_id,
                    "agent_address": agent_addr.as_canonical(),
                    "worker_address": worker_addr,
                    "harness": harness,
                }),
                true,
            )
            .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/run` (executing site -> home) (Findings 15, 16, 19, 21).
    pub async fn handle_peer_thread_run(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.thread.home_site != self.site_id() {
            return Err(FedError::BadRequest("Not home site for thread".into()));
        }
        let wake_id_str = op
            .body
            .get("wake_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing wake_id".into()))?;
        let is_final = op.body.get("final").and_then(Value::as_bool).unwrap_or(false);
        let run_seq = op.body.get("run_seq").and_then(Value::as_i64);
        let status = op
            .body
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("running");
        let summary = op.body.get("summary").and_then(Value::as_str).unwrap_or("");
        let final_text = op.body.get("final_text").and_then(Value::as_str).unwrap_or("");
        if let Some(raw_atts) = op.body.get("attachments")
            && !raw_atts.is_null()
        {
            match raw_atts.as_array() {
                Some(arr) if arr.is_empty() => {}
                _ => {
                    return Err(FedError::BadRequest(
                        "Terminal run updates must be text-only; publish attachments via explicit post"
                            .into(),
                    ));
                }
            }
        }
        if is_final && status == "completed" {
            Self::reject_raw_secret_uris(final_text)?;
        }

        let outcome_hash = if is_final {
            Some(sha256_hex(
                format!("{status}|{final_text}|{summary}|[]").as_bytes(),
            ))
        } else {
            None
        };

        let mut tx = self.db.begin_write().await?;
        if let Some(cached) = self
            .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            return Ok(cached);
        }

        let wrow = sqlx::query(
            "SELECT target_membership_id, target_address, executing_site, trigger_post_seq,
                    hop_depth, status, final_publication_status, final_post_seq,
                    final_outcome_hash, last_run_seq
             FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(wake_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Wake not found at home".into()))?;

        let exec_site: String = wrow.try_get("executing_site")?;
        if exec_site != op.origin_site {
            return Err(FedError::Forbidden(
                "Run update origin_site does not match wake executing_site".into(),
            ));
        }

        let target_mid: String = wrow.try_get("target_membership_id")?;
        if let Some(op_mid) = op.membership_id
            && op_mid.to_string() != target_mid
        {
            return Err(FedError::Forbidden(
                "Run update membership_id does not match wake target_membership_id".into(),
            ));
        }

        let cur_status: String = wrow.try_get("status")?;
        let target_addr: String = wrow.try_get("target_address")?;
        let trigger_seq: Option<i64> = wrow.try_get("trigger_post_seq")?;
        let hop_depth: i64 = wrow.try_get("hop_depth")?;
        let prev_outcome_hash: Option<String> = wrow.try_get("final_outcome_hash")?;
        let last_run_seq: i64 = wrow.try_get("last_run_seq")?;

        // Enforce monotonic run_seq when provided.
        if !is_final
            && let Some(rseq) = run_seq
            && rseq <= last_run_seq
        {
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "committed",
                    None,
                    json!({ "wake_id": wake_id_str, "stale_run_seq_ignored": true }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        // First terminal decision at the home wins; reject conflicting final outcome hashes (Finding 19).
        if matches!(
            cur_status.as_str(),
            "completed" | "failed" | "cancelled" | "rejected" | "expired"
        ) {
            if is_final
                && let (Some(prev), Some(inc)) = (prev_outcome_hash.as_deref(), outcome_hash.as_deref())
                && !prev.is_empty()
                && prev != inc
            {
                let receipt = self
                    .commit_and_sign_receipt_tx(
                        &mut *tx,
                        &op.origin_site,
                        op.operation_id,
                        req_hash,
                        "rejected",
                        None,
                        json!({
                            "wake_id": wake_id_str,
                            "code": "outcome_conflict",
                            "error": "Wake already finalized with a different outcome",
                        }),
                        true,
                    )
                    .await?;
                tx.commit().await?;
                return Ok(receipt);
            }
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "committed",
                    None,
                    json!({
                        "wake_id": wake_id_str,
                        "status": cur_status,
                        "publication_status": wrow.try_get::<Option<String>, _>("final_publication_status")?,
                        "seq": wrow.try_get::<Option<i64>, _>("final_post_seq")?,
                    }),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        let mut published_seq: Option<i64> = None;
        let mut pub_status: Option<&'static str> = None;
        let mut rev_out: Option<u64> = None;
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        let mut replacement_membership_id: Option<String> = None;
        let now_ms = dt_to_ms(Utc::now());

        if let Some(replace_req) = op.body.get("replace_agent_request").and_then(Value::as_object) {
            let new_addr_str = replace_req
                .get("replacement_address")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    FedError::BadRequest("replace_agent_request missing replacement_address".into())
                })?;
            let new_addr = Address::from_str(new_addr_str)
                .map_err(|e| FedError::BadRequest(format!("Invalid replacement_address: {e}")))?;
            let new_id = new_addr.discriminator_id().ok_or_else(|| {
                FedError::BadRequest("replacement_address must be an account".into())
            })?;
            if new_addr.site != exec_site {
                return Err(FedError::Forbidden(
                    "Replacement agent must belong to executing_site".into(),
                ));
            }
            let old_mem_row = sqlx::query(
                "SELECT role, trigger_policy, active FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_mid)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(om) = old_mem_row else {
                return Err(FedError::Forbidden("Original membership missing".into()));
            };
            if om.try_get::<i64, _>("active")? == 0 {
                let receipt = self
                    .commit_and_sign_receipt_tx(
                        &mut *tx,
                        &op.origin_site,
                        op.operation_id,
                        req_hash,
                        "rejected",
                        None,
                        json!({ "error": "Membership revoked before session_lost replacement" }),
                        true,
                    )
                    .await?;
                tx.commit().await?;
                return Ok(receipt);
            }
            let role_str: String = om.try_get("role")?;
            let trigger_policy: String = om.try_get("trigger_policy")?;
            let now_r = now_iso();
            let new_mid = new_uuid_v4().to_string();

            sqlx::query(
                "UPDATE thread_memberships SET active = 0, updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_mid)
            .bind(&now_r)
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
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(new_addr.as_canonical())
            .bind(&new_addr.site)
            .bind(new_id)
            .bind(&role_str)
            .bind(&trigger_policy)
            .bind(&now_r)
            .execute(&mut *tx)
            .await?;

            // Charge session_recovery_count ONLY to the affected wake_id (Finding 19).
            sqlx::query(
                "UPDATE thread_wakes
                 SET target_membership_id = $5, target_address = $6,
                     session_recovery_count = session_recovery_count + 1, updated_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(wake_id_str)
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
                   AND status IN ('held', 'waiting', 'admitted')",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_mid)
            .bind(&new_mid)
            .bind(new_addr.as_canonical())
            .bind(now_ms)
            .bind(wake_id_str)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE threads SET summary_agent = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND summary_agent = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_addr)
            .bind(new_addr.as_canonical())
            .execute(&mut *tx)
            .await?;

            let change = self
                .append_home_revision_tx(
                    &mut *tx,
                    &op.thread,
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
                                "member_account_id": new_id,
                                "member_kind": "agent",
                                "role": role_str,
                                "trigger_policy": trigger_policy,
                                "active": true,
                                "admitted_revision": 0,
                                "revoked_revision": null,
                                "created_at": now_r,
                                "updated_at": now_r,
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
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&new_mid)
            .bind(change.revision as i64)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_memberships SET revoked_revision = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_mid)
            .bind(change.revision as i64)
            .execute(&mut *tx)
            .await?;
            rev_out = Some(change.revision);
            replacement_membership_id = Some(new_mid);
        } else if is_final && status == "completed" {
            let mem_active: i64 = sqlx::query_scalar(
                "SELECT active FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(&target_mid)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0);
            let thread_status: String = sqlx::query_scalar(
                "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or_else(|| "closed".into());

            if mem_active == 0 || thread_status != "open" {
                pub_status = Some("rejected");
                sqlx::query(
                    "UPDATE thread_wakes
                     SET status = 'cancelled', final_publication_status = 'rejected',
                         final_summary = $5, final_outcome_hash = $6, updated_at = $7
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(wake_id_str)
                .bind("Membership revoked or thread closed before publication")
                .bind(&outcome_hash)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            } else {
                let trimmed = final_text.trim();
                let is_silent = trimmed.is_empty() || trimmed == "[NO_REPLY]";
                if is_silent {
                    pub_status = Some("silent");
                    sqlx::query(
                        "UPDATE thread_wakes
                         SET status = 'completed', final_publication_status = 'silent',
                             final_summary = $5, final_outcome_hash = $6, updated_at = $7
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(wake_id_str)
                    .bind(summary)
                    .bind(&outcome_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    let author = Address::from_str(&target_addr)
                        .map_err(|e| FedError::BadRequest(e.to_string()))?;
                    let (seq, rev, _wakes, post_holds) = self
                        .commit_home_post_tx(
                            &mut *tx,
                            &op.thread,
                            &author,
                            trigger_seq,
                            final_text,
                            &[],
                            Some(wake_id_str),
                            (hop_depth + 1) as u32,
                            false,
                            None,
                            vec![],
                            false,
                            &[],
                        )
                        .await?;
                    hold_events.extend(post_holds);
                    published_seq = Some(seq);
                    pub_status = Some("committed");
                    rev_out = Some(rev);
                    sqlx::query(
                        "UPDATE thread_wakes
                         SET status = 'completed', final_publication_status = 'committed',
                             final_post_seq = $5, final_summary = $6, final_outcome_hash = $7, updated_at = $8
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(wake_id_str)
                    .bind(seq)
                    .bind(summary)
                    .bind(&outcome_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        } else if is_final {
            pub_status = Some("rejected");
            sqlx::query(
                "UPDATE thread_wakes
                 SET status = $5, final_publication_status = 'rejected',
                     final_summary = $6, final_outcome_hash = $7, updated_at = $8
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(wake_id_str)
            .bind(status)
            .bind(summary)
            .bind(&outcome_hash)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }

        if let Some(rseq) = run_seq {
            sqlx::query(
                "UPDATE thread_wakes SET last_run_seq = MAX(last_run_seq, $5)
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(wake_id_str)
            .bind(rseq)
            .execute(&mut *tx)
            .await?;
        }

        let now = now_iso();
        sqlx::query(
            "UPDATE thread_runs
             SET status = $5,
                 publication_status = COALESCE($6, publication_status),
                 summary = CASE WHEN $7 != '' THEN $7 ELSE summary END,
                 produced_post_seq = COALESCE($8, produced_post_seq),
                 last_run_seq = CASE WHEN $9 IS NOT NULL THEN MAX(last_run_seq, $9) ELSE last_run_seq END,
                 finished_at = CASE WHEN $10 THEN $11 ELSE finished_at END
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(wake_id_str)
        .bind(status)
        .bind(pub_status)
        .bind(summary)
        .bind(published_seq)
        .bind(run_seq)
        .bind(is_final)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        if let Some(r) = self
            .record_home_run_update_tx(&mut *tx, &op.thread, wake_id_str)
            .await?
        {
            rev_out = Some(r);
        }

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                rev_out,
                json!({
                    "wake_id": wake_id_str,
                    "status": status,
                    "publication_status": pub_status,
                    "seq": published_seq,
                    "replacement_membership_id": replacement_membership_id,
                }),
                true,
            )
            .await?;
        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;
        // Emit authorized Studio SSE notifications on home run/post commit (R08).
        {
            let local_tid: String = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| op.thread.thread_id.clone());
            let run_id_opt: Option<String> = sqlx::query_scalar(
                "SELECT run_id FROM thread_runs WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(wake_id_str)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten();
            if let Some(rid) = run_id_opt {
                self.publish_studio_event_with_audience(
                    "run_updated",
                    Some(&local_tid),
                    None,
                    &json!({
                        "runId": rid,
                        "homeSite": op.thread.home_site,
                        "threadId": op.thread.thread_id,
                        "localThreadId": local_tid,
                        "status": status,
                        "summary": summary,
                        "producedPostSeq": published_seq,
                    }),
                    crate::federation::EventAudience::Thread(op.thread.clone()),
                );
            }
            if let Some(seq) = published_seq {
                self.publish_studio_event_with_audience(
                    "post_created",
                    Some(&local_tid),
                    None,
                    &json!({
                        "homeSite": op.thread.home_site,
                        "threadId": op.thread.thread_id,
                        "localThreadId": local_tid,
                        "seq": seq,
                    }),
                    crate::federation::EventAudience::Thread(op.thread.clone()),
                );
            }
        }
        self.notify_outbox();
        self.notify_wake_admission();
        Ok(receipt)
    }

    /// `POST /peer/v1/threads/submit` (member site -> home) (Findings 10, 15, 16, 21, 22; `server-spec.md` §4.4).
    pub async fn handle_peer_thread_submit(
        &self,
        op: ThreadOpPayload,
        req_hash: &str,
    ) -> FedResult<SignedThreadReceipt> {
        if op.thread.home_site != self.site_id() {
            return Err(FedError::BadRequest("Not home site for thread".into()));
        }
        let actor = op
            .actor
            .as_ref()
            .ok_or_else(|| FedError::BadRequest("Submit requires actor".into()))?;
        let membership_id = op
            .membership_id
            .ok_or_else(|| FedError::BadRequest("Submit requires membership_id".into()))?;

        // 1. Replay-before-fetch & pre-fetch authority check (`server-spec.md` §4.4).
        // Never fetch missing attachment bytes for an already-terminal replay or an unauthorized/revoked sender.
        let was_pending: bool;
        {
            let mut conn = self.db.pool().acquire().await?;
            match self
                .lookup_peer_operation_tx(&mut conn, &op.origin_site, op.operation_id, req_hash)
                .await?
            {
                PeerOpLookup::Terminal(cached) => return Ok(cached),
                PeerOpLookup::Pending(_) => was_pending = true,
                PeerOpLookup::Missing => was_pending = false,
            }

            let thread_status: Option<String> = sqlx::query_scalar(
                "SELECT status FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(&mut *conn)
            .await?;
            let Some(tstatus) = thread_status else {
                drop(conn);
                if was_pending {
                    return self
                        .settle_pending_peer_op_rejected(
                            &op.origin_site,
                            op.operation_id,
                            req_hash,
                            "Thread no longer exists",
                        )
                        .await;
                }
                return Err(FedError::NotFound(format!(
                    "Thread {} not found",
                    op.thread
                )));
            };

            let role = match self
                .require_active_membership_tx(&mut conn, &op.thread, membership_id, actor)
                .await
            {
                Ok(role) => role,
                Err(err) => {
                    drop(conn);
                    if was_pending {
                        return self
                            .settle_pending_peer_op_rejected(
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                &err.to_string(),
                            )
                            .await;
                    }
                    return Err(err);
                }
            };

            if op.kind == "post" || op.kind == "edit_post" {
                if !role.can_talk() {
                    drop(conn);
                    if was_pending {
                        return self
                            .settle_pending_peer_op_rejected(
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                "Insufficient role to post",
                            )
                            .await;
                    }
                    return Err(FedError::Forbidden("Insufficient role to post".into()));
                }
                if tstatus != "open" {
                    drop(conn);
                    if was_pending {
                        return self
                            .settle_pending_peer_op_rejected(
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                "Thread is closed",
                            )
                            .await;
                    }
                    return Err(FedError::with_code(
                        409,
                        "thread_closed",
                        "Thread is closed",
                        None,
                    ));
                }
            }
        }

        // 2. Fetch/verify missing attachments NOT yet published in this thread outside the write lock (Finding 10, 21).
        let mut attachments: Vec<AttachmentManifest> = Vec::new();
        let has_edit_attachments = op.kind == "edit_post" && op.body.get("attachments").is_some();
        if op.kind == "post" || op.kind == "edit_post" {
            let text = op.body.get("text").and_then(Value::as_str).unwrap_or("");
            Self::reject_raw_secret_uris(text)?;
            attachments = op
                .body
                .get("attachments")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let op_id_str = op.operation_id.hyphenated().to_string();
            let share = self.share_service_for_sync();
            let all_pending_shas: Vec<String> = attachments
                .iter()
                .map(|a| a.sha256.trim().to_ascii_lowercase())
                .collect();

            for att in &attachments {
                let sha = att.sha256.trim().to_ascii_lowercase();
                let _ = validate_digest(&sha)?;

                // Reuse already-published thread artifact bytes using core records alone (`server-spec.md` §7.2).
                let published_here: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM blob_post_refs r
                     JOIN blobs b ON b.site_id = r.site_id AND b.sha256 = r.sha256
                     WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3 AND r.sha256 = $4
                     LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(&sha)
                .fetch_optional(self.db.pool())
                .await?;
                if published_here.is_some() {
                    continue;
                }

                // If a prior attempt of THIS operation already fetched and held `sha`, verify it is still present.
                let held_here: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM blob_pending_holds h
                     JOIN blobs b ON b.site_id = h.site_id AND b.sha256 = h.sha256
                     WHERE h.site_id = $1 AND h.operation_id = $2 AND h.sha256 = $3
                     LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&op_id_str)
                .bind(&sha)
                .fetch_optional(self.db.pool())
                .await?;
                if held_here.is_some() {
                    match share.exists(sha.clone()).await {
                        Ok(true) => {
                            continue;
                        }
                        Ok(false) => {}
                        Err(err) if is_deferrable_blob_fetch_error(&err) => {
                            return self
                                .persist_pending_peer_submit(
                                    &op,
                                    req_hash,
                                    &all_pending_shas,
                                    &err.to_string(),
                                )
                                .await;
                        }
                        Err(err) => return Err(err),
                    }
                }

                match self
                    .fetch_blob_from_peer_for_thread(
                        &op.origin_site,
                        &op.thread,
                        Some(op.operation_id),
                        &sha,
                        att.size_bytes,
                        Some(&att.media_type),
                    )
                    .await
                {
                    Ok(()) => {}
                    Err(err) if is_deferrable_blob_fetch_error(&err) => {
                        return self
                            .persist_pending_peer_submit(
                                &op,
                                req_hash,
                                &all_pending_shas,
                                &err.to_string(),
                            )
                            .await;
                    }
                    Err(err) => {
                        if was_pending {
                            return self
                                .settle_pending_peer_op_rejected(
                                    &op.origin_site,
                                    op.operation_id,
                                    req_hash,
                                    &err.to_string(),
                                )
                                .await;
                        }
                        return Err(err);
                    }
                }
            }
        }

        // Delegate run_control to home Studio methods AFTER peer idempotency + auth checks (R12, R15).
        if op.kind == "run_control" {
            let mut rtx = self.db.begin_write().await?;
            if let Some(cached) = self
                .check_peer_idempotency_tx(&mut *rtx, &op.origin_site, op.operation_id, req_hash)
                .await?
            {
                return Ok(cached);
            }
            let role = self
                .require_active_membership_tx(&mut *rtx, &op.thread, membership_id, actor)
                .await?;
            let mkind: String = sqlx::query_scalar(
                "SELECT member_kind FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .bind(membership_id.to_string())
            .fetch_one(&mut *rtx)
            .await?;
            let is_human = mkind == "human";
            rtx.commit().await?;

            if op.kind == "run_control" && (!is_human || !role.can_talk()) {
                return Err(FedError::Forbidden("Human talk/admin role required".into()));
            }
            let home_actor = Actor {
                address: actor.clone(),
                is_human,
                user_id: actor.discriminator_id().and_then(|s| Uuid::parse_str(s).ok()),
            };
            let local_id: String = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(self.db.pool())
            .await?
            .ok_or_else(|| FedError::NotFound("Thread not found".into()))?;

            let res = {
                let run_id = op.body.get("run_id").and_then(Value::as_str).unwrap_or("");
                let action = op.body.get("action").and_then(Value::as_str).unwrap_or("");
                let post_seq = op.body.get("post_seq").and_then(Value::as_u64);
                let reason = op
                    .body
                    .get("summary")
                    .or_else(|| op.body.get("reason"))
                    .and_then(Value::as_str);
                let outcome = op
                    .body
                    .get("outcome")
                    .and_then(|v| serde_json::from_value::<crate::federation::types::TurnOutcome>(v.clone()).ok());
                self.control_thread_run_with_outcome(
                    &home_actor, &local_id, run_id, action, post_seq, reason, outcome,
                )
                .await?
            };
            let mut tx = self.db.begin_write().await?;
            if let Some(cached) = self
                .check_peer_idempotency_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
                .await?
            {
                return Ok(cached);
            }
            let receipt = self
                .commit_and_sign_receipt_tx(
                    &mut *tx,
                    &op.origin_site,
                    op.operation_id,
                    req_hash,
                    "committed",
                    None,
                    res,
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(receipt);
        }

        let mut tx = self.db.begin_write().await?;
        let is_settling_pending = match self
            .lookup_peer_operation_tx(&mut *tx, &op.origin_site, op.operation_id, req_hash)
            .await?
        {
            PeerOpLookup::Terminal(cached) => return Ok(cached),
            PeerOpLookup::Pending(_) => true,
            PeerOpLookup::Missing => false,
        };

        let role = match self
            .require_active_membership_tx(&mut *tx, &op.thread, membership_id, actor)
            .await
        {
            Ok(role) => role,
            Err(err) => {
                if is_settling_pending {
                    let receipt = self
                        .settle_pending_peer_op_rejected_tx(
                            &mut *tx,
                            &op.origin_site,
                            op.operation_id,
                            req_hash,
                            &err.to_string(),
                        )
                        .await?;
                    tx.commit().await?;
                    return Ok(receipt);
                }
                return Err(err);
            }
        };
        let actor_kind: String = sqlx::query_scalar(
            "SELECT member_kind FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&op.thread.home_site)
        .bind(&op.thread.thread_id)
        .bind(membership_id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        let actor_is_human = actor_kind == "human";
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        let mut inv_events: Vec<InvitationEventNotice> = Vec::new();

        let (revision, result) = match op.kind.as_str() {
            "post" => {
                if !role.can_talk() {
                    if is_settling_pending {
                        let receipt = self
                            .settle_pending_peer_op_rejected_tx(
                                &mut *tx,
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                "Insufficient role to post",
                            )
                            .await?;
                        tx.commit().await?;
                        return Ok(receipt);
                    }
                    return Err(FedError::Forbidden("Insufficient role to post".into()));
                }
                let thread_status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM threads
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .fetch_optional(&mut *tx)
                .await?;
                if thread_status.as_deref() != Some("open") {
                    if is_settling_pending {
                        let receipt = self
                            .settle_pending_peer_op_rejected_tx(
                                &mut *tx,
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                "Thread is closed or no longer exists",
                            )
                            .await?;
                        tx.commit().await?;
                        return Ok(receipt);
                    }
                    return Err(FedError::with_code(
                        409,
                        "thread_closed",
                        "Thread is closed",
                        None,
                    ));
                }
                let in_reply_to = op.body.get("in_reply_to").and_then(Value::as_i64);
                let text = op.body.get("text").and_then(Value::as_str).unwrap_or("");
                // NEVER trust peer-submitted hop_depth or unverified source_wake_id (R15, S §5.1).
                let (verified_source_wake, derived_hop_depth): (Option<String>, u32) =
                    if actor_is_human {
                        (None, 0)
                    } else {
                        let claimed_wid = op
                            .body
                            .get("source_wake_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let Some(wid) = claimed_wid else {
                            let msg = "Agent peer post requires a recorded source_wake_id";
                            if is_settling_pending {
                                let receipt = self
                                    .settle_pending_peer_op_rejected_tx(
                                        &mut *tx,
                                        &op.origin_site,
                                        op.operation_id,
                                        req_hash,
                                        msg,
                                    )
                                    .await?;
                                tx.commit().await?;
                                return Ok(receipt);
                            }
                            return Err(FedError::Forbidden(msg.into()));
                        };
                        let wrow = sqlx::query(
                            "SELECT hop_depth FROM thread_wakes
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND wake_id = $4 AND target_membership_id = $5
                               AND LOWER(target_address) = LOWER($6)",
                        )
                        .bind(self.site_id())
                        .bind(&op.thread.home_site)
                        .bind(&op.thread.thread_id)
                        .bind(wid)
                        .bind(membership_id.to_string())
                        .bind(actor.as_canonical())
                        .fetch_optional(&mut *tx)
                        .await?;
                        let Some(wrow) = wrow else {
                            let msg = "source_wake_id does not match a recorded wake for this agent and membership";
                            if is_settling_pending {
                                let receipt = self
                                    .settle_pending_peer_op_rejected_tx(
                                        &mut *tx,
                                        &op.origin_site,
                                        op.operation_id,
                                        req_hash,
                                        msg,
                                    )
                                    .await?;
                                tx.commit().await?;
                                return Ok(receipt);
                            }
                            return Err(FedError::Forbidden(msg.into()));
                        };
                        let w_depth = wrow.try_get::<i64, _>("hop_depth")?.max(0) as u32;
                        (Some(wid.to_owned()), w_depth.saturating_add(1))
                    };
                let silent = op
                    .body
                    .get("silent")
                    .map(|v| {
                        v.as_bool()
                            .ok_or_else(|| FedError::BadRequest("silent must be a boolean".into()))
                    })
                    .transpose()?
                    .unwrap_or(false);
                let skipped_targets: Vec<String> = op
                    .body
                    .get("skipped_targets")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()
                    .map_err(|_| {
                        FedError::BadRequest(
                            "skipped_targets must be an array of account addresses".into(),
                        )
                    })?
                    .unwrap_or_default();
                let (seq, rev, wakes, post_holds) = self
                    .commit_home_post_tx(
                        &mut *tx,
                        &op.thread,
                        actor,
                        in_reply_to,
                        text,
                        &attachments,
                        verified_source_wake.as_deref(),
                        derived_hop_depth,
                        false,
                        None,
                        vec![],
                        silent,
                        &skipped_targets,
                    )
                    .await?;
                hold_events.extend(post_holds);
                // Atomically release any pending holds now that `blob_post_refs` are committed.
                sqlx::query(
                    "DELETE FROM blob_pending_holds WHERE site_id = $1 AND operation_id = $2",
                )
                .bind(self.site_id())
                .bind(op.operation_id.hyphenated().to_string())
                .execute(&mut *tx)
                .await?;
                (Some(rev), json!({ "seq": seq, "revision": rev, "wakes": wakes }))
            }
            "edit_post" => {
                if !actor_is_human || !role.can_talk() {
                    if is_settling_pending {
                        let receipt = self
                            .settle_pending_peer_op_rejected_tx(
                                &mut *tx,
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                "Human talk/admin role required to edit post",
                            )
                            .await?;
                        tx.commit().await?;
                        return Ok(receipt);
                    }
                    return Err(FedError::Forbidden(
                        "Human talk/admin role required to edit post".into(),
                    ));
                }
                let seq = op
                    .body
                    .get("seq")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| FedError::BadRequest("edit_post requires seq".into()))?;
                let text = op
                    .body
                    .get("text")
                    .or_else(|| op.body.get("body"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("edit_post requires text".into()))?;
                let silent = op
                    .body
                    .get("silent")
                    .map(|v| {
                        v.as_bool()
                            .ok_or_else(|| FedError::BadRequest("silent must be a boolean".into()))
                    })
                    .transpose()?
                    .unwrap_or(false);
                let skipped_targets: Vec<String> = op
                    .body
                    .get("skipped_targets")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()
                    .map_err(|_| {
                        FedError::BadRequest(
                            "skipped_targets must be an array of account addresses".into(),
                        )
                    })?
                    .unwrap_or_default();
                let expected_edit_seq = op.body.get("expected_edit_seq").and_then(Value::as_i64);
                let atts_override = if has_edit_attachments {
                    Some(attachments.as_slice())
                } else {
                    None
                };
                match self
                    .commit_home_post_edit_tx(
                        &mut *tx,
                        &op.thread,
                        actor,
                        seq,
                        text,
                        atts_override,
                        silent,
                        &skipped_targets,
                        expected_edit_seq,
                    )
                    .await
                {
                    Ok((edit_dto, rev, wakes, cancelled_wakes, edit_holds)) => {
                        hold_events.extend(edit_holds);
                        sqlx::query(
                            "DELETE FROM blob_pending_holds WHERE site_id = $1 AND operation_id = $2",
                        )
                        .bind(self.site_id())
                        .bind(op.operation_id.hyphenated().to_string())
                        .execute(&mut *tx)
                        .await?;
                        (
                            Some(rev),
                            json!({
                                "seq": seq,
                                "editSeq": edit_dto.edit_seq,
                                "revision": rev,
                                "edit": edit_dto,
                                "wakes": wakes,
                                "cancelledWakes": cancelled_wakes,
                            }),
                        )
                    }
                    Err(err) if is_settling_pending => {
                        let receipt = self
                            .settle_pending_peer_op_rejected_tx(
                                &mut *tx,
                                &op.origin_site,
                                op.operation_id,
                                req_hash,
                                &err.to_string(),
                            )
                            .await?;
                        tx.commit().await?;
                        return Ok(receipt);
                    }
                    Err(err) => return Err(err),
                }
            }
            "thread_status" => {
                if !role.can_admin() {
                    return Err(FedError::Forbidden("Admin role required".into()));
                }
                let new_status = op
                    .body
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("Missing status".into()))?;
                if !matches!(new_status, "open" | "closed") {
                    return Err(FedError::BadRequest("Status must be open or closed".into()));
                }
                let (rev, status_holds) = self
                    .set_thread_status_home_tx(&mut *tx, &op.thread, actor, new_status)
                    .await?;
                hold_events.extend(status_holds);
                (Some(rev), json!({ "status": new_status, "revision": rev }))
            }
            "thread_update" => {
                if !role.can_admin() {
                    return Err(FedError::Forbidden("Admin role required".into()));
                }
                let now = now_iso();
                if let Some(title) = op.body.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    sqlx::query(
                        "UPDATE threads SET title = $4, auto_title = 0, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(title)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                }
                if let Some(labels) = op.body.get("labels").and_then(Value::as_array) {
                    sqlx::query(
                        "UPDATE threads SET labels_json = $4, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(to_json(labels)?)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                }
                if let Some(st) = op.body.get("status").and_then(Value::as_str)
                    && matches!(st, "open" | "closed")
                {
                    let (rev, status_holds) = self
                        .set_thread_status_home_tx(&mut *tx, &op.thread, actor, st)
                        .await?;
                    hold_events.extend(status_holds);
                    (Some(rev), json!({ "status": st, "revision": rev }))
                } else {
                    let meta_val = self
                        .build_thread_meta_effect_value_tx(&mut *tx, &op.thread)
                        .await?;
                    let ch = self
                        .append_home_revision_tx(
                            &mut *tx,
                            &op.thread,
                            vec![RevisionEffect {
                                collection: "thread".into(),
                                key: "meta".into(),
                                value: meta_val,
                            }],
                            &[],
                        )
                        .await?;
                    (Some(ch.revision), json!({ "revision": ch.revision }))
                }
            }
            "invite" => {
                if !actor_is_human || !role.can_admin() {
                    return Err(FedError::Forbidden("Human admin role required to invite".into()));
                }
                let invitee_str = op
                    .body
                    .get("invitee")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("Missing invitee".into()))?;
                let invitee = Address::from_str(invitee_str)
                    .map_err(|e| FedError::BadRequest(format!("Invalid invitee: {e}")))?;
                let inv_role = op.body.get("role").and_then(Value::as_str).unwrap_or("read");
                if !matches!(inv_role, "read" | "talk" | "admin") {
                    return Err(FedError::BadRequest("Invalid invitation role".into()));
                }
                let expires_at = op.body.get("expires_at").and_then(Value::as_str);
                let title: String = sqlx::query_scalar(
                    "SELECT title FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .fetch_one(&mut *tx)
                .await?;
                let inv_id = new_uuid_v4().to_string();
                let now = now_iso();
                sqlx::query(
                    "INSERT INTO thread_invitations (
                        invitation_id, site_id, home_site, thread_id, thread_title,
                        inviter_address, invitee_address, invitee_site, invitee_account_id,
                        role, status, expires_at, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', $11, $12, $12)",
                )
                .bind(&inv_id)
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(&title)
                .bind(actor.as_canonical())
                .bind(invitee.as_canonical())
                .bind(&invitee.site)
                .bind(invitee.discriminator_id().unwrap_or(""))
                .bind(inv_role)
                .bind(expires_at)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                if invitee.site != self.site_id() {
                    let inv_op = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: new_uuid_v4(),
                        origin_site: self.site_id().to_owned(),
                        destination_site: invitee.site.clone(),
                        thread: op.thread.clone(),
                        actor: None,
                        membership_id: None,
                        kind: "invite".into(),
                        issued_at: Utc::now(),
                        body: json!({
                            "invitation_id": inv_id,
                            "invitee": invitee.as_canonical(),
                            "inviter": actor.as_canonical(),
                            "role": inv_role,
                            "title": title,
                            "expires_at": expires_at,
                        }),
                    };
                    self.enqueue_peer_op_tx(&mut *tx, "/threads/invite", inv_op).await?;
                }
                inv_events.push(InvitationEventNotice {
                    kind: "invitation_created",
                    invitation_id: inv_id.clone(),
                    thread: op.thread.clone(),
                    thread_title: title,
                    inviter: actor.as_canonical(),
                    invitee: invitee.as_canonical(),
                    role: inv_role.to_owned(),
                    status: "pending".to_owned(),
                    expires_at: expires_at.map(str::to_owned),
                    created_at: now.clone(),
                    updated_at: Some(now),
                });
                (None, json!({ "invitation_id": inv_id, "status": "pending" }))
            }
            "invitation_withdraw" => {
                if !actor_is_human || !role.can_admin() {
                    return Err(FedError::Forbidden("Human admin role required".into()));
                }
                let inv_id = op
                    .body
                    .get("invitation_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("Missing invitation_id".into()))?;
                let now = now_iso();
                let withdrawn_row = sqlx::query(
                    "UPDATE thread_invitations SET status = 'withdrawn', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND invitation_id = $4 AND status = 'pending'
                     RETURNING thread_title, inviter_address, invitee_address, role, expires_at, created_at",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(inv_id)
                .bind(&now)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(r) = withdrawn_row {
                    inv_events.push(InvitationEventNotice {
                        kind: "invitation_updated",
                        invitation_id: inv_id.to_owned(),
                        thread: op.thread.clone(),
                        thread_title: r.try_get("thread_title")?,
                        inviter: r.try_get("inviter_address")?,
                        invitee: r.try_get("invitee_address")?,
                        role: r.try_get("role")?,
                        status: "withdrawn".to_owned(),
                        expires_at: r.try_get("expires_at")?,
                        created_at: r.try_get("created_at")?,
                        updated_at: Some(now),
                    });
                }
                (None, json!({ "invitation_id": inv_id, "status": "withdrawn" }))
            }
            "membership_update" => {
                if !actor_is_human || !role.can_admin() {
                    return Err(FedError::Forbidden("Human admin role required".into()));
                }
                let target_str = op
                    .body
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("Missing target".into()))?;
                let target = Address::from_str(target_str)
                    .map_err(|e| FedError::BadRequest(format!("Invalid target: {e}")))?;
                let tid = target.discriminator_id().unwrap_or("");
                let mrow = sqlx::query(
                    "SELECT membership_id, member_address, member_site, member_account_id, member_kind,
                            role, trigger_policy, admitted_revision, created_at
                     FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND member_site = $4 AND member_account_id = $5 AND active = 1",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(&target.site)
                .bind(tid)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| FedError::NotFound("Target membership not found".into()))?;
                let mid: String = mrow.try_get("membership_id")?;
                let cur_role: String = mrow.try_get("role")?;
                let cur_tp: String = mrow.try_get("trigger_policy")?;
                let new_role = op.body.get("role").and_then(Value::as_str).unwrap_or(&cur_role);
                if cur_role == "creator" && new_role != "creator" {
                    return Err(FedError::Forbidden("Cannot demote thread creator".into()));
                }
                if !matches!(new_role, "read" | "talk" | "admin" | "creator") {
                    return Err(FedError::BadRequest("Invalid role".into()));
                }
                let new_tp = op
                    .body
                    .get("trigger_policy")
                    .and_then(Value::as_str)
                    .unwrap_or(&cur_tp);
                if !matches!(new_tp, "mention" | "auto") {
                    return Err(FedError::BadRequest("Invalid trigger_policy".into()));
                }
                let now = now_iso();
                sqlx::query(
                    "UPDATE thread_memberships SET role = $5, trigger_policy = $6, updated_at = $7
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(&mid)
                .bind(new_role)
                .bind(new_tp)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                let ch = self
                    .append_home_revision_tx(
                        &mut *tx,
                        &op.thread,
                        vec![RevisionEffect {
                            collection: "memberships".into(),
                            key: mid.clone(),
                            value: json!({
                                "membership_id": mid,
                                "member_address": mrow.try_get::<String, _>("member_address")?,
                                "member_site": mrow.try_get::<String, _>("member_site")?,
                                "member_account_id": mrow.try_get::<String, _>("member_account_id")?,
                                "member_kind": mrow.try_get::<String, _>("member_kind")?,
                                "role": new_role,
                                "trigger_policy": new_tp,
                                "active": true,
                                "admitted_revision": mrow.try_get::<i64, _>("admitted_revision")?,
                                "revoked_revision": null,
                                "created_at": mrow.try_get::<String, _>("created_at")?,
                                "updated_at": now,
                            }),
                        }],
                        &[],
                    )
                    .await?;
                (Some(ch.revision), json!({ "membership_id": mid, "role": new_role, "revision": ch.revision }))
            }
            "remove_member" => {
                if !actor_is_human || !role.can_admin() {
                    return Err(FedError::Forbidden("Human admin role required".into()));
                }
                let target_mid_s = op
                    .body
                    .get("target_membership_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FedError::BadRequest("Missing target_membership_id".into()))?;
                let target_mid = parse_uuid(target_mid_s)?;
                let (rev, rem_holds) = self
                    .remove_membership_home_tx(&mut *tx, &op.thread, target_mid, actor)
                    .await?;
                hold_events.extend(rem_holds);
                (Some(rev), json!({ "removed": target_mid_s, "revision": rev }))
            }
            "leave" => {
                let (rev, rem_holds) = self
                    .remove_membership_home_tx(&mut *tx, &op.thread, membership_id, actor)
                    .await?;
                hold_events.extend(rem_holds);
                (Some(rev), json!({ "removed": membership_id, "revision": rev }))
            }
            "fuse_commit" => {
                if !actor_is_human || !role.can_talk() {
                    return Err(FedError::Forbidden("Human with talk role required to commit Fuse".into()));
                }
                let source_seqs: Vec<i64> = serde_json::from_value(
                    op.body.get("source_seqs").cloned().unwrap_or_else(|| json!([])),
                )
                .map_err(|e| FedError::BadRequest(format!("Invalid source_seqs: {e}")))?;
                let markdown = op.body.get("markdown").and_then(Value::as_str).unwrap_or("");
                let (seq, rev, fuse_holds) = self
                    .commit_fuse_agreement_home_tx(&mut *tx, &op.thread, actor, &source_seqs, markdown)
                    .await?;
                hold_events.extend(fuse_holds);
                (Some(rev), json!({ "seq": seq, "revision": rev }))
            }
            "summary_update" => {
                if !role.can_talk() {
                    return Err(FedError::Forbidden("Talk role required to update summary".into()));
                }
                let raw_summary = op.body.get("summary").and_then(Value::as_str).unwrap_or("").trim();
                let base_ts = op.body.get("base_summary_updated_at").and_then(Value::as_str);
                let has_base = op.body.get("base_summary_updated_at").is_some();
                let now = now_iso();
                let actor_canon = actor.as_canonical();
                if has_base && matches!(Self::strip_outer_markdown_fence(raw_summary), "" | "NO_SUMMARY") {
                    (None, json!({ "skipped": "empty_summary" }))
                } else {
                let (updated, new_summary) = if has_base {
                    self.apply_summary_refresh_tx(
                        &mut *tx, &op.thread, op.body.get("wake_id").and_then(Value::as_str),
                        &actor_canon, raw_summary, base_ts,
                    ).await?
                } else {
                    let result = sqlx::query(
                        "UPDATE threads SET summary = $4, summary_author = $6, summary_updated_at = $5,
                             summary_revision = current_revision, summary_post_seq = current_seq, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(raw_summary)
                    .bind(&now)
                    .bind(&actor_canon)
                    .execute(&mut *tx)
                    .await?;
                    (result, raw_summary)
                };
                if updated.rows_affected() > 0 {
                    let meta_val = self
                        .build_thread_meta_effect_value_tx(&mut *tx, &op.thread)
                        .await?;
                    let ch = self
                        .append_home_revision_tx(
                            &mut *tx,
                            &op.thread,
                            vec![RevisionEffect {
                                collection: "thread".into(),
                                key: "meta".into(),
                                value: meta_val,
                            }],
                            &[],
                        )
                        .await?;
                    (Some(ch.revision), json!({ "summary": new_summary, "revision": ch.revision }))
                } else {
                    (None, json!({ "skipped": "stale_summary_base" }))
                }
                }
            }
            "summary_agent" => {
                if !actor_is_human || !role.can_admin() {
                    return Err(FedError::Forbidden("Human admin role required".into()));
                }
                let sa = op.body.get("summary_agent").and_then(Value::as_str);
                if let Some(addr_s) = sa.filter(|s| !s.trim().is_empty()) {
                    let active_ag: Option<i64> = sqlx::query_scalar(
                        "SELECT 1 FROM thread_memberships
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                           AND LOWER(member_address) = LOWER($4) AND member_kind = 'agent' AND active = 1",
                    )
                    .bind(self.site_id())
                    .bind(&op.thread.home_site)
                    .bind(&op.thread.thread_id)
                    .bind(addr_s)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if active_ag.is_none() {
                        return Err(FedError::BadRequest("summary_agent must be an active thread agent".into()));
                    }
                }
                let now = now_iso();
                sqlx::query(
                    "UPDATE threads SET summary_agent = $4, updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(sa)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                let meta_val = self
                    .build_thread_meta_effect_value_tx(&mut *tx, &op.thread)
                    .await?;
                let ch = self
                    .append_home_revision_tx(
                        &mut *tx,
                        &op.thread,
                        vec![RevisionEffect {
                            collection: "thread".into(),
                            key: "meta".into(),
                            value: meta_val,
                        }],
                        &[],
                    )
                    .await?;
                (Some(ch.revision), json!({ "summaryAgent": sa, "revision": ch.revision }))
            }
            "summary_refresh" => {
                if !role.can_talk() {
                    return Err(FedError::Forbidden("Talk role required".into()));
                }
                (None, self.queue_summary_refresh_tx(&mut *tx, &op.thread, actor).await?)
            }
            "reserve_agent" => {
                if !role.can_talk() {
                    return Err(FedError::Forbidden("Talk role required to reserve an agent".into()));
                }
                let res_id = op
                    .body
                    .get("reservation_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("res-{}", &new_uuid_v4().simple().to_string()[..10]));
                let agent_id_s = op
                    .body
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| new_uuid_v4().hyphenated().to_string());
                let agent_uuid = Uuid::parse_str(&agent_id_s)
                    .map_err(|_| FedError::with_code(400, "invalid_agent_id", "Invalid agent_id", None))?;
                let target_site = op.body.get("target_site").and_then(Value::as_str).unwrap_or("");
                let name = op.body.get("name").and_then(Value::as_str).unwrap_or("");
                let validated_name = crate::federation::studio_store::validate_agent_name(name)?;
                let display_name = op
                    .body
                    .get("display_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&validated_name);
                let res_addr = Address::with_id(&validated_name, &agent_uuid, target_site)
                    .map_err(|e| FedError::with_code(400, "invalid_name", e.to_string(), None))?;
                let now = now_iso();

                let active_count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM thread_agent_reservations
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND status IN ('reserved', 'pending_approval', 'provisioning')",
                )
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .fetch_one(&mut *tx)
                .await?;
                if active_count >= crate::federation::studio_store::MAX_ACTIVE_RESERVATIONS_PER_THREAD {
                    let receipt = self
                        .commit_and_sign_receipt_tx(
                            &mut *tx,
                            &op.origin_site,
                            op.operation_id,
                            req_hash,
                            "rejected",
                            None,
                            json!({
                                "code": "reservation_limit_exceeded",
                                "error": "Thread active agent reservation limit exceeded",
                            }),
                            true,
                        )
                        .await?;
                    tx.commit().await?;
                    return Ok(receipt);
                }

                if let Err(err) = self
                    .ensure_reservation_name_available_tx(
                        &mut *tx,
                        &op.thread,
                        &validated_name,
                        target_site.eq_ignore_ascii_case(self.site_id()),
                        None,
                    )
                    .await
                {
                    let receipt = self
                        .commit_and_sign_receipt_tx(
                            &mut *tx,
                            &op.origin_site,
                            op.operation_id,
                            req_hash,
                            "rejected",
                            None,
                            json!({ "code": "name_taken", "error": err.to_string() }),
                            true,
                        )
                        .await?;
                    tx.commit().await?;
                    return Ok(receipt);
                }

                // Derive source_wake_id, triggered_by_seq, and source_hop_depth strictly at home (R15).
                let (verified_trig_seq, verified_src_wake, verified_src_hop): (Option<i64>, Option<String>, i64) =
                    if actor_is_human {
                        (op.body.get("triggered_by_seq").and_then(Value::as_i64), None, 0)
                    } else if let Some(wid) = op
                        .body
                        .get("source_wake_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let wrow = sqlx::query(
                            "SELECT trigger_post_seq, hop_depth FROM thread_wakes
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                               AND wake_id = $4 AND target_membership_id = $5
                               AND LOWER(target_address) = LOWER($6)",
                        )
                        .bind(self.site_id())
                        .bind(&op.thread.home_site)
                        .bind(&op.thread.thread_id)
                        .bind(wid)
                        .bind(membership_id.to_string())
                        .bind(actor.as_canonical())
                        .fetch_optional(&mut *tx)
                        .await?
                        .ok_or_else(|| {
                            FedError::Forbidden(
                                "reserve_agent source_wake_id does not match a recorded wake for this agent".into(),
                            )
                        })?;
                        (
                            wrow.try_get::<Option<i64>, _>("trigger_post_seq")?,
                            Some(wid.to_owned()),
                            wrow.try_get::<i64, _>("hop_depth")?.max(0),
                        )
                    } else {
                        return Err(FedError::Forbidden(
                            "Agent reserve_agent requires a recorded source_wake_id".into(),
                        ));
                    };

                sqlx::query(
                    "INSERT OR IGNORE INTO thread_agent_reservations (
                        id, site_id, home_site, thread_id, agent_id, address, name, display_name,
                        worker_address, target_site, harness, model, reasoning_effort, sandbox_mode,
                        trigger_policy, reason, requester_address, requester_membership_id,
                        requester_is_human, triggered_by_seq, source_wake_id, source_hop_depth,
                        status, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 'mention', $15, $16, $17, $18, $19, $20, $21, 'reserved', $22, $22)",
                )
                .bind(&res_id)
                .bind(self.site_id())
                .bind(&op.thread.home_site)
                .bind(&op.thread.thread_id)
                .bind(agent_uuid.hyphenated().to_string())
                .bind(res_addr.as_canonical())
                .bind(&validated_name)
                .bind(display_name)
                .bind(op.body.get("worker_address").and_then(Value::as_str).unwrap_or(""))
                .bind(target_site)
                .bind(op.body.get("harness").and_then(Value::as_str).unwrap_or(""))
                .bind(op.body.get("model").and_then(Value::as_str).unwrap_or(""))
                .bind(op.body.get("reasoning_effort").and_then(Value::as_str))
                .bind(op.body.get("sandbox_mode").and_then(Value::as_str).unwrap_or("workspace-write"))
                .bind(op.body.get("reason").and_then(Value::as_str).unwrap_or(""))
                .bind(actor.as_canonical())
                .bind(membership_id.to_string())
                .bind(if actor_is_human { 1 } else { 0 })
                .bind(verified_trig_seq)
                .bind(verified_src_wake.as_deref())
                .bind(verified_src_hop)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                let eff = self
                    .build_reservation_effect_tx(&mut *tx, &op.thread, &res_id)
                    .await?;
                let rev_effects = eff.into_iter().collect::<Vec<_>>();
                let ch = self
                    .append_home_revision_tx(&mut *tx, &op.thread, rev_effects, &[])
                    .await?;
                (
                    Some(ch.revision),
                    json!({
                        "id": res_id,
                        "status": "reserved",
                        "agentId": agent_uuid.hyphenated().to_string(),
                        "address": res_addr.as_canonical(),
                        "handle": format!("@{}", res_addr.as_canonical()),
                        "revision": ch.revision,
                    }),
                )
            }
            other => {
                return Err(FedError::BadRequest(format!(
                    "Unsupported submit kind '{other}'"
                )));
            }
        };

        let receipt = self
            .commit_and_sign_receipt_tx(
                &mut *tx,
                &op.origin_site,
                op.operation_id,
                req_hash,
                "committed",
                revision,
                result,
                true,
            )
            .await?;
        tx.commit().await?;
        self.publish_hold_events(&hold_events).await;
        for ev in &inv_events {
            self.publish_invitation_event(ev);
        }
        // Emit authorized Studio SSE notification on peer submission commit (R08).
        {
            let local_tid: String = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&op.thread.home_site)
            .bind(&op.thread.thread_id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| op.thread.thread_id.clone());
            let evt_name = match op.kind.as_str() {
                "post" | "fuse_commit" => "post_created",
                "edit_post" => "post_edited",
                _ => "thread_updated",
            };
            let seq_opt = receipt.payload.result.get("seq").and_then(Value::as_i64);
            let edit_seq_opt = receipt.payload.result.get("editSeq").and_then(Value::as_i64);
            let mut evt_payload = json!({
                "homeSite": op.thread.home_site,
                "threadId": op.thread.thread_id,
                "localThreadId": local_tid,
                "seq": seq_opt,
                "revision": revision,
            });
            if let Some(es) = edit_seq_opt {
                evt_payload["editSeq"] = json!(es);
            }
            if let Some(edit_val) = receipt.payload.result.get("edit") {
                evt_payload["edit"] = edit_val.clone();
            }
            self.publish_studio_event_with_audience(
                evt_name,
                Some(&local_tid),
                None,
                &evt_payload,
                crate::federation::EventAudience::Thread(op.thread.clone()),
            );
        }
        self.notify_outbox();
        self.notify_wake_admission();
        Ok(receipt)
    }

    /// Resume any pending home peer submissions waiting for attachment bytes (`server-spec.md` §4.4).
    ///
    /// Called on startup and Share Server recovery. Re-attempts missing blob fetches under the original
    /// `operation_id`, rechecks live membership and open thread state, and atomically settles each
    /// resolved submission to `'committed'` or `'rejected'` (releasing `blob_pending_holds`).
    /// Returns the number of pending submissions settled to a terminal state.
    pub async fn resume_pending_peer_submissions(&self) -> FedResult<usize> {
        let rows = sqlx::query(
            "SELECT origin_site, operation_id, request_hash, pending_op_json
             FROM peer_operations
             WHERE site_id = $1 AND status = 'pending' AND pending_op_json IS NOT NULL
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut settled = 0usize;
        for row in rows {
            let origin_site: String = match row.try_get("origin_site") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let op_id_str: String = match row.try_get("operation_id") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let request_hash: String = match row.try_get("request_hash") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let pending_op_json: String = match row.try_get("pending_op_json") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let op: ThreadOpPayload = match serde_json::from_str(&pending_op_json) {
                Ok(op) => op,
                Err(err) => {
                    tracing::warn!(
                        site = self.site_id(),
                        origin_site = %origin_site,
                        operation_id = %op_id_str,
                        error = %err,
                        "Skipping pending peer submission with corrupt pending_op_json"
                    );
                    continue;
                }
            };
            match self.handle_peer_thread_submit(op, &request_hash).await {
                Ok(receipt)
                    if receipt.payload.status == "committed"
                        || receipt.payload.status == "rejected" =>
                {
                    settled += 1;
                }
                Ok(_) => {
                    // Still waiting on bytes / Share Server availability.
                }
                Err(err) => {
                    tracing::warn!(
                        site = self.site_id(),
                        origin_site = %origin_site,
                        operation_id = %op_id_str,
                        error = %err,
                        "Resuming pending peer submission failed"
                    );
                }
            }
        }
        Ok(settled)
    }

    fn share_service_for_sync(&self) -> Arc<dyn ShareService> {
        Arc::clone(&self.share)
    }

    /// Stream a thread-scoped blob from a pinned peer through the single Share Server ingest pipeline,
    /// verifying exact size (including 0-byte) and SHA-256 before recording local presence (Findings 21, 24).
    pub(crate) async fn fetch_blob_from_peer_for_thread(
        &self,
        peer_site: &str,
        thread: &ThreadRef,
        operation_id: Option<Uuid>,
        sha256: &str,
        expected_size: u64,
        media_type_hint: Option<&str>,
    ) -> FedResult<()> {
        let sha_lower = sha256.trim().to_ascii_lowercase();
        let _ = validate_digest(&sha_lower)?;
        if expected_size > self.config.max_blob_bytes {
            return Err(FedError::PayloadTooLarge(format!(
                "Blob {sha_lower} size {expected_size} exceeds max_blob_bytes"
            )));
        }

        let peer = self
            .resolve_pinned_peer(peer_site)
            .await?
            .filter(|pin| !pin.blocked)
            .ok_or_else(|| FedError::Forbidden(format!("No active pairing with '{peer_site}'")))?;
        let origin = self.peer_babylon_origin(peer_site).await?.ok_or_else(|| {
            FedError::babylon_unavailable(format!(
                "Peer '{peer_site}' has no configured Share Server origin"
            ))
        })?;
        let peer_babylon_origin =
            super::peering::validate_peer_endpoint_url(&origin, self.config.allow_loopback_peers)?;
        let share = self.share_service_for_sync();
        let stored = share
            .fetch_from_peer(
                SharePeerFetchReq {
                    source_site: peer_site.to_owned(),
                    peer_babylon_origin,
                    peer_trust_domain: peer.trust_domain,
                    thread: thread.clone(),
                    operation_id,
                    sha256: sha_lower,
                    expected_size,
                    max_bytes: self.config.max_blob_bytes,
                },
                self.site_id().to_owned(),
            )
            .await?;

        let media_type = media_type_hint
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("application/octet-stream");
        sqlx::query(
            "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(self.site_id())
        .bind(&stored.sha256)
        .bind(media_type)
        .bind(stored.size_bytes as i64)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }
}
