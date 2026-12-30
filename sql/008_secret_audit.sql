-- Audit records are independent of saved credentials and stay available to
-- their original owner after deletion. No plaintext, ciphertext or tokens.
ALTER TABLE secret_leases ADD COLUMN revoked_by TEXT;
ALTER TABLE secret_access_logs ADD COLUMN steering_participants_json TEXT NOT NULL DEFAULT '[]';

CREATE TABLE secret_audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    site_id TEXT NOT NULL,
    at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    kind TEXT NOT NULL CHECK (kind IN (
        'imported', 'created', 'drafted', 'activated', 'sites_changed',
        'read', 'rotated', 'version_changed', 'revoked', 'deleted'
    )),
    outcome TEXT NOT NULL DEFAULT 'ok' CHECK (outcome IN ('ok', 'granted', 'denied')),
    secret_id TEXT,
    secret_name TEXT NOT NULL,
    secret_version INTEGER,
    owner_address TEXT,
    actor_address TEXT,
    lease_id TEXT,
    home_site TEXT,
    thread_id TEXT,
    post_seq INTEGER,
    allowed_sites_json TEXT NOT NULL DEFAULT '[]',
    previous_allowed_sites_json TEXT NOT NULL DEFAULT '[]',
    executing_site TEXT,
    turn_id TEXT,
    attempt_id TEXT,
    turn_initiator TEXT,
    steering_participants_json TEXT NOT NULL DEFAULT '[]',
    access_log_id TEXT UNIQUE
);
CREATE INDEX idx_secret_audit_owner ON secret_audit_events (site_id, owner_address, secret_id, id DESC);

CREATE TRIGGER secret_audit_no_update BEFORE UPDATE ON secret_audit_events
BEGIN
    SELECT RAISE(ABORT, 'Secret audit history is append-only');
END;
CREATE TRIGGER secret_audit_no_delete BEFORE DELETE ON secret_audit_events
BEGIN
    SELECT RAISE(ABORT, 'Secret audit history is append-only');
END;
-- SQLite REPLACE can bypass DELETE triggers when recursive triggers are off.
CREATE TRIGGER secret_audit_no_replace BEFORE INSERT ON secret_audit_events
WHEN EXISTS (SELECT 1 FROM secret_audit_events WHERE id=NEW.id OR access_log_id=NEW.access_log_id)
BEGIN
    SELECT RAISE(ABORT, 'Secret audit history is append-only');
END;

-- Historical reads predate explicit secret versions and steering attribution.
-- Keep unknown fields unset rather than inferring them from current state.
INSERT INTO secret_audit_events (
    site_id, at, kind, outcome, secret_id, secret_name, owner_address,
    actor_address, lease_id, home_site, thread_id, post_seq, executing_site,
    turn_id, attempt_id, turn_initiator, access_log_id
)
SELECT site_id, accessed_at, 'read', outcome, secret_id, secret_name, owner_address,
       agent_address, lease_id, home_site, thread_id, post_seq, executing_site,
       turn_id, attempt_id, requester_address, id
FROM secret_access_logs ORDER BY accessed_at, rowid;

INSERT INTO secret_audit_events (site_id, kind, secret_id, secret_name, secret_version, owner_address)
SELECT site_id, 'imported', id, name, version, owner_address FROM user_secrets;
INSERT INTO secret_audit_events (
    site_id, kind, secret_id, secret_name, secret_version, owner_address,
    lease_id, home_site, thread_id, post_seq, allowed_sites_json
)
SELECT site_id, 'imported', secret_id, secret_name, secret_version, owner_address,
       id, home_site, thread_id, post_seq, allowed_sites_json
FROM secret_leases WHERE granted_at IS NOT NULL AND revoked=0;

CREATE TRIGGER audit_secret_created AFTER INSERT ON user_secrets
BEGIN
    INSERT INTO secret_audit_events (
        site_id, kind, secret_id, secret_name, secret_version, owner_address, actor_address
    ) VALUES (NEW.site_id, 'created', NEW.id, NEW.name, NEW.version, NEW.owner_address, NEW.owner_address);
END;

