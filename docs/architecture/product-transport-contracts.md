# 产品传输契约

原 Backend 的 HTTP、WebSocket 服务和契约导出程序已经退役，旧版 OpenAPI v2、兼容策略及行情消息 Schema 已从主线移除。现行插件 WIT 和资产 JSON Schema 位于 [contracts](../../contracts/)。

当前 Rust Backend 提供 `OnlyAlpha` CLI。正式 HTTP、OpenAPI 导出和 MCP 待接入。按 [ADR 0157](../adr/0157-rust-backend-root-layout.md)，一期将接入 Axum，并使用 Utoipa 从实际 HTTP 路由生成面向 UI 的 OpenAPI 契约。接入后核对路由、请求、响应与错误体的一致性。MCP 将显式登记 Agent 获准的研究工具，并与 HTTP 共用应用层准入和授权。

[Web 工作台与前后端交互设计](web-workbench.md)规定未来 Web 如何使用正式接口、生成客户端、核验任务与恢复数据。具体路径、字段、状态码和消息以对应版本的正式契约为准。

需要流式行情时，同步核对实际消息帧及其版本化契约。产品后端的职责依据见 [ADR 0141](../adr/0141-rust-product-backend-and-isolated-python-calculations.md)，工件和 API 组合按[发行规则](../release-versioning.md)验证。

服务端必须严格校验字段、十进制值与时间戳表示，核对主体与 Source 授权，在实际发送时执行相应权限检查。行情事实及解析计划仍归各自的所有者。客户端类型、Schema 校验或静态契约检查均不能授予访问权。
