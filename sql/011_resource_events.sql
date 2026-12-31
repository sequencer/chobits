-- One observation per metric and resource of a successful source operation.
-- source_id is stable across callback retries. Store measurements, never prices.
CREATE TABLE IF NOT EXISTS user_resource_events (
    site_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    source_type TEXT NOT NULL,
    source_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    quantity INTEGER NOT NULL CHECK (typeof(quantity) = 'integer' AND quantity >= 0),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (site_id, source_type, source_id, metric, resource_id)
);

CREATE INDEX IF NOT EXISTS idx_resource_events_user
    ON user_resource_events(site_id, user_id, metric, resource_id, created_at);

CREATE INDEX IF NOT EXISTS idx_blob_stages_usage
    ON blob_stages(site_id, sha256, lower(actor_address));
