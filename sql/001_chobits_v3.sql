-- Chobits v3 Clean-Cut Site Server Schema (`docs/server-spec.md`).
-- Pure v3-only baseline. Zero legacy mail, mailbox, envelope, or direct-job tables.

CREATE TABLE schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE site_config (
    site_id TEXT PRIMARY KEY,
    site_uuid TEXT NOT NULL,
    public_key_b64 TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

-- Local human authentication mapping: verified (issuer, subject) -> local UUIDv4 account.
CREATE TABLE users (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    name TEXT NOT NULL,
    address TEXT NOT NULL,
    display_name TEXT NOT NULL,
    is_admin INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    archived_by TEXT,
    retired INTEGER NOT NULL DEFAULT 0,
    last_seen_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (site_id, issuer, subject),
    UNIQUE (site_id, address)
);

CREATE INDEX idx_users_site_name
    ON users (site_id, lower(name));

-- Strict 1:1 site_id pinning: one trust_domain, site_uuid, and public_key_b64 per remote_site_id.
CREATE TABLE site_pins (
    site_id TEXT NOT NULL,
    remote_site_id TEXT NOT NULL,
    remote_site_uuid TEXT,
    trust_domain TEXT,
    public_key_b64 TEXT NOT NULL,
    pinned_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, remote_site_id)
);

CREATE TABLE peer_requests (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    peer_site_id TEXT NOT NULL,
    peer_site_uuid TEXT NOT NULL,
    peer_spiffe_id TEXT,
    peer_trust_domain TEXT,
    peer_public_key_b64 TEXT NOT NULL,
    peer_endpoint TEXT NOT NULL,
    peer_description TEXT NOT NULL DEFAULT '',
    peer_features_json TEXT NOT NULL DEFAULT '{}',
    pair_nonce TEXT NOT NULL DEFAULT '',
    direction TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'rejected')),
    decided_by TEXT,
    decided_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE peer_sites (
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

CREATE TABLE site_resources (
    site_id TEXT NOT NULL,
    address TEXT NOT NULL,
    resource_site TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('human', 'agent', 'service')),
    description TEXT NOT NULL,
    capabilities TEXT NOT NULL DEFAULT '{}',
    site_endpoint TEXT NOT NULL,
    site_public_key TEXT NOT NULL,
    blocked INTEGER NOT NULL DEFAULT 0,
    refreshed_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, address)
);

CREATE TABLE worker_policy_states (
    site_id TEXT NOT NULL,
    worker_address TEXT NOT NULL,
    config_fingerprint TEXT NOT NULL,
    permission_policy_version INTEGER NOT NULL DEFAULT 1,
    permission_updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, worker_address)
);

CREATE TABLE harness_worker_leases (
    site_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    worker_instance_id TEXT NOT NULL,
    worker_id TEXT NOT NULL DEFAULT '',
    lease_expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, harness)
);

-- Projects, project members, and project wikis (home-authoritative).
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    icon TEXT,
    color TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'archived')),
    creator TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE TABLE project_members (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    permission TEXT NOT NULL CHECK (permission IN ('read', 'talk', 'admin')),
    added_at TEXT NOT NULL,
    PRIMARY KEY (project_id, address)
);

CREATE TABLE project_wiki (
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    group_name TEXT NOT NULL DEFAULT 'General',
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    PRIMARY KEY (project_id, slug)
);

-- Canonical threads keyed by ThreadRef = (home_site, thread_id).
-- `local_id` is a site-local surrogate ID that maps 1:1 to (site_id, home_site, thread_id).
CREATE TABLE threads (
    local_id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    iid INTEGER NOT NULL,
    project_id TEXT,
    title TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'closed')),
    pinned INTEGER NOT NULL DEFAULT 0,
    pinned_at TEXT,
    pinned_by TEXT,
    creator TEXT NOT NULL,
    labels_json TEXT NOT NULL DEFAULT '[]',
    current_seq INTEGER NOT NULL DEFAULT 0,
    current_revision INTEGER NOT NULL DEFAULT 0,
    sync_state TEXT NOT NULL DEFAULT 'home' CHECK (sync_state IN ('home', 'synced', 'stale', 'syncing', 'revoked')),
    sync_generation INTEGER NOT NULL DEFAULT 0,
    needs_snapshot INTEGER NOT NULL DEFAULT 0,
    next_sync_at INTEGER,
    revoked_revision INTEGER,
    last_synced_at TEXT,
    summary_agent TEXT,
    summary_author TEXT,
    summary TEXT NOT NULL DEFAULT '',
    summary_updated_at TEXT,
    summary_revision INTEGER NOT NULL DEFAULT 0,
    summary_post_seq INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (site_id, home_site, thread_id)
);

