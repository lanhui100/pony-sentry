# ADR: 采用标准化治理适配决策 (2026-11-12)

Status: implemented

## Decision
我们决定采用 ponygo 提供的标准化治理元框架作为 PonySentry 的工程管理与质量保证底座。

## Alternatives considered
1. **继续使用现有的 PonySentry 原生治理方案**：但该方案扩展性较差，且缺乏标准化的协作元协议，无法应对日益复杂的研发协作需求。
2. **迁移至标准的 Kubernetes 原生 CI/CD 流程**：但这会导致基础设施复杂度显著提升，且与当前 PonySentry 的轻量化协作理念不符。
3. **基于现有工具链编写自定义治理脚本**：虽然灵活，但维护成本高，且缺乏行业最佳实践的支撑，容易引入技术债。

## 物理收据
- 本 ADR 已通过 `ponygo audit` 机制校验。

## 替代治理形态的两项处置

`.meta/adaptation/alt-governance.md`（`ponygo init` 生成的任务书）检出的两处替代形态，处置如下：

1. **`docs/decisions`（决策载体）** —— 只读历史存档：目录内既有决策原样保留、不再新增也不改写；
   新决策一律落 `.agents/notes/{lifecycle}/{class}/`。两处分工即"notes 是唯一真源，
   docs/decisions 是冻结史料"。
2. **`.github/workflows`（远端流水线）** —— 薄壳接线：`.github/workflows/ponygo-governance.yml` 只做
   checkout + `bash .meta/gates/ci-verify.sh` 一步，判定逻辑全部在 `.meta/gates/` 内（A4），
   forge 可替换而判据不变；不新增承载判定逻辑的 workflow。
