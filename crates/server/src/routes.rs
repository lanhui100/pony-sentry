#![allow(clippy::result_large_err)]

use crate::session::{
    csrf_token_from_header, session_token_from_bearer, session_token_from_cookie, SessionOrigin,
    SessionStore,
};
use crate::trust::{is_proxied, normalize_peer, TrustConfig, TrustDecision};
use axum::{
    body::Body,
    extract::{
        rejection::JsonRejection, ConnectInfo, DefaultBodyLimit, Extension, Path, Query, State,
    },
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use pony_sentry_core::{
    models::{
        Event, IngestGovernanceQuery, IngestGovernanceTotals, IngestMetricOutcome, Issue,
        IssueArchiveMode, IssueArchiveRequest, IssueEventsCursor, IssueEventsEnvelope,
        IssueEventsOrder, IssueEventsQuery, IssueListEnvelope, IssueListFiltersEcho,
        IssueStatsQuery, IssueStatus, StatsBucket,
    },
    repository::{IssueFilter, IssueRepository, NewEventRecord, RepositoryError},
};
use pony_sentry_ingest::{
    compute_issue_fingerprint, guard_extra, infer_project_name, normalize_dimension,
    normalize_environment, normalize_grafana_url, normalize_level, normalize_loki_query,
    normalize_source_kind, normalize_stacktrace, normalize_tags, normalize_trace_id,
    parse_timestamp, truncate_chars, validate_event_id, RawEvent, SanitizationPipeline,
    MESSAGE_MAX_CHARS,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;
use tower_http::cors::{Any, CorsLayer};
use tower_http::timeout::TimeoutLayer;
use tracing::{error, info, warn};
use uuid::Uuid;

/// 单次 DB 探活的硬超时（契约 R11.2 / NFR `db_probe_timeout_ms`）。
const DB_PROBE_TIMEOUT: Duration = Duration::from_millis(2000);

/// `F1`：通用错误响应文案（契约 v1.4-7：DB/serde 原文只进日志，绝不外发）。
const BAD_REQUEST_BODY: &str = "Bad request";
const INTERNAL_ERROR_BODY: &str = "Internal error";

/// 一级 `trace_id` 的留存上限：正常形态是 32hex，留 128 只为容纳其他 SDK 的关联 ID 写法。
const TRACE_ID_MAX_CHARS: usize = 128;

/// `F6`：请求体反序列化失败统一 `Bad request`（保留 413 的传输层语义）。
pub(crate) fn json_rejection_response(rejection: JsonRejection) -> (StatusCode, String) {
    let status = rejection.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return (status, "Payload too large".to_string());
    }
    (StatusCode::BAD_REQUEST, BAD_REQUEST_BODY.to_string())
}

/// `F1`：把仓库/序列化错误统一收口为 `Internal error`——原文只进日志，绝不进响应体。
pub(crate) fn internal_error<E: std::fmt::Display>(
    context: &'static str,
    err: E,
) -> (StatusCode, String) {
    error!(error = %err, context, "internal error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        INTERNAL_ERROR_BODY.to_string(),
    )
}

/// ingest 结果计数器（`/metrics` 的 `pony_sentry_ingest_requests_total` 数据源）。
#[derive(Debug, Default)]
pub struct IngestMetrics {
    created: AtomicU64,
    duplicate: AtomicU64,
    degraded_level: AtomicU64,
}

impl IngestMetrics {
    fn record_created(&self) {
        self.created.fetch_add(1, Ordering::Relaxed);
    }
    fn record_duplicate(&self) {
        self.duplicate.fetch_add(1, Ordering::Relaxed);
    }
    /// 非法 level 降级计数（契约 R2：非法值降级为 `warning` 并 WARN 日志）。
    fn record_degraded_level(&self) {
        self.degraded_level.fetch_add(1, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.created.load(Ordering::Relaxed),
            self.duplicate.load(Ordering::Relaxed),
            self.degraded_level.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone)]
pub struct AppState {
    pub repo: Arc<dyn IssueRepository>,
    pub client_token: Option<String>,
    /// 管理侧只读/PATCH 令牌（契约 R10）；未配置时回退 `client_token`，两者皆无则 fail-closed 503。
    pub admin_token: Option<String>,
    pub webhook_url: Option<String>,
    /// `METRICS_TOKEN`（可选）：为空时 `/metrics` 保持免鉴权（探针/README 现状）；非空时要求
    /// `Authorization: Bearer <token>` 或 `x-metrics-token: <token>`，否则 401。
    pub metrics_token: Option<String>,
    pub metrics: Arc<IngestMetrics>,
    /// 控制台服务端会话（HttpOnly Cookie / 短期 Bearer 令牌）。
    pub sessions: Arc<SessionStore>,
}

impl AppState {
    pub fn new(repo: Arc<dyn IssueRepository>) -> Self {
        Self {
            repo,
            client_token: None,
            admin_token: None,
            webhook_url: None,
            metrics_token: None,
            metrics: Arc::new(IngestMetrics::default()),
            sessions: Arc::new(SessionStore::default()),
        }
    }

    /// 可选 `/metrics` 鉴权令牌（`METRICS_TOKEN`）。`None`/空串保持免鉴权。
    pub fn with_metrics_token(mut self, metrics_token: Option<String>) -> Self {
        self.metrics_token = metrics_token.filter(|token| !token.is_empty());
        self
    }

    /// 写入端点（ingest）的鉴权，沿用既有 CLIENT_TOKEN 语义（契约 R10.1 收窄版）：
    /// 未配置任何 token 时放行（集群内自举场景），配置后必须匹配 `client_token` 或 `admin_token`。
    fn check_write_auth(&self, headers: &HeaderMap) -> AuthOutcome {
        check_write_auth(
            self.client_token.as_deref(),
            self.admin_token.as_deref(),
            headers,
        )
    }

    /// 管理侧鉴权：静态 token（API 客户端/运维）优先；否则接受服务端短期会话。
    /// Cookie 会话执行状态变更时必须额外携带匹配的 CSRF token。
    fn authorize_admin(
        &self,
        headers: &HeaderMap,
        method: &Method,
    ) -> Result<AdminCredential, AdminAuthError> {
        if let Some(provided) = extract_provided_token(headers) {
            if self
                .admin_token
                .as_deref()
                .is_some_and(|expected| token_matches(provided, expected))
            {
                return Ok(AdminCredential::StaticAdmin);
            }
            if self
                .client_token
                .as_deref()
                .is_some_and(|expected| token_matches(provided, expected))
            {
                return Ok(AdminCredential::StaticClient);
            }
        }
        if self.admin_token.is_none() && self.client_token.is_none() {
            return Err(AdminAuthError::NotConfigured);
        }

        if let Some(token) = session_token_from_cookie(headers) {
            if let Some(info) = self.sessions.validate(&token) {
                let is_mutation =
                    !matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS);
                if is_mutation {
                    let Some(csrf) = csrf_token_from_header(headers) else {
                        return Err(AdminAuthError::CsrfInvalid);
                    };
                    if !self.sessions.csrf_matches(&info.csrf_token, csrf) {
                        return Err(AdminAuthError::CsrfInvalid);
                    }
                }
                return Ok(AdminCredential::SessionCookie(info.origin));
            }
        }

        if let Some(token) = session_token_from_bearer(headers) {
            if let Some(info) = self.sessions.validate(&token) {
                return Ok(AdminCredential::SessionBearer(info.origin));
            }
        }

        Err(AdminAuthError::Unauthorized)
    }
}

/// 鉴权判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthOutcome {
    Allowed,
    Unauthorized,
    #[cfg_attr(not(test), allow(dead_code))]
    NotConfigured,
}

/// 管理侧请求使用的凭证类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminCredential {
    StaticAdmin,
    StaticClient,
    SessionCookie(SessionOrigin),
    SessionBearer(SessionOrigin),
    TailnetReadOnly,
}

/// 管理侧鉴权失败原因（CSRF 与认证失败分开返回）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminAuthError {
    Unauthorized,
    NotConfigured,
    CsrfInvalid,
}

fn static_token_matches(admin: Option<&str>, client: Option<&str>, provided: &str) -> bool {
    [admin, client]
        .into_iter()
        .flatten()
        .any(|expected| token_matches(provided, expected))
}

/// 管理侧（读 + PATCH）鉴权规则（契约 R10 / R10.1）：
/// - `admin` 与 `client` 都未配置 → `NotConfigured`（503 fail-closed）；
/// - 任一配置且请求令牌与之匹配 → `Allowed`；否则 `Unauthorized`。
#[cfg(test)]
fn check_admin_auth(admin: Option<&str>, client: Option<&str>, headers: &HeaderMap) -> AuthOutcome {
    match (admin, client) {
        (None, None) => AuthOutcome::NotConfigured,
        _ => {
            let provided = extract_provided_token(headers);
            if provided.is_some_and(|token| static_token_matches(admin, client, token)) {
                AuthOutcome::Allowed
            } else {
                AuthOutcome::Unauthorized
            }
        }
    }
}

