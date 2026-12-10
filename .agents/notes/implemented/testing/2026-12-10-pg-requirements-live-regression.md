# Agent Note: PostgreSQL 需求收集器实库回归（0008 迁移 + FOR UPDATE 并发 seq_no）

Status: implemented

## Problem

`0008_workspaces_and_requirements.sql` 的双模迁移与 `PgIssueRepository::create_requirement` 的
`SELECT ... FOR UPDATE` 锁项目行分配 `seq_no`，此前只有 SQLite 侧的自动化证据：
`crates/core/tests/requirements_storage_test.rs` 的
`concurrent_create_requirement_allocates_contiguous_seq_no` 跑的是 `SqliteIssueRepository`，
PG 路径（`crates/core/src/pg_requirements.rs:461`）在 CI 里从未被执行过。

同时 `crates/core/tests/pg_repository_test.rs` / `pg_api_duplicate_test.rs` / `trace_id_read_test.rs`
只在 `PONY_TEST_PG_URL` 存在时执行，缺失即打印 `SKIP` 并返回。于是「PG 全绿」有两种廉价假象：
① 没设环境变量时批量 `SKIP` 而 `cargo test` 仍退出 0；② 仓库里没有任何 `#[ignore]` 用例，
跑 `cargo test -- --ignored` 会筛出 0 个测试、同样退出 0 —— 命令跑通与验证成立无关。

缺少实库回归的直接代价是：迁移语句类型漂移（`seq_no` / JSON 列 / 时间列）和并发 `seq_no` 冲突
（`23505` 或跳号）只会在生产库首次启动时才暴露。

## Decision

新增 `crates/core/tests/pg_requirements_test.rs`，与既有 PG 用例同口径（`PONY_TEST_PG_URL`
未设置时打印 `SKIP` 跳过，不写 `#[ignore]`；每例 DROP + CREATE 独立 schema 隔离，schema 名避开
PG 保留前缀 `pg_`），并把两条判据做进 CI 可跑的断言：

1. `pg_0008_migration_creates_tables_idempotently_and_backfills_projects`：断言四表落地、
   `requirements.seq_no = bigint`、JSON 列 `= text`、`created_at = timestamp with time zone`、
   `requirements` 存在 `UNIQUE` 约束；随后写入一条带 `project` 的 issue 并 **重放** `migrate()`，
   断言 `issues.project` 被回填进 `projects`，且新项目首个需求 `seq_no == 1`。
2. `pg_concurrent_create_requirement_allocates_contiguous_seq_no`：16 个并发任务同时
   `create_requirement`，断言分配到的 `seq_no` 排序后恰为 `1..=16`（无重复、无跳号）、
   落库条数一致、需求 id 无重复。

验证口径同一次会话内固化：`scripts/test-all.sh` 用 `grep -q SKIP` 拒绝假绿，本次执行
`PONY_TEST_PG_URL=... cargo test --workspace` 得 `129 passed / 0 failed / 0 ignored / 0 SKIP`，
rc=0；`cargo test --workspace -- --ignored` 得 23 个测试目标各 `running 0 tests`（证明仓库无
`#[ignore]` 用例，该命令不能充当证据）。

## Alternatives considered

- **只补一条 `#[ignore]` 用例让 `--ignored` 命令有产出**：否决。本仓 PG 用例的既有约定是
  环境变量门控（`PONY_TEST_PG_URL`）而不是 `#[ignore]`；为迎合某条命令的字符串而引入第二种
  跳过机制，会让「跳过原因」分裂成两套，且无 PG 宿主上 `cargo test` 的语义随之改变。
- **在共享测试库上直接跑而不建独立 schema**：否决。并行用例同时 `migrate()` 会撞 PG 目录表
  （`pg_type_typname_nsp_index`），而且用例之间互相污染数据；既有 `pg_repository_test.rs`
  已用独立 schema 解决该问题，新用例沿用同一手法。
- **只跑迁移、并发靠人工压测**：否决。人工压测没有可复跑收据，也无法在 PR 上回归；
  16 并发虽然规模小，但足以在锁缺失时稳定复现冲突，成本是 1.25s。

## Consequences

- PG 侧 `0008` 迁移与 `FOR UPDATE` 并发分配从此有可复跑的机器判据；迁移语句类型漂移会在
  `cargo test` 阶段失败，而不是在生产启动时。
- 若有人把 `FOR UPDATE` 换成乐观重试或去掉项目行锁，`pg_concurrent_create_requirement_allocates_contiguous_seq_no`
  会以 `23505` 或跳号断言失败——这条用例就是锁策略的回归护栏。
- 仍需 `PONY_TEST_PG_URL`：无 PG 宿主上这两条用例打印 `SKIP`，`scripts/test-all.sh` 会因此
  非零退出，因此「全绿」只能由带 PG 的环境出具。