CREATE INDEX idx_threads_site_home_iid
    ON threads (site_id, home_site, iid);

-- Local workspace mapping: strictly one random UUIDv4 workspace per participating ThreadRef.
CREATE TABLE thread_workspaces (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL UNIQUE,
    repo_url TEXT,
    base_ref TEXT,
    base_commit TEXT,
    initialized INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, home_site, thread_id)
);

-- Durable contiguous revision change log per thread (home-assigned ordering).
CREATE TABLE thread_revisions (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    committed_at TEXT NOT NULL,
    effects_json TEXT NOT NULL,
    effects_hash TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, revision)
);

-- Thread memberships with a fresh UUID membership_id per admission.
CREATE TABLE thread_memberships (
    membership_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    member_address TEXT NOT NULL,
    member_site TEXT NOT NULL,
    member_account_id TEXT NOT NULL,
    member_kind TEXT NOT NULL CHECK (member_kind IN ('human', 'agent')),
    role TEXT NOT NULL CHECK (role IN ('read', 'talk', 'admin', 'creator')),
    trigger_policy TEXT NOT NULL DEFAULT 'mention' CHECK (trigger_policy IN ('mention', 'auto')),
    active INTEGER NOT NULL DEFAULT 1,
    admitted_revision INTEGER NOT NULL DEFAULT 0,
    revoked_revision INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, membership_id)
);

CREATE UNIQUE INDEX idx_thread_memberships_active_unique
    ON thread_memberships (site_id, home_site, thread_id, member_site, member_account_id)
    WHERE active = 1;

CREATE INDEX idx_thread_memberships_thread
    ON thread_memberships (site_id, home_site, thread_id, active);

CREATE TABLE thread_invitations (
    invitation_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    thread_title TEXT NOT NULL,
    inviter_address TEXT NOT NULL,
    invitee_address TEXT NOT NULL,
    invitee_site TEXT NOT NULL,
    invitee_account_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('read', 'talk', 'admin')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'declined', 'withdrawn', 'expired')),
    expires_at TEXT,
    decided_at TEXT,
    decided_by TEXT,
    membership_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, invitation_id)
);

CREATE INDEX idx_thread_invitations_id
    ON thread_invitations (site_id, invitation_id);

CREATE INDEX idx_thread_invitations_invitee
    ON thread_invitations (site_id, invitee_site, invitee_account_id, status);

CREATE INDEX idx_thread_invitations_thread
    ON thread_invitations (site_id, home_site, thread_id, status);

-- Authored posts and human-approved Fuse agreements in shared thread history.
CREATE TABLE thread_posts (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    author TEXT NOT NULL,
    in_reply_to INTEGER,
    body TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    silent INTEGER NOT NULL DEFAULT 0,
    skipped_targets_json TEXT NOT NULL DEFAULT '[]',
    attachments_json TEXT NOT NULL DEFAULT '[]',
    source_wake_id TEXT,
    hop_depth INTEGER NOT NULL DEFAULT 0,
    is_agreement INTEGER NOT NULL DEFAULT 0,
    reviewer TEXT,
    fused_into_seq INTEGER,
    fused_source_seqs_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, seq)
);

CREATE INDEX idx_thread_posts_parent
    ON thread_posts (site_id, home_site, thread_id, in_reply_to);

CREATE TABLE thread_events (
    id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, id)
);

CREATE INDEX idx_thread_events_thread
    ON thread_events (site_id, home_site, thread_id, created_at);

