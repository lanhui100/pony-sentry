-- migrations/0009_agent_auth_and_work_queue.sql (SQLite)
-- Agent Device Flow authorization requests, Issue direct bug-fix collaboration columns,
-- Requirement lease/verification/idempotency columns, and work-queue indexes.
-- Idempotent when replayed with column-existence probes on ALTER TABLE ADD COLUMN.

CREATE TABLE IF NOT EXISTS agent_device_auth_requests (
    id               TEXT PRIMARY KEY,
    device_code_hash TEXT NOT NULL UNIQUE,
    user_code        TEXT NOT NULL UNIQUE,
    project_slug     TEXT NOT NULL,
    agent_name       TEXT NOT NULL,
    requested_scopes TEXT NOT NULL,
    approved_scopes  TEXT NULL,
    ttl_days         INTEGER NULL,
    status           TEXT NOT NULL DEFAULT 'pending',
    issued_token_id  TEXT NULL REFERENCES project_tokens(id) ON DELETE SET NULL,
    requester_ip     TEXT NULL,
    created_at       TEXT NOT NULL,
    expires_at       TEXT NOT NULL,
    decided_at       TEXT NULL,
    consumed_at      TEXT NULL
);

CREATE INDEX IF NOT EXISTS idx_device_auth_status_expires ON agent_device_auth_requests(status, expires_at);
CREATE INDEX IF NOT EXISTS idx_device_auth_project ON agent_device_auth_requests(project_slug);

ALTER TABLE issues ADD COLUMN claimed_by TEXT NULL;
ALTER TABLE issues ADD COLUMN claimed_at TEXT NULL;
ALTER TABLE issues ADD COLUMN lease_expires_at TEXT NULL;
ALTER TABLE issues ADD COLUMN resolution_note TEXT NULL;
ALTER TABLE issues ADD COLUMN resolution_pr_url TEXT NULL;

ALTER TABLE requirements ADD COLUMN claimed_by TEXT NULL;
ALTER TABLE requirements ADD COLUMN claimed_at TEXT NULL;
ALTER TABLE requirements ADD COLUMN lease_expires_at TEXT NULL;
ALTER TABLE requirements ADD COLUMN acceptance_criteria TEXT NULL;
ALTER TABLE requirements ADD COLUMN pr_url TEXT NULL;
ALTER TABLE requirements ADD COLUMN verification_summary TEXT NULL;
ALTER TABLE requirements ADD COLUMN idempotency_key TEXT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_requirements_project_idempotency ON requirements(project_slug, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_issues_project_status_lease ON issues(project, status, lease_expires_at);
CREATE INDEX IF NOT EXISTS idx_requirements_project_status_lease ON requirements(project_slug, status, lease_expires_at);
