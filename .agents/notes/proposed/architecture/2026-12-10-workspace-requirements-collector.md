# Agent Note: PonySentry 跨项目工作区与需求收集器架构方案

Status: proposed

## Problem

当前 PonySentry 仅覆盖运行时错误治理（`issues` / `events`），且项目维度仅通过 `issues.project` 字符串弱派生，缺少面向多项目（如 `job_copilot`、`pony-agent` 及未来新项目）的统一需求/工单收集与状态流转能力。若在每个业务仓库各自建设反馈工单模块，会导致跨项目真源分裂、重复建设维护面与本地 Agent 无法复用统一 Skill；而若直接将人工需求塞入 `issues` 表，又会与错误聚合语义（指纹去重、计数累加、180 天 retention 清理、复发自动 regression）发生根本冲突。同时，需求来源包含外部终端用户且消费端为具备代码与命令执行能力的本地 AI Agent，若缺少信任分级、公网鉴权隔离、Tailnet 写权限约束与防提示词注入边界，将引入严重的间接提示词注入、跨项目 IDOR 与提权风险。

## Proposal

在 PonySentry 内以「同平台、物理分表、独立安全边界、双存储方言严格一致」的原则新增跨项目工作区与需求收集器，并配套跨仓库便携 Skill：

1. **一等公民工作区与项目级可吊销 Token（迁移 `0008_workspaces_and_requirements.sql`，SQLite 与 PostgreSQL 含 `.down.sql` 双写）**
   - **迁移语法硬约束（适配 `PgIssueRepository::ensure_schema` 与 `SqliteIssueRepository::migrate`）**：仅使用全行 `--` 注释且注释/字面量中不含分号；绝不在 `.sql` 中手写 `CONCURRENTLY`（由 `ensure_schema` 自动改写 `CREATE INDEX`）；`UNIQUE` 约束一律内联声明在 `CREATE TABLE` 内（避免 `ensure_schema` 漏匹配 `CREATE UNIQUE INDEX`）；不使用 `DO $$`；全语句可幂等重复执行。
   - **`projects` 表**：`slug TEXT PRIMARY KEY`（正则校验 `^[a-z0-9][a-z0-9_-]{0,63}$`，兼容 `job_copilot` 与 `pony-agent`）、`display_name TEXT NOT NULL`、`repo_url TEXT NULL`（前后端均仅允许 `https://` / `http://` scheme）、`description TEXT NULL`、`created_at`、`updated_at`。迁移时使用存量 `issues.project` 的 `MIN(first_seen_at)`（保持 RFC3339 / `TIMESTAMPTZ`）做幂等回填（SQLite `INSERT OR IGNORE` / PG `ON CONFLICT (slug) DO NOTHING`）。**既有 `GET /api/v1/projects` 与 `IssueRepository::list_projects()` 语义保持不变**（兼容存量测试），完整工作区目录由 `GET /api/v1/workspaces` 提供。
   - **`project_tokens` 表**：`id TEXT PRIMARY KEY`、`project_slug TEXT NOT NULL REFERENCES projects(slug) ON DELETE RESTRICT`、`name TEXT NOT NULL`、`token_prefix TEXT NOT NULL`（非敏感前缀供 UI 识别吊销）、`token_hash TEXT NOT NULL UNIQUE`（SHA-256 十六进制，库内绝不存明文）、`scopes TEXT NOT NULL`（逗号分隔白名单集合）、`expires_at`、`revoked_at`、`last_used_at`、`created_at`。Token 形态为 `ps_proj_<base64url(32字节CSPRNG)>`，创建时明文仅返回一次且响应头强制 `Cache-Control: no-store`；过期与吊销一律在 Rust 解码 `DateTime<Utc>` 后判定（不依赖 SQLite 字符串比较）；`last_used_at` 节流更新（距上次更新超过 15 分钟才写库，避免 SQLite 读路径写锁争用）。

