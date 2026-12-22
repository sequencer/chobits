//! SQLite database connectivity and v2 schema initialization for Misakas.
//!
//! Only the site's Misakas server accesses its SQLite database (`WAL` + `BEGIN IMMEDIATE` + `FKs`).
//! Legacy `misakas_prompt_submissions` rows are never read or imported as queued work.

use crate::federation::types::{FedError, FedResult};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Connection, Sqlite, SqlitePool, Transaction};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

pub(crate) fn dt_to_ms(dt: DateTime<Utc>) -> i64 {
    dt.timestamp_millis()
}

pub(crate) fn ms_to_dt(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

pub(crate) fn parse_uuid(raw: &str) -> FedResult<Uuid> {
    Uuid::parse_str(raw).map_err(|e| FedError::Internal(anyhow::anyhow!("Invalid UUID '{raw}': {e}")))
}

pub(crate) fn parse_json(raw: &str) -> FedResult<Value> {
    serde_json::from_str(raw)
        .map_err(|e| FedError::Internal(anyhow::anyhow!("Invalid JSON in database: {e}")))
}

pub(crate) fn to_json(val: &impl Serialize) -> FedResult<String> {
    serde_json::to_string(val).map_err(|e| FedError::Internal(e.into()))
}

pub async fn open_sqlite_pool(path_or_url: &str) -> Result<SqlitePool> {
    let trimmed = path_or_url.trim();
    if trimmed == ":memory:" || trimmed == "sqlite::memory:" {
        let opts = SqliteConnectOptions::new()
            .in_memory(true)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));
        return SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .context("Opening in-memory SQLite database");
    }

    let raw_path = trimmed
        .strip_prefix("sqlite://")
        .or_else(|| trimmed.strip_prefix("sqlite:"))
        .unwrap_or(trimmed);
    anyhow::ensure!(
        !raw_path.is_empty(),
        "SQLite database path must not be empty"
    );
    let path = Path::new(raw_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating database directory {}", parent.display()))?;
    }

    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(10));

    SqlitePoolOptions::new()
        .max_connections(8)
        .after_release(|conn, _| {
            Box::pin(async move {
                // A dropped Transaction queues an asynchronous rollback. Wait for
                // it before deciding whether an interrupted BEGIN left a writer
                // lock behind. Closing the connection rolls back abandoned work.
                if conn.is_in_transaction() {
                    conn.ping().await?;
                    if conn.is_in_transaction() {
                        tracing::warn!("Discarding SQLite connection with an open transaction");
                        return Ok(false);
                    }
                }
                Ok(true)
            })
        })
        .connect_with(opts)
        .await
        .with_context(|| format!("Opening SQLite database {}", path.display()))
}

#[derive(Clone)]
pub struct FedDb {
    pool: SqlitePool,
}

impl FedDb {
    pub async fn open(url: &str) -> Result<Self> {
        let pool = open_sqlite_pool(url).await?;
        let db = Self { pool };
        tokio::time::timeout(Duration::from_secs(20), db.initialize())
            .await
            .context("Timed out initializing federation SQLite schema")??;
        Ok(db)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Start an immediate write transaction so concurrent writers serialize deterministically
    /// without SQLITE_BUSY read-to-write upgrade deadlocks.
    pub async fn begin_write(&self) -> Result<Transaction<'_, Sqlite>, sqlx::Error> {
        self.pool.begin_with("BEGIN IMMEDIATE").await
    }

