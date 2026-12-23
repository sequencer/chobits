-- Chobits Studio, Collaborative Threads, Projects, Wiki, Workspace UI,
-- Same-Site Resource Sharing & SPIFFE Peer Pairing v2 schema (`docs/server-spec.md`).

CREATE TABLE IF NOT EXISTS studio_user_preferences (
    site_id TEXT NOT NULL,
    user_address TEXT NOT NULL,
    theme TEXT NOT NULL DEFAULT 'light',
    locale TEXT NOT NULL DEFAULT 'zh-CN',
    editor_word_wrap INTEGER NOT NULL DEFAULT 0,
    compare_side_by_side INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, user_address)
);

CREATE TABLE IF NOT EXISTS studio_projects (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'archived')),
    creator TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE TABLE IF NOT EXISTS studio_project_members (
    project_id TEXT NOT NULL REFERENCES studio_projects(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    permission TEXT NOT NULL CHECK (permission IN ('read', 'talk', 'admin')),
    added_at TEXT NOT NULL,
    PRIMARY KEY (project_id, address)
);

CREATE TABLE IF NOT EXISTS studio_project_wiki (
    project_id TEXT NOT NULL REFERENCES studio_projects(id) ON DELETE CASCADE,
    slug TEXT NOT NULL,
    group_name TEXT NOT NULL DEFAULT 'General',
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    PRIMARY KEY (project_id, slug)
);

CREATE TABLE IF NOT EXISTS studio_threads (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    iid INTEGER NOT NULL,
    project_id TEXT,
    host_site TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'closed')),
    pinned INTEGER NOT NULL DEFAULT 0,
    pinned_at TEXT,
    pinned_by TEXT,
    starter TEXT NOT NULL,
    labels_json TEXT NOT NULL DEFAULT '[]',
    summary_agent TEXT,
    summary TEXT NOT NULL DEFAULT '',
    summary_updated_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS studio_thread_participants (
    thread_id TEXT NOT NULL REFERENCES studio_threads(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    subscribed INTEGER NOT NULL DEFAULT 1,
    trigger_policy TEXT,
    last_seen_post_seq INTEGER NOT NULL DEFAULT 0,
    consumed_post_seqs TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (thread_id, address)
);

CREATE TABLE IF NOT EXISTS studio_thread_posts (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES studio_threads(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    author TEXT NOT NULL,
    in_reply_to INTEGER,
    body TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    attachments_json TEXT NOT NULL DEFAULT '[]',
    triggered_runs_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    UNIQUE (thread_id, seq)
);

CREATE TABLE IF NOT EXISTS studio_thread_post_receipts (
    thread_id TEXT NOT NULL REFERENCES studio_threads(id) ON DELETE CASCADE,
    post_seq INTEGER NOT NULL,
    viewer_address TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0,
    unhandled_mention INTEGER NOT NULL DEFAULT 0,
    read_at TEXT,
    mention_handled_at TEXT,
    PRIMARY KEY (thread_id, post_seq, viewer_address)
);

CREATE TABLE IF NOT EXISTS studio_thread_events (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES studio_threads(id) ON DELETE CASCADE,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS studio_thread_runs (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE,
    thread_id TEXT NOT NULL REFERENCES studio_threads(id) ON DELETE CASCADE,
    turn_id TEXT,
    pending_request_id TEXT,
    kind TEXT NOT NULL DEFAULT 'thread_wake' CHECK (kind IN ('thread_wake', 'summary_refresh')),
    agent TEXT NOT NULL,
    triggered_by_seq INTEGER,
    hop_depth INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'completed', 'failed', 'cancelled', 'session_lost', 'uncertain', 'expired')),
    started_at TEXT NOT NULL,
    finished_at TEXT,
    duration TEXT NOT NULL DEFAULT '0s',
    summary TEXT NOT NULL DEFAULT '',
    stream_preview TEXT,
    events_json TEXT NOT NULL DEFAULT '[]',
    produced_post_seq INTEGER,
    usage_json TEXT
);

CREATE TABLE IF NOT EXISTS studio_user_pins (
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    pinned_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, viewer_address, thread_id)
);

CREATE TABLE IF NOT EXISTS studio_user_archives (
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    archived_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, viewer_address, thread_id)
);

CREATE TABLE IF NOT EXISTS studio_user_virtual_dirs (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    name TEXT NOT NULL,
    parent_id TEXT,
    collapsed INTEGER NOT NULL DEFAULT 0,
    icon TEXT,
    color TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS studio_user_thread_dirs (
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    dir_id TEXT NOT NULL,
    PRIMARY KEY (site_id, viewer_address, thread_id)
);

CREATE TABLE IF NOT EXISTS studio_user_thread_drafts (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    viewer_address TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL DEFAULT '',
    project_id TEXT,
    summary_agent TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS studio_gate_policy (
    site_id TEXT PRIMARY KEY,
    gate_cross_harness INTEGER NOT NULL DEFAULT 1,
    gate_cross_site INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER))
);

