# 产品传输契约

原 Backend 的 HTTP、WebSocket 服务和契约导出程序已经退役，旧版 OpenAPI v2、兼容策略及行情消息 Schema 已从主线移除。现行插件 WIT 和资产 JSON Schema 位于 [contracts](../../contracts/)。

FastAPI/OpenAPI 是供前端调用方调研后端接口的方向。接入新服务时，需核对实际路由、请求、响应和错误体与版本化 API 契约的一致性。需要流式行情时，同步核对实际消息帧及其版本化契约。正式产品后端的设计依据见 [ADR 0141](../adr/0141-rust-product-backend-and-isolated-python-calculations.md)，工件和 API 组合按[发行规则](../release-versioning.md)验证。

服务端必须严格校验字段、十进制值与时间戳表示，核对主体与 Source 授权，在实际发送时执行相应权限检查。行情事实及解析计划仍归各自的所有者。客户端类型、Schema 校验或静态契约检查均不能授予访问权。