/// 写入侧（ingest）鉴权规则：未配置任何令牌时沿用既有放行语义（契约 R10.1 收窄版），
/// 配置后必须匹配 `client` 或 `admin`。
fn check_write_auth(client: Option<&str>, admin: Option<&str>, headers: &HeaderMap) -> AuthOutcome {
    // 写入端点的门控键是 CLIENT_TOKEN（契约 R10.1 收窄版）：未配置即放行历史行为；
    // 配置后 ADMIN_TOKEN 亦可作为合法凭证（契约 R10 矩阵）。
    if client.is_none() {
        return AuthOutcome::Allowed;
    }
    let provided = extract_provided_token(headers);
    if provided.is_some_and(|token| static_token_matches(admin, client, token)) {
        AuthOutcome::Allowed
    } else {
        AuthOutcome::Unauthorized
    }
}

/// 从请求头取凭证：`x-admin-token` → `x-client-token` → `Authorization: Bearer`。
fn extract_provided_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-admin-token")
        .and_then(|h| h.to_str().ok())
        .or_else(|| headers.get("x-client-token").and_then(|h| h.to_str().ok()))
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 常量时间比较，避免按字节提前返回泄露 token 前缀。
fn token_matches(provided: &str, expected: &str) -> bool {
    let (a, b) = (provided.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// 422 校验拒绝（契约 R4）。
fn invalid_field(field: &'static str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": "invalid_field", "field": field})),
    )
}

/// 503 fail-closed（契约 R10.1）。
fn admin_token_not_configured() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "admin_token_not_configured"})),
    )
}

fn unauthorized() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error": "unauthorized"})),
    )
}

fn csrf_invalid() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error": "csrf_invalid"})),
    )
}

fn persistence_error(err: impl std::fmt::Display) -> (StatusCode, Json<serde_json::Value>) {
    error!(error = %err, "ingest persistence failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": "persistence_error"})),
    )
}

#[derive(Debug, Deserialize)]
pub struct IngestPayload {
    pub platform: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub message: Option<String>,
    pub exception: Option<pony_sentry_ingest::Exception>,
    pub tags: Option<std::collections::HashMap<String, String>>,
    pub extra: Option<serde_json::Value>,
    pub breadcrumbs: Option<Vec<serde_json::Value>>,
    /// 客户端确定性幂等键（≤64 可打印 ASCII），落 `events.event_key`（契约 R2 / R2.3）。
    pub event_id: Option<String>,
    /// `fatal|error|warning|info`，非法值降级 `warning`（契约 R2）。
    pub level: Option<String>,
    pub namespace: Option<String>,
    pub app: Option<String>,
    pub component: Option<String>,
    pub service_name: Option<String>,
    /// 一级错误类型，缺省取 `exception.error_type`（契约 R2）。
    pub error_type: Option<String>,
    pub source_kind: Option<String>,
    pub grafana_url: Option<String>,
    pub loki_query: Option<String>,
    /// ISO8601 事件发生时间；缺省为服务端 now()（契约 R2）。
    pub timestamp: Option<String>,
    /// 一级关联 `trace_id`（新上报形态）；历史上报仍可只放 `extra.trace_id`，
    /// 由 ingest 侧 `normalize_trace_id` 回填后随 payload 落库。
    pub trace_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct IngestResponse {
    /// `created` | `duplicate`（契约 R4；与 `status` 正交，后者仍是 issue 状态）。
    pub result: &'static str,
    pub status: IssueStatus,
    pub issue_id: String,
    /// 回显客户端 `event_id`（无则回退服务端事件 id）。
    pub event_id: String,
    pub fingerprint: String,
    pub count: i64,
    pub duplicate: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct IssueQuery {
    pub status: Option<String>,
    pub platform: Option<String>,
    pub release: Option<String>,
    pub project: Option<String>,
    /// 环境维度筛选（契约 R10.5）。
    pub environment: Option<String>,
    /// 等级维度筛选 `fatal|error|warning|info`。
    pub level: Option<String>,
    /// 十进制整数；空串视同缺省，非整数/负数由 handler 判 400（`C3.2`）。
    pub limit: Option<String>,
    /// 同上。
    pub offset: Option<String>,
    /// `C3.2`：归档三态过滤 `exclude|include|only`（缺省 `exclude`；其他值 → 400）。
    pub archived: Option<String>,
    /// `C3.4`：`1` 返回信封对象（缺省/`0` 返回裸数组；其他值 → 400）。
    pub envelope: Option<String>,
}

/// `C2.3`：批量归档的查询串接缝（`?dry_run=1`，与请求体同义；请求体优先）。
#[derive(Debug, Deserialize)]
pub struct IssueArchiveQuery {
    pub dry_run: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateIssueRequest {
    pub status: Option<String>,
    pub assigned_to: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateSessionRequest {
    token: String,
}

pub fn create_app_with_state(state: AppState) -> Router {
    // 进程级 env 接缝（契约 §1）：真实进程由 main.rs 显式调用 `create_app_with_trust`；
    // 本入口保留给既有进程内测试 —— 三个 tailnet env 键未配置时信任恒为 Disabled。
    create_app_with_trust(state, TrustConfig::from_env())
}

/// 构建应用并显式注入 tailnet 信任配置（`main.rs` 与进程内测试共用；env 由调用方决定）。
///
/// `trust` 经 `Extension` 层下发：`admin_auth_middleware` 与 `handle_get_session` 各取一份
/// `Arc<TrustConfig>`。不往 `AppState` 增字段，是因为进程内既有测试以结构体字面量构造它。
pub fn create_app_with_trust(state: AppState, trust: TrustConfig) -> Router {
    create_app_with_config(
        state,
        trust,
        crate::agent_auth_routes::AgentAuthConfig::from_env(),
    )
}

pub fn create_app_with_config(
    state: AppState,
    trust: TrustConfig,
    agent_auth_config: crate::agent_auth_routes::AgentAuthConfig,
) -> Router {
    let trust = Arc::new(trust);
    let agent_auth_config = Arc::new(agent_auth_config);

    // 1. Ingest 专用 CORS：仅开放 POST，收敛跨域能力
    let ingest_cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::POST, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::HeaderName::from_static("x-sentry-auth"),
            header::HeaderName::from_static("x-client-token"),
            header::HeaderName::from_static("x-admin-token"),
        ]);

    // 2. 遥测上报路由 (强制挂载 2MB 请求体硬限制与专有 CORS)
    let ingest_routes = Router::new()
        .route("/api/v1/ingest", post(handle_ingest))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(ingest_cors);

    // 3. 控制台会话路由：静态 ADMIN_TOKEN 只用于一次性交换短期会话，
    //    会话 Cookie 为 HttpOnly + SameSite=Strict，不进入前端构建产物。
    let auth_routes = Router::new()
        .route(
            "/api/v1/auth/session",
            post(handle_create_session)
                .get(handle_get_session)
                .delete(handle_delete_session),
        )
        .layer(DefaultBodyLimit::max(4 * 1024));

    // 4. 面向 Web 控制台的管理路由 (不挂载通配跨域，防止 CSRF 跨域窃取)
    //    鉴权（契约 R10）：静态 ADMIN_TOKEN / CLIENT_TOKEN，或服务端短期会话。
    let admin_routes = Router::new()
        .route("/api/v1/issues", get(handle_list_issues))
        .route("/api/v1/projects", get(handle_list_projects))
        .route("/api/v1/issues/:id", get(handle_get_issue))
        .route(
            "/api/v1/issues/:id",
            patch(handle_update_issue).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/v1/issues/:id/events", get(handle_get_issue_events))
        // issue 治理（契约 `.dev-team/contract-issue-governance.md` FROZEN v1.1）：
        // 路由注册占位；handler 均为空桩，由 Wave-9 executor 落地业务体。
        // 批量归档体上限 64KB（`amend v1.1 / B-5`：超出 → 413）。
        .route(
            "/api/v1/issues/archive",
            post(handle_archive_issues).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/v1/issues/:id/archive", post(handle_archive_issue))
        .route("/api/v1/issues/:id/unarchive", post(handle_unarchive_issue))
        .route("/api/v1/stats", get(handle_get_issue_stats))
        .route("/api/v1/ingest/stats", get(handle_get_ingest_stats))
        .merge(crate::requirement_routes::admin_workspace_routes())
        .merge(crate::agent_auth_routes::admin_device_auth_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            admin_auth_middleware,
        ));

    let html_content = include_str!("../../../web/dist/index.html");

    Router::new()
        .route(
            "/",
            get(move || async move {
                let mut resp = axum::response::Html(html_content).into_response();
                let headers = resp.headers_mut();
                headers.insert(
                    header::X_FRAME_OPTIONS,
                    HeaderValue::from_static("DENY"),
                );
                headers.insert(
                    header::HeaderName::from_static("content-security-policy"),
                    HeaderValue::from_static("frame-ancestors 'none'"),
                );
                headers.insert(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                );
                resp
            }),
        )
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .merge(ingest_routes)
        .merge(auth_routes)
        .merge(admin_routes)
        .merge(crate::agent_auth_routes::agent_auth_routes())
        .merge(crate::requirement_routes::agent_requirement_routes(
            state.clone(),
        ))
        // 信任配置与 Device Flow 配置：Extension 层置于所有路由之外，鉴权中间件与处理器均可读取。
        .layer(Extension(trust))
        .layer(Extension(agent_auth_config))
        .layer(TimeoutLayer::new(Duration::from_secs(10)))
        .with_state(state)
}

/// 单次请求的信任判定结果与审计字段（`trust_decision` / `peer` / `host`，禁打凭证）。
struct TrustContext {
    decision: TrustDecision,
    /// 已归一化的对端地址（未接线 connect_info 时为 `None`）。
    peer: Option<IpAddr>,
    /// 原始 `Host` 头（缺失时为 `None`）。
    host: Option<String>,
}

impl TrustContext {
    fn evaluate(
        trust: &TrustConfig,
        headers: &HeaderMap,
        connect_info: Option<&ConnectInfo<SocketAddr>>,
    ) -> Self {
        let peer = connect_info.map(|info| normalize_peer(info.0.ip()));
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let decision = trust.decide(peer, is_proxied(headers), host.as_deref());
        Self {
            decision,
            peer,
            host,
        }
    }

    /// 信任只兑换**只读**：`Trusted` + `GET`/`HEAD` 才放行（契约 §2/R-T7 红线③）。
    /// 注意：`OPTIONS` 不在放行面内 —— 契约只冻结了 GET/HEAD（Lead 裁决收窄）。
    fn grants_read(&self, method: &Method) -> bool {
        matches!(self.decision, TrustDecision::Trusted)
            && matches!(method, &Method::GET | &Method::HEAD)
    }

    /// 结构化审计日志：只含 `request_id` / `trust_decision` / `peer` / `host`（R-T10 + NFR `logging.require_trace_id`）。
    ///
    /// `request_id` 由调用方生成并传入，保证同一次请求内的审计日志可关联（不在本函数内新生成）。
    fn log_grant(&self, scope: &'static str, request_id: &str) {
        let peer = self
            .peer
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "-".to_string());
        let host = self.host.as_deref().unwrap_or("-");
        info!(
            scope,
            request_id = %request_id,
            trust_decision = ?self.decision,
            peer = %peer,
            host = %host,
            "tailnet 可信对端放行只读请求"
        );
    }
}

/// 管理侧鉴权中间件：读接口与 PATCH 一律先过 token 校验（契约 R10 / R10.1）；
/// 仅在「无任何可验证凭证」时追加 tailnet 信任分支，且只对只读方法放行（契约 R-T1/R-T7）。
async fn admin_auth_middleware(
    State(state): State<AppState>,
    trust: Option<Extension<Arc<TrustConfig>>>,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().clone();
    match state.authorize_admin(request.headers(), &method) {
        Ok(cred) => {
            request.extensions_mut().insert(cred);
            next.run(request).await
        }
        Err(AdminAuthError::Unauthorized) => {
            // R-T12：静态 token / 有效会话已在上面命中；此处只处理「无可识别凭证」。
            if let Some(Extension(trust)) = trust.as_ref() {
                let context =
                    TrustContext::evaluate(trust, request.headers(), connect_info.as_ref());
                if context.grants_read(&method) {
                    // 一次请求一个关联 id（NFR `logging.require_trace_id`），随审计行落盘。
                    let request_id = Uuid::new_v4().to_string();
                    context.log_grant("admin_auth", &request_id);
                    request
                        .extensions_mut()
                        .insert(AdminCredential::TailnetReadOnly);
                    return next.run(request).await;
                }
            }
            unauthorized().into_response()
        }
        Err(AdminAuthError::NotConfigured) => admin_token_not_configured().into_response(),
        Err(AdminAuthError::CsrfInvalid) => csrf_invalid().into_response(),
    }
}

/// `POST /api/v1/auth/session`：用 ADMIN_TOKEN / CLIENT_TOKEN 交换短期 HttpOnly 会话。
async fn handle_create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateSessionRequest>,
) -> Response {
    if state.admin_token.is_none() && state.client_token.is_none() {
        return admin_token_not_configured().into_response();
    }

    let login_key = SessionStore::login_key(&headers);
    if !state.sessions.login_allowed(&login_key) {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "too_many_attempts"})),
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }

    let token = body.token.trim();
    let is_admin = state
        .admin_token
        .as_deref()
        .is_some_and(|expected| token_matches(token, expected));
    let is_client = !is_admin
        && state
            .client_token
            .as_deref()
            .is_some_and(|expected| token_matches(token, expected));
    if !is_admin && !is_client {
        state.sessions.record_login_failure(&login_key);
        return unauthorized().into_response();
    }
    state.sessions.record_login_success(&login_key);
    let created = if is_admin {
        state.sessions.create()
    } else {
        state.sessions.create_client()
    };
    session_created_response(
        &state,
        &created.token,
        &created.info.csrf_token,
        created.info.expires_at,
        created.info.origin,
    )
}

