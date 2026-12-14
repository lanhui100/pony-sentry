//! PostgreSQL 需求收集器实库回归：`0008` 迁移与 `FOR UPDATE` 并发分配 `seq_no`。
//!
//! 需要 `PONY_TEST_PG_URL` 指向一个**可写的临时测试库**；未设置时整组打印 `SKIP` 跳过
//! （与 `pg_repository_test.rs` 同口径，避免无 PG 宿主误报）。
//!
//! 每个用例在独立 schema 内执行 DROP + CREATE，可重复运行且互不污染。
//!
//! 覆盖目标（对应 ADR `2026-12-10-workspace-requirements-collector.md` 的 `Consequences`）：
//! 1. `0008` 双模迁移在 PG 上建出 `projects` / `project_tokens` / `requirements` /
//!    `requirement_events` 四表，列类型与双方言约定一致（`seq_no BIGINT`、JSON 列 `TEXT`、
//!    时间列 `TIMESTAMPTZ`），且可幂等重放并从存量 `issues.project` 回填工作区；
//! 2. 并发创建需求时 `seq_no` 严格连续且无重复——`SELECT ... FOR UPDATE` 锁项目行后
//!    `COALESCE(MAX(seq_no), 0) + 1` 不得产生 `23505` 唯一冲突或跳号。

use pony_sentry_core::{
    repository::{IssueRepository, NewEventRecord, RequirementRepository},
    requirements::{
        ActorType, CreateRequirementInput, CreateWorkspaceInput, RequirementFilter,
        RequirementKind, RequirementSource, TrustLevel,
    },
    PgIssueRepository,
};
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};

/// 为每个用例创建**独立 schema** 的连接池，避开并行用例 `migrate()` 的 PG 目录表竞态。
async fn isolated_pg_repo(schema: &str) -> Option<(PgIssueRepository, PgPool)> {
    let url = match std::env::var("PONY_TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => url,
        _ => {
            eprintln!("SKIP: PONY_TEST_PG_URL 未设置，跳过 PG 需求回归用例（{schema}）");
            return None;
        }
    };
    let base: PgConnectOptions = url.parse().expect("PONY_TEST_PG_URL 不是合法 PG 连接串");

    let admin_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .expect("连接 PONY_TEST_PG_URL 失败");
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&admin_pool)
        .await
        .expect("DROP SCHEMA 失败");
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin_pool)
        .await
        .expect("CREATE SCHEMA 失败");

    let scoped = base.options([("search_path", schema.to_string())]);
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect_with(scoped)
        .await
        .expect("连接隔离 schema 失败");
    let repo = PgIssueRepository::new(pool.clone());
    repo.migrate().await.expect("PG migrate 失败");
    Some((repo, pool))
}

fn new_requirement(slug: &str, title: String) -> CreateRequirementInput {
    CreateRequirementInput {
        project_slug: slug.to_string(),
        kind: RequirementKind::Bug,
        title,
        description: "并发回归".to_string(),
        priority: None,
        source: RequirementSource::WebConsole,
        trust_level: TrustLevel::TrustedInternal,
        reporter: None,
        context_json: json!({}),
        attachments_json: json!([]),
        linked_issue_id: None,
        acceptance_criteria: None,
        idempotency_key: None,
        actor_type: ActorType::Admin,
        actor_id: None,
    }
}