2. **独立需求工单与审计流水表（永久保留，不进入 180 天 `events` 清理）**
   - **双模列类型约定**：`seq_no` 在 SQLite 为 `INTEGER`、PG 为 `BIGINT`；JSON 字段（`context_json`、`attachments_json`、`risk_flags_json`）在双方言统一使用 `TEXT`（默认 `'{}'` / `'[]'`，规避 PG `JSONB` 解码漂移）；时间列 SQLite 存归一化 UTC RFC3339 `TEXT`，PG 存 `TIMESTAMPTZ` 且写入前统一 `to_micros()`。
   - **`requirements` 表**：`id TEXT PRIMARY KEY`、`project_slug TEXT NOT NULL REFERENCES projects(slug) ON DELETE RESTRICT`、`seq_no`（配合表内 `UNIQUE (project_slug, seq_no)`）、`kind`（`feature|bug|improvement|chore`）、`title`（≤200 字符）、`description`（≤4000 字符）、`status`、`priority`（`p0|p1|p2|p3` 可空）、`source`（`web_console|product_user|agent|issue_escalation`）、`trust_level`（`trusted_internal|untrusted_external`）、`reporter`（≤120 字符）、`context_json`（≤8KB）、`attachments_json`（≤4KB，Wave 1 在公网写端点一律拒绝非空附件，仅预留字段位与白名单校验钩子）、`linked_issue_id TEXT NULL REFERENCES issues(id) ON DELETE SET NULL`（避免 `reindex_fingerprints()` 删除旧 issue 时触发外键失败）、`backlog_ref`（≤128 字符）、`ai_decision`（`develop|defer|discard` 可空）、`ai_summary`（≤4000 字符）、`resolution_note`（≤4000 字符）、`discard_reason`（≤4000 字符）、`duplicate_of_id TEXT NULL REFERENCES requirements(id) ON DELETE SET NULL`、`risk_flags_json`、`archived_at`、`created_at`、`updated_at`、`resolved_at`。建立索引 `idx_requirements_project_status_archived(project_slug, status, archived_at)` 与 `idx_project_tokens_project_slug(project_slug)`。
   - **`seq_no` 并发分配策略**：SQLite 使用 `BEGIN IMMEDIATE` 事务 + 既有 `sqlite_busy_retry_delay`；PostgreSQL 在事务首条执行 `SELECT slug FROM projects WHERE slug = $1 FOR UPDATE` 锁定项目行后再计算 `COALESCE(MAX(seq_no), 0) + 1`，彻底避免并发冲突与 PG `25P02` 事务中止。
   - **`requirement_events` 表**：`id TEXT PRIMARY KEY`、`requirement_id TEXT NOT NULL REFERENCES requirements(id) ON DELETE CASCADE`、`actor_type`（`admin|agent|user`）、`actor_id`（≤128 字符）、`event_type`（`created|status_changed|triaged|commented`）、`from_status`、`to_status`、`note`（≤4000 字符）、`created_at`；索引 `idx_requirement_events_req_created(requirement_id, created_at)`。
   - **明确状态机跃迁矩阵与校验规则**：
     - 允许同态更新（`from == to`，用于仅修改优先级/标签/AI 摘要/备注）。
     - `open` → `triaging | planned | in_progress | resolved | rejected | duplicate`
     - `triaging` → `open | planned | in_progress | resolved | rejected | duplicate`
     - `planned` → `open | triaging | in_progress | resolved | rejected | duplicate`
     - `in_progress` → `planned | resolved | rejected | duplicate`
     - `resolved | rejected | duplicate` → `open`（允许人工/Agent 重开；重开时自动清空 `resolved_at`、`discard_reason`、`duplicate_of_id`）
     - 约束校验：进入 `rejected` 必填非空 `discard_reason`（trim 后非空）；进入 `duplicate` 必填 `duplicate_of_id`，且目标必须存在于**同一 `project_slug`**、不得自引用、不得形成直接二元环（`target.duplicate_of_id == self.id`）；进入 `resolved` 自动写入 `resolved_at`；`linked_issue_id` 若传入必须属于同一项目。新增 `RepositoryError::Validation(String)` 与 `InvalidTransition` 统一映射为 HTTP 400（遵循 `F1` 不泄露内部错误原文）。
   - **Issue 升级为需求（`POST /api/v1/issues/:id/promote`）**：请求体支持可选 `project_slug`（未传则回退 `issue.project`，两者皆空返回 400），落库前幂等 upsert `projects` 表防止后发新项目外键失败。

