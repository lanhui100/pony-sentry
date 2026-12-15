use crate::routes::{
    decode_events_cursor, derived_error_type, derived_trace_id, encode_events_cursor,
    event_created_at_raw, internal_error, json_rejection_response, AdminCredential, AppState,
};
use crate::session::SessionOrigin;
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, DefaultBodyLimit, Extension, Path, Query, State},
    handler::Handler,
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use pony_sentry_core::{
    build_work_queue_items, clamp_lease_secs,
    models::{IssueEventsEnvelope, IssueEventsOrder, IssueStatus},
    repository::{IssueFilter, RepositoryError},
    requirements::{
        constant_time_eq, hash_token, is_valid_project_token_format, validate_project_slug,
        ActorType, AiDecision, CreateProjectTokenInput, CreateRequirementEventInput,
        CreateRequirementInput, CreateWorkspaceInput, PromoteIssueInput, RequirementFilter,
        RequirementKind, RequirementPriority, RequirementSource, RequirementStatus,
        TokenAuthRecord, TokenScope, TrustLevel, UpdateRequirementInput,
    },
    AgentPatchIssueInput, LeaseClaimInput, LeaseHeartbeatInput, LeaseReleaseInput, WorkQueueQuery,
    WorkQueueResponse,
};
use pony_sentry_ingest::SanitizationPipeline;
use serde::{Deserialize, Serialize};
use serde_json::json;

const REQUIREMENT_BODY_LIMIT: usize = 64 * 1024;
const LAST_USED_THROTTLE_MINUTES: i64 = 15;

#[derive(Clone)]
pub struct AuthenticatedProjectToken(pub TokenAuthRecord);

fn require_strict_admin(
    cred: Option<&Extension<AdminCredential>>,
) -> Result<(), (StatusCode, &'static str)> {
    match cred.map(|Extension(c)| *c) {
        Some(AdminCredential::StaticAdmin)
        | Some(AdminCredential::SessionCookie(SessionOrigin::Manual))
        | Some(AdminCredential::SessionBearer(SessionOrigin::Manual)) => Ok(()),
        _ => Err((StatusCode::FORBIDDEN, "Forbidden")),
    }
}

fn map_repo_err(context: &'static str, err: RepositoryError) -> Response {
    match err {
        RepositoryError::NotFound(_) => (StatusCode::NOT_FOUND, "Not found").into_response(),
        RepositoryError::InvalidTransition { .. } | RepositoryError::Validation(_) => {
            (StatusCode::BAD_REQUEST, "Bad request").into_response()
        }
        RepositoryError::Forbidden(_) => (StatusCode::FORBIDDEN, "Forbidden").into_response(),
        RepositoryError::TooManyRequests(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too_many_requests" })),
        )
            .into_response(),
        RepositoryError::Conflict(msg) => {
            if let Some(lease_exp) = msg.strip_prefix("already_claimed|") {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "already_claimed",
                        "lease_expires_at": lease_exp,
                    })),
                )
                    .into_response();
            }
            (StatusCode::CONFLICT, "Conflict").into_response()
        }
        RepositoryError::Database(e) => internal_error(context, e).into_response(),
    }
}

fn redact_opt_str(val: Option<String>) -> Option<String> {
    val.map(|s| SanitizationPipeline::redact_secrets_only(&s))
}

fn redact_double_opt_str(val: Option<Option<String>>) -> Option<Option<String>> {
    val.map(|inner| inner.map(|s| SanitizationPipeline::redact_secrets_only(&s)))
}

