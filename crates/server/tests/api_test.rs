use axum::http::StatusCode;
use axum_test::TestServer;
use pony_sentry_core::{create_pool, SqliteIssueRepository};
use pony_sentry_server::{create_app_with_state, AppState};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn test_ingest_and_agent_api_flow() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        webhook_url: None,
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    // 1. 模拟 Rust 端上报 panic 错误
    let rust_payload = json!({
        "platform": "rust",
        "release": "v0.1.0",
        "environment": "production",
        "message": "panic occurred at src/main.rs:12",
        "exception": {
            "error_type": "PanicPayload",
            "value": "explicit panic",
            "stacktrace": [
                {
                    "filename": "/home/user/app/src/main.rs",
                    "function": "main",
                    "lineno": 12,
                    "in_app": true
                }
            ]
        }
    });

    let res = server.post("/api/v1/ingest").json(&rust_payload).await;
    res.assert_status(StatusCode::CREATED);
    let json_body: serde_json::Value = res.json();
    let issue_id = json_body["issue_id"].as_str().unwrap().to_string();
    assert_eq!(json_body["count"], 1);
    assert_eq!(json_body["status"], "unresolved");

    // 2. 模拟 Vue SPA 端上报 Unhandled Promise Rejection
    let vue_payload = json!({
        "platform": "vue",
        "release": "v0.1.0",
        "environment": "production",
        "message": "TypeError: Cannot read properties of undefined (reading 'token')",
        "exception": {
            "error_type": "TypeError",
            "value": "Cannot read properties of undefined",
            "stacktrace": [
                {
                    "filename": "src/views/Dashboard.vue",
                    "function": "mounted",
                    "lineno": 45,
                    "in_app": true
                }
            ]
        }
    });
    let res_vue = server.post("/api/v1/ingest").json(&vue_payload).await;
    res_vue.assert_status(StatusCode::CREATED);

    // 3. Agent 调用 REST API 查询待处理的 Rust issues
    let list_res = server
        .get("/api/v1/issues?platform=rust&status=unresolved")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    list_res.assert_status(StatusCode::OK);
    let issues: Vec<serde_json::Value> = list_res.json();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["id"], issue_id);

    // 4. Agent 认领 issue (in_progress)
    let claim_res = server
        .patch(&format!("/api/v1/issues/{}", issue_id))
        .json(&json!({
            "status": "in_progress",
            "assigned_to": "agent-dev-lead"
        }))
        .add_header("x-admin-token", "test-admin-token")
        .await;
    claim_res.assert_status(StatusCode::OK);
    let claimed_issue: serde_json::Value = claim_res.json();
    assert_eq!(claimed_issue["status"], "in_progress");
    assert_eq!(claimed_issue["assigned_to"], "agent-dev-lead");

    // 5. Agent 完成修复，标记为 resolved
    let resolve_res = server
        .patch(&format!("/api/v1/issues/{}", issue_id))
        .json(&json!({
            "status": "resolved"
        }))
        .add_header("x-admin-token", "test-admin-token")
        .await;
    resolve_res.assert_status(StatusCode::OK);
    let resolved_issue: serde_json::Value = resolve_res.json();
    assert_eq!(resolved_issue["status"], "resolved");

    // 6. 新版本再度上报同一错误，自动触发 Regression
    let res_repeat = server.post("/api/v1/ingest").json(&rust_payload).await;
    res_repeat.assert_status(StatusCode::CREATED);
    let repeat_json: serde_json::Value = res_repeat.json();
    assert_eq!(repeat_json["status"], "regression");
    assert_eq!(repeat_json["count"], 2);
}

#[tokio::test]
async fn test_ingest_requires_client_token_when_configured() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    // 配置了 CLIENT_TOKEN 时必须校验
    let state = AppState {
        repo: repo.clone(),
        client_token: Some("test-secret-token".into()),
        webhook_url: None,
        admin_token: Some("test-admin-token".into()),
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    let payload = json!({
        "platform": "rust",
        "message": "auth test"
    });

    // 无 Token → 401
    let res_no_token = server.post("/api/v1/ingest").json(&payload).await;
    res_no_token.assert_status(StatusCode::UNAUTHORIZED);

    // 错误 Token → 401
    let res_bad_token = server
        .post("/api/v1/ingest")
        .add_header("x-client-token", "wrong-token")
        .json(&payload)
        .await;
    res_bad_token.assert_status(StatusCode::UNAUTHORIZED);

    // 正确 Token → 200
    let res_ok = server
        .post("/api/v1/ingest")
        .add_header("x-client-token", "test-secret-token")
        .json(&payload)
        .await;
    res_ok.assert_status(StatusCode::CREATED);
}