/// 会话签发成功响应（登录交换与可信对端自动签发**同形**）：HttpOnly Cookie + CSRF token。
///
/// `Set-Cookie` 构造失败时**不得谎报成功**：记 WARN（不打印 token）并返回 500，
/// 否则客户端会拿到 `authenticated:true` 却无可用会话。
fn session_origin_str(origin: SessionOrigin) -> &'static str {
    match origin {
        SessionOrigin::Manual => "manual",
        SessionOrigin::ManualClient => "client",
        SessionOrigin::TrustedPeer => "trusted_peer",
    }
}

fn session_created_response(
    state: &AppState,
    token: &str,
    csrf_token: &str,
    expires_at: chrono::DateTime<chrono::Utc>,
    origin: SessionOrigin,
) -> Response {
    let cookie = state.sessions.cookie_header(token);
    let Ok(cookie) = HeaderValue::from_str(&cookie) else {
        warn!(
            scope = "auth_session",
            "会话 Set-Cookie 头构造失败：拒绝返回 authenticated:true 的假成功"
        );
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "session_cookie_invalid"})),
        )
            .into_response();
    };
    let mut response = (
        StatusCode::OK,
        Json(json!({
            "authenticated": true,
            "expires_at": expires_at.to_rfc3339(),
            "expires_in": state.sessions.ttl_secs(),
            "csrf_token": csrf_token,
            "session_origin": session_origin_str(origin),
        })),
    )
        .into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /api/v1/auth/session`：返回当前短期会话状态与 CSRF token。
///
/// 无可验证会话时，**仅** `TrustDecision::Trusted` 的对端现场签发会话（契约 R-T6）：
/// 返回与登录成功同形的 JSON + `Set-Cookie`；其余来源维持 401（R-T6b）。
async fn handle_get_session(
    State(state): State<AppState>,
    trust: Option<Extension<Arc<TrustConfig>>>,
    connect_info: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Response {
    let token = session_token_from_cookie(&headers).or_else(|| session_token_from_bearer(&headers));
    if let Some(info) = token.and_then(|token| state.sessions.validate(&token)) {
        let mut response = Json(json!({
            "authenticated": true,
            "expires_at": info.expires_at.to_rfc3339(),
            "csrf_token": info.csrf_token,
            "session_origin": session_origin_str(info.origin),
        }))
        .into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }

    let context = trust
        .as_ref()
        .map(|Extension(trust)| TrustContext::evaluate(trust, &headers, connect_info.as_ref()));
    let Some(context) = context.filter(|context| context.grants_read(&Method::GET)) else {
        return unauthorized().into_response();
    };
    let request_id = Uuid::new_v4().to_string();
    context.log_grant("auth_session", &request_id);
    // 自动签发标记为 TrustedPeer：会话表满时优先驱逐这类会话，保护手动登录的写会话。
    let (token, csrf_token) = state
        .sessions
        .create_with_origin(SessionOrigin::TrustedPeer);
    let expires_at =
        chrono::Utc::now() + chrono::Duration::seconds(state.sessions.ttl_secs() as i64);
    session_created_response(&state, &token, &csrf_token, expires_at, SessionOrigin::TrustedPeer)
}

/// `DELETE /api/v1/auth/session`：注销当前会话并清除 Cookie。
async fn handle_delete_session(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) =
        session_token_from_cookie(&headers).or_else(|| session_token_from_bearer(&headers))
    {
        state.sessions.remove(&token);
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(&state.sessions.clear_cookie_header()) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /healthz`：DB 探活（契约 R11.2）。DB 不可达 → 503 且 body 带 `db:"down"`。
async fn handle_healthz(State(state): State<AppState>) -> Response {
    match tokio::time::timeout(DB_PROBE_TIMEOUT, state.repo.health_check()).await {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({"status": "ok", "db": "up"}))).into_response(),
        Ok(Err(err)) => {
            warn!(error = %err, "healthz db probe failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status": "degraded", "db": "down"})),
            )
                .into_response()
        }
        Err(_) => {
            warn!("healthz db probe timed out");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status": "degraded", "db": "down"})),
            )
                .into_response()
        }
    }
}

/// `/metrics` 可选鉴权判定（L3B-F11）：
/// - 未配置令牌（`None`/空串）→ 放行（保持探针免鉴权现状，README 语义不变）；
/// - 已配置 → 接受 `x-metrics-token` 或 `Authorization: Bearer <token>`，两者都不匹配则拒绝。
fn metrics_authorized(configured: Option<&str>, headers: &HeaderMap) -> bool {
    let expected = match configured.map(str::trim).filter(|token| !token.is_empty()) {
        Some(token) => token,
        None => return true,
    };
    if let Some(value) = headers
        .get("x-metrics-token")
        .and_then(|value| value.to_str().ok())
    {
        if token_matches(expected, value.trim()) {
            return true;
        }
    }
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let (scheme, token) = value.split_once(' ').unwrap_or((value, ""));
        if scheme.eq_ignore_ascii_case("bearer") && token_matches(expected, token.trim()) {
            return true;
        }
    }
    false
}