fn is_non_empty_attachments(val: &Option<serde_json::Value>) -> bool {
    match val {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

// ─── Request / Response DTOs ───

#[derive(Debug, Deserialize)]
pub struct CreateWorkspaceRequest {
    pub slug: String,
    pub display_name: String,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateProjectTokenRequest {
    pub name: String,
    pub scopes: Vec<TokenScope>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, Default)]
pub struct ListRequirementsQuery {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub ai_decision: Option<String>,
    #[serde(default)]
    pub trust_level: Option<String>,
    #[serde(default)]
    pub include_archived: Option<bool>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateRequirementRequest {
    pub kind: RequirementKind,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub priority: Option<RequirementPriority>,
    #[serde(default)]
    pub source: Option<RequirementSource>,
    #[serde(default)]
    pub reporter: Option<String>,
    #[serde(default)]
    pub context_json: Option<serde_json::Value>,
    #[serde(default)]
    pub attachments_json: Option<serde_json::Value>,
    #[serde(default)]
    pub linked_issue_id: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateRequirementRequest {
    #[serde(default)]
    pub status: Option<RequirementStatus>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub priority: Option<Option<RequirementPriority>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub ai_decision: Option<Option<AiDecision>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub ai_summary: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub backlog_ref: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub resolution_note: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub discard_reason: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub duplicate_of_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub acceptance_criteria: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub pr_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub verification_summary: Option<Option<String>>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub note: Option<String>,
}

#[allow(clippy::result_large_err)]
fn parse_optional_json<T: serde::de::DeserializeOwned + Default>(
    body: axum::body::Bytes,
) -> Result<T, Response> {
    if body.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&body).map_err(|err| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "invalid_json",
                "message": err.to_string(),
            })),
        )
            .into_response()
    })
}

#[derive(Debug, Deserialize, Default)]
pub struct LeaseClaimRequest {
    #[serde(default)]
    pub lease_secs: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
pub struct LeaseReleaseRequest {
    #[serde(default)]
    pub reopen: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct AgentPatchIssueRequest {
    #[serde(default)]
    pub status: Option<IssueStatus>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub assigned_to: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub resolution_note: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub resolution_pr_url: Option<Option<String>>,
}

#[derive(Debug, Deserialize, Default)]
pub struct AgentIssueEventsQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub order: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct WorkQueueHttpQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_issues: Option<bool>,
    #[serde(default)]
    pub include_requirements: Option<bool>,
    #[serde(default)]
    pub updated_since: Option<String>,
    #[serde(default)]
    pub only_unclaimed: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateEventRequest {
    pub note: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct PromoteIssueRequest {
    #[serde(default)]
    pub project_slug: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub priority: Option<RequirementPriority>,
}

#[derive(Debug, Serialize)]
pub struct RequirementListResponse {
    pub items: Vec<pony_sentry_core::Requirement>,
    pub total: i64,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn parse_filter(
    slug: &str,
    q: &ListRequirementsQuery,
) -> Result<RequirementFilter, (StatusCode, &'static str)> {
    let valid_slug =
        validate_project_slug(slug).map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?;
    let status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            raw.parse::<RequirementStatus>()
                .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?,
        ),
        None => None,
    };
    let kind = match q.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            raw.parse::<RequirementKind>()
                .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?,
        ),
        None => None,
    };
    let priority = match q
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            raw.parse::<RequirementPriority>()
                .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?,
        ),
        None => None,
    };
    let ai_decision = match q
        .ai_decision
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            raw.parse::<AiDecision>()
                .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?,
        ),
        None => None,
    };
    let trust_level = match q
        .trust_level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            raw.parse::<TrustLevel>()
                .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request"))?,
        ),
        None => None,
    };

    Ok(RequirementFilter {
        project_slug: valid_slug,
        status,
        kind,
        priority,
        ai_decision,
        trust_level,
        include_archived: q.include_archived.unwrap_or(false),
        limit: q.limit,
        offset: q.offset,
    })
}

// ─── Admin Workspace & Requirement Routes (merged inside admin_routes) ───

pub fn admin_workspace_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces",
            get(handle_list_workspaces)
                .post(handle_create_workspace.layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT))),
        )
        .route(
            "/api/v1/workspaces/:slug/tokens",
            get(handle_list_tokens)
                .post(handle_create_token.layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT))),
        )
        .route(
            "/api/v1/workspaces/:slug/tokens/:token_id",
            delete(handle_revoke_token),
        )
        .route(
            "/api/v1/workspaces/:slug/requirements",
            get(handle_admin_list_requirements).post(
                handle_admin_create_requirement
                    .layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT)),
            ),
        )
        .route(
            "/api/v1/workspaces/:slug/requirements/:id",
            get(handle_admin_get_requirement).patch(
                handle_admin_update_requirement
                    .layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT)),
            ),
        )
        .route(
            "/api/v1/workspaces/:slug/requirements/:id/events",
            post(handle_admin_add_event.layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT))),
        )
        .route(
            "/api/v1/issues/:id/promote",
            post(handle_promote_issue.layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT))),
        )
}

