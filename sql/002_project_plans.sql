-- Additive home-site metadata for both new and existing v3 databases.
CREATE TABLE IF NOT EXISTS project_thread_plans (
    local_id TEXT PRIMARY KEY REFERENCES threads(local_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    stage TEXT NOT NULL CHECK (stage IN ('backlog', 'planned', 'in_progress', 'in_review')),
    priority TEXT NOT NULL CHECK (priority IN ('none', 'low', 'medium', 'high')),
    owner TEXT
);

-- Keep project visits proportional to current work instead of site history.
CREATE INDEX IF NOT EXISTS idx_project_running
    ON thread_runs (site_id, home_site, thread_id)
    WHERE status = 'running';
