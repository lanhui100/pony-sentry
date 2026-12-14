-- migrations/postgres/0009_agent_auth_and_work_queue.down.sql (PostgreSQL)
-- Rollback for 0009_agent_auth_and_work_queue.sql in reverse dependency order.

DROP INDEX IF EXISTS idx_requirements_project_status_lease;
DROP INDEX IF EXISTS idx_issues_project_status_lease;
DROP INDEX IF EXISTS idx_requirements_project_idempotency;
DROP INDEX IF EXISTS idx_device_auth_project;
DROP INDEX IF EXISTS idx_device_auth_status_expires;

ALTER TABLE requirements DROP COLUMN IF EXISTS idempotency_key;
ALTER TABLE requirements DROP COLUMN IF EXISTS verification_summary;
ALTER TABLE requirements DROP COLUMN IF EXISTS pr_url;
ALTER TABLE requirements DROP COLUMN IF EXISTS acceptance_criteria;
ALTER TABLE requirements DROP COLUMN IF EXISTS lease_expires_at;
ALTER TABLE requirements DROP COLUMN IF EXISTS claimed_at;
ALTER TABLE requirements DROP COLUMN IF EXISTS claimed_by;

ALTER TABLE issues DROP COLUMN IF EXISTS resolution_pr_url;
ALTER TABLE issues DROP COLUMN IF EXISTS resolution_note;
ALTER TABLE issues DROP COLUMN IF EXISTS lease_expires_at;
ALTER TABLE issues DROP COLUMN IF EXISTS claimed_at;
ALTER TABLE issues DROP COLUMN IF EXISTS claimed_by;

DROP TABLE IF EXISTS agent_device_auth_requests;