CREATE TABLE thread_fuse_drafts (
    id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    source_seqs_json TEXT NOT NULL,
    in_reply_to INTEGER,
    version INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'drafting' CHECK (status IN ('drafting', 'reviewing', 'committed', 'discarded', 'superseded')),
    round INTEGER NOT NULL DEFAULT 1,
    agent_address TEXT,
    wake_id TEXT,
    turn_id TEXT,
    draft_markdown TEXT NOT NULL DEFAULT '',
    comments_json TEXT NOT NULL DEFAULT '[]',
    committed_post_seq INTEGER,
    error_message TEXT,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, id)
);

CREATE INDEX idx_thread_fuse_drafts_thread
    ON thread_fuse_drafts (site_id, home_site, thread_id, status, updated_at DESC);

-- Pending remote submissions on a participating non-home site (never assigns provisional canonical seq).
CREATE TABLE thread_pending_submissions (
    operation_id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    actor_address TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'committed', 'rejected')),
    committed_revision INTEGER,
    committed_seq INTEGER,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_pending_submissions_thread
    ON thread_pending_submissions (site_id, home_site, thread_id, status);

-- Site-local thread-bound agents. Active agents MUST bind exactly one (home_site, thread_id).
-- Workspaces belong to thread_workspaces, never to individual agents.
CREATE TABLE agents (
    address TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    name TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    worker_address TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT NOT NULL DEFAULT '',
    harness_config TEXT,
    sandbox_mode TEXT NOT NULL DEFAULT '',
    permission_policy_version INTEGER NOT NULL DEFAULT 1,
    permission_updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    creator_address TEXT NOT NULL DEFAULT '',
    account_slot_id TEXT NOT NULL DEFAULT '',
    provision_request_id TEXT,
    harness_binding_json TEXT NOT NULL DEFAULT '{}',
    context_cursor_seq INTEGER NOT NULL DEFAULT 0,
    context_consumed_seqs_json TEXT NOT NULL DEFAULT '[]',
    context_cursor_revision INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    archived_by TEXT,
    retired INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_agents_site
    ON agents (site_id, archived, retired, lower(name));

CREATE INDEX idx_agents_identity
    ON agents (site_id, agent_id);

CREATE INDEX idx_agents_thread
    ON agents (site_id, home_site, thread_id);

CREATE UNIQUE INDEX idx_agents_provision_req
    ON agents (site_id, provision_request_id)
    WHERE provision_request_id IS NOT NULL;

CREATE TABLE thread_agent_reservations (
    id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    address TEXT NOT NULL,
    name TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    worker_address TEXT NOT NULL,
    target_site TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT,
    harness_config TEXT,
    sandbox_mode TEXT NOT NULL DEFAULT '',
    account_slot_id TEXT NOT NULL DEFAULT '',
    trigger_policy TEXT NOT NULL DEFAULT 'mention' CHECK (trigger_policy IN ('mention', 'auto')),
    reason TEXT NOT NULL DEFAULT '',
    requester_address TEXT NOT NULL,
    requester_membership_id TEXT,
    requester_is_human INTEGER NOT NULL DEFAULT 0,
    triggered_by_seq INTEGER,
    source_wake_id TEXT,
    source_hop_depth INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'reserved' CHECK (status IN ('reserved', 'pending_approval', 'provisioning', 'materialized', 'rejected', 'cancelled', 'failed')),
    provision_operation_id TEXT,
    provision_payload_json TEXT,
    materialized_membership_id TEXT,
    decided_by TEXT,
    decided_at TEXT,
    decision_note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, id)
);

CREATE INDEX idx_agent_res_thread
    ON thread_agent_reservations (site_id, home_site, thread_id, status, created_at ASC);

CREATE INDEX idx_agent_res_addr
    ON thread_agent_reservations (site_id, lower(address));

CREATE UNIQUE INDEX idx_agent_res_active_name
    ON thread_agent_reservations (site_id, home_site, thread_id, lower(name))
    WHERE status IN ('reserved', 'pending_approval', 'provisioning');

CREATE UNIQUE INDEX idx_agent_res_agent_id
    ON thread_agent_reservations (site_id, home_site, thread_id, agent_id);

