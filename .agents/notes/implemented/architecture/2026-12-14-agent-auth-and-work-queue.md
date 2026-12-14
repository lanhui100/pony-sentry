# Agent Note: 面向 Agent 编排的 Device Flow 授权、Issue 直接修复与统一工作队列架构

Status: implemented

## Problem

在既有架构（`.agents/notes/implemented/architecture/2026-12-10-workspace-requirements-collector.md`）中，PonySentry 已具备多项目工作区、项目级可吊销 Token（`ps_proj_...`）与需求池基础能力，但面向**“Agent 定期读取待处理工作（含运行时 Bug 修复与需求开发）→ 合理编排 → 验证与人审 → 认领处理 → 回写交付证据”**的真实闭环，仍存在四个结构性缺口：

1. **Agent 授权接入摩擦大**：`req_client.py` 缺少交互式授权机制。本地未配置 Token、Token 过期/吊销（`401`）或缺少特定 Scope（`403`）时，仅报错退出，需人工切入 Tailnet 控制台手动签发并落盘 `~/.config/ponysentry/<project>.env`。
2. **Agent 无法直接闭环修复运行时 Issue**：当前 `/api/v1/agent/projects/:slug/issues` 仅返回列表摘要，Agent 无法读取单条 Issue 详情及 `events` 堆栈/面包屑，也无法认领、更新 Issue 状态或写入解决记录（`resolution_note` / `resolution_pr_url`）。若强行要求先把每条线上报错 `promote` 为 `Requirement(kind=bug)`，会制造双状态源（`issues.status` 与 `requirements.status` 同步地狱）。
3. **缺少统一编排队列与并发防撞车机制**：定时巡检或多 Agent 并行工作时，没有聚合 `issues` 与 `requirements` 的统一就绪队列，也没有原子租约认领（Claim / Lease / Heartbeat），极易重复认领同一任务写出冲突 PR，或因 Agent 崩溃导致任务永久卡死在 `in_progress`。
4. **缺少需求验证后的挂起与人审闸门**：现有需求状态机缺少 `needs_clarification`（信息不足挂起等待人类补充，避免定时任务反复空转）与 `awaiting_approval`（外部不可信需求或高风险需求经 Agent 核验产出方案后等待人工批准再开工）。

## Decision

在严格继承 `2026-12-10-workspace-requirements-collector.md` 全部安全红线（物理分表、控制台仅 Tailnet、写操作拒绝 `TrustedPeer`、公网 Agent 路由无 CORS、SQLite/PG 双模严格同构、Nonce 提示词注入隔离）的前提下，通过迁移 `0009_agent_auth_and_work_queue.sql` 与对应服务端/前端/Skill 改造落地以下五项能力：

### 1. OAuth Device Flow 风格 Agent 授权体系（RFC 8628 精简版）

#### 1.1 数据表：`agent_device_auth_requests`（迁移 `0009`）
- 字段（数据库**永不存明文 Token 或明文 `device_code`**）：
  - `id TEXT PRIMARY KEY`
  - `device_code_hash TEXT NOT NULL UNIQUE`（32 字节 CSPRNG `ps_dev_<base64url>` 的 SHA-256 十六进制）
  - `user_code TEXT NOT NULL UNIQUE`（8 字符无歧义大写字母数字，格式 `XXXX-XXXX`，剔除 `0/O/1/I/L`）
  - `project_slug TEXT NOT NULL`（按 `validate_project_slug` 校验；批准时若工作区尚不存在且管理员显式勾选自动创建，则幂等建区）
  - `agent_name TEXT NOT NULL`（≤120 字符，经 `sanitize_text` 清洗）
  - `requested_scopes TEXT NOT NULL`（逗号分隔白名单，校验归属合法 `TokenScope`）
  - `approved_scopes TEXT NULL`（管理员批准时须满足非空且 `approved_scopes ⊆ requested_scopes`，严禁扩权）
  - `ttl_days`（SQLite `INTEGER NULL` / PG `BIGINT NULL`，范围 `1..=365`，默认 90）
  - `status TEXT NOT NULL DEFAULT 'pending'`（`pending | approved | denied | consumed | expired`）
  - `issued_token_id TEXT NULL REFERENCES project_tokens(id) ON DELETE SET NULL`
  - `requester_ip TEXT NULL`（来源 IP 审计记录，提取规则见 1.2）
  - `created_at`、`expires_at`（默认 `now + 600s`）、`decided_at NULL`、`consumed_at NULL`（SQLite 存固定宽度 UTC `+00:00` 文本，PG 存 `TIMESTAMPTZ`）