async fn handle_list_workspaces(State(state): State<AppState>) -> Response {
    match state.repo.list_workspaces().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => map_repo_err("list_workspaces", e),
    }
}

async fn handle_create_workspace(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    payload: Result<Json<CreateWorkspaceRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .create_workspace(CreateWorkspaceInput {
            slug: req.slug,
            display_name: req.display_name,
            repo_url: req.repo_url,
            description: req.description,
        })
        .await
    {
        Ok(ws) => (StatusCode::CREATED, Json(ws)).into_response(),
        Err(e) => map_repo_err("create_workspace", e),
    }
}

async fn handle_list_tokens(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(slug): Path<String>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let valid_slug = match validate_project_slug(&slug) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    match state.repo.list_project_tokens(&valid_slug).await {
        Ok(tokens) => Json(tokens).into_response(),
        Err(e) => map_repo_err("list_project_tokens", e),
    }
}

async fn handle_create_token(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(slug): Path<String>,
    payload: Result<Json<CreateProjectTokenRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .create_project_token(CreateProjectTokenInput {
            project_slug: slug,
            name: req.name,
            scopes: req.scopes,
            expires_at: req.expires_at,
        })
        .await
    {
        Ok(created) => {
            let mut resp = (StatusCode::CREATED, Json(created)).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Err(e) => map_repo_err("create_project_token", e),
    }
}

async fn handle_revoke_token(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path((slug, token_id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let valid_slug = match validate_project_slug(&slug) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    match state
        .repo
        .revoke_project_token(&valid_slug, &token_id)
        .await
    {
        Ok(rec) => Json(rec).into_response(),
        Err(e) => map_repo_err("revoke_project_token", e),
    }
}

async fn handle_admin_list_requirements(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<ListRequirementsQuery>,
) -> Response {
    let filter = match parse_filter(&slug, &query) {
        Ok(f) => f,
        Err(resp) => return resp.into_response(),
    };
    let count_filter = filter.clone();
    match tokio::try_join!(
        state.repo.list_requirements(filter),
        state.repo.count_requirements(count_filter)
    ) {
        Ok((items, total)) => Json(RequirementListResponse { items, total }).into_response(),
        Err(e) => map_repo_err("admin_list_requirements", e),
    }
}

async fn handle_admin_get_requirement(
    State(state): State<AppState>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let valid_slug = match validate_project_slug(&slug) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    match state.repo.get_requirement(&valid_slug, &id).await {
        Ok(detail) => Json(detail).into_response(),
        Err(e) => map_repo_err("admin_get_requirement", e),
    }
}

async fn handle_admin_create_requirement(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(slug): Path<String>,
    payload: Result<Json<CreateRequirementRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    let source = req.source.unwrap_or(RequirementSource::WebConsole);
    let trust_level = if source == RequirementSource::ProductUser {
        TrustLevel::UntrustedExternal
    } else {
        TrustLevel::TrustedInternal
    };
    let context_redacted = SanitizationPipeline::redact_secrets_in_json(
        &req.context_json.unwrap_or_else(|| json!({})),
    );
    match state
        .repo
        .create_requirement(CreateRequirementInput {
            project_slug: slug,
            kind: req.kind,
            title: SanitizationPipeline::redact_secrets_only(&req.title),
            description: SanitizationPipeline::redact_secrets_only(&req.description),
            priority: req.priority,
            source,
            trust_level,
            reporter: redact_opt_str(req.reporter),
            context_json: context_redacted,
            attachments_json: req.attachments_json.unwrap_or_else(|| json!([])),
            linked_issue_id: req.linked_issue_id,
            acceptance_criteria: redact_opt_str(req.acceptance_criteria),
            idempotency_key: req.idempotency_key,
            actor_type: ActorType::Admin,
            actor_id: Some("console_admin".to_string()),
        })
        .await
    {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(e) => map_repo_err("admin_create_requirement", e),
    }
}

async fn handle_admin_update_requirement(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path((slug, id)): Path<(String, String)>,
    payload: Result<Json<UpdateRequirementRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let valid_slug = match validate_project_slug(&slug) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .update_requirement(
            &valid_slug,
            &id,
            UpdateRequirementInput {
                status: req.status,
                priority: req.priority,
                ai_decision: req.ai_decision,
                ai_summary: redact_double_opt_str(req.ai_summary),
                backlog_ref: req.backlog_ref,
                resolution_note: redact_double_opt_str(req.resolution_note),
                discard_reason: redact_double_opt_str(req.discard_reason),
                duplicate_of_id: req.duplicate_of_id,
                acceptance_criteria: redact_double_opt_str(req.acceptance_criteria),
                pr_url: req.pr_url,
                verification_summary: redact_double_opt_str(req.verification_summary),
                archived: req.archived,
                note: redact_opt_str(req.note),
                actor_type: Some(ActorType::Admin),
                actor_id: Some("console_admin".to_string()),
            },
        )
        .await
    {
        Ok(updated) => Json(updated).into_response(),
        Err(e) => map_repo_err("admin_update_requirement", e),
    }
}

async fn handle_admin_add_event(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path((slug, id)): Path<(String, String)>,
    payload: Result<Json<CreateEventRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let valid_slug = match validate_project_slug(&slug) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .add_requirement_event(
            &valid_slug,
            &id,
            CreateRequirementEventInput {
                actor_type: ActorType::Admin,
                actor_id: Some("console_admin".to_string()),
                note: SanitizationPipeline::redact_secrets_only(&req.note),
            },
        )
        .await
    {
        Ok(ev) => (StatusCode::CREATED, Json(ev)).into_response(),
        Err(e) => map_repo_err("admin_add_event", e),
    }
}

async fn handle_promote_issue(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(issue_id): Path<String>,
    raw_body: axum::body::Bytes,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let req: PromoteIssueRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .promote_issue_to_requirement(
            &issue_id,
            PromoteIssueInput {
                project_slug: req.project_slug,
                title: req.title,
                description: req.description,
                priority: req.priority,
                actor_id: Some("console_admin".to_string()),
            },
        )
        .await
    {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(e) => map_repo_err("promote_issue", e),
    }
}

// ─── Public-Safe Project-Token Agent Routes (NO CorsLayer, NO Tailnet Trust) ───

pub fn agent_requirement_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/agent/projects/:slug/work-queue",
            get(handle_agent_work_queue),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements",
            get(handle_agent_list_requirements).post(handle_agent_create_requirement),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements/:id",
            get(handle_agent_get_requirement).patch(handle_agent_update_requirement),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements/:id/events",
            post(handle_agent_add_event),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements/:id/claim",
            post(handle_agent_claim_requirement),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements/:id/heartbeat",
            post(handle_agent_heartbeat_requirement),
        )
        .route(
            "/api/v1/agent/projects/:slug/requirements/:id/release",
            post(handle_agent_release_requirement),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues",
            get(handle_agent_list_issues),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues/:id",
            get(handle_agent_get_issue).patch(handle_agent_patch_issue),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues/:id/events",
            get(handle_agent_get_issue_events),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues/:id/claim",
            post(handle_agent_claim_issue),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues/:id/heartbeat",
            post(handle_agent_heartbeat_issue),
        )
        .route(
            "/api/v1/agent/projects/:slug/issues/:id/release",
            post(handle_agent_release_issue),
        )
        .layer(DefaultBodyLimit::max(REQUIREMENT_BODY_LIMIT))
        .route_layer(middleware::from_fn_with_state(
            state,
            project_token_auth_middleware,
        ))
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = raw.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// Strictly validates `Authorization: Bearer ps_proj_...` against `project_tokens`.
/// Explicitly ignores `CONSOLE_TAILNET_TRUST`, `x-admin-token`, `x-client-token`, and Cookies.
async fn project_token_auth_middleware(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let Some(token) = extract_bearer_token(request.headers()) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    if !is_valid_project_token_format(token) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let hash = hash_token(token);
    let record = match state.repo.find_token_by_hash(&hash).await {
        Ok(Some(rec)) => rec,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response(),
        Err(e) => return internal_error("find_token_by_hash", e).into_response(),
    };
    if !constant_time_eq(record.token_hash.as_bytes(), hash.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let now = Utc::now();
    if !record.is_active_at(now) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let should_touch = match record.last_used_at {
        None => true,
        Some(prev) => now - prev >= ChronoDuration::minutes(LAST_USED_THROTTLE_MINUTES),
    };
    if should_touch {
        let _ = state.repo.touch_token_last_used(&record.id, now).await;
    }

    request
        .extensions_mut()
        .insert(AuthenticatedProjectToken(record));
    next.run(request).await
}

#[allow(clippy::result_large_err)]
fn verify_project_and_scope(
    token: &TokenAuthRecord,
    slug: &str,
    allowed_scopes: &[TokenScope],
) -> Result<String, Response> {
    let valid_slug = validate_project_slug(slug)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Bad request").into_response())?;
    if token.project_slug != valid_slug {
        return Err((StatusCode::FORBIDDEN, "Forbidden").into_response());
    }
    if !allowed_scopes.iter().any(|s| token.has_scope(*s)) {
        let required: Vec<&'static str> = allowed_scopes.iter().map(|s| s.as_str()).collect();
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "insufficient_scope",
                "required_scopes": required,
            })),
        )
            .into_response());
    }
    Ok(valid_slug)
}