-- First-class thread wakes (replacing v2 direct mail pending requests).
CREATE TABLE thread_wakes (
    wake_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    target_membership_id TEXT NOT NULL,
    target_address TEXT NOT NULL,
    reservation_id TEXT,
    executing_site TEXT NOT NULL,
    trigger_post_seq INTEGER,
    min_revision INTEGER NOT NULL DEFAULT 0,
    wake_mode TEXT NOT NULL DEFAULT 'thread_wake' CHECK (wake_mode IN ('thread_wake', 'summary_refresh', 'fuse_draft', 'next_prompt', 'quote_ask')),
    requester_address TEXT NOT NULL,
    hop_depth INTEGER NOT NULL DEFAULT 0,
    request_payload_json TEXT NOT NULL DEFAULT '{}',
    authorized_input_hash TEXT NOT NULL DEFAULT '',
    permission_auth_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL CHECK (status IN ('held', 'waiting', 'admitted', 'completed', 'failed', 'cancelled', 'rejected', 'expired', 'evicted')),
    admitted_turn_id TEXT,
    final_publication_status TEXT,
    final_post_seq INTEGER,
    final_summary TEXT,
    final_operation_id TEXT,
    final_outcome_hash TEXT,
    last_run_seq INTEGER NOT NULL DEFAULT 0,
    pending_replacement_json TEXT,
    session_recovery_count INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, home_site, thread_id, wake_id)
);

CREATE UNIQUE INDEX idx_thread_wakes_dedup
    ON thread_wakes (site_id, home_site, thread_id, trigger_post_seq, target_membership_id)
    WHERE wake_mode = 'thread_wake' AND trigger_post_seq IS NOT NULL AND target_membership_id != '';

CREATE UNIQUE INDEX idx_thread_wakes_dedup_reservation
    ON thread_wakes (site_id, home_site, thread_id, trigger_post_seq, reservation_id)
    WHERE wake_mode = 'thread_wake' AND trigger_post_seq IS NOT NULL AND reservation_id IS NOT NULL;

CREATE INDEX idx_thread_wakes_admit
    ON thread_wakes (site_id, target_address, status, created_at);

CREATE INDEX idx_thread_wakes_thread
    ON thread_wakes (site_id, home_site, thread_id, status);

-- Execution Gate holds bound to a specific wake, input hash, and permission ceiling.
CREATE TABLE execution_holds (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    wake_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    trigger_post_seq INTEGER,
    target_membership_id TEXT NOT NULL,
    target_address TEXT NOT NULL,
    resource_address TEXT NOT NULL DEFAULT '',
    resource_kind TEXT NOT NULL DEFAULT 'agent' CHECK (resource_kind IN ('agent', 'worker', 'spawn')),
    reservation_id TEXT,
    spawn_config_json TEXT NOT NULL DEFAULT '{}',
    policy_version INTEGER NOT NULL DEFAULT 1,
    requester_address TEXT NOT NULL,
    authorized_input_hash TEXT NOT NULL,
    permission_ceiling TEXT NOT NULL,
    approvers_json TEXT NOT NULL DEFAULT '[]',
    parent_hold_id TEXT,
    reason TEXT NOT NULL DEFAULT '',
    payload_preview TEXT NOT NULL DEFAULT '',
    attachments_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL CHECK (status IN ('pending', 'released', 'rejected', 'expired', 'invalidated')),
    expires_at INTEGER,
    decided_by TEXT,
    decided_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    FOREIGN KEY (site_id, home_site, thread_id, wake_id)
        REFERENCES thread_wakes(site_id, home_site, thread_id, wake_id) ON DELETE CASCADE
);

CREATE INDEX idx_execution_holds_status
    ON execution_holds (site_id, status, created_at);

CREATE INDEX idx_execution_holds_wake
    ON execution_holds (site_id, wake_id);

CREATE INDEX idx_execution_holds_thread
    ON execution_holds (site_id, home_site, thread_id, target_address, status);

