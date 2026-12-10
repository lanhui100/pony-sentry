-- migrations/postgres/0008_workspaces_and_requirements.down.sql (PostgreSQL rollback)

DROP INDEX IF EXISTS idx_requirement_events_req_created;
DROP INDEX IF EXISTS idx_requirements_project_status_archived;
DROP INDEX IF EXISTS idx_project_tokens_project_slug;

DROP TABLE IF EXISTS requirement_events;
DROP TABLE IF EXISTS requirements;
DROP TABLE IF EXISTS project_tokens;
DROP TABLE IF EXISTS projects;