    async fn initialize(&self) -> Result<()> {
        sqlx::raw_sql(include_str!("../../sql/002_federation_harness.sql"))
            .execute(&self.pool)
            .await
            .context("Applying sql/002_federation_harness.sql")?;
        sqlx::raw_sql(include_str!("../../sql/003_studio_backend.sql"))
            .execute(&self.pool)
            .await
            .context("Applying sql/003_studio_backend.sql")?;

        // Idempotent column migrations for existing SQLite databases upgrading to v2.
        let migrations: &[(&str, &str, &str)] = &[
            ("fed_site_config", "site_uuid", "TEXT NOT NULL DEFAULT ''"),
            ("fed_users", "archived", "INTEGER NOT NULL DEFAULT 0"),
            ("fed_users", "archived_at", "TEXT"),
            ("fed_users", "archived_by", "TEXT"),
            (
                "fed_correspondents",
                "archived",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("fed_correspondents", "archived_at", "TEXT"),
            ("fed_correspondents", "archived_by", "TEXT"),
            ("fed_directory_sites", "site_uuid", "TEXT"),
            ("fed_directory_sites", "trust_domain", "TEXT"),
            (
                "fed_envelopes",
                "references_json",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "fed_origin_deliveries",
                "last_receipt_seq",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("fed_origin_deliveries", "replacement_address", "TEXT"),
            (
                "fed_mailbox_deliveries",
                "receipt_seq",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            ("fed_mailbox_deliveries", "included_in_turn_id", "TEXT"),
            ("fed_mailbox_deliveries", "hold_id", "TEXT"),
            ("fed_mailbox_deliveries", "pending_request_id", "TEXT"),
            (
                "fed_mailbox_deliveries",
                "retracted",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "fed_mailbox_deliveries",
                "wake_attempted",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("fed_mailbox_deliveries", "expires_at", "INTEGER"),
            ("fed_mailbox_deliveries", "effective_payload", "TEXT"),
            ("fed_mailbox_deliveries", "effective_attachments", "TEXT"),
            (
                "fed_pending_requests",
                "original_from",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("fed_pending_requests", "invoked_by", "TEXT"),
            ("fed_pending_requests", "sponsored_by", "TEXT"),
            ("fed_pending_requests", "local_studio_ctx", "TEXT"),
            (
                "fed_pending_requests",
                "wire_content_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            (
                "fed_pending_requests",
                "authorized_content_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            (
                "fed_pending_requests",
                "permission_auth",
                "TEXT NOT NULL DEFAULT '{}'",
            ),
            ("fed_request_revisions", "action_id", "TEXT"),
            (
                "fed_request_revisions",
                "raw_payload_json",
                "TEXT NOT NULL DEFAULT '{}'",
            ),
            (
                "fed_request_revisions",
                "authorized_payload_json",
                "TEXT NOT NULL DEFAULT '{}'",
            ),
            (
                "fed_request_revisions",
                "wire_content_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            (
                "fed_request_revisions",
                "authorized_content_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("fed_holds", "origin_site", "TEXT NOT NULL DEFAULT ''"),
            ("fed_holds", "delivery_seq", "INTEGER"),
            (
                "fed_holds",
                "authorized_content_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("fed_holds", "manual_hold", "INTEGER NOT NULL DEFAULT 0"),
            ("fed_holds", "thread_id", "TEXT"),
            ("fed_holds", "thread_post_seq", "INTEGER"),
            ("fed_holds", "parent_hold_id", "TEXT"),
            ("fed_holds", "expires_at", "INTEGER"),
            (
                "fed_turns",
                "unstarted_requeue_count",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("fed_turns", "cancel_requested_by", "TEXT"),
            (
                "fed_turn_attempts",
                "worker_instance_id",
                "TEXT NOT NULL DEFAULT ''",
            ),
            (
                "fed_turn_attempts",
                "last_checkpoint_seq",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "fed_turn_attempts",
                "last_checkpoint_hash",
                "TEXT NOT NULL DEFAULT ''",
            ),
            (
                "fed_turn_attempts",
                "claimed_session_id",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("fed_turn_attempts", "session_id", "TEXT NOT NULL DEFAULT ''"),
            ("fed_turn_attempts", "agent_token_hash", "TEXT"),
            ("fed_turn_steers", "steer_seq", "INTEGER NOT NULL DEFAULT 0"),
            (
                "studio_thread_participants",
                "last_seen_post_seq",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "studio_thread_participants",
                "consumed_post_seqs",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            ("studio_thread_post_receipts", "read_at", "TEXT"),
            ("studio_thread_post_receipts", "mention_handled_at", "TEXT"),
            ("studio_thread_runs", "pending_request_id", "TEXT"),
            (
                "studio_thread_runs",
                "kind",
                "TEXT NOT NULL DEFAULT 'thread_wake'",
            ),
            ("studio_thread_runs", "hop_depth", "INTEGER NOT NULL DEFAULT 0"),
            (
                "studio_hold_meta",
                "approvers_json",
                "TEXT NOT NULL DEFAULT '[]'",
            ),
            (
                "fed_resource_shares",
                "policy",
                "TEXT NOT NULL DEFAULT 'always_ask'",
            ),
            ("fed_resource_shares", "expires_at", "TEXT"),
            ("fed_resource_shares", "last_requested_at", "TEXT"),
            (
                "fed_resource_shares",
                "request_count",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "fed_resource_shares",
                "updated_at",
                "TEXT NOT NULL DEFAULT ''",
            ),
            ("studio_agents", "agent_id", "TEXT NOT NULL DEFAULT ''"),
            ("studio_agents", "workspace_id", "TEXT NOT NULL DEFAULT ''"),
            ("studio_agents", "harness_config", "TEXT"),
            ("studio_agents", "sandbox_mode", "TEXT NOT NULL DEFAULT ''"),
            (
                "studio_agents",
                "permission_policy_version",
                "INTEGER NOT NULL DEFAULT 1",
            ),
            (
                "studio_agents",
                "permission_updated_at",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "studio_projects",
                "trust_local_peers",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "fed_pending_requests",
                "studio_peer_waived",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("fed_peer_requests", "peer_trust_domain", "TEXT"),
            ("fed_peer_requests", "pair_nonce", "TEXT NOT NULL DEFAULT ''"),
        ];
        for (table, column, definition) in migrations {
            let exists: i64 = sqlx::query_scalar(&format!(
                "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{column}'"
            ))
            .fetch_one(&self.pool)
            .await
            .with_context(|| format!("Inspecting pragma_table_info({table}.{column})"))?;
            if exists == 0 {
                let alter_sql = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
                sqlx::query(&alter_sql)
                    .execute(&self.pool)
                    .await
                    .with_context(|| format!("Applying migration: {alter_sql}"))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;

    #[tokio::test]
    async fn abandoned_immediate_transaction_does_not_block_the_next_writer() {
        use sqlx::{TransactionManager, sqlite::SqliteTransactionManager};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.db");
        let db = FedDb::open(path.to_str().unwrap()).await.unwrap();
        // Force reuse of the affected slot even when the pool has spare capacity.
        let mut held = Vec::new();
        for _ in 1..db.pool().options().get_max_connections() {
            held.push(db.pool().acquire().await.unwrap());
        }
        let mut conn = db.pool().acquire().await.unwrap();
        // Model cancellation after SQLite handles BEGIN and before the caller
        // receives a Transaction guard with rollback-on-drop.
        SqliteTransactionManager::begin(&mut conn, Some("BEGIN IMMEDIATE".into()))
            .await
            .unwrap();
        sqlx::query("CREATE TABLE uncommitted (n INTEGER)")
            .execute(&mut *conn)
            .await
            .unwrap();
        conn.return_to_pool().await;

        let mut tx = db.begin_write().await.unwrap();
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name = 'uncommitted'")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(count, 0);
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn v2_schema_enforces_wal_fk_and_creates_all_v2_tables() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("v2.db");
        let db = FedDb::open(db_path.to_str().unwrap()).await.unwrap();

        let jm: String = sqlx::query_scalar("PRAGMA journal_mode;")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(jm.to_ascii_lowercase(), "wal");

        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys;")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(fk, 1);

        // Verify all v2 tables exist and obsolete v1 tables do not
        let tables: Vec<String> = sqlx::query("SELECT name FROM sqlite_master WHERE type='table'")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>(0))
            .collect();

        for required in [
            "fed_harness_worker_leases",
            "fed_turn_frames",
            "fed_retired_session_aliases",
            "fed_worker_policy_states",
            "fed_idempotency_keys",
            "fed_withdrawal_tombstones",
            "fed_holds",
            "fed_pending_requests",
            "fed_turn_attempts",
            "studio_agents",
            "studio_thread_participants",
        ] {
            assert!(
                tables.iter().any(|t| t == required),
                "missing table {required}"
            );
        }
        assert!(!tables.iter().any(|t| t == "fed_canonical_history"));
        assert!(!tables.iter().any(|t| t == "fed_compactions"));

        // Verify immediate write transaction works
        let mut tx = db.begin_write().await.unwrap();
        sqlx::query(
            "INSERT INTO fed_harness_worker_leases (site_id, harness, worker_instance_id, worker_id, lease_expires_at)
             VALUES ('site-a', 'codex', '880e8400-e29b-41d4-a716-446655440003', 'misaka-codex', 9999999999)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
}