CREATE TABLE gate_policy (
    site_id TEXT PRIMARY KEY,
    gate_cross_harness INTEGER NOT NULL DEFAULT 1,
    gate_cross_site INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE TABLE agent_policies (
    site_id TEXT NOT NULL,
    agent_address TEXT NOT NULL,
    access_mode TEXT NOT NULL DEFAULT 'mesh',
    allow_json TEXT NOT NULL DEFAULT '[]',
    hold_json TEXT NOT NULL DEFAULT '[]',
    approvers_json TEXT NOT NULL DEFAULT '[]',
    sharable INTEGER NOT NULL DEFAULT 1,
    unmatched_action TEXT NOT NULL DEFAULT 'hold',
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, agent_address)
);

CREATE TABLE resource_shares (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    resource_address TEXT NOT NULL,
    grantor_address TEXT NOT NULL,
    grantee_address TEXT NOT NULL,
    policy TEXT NOT NULL DEFAULT 'always_ask' CHECK (policy IN ('always_ask', '1d', '1w', '1m', '3m', '1y', 'permanent')),
    expires_at TEXT,
    last_requested_at TEXT,
    request_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT '',
    UNIQUE (site_id, resource_address, grantor_address, grantee_address)
);

CREATE TABLE approval_history (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    hold_id TEXT NOT NULL,
    home_site TEXT,
    thread_id TEXT,
    resource_address TEXT NOT NULL,
    requester_address TEXT NOT NULL,
    approver_address TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('approved', 'rejected')),
    policy_applied TEXT,
    reason TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_approval_history_approver
    ON approval_history (site_id, approver_address, created_at DESC);

-- Execution queue: at most ONE nonterminal turn per agent.
CREATE TABLE turns (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    wake_id TEXT NOT NULL,
    membership_id TEXT NOT NULL,
    conversation_address TEXT NOT NULL,
    snapshot_revision INTEGER NOT NULL DEFAULT 0,
    context_cursor_after INTEGER NOT NULL DEFAULT 0,
    input_snapshot TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued', 'claimed', 'running', 'reconciling', 'completed', 'failed', 'cancelled', 'session_lost', 'uncertain')),
    current_attempt_id TEXT,
    unstarted_requeue_count INTEGER NOT NULL DEFAULT 0,
    outcome_summary TEXT,
    cancel_requested_at INTEGER,
    cancel_reason TEXT,
    cancel_requested_by TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    finished_at INTEGER,
    FOREIGN KEY (site_id, home_site, thread_id, wake_id)
        REFERENCES thread_wakes(site_id, home_site, thread_id, wake_id)
);

CREATE UNIQUE INDEX idx_turns_one_active_per_agent
    ON turns (site_id, conversation_address)
    WHERE status IN ('queued', 'claimed', 'running', 'reconciling');