CREATE TABLE IF NOT EXISTS studio_hold_meta (
    hold_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    triggered_by_seq INTEGER,
    run_id TEXT,
    sender TEXT NOT NULL,
    sender_harness TEXT NOT NULL DEFAULT '',
    sender_site TEXT NOT NULL DEFAULT '',
    recipient TEXT NOT NULL,
    recipient_harness TEXT NOT NULL DEFAULT '',
    recipient_site TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL DEFAULT 'cross-harness',
    payload_preview TEXT NOT NULL DEFAULT '',
    attachment_paths_json TEXT NOT NULL DEFAULT '[]',
    approvers_json TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS fed_agent_policies (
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

CREATE TABLE IF NOT EXISTS fed_resource_shares (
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

-- AgentProfile accounts (§1.5, §7.2).
CREATE TABLE IF NOT EXISTS studio_agents (
    address TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    agent_id TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    worker_address TEXT NOT NULL,
    harness TEXT NOT NULL DEFAULT '',
    workspace_id TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT NOT NULL DEFAULT '',
    sandbox_mode TEXT NOT NULL DEFAULT '',
    permission_policy_version INTEGER NOT NULL DEFAULT 1,
    permission_updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    creator_address TEXT NOT NULL DEFAULT '',
    account_slot_id TEXT NOT NULL DEFAULT '',
    origin_thread_id TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    archived_at TEXT,
    archived_by TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_studio_agents_site
    ON studio_agents (site_id, archived, name);

CREATE INDEX IF NOT EXISTS idx_studio_agents_identity
    ON studio_agents (site_id, agent_id);

CREATE TABLE IF NOT EXISTS studio_approval_history (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    hold_id TEXT NOT NULL,
    thread_id TEXT,
    resource_address TEXT NOT NULL,
    requester_address TEXT NOT NULL,
    approver_address TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('approved', 'rejected')),
    policy_applied TEXT,
    reason TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_studio_approval_history_approver
    ON studio_approval_history (site_id, approver_address, created_at DESC);

CREATE TABLE IF NOT EXISTS fed_peer_requests (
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

-- Strict 1:1 site_id pinning: one trust_domain, site_uuid, and public_key_b64 per remote_site_id (§3.1).
CREATE TABLE IF NOT EXISTS fed_site_pins (
    site_id TEXT NOT NULL,
    remote_site_id TEXT NOT NULL,
    remote_site_uuid TEXT,
    trust_domain TEXT,
    public_key_b64 TEXT NOT NULL,
    pinned_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, remote_site_id)
);

-- Normalized transitions before the bounded run summary merges updates by id.
CREATE TABLE IF NOT EXISTS studio_run_activities (
    attempt_id TEXT NOT NULL REFERENCES fed_turn_attempts(id) ON DELETE CASCADE,
    activity_seq INTEGER NOT NULL,
    event_json TEXT NOT NULL,
    PRIMARY KEY (attempt_id, activity_seq)
) WITHOUT ROWID;

-- First-class site-local Teams for group-level account slot sharing.
CREATE TABLE IF NOT EXISTS studio_teams (
    id TEXT PRIMARY KEY,
    site_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    creator_address TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (site_id, name)
);

CREATE INDEX IF NOT EXISTS idx_studio_teams_site
    ON studio_teams (site_id, name);

CREATE TABLE IF NOT EXISTS studio_team_members (
    team_id TEXT NOT NULL REFERENCES studio_teams(id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'admin')),
    added_at TEXT NOT NULL,
    PRIMARY KEY (team_id, address)
);

-- Multi-account worker slots (local owned slots & mirrored peer-delegated slots).
CREATE TABLE IF NOT EXISTS fed_worker_accounts (
    id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    origin_site TEXT NOT NULL,
    worker_address TEXT NOT NULL,
    harness TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    custodian_address TEXT,
    label TEXT NOT NULL,
    account_fingerprint TEXT NOT NULL DEFAULT '',
    health TEXT NOT NULL DEFAULT 'ready' CHECK (health IN ('ready', 'exhausted', 'auth_expired', 'logged_out')),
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

CREATE INDEX IF NOT EXISTS idx_fed_worker_accounts_worker
    ON fed_worker_accounts (site_id, worker_address, harness);

-- Strictly 1 custodian per (slot_id, peer_site_id) for federated share_control delegation.
CREATE TABLE IF NOT EXISTS fed_worker_account_delegations (
    site_id TEXT NOT NULL,
    slot_id TEXT NOT NULL,
    peer_site_id TEXT NOT NULL,
    custodian_address TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (site_id, slot_id, peer_site_id)
);
