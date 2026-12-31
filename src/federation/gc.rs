//! Core owns reachability and GC policy. Babylon inventories and deletes objects.
use super::blobs::BLOB_STAGE_TTL_MS;
use super::service_boundaries::ShareService;
use crate::federation::db::{FedDb, dt_to_ms};
use crate::federation::types::{FedError, FedResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::BTreeSet;
/// Summary of an offline Share Server garbage collection sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineGcReport {
    pub reachable_count: usize,
    pub inventoried_count: usize,
    pub deleted_digests: Vec<String>,
    pub pruned_blob_rows: u64,
    pub pruned_expired_stages: u64,
}

/// Returns `true` when `site_maintenance.gc_active != 0` (meaning an offline GC sweep
/// is currently active or was interrupted and requires a clean completion sweep before
/// reopening object/reference writes).
pub async fn is_site_gc_active(pool: &SqlitePool, site_id: &str) -> FedResult<bool> {
    let active: Option<i64> =
        sqlx::query_scalar("SELECT gc_active FROM site_maintenance WHERE site_id = $1")
            .bind(site_id)
            .fetch_optional(pool)
            .await?;
    Ok(active.unwrap_or(0) != 0)
}

fn normalize_valid_sha256(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.len() == 64
        && lower
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Some(lower)
    } else {
        None
    }
}

fn extract_attachment_digests_from_value(val: &Value, out: &mut BTreeSet<String>) {
    let arrays = [
        val.get("attachments").and_then(Value::as_array),
        val.get("body")
            .and_then(|b| b.get("attachments"))
            .and_then(Value::as_array),
        val.get("payload")
            .and_then(|p| p.get("body"))
            .and_then(|b| b.get("attachments"))
            .and_then(Value::as_array),
    ];
    for arr in arrays.into_iter().flatten() {
        for item in arr {
            if let Some(raw_sha) = item.get("sha256").and_then(Value::as_str)
                && let Some(norm) = normalize_valid_sha256(raw_sha)
            {
                out.insert(norm);
            }
        }
    }
}

/// Enumerate every SHA-256 digest reachable from core SQLite records at `now_ms`:
/// 1. Committed post references (`blob_post_refs`, including folded posts).
/// 2. Draft-backed or unexpired 24-hour private stages (`blob_stages` where `COALESCE(staged_at, created_at) + 24h > now_ms`).
/// 3. Pending transfer/submission holds (`blob_pending_holds`, regardless of age).
/// 4. Attachment manifests inside pending `thread_pending_submissions`, `peer_operations`, and `peer_outbox`.
pub async fn enumerate_reachable_digests_tx(
    tx: &mut SqliteConnection,
    site_id: &str,
    now_ms: i64,
) -> FedResult<BTreeSet<String>> {
    let mut reachable = BTreeSet::new();

    // 1. Committed post references (includes folded posts).
    let post_refs: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT sha256 FROM blob_post_refs WHERE site_id = $1")
            .bind(site_id)
            .fetch_all(&mut *tx)
            .await?;
    for sha in post_refs {
        if let Some(norm) = normalize_valid_sha256(&sha) {
            reachable.insert(norm);
        }
    }

    // 2. Unexpired 24h private stages and saved draft attachments.
    let active_stages: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT sha256 FROM blob_stages
         WHERE site_id = $1 AND COALESCE(staged_at, created_at) + $2 > $3
         UNION SELECT sha256 FROM draft_blob_stages WHERE site_id = $1",
    )
    .bind(site_id)
    .bind(BLOB_STAGE_TTL_MS)
    .bind(now_ms)
    .fetch_all(&mut *tx)
    .await?;
    for sha in active_stages {
        if let Some(norm) = normalize_valid_sha256(&sha) {
            reachable.insert(norm);
        }
    }

    // 3. Pending holds (never expire by age while pending).
    let pending_holds: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT sha256 FROM blob_pending_holds WHERE site_id = $1")
            .bind(site_id)
            .fetch_all(&mut *tx)
            .await?;
    for sha in pending_holds {
        if let Some(norm) = normalize_valid_sha256(&sha) {
            reachable.insert(norm);
        }
    }

    // 4a. Pending local submissions (payload_json may be JSON with attachments or plain text body).
    let pending_subs: Vec<String> = sqlx::query_scalar(
        "SELECT payload_json FROM thread_pending_submissions
         WHERE site_id = $1 AND status = 'pending'",
    )
    .bind(site_id)
    .fetch_all(&mut *tx)
    .await?;
    for raw in pending_subs {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            extract_attachment_digests_from_value(&val, &mut reachable);
        }
    }

    // 4b. Pending home peer operations waiting for bytes (fail closed if JSON is corrupt).
    let pending_peer_ops: Vec<String> = sqlx::query_scalar(
        "SELECT pending_op_json FROM peer_operations
         WHERE site_id = $1 AND status = 'pending' AND pending_op_json IS NOT NULL",
    )
    .bind(site_id)
    .fetch_all(&mut *tx)
    .await?;
    for raw in pending_peer_ops {
        let val: Value = serde_json::from_str(&raw).map_err(|e| {
            FedError::conflict(format!(
                "Offline GC aborted: corrupt pending_op_json in peer_operations: {e}"
            ))
        })?;
        extract_attachment_digests_from_value(&val, &mut reachable);
    }

    // 4c. Pending outbound peer outbox operations (fail closed if JSON is corrupt).
    let pending_outbox: Vec<String> = sqlx::query_scalar(
        "SELECT signed_op_json FROM peer_outbox
         WHERE site_id = $1 AND status = 'pending'",
    )
    .bind(site_id)
    .fetch_all(&mut *tx)
    .await?;
    for raw in pending_outbox {
        let val: Value = serde_json::from_str(&raw).map_err(|e| {
            FedError::conflict(format!(
                "Offline GC aborted: corrupt signed_op_json in peer_outbox: {e}"
            ))
        })?;
        extract_attachment_digests_from_value(&val, &mut reachable);
    }

    Ok(reachable)
}