- 索引：`idx_device_auth_status_expires(status, expires_at)`、`idx_device_auth_project(project_slug)`。
- **一次性内存领取槽 `DeviceTokenVault`**：
  - 仅在进程内存中以 `device_code_hash -> (plaintext_token, expires_at = now + 120s)` 暂存；
  - 硬容量上限 `100` 条，每次写入/读取先惰性清理全部过期条目；若仍满则驱逐最早过期条目；
  - 读取即原子删除（单次消费），进程重启自动清空，数据库零明文落盘。
- **抗滥用与防表膨胀**：
  - 发起新请求前自动标记已过期 `pending` 为 `expired`；
  - **单源 IP 最多 5 条**未过期 `pending` 请求（超限返回 `429 Too Many Requests`），**全局最多 200 条**未过期 `pending` 请求（防止少数攻击 IP 占满全站配额）。

#### 1.2 服务端接口与安全边界
- **`requester_ip` 防伪造提取规则**：
  - 路由使用 `Option<ConnectInfo<SocketAddr>>`（兼容无 `ConnectInfo` 的进程内 `oneshot` 测试）。
  - 仅当 `ConnectInfo` 归一化 peer IP 命中显式环境变量 `TRUSTED_PROXY_CIDRS`（如 k3s Traefik 节点/Pod 网段）时，才从 `X-Forwarded-For` 取**最右侧倒数第 1 跳**（与 `deploy/k3s/app.yaml` 中 `ipStrategy.depth: 1` 严格对齐，严禁取 `split(',').next()` 首跳）；非可信代理直连时一律只取 `ConnectInfo` peer IP，忽略任何代理头。
- **公网无鉴权入口（独立路由组 `agent_auth_routes`，挂载 `DefaultBodyLimit::max(8 * 1024)`，无 `CorsLayer`，独立忽略 `CONSOLE_TAILNET_TRUST`）**：
  - `deploy/k3s/app.yaml` 新增独立 Ingress（复用 `sentry-ponyjob-top-tls`，**省略** `cert-manager.io/cluster-issuer` 避免证书所有权冲突），将两条路径按 `pathType: Exact` 拆分为独立限流 + 8KB buffering 中间件：
    - `/api/v1/agent/auth/device`：`average: 5, burst: 5, period: 1m` + `agent-auth-buffering (8KB)`；
    - `/api/v1/agent/auth/token`：`average: 20, burst: 25, period: 1m`（严格覆盖 5s 轮询间隔）+ `agent-auth-buffering (8KB)`。
  - `POST /api/v1/agent/auth/device`
    - 请求体：`{ project_slug, agent_name, requested_scopes, ttl_days? }`
    - 响应（`201 Created`，`Cache-Control: no-store`）：`{ device_code, user_code, verification_uri, verification_uri_complete, expires_in: 600, interval: 5 }`
    - `CONSOLE_BASE_URL` 启动校验：仅允许 `http://` 或 `https://`，拒绝空白、控制字符、userinfo（`@`）、query 与 fragment，并剥离尾部 `/`；未配置时退回相对路径 `/#/authorize`，绝不盲信请求 `Host` 头。
  - `POST /api/v1/agent/auth/token`
    - 请求体：`{ device_code }`
    - 行为：校验 `ps_dev_` 格式并查 `device_code_hash`；
      - `pending` 未过期 → `202 Accepted` `{ "status": "authorization_pending", "interval": 5 }`
      - `denied` → `403 Forbidden` `{ "status": "access_denied" }`
      - 不存在或已过期（统一响应防枚举）→ `400 Bad Request` `{ "status": "expired_token" }`
      - `consumed` → `400 Bad Request` `{ "status": "already_consumed" }`
      - `approved` → 单事务原子 `UPDATE ... SET status = 'consumed', consumed_at = :now WHERE id = :id AND status = 'approved'`（防并发双领），随后从 `DeviceTokenVault` 原子取出并销毁明文 Token（若 120s 领取窗口过期或服务已重启 → `410 Gone` `{ "status": "token_pickup_expired" }`），成功返回 `200 OK`（`Cache-Control: no-store`）：`{ status: "approved", token, project_slug, scopes, expires_at }`。
