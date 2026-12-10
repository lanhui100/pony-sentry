use crate::{
    repository::{RepositoryError, RequirementRepository},
    requirements::{
        detect_risk_flags, generate_project_token, parse_scopes, sanitize_json_value,
        sanitize_text, serialize_scopes, validate_project_slug, validate_repo_url, ActorType,
        AiDecision, CreateProjectTokenInput, CreateRequirementEventInput, CreateRequirementInput,
        CreateWorkspaceInput, CreatedProjectToken, ProjectTokenRecord, ProjectWorkspace,
        PromoteIssueInput, Requirement, RequirementDetail, RequirementEvent, RequirementEventType,
        RequirementFilter, RequirementKind, RequirementPriority, RequirementSource,
        RequirementStatus, TokenAuthRecord, TrustLevel, UpdateRequirementInput, MAX_ACTOR_ID_LEN,
        MAX_ATTACHMENTS_JSON_BYTES, MAX_BACKLOG_REF_LEN, MAX_CONTEXT_JSON_BYTES,
        MAX_DISPLAY_NAME_LEN, MAX_REPORTER_LEN, MAX_TEXT_LEN, MAX_TITLE_LEN, MAX_TOKEN_NAME_LEN,
        MAX_WORKSPACE_DESC_LEN,
    },
    sqlite_repository::{sqlite_busy_retry_delay, SqliteIssueRepository},
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{Row, Sqlite};
use uuid::Uuid;

const REQUIREMENT_COLUMNS: &str = "id, project_slug, seq_no, kind, title, description, status, \
     priority, source, trust_level, reporter, context_json, attachments_json, linked_issue_id, \
     backlog_ref, ai_decision, ai_summary, resolution_note, discard_reason, duplicate_of_id, \
     risk_flags_json, archived_at, created_at, updated_at, resolved_at";

fn parse_dt(raw: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn parse_opt_dt(raw: Option<String>) -> Option<DateTime<Utc>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn workspace_from_row(row: &sqlx::sqlite::SqliteRow) -> ProjectWorkspace {
    ProjectWorkspace {
        slug: row.get("slug"),
        display_name: row.get("display_name"),
        repo_url: row.get("repo_url"),
        description: row.get("description"),
        created_at: parse_dt(row.get("created_at")),
        updated_at: parse_dt(row.get("updated_at")),
    }
}

fn token_record_from_row(row: &sqlx::sqlite::SqliteRow) -> ProjectTokenRecord {
    let scopes_raw: String = row.get("scopes");
    ProjectTokenRecord {
        id: row.get("id"),
        project_slug: row.get("project_slug"),
        name: row.get("name"),
        token_prefix: row.get("token_prefix"),
        scopes: parse_scopes(&scopes_raw),
        expires_at: parse_opt_dt(row.get("expires_at")),
        revoked_at: parse_opt_dt(row.get("revoked_at")),
        last_used_at: parse_opt_dt(row.get("last_used_at")),
        created_at: parse_dt(row.get("created_at")),
    }
}

fn requirement_from_row(row: &sqlx::sqlite::SqliteRow) -> Requirement {
    let kind_raw: String = row.get("kind");
    let status_raw: String = row.get("status");
    let priority_raw: Option<String> = row.get("priority");
    let source_raw: String = row.get("source");
    let trust_raw: String = row.get("trust_level");
    let ai_decision_raw: Option<String> = row.get("ai_decision");
    let context_raw: String = row.get("context_json");
    let attachments_raw: String = row.get("attachments_json");
    let risk_flags_raw: String = row.get("risk_flags_json");

    Requirement {
        id: row.get("id"),
        project_slug: row.get("project_slug"),
        seq_no: row.get("seq_no"),
        kind: kind_raw.parse().unwrap_or(RequirementKind::Feature),
        title: row.get("title"),
        description: row.get("description"),
        status: status_raw.parse().unwrap_or(RequirementStatus::Open),
        priority: priority_raw.and_then(|s| s.parse::<RequirementPriority>().ok()),
        source: source_raw.parse().unwrap_or(RequirementSource::WebConsole),
        trust_level: trust_raw.parse().unwrap_or(TrustLevel::UntrustedExternal),
        reporter: row.get("reporter"),
        context_json: serde_json::from_str(&context_raw).unwrap_or_else(|_| serde_json::json!({})),
        attachments_json: serde_json::from_str(&attachments_raw)
            .unwrap_or_else(|_| serde_json::json!([])),
        linked_issue_id: row.get("linked_issue_id"),
        backlog_ref: row.get("backlog_ref"),
        ai_decision: ai_decision_raw.and_then(|s| s.parse::<AiDecision>().ok()),
        ai_summary: row.get("ai_summary"),
        resolution_note: row.get("resolution_note"),
        discard_reason: row.get("discard_reason"),
        duplicate_of_id: row.get("duplicate_of_id"),
        risk_flags: serde_json::from_str(&risk_flags_raw).unwrap_or_default(),
        archived_at: parse_opt_dt(row.get("archived_at")),
        created_at: parse_dt(row.get("created_at")),
        updated_at: parse_dt(row.get("updated_at")),
        resolved_at: parse_opt_dt(row.get("resolved_at")),
    }
}

fn event_from_row(row: &sqlx::sqlite::SqliteRow) -> RequirementEvent {
    let actor_raw: String = row.get("actor_type");
    let event_raw: String = row.get("event_type");
    let from_raw: Option<String> = row.get("from_status");
    let to_raw: Option<String> = row.get("to_status");
    RequirementEvent {
        id: row.get("id"),
        requirement_id: row.get("requirement_id"),
        actor_type: actor_raw.parse().unwrap_or(ActorType::Admin),
        actor_id: row.get("actor_id"),
        event_type: event_raw.parse().unwrap_or(RequirementEventType::Commented),
        from_status: from_raw.and_then(|s| s.parse::<RequirementStatus>().ok()),
        to_status: to_raw.and_then(|s| s.parse::<RequirementStatus>().ok()),
        note: row.get("note"),
        created_at: parse_dt(row.get("created_at")),
    }
}

fn build_requirement_where(filter: &RequirementFilter) -> (String, Vec<String>) {
    let mut clauses = vec!["project_slug = ?".to_string()];
    let mut binds = vec![filter.project_slug.clone()];
    if !filter.include_archived {
        clauses.push("archived_at IS NULL".to_string());
    }
    if let Some(status) = filter.status {
        clauses.push("status = ?".to_string());
        binds.push(status.to_string());
    }
    if let Some(kind) = filter.kind {
        clauses.push("kind = ?".to_string());
        binds.push(kind.to_string());
    }
    if let Some(priority) = filter.priority {
        clauses.push("priority = ?".to_string());
        binds.push(priority.to_string());
    }
    if let Some(decision) = filter.ai_decision {
        clauses.push("ai_decision = ?".to_string());
        binds.push(decision.to_string());
    }
    if let Some(trust) = filter.trust_level {
        clauses.push("trust_level = ?".to_string());
        binds.push(trust.to_string());
    }
    (clauses.join(" AND "), binds)
}

#[async_trait]
impl RequirementRepository for SqliteIssueRepository {
    async fn list_workspaces(&self) -> Result<Vec<ProjectWorkspace>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT slug, display_name, repo_url, description, created_at, updated_at
             FROM projects ORDER BY slug ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(workspace_from_row).collect())
    }

    async fn get_workspace(&self, slug: &str) -> Result<ProjectWorkspace, RepositoryError> {
        let row = sqlx::query(
            "SELECT slug, display_name, repo_url, description, created_at, updated_at
             FROM projects WHERE slug = ?",
        )
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| RepositoryError::NotFound(slug.to_string()))?;
        Ok(workspace_from_row(&row))
    }

    async fn create_workspace(
        &self,
        input: CreateWorkspaceInput,
    ) -> Result<ProjectWorkspace, RepositoryError> {
        let slug = validate_project_slug(&input.slug).map_err(RepositoryError::Validation)?;
        let display_name = sanitize_text(input.display_name.trim(), MAX_DISPLAY_NAME_LEN);
        if display_name.is_empty() {
            return Err(RepositoryError::Validation(
                "display_name cannot be empty".to_string(),
            ));
        }
        let repo_url = match input.repo_url {
            Some(ref u) if !u.trim().is_empty() => {
                Some(validate_repo_url(u).map_err(RepositoryError::Validation)?)
            }
            _ => None,
        };
        let description = input
            .description
            .map(|d| sanitize_text(d.trim(), MAX_WORKSPACE_DESC_LEN))
            .filter(|d| !d.is_empty());

        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "INSERT INTO projects (slug, display_name, repo_url, description, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&slug)
        .bind(&display_name)
        .bind(&repo_url)
        .bind(&description)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await;

        match res {
            Ok(_) => self.get_workspace(&slug).await,
            Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => Err(
                RepositoryError::Conflict(format!("workspace already exists: {}", slug)),
            ),
            Err(e) => Err(RepositoryError::Database(e)),
        }
    }

    async fn list_project_tokens(
        &self,
        project_slug: &str,
    ) -> Result<Vec<ProjectTokenRecord>, RepositoryError> {
        let _ = self.get_workspace(project_slug).await?;
        let rows = sqlx::query(
            "SELECT id, project_slug, name, token_prefix, scopes, expires_at, revoked_at, last_used_at, created_at
             FROM project_tokens WHERE project_slug = ? ORDER BY created_at DESC",
        )
        .bind(project_slug)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(token_record_from_row).collect())
    }

    async fn create_project_token(
        &self,
        input: CreateProjectTokenInput,
    ) -> Result<CreatedProjectToken, RepositoryError> {
        let slug =
            validate_project_slug(&input.project_slug).map_err(RepositoryError::Validation)?;
        let _ = self.get_workspace(&slug).await?;

        let name = sanitize_text(input.name.trim(), MAX_TOKEN_NAME_LEN);
        if name.is_empty() {
            return Err(RepositoryError::Validation(
                "token name cannot be empty".to_string(),
            ));
        }
        if input.scopes.is_empty() {
            return Err(RepositoryError::Validation(
                "scopes cannot be empty".to_string(),
            ));
        }

        let (plaintext, prefix, hash) = generate_project_token();
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let expires_str = input.expires_at.map(|dt| dt.to_rfc3339());
        let scopes_str = serialize_scopes(&input.scopes);

        sqlx::query(
            "INSERT INTO project_tokens
             (id, project_slug, name, token_prefix, token_hash, scopes, expires_at, revoked_at, last_used_at, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)",
        )
        .bind(&id)
        .bind(&slug)
        .bind(&name)
        .bind(&prefix)
        .bind(&hash)
        .bind(&scopes_str)
        .bind(&expires_str)
        .bind(&now_str)
        .execute(&self.pool)
        .await?;

        let row = sqlx::query(
            "SELECT id, project_slug, name, token_prefix, scopes, expires_at, revoked_at, last_used_at, created_at
             FROM project_tokens WHERE id = ?",
        )
        .bind(&id)
        .fetch_one(&self.pool)
        .await?;

        Ok(CreatedProjectToken {
            record: token_record_from_row(&row),
            token: plaintext,
        })
    }

    async fn revoke_project_token(
        &self,
        project_slug: &str,
        token_id: &str,
    ) -> Result<ProjectTokenRecord, RepositoryError> {
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query(
            "UPDATE project_tokens SET revoked_at = COALESCE(revoked_at, ?)
             WHERE id = ? AND project_slug = ?",
        )
        .bind(&now)
        .bind(token_id)
        .bind(project_slug)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(RepositoryError::NotFound(token_id.to_string()));
        }
        let row = sqlx::query(
            "SELECT id, project_slug, name, token_prefix, scopes, expires_at, revoked_at, last_used_at, created_at
             FROM project_tokens WHERE id = ? AND project_slug = ?",
        )
        .bind(token_id)
        .bind(project_slug)
        .fetch_one(&self.pool)
        .await?;
        Ok(token_record_from_row(&row))
    }

    async fn find_token_by_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<TokenAuthRecord>, RepositoryError> {
        let row = sqlx::query(
            "SELECT id, project_slug, token_hash, scopes, expires_at, revoked_at, last_used_at
             FROM project_tokens WHERE token_hash = ?",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };
        let scopes_raw: String = r.get("scopes");
        let raw_expires: Option<String> = r.get("expires_at");
        let raw_revoked: Option<String> = r.get("revoked_at");
        // Fail closed if non-NULL expires_at or revoked_at cannot be parsed as RFC3339
        let expires_at = match raw_expires {
            None => None,
            Some(ref raw) => match DateTime::parse_from_rfc3339(raw) {
                Ok(dt) => Some(dt.with_timezone(&Utc)),
                Err(_) => return Ok(None),
            },
        };
        let revoked_at = match raw_revoked {
            None => None,
            Some(ref raw) => match DateTime::parse_from_rfc3339(raw) {
                Ok(dt) => Some(dt.with_timezone(&Utc)),
                Err(_) => return Ok(None),
            },
        };
        Ok(Some(TokenAuthRecord {
            id: r.get("id"),
            project_slug: r.get("project_slug"),
            token_hash: r.get("token_hash"),
            scopes: parse_scopes(&scopes_raw),
            expires_at,
            revoked_at,
            last_used_at: parse_opt_dt(r.get("last_used_at")),
        }))
    }

    async fn touch_token_last_used(
        &self,
        token_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE project_tokens SET last_used_at = ? WHERE id = ?")
            .bind(now.to_rfc3339())
            .bind(token_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_requirements(
        &self,
        filter: RequirementFilter,
    ) -> Result<Vec<Requirement>, RepositoryError> {
        let (where_sql, binds) = build_requirement_where(&filter);
        let limit = filter.limit.unwrap_or(50).clamp(1, 200);
        let offset = filter.offset.unwrap_or(0).max(0);
        let sql = format!(
            "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE {where_sql}
             ORDER BY created_at DESC, seq_no DESC LIMIT ? OFFSET ?"
        );
        let mut q = sqlx::query(&sql);
        for b in &binds {
            q = q.bind(b);
        }
        q = q.bind(limit).bind(offset);
        let rows = q.fetch_all(&self.pool).await?;
        Ok(rows.iter().map(requirement_from_row).collect())
    }

    async fn count_requirements(&self, filter: RequirementFilter) -> Result<i64, RepositoryError> {
        let (where_sql, binds) = build_requirement_where(&filter);
        let sql = format!("SELECT COUNT(*) AS cnt FROM requirements WHERE {where_sql}");
        let mut q = sqlx::query(&sql);
        for b in &binds {
            q = q.bind(b);
        }
        let row = q.fetch_one(&self.pool).await?;
        Ok(row.get("cnt"))
    }

    async fn get_requirement(
        &self,
        project_slug: &str,
        id: &str,
    ) -> Result<RequirementDetail, RepositoryError> {
        let row = sqlx::query(&format!(
            "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
        ))
        .bind(id)
        .bind(project_slug)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| RepositoryError::NotFound(id.to_string()))?;
        let requirement = requirement_from_row(&row);

        let event_rows = sqlx::query(
            "SELECT id, requirement_id, actor_type, actor_id, event_type, from_status, to_status, note, created_at
             FROM requirement_events WHERE requirement_id = ? ORDER BY created_at ASC, id ASC",
        )
        .bind(&requirement.id)
        .fetch_all(&self.pool)
        .await?;
        let events = event_rows.iter().map(event_from_row).collect();
        Ok(RequirementDetail {
            requirement,
            events,
        })
    }

    async fn create_requirement(
        &self,
        input: CreateRequirementInput,
    ) -> Result<Requirement, RepositoryError> {
        let slug =
            validate_project_slug(&input.project_slug).map_err(RepositoryError::Validation)?;
        let title = sanitize_text(input.title.trim(), MAX_TITLE_LEN);
        if title.is_empty() {
            return Err(RepositoryError::Validation(
                "title cannot be empty".to_string(),
            ));
        }
        let description = sanitize_text(input.description.trim(), MAX_TEXT_LEN);
        let reporter = input
            .reporter
            .map(|r| sanitize_text(r.trim(), MAX_REPORTER_LEN))
            .filter(|r| !r.is_empty());
        let actor_id = input
            .actor_id
            .map(|a| sanitize_text(a.trim(), MAX_ACTOR_ID_LEN))
            .filter(|a| !a.is_empty());
        let context = sanitize_json_value(&input.context_json, MAX_CONTEXT_JSON_BYTES)
            .map_err(RepositoryError::Validation)?;
        let attachments = sanitize_json_value(&input.attachments_json, MAX_ATTACHMENTS_JSON_BYTES)
            .map_err(RepositoryError::Validation)?;
        let context_str = serde_json::to_string(&context).unwrap_or_else(|_| "{}".to_string());
        let attachments_str =
            serde_json::to_string(&attachments).unwrap_or_else(|_| "[]".to_string());
        let risk_flags = detect_risk_flags(&[
            &title,
            &description,
            reporter.as_deref().unwrap_or(""),
            &context_str,
        ]);
        let risk_flags_str =
            serde_json::to_string(&risk_flags).unwrap_or_else(|_| "[]".to_string());

        let mut attempt = 0usize;
        loop {
            let res: Result<Requirement, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let exists = sqlx::query("SELECT 1 FROM projects WHERE slug = ?")
                    .bind(&slug)
                    .fetch_optional(&mut *tx)
                    .await?;
                if exists.is_none() {
                    return Err(RepositoryError::NotFound(slug.clone()));
                }

                if let Some(ref issue_id) = input.linked_issue_id {
                    let issue_row = sqlx::query("SELECT project FROM issues WHERE id = ?")
                        .bind(issue_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                    match issue_row {
                        None => {
                            return Err(RepositoryError::Validation(
                                "linked_issue_id does not exist".to_string(),
                            ))
                        }
                        Some(r) => {
                            let issue_project: Option<String> = r.get("project");
                            if issue_project.as_deref() != Some(slug.as_str()) {
                                return Err(RepositoryError::Validation(
                                    "linked_issue_id belongs to a different project".to_string(),
                                ));
                            }
                        }
                    }
                }

                let seq_row = sqlx::query(
                    "SELECT COALESCE(MAX(seq_no), 0) + 1 AS next_seq FROM requirements WHERE project_slug = ?",
                )
                .bind(&slug)
                .fetch_one(&mut *tx)
                .await?;
                let seq_no: i64 = seq_row.get("next_seq");

                let id = Uuid::new_v4().to_string();
                let now = Utc::now().to_rfc3339();
                let priority_str = input.priority.map(|p| p.to_string());

                sqlx::query(
                    "INSERT INTO requirements
                     (id, project_slug, seq_no, kind, title, description, status, priority, source,
                      trust_level, reporter, context_json, attachments_json, linked_issue_id,
                      backlog_ref, ai_decision, ai_summary, resolution_note, discard_reason,
                      duplicate_of_id, risk_flags_json, archived_at, created_at, updated_at, resolved_at)
                     VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, ?, NULL, ?, ?, NULL)",
                )
                .bind(&id)
                .bind(&slug)
                .bind(seq_no)
                .bind(input.kind.to_string())
                .bind(&title)
                .bind(&description)
                .bind(&priority_str)
                .bind(input.source.to_string())
                .bind(input.trust_level.to_string())
                .bind(&reporter)
                .bind(&context_str)
                .bind(&attachments_str)
                .bind(&input.linked_issue_id)
                .bind(&risk_flags_str)
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "INSERT INTO requirement_events
                     (id, requirement_id, actor_type, actor_id, event_type, from_status, to_status, note, created_at)
                     VALUES (?, ?, ?, ?, 'created', NULL, 'open', NULL, ?)",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(&id)
                .bind(input.actor_type.to_string())
                .bind(&actor_id)
                .bind(&now)
                .execute(&mut *tx)
                .await?;

                let row = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ?"
                ))
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;

                tx.commit().await?;
                Ok(requirement_from_row(&row))
            }
            .await;

            match res {
                Ok(req) => return Ok(req),
                Err(err) => {
                    if let Some(delay) = sqlite_busy_retry_delay(&err, attempt) {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    async fn update_requirement(
        &self,
        project_slug: &str,
        id: &str,
        input: UpdateRequirementInput,
    ) -> Result<Requirement, RepositoryError> {
        let mut attempt = 0usize;
        loop {
            let res: Result<Requirement, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(id.to_string()))?;
                let current = requirement_from_row(&row);

                let next_status = input.status.unwrap_or(current.status);
                if !current.status.can_transition_to(next_status) {
                    return Err(RepositoryError::InvalidTransition {
                        from: current.status.to_string(),
                        to: next_status.to_string(),
                    });
                }

                let next_priority = input.priority.unwrap_or(current.priority);
                let mut next_ai_decision = input.ai_decision.unwrap_or(current.ai_decision);
                let mut next_ai_summary = match &input.ai_summary {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), MAX_TEXT_LEN);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => current.ai_summary.clone(),
                };
                let next_backlog_ref = match &input.backlog_ref {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), MAX_BACKLOG_REF_LEN);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => current.backlog_ref.clone(),
                };
                let mut next_resolution_note = match &input.resolution_note {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), MAX_TEXT_LEN);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => current.resolution_note.clone(),
                };
                let mut next_discard_reason = match &input.discard_reason {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), MAX_TEXT_LEN);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => current.discard_reason.clone(),
                };
                let mut next_duplicate_of_id = match &input.duplicate_of_id {
                    Some(Some(s)) => {
                        let cleaned = s.trim().to_string();
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => current.duplicate_of_id.clone(),
                };

                let now = Utc::now();
                let mut next_resolved_at = current.resolved_at;

                // Reopen hygiene: clear terminal metadata & stale AI triage when transitioning terminal -> open
                if current.status.is_terminal() && next_status == RequirementStatus::Open {
                    next_resolved_at = None;
                    next_discard_reason = None;
                    next_duplicate_of_id = None;
                    next_resolution_note = None;
                    next_ai_decision = None;
                    next_ai_summary = None;
                }

                if next_status == RequirementStatus::Rejected
                    && next_discard_reason
                        .as_deref()
                        .map(|s| s.trim().is_empty())
                        .unwrap_or(true)
                {
                    return Err(RepositoryError::Validation(
                        "discard_reason is required when rejecting a requirement".to_string(),
                    ));
                }

                if next_status != RequirementStatus::Duplicate && next_duplicate_of_id.is_some() {
                    return Err(RepositoryError::Validation(
                        "duplicate_of_id is only allowed when status is duplicate".to_string(),
                    ));
                }

                if next_status == RequirementStatus::Duplicate {
                    let dup_id = next_duplicate_of_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            RepositoryError::Validation(
                                "duplicate_of_id is required when marking duplicate".to_string(),
                            )
                        })?;
                    if dup_id == current.id {
                        return Err(RepositoryError::Validation(
                            "requirement cannot be duplicate of itself".to_string(),
                        ));
                    }
                    let mut cursor = dup_id.to_string();
                    for hop in 0..16 {
                        let target_row = sqlx::query(
                            "SELECT duplicate_of_id FROM requirements WHERE id = ? AND project_slug = ?",
                        )
                        .bind(&cursor)
                        .bind(project_slug)
                        .fetch_optional(&mut *tx)
                        .await?;
                        match target_row {
                            None => {
                                if hop == 0 {
                                    return Err(RepositoryError::Validation(
                                        "duplicate_of_id must exist in the same project".to_string(),
                                    ));
                                }
                                break;
                            }
                            Some(r) => {
                                let target_dup: Option<String> = r.get("duplicate_of_id");
                                match target_dup {
                                    Some(next_id) if next_id == current.id => {
                                        return Err(RepositoryError::Validation(
                                            "duplicate_of_id creates a cycle".to_string(),
                                        ));
                                    }
                                    Some(next_id) => {
                                        if hop == 15 {
                                            return Err(RepositoryError::Validation(
                                                "duplicate_of_id chain exceeds maximum depth".to_string(),
                                            ));
                                        }
                                        cursor = next_id;
                                    }
                                    None => break,
                                }
                            }
                        }
                    }
                }

                if next_status == RequirementStatus::Resolved
                    && current.status != RequirementStatus::Resolved
                {
                    next_resolved_at = Some(now);
                }

                let next_archived_at = match input.archived {
                    Some(true) => Some(current.archived_at.unwrap_or(now)),
                    Some(false) => None,
                    None => current.archived_at,
                };

                let now_str = now.to_rfc3339();
                sqlx::query(
                    "UPDATE requirements
                     SET status = ?, priority = ?, ai_decision = ?, ai_summary = ?, backlog_ref = ?,
                         resolution_note = ?, discard_reason = ?, duplicate_of_id = ?,
                         archived_at = ?, updated_at = ?, resolved_at = ?
                     WHERE id = ? AND project_slug = ?",
                )
                .bind(next_status.to_string())
                .bind(next_priority.map(|p| p.to_string()))
                .bind(next_ai_decision.map(|d| d.to_string()))
                .bind(&next_ai_summary)
                .bind(&next_backlog_ref)
                .bind(&next_resolution_note)
                .bind(&next_discard_reason)
                .bind(&next_duplicate_of_id)
                .bind(next_archived_at.map(|dt| dt.to_rfc3339()))
                .bind(&now_str)
                .bind(next_resolved_at.map(|dt| dt.to_rfc3339()))
                .bind(id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let status_changed = next_status != current.status;
                let triaged = input.ai_decision.is_some() || input.ai_summary.is_some();
                let cleaned_note = input
                    .note
                    .as_deref()
                    .map(|n| sanitize_text(n.trim(), MAX_TEXT_LEN))
                    .filter(|n| !n.is_empty());

                if status_changed || triaged || cleaned_note.is_some() {
                    let event_type = if status_changed {
                        RequirementEventType::StatusChanged
                    } else if triaged {
                        RequirementEventType::Triaged
                    } else {
                        RequirementEventType::Commented
                    };
                    let actor_type = input.actor_type.unwrap_or(ActorType::Admin);
                    let actor_id = input
                        .actor_id
                        .as_deref()
                        .map(|a| sanitize_text(a.trim(), MAX_ACTOR_ID_LEN))
                        .filter(|a| !a.is_empty());
                    sqlx::query(
                        "INSERT INTO requirement_events
                         (id, requirement_id, actor_type, actor_id, event_type, from_status, to_status, note, created_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(Uuid::new_v4().to_string())
                    .bind(id)
                    .bind(actor_type.to_string())
                    .bind(&actor_id)
                    .bind(event_type.to_string())
                    .bind(if status_changed {
                        Some(current.status.to_string())
                    } else {
                        None
                    })
                    .bind(if status_changed {
                        Some(next_status.to_string())
                    } else {
                        None
                    })
                    .bind(&cleaned_note)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                }

                let updated = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;

                tx.commit().await?;
                Ok(requirement_from_row(&updated))
            }
            .await;

            match res {
                Ok(req) => return Ok(req),
                Err(err) => {
                    if let Some(delay) = sqlite_busy_retry_delay(&err, attempt) {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    async fn add_requirement_event(
        &self,
        project_slug: &str,
        requirement_id: &str,
        input: CreateRequirementEventInput,
    ) -> Result<RequirementEvent, RepositoryError> {
        let note = sanitize_text(input.note.trim(), MAX_TEXT_LEN);
        if note.is_empty() {
            return Err(RepositoryError::Validation(
                "note cannot be empty".to_string(),
            ));
        }
        let exists = sqlx::query("SELECT 1 FROM requirements WHERE id = ? AND project_slug = ?")
            .bind(requirement_id)
            .bind(project_slug)
            .fetch_optional(&self.pool)
            .await?;
        if exists.is_none() {
            return Err(RepositoryError::NotFound(requirement_id.to_string()));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let actor_id = input
            .actor_id
            .map(|a| sanitize_text(a.trim(), MAX_ACTOR_ID_LEN))
            .filter(|a| !a.is_empty());

        sqlx::query(
            "INSERT INTO requirement_events
             (id, requirement_id, actor_type, actor_id, event_type, from_status, to_status, note, created_at)
             VALUES (?, ?, ?, ?, 'commented', NULL, NULL, ?, ?)",
        )
        .bind(&id)
        .bind(requirement_id)
        .bind(input.actor_type.to_string())
        .bind(&actor_id)
        .bind(&note)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let row = sqlx::query(
            "SELECT id, requirement_id, actor_type, actor_id, event_type, from_status, to_status, note, created_at
             FROM requirement_events WHERE id = ?",
        )
        .bind(&id)
        .fetch_one(&self.pool)
        .await?;
        Ok(event_from_row(&row))
    }

    async fn promote_issue_to_requirement(
        &self,
        issue_id: &str,
        input: PromoteIssueInput,
    ) -> Result<Requirement, RepositoryError> {
        let issue = self.issue_by_id(issue_id).await?;
        let raw_slug = input
            .project_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                issue
                    .project
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .ok_or_else(|| {
                RepositoryError::Validation(
                    "project_slug is required because issue has no project".to_string(),
                )
            })?;
        let slug = validate_project_slug(raw_slug).map_err(RepositoryError::Validation)?;

        // Idempotently ensure project workspace exists for post-migration ingested projects
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT OR IGNORE INTO projects (slug, display_name, created_at, updated_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(&slug)
        .bind(&slug)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&issue.title)
            .to_string();
        let description = input.description.unwrap_or_else(|| {
            format!(
                "Promoted from PonySentry issue {} (env: {}, level: {}, count: {}).",
                issue.id, issue.environment, issue.level, issue.count
            )
        });
        let linked_issue_id = if issue.project.as_deref() == Some(slug.as_str()) {
            Some(issue.id.clone())
        } else {
            None
        };

        self.create_requirement(CreateRequirementInput {
            project_slug: slug,
            kind: RequirementKind::Bug,
            title,
            description,
            priority: input.priority,
            source: RequirementSource::IssueEscalation,
            trust_level: TrustLevel::TrustedInternal,
            reporter: input.actor_id.clone(),
            context_json: serde_json::json!({
                "promoted_from_issue_id": issue.id,
                "environment": issue.environment,
                "level": issue.level,
                "count": issue.count,
            }),
            attachments_json: serde_json::json!([]),
            linked_issue_id,
            actor_type: ActorType::Admin,
            actor_id: input.actor_id,
        })
        .await
    }
}
