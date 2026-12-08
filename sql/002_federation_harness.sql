-- Misakas Federation Agent Framework schema (docs/harness-design.md).
-- Intentionally separate from legacy `misakas_prompt_submissions`; legacy journal
-- receipts are never imported as queued work.

CREATE TABLE IF NOT EXISTS fed_site_config (
    site_id TEXT PRIMARY KEY,
    public_key_b64 TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

-- External human authentication mapping: verified (issuer, subject) -> local user ID & address.
CREATE TABLE IF NOT EXISTS fed_users (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    address TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, issuer, subject),
    UNIQUE (site_id, address)
);

-- Addressable local correspondents: humans, agent conversations, and published services.
CREATE TABLE IF NOT EXISTS fed_correspondents (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    address TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('human', 'conversation', 'service')),
    description TEXT NOT NULL DEFAULT '',
    capabilities TEXT NOT NULL DEFAULT '{}',
    parent_service_address TEXT,
    next_child_seq INTEGER NOT NULL DEFAULT 0,
    published INTEGER NOT NULL DEFAULT 0,
    mailbox_cursor INTEGER NOT NULL DEFAULT 0,
    harness_binding TEXT NOT NULL DEFAULT '{}',
    last_harness TEXT,
    hold_inbound INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, address)
);

-- Shared directory / published fleet manifest cache for discover(query) and peer verification.
CREATE TABLE IF NOT EXISTS fed_directory_resources (
    site_id TEXT NOT NULL,
    address TEXT NOT NULL,
    resource_site TEXT NOT NULL,
    kind TEXT NOT NULL,
    description TEXT NOT NULL,
    capabilities TEXT NOT NULL DEFAULT '{}',
    site_endpoint TEXT NOT NULL,
    site_public_key TEXT NOT NULL,
    blocked INTEGER NOT NULL DEFAULT 0,
    refreshed_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, address)
);

-- Shared directory cache of remote and local sites' static features and human descriptions.
CREATE TABLE IF NOT EXISTS fed_directory_sites (
    site_id TEXT NOT NULL,
    remote_site_id TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    public_key_b64 TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    features TEXT NOT NULL DEFAULT '{}',
    blocked INTEGER NOT NULL DEFAULT 0,
    refreshed_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, remote_site_id)
);

-- Immutable signed versioned JSON envelopes (originated or received).
CREATE TABLE IF NOT EXISTS fed_envelopes (
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    message_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    envelope_json TEXT NOT NULL,
    signature_b64 TEXT NOT NULL,
    from_address TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('job_request', 'message', 'result')),
    in_reply_to TEXT,
    issued_at INTEGER NOT NULL,
    expires_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, origin_site, message_id)
);

-- Content-addressed attachment metadata (bytes live strictly in OpenDAL `BlobStore`).
CREATE TABLE IF NOT EXISTS fed_attachments (
    site_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, sha256)
);

-- Origin retry key deduplication: identical intent returns original message; changed intent conflicts.
CREATE TABLE IF NOT EXISTS fed_idempotency_keys (
    site_id TEXT NOT NULL,
    sender_address TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    intent_hash TEXT NOT NULL,
    message_id TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, sender_address, idempotency_key)
);

-- Origin per-recipient delivery tracking and job/result correlation.
CREATE TABLE IF NOT EXISTS fed_origin_deliveries (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    recipient_address TEXT NOT NULL,
    recipient_site TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('to', 'cc')),
    status TEXT NOT NULL,
    remote_receipt_id TEXT,
    bound_child_address TEXT,
    admitted_turn_id TEXT,
    pending_request_id TEXT,
    result_message_id TEXT,
    result_verified INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, message_id, recipient_address)
);

-- Durable remote delivery outbox (never reroutes timed-out jobs to another site).
CREATE TABLE IF NOT EXISTS fed_outbox (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('envelope', 'control', 'receipt')),
    target_site TEXT NOT NULL,
    target_recipient TEXT NOT NULL,
    message_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'delivered', 'failed_permanent')),
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_outbox_pending_idx
    ON fed_outbox (site_id, status, next_attempt_at);

-- Destination mailbox and receipt ledger. Misakas NEVER marks mail read.
CREATE TABLE IF NOT EXISTS fed_mailbox_deliveries (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_id TEXT NOT NULL UNIQUE,
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    message_id TEXT NOT NULL,
    local_recipient TEXT NOT NULL,
    delivery_role TEXT NOT NULL CHECK (delivery_role IN ('to', 'cc')),
    content_hash TEXT NOT NULL,
    from_address TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('job_request', 'message', 'result')),
    in_reply_to TEXT,
    bound_child_address TEXT,
    received_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, origin_site, message_id, local_recipient)
);

CREATE INDEX IF NOT EXISTS fed_mailbox_recipient_seq_idx
    ON fed_mailbox_deliveries (site_id, local_recipient, seq);

-- Direct job requests waiting for admission (Cc receipts never enter this table).
CREATE TABLE IF NOT EXISTS fed_pending_requests (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    delivery_seq INTEGER NOT NULL REFERENCES fed_mailbox_deliveries(seq),
    origin_site TEXT NOT NULL,
    message_id TEXT NOT NULL,
    target_address TEXT NOT NULL,
    conversation_address TEXT,
    current_revision INTEGER NOT NULL DEFAULT 1,
    effective_payload TEXT NOT NULL,
    effective_attachments TEXT NOT NULL DEFAULT '[]',
    effective_content_hash TEXT NOT NULL,
    effective_attachments_hash TEXT NOT NULL,
    recipients_hash TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('held', 'waiting', 'admitted', 'withdrawn', 'expired', 'rejected')),
    admitted_turn_id TEXT,
    expires_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, origin_site, message_id, target_address)
);