#[tokio::test]
async fn pg_0008_migration_creates_tables_idempotently_and_backfills_projects() {
    let Some((repo, pool)) = isolated_pg_repo("req_migration").await else {
        return;
    };

    // 1. 四张表全部落地，且列类型符合双方言约定。
    let rows = sqlx::query(
        "SELECT table_name, column_name, data_type
           FROM information_schema.columns
          WHERE table_schema = current_schema()
            AND table_name IN
                ('projects', 'project_tokens', 'requirements', 'requirement_events')",
    )
    .fetch_all(&pool)
    .await
    .expect("读取 information_schema 失败");

    let mut tables: Vec<String> = Vec::new();
    let mut seq_no_type = None;
    let mut context_type = None;
    let mut created_at_type = None;
    for row in &rows {
        let table: String = row.get("table_name");
        let column: String = row.get("column_name");
        let data_type: String = row.get("data_type");
        if !tables.contains(&table) {
            tables.push(table.clone());
        }
        if table == "requirements" && column == "seq_no" {
            seq_no_type = Some(data_type.clone());
        }
        if table == "requirements" && column == "context_json" {
            context_type = Some(data_type.clone());
        }
        if table == "requirements" && column == "created_at" {
            created_at_type = Some(data_type.clone());
        }
    }
    tables.sort();
    assert_eq!(
        tables,
        vec![
            "project_tokens".to_string(),
            "projects".to_string(),
            "requirement_events".to_string(),
            "requirements".to_string(),
        ],
        "0008 迁移未在 PG 建出全部四张表"
    );
    assert_eq!(
        seq_no_type.as_deref(),
        Some("bigint"),
        "PG seq_no 必须是 BIGINT"
    );
    assert_eq!(
        context_type.as_deref(),
        Some("text"),
        "JSON 列必须统一为 TEXT"
    );
    assert_eq!(
        created_at_type.as_deref(),
        Some("timestamp with time zone"),
        "PG 时间列必须是 TIMESTAMPTZ"
    );

    // 2. `seq_no` 唯一约束内联在表定义内（不依赖 CREATE UNIQUE INDEX）。
    let unique_row = sqlx::query(
        "SELECT COUNT(*) AS c
           FROM information_schema.table_constraints tc
          WHERE tc.table_schema = current_schema()
            AND tc.table_name = 'requirements'
            AND tc.constraint_type = 'UNIQUE'",
    )
    .fetch_one(&pool)
    .await
    .expect("读取表约束失败");
    let unique_count: i64 = unique_row.get("c");
    assert!(
        unique_count >= 1,
        "requirements 缺少 (project_slug, seq_no) UNIQUE 约束"
    );

    // 3. 幂等重放：再跑一遍 migrate 不报错，且能从存量 issues.project 回填工作区。
    repo.record_event_and_upsert_issue(NewEventRecord {
        fingerprint: "fp-pg-backfill-1",
        title: "Crash in job_copilot",
        culprit: None,
        platform: "python",
        release: None,
        environment: Some("production"),
        project: Some("job_copilot"),
        app: None,
        namespace: None,
        component: None,
        level: "error",
        source_kind: None,
        event_key: None,
        payload: json!({"message": "boom"}),
        occurred_at: None,
    })
    .await
    .expect("写入 issue 失败");
    repo.migrate().await.expect("migrate 幂等重放失败");

    let workspaces = repo.list_workspaces().await.expect("list_workspaces 失败");
    let backfilled = workspaces
        .iter()
        .find(|w| w.slug == "job_copilot")
        .expect("存量 issues.project 未回填入 projects 表");
    assert!(
        !backfilled.display_name.is_empty(),
        "回填的 display_name 不应为空"
    );

    // 4. 迁移后需求写入路径可用（证明 0008 建表结果被仓储实现正确使用）。
    repo.create_workspace(CreateWorkspaceInput {
        slug: "migrated".to_string(),
        display_name: "Migrated".to_string(),
        repo_url: None,
        description: None,
    })
    .await
    .expect("create_workspace 失败");
    let created = repo
        .create_requirement(new_requirement("migrated", "首个需求".to_string()))
        .await
        .expect("create_requirement 失败");
    assert_eq!(created.seq_no, 1, "新项目首个需求 seq_no 必须从 1 开始");
}

#[tokio::test]
async fn pg_concurrent_create_requirement_allocates_contiguous_seq_no() {
    let Some((repo, _pool)) = isolated_pg_repo("req_concurrency").await else {
        return;
    };

    repo.create_workspace(CreateWorkspaceInput {
        slug: "conc".to_string(),
        display_name: "Concurrency".to_string(),
        repo_url: None,
        description: None,
    })
    .await
    .expect("create_workspace 失败");

    const CONCURRENCY: usize = 16;
    let repo = std::sync::Arc::new(repo);
    let mut handles = Vec::new();
    for i in 0..CONCURRENCY {
        let r = repo.clone();
        handles.push(tokio::spawn(async move {
            r.create_requirement(new_requirement("conc", format!("并发需求 {i}")))
                .await
                .unwrap_or_else(|e| panic!("并发创建需求失败（索引 {i}）: {e}"))
                .seq_no
        }));
    }

    let mut seqs = Vec::new();
    for handle in handles {
        seqs.push(handle.await.expect("并发任务 panic"));
    }
    seqs.sort_unstable();

    let expected: Vec<i64> = (1..=CONCURRENCY as i64).collect();
    assert_eq!(seqs, expected, "并发分配 seq_no 必须连续且无重复/跳号");

    let filter = RequirementFilter {
        project_slug: "conc".to_string(),
        ..Default::default()
    };
    let total = repo
        .count_requirements(filter.clone())
        .await
        .expect("count_requirements 失败");
    assert_eq!(total, CONCURRENCY as i64, "并发创建落库条数与请求数不一致");

    let listed = repo
        .list_requirements(filter)
        .await
        .expect("list_requirements 失败");
    let mut listed_seqs: Vec<i64> = listed.iter().map(|r| r.seq_no).collect();
    listed_seqs.sort_unstable();
    assert_eq!(
        listed_seqs, expected,
        "读回的需求 seq_no 集合与分配结果不一致"
    );

    let mut ids: Vec<&str> = listed.iter().map(|r| r.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), CONCURRENCY, "并发创建出现重复需求 id");
}