async fn handle_agent_list_requirements(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path(slug): Path<String>,
    Query(query): Query<ListRequirementsQuery>,
) -> Response {
    if let Err(resp) =
        verify_project_and_scope(&token, &slug, &[TokenScope::Read, TokenScope::Triage])
    {
        return resp.into_response();
    }
    let filter = match parse_filter(&slug, &query) {
        Ok(f) => f,
        Err(resp) => return resp.into_response(),
    };
    let count_filter = filter.clone();
    match tokio::try_join!(
        state.repo.list_requirements(filter),
        state.repo.count_requirements(count_filter)
    ) {
        Ok((items, total)) => Json(RequirementListResponse { items, total }).into_response(),
        Err(e) => map_repo_err("agent_list_requirements", e),
    }
}

async fn handle_agent_get_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let valid_slug =
        match verify_project_and_scope(&token, &slug, &[TokenScope::Read, TokenScope::Triage]) {
            Ok(s) => s,
            Err(resp) => return resp.into_response(),
        };
    match state.repo.get_requirement(&valid_slug, &id).await {
        Ok(detail) => Json(detail).into_response(),
        Err(e) => map_repo_err("agent_get_requirement", e),
    }
}

async fn handle_agent_create_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path(slug): Path<String>,
    payload: Result<Json<CreateRequirementRequest>, JsonRejection>,
) -> Response {
    let valid_slug =
        match verify_project_and_scope(&token, &slug, &[TokenScope::Write, TokenScope::Triage]) {
            Ok(s) => s,
            Err(resp) => return resp.into_response(),
        };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    // Wave 1: reject non-empty attachments on public write endpoints
    if is_non_empty_attachments(&req.attachments_json) {
        return (StatusCode::BAD_REQUEST, "Bad request").into_response();
    }

    let is_triage = token.has_scope(TokenScope::Triage);
    let (source, trust_level, priority, linked_issue_id, actor_type) = if is_triage {
        let src = req.source.unwrap_or(RequirementSource::Agent);
        let trust = if src == RequirementSource::ProductUser {
            TrustLevel::UntrustedExternal
        } else {
            TrustLevel::TrustedInternal
        };
        (
            src,
            trust,
            req.priority,
            req.linked_issue_id,
            ActorType::Agent,
        )
    } else {
        // External `write` token: unconditionally force ProductUser + UntrustedExternal, ignore priority & linked_issue_id
        (
            RequirementSource::ProductUser,
            TrustLevel::UntrustedExternal,
            None,
            None,
            ActorType::User,
        )
    };

    let actor_id_str = format!("token:{}", token.id);
    let context_redacted = SanitizationPipeline::redact_secrets_in_json(
        &req.context_json.unwrap_or_else(|| json!({})),
    );
    match state
        .repo
        .create_requirement_idempotent(CreateRequirementInput {
            project_slug: valid_slug,
            kind: req.kind,
            title: SanitizationPipeline::redact_secrets_only(&req.title),
            description: SanitizationPipeline::redact_secrets_only(&req.description),
            priority,
            source,
            trust_level,
            reporter: redact_opt_str(req.reporter),
            context_json: context_redacted,
            attachments_json: json!([]),
            linked_issue_id,
            acceptance_criteria: redact_opt_str(req.acceptance_criteria),
            idempotency_key: req.idempotency_key,
            actor_type,
            actor_id: Some(actor_id_str.clone()),
        })
        .await
    {
        Ok(outcome) if !outcome.deduplicated => {
            (StatusCode::CREATED, Json(outcome.requirement)).into_response()
        }
        Ok(outcome) => {
            if is_triage {
                (StatusCode::OK, Json(outcome.requirement)).into_response()
            } else if outcome.creator_actor_id.as_deref() == Some(actor_id_str.as_str())
                && outcome.requirement.trust_level == TrustLevel::UntrustedExternal
            {
                (
                    StatusCode::OK,
                    Json(json!({
                        "id": outcome.requirement.id,
                        "seq_no": outcome.requirement.seq_no,
                        "status": outcome.requirement.status,
                        "deduplicated": true,
                    })),
                )
                    .into_response()
            } else {
                (StatusCode::CONFLICT, "Conflict").into_response()
            }
        }
        Err(e) => map_repo_err("agent_create_requirement", e),
    }
}

