# Agent Note: Device Flow 上线的生产落地配置（入口清单与环境变量）

Status: implemented

## Problem

`aad09a9` 把 Device Flow 授权、Issue 直接修复与统一工作队列带进代码，但生产环境只有代码不足以让能力可用，缺三处落地物：

1. **公网入口未进集群**：`deploy/k3s/app.yaml` 里的 `/api/v1/agent/auth/device`、`/api/v1/agent/auth/token` 两条 Exact Ingress 与三个限流/缓冲中间件只在仓库清单中，集群里没有，公网调用返回 404——Agent 无法从任意网络发起授权。
2. **`CONSOLE_BASE_URL` 未配置**：服务端只能返回相对路径 `/#/authorize?code=...`，Agent 侧拿到的 `verification_uri_complete` 在终端里不可点击，管理员得自己拼 tailnet 地址。
3. **`TRUSTED_PROXY_CIDRS` 未配置**：服务端只能看到 TCP 对端地址，而生产链路是 `公网 → svclb → Traefik → Endpoints(节点 IP) → 服务`。实测未配置时 `requester_ip` 落库为 `100.109.160.11`（节点 IP），所有外部 Agent 被合并成同一个来源：单 IP pending 配额互相挤占（第 5 个请求即 429）、审计字段失去意义。

## Decision

按 `deploy/scripts/deploy-console.sh` 完成一次常规生产部署（web 构建 → release 二进制 → 安装 → 自检），并在同一窗口补齐三项落地配置：

1. **部署前置一次加密备份**：`systemctl start pony-sentry-backup.service` 产出 `pony-sentry-20261215T0940.dump.age`（age 加密 + sha256），确保 `0009` 迁移前的可回滚点不依赖当日 03:31 的定时快照。
2. **`kubectl apply -f deploy/k3s/app.yaml`**：新增 `pony-sentry-public-device-auth-init`（device，5/min burst 5）与 `pony-sentry-public-device-auth-poll`（token，20/min burst 25）两条 Ingress，配套 `device-auth-{device,token}-ratelimit` 与 `device-auth-buffering`（8KB）中间件。既有 `public-ingest` / `public-agent` 未变更，暴露面增量仅这两条 Exact 路径。
3. **生产 env 追加两个变量**（`/etc/pony-sentry/pony-sentry.env`，改前 `cp -a` 备份为 `.bak-<时间戳>`）：
   - `CONSOLE_BASE_URL=http://devserver.taildb165c.ts.net:3000` —— 授权确认页只经 tailnet 控制台可达（公网入口不承载 `/#/authorize`），故基址取 MagicDNS 入口，不用公网域名。
   - `TRUSTED_PROXY_CIDRS=10.42.0.0/16,100.95.193.103/32,100.109.160.11/32,100.101.210.108/32,100.105.241.39/32,100.97.143.121/32` —— 集群 Pod 网段 + 各节点 IP；服务端取 XFF **最右跳**（对齐 Traefik `ipStrategy.depth: 1`），首跳由客户端自填，不可信。
4. **同提交补文档**：`deploy/systemd/pony-sentry.env.example` 新增这两项变量及其语义（含"未配置会把所有外部 Agent 合并成一个来源"的失效模式），`README.md` 的 config 表登记同一事实，正文段落改为指向 config 表（一个事实一个家，避免两处漂移）。

验收（本机可复跑）：`curl -fsS http://127.0.0.1:3000/healthz` 返回 `{"db":"up"}`；公网 `POST https://sentry.ponyjob.top/api/v1/agent/auth/device` 返回 201 且 `verification_uri_complete` 为 tailnet 绝对地址；`requester_ip` 落库为真实客户端 IP 而非节点 IP；单 IP 第 6 次请求起 429；`GET /api/v1/issues` 公网仍 404；`GET /api/v1/auth/device-requests` 对可信对端 403、匿名 401。

## Alternatives considered

- **用公网域名做 `CONSOLE_BASE_URL`**：链接对 Agent 直接可点，但审批页只经 tailnet 开放，公网域名打开是 404；把审批页也搬到公网等于把管理面暴露给外网，与 ADR 004 的"控制台只走 tailnet"直接冲突。落选。
- **不配 `TRUSTED_PROXY_CIDRS`，改在 Traefik 侧放开更多限流额度来掩盖 IP 合并**：只是把配额冲突推迟，审计字段仍然失真，且放宽限流会削弱公网 Device Flow 的防滥用能力。落选。
- **信任 XFF 首跳（客户端最左值）**：客户端可任意伪造，等于把 pending 配额与审计字段交给攻击者控制。落选，只取最右跳。
- **把 `TRUSTED_PROXY_CIDRS` 填 `0.0.0.0/0`**：任何直连来源都能伪造 XFF，配置看起来能跑通但防线归零。落选。
- **本次不落文档，等下个版本一起补**：`same-commit` 规则要求改配置语义的那次提交同步更新文档的家，且这两个变量的失效模式（相对路径、IP 合并）恰好只在生产链路显现，留到下次等于让下一个人重踩。落选。

## Consequences

- 生产 Device Flow 公网链路可用，限流与请求体上限由 Traefik 承担，服务端 pending 配额（单 IP）随之真正按客户端隔离。
- `TRUSTED_PROXY_CIDRS` 是**拓扑耦合**：节点 IP 增删或 Pod 网段变更后需同步更新，否则 `requester_ip` 会退回节点 IP。当前部署为单副本 + 固定节点，暂不自动化。
- 授权确认页仍只经 tailnet 可达，公网 Agent 拿到链接后需由具备 tailnet 权限的管理员打开——这是 ADR 004 的既定取舍，不是本次遗留缺陷。
- 回滚路径：二进制由部署脚本自动备份并可回滚；env 有 `.bak-<时间戳>`；`0009` 迁移提供 `migrations/postgres/0009_agent_auth_and_work_queue.down.sql`；新增 Ingress/中间件可单条 `kubectl delete` 撤回而不影响既有入口。
