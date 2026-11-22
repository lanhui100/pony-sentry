# Agent Note: Migrate Backlog Ledger to v3 Batch Log

Status: implemented

## Problem

本仓的活账本一直是单文件 Markdown（`backlog/backlog.md`：手写「进行中/待办/已完成」三张表），
只能靠人读、没有任何机械校验：一条本已完成的任务可以永远留在「待办」里，也可以被随手改号或重复登记，
而门禁与 CI 都看不见。同期全局 `pg-backlog` 技能已把账本模型推进到 v3（写 = 每次会话一个
`backlog/log/<批次>.jsonl` 只追加文件，读 = 按时间 fold 出视图，归档 = 按批移动 + `manifest.sha256` 封存），
其存在理由正是 v2 单文件账本在并发会话下的行尾/计数器冲突（#40 与 #41 的实证）。

本仓同时缺三件东西：① 账本模型标记（无 `backlog/MODEL`）；② 随仓的判定真源
（`scripts/backlog.mjs` 与迁移脚本）；③ 门禁接线（本地 pre-commit 只跑 ADR 格式门，CI 只跑
fmt/clippy/secret/test，账本无人看守）。因此迁移必须一次性把「载体 + 工具 + 门禁」补齐，
而不是换一种手写格式。

## Decision

1. **旧载体冻结，不删除**：`backlog/backlog.md` 用 `git mv` 移入 `backlog/legacy/backlog.md`，
   原貌保留为只读史料；活账本改由 v3 批次日志充当。
2. **ID 映射规则**：旧短 ID（`B001`–`B004`）**原样保留**，因为它们已出现在 ADR 与发布记录里，
   改号会让史料与账本对不上；v3 之后新任务的 ID = `B` + epoch 毫秒（跨会话不撞号，见
   `scripts/backlog.mjs` 的 `allocateId`）。本仓 `ID_RE = /^B\d{3,}$/` 同时容纳两种形态。
3. **丢字段取舍**：旧 Markdown 表只有「ID / 任务 / 完成日期 / 归档 Spec / 备注」五列，而 v3 任务行
   必填 `category / priority / status / created_at / metadata.fingerprint`。于是：
   - `完成日期 2026-10-07` → `closed_at`；同一日期**兼作 `created_at`**（旧表无创建时间，
     宁可标一个偏晚的创建时间，也不伪造更早的历史）；
   - `备注` 列 → `evidence`（v3 里 done 必须有复核证据，正好对应旧表这一列）；
   - `category` 统一填 `Task`、`priority` 统一填 `P1`（旧表无这两列，不臆测具体等级）；
   - `source_ref` 指向 `backlog/legacy/backlog.md`，保住「这条记录从哪来」的血缘；
   - `归档 Spec` 列在 4 条里全是 `-`，无信息量，丢弃。
4. **迁移走官方脚本的两段式，不手写批次事件**：先把 legacy 转成 v2 形状
   （`backlog/tasks.jsonl` 放一条活跃的「迁移执行项」+ `backlog/archive/tasks-2026.jsonl` 放 4 条
   已闭环历史），再跑 `scripts/backlog-migrate-v2-v3.mjs --surface legacy-migration` 由脚本生成
   基线批次与 `backlog/MODEL`。理由是脚本自带「fold 对账失败即回滚」的安全边界，手写批次则要自己
   实现同样的对账。
5. **迁移是一条原子提交**：`MODEL` + 基线批次 + `legacy/` 冻结 + `tasks.jsonl` 删除同提交落地，
   禁止半迁移；回滚点是迁移前的 `git tag`。
6. **门禁接线（三处）**：`core.hooksPath` 维持 `.meta/gates`，把 `backlog-gate.sh` 的调用插在
   `adr-verify` 哨兵块**之外**（块内会被 ponygo 重写覆盖），且门脚本缺失时 fail-closed 拒绝提交；
   CI 在 `tier3-gates` 加独立 step 跑 `backlog-gate.sh` + `backlog-gate.spec.sh`（先 `setup-node`，
   v3 判定真源是 node 脚本）。
7. **归档时机**：批次内任务全部 done **且**随某个版本发布之后才归档（发版 housekeeping 或每周兜底）。
   本次基线批次只有一条「迁移执行项」，迁移当刻不归档；闭环后再按版本归档。

## Alternatives considered

- **继续用 `backlog/backlog.md` 手写 Markdown**：零成本，但没有任何机械可查的承诺——表格行序、
  done 条目、编号唯一性全靠人眼，且无法接门禁；与「凡机械可查的承诺配一条非零退出命令」的常载命约
  直接冲突，故放弃。
- **只迁移不接线门禁（保留脚本但不进 pre-commit/CI）**：迁移后账本仍无人看守，等于把 v2 的隐患
  换个文件名；且 `pg-backlog` 明确指出「钩子前提不装配时本地门禁静默失效」，静默失效比没有门更危险
  （给出虚假安全感），故不采用。
- **迁移脚本的 early-return 分支直接删 `tasks.jsonl`，随后手工补 `MODEL`**：本仓 legacy 侧全是
  done 记录，实测会走到脚本「没有需要接管的新行」早退分支，它**只删 `tasks.jsonl` 而不写 `MODEL`**，
  迁移后 `lint`/`doctor` 双双 exit 1。手工补 `MODEL` 等于绕过脚本的对账回执（无「迁移前 N/done M
  = 迁移后 fold N/done M」证据），故改为在 v2 形状里放一条真实的活跃「迁移执行项」，让迁移走正常
  分支、由脚本自己写对账收据。
- **`--adopt-v2` 接管模式**：该模式用于「main 已 v3，在途分支又带回 `tasks.jsonl`」；本仓尚不是 v3，
  前提不满足（脚本会以 `--adopt-v2 需要目标已是 v3` 拒绝），故不适用。

## Consequences

- 账本判定有了单一真源（`scripts/backlog.mjs`），`lint` / `doctor` / `verify-archive` 三绿成为
  可复跑收据；本地 pre-commit 与 CI 双向兜底，账本再不会被静默改坏。
- 代价：多三层间接（`backlog/log/*.jsonl` → fold → 视图），读账本必须用 CLI（`list` / `fold`）而不是
  `cat` 一个文件；旧 `backlog.md` 从此只读，新增条目一律进批次日志。
- 迁移期丢字段的取舍（`created_at` 回填、`category`/`priority` 统一）已如实记在本条，后续若要细分
  优先级，只能新增事件修正，不能回改历史行。
- 本仓新增 node ≥18 的运行时依赖（门禁与 CLI 均为 node 脚本）；无 node 时门禁 fail-closed 而非静默跳过。
- 已知边界：legacy 4 条 done 进入 `backlog/archive/tasks-2026.jsonl`（v2 遗留归档，只读、fold 时并入），
  不占用批次编号；它们无法再被 `start`/`annotate`，回归需开新任务并引用旧 ID。
