-- migrations/0008_workspaces_and_requirements.sql (SQLite)
-- Cross-project workspaces, project-scoped revocable tokens, requirements, and audit events.
-- Idempotent: safe to replay on every server boot.

CREATE TABLE IF NOT EXISTS projects (
    slug         TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    repo_url     TEXT NULL,
    description  TEXT NULL,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_tokens (
    id           TEXT PRIMARY KEY,
    project_slug TEXT NOT NULL REFERENCES projects(slug) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_prefix TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    scopes       TEXT NOT NULL,
    expires_at   TEXT NULL,
    revoked_at   TEXT NULL,
    last_used_at TEXT NULL,
    created_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS requirements (
    id               TEXT PRIMARY KEY,
    project_slug     TEXT NOT NULL REFERENCES projects(slug) ON DELETE RESTRICT,
    seq_no           INTEGER NOT NULL,
    kind             TEXT NOT NULL,
    title            TEXT NOT NULL,
    description      TEXT NOT NULL DEFAULT '',
    status           TEXT NOT NULL DEFAULT 'open',
    priority         TEXT NULL,
    source           TEXT NOT NULL DEFAULT 'web_console',
    trust_level      TEXT NOT NULL DEFAULT 'trusted_internal',
    reporter         TEXT NULL,
    context_json     TEXT NOT NULL DEFAULT '{}',
    attachments_json TEXT NOT NULL DEFAULT '[]',
    linked_issue_id  TEXT NULL REFERENCES issues(id) ON DELETE SET NULL,
    backlog_ref      TEXT NULL,
    ai_decision      TEXT NULL,
    ai_summary       TEXT NULL,
    resolution_note  TEXT NULL,
    discard_reason   TEXT NULL,
    duplicate_of_id  TEXT NULL REFERENCES requirements(id) ON DELETE SET NULL,
    risk_flags_json  TEXT NOT NULL DEFAULT '[]',
    archived_at      TEXT NULL,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    resolved_at      TEXT NULL,
    UNIQUE (project_slug, seq_no)
);

CREATE TABLE IF NOT EXISTS requirement_events (
    id             TEXT PRIMARY KEY,
    requirement_id TEXT NOT NULL REFERENCES requirements(id) ON DELETE CASCADE,
    actor_type     TEXT NOT NULL,
    actor_id       TEXT NULL,
    event_type     TEXT NOT NULL,
    from_status    TEXT NULL,
    to_status      TEXT NULL,
    note           TEXT NULL,
    created_at     TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_project_tokens_project_slug ON project_tokens(project_slug);
CREATE INDEX IF NOT EXISTS idx_requirements_project_status_archived ON requirements(project_slug, status, archived_at);
CREATE INDEX IF NOT EXISTS idx_requirement_events_req_created ON requirement_events(requirement_id, created_at);

INSERT OR IGNORE INTO projects (slug, display_name, created_at, updated_at)
SELECT project, project, MIN(first_seen_at), MIN(first_seen_at)
FROM issues
WHERE project IS NOT NULL AND TRIM(project) <> ''
GROUP BY project;
