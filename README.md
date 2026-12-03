# OnlyAlpha

OnlyAlpha 是个人量化交易系统。本仓库面向后端研发，当前包含 Rust 基础库、市场与服务商插件、接口契约、示例及开发数据库配置。主线已移除旧前端工程和 `packages/` 目录，使用根目录的 Cargo 工作区组织 Rust 组件。

原产品后端已退役，新的 HTTP 服务尚未接入。FastAPI/OpenAPI 是供前端调用方查看请求、响应和错误定义并调研接口的方向，主线当前没有可访问的产品 API 或交互式 API 文档入口。

- [工作区结构](docs/workspace_structure.md)
- [仓库与产品架构](docs/repository-product-architecture.md)
- [开发与验证](AGENTS.md)
- [BTCUSDT 回测示例](examples/backtest/README.md)