async fn handle_agent_update_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    payload: Result<Json<UpdateRequirementRequest>, JsonRejection>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::Triage]) {
        Ok(s) => s,
        Err(resp) => return resp.into_response(),
    };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .update_requirement(
            &valid_slug,
            &id,
            UpdateRequirementInput {
                status: req.status,
                priority: req.priority,
                ai_decision: req.ai_decision,
                ai_summary: redact_double_opt_str(req.ai_summary),
                backlog_ref: req.backlog_ref,
                resolution_note: redact_double_opt_str(req.resolution_note),
                discard_reason: redact_double_opt_str(req.discard_reason),
                duplicate_of_id: req.duplicate_of_id,
                acceptance_criteria: redact_double_opt_str(req.acceptance_criteria),
                pr_url: req.pr_url,
                verification_summary: redact_double_opt_str(req.verification_summary),
                archived: None,
                note: redact_opt_str(req.note),
                actor_type: Some(ActorType::Agent),
                actor_id: Some(format!("token:{}", token.id)),
            },
        )
        .await
    {
        Ok(updated) => Json(updated).into_response(),
        Err(e) => map_repo_err("agent_update_requirement", e),
    }
}

async fn handle_agent_add_event(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    payload: Result<Json<CreateEventRequest>, JsonRejection>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::Triage]) {
        Ok(s) => s,
        Err(resp) => return resp.into_response(),
    };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .add_requirement_event(
            &valid_slug,
            &id,
            CreateRequirementEventInput {
                actor_type: ActorType::Agent,
                actor_id: Some(format!("token:{}", token.id)),
                note: SanitizationPipeline::redact_secrets_only(&req.note),
            },
        )
        .await
    {
        Ok(ev) => (StatusCode::CREATED, Json(ev)).into_response(),
        Err(e) => map_repo_err("agent_add_event", e),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct AgentListIssuesQuery {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

async fn handle_agent_list_issues(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path(slug): Path<String>,
    Query(query): Query<AgentListIssuesQuery>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesRead]) {
        Ok(s) => s,
        Err(resp) => return resp.into_response(),
    };
    let status = match query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match raw.parse() {
            Ok(s) => Some(s),
            Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
        },
        None => None,
    };
    let filter = IssueFilter {
        status,
        project: Some(valid_slug),
        environment: query
            .environment
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        limit: Some(query.limit.unwrap_or(50).clamp(1, 200)),
        ..Default::default()
    };
    match state.repo.list_issues(filter).await {
        Ok(issues) => Json(issues).into_response(),
        Err(e) => map_repo_err("agent_list_issues", e),
    }
}

