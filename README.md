# OnlyAlpha

OnlyAlpha 是个人量化交易系统。本仓库面向后端研发，当前包含 Rust 基础库、市场与服务商插件、接口契约、示例及开发数据库配置。主线已移除旧前端工程和 `packages/` 目录，使用根目录的 Cargo 工作区组织 Rust 组件。

Rust Backend 一期使用根 `src/`，可执行目标为 `OnlyAlpha`。当前可运行 CLI。后续按 [ADR 0157](docs/adr/0157-rust-backend-root-layout.md) 接入面向 UI 的版本化 HTTP/OpenAPI，以及供 Agent 进行因子研究的 MCP。

- [工作区结构](docs/workspace_structure.md)
- [仓库与产品架构](docs/repository-product-architecture.md)
- [开发与验证](AGENTS.md)
- [BTCUSDT 回测示例](examples/backtest/README.md)

