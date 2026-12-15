# Agent Note: 门禁资产刷新到框架模板 v2（消除存量漂移）

Status: implemented

## Problem

本仓的框架门禁资产停留在 2026-11-12 的注入版本，与 `ponygo` 内嵌模板不一致：

- `ponygo status` 判据 2.1（框架门资产漂移）持续 `exit 1`，8 个骨架文件被标 `[unknown]`；
- `pre-push` 钩子内联跑 `ponygo status`，于是**任何** `git push` 都被拦，只能用 `--no-verify` 绕过——门禁从"守卫"退化成"必须绕开的噪音"，而绕过又把 `cargo check`/`cargo test` 一并跳过；
- 旧版门禁留有可判定性缺口：A1 在 A6（归档封印门）缺失时静默放行、`adr-verify.sh` 把未知选项当"宽参"跳过、`no-residue.sh` 的 rg 分支默认尊重 ignore 规则（被 ignore 的文件里残留的符号查不到 = 假绿）；
- `.meta/.ponygo-seed`（植入基线）从未入库，漂移只能分类为 `unknown`，无法区分"实例仍是植入字节（stale）"与"实例侧被改过（modified）"。

## Decision

按框架给定的唯一刷新路径处理，不手工编辑门禁资产：

1. `ponygo upgrade apply` 把宇宙内 8 个漂移文件（`adr-verify.sh`、`adr-verify.spec.sh`、`archive-verify.spec.sh`、`no-residue.sh`、`no-residue.spec.sh`、`verify-note.sh`、`governance-review/SKILL.md`、`.meta/gates/README.md`）逐字节刷新为内嵌模板，并写入 `.meta/.ponygo-seed` 重签植入基线（framework `b1447338`）。
2. `ponygo init` 把 `.meta/gates/pre-commit` 的哨兵块 v1 升级为 v2（`adr-verify.sh` 缺失时 fail-closed，而非静默放行），并生成 `.meta/adaptation/alt-governance.md` 适配任务书。
3. `ponygo init --repair-skeleton` 补齐两个可选库文件（`pg-pr-description`、`pg-public-content-check`），`catalog.tsv` 同步登记。
4. `.meta/.ponygo-seed` 与 `.meta/adaptation/alt-governance.md` 入库（本仓首例）；此后 `ponygo upgrade --check` 可把漂移分类为 stale/modified，而不是一概 unknown。
5. `.meta/gates/backlog-gate.spec.sh` 的 H 段夹具同步补齐：v2 哨兵块在缺 `adr-verify.sh` 时 fail-closed，而该夹具此前只复制 `pre-commit` 与 `backlog-gate.sh`，导致「门在场 → 提交放行」的控制组被哨兵块误拒（本地与 CI 同红）。夹具现按 `pre-commit` 是否引用该门来决定是否连带复制 `adr-verify.sh` / `archive-verify.sh` / `verify-note.sh`——判据是按内容探测，不按仓名臆断。该 spec 属实例资产（不在 `UPGRADE_UNIVERSE` 内），由本仓维护。

刷新带来的门禁语义变化（均为收紧，非放宽）：A6 缺失/被清空/被换成空壳一律 fail-closed；`adr-verify.sh` 未知选项 fail-closed 且 `--diff-filter` 含 `D`（删除 ADR 必须同提交入册简化记录）；`no-residue.sh` 加 `--no-ignore`，检索面与退化 grep 路径同口径；`verify-note.sh` 支持 `--json` 与存量违例基线棘轮（`.meta/notes-baseline.json`，本仓未使用）。

验收（本机可复跑）：`ponygo status` → `rc=0`，`骨架文件与模板一致（17 个骨架文件齐全，逐字节比对）`、`植入基线：in-sync 17 / stale 0 / modified 0 / unknown 0`、`骨架可选资产齐全（11 个库文件）`；`ponygo upgrade --check` → `rc=0`；`bash .meta/gates/adr-verify.spec.sh` → `##SPEC asserts=40 rejects=25`，`rc=0`；`bash .meta/gates/no-residue.spec.sh` → `##SPEC asserts=34 rejects=11`，`rc=0`；`bash .meta/gates/ci-verify.sh` → `rc=0`；`bash .meta/gates/backlog-gate.sh` → `rc=0`；`bash .meta/gates/archive-verify.sh check` → `rc=0`。

## Alternatives considered

- **手工编辑 8 个门禁文件对齐模板**：框架明文规定门资产是**不可变资产**（实例侧不编辑），手抄一旦漏行就制造"看起来对齐"的新漂移，且下次 `upgrade` 仍判 drift。落选。
- **维持现状，继续用 `git push --no-verify`**：每次推送都连带跳过 `cargo check`/`cargo test`/`dev-docs lint`，等于把整个 pre-push 层关掉；且 `ponygo status` 的红会掩盖真正的新漂移。落选。
- **删掉 `.meta/gates/` 里的门或把它从 `pre-push` 摘掉**：把门禁从流水线里移除只是让红灯消失，判定能力归零。落选。
- **只刷新 ADR 相关文件、不动 no-residue/pre-commit**：局部对齐后 `upgrade --check` 仍非零，漂移照旧红，等于没治。落选。
- **`ponygo upgrade adopt` 冻结存量违例**：`adopt` 只豁免 ADR 格式违例（本仓 36 条决策全部合规、无违例可冻结），与门资产漂移是两条判据，用了也不影响 2.1。落选。

## Consequences

- `ponygo status` / `upgrade --check` 全绿，`git push` 的 pre-push 层恢复可执行（本仓自此不再需要 `--no-verify`）。
- 门禁收紧后行为有变化：删 ADR 必须同提交入册简化记录（1.11 的 `Reintroduction conditions`）；`no-residue.sh` 会检索被 ignore 的文件，此前"零残留"的结论可能在下次登记清单后翻案。
- `.meta/.ponygo-seed` 入库带来一条维护纪律：**禁止手填**，只能由 `init`/`upgrade apply` 写入；它只做 provenance 分类，缺失/损坏只降级为 unknown，不改变退出码，所以不是新的门。
- `.meta/adaptation/alt-governance.md` 是 `ponygo init` 幂等重写的任务书（勿手工编辑）；其两项适配在本仓已成立：`docs/decisions` 只读、新决策一律落 `.agents/notes/`（见 `2026-11-12-alt-governance.md`）；远端流水线由 `.github/workflows/ponygo-governance.yml` 薄壳调 `bash .meta/gates/ci-verify.sh`。
- 回滚路径：`git revert` 该提交即回到旧门资产（旧版门禁功能可用，只是漂移判定 2.1 会重新变红）；`.meta/.ponygo-seed` 删除即退回 unknown 分类，不影响判定面。