#[tokio::test]
async fn test_sql_injection_is_safely_parametrized() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        webhook_url: None,
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    // 插入一条测试数据
    server
        .post("/api/v1/ingest")
        .json(&json!({
            "platform": "rust",
            "message": "injection base",
            "exception": {
                "error_type": "TestError",
                "value": "base"
            }
        }))
        .await
        .assert_status(StatusCode::CREATED);

    // 尝试 SQL 注入 payload（URL 编码），参数化绑定后应安全返回 200 且为空结果
    let inject_res = server
        .get("/api/v1/issues?platform=%27%20OR%20%271%27%3D%271%27--")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    inject_res.assert_status(StatusCode::OK);
    let issues: Vec<serde_json::Value> = inject_res.json();
    assert_eq!(
        issues.len(),
        0,
        "SQL injection attempt must not return data"
    );

    // 契约 C3.2 / C7.3 B4：负 limit/offset → 400（旧行为「静默钳制」已由 B4 显式登记为 breaking）
    let neg_res = server
        .get("/api/v1/issues?limit=-5&offset=-10")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    neg_res.assert_status(StatusCode::BAD_REQUEST);
}

/// 项目维度端到端：extra.project_path → issue.project → 筛选与候选列表。
#[tokio::test]
async fn test_project_path_is_surfaced_and_filterable() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        webhook_url: None,
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    let server_ref = &server;
    let report = |error_type: &'static str, workspace: &'static str| async move {
        server_ref
            .post("/api/v1/ingest")
            .json(&json!({
                "platform": "vue",
                "release": "v1.0.0",
                "environment": "production",
                "message": error_type,
                "exception": {
                    "error_type": error_type,
                    "value": "boom",
                    "stacktrace": [{
                        "filename": "src/views/Dashboard.vue",
                        "function": "mounted",
                        "lineno": 45,
                        "in_app": true
                    }]
                },
                "extra": { "project_path": workspace }
            }))
            .await
    };

    report("ReferenceErrorA", "/home/dev/shop-web")
        .await
        .assert_status(StatusCode::CREATED);
    report("ReferenceErrorB", "/home/dev/blog-web")
        .await
        .assert_status(StatusCode::CREATED);

    // issue.project 暴露的是项目名（工作区末段），而非会随机器变化的绝对路径
    let issues: Vec<serde_json::Value> = server
        .get("/api/v1/issues")
        .add_header("x-admin-token", "test-admin-token")
        .await
        .json();
    let mut projects: Vec<&str> = issues
        .iter()
        .map(|i| i["project"].as_str().expect("project must be present"))
        .collect();
    // 列表按 last_seen_at DESC 排序，同毫秒写入时次序不定，这里只校验集合
    projects.sort_unstable();
    assert_eq!(projects, vec!["blog-web", "shop-web"]);

    // 筛选只返回目标项目
    let filtered: Vec<serde_json::Value> = server
        .get("/api/v1/issues?project=shop-web")
        .add_header("x-admin-token", "test-admin-token")
        .await
        .json();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["project"], "shop-web");

    // 下拉候选：去重排序
    let candidates: Vec<String> = server
        .get("/api/v1/projects")
        .add_header("x-admin-token", "test-admin-token")
        .await
        .json();
    assert_eq!(
        candidates,
        vec!["blog-web".to_string(), "shop-web".to_string()]
    );

    // 无工作区注入的事件不进入候选列表
    server
        .post("/api/v1/ingest")
        .json(&json!({ "platform": "python", "message": "no workspace here" }))
        .await
        .assert_status(StatusCode::CREATED);
    let after: Vec<String> = server
        .get("/api/v1/projects")
        .add_header("x-admin-token", "test-admin-token")
        .await
        .json();
    assert_eq!(after, vec!["blog-web".to_string(), "shop-web".to_string()]);
}