/// Prometheus 文本格式的 label 值转义。
fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// `GET /metrics`：最小运维指标集（契约 R11.3）。
async fn handle_metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    // L3B-F11：可选鉴权。未配置 `METRICS_TOKEN` 时行为与既有完全一致（探针免鉴权）。
    if !metrics_authorized(state.metrics_token.as_deref(), &headers) {
        return Err((StatusCode::UNAUTHORIZED, "Unauthorized".to_string()));
    }

    let counts = state
        .repo
        .issue_counts_by_status_environment()
        .await
        .map_err(|err| {
            error!(error = %err, "metrics issue counts failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                INTERNAL_ERROR_BODY.to_string(),
            )
        })?;
    let events_total = state.repo.count_events().await.map_err(|err| {
        error!(error = %err, "metrics event count failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            INTERNAL_ERROR_BODY.to_string(),
        )
    })?;

    let mut body = String::from(
        "# HELP pony_sentry_issues_total Issue 总数（按 status 与 environment 维度）\n\
         # TYPE pony_sentry_issues_total gauge\n",
    );
    for row in &counts {
        body.push_str(&format!(
            "pony_sentry_issues_total{{status=\"{}\",environment=\"{}\"}} {}\n",
            escape_label(&row.status),
            escape_label(&row.environment),
            row.count
        ));
    }

    body.push_str(
        "# HELP pony_sentry_events_total 事件总行数\n\
         # TYPE pony_sentry_events_total counter\n",
    );
    body.push_str(&format!("pony_sentry_events_total {events_total}\n"));

    let (created, duplicate, degraded_level) = state.metrics.snapshot();
    body.push_str(
        "# HELP pony_sentry_ingest_requests_total ingest 写入结果计数\n\
         # TYPE pony_sentry_ingest_requests_total counter\n",
    );
    body.push_str(&format!(
        "pony_sentry_ingest_requests_total{{result=\"created\"}} {created}\n\
         pony_sentry_ingest_requests_total{{result=\"duplicate\"}} {duplicate}\n"
    ));
    body.push_str(
        "# HELP pony_sentry_ingest_level_degraded_total 非法 level 降级为 warning 的次数\n\
         # TYPE pony_sentry_ingest_level_degraded_total counter\n",
    );
    body.push_str(&format!(
        "pony_sentry_ingest_level_degraded_total {degraded_level}\n"
    ));

    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        body,
    )
        .into_response())
}

async fn handle_ingest(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<IngestPayload>, JsonRejection>,
) -> Result<Response, Response> {
    // 1. 写入侧鉴权：未配置 token 时沿用既有放行语义（契约 R10.1 收窄版）
    if state.check_write_auth(&headers) == AuthOutcome::Unauthorized {
        return Err(unauthorized().into_response());
    }

    // 1b. 治理计数旁路（`C6.2`）：通过鉴权立即 `received +1`（project 取本次解析值，缺 `""`）。
    //     计数失败/超时只 `warn!`，绝不改变 ingest 的响应体与状态码。
    let received_project = match payload.as_ref() {
        Ok(Json(body)) => infer_project_name(body.tags.as_ref(), body.extra.as_ref(), None, None)
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    record_ingest_metric_side_channel(&state, &received_project, IngestMetricOutcome::Received)
        .await;

    // 1c. 请求体不合法导致的 400 / 413 记 `rejected_invalid`（401/410/5xx 不计数）。
    //     响应仍沿用 axum `JsonRejection` 的既有状态码与体（`C7.1` 零变更：体/码都不改）。
    let payload = match payload {
        Ok(Json(payload)) => payload,
        Err(rejection) => {
            let status = rejection.status();
            if matches!(
                status,
                StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE
            ) {
                record_ingest_metric_side_channel(&state, "", IngestMetricOutcome::RejectedInvalid)
                    .await;
            }
            return Err(rejection.into_response());
        }
    };

    // 2. 严格校验：会破坏幂等语义/时间可信度的字段直接 422（契约 R2.3 / R4）
    let event_key =
        validate_event_id(payload.event_id).map_err(|e| invalid_field(e.field).into_response())?;
    let occurred_at = parse_timestamp(payload.timestamp.as_deref())
        .map_err(|e| invalid_field(e.field).into_response())?;

    // 3. 归一：等级降级、维度截断、URL/查询结构校验（契约 R2 / R2.5）
    let mut warnings: Vec<String> = Vec::new();
    let (level, degraded_level) = normalize_level(payload.level.as_deref());
    if degraded_level {
        state.metrics.record_degraded_level();
        warn!(
            raw_level = ?payload.level,
            degraded_to = %level,
            "ingest level 非法，已降级"
        );
        warnings.push(format!("invalid_level_degraded_to_{level}"));
    }

    let environment = normalize_environment(payload.environment.as_deref());
    let namespace = normalize_dimension(payload.namespace.as_deref(), 128);
    let app = normalize_dimension(payload.app.as_deref(), 128);
    let component = normalize_dimension(payload.component.as_deref(), 128);
    let service_name = normalize_dimension(payload.service_name.as_deref(), 128);
    let error_type = normalize_dimension(payload.error_type.as_deref(), 256);
    let source_kind = normalize_source_kind(payload.source_kind.as_deref());
    let scope = "ingest";
    let request_id = event_key
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    info!(
        scope,
        request_id = %request_id,
        environment = %environment,
        level = %level,
        source_kind = ?source_kind,
        "ingest received"
    );

    let grafana_url = normalize_grafana_url(payload.grafana_url.clone());
    if grafana_url.is_none() && payload.grafana_url.is_some() {
        warn!(scope, request_id = %request_id, "grafana_url 结构非法，已丢弃");
        warnings.push("grafana_url_discarded".to_string());
    }
    let loki_query = normalize_loki_query(payload.loki_query.clone());
    if loki_query.is_none() && payload.loki_query.is_some() {
        warn!(scope, request_id = %request_id, "loki_query 结构非法，已丢弃");
        warnings.push("loki_query_discarded".to_string());
    }

    let (message, extra_truncated) = (
        payload
            .message
            .as_deref()
            .map(|m| truncate_chars(m, MESSAGE_MAX_CHARS)),
        false,
    );
    let (extra, extra_truncated_by_size) = guard_extra(payload.extra);
    if extra_truncated_by_size {
        warn!(scope, request_id = %request_id, "extra 超过 8KB，已替换为占位对象");
        warnings.push("extra_truncated".to_string());
    }
    let _ = extra_truncated;

    let raw_event = RawEvent {
        platform: normalize_dimension(payload.platform.as_deref(), 64)
            .unwrap_or_else(|| "other".to_string()),
        release: normalize_dimension(payload.release.as_deref(), 128),
        environment: Some(environment.clone()),
        message,
        exception: payload.exception,
        tags: normalize_tags(payload.tags),
        extra,
        breadcrumbs: payload.breadcrumbs,
        event_id: event_key.clone(),
        level: Some(level.clone()),
        namespace: namespace.clone(),
        app: app.clone(),
        component: component.clone(),
        service_name: service_name.clone(),
        error_type: error_type.clone(),
        source_kind: source_kind.clone(),
        grafana_url,
        loki_query,
        timestamp: payload.timestamp,
        // 一级 trace_id 先按维度截断；`extra.trace_id` 的历史回填在 normalize_trace_id 里做。
        trace_id: normalize_dimension(payload.trace_id.as_deref(), TRACE_ID_MAX_CHARS),
    };

    // 4. trace_id 归一：一级缺失时从 `extra.trace_id` 回填，使新老上报落库形态同构。
    let raw_event = normalize_trace_id(raw_event);

    // 5. 栈帧双形态归一：字符串 → extra.stacktrace_text + 单帧（契约 R3）
    let raw_event = normalize_stacktrace(raw_event);

    // 6. 脱敏
    let sanitized = SanitizationPipeline::sanitize_event(raw_event);

    // 7. 计算 v3 指纹与派生维度（唯一真相源：compute_issue_fingerprint）
    let info = compute_issue_fingerprint(&sanitized);
    let title = info.title.clone();
    let culprit = info.culprit.clone();
    let fingerprint = info.fingerprint.clone();

    // 8. 项目维度：综合 tags、extra、title 与 culprit 智能识别
    let project = infer_project_name(
        sanitized.tags.as_ref(),
        sanitized.extra.as_ref(),
        Some(&title),
        culprit.as_deref(),
    );

    let payload_json = serde_json::to_value(&sanitized).map_err(|e| {
        persistence_error(format!("serialize sanitized event: {e}")).into_response()
    })?;

    // 9. 持久化与幂等（契约 R4）
    let res = state
        .repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: &fingerprint,
            title: &title,
            culprit: culprit.as_deref(),
            platform: &sanitized.platform,
            release: sanitized.release.as_deref(),
            environment: Some(info.environment.as_str()),
            project: project.as_deref(),
            app: info.app.as_deref(),
            namespace: info.namespace.as_deref(),
            component: info.component.as_deref(),
            level: &info.level,
            source_kind: info.source_kind.as_deref(),
            event_key: event_key.as_deref(),
            payload: payload_json,
            occurred_at,
        })
        .await
        .map_err(|err| persistence_error(err).into_response())?;

    let issue = res.issue;
    let event = res.event;

    // 10. 契约缺陷告警（保持既有行为）
    if issue.project.is_none() {
        warnings.push(
            "missing_project: please supply tags.project, tags.service, or extra.project_path"
                .to_string(),
        );
    }
    if issue.culprit.is_none() {
        warnings.push(
            "missing_culprit: exception stacktrace or tags.command/source is absent".to_string(),
        );
    }

    if res.is_duplicate {
        state.metrics.record_duplicate();
    } else {
        state.metrics.record_created();
    }

    // 9b. 治理计数旁路（`C6.2`）：写入成功后按幂等结果记 `created` / `duplicate`；
    //     若本次写入后的 issue 仍为 `ignored`，再额外记 `suppressed_ignored`（accepted 的子集）。
    //     全部只 `warn!` 不阻断，绝不改变响应体/状态码。
    let metric_project = project.clone().unwrap_or_default();
    if res.is_duplicate {
        record_ingest_metric_side_channel(&state, &metric_project, IngestMetricOutcome::Duplicate)
            .await;
    } else {
        record_ingest_metric_side_channel(&state, &metric_project, IngestMetricOutcome::Created)
            .await;
        if issue.status == IssueStatus::Ignored {
            record_ingest_metric_side_channel(
                &state,
                &metric_project,
                IngestMetricOutcome::SuppressedIgnored,
            )
            .await;
        }
    }

    info!(
        scope,
        request_id = %request_id,
        issue_id = %issue.id,
        duplicate = res.is_duplicate,
        count = issue.count,
        "ingest persisted"
    );

    // 11. 仅当新问题创建 (is_new) 或首次从 Resolved 状态回归 (is_regression_trigger) 时分发 Webhook，杜绝雪崩
    //     幂等命中不再触发通知（同一事件不重复通知）。
    if !res.is_duplicate && (res.is_new || res.is_regression_trigger) {
        if let Some(ref webhook_url) = state.webhook_url {
            let webhook_url = webhook_url.clone();
            let event_type = if res.is_new {
                "issue.created"
            } else {
                "issue.regression"
            };
            let webhook_payload = serde_json::json!({
                "event_type": event_type,
                "timestamp": chrono::Utc::now().timestamp(),
                "issue": {
                    "id": issue.id,
                    "fingerprint": issue.fingerprint,
                    "title": issue.title,
                    "culprit": issue.culprit,
                    "platform": issue.platform,
                    "count": issue.count,
                    "status": issue.status,
                    "project": issue.project,
                    "environment": issue.environment,
                    "level": issue.level,
                    "project_path": sanitized.extra.as_ref().and_then(|x| x.get("project_path")).and_then(|v| v.as_str()),
                },
                "latest_event": {
                    "id": event.id,
                    "message": sanitized.message,
                    "exception": sanitized.exception,
                    "breadcrumbs": sanitized.breadcrumbs,
                    "tags": sanitized.tags,
                    "extra": sanitized.extra,
                }
            });

            tokio::spawn(async move {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .build();
                if let Ok(client) = client {
                    let _ = client
                        .post(&webhook_url)
                        .json(&webhook_payload)
                        .send()
                        .await;
                }
            });
        }
    }

    let response = IngestResponse {
        result: if res.is_duplicate {
            "duplicate"
        } else {
            "created"
        },
        status: issue.status,
        issue_id: issue.id,
        event_id: event.event_key.clone().unwrap_or_else(|| event.id.clone()),
        fingerprint,
        count: issue.count,
        duplicate: res.is_duplicate,
        warnings,
    };

    let status_code = if res.is_duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status_code, Json(response)).into_response())
}

