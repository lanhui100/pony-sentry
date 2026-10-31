# Agent Note: Reset Issue Baseline for Formal Processing

Status: implemented

## Problem

PonySentry 生产实例（本机 `pony-sentry.service`，Postgres `ponysentry`）自 2026-10-09 起积累了
**172 条 issue / 1460 条事件**：`ignored` 124、`unresolved` 41、`resolved` 5、`in_progress` 2；
项目维度 `job_copilot` 106、`ponyllm` 29、空 project 16、`pony-agent` 11、`campus_collector` 9、
`pony-sentry-governance-smoke` 1。这批存量混有历史测试与调试噪声，用户要求全部清理，并把
「正式处理」的起点定在此后新产生的 issue 上。

动机独立于方案：存量与新增同表共存时，无法用机械判据回答「这条该不该被正式受理」；
先把存量清空、再用时间基线切分，`first_seen_at` 才成为「是否进入正式处理」的可判定谓词。

## Decision

对生产库执行 `DELETE FROM public.issues;`——`events` 经 `events_issue_id_fkey ... ON DELETE CASCADE`
级联清空（`DELETE 172`，删除时刻 **2026-10-31T03:11:17Z**），两表落到 0 / 0。

- **正式处理基线 = 2026-10-31T03:11:17Z**：只有 `issues.first_seen_at >= 基线` 的 issue 进入正式处理；
  该基线的第二处载体是 `docs/issue-governance.md` §0.1（人读契约的家）。
- 执行路径：直连 SQL（`sudo -n kubectl --kubeconfig=/etc/pony-sentry/kubeconfig -n dev exec
  job-copilot-postgres-0 -- psql`）。服务端没有删除接口（治理契约只提供归档/恢复），
  一次性基线重置用 SQL 是最小闭包，不改代码、不改 API 契约。
- 删除前备份：`pg_dump --no-owner --no-privileges -t public.issues -t public.events` →
  `/home/dm/backups/ponysentry-issue-reset-20261031/issues_events_20261031T031043Z.sql`
  （sha256 `6d1b0bc8…43a15`，2.4 MB）。备份**已实测可恢复**：恢复到临时库
  `ponysentry_reset_verify` 复算 172 issues / 1460 events，复核后 drop；加密日备
  （`pony-sentry-backup.timer` → `/var/backups/pony-sentry`）另有全库副本。
- 范围边界：`traces` / `trace_turns`（48 / 69 行）与 `ingest_metrics` 不动——前者是另一条链路，
  后者是历史流量计数（其 `created` 累计此后不再与 `issues` 行数相等，属历史事实，见契约 §5）。
- 机械验收（原始收据：`.dev-team/receipts-issue-baseline-reset.txt`）：DB `issues/events = 0/0`；
  `GET /api/v1/issues?limit=5` → 200 + `x-total-count: 0` + `[]`；`GET /api/v1/stats` →
  `issues.total=0`、`events.stored_rows=0`、series 全 0；`POST /api/v1/issues/archive {"dry_run":true}`
  → `matched=0`；一次合成 ingest（`environment=reset-smoke`）→ 201 `created`、列表 `x-total-count: 1`
  且首见时间晚于基线，随后删除该合成行回到 0；`/healthz` → 200；journal 无 error/panic。

## Alternatives considered

1. **归档全部（`archived_at=now()`）**：治理契约唯一支持的软清理，可恢复且保留事件。但归档行仍在库内
   （`archived=include` 可查）、`status`/`count` 不变，且 §2.1 批量接口的白名单只接受
   `ignored`/`resolved`——41 条 `unresolved` + 2 条 `in_progress` 只能绕开接口直写 SQL：
   既拿不到干净起点，又破坏归档「不是删除」的语义。用户明确选择硬删除，未采用。
2. **只改状态（全部置 `ignored`，靠 TTL 归档）**：TTL 只归档 `last_seen_at` 早于 30 天的行；
   先把全部置 `ignored` 会让仍在发生的错误被压制（ingest 对 `ignored` 不再「活跃即解档」），
   静默真实告警，未采用。
3. **新增服务端「基线重置」接口或迁移**：为一次性操作引入 API 契约、迁移与回滚面，超出最小闭包；
   若将来出现常态化重置需求再评估。
4. **连 `traces`/`trace_turns` 一起清**：用户只要求清理 issue；trace 是另一条链路（ingest 已关闭），
   清掉会丢 48 条会话证据，未采用。
5. **不备份直接删**：172 条 issue 含 41 条未解决错误的完整事件载荷（不可再生），
   备份成本仅一次 `pg_dump`，未采用。

## Consequences

- 控制台列表、统计、归档接口从空态开始；此后任何上报（新指纹或旧指纹）都会创建全新 issue，
  天然落在正式处理范围内。
- 旧 issue 的 `event_key` 幂等记录随 `events` 行消失：重放基线之前的旧事件会重新创建 issue
  （可接受——契约 §5 已声明「历史重放写入的行可能多于聚合计数」的口径分离，不得互修）。
- 恢复路径：`psql -f issues_events_20261031T031043Z.sql` 即可还原两表结构+数据；
  该备份不加密、含事件载荷，落盘目录 `700`、仅本机持有，归入一次性操作收据而非长期备份链。
- 基线之后若再次出现同类噪声，先按 §2 归档/`ignored` 治理，不再走硬删除；
  硬删除只用于「历史整体翻篇」的一次性起点重置。
