//! SQLite database connectivity and clean-cut v3 schema initialization for Chobits.
//!
//! Only the site's Chobits server accesses its SQLite database (`WAL` + `BEGIN IMMEDIATE` + `FKs`).
//! Incompatible existing databases (v1/v2 or missing `schema_meta.schema_version = '3'`) are
//! rejected clearly without modifying them.

use crate::federation::types::{FedError, FedResult};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions,
    SqliteSynchronous, SqliteTransactionManager,
};
use sqlx::{Connection, Sqlite, SqlitePool, Transaction, TransactionManager};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

pub const EXPECTED_SCHEMA_VERSION: &str = "3";

/// Retired v1/v2 table names that must never be present or migrated in a v3 database.
const RETIRED_LEGACY_TABLES: &[&str] = &[
    "chobits_prompt_submissions",
    "fed_envelopes",
    "fed_origin_deliveries",
    "fed_mailbox_deliveries",
    "fed_withdrawal_tombstones",
    "fed_pending_requests",
    "fed_request_revisions",
    "fed_sender_pauses",
    "fed_pending_correlations",
    "fed_retired_session_aliases",
    "fed_correspondents",
    "fed_holds",
    "fed_compactions",
    "fed_canonical_history",
    "studio_hold_meta",
    "studio_threads",
    "studio_thread_posts",
    "studio_thread_participants",
];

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