#[tokio::test]
async fn test_webhook_anti_avalanche_on_regression() {
    use axum::routing::post;
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static WEBHOOK_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    // 启动本地 mock webhook 接收服务器
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = mock_listener.local_addr().unwrap().port();
    let mock_app = Router::new().route(
        "/webhook",
        post(|| async {
            WEBHOOK_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }),
    );

    tokio::spawn(async move {
        axum::serve(mock_listener, mock_app).await.unwrap();
    });

    let webhook_url = format!("http://127.0.0.1:{mock_port}/webhook");

    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        client_token: None,
        webhook_url: Some(webhook_url),
        admin_token: Some("test-admin-token".into()),
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    let payload = json!({
        "platform": "rust",
        "message": "test panic for webhook avalanche prevention",
        "exception": {
            "error_type": "AvalanchePanic",
            "value": "boom",
            "stacktrace": []
        }
    });

    // 1. 首次上报：触发 1 次 issue.created Webhook
    let res = server.post("/api/v1/ingest").json(&payload).await;
    res.assert_status(StatusCode::CREATED);
    let body: serde_json::Value = res.json();
    let issue_id = body["issue_id"].as_str().unwrap().to_string();
    assert_eq!(body["count"], 1);

    // 等待异步 webhook tokio::spawn 完成（重试轮询，避免单机高负载时 sleep(50ms) 竞态）
    for _ in 0..20 {
        if WEBHOOK_CALL_COUNT.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        WEBHOOK_CALL_COUNT.load(Ordering::SeqCst),
        1,
        "初次创建应触发 1 次 Webhook"
    );

    // 2. 第二次上报：count=2，处于 unresolved，不触发 Webhook
    server
        .post("/api/v1/ingest")
        .json(&payload)
        .await
        .assert_status(StatusCode::CREATED);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        WEBHOOK_CALL_COUNT.load(Ordering::SeqCst),
        1,
        "未解决的后续事件不应重复触发 Webhook"
    );

    // 3. 将 issue 标记为 resolved
    pony_sentry_core::IssueRepository::update_issue_status(
        repo.as_ref(),
        &issue_id,
        pony_sentry_core::models::IssueStatus::Resolved,
        None,
    )
    .await
    .unwrap();

    // 4. 第三次上报：状态由 resolved 回归为 regression，必须触发第 2 次 Webhook
    server
        .post("/api/v1/ingest")
        .json(&payload)
        .await
        .assert_status(StatusCode::CREATED);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        WEBHOOK_CALL_COUNT.load(Ordering::SeqCst),
        2,
        "从 resolved 回归时必须触发 1 次 issue.regression Webhook"
    );

    // 5. 第四、五次上报：已处于 regression 状态，绝对不得再次触发 Webhook（防止雪崩）
    server
        .post("/api/v1/ingest")
        .json(&payload)
        .await
        .assert_status(StatusCode::CREATED);
    server
        .post("/api/v1/ingest")
        .json(&payload)
        .await
        .assert_status(StatusCode::CREATED);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        WEBHOOK_CALL_COUNT.load(Ordering::SeqCst),
        2,
        "在已回归状态下的持续涌入事件严禁重复触发 Webhook 雪崩"
    );
}

