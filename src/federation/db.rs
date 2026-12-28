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
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};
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
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
