-- Misakas v2 Site Server Federation & Execution Schema (`docs/server-spec.md`).
-- Intentionally separate from legacy `misakas_prompt_submissions`.

DROP TABLE IF EXISTS fed_compactions;
DROP TABLE IF EXISTS fed_canonical_history;

CREATE TABLE IF NOT EXISTS fed_site_config (
    site_id TEXT PRIMARY KEY,
    site_uuid TEXT NOT NULL DEFAULT '',
    public_key_b64 TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

-- External/local human authentication mapping: verified (issuer, subject) -> local user ID & address.
CREATE TABLE IF NOT EXISTS fed_users (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    address TEXT NOT NULL,
    display_name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    archived_by TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, issuer, subject),
    UNIQUE (site_id, address)
);

-- Addressable local correspondents: humans, agent conversations, and non-account worker services.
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
    archived INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    archived_by TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, address)
);

-- Retired session_lost aliases mapping old account UUID -> replacement account UUID (§1.5.6).
CREATE TABLE IF NOT EXISTS fed_retired_session_aliases (
    site_id TEXT NOT NULL,
    old_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, old_id)
);

CREATE INDEX IF NOT EXISTS fed_retired_session_aliases_target_idx
    ON fed_retired_session_aliases (site_id, target_id);

-- Persisted per-worker-resource permission policy state (§3.4).
CREATE TABLE IF NOT EXISTS fed_worker_policy_states (
    site_id TEXT NOT NULL,
    worker_address TEXT NOT NULL,
    config_fingerprint TEXT NOT NULL,
    permission_policy_version INTEGER NOT NULL DEFAULT 1,
    permission_updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, worker_address)
);

-- Persisted 1 Worker Process : 1 harness ownership lease (§5.1).
CREATE TABLE IF NOT EXISTS fed_harness_worker_leases (
    site_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    worker_instance_id TEXT NOT NULL,
    worker_id TEXT NOT NULL DEFAULT '',
    lease_expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, harness)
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

-- Shared directory cache of remote and local sites' static features and descriptions.
CREATE TABLE IF NOT EXISTS fed_directory_sites (
    site_id TEXT NOT NULL,
    remote_site_id TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    public_key_b64 TEXT NOT NULL,
    site_uuid TEXT,
    trust_domain TEXT,
    description TEXT NOT NULL DEFAULT '',
    features TEXT NOT NULL DEFAULT '{}',
    blocked INTEGER NOT NULL DEFAULT 0,
    refreshed_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, remote_site_id)
);

-- Immutable signed v2 JSON envelopes stored verbatim (§2.2, §4.1).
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
    references_json TEXT NOT NULL DEFAULT '[]',
    issued_at INTEGER NOT NULL,
    expires_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, origin_site, message_id)
);

-- CommittedBlobs: content-addressed attachment metadata (bytes live in OpenDAL `BlobStore`).
CREATE TABLE IF NOT EXISTS fed_attachments (
    site_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, sha256)
);

-- Wire Idempotency-Key deduplication scoped to (actor_key, endpoint, idempotency_key) with 24h TTL (§2.2).
CREATE TABLE IF NOT EXISTS fed_idempotency_keys (
    site_id TEXT NOT NULL,
    actor_key TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    intent_hash TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    response_json TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, actor_key, endpoint, idempotency_key)
);

CREATE INDEX IF NOT EXISTS fed_idempotency_keys_expires_idx
    ON fed_idempotency_keys (site_id, expires_at);

-- Origin per-recipient delivery tracking and job/result correlation (§4.1).
CREATE TABLE IF NOT EXISTS fed_origin_deliveries (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    recipient_address TEXT NOT NULL,
    recipient_site TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('to', 'cc')),
    status TEXT NOT NULL,
    last_receipt_seq INTEGER NOT NULL DEFAULT 0,
    remote_receipt_id TEXT,
    bound_child_address TEXT,
    replacement_address TEXT,
    admitted_turn_id TEXT,
    pending_request_id TEXT,
    result_message_id TEXT,
    result_verified INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, message_id, recipient_address, role)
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

-- Destination mailbox and receipt ledger (§4.1, §4.3).
CREATE TABLE IF NOT EXISTS fed_mailbox_deliveries (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_id TEXT NOT NULL UNIQUE,
    receipt_seq INTEGER NOT NULL DEFAULT 1,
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
    included_in_turn_id TEXT,
    hold_id TEXT,
    pending_request_id TEXT,
    retracted INTEGER NOT NULL DEFAULT 0,
    wake_attempted INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER,
    effective_payload TEXT,
    effective_attachments TEXT,
    received_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, origin_site, message_id, local_recipient, delivery_role)
);

CREATE INDEX IF NOT EXISTS fed_mailbox_recipient_seq_idx
    ON fed_mailbox_deliveries (site_id, local_recipient, seq);

-- Pre-arrival withdrawal tombstones when SignedPeerControl::withdraw arrives before /inbox (§4.1).
CREATE TABLE IF NOT EXISTS fed_withdrawal_tombstones (
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    message_id TEXT NOT NULL,
    target_address TEXT NOT NULL,
    action_id TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, origin_site, message_id, target_address)
);