#[tokio::test]
async fn test_ingest_contract_diagnostics_and_synonym_resolution() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        webhook_url: None,
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    // 1. 上报 tags.service: "campus_collector" 异常消息
    let probe_payload = json!({
        "platform": "python",
        "environment": "dev",
        "message": "企业【测试企业】岗位【校园技术专家】门禁校验异常",
        "tags": {
            "company": "测试企业",
            "service": "campus_collector"
        }
    });
    let probe_resp = server.post("/api/v1/ingest").json(&probe_payload).await;
    probe_resp.assert_status(StatusCode::CREATED);
    let probe_json: serde_json::Value = probe_resp.json();
    let probe_issue_id = probe_json["issue_id"].as_str().unwrap();

    let issue_detail = server
        .get(&format!("/api/v1/issues/{}", probe_issue_id))
        .add_header("x-admin-token", "test-admin-token")
        .await;
    issue_detail.assert_status(StatusCode::OK);
    let issue_json: serde_json::Value = issue_detail.json();
    assert_eq!(issue_json["project"], "campus_collector");

    // 2. 上报 IPC 错误：遵循契约带 tags.project 与 command/source
    let ipc_payload = json!({
        "platform": "tauri",
        "environment": "dev",
        "release": "0.1.136",
        "message": "IPC command \"ask_cancel\" failed: control request cannot be consumed",
        "exception": {
            "error_type": "IpcCommandError",
            "value": "IPC command \"ask_cancel\" failed: control request cannot be consumed",
            "stacktrace": null
        },
        "tags": {
            "project": "my_desktop_app",
            "source": "tauri_safe_invoke",
            "command": "ask_cancel"
        }
    });
    let ipc_resp = server.post("/api/v1/ingest").json(&ipc_payload).await;
    ipc_resp.assert_status(StatusCode::CREATED);
    let ipc_json: serde_json::Value = ipc_resp.json();
    let ipc_issue_id = ipc_json["issue_id"].as_str().unwrap();
    assert!(
        ipc_json.get("warnings").is_none() || ipc_json["warnings"].as_array().unwrap().is_empty()
    );

    let ipc_issue_detail = server
        .get(&format!("/api/v1/issues/{}", ipc_issue_id))
        .add_header("x-admin-token", "test-admin-token")
        .await;
    ipc_issue_detail.assert_status(StatusCode::OK);
    let ipc_detail_json: serde_json::Value = ipc_issue_detail.json();
    assert_eq!(ipc_detail_json["project"], "my_desktop_app");
    assert_eq!(
        ipc_detail_json["culprit"],
        "tauri_safe_invoke in ask_cancel"
    );

    // 2.1 若上报仅有 IPC 错误但未带 project，服务端严禁盲猜，必须为 null 并返回 warning
    let unprojected_ipc_payload = json!({
        "platform": "tauri",
        "environment": "dev",
        "message": "IPC command \"ask_open\" failed",
        "exception": {
            "error_type": "IpcCommandError",
            "value": "IPC command \"ask_open\" failed",
            "stacktrace": null
        },
        "tags": {
            "source": "tauri_safe_invoke",
            "command": "ask_open"
        }
    });
    let unproj_resp = server
        .post("/api/v1/ingest")
        .json(&unprojected_ipc_payload)
        .await;
    unproj_resp.assert_status(StatusCode::CREATED);
    let unproj_json: serde_json::Value = unproj_resp.json();
    let unproj_warnings = unproj_json["warnings"]
        .as_array()
        .expect("warnings expected");
    assert!(unproj_warnings
        .iter()
        .any(|w| w.as_str().unwrap().contains("missing_project")));
    assert!(!unproj_warnings
        .iter()
        .any(|w| w.as_str().unwrap().contains("missing_culprit")));

    let unproj_detail: serde_json::Value = server
        .get(&format!(
            "/api/v1/issues/{}",
            unproj_json["issue_id"].as_str().unwrap()
        ))
        .add_header("x-admin-token", "test-admin-token")
        .await
        .json();
    assert_eq!(unproj_detail["project"], serde_json::Value::Null);

    // 3. 上报无项目与无栈的事件，验证 warnings 反馈
    let bare_payload = json!({
        "platform": "other",
        "message": "Something generic broke"
    });
    let bare_resp = server.post("/api/v1/ingest").json(&bare_payload).await;
    bare_resp.assert_status(StatusCode::CREATED);
    let bare_json: serde_json::Value = bare_resp.json();
    let warnings = bare_json["warnings"]
        .as_array()
        .expect("warnings should be present");
    assert!(warnings
        .iter()
        .any(|w| w.as_str().unwrap().contains("missing_project")));
    assert!(warnings
        .iter()
        .any(|w| w.as_str().unwrap().contains("missing_culprit")));
}

