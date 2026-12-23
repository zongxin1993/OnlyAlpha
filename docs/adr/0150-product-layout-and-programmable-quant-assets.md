# ADR 0150: 工程目录与可编程因子、策略

- 状态：Accepted
- 日期：2026-11-04
- 决策人：仓库负责人
- Constitution Impact: NO

> 目录按 [ADR 0157](0157-rust-backend-root-layout.md) 执行。因子、策略和指标按 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0154](0154-declarative-indicator-factors.md) 执行。

## 工程目录和 Agent

Agent 是通过 OnlyAlpha 正式 API 工作的研究客户端。人仍通过正式 Web 界面执行产品操作和授权。后端负责权限、预算、准入、执行、正式证据和恢复，Agent 不拥有实盘权限。已经绑定的事实、工件和未确认操作按各自契约保存及处理。

`crates/` 存放 Rust 库。交易内核保持与具体市场无关，并按功能测试。内置算子由 `crates/operators` 以纯 Rust 实现，不提供 Python 接口。指标作为声明式因子组合已认证算子。市场交易规则、券商接口实现和数据源接口实现放在 `plugs/`，优先采用 Rust，Python 是第二选择。命名沿用 ADR 0149 的三个类别。

Rust 交易内核库统一版本，后端和前端各自发行，独立交付的插件按各自发行包管理版本。

## 因子与策略

因子用声明式表达式定义，策略采用 Python 或 Rust 回调。策略读取冻结因子及只读交易状态并返回决策，由 Runtime 生成规范订单意图。显式记录或绑定事件顺序、时间和其他影响决策的输入。权限、风险、订单身份、交易场所接入、仓位更新及恢复各有唯一归属。同一策略版本在回测、模拟和实盘中的语义保持一致。

因子和策略继续采用 PostgreSQL 中的可编辑草稿和不可变版本。冻结绑定实际执行的实现、参数、接口版本及所需精确工件。变更创建新版本。既有运行及历史证据保持原绑定。

NautilusTrader 的行情事件与策略权限分层提供了参考。OnlyAlpha 的因子输出、订单意图、准入和交易权限继续由 OnlyAlpha 的正式契约定义。[Actors](https://nautilustrader.io/docs/latest/concepts/actors/) · [Strategy trait](https://nautilustrader.io/docs/rust-api-latest/nautilus_trading/strategy/trait.Strategy.html)

## 生效范围

调整 ADR 0149 中算子和指标的目录、发行包及 Python 接口安排，保留其市场规则、券商、数据源分类及其他独立决定。调整 ADR 0129、0132 和 0141 对私有资产实现语言及策略仅为结构化定义的限制，保留数据库草稿、不可变版本、正式准入和历史绑定。ADR 0142 的后端、前端及库发行规则按本文执行。

本决定描述目标架构。各入口的交付与验收以实际证据为准。