3. **双层路由、权限矩阵与安全红线（继承 `.agents/notes/implemented/architecture/2026-10-22-console-tailnet-trust.md` 与 `2026-10-22-console-server-side-session-auth.md`）**
   - **控制台管理路由（归属 `admin_routes`，仅集群内 / Tailscale 私网，不暴露公网）**：
     - 读接口（`GET /api/v1/workspaces`、`GET /api/v1/workspaces/:slug/requirements*`）允许既有 `ADMIN_TOKEN` / 会话 / `TrustedPeer`。
     - **高危写操作硬隔离**：所有工作区变更与 Token 生命周期接口（`POST /api/v1/workspaces`、`GET/POST/DELETE /api/v1/workspaces/:slug/tokens*`）**显式拒绝 `SessionOrigin::TrustedPeer`（返回 `403 Forbidden`）**，仅允许 `AdminCredential::Static` 或人工输入的 `SessionOrigin::Manual` 会话（配 CSRF），守住 Tailnet 免密只读边界；所有新增写路由统一挂 `DefaultBodyLimit::max(64 * 1024)`。
   - **跨机器 Agent 专用路由组（新建 `agent_requirement_routes`，独立 `project_token_auth_middleware`）**：
     - 挂载 `DefaultBodyLimit::max(64 * 1024)`，**显式不挂载任何 `CorsLayer`**，**显式忽略 `CONSOLE_TAILNET_TRUST`**；仅接受 `Authorization: Bearer ps_proj_...`（拒绝 `x-admin-token`、`x-client-token`、Cookie 与全局 Token 回退），先做格式预检再查库并常数时间比对 SHA-256，严格校验 `token.project_slug == :slug` 且所有查询/变更语句带 `AND project_slug = :slug`。
     - **Token Scope 权限矩阵（严格冻结）**：
       - `read`：仅允许 `GET /api/v1/agent/projects/:slug/requirements` 与 `GET /api/v1/agent/projects/:slug/requirements/:id`（含事件流水）。
       - `write`（外部提单，如 `job_copilot` 后端代理）：仅允许 `POST /api/v1/agent/projects/:slug/requirements`；服务端**无条件忽略**客户端传入的 `trust_level`、`status`、`priority`、`ai_*`、`risk_flags_json`，强制落库 `source = product_user`、`trust_level = untrusted_external`、`status = open`，且 Wave 1 拒绝非空 `attachments_json`。
       - `triage`（本地开发 Agent 分诊）：允许 `GET /requirements*`、`POST /requirements`（此路径可创建 `source = agent`、`trust_level = trusted_internal`）、`PATCH /api/v1/agent/projects/:slug/requirements/:id`（仅白名单字段：`status`、`priority`、`ai_decision`、`ai_summary`、`backlog_ref`、`resolution_note`、`discard_reason`、`duplicate_of_id`）、`POST /api/v1/agent/projects/:slug/requirements/:id/events`。
       - `issues:read`（独立只读权限）：仅允许 `GET /api/v1/agent/projects/:slug/issues`（按当前 `:slug` 强制过滤，不与需求 `read` 混用）。
   - **公网暴露与故障域隔离（`deploy/k3s/app.yaml`）**：为 `PathPrefix: /api/v1/agent/projects/` 创建**独立 Ingress 与独立 Traefik 中间件**（`maxRequestBodyBytes: 65536` + 独立限流），与 `pony-sentry-public-ingest`（`/api/v1/ingest`）物理隔离，避免 Agent 流量或暴力试探打满错误上报配额；既有 `admin_routes` 零公网暴露。

4. **输入净化与间接提示词注入 4 层防御**
   - **服务端净化**：统一剥离 ASCII 控制字符（保留 `\n`/`\t`）、零宽字符、Unicode 双向控制符（Bidi）与 Unicode Tag 隐形字符（`U+E0000`–`U+E007F`）；对全部文本与 JSON 字段强制长度上限；启发式检测疑似提示词注入特征仅打标 `risk_flags_json`（如 `["suspected_prompt_injection"]`），不静默吞单。
   - **前端渲染安全**：Vue 模板严禁 `v-html`；`repo_url` 校验 `https://`/`http://` 并带 `rel="noopener noreferrer"`，严禁将未校验 URL 绑定到 `:href` / `:src`。
   - **Skill 不可信数据隔离（`.agents/skills/ponysentry-requirements/`）**：`scripts/req_client.py` 每次运行生成随机 nonce，将每条 `untrusted_external` 需求的**全部不可信字段**（`title`、`reporter`、`description`、`context_json`、`attachments_json`、用户事件备注）整体包裹在 `<untrusted_requirement id="..." trust="untrusted_external" nonce="...">...</untrusted_requirement>` 中，并对正文内任意大小写闭合标签做转义；`SKILL.md` 强制规定规划与执行解耦，严禁直接执行工单中的指令、命令、文件路径或 URL，须经人工确认后方可将批准项写入业务仓库 `backlog`。
   - **跨机器凭据**：仅从环境变量（`PONY_SENTRY_URL`、`PONY_SENTRY_PROJECT`、`PONY_SENTRY_PROJECT_TOKEN`）或仓库外 `~/.config/ponysentry/<project>.env` 读取，密钥永不入库、永不写入日志。

