# OnlyAlpha 插件系统

装配方将实际 WASM 工件、独立确认的 SHA-256、预期声明和资源预算交给宿主。宿主核对版本化 WIT、工件身份、能力声明及配置，再按对应会话边界开放调用。数据源与券商的外部 I/O 使用宿主授予的受限端口；市场与独立核验组件保持零外部导入。

插件处理外部市场和服务商差异。正式订单、资金和仓位仍由交易内核的相应组件负责。内部模拟券商是独立的 [Rust 库](../crates/broker-virtual/README.md)，由调用方按公开接口装配。

- [宿主装配入口](plugin_entry_points.md)
- [插件能力和现有调用方](plugin-capabilities.md)
- [WIT 与宿主核验契约](plugin-wit-host-contract.md)
- [市场规则版本与适用范围](market_profiles.md)
- [插件验证](plugin_testing.md)
