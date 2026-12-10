# 产品接口与命令行

人通过 Web 使用版本化 Product API，Agent 通过获准的 MCP 工具研究。命令行客户端通过正式 API 提交及查询回测，遵守同一身份、风控和持久化边界。

根二进制 `OnlyAlpha` 已提供 `--help`、`--version` 和 `backtest --help`。回测命令有三种参数组合。

- `OnlyAlpha backtest --request <文件> --submission-id <ID>`
- `OnlyAlpha backtest --run-id <ID>`
- `OnlyAlpha backtest --lookup-submission-id <ID>`

目前可验证参数与退出行为。正式服务接入前，合法调用报告服务尚未接入，并返回退出码 1。参数错误返回退出码 2。

当前仓库保留 Rust [Runtime 库接口](../crates/runtime/README.md)与用于离线开发的 [BTCUSDT 回测示例](../examples/backtest/README.md)。产品服务和接口状态见[产品传输契约](architecture/product-transport-contracts.md)，开发和验证入口见[工程指南](../AGENTS.md)。
