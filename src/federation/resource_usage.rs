//! Append raw measurements in the transaction that commits their source operation.
use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

pub(super) struct Observation<'a> {
    pub site_id: &'a str,
    pub user_id: Uuid,
    pub source_type: &'a str,
    pub source_id: &'a str,
    pub metric: &'a str,
    pub resource_id: &'a str,
    pub quantity: i64,
    pub created_at: i64,
}

/// A source operation can emit multiple metrics. Replaying the same
/// metric for the same resource preserves the original observation.
pub(super) async fn record(
    tx: &mut Transaction<'_, Sqlite>,
    event: Observation<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO user_resource_events
            (site_id, user_id, source_type, source_id, metric, resource_id, quantity, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT(site_id, source_type, source_id, metric, resource_id) DO NOTHING",
    )
    .bind(event.site_id)
    .bind(event.user_id.to_string())
    .bind(event.source_type)
    .bind(event.source_id)
    .bind(event.metric)
    .bind(event.resource_id)
    .bind(event.quantity)
    .bind(event.created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