async fn handle_agent_claim_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::Triage]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseClaimRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .claim_requirement(
            &valid_slug,
            &id,
            LeaseClaimInput {
                actor_id: format!("token:{}", token.id),
                lease_secs: clamp_lease_secs(body.lease_secs),
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(req) => Json(req).into_response(),
        Err(e) => map_repo_err("agent_claim_requirement", e),
    }
}

async fn handle_agent_heartbeat_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::Triage]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseClaimRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .heartbeat_requirement(
            &valid_slug,
            &id,
            LeaseHeartbeatInput {
                actor_id: format!("token:{}", token.id),
                lease_secs: clamp_lease_secs(body.lease_secs),
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(req) => Json(req).into_response(),
        Err(e) => map_repo_err("agent_heartbeat_requirement", e),
    }
}

async fn handle_agent_release_requirement(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::Triage]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseReleaseRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .release_requirement(
            &valid_slug,
            &id,
            LeaseReleaseInput {
                actor_id: format!("token:{}", token.id),
                reopen: body.reopen,
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(req) => Json(req).into_response(),
        Err(e) => map_repo_err("agent_release_requirement", e),
    }
}

async fn handle_agent_get_issue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesRead]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let mut issue = match state.repo.get_project_issue(&valid_slug, &id).await {
        Ok(i) => i,
        Err(e) => return map_repo_err("agent_get_issue", e),
    };
    let latest_payload = state
        .repo
        .get_events_for_issue(&id, 1)
        .await
        .ok()
        .and_then(|events| events.first().map(|e| e.payload.clone()));
    issue.trace_id = latest_payload.as_ref().and_then(derived_trace_id);

    let mut value = match serde_json::to_value(&issue) {
        Ok(v) => v,
        Err(e) => return internal_error("serialize_agent_issue", e).into_response(),
    };
    if let Some(error_type) = latest_payload.as_ref().and_then(derived_error_type) {
        if let Some(obj) = value.as_object_mut() {
            obj.insert("error_type".to_string(), json!(error_type));
        }
    }
    Json(value).into_response()
}

