use crate::routes::{internal_error, json_rejection_response, AdminCredential, AppState};
use crate::trust::{normalize_peer, Cidr};
use axum::{
    extract::{rejection::JsonRejection, ConnectInfo, DefaultBodyLimit, Extension, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use pony_sentry_core::{
    is_valid_device_code_format, requirements::hash_token, ApproveDeviceAuthInput,
    ConsumeDeviceAuthOutcome, CreateDeviceAuthInput, DeviceAuthRequest, RepositoryError,
    TokenScope, DEVICE_AUTH_POLL_INTERVAL_SECS, DEVICE_AUTH_TTL_SECS,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use tracing::warn;

const DEVICE_AUTH_BODY_LIMIT: usize = 8 * 1024;
const VAULT_MAX_ENTRIES: usize = 100;
const VAULT_TTL_SECS: i64 = 120;

#[derive(Debug, Clone)]
struct VaultEntry {
    token: String,
    expires_at: DateTime<Utc>,
}

/// Bounded in-memory one-time pickup vault for approved plaintext project tokens.
/// Never persists plaintext tokens to disk/DB; entries expire in 120s and are deleted on first read.
#[derive(Debug, Default)]
pub struct DeviceTokenVault {
    entries: Mutex<HashMap<String, VaultEntry>>,
}

impl DeviceTokenVault {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, device_code_hash: String, token: String, now: DateTime<Utc>) {
        let mut guard = self.entries.lock().expect("device vault mutex poisoned");
        guard.retain(|_, v| v.expires_at > now);
        if !guard.contains_key(&device_code_hash) && guard.len() >= VAULT_MAX_ENTRIES {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(
            device_code_hash,
            VaultEntry {
                token,
                expires_at: now + Duration::seconds(VAULT_TTL_SECS),
            },
        );
    }

    pub fn take(&self, device_code_hash: &str, now: DateTime<Utc>) -> Option<String> {
        let mut guard = self.entries.lock().expect("device vault mutex poisoned");
        guard.retain(|_, v| v.expires_at > now);
        guard.remove(device_code_hash).map(|e| e.token)
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("device vault mutex poisoned")
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone)]
pub struct AgentAuthConfig {
    pub vault: Arc<DeviceTokenVault>,
    pub console_base_url: Option<String>,
    pub trusted_proxy_cidrs: Vec<Cidr>,
}

impl Default for AgentAuthConfig {
    fn default() -> Self {
        Self {
            vault: Arc::new(DeviceTokenVault::new()),
            console_base_url: None,
            trusted_proxy_cidrs: Vec::new(),
        }
    }
}

impl AgentAuthConfig {
    pub fn from_env() -> Self {
        let console_base_url = std::env::var("CONSOLE_BASE_URL")
            .ok()
            .and_then(|raw| match validate_console_base_url(&raw) {
                Ok(url) => Some(url),
                Err(reason) => {
                    if !raw.trim().is_empty() {
                        warn!(reason = %reason, "Invalid CONSOLE_BASE_URL ignored; falling back to relative verification_uri");
                    }
                    None
                }
            });

        let trusted_proxy_cidrs = std::env::var("TRUSTED_PROXY_CIDRS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| match Cidr::parse(s) {
                        Ok(c) => Some(c),
                        Err(e) => {
                            warn!(cidr = %s, error = %e, "Invalid TRUSTED_PROXY_CIDRS entry ignored");
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        Self {
            vault: Arc::new(DeviceTokenVault::new()),
            console_base_url,
            trusted_proxy_cidrs,
        }
    }

    pub fn extract_requester_ip(
        &self,
        headers: &HeaderMap,
        connect_info: Option<&ConnectInfo<SocketAddr>>,
    ) -> Option<String> {
        let peer = connect_info.map(|c| normalize_peer(c.0.ip()));
        if let Some(peer_ip) = peer {
            let from_trusted_proxy = self.trusted_proxy_cidrs.iter().any(|c| c.contains(peer_ip));
            if from_trusted_proxy {
                if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
                    // Align with Traefik ipStrategy.depth: 1 — trust only the rightmost hop, never split(',').next().
                    if let Some(client_ip) = xff
                        .rsplit(',')
                        .map(str::trim)
                        .find(|s| !s.is_empty())
                        .and_then(|s| s.parse::<IpAddr>().ok())
                    {
                        return Some(normalize_peer(client_ip).to_string());
                    }
                }
            }
            return Some(peer_ip.to_string());
        }
        None
    }
}

pub fn validate_console_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("CONSOLE_BASE_URL is empty".to_string());
    }
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return Err("CONSOLE_BASE_URL must start with https:// or http://".to_string());
    };
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("CONSOLE_BASE_URL contains control or whitespace chars".to_string());
    }
    if trimmed.contains('@') || trimmed.contains('?') || trimmed.contains('#') {
        return Err("CONSOLE_BASE_URL must not contain userinfo, query, or fragment".to_string());
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err("CONSOLE_BASE_URL must include a non-empty host".to_string());
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Deserialize)]
struct CreateDeviceAuthBody {
    project_slug: String,
    agent_name: String,
    requested_scopes: Vec<TokenScope>,
    #[serde(default)]
    ttl_days: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PollDeviceTokenBody {
    device_code: String,
}

#[derive(Debug, Deserialize, Default)]
struct ApproveDeviceAuthBody {
    #[serde(default)]
    approved_scopes: Option<Vec<TokenScope>>,
    #[serde(default)]
    ttl_days: Option<i64>,
    #[serde(default)]
    create_workspace_if_missing: bool,
}

fn require_strict_admin(
    cred: Option<&Extension<AdminCredential>>,
) -> Result<(), (StatusCode, &'static str)> {
    match cred.map(|Extension(c)| *c) {
        Some(AdminCredential::StaticAdmin)
        | Some(AdminCredential::SessionCookie(crate::session::SessionOrigin::Manual))
        | Some(AdminCredential::SessionBearer(crate::session::SessionOrigin::Manual)) => Ok(()),
        _ => Err((StatusCode::FORBIDDEN, "Forbidden")),
    }
}

fn map_device_repo_err(context: &'static str, err: RepositoryError) -> Response {
    match err {
        RepositoryError::NotFound(_) => (StatusCode::NOT_FOUND, "Not found").into_response(),
        RepositoryError::InvalidTransition { .. } | RepositoryError::Validation(_) => {
            (StatusCode::BAD_REQUEST, "Bad request").into_response()
        }
        RepositoryError::Conflict(_) => (StatusCode::CONFLICT, "Conflict").into_response(),
        RepositoryError::Forbidden(_) => (StatusCode::FORBIDDEN, "Forbidden").into_response(),
        RepositoryError::TooManyRequests(_) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too_many_requests" })),
        )
            .into_response(),
        RepositoryError::Database(e) => internal_error(context, e).into_response(),
    }
}