-- Direct job requests waiting for admission (§4.2, §4.3).
CREATE TABLE IF NOT EXISTS fed_pending_requests (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    delivery_seq INTEGER NOT NULL REFERENCES fed_mailbox_deliveries(seq),
    origin_site TEXT NOT NULL,
    message_id TEXT NOT NULL,
    original_from TEXT NOT NULL DEFAULT '',
    target_address TEXT NOT NULL,
    conversation_address TEXT,
    invoked_by TEXT,
    sponsored_by TEXT,
    local_studio_ctx TEXT,
    studio_peer_waived INTEGER NOT NULL DEFAULT 0,
    current_revision INTEGER NOT NULL DEFAULT 1,
    effective_payload TEXT NOT NULL,
    effective_attachments TEXT NOT NULL DEFAULT '[]',
    wire_content_hash TEXT NOT NULL,
    authorized_content_hash TEXT NOT NULL,
    permission_auth TEXT NOT NULL DEFAULT '{}',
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

-- Immutable edit revisions for pending requests (§4.2).
CREATE TABLE IF NOT EXISTS fed_request_revisions (
    id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL REFERENCES fed_pending_requests(id),
    revision INTEGER NOT NULL,
    action_id TEXT,
    raw_payload_json TEXT NOT NULL,
    authorized_payload_json TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    wire_content_hash TEXT NOT NULL,
    authorized_content_hash TEXT NOT NULL,
    attachments_hash TEXT NOT NULL,
    edited_by TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (request_id, revision)
);

CREATE UNIQUE INDEX IF NOT EXISTS fed_request_revisions_action_idx
    ON fed_request_revisions (request_id, action_id)
    WHERE action_id IS NOT NULL;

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

-- Mail Gate holds bound to exact revision, authorized_content_hash, and causal reply ancestry (§4.2).
CREATE TABLE IF NOT EXISTS fed_holds (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('outbound', 'inbound')),
    origin_site TEXT NOT NULL DEFAULT '',
    message_id TEXT NOT NULL,
    origin_delivery_id TEXT,
    delivery_seq INTEGER,
    pending_request_id TEXT REFERENCES fed_pending_requests(id),
    target_address TEXT NOT NULL,
    revision INTEGER NOT NULL,
    authorized_content_hash TEXT NOT NULL,
    recipients_hash TEXT NOT NULL,
    attachments_hash TEXT NOT NULL,
    manual_hold INTEGER NOT NULL DEFAULT 0,
    thread_id TEXT,
    thread_post_seq INTEGER,
    parent_hold_id TEXT,
    expires_at INTEGER,
    reason TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('pending', 'released', 'rejected', 'invalidated')),
    decided_by TEXT,
    decided_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_holds_request_idx
    ON fed_holds (pending_request_id, status);

CREATE INDEX IF NOT EXISTS fed_holds_status_idx
    ON fed_holds (site_id, status, created_at);

CREATE INDEX IF NOT EXISTS fed_holds_causal_idx
    ON fed_holds (site_id, target_address, status, thread_id, thread_post_seq, delivery_seq);

CREATE INDEX IF NOT EXISTS fed_holds_msg_idx
    ON fed_holds (site_id, origin_site, message_id, target_address);

-- Execution queue: at most ONE active turn per conversation (§4.2, §5.1).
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
    status TEXT NOT NULL CHECK (status IN ('queued', 'claimed', 'running', 'reconciling', 'completed', 'failed', 'cancelled', 'session_lost', 'uncertain')),
    current_attempt_id TEXT,
    unstarted_requeue_count INTEGER NOT NULL DEFAULT 0,
    outcome_summary TEXT,
    final_message_id TEXT,
    result_message_id TEXT,
    cancel_requested_at INTEGER,
    cancel_reason TEXT,
    cancel_requested_by TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    finished_at INTEGER
);

CREATE UNIQUE INDEX IF NOT EXISTS fed_turns_one_active_per_conv
    ON fed_turns (site_id, conversation_address)
    WHERE status IN ('queued', 'claimed', 'running', 'reconciling');

-- Time-leased fenced worker execution attempts (§5.1, §5.2).
CREATE TABLE IF NOT EXISTS fed_turn_attempts (
    id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL REFERENCES fed_turns(id),
    site_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    worker_instance_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    supports_steer INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN ('claimed', 'running', 'completed', 'failed', 'cancelled', 'session_lost', 'uncertain', 'expired_requeued', 'expired_reconciling')),
    lease_expires_at INTEGER NOT NULL,
    last_checkpoint_seq INTEGER NOT NULL DEFAULT 0,
    last_checkpoint_hash TEXT NOT NULL DEFAULT '',
    claimed_session_id TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    agent_token_hash TEXT,
    finished_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX IF NOT EXISTS fed_turn_attempts_token_idx
    ON fed_turn_attempts (site_id, agent_token_hash)
    WHERE agent_token_hash IS NOT NULL;

-- Completed turns clear current_attempt_id. Look up their latest attempt by turn.
CREATE INDEX IF NOT EXISTS fed_turn_attempts_latest_idx
    ON fed_turn_attempts (site_id, turn_id, created_at DESC);

-- Opaque verbatim UTF-8 CLI frames streamed by /checkpoint with contiguous 1-based frame_seq (§5.2).
CREATE TABLE IF NOT EXISTS fed_turn_frames (
    attempt_id TEXT NOT NULL REFERENCES fed_turn_attempts(id) ON DELETE CASCADE,
    frame_seq INTEGER NOT NULL,
    raw_json TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (attempt_id, frame_seq)
);

-- Turn-bound steering directives delivered cumulatively on /checkpoint (§5.2).
CREATE TABLE IF NOT EXISTS fed_turn_steers (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    turn_id TEXT NOT NULL REFERENCES fed_turns(id),
    attempt_id TEXT NOT NULL REFERENCES fed_turn_attempts(id),
    steer_seq INTEGER NOT NULL,
    instruction TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    delivered_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (attempt_id, steer_seq)
);

-- Out-of-order result correlation store.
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