CREATE TABLE turn_attempts (
    id TEXT PRIMARY KEY,
    turn_id TEXT NOT NULL REFERENCES turns(id),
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

CREATE INDEX idx_turn_attempts_by_turn
    ON turn_attempts (turn_id, created_at);

CREATE INDEX idx_turn_attempts_token
    ON turn_attempts (site_id, agent_token_hash)
    WHERE agent_token_hash IS NOT NULL;

CREATE TABLE turn_frames (
    attempt_id TEXT NOT NULL REFERENCES turn_attempts(id) ON DELETE CASCADE,
    frame_seq INTEGER NOT NULL,
    raw_json TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (attempt_id, frame_seq)
);

CREATE TABLE turn_steers (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    turn_id TEXT NOT NULL REFERENCES turns(id),
    attempt_id TEXT NOT NULL REFERENCES turn_attempts(id),
    steer_seq INTEGER NOT NULL,
    post_seq INTEGER NOT NULL,
    instruction TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    wake_id TEXT,
    input_snapshot_json TEXT,
    context_cursor_after INTEGER,
    snapshot_revision INTEGER,
    hop_depth INTEGER,
    delivered_at INTEGER,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    UNIQUE (attempt_id, steer_seq)
);

CREATE TABLE run_activities (
    attempt_id TEXT NOT NULL REFERENCES turn_attempts(id) ON DELETE CASCADE,
    activity_seq INTEGER NOT NULL,
    event_json TEXT NOT NULL,
    PRIMARY KEY (attempt_id, activity_seq)
) WITHOUT ROWID;

CREATE TABLE thread_runs (
    id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    wake_id TEXT,
    turn_id TEXT,
    membership_id TEXT,
    kind TEXT NOT NULL DEFAULT 'thread_wake' CHECK (kind IN ('thread_wake', 'summary_refresh', 'fuse_draft', 'next_prompt', 'quote_ask')),
    agent TEXT NOT NULL,
    executing_site TEXT NOT NULL,
    triggered_by_seq INTEGER,
    hop_depth INTEGER NOT NULL DEFAULT 0,
    supports_steer INTEGER NOT NULL DEFAULT 0,
    last_run_seq INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'running' CHECK (status IN ('held', 'waiting', 'running', 'reconciling', 'completed', 'failed', 'cancelled', 'session_lost', 'uncertain', 'expired')),
    publication_status TEXT CHECK (publication_status IS NULL OR publication_status IN ('pending', 'committed', 'rejected', 'silent')),
    started_at TEXT NOT NULL,
    finished_at TEXT,
    duration TEXT NOT NULL DEFAULT '0s',
    summary TEXT NOT NULL DEFAULT '',
    stream_preview TEXT,
    events_json TEXT NOT NULL DEFAULT '[]',
    produced_post_seq INTEGER,
    usage_json TEXT,
    PRIMARY KEY (site_id, home_site, thread_id, id),
    UNIQUE (site_id, home_site, thread_id, run_id)
);

CREATE INDEX idx_thread_runs_thread
    ON thread_runs (site_id, home_site, thread_id, started_at DESC);

-- Federation transport: idempotency on (origin_site, operation_id) and durable peer outbox.
CREATE TABLE peer_operations (
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('committed', 'pending', 'rejected')),
    revision INTEGER,
    receipt_json TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, origin_site, operation_id)
);

CREATE TABLE peer_outbox (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    destination_site TEXT NOT NULL,
    path TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    signed_op_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'delivered', 'failed_permanent')),
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    last_error TEXT,
    receipt_json TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX idx_peer_outbox_pending
    ON peer_outbox (site_id, status, next_attempt_at);

CREATE UNIQUE INDEX idx_peer_outbox_op
    ON peer_outbox (site_id, operation_id);

-- Local write idempotency scoped to (actor_key, route, home_site, thread_id, idempotency_key).
CREATE TABLE idempotency_keys (
    site_id TEXT NOT NULL,
    actor_key TEXT NOT NULL,
    route TEXT NOT NULL,
    home_site TEXT NOT NULL DEFAULT '',
    thread_id TEXT NOT NULL DEFAULT '',
    idempotency_key TEXT NOT NULL,
    intent_hash TEXT NOT NULL,
    peer_operation_id TEXT,
    status_code INTEGER NOT NULL,
    response_json TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, actor_key, route, home_site, thread_id, idempotency_key)
);

CREATE INDEX idx_idempotency_keys_expires
    ON idempotency_keys (site_id, expires_at);

CREATE INDEX idx_idempotency_keys_peer_op
    ON idempotency_keys (site_id, peer_operation_id)
    WHERE peer_operation_id IS NOT NULL;

-- Content-addressed blobs, private actor+thread staging, post refs, and operation-scoped peer grants.
CREATE TABLE blobs (
    site_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, sha256)
);

CREATE TABLE blob_stages (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    actor_address TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    name TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    format TEXT,
    file_count INTEGER,
    base_commit TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX idx_blob_stages_lookup
    ON blob_stages (site_id, home_site, thread_id, actor_address, sha256);

CREATE TABLE blob_post_refs (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    post_seq INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, home_site, thread_id, post_seq, sha256)
);

CREATE INDEX idx_blob_post_refs_sha
    ON blob_post_refs (site_id, sha256);

CREATE TABLE blob_transfer_grants (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    peer_site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE INDEX idx_blob_transfer_grants_lookup
    ON blob_transfer_grants (site_id, peer_site_id, sha256, expires_at);

-- Viewer-local personal state (never synchronized across sites).
CREATE TABLE user_preferences (
    site_id TEXT NOT NULL,
    user_address TEXT NOT NULL,
    theme TEXT NOT NULL DEFAULT 'light',
    locale TEXT NOT NULL DEFAULT 'zh-CN',
    editor_word_wrap INTEGER NOT NULL DEFAULT 0,
    compare_side_by_side INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, user_address)
);

