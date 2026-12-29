//! Core records durable workspace IDs and validates repository references.
use super::types::{FedError, FedResult};
pub use chobits_protocol::workspace::*;
/// Ensure a local random UUIDv4 workspace mapping exists for `thread` in `thread_workspaces` (`server-spec.md` §7.1).
pub async fn ensure_thread_workspace_tx(
    tx: &mut sqlx::SqliteConnection,
    site_id: &str,
    thread: &crate::federation::types::ThreadRef,
) -> FedResult<uuid::Uuid> {
    if let Some(existing) = sqlx::query_scalar::<_, String>(
        "SELECT workspace_id FROM thread_workspaces
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(site_id)
    .bind(&thread.home_site)
    .bind(&thread.thread_id)
    .fetch_optional(&mut *tx)
    .await?
    {
        return uuid::Uuid::parse_str(&existing).map_err(|e| {
            FedError::Internal(anyhow::anyhow!("Corrupt workspace_id '{existing}': {e}"))
        });
    }

    let ws_id = crate::federation::types::new_uuid_v4();
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO thread_workspaces (site_id, home_site, thread_id, workspace_id, initialized, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 0, $5, $5)",
    )
    .bind(site_id)
    .bind(&thread.home_site)
    .bind(&thread.thread_id)
    .bind(ws_id.hyphenated().to_string())
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    Ok(ws_id)
}