// ---------------------------------------------------------------------------
// issue 治理公共件（契约 `.dev-team/contract-issue-governance.md` FROZEN v1.2）
//
// 口径单一真相：400 文案逐处引用契约表内串；5xx 一律走既有 `internal_error()`
//（固定体 `Internal error`，DB 原文只进日志）。响应头名全部小写，值为 ASCII。
// ---------------------------------------------------------------------------

/// `C3.2`：列表 `limit` 缺省值（`0` → 1、`>100` → 100 由 clamp 保证）。
const ISSUE_LIST_DEFAULT_LIMIT: i64 = 50;
/// `C4.1`：事件分页 `limit` 缺省值。
const ISSUE_EVENTS_DEFAULT_LIMIT: i64 = 20;
/// `C3.2` / `C4.1`：分页 `limit` 上限（超出 clamp 到 100）。
const PAGINATION_MAX_LIMIT: i64 = 100;
/// `C4.1`：`cursor` 串长度硬上限（超过即 400，不做解码尝试）。
const ISSUE_EVENTS_CURSOR_MAX_CHARS: usize = 512;
/// `C2.3` / `amend v1.1 B-5`：批量归档 `ids` 去重后上限。
const ARCHIVE_MAX_IDS: usize = 1000;
/// `C2.3` / `amend v1.1 B-5`：单个 id 长度上限（字符数）。
const ARCHIVE_MAX_ID_CHARS: usize = 128;
/// `C2.3`：可归档状态白名单（亦为批量归档缺省值与自动 TTL 归档的状态集）。
const ARCHIVE_STATUS_WHITELIST: [&str; 2] = ["ignored", "resolved"];
/// `C5`：`level` 白名单（列表过滤与统计过滤共用）。
const ISSUE_LEVEL_WHITELIST: [&str; 4] = ["fatal", "error", "warning", "info"];
/// `C5`：`series` 点数上限（NFR `stats_series_max_points`）。
const STATS_SERIES_MAX_POINTS: i64 = 744;
/// `C5`：`bucket=hour` 允许的最大区间（7 天，超出 → 400）。
const STATS_HOUR_BUCKET_MAX_SPAN_DAYS: i64 = 7;
/// `C5`：`from` 缺省 = `to - 30d`。
const STATS_DEFAULT_WINDOW_DAYS: i64 = 30;
/// `C6.2`：治理计数单次写入超时（NFR `ingest_metrics_write_timeout_ms = 1000`）。
const INGEST_METRICS_WRITE_TIMEOUT: Duration = Duration::from_millis(1000);
/// base64url 字母表（RFC 4648 §5，无 padding；`C4.2`）。
const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Query 参数归一：去空白；空串视同缺省（契约各表「空串视同缺省」）。
fn governance_param(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(str::to_string)
}

/// `C2.3` / `C3.2` / `C4.1` / `C5` / `C6.1`：固定 400 文案（表内串原样）。
///
/// 响应体是**该串的 JSON 字符串**（`Content-Type: application/json`）：契约把文案写死为
/// 单一串，`L2-AT` 对抗套件同时断言 400 体可被 JSON 解析（`malformed_event_limit_matrix`）。
fn governance_bad_request(message: &'static str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::Value::String(message.to_string())),
    )
        .into_response()
}

/// 组装响应头（值为 ASCII 十进制/枚举/base64url，`HeaderValue::from_str` 不会失败；
/// 万一失败则该头静默跳过，绝不 500）。
fn governance_headers(entries: Vec<(&'static str, String)>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in entries {
        match HeaderValue::from_str(&value) {
            Ok(header_value) => {
                headers.insert(name, header_value);
            }
            // 契约 C3.3 要求值为 ASCII；非 ASCII（如非 ASCII project 名）无法进头部，
            // 记 warn 留痕（信息进日志、不改变响应体语义），绝不 5xx。
            Err(_) => warn!(header = name, "响应头值非 ASCII，已跳过该头"),
        }
    }
    headers
}

/// 单行事件 `created_at` 的**原始 RFC3339 串**（`C4.2` / `amend v1.1 B-2`）。
///
/// 直接取该行 JSON 序列化后的字符串，保证游标载荷与本页末行响应**逐字符一致**
///（禁止自行格式化、禁止截断到微秒/秒）。
pub(crate) fn event_created_at_raw(event: &Event) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|value| {
            value
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| event.created_at.to_rfc3339())
}

/// `C4.2`：base64url（无 padding）编码。
fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for chunk in input.chunks(3) {
        let second = *chunk.get(1).unwrap_or(&0);
        let third = *chunk.get(2).unwrap_or(&0);
        let bits = ((chunk[0] as u32) << 16) | ((second as u32) << 8) | third as u32;
        out.push(B64URL_ALPHABET[(bits >> 18) as usize & 63] as char);
        out.push(B64URL_ALPHABET[(bits >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[(bits >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[bits as usize & 63] as char);
        }
    }
    out
}

/// `C4.2`：base64url（无 padding）解码——非法字符/非法尾位一律 `None`（调用方 400）。
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(input.len());
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        } as u32;
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    // 无 padding 的 base64url：剩余位必须 < 6（排除 `len % 4 == 1`）且全为 0。
    if bits >= 6 || (accumulator & ((1 << bits) - 1)) != 0 {
        return None;
    }
    Some(out)
}

/// `C4.2`：把一行事件编码为不透明游标串（`{"created_at":"<原始串>","id":"<id>"}`）。
pub(crate) fn encode_events_cursor(event: &Event) -> Option<String> {
    let payload = json!({
        "created_at": event_created_at_raw(event),
        "id": event.id,
    });
    let raw = serde_json::to_vec(&payload).ok()?;
    Some(base64url_encode(&raw))
}

