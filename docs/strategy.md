# Strategy 模型

> **目标形态（ADR 0152）：** 策略统一为声明式规则或 WASM 模块，读取声明绑定的因子值与只读状态并产出 `OrderIntent`；Research 不再绑定策略修订或信号图。统一事件主循环已由 `crates/runtime` 的 `TradingEngine` 提供，规范化 `OrderIntent` 与只读账户视图定义在 `onlyalpha_domain::strategy`，策略实现只作为 `StrategyPort` 接入。本文所述注册 Calculation TRADING Plugin 的承载方式按 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 阶段 4 迁移；BACKTEST／SIM／LIVE 语义一致、immutable Revision 身份及各 owning Authority 的边界不变。

按 Accepted ADR0098，正式 Strategy 身份由 immutable Strategy Revision 定义；正常 authoring/Freeze、加载和 Runtime admission
通过各自 owning Authority 完成。旧 callback/Context adapter 不定义另一套正式策略语义。Web 只提交正式 Command 和展示结果。
同一 Revision 进入 BACKTEST / SIM / LIVE 时不得重定义语义。具体算法保留在注册的 Calculation TRADING Plugin 边界。

## Rust 作者回调

[`InstrumentStrategy` 和 `PortfolioStrategy`](../crates/strategy/src/callback.rs) 分别提供单标的收盘和组合周收盘回调。策略读取具名因子及只读交易状态，返回维持、目标总数量或目标权重表。[WIT v2](../contracts/wasm/v2/onlyalpha-strategy.wit) 为两种回调定义跨语言输入输出。[WASM 宿主](../crates/wasm-host/src/callback_plugin.rs) 核对组件摘要和声明，在独立 Store 执行每次调用。正式冻结修订需沿用现有策略身份核验。当前完整有限回测仍通过下述 `Executor` 执行。

## Rust decision component boundary

`crates/strategy/` 是可独立构建的纯语义库，依赖 Domain、Calculation 与既有 MarketData Construction 值模型。
该库使用 Revision2 / Definition3 组件契约。调用方用 `Revision::new` 传入类型化信号图、节点描述和信号绑定。正式修订、冻结和任务准入属于产品宿主，调用时须绑定精确选定的修订和实际执行能力。
component constructor、fingerprint 和技术比较不会生成正式 Freeze、equivalence evidence 或 LIVE 权限；不提供旧历史转换、别名或 fallback。

Revision2 绑定完整 Universe、RAW Bar semantic、construction recipe、确定性 DAG、逐节点 TRADING implementation 与三个 Boolean role output。
Program 再绑定 engine/runtime/cluster、generation、source、worker artifact 和逐商品逐节点 execution binding。支持当前声明可用的 TIME_SERIES
producer；不存在的 CROSS_SECTION TRADING capability 必须明确拒绝，不能由 Research registration 推断。数值表示与身份演进见
[设计](superpowers/specs/2026-10-18-rust-strategy-execution-design.md)。

只接受 Universe 内、exact semantic、closed/revision0/RAW/end-event 的输入。相同 final observation 不重复调用节点；修订或倒序输入在 mutation
之前拒绝。按稳定图顺序传递当前输入位置的上游输出，严格检查端口类型、nullable 和 readiness；未就绪返回 BLOCKED，不能复用旧 READY。
终端 null 按已声明的 FALSE policy 处理。节点可能已消费输入后的异常、panic、UNKNOWN 或坏 receipt 使整个 owner 待恢复；禁止盲重试前序节点。

策略检查点只接受 schema 2，通过 `program_fingerprint` 绑定执行器已持有的精确 `Program`，保存完整输入前缀、已接受的观察与结果，以及各节点的游标、回执、原生状态和成功确认时的状态指纹。恢复以调用方独立保存的预期摘要核对正文，随后验证程序绑定、各组件摘要和完整候选，全部通过后原子替换。旧 schema 1 的内联程序检查点会被拒绝。

策略库的 [`ProgramNodes`](../crates/strategy/src/program_nodes.rs) 将计算库的原生算子和谓词接入 `NodePort`。策略库按 Definition、实际实现指纹、端口和状态能力核对节点，按声明的预热期判定就绪状态。声明式因子表达式由 [`FactorExpr`](../crates/calculation/src/factor_expr/mod.rs) 编译，经向量或事件内核执行。算子语义见[内置算子、指标与因子表达](repository-product-architecture.md#内置算子指标与因子表达)。

[有限回测入口](../crates/runtime/src/trading/backtest/playback.rs)接收冻结行情和调用方提供的策略执行器，启动时核对输入、程序与修订的指纹，并校验投资域和行情语义。当前有限回测使用单标的输入。策略执行器按标的隔离节点状态；其检查点只覆盖对应程序的决策与节点状态。

该组件不拥有 Order/Risk/Portfolio/Broker、外部执行事实、持久业务历史迁移或正式 Runtime activation，也不声明 Web 产品性能已经改善。
