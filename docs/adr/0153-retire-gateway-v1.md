# ADR 0153：清退 Gateway v1 协议

- 状态：Accepted
- 日期：2026-11-29
- 决策人：仓库负责人
- 关联模块：[仓库与产品架构](../repository-product-architecture.md)、[插件能力](../plugin-capabilities.md)

## 决策

Gateway v1、计算桥、旧私有计算客户端及其生成工具和专项门禁均不得作为现行接口、构建依赖或生产回退路径。

[ADR 0155](0155-unified-json-schema-and-wasm-plugin-host.md) 规定 L4 券商和数据源插件采用受限 I/O WASM。授权、未知结果的保留和对账仍遵循各自的正式契约。
