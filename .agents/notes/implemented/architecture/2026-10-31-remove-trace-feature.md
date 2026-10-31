# Agent Note: trace 功能整体下线（保留 issue 级 trace_id 下钻）

Status: implemented

## Problem

trace 采集（`POST/GET/PATCH /api/v1/traces`、`traces`/`trace_turns` 行级存储、合并语义 v2、
四族 `pony_sentry_trace_*` 指标、失败态 webhook、控制台 Traces 视图）已由外部 tracing 栈
（tempo / langfuse）承接，本仓继续维护同一能力的第二份实现只会放大三处成本：
合并语义的回归面（`trace_v2.rs` + 双方言仓储 + 8 个验收套件）、指标基数面（系列上限/归一/折叠）、
以及部署自检面对 trace 停收开关（`PONY_TRACE_INGEST_ENABLED` → 410）的分支。持久化仍按
`session_id` 聚合，无法满足按 token/成本重放的查询形态，继续演进需要重写读模型。

## Decision

删除 trace 面全部代码与配套，**issue 监控与 crash 上报链路零改动**：

- **被取代的实现记录**：`.agents/notes/archived/architecture/2026-10-23-trace-merge-v2-and-turn-store.md`
  （已归档（冻结快照）；合并语义 v2 与轮次行级存储，本文整体取代其结论）。

- **HTTP 面**：删除 `POST /api/v1/traces`、`GET /api/v1/traces`、`GET/PATCH /api/v1/traces/:id`；
  删除停收门中间件 `trace_ingest_gate` 与 `TraceIngestSwitch`（无路由可挂后不再保留 kill switch）。
  未命中路由由 axum 统一 404。
- **DTO/处理器**：删除 `AgentTraceIngestRequest` / `TraceQuery` / `TraceSummary` / `UpdateTraceRequest`
  与四个 handler；`handle_list_projects` 只返回 issue 维度的项目名（不再聚合 trace 项目）。
- **指标**：`/metrics` 只保留 issue 面（`pony_sentry_issues_total`、`pony_sentry_events_total`、
  `pony_sentry_ingest_requests_total`、`pony_sentry_ingest_level_degraded_total`）；
  `pony_sentry_traces_total`、`pony_sentry_trace_turns_total`、`pony_sentry_trace_status_conflicts_total`、
  `pony_sentry_trace_ingest_rejected_total`、`pony_sentry_trace_payload_bytes_total`、
  `pony_sentry_trace_merge_lost_turns_total`、`pony_sentry_trace_truncated_total` 一并移除
  （`IngestMetrics` 回到三个 issue 计数器，label 归一/series 折叠机器随 trace 指标删除）。
- **core**：删除 `TraceRepository` trait 与 `RepositoryError::TraceNotFound`、`TraceRecord`/`TraceOrder`/
  `TraceFilter`、`trace_v2.rs`/`trace_merge.rs`，以及两方言的 `TraceRepository` 实现与其私有 helper
  （`record_trace_locked`/`hydrate_trace_turns`/`trace_from_row`/`TRACE_COLUMNS` 等）；
  `migrate()` 不再应用 0003/0005/0006 三份 trace 迁移，也不再做 turn 回填。
- **保留（红线）**：`Issue.trace_id` 读侧派生（`derived_trace_id`/`attach_trace_ids`）、ingest 侧
  `normalize_trace_id` 与 `TRACE_ID_MAX_CHARS` 截断、`GET /api/v1/issues*` 与 `/api/v1/projects`、
  issue 归档/统计/治理指标、crash 上报 `POST /api/v1/ingest` 全链路。issue `trace_id` 仍是
  控制台从 issue 下钻到外部链路（tempo/langfuse）的唯一接缝。
- **配置面**：下线 `PONY_TRACE_INGEST_ENABLED`、`TRACE_WEBHOOK_URL`、`RETENTION_DAYS_TRACES`；
  retention 每日任务只清理过期 `events`。部署脚本 `deploy-console.sh` 的 trace 读自检
  （`TRACE_READ_EXPECT`）删除。
- **测试面**：删除三个 trace 验收套件声明（`tests/Cargo.toml` 的 `acceptance_trace_v2*`，文件同时删除）
  与 crate 内 trace 单测/集成测试；保留 `issue_trace_id_api_test.rs`、`trace_id_read_test.rs`。
- **控制台**：删除 Traces 导航页与视图（含 KPI/列表/详情抽屉/评审批注），默认视图仍是 Issues。

**恢复条件（立法）**：只有在「外部 tracing 栈无法提供会话级聚合与评审批注」且出现明确工单时，
才按本 note 的逆操作重建；届时必须先冻结合并语义契约（本次删除的验收套件即该契约的实现），
不得以「以后可能用得上」为由留半套代码。历史实现见提交 `3359062` 前的
`crates/core/src/trace_v2.rs`、`crates/server/src/trace_ingest.rs`、`crates/server/src/trace_webhook.rs`。

**存量数据**：既有库中的 `traces`/`trace_turns` 表与行不主动 DROP（无数据迁移、无回滚脚本的删除是单向操作）；
`migrations/0003_add_traces.sql`、`0005_trace_turns.sql`、`0006_trace_turn_run_id.sql` 及 PG 侧
down 迁移保留为清理用的历史脚本，但 `migrate()` 不再引用它们——新库只是没有这三张表。

## Alternatives considered

1. **保留只读 trace 接口、只停写入**：接口仍在就得继续维护 `TraceRecord`/`TraceFilter`/分页与指标，
   而且控制台无视图消费；「半下线」使契约面既不能承诺也不能删除，否决。
2. **保留 `TraceIngestSwitch` 作为 410 kill switch**：路由删除后它只能挂在 404 之后，纯死代码；否决。
3. **保留 `trace_v2.rs` 作为 issue 侧工具库**：issue ingest 不消费任何 turn 合并函数（合并语义只服务
   `traces` 写入），保留即无消费者的怀旧；否决。
4. **DROP TABLE 并写 down 迁移**：删除表是单向操作，误删即丢历史；外部栈若需回灌历史会话，
   原表是唯一来源。删除代码与删除数据分开，后者留待有明确需求时单独评审；否决（本次不删表）。
5. **保留三个 `acceptance_trace_v2*` 验收套件（仅注释声明）**：文件内全是 `/api/v1/traces` 断言，
   保留文件等于长期维护一份必然失败的套件；文件与声明一并删除，恢复条件见上；否决。
6. **保留 Traces 视图但置只读/空态**：空页面对用户是噪声，且仍要拉 trace 接口；直接移除导航项；否决。