fn no_store_json(status: StatusCode, body: serde_json::Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Public unauthenticated Device Flow routes (NO CorsLayer, NO Tailnet trust, 8KB body limit).
pub fn agent_auth_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/agent/auth/device", post(handle_create_device_auth))
        .route("/api/v1/agent/auth/token", post(handle_poll_device_token))
        .layer(DefaultBodyLimit::max(DEVICE_AUTH_BODY_LIMIT))
}

/// Admin Device Flow approval routes (mounted inside `admin_routes`, all 4 enforce `require_strict_admin`).
pub fn admin_device_auth_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/auth/device-requests",
            get(handle_list_device_requests),
        )
        .route(
            "/api/v1/auth/device-requests/:user_code",
            get(handle_get_device_request),
        )
        .route(
            "/api/v1/auth/device-requests/:user_code/approve",
            post(handle_approve_device_request)
                .layer(DefaultBodyLimit::max(DEVICE_AUTH_BODY_LIMIT)),
        )
        .route(
            "/api/v1/auth/device-requests/:user_code/deny",
            post(handle_deny_device_request).layer(DefaultBodyLimit::max(DEVICE_AUTH_BODY_LIMIT)),
        )
}

async fn handle_create_device_auth(
    State(state): State<AppState>,
    Extension(config): Extension<Arc<AgentAuthConfig>>,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    payload: Result<Json<CreateDeviceAuthBody>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    let requester_ip = config.extract_requester_ip(&headers, connect_info.as_ref());
    let now = Utc::now();

    match state
        .repo
        .create_device_auth_request(CreateDeviceAuthInput {
            project_slug: req.project_slug,
            agent_name: req.agent_name,
            requested_scopes: req.requested_scopes,
            ttl_days: req.ttl_days,
            requester_ip,
            now,
        })
        .await
    {
        Ok(created) => {
            let user_code = &created.request.user_code;
            let (verification_uri, verification_uri_complete) = match &config.console_base_url {
                Some(base) => (
                    format!("{base}/#/authorize"),
                    format!("{base}/#/authorize?code={user_code}"),
                ),
                None => (
                    "/#/authorize".to_string(),
                    format!("/#/authorize?code={user_code}"),
                ),
            };
            no_store_json(
                StatusCode::CREATED,
                json!({
                    "device_code": created.device_code,
                    "user_code": created.request.user_code,
                    "verification_uri": verification_uri,
                    "verification_uri_complete": verification_uri_complete,
                    "expires_in": DEVICE_AUTH_TTL_SECS,
                    "interval": DEVICE_AUTH_POLL_INTERVAL_SECS,
                }),
            )
        }
        Err(e) => map_device_repo_err("create_device_auth_request", e),
    }
}