async fn handle_agent_get_issue_events(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    Query(query): Query<AgentIssueEventsQuery>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesRead]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let limit = match query.limit {
        Some(v) if v <= 0 => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
        Some(v) => v.clamp(1, 50),
        None => 10,
    };
    let order = match query
        .order
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("desc") => IssueEventsOrder::Desc,
        Some("asc") => IssueEventsOrder::Asc,
        Some(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
    };
    let cursor = match query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => match decode_events_cursor(raw) {
            Some(c) => Some(c),
            None => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
        },
    };

    let (events, total) = match state
        .repo
        .list_project_issue_events_page(&valid_slug, &id, limit, cursor, order)
        .await
    {
        Ok(res) => res,
        Err(e) => return map_repo_err("agent_get_issue_events", e),
    };

    let mut next_cursor: Option<String> = None;
    let has_more = match events.last() {
        Some(last) if events.len() as i64 == limit => {
            let probe = pony_sentry_core::models::IssueEventsCursor {
                created_at: event_created_at_raw(last),
                id: last.id.clone(),
            };
            match state
                .repo
                .list_project_issue_events_page(&valid_slug, &id, 1, Some(probe), order)
                .await
            {
                Ok((probe_rows, _)) => {
                    let more = !probe_rows.is_empty();
                    if more {
                        next_cursor = encode_events_cursor(last);
                    }
                    more
                }
                Err(e) => return map_repo_err("agent_get_issue_events_probe", e),
            }
        }
        _ => false,
    };

    Json(IssueEventsEnvelope {
        items: events,
        total,
        limit,
        next_cursor,
        has_more,
    })
    .into_response()
}