- **Tailnet 管理员审批入口（归属 `admin_routes`，4 个接口含 2 个 `GET` 全部强制 `require_strict_admin`，显式拒绝 `TrustedPeer` 返回 `403`）**：
  - `GET /api/v1/auth/device-requests`：列出未过期 `pending` 审批列表。
  - `GET /api/v1/auth/device-requests/:user_code`：按 `user_code` 查询详情（含 `agent_name`、`project_slug`、`workspace_exists`、`requested_scopes`、`requester_ip`、`expires_at`）。
  - `POST /api/v1/auth/device-requests/:user_code/approve`：请求体 `{ approved_scopes?, ttl_days?, create_workspace_if_missing? }`；校验 `approved_scopes ⊆ requested_scopes` 且非空，签发 `project_tokens`（`expires_at = now + ttl_days`），写入 `DeviceTokenVault`（120s TTL），原子置 DB `approved`。
  - `POST /api/v1/auth/device-requests/:user_code/deny`：原子置 `denied`。
- **控制台会话与页面防劫持加固**：
  - `GET /api/v1/auth/session` 追加返回 `session_origin`（`manual | client | trusted_peer`），便于前端在 `/#/authorize` 识别只读 `TrustedPeer` 并提示用 `ADMIN_TOKEN` 手动登录。
  - 控制台根路径 `/` 响应增加安全头：`X-Frame-Options: DENY`、`Content-Security-Policy: frame-ancestors 'none'`、`Referrer-Policy: no-referrer`。

#### 1.3 Skill 客户端（`req_client.py`）授权与安全契约
- **独立配置解析**：`auth login` 走无 Token 配置路径（仅需 `--base-url` / `PONYSENTRY_BASE_URL` 与 `--project` / `PONYSENTRY_PROJECT`）。
- **`req_client.py auth login --project <slug> --scopes read,triage,issues:read,issues:write [--agent-name ...] [--wait]`**：
  - 发起 `POST /api/v1/agent/auth/device`，仅向输出展示 `user_code`、`verification_uri_complete` 与申请权限，**严禁在任何 stdout/stderr/异常消息中打印 `device_code` 或换取的 `token`**（`redact_secrets` 同时脱敏 `token` 与 `device_code`）；
  - 带 `--wait` 时按服务端返回 `interval` 轮询；成功后采用无 TOCTOU 竞态的安全落盘：确保 `~/.config/ponysentry` 权限 `0o700` 且非 symlink 且属主为当前 UID，在同目录以 `os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)` 写入并 `fsync`，校验目标文件非 symlink 后 `os.replace` 原子替换 `~/.config/ponysentry/<project>.env`。
- **禁止业务命令隐式触发 `/device`**：
  - 服务端 `verify_project_and_scope` 当 `token.project_slug == valid_slug` 但缺少所需 Scope 时，返回 JSON `403`：`{"error":"insufficient_scope","required_scopes":[...]}`（跨项目不匹配仍返回纯文本 `403 Forbidden` 防跨项目探测）。
  - 业务命令遇缺 Token、`401` 或 `403 insufficient_scope` 时，**严禁自动调用 `/api/v1/agent/auth/device`**（避免定时巡检放大限流/打满 pending 配额），仅输出结构化 JSON：`{"auth_required": true, "reason": "...", "required_scopes": [...], "suggested_command": "python3 ... auth login --project ... --scopes ... --wait"}`。

### 2. 职责边界收口与 Agent 侧 Issue 直接 Bug Fix 能力