/// Roll back any uncommitted transaction left open when a connection returns to the pool.
///
/// In `sqlx-sqlite` 0.8, `Pool::begin_with("BEGIN IMMEDIATE")` has an `.await` point
/// (`lock_handle()`) after `BEGIN IMMEDIATE` has already executed and incremented
/// `transaction_depth`, before `Transaction` is constructed. Cancelling a task (e.g. a
/// dropped HTTP/peer request) at that point skips `Transaction::drop`, returning a
/// connection that still holds SQLite's WAL write lock.
async fn rollback_leaked_sqlite_transaction(
    conn: &mut SqliteConnection,
) -> Result<bool, sqlx::Error> {
    if SqliteTransactionManager::get_transaction_depth(conn) == 0 {
        return Ok(true);
    }
    // Drain any asynchronous `start_rollback` already queued by a normal `Transaction::drop`
    // on the connection's FIFO worker channel before inspecting depth again.
    conn.ping().await?;
    while SqliteTransactionManager::get_transaction_depth(conn) > 0 {
        if let Err(err) = SqliteTransactionManager::rollback(conn).await {
            tracing::warn!(
                error = %err,
                "Closing SQLite connection after failed rollback of leaked transaction"
            );
            return Ok(false);
        }
    }
    Ok(true)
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
            .after_release(|conn, _meta| Box::pin(rollback_leaked_sqlite_transaction(conn)))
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
        .after_release(|conn, _meta| Box::pin(rollback_leaked_sqlite_transaction(conn)))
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
        // Inspect existing non-memory SQLite files strictly read-only BEFORE configuring WAL
        // so incompatible legacy databases are rejected without modifying a single byte.
        Self::preflight_readonly_check(url).await?;
        let pool = open_sqlite_pool(url).await?;
        let db = Self { pool };
        tokio::time::timeout(Duration::from_secs(20), db.initialize())
            .await
            .context("Timed out initializing v3 SQLite schema")??;
        Ok(db)
    }

    async fn preflight_readonly_check(path_or_url: &str) -> Result<()> {
        let trimmed = path_or_url.trim();
        if trimmed == ":memory:" || trimmed == "sqlite::memory:" {
            return Ok(());
        }
        let raw_path = trimmed
            .strip_prefix("sqlite://")
            .or_else(|| trimmed.strip_prefix("sqlite:"))
            .unwrap_or(trimmed);
        let path = Path::new(raw_path);
        if !path.exists() {
            return Ok(());
        }
        let len = std::fs::metadata(path)
            .with_context(|| format!("Stat SQLite database {}", path.display()))?
            .len();
        if len == 0 {
            return Ok(());
        }

        let opts = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .busy_timeout(Duration::from_secs(10));
        let ro_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .with_context(|| format!("Opening SQLite database {} read-only for compatibility check", path.display()))?;
        let check_res = Self::verify_schema_compatible(&ro_pool, true).await;
        ro_pool.close().await;
        check_res
    }

    async fn verify_schema_compatible(pool: &SqlitePool, allow_empty: bool) -> Result<()> {
        let existing_tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .context("Inspecting existing SQLite tables")?;

        if existing_tables.is_empty() {
            if allow_empty {
                return Ok(());
            }
            bail!("SQLite database has no tables after initialization");
        }

        let found_legacy: Vec<&str> = RETIRED_LEGACY_TABLES
            .iter()
            .copied()
            .filter(|legacy| existing_tables.iter().any(|t| t == legacy))
            .collect();
        if !found_legacy.is_empty() {
            bail!(
                "Incompatible legacy Chobits state detected (found retired tables: {}). \
                 Chobits v3 is a clean-cut rewrite with no legacy migration or importer; \
                 start with a fresh v3 state directory or remove the incompatible database.",
                found_legacy.join(", ")
            );
        }

        if !existing_tables.iter().any(|t| t == "schema_meta") {
            bail!(
                "Incompatible SQLite database: missing 'schema_meta' table (found tables: {}). \
                 Chobits v3 requires a fresh schema_version='{EXPECTED_SCHEMA_VERSION}' baseline.",
                existing_tables.join(", ")
            );
        }

        let version: Option<String> = sqlx::query_scalar(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
        )
        .fetch_optional(pool)
        .await
        .context("Reading schema_meta.schema_version")?;

        match version.as_deref() {
            Some(EXPECTED_SCHEMA_VERSION) => Ok(()),
            Some(other) => bail!(
                "Incompatible Chobits schema_version '{other}' (expected '{EXPECTED_SCHEMA_VERSION}'). \
                 Chobits v3 does not run legacy upgrade migrations; use a fresh v3 state directory."
            ),
            None => bail!(
                "Incompatible SQLite database: 'schema_meta' has no 'schema_version' entry \
                 (expected '{EXPECTED_SCHEMA_VERSION}')."
            ),
        }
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
        let existing_tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await
        .context("Inspecting existing SQLite tables")?;

        if existing_tables.is_empty() {
            let mut tx = self
                .begin_write()
                .await
                .context("Starting atomic v3 schema initialization transaction")?;
            sqlx::raw_sql(include_str!("../../sql/001_chobits_v3.sql"))
                .execute(&mut *tx)
                .await
                .context("Applying sql/001_chobits_v3.sql")?;
            sqlx::raw_sql(include_str!("../../sql/002_project_plans.sql"))
                .execute(&mut *tx)
                .await?;
            tx.commit()
                .await
                .context("Committing atomic v3 schema initialization transaction")?;
        } else {
            Self::verify_schema_compatible(&self.pool, false).await?;
            sqlx::raw_sql(include_str!("../../sql/002_project_plans.sql"))
                .execute(&self.pool)
                .await?;

            let mut tx = self.begin_write().await?;
            for (old_table, new_table) in [
                ("directory_sites", "peer_sites"),
                ("directory_resources", "site_resources"),
            ] {
                let has_old: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = $1)",
                )
                .bind(old_table)
                .fetch_one(&mut *tx)
                .await?;
                let has_new: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = $1)",
                )
                .bind(new_table)
                .fetch_one(&mut *tx)
                .await?;
                if has_old && !has_new {
                    sqlx::query(&format!("ALTER TABLE {old_table} RENAME TO {new_table}"))
                        .execute(&mut *tx)
                        .await?;
                }
            }
            let columns: Vec<String> =
                sqlx::query_scalar("SELECT name FROM pragma_table_info('thread_posts')")
                    .fetch_all(&mut *tx)
                    .await?;
            if !columns.iter().any(|name| name == "silent") {
                sqlx::query("ALTER TABLE thread_posts ADD COLUMN silent INTEGER NOT NULL DEFAULT 0")
                    .execute(&mut *tx)
                    .await?;
            }
            if !columns.iter().any(|name| name == "skipped_targets_json") {
                sqlx::query(
                    "ALTER TABLE thread_posts ADD COLUMN skipped_targets_json TEXT NOT NULL DEFAULT '[]'",
                )
                .execute(&mut *tx)
                .await?;
            }
            let draft_column: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('user_thread_drafts')
                 WHERE name = 'spawn_agent_json')",
            )
            .fetch_one(&mut *tx)
            .await?;
            if !draft_column {
                sqlx::query("ALTER TABLE user_thread_drafts ADD COLUMN spawn_agent_json TEXT")
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        }
        let mut tx = self.begin_write().await?;
        sqlx::raw_sql(include_str!("../../sql/003_studio_completion.sql"))
            .execute(&mut *tx)
            .await?;
        sqlx::raw_sql(include_str!("../../sql/004_project_repositories.sql"))
            .execute(&mut *tx)
            .await?;
        let draft_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('user_thread_drafts')")
                .fetch_all(&mut *tx)
                .await?;
        if !draft_columns.iter().any(|name| name == "attachments_json") {
            sqlx::query("ALTER TABLE user_thread_drafts ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]'")
                .execute(&mut *tx)
                .await?;
        }
        if !draft_columns.iter().any(|name| name == "version") {
            // Keep older copies (including their protected attachments) for manual recovery.
            sqlx::raw_sql(
                "ALTER TABLE user_thread_drafts ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
                 ALTER TABLE user_thread_drafts ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
                 WITH ranked AS (
                     SELECT id, row_number() OVER (
                         PARTITION BY site_id, lower(viewer_address)
                         ORDER BY updated_at DESC, rowid DESC
                     ) AS position FROM user_thread_drafts
                 )
                 UPDATE user_thread_drafts SET archived = 1
                 WHERE id IN (SELECT id FROM ranked WHERE position > 1);
                 CREATE UNIQUE INDEX one_active_thread_draft
                 ON user_thread_drafts(site_id, lower(viewer_address)) WHERE archived = 0;",
            )
            .execute(&mut *tx)
            .await?;
        }
        // Only the owner's pre-thread stage is retained, even when users share a digest.
        sqlx::query(
            "CREATE VIEW IF NOT EXISTS draft_blob_stages AS
             SELECT s.id, s.site_id, s.sha256 FROM user_thread_drafts d
             JOIN json_each(d.attachments_json) a
             JOIN blob_stages s ON s.site_id = d.site_id AND s.home_site = d.site_id
               AND s.thread_id = '' AND lower(s.actor_address) = lower(d.viewer_address)
               AND s.sha256 = json_extract(a.value, '$.sha256')",
        )
        .execute(&mut *tx)
        .await?;
        if !draft_columns.iter().any(|name| name == "base_ref") {
            sqlx::query("ALTER TABLE user_thread_drafts ADD COLUMN base_ref TEXT")
                .execute(&mut *tx)
                .await?;
        }
        if !draft_columns.iter().any(|name| name == "empty_workspace") {
            sqlx::query("ALTER TABLE user_thread_drafts ADD COLUMN empty_workspace INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
        }
        if !draft_columns.iter().any(|name| name == "repositories_json") {
            sqlx::query("ALTER TABLE user_thread_drafts ADD COLUMN repositories_json TEXT NOT NULL DEFAULT '[]'")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::raw_sql(include_str!("../../sql/009_thread_repositories.sql"))
            .execute(&mut *tx)
            .await
            .context("Applying sql/009_thread_repositories.sql")?;
        let provider_column: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('studio_completion_provider')
             WHERE name = 'provider_json')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !provider_column {
            // NULL preserves the original DeepSeek endpoint and credential binding.
            sqlx::query("ALTER TABLE studio_completion_provider ADD COLUMN provider_json TEXT")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::raw_sql(include_str!("../../sql/005_service_boundaries.sql"))
            .execute(&mut *tx)
            .await?;

        let has_thread_grants: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('secret_leases') WHERE name = 'granted_at')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !has_thread_grants {
            sqlx::raw_sql(include_str!("../../sql/006_thread_secret_grants.sql"))
                .execute(&mut *tx)
                .await
                .context("Migrating thread secret grants")?;
        }

        let versioned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('user_secrets') WHERE name = 'version')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !versioned {
            sqlx::raw_sql(include_str!("../../sql/007_secret_versions.sql"))
                .execute(&mut *tx)
                .await
                .context("Versioning saved secrets and grants")?;
            sqlx::raw_sql(include_str!("../../sql/008_secret_audit.sql"))
                .execute(&mut *tx)
                .await
                .context("Installing secret lifecycle audit")?;
        }

        // Only new threads with a provisional title opt into automatic replacement.
        let has_auto_title: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('threads') WHERE name = 'auto_title')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !has_auto_title {
            sqlx::query("ALTER TABLE threads ADD COLUMN auto_title INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
        }

        // `threads.summary_author`: record committed summary authorship for workspace link resolution.
        let threads_has_summary_author: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('threads') WHERE name = 'summary_author')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !threads_has_summary_author {
            sqlx::query("ALTER TABLE threads ADD COLUMN summary_author TEXT")
                .execute(&mut *tx)
                .await?;
        }

        // `blob_stages.staged_at`: give pre-upgrade private stages a full 24h stage lifetime
        // from migration so existing drafts remain sendable (`docs/deployment-and-ci.md`).
        let stage_has_staged_at: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('blob_stages') WHERE name = 'staged_at')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !stage_has_staged_at {
            let now_ms = chrono::Utc::now().timestamp_millis();
            sqlx::query("ALTER TABLE blob_stages ADD COLUMN staged_at INTEGER")
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE blob_stages SET staged_at = $1 WHERE staged_at IS NULL")
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
        }

        // `peer_operations.pending_op_json`: retain recoverable signed input alongside signed pending receipt.
        let peer_op_has_pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_operations') WHERE name = 'pending_op_json')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !peer_op_has_pending {
            sqlx::query("ALTER TABLE peer_operations ADD COLUMN pending_op_json TEXT")
                .execute(&mut *tx)
                .await?;
        }

        // `peer_outbox.enqueue_seq`: durable per-stream enqueue order, immune to millisecond ties.
        let outbox_has_seq: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('peer_outbox') WHERE name = 'enqueue_seq')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !outbox_has_seq {
            sqlx::query("ALTER TABLE peer_outbox ADD COLUMN enqueue_seq INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE peer_outbox SET enqueue_seq = rowid WHERE enqueue_seq = 0")
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_peer_outbox_stream_order
             ON peer_outbox(site_id, status, destination_site, home_site, thread_id, enqueue_seq)",
        )
        .execute(&mut *tx)
        .await?;

        // `turn_steers` auto-steer metadata columns (ack-gated wake settlement + full InputSnapshot).
        let steer_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('turn_steers')")
                .fetch_all(&mut *tx)
                .await?;
        for (col, ddl) in [
            ("wake_id", "ALTER TABLE turn_steers ADD COLUMN wake_id TEXT"),
            (
                "input_snapshot_json",
                "ALTER TABLE turn_steers ADD COLUMN input_snapshot_json TEXT",
            ),
            (
                "context_cursor_after",
                "ALTER TABLE turn_steers ADD COLUMN context_cursor_after INTEGER",
            ),
            (
                "snapshot_revision",
                "ALTER TABLE turn_steers ADD COLUMN snapshot_revision INTEGER",
            ),
            (
                "hop_depth",
                "ALTER TABLE turn_steers ADD COLUMN hop_depth INTEGER",
            ),
            (
                "edit_seq",
                "ALTER TABLE turn_steers ADD COLUMN edit_seq INTEGER NOT NULL DEFAULT 0",
            ),
        ] {
            if !steer_columns.iter().any(|name| name == col) {
                sqlx::query(ddl).execute(&mut *tx).await?;
            }
        }

        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('worker_accounts') WHERE name = 'probe_started_at')",
        ).fetch_one(&mut *tx).await? {
            sqlx::query("ALTER TABLE worker_accounts ADD COLUMN probe_started_at TEXT")
                .execute(&mut *tx).await?;
        }

        let has_quota_groups: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('worker_accounts') WHERE name = 'quota_groups_json')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !has_quota_groups {
            sqlx::query("ALTER TABLE worker_accounts ADD COLUMN quota_groups_json TEXT NOT NULL DEFAULT '[]'")
                .execute(&mut *tx)
                .await?;
        }

        // Append-only post edits (`sql/010_post_edits.sql`) and edit-aware wake/run/hold columns.
        sqlx::raw_sql(include_str!("../../sql/010_post_edits.sql"))
            .execute(&mut *tx)
            .await
            .context("Applying sql/010_post_edits.sql")?;

        sqlx::raw_sql(include_str!("../../sql/011_resource_events.sql"))
            .execute(&mut *tx)
            .await
            .context("Applying sql/011_resource_events.sql")?;

        let wake_has_edit_seq: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('thread_wakes') WHERE name = 'trigger_edit_seq')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !wake_has_edit_seq {
            sqlx::query("ALTER TABLE thread_wakes ADD COLUMN trigger_edit_seq INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
            sqlx::query("DROP INDEX IF EXISTS idx_thread_wakes_dedup")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "CREATE UNIQUE INDEX idx_thread_wakes_dedup
                 ON thread_wakes (site_id, home_site, thread_id, trigger_post_seq, trigger_edit_seq, target_membership_id)
                 WHERE wake_mode = 'thread_wake' AND trigger_post_seq IS NOT NULL AND target_membership_id != ''",
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query("DROP INDEX IF EXISTS idx_thread_wakes_dedup_reservation")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "CREATE UNIQUE INDEX idx_thread_wakes_dedup_reservation
                 ON thread_wakes (site_id, home_site, thread_id, trigger_post_seq, trigger_edit_seq, reservation_id)
                 WHERE wake_mode = 'thread_wake' AND trigger_post_seq IS NOT NULL AND reservation_id IS NOT NULL",
            )
            .execute(&mut *tx)
            .await?;
        }

        let hold_has_edit_seq: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('execution_holds') WHERE name = 'trigger_edit_seq')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !hold_has_edit_seq {
            sqlx::query("ALTER TABLE execution_holds ADD COLUMN trigger_edit_seq INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
        }

        let run_has_edit_seq: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('thread_runs') WHERE name = 'triggered_by_edit_seq')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !run_has_edit_seq {
            sqlx::query("ALTER TABLE thread_runs ADD COLUMN triggered_by_edit_seq INTEGER NOT NULL DEFAULT 0")
                .execute(&mut *tx)
                .await?;
        }
        let has_grant_expiry: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('approval_history') WHERE name = 'grant_expires_at')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !has_grant_expiry {
            sqlx::query("ALTER TABLE approval_history ADD COLUMN grant_expires_at TEXT")
                .execute(&mut *tx)
                .await?;
        }

        Self::retire_worker_prompts(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn retire_worker_prompts(conn: &mut SqliteConnection) -> Result<()> {
        // Retire only undecided worker prompts from the old two-hold gate.
        // Preserve decisions and let the normal expiry sweep handle overdue rows.
        // Re-admission still checks both denials and may request agent approval.
        let now = Utc::now().timestamp_millis();
        let obsolete: Vec<(String, String, String, String)> = sqlx::query_as(
            "DELETE FROM execution_holds
             WHERE resource_kind = 'worker' AND status = 'pending' AND thread_id != '_slot_borrow'
               AND (expires_at IS NULL OR expires_at > $1)
             RETURNING site_id, home_site, thread_id, wake_id",
        )
        .bind(now)
        .fetch_all(&mut *conn)
        .await?;
        for (site, home, thread, wake) in obsolete {
            let changed = sqlx::query(
                "UPDATE thread_wakes SET status = 'waiting', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                   AND status = 'held' AND NOT EXISTS (
                     SELECT 1 FROM execution_holds
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status != 'released')",
            )
            .bind(&site)
            .bind(&home)
            .bind(&thread)
            .bind(&wake)
            .bind(now)
            .execute(&mut *conn)
            .await?;
            if changed.rows_affected() == 1 {
                sqlx::query(
                    "UPDATE thread_runs SET status = 'waiting'
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                       AND status = 'held'",
                )
                .bind(site)
                .bind(home)
                .bind(thread)
                .bind(wake)
                .execute(&mut *conn)
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reopen_retires_only_pending_worker_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.db");
        let url = path.to_str().unwrap();
        let db = FedDb::open(url).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO thread_wakes (site_id, home_site, thread_id, wake_id, target_membership_id,
                 target_address, executing_site, requester_address, status)
             VALUES ('s','s','t','one','m','a','s','r','held'),
                    ('s','s','t','two','m','a','s','r','held');
             INSERT INTO thread_runs (site_id,home_site,thread_id,wake_id,id,run_id,agent,executing_site,status,started_at)
             SELECT site_id,home_site,thread_id,wake_id,wake_id,wake_id,'a','s','held','' FROM thread_wakes;
             INSERT INTO execution_holds (site_id,home_site,thread_id,wake_id,id,target_membership_id,
                 target_address,requester_address,authorized_input_hash,permission_ceiling,resource_kind,status)
             VALUES ('s','s','t','one','1','m','a','r','','read-only','worker','pending'),
                    ('s','s','t','two','2','m','a','r','','read-only','worker','pending'),
                    ('s','s','t','two','3','m','a','r','','read-only','agent','pending'),
                    ('s','s','t','one','4','m','a','r','','read-only','agent','released');",
        )
        .execute(db.pool()).await.unwrap();
        db.pool().close().await;
        let db = FedDb::open(url).await.unwrap();
        let states: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT w.status, r.status, h.status FROM thread_wakes w
             JOIN thread_runs r USING(wake_id) JOIN execution_holds h USING(wake_id)
             ORDER BY w.wake_id",
        )
        .fetch_all(db.pool()).await.unwrap();
        assert_eq!(states, vec![
            ("waiting".into(), "waiting".into(), "released".into()),
            ("held".into(), "held".into(), "pending".into()),
        ]);
    }

    #[tokio::test]
    async fn studio_upload_history_survives_logical_storage_release() {
        let dir = tempfile::tempdir().unwrap();
        let db = FedDb::open(dir.path().join("usage.db").to_str().unwrap())
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"INSERT INTO users(id, site_id, issuer, subject, name, address, display_name)
               VALUES ('a','s','i','a','a','Alice','Alice'), ('b','s','i','b','b','Bob','Bob');
               INSERT INTO blobs(site_id,sha256,media_type,size_bytes) VALUES ('s','digest','text/plain',42);
               INSERT INTO user_resource_events VALUES
                 ('s','a','studio_upload','1','upload_bytes','digest',42,1),
                 ('s','a','studio_upload','2','upload_bytes','digest',42,2),
                 ('s','b','studio_upload','3','upload_bytes','digest',42,3);
               INSERT INTO blob_stages(id,site_id,home_site,thread_id,actor_address,sha256,name,media_type,size_bytes,staged_at)
               VALUES ('a','s','s','','alice','digest','x','text/plain',42,1),
                      ('b','s','s','','bob','digest','x','text/plain',42,1);
               INSERT INTO user_thread_drafts(id,site_id,viewer_address,updated_at,attachments_json)
               VALUES ('draft','s','alice','now','[{"sha256":"digest"}]');
               INSERT INTO thread_posts(site_id,home_site,thread_id,seq,author,body,created_at)
               VALUES ('s','s','t',1,'bob','','now');
               INSERT INTO blob_post_refs(site_id,home_site,thread_id,post_seq,sha256)
               VALUES ('s','s','t',1,'digest');"#,
        )
        .execute(db.pool())
        .await
        .unwrap();

        let holdings = |user| crate::federation::blobs::user_blob_usage(db.pool(), "s", user);
        let expected = vec![("digest".to_owned(), 42)];
        assert_eq!(holdings("a").await.unwrap(), expected);
        assert_eq!(holdings("b").await.unwrap(), expected);
        sqlx::query("DELETE FROM user_thread_drafts")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(holdings("a").await.unwrap().is_empty());
        assert_eq!(holdings("b").await.unwrap(), expected);
        sqlx::query("DELETE FROM blob_post_refs")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(holdings("b").await.unwrap().is_empty());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_resource_events")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn fresh_db_initializes_v3_and_reopens_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("site.db");
        let url = db_path.to_str().unwrap();
        let db = FedDb::open(url).await.unwrap();
        let ver: String = sqlx::query_scalar(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(ver, "3");
        drop(db);

        let reopened = FedDb::open(url).await.unwrap();
        let ver2: String = sqlx::query_scalar(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
        )
        .fetch_one(reopened.pool())
        .await
        .unwrap();
        assert_eq!(ver2, "3");
    }

    #[tokio::test]
    async fn existing_v3_gains_project_plans() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("site.db");
        let url = db_path.to_str().unwrap();
        let pool = open_sqlite_pool(url).await.unwrap();
        sqlx::raw_sql(include_str!("../../sql/001_chobits_v3.sql"))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let db = FedDb::open(url).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_thread_plans")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn existing_v3_posts_gain_default_attention_policy() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("site.db");
        let url = db_path.to_str().unwrap();
        let pool = open_sqlite_pool(url).await.unwrap();
        let old_schema = include_str!("../../sql/001_chobits_v3.sql")
            .replace("    spawn_agent_json TEXT,\n", "")
            .replace("    silent INTEGER NOT NULL DEFAULT 0,\n", "")
            .replace("    skipped_targets_json TEXT NOT NULL DEFAULT '[]',\n", "");
        sqlx::raw_sql(&old_schema).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO thread_posts
            (site_id, home_site, thread_id, seq, author, body, created_at)
            VALUES ('home', 'home', 'example', 1, 'alice', 'Existing post', '2026-12-28')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        for _ in 0..2 {
            let db = FedDb::open(url).await.unwrap();
            let post: (String, bool, String) =
                sqlx::query_as("SELECT body, silent, skipped_targets_json FROM thread_posts")
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(post, ("Existing post".into(), false, "[]".into()));
            db.pool().close().await;
        }
    }

    #[tokio::test]
    async fn rejects_legacy_v2_database_without_modifying_it() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy.db");
        let url = db_path.to_str().unwrap();
        {
            let pool = open_sqlite_pool(url).await.unwrap();
            sqlx::raw_sql(
                "CREATE TABLE fed_envelopes (id TEXT PRIMARY KEY);
                 CREATE TABLE fed_mailbox_deliveries (seq INTEGER PRIMARY KEY);
                 INSERT INTO fed_envelopes (id) VALUES ('keep-me');",
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }
        let err = match FedDb::open(url).await {
            Ok(_) => panic!("Expected legacy DB to be rejected"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("legacy"), "unexpected error: {msg}");
        assert!(msg.contains("fed_envelopes"), "unexpected error: {msg}");

        // Verify original data was left untouched.
        let pool = open_sqlite_pool(url).await.unwrap();
        let preserved: String = sqlx::query_scalar("SELECT id FROM fed_envelopes")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(preserved, "keep-me");
    }

    #[tokio::test]
    async fn rejects_mismatched_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("old_ver.db");
        let url = db_path.to_str().unwrap();
        {
            let pool = open_sqlite_pool(url).await.unwrap();
            sqlx::raw_sql(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO schema_meta (key, value) VALUES ('schema_version', '2');",
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }
        let err = match FedDb::open(url).await {
            Ok(_) => panic!("Expected mismatched schema version to be rejected"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("schema_version '2'"), "unexpected error: {msg}");
    }

    #[tokio::test]
    async fn existing_pre_005_v3_db_backfills_stage_timestamps_and_outbox_order() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("pre005.db");
        let url = db_path.to_str().unwrap();
        let before_ms = chrono::Utc::now().timestamp_millis();
        {
            let pool = open_sqlite_pool(url).await.unwrap();
            sqlx::raw_sql(include_str!("../../sql/001_chobits_v3.sql"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(include_str!("../../sql/002_project_plans.sql"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(include_str!("../../sql/003_studio_completion.sql"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(include_str!("../../sql/004_project_repositories.sql"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO blob_stages
                 (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, created_at)
                 VALUES ('st-1', 'home', 'home', 'th-1', 'alice@home', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                         'draft.txt', 'text/plain', 5, NULL, 1700000000000)",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO peer_outbox
                 (id, site_id, operation_id, destination_site, path, home_site, thread_id, signed_op_json, status, next_attempt_at, created_at, updated_at)
                 VALUES
                 ('ob-1', 'home', 'op-1', 'peer', '/peer/v1/threads/submit', 'home', 'th-1', '{}', 'pending', 1000, 1000, 1000),
                 ('ob-2', 'home', 'op-2', 'peer', '/peer/v1/threads/submit', 'home', 'th-1', '{}', 'pending', 1000, 1000, 1000)",
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }

        let db = FedDb::open(url).await.unwrap();
        let after_ms = chrono::Utc::now().timestamp_millis();
        let schema_ver: String =
            sqlx::query_scalar("SELECT value FROM schema_meta WHERE key = 'schema_version'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(schema_ver, "3");

        let staged_at: i64 = sqlx::query_scalar(
            "SELECT staged_at FROM blob_stages WHERE site_id = 'home' AND thread_id = 'th-1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(
            staged_at >= before_ms && staged_at <= after_ms,
            "pre-upgrade blob stage must receive migration timestamp for full 24h lifetime: {staged_at}"
        );

        let seqs: Vec<(String, i64)> = sqlx::query_as(
            "SELECT id, enqueue_seq FROM peer_outbox WHERE site_id = 'home' ORDER BY enqueue_seq ASC",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(seqs.len(), 2);
        assert_eq!(seqs[0].0, "ob-1");
        assert_eq!(seqs[1].0, "ob-2");
        assert!(seqs[0].1 < seqs[1].1);

        // Verify additive 005 tables exist and reopening is idempotent.
        for table in ["workspace_preparations", "blob_pending_holds", "site_maintenance"] {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = $1)",
            )
            .bind(table)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert!(exists, "expected table {table}");
        }
        db.pool().close().await;
        let _reopened = FedDb::open(url).await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_begin_write_does_not_leak_sqlite_write_lock() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cancel_begin.db");
        let url = db_path.to_str().unwrap();
        let db = FedDb::open(url).await.unwrap();

        let waker = Waker::noop();
        for iter in 0..64 {
            let max_polls = (iter % 4) + 1;
            let mut fut = Box::pin(db.begin_write());
            let mut acquired = None;
            for _ in 0..max_polls {
                let mut cx = Context::from_waker(waker);
                match fut.as_mut().poll(&mut cx) {
                    Poll::Ready(res) => {
                        acquired = Some(res.expect("begin_write should not hit leaked tx state"));
                        break;
                    }
                    Poll::Pending => {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                }
            }
            drop(fut);
            if let Some(tx) = acquired {
                tx.commit().await.unwrap();
            }
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            for i in 0..16 {
                sqlx::query(
                    "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('cancel_test', $1)",
                )
                .bind(i.to_string())
                .execute(db.pool())
                .await
                .expect("write after cancelled begin_write must not hit SQLITE_BUSY");
            }
            for _ in 0..8 {
                let tx = db
                    .begin_write()
                    .await
                    .expect("subsequent begin_write must not fail with InvalidSavePointStatement");
                tx.commit().await.unwrap();
            }
        })
        .await
        .expect("writes and transactions after cancelled begin_write timed out");

        db.pool().close().await;
    }
}