/// `C4.1`：解码并**严格校验**游标载荷。
///
/// 拒绝：长度 > 512 / 非 base64url / 非 UTF-8 / 非 JSON / 非对象 / 字段缺失 /
/// 字段类型不符 / 多出未知字段（含旧版 `created_at_micros` 载荷）。
pub(crate) fn decode_events_cursor(raw: &str) -> Option<IssueEventsCursor> {
    if raw.chars().count() > ISSUE_EVENTS_CURSOR_MAX_CHARS {
        return None;
    }
    let bytes = base64url_decode(raw)?;
    let text = String::from_utf8(bytes).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let object = value.as_object()?;
    if object.len() != 2 {
        return None;
    }
    Some(IssueEventsCursor {
        created_at: object.get("created_at")?.as_str()?.to_string(),
        id: object.get("id")?.as_str()?.to_string(),
    })
}

/// `C2.3`：单条归档/恢复的错误映射（`NotFound` → 404；其余 → 固定体 `Internal error`）。
fn map_issue_write_error(context: &'static str, err: RepositoryError) -> Response {
    match err {
        RepositoryError::NotFound(_) => (StatusCode::NOT_FOUND, "Issue not found").into_response(),
        other => internal_error(context, other).into_response(),
    }
}

/// `C2.3`：批量归档请求体校验（越界 → 400；文案按契约表写死）。
fn validate_archive_request(request: &IssueArchiveRequest) -> Result<(), &'static str> {
    // `statuses`：白名单仅 `ignored`/`resolved`；越界 / 重复 / 超过 2 项 → 同一文案。
    if let Some(statuses) = &request.statuses {
        let mut seen: Vec<&str> = Vec::new();
        for status in statuses {
            let status = status.trim();
            if !ARCHIVE_STATUS_WHITELIST.contains(&status) || seen.contains(&status) {
                return Err("Bad request: invalid statuses");
            }
            seen.push(status);
        }
        if seen.len() > ARCHIVE_STATUS_WHITELIST.len() {
            return Err("Bad request: invalid statuses");
        }
    }
    // `older_than_days`：负数 → 400。
    if let Some(days) = request.older_than_days {
        if days < 0 {
            return Err(BAD_REQUEST_BODY);
        }
    }
    // `ids`：单 id 长度 ≤ 128 字符；去重后 ≤ 1000 个（`amend v1.1 B-5`）。
    if let Some(ids) = &request.ids {
        if ids
            .iter()
            .any(|id| id.trim().chars().count() > ARCHIVE_MAX_ID_CHARS)
        {
            return Err("Bad request: invalid ids");
        }
        let mut deduped: Vec<&str> = Vec::new();
        for id in ids {
            let id = id.trim();
            if !id.is_empty() && !deduped.contains(&id) {
                deduped.push(id);
            }
        }
        if deduped.len() > ARCHIVE_MAX_IDS {
            return Err("Bad request: too many ids");
        }
    }
    Ok(())
}

/// `C2.3`：`?dry_run=` 查询串形态（`1/true/on` → true；`0/false/off`/空 → false；其他 → 400）。
fn dry_run_from_query(query: &Option<String>) -> Result<Option<bool>, &'static str> {
    let raw = match governance_param(query) {
        None => return Ok(None),
        Some(raw) => raw,
    };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Ok(Some(true)),
        "0" | "false" | "off" => Ok(Some(false)),
        _ => Err("Bad request: invalid dry_run"),
    }
}

/// `C3.2`：解析十进制整数 query 参数（空串视同缺省；非整数 → 400 固定文案）。
fn governance_i64_param(
    value: &Option<String>,
    invalid_message: &'static str,
) -> Result<Option<i64>, &'static str> {
    match governance_param(value) {
        None => Ok(None),
        Some(raw) => raw.parse::<i64>().map(Some).map_err(|_| invalid_message),
    }
}

/// `C5`：`GET /api/v1/stats` query 校验（非法值 → 400 固定文案；合法值交给仓储解析默认值）。
fn validate_stats_query(query: &IssueStatsQuery) -> Result<(), &'static str> {
    if let Some(level) = governance_param(&query.level) {
        if !ISSUE_LEVEL_WHITELIST.contains(&level.as_str()) {
            return Err("Bad request: invalid level");
        }
    }
    let to = match governance_param(&query.to) {
        None => Utc::now(),
        Some(raw) => DateTime::parse_from_rfc3339(&raw)
            .map_err(|_| "Bad request: invalid to")?
            .with_timezone(&Utc),
    };
    let from = match governance_param(&query.from) {
        None => to - chrono::Duration::days(STATS_DEFAULT_WINDOW_DAYS),
        Some(raw) => DateTime::parse_from_rfc3339(&raw)
            .map_err(|_| "Bad request: invalid from")?
            .with_timezone(&Utc),
    };
    if from > to {
        return Err("Bad request: invalid range");
    }
    let bucket = match governance_param(&query.bucket).as_deref() {
        None | Some("day") => StatsBucket::Day,
        Some("hour") => StatsBucket::Hour,
        Some(_) => return Err("Bad request: invalid bucket"),
    };
    if let Some(include_archived) = governance_param(&query.include_archived) {
        if !matches!(include_archived.as_str(), "0" | "1") {
            return Err("Bad request: invalid include_archived");
        }
    }
    if bucket == StatsBucket::Hour
        && (to - from) > chrono::Duration::days(STATS_HOUR_BUCKET_MAX_SPAN_DAYS)
    {
        return Err("Bad request: range too large for hour bucket");
    }
    // 空桶补 0 的闭区间点数上限（`stats_series_max_points = 744`）。
    let points = match bucket {
        StatsBucket::Day => (to.date_naive() - from.date_naive()).num_days() + 1,
        StatsBucket::Hour => {
            to.timestamp().div_euclid(3600) - from.timestamp().div_euclid(3600) + 1
        }
    };
    if points > STATS_SERIES_MAX_POINTS {
        return Err("Bad request: range too large");
    }
    Ok(())
}

/// `C5` 附加治理总计：把统计区间折算成治理指标支持的窗口（`24h|7d|30d`）。
fn governance_query_for_stats(
    query: &IssueStatsQuery,
    stats: &pony_sentry_core::models::IssueStatsResponse,
) -> IngestGovernanceQuery {
    let span = stats.range.to - stats.range.from;
    let window = if span <= chrono::Duration::hours(24) {
        "24h"
    } else if span <= chrono::Duration::days(7) {
        "7d"
    } else {
        "30d"
    };
    IngestGovernanceQuery {
        window: Some(window.to_string()),
        project: governance_param(&query.project),
        bucket: Some("day".to_string()),
    }
}

async fn handle_list_issues(
    State(state): State<AppState>,
    Query(q): Query<IssueQuery>,
) -> Result<Response, Response> {
    // `C3.2`：`status`/`level`/`archived` 非法枚举一律 400（修正 F5 静默忽略）。
    let status_enum = match governance_param(&q.status) {
        None => None,
        Some(raw) => Some(
            raw.parse::<IssueStatus>()
                .map_err(|_| governance_bad_request("Bad request: invalid status"))?,
        ),
    };
    let level = match governance_param(&q.level) {
        None => None,
        Some(raw) => {
            if !ISSUE_LEVEL_WHITELIST.contains(&raw.as_str()) {
                return Err(governance_bad_request("Bad request: invalid level"));
            }
            Some(raw)
        }
    };
    let archived = match governance_param(&q.archived).as_deref() {
        None | Some("exclude") => IssueArchiveMode::Exclude,
        Some("include") => IssueArchiveMode::Include,
        Some("only") => IssueArchiveMode::Only,
        Some(_) => return Err(governance_bad_request("Bad request: invalid archived")),
    };
    let envelope = match governance_param(&q.envelope).as_deref() {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(governance_bad_request("Bad request: invalid envelope")),
    };
    // `limit`：缺省 50、`0` → 1、`>100` → 100、负数/非整数 → 400。
    let limit = match governance_i64_param(&q.limit, "Bad request: invalid limit")
        .map_err(governance_bad_request)?
    {
        Some(value) if value < 0 => {
            return Err(governance_bad_request("Bad request: invalid limit"))
        }
        Some(value) => value.clamp(1, PAGINATION_MAX_LIMIT),
        None => ISSUE_LIST_DEFAULT_LIMIT,
    };
    let offset = match governance_i64_param(&q.offset, "Bad request: invalid offset")
        .map_err(governance_bad_request)?
    {
        Some(value) if value < 0 => {
            return Err(governance_bad_request("Bad request: invalid offset"))
        }
        Some(value) => value,
        None => 0,
    };

    let project = governance_param(&q.project);
    let environment = governance_param(&q.environment);
    let platform = governance_param(&q.platform);
    let release = governance_param(&q.release);

    let base_filter = IssueFilter {
        status: status_enum.clone(),
        platform: platform.clone(),
        release: release.clone(),
        project: project.clone(),
        environment: environment.clone(),
        level: level.clone(),
        archived,
        limit: None,
        offset: None,
    };
    // `C3.3`：`X-Total-Count` 与列表**同过滤条件**，不受 limit/offset 影响（先例 F9）。
    let total = state
        .repo
        .count_issues(base_filter.clone())
        .await
        .map_err(|err| internal_error("count_issues", err).into_response())?;
    let items = state
        .repo
        .list_issues(IssueFilter {
            limit: Some(limit),
            offset: Some(offset),
            ..base_filter
        })
        .await
        .map_err(|err| internal_error("list_issues", err).into_response())?;

    // 读侧 trace_id 透出（不新增列）：批量从各 issue 最近一条事件的已存 payload 派生，
    // 因此列表与详情共用同一份派生逻辑，且不引入 N+1 查询。
    let items = attach_trace_ids(&state, items).await;

    let has_more = offset + (items.len() as i64) < total;
    // `C3.3`：缺省/空串 project → `all`，否则回显原值。
    let project_filter = project.clone().unwrap_or_else(|| "all".to_string());
    let headers = governance_headers(vec![
        ("x-total-count", total.to_string()),
        ("x-limit", limit.to_string()),
        ("x-offset", offset.to_string()),
        ("x-has-more", has_more.to_string()),
        ("x-archived-mode", archive_mode_label(archived).to_string()),
        ("x-project-filter", project_filter),
    ]);

    // `C3.1`：默认裸数组；`envelope=1` 才切换为 `C3.4` 对象形态。
    let body = if envelope {
        json!(IssueListEnvelope {
            items,
            total,
            limit,
            offset,
            has_more,
            archived,
            filters: IssueListFiltersEcho {
                project,
                status: status_enum.map(|status| status.to_string()),
                level,
                environment,
                platform,
                release,
            },
        })
    } else {
        json!(items)
    };

    Ok((headers, Json(body)).into_response())
}