- **核心原则**：运行时错误以 `issues` 表为唯一真相源，Agent 直接认领、排查并修复，**不强制升级为需求**；既有管理员 `POST /api/v1/issues/:id/promote` 保留为低频可选动作（报错演变为大需求时手动触发），并增加防重保护（同 `linked_issue_id` 已有未终态需求时返回 `409 Conflict`）。
- **Token Scope 扩展（向后兼容）**：
  - 保留 `read`、`write`、`triage`、`issues:read`；
  - 新增 `issues:write`（仅作用于项目下 `issues` 的 `claim`/`heartbeat`/`release`/`PATCH`，**不包含 `promote`**，严守 `issues:*` 与 `requirements` 权限边界隔离）。
- **`issues` 表新增协作列（迁移 `0009`）**：
  - `claimed_by TEXT NULL`、`claimed_at`、`lease_expires_at`、`resolution_note TEXT NULL`（≤4000 字符）、`resolution_pr_url TEXT NULL`（≤512 字符，严格校验 `http://`/`https://`、非空 host、禁止 `@` userinfo/空白/控制字符）。
- **新增 Agent 侧 Issue 路由（均在 `agent_requirement_routes` 内，全部仓储 SQL 强制 `WHERE id = :id AND project = :slug`，天然拒绝 `project IS NULL` 及跨项目 IDOR，不匹配统一返回 `404 Not Found`）**：
  - `GET /api/v1/agent/projects/:slug/issues/:id`（需 `issues:read`）：返回单条 Issue 详情（含派生 `trace_id` / `error_type`）。
  - `GET /api/v1/agent/projects/:slug/issues/:id/events`（需 `issues:read`）：先校验 `issues(id, project = :slug)` 存在性再分页读取脱敏事件堆栈与面包屑（`limit` 默认 10、上限 50，支持 `cursor`/`order`）。
  - `POST /api/v1/agent/projects/:slug/issues/:id/claim`（需 `issues:write`）：原子租约认领（见第 3 节）。
  - `POST /api/v1/agent/projects/:slug/issues/:id/heartbeat`（需 `issues:write`）：仅当前未过期持有者可续租。
  - `POST /api/v1/agent/projects/:slug/issues/:id/release`（需 `issues:write`）：仅当前持有者可释放租约（可选 `reopen: true` 将 `in_progress` 退回 `unresolved`）。
  - `PATCH /api/v1/agent/projects/:slug/issues/:id`（需 `issues:write`）：
    - 拒绝修改已归档 Issue（`archived_at IS NOT NULL` → `400`）；
    - 防脑裂：若存在其他未过期持有者租约 → `409 Conflict`；
    - 仅允许 `status ∈ {unresolved, in_progress, resolved, ignored}`（禁止伪造 `regression`），可更新 `assigned_to`、`resolution_note`、`resolution_pr_url`；置 `resolved`/`ignored` 时自动清空租约。
    - 管理员 `PATCH /api/v1/issues/:id` 置 `resolved`/`ignored` 或归档时同步清空租约。

### 3. 原子认领租约（Claim / Lease）与需求验证/人审闸门

#### 3.1 `requirements` 表新增列与索引（迁移 `0009`）
- 新增列：`claimed_by TEXT NULL`、`claimed_at`、`lease_expires_at`、`acceptance_criteria TEXT NULL`（≤4000 字符）、`pr_url TEXT NULL`（≤512 字符，同 `resolution_pr_url` 严格校验）、`verification_summary TEXT NULL`（≤4000 字符）、`idempotency_key TEXT NULL`（≤128 字符，仅可打印 ASCII）。
- 幂等唯一索引（双库均用部分唯一索引，**不使用** `ALTER TABLE ADD CONSTRAINT`）：
  `CREATE UNIQUE INDEX IF NOT EXISTS idx_requirements_project_idempotency ON requirements(project_slug, idempotency_key) WHERE idempotency_key IS NOT NULL;`
