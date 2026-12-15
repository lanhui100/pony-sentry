use crate::{
    agent_work::{
        clamp_lease_secs, format_sqlite_utc, generate_device_code, generate_user_code,
        is_requirement_approval_gated, normalize_user_code, validate_idempotency_key,
        validate_ttl_days, AgentPatchIssueInput, ApproveDeviceAuthInput, ApprovedDeviceAuthResult,
        ConsumeDeviceAuthOutcome, CreateDeviceAuthInput, CreateRequirementOutcome,
        CreatedDeviceAuth, DeviceAuthRequest, DeviceAuthStatus, LeaseClaimInput,
        LeaseHeartbeatInput, LeaseReleaseInput, WorkQueueQuery, DEVICE_AUTH_MAX_PENDING_GLOBAL,
        DEVICE_AUTH_MAX_PENDING_PER_IP, DEVICE_AUTH_TTL_SECS,
    },
    models::{Event, Issue, IssueEventsCursor, IssueEventsOrder, IssueStatus},
    repository::{AgentWorkRepository, IssueGovernanceRepository, RepositoryError},
    requirements::{
        detect_risk_flags, generate_project_token, parse_scopes, sanitize_json_value,
        sanitize_text, serialize_scopes, validate_project_slug, CreateRequirementInput,
        Requirement, RequirementStatus, TokenScope, MAX_ACTOR_ID_LEN, MAX_ATTACHMENTS_JSON_BYTES,
        MAX_CONTEXT_JSON_BYTES, MAX_REPORTER_LEN, MAX_TEXT_LEN, MAX_TITLE_LEN,
    },
    sqlite_repository::{
        issue_from_row, sqlite_busy_retry_delay, SqliteIssueRepository, ISSUE_COLUMNS,
    },
    sqlite_requirements::{requirement_from_row, REQUIREMENT_COLUMNS},
};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use sqlx::{Row, Sqlite};
use uuid::Uuid;

const DEVICE_AUTH_COLUMNS: &str = "id, device_code_hash, user_code, project_slug, agent_name, \
     requested_scopes, approved_scopes, ttl_days, status, issued_token_id, requester_ip, \
     created_at, expires_at, decided_at, consumed_at";

fn parse_dt(raw: String) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

fn parse_opt_dt(raw: Option<String>) -> Option<DateTime<Utc>> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn device_auth_from_row(row: &sqlx::sqlite::SqliteRow) -> DeviceAuthRequest {
    let req_scopes_raw: String = row.get("requested_scopes");
    let app_scopes_raw: Option<String> = row.get("approved_scopes");
    let status_raw: String = row.get("status");
    DeviceAuthRequest {
        id: row.get("id"),
        device_code_hash: row.get("device_code_hash"),
        user_code: row.get("user_code"),
        project_slug: row.get("project_slug"),
        agent_name: row.get("agent_name"),
        requested_scopes: parse_scopes(&req_scopes_raw),
        approved_scopes: app_scopes_raw.map(|s| parse_scopes(&s)),
        ttl_days: row.get("ttl_days"),
        status: status_raw.parse().unwrap_or(DeviceAuthStatus::Expired),
        issued_token_id: row.get("issued_token_id"),
        requester_ip: row.get("requester_ip"),
        created_at: parse_dt(row.get("created_at")),
        expires_at: parse_dt(row.get("expires_at")),
        decided_at: parse_opt_dt(row.get("decided_at")),
        consumed_at: parse_opt_dt(row.get("consumed_at")),
    }
}

