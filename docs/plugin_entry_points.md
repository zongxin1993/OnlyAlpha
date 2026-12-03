# 插件装配入口

[WasmPluginManager](../crates/wasm-host/src/manager.rs) 提供显式装配接口。市场组件使用 `load_market_provider`，数据源使用 `load_source`，券商使用 `load_broker`。装配方按照各接口提供组件字节、冻结配置及所需核验工件。

现行组件接口见 [WIT](../contracts/wasm/)，工件、会话和资源约束见[宿主核验契约](plugin-wit-host-contract.md)。[回测示例的市场装配](../examples/backtest/src/market.rs)展示如何从实际工件建立市场会话。
