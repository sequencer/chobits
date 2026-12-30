-- Append-only post edit history (`docs/server-spec.md` §5.1).
-- Original rows in `thread_posts` remain strictly immutable; each edit appends
-- a monotonic `edit_seq` (1, 2, ...) tied to the home-committed `revision`.

CREATE TABLE IF NOT EXISTS thread_post_edits (
    site_id TEXT NOT NULL,
    home_site TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    post_seq INTEGER NOT NULL,
    edit_seq INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    editor TEXT NOT NULL,
    body TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    attachments_json TEXT NOT NULL DEFAULT '[]',
    silent INTEGER NOT NULL DEFAULT 0,
    skipped_targets_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    PRIMARY KEY (site_id, home_site, thread_id, post_seq, edit_seq),
    FOREIGN KEY (site_id, home_site, thread_id, post_seq)
        REFERENCES thread_posts(site_id, home_site, thread_id, seq) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_thread_post_edits_revision
    ON thread_post_edits (site_id, home_site, thread_id, revision, post_seq, edit_seq);