async fn handle_poll_device_token(
    State(state): State<AppState>,
    Extension(config): Extension<Arc<AgentAuthConfig>>,
    payload: Result<Json<PollDeviceTokenBody>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(v) => v,
        Err(rej) => return json_rejection_response(rej).into_response(),
    };
    let code = req.device_code.trim();
    if !is_valid_device_code_format(code) {
        return no_store_json(
            StatusCode::BAD_REQUEST,
            json!({ "status": "expired_token" }),
        );
    }
    let hash = hash_token(code);
    let now = Utc::now();

    match state.repo.consume_device_auth_request(&hash, now).await {
        Ok(ConsumeDeviceAuthOutcome::Pending) => no_store_json(
            StatusCode::ACCEPTED,
            json!({
                "status": "authorization_pending",
                "interval": DEVICE_AUTH_POLL_INTERVAL_SECS,
            }),
        ),
        Ok(ConsumeDeviceAuthOutcome::Denied) => {
            no_store_json(StatusCode::FORBIDDEN, json!({ "status": "access_denied" }))
        }
        Ok(ConsumeDeviceAuthOutcome::Expired) => no_store_json(
            StatusCode::BAD_REQUEST,
            json!({ "status": "expired_token" }),
        ),
        Ok(ConsumeDeviceAuthOutcome::AlreadyConsumed) => no_store_json(
            StatusCode::BAD_REQUEST,
            json!({ "status": "already_consumed" }),
        ),
        Ok(ConsumeDeviceAuthOutcome::Consumed(record)) => match config.vault.take(&hash, now) {
            Some(token) => {
                let scopes = record.approved_scopes.unwrap_or(record.requested_scopes);
                let ttl_days = record.ttl_days.unwrap_or(90);
                let expires_at = record.decided_at.unwrap_or(now) + Duration::days(ttl_days);
                no_store_json(
                    StatusCode::OK,
                    json!({
                        "status": "approved",
                        "token": token,
                        "project_slug": record.project_slug,
                        "scopes": scopes,
                        "expires_at": expires_at,
                    }),
                )
            }
            None => no_store_json(
                StatusCode::GONE,
                json!({ "status": "token_pickup_expired" }),
            ),
        },
        Err(e) => map_device_repo_err("consume_device_auth_request", e),
    }
}

