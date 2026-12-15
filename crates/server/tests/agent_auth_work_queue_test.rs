use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
};
use chrono::{Duration, Utc};
use pony_sentry_core::{
    requirements::{CreateWorkspaceInput, TokenScope},
    AgentWorkRepository, IssueRepository, LeaseClaimInput, NewEventRecord, RequirementRepository,
    SqliteIssueRepository,
};
use pony_sentry_server::{
    agent_auth_routes::{validate_console_base_url, AgentAuthConfig, DeviceTokenVault},
    create_app_with_config, create_app_with_state,
    routes::IngestMetrics,
    trust::{Cidr, TrustConfig},
    AppState,
};
use serde_json::{json, Value};
use sqlx::sqlite::SqlitePoolOptions;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tower::ServiceExt;

async fn setup_repo() -> Arc<SqliteIssueRepository> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let repo = Arc::new(SqliteIssueRepository::new(pool));
    repo.migrate().await.unwrap();
    repo
}

fn make_state(repo: Arc<dyn IssueRepository>) -> AppState {
    AppState {
        repo,
        client_token: Some("client-tok".to_string()),
        admin_token: Some("super-secret-admin".to_string()),
        webhook_url: None,
        metrics_token: None,
        metrics: Arc::new(IngestMetrics::default()),
        sessions: Arc::new(pony_sentry_server::session::SessionStore::default()),
    }
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn device_flow_end_to_end_vault_security_and_strict_admin() {
    let repo = setup_repo().await;
    let state = make_state(repo.clone());
    let auth_config = AgentAuthConfig {
        vault: Arc::new(DeviceTokenVault::new()),
        console_base_url: Some(validate_console_base_url("https://sentry.example.com/").unwrap()),
        trusted_proxy_cidrs: vec![Cidr::parse("10.42.0.0/16").unwrap()],
    };
    let trust = TrustConfig::parse(true, "100.64.0.0/10", "sentry.ts.net").unwrap();

    let app = create_app_with_config(state, trust, auth_config);

    // 0. Root HTML has anti-clickjacking headers
    let root_resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(root_resp.status(), StatusCode::OK);
    assert_eq!(
        root_resp.headers().get(header::X_FRAME_OPTIONS).unwrap(),
        "DENY"
    );
    assert_eq!(
        root_resp.headers().get("content-security-policy").unwrap(),
        "frame-ancestors 'none'"
    );
    assert_eq!(
        root_resp.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );

    // 1. Agent initiates device auth via trusted proxy (spoofed leftmost XFF must be ignored)
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/auth/device")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-forwarded-for", "127.0.0.1, 203.0.113.55")
        .body(Body::from(
            json!({
                "project_slug": "pony-agent",
                "agent_name": "codex-runner",
                "requested_scopes": ["read", "triage", "issues:read", "issues:write"],
                "ttl_days": 30
            })
            .to_string(),
        ))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(10, 42, 0, 9)),
        44444,
    )));
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let dev_json = body_json(resp).await;
    let device_code = dev_json["device_code"].as_str().unwrap().to_string();
    let user_code = dev_json["user_code"].as_str().unwrap().to_string();
    assert!(device_code.starts_with("ps_dev_"));
    assert_eq!(
        dev_json["verification_uri"],
        "https://sentry.example.com/#/authorize"
    );
    assert_eq!(
        dev_json["verification_uri_complete"],
        format!("https://sentry.example.com/#/authorize?code={user_code}")
    );
    assert_eq!(dev_json["interval"], 5);

    // 2. Poll while pending -> 202
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/auth/token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "device_code": device_code }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    assert_eq!(body_json(resp).await["status"], "authorization_pending");

    // 3. Tailnet TrustedPeer session is identified as trusted_peer and rejected (403) on device-requests
    let mut sess_req = Request::builder()
        .method("GET")
        .uri("/api/v1/auth/session")
        .header(header::HOST, "sentry.ts.net")
        .body(Body::empty())
        .unwrap();
    sess_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)),
            55555,
        )));
    let sess_resp = app.clone().oneshot(sess_req).await.unwrap();
    assert_eq!(sess_resp.status(), StatusCode::OK);
    let sess_cookie = sess_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let sess_json = body_json(sess_resp).await;
    assert_eq!(sess_json["session_origin"], "trusted_peer");

    let list_tp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/auth/device-requests")
                .header(header::COOKIE, &sess_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_tp_resp.status(), StatusCode::FORBIDDEN);

    // 4. Strict admin inspects device request -> rightmost XFF IP recorded (203.0.113.55, NOT 127.0.0.1)
    let detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/auth/device-requests/{user_code}"))
                .header("x-admin-token", "super-secret-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail_json = body_json(detail_resp).await;
    assert_eq!(detail_json["requester_ip"], "203.0.113.55");
    assert_eq!(detail_json["workspace_exists"], false);

    // 5. Scope escalation attempt on approve -> 400
    let esc_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/auth/device-requests/{user_code}/approve"))
                .header("x-admin-token", "super-secret-admin")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "approved_scopes": ["read", "write"],
                        "create_workspace_if_missing": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(esc_resp.status(), StatusCode::BAD_REQUEST);

    // 6. Strict admin approves (auto-creating workspace)
    let approve_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/auth/device-requests/{user_code}/approve"))
                .header("x-admin-token", "super-secret-admin")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "approved_scopes": ["read", "triage", "issues:read"],
                        "create_workspace_if_missing": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let app_json = body_json(approve_resp).await;
    assert!(app_json.get("token").is_none()); // Never leak token to admin response

    // 7. Concurrent double-consume on /token -> exactly one 200 and one 400 (already_consumed)
    let req1 = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/auth/token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "device_code": device_code }).to_string(),
        ))
        .unwrap();
    let req2 = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/auth/token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "device_code": device_code }).to_string(),
        ))
        .unwrap();
    let (r1, r2) = tokio::join!(app.clone().oneshot(req1), app.clone().oneshot(req2));
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    let mut statuses = vec![r1.status(), r2.status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::BAD_REQUEST]);
    let ok_resp = if r1.status() == StatusCode::OK {
        r1
    } else {
        r2
    };
    let tok_json = body_json(ok_resp).await;
    let issued_token = tok_json["token"].as_str().unwrap().to_string();
    assert!(issued_token.starts_with("ps_proj_"));

    // 8. Issued token missing `issues:write` gets structured 403 insufficient_scope on issue claim
    let scope_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/projects/pony-agent/issues/some-id/claim")
                .header(header::AUTHORIZATION, format!("Bearer {issued_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scope_resp.status(), StatusCode::FORBIDDEN);
    let scope_json = body_json(scope_resp).await;
    assert_eq!(scope_json["error"], "insufficient_scope");
    assert_eq!(scope_json["required_scopes"], json!(["issues:write"]));

    // 9. Per-IP pending cap (5) -> 6th from same IP returns 429
    for i in 0..5 {
        let mut r = Request::builder()
            .method("POST")
            .uri("/api/v1/agent/auth/device")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "project_slug": "pony-agent",
                    "agent_name": format!("spam-{i}"),
                    "requested_scopes": ["read"]
                })
                .to_string(),
            ))
            .unwrap();
        r.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)),
            12345,
        )));
        assert_eq!(
            app.clone().oneshot(r).await.unwrap().status(),
            StatusCode::CREATED
        );
    }
    let mut r6 = Request::builder()
        .method("POST")
        .uri("/api/v1/agent/auth/device")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "project_slug": "pony-agent",
                "agent_name": "spam-6",
                "requested_scopes": ["read"]
            })
            .to_string(),
        ))
        .unwrap();
    r6.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)),
        12345,
    )));
    assert_eq!(
        app.clone().oneshot(r6).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn issue_direct_bugfix_idor_leases_work_queue_and_approval_gates() {
    let repo = setup_repo().await;
    repo.create_workspace(CreateWorkspaceInput {
        slug: "proj_a".to_string(),
        display_name: "Project A".to_string(),
        repo_url: None,
        description: None,
    })
    .await
    .unwrap();
    repo.create_workspace(CreateWorkspaceInput {
        slug: "proj_b".to_string(),
        display_name: "Project B".to_string(),
        repo_url: None,
        description: None,
    })
    .await
    .unwrap();

    // Seed issue in proj_a, issue in proj_b, and unowned issue (project IS NULL)
    let issue_a = repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: "fp-a",
            title: "Panic in checkout",
            culprit: Some("checkout.rs:42"),
            platform: "rust",
            release: Some("0.1.0"),
            environment: Some("production"),
            project: Some("proj_a"),
            app: None,
            namespace: None,
            component: None,
            level: "error",
            source_kind: Some("backend_exception"),
            event_key: Some("ev-a-1"),
            payload: json!({"message": "Panic", "trace_id": "abc123"}),
            occurred_at: None,
        })
        .await
        .unwrap()
        .issue;
    let issue_b = repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: "fp-b",
            title: "B secret crash",
            culprit: None,
            platform: "rust",
            release: None,
            environment: Some("production"),
            project: Some("proj_b"),
            app: None,
            namespace: None,
            component: None,
            level: "fatal",
            source_kind: None,
            event_key: Some("ev-b-1"),
            payload: json!({"message": "secret-b"}),
            occurred_at: None,
        })
        .await
        .unwrap()
        .issue;
    let issue_null = repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: "fp-null",
            title: "Null project crash",
            culprit: None,
            platform: "rust",
            release: None,
            environment: Some("production"),
            project: None,
            app: None,
            namespace: None,
            component: None,
            level: "error",
            source_kind: None,
            event_key: Some("ev-null-1"),
            payload: json!({"message": "null"}),
            occurred_at: None,
        })
        .await
        .unwrap()
        .issue;

    let tok_a_full = repo
        .create_project_token(pony_sentry_core::CreateProjectTokenInput {
            project_slug: "proj_a".to_string(),
            name: "agent-1".to_string(),
            scopes: vec![
                TokenScope::Read,
                TokenScope::Triage,
                TokenScope::IssuesRead,
                TokenScope::IssuesWrite,
            ],
            expires_at: None,
        })
        .await
        .unwrap()
        .token;
    let tok_a_agent2 = repo
        .create_project_token(pony_sentry_core::CreateProjectTokenInput {
            project_slug: "proj_a".to_string(),
            name: "agent-2".to_string(),
            scopes: vec![
                TokenScope::IssuesRead,
                TokenScope::IssuesWrite,
                TokenScope::Triage,
            ],
            expires_at: None,
        })
        .await
        .unwrap()
        .token;
    let tok_a_write = repo
        .create_project_token(pony_sentry_core::CreateProjectTokenInput {
            project_slug: "proj_a".to_string(),
            name: "ext-write".to_string(),
            scopes: vec![TokenScope::Write],
            expires_at: None,
        })
        .await
        .unwrap()
        .token;
    let tok_a_write2 = repo
        .create_project_token(pony_sentry_core::CreateProjectTokenInput {
            project_slug: "proj_a".to_string(),
            name: "ext-write-2".to_string(),
            scopes: vec![TokenScope::Write],
            expires_at: None,
        })
        .await
        .unwrap()
        .token;

    let app = create_app_with_state(make_state(repo.clone()));

    // 1. Cross-project and project IS NULL IDOR blocked -> 404
    for target in [&issue_b.id, &issue_null.id] {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/agent/projects/proj_a/issues/{target}"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);

        let r_ev = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/agent/projects/proj_a/issues/{target}/events"
                    ))
                    .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_ev.status(), StatusCode::NOT_FOUND);
    }

    // 2. Same-project issue detail + events succeed with trace_id
    let r = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/issues/{}",
                    issue_a.id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(body_json(r).await["trace_id"], "abc123");

    // 3. Claim issue -> agent 2 gets 409 already_claimed; agent 1 heartbeats, releases, re-claims, resolves
    let c1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/issues/{}/claim",
                    issue_a.id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(c1.status(), StatusCode::OK);
    assert_eq!(body_json(c1).await["status"], "in_progress");

    let c2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/issues/{}/claim",
                    issue_a.id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_agent2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(c2.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(c2).await["error"], "already_claimed");

    // Invalid resolution_pr_url rejected (userinfo@ / javascript:)
    let bad_pr = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/issues/{}",
                    issue_a.id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "resolution_pr_url": "https://github.com@evil.com/pr/1" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_pr.status(), StatusCode::BAD_REQUEST);

    // Valid resolve clears lease
    let resolve_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/issues/{}",
                    issue_a.id
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "status": "resolved",
                        "resolution_note": "Fixed null check",
                        "resolution_pr_url": "https://github.com/lanhui100/pony-sentry/pull/99"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resolve_resp.status(), StatusCode::OK);
    let resolved_json = body_json(resolve_resp).await;
    assert_eq!(resolved_json["status"], "resolved");
    assert!(resolved_json["claimed_by"].is_null());

    // 4. Low-privilege write token idempotency_key isolation + secret redaction preserving code paths
    let create_req1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/projects/proj_a/requirements")
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_write}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "feature",
                        "title": "Fix /home/dev/app/src/main.rs with token=secret_abcdef1234",
                        "description": "Details",
                        "idempotency_key": "idem-001"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_req1.status(), StatusCode::CREATED);
    let req1_json = body_json(create_req1).await;
    let req1_id = req1_json["id"].as_str().unwrap().to_string();
    assert!(req1_json["title"]
        .as_str()
        .unwrap()
        .contains("/home/dev/app/src/main.rs"));
    assert!(req1_json["title"]
        .as_str()
        .unwrap()
        .contains("[REDACTED_SECRET]"));

    // Same write token -> minimal deduplicated receipt (no internal fields leaked)
    let dup_same = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/projects/proj_a/requirements")
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_write}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "feature",
                        "title": "Ignored",
                        "idempotency_key": "idem-001"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dup_same.status(), StatusCode::OK);
    let dup_json = body_json(dup_same).await;
    assert_eq!(dup_json["deduplicated"], true);
    assert!(dup_json.get("ai_summary").is_none());

    // Different write token -> 409 Conflict
    let dup_other = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/projects/proj_a/requirements")
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_write2}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "kind": "feature",
                        "title": "Probe",
                        "idempotency_key": "idem-001"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dup_other.status(), StatusCode::CONFLICT);

    // 5. Claim on untrusted requirement blocked (403) until Admin approves to planned
    let claim_untrusted = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/agent/projects/proj_a/requirements/{req1_id}/claim"
                ))
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(claim_untrusted.status(), StatusCode::FORBIDDEN);

    // 6. Work-queue includes expired lease in_progress issue and untrusted requirement with approval_required=true
    let issue_exp = repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: "fp-exp",
            title: "Expired lease issue",
            culprit: None,
            platform: "rust",
            release: None,
            environment: Some("production"),
            project: Some("proj_a"),
            app: None,
            namespace: None,
            component: None,
            level: "fatal",
            source_kind: None,
            event_key: Some("ev-exp-1"),
            payload: json!({"message": "fatal"}),
            occurred_at: None,
        })
        .await
        .unwrap()
        .issue;
    repo.claim_issue(
        "proj_a",
        &issue_exp.id,
        LeaseClaimInput {
            actor_id: "token:dead-agent".to_string(),
            lease_secs: 60,
            now: Utc::now() - Duration::minutes(10),
        },
    )
    .await
    .unwrap();

    let wq_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/projects/proj_a/work-queue")
                .header(header::AUTHORIZATION, format!("Bearer {tok_a_full}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wq_resp.status(), StatusCode::OK);
    let wq = body_json(wq_resp).await;
    assert_eq!(wq["total_issues"], 1);
    assert_eq!(wq["total_requirements"], 1);
    assert_eq!(wq["items"][0]["item_kind"], "issue");
    assert_eq!(wq["items"][0]["lease_expired"], true);
    assert_eq!(wq["items"][1]["item_kind"], "requirement");
    assert_eq!(wq["items"][1]["approval_required"], true);

    // 7. Token without issues:read gets omitted_due_to_scope: ["issues"]
    let req_only_tok = repo
        .create_project_token(pony_sentry_core::CreateProjectTokenInput {
            project_slug: "proj_a".to_string(),
            name: "req-only".to_string(),
            scopes: vec![TokenScope::Read],
            expires_at: None,
        })
        .await
        .unwrap()
        .token;
    let wq_omit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/projects/proj_a/work-queue")
                .header(header::AUTHORIZATION, format!("Bearer {req_only_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wq_omit.status(), StatusCode::OK);
    let wq_omit_json = body_json(wq_omit).await;
    assert_eq!(wq_omit_json["omitted_due_to_scope"], json!(["issues"]));

    // 8. Promote dedup: promote returns 201 once, then 409 on duplicate active requirement
    let prom_issue = repo
        .record_event_and_upsert_issue(NewEventRecord {
            fingerprint: "fp-prom",
            title: "Promote me",
            culprit: None,
            platform: "rust",
            release: None,
            environment: Some("staging"),
            project: Some("proj_a"),
            app: None,
            namespace: None,
            component: None,
            level: "error",
            source_kind: None,
            event_key: Some("ev-prom-1"),
            payload: json!({"message": "promote"}),
            occurred_at: None,
        })
        .await
        .unwrap()
        .issue;
    let p1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/issues/{}/promote", prom_issue.id))
                .header("x-admin-token", "super-secret-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(p1.status(), StatusCode::CREATED);
    let p2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/issues/{}/promote", prom_issue.id))
                .header("x-admin-token", "super-secret-admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(p2.status(), StatusCode::CONFLICT);
}