#[tokio::test]
async fn test_console_session_login_cookie_csrf_and_logout() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();

    let state = AppState {
        repo: repo.clone(),
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        webhook_url: None,
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let app = create_app_with_state(state);
    let server = TestServer::new(app).unwrap();

    // 先造一个可 PATCH 的 issue。
    let payload = json!({
        "platform": "rust",
        "release": "v0.1.0",
        "environment": "production",
        "message": "session csrf test",
        "exception": {"error_type": "SessionTestError"}
    });
    let created = server.post("/api/v1/ingest").json(&payload).await;
    created.assert_status(StatusCode::CREATED);
    let issue_id = created.json::<serde_json::Value>()["issue_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 错误 token 登录失败。
    let bad_login = server
        .post("/api/v1/auth/session")
        .json(&json!({"token": "wrong-token"}))
        .await;
    bad_login.assert_status(StatusCode::UNAUTHORIZED);

    // 正确 token 换取 HttpOnly + SameSite=Strict Cookie 和 CSRF token。
    let login = server
        .post("/api/v1/auth/session")
        .json(&json!({"token": "test-admin-token"}))
        .await;
    login.assert_status(StatusCode::OK);
    let set_cookie = login.header("set-cookie").to_str().unwrap().to_string();
    assert!(
        set_cookie.contains("HttpOnly"),
        "session cookie: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "session cookie: {set_cookie}"
    );
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let login_body = login.json::<serde_json::Value>();
    let csrf_token = login_body["csrf_token"].as_str().unwrap().to_string();
    assert!(login_body["expires_in"].as_u64().unwrap() >= 60);

    // Cookie 会话可读，且会话查询返回同一 CSRF token。
    let session = server
        .get("/api/v1/auth/session")
        .add_header("cookie", &cookie_pair)
        .await;
    session.assert_status(StatusCode::OK);
    assert_eq!(
        session.json::<serde_json::Value>()["csrf_token"]
            .as_str()
            .unwrap(),
        csrf_token
    );
    let list = server
        .get("/api/v1/issues")
        .add_header("cookie", &cookie_pair)
        .await;
    list.assert_status(StatusCode::OK);

    // Cookie 会话的 PATCH 必须带 CSRF；缺失 403、匹配则成功。
    let no_csrf = server
        .patch(&format!("/api/v1/issues/{issue_id}"))
        .json(&json!({"status": "resolved"}))
        .add_header("cookie", &cookie_pair)
        .await;
    no_csrf.assert_status(StatusCode::FORBIDDEN);
    assert_eq!(
        no_csrf.json::<serde_json::Value>()["error"]
            .as_str()
            .unwrap(),
        "csrf_invalid"
    );
    let with_csrf = server
        .patch(&format!("/api/v1/issues/{issue_id}"))
        .json(&json!({"status": "resolved"}))
        .add_header("cookie", &cookie_pair)
        .add_header("x-csrf-token", &csrf_token)
        .await;
    with_csrf.assert_status(StatusCode::OK);
    assert_eq!(with_csrf.json::<serde_json::Value>()["status"], "resolved");

    // 注销后旧 Cookie 立即失效。
    let logout = server
        .delete("/api/v1/auth/session")
        .add_header("cookie", &cookie_pair)
        .await;
    logout.assert_status(StatusCode::NO_CONTENT);
    let after_logout = server
        .get("/api/v1/issues")
        .add_header("cookie", &cookie_pair)
        .await;
    after_logout.assert_status(StatusCode::UNAUTHORIZED);
}

// ─────────────────────────────────────────────────────────────────────────────
// T6（L3-B 修复）：F1 错误原文泄漏 / F2 指标基数 / F6 PATCH rejection / F10 eval_status
// ─────────────────────────────────────────────────────────────────────────────

/// 文件型 SQLite 夹具：返回 server 与同一 pool（测试内可制造真实 DB 故障），Drop 时删库文件。
struct FileDbServer {
    server: TestServer,
    pool: pony_sentry_core::DatabasePool,
    path: std::path::PathBuf,
}

async fn file_db_server(tag: &str) -> FileDbServer {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "pony-sentry-{tag}-{}-{nanos}.db",
        std::process::id()
    ));
    let pool = create_pool(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool.clone()));
    repo.migrate().await.unwrap();
    let state = AppState {
        repo: repo.clone(),
        webhook_url: None,
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        metrics: std::sync::Arc::default(),
        metrics_token: None,
        sessions: Default::default(),
    };
    let server = TestServer::new(create_app_with_state(state)).unwrap();
    FileDbServer { server, pool, path }
}

impl Drop for FileDbServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("db-wal"));
        let _ = std::fs::remove_file(self.path.with_extension("db-shm"));
    }
}

/// `F1`：断言错误响应体只含通用文案，绝不回显 DB/serde 原文。
fn assert_no_internal_leak(raw: &str, context: &str) {
    for leak in [
        "Database error",
        "SQLITE",
        "sqlx",
        "no such table",
        "syntax error",
        "UNIQUE constraint",
        "expected value",
        "unknown variant",
    ] {
        assert!(
            !raw.contains(leak),
            "`{context}` 的响应体不得回显内部原文（命中 `{leak}`）：{raw}"
        );
    }
}