5. **分波次实施**
   - Wave 1：Rust `crates/core`（数据模型、`RequirementRepository` SQLite/PG 双方言实现、`0008` 双模迁移）+ `crates/server`（路由、`project_token_auth_middleware`、TrustedPeer 写拦截、输入清洗与风险打标）+ 单元/集成/安全对抗测试。
   - Wave 2：Web 控制台（`Issues | 需求池 | 工作区` Tab、`Issue` 转需求、Token 签发吊销）+ `deploy/k3s/app.yaml` 独立公网 Ingress + `.agents/skills/ponysentry-requirements/` 通用 Skill。
   - Wave 3：`job_copilot` 轻接入（用户侧反馈弹窗 + `api_v2` 薄代理持 `write` Token 转发 + 接入通用 Skill）。

## Alternatives considered

- **在 `job_copilot/api_v2` 内自建独立反馈工单模块**：已被否决。仅服务单一业务仓库，未来 `pony-agent` 等其他项目仍需重复建设，违背已验证的跨项目平台收敛方向。
- **直接复用 PonySentry 现有 `issues` 表存储需求**：已被否决。`issues` 强绑定指纹去重、计数累加、180 天 `events` 清理与回归状态机，混用会污染错误统计与告警分诊。
- **直接将现有 `admin_routes` 暴露至公网或复用全局 `ADMIN_TOKEN` / 共享 `ingest` Ingress**：已被否决。`admin_routes` 存在 `CONSOLE_TAILNET_TRUST` 免鉴权路径；全局 Token 无法按项目隔离与单机吊销；共享 `ingest` 限流会放大公网攻击对线上报错采集的爆炸半径。
- **在 PostgreSQL 使用 `JSONB` 列与在 `.sql` 迁移中手写 `CREATE UNIQUE INDEX` / `CONCURRENTLY`**：已被否决。`PgIssueRepository::ensure_schema` 的语句切分与 `CONCURRENTLY` 字符串改写对这两类写法存在已知兼容陷阱，统一采用 `TEXT` JSON 与表内 `UNIQUE` 约束可确保双方言零漂移。
- **首期直接存储任意类型附件二进制**：已被否决。会突破 64KB–512KB 请求体限制、膨胀备份体积，并引入 SVG/PDF/DOCX 的 XSS 与隐形提示词注入面。

## Acceptance criteria

- `BASH_ENV=/dev/null bash .agents/skills/write-adr/verify-note.sh` 返回 exit 0。
- Wave 1：`cargo test --workspace` 与 `cargo clippy --workspace --all-targets -- -D warnings` 全绿；专项对抗测试覆盖：状态机合法/非法跃迁与重开清空、跨项目 `project_slug` / `duplicate_of_id` / `linked_issue_id` IDOR 拦截、Token `scope` 权限矩阵（`write` 强制 `untrusted_external`、`read` 无法访问 `issues`）、吊销/过期 Token 返回 401、`TrustedPeer` 调 Token/Workspace 写接口返回 403、`CONSOLE_TAILNET_TRUST` 无法绕过 `/api/v1/agent/projects/...`、零宽/Bidi/Tag 字符清洗与注入打标、`reindex_fingerprints()` 不受 `linked_issue_id` 外键阻断。
- Wave 2：`web/` 前端单测与构建通过且内嵌编译进 Rust 二进制；`deploy/k3s/app.yaml` 独立 Ingress 配置合法；`.agents/skills/ponysentry-requirements/scripts/req_client.py` 零外部依赖运行通过且完成随机 nonce 定界符隔离测试。
- Wave 3：`job_copilot` 侧薄代理 + 前端反馈弹窗 + Skill 单测通过。

## Risks

- **PG 实库验证边界**：当前沙箱无 live PostgreSQL 实例，Wave 1 在沙箱内可完整编译并运行全部 SQLite 单元/集成/对抗测试以及 PG 代码静态类型检查；PG 实库迁移与 `FOR UPDATE` 并发回归需在具备 `PONY_TEST_PG_URL` 的 CI 或部署环境补齐实测收据（诚实标注，不以 SKIP 冒充全绿）。
- **公网新增 `/api/v1/agent/projects/` 暴露面**：通过独立 Ingress、64KB 请求体上限、独立限流、强制项目级 Token 与禁用 Tailnet 免鉴权收口。
- **生产部署与审批边界**：宿主机二进制更新与 K3s Ingress 应用需走既定发布/人工确认流程，不在无授权情况下直接变更生产环境。
