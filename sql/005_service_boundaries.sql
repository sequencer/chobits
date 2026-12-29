-- Chobits v3 additive schema for separated workspace and Share Server boundaries
-- (`docs/server-spec.md` §§4.4, 7.3–7.5). Applied idempotently on v3 databases.

CREATE TABLE IF NOT EXISTS workspace_preparations (
    workspace_id TEXT PRIMARY KEY REFERENCES thread_workspaces(workspace_id) ON DELETE CASCADE,
    site_id TEXT NOT NULL,
    preparation_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('preparing', 'staged', 'published', 'conflict')),
    staged_dev INTEGER,
    staged_ino INTEGER,
    resolved_ref TEXT,
    verified_commit TEXT,
    conflict_reason TEXT,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS idx_workspace_preparations_site_state
    ON workspace_preparations(site_id, state);

CREATE TABLE IF NOT EXISTS blob_pending_holds (
    site_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, operation_id, sha256)
);

CREATE INDEX IF NOT EXISTS idx_blob_pending_holds_sha
    ON blob_pending_holds(site_id, sha256);

CREATE TABLE IF NOT EXISTS site_maintenance (
    site_id TEXT PRIMARY KEY,
    gc_active INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);