- **同步修复 `crates/core/src/pg_repository.rs::ensure_schema()`**：将 `CREATE INDEX` 重写逻辑修复为同时精确识别 `CREATE UNIQUE INDEX` → `CREATE UNIQUE INDEX CONCURRENTLY` 与 `CREATE INDEX` → `CREATE INDEX CONCURRENTLY`；SQLite `migrate()` 对 `0009` 的每条 `ALTER TABLE ADD COLUMN` 复用 `0007` 的列探测守卫；PG 提供 `migrations/postgres/0009_agent_auth_and_work_queue.down.sql` 按逆序安全回滚。
- **双库时间戳比较统一约定**：SQLite 所有新增时间列与 SQL 比较参数统一使用固定宽度 UTC `+00:00` 格式 `dt.to_rfc3339_opts(SecondsFormat::Micros, false)`（与存量 `+00:00` 字典序严格单调一致）；PG 侧统一使用 `TIMESTAMPTZ` + `to_micros(dt)`。

#### 3.2 `idempotency_key` 防跨权限泄露策略
- 仅在同 `project_slug` 下生效。若命中已有记录：
  - 当请求来自 `triage` / `admin`（可信内部）且同项目命中时，幂等返回 `200 OK` 及对应需求；
  - 当请求来自低权限 `write` Token（无读权限）时：若已存在记录的 `actor_id` 与当前 `token:<id>` 一致且 `trust_level == UntrustedExternal`，仅返回**最小回执** `200 OK` `{"id": ..., "seq_no": ..., "status": ..., "deduplicated": true}`（绝不回显内部 `ai_summary`、`verification_summary`、`resolution_note`、`backlog_ref`）；若 `actor_id` 不一致则返回 `409 Conflict`。

#### 3.3 租约认领并发协议（Issues 与 Requirements 统一）
- 认领者标识强制由服务端按 `token:<token_id>` 生成；`lease_secs` 默认 `1800`，钳制在 `60..=7200` 秒。
- **事务锁策略**：SQLite 统一使用 `BEGIN IMMEDIATE` + `sqlite_busy_retry_delay`；PG 统一使用 `BEGIN` + `SELECT ... FOR UPDATE` 行锁（与既有 `pg_requirements.rs` 一致，确保精确区分 `404 Not Found`、`400 Bad Request` 与 `409 Conflict` 并返回现持有人 `lease_expires_at`）。
- **可认领状态、自动状态推进与释放回退矩阵**：
  - **Issues**（`POST .../issues/:id/{claim,heartbeat,release}`，需 `issues:write`）：
    - 可认领：`archived_at IS NULL` 且 `status IN ('unresolved', 'regression')`（无有效租约）或 `status == 'in_progress'`（租约已过期或本人续领）；
    - `claim` 成功：`unresolved | regression → in_progress`；
    - `release(reopen=true)`：`in_progress → unresolved` 并清空租约；`release(reopen=false)` 仅清空租约。
  - **Requirements**（`POST /api/v1/agent/projects/:slug/requirements/:id/{claim,heartbeat,release}`，需 `triage`）：
    - 可认领：`archived_at IS NULL` 且 `status IN ('open', 'triaging', 'planned')`（无有效租约）或 `status == 'in_progress'`（租约已过期或本人续领）；
    - **人审安全门禁**：对 `trust_level == UntrustedExternal || !risk_flags.is_empty()` 的需求，**`claim` 仅允许认领已获管理员批准进入 `planned`（或已过期 `in_progress`）的条目**，严禁通过 `claim` 认领 `open`/`triaging` 并推进开发（返回 `403 Forbidden`）；
    - `claim` 成功：`open → triaging`（仅限内部可信无风险需求），`planned → in_progress`；
    - `release(reopen=true)`：`in_progress → planned`、`triaging → open`（严格保留既有冻结单测 `in_progress -> open` 禁止契约）并清空租约；
    - **租约清空矩阵**：Requirement 进入 `resolved | rejected | duplicate | needs_clarification | awaiting_approval` 或归档时自动清空租约；Agent `PATCH` 遇其他未过期持有者返回 `409 Conflict`、已归档返回 `400`。