#[tokio::test]
async fn test_issue_endpoints_hide_db_error_text() {
    let fixture = file_db_server("f1-issue").await;
    // 制造真实 DB 故障（比 mock 更接近 L3-B 的「DB 锁/故障」场景）：直接删表。
    // `events` 与 `issues` 各自独立被查询，故两张表都要删，才能覆盖三条读路径。
    sqlx::query("DROP TABLE issues")
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("DROP TABLE events")
        .execute(&fixture.pool)
        .await
        .unwrap();

    let list = fixture
        .server
        .get("/api/v1/issues")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    list.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        list.text(),
        "Internal error",
        "F1：issue 列表 DB 故障必须只回 Internal error"
    );
    assert_no_internal_leak(&list.text(), "GET /api/v1/issues");

    let detail = fixture
        .server
        .get("/api/v1/issues/whatever")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    detail.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    assert_no_internal_leak(&detail.text(), "GET /api/v1/issues/:id");

    let events = fixture
        .server
        .get("/api/v1/issues/whatever/events")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    events.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    assert_no_internal_leak(&events.text(), "GET /api/v1/issues/:id/events");

    let projects = fixture
        .server
        .get("/api/v1/projects")
        .add_header("x-admin-token", "test-admin-token")
        .await;
    projects.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    assert_no_internal_leak(&projects.text(), "GET /api/v1/projects");
}

// ─────────────────────────────────────────────────────────────────────────────
// L3B-F11：`/metrics` 可选鉴权（`METRICS_TOKEN`）
// ─────────────────────────────────────────────────────────────────────────────

/// 带可选 `/metrics` 令牌的应用（`None` = 未配置，保持免鉴权）。
async fn metrics_server(metrics_token: Option<&str>) -> TestServer {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();
    let state = AppState {
        repo: repo.clone(),
        webhook_url: None,
        client_token: None,
        admin_token: Some("test-admin-token".into()),
        metrics: std::sync::Arc::default(),
        metrics_token: metrics_token.map(|token| token.to_string()),
        sessions: Default::default(),
    };
    TestServer::new(create_app_with_state(state)).unwrap()
}

#[tokio::test]
async fn test_metrics_stays_anonymous_when_token_not_configured() {
    // 默认模式（README / 探针现状）：未配置 METRICS_TOKEN → 免鉴权 200
    let server = metrics_server(None).await;
    let resp = server.get("/metrics").await;
    resp.assert_status(StatusCode::OK);
    assert!(
        resp.text().contains("pony_sentry_events_total"),
        "未配置令牌时 /metrics 必须保持既有输出"
    );
    // 空串等价未配置
    let server_empty = metrics_server(Some("")).await;
    server_empty
        .get("/metrics")
        .await
        .assert_status(StatusCode::OK);
}

#[tokio::test]
async fn test_metrics_requires_bearer_or_metrics_token_when_configured() {
    let server = metrics_server(Some("metrics-secret")).await;

    // 1) 无凭证 → 401 纯文本 Unauthorized
    let anonymous = server.get("/metrics").await;
    anonymous.assert_status(StatusCode::UNAUTHORIZED);
    assert_eq!(
        anonymous.text(),
        "Unauthorized",
        "F11：必须纯文本 `Unauthorized`"
    );

    // 2) 错误凭证 → 401（两种通道都覆盖）
    for (name, value) in [
        ("x-metrics-token", "wrong"),
        ("authorization", "Bearer wrong"),
        ("authorization", "metrics-secret"),
    ] {
        let denied = server.get("/metrics").add_header(name, value).await;
        denied.assert_status(StatusCode::UNAUTHORIZED);
        assert_eq!(
            denied.text(),
            "Unauthorized",
            "错误凭证 `{name}: {value}` 必须 401"
        );
    }

    // 3) 两种合法通道 → 200
    let via_header = server
        .get("/metrics")
        .add_header("x-metrics-token", "metrics-secret")
        .await;
    via_header.assert_status(StatusCode::OK);
    assert!(via_header.text().contains("pony_sentry_events_total"));

    let via_bearer = server
        .get("/metrics")
        .add_header("authorization", "Bearer metrics-secret")
        .await;
    via_bearer.assert_status(StatusCode::OK);
    assert!(via_bearer.text().contains("pony_sentry_events_total"));

    // 4) 鉴权仅作用于 /metrics，不影响其它端点
    server.get("/healthz").await.assert_status(StatusCode::OK);
    server
        .get("/api/v1/issues")
        .add_header("x-admin-token", "test-admin-token")
        .await
        .assert_status(StatusCode::OK);
}

// ─────────────────────────────────────────────────────────────────────────────
// 契约 v1.5（HTTP 侧）：I-01/I-02/M-04/W-05/I-04/I-06/M-03
// ─────────────────────────────────────────────────────────────────────────────