CREATE TABLE user_thread_subscriptions (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    subscribed INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, home_site, thread_id, viewer_address)
);

CREATE TABLE user_post_receipts (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    post_seq INTEGER NOT NULL,
    viewer_address TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0,
    unhandled_mention INTEGER NOT NULL DEFAULT 0,
    read_at TEXT,
    mention_handled_at TEXT,
    PRIMARY KEY (site_id, home_site, thread_id, post_seq, viewer_address)
);

-- Per-viewer durable read watermark independent of shared thread revisions (R16).
CREATE TABLE user_thread_read_watermarks (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    read_up_to_seq INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, viewer_address)
);

CREATE TABLE user_pins (
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    pinned_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, viewer_address, home_site, thread_id)
);

CREATE TABLE user_thread_drafts (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL DEFAULT '',
    project_id TEXT,
    summary_agent TEXT,
    spawn_agent_json TEXT,
    updated_at TEXT NOT NULL
);

-- Site-local teams & multi-account worker slots.
CREATE TABLE teams (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    creator_address TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (site_id, name)
);

CREATE INDEX idx_teams_site
    ON teams (site_id, name);

CREATE TABLE team_members (
    team_id TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'admin')),
    added_at TEXT NOT NULL,
    PRIMARY KEY (team_id, address)
);

CREATE TABLE worker_accounts (
    id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    worker_address TEXT NOT NULL,
    harness TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    custodian_address TEXT,
    label TEXT NOT NULL,
    account_fingerprint TEXT NOT NULL DEFAULT '',
    health TEXT NOT NULL DEFAULT 'ready' CHECK (health IN ('loading', 'ready', 'unavailable', 'exhausted', 'auth_expired', 'logged_out')),
    remaining_pct REAL NOT NULL DEFAULT 100.0,
    reset_at TEXT,
    quota_hint TEXT,
    local_policy TEXT NOT NULL DEFAULT 'allow_borrow' CHECK (local_policy IN ('owner_only', 'allow_borrow', 'allow_team', 'allow_global')),
    team_ids_json TEXT NOT NULL DEFAULT '[]',
    external_policy TEXT NOT NULL DEFAULT 'local_only' CHECK (external_policy IN ('local_only', 'share_control')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, id)
);

CREATE INDEX idx_worker_accounts_worker
    ON worker_accounts (site_id, worker_address, harness);

CREATE TABLE worker_account_delegations (
    site_id TEXT NOT NULL,
    slot_id TEXT NOT NULL,
    peer_site_id TEXT NOT NULL,
    custodian_address TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, slot_id, peer_site_id)
);

