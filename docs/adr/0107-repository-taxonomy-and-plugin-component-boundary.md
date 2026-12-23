# ADR 0107: Repository Taxonomy and Plugin/Component Boundary

- Status: Accepted
- Date: 2026-09-02

## Decision

- [仓库与产品架构](../repository-product-architecture.md)规定根 Rust 产品宿主、可复用库、插件和客户端的依赖方向。
- 市场、券商和数据源插件各自按 [ADR 0149](0149-market-integration-plugin-taxonomy.md) 命名。具体能力由正式契约和准入证据确定，不能按目录名推断。
- Web 是独立交付的客户端。HTTP 是产品传输边界，正式契约由实际后端导出。两者均不拥有交易内核状态。
