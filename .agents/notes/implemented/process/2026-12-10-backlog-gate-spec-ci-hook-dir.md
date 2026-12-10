# Agent Note: backlog-gate.spec 按已提交布局解析钩子目录（修 CI 假红）

Status: implemented

## Problem

`.meta/gates/backlog-gate.spec.sh` 的 H 段（pre-commit 接线）取钩子目录的方式是
`git config --get core.hooksPath`，缺失时回落到硬编码 `.githooks`。`core.hooksPath` 是**本地**
配置（`.git/config` 不入库），因此 CI 全新检出上它恒为空，spec 直接以
`spec: FAIL H 缺 .githooks/pre-commit（本仓未接线 pre-commit）` 非零退出——而本仓实际提交的钩子
在 `.meta/gates/`（`pre-commit` 与 `backlog-gate.sh` 都在版本控制里）。也就是说门禁本身没坏，
是 spec 的夹具寻址方式在 CI 形态下假红，`.github/workflows/ci.yml` 的
`Backlog Ledger Gate Self-Spec` step 长期红着。

复现（不依赖 CI）：`git clone --local` 出全新检出后跑 `bash .meta/gates/backlog-gate.spec.sh`，
`core.hooksPath` rc=1 → spec rc=1。

## Decision

1. 把解析抽成 `resolve_hook_dir <repo-root>`：先取 `core.hooksPath`（且目录内真有 `pre-commit`），
   取不到再按**已提交布局**候选 `.githooks` → `.meta/gates` 探测；都没有才以
   `H 缺 …（已探测 core.hooksPath/.githooks/.meta/gates）` fail-closed。H 段改为调用该函数。
2. 新增断言 H2：在 `mktemp` 夹具里造一个只有已提交钩子目录、没有本地 `core.hooksPath` 的仓，
   断言 `resolve_hook_dir` 的结果仍指向真实存在的 `pre-commit`。先断言夹具确实没有本地配置
   （否则测的是另一条分支），再判解析结果——避免「测试自己给自己盖章」。
3. 头部断言清单与最终 PASS 文案同步加 H2（文档与判据同处一文件，同提交更新）。

验证：本仓 `bash .meta/gates/backlog-gate.spec.sh` rc=0；`git clone --local` 出的全新检出 rc=0；
负向对照（把回落逻辑改回 `dir=${dir:-.githooks}` 的仓）得
`spec: FAIL H2 …（解析出 .githooks）` rc=1，证明 H2 能抓到真实回归而不是恒真。

## Alternatives considered

- **在 CI 里 `git config core.hooksPath .meta/gates` 再跑 spec**：否决。那等于把「CI 形态」当成
  特例打补丁：漏配一次就重新变红，且本地与 CI 跑的不是同一份判据；门禁测试应当对「没有本地
  配置」这一常态自证成立。
- **在仓库里提交 `.githooks/pre-commit` 转发壳**：否决。等于为迁就 spec 的硬编码再维护一份钩子
  入口，形成两个真源（`.githooks/pre-commit` 与 `.meta/gates/pre-commit`），与
  `.agents/notes/implemented/process/2026-11-22-migrate-backlog-ledger-to-v3-batch-log.md`
  确立的「钩子只有一处接线」相悖。
- **H2 用 `GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath` 把 hooksPath 置空后自递归跑整个
  spec**：否决（实测不可行）。该覆盖对所有子进程 git 生效，夹具里 `git config core.hooksPath`
  写入的本地值在读取时被压成空，H 的「门缺失必须拒绝提交」环节因钩子根本没跑而失败——为了让
  一条判据成立而破坏另一条，等于用假信号换假绿。
- **不测、只改解析并靠 review**：否决。这正是本次要修的失效模式（判据只在 CI 形态下才不成立），
  不留一条能在本地复现 CI 形态的断言，下一个改这段的人还会踩。

## Consequences

- CI 的 backlog 自检 step 不再因本地配置缺失假红；本地与 CI 跑同一份判据。
- 新增 H2 让 spec 多一次 `git init` + 一次解析调用（毫秒级），仍在 40s 上限内（实测本仓与
  全新检出均 < 2s）。
- 候选目录写死 `.githooks` / `.meta/gates`：若将来换第三处布局，需同步扩展候选列表——这一点
  靠 review，`verify-note.sh` 不看脚本内容。