CREATE TRIGGER audit_secret_rotated AFTER UPDATE OF version ON user_secrets
WHEN OLD.version <> NEW.version
BEGIN
    INSERT INTO secret_audit_events (
        site_id, kind, secret_id, secret_name, secret_version, owner_address, actor_address
    ) VALUES (NEW.site_id, 'rotated', NEW.id, NEW.name, NEW.version, NEW.owner_address, NEW.owner_address);
END;

CREATE TRIGGER audit_secret_deleted BEFORE DELETE ON user_secrets
BEGIN
    -- Capture implicit revocations before ON DELETE CASCADE removes grants.
    UPDATE secret_leases SET revoked=1, revoked_by=OLD.owner_address
     WHERE site_id=OLD.site_id AND secret_id=OLD.id AND revoked=0;
    INSERT INTO secret_audit_events (
        site_id, kind, secret_id, secret_name, secret_version, owner_address, actor_address
    ) VALUES (OLD.site_id, 'deleted', OLD.id, OLD.name, OLD.version, OLD.owner_address, OLD.owner_address);
END;

CREATE TRIGGER audit_secret_draft AFTER INSERT ON secret_leases
BEGIN
    INSERT INTO secret_audit_events (
        site_id, kind, secret_id, secret_name, secret_version, owner_address,
        actor_address, lease_id, home_site, thread_id, post_seq, allowed_sites_json
    ) VALUES (
        NEW.site_id, 'drafted', NEW.secret_id, NEW.secret_name, NEW.secret_version, NEW.owner_address,
        NEW.owner_address, NEW.id, NEW.home_site, NEW.thread_id, NEW.post_seq, NEW.allowed_sites_json
    );
END;

CREATE TRIGGER audit_secret_grant AFTER UPDATE OF granted_at, allowed_sites_json, secret_version, revoked ON secret_leases
BEGIN
    -- A single mutation can change both the version and the approved sites.
    -- Emit a separate entry for each change, in the same transaction.
    INSERT INTO secret_audit_events (
        site_id, kind, secret_id, secret_name, secret_version, owner_address,
        actor_address, lease_id, home_site, thread_id, post_seq, allowed_sites_json, previous_allowed_sites_json
    )
    SELECT NEW.site_id, change.kind, NEW.secret_id, NEW.secret_name, NEW.secret_version, NEW.owner_address,
           CASE WHEN change.kind='revoked' THEN NEW.revoked_by ELSE NEW.owner_address END,
           NEW.id, NEW.home_site, NEW.thread_id, NEW.post_seq, NEW.allowed_sites_json, OLD.allowed_sites_json
    FROM (
        SELECT 'activated' AS kind WHERE OLD.granted_at IS NULL AND NEW.granted_at IS NOT NULL
        UNION ALL SELECT 'sites_changed' WHERE OLD.allowed_sites_json <> NEW.allowed_sites_json
        UNION ALL SELECT 'version_changed' WHERE OLD.secret_version <> NEW.secret_version
        UNION ALL SELECT 'revoked' WHERE OLD.revoked=0 AND NEW.revoked=1
    ) AS change;
END;

CREATE TRIGGER audit_secret_read AFTER INSERT ON secret_access_logs
BEGIN
    INSERT INTO secret_audit_events (
        site_id, at, kind, outcome, secret_id, secret_name, secret_version, owner_address,
        actor_address, lease_id, home_site, thread_id, post_seq, allowed_sites_json, executing_site,
        turn_id, attempt_id, turn_initiator, steering_participants_json, access_log_id
    )
    SELECT NEW.site_id, NEW.accessed_at, 'read', NEW.outcome, l.secret_id, NEW.secret_name,
           l.secret_version, NEW.owner_address, NEW.agent_address, NEW.lease_id, NEW.home_site,
           NEW.thread_id, NEW.post_seq, COALESCE(l.allowed_sites_json, '[]'), NEW.executing_site,
           NEW.turn_id, NEW.attempt_id, NEW.requester_address, NEW.steering_participants_json, NEW.id
    FROM (SELECT 1) LEFT JOIN secret_leases l ON l.site_id=NEW.site_id AND l.id=NEW.lease_id;
END;

-- Unsubmitted drafts were prepared before the owner explicitly accepted
-- thread scope. They must never become active, even on a late peer receipt.
UPDATE secret_leases SET revoked=1, pending_operation_id=NULL WHERE granted_at IS NULL AND revoked=0;