async fn handle_list_device_requests(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    match state
        .repo
        .list_pending_device_auth_requests(Utc::now())
        .await
    {
        Ok(items) => {
            let safe_items: Vec<_> = items.into_iter().map(serialize_admin_device_req).collect();
            no_store_json(StatusCode::OK, json!({ "items": safe_items }))
        }
        Err(e) => map_device_repo_err("list_pending_device_auth_requests", e),
    }
}

async fn handle_get_device_request(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(user_code): Path<String>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let req = match state.repo.get_device_auth_by_user_code(&user_code).await {
        Ok(r) => r,
        Err(e) => return map_device_repo_err("get_device_auth_by_user_code", e),
    };
    let workspace_exists = state.repo.get_workspace(&req.project_slug).await.is_ok();
    let mut val = serialize_admin_device_req(req);
    if let Some(obj) = val.as_object_mut() {
        obj.insert("workspace_exists".to_string(), json!(workspace_exists));
    }
    no_store_json(StatusCode::OK, val)
}

async fn handle_approve_device_request(
    State(state): State<AppState>,
    Extension(config): Extension<Arc<AgentAuthConfig>>,
    cred: Option<Extension<AdminCredential>>,
    Path(user_code): Path<String>,
    payload: Option<Result<Json<ApproveDeviceAuthBody>, JsonRejection>>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    let body = match payload {
        None => ApproveDeviceAuthBody::default(),
        Some(Ok(Json(v))) => v,
        Some(Err(rej)) => return json_rejection_response(rej).into_response(),
    };
    let now = Utc::now();
    match state
        .repo
        .approve_device_auth_request(ApproveDeviceAuthInput {
            user_code,
            approved_scopes: body.approved_scopes,
            ttl_days: body.ttl_days,
            create_workspace_if_missing: body.create_workspace_if_missing,
            now,
        })
        .await
    {
        Ok(res) => {
            config.vault.insert(
                res.request.device_code_hash.clone(),
                res.plaintext_token,
                now,
            );
            no_store_json(
                StatusCode::OK,
                json!({
                    "status": "approved",
                    "user_code": res.request.user_code,
                    "project_slug": res.request.project_slug,
                    "scopes": res.request.approved_scopes.unwrap_or(res.request.requested_scopes),
                    "expires_at": res.token_expires_at,
                }),
            )
        }
        Err(e) => map_device_repo_err("approve_device_auth_request", e),
    }
}

async fn handle_deny_device_request(
    State(state): State<AppState>,
    cred: Option<Extension<AdminCredential>>,
    Path(user_code): Path<String>,
) -> Response {
    if let Err(resp) = require_strict_admin(cred.as_ref()) {
        return resp.into_response();
    }
    match state
        .repo
        .deny_device_auth_request(&user_code, Utc::now())
        .await
    {
        Ok(req) => no_store_json(
            StatusCode::OK,
            json!({
                "status": req.status,
                "user_code": req.user_code,
            }),
        ),
        Err(e) => map_device_repo_err("deny_device_auth_request", e),
    }
}

fn serialize_admin_device_req(req: DeviceAuthRequest) -> serde_json::Value {
    json!({
        "id": req.id,
        "user_code": req.user_code,
        "project_slug": req.project_slug,
        "agent_name": req.agent_name,
        "requested_scopes": req.requested_scopes,
        "approved_scopes": req.approved_scopes,
        "ttl_days": req.ttl_days,
        "status": req.status,
        "requester_ip": req.requester_ip,
        "created_at": req.created_at,
        "expires_at": req.expires_at,
        "decided_at": req.decided_at,
    })
}