#[async_trait]
impl AgentWorkRepository for SqliteIssueRepository {
    async fn create_device_auth_request(
        &self,
        input: CreateDeviceAuthInput,
    ) -> Result<CreatedDeviceAuth, RepositoryError> {
        let (slug, agent_name, ttl_days) = input.validate().map_err(RepositoryError::Validation)?;
        let requested_scopes_str = serialize_scopes(&input.requested_scopes);
        let now_str = format_sqlite_utc(input.now);
        let expires_at_str = format_sqlite_utc(input.now + Duration::seconds(DEVICE_AUTH_TTL_SECS));

        let mut attempt = 0usize;
        loop {
            let res: Result<CreatedDeviceAuth, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                sqlx::query(
                    "UPDATE agent_device_auth_requests
                     SET status = 'expired'
                     WHERE status = 'pending' AND expires_at <= ?",
                )
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;

                if let Some(ref ip) = input.requester_ip {
                    let ip_row = sqlx::query(
                        "SELECT COUNT(*) AS cnt FROM agent_device_auth_requests
                         WHERE status = 'pending' AND expires_at > ? AND requester_ip = ?",
                    )
                    .bind(&now_str)
                    .bind(ip)
                    .fetch_one(&mut *tx)
                    .await?;
                    let ip_cnt: i64 = ip_row.get("cnt");
                    if ip_cnt >= DEVICE_AUTH_MAX_PENDING_PER_IP {
                        return Err(RepositoryError::TooManyRequests(
                            "too many pending device authorization requests from this IP"
                                .to_string(),
                        ));
                    }
                }

                let global_row = sqlx::query(
                    "SELECT COUNT(*) AS cnt FROM agent_device_auth_requests
                     WHERE status = 'pending' AND expires_at > ?",
                )
                .bind(&now_str)
                .fetch_one(&mut *tx)
                .await?;
                let global_cnt: i64 = global_row.get("cnt");
                if global_cnt >= DEVICE_AUTH_MAX_PENDING_GLOBAL {
                    return Err(RepositoryError::TooManyRequests(
                        "too many pending device authorization requests globally".to_string(),
                    ));
                }

                let id = Uuid::new_v4().to_string();
                let (device_code, device_code_hash) = generate_device_code();
                let mut user_code = generate_user_code();
                for _ in 0..5 {
                    let exists =
                        sqlx::query("SELECT 1 FROM agent_device_auth_requests WHERE user_code = ?")
                            .bind(&user_code)
                            .fetch_optional(&mut *tx)
                            .await?;
                    if exists.is_none() {
                        break;
                    }
                    user_code = generate_user_code();
                }

                sqlx::query(
                    "INSERT INTO agent_device_auth_requests
                     (id, device_code_hash, user_code, project_slug, agent_name, requested_scopes,
                      approved_scopes, ttl_days, status, issued_token_id, requester_ip,
                      created_at, expires_at, decided_at, consumed_at)
                     VALUES (?, ?, ?, ?, ?, ?, NULL, ?, 'pending', NULL, ?, ?, ?, NULL, NULL)",
                )
                .bind(&id)
                .bind(&device_code_hash)
                .bind(&user_code)
                .bind(&slug)
                .bind(&agent_name)
                .bind(&requested_scopes_str)
                .bind(ttl_days)
                .bind(&input.requester_ip)
                .bind(&now_str)
                .bind(&expires_at_str)
                .execute(&mut *tx)
                .await?;

                let row = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE id = ?"
                ))
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;

