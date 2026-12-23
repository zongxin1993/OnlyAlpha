# 策略作者与执行契约

策略以 Python 或 Rust 源码编写，通过 `on_bar` 或 `on_rebalance` 读取声明绑定的因子和只读上下文。现金单标的回调返回维持或目标总数量，组合回调返回维持或目标权重。支持合约动作的原生单标的入口还可通过 [`InstrumentDecision::contract_order`](../crates/strategy/src/callback.rs) 返回具有显式开平约束的限价委托意图。Runtime 按冻结定义核验和处理决策，风控、订单、成交及经济状态由各自模块管理。该库能力不代表 Web、Worker 或实盘已开放对应操作。[作者示例](../examples/strategy/) · [接口设计](superpowers/specs/2026-11-28-python-strategy-interface-design.md)

## 作者回调与冻结

[`InstrumentStrategy`、`PortfolioStrategy` 和 `CallbackStrategy`](../crates/strategy/src/callback.rs) 定义回调端口。缺少因子、未知订单和非法输出按各自状态处理。正式策略修订由产品宿主通过获准的 Freeze 流程发布，构造器和摘要校验只提供内容验证。

[`StrategyDefinition`](../crates/strategy/src/definition.rs) 绑定工件摘要、因子版本、参数、投资域、行情语义、日历及可见规则。[`FreezeMaterial`](../crates/strategy/src/freeze.rs) 核对作者、源码、构建、因子证据和实际工件，返回冻结材料。正式身份、权限、发布与运行准入由原归属负责。

## 承载与运行

WASM 回调采用 [WIT v2](../contracts/wasm/v2/onlyalpha-strategy.wit)，由确定性宿主核验工件及资源预算。受信任的 Rust 原生入口通过 [`NativeInstrumentRegistry` 或 `NativePortfolioRegistry`](../crates/strategy/src/callback.rs) 绑定实际可执行工件与静态入口表。Python 构建与产品服务接线的当前边界见接口设计文档。

因子使用 [`FactorExpr`](../crates/calculation/src/factor_expr/mod.rs) 和已认证算子计算。Research 执行纯因子与统计计划。Backtest／SIM／LIVE 共用 Runtime 事件循环和经济状态机，相同输入与冻结定义保持相同决策语义。

## 有限回测与复核

[`backtest_callback`](../crates/runtime/src/trading/backtest/callback.rs) 接收冻结行情、回调、因子、运行绑定和经济政策。当前支持单标的回调有限回测，收盘决策在下一开盘进入准入和模拟成交。`finish` 重新执行因子与回调，并核对原始券商事实、资金、持仓、权益曲线和分析基准，完整通过后返回结果。

`verify_callback_backtest` 允许调用方将留存事实与经济结果交给同一回调重放路径核验。取消、失败、未知及证据不足时保留实际状态，正式发布由外层持久化事务负责。SIM／LIVE 的冻结回调接线仍需完成相应验证。