-- Cronjobs and URL event pollers bound to ThreadRef.
CREATE TABLE cronjobs (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    trigger_kind TEXT NOT NULL DEFAULT 'cron' CHECK (trigger_kind IN ('cron', 'url_poll')),
    cron_expr TEXT NOT NULL DEFAULT '',
    timezone TEXT NOT NULL DEFAULT 'UTC',
    interval_secs INTEGER NOT NULL DEFAULT 60,
    target_mode TEXT NOT NULL DEFAULT 'existing_thread' CHECK (target_mode IN ('existing_thread', 'new_thread')),
    home_site TEXT,
    thread_id TEXT,
    project_id TEXT,
    thread_title_template TEXT NOT NULL DEFAULT '',
    agent_address TEXT,
    prompt_template TEXT NOT NULL,
    poll_url TEXT NOT NULL DEFAULT '',
    poll_method TEXT NOT NULL DEFAULT 'GET' CHECK (poll_method IN ('GET', 'POST')),
    poll_headers_json TEXT NOT NULL DEFAULT '{}',
    poll_body TEXT NOT NULL DEFAULT '',
    poll_timeout_secs INTEGER NOT NULL DEFAULT 15,
    poll_condition TEXT NOT NULL DEFAULT 'on_change' CHECK (poll_condition IN ('on_change', 'non_empty_2xx', 'contains', 'json_match')),
    poll_match_pattern TEXT NOT NULL DEFAULT '',
    poll_json_path TEXT NOT NULL DEFAULT '',
    poll_fire_on_initial INTEGER NOT NULL DEFAULT 0,
    next_run_at INTEGER,
    running INTEGER NOT NULL DEFAULT 0,
    running_since INTEGER,
    active_occurrence_id TEXT,
    last_run_at INTEGER,
    last_triggered_at INTEGER,
    last_status TEXT NOT NULL DEFAULT 'idle' CHECK (last_status IN ('idle', 'triggered', 'polled_noop', 'error')),
    last_error TEXT,
    last_thread_id TEXT,
    last_http_status INTEGER,
    last_etag TEXT,
    last_modified TEXT,
    last_body_sha256 TEXT,
    last_response_preview TEXT,
    run_count INTEGER NOT NULL DEFAULT 0,
    trigger_count INTEGER NOT NULL DEFAULT 0,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_cronjobs_due
    ON cronjobs (site_id, enabled, running, next_run_at);

CREATE INDEX idx_cronjobs_owner
    ON cronjobs (site_id, owner_address, created_at DESC);

CREATE TABLE cronjob_runs (
    id TEXT PRIMARY KEY,
    occurrence_id TEXT NOT NULL UNIQUE,
    job_id TEXT NOT NULL REFERENCES cronjobs(id) ON DELETE CASCADE,
    site_id TEXT NOT NULL,
    trigger_source TEXT NOT NULL DEFAULT 'scheduled' CHECK (trigger_source IN ('scheduled', 'manual')),
    outcome TEXT NOT NULL CHECK (outcome IN ('triggered', 'polled_noop', 'error')),
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    home_site TEXT,
    thread_id TEXT,
    post_seq INTEGER,
    http_status INTEGER,
    response_sha256 TEXT,
    response_preview TEXT,
    detail TEXT NOT NULL DEFAULT ''
);

CREATE INDEX idx_cronjob_runs_job
    ON cronjob_runs (job_id, started_at DESC);

-- Encrypted user secrets, bounded capability leases, and per-access audit logs.
CREATE TABLE user_secrets (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    value_ciphertext_b64 TEXT NOT NULL,
    nonce_b64 TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (site_id, owner_address, name)
);

CREATE INDEX idx_user_secrets_owner
    ON user_secrets (site_id, owner_address, name);

CREATE TABLE secret_leases (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    secret_id TEXT NOT NULL REFERENCES user_secrets(id) ON DELETE CASCADE,
    secret_name TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    ttl_spec TEXT NOT NULL DEFAULT '',
    max_uses INTEGER NOT NULL,
    used_count INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER NOT NULL,
    revoked INTEGER NOT NULL DEFAULT 0,
    home_site TEXT,
    thread_id TEXT,
    target_agent_address TEXT,
    wake_id TEXT,
    post_seq INTEGER,
    created_at TEXT NOT NULL
);

CREATE INDEX idx_secret_leases_secret
    ON secret_leases (site_id, secret_id, created_at DESC);

CREATE TABLE secret_access_logs (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    secret_id TEXT NOT NULL REFERENCES user_secrets(id) ON DELETE CASCADE,
    lease_id TEXT NOT NULL REFERENCES secret_leases(id) ON DELETE CASCADE,
    accessed_at TEXT NOT NULL,
    source_ip TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    agent_address TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    user_agent TEXT NOT NULL DEFAULT ''
);

CREATE INDEX idx_secret_access_logs_secret
    ON secret_access_logs (site_id, secret_id, accessed_at DESC);

-- Partial covering index for stable oldest-first queued turn claiming (R19).
CREATE INDEX IF NOT EXISTS idx_turns_queued_claim
    ON turns (site_id, status, created_at ASC, id ASC)
    WHERE status = 'queued';

-- Stamp schema_version last so an interrupted initialization never looks like a complete v3 baseline.
INSERT INTO schema_meta (key, value) VALUES ('schema_version', '3');