#### 3.4 需求状态机扩展、人审目标态门禁与密钥脱敏
- 新增 2 个中间态：`needs_clarification`（需人类补充）、`awaiting_approval`（待人类批准）。
- 完整跃迁增量：
  - `open | triaging` → 新增可达 `needs_clarification | awaiting_approval`；
  - `planned` → 新增可达 `needs_clarification | awaiting_approval`；
  - `in_progress` → 新增可达 `needs_clarification`；
  - `needs_clarification` → `open | triaging | planned | rejected | duplicate`；
  - `awaiting_approval` → `planned | open | rejected | duplicate`。
- **目标态安全硬门禁（落在 `crates/core` 仓储层，同时守卫 `update_requirement` 与 `claim_requirement`）**：
  - 凡 `trust_level == UntrustedExternal || !risk_flags.is_empty()` 且当前状态不属于 `Planned | InProgress`（即尚未经管理员批准进入执行态）的需求，当 `actor_type == ActorType::Agent` 时，**一律禁止跃迁至 `Planned`、`InProgress` 或 `Resolved`**（映射为 `403 Forbidden`）；Agent 仅可将其更新为 `Triaging | NeedsClarification | AwaitingApproval | Rejected | Duplicate`。只有管理员在 `admin_routes` 批准推进至 `Planned` 后，Agent 方可认领进入 `InProgress` 并完结为 `Resolved`。
- **密钥脱敏（零循环依赖）**：
  - 在 `crates/server/src/requirement_routes.rs` 写入入口处调用 `pony_sentry_ingest::SanitizationPipeline` 对需求全部自由文本与 JSON 字段（`title`、`description`、`acceptance_criteria`、`verification_summary`、`resolution_note`、`ai_summary`、`note`、`context_json`）执行密钥正则脱敏（注意仅脱敏密钥，保留普通代码路径不被 `[USER_HOME]` 误伤），避免 `crates/core` 反向依赖 `crates/ingest`。

### 4. 统一编排队列接口（`work-queue`）与 Nonce 隔离全覆盖

- `GET /api/v1/agent/projects/:slug/work-queue`（需 `read` / `triage` / `issues:read` 任一）：
  - Query：`limit`（默认 20，上限 100）、`include_issues`（默认 true）、`include_requirements`（默认 true）、`updated_since`（严格 RFC3339 校验，非法返回 400；对 `issues` 过滤 `last_seen_at >= updated_since`，对 `requirements` 过滤 `updated_at >= updated_since`；文档注明接管超时租约时不应传 `updated_since`）、`only_unclaimed`（默认 true）。
  - **候选筛选（消除过期租约死锁）**：
    - `issues`：`project = :slug AND archived_at IS NULL` 且 `((status IN ('regression', 'unresolved') AND (claimed_by IS NULL OR lease_expires_at IS NULL OR lease_expires_at <= :now)) OR (status = 'in_progress' AND lease_expires_at IS NOT NULL AND lease_expires_at <= :now))`；
    - `requirements`：`project_slug = :slug AND archived_at IS NULL` 且 `((status IN ('open', 'planned') AND (claimed_by IS NULL OR lease_expires_at IS NULL OR lease_expires_at <= :now)) OR (status IN ('triaging', 'in_progress') AND lease_expires_at IS NOT NULL AND lease_expires_at <= :now))`；自动跳过 `needs_clarification` / `awaiting_approval` 及终态；对 `open` 态的不可信/带风险需求显式标记 `approval_required: true`。
  - **显式 Scope 裁剪反馈**：响应结构 `{ items, total_issues, total_requirements, omitted_due_to_scope: ["issues" | "requirements"], generated_at }`，杜绝因缺 Scope 导致 `total_issues: 0` 的静默盲区。
  - **确定性混排优先级**：`issue(regression, production)` & `requirement(p0)` → `issue(fatal/error, production, count DESC)` & `requirement(p1)` → 其余 `requirement(p2/p3/none)` 与非生产 `issue`（按时间倒序）。
