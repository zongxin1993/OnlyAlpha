# ADR 0154：金融指标采用声明式因子

- 状态：已接受
- 日期：2026-12-01
- Constitution Impact: NO

## 背景

金融指标与其他确定性因子共用算子注册表、向量／事件执行和冻结定义。仓内指标公式已经有声明式入口，独立指标库没有仓内调用方。保留两套组合入口会增加数值对照和状态维护成本。

## 决定

TA-Lib 因子以可执行的 JSON 数学公式发布。技术指标、K 线形态和统计函数分别存放在 `examples/tb-lib/indicator/`、`examples/tb-lib/pattern/` 和 `examples/tb-lib/statistic/`，逐点对照官方 Rust 0.8.3 的输出，参考数据统一放在 `test-data/ta-lib-0.8.3/`。数学及数据转换由仓内算子承担。每份因子只有一个信号，多信号指标由 `<组名>.group.json` 引用独立信号。因子加载后经 `crates/calculation` 编译为由 `crates/operators` 已认证算子组成的类型化 DAG，继续采用同一数值契约和双内核。Research 执行向量路径，Backtest、SIM 和 LIVE 通过统一 Runtime 执行事件路径，同一输入序列的输出逐点一致。

Rust 算子保持市场无关和确定性。冻结输入与恢复由既有事实边界负责。旧 Rust 指标库内的 OnlyAlpha 自有指标随库退役，现有因子资产保留其定义、参数及冻结身份。

直接清退 `crates/indicators` 及其 Cargo 接线。已验证的 TA-Lib 因子随目录调整继续通过原有 JSON 入口调用。其余 TA-Lib 函数按上述分类分批实现，每批以官方 Rust 参考结果验收。

本决定替代 [ADR 0150 的库目录安排](0150-product-layout-and-programmable-quant-assets.md) 和 [ADR 0152 第 2.3 节、第 4.1 节及阶段 1 的指标库归属](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)。原有纯 Rust 算子、认证双内核、统一 Runtime、因子冻结和恢复原则继续适用。
