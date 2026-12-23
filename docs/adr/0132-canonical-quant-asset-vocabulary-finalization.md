# ADR 0132: Canonical Quant Asset Vocabulary Finalization

- Status: Accepted
- Date: 2026-09-18
- Decision maker: repository owner
- Related: ADR 0110, 0112, 0129, 0130
- Constitution Impact: NO

## Decision

The only active quant-asset vocabulary is:

```text
OPERATOR
INDICATOR
FACTOR
STRATEGY
```

`FACTOR` is the sole asset and Calculation identity for the private predictive asset. Active private Factor types, provider sources,
runtime bindings, API fields, examples and PostgreSQL tables use Factor terminology and the `private.factor.*` namespace. Strategy
authoring remains PostgreSQL-native and produces `PrivateStrategyRevision`; it is not a package-backed Catalog provider.

私有因子只接受 `FACTOR` 及其正式命名空间。私有策略由 PostgreSQL 管理。不得重写已绑定的资产身份。词汇切换涉及的表非空时，[迁移 0028](../../database/postgres/migrations/0028_private_alpha_strategy_vocabulary.sql) 和 [迁移 0029](../../database/postgres/migrations/0029_private_factor_strategy_vocabulary.sql) 按各自检查范围拒绝执行。

对支持导入的私有资产示例，必须显式发起、严格校验并保证幂等，禁止启动时自动导入。通过正式草稿和发布流程取得不可变修订。策略依赖在导入时解析到确切的已导入因子修订。作者示例源码本身不授予执行权，也不能直接注册为 Provider。

## Consequences

- 因子执行核对确切的数据库修订、源内容、实现、目录和运行代际。算法语义归 [Calculation](../../crates/calculation/README.md)。

## Rejected alternatives

- Keeping `ALPHA` as an asset-kind alias or accepting both `private.alpha.*` and `private.factor.*`.
- Retaining Strategy resource/package Providers as a second authoring Authority.
- Letting a Factor implementation own duplicate arithmetic or predicate semantics.
