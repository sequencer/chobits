//! SQLite database connectivity and schema initialization for the federation harness.
//!
//! Only the site's Misakas server accesses its SQLite database. Legacy
//! `misakas_prompt_submissions` rows are never read or imported as queued work.

use crate::federation::types::{FedError, FedResult};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool, Transaction};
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

        // Idempotent column migrations for existing SQLite databases.
        let migrations: &[(&str, &str, &str)] = &[
            (
                "studio_thread_participants",
                "last_seen_post_seq",
                "INTEGER NOT NULL DEFAULT 0",
            ),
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
            (
                "studio_agents",
                "sandbox_mode",
                "TEXT NOT NULL DEFAULT ''",
            ),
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