CREATE INDEX IF NOT EXISTS fed_pending_requests_admit_idx
    ON fed_pending_requests (site_id, target_address, status, created_at);

-- Immutable edit revisions for pending requests (never overwrites original signed mail).
CREATE TABLE IF NOT EXISTS fed_request_revisions (
    id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL REFERENCES fed_pending_requests(id),
    revision INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    content_hash TEXT NOT NULL,
    attachments_hash TEXT NOT NULL,
    edited_by TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (request_id, revision)
);

-- Human stop control: pause a sender at its home site.
CREATE TABLE IF NOT EXISTS fed_sender_pauses (
    site_id TEXT NOT NULL,
    sender_address TEXT NOT NULL,
    paused INTEGER NOT NULL DEFAULT 1,
    reason TEXT NOT NULL DEFAULT '',
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, sender_address)
);

-- Human stop control: hold a specific outbound or inbound message, bound to exact revision & hashes.
CREATE TABLE IF NOT EXISTS fed_holds (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('outbound', 'inbound')),
    message_id TEXT NOT NULL,
    origin_delivery_id TEXT,
    pending_request_id TEXT,
    target_address TEXT NOT NULL,
    revision INTEGER NOT NULL,
    content_hash TEXT NOT NULL,
    recipients_hash TEXT NOT NULL,
    attachments_hash TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('pending', 'released', 'rejected', 'invalidated')),
    decided_by TEXT,
    decided_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_holds_status_idx
    ON fed_holds (site_id, status, created_at);

-- Execution queue: consists ONLY of admitted local turns.
CREATE TABLE IF NOT EXISTS fed_turns (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    conversation_address TEXT NOT NULL,
    request_id TEXT REFERENCES fed_pending_requests(id),
    origin_site TEXT NOT NULL,
    origin_message_id TEXT NOT NULL,
    input_snapshot TEXT NOT NULL,
    included_delivery_seqs TEXT NOT NULL DEFAULT '[]',
    mailbox_cursor_after INTEGER NOT NULL DEFAULT 0,
    turn_kind TEXT NOT NULL DEFAULT 'normal' CHECK (turn_kind IN ('normal', 'compact')),
    status TEXT NOT NULL CHECK (status IN ('queued', 'claimed', 'running', 'reconciling', 'completed', 'failed', 'cancelled', 'uncertain')),
    current_attempt_id TEXT,
    outcome_summary TEXT,
    final_message_id TEXT,
    result_message_id TEXT,
    cancel_requested_at INTEGER,
    cancel_reason TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    finished_at INTEGER
);

-- Enforce at most ONE active turn per conversation at the database level.
CREATE UNIQUE INDEX IF NOT EXISTS fed_turns_one_active_per_conv
    ON fed_turns (site_id, conversation_address)
    WHERE status IN ('queued', 'claimed', 'running', 'reconciling');

-- Fenced worker execution attempts with database-time leases and pre-dispatch marker.
CREATE TABLE IF NOT EXISTS fed_turn_attempts (
    id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL REFERENCES fed_turns(id),
    site_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    supports_steer INTEGER NOT NULL DEFAULT 0,
    lease_expires_at INTEGER NOT NULL,
    dispatched_at INTEGER,
    finished_at INTEGER,
    status TEXT NOT NULL CHECK (status IN ('claimed', 'dispatched', 'completed', 'failed', 'cancelled', 'uncertain', 'expired_requeued', 'expired_reconciling')),
    binding_snapshot TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

-- Durable portable checkpoints and turn event stream with monotonic watermark sequence.
CREATE TABLE IF NOT EXISTS fed_turn_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    site_id TEXT NOT NULL,
    conversation_address TEXT NOT NULL,
    turn_id TEXT NOT NULL REFERENCES fed_turns(id),
    attempt_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_turn_events_conv_seq_idx
    ON fed_turn_events (site_id, conversation_address, seq);

-- Turn-bound steering directives targeting an exact active (turn_id, attempt_id).
CREATE TABLE IF NOT EXISTS fed_turn_steers (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    turn_id TEXT NOT NULL REFERENCES fed_turns(id),
    attempt_id TEXT NOT NULL,
    instruction TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    delivered_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

-- Portable conversation history owned by SQLite for cross-harness handoffs and Studio reload.
CREATE TABLE IF NOT EXISTS fed_canonical_history (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    site_id TEXT NOT NULL,
    conversation_address TEXT NOT NULL,
    turn_id TEXT,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system', 'correspondence')),
    harness TEXT,
    content TEXT NOT NULL,
    artifacts TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_canonical_history_conv_seq_idx
    ON fed_canonical_history (site_id, conversation_address, seq);

-- Append-only compaction checkpoints: preserve full `fed_canonical_history` while bounding
-- portable cross-harness/account handoffs to `[latest summary] + [rows with seq > through_seq]`.
CREATE TABLE IF NOT EXISTS fed_compactions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    site_id TEXT NOT NULL,
    conversation_address TEXT NOT NULL,
    through_seq INTEGER NOT NULL,
    summary TEXT NOT NULL,
    trigger TEXT NOT NULL DEFAULT 'manual',
    created_by_harness TEXT,
    created_by_worker_id TEXT,
    turn_id TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_compactions_conv_seq_idx
    ON fed_compactions (site_id, conversation_address, seq DESC);

-- Out-of-order result correlation store: when a Result arrives before the receipt identifying the child.
CREATE TABLE IF NOT EXISTS fed_pending_correlations (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    request_message_id TEXT NOT NULL,
    result_origin_site TEXT NOT NULL,
    result_message_id TEXT NOT NULL,
    result_from TEXT NOT NULL,
    outcome TEXT NOT NULL,
    result_payload TEXT NOT NULL,
    reconciled INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, result_origin_site, result_message_id)
);