- **`req_client.py` Nonce 隔离全字段白名单**：
  - `isolate_requirement` 追加：`acceptance_criteria`、`verification_summary`、`pr_url`、`claimed_by`、`idempotency_key`；
  - `isolate_issue` 追加：`error_type`、`trace_id`、`claimed_by`、`resolution_note`、`resolution_pr_url`；
  - 新增 `isolate_issue_event`：强制对 `payload` 整块序列化字符串、`release`、`environment`、`event_key`、`level` 执行 Nonce 包裹与标签逃逸中和；
  - 新增 `isolate_work_queue_item`：覆盖全部文本/元数据字段（`title`、`summary`/`culprit`、`environment`、`claimed_by`、`project_slug` 等）。

### 5. Web 控制台最小配套改动（零新依赖，原生 Hash 路由）
- `App.vue` 基于原生 `window.location.hash` + `hashchange` 监听支持 `/#/authorize?code=XXXX-XXXX` 视图（不引入 `vue-router`），渲染 `AuthorizeView.vue`：
  - 若 `session_origin !== 'manual'`（如 `trusted_peer`），阻断审批并引导使用 `ADMIN_TOKEN` 登录；
  - 展示 `user_code` 强核对提示、申请方、来源 IP（标注“仅供参考，请核对终端确认码”）、目标项目、scopes 复选框（写类 Scope 与 `create_workspace_if_missing` 明确高亮确认）与过期天数；支持一键批准/拒绝。
- `RequirementsView.vue` 与 `App.vue` Issue 抽屉：
  - 支持 `needs_clarification` / `awaiting_approval` 状态与一键「批准进入排期」按钮；
  - 完整展示 `ai_summary`、`verification_summary`、`acceptance_criteria`、`resolution_note`、`claimed_by`、`linked_issue_id` 与外链 `pr_url`/`resolution_pr_url`（所有外链强制 `isSafeHttpUrl()` + `target="_blank" rel="noopener noreferrer"`）。

## Alternatives considered

1. **强制将所有线上 Issue 自动晋升（promote）为 `Requirement(kind=bug)` 再由 Agent 处理**
   - 落选理由：制造 `issues.status` 与 `requirements.status` 双状态源，需维护复杂的双向状态同步与回归唤醒逻辑，且破坏 `issues` 天然的指纹聚合与回归语义。改为“Issue 直接 Bug Fix + 读侧 `work-queue` 聚合编排”后，数据模型更干净且无状态漂移。
2. **使用 OAuth2 Authorization Code + 本地回调端口（`http://127.0.0.1:<port>/callback`）代替 Device Flow**
   - 落选理由：Coding Agent 常运行在远程 SSH 服务器、Docker/Linux 沙箱或无浏览器的云端容器内，无法从用户本机浏览器回调到 Agent 所在机器的 `127.0.0.1`。Device Flow 只需用户点开 Tailnet 链接确认，Agent 通过轮询换取 Token，天然适配跨机器与沙箱场景。
3. **将批准后的明文 Token 加密持久化到数据库表中，供 Agent 任意时间领取**
   - 落选理由：增加密钥管理复杂度与持久化泄露面。改用进程内有界 `DeviceTokenVault`（上限 100 条、120 秒超短 TTL、单次读取即销毁）与单副本现状完全匹配；即便进程重启，仅需重新发起一次 10 秒的 Device Flow，零明文落盘风险。
4. **复用现有 `ADMIN_TOKEN` 或开放 `admin_routes` 到公网供 Agent 调用**
   - 落选理由：严重违背 `2026-10-22-console-tailnet-trust.md` 与 `2026-12-10-workspace-requirements-collector.md` 的安全红线（全局权限、不可按项目吊销、破坏 Tailnet 信任边界）。
5. **在 `crates/core` 内部反向依赖 `pony-sentry-ingest` 执行需求密钥脱敏**
   - 落选理由：`pony-sentry-ingest` 已依赖 `pony-sentry-core`，反向依赖会导致 Cargo 循环依赖。改为在 `crates/server/src/requirement_routes.rs` 路由层调用脱敏函数，保持 crate 依赖有向无环。

## Consequences

### Acceptance criteria (verified)

