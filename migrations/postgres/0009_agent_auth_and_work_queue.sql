-- migrations/postgres/0009_agent_auth_and_work_queue.sql (PostgreSQL)
-- Agent Device Flow authorization requests, Issue direct bug-fix collaboration columns,
-- Requirement lease/verification/idempotency columns, and work-queue indexes.
-- Executed statement-by-statement via ensure_schema with CONCURRENTLY index rewrite.

CREATE TABLE IF NOT EXISTS agent_device_auth_requests (
    id               TEXT PRIMARY KEY,
    device_code_hash TEXT NOT NULL UNIQUE,
    user_code        TEXT NOT NULL UNIQUE,
    project_slug     TEXT NOT NULL,
    agent_name       TEXT NOT NULL,
    requested_scopes TEXT NOT NULL,
    approved_scopes  TEXT NULL,
    ttl_days         BIGINT NULL,
    status           TEXT NOT NULL DEFAULT 'pending',
    issued_token_id  TEXT NULL REFERENCES project_tokens(id) ON DELETE SET NULL,
    requester_ip     TEXT NULL,
    created_at       TIMESTAMPTZ NOT NULL,
    expires_at       TIMESTAMPTZ NOT NULL,
    decided_at       TIMESTAMPTZ NULL,
    consumed_at      TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_device_auth_status_expires ON agent_device_auth_requests(status, expires_at);
CREATE INDEX IF NOT EXISTS idx_device_auth_project ON agent_device_auth_requests(project_slug);

ALTER TABLE issues ADD COLUMN IF NOT EXISTS claimed_by TEXT NULL;
ALTER TABLE issues ADD COLUMN IF NOT EXISTS claimed_at TIMESTAMPTZ NULL;
ALTER TABLE issues ADD COLUMN IF NOT EXISTS lease_expires_at TIMESTAMPTZ NULL;
ALTER TABLE issues ADD COLUMN IF NOT EXISTS resolution_note TEXT NULL;
ALTER TABLE issues ADD COLUMN IF NOT EXISTS resolution_pr_url TEXT NULL;

ALTER TABLE requirements ADD COLUMN IF NOT EXISTS claimed_by TEXT NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS claimed_at TIMESTAMPTZ NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS lease_expires_at TIMESTAMPTZ NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS acceptance_criteria TEXT NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS pr_url TEXT NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS verification_summary TEXT NULL;
ALTER TABLE requirements ADD COLUMN IF NOT EXISTS idempotency_key TEXT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_requirements_project_idempotency ON requirements(project_slug, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_issues_project_status_lease ON issues(project, status, lease_expires_at);
CREATE INDEX IF NOT EXISTS idx_requirements_project_status_lease ON requirements(project_slug, status, lease_expires_at);