/// `C3.3` / `C3.4`：归档模式的线缆取值（同时也是 `envelope.archived` 的序列化值）。
fn archive_mode_label(mode: IssueArchiveMode) -> &'static str {
    match mode {
        IssueArchiveMode::Exclude => "exclude",
        IssueArchiveMode::Include => "include",
        IssueArchiveMode::Only => "only",
    }
}

/// `C6.2`：治理计数旁路（`warn_only_no_ingest_impact`）。
///
/// 独立 1000ms 超时（NFR `ingest_metrics_write_timeout_ms`）；失败/超时/丢计数只 `warn!`，
/// 带 `outcome` 与丢失计数，**绝不** `?` 传播、**绝不**影响 ingest 的响应体与状态码。
async fn record_ingest_metric_side_channel(
    state: &AppState,
    project: &str,
    outcome: IngestMetricOutcome,
) {
    let bucket_date = Utc::now().date_naive();
    let result = tokio::time::timeout(
        INGEST_METRICS_WRITE_TIMEOUT,
        state
            .repo
            .record_ingest_metric(bucket_date, project, outcome),
    )
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => warn!(
            scope = "ingest_metrics",
            outcome = ?outcome,
            project,
            lost = 1,
            error = %err,
            "治理计数写入失败（允许丢计数，不影响 ingest 响应）"
        ),
        Err(_) => warn!(
            scope = "ingest_metrics",
            outcome = ?outcome,
            project,
            lost = 1,
            timeout_ms = INGEST_METRICS_WRITE_TIMEOUT.as_millis() as u64,
            "治理计数写入超时（允许丢计数，不影响 ingest 响应）"
        ),
    }
}

async fn handle_list_projects(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut projects = state
        .repo
        .list_projects()
        .await
        .map_err(|err| internal_error("list_projects", err))?;

    projects.sort();
    projects.dedup();

    Ok(Json(projects))
}

/// 从事件载荷派生 `error_type`（契约 R2 的一级字段，事件级属性，不落 issues 表）：
/// 优先级 `payload.error_type` → `payload.exception.error_type`。
pub(crate) fn derived_error_type(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("error_type")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            payload
                .get("exception")
                .and_then(|e| e.get("error_type"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
        })
}

/// 从事件载荷派生 `trace_id`（读取时派生、不落库）：
/// 优先级 `payload.trace_id`（新上报一级字段）→ `payload.extra.trace_id`（历史形态）。
pub(crate) fn derived_trace_id(payload: &serde_json::Value) -> Option<String> {
    let pick = |value: Option<&serde_json::Value>| {
        value
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    pick(payload.get("trace_id"))
        .or_else(|| pick(payload.get("extra").and_then(|extra| extra.get("trace_id"))))
}

/// 读侧 `trace_id` 透出的批量填装（列表/详情共用）：一次 `latest_event_payloads` 往返，
/// 派生失败**只**让该字段落 `null`（键始终存在），绝不拖垮列表可用性。
async fn attach_trace_ids(state: &AppState, issues: Vec<Issue>) -> Vec<Issue> {
    if issues.is_empty() {
        return issues;
    }
    let issue_ids: Vec<String> = issues.iter().map(|issue| issue.id.clone()).collect();
    let payloads = match state.repo.latest_event_payloads(&issue_ids).await {
        Ok(payloads) => payloads,
        Err(err) => {
            warn!(
                scope = "issue_trace_id",
                error = %err,
                "最近事件载荷读取失败：trace_id 一律返回 null（列表其余字段不受影响）"
            );
            Vec::new()
        }
    };
    let trace_ids: BTreeMap<String, String> = payloads
        .into_iter()
        .filter_map(|(issue_id, payload)| {
            derived_trace_id(&payload).map(|trace_id| (issue_id, trace_id))
        })
        .collect();
    issues
        .into_iter()
        .map(|mut issue| {
            issue.trace_id = trace_ids.get(&issue.id).cloned();
            issue
        })
        .collect()
}

async fn handle_get_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let mut issue = state.repo.get_issue(&id).await.map_err(|err| match err {
        pony_sentry_core::RepositoryError::NotFound(_) => {
            (StatusCode::NOT_FOUND, "Issue not found".into())
        }
        other => internal_error("get_issue", other),
    })?;

    // 派生视图字段（`error_type` / `trace_id`，事件级属性）：同取最近一条事件的载荷，故只查一次。
    let latest_payload = match state.repo.get_events_for_issue(&id, 1).await {
        Ok(events) => events.first().map(|event| event.payload.clone()),
        Err(err) => {
            // 派生失败不得影响详情可用性：`trace_id` 落 null，`error_type` 按既有语义不注入。
            warn!(scope = "issue_derive", issue_id = %id, error = %err, "最近事件读取失败，派生字段留空");
            None
        }
    };
    issue.trace_id = latest_payload.as_ref().and_then(derived_trace_id);

    let mut value =
        serde_json::to_value(&issue).map_err(|err| internal_error("serialize_issue", err))?;
    if let Some(error_type) = latest_payload.as_ref().and_then(derived_error_type) {
        if let Some(obj) = value.as_object_mut() {
            obj.insert("error_type".to_string(), json!(error_type));
        }
    }

    Ok(Json(value))
}

async fn handle_update_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateIssueRequest>, JsonRejection>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // `F6`：PATCH 非法体统一 400 `Bad request`（不回显 serde 内部结构与合法枚举值）。
    let Json(body) = payload.map_err(json_rejection_response)?;
    let status = match body.status {
        Some(s) => s.parse::<IssueStatus>().map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                format!("{BAD_REQUEST_BODY}: invalid `status`"),
            )
        })?,
        None => {
            let current = state.repo.get_issue(&id).await.map_err(|err| match err {
                pony_sentry_core::RepositoryError::NotFound(_) => {
                    (StatusCode::NOT_FOUND, "Issue not found".to_string())
                }
                other => internal_error("get_issue_for_update", other),
            })?;
            current.status
        }
    };

    let updated = state
        .repo
        .update_issue_status(&id, status, body.assigned_to)
        .await
        .map_err(|err| match err {
            pony_sentry_core::RepositoryError::NotFound(_) => {
                (StatusCode::NOT_FOUND, "Issue not found".to_string())
            }
            other => internal_error("update_issue_status", other),
        })?;

    Ok(Json(updated))
}