1. **迁移与双存储一致**：`0009_agent_auth_and_work_queue.sql`（SQLite + PG + PG `.down.sql`）幂等执行通过；`pg_repository.rs::ensure_schema()` 正确重写 `CREATE UNIQUE INDEX CONCURRENTLY`；SQLite `0009` 使用列探测守卫与固定宽度 UTC `+00:00` 时间格式；空库与老库升级测试通过。
2. **Device Flow 安全闭环**：
   - `deploy/k3s/app.yaml` 对 `/api/v1/agent/auth/device`（5/min）与 `/api/v1/agent/auth/token`（20/min）拆分 `Exact` 路由与 8KB buffering，无 `CorsLayer`、无 Tailnet 免鉴权、无 `cert-manager` 冲突；
   - 单 IP（≤5）与全局（≤200）pending 配额、`DeviceTokenVault`（≤100、120s TTL、单次领取销毁）、`TRUSTED_PROXY_CIDRS` 右侧倒数第 1 跳 `requester_ip` 提取全部经单测与集成测试验证；
   - 全部 4 个 `/api/v1/auth/device-requests*` 严格拒绝 `TrustedPeer`（403）和越权扩权（400）；并发双领仅一次 200；控制台根路径附带防点击劫持安全头；
   - `req_client.py auth login --wait` 端到端通过，无 `device_code`/`token` 泄露，原子 `0o600` 落盘且拒绝 symlink；业务命令遇 401/403 只返回结构化指引不隐式调 `/device`。
3. **Agent 直接 Bug Fix、租约防撞车与人审硬门禁**：
   - `issues:read` 跨项目及 `project IS NULL` 访问 `issues/:id` 与 `/events` 均返回 404；
   - `issues:write` 与 `triage` 原子 `claim`/`heartbeat`/`release`/`PATCH` 并发竞争仅一方成功、另一方 409；过期租约重新进入 `work-queue` 且允许其他 Agent 接管；`release(reopen=true)` 不破坏 `in_progress -> open` 冻结单测；
   - 仓储层强制阻断 Agent 对 `untrusted_external` / 带 `risk_flags` 未批准需求通过任何路径（含 `open`/`triaging`/`needs_clarification`/`awaiting_approval`/`claim`）进入 `planned`/`in_progress`/`resolved`（403）；
   - 低权限 `write` Token 命中 `idempotency_key` 仅返回最小回执或 409，不泄露内部字段。
4. **统一编排与提示词注入隔离**：
   - `GET /api/v1/agent/projects/:slug/work-queue` 返回确定性混排列表与 `omitted_due_to_scope`，正确纳入过期租约项并排除未过期已认领与挂起态项；
   - `req_client.py` 对 `work-queue`、`issue` 详情、`events[].payload` 及全部新增字段执行随机 Nonce 包裹与标签逃逸中和。
5. **全量质量门禁**：`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cd web && pnpm test && pnpm build`、Python Skill 单测、`bash .meta/gates/adr-verify.sh` 全部通过，且 `README.md` 与 `deploy/k3s/app.yaml` 同步更新。

### Residual risks & mitigations

1. **Device Flow 公网滥用与钓鱼风险**：通过 `Exact` 拆分限流（`/device` 5/min）+ 单 IP（5）/ 全局（200）pending 配额 + `CONSOLE_BASE_URL` 静态校验 + 防点击劫持头 + 控制台 `user_code` 强核对与来源 IP 辅助提示联合缓解。
2. **单进程内存 `DeviceTokenVault` 重启丢失**：管理员批准后 120s 内若服务恰好重启，领取返回 `410 Gone`，Skill 提示重新发起 `auth login` 即可，作为单副本零明文落盘的显式权衡。
3. **租约过期期间的“脑裂”回写**：`PATCH` 时若目标当前被其他未过期持有者认领，返回 `409 Conflict` 拒绝覆盖；人类管理员在 `admin_routes` 保持强制覆写权。
4. **SQLite 存量历史行时间格式异构**：新增列统一固定宽度 `+00:00` 写入，且与既有 `Utc::now().to_rfc3339()`（同样 `+00:00`）保持同构；`updated_since` 在 handler 严格解析为 `DateTime<Utc>` 后再格式化绑定。