async fn handle_agent_claim_issue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesWrite]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseClaimRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .claim_issue(
            &valid_slug,
            &id,
            LeaseClaimInput {
                actor_id: format!("token:{}", token.id),
                lease_secs: clamp_lease_secs(body.lease_secs),
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(issue) => Json(issue).into_response(),
        Err(e) => map_repo_err("agent_claim_issue", e),
    }
}

async fn handle_agent_heartbeat_issue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesWrite]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseClaimRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .heartbeat_issue(
            &valid_slug,
            &id,
            LeaseHeartbeatInput {
                actor_id: format!("token:{}", token.id),
                lease_secs: clamp_lease_secs(body.lease_secs),
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(issue) => Json(issue).into_response(),
        Err(e) => map_repo_err("agent_heartbeat_issue", e),
    }
}

async fn handle_agent_release_issue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    raw_body: axum::body::Bytes,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesWrite]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let body: LeaseReleaseRequest = match parse_optional_json(raw_body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .repo
        .release_issue(
            &valid_slug,
            &id,
            LeaseReleaseInput {
                actor_id: format!("token:{}", token.id),
                reopen: body.reopen,
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(issue) => Json(issue).into_response(),
        Err(e) => map_repo_err("agent_release_issue", e),
    }
}

async fn handle_agent_patch_issue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path((slug, id)): Path<(String, String)>,
    payload: Result<Json<AgentPatchIssueRequest>, JsonRejection>,
) -> Response {
    let valid_slug = match verify_project_and_scope(&token, &slug, &[TokenScope::IssuesWrite]) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    match state
        .repo
        .patch_project_issue(
            &valid_slug,
            &id,
            AgentPatchIssueInput {
                status: req.status,
                assigned_to: req.assigned_to,
                resolution_note: redact_double_opt_str(req.resolution_note),
                resolution_pr_url: req.resolution_pr_url,
                actor_id: format!("token:{}", token.id),
                now: Utc::now(),
            },
        )
        .await
    {
        Ok(issue) => Json(issue).into_response(),
        Err(e) => map_repo_err("agent_patch_issue", e),
    }
}

async fn handle_agent_work_queue(
    State(state): State<AppState>,
    Extension(AuthenticatedProjectToken(token)): Extension<AuthenticatedProjectToken>,
    Path(slug): Path<String>,
    Query(query): Query<WorkQueueHttpQuery>,
) -> Response {
    let valid_slug = match verify_project_and_scope(
        &token,
        &slug,
        &[TokenScope::Read, TokenScope::Triage, TokenScope::IssuesRead],
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let updated_since = match query
        .updated_since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => match DateTime::parse_from_rfc3339(raw) {
            Ok(dt) => Some(dt.with_timezone(&Utc)),
            Err(_) => return (StatusCode::BAD_REQUEST, "Bad request").into_response(),
        },
    };

    let want_issues = query.include_issues.unwrap_or(true);
    let want_reqs = query.include_requirements.unwrap_or(true);
    let can_issues = token.has_scope(TokenScope::IssuesRead);
    let can_reqs = token.has_scope(TokenScope::Read) || token.has_scope(TokenScope::Triage);

    let mut omitted_due_to_scope = Vec::new();
    if want_issues && !can_issues {
        omitted_due_to_scope.push("issues".to_string());
    }
    if want_reqs && !can_reqs {
        omitted_due_to_scope.push("requirements".to_string());
    }

    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let only_unclaimed = query.only_unclaimed.unwrap_or(true);
    let now = Utc::now();

    match state
        .repo
        .list_work_queue_candidates(&WorkQueueQuery {
            project_slug: valid_slug,
            include_issues: want_issues && can_issues,
            include_requirements: want_reqs && can_reqs,
            updated_since,
            only_unclaimed,
            limit,
            now,
        })
        .await
    {
        Ok((issues, requirements)) => {
            let (items, total_issues, total_requirements) =
                build_work_queue_items(issues, requirements, now, limit);
            Json(WorkQueueResponse {
                items,
                total_issues,
                total_requirements,
                omitted_due_to_scope,
                generated_at: now,
            })
            .into_response()
        }
        Err(e) => map_repo_err("agent_work_queue", e),
    }
}