/// Run an exclusive offline Share Server garbage collection sweep.
///
/// Persists `site_maintenance.gc_active = 1` before sweeping so any interruption keeps
/// writes paused until a subsequent sweep completes cleanly. Refuses to run when
/// `active_writers_check() > 0`.
pub async fn run_offline_gc_sweep<F>(
    db: &FedDb,
    site_id: &str,
    share: &dyn ShareService,
    active_writers_check: F,
) -> FedResult<OfflineGcReport>
where
    F: Fn() -> usize,
{
    let active_now = active_writers_check();
    if active_now > 0 {
        return Err(FedError::conflict(format!(
            "Refusing offline GC while {active_now} Share Server writer(s) are active"
        )));
    }

    let started_ms = dt_to_ms(Utc::now());
    {
        let mut tx = db.begin_write().await?;
        sqlx::query(
            "INSERT INTO site_maintenance (site_id, gc_active, started_at, updated_at)
             VALUES ($1, 1, $2, $2)
             ON CONFLICT (site_id) DO UPDATE SET
                 gc_active = 1,
                 started_at = COALESCE(site_maintenance.started_at, excluded.started_at),
                 updated_at = excluded.updated_at",
        )
        .bind(site_id)
        .bind(started_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }

    // Re-verify exclusion after `gc_active = 1` is durably persisted.
    let active_after_mark = active_writers_check();
    if active_after_mark > 0 {
        return Err(FedError::conflict(format!(
            "Offline GC paused with gc_active=1: {active_after_mark} writer(s) active after exclusion barrier"
        )));
    }

    let now_ms = dt_to_ms(Utc::now());
    let reachable = {
        let mut conn = db.pool().acquire().await?;
        enumerate_reachable_digests_tx(&mut conn, site_id, now_ms).await?
    };

    // Inventory complete objects; fail closed (leaving gc_active=1) if inventory fails.
    let stored = share.list_complete_digests().await?;
    let inventoried_count = stored.len();

    let mut deleted_digests = Vec::new();
    for digest in stored {
        if !reachable.contains(&digest) {
            share.delete_object(digest.clone()).await?;
            deleted_digests.push(digest);
        }
    }

    // Discard abandoned partial staging files once writers are excluded.
    share.cleanup_abandoned_staging().await;

    // Remove expired stage records and unreachable local presence rows, then clear gc_active = 0.
    let active_before_commit = active_writers_check();
    if active_before_commit > 0 {
        return Err(FedError::conflict(format!(
            "Offline GC paused with gc_active=1: {active_before_commit} writer(s) detected before finalizing sweep"
        )));
    }

    let mut tx = db.begin_write().await?;
    let final_now_ms = dt_to_ms(Utc::now());
    let final_reachable = enumerate_reachable_digests_tx(&mut *tx, site_id, final_now_ms).await?;

    let expired_res = sqlx::query(
        "DELETE FROM blob_stages
         WHERE site_id = $1 AND COALESCE(staged_at, created_at) + $2 <= $3
           AND id NOT IN (SELECT id FROM draft_blob_stages WHERE site_id = $1)",
    )
    .bind(site_id)
    .bind(BLOB_STAGE_TTL_MS)
    .bind(final_now_ms)
    .execute(&mut *tx)
    .await?;
    let pruned_expired_stages = expired_res.rows_affected();

    let existing_blob_rows: Vec<String> =
        sqlx::query_scalar("SELECT sha256 FROM blobs WHERE site_id = $1")
            .bind(site_id)
            .fetch_all(&mut *tx)
            .await?;
    let mut pruned_blob_rows = 0u64;
    for raw_sha in existing_blob_rows {
        let keep =
            normalize_valid_sha256(&raw_sha).is_some_and(|norm| final_reachable.contains(&norm));
        if !keep {
            let del = sqlx::query("DELETE FROM blobs WHERE site_id = $1 AND sha256 = $2")
                .bind(site_id)
                .bind(&raw_sha)
                .execute(&mut *tx)
                .await?;
            pruned_blob_rows += del.rows_affected();
        }
    }

    sqlx::query(
        "UPDATE site_maintenance
         SET gc_active = 0, started_at = NULL, updated_at = $2
         WHERE site_id = $1",
    )
    .bind(site_id)
    .bind(final_now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(OfflineGcReport {
        reachable_count: final_reachable.len(),
        inventoried_count,
        deleted_digests,
        pruned_blob_rows,
        pruned_expired_stages,
    })
}
