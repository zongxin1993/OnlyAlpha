# ADR 0110: Four-Layer Quant Asset Model and Local Example Boundary

- Status: Accepted
- Date: 2026-09-03
- Related: ADR 0069, 0070, 0076, 0098, 0108

## Decision

Quantitative assets have four semantic responsibility layers:

1. **L1 Mathematical Operator** is a deterministic transformation meaningful without financial context.
2. **L2 Financial Indicator** is a deterministic Calculation with stable financial/descriptive meaning and no predictive Target
   hypothesis.
3. **L3 Alpha Factor** is a hypothesis-bearing Calculation or canonical Calculation composition used to explain or predict a
   Research Target.
4. **L4 Strategy** is a canonical decision asset combining admitted Features, Factors and eligibility/selection logic into
   deterministic signal, selection or rank semantics.

这四类是业务语义分工。插件承载的 L1 至 L4 另按 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 区分，不能从资产类别推断进程、执行授权或插件权限。

## 实现与依赖

- 算子由 [operators](../../crates/operators/README.md) 提供，指标和其他因子通过[计算库](../../crates/calculation/README.md)编译为类型化 DAG。指标只组合已认证算子，滚动状态归算子内核。
- 因子每个标的、时点给出单一标量。预测标签属于研究评估。策略采用回调读取只读上下文，Runtime 处理订单意图、风控和执行。禁止由上层资产反向定义基础算子语义。
- Agent 可以提出和组合假设。缺失的通用算子或指标要单独审查与认证，不能隐藏在策略中绕过准入。
- PostgreSQL 保存私有资产草稿与不可变修订。正式执行绑定已冻结的版本、参数、接口、工件与代际。策略运行身份来自正式冻结的策略修订。
- [因子示例](../../examples/factor/)、[指标示例](../../examples/tb-lib/)和[策略作者示例](../../examples/strategy/)用于演示正式入口。示例文件的位置、可读取性或展示名称不能授予运行资格。
