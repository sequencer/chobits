-- Retire project-scoped Git defaults and thread-wide checkout blocks in favor of
-- per-thread multi-repository workspace registries and per-user clone history.
DROP TABLE IF EXISTS workspace_checkout_failures;
DROP TABLE IF EXISTS workspace_repositories;
DROP TABLE IF EXISTS project_repositories;

CREATE TABLE IF NOT EXISTS thread_repositories (
    site_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES thread_workspaces(workspace_id) ON DELETE CASCADE,
    dir_name TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    base_ref TEXT NOT NULL DEFAULT '',
    resolved_ref TEXT,
    head_commit TEXT,
    shallow INTEGER NOT NULL DEFAULT 1,
    auth TEXT NOT NULL DEFAULT 'none' CHECK (auth IN ('none', 'token', 'password', 'sshKey')),
    username TEXT NOT NULL DEFAULT '',
    secret_id TEXT,
    owner_address TEXT NOT NULL,
    access_mode TEXT NOT NULL DEFAULT 'readOnly' CHECK (access_mode IN ('readOnly', 'push')),
    allow_force_push INTEGER NOT NULL DEFAULT 0,
    auto_clone INTEGER NOT NULL DEFAULT 1,
    clone_status TEXT NOT NULL DEFAULT 'registered' CHECK (clone_status IN ('registered', 'cloning', 'cloned', 'failed')),
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, workspace_id, dir_name COLLATE NOCASE)
);

CREATE INDEX IF NOT EXISTS idx_thread_repositories_ws
    ON thread_repositories(site_id, workspace_id);

CREATE TABLE IF NOT EXISTS user_git_clone_history (
    site_id TEXT NOT NULL,
    owner_address TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    dir_name TEXT NOT NULL,
    base_ref TEXT NOT NULL DEFAULT '',
    shallow INTEGER NOT NULL DEFAULT 1,
    auth TEXT NOT NULL DEFAULT 'none' CHECK (auth IN ('none', 'token', 'password', 'sshKey')),
    username TEXT NOT NULL DEFAULT '',
    secret_id TEXT,
    access_mode TEXT NOT NULL DEFAULT 'readOnly' CHECK (access_mode IN ('readOnly', 'push')),
    allow_force_push INTEGER NOT NULL DEFAULT 0,
    use_count INTEGER NOT NULL DEFAULT 1,
    last_used_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (site_id, owner_address, repo_url)
);

CREATE INDEX IF NOT EXISTS idx_user_git_clone_history_owner_recent
    ON user_git_clone_history(site_id, owner_address, last_used_at DESC);