                tx.commit().await?;
                Ok(CreatedDeviceAuth {
                    request: device_auth_from_row(&row),
                    device_code,
                })
            }
            .await;

            match res {
                Ok(created) => return Ok(created),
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

    async fn find_device_auth_by_hash(
        &self,
        device_code_hash: &str,
    ) -> Result<Option<DeviceAuthRequest>, RepositoryError> {
        let row = sqlx::query(&format!(
            "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE device_code_hash = ?"
        ))
        .bind(device_code_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(device_auth_from_row))
    }

    async fn get_device_auth_by_user_code(
        &self,
        user_code: &str,
    ) -> Result<DeviceAuthRequest, RepositoryError> {
        let normalized = normalize_user_code(user_code).map_err(RepositoryError::Validation)?;
        let row = sqlx::query(&format!(
            "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE user_code = ?"
        ))
        .bind(&normalized)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| RepositoryError::NotFound(normalized))?;
        Ok(device_auth_from_row(&row))
    }

    async fn list_pending_device_auth_requests(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<DeviceAuthRequest>, RepositoryError> {
        let now_str = format_sqlite_utc(now);
        let rows = sqlx::query(&format!(
            "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests
             WHERE status = 'pending' AND expires_at > ?
             ORDER BY created_at DESC"
        ))
        .bind(&now_str)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(device_auth_from_row).collect())
    }

    async fn approve_device_auth_request(
        &self,
        input: ApproveDeviceAuthInput,
    ) -> Result<ApprovedDeviceAuthResult, RepositoryError> {
        let normalized =
            normalize_user_code(&input.user_code).map_err(RepositoryError::Validation)?;
        let now_str = format_sqlite_utc(input.now);

        let mut attempt = 0usize;
        loop {
            let res: Result<ApprovedDeviceAuthResult, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE user_code = ?"
                ))
                .bind(&normalized)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(normalized.clone()))?;
                let req = device_auth_from_row(&row);

                if req.status != DeviceAuthStatus::Pending {
                    return Err(RepositoryError::Conflict(format!(
                        "device auth request is already {}",
                        req.status
                    )));
                }
                if req.expires_at <= input.now {
                    sqlx::query(
                        "UPDATE agent_device_auth_requests SET status = 'expired' WHERE id = ?",
                    )
                    .bind(&req.id)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    return Err(RepositoryError::Validation(
                        "device auth request has expired".to_string(),
                    ));
                }

                let approved_scopes: Vec<TokenScope> = match &input.approved_scopes {
                    Some(s) => s.clone(),
                    None => req.requested_scopes.clone(),
                };
                if approved_scopes.is_empty() {
                    return Err(RepositoryError::Validation(
                        "approved_scopes cannot be empty".to_string(),
                    ));
                }
                for scope in &approved_scopes {
                    if !req.requested_scopes.contains(scope) {
                        return Err(RepositoryError::Validation(format!(
                            "approved scope '{}' was not requested",
                            scope
                        )));
                    }
                }

                let ttl_days =
                    validate_ttl_days(input.ttl_days.or(req.ttl_days))
                        .map_err(RepositoryError::Validation)?;

                let ws_exists = sqlx::query("SELECT 1 FROM projects WHERE slug = ?")
                    .bind(&req.project_slug)
                    .fetch_optional(&mut *tx)
                    .await?;
                if ws_exists.is_none() {
                    if input.create_workspace_if_missing {
                        sqlx::query(
                            "INSERT OR IGNORE INTO projects (slug, display_name, created_at, updated_at)
                             VALUES (?, ?, ?, ?)",
                        )
                        .bind(&req.project_slug)
                        .bind(&req.project_slug)
                        .bind(&now_str)
                        .bind(&now_str)
                        .execute(&mut *tx)
                        .await?;
                    } else {
                        return Err(RepositoryError::Validation(format!(
                            "workspace '{}' does not exist",
                            req.project_slug
                        )));
                    }
                }

                let token_id = Uuid::new_v4().to_string();
                let (plaintext_token, token_prefix, token_hash) = generate_project_token();
                let scopes_str = serialize_scopes(&approved_scopes);
                let token_expires_at = Some(input.now + Duration::days(ttl_days));
                let token_expires_str = token_expires_at.map(format_sqlite_utc);
                let token_name =
                    sanitize_text(&format!("device:{}", req.agent_name), 120);

                sqlx::query(
                    "INSERT INTO project_tokens
                     (id, project_slug, name, token_prefix, token_hash, scopes, expires_at, revoked_at, last_used_at, created_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)",
                )
                .bind(&token_id)
                .bind(&req.project_slug)
                .bind(&token_name)
                .bind(&token_prefix)
                .bind(&token_hash)
                .bind(&scopes_str)
                .bind(&token_expires_str)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "UPDATE agent_device_auth_requests
                     SET status = 'approved', approved_scopes = ?, ttl_days = ?,
                         issued_token_id = ?, decided_at = ?
                     WHERE id = ? AND status = 'pending'",
                )
                .bind(&scopes_str)
                .bind(ttl_days)
                .bind(&token_id)
                .bind(&now_str)
                .bind(&req.id)
                .execute(&mut *tx)
                .await?;

                let updated_row = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE id = ?"
                ))
                .bind(&req.id)
                .fetch_one(&mut *tx)
                .await?;

                tx.commit().await?;
                Ok(ApprovedDeviceAuthResult {
                    request: device_auth_from_row(&updated_row),
                    plaintext_token,
                    token_expires_at,
                })
            }
            .await;

            match res {
                Ok(r) => return Ok(r),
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

    async fn deny_device_auth_request(
        &self,
        user_code: &str,
        now: DateTime<Utc>,
    ) -> Result<DeviceAuthRequest, RepositoryError> {
        let normalized = normalize_user_code(user_code).map_err(RepositoryError::Validation)?;
        let now_str = format_sqlite_utc(now);

        let mut attempt = 0usize;
        loop {
            let res: Result<DeviceAuthRequest, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE user_code = ?"
                ))
                .bind(&normalized)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(normalized.clone()))?;
                let req = device_auth_from_row(&row);
                if req.status != DeviceAuthStatus::Pending {
                    return Err(RepositoryError::Conflict(format!(
                        "device auth request is already {}",
                        req.status
                    )));
                }

                sqlx::query(
                    "UPDATE agent_device_auth_requests
                     SET status = 'denied', decided_at = ?
                     WHERE id = ? AND status = 'pending'",
                )
                .bind(&now_str)
                .bind(&req.id)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE id = ?"
                ))
                .bind(&req.id)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(device_auth_from_row(&updated))
            }
            .await;

            match res {
                Ok(r) => return Ok(r),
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

    async fn consume_device_auth_request(
        &self,
        device_code_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<ConsumeDeviceAuthOutcome, RepositoryError> {
        let now_str = format_sqlite_utc(now);
        let mut attempt = 0usize;
        loop {
            let res: Result<ConsumeDeviceAuthOutcome, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE device_code_hash = ?"
                ))
                .bind(device_code_hash)
                .fetch_optional(&mut *tx)
                .await?;

                let Some(row) = row else {
                    return Ok(ConsumeDeviceAuthOutcome::Expired);
                };
                let req = device_auth_from_row(&row);
                match req.status {
                    DeviceAuthStatus::Pending => {
                        if req.expires_at <= now {
                            sqlx::query(
                                "UPDATE agent_device_auth_requests SET status = 'expired' WHERE id = ?",
                            )
                            .bind(&req.id)
                            .execute(&mut *tx)
                            .await?;
                            tx.commit().await?;
                            Ok(ConsumeDeviceAuthOutcome::Expired)
                        } else {
                            Ok(ConsumeDeviceAuthOutcome::Pending)
                        }
                    }
                    DeviceAuthStatus::Denied => Ok(ConsumeDeviceAuthOutcome::Denied),
                    DeviceAuthStatus::Expired => Ok(ConsumeDeviceAuthOutcome::Expired),
                    DeviceAuthStatus::Consumed => Ok(ConsumeDeviceAuthOutcome::AlreadyConsumed),
                    DeviceAuthStatus::Approved => {
                        let affected = sqlx::query(
                            "UPDATE agent_device_auth_requests
                             SET status = 'consumed', consumed_at = ?
                             WHERE id = ? AND status = 'approved'",
                        )
                        .bind(&now_str)
                        .bind(&req.id)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected();
                        if affected == 0 {
                            return Ok(ConsumeDeviceAuthOutcome::AlreadyConsumed);
                        }
                        let updated = sqlx::query(&format!(
                            "SELECT {DEVICE_AUTH_COLUMNS} FROM agent_device_auth_requests WHERE id = ?"
                        ))
                        .bind(&req.id)
                        .fetch_one(&mut *tx)
                        .await?;
                        tx.commit().await?;
                        Ok(ConsumeDeviceAuthOutcome::Consumed(Box::new(device_auth_from_row(
                            &updated,
                        ))))
                    }
                }
            }
            .await;

            match res {
                Ok(o) => return Ok(o),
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

    async fn get_project_issue(
        &self,
        project_slug: &str,
        issue_id: &str,
    ) -> Result<Issue, RepositoryError> {
        let row = sqlx::query(&format!(
            "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
        ))
        .bind(issue_id)
        .bind(project_slug)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| RepositoryError::NotFound(issue_id.to_string()))?;
        Ok(issue_from_row(&row))
    }

    async fn list_project_issue_events_page(
        &self,
        project_slug: &str,
        issue_id: &str,
        limit: i64,
        cursor: Option<IssueEventsCursor>,
        order: IssueEventsOrder,
    ) -> Result<(Vec<Event>, i64), RepositoryError> {
        let exists = sqlx::query("SELECT 1 FROM issues WHERE id = ? AND project = ?")
            .bind(issue_id)
            .bind(project_slug)
            .fetch_optional(&self.pool)
            .await?;
        if exists.is_none() {
            return Err(RepositoryError::NotFound(issue_id.to_string()));
        }
        let events = self
            .list_issue_events_page(issue_id, limit, cursor, order)
            .await?;
        let total = self.count_events_for_issue(issue_id).await?;
        Ok((events, total))
    }

    async fn claim_issue(
        &self,
        project_slug: &str,
        issue_id: &str,
        input: LeaseClaimInput,
    ) -> Result<Issue, RepositoryError> {
        let lease_secs = clamp_lease_secs(Some(input.lease_secs));
        let now_str = format_sqlite_utc(input.now);
        let exp_str = format_sqlite_utc(input.now + Duration::seconds(lease_secs));

        let mut attempt = 0usize;
        loop {
            let res: Result<Issue, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(issue_id.to_string()))?;
                let issue = issue_from_row(&row);

                if issue.archived_at.is_some() {
                    return Err(RepositoryError::Validation(
                        "cannot claim an archived issue".to_string(),
                    ));
                }

                let lease_active = issue
                    .lease_expires_at
                    .map(|exp| exp > input.now)
                    .unwrap_or(false);
                if lease_active {
                    if let Some(ref holder) = issue.claimed_by {
                        if holder != &input.actor_id {
                            return Err(RepositoryError::Conflict(format!(
                                "already_claimed|{}",
                                issue.lease_expires_at.unwrap().to_rfc3339()
                            )));
                        }
                    }
                }

                let claimable = matches!(
                    issue.status,
                    IssueStatus::Unresolved | IssueStatus::Regression
                ) || (issue.status == IssueStatus::InProgress
                    && (!lease_active || issue.claimed_by.as_deref() == Some(input.actor_id.as_str())));

                if !claimable {
                    return Err(RepositoryError::Validation(format!(
                        "issue in status '{}' cannot be claimed",
                        issue.status
                    )));
                }

                sqlx::query(
                    "UPDATE issues
                     SET status = 'in_progress', claimed_by = ?, claimed_at = ?, lease_expires_at = ?
                     WHERE id = ? AND project = ?",
                )
                .bind(&input.actor_id)
                .bind(&now_str)
                .bind(&exp_str)
                .bind(issue_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(issue_from_row(&updated))
            }
            .await;

            match res {
                Ok(i) => return Ok(i),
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

    async fn heartbeat_issue(
        &self,
        project_slug: &str,
        issue_id: &str,
        input: LeaseHeartbeatInput,
    ) -> Result<Issue, RepositoryError> {
        let lease_secs = clamp_lease_secs(Some(input.lease_secs));
        let exp_str = format_sqlite_utc(input.now + Duration::seconds(lease_secs));

        let mut attempt = 0usize;
        loop {
            let res: Result<Issue, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(issue_id.to_string()))?;
                let issue = issue_from_row(&row);

                let valid_holder = issue.claimed_by.as_deref() == Some(input.actor_id.as_str())
                    && issue
                        .lease_expires_at
                        .map(|exp| exp > input.now)
                        .unwrap_or(false);
                if !valid_holder {
                    return Err(RepositoryError::Conflict(
                        "lease is not held by this actor or has expired".to_string(),
                    ));
                }

                sqlx::query("UPDATE issues SET lease_expires_at = ? WHERE id = ? AND project = ?")
                    .bind(&exp_str)
                    .bind(issue_id)
                    .bind(project_slug)
                    .execute(&mut *tx)
                    .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(issue_from_row(&updated))
            }
            .await;

            match res {
                Ok(i) => return Ok(i),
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

    async fn release_issue(
        &self,
        project_slug: &str,
        issue_id: &str,
        input: LeaseReleaseInput,
    ) -> Result<Issue, RepositoryError> {
        let mut attempt = 0usize;
        loop {
            let res: Result<Issue, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(issue_id.to_string()))?;
                let issue = issue_from_row(&row);

                if issue.claimed_by.as_deref() != Some(input.actor_id.as_str()) {
                    return Err(RepositoryError::Conflict(
                        "lease is not held by this actor".to_string(),
                    ));
                }

                let next_status = if input.reopen && issue.status == IssueStatus::InProgress {
                    IssueStatus::Unresolved
                } else {
                    issue.status
                };

                sqlx::query(
                    "UPDATE issues
                     SET status = ?, claimed_by = NULL, claimed_at = NULL, lease_expires_at = NULL
                     WHERE id = ? AND project = ?",
                )
                .bind(next_status.to_string())
                .bind(issue_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(issue_from_row(&updated))
            }
            .await;

            match res {
                Ok(i) => return Ok(i),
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

    async fn patch_project_issue(
        &self,
        project_slug: &str,
        issue_id: &str,
        input: AgentPatchIssueInput,
    ) -> Result<Issue, RepositoryError> {
        input.validate().map_err(RepositoryError::Validation)?;

        let mut attempt = 0usize;
        loop {
            let res: Result<Issue, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(issue_id.to_string()))?;
                let issue = issue_from_row(&row);

                if issue.archived_at.is_some() {
                    return Err(RepositoryError::Validation(
                        "cannot modify an archived issue".to_string(),
                    ));
                }

                if let (Some(ref holder), Some(exp)) = (&issue.claimed_by, issue.lease_expires_at) {
                    if exp > input.now && holder != &input.actor_id {
                        return Err(RepositoryError::Conflict(format!(
                            "already_claimed|{}",
                            exp.to_rfc3339()
                        )));
                    }
                }

                let next_status = input.status.clone().unwrap_or(issue.status);
                let next_assigned = match &input.assigned_to {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), 128);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => issue.assigned_to,
                };
                let next_note = match &input.resolution_note {
                    Some(Some(s)) => {
                        let cleaned = sanitize_text(s.trim(), MAX_TEXT_LEN);
                        if cleaned.is_empty() {
                            None
                        } else {
                            Some(cleaned)
                        }
                    }
                    Some(None) => None,
                    None => issue.resolution_note,
                };
                let next_pr_url = match &input.resolution_pr_url {
                    Some(Some(s)) => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_string())
                        }
                    }
                    Some(None) => None,
                    None => issue.resolution_pr_url,
                };

                let clear_lease =
                    matches!(next_status, IssueStatus::Resolved | IssueStatus::Ignored);
                let (claimed_by, claimed_at, lease_expires_at) = if clear_lease {
                    (None, None, None)
                } else {
                    (
                        issue.claimed_by,
                        issue.claimed_at.map(format_sqlite_utc),
                        issue.lease_expires_at.map(format_sqlite_utc),
                    )
                };

                sqlx::query(
                    "UPDATE issues
                     SET status = ?, assigned_to = ?, resolution_note = ?, resolution_pr_url = ?,
                         claimed_by = ?, claimed_at = ?, lease_expires_at = ?
                     WHERE id = ? AND project = ?",
                )
                .bind(next_status.to_string())
                .bind(&next_assigned)
                .bind(&next_note)
                .bind(&next_pr_url)
                .bind(&claimed_by)
                .bind(&claimed_at)
                .bind(&lease_expires_at)
                .bind(issue_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {ISSUE_COLUMNS} FROM issues WHERE id = ? AND project = ?"
                ))
                .bind(issue_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(issue_from_row(&updated))
            }
            .await;

            match res {
                Ok(i) => return Ok(i),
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

    async fn create_requirement_idempotent(
        &self,
        input: CreateRequirementInput,
    ) -> Result<CreateRequirementOutcome, RepositoryError> {
        let slug =
            validate_project_slug(&input.project_slug).map_err(RepositoryError::Validation)?;
        let title = sanitize_text(input.title.trim(), MAX_TITLE_LEN);
        if title.is_empty() {
            return Err(RepositoryError::Validation(
                "title cannot be empty".to_string(),
            ));
        }
        let description = sanitize_text(input.description.trim(), MAX_TEXT_LEN);
        let acceptance_criteria = input
            .acceptance_criteria
            .as_deref()
            .map(|s| sanitize_text(s.trim(), MAX_TEXT_LEN))
            .filter(|s| !s.is_empty());
        let idempotency_key = match input.idempotency_key.as_deref() {
            Some(raw) if !raw.trim().is_empty() => {
                Some(validate_idempotency_key(raw).map_err(RepositoryError::Validation)?)
            }
            _ => None,
        };
        let reporter = input
            .reporter
            .as_deref()
            .map(|r| sanitize_text(r.trim(), MAX_REPORTER_LEN))
            .filter(|r| !r.is_empty());
        let actor_id = input
            .actor_id
            .as_deref()
            .map(|a| sanitize_text(a.trim(), MAX_ACTOR_ID_LEN))
            .filter(|a| !a.is_empty());

        let context_clean = sanitize_json_value(&input.context_json, MAX_CONTEXT_JSON_BYTES)
            .map_err(RepositoryError::Validation)?;
        let attachments_clean =
            sanitize_json_value(&input.attachments_json, MAX_ATTACHMENTS_JSON_BYTES)
                .map_err(RepositoryError::Validation)?;
        let context_str =
            serde_json::to_string(&context_clean).unwrap_or_else(|_| "{}".to_string());
        let attachments_str =
            serde_json::to_string(&attachments_clean).unwrap_or_else(|_| "[]".to_string());

        let risk_flags = detect_risk_flags(&[
            &title,
            &description,
            acceptance_criteria.as_deref().unwrap_or(""),
            reporter.as_deref().unwrap_or(""),
            &context_str,
        ]);
        let risk_flags_str =
            serde_json::to_string(&risk_flags).unwrap_or_else(|_| "[]".to_string());

        let mut attempt = 0usize;
        loop {
            let res: Result<CreateRequirementOutcome, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let exists = sqlx::query("SELECT 1 FROM projects WHERE slug = ?")
                    .bind(&slug)
                    .fetch_optional(&mut *tx)
                    .await?;
                if exists.is_none() {
                    return Err(RepositoryError::NotFound(slug.clone()));
                }

                if let Some(ref key) = idempotency_key {
                    let existing = sqlx::query(&format!(
                        "SELECT {REQUIREMENT_COLUMNS} FROM requirements
                         WHERE project_slug = ? AND idempotency_key = ?"
                    ))
                    .bind(&slug)
                    .bind(key)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some(row) = existing {
                        let req = requirement_from_row(&row);
                        let creator_row = sqlx::query(
                            "SELECT actor_id FROM requirement_events
                             WHERE requirement_id = ? AND event_type = 'created'
                             ORDER BY created_at ASC LIMIT 1",
                        )
                        .bind(&req.id)
                        .fetch_optional(&mut *tx)
                        .await?;
                        let creator_actor_id = creator_row.and_then(|r| r.get("actor_id"));
                        return Ok(CreateRequirementOutcome {
                            requirement: req,
                            deduplicated: true,
                            creator_actor_id,
                        });
                    }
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
                let now = format_sqlite_utc(Utc::now());
                let priority_str = input.priority.map(|p| p.to_string());

                sqlx::query(
                    "INSERT INTO requirements
                     (id, project_slug, seq_no, kind, title, description, status, priority, source,
                      trust_level, reporter, context_json, attachments_json, linked_issue_id,
                      backlog_ref, ai_decision, ai_summary, resolution_note, discard_reason,
                      duplicate_of_id, risk_flags_json, archived_at, created_at, updated_at, resolved_at,
                      acceptance_criteria, idempotency_key)
                     VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, ?, NULL, ?, ?, NULL, ?, ?)",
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
                .bind(&acceptance_criteria)
                .bind(&idempotency_key)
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
                Ok(CreateRequirementOutcome {
                    requirement: requirement_from_row(&row),
                    deduplicated: false,
                    creator_actor_id: actor_id.clone(),
                })
            }
            .await;

            match res {
                Ok(out) => return Ok(out),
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

    async fn claim_requirement(
        &self,
        project_slug: &str,
        requirement_id: &str,
        input: LeaseClaimInput,
    ) -> Result<Requirement, RepositoryError> {
        let lease_secs = clamp_lease_secs(Some(input.lease_secs));
        let now_str = format_sqlite_utc(input.now);
        let exp_str = format_sqlite_utc(input.now + Duration::seconds(lease_secs));

        let mut attempt = 0usize;
        loop {
            let res: Result<Requirement, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(requirement_id.to_string()))?;
                let current = requirement_from_row(&row);

                if current.archived_at.is_some() {
                    return Err(RepositoryError::Validation(
                        "cannot claim an archived requirement".to_string(),
                    ));
                }

                // Destination-state human approval gate
                if is_requirement_approval_gated(
                    current.trust_level,
                    &current.risk_flags,
                    current.status,
                ) {
                    return Err(RepositoryError::Forbidden(
                        "untrusted or risk-flagged requirement requires human approval before claiming".to_string(),
                    ));
                }

                let lease_active = current
                    .lease_expires_at
                    .map(|exp| exp > input.now)
                    .unwrap_or(false);
                if lease_active {
                    if let Some(ref holder) = current.claimed_by {
                        if holder != &input.actor_id {
                            return Err(RepositoryError::Conflict(format!(
                                "already_claimed|{}",
                                current.lease_expires_at.unwrap().to_rfc3339()
                            )));
                        }
                    }
                }

                let next_status = match current.status {
                    RequirementStatus::Open => RequirementStatus::Triaging,
                    RequirementStatus::Triaging => RequirementStatus::Triaging,
                    RequirementStatus::Planned => RequirementStatus::InProgress,
                    RequirementStatus::InProgress
                        if !lease_active
                            || current.claimed_by.as_deref() == Some(input.actor_id.as_str()) =>
                    {
                        RequirementStatus::InProgress
                    }
                    other => {
                        return Err(RepositoryError::Validation(format!(
                            "requirement in status '{}' cannot be claimed",
                            other
                        )));
                    }
                };

                sqlx::query(
                    "UPDATE requirements
                     SET status = ?, claimed_by = ?, claimed_at = ?, lease_expires_at = ?, updated_at = ?
                     WHERE id = ? AND project_slug = ?",
                )
                .bind(next_status.to_string())
                .bind(&input.actor_id)
                .bind(&now_str)
                .bind(&exp_str)
                .bind(&now_str)
                .bind(requirement_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(requirement_from_row(&updated))
            }
            .await;

            match res {
                Ok(r) => return Ok(r),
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

    async fn heartbeat_requirement(
        &self,
        project_slug: &str,
        requirement_id: &str,
        input: LeaseHeartbeatInput,
    ) -> Result<Requirement, RepositoryError> {
        let lease_secs = clamp_lease_secs(Some(input.lease_secs));
        let exp_str = format_sqlite_utc(input.now + Duration::seconds(lease_secs));

        let mut attempt = 0usize;
        loop {
            let res: Result<Requirement, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(requirement_id.to_string()))?;
                let current = requirement_from_row(&row);

                let valid_holder = current.claimed_by.as_deref() == Some(input.actor_id.as_str())
                    && current
                        .lease_expires_at
                        .map(|exp| exp > input.now)
                        .unwrap_or(false);
                if !valid_holder {
                    return Err(RepositoryError::Conflict(
                        "lease is not held by this actor or has expired".to_string(),
                    ));
                }

                sqlx::query(
                    "UPDATE requirements SET lease_expires_at = ? WHERE id = ? AND project_slug = ?",
                )
                .bind(&exp_str)
                .bind(requirement_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(requirement_from_row(&updated))
            }
            .await;

            match res {
                Ok(r) => return Ok(r),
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

    async fn release_requirement(
        &self,
        project_slug: &str,
        requirement_id: &str,
        input: LeaseReleaseInput,
    ) -> Result<Requirement, RepositoryError> {
        let now_str = format_sqlite_utc(input.now);
        let mut attempt = 0usize;
        loop {
            let res: Result<Requirement, RepositoryError> = async {
                let mut tx: sqlx::Transaction<'_, Sqlite> =
                    self.pool.begin_with("BEGIN IMMEDIATE").await?;

                let row = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| RepositoryError::NotFound(requirement_id.to_string()))?;
                let current = requirement_from_row(&row);

                if current.claimed_by.as_deref() != Some(input.actor_id.as_str()) {
                    return Err(RepositoryError::Conflict(
                        "lease is not held by this actor".to_string(),
                    ));
                }

                // Preserve frozen transition invariant: in_progress -> planned (never open), triaging -> open
                let next_status = if input.reopen {
                    match current.status {
                        RequirementStatus::InProgress => RequirementStatus::Planned,
                        RequirementStatus::Triaging => RequirementStatus::Open,
                        other => other,
                    }
                } else {
                    current.status
                };

                sqlx::query(
                    "UPDATE requirements
                     SET status = ?, claimed_by = NULL, claimed_at = NULL, lease_expires_at = ?, updated_at = ?
                     WHERE id = ? AND project_slug = ?",
                )
                .bind(next_status.to_string())
                .bind(None::<String>)
                .bind(&now_str)
                .bind(requirement_id)
                .bind(project_slug)
                .execute(&mut *tx)
                .await?;

                let updated = sqlx::query(&format!(
                    "SELECT {REQUIREMENT_COLUMNS} FROM requirements WHERE id = ? AND project_slug = ?"
                ))
                .bind(requirement_id)
                .bind(project_slug)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(requirement_from_row(&updated))
            }
            .await;

            match res {
                Ok(r) => return Ok(r),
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

    async fn list_work_queue_candidates(
        &self,
        query: &WorkQueueQuery,
    ) -> Result<(Vec<Issue>, Vec<Requirement>), RepositoryError> {
        let now_str = format_sqlite_utc(query.now);
        let since_str = query.updated_since.map(format_sqlite_utc);

        let issues = if query.include_issues {
            let mut sql = format!(
                "SELECT {ISSUE_COLUMNS} FROM issues
                 WHERE project = ? AND archived_at IS NULL AND "
            );
            if query.only_unclaimed {
                sql.push_str(
                    "((status IN ('regression', 'unresolved') AND (claimed_by IS NULL OR lease_expires_at IS NULL OR lease_expires_at <= ?))
                      OR (status = 'in_progress' AND lease_expires_at IS NOT NULL AND lease_expires_at <= ?))",
                );
            } else {
                sql.push_str("status IN ('regression', 'unresolved', 'in_progress')");
            }
            if since_str.is_some() {
                sql.push_str(" AND last_seen_at >= ?");
            }
            sql.push_str(" ORDER BY last_seen_at DESC LIMIT 500");

            let mut q = sqlx::query(&sql).bind(&query.project_slug);
            if query.only_unclaimed {
                q = q.bind(&now_str).bind(&now_str);
            }
            if let Some(ref s) = since_str {
                q = q.bind(s);
            }
            let rows = q.fetch_all(&self.pool).await?;
            rows.iter().map(issue_from_row).collect()
        } else {
            Vec::new()
        };

        let requirements = if query.include_requirements {
            let mut sql = format!(
                "SELECT {REQUIREMENT_COLUMNS} FROM requirements
                 WHERE project_slug = ? AND archived_at IS NULL AND "
            );
            if query.only_unclaimed {
                sql.push_str(
                    "((status IN ('open', 'planned') AND (claimed_by IS NULL OR lease_expires_at IS NULL OR lease_expires_at <= ?))
                      OR (status IN ('triaging', 'in_progress') AND lease_expires_at IS NOT NULL AND lease_expires_at <= ?))",
                );
            } else {
                sql.push_str("status IN ('open', 'triaging', 'planned', 'in_progress')");
            }
            if since_str.is_some() {
                sql.push_str(" AND updated_at >= ?");
            }
            sql.push_str(" ORDER BY updated_at DESC LIMIT 500");

            let mut q = sqlx::query(&sql).bind(&query.project_slug);
            if query.only_unclaimed {
                q = q.bind(&now_str).bind(&now_str);
            }
            if let Some(ref s) = since_str {
                q = q.bind(s);
            }
            let rows = q.fetch_all(&self.pool).await?;
            rows.iter().map(requirement_from_row).collect()
        } else {
            Vec::new()
        };

        Ok((issues, requirements))
    }
}
