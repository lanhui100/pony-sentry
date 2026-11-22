# backlog/ —— 唯一活账本（v3 批次日志，fold-on-read）

判定真源 = `scripts/backlog.mjs`（本文件只做指针，不复刻判据）。模型标记见 `MODEL`（内容 `v3`）。

## 布局

| 路径 | 角色 | 可写性 |
|---|---|---|
| `backlog/log/<批次>.jsonl` | 活跃批次日志（一次会话/一个发布面一个文件，只追加） | 只写**本会话自己的**批次文件 |
| `backlog/archive/batches/<year>/` | 已归档批次 + `manifest.sha256` 封存清单 | 只读（归档动作除外） |
| `backlog/archive/tasks-<YYYY>.jsonl` | v2 遗留归档（迁移期历史，fold 时并入） | 只读 |
| `backlog/legacy/` | 旧载体史料（原 `backlog.md`），冻结 | 只读 |
| `backlog/.locks/`、`backlog/.state/` | 任务租约与当前批次指针（本地运行时） | 不入仓（见 `.gitignore`） |

## 日常命令

```bash
node scripts/backlog.mjs list                       # 活跃视图
node scripts/backlog.mjs record --category Task --title "..." --fingerprint "区域::符号" --surface <surface>
node scripts/backlog.mjs start <ID> --owner <session> --paths <a,b>
node scripts/backlog.mjs resolve <ID> --evidence "可复跑命令 + rc"
node scripts/backlog.mjs fold                       # 折叠视图 + 对账条数
node scripts/backlog.mjs lint && node scripts/backlog.mjs doctor && node scripts/backlog.mjs verify-archive
```

## 三条硬规则

1. **只经 CLI 改账本**：手写批次事件会被 `lint` 抓（结构/时间倒退/重复 record）；归档只读。
2. **新 ID = `B` + epoch 毫秒**；旧短 ID（`B001`–`B004`）原样保留。
3. **归档时机**：批次内任务全部 done **且**随版本发布之后（发版 housekeeping 或每周兜底）；
   归档 = `node scripts/backlog.mjs archive --release <v>`（移动 + 清单追加 + `verify-archive` 校验）。

## 门禁

- 本地：`core.hooksPath = .meta/gates`，`pre-commit` 在 `adr-verify` 哨兵块之外调用
  `.meta/gates/backlog-gate.sh`（缺脚本即 fail-closed 拒绝提交）；
- CI：`.github/workflows/ci.yml` 的 `tier3-gates` 有独立 step 跑 `backlog-gate.sh` 与
  `backlog-gate.spec.sh`；
- 自检：`bash .meta/gates/backlog-gate.spec.sh`（P1–P3 放行 + N1–N8 拒绝 + H 钩子接线）。

迁移决策与丢字段取舍见
`.agents/notes/implemented/process/2026-11-22-migrate-backlog-ledger-to-v3-batch-log.md`。
