-- Pre-upgrade drafts and leases were never authorized for all agents.
-- Revoke them without losing the audit trail.
ALTER TABLE secret_access_logs RENAME TO previous_secret_access_logs;
ALTER TABLE secret_leases RENAME TO previous_secret_leases;

CREATE TABLE secret_leases (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    secret_id TEXT NOT NULL REFERENCES user_secrets(id) ON DELETE CASCADE,
    secret_name TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    ttl_spec TEXT NOT NULL DEFAULT '',
    max_uses INTEGER NOT NULL,
    used_count INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0,
    home_site TEXT,
    thread_id TEXT,
    post_seq INTEGER,
    created_at TEXT NOT NULL,
    granted_at TEXT,
    pending_operation_id TEXT,
    allowed_sites_json TEXT NOT NULL DEFAULT '[]',
    CHECK (granted_at IS NULL OR (home_site IS NOT NULL AND thread_id IS NOT NULL
           AND post_seq IS NOT NULL AND pending_operation_id IS NULL))
);
INSERT INTO secret_leases (
    id, site_id, secret_id, secret_name, owner_address, ttl_spec, max_uses,
    used_count, expires_at_ms, revoked, home_site, thread_id, post_seq, created_at
)
SELECT id, site_id, secret_id, secret_name, owner_address, ttl_spec, max_uses,
       used_count, expires_at_ms, 1, home_site, thread_id, post_seq, created_at
FROM previous_secret_leases;

CREATE TABLE secret_access_logs (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    secret_id TEXT,
    lease_id TEXT,
    accessed_at TEXT NOT NULL,
    source_ip TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    agent_address TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    user_agent TEXT NOT NULL DEFAULT '',
    executing_site TEXT NOT NULL,
    home_site TEXT,
    thread_id TEXT,
    requester_address TEXT,
    owner_address TEXT,
    post_seq INTEGER,
    secret_name TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('granted', 'denied'))
);
INSERT INTO secret_access_logs (
    id, site_id, secret_id, lease_id, accessed_at, source_ip, worker_id, harness,
    agent_address, turn_id, attempt_id, user_agent, executing_site, home_site,
    thread_id, requester_address, owner_address, post_seq, secret_name, outcome
)
SELECT a.id, a.site_id, a.secret_id, a.lease_id, a.accessed_at, a.source_ip,
       a.worker_id, a.harness, a.agent_address, a.turn_id, a.attempt_id, a.user_agent,
       a.site_id, l.home_site, l.thread_id, l.owner_address, l.owner_address, l.post_seq, l.secret_name, 'granted'
FROM previous_secret_access_logs a JOIN previous_secret_leases l ON l.id = a.lease_id;

DROP TABLE previous_secret_access_logs;
DROP TABLE previous_secret_leases;
CREATE INDEX idx_secret_access_logs_secret ON secret_access_logs (site_id, secret_id, accessed_at DESC);
CREATE INDEX idx_secret_leases_secret ON secret_leases (site_id, secret_id, created_at DESC);
CREATE INDEX idx_secret_grants_thread ON secret_leases (site_id, home_site, thread_id, secret_name COLLATE NOCASE)
    WHERE granted_at IS NOT NULL AND revoked = 0;
CREATE INDEX idx_secret_pending_operation ON secret_leases (site_id, pending_operation_id)
    WHERE pending_operation_id IS NOT NULL;