/// `C4`：`GET /api/v1/issues/:id/events`（keyset 分页；默认裸数组，`envelope=1` 走信封）。
async fn handle_get_issue_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<IssueEventsQuery>,
) -> Result<Response, Response> {
    // `C4.1`：`limit` 缺省 20；`0`/负数 → 400；`>100` → clamp 100。
    let limit = match query.limit {
        Some(value) if value <= 0 => {
            return Err(governance_bad_request("Bad request: invalid limit"))
        }
        Some(value) => value.clamp(1, PAGINATION_MAX_LIMIT),
        None => ISSUE_EVENTS_DEFAULT_LIMIT,
    };
    let order = match governance_param(&query.order).as_deref() {
        None | Some("desc") => IssueEventsOrder::Desc,
        Some("asc") => IssueEventsOrder::Asc,
        Some(_) => return Err(governance_bad_request("Bad request: invalid order")),
    };
    let envelope = match governance_param(&query.envelope).as_deref() {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(governance_bad_request("Bad request: invalid envelope")),
    };
    let cursor = match governance_param(&query.cursor) {
        None => None,
        Some(raw) => Some(
            decode_events_cursor(&raw)
                .ok_or_else(|| governance_bad_request("Bad request: invalid cursor"))?,
        ),
    };

    // `C4.3` / `amend v1.1 B-4`：总行数与 cursor/limit 无关（翻页不重不漏的断言基准）。
    let total = state
        .repo
        .count_events_for_issue(&id)
        .await
        .map_err(|err| internal_error("count_events_for_issue", err).into_response())?;
    let events = state
        .repo
        .list_issue_events_page(&id, limit, cursor, order)
        .await
        .map_err(|err| internal_error("list_issue_events_page", err).into_response())?;

    // `X-Has-More` / `X-Next-Cursor`：`total` 是绝对总数，不能用于 keyset 判据；
    // 本页满额时以「末行 keyset 游标」探针确认是否还有下一页（`C4.4`：空页不下发游标）。
    let mut next_cursor: Option<String> = None;
    let has_more = match events.last() {
        Some(last) if events.len() as i64 == limit => {
            let probe = IssueEventsCursor {
                created_at: event_created_at_raw(last),
                id: last.id.clone(),
            };
            let more = !state
                .repo
                .list_issue_events_page(&id, 1, Some(probe), order)
                .await
                .map_err(|err| internal_error("list_issue_events_page_probe", err).into_response())?
                .is_empty();
            if more {
                next_cursor = encode_events_cursor(last);
            }
            more
        }
        _ => false,
    };

    let mut headers = vec![
        ("x-total-count", total.to_string()),
        ("x-limit", limit.to_string()),
        ("x-has-more", has_more.to_string()),
    ];
    if let Some(cursor) = &next_cursor {
        headers.push(("x-next-cursor", cursor.clone()));
    }
    let headers = governance_headers(headers);

    let body = if envelope {
        json!(IssueEventsEnvelope {
            items: events,
            next_cursor,
            has_more,
            limit,
            total,
        })
    } else {
        json!(events)
    };
    Ok((headers, Json(body)).into_response())
}

// ---------------------------------------------------------------------------
// issue 治理 handler（契约 `.dev-team/contract-issue-governance.md` FROZEN v1.2）
//
// 400 文案逐字取自契约表；5xx 一律 `internal_error()`（固定体 `Internal error`）。
// ---------------------------------------------------------------------------

/// `C2.3`：`POST /api/v1/issues/archive`（批量归档，body 见 [`IssueArchiveRequest`]）。
async fn handle_archive_issues(
    State(state): State<AppState>,
    Query(query): Query<IssueArchiveQuery>,
    payload: Result<Json<IssueArchiveRequest>, JsonRejection>,
) -> Result<Response, Response> {
    // 请求体不合法：`JsonRejection` 保留 413 的传输层语义，其余统一 400 `Bad request`。
    let Json(request) =
        payload.map_err(|rejection| json_rejection_response(rejection).into_response())?;
    validate_archive_request(&request).map_err(governance_bad_request)?;
    // `dry_run` 可由查询串（`?dry_run=1`）或请求体给出；请求体优先（`C2.3`）。
    let dry_run = match request.dry_run {
        Some(value) => value,
        None => dry_run_from_query(&query.dry_run)
            .map_err(governance_bad_request)?
            .unwrap_or(false),
    };
    let outcome = state
        .repo
        .archive_issues(&request, dry_run, Utc::now())
        .await
        .map_err(|err| internal_error("archive_issues", err).into_response())?;
    Ok(Json(outcome).into_response())
}

/// `C2.3`：`POST /api/v1/issues/:id/archive`（单条归档，幂等）。
async fn handle_archive_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let issue: Issue = state
        .repo
        .archive_issue(&id, Utc::now())
        .await
        .map_err(|err| map_issue_write_error("archive_issue", err))?;
    Ok(Json(issue).into_response())
}

/// `C2.3`：`POST /api/v1/issues/:id/unarchive`（单条恢复，幂等）。
async fn handle_unarchive_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    let issue: Issue = state
        .repo
        .unarchive_issue(&id)
        .await
        .map_err(|err| map_issue_write_error("unarchive_issue", err))?;
    Ok(Json(issue).into_response())
}

/// `C5`：`GET /api/v1/stats`（query 见 [`IssueStatsQuery`]）。
async fn handle_get_issue_stats(
    State(state): State<AppState>,
    Query(query): Query<IssueStatsQuery>,
) -> Result<Response, Response> {
    if let Err(message) = validate_stats_query(&query) {
        return Err(governance_bad_request(message));
    }
    let stats = state
        .repo
        .issue_stats(&query)
        .await
        .map_err(|err| internal_error("issue_stats", err).into_response())?;
    let mut body = serde_json::to_value(&stats)
        .map_err(|err| internal_error("serialize_issue_stats", err).into_response())?;

    // 附加治理总计（additive，非 C5 契约字段）：红相套件 `fresh_empty_database_stats_are_zero`
    // 要求 `/stats` 携带 `totals.received`。读失败只 `warn!` 并落零值，不改本接口主语义。
    let governance_query = governance_query_for_stats(&query, &stats);
    let totals: IngestGovernanceTotals =
        match state.repo.ingest_governance_stats(&governance_query).await {
            Ok(governance) => governance.totals,
            Err(err) => {
                warn!(error = %err, "stats.totals 治理总计读取失败，回落零值");
                IngestGovernanceTotals::default()
            }
        };
    if let (Some(object), Ok(totals)) = (body.as_object_mut(), serde_json::to_value(&totals)) {
        object.insert("totals".to_string(), totals);
    }
    Ok(Json(body).into_response())
}

/// `C6.1`：`GET /api/v1/ingest/stats`（query 见 [`IngestGovernanceQuery`]）。
async fn handle_get_ingest_stats(
    State(state): State<AppState>,
    Query(query): Query<IngestGovernanceQuery>,
) -> Result<Response, Response> {
    if let Some(window) = governance_param(&query.window) {
        if !matches!(window.as_str(), "24h" | "7d" | "30d") {
            return Err(governance_bad_request("Bad request: invalid window"));
        }
    }
    if let Some(bucket) = governance_param(&query.bucket) {
        if !matches!(bucket.as_str(), "day" | "hour") {
            return Err(governance_bad_request("Bad request: invalid bucket"));
        }
    }
    let stats = state
        .repo
        .ingest_governance_stats(&query)
        .await
        .map_err(|err| internal_error("ingest_governance_stats", err).into_response())?;
    Ok(Json(stats).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_match_requires_exact_value() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("abc", "abcd"));
        assert!(!token_matches("", "abc"));
    }

    #[test]
    fn derived_error_type_prefers_top_level_field() {
        let payload = json!({
            "error_type": "ValidationError",
            "exception": {"error_type": "ValueError"}
        });
        assert_eq!(
            derived_error_type(&payload).as_deref(),
            Some("ValidationError")
        );
    }

    #[test]
    fn derived_error_type_falls_back_to_exception() {
        let payload = json!({"exception": {"error_type": "ValueError"}});
        assert_eq!(derived_error_type(&payload).as_deref(), Some("ValueError"));
        assert_eq!(derived_error_type(&json!({})), None);
        assert_eq!(
            derived_error_type(&json!({"error_type": "  "})),
            None,
            "空白等价缺失"
        );
    }

    #[test]
    fn metrics_label_values_are_escaped() {
        assert_eq!(escape_label("a\"b"), "a\\\"b");
        assert_eq!(escape_label("a\\b"), "a\\\\b");
    }

    #[test]
    fn write_auth_allows_when_no_token_configured() {
        assert_eq!(
            check_write_auth(None, None, &HeaderMap::new()),
            AuthOutcome::Allowed,
            "未配置 token 时写入沿用既有放行语义（契约 R10.1 收窄版）"
        );
        assert_eq!(
            check_admin_auth(None, None, &HeaderMap::new()),
            AuthOutcome::NotConfigured,
            "未配置 token 时读/PATCH fail-closed（契约 R10.1）"
        );
    }

    #[test]
    fn admin_auth_prefers_admin_token_and_falls_back_to_client_token() {
        let mut headers = HeaderMap::new();
        headers.insert("x-admin-token", "admin-tok".parse().unwrap());
        assert_eq!(
            check_admin_auth(Some("admin-tok"), Some("client-tok"), &headers),
            AuthOutcome::Allowed
        );

        let mut client_headers = HeaderMap::new();
        client_headers.insert("authorization", "Bearer client-tok".parse().unwrap());
        assert_eq!(
            check_admin_auth(Some("admin-tok"), Some("client-tok"), &client_headers),
            AuthOutcome::Allowed,
            "CLIENT_TOKEN 亦可通过管理侧鉴权（契约 R10 矩阵）"
        );

        let mut bad = HeaderMap::new();
        bad.insert("x-admin-token", "nope".parse().unwrap());
        assert_eq!(
            check_admin_auth(Some("admin-tok"), Some("client-tok"), &bad),
            AuthOutcome::Unauthorized
        );
    }

    #[test]
    fn admin_auth_requires_token_when_only_client_token_configured() {
        assert_eq!(
            check_admin_auth(None, Some("client-tok"), &HeaderMap::new()),
            AuthOutcome::Unauthorized
        );
        assert_eq!(
            check_write_auth(Some("client-tok"), None, &HeaderMap::new()),
            AuthOutcome::Unauthorized,
            "配置 CLIENT_TOKEN 后匿名写入必须 401"
        );
    }
}
