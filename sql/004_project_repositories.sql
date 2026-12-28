-- One site-local Git connection per project. A missing secret must fail closed,
-- never downgrade an authenticated connection to anonymous.
CREATE TABLE IF NOT EXISTS project_repositories (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    repo_url TEXT NOT NULL,
    base_ref TEXT NOT NULL,
    shallow INTEGER NOT NULL,
    branches_json TEXT NOT NULL,
    auth TEXT NOT NULL,
    username TEXT NOT NULL,
    secret_id TEXT,
    owner_address TEXT NOT NULL
);

-- Keep the original project identity even after moves/deletion. Recheck the
-- live grant against the snapshotted URL before supplying credentials.
CREATE TABLE IF NOT EXISTS workspace_repositories (
    workspace_id TEXT PRIMARY KEY REFERENCES thread_workspaces(workspace_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    shallow INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace_checkout_failures (
    workspace_id TEXT PRIMARY KEY REFERENCES thread_workspaces(workspace_id) ON DELETE CASCADE
);
